//! The daemon side of a node.

use std::{
    future::Future,
    io::{self, Write},
    path::Path,
    sync::Arc,
    time::Duration,
};

use iroh::{
    Endpoint, EndpointAddr, EndpointId, SecretKey,
    endpoint::{Connection, PortmapperConfig, RecvStream, SendStream, presets},
    protocol::Router,
};
use tokio::{
    sync::{mpsc, watch},
    task::JoinHandle,
    time::{timeout, timeout_at},
};

use crate::{
    Config, Error, Invite, NetworkMode, NodeId, Result, SocketName,
    accept_runs::{AcceptRuns, Adding},
    connections::Connections,
    dnsd::{DnsServing, DnsStore},
    forward::{CONNECT_ALPN, FORWARD_ALPN, ForwardHandler},
    frame, fs,
    invite::InviteSlot,
    key_exchange::{self, Dialled, KeyExchangeLog},
    local::{self, Listener, ServerStream},
    lock::NodeLock,
    names::{self, NamesHandler, NamesStore},
    network_name::{
        LeaveFailed, NETWORK_NAME_ALPN, NetworkNameHandler, NetworkNameStore, SetFailed,
    },
    network_store::Failed,
    network_store::NetworkStore,
    network_store::Removal,
    probe::{Meter, Os, Probe},
    protocol::{
        Failure, PROTOCOL_VERSION, Reply, ReportedDnsService, ReportedHardware, ReportedMember,
        ReportedNode, ReportedService, ReportedSocket, ReportedUsage, Request,
    },
    remote::{self, JoinBudget, JoinHandler},
    removals::{REMOVALS_ALPN, RemovalsHandler},
    resources::{HardwareStore, RESOURCES_ALPN, ResourcesHandler},
    run::{RUN_ALPN, RunHandler},
    runs_log::RunsLog,
    services::{SERVICES_ALPN, ServicesHandler, ServicesStore},
    sockets::{Duplex, ExposedStore, Exposing},
    usage::{USAGE_ALPN, UsageHandler, UsageStore},
};

/// How long an invite waits for this node to learn its home relay before it is issued
/// with whatever addresses it already has.
///
/// In [`NetworkMode::N0`] the relay is what makes a node dialable from elsewhere, so an
/// invite issued before one is picked may only carry direct addresses. Waiting is worth
/// it, but not for long: the client gives a request answered from the node's own state 5
/// seconds, and an `noos invite` that failed for being thorough is worse than one with a
/// weaker address. A join, which waits for this too, has its own longer budget
/// ([`Config::join_limit`](crate::Config::join_limit)) and this cannot eat all of it.
const RELAY_WAIT: Duration = Duration::from_secs(3);

/// How long [`Node::shutdown`] waits for its connections to confirm they closed.
///
/// iroh's close waits until every connection has acknowledged its close, and gives up on
/// one that never will only after about 3 s. A failed dial (a ping to a member that is not
/// running) leaves exactly such a connection, so without a cap every shutdown after one
/// would take 3 s. A live member acknowledges within one round trip, which this leaves
/// ample room for; past it, the only connections still waiting are to nodes that are gone.
const CLOSE_WAIT: Duration = Duration::from_secs(1);

/// A running node: its iroh endpoint plus the local socket the CLI talks to.
///
/// # How it works
///
/// [`spawn`](Self::spawn) does four things, in this order:
/// 1. takes an exclusive lock on [`Config::data_dir`], so only one node can own a
///    data directory;
/// 2. loads or creates the node's secret key there, which is its [`NodeId`];
/// 3. binds an iroh [`Endpoint`] and registers `noos/join/2` and `noos/member/2` on it,
///    so other nodes can dial this node by that ID;
/// 4. serves [`Config::socket_path`], answering [`Client`](crate::Client) requests.
///
/// The socket comes last on purpose: a socket that answers means the node is ready,
/// which is all a launcher has to go on. Then, in the background, the node dials every
/// member to sync with it; `spawn` does not wait for that.
///
/// After that the node keeps running on its own; the `Node` value is only a handle
/// on it.
///
/// # Membership, not connections
///
/// A node answers two iroh protocols: `noos/join/2`, which anyone may open because a
/// joiner is not a member yet, and `noos/member/2`, whose handler reads the caller's hello
/// and checks the caller against the network record before reading anything it would
/// believe.
/// Outgoing connections are dialled to a member when a request needs one: a ping, a join,
/// an announcement, or a leave. A node in a network also dials every member once as it
/// starts, in the background, to sync. The node holds no link to a member it has not
/// talked to within [`Config::idle_limit`].
///
/// Two members meeting on a new connection exchange their state for the network ID they
/// share and merge it before anything else, which is how a member that was offline during
/// a join learns about it.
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
    /// The one invite this node may still accept, in memory only.
    invites: Arc<InviteSlot>,
    /// The accept loop for this node's iroh protocols, which is also where the handlers
    /// that read and change the network record live.
    router: Router,
    /// The task accepting local requests, stopped by [`shutdown`](Self::shutdown).
    accept: JoinHandle<()>,
    /// Ends once every task holding a connection from a command has, so that
    /// [`shutdown`](Self::shutdown) can wait for them: see [`LocalRequests::_open`].
    closed: mpsc::Receiver<()>,
    /// The sync with every member this node starts with, stopped by
    /// [`shutdown`](Self::shutdown) if it is still dialling.
    start_up: JoinHandle<()>,
    /// The reading of this node's machine, stopped by [`shutdown`](Self::shutdown) if a tool
    /// is still running.
    probing: AbortOnDrop,
    /// The task that exchanges hardware with every member, for as long as this node runs,
    /// or `None` for a node that does not share hardware.
    sharing: Option<JoinHandle<()>>,
    /// The task that gives this node's removals to every member, for as long as this node
    /// runs, or `None` for a node that does not share removals.
    removing: Option<JoinHandle<()>>,
    /// The task that measures this node's usage and gives it to every member, for as long as
    /// this node runs, or `None` for a node that does not share usage.
    measuring: Option<JoinHandle<()>>,
    /// The task that gives this node's names to every member, for as long as this node runs, or
    /// `None` for a node that does not share them.
    naming: Option<JoinHandle<()>>,
    /// The task that gives this node's name to every member and takes theirs, for as long as
    /// this node runs, or `None` for a node that does not share names.
    named: Option<JoinHandle<()>>,
    /// The task that looks for names to give addresses to and for listeners to start or stop,
    /// for as long as this node runs: see [`dns`](crate::dns).
    dnsd: JoinHandle<()>,
    /// The task that gives this node's network's name to every member and takes theirs, for as
    /// long as this node runs, or `None` for a node that does not share it.
    net_named: Option<JoinHandle<()>>,
    /// The 9P file tree this node serves, on Linux and macOS: see [`crate::tree`]. `None` once
    /// [`shutdown`](Self::shutdown) has stopped it.
    #[cfg(unix)]
    tree: Option<TreeServer>,
    /// The same tree on [`Config::tree_address`](crate::Config::tree_address), when it has one.
    /// `None` without one, and once [`shutdown`](Self::shutdown) has stopped it.
    tcp_tree: Option<TcpTreeServer>,
}

/// The task serving a node's file tree on a TCP address, and the token a client attaches with:
/// dropping it stops the one and removes the other, so the token is there only while the tree is
/// served.
#[derive(Debug)]
struct TcpTreeServer {
    task: JoinHandle<()>,
    token: std::path::PathBuf,
}

impl Drop for TcpTreeServer {
    fn drop(&mut self) {
        self.task.abort();
        let _ = fs::remove_if_present(&self.token);
    }
}

