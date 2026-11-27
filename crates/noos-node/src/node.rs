//! The daemon side of a node.

use std::{
    future::Future,
    io::{self, Write},
    path::Path,
};

use iroh::{
    Endpoint, EndpointId, SecretKey,
    endpoint::{PortmapperConfig, presets},
};
use tokio::{
    net::{UnixListener, UnixStream},
    sync::watch,
    task::JoinHandle,
};

use crate::{
    Config, Error, NetworkMode, NodeId, Result,
    lock::NodeLock,
    protocol::{self, PROTOCOL_VERSION, Reply, Request},
};

/// The iroh ALPN every noos node offers, so a node only answers nodes of its own kind.
const ALPN: &[u8] = b"noos";

/// A running node: its iroh endpoint plus the local socket the CLI talks to.
///
/// # How it works
///
/// [`spawn`](Self::spawn) does four things, in this order:
/// 1. takes an exclusive lock on [`Config::data_dir`], so only one node can own a
///    data directory;
/// 2. loads or creates the node's secret key there, which is its [`NodeId`];
/// 3. binds an iroh [`Endpoint`] so other nodes can dial this node by that ID;
/// 4. serves [`Config::socket_path`], answering [`Client`](crate::Client) requests.
///
/// The socket comes last on purpose: a socket that answers means the node is ready,
/// which is all a launcher has to go on.
///
/// After that the node keeps running on its own; the `Node` value is only a handle
/// on it.
///
/// # Membership, not connections
///
/// Incoming connections are accepted only from members of this node's network, and
/// outgoing ones are dialled to a member when a request needs one: a ping, a join, an
/// announcement, or a member-list sync. The node holds no link to a member it is not
/// currently talking to.
///
/// Two members meeting exchange their member lists for the network ID they share and
/// merge them, which is how a member that was offline during a join learns about it.
///
/// # Lifetime
///
/// Call [`shutdown`](Self::shutdown) to stop the node cleanly. Dropping the handle
/// without shutting down leaves the node running until the runtime exits, and leaves
/// [`Config::socket_path`] behind as a stale socket.
///
/// [`Endpoint`]: iroh::Endpoint
#[derive(Debug)]
pub struct Node {
    endpoint: Endpoint,
    /// What this node was spawned with, kept so shutdown can clean up the files it
    /// created.
    config: Config,
    /// The data directory this node owns, released by [`shutdown`](Self::shutdown).
    lock: NodeLock,
    /// Set when a [`Client`](crate::Client) asks this node to shut down, which is how
    /// [`shutdown_requested`](Self::shutdown_requested) wakes a foreground node.
    shutdown_tx: watch::Sender<bool>,
    shutdown_rx: watch::Receiver<bool>,
    /// The task accepting local requests, stopped by [`shutdown`](Self::shutdown).
    accept: JoinHandle<()>,
}

impl Node {
    /// Start a node with `config`.
    ///
    /// On first use this creates `config.data_dir` (mode `0700`) and writes the node's
    /// ed25519 secret key to [`Config::secret_key_path`] (mode `0600`), so a node keeps
    /// one [`NodeId`] for the lifetime of that directory. The key is never printed or
    /// logged, and [`iroh::SecretKey`]'s `Debug` is already redacted.
    ///
    /// It does not create [`Config::network_path`]: its absence means this node is in no
    /// network, and only a join or an accepted invite creates one.
    ///
    /// Fails with [`Error::AlreadyRunning`] if another node owns this data directory,
    /// with [`Error::Io`] if the state cannot be read or written, and with
    /// [`Error::Endpoint`] if the endpoint cannot be bound.
    ///
    /// [`Error::AlreadyRunning`]: crate::Error::AlreadyRunning
    /// [`Error::Io`]: crate::Error::Io
    /// [`Error::Endpoint`]: crate::Error::Endpoint
    pub async fn spawn(config: Config) -> Result<Node> {
        // Private to the owner, because it holds the secret key.
        config.create_data_dir()?;

        // Before anything is read or written: a second node starting at the same
        // moment must not share this directory.
        let lock = NodeLock::acquire(&config)?;

        let secret_key = load_or_create_secret_key(&config.secret_key_path())?;
        let endpoint = bind_endpoint(&config, secret_key).await?;

        // A socket file left by a node that was killed is not a node: this one owns
        // the directory now, so the leftover goes before a new one appears.
        clear_stale_socket(&config.socket_path)?;

        let (shutdown_tx, shutdown_rx) = watch::channel(false);

        // The socket comes last, after the lock, the key and the endpoint, so that a
        // socket which answers means a node is ready.
        let listener = UnixListener::bind(&config.socket_path).map_err(Error::Io)?;
        let accept = serve_local_requests(listener, endpoint.id(), shutdown_tx.clone());

        Ok(Node {
            config,
            endpoint,
            lock,
            shutdown_tx,
            shutdown_rx,
            accept,
        })
    }

    /// This node's ID, which other nodes dial.
    pub fn id(&self) -> NodeId {
        NodeId::from(self.endpoint.id())
    }

    /// A future that completes when a [`Client`](crate::Client) asks this node to shut
    /// down.
    ///
    /// This is how a foreground `noos daemon` wakes on a shutdown request and can then
    /// call [`shutdown`](Self::shutdown) itself, alongside the signals it waits for.
    /// It does not stop anything by itself, and it may be polled from several places.
    pub fn shutdown_requested(&self) -> impl Future<Output = ()> + '_ {
        let mut changed = self.shutdown_rx.clone();