/// A token a client of the tree on a TCP address attaches with: 16 random bytes, as 32 lowercase
/// hex characters.
fn tree_token() -> String {
    use rand::Rng;

    let mut bytes = [0u8; 16];
    rand::rng().fill_bytes(&mut bytes);
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Write `token` and a newline to `path`, which only the user this node runs as can read: a new
/// file, private from the moment it exists. One that can't be written whole is removed.
fn write_tree_token(path: &Path, token: &str) -> Result<()> {
    let mut file = fs::create_private_file(path)?;
    let written = file
        .write_all(format!("{token}\n").as_bytes())
        .and_then(|()| file.sync_all());
    if let Err(err) = written {
        drop(file);
        let _ = fs::remove_if_present(path);
        return Err(Error::Io(err));
    }
    Ok(())
}

/// The task serving a node's file tree, and its socket: dropping it stops the one and removes the
/// other, so a start that fails after binding it leaves neither behind.
#[cfg(unix)]
#[derive(Debug)]
struct TreeServer {
    task: JoinHandle<()>,
    socket: std::path::PathBuf,
}

#[cfg(unix)]
impl Drop for TreeServer {
    fn drop(&mut self) {
        self.task.abort();
        let _ = fs::remove_if_present(&self.socket);
    }
}

/// A file a start made, removed when this is dropped unless it is kept: so a start that fails
/// after making it, before anything else takes it over, leaves it behind no more than one that
/// fails before.
#[derive(Debug)]
struct RemoveOnDrop(Option<std::path::PathBuf>);

impl RemoveOnDrop {
    /// The file's path, which is no longer removed here.
    fn keep(mut self) -> std::path::PathBuf {
        self.0.take().unwrap_or_default()
    }
}

impl Drop for RemoveOnDrop {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = fs::remove_if_present(&path);
        }
    }
}

/// A task stopped when this is dropped, so a start that fails partway leaves no reading of
/// the machine, nor the tools it runs, behind.
#[derive(Debug)]
struct AbortOnDrop(JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// How long [`Node::spawn`] waits for the node to read its machine before it returns
/// anyway: well within the time the CLI gives a node to start.
const PROBE_WAIT: Duration = Duration::from_secs(1);

impl Node {
    /// Start a node with `config`.
    ///
    /// On first use this creates `config.data_dir` (mode `0700`) and writes the node's
    /// ed25519 secret key to [`Config::secret_key_path`] (mode `0600`), so a node keeps
    /// one [`NodeId`] for the lifetime of that directory. The key is never printed or
    /// logged, and [`iroh::SecretKey`]'s `Debug` is already redacted.
    ///
    /// It does not create [`Config::network_path`]: its absence means this node is in no
    /// network, and only a join or an accepted invite creates one. A record that is there
    /// but cannot be read fails the spawn rather than being dropped, because starting
    /// over would quietly mean trusting none of the members this node had.
    ///
    /// Fails with [`Error::AlreadyRunning`] if another node owns this data directory,
    /// with [`Error::Io`] if the state cannot be read or written, and with
    /// [`Error::Endpoint`] if the endpoint cannot be bound.
    ///
    /// [`Error::AlreadyRunning`]: crate::Error::AlreadyRunning
    /// [`Error::Io`]: crate::Error::Io
    /// [`Error::Endpoint`]: crate::Error::Endpoint
    pub async fn spawn(config: Config) -> Result<Node> {
        Self::spawn_then(config, || ()).await
    }

    /// [`spawn`](Self::spawn) a node, calling `started` once it has started: after every step
    /// that could fail its start, and before it answers anyone, on its socket or its file tree.
    ///
    /// So `started` runs only for a node that starts, and has returned by the time anything can
    /// see the node. The CLI writes the `started` line of `node.log` there.
    pub async fn spawn_then(config: Config, started: impl FnOnce()) -> Result<Node> {
        // Private to the owner, because it holds the secret key.
        config.create_data_dir()?;

        // Before anything is read or written: a second node starting at the same
        // moment must not share this directory.
        let lock = NodeLock::acquire(&config)?;

        // The copies of folders that runs left when this node last stopped without deleting them:
        // no run is left to bring their changes back.
        crate::folder::remove_all(&config.runs_path());

        // A token a node that was killed left is no one's now: only a node serving its tree on a
        // TCP address has one, and that node writes a new one. Then the address, early, so a node
        // that can't listen there fails before it binds anything else.
        fs::remove_if_present(&config.tree_token_path())?;
        let tree_listeners = match &config.tree_address {
            Some(address) => Some(crate::ninep::bind_tcp(address).await?),
            None => None,
        };

        let secret_key = load_or_create_secret_key(&config.secret_key_path())?;

        // The network record is read before the socket exists, so a node that cannot
        // make sense of its own membership fails here rather than answering requests
        // with an empty network.
        let network = Arc::new(NetworkStore::open(
            config.network_path(),
            NodeId::from(secret_key.public()),
        )?);

        // The names this node offers its sockets under, which a node that can't read them
        // doesn't start without, as with its network record.
        let exposed = Arc::new(
            ExposedStore::open(config.exposed_path(), &config.data_dir)?
                .clocked(config.test_exposed_at),
        );
        // The names each member gave, beside this node's own.
        let services = Arc::new(ServicesStore::open(
            config.services_path(),
            Arc::clone(&exposed),
            NodeId::from(secret_key.public()),
            config.share_exposure_times,
        ));

        // This node's name, from the file its owner set or cleared it in, or from the hostname
        // it has as it starts, and what each member last gave it.
        let hostname = match &config.test_hostname {
            Some(hostname) => Some(hostname.clone()),
            None => names::machine_hostname(),
        };
        let names = Arc::new(NamesStore::open(config.name_path(), hostname));

        // The latest change to the name of the network this node is in, from the file a member
        // set or cleared it in, for that same network and no other.
        let network_name = Arc::new(NetworkNameStore::open(
            config.network_name_path(),
            config.network_name_history_path(),
            NodeId::from(secret_key.public()),
            Arc::clone(&network),
        ));

        // The members that may run commands on this node, kept in step with the network record
        // from here on, and read like it: a node that can't read them doesn't start.
        let accept_runs = AcceptRuns::open(config.accept_runs_path(), &network)?;

        // What a node reports is the machine it started on, read in the background so a slow
        // tool never holds up the start. Until the reading is done, asking for this node's
        // hardware waits for it.
        let probe = Probe::new(
            Os::host(),
            config.test_root.clone(),
            config.tool_path.clone(),
        );
        let hardware = Arc::new(HardwareStore::open(config.resources_path()));
        // Its usage is measured against the CPU times it has as it starts, so they are read
        // now, before anything answers: the first measurement is 10 seconds from here.
        let meter = config.share_usage.then(|| Meter::start(probe.clone()));
        let usage = Arc::new(UsageStore::default());
        let probing = {
            let hardware = Arc::clone(&hardware);
            AbortOnDrop(tokio::spawn(async move {
                hardware.set_own(probe.hardware().await);
            }))
        };

        let (endpoint, dialled) = bind_endpoint(&config, secret_key).await?;

        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let invites = Arc::new(InviteSlot::new(config.invite_ttl));

        // Registering the protocols is what offers their ALPNs: iroh gives this endpoint
        // the list when the router is built from it. Both handlers share one network record
        // and one invite slot, because a join over iroh and an announcement over iroh and a
        // command over the socket are all changes to the same membership.
        //
        // One member-protocol handler per node, in both directions: it answers the members that
        // dial this node, and it is what dials the members this node reaches out to. It holds the
        // connections the node has to its members, which is what a member's link reports.
        let connections = Connections::new(config.idle_limit);
        let member =
            remote::MemberHandler::new(Arc::clone(&network), connections.clone(), endpoint.clone());

        // Whether DNS is on and the address each name took, kept at `dns.json`, and the
        // listeners that serve the names while it is on: see the `dnsd` module.
        let dns = Arc::new(DnsStore::open(config.dns_path(), config.dns_addresses));
        let dns_serving = DnsServing::new(
            Arc::clone(&dns),
            Arc::clone(&services),
            Arc::clone(&exposed),
            Arc::clone(&network),
            endpoint.clone(),
            dialled.clone(),
            member.clone(),
            NodeId::from(endpoint.id()),
            config.ping_limit,
        );

        // A node on noos 0.1.0 has no resources protocol, so one that stands in for it in a test
        // neither offers it nor dials it.
        let resources = config.share_hardware.then(|| {
            ResourcesHandler::new(
                Arc::clone(&network),
                Arc::clone(&hardware),
                endpoint.clone(),
                dialled.clone(),
            )
        });

        // Removals are this node's own as soon as it makes or learns one, whether or not it
        // gives them on: a node on noos 0.1.9, which a test stands in for by not sharing them,
        // neither offers nor dials their protocol.
        let removals = RemovalsHandler::new(
            Arc::clone(&network),
            Arc::clone(&hardware),
            connections.clone(),
            endpoint.clone(),
            dialled.clone(),
        );

        let mut router = Router::builder(endpoint.clone())
            .accept(
                remote::JOIN_ALPN,
                JoinHandler::new(
                    Arc::clone(&network),
                    Arc::clone(&invites),
                    endpoint.clone(),
                    config.announce_timeout,
                    config.join_limit,
                    member.clone(),
                ),
            )
            .accept(remote::MEMBER_ALPN, member.clone());
        if let Some(resources) = &resources {
            router = router.accept(RESOURCES_ALPN, resources.clone());
        }
        if config.share_removals {
            router = router.accept(REMOVALS_ALPN, removals.clone());
        }
        // A node on noos 0.1.12 or earlier has no forward protocol, so one that stands in for it
        // in a test doesn't offer it. `noos/forward/2`, which `noos connect` dials, goes with it.
        if config.share_sockets {
            router = router.accept(
                FORWARD_ALPN,
                ForwardHandler::new(Arc::clone(&network), Arc::clone(&exposed), FORWARD_ALPN),
            );
            router = router.accept(
                CONNECT_ALPN,
                ForwardHandler::new(Arc::clone(&network), Arc::clone(&exposed), CONNECT_ALPN),
            );
        }
        // A node on noos 0.1.15 or earlier has no run protocol, so one that stands in for it in a
        // test doesn't offer it.
        if config.share_runs {
            router = router.accept(
                RUN_ALPN,
                RunHandler::new(
                    Arc::clone(&network),
                    Arc::clone(&accept_runs),
                    Arc::new(RunsLog::new(config.runs_log_path())),
                    config.runs_path(),
                ),
            );
        }
        // A node on noos 0.1.15 or earlier has no services protocol, so one that stands in for it
        // in a test neither offers it nor dials it.
        let services_handler = config.share_services.then(|| {
            ServicesHandler::new(
                Arc::clone(&network),
                Arc::clone(&services),
                endpoint.clone(),
                dialled.clone(),
            )
        });
        if let Some(handler) = &services_handler {
            router = router.accept(SERVICES_ALPN, handler.clone());
        }
        // A node on noos 0.1.33 or earlier has no names protocol, so one that stands in for it
        // in a test neither offers it nor dials it.
        let names_handler = config.share_names.then(|| {
            NamesHandler::new(
                Arc::clone(&network),
                Arc::clone(&names),
                endpoint.clone(),
                dialled.clone(),
            )
        });
        if let Some(handler) = &names_handler {
            router = router.accept(names::NAMES_ALPN, handler.clone());
        }
        // A node on noos 0.1.40 or earlier has no network name protocol, so one that stands in
        // for it in a test neither offers it nor dials it.
        let network_name_handler = config.share_network_name.then(|| {
            NetworkNameHandler::new(
                Arc::clone(&network),
                Arc::clone(&network_name),
                endpoint.clone(),
                dialled.clone(),
            )
        });
        if let Some(handler) = &network_name_handler {
            router = router.accept(NETWORK_NAME_ALPN, handler.clone());
        }
        // A node on noos 0.1.11 or earlier has no usage protocol, so one that stands in for it in
        // a test neither offers it nor dials it.
        let usage_handler = meter.map(|meter| {
            let handler = UsageHandler::new(
                Arc::clone(&network),
                Arc::clone(&usage),
                endpoint.clone(),
                dialled.clone(),
            );
            (handler, meter)
        });
        if let Some((handler, _)) = &usage_handler {
            router = router.accept(USAGE_ALPN, handler.clone());
        }
        let router = router.spawn();

        // A machine usually reads in milliseconds, so the start waits a moment for it before
        // it answers anyone: then a node that answers has read its machine, as it was, and no
        // tool it runs outlives the command that started it. A slow tool is left to finish
        // in the background.
        let _ = tokio::time::timeout(PROBE_WAIT, hardware.own()).await;

        // The socket comes last, after the lock, the key, the endpoint and its
        // protocols, so that a socket which answers means a node is ready to answer
        // both its own commands and other nodes. A socket file left by a node that was
        // killed is not a node, nor is any other file there: this one owns the directory
        // now, so binding clears the leftover before a new socket appears.
        //
        // The file tree goes just before it, so it is there once the socket answers: on its
        // socket, and on its TCP address with the token written first.
        let network_tree = Arc::new(crate::tree::NetworkTree {
            this: NodeId::from(endpoint.id()),
            endpoint: endpoint.clone(),
            store: Arc::clone(&network),
            hardware: Arc::clone(&hardware),
            usage: Arc::clone(&usage),
            exposed: Arc::clone(&exposed),
            member: member.clone(),
            ping_limit: config.ping_limit,
            runs: crate::tree_runs::TreeRuns::new(config.clone(), NodeId::from(endpoint.id())),
        });
        //
        // Everything is bound before anything is served, so that every step that could fail the
        // start is behind it when `started` runs, and nothing answers until it has.
        #[cfg(unix)]
        let tree_socket = {
            let socket = config.tree_path();
            let listener = crate::ninep::bind(&socket)?;
            (RemoveOnDrop(Some(socket)), listener)
        };
        let tcp_tree_listeners = match tree_listeners {
            Some(listeners) => {
                let token = tree_token();
                let path = config.tree_token_path();
                write_tree_token(&path, &token)?;
                Some((listeners, token, RemoveOnDrop(Some(path))))
            }
            None => None,
        };
        let listener = Listener::bind(&config.socket_path)?;

        started();

        #[cfg(unix)]
        let tree = {
            let (socket, listener) = tree_socket;
            TreeServer {
                task: crate::ninep::serve(listener, Arc::clone(&network_tree)),
                socket: socket.keep(),
            }
        };
        let tcp_tree = tcp_tree_listeners.map(|(listeners, token, path)| TcpTreeServer {
            task: crate::ninep::serve_tcp(listeners, network_tree, token),
            token: path.keep(),
        });
        let (open, closed) = mpsc::channel(1);
        let requests = LocalRequests {
            endpoint: endpoint.clone(),
            dialled: dialled.clone(),
            invites: Arc::clone(&invites),
            store: network,
            hardware: Arc::clone(&hardware),
            usage,
            // What this node holds to its members, shared by every task that answers a request or
            // speaks the member protocol: a ping one client asked for is what puts a link in the
            // next `noos net`.
            connections,
            member: member.clone(),
            removals: removals.clone(),
            exposed,
            accept_runs,
            services,
            names,
            dns,
            dns_serving: dns_serving.clone(),
            network_name,
            network: config.network,
            join_limit: config.join_limit,
            ping_limit: config.ping_limit,
            announce_timeout: config.announce_timeout,
            shutdown: shutdown_tx.clone(),
            _open: open,
        };

        let accept = serve_local_requests(listener, requests);

        // Last, and in the background: the node is ready before any member answers, and a
        // member that never does costs the start nothing. In no network this dials no one.
        let start_up = {
            let member = member.clone();
            let within = config.announce_timeout;
            tokio::spawn(async move { member.sync_with_members(within).await })
        };
        let sharing = resources.map(|resources| tokio::spawn(resources.share()));
        let removing = config
            .share_removals
            .then(|| tokio::spawn(removals.share()));
        let measuring = usage_handler.map(|(handler, meter)| tokio::spawn(handler.share(meter)));
        let naming = services_handler.map(|handler| tokio::spawn(handler.share()));
        let named = names_handler.map(|handler| tokio::spawn(handler.share()));
        let dnsd = tokio::spawn(dns_serving.run());
        let net_named = network_name_handler.map(|handler| tokio::spawn(handler.share()));

        Ok(Node {
            config,
            endpoint,
            lock,
            shutdown_tx,
            shutdown_rx,
            invites,
            router,
            accept,
            closed,
            start_up,
            probing,
            sharing,
            removing,
            measuring,
            naming,
            named,
            dnsd,
            net_named,
            #[cfg(unix)]
            tree: Some(tree),
            tcp_tree,
        })
    }

    /// This node's ID, which other nodes dial.
    pub fn id(&self) -> NodeId {
        NodeId::from(self.endpoint.id())
    }

    /// Where this node is dialable right now, as an [`Invite`] carries it.
    ///
    /// What the node advertises rather than what a member has stored: in
    /// [`NetworkMode::LocalOnly`] that is only reachable from the machine it runs on, and
    /// in [`NetworkMode::N0`] it gains a relay once one is picked, which is why
    /// [`Config::invite_ttl`]-aware invite issuing waits for a relay rather than using
    /// this.
    ///
    /// [`Invite`]: crate::Invite
    /// [`NetworkMode::LocalOnly`]: crate::NetworkMode::LocalOnly
    /// [`NetworkMode::N0`]: crate::NetworkMode::N0
    /// [`Config::invite_ttl`]: crate::Config::invite_ttl
    pub fn addr(&self) -> EndpointAddr {
        self.endpoint.addr()
    }

    /// Whether this node would still accept `secret` as an invite to its network.
    ///
    /// The code a node holds is in its memory and in nothing else: no request reports it,
    /// no file holds it, and it is never logged. This is therefore the only way to see the
    /// slot from outside, which is what lets a test check what an invite did to it without
    /// spending it. `join` is what accepts a code for real.
    ///
    /// A code answers `true` until something retires it: a newer invite, its
    /// [`Config::invite_ttl`] running out, a join that used it, or this node stopping.
    ///
    /// [`Config::invite_ttl`]: crate::Config::invite_ttl
    pub fn holds_invite(&self, secret: &[u8]) -> bool {
        self.invites.holds(secret)
    }

    /// A future that completes when a [`Client`](crate::Client) asks this node to shut
    /// down.
    ///
    /// This is how `noos start --foreground` wakes on a shutdown request and can then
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
    /// The socket file is removed and the lock on the data directory is released, so the
    /// next node may take this one's place. The state on disk is left in place, so a later
    /// [`spawn`](Self::spawn) with the same [`Config`] keeps the same ID and the same
    /// network. The invite this node might still have accepted goes with it: a code lives
    /// only in this run's memory.
    pub async fn shutdown(self) -> Result<()> {
        self.shutdown_then(|| ()).await
    }

    /// [`shutdown`](Self::shutdown) this node, calling `stopped` once it has shut down: it
    /// answers no one, on its socket, its file tree or to other nodes, but still holds the
    /// lock on its data directory.
    ///
    /// So `stopped` has returned before the next node can start in this directory, and before
    /// `noos stop`, which waits for the lock, returns. The CLI writes the `stopped` line of
    /// `node.log` there.
    pub async fn shutdown_then(mut self, stopped: impl FnOnce()) -> Result<()> {
        // Wake anything waiting on shutdown_requested, and stop the local socket
        // server from accepting another request.
        let _ = self.shutdown_tx.send(true);
        self.accept.abort();
        self.start_up.abort();
        self.probing.0.abort();
        if let Some(sharing) = &self.sharing {
            sharing.abort();
        }
        if let Some(removing) = &self.removing {
            removing.abort();
        }
        if let Some(measuring) = &self.measuring {
            measuring.abort();
        }
        if let Some(naming) = &self.naming {
            naming.abort();
        }
        if let Some(named) = &self.named {
            named.abort();
        }
        self.dnsd.abort();
        if let Some(net_named) = &self.net_named {
            net_named.abort();
        }

        // Every connection from a command closes with the task answering it, which ends on
        // the flag above. A Windows pipe is there until its last handle closes, and the next
        // node in this directory has to be able to create it, so the lock goes only after.
        // An aborted task is only dropped once it has been told, which is what awaiting it is.
        let _ = (&mut self.accept).await;
        let _ = timeout(CLOSE_WAIT, self.closed.recv()).await;

        // Stop answering dials and let the protocol handlers finish: the router closes
        // the endpoint as part of its shutdown. A failed shutdown here means a handler
        // panicked in the accept loop, which is not something this node can recover
        // from, and everything below cleans up regardless.
        //
        // Closing the endpoint closes its connections and stops it answering dials. Both
        // wait for connections to confirm the close, so both share one cap: see
        // [`CLOSE_WAIT`]. Running out of it only skips waiting on nodes that are gone.
        let _ = timeout(CLOSE_WAIT, async {
            let _ = self.router.shutdown().await;
            self.endpoint.close().await;
        })
        .await;

        // Like the socket, the tree's goes before the lock does, and its token with it.
        #[cfg(unix)]
        drop(self.tree.take());
        drop(self.tcp_tree.take());
        // A socket file that can't be removed is left for the next node to clear, as one a
        // killed node leaves: this node has stopped all the same.
        let removed = local::remove(&self.config.socket_path);
        stopped();
        removed?;
        self.lock.release()?;

        Ok(())
    }
}

/// Everything a local request is answered with, beyond the connection it came in on.
///
/// Built once per node and cloned into every request-answering task, because the requests have
/// to share it. Two commands run at the same moment and must not disagree about anything:
///
/// - `store` is the network record, read from [`Config::network_path`](crate::Config::network_path)
///   at [`spawn`](Self::spawn): every request that reports or changes membership goes through it,
///   so the record outlives any one connection and no request opens the file itself.
/// - `invites` is the one code this node may still accept, so that a join over iroh and an
///   `noos invite` over the socket are decisions about the same code.
/// - `connections` is the other kind of state the requests share, and the one that is not on disk:
///   not who this node trusts, but which members it currently holds a connection to. The ping one
///   client asked for has to be visible in the `noos net` another one asks for.
/// - `join_limit` and `ping_limit` are this node's own allowances, applied where the dialling
///   happens rather than left to whoever sent the request.
#[derive(Clone)]
struct LocalRequests {
    /// The members [`endpoint`](Self::endpoint) has dialled: see [`key_exchange::connect`].
    dialled: Dialled,
    /// This node, which is what dials members and what a request reports as the node ID.
    endpoint: Endpoint,
    invites: Arc<InviteSlot>,
    store: Arc<NetworkStore>,
    /// This node's hardware and what each member gave it.
    hardware: Arc<HardwareStore>,
    /// This node's usage and what each member last gave it.
    usage: Arc<UsageStore>,
    connections: Connections,
    member: remote::MemberHandler,
    /// What removes a member, and tells the others.
    removals: RemovalsHandler,
    /// The sockets this node offers its members, by name.
    exposed: Arc<ExposedStore>,
    /// The members that may run commands on this node.
    accept_runs: Arc<AcceptRuns>,
    /// The names each member gave, and what tells the sharing that this node's changed.
    services: Arc<ServicesStore>,
    /// This node's name, and what each member last gave it.
    names: Arc<NamesStore>,
    /// The latest change to this node's network's name.
    network_name: Arc<NetworkNameStore>,
    /// Whether this node serves the network's services on addresses of their own, and the
    /// address each name took: see [`dns`](crate::dns).
    dns: Arc<DnsStore>,
    /// The listeners that serve the names while DNS is on, and the joins their connections make.
    dns_serving: DnsServing,
    /// How this node reaches other nodes, which decides what its own address can advertise.
    network: NetworkMode,
    join_limit: Duration,
    ping_limit: Duration,
    /// How long one member is waited for when it is told something: a join, or this node
    /// leaving.
    announce_timeout: Duration,
    /// Set when a request asks this node to stop.
    shutdown: watch::Sender<bool>,
    /// Held by every task that holds a connection from a command, through its copy of this
    /// value, and by nothing else: [`Node::shutdown`] waits for the channel to close, which is
    /// every one of those connections closed.
    _open: mpsc::Sender<()>,
}

/// Accept local requests until this node is asked to stop or its socket is gone.
///
/// Each connection is answered by its own task, so a command that has to wait for a
/// remote node cannot hold up the next command.
fn serve_local_requests(mut listener: Listener, requests: LocalRequests) -> JoinHandle<()> {
    tokio::spawn(async move {
        // A shutdown request flips this flag, and this stops serving with it: the
        // socket goes away with the listener.
        let mut stopping = requests.shutdown.subscribe();
        loop {
            tokio::select! {
                _ = stopped(&mut stopping) => break,
                accepted = listener.accept() => match accepted {
                    Ok(stream) => {
                        // Answered until the client hangs up or this node stops, whichever
                        // is first: a stopping node closes every connection it has.
                        let requests = requests.clone();
                        let mut stopping = requests.shutdown.subscribe();
                        tokio::spawn(async move {
                            tokio::select! {
                                _ = answer_local_requests(stream, requests.clone()) => (),
                                _ = stopped(&mut stopping) => (),
                            }
                        });
                    }
                    // Nothing can be accepted any more: stop serving.
                    Err(_) => break,
                },
            }
        }
    })
}

/// Answer one client's requests, until it hangs up or asks this node to stop.
async fn answer_local_requests(mut stream: ServerStream, requests: LocalRequests) {
    loop {
        let request = match frame::recv(&mut stream).await {
            Ok(Some(request)) => request,
            // The client hung up, or sent a frame that cannot be read. There is no
            // logging to report the latter with yet.
            Ok(None) | Err(_) => return,
        };

        match request {
            Request::Hello => {
                let reply = Reply::Hello {
                    node: *requests.endpoint.id().as_bytes(),
                    protocol: PROTOCOL_VERSION,
                };
                if frame::send(&mut stream, &reply).await.is_err() {
                    return;
                }
            }
            Request::Shutdown => {
                // Answer first: the client is waiting for its command to finish.
                let _ = frame::send(&mut stream, &Reply::Shutdown).await;
                let _ = requests.shutdown.send(true);
                return;
            }
            Request::Invite => {
                // The new code is in the slot from here, and the one before it is gone.
                let secret = requests.invites.issue();
                let invite = Invite::new(
                    reachable_addr(&requests.endpoint, requests.network).await,
                    secret,
                );

                if frame::send(
                    &mut stream,
                    &Reply::Invite {
                        ticket: invite.to_string(),
                    },
                )
                .await
                .is_err()
                {
                    return;
                }
            }
            Request::Network => {
                // Straight from the record this node read at startup: no other node is
                // asked, and nothing is dialled to answer. What each member is reachable on is
                // not in that record, so it comes from what this node's own dials saw.
                let report = requests.store.network();
                let reply = Reply::Network {
                    network: report.network.map(|id| *id.as_bytes()),
                    members: report
                        .members
                        .iter()
                        .map(|member| ReportedMember {
                            node: *EndpointId::from(member.node).as_bytes(),
                            route: requests.connections.route(member.node),
                        })
                        .collect(),
                };

                if frame::send(&mut stream, &reply).await.is_err() {
                    return;
                }
            }
            Request::Join { secret, inviter } => {
                // This is the one request that dials another node, and it is the node that
                // waits for it: a command on the socket is not the connection to the
                // inviter, and there is nothing to cancel if the command gives up. So the
                // node sets its own limit on the join here, and answers with what ran out of
                // it, which is how a person running `noos join` is told the join ended
                // rather than left to wonder what their node is still doing.
                let budget = JoinBudget::start(requests.join_limit);

                // Getting an address the inviter can dial is part of the join, not a step
                // before it: in NetworkMode::N0 it waits for a relay, and a join that cannot
                // make itself dialable has run out just as much as one nobody answered.
                let joined = async {
                    let joiner = timeout_at(
                        budget.deadline(),
                        reachable_addr(&requests.endpoint, requests.network),
                    )
                    .await
                    .map_err(|_expired| Failure::Timeout {
                        after: budget.limit(),
                    })?;

                    remote::offer_join(
                        &requests.endpoint,
                        &requests.store,
                        joiner,
                        &inviter,
                        &secret,
                        &budget,
                    )
                    .await
                };

                let reply = match joined.await {
                    Ok(()) => Reply::Joined,
                    Err(failure) => Reply::Failed(failure),
                };

                if frame::send(&mut stream, &reply).await.is_err() {
                    return;
                }
            }
            request @ (Request::Ping { .. } | Request::PingWithKeyExchange { .. }) => {
                // A command on protocol 10 or earlier asks with `Ping`, and reads only a `Pong`.
                let (node, with_key_exchange) = match request {
                    Request::PingWithKeyExchange { node } => (node, true),
                    Request::Ping { node } => (node, false),
                    _ => unreachable!("matched above"),
                };
                // Who to ping is settled against this node's own network first. A node ID it
                // does not list is not a member it is failing to reach, it is somebody else's
                // node, and dialling it to find that out would send traffic to a stranger on the
                // strength of nothing.
                let target = match EndpointId::from_bytes(&node) {
                    Ok(id) => NodeId::from(id),
                    Err(err) => {
                        let reply = Reply::Failed(Failure::Io {
                            message: format!("that is not a node id: {err}"),
                        });

                        if frame::send(&mut stream, &reply).await.is_err() {
                            return;
                        }
                        continue;
                    }
                };

                let member = match requests.store.member_addr(target) {
                    Some(addr) => addr,
                    None => {
                        let reply = Reply::Failed(Failure::NotMember { node });

                        if frame::send(&mut stream, &reply).await.is_err() {
                            return;
                        }
                        continue;
                    }
                };

                // What the member is dialled on comes from the record of connections this node
                // holds: an answer that arrived is what makes a link reportable, and one that did
                // not takes it back out. Membership is nothing to do with it.
                let pong = requests
                    .member
                    .ping(&requests.endpoint, &member, requests.ping_limit)
                    .await;

                let reply = match pong {
                    Ok(pong) if with_key_exchange => Reply::PongWithKeyExchange {
                        rtt: pong.rtt,
                        route: pong.route,
                        post_quantum: pong.post_quantum,
                    },
                    Ok(pong) => Reply::Pong {
                        rtt: pong.rtt,
                        route: pong.route,
                    },
                    Err(failure) => Reply::Failed(failure),
                };

                if frame::send(&mut stream, &reply).await.is_err() {
                    return;
                }
            }
            Request::Resources => {
                // Like the network, straight from what this node holds: nothing is dialled.
                let members = requests
                    .hardware
                    .report(&requests.store)
                    .into_iter()
                    .map(|(node, hardware)| ReportedHardware {
                        node: *EndpointId::from(node).as_bytes(),
                        hardware,
                    })
                    .collect();
                // This node's own may still be being read, for a node that just started.
                let reply = Reply::Resources {
                    hardware: requests.hardware.own().await,
                    members,
                };

                if frame::send(&mut stream, &reply).await.is_err() {
                    return;
                }
            }
            Request::Usage => {
                // Like the resources, straight from what this node holds: nothing is dialled.
                let members = requests
                    .usage
                    .report(&requests.store)
                    .into_iter()
                    .map(|(node, usage)| ReportedUsage {
                        node: *EndpointId::from(node).as_bytes(),
                        usage,
                    })
                    .collect();
                let reply = Reply::Usage {
                    usage: requests.usage.own(),
                    members,
                };

                if frame::send(&mut stream, &reply).await.is_err() {
                    return;
                }
            }
            Request::Remove { node } => {
                let reply = match remove(&requests, node) {
                    Ok(()) => Reply::Removed,
                    Err(failure) => Reply::Failed(failure),
                };

                if frame::send(&mut stream, &reply).await.is_err() {
                    return;
                }
            }
            Request::Expose { name, path } => {
                let reply = match expose(&requests, &name, &path) {
                    Ok(()) => Reply::Exposed,
                    Err(failure) => Reply::Failed(failure),
                };

                if frame::send(&mut stream, &reply).await.is_err() {
                    return;
                }
            }
            Request::ExposeTcp { name, address } => {
                let reply = match expose_tcp(&requests, &name, &address) {
                    Ok(()) => Reply::Exposed,
                    Err(failure) => Reply::Failed(failure),
                };

                if frame::send(&mut stream, &reply).await.is_err() {
                    return;
                }
            }
            Request::Unexpose { name } => {
                let reply = match unexpose(&requests, &name) {
                    Ok(()) => Reply::Unexposed,
                    Err(failure) => Reply::Failed(failure),
                };

                if frame::send(&mut stream, &reply).await.is_err() {
                    return;
                }
            }
            Request::Exposed => {
                let sockets = requests
                    .exposed
                    .list()
                    .into_iter()
                    .map(|socket| ReportedSocket {
                        name: socket.name.to_string(),
                        path: crate::sockets::address_text(&socket.address),
                    })
                    .collect();

                if frame::send(&mut stream, &Reply::Sockets { sockets })
                    .await
                    .is_err()
                {
                    return;
                }
            }
            Request::Services => {
                // Like the resources, straight from what this node holds: nothing is dialled.
                let services = requests
                    .services
                    .report(&requests.store)
                    .into_iter()
                    .map(|service| ReportedService {
                        name: service.name.to_string(),
                        port: service.port,
                        nodes: service
                            .nodes
                            .into_iter()
                            .map(|node| *EndpointId::from(node).as_bytes())
                            .collect(),
                    })
                    .collect();

                if frame::send(&mut stream, &Reply::Services { services })
                    .await
                    .is_err()
                {
                    return;
                }
            }
            Request::Forward { node, name } => {
                // Joined, the connection is the socket's until either end closes, and then
                // there is nothing more to answer on it.
                let refused = match forward_to(&mut stream, &requests, node, &name).await {
                    Ok(()) => return,
                    Err(failure) => failure,
                };

                if frame::send(&mut stream, &Reply::Failed(refused))
                    .await
                    .is_err()
                {
                    return;
                }
            }
            Request::Connect { node, name } => {
                // Joined, the connection carries the command's frames until the socket's side
                // has closed, and then there is nothing more to answer on it.
                let refused = match connect_to(&mut stream, &requests, node, &name).await {
                    Ok(()) => return,
                    Err(failure) => failure,
                };

                if frame::send(&mut stream, &Reply::Failed(refused))
                    .await
                    .is_err()
                {
                    return;
                }
            }
            Request::AcceptRuns => {
                let nodes = requests
                    .accept_runs
                    .list()
                    .into_iter()
                    .map(|node| *EndpointId::from(node).as_bytes())
                    .collect();

                if frame::send(&mut stream, &Reply::AcceptedRuns { nodes })
                    .await
                    .is_err()
                {
                    return;
                }
            }
            Request::AcceptRunsAdd { node } => {
                let reply = match accept_runs_add(&requests, node) {
                    Ok(()) => Reply::AcceptRunsChanged,
                    Err(failure) => Reply::Failed(failure),
                };

                if frame::send(&mut stream, &reply).await.is_err() {
                    return;
                }
            }
            Request::AcceptRunsRemove { node } => {
                let reply = match accept_runs_remove(&requests, node) {
                    Ok(()) => Reply::AcceptRunsChanged,
                    Err(failure) => Reply::Failed(failure),
                };

                if frame::send(&mut stream, &reply).await.is_err() {
                    return;
                }
            }
            Request::Run { node, command } => {
                // Running, the connection is the run's until it ends, and then there is nothing
                // more to answer on it.
                let refused = match run_on(&mut stream, &requests, node, command).await {
                    Ok(()) => return,
                    Err(failure) => failure,
                };

                if frame::send(&mut stream, &Reply::Failed(refused))
                    .await
                    .is_err()
                {
                    return;
                }
            }
            Request::RunHere {
                node,
                command,
                ignore,
            } => {
                // As for a run, the connection is the run's once it is answered.
                let refused = match run_here_on(&mut stream, &requests, node, command, ignore).await
                {
                    Ok(()) => return,
                    Err(failure) => failure,
                };

                if frame::send(&mut stream, &Reply::Failed(refused))
                    .await
                    .is_err()
                {
                    return;
                }
            }
            Request::Names => {
                // Like the services, straight from what this node holds: nothing is dialled.
                let this = NodeId::from(requests.endpoint.id());
                let nodes = requests
                    .names
                    .report(&requests.store, this)
                    .into_iter()
                    .map(|named| ReportedNode {
                        node: *EndpointId::from(named.node).as_bytes(),
                        name: named.name.to_string(),
                    })
                    .collect();

                if frame::send(&mut stream, &Reply::Names { nodes })
                    .await
                    .is_err()
                {
                    return;
                }
            }
            Request::SetName { name } => {
                let parsed = match name.as_deref() {
                    Some(text) => text.parse::<crate::NodeName>().map(Some),
                    None => Ok(None),
                };
                let name = match parsed {
                    Ok(name) => name,
                    Err(err) => {
                        let reply = Reply::Failed(io_failure(err));

                        if frame::send(&mut stream, &reply).await.is_err() {
                            return;
                        }
                        continue;
                    }
                };

                let reply = match requests.names.set(name) {
                    Ok(()) => Reply::NameSet,
                    Err(err) => Reply::Failed(io_failure(err)),
                };

                if frame::send(&mut stream, &reply).await.is_err() {
                    return;
                }
            }
            Request::Dns => {
                // Like the services, straight from what this node holds: nothing is dialled.
                // Refreshed first, so a name this node learned since the last round already
                // has its address.
                requests.dns_serving.refresh().await;
                let dns = requests.dns_serving.report();
                let reply = Reply::Dns {
                    on: dns.on,
                    services: dns
                        .services
                        .into_iter()
                        .map(|service| ReportedDnsService {
                            name: service.name.to_string(),
                            address: service.address.octets(),
                            port: service.port,
                            listening: service.listening,
                        })
                        .collect(),
                };

                if frame::send(&mut stream, &reply).await.is_err() {
                    return;
                }
            }
            Request::SetDns { on } => {
                let reply = match requests.dns.set_on(on) {
                    Ok(()) => Reply::DnsSet,
                    Err(err) => Reply::Failed(io_failure(err)),
                };

                if frame::send(&mut stream, &reply).await.is_err() {
                    return;
                }
            }
            Request::NetworkName => {
                // Like the network, straight from what this node holds: nothing is dialled.
                let reply = match requests.network_name.current() {
                    Ok(name) => Reply::NetworkName {
                        name: name.map(|name| name.to_string()),
                    },
                    Err(Error::NotInNetwork) => Reply::Failed(Failure::NotInNetwork),
                    Err(err) => Reply::Failed(io_failure(err)),
                };

                if frame::send(&mut stream, &reply).await.is_err() {
                    return;
                }
            }
            Request::SetNetworkName { name } => {
                let parsed = match name.as_deref() {
                    Some(text) => text.parse::<crate::NetworkName>().map(Some),
                    None => Ok(None),
                };
                let name = match parsed {
                    Ok(name) => name,
                    Err(err) => {
                        let reply = Reply::Failed(io_failure(err));

                        if frame::send(&mut stream, &reply).await.is_err() {
                            return;
                        }
                        continue;
                    }
                };

                let reply = match requests.network_name.set(name) {
                    Ok(()) => Reply::NetworkNameSet,
                    Err(SetFailed::NotInNetwork) => Reply::Failed(Failure::NotInNetwork),
                    Err(SetFailed::Unsaved(failed)) => Reply::Failed(name_unsaved(*failed)),
                    Err(SetFailed::Unfinished(err)) => Reply::Failed(name_unfinished(*err)),
                };

                if frame::send(&mut stream, &reply).await.is_err() {
                    return;
                }
            }
            Request::Leave => {
                let reply = match leave(&requests).await {
                    Ok(()) => Reply::Left,
                    Err(failure) => Reply::Failed(failure),
                };

                if frame::send(&mut stream, &reply).await.is_err() {
                    return;
                }
            }
        }
    }
}

/// Leave this node's network: forget it in what is saved, tell every member it can reach, then
/// forget it in memory too and hang up on every member.
///
/// The order is the point. Everything saved changes first, and together, so a leave that fails
/// does so before anyone is told, changing nothing, and says to try again: the network's name is
/// staged out of the way, the step a file another process holds open makes fail, then the record
/// is saved without the network, with the leave stamped, and the name put back should that fail
/// ([`NetworkNameStore::commit_leave`]). From there the node has left, even should it stop
/// halfway. The members are told while this node still holds the network in memory, because a
/// member connection starts with a hello for it. Telling is best effort, in parallel, each member
/// within the announcement limit: leaving needs nobody, and a member that missed it learns it
/// from a member that heard it, or from this node's "not in your network" when it dials this
/// node. Hanging up is what makes a member that still holds a connection to this node dial it
/// again.
async fn leave(requests: &LocalRequests) -> Result<(), Failure> {
    if requests.store.network_id().is_none() {
        return Err(Failure::NotInNetwork);
    }
    let committed = match requests.network_name.commit_leave() {
        Ok(committed) => committed,
        Err(LeaveFailed::NotInNetwork) => return Err(Failure::NotInNetwork),
        Err(LeaveFailed::Failed(failed)) => return Err(leave_failure(*failed)),
    };

    // The code is for this network, and from here this node is leaving it: one used after
    // the leave would start a new network around this node with whoever holds it.
    requests.invites.retire();

    requests
        .member
        .leave(
            &requests.endpoint,
            &committed.members,
            &committed.left,
            requests.announce_timeout,
        )
        .await;

    requests.store.finish_leave();
    // The name belongs to the network this node left: the new one it joins has its own or none.
    requests.network_name.finish_leave();
    requests.connections.forget_all();
    // What the members gave was theirs to give as members of the network this node left.
    requests.hardware.forget_all();
    requests.usage.forget_all();
    requests.services.forget_all();
    requests.names.forget_received();

    match committed.unrestored {
        Some(errors) => {
            let (err, restore) = *errors;
            Err(record_not_restored(err, restore))
        }
        None => Ok(()),
    }
}

/// A leave that couldn't save what it had to, and undid what it did before it told anyone: it
/// changed nothing, unless undoing failed too, which a line for each says.
fn leave_failure(failed: Failed) -> Failure {
    let Failed { err, leftovers } = failed;
    let message = if leftovers.is_empty() {
        format!(
            "could not leave the network: {err}. Nothing changed: this node is still in its \
             network, and no member was told; fix that and run `noos leave` again"
        )
    } else {
        format!(
            "could not leave the network: {err}. This node is still in its network, and no \
             member was told; fix that and run `noos leave` again{}",
            lines(&leftovers)
        )
    };
    Failure::Io { message }
}

/// A leave whose record replaced the old one before saving it failed, `err`, and whose old record
/// couldn't be put back, `restore`: the record is saved without the network, so the leave went on.
fn record_not_restored(err: Error, restore: Failed) -> Failure {
    Failure::Io {
        message: format!(
            "could not leave the network: {err}\nnoos: could not put the network record back: \
             {}. This node has left its network all the same, and its members were told{}",
            restore.err,
            lines(&restore.leftovers)
        ),
    }
}

/// A change to the network's name that couldn't be saved, and left the name as it was: nothing
/// else changed, unless undoing what came before failed too, which a line for each says.
fn name_unsaved(failed: Failed) -> Failure {
    Failure::Io {
        message: format!(
            "could not save the network's name: {}. The network's name is unchanged; fix that \
             and run `noos net name` again{}",
            failed.err,
            lines(&failed.leftovers)
        ),
    }
}

/// A change to the network's name whose save failed, `err`, after it replaced the old name: the
/// name is changed all the same, and saving it again makes sure it is kept.
fn name_unfinished(err: Error) -> Failure {
    Failure::Io {
        message: format!(
            "could not finish saving the network's name: {err}. The name is changed all the \
             same, and members learn it; run the same `noos net name` again to save it again"
        ),
    }
}

/// `leftovers` as error lines of their own, after the one they follow.
fn lines(leftovers: &[String]) -> String {
    leftovers
        .iter()
        .map(|line| format!("\nnoos: {line}"))
        .collect()
}

/// Remove `node` from this node's network: refused in no network, for this node itself, and for
/// a node this node doesn't list, in that order. The other members are told afterwards, in the
/// background: see [`removals`](crate::removals).
fn remove(requests: &LocalRequests, node: [u8; 32]) -> Result<(), Failure> {
    let target = EndpointId::from_bytes(&node)
        .map(NodeId::from)
        .map_err(|err| Failure::Io {
            message: format!("that is not a node id: {err}"),
        })?;

    match requests.removals.remove(target).map_err(io_failure)? {
        Removal::Removed => Ok(()),
        Removal::NotInNetwork => Err(Failure::NotInNetwork),
        Removal::Itself => Err(Failure::RemoveSelf),
        Removal::NotMember => Err(Failure::NotMember { node }),
    }
}

/// Offer the socket at `path` as `name`, unless the path is inside the data folder.
fn expose(requests: &LocalRequests, name: &str, path: &str) -> Result<(), Failure> {
    let name: SocketName = name.parse().map_err(io_failure)?;

    match requests
        .exposed
        .expose(name, Path::new(path))
        .map_err(io_failure)?
    {
        Exposing::Exposed => {
            requests.services.changed();
            Ok(())
        }
        Exposing::InsideDataDir(path) => Err(Failure::InsideDataDir {
            path: path.to_string_lossy().into_owned(),
        }),
    }
}

/// Offer the TCP address `address`, `tcp:<HOST>:<PORT>`, as `name`.
fn expose_tcp(requests: &LocalRequests, name: &str, address: &str) -> Result<(), Failure> {
    let name: SocketName = name.parse().map_err(io_failure)?;
    let address = address.parse().map_err(io_failure)?;

    requests
        .exposed
        .expose_tcp(name, address)
        .map_err(io_failure)?;
    requests.services.changed();
    Ok(())
}

/// Stop offering `name`, refused when it isn't offered.
fn unexpose(requests: &LocalRequests, name: &str) -> Result<(), Failure> {
    let not_exposed = || Failure::NotExposed {
        name: name.to_owned(),
    };
    let name: SocketName = name.parse().map_err(|_| not_exposed())?;

    if requests.exposed.unexpose(&name).map_err(io_failure)? {
        requests.services.changed();
        Ok(())
    } else {
        Err(not_exposed())
    }
}

/// Join `stream` to a new connection to the socket `node` exposes as `name`, answering
/// [`Reply::Forwarding`] first, and carry the bytes until either end closes. The failure, without
/// having answered, when it can't: see [`crate::forward`].
///
/// This node's own socket is connected to here; another node's is reached through
/// `noos/forward/1`, and only for a member of this node's network.
async fn forward_to(
    stream: &mut ServerStream,
    requests: &LocalRequests,
    node: [u8; 32],
    name: &str,
) -> Result<(), Failure> {
    match join_target(requests, node, name, FORWARD_ALPN).await? {
        Joined::Own(socket) => {
            if frame::send(stream, &Reply::Forwarding).await.is_ok() {
                crate::forward::join_streams(stream, socket).await;
            }
        }
        Joined::Member {
            connection,
            send,
            recv,
        } => {
            if frame::send(stream, &Reply::Forwarding).await.is_ok() {
                crate::forward::carry(&connection, stream, send, recv).await;
            }
            connection.close(0u32.into(), b"done");
        }
    }
    Ok(())
}

/// Join `stream`, a `noos connect` command's connection, to a new connection to the socket `node`
/// exposes as `name`, answering [`Reply::Forwarding`] first, and carry the command's frames until
/// the socket's side has closed. The failure, without having answered, when it can't: see
/// [`crate::forward`].
///
/// This node's own socket is connected to here; another node's is reached through
/// `noos/forward/2`, and only for a member of this node's network.
async fn connect_to(
    stream: &mut ServerStream,
    requests: &LocalRequests,
    node: [u8; 32],
    name: &str,
) -> Result<(), Failure> {
    match join_target(requests, node, name, CONNECT_ALPN).await? {
        Joined::Own(socket) => {
            let (source, sink) = tokio::io::split(socket);
            if frame::send(stream, &Reply::Forwarding).await.is_ok() {
                crate::forward::carry_connect(stream, source, sink).await;
            }
        }
        Joined::Member {
            connection,
            send,
            recv,
        } => {
            if frame::send(stream, &Reply::Forwarding).await.is_ok() {
                crate::forward::carry_connect(stream, recv, send).await;
            }
            connection.close(0u32.into(), b"done");
        }
    }
    Ok(())
}

/// What `noos forward` and `noos connect` join a connection to: this node's own exposed socket,
/// or a member's, opened on `alpn`.
enum Joined {
    /// This node's own socket.
    Own(Box<dyn Duplex>),
    /// A member's socket, on the connection and the stream on it.
    Member {
        connection: Connection,
        send: SendStream,
        recv: RecvStream,
    },
}

/// The connection `node` exposes `name` on, for `noos forward` or `noos connect`: this node's own
/// socket when it is this node, and otherwise a member's, reached on `alpn` and only for a member
/// of this node's network. The failure when it can't be made.
async fn join_target(
    requests: &LocalRequests,
    node: [u8; 32],
    name: &str,
    alpn: &[u8],
) -> Result<Joined, Failure> {
    use crate::sockets::Refusal;

    let target = EndpointId::from_bytes(&node)
        .map(NodeId::from)
        .map_err(|err| Failure::Io {
            message: format!("that is not a node id: {err}"),
        })?;

    if target == NodeId::from(requests.endpoint.id()) {
        let socket = requests
            .exposed
            .connect(name)
            .await
            .map_err(|refusal| match refusal {
                Refusal::NotExposed => Failure::DoesNotExpose {
                    node,
                    name: name.to_owned(),
                },
                Refusal::CouldNotConnect => Failure::CouldNotConnect {
                    node,
                    name: name.to_owned(),
                },
            })?;
        return Ok(Joined::Own(socket));
    }

    let network = requests.store.network_id().ok_or(Failure::NotInNetwork)?;
    let member = requests
        .store
        .member_addr(target)
        .ok_or(Failure::NotMember { node })?;

    let (connection, send, recv) = crate::forward::open(
        &requests.endpoint,
        &requests.dialled,
        &requests.member,
        &member,
        network,
        name,
        requests.ping_limit,
        alpn,
    )
    .await?;
    Ok(Joined::Member {
        connection,
        send,
        recv,
    })
}

/// The node ID `node` is the bytes of, or the failure of one that isn't.
fn node_from(node: [u8; 32]) -> Result<NodeId, Failure> {
    EndpointId::from_bytes(&node)
        .map(NodeId::from)
        .map_err(|err| Failure::Io {
            message: format!("that is not a node id: {err}"),
        })
}

/// Let `node` run commands on this node, refused for a node that isn't a member.
fn accept_runs_add(requests: &LocalRequests, node: [u8; 32]) -> Result<(), Failure> {
    let target = node_from(node)?;

    match requests
        .accept_runs
        .add(&requests.store, target)
        .map_err(io_failure)?
    {
        Adding::Added => Ok(()),
        Adding::NotMember => Err(Failure::NotMember { node }),
    }
}

/// Stop letting `node` run commands on this node, refused for a node that isn't allowed to.
fn accept_runs_remove(requests: &LocalRequests, node: [u8; 32]) -> Result<(), Failure> {
    let target = node_from(node)?;

    if requests.accept_runs.remove(target).map_err(io_failure)? {
        Ok(())
    } else {
        Err(Failure::NotAllowedToRun { node })
    }
}

/// Run `command` on the member `node`, answering [`Reply::Running`] once it runs, and carry the
/// run until it ends or either end closes. The failure, without having answered, when it can't:
/// see [`crate::run`].
///
/// Refused in no network, and for a node this node doesn't list, before anyone is dialled: this
/// node itself among them, as it is no member of its own network.
async fn run_on(
    stream: &mut ServerStream,
    requests: &LocalRequests,
    node: [u8; 32],
    command: Vec<Vec<u8>>,
) -> Result<(), Failure> {
    let target = node_from(node)?;
    let network = requests.store.network_id().ok_or(Failure::NotInNetwork)?;
    let member = requests
        .store
        .member_addr(target)
        .ok_or(Failure::NotMember { node })?;

    let (connection, send, recv) = crate::run::open(
        &requests.endpoint,
        &requests.dialled,
        &requests.member,
        &member,
        network,
        command,
        None,
        requests.ping_limit,
    )
    .await?;
    if frame::send(stream, &Reply::Running).await.is_ok() {
        crate::run::carry(stream, connection, send, recv).await;
    } else {
        // Whoever asked is gone, which stops the command.
        connection.close(0u32.into(), b"stopped");
    }

    Ok(())
}

/// Run `command` on the member `node` in a copy of the folder the command that asked sends, made
/// with the `.noosignore` `ignore`: answer [`Reply::SendCopy`] once the member takes it, pass the
/// copy on, answer [`Reply::RunningHere`] once the command runs, and carry the run as
/// [`run_on`] does. The failure, without having answered it, when it can't: see [`crate::run`].
async fn run_here_on(
    stream: &mut ServerStream,
    requests: &LocalRequests,
    node: [u8; 32],
    command: Vec<Vec<u8>>,
    ignore: Vec<u8>,
) -> Result<(), Failure> {
    let target = node_from(node)?;
    let network = requests.store.network_id().ok_or(Failure::NotInNetwork)?;
    let member = requests
        .store
        .member_addr(target)
        .ok_or(Failure::NotMember { node })?;

    let (connection, mut send, mut recv) = crate::run::open(
        &requests.endpoint,
        &requests.dialled,
        &requests.member,
        &member,
        network,
        command,
        Some(ignore),
        requests.ping_limit,
    )
    .await?;
    if frame::send(stream, &Reply::SendCopy).await.is_err() {
        connection.close(0u32.into(), b"stopped");
        return Ok(());
    }
    let run = match crate::run::relay_copy(stream, &connection, &mut send, &mut recv, node).await {
        Ok(run) => run,
        Err(Some(failure)) => return Err(failure),
        Err(None) => return Ok(()),
    };
    if frame::send(stream, &Reply::RunningHere { run })
        .await
        .is_ok()
    {
        crate::run::carry(stream, connection, send, recv).await;
    } else {
        // Whoever asked is gone, which stops the command.
        connection.close(0u32.into(), b"stopped");
    }

    Ok(())
}

/// A failure with no shape of its own, as the message it would print.
fn io_failure(err: Error) -> Failure {
    Failure::Io {
        message: err.to_string(),
    }
}

/// How another node dials this one, as the address an invite carries.
async fn reachable_addr(endpoint: &Endpoint, network: NetworkMode) -> EndpointAddr {
    match network {
        // This mode has no relays at all, so the direct addresses the endpoint has from
        // the moment it is bound are the only thing an invite can carry, and there is
        // nothing to wait for.
        NetworkMode::LocalOnly => endpoint.addr(),
        NetworkMode::N0 => {
            // A relay is what makes this node dialable from outside its own network, but
            // picking one takes a round trip to n0's servers, so it is waited for only up
            // to [`RELAY_WAIT`]. Past that the invite carries the direct addresses it has
            // now, which is often enough, and never late.
            let _ = timeout(RELAY_WAIT, endpoint.online()).await;
            endpoint.addr()
        }
    }
}

/// Resolve once this node is stopping, or has stopped without saying so.
async fn stopped(stopping: &mut watch::Receiver<bool>) {
    // It may already be stopping: a `changed()` from here would then wait forever.
    if *stopping.borrow_and_update() {
        return;
    }
    // An error means the sender is gone, which is a node that is going away.
    let _ = stopping.changed().await;
}

/// Bind this node's iroh endpoint with its stored key.
async fn bind_endpoint(config: &Config, secret_key: SecretKey) -> Result<(Endpoint, Dialled)> {
    let builder = match config.network {
        NetworkMode::N0 => Endpoint::builder(presets::N0),
        // No relays and no address lookup, and no router probing either: a node that
        // only ever dials addresses it already knows has no use for a port mapping,
        // and the UPnP discovery it asks for is multicast traffic on the LAN.
        NetworkMode::LocalOnly => {
            Endpoint::builder(presets::Minimal).portmapper_config(PortmapperConfig::Disabled)
        }
    };

    // A port of its own, on IPv4 only, so that a node a test restarts comes back on the
    // addresses its members hold for it.
    let builder = match config.bind_port {
        None => builder,
        Some(port) => builder
            .clear_ip_transports()
            .bind_addr((std::net::Ipv4Addr::UNSPECIFIED, port))
            .map_err(|err| {
                Error::Io(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("port {port} cannot be bound: {err}"),
                ))
            })?,
    };

    // The key exchange of every connection this node makes or takes, set once here: see
    // [`key_exchange`]. A node standing in for a release without one of the protocols is
    // standing in for one from before 0.1.15, and so without X25519MLKEM768 too.
    let post_quantum = config.post_quantum
        && config.share_hardware
        && config.share_removals
        && config.share_usage
        && config.share_sockets;
    let builder = builder.crypto_provider(key_exchange::provider(post_quantum));
    let dialled = Dialled::default();
    let builder = builder.hooks(dialled.clone());
    let builder = match &config.key_exchange_log {
        None => builder,
        Some(path) => builder.hooks(KeyExchangeLog::new(path.clone())),
    };

    builder
        .secret_key(secret_key)
        // No ALPNs here: [`Router::spawn`] sets the endpoint's list from the protocols it
        // registers, and naming them in both places is how the two would drift.
        .bind()
        .await
        .map(|endpoint| (endpoint, dialled))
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

    let mut file = fs::create_private_file(path)?;
    file.write_all(&secret_key.to_bytes())?;

    Ok(secret_key)
}