        async move {
            // The flag may already be set before this future is first polled.
            if *changed.borrow_and_update() {
                return;
            }
            let _ = changed.changed().await;
        }
    }

    /// Stop the node: stop accepting local requests, close its iroh connections,
    /// then close the endpoint.
    ///
    /// The socket file is removed and the lock on the data directory is released, so
    /// the next node may take this one's place. The state on disk is left in place, so
    /// a later [`spawn`](Self::spawn) with the same [`Config`] keeps the same ID and
    /// the same network.
    pub async fn shutdown(self) -> Result<()> {
        // Wake anything waiting on shutdown_requested, and stop the local socket
        // server from accepting another request.
        let _ = self.shutdown_tx.send(true);
        self.accept.abort();

        // Closing the endpoint closes its connections and stops it answering dials.
        self.endpoint.close().await;

        clear_stale_socket(&self.config.socket_path)?;
        self.lock.release()?;

        Ok(())
    }
}

/// Accept local requests until this node is asked to stop or its socket is gone.
///
/// Each connection is answered by its own task, so a command that has to wait for a
/// remote node cannot hold up the next command.
fn serve_local_requests(
    listener: UnixListener,
    node: EndpointId,
    shutdown: watch::Sender<bool>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        // A shutdown request flips this flag, and this stops serving with it: the
        // socket goes away with the listener.
        let mut stopping = shutdown.subscribe();
        loop {
            tokio::select! {
                _ = stopping.changed() => break,
                accepted = listener.accept() => match accepted {
                    Ok((stream, _addr)) => {
                        tokio::spawn(answer_local_requests(stream, node, shutdown.clone()));
                    }
                    // Nothing can be accepted any more: stop serving.
                    Err(_) => break,
                },
            }
        }
    })
}

/// Answer one client's requests, until it hangs up or asks this node to stop.
async fn answer_local_requests(
    mut stream: UnixStream,
    node: EndpointId,
    shutdown: watch::Sender<bool>,
) {
    loop {
        let request = match protocol::recv(&mut stream).await {
            Ok(Some(request)) => request,
            // The client hung up, or sent a frame that cannot be read. There is no
            // logging to report the latter with yet.
            Ok(None) | Err(_) => return,
        };

        let reply = match request {
            Request::Hello => Reply::Hello {
                node: *node.as_bytes(),
                protocol: PROTOCOL_VERSION,
            },
            Request::Shutdown => {
                // Answer first: the client is waiting for its command to finish.
                let _ = protocol::send(&mut stream, &Reply::Shutdown).await;
                let _ = shutdown.send(true);
                return;
            }
        };

        if protocol::send(&mut stream, &reply).await.is_err() {
            return;
        }
    }
}

/// Remove `<data_dir>/noos.sock` if it is there, which is how a socket left behind by a
/// node that was killed stops looking like a node.
fn clear_stale_socket(path: &Path) -> Result<()> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        // Nothing to clean up, which is the usual case.
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(Error::Io(err)),
    }
}

/// Bind this node's iroh endpoint with its stored key.
async fn bind_endpoint(config: &Config, secret_key: SecretKey) -> Result<Endpoint> {
    let builder = match config.network {
        NetworkMode::N0 => Endpoint::builder(presets::N0),
        // No relays and no address lookup, and no router probing either: a node that
        // only ever dials addresses it already knows has no use for a port mapping,
        // and the UPnP discovery it asks for is multicast traffic on the LAN.
        NetworkMode::LocalOnly => {
            Endpoint::builder(presets::Minimal).portmapper_config(PortmapperConfig::Disabled)
        }
    };

    builder
        .secret_key(secret_key)
        .alpns(vec![ALPN.to_vec()])
        .bind()
        .await
        .map_err(|source| Error::Endpoint { source })
}

/// The node's secret key, read from `path` or created there with mode `0600`.
fn load_or_create_secret_key(path: &Path) -> Result<SecretKey> {
    match std::fs::read(path) {
        Ok(bytes) => {
            let seed: [u8; 32] = bytes.as_slice().try_into().map_err(|_| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "{} holds {} bytes, not the 32 bytes of an ed25519 key",
                        path.display(),
                        bytes.len(),
                    ),
                )
            })?;
            Ok(SecretKey::from_bytes(&seed))
        }
        // No key yet: this node has never run here.
        Err(err) if err.kind() == io::ErrorKind::NotFound => create_secret_key(path),
        Err(err) => Err(err.into()),
    }
}

/// Create a new key at `path`, private to the owner before a single byte is written.
fn create_secret_key(path: &Path) -> Result<SecretKey> {
    let secret_key = SecretKey::generate();

    let mut file = create_private_file(path)?;
    file.write_all(&secret_key.to_bytes())?;

    Ok(secret_key)
}

/// Open a new file at `path` with mode `0600`, failing if it already exists.
#[cfg(unix)]
fn create_private_file(path: &Path) -> Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;

    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .map_err(Error::Io)
}

#[cfg(not(unix))]
fn create_private_file(path: &Path) -> Result<std::fs::File> {
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(Error::Io)
}
