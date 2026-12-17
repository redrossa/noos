//! What the node does to serve the network's services on addresses of their own: the choice and
//! the addresses it keeps, and the listeners it runs while DNS is on. See the [`dns`](crate::dns)
//! module for what and why.
//!
//! [`DnsStore`] keeps what the `dns` module says is kept, at [`Config::dns_path`]:
//! whether DNS is on, and the address each name the node has learned took. It is written the way
//! the other stores are, a private temp file, synced, renamed over the old one, and a file this
//! build can't read is a node that has kept nothing: names take addresses anew.
//!
//! [`DnsServing`] is the listener side. Every [`TICK`] it, and whenever a command asks for the
//! DNS state, it:
//!
//! - gives every name [`ServicesStore::report`] lists that has no address yet the lowest address
//!   from [`Config::dns_addresses`](crate::Config::dns_addresses) up that no other name has;
//! - while DNS is on, listens on `<ADDRESS>:<PORT>` for each name listed with a port, and stops
//!   listening on the rest. A listener it can't bind is tried again the next time round, until
//!   it can, and an accept error on a listener ends its loop, which lets the next round bind
//!   again, with the name showing `not listening` until it does. Connections already open are on
//!   tasks of their own, so they stay open when a listener stops.
//!
//! Each connection to a listener is joined to the socket the name is exposed at, as
//! [`noos forward <NAME>`](crate::Client::forward) joins one: this node's own socket directly,
//! a member's through `noos/forward/1`. A connection no node accepts is closed without any bytes.

use std::{
    collections::BTreeMap,
    io::Write,
    net::Ipv4Addr,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use iroh::Endpoint;
use serde::{Deserialize, Serialize};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::watch,
    time::timeout,
};

use crate::{
    Dns, DnsService, Error, NodeId, Result, SocketName,
    forward::{self, FORWARD_ALPN},
    fs,
    key_exchange::Dialled,
    network_store::NetworkStore,
    remote,
    services::ServicesStore,
    sockets::ExposedStore,
};

/// The last address a name may take: the end of the range DNS addresses count in,
/// `127.77.255.254`. A first address above it leaves the range empty, and names learn no more
/// addresses once every address in it is taken.
const LAST_ADDRESS: u32 = 0x7f_4d_ff_fe;

/// What marks one listener's entry in the serving map, so the loop of an old listener never
/// removes a newer one's.
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// How often a node looks for names to give addresses to, and for listeners to start or stop.
const TICK: Duration = Duration::from_secs(1);

/// How long one attempt to listen on an address and port may take: a bind on a loopback address
/// is instant, so this is only there for a system that stalls.
const BIND_LIMIT: Duration = Duration::from_secs(1);

/// The shape of [`Config::dns_path`](crate::Config::dns_path).
const FILE_VERSION: u32 = 1;

/// The file.
#[derive(Serialize, Deserialize)]
struct StoredFile {
    version: u32,
    on: bool,
    assigned: Vec<StoredAssignment>,
}

/// One name's address as the file holds it.
#[derive(Serialize, Deserialize)]
struct StoredAssignment {
    name: String,
    address: u32,
}

/// What is kept: whether DNS is on, and each name with the address it took.
#[derive(Debug, Clone, Default)]
struct Kept {
    on: bool,
    assigned: BTreeMap<SocketName, u32>,
}

/// Whether this node serves the network's services on addresses of their own, and the address
/// each name it has learned took. See [the module](self).
#[derive(Debug)]
pub(crate) struct DnsStore {
    /// `<data_dir>/dns.json`.
    path: PathBuf,
    /// The address the names count up from: [`Config::dns_addresses`](crate::Config::dns_addresses).
    first: u32,
    kept: Mutex<Kept>,
}

impl DnsStore {
    /// What `path` kept, counting addresses up from `first`.
    ///
    /// No file is DNS off and no name given an address. A file this build can't read is the
    /// same: names take addresses anew, and the lowest a name takes may be one another name
    /// had, which a name that connects again shows.
    pub(crate) fn open(path: PathBuf, first: Ipv4Addr) -> DnsStore {
        let _ = fs::remove_if_present(&temp_path(&path));
        let kept = read_file(&path).unwrap_or_default();
        DnsStore {
            path,
            first: u32::from(first),
            kept: Mutex::new(kept),
        }
    }

    /// Whether DNS is on.
    pub(crate) fn on(&self) -> bool {
        self.lock().on
    }

    /// Turn DNS on, with `true`, or off, with `false`, as it may be already.
    pub(crate) fn set_on(&self, on: bool) -> Result<()> {
        let mut kept = self.lock();
        if kept.on == on {
            return Ok(());
        }
        kept.on = on;
        let changed = kept.clone();
        write_file(&self.path, &changed)
    }

    /// Give each name in `names`, in its order, the lowest address no other name has, in the
    /// order the node first learns them: a name keeps its address for good, whether DNS is on
    /// or not and whether it has a port or not.
    pub(crate) fn assign(&self, names: &[SocketName]) -> Result<()> {
        let mut kept = self.lock();
        let mut changed = kept.clone();
        let mut given = false;
        let mut taken: Vec<u32> = changed.assigned.values().copied().collect();
        for name in names {
            if changed.assigned.contains_key(name) {
                continue;
            }
            let mut address = self.first;
            while taken.contains(&address) {
                address = match address.checked_add(1) {
                    Some(next) if next <= LAST_ADDRESS => next,
                    // Every address in the range is taken: nothing more to give.
                    _ => break,
                };
            }
            if address > LAST_ADDRESS || taken.contains(&address) {
                continue;
            }
            changed.assigned.insert(name.clone(), address);
            taken.push(address);
            given = true;
        }
        if !given {
            return Ok(());
        }
        let written = write_file(&self.path, &changed);
        *kept = changed;
        written
    }

    /// The address `name` took, or `None` when it has no address yet.
    pub(crate) fn address(&self, name: &SocketName) -> Option<Ipv4Addr> {
        self.lock().assigned.get(name).copied().map(Ipv4Addr::from)
    }

    fn lock(&self) -> MutexGuard<'_, Kept> {
        self.kept.lock().expect("dns store lock")
    }
}

/// One name being served: where, and what stops the listener when the name goes.
#[derive(Debug)]
struct Served {
    address: Ipv4Addr,
    port: u16,
    /// Sent, or dropped, to stop the listener's accept loop, which takes it from there.
    stop: watch::Sender<bool>,
    /// What marks this entry as this listener's, so the loop of an old listener never removes a
    /// newer one's.
    id: u64,
}

/// The listeners the node runs while DNS is on, by name.
#[derive(Debug, Default)]
struct Serving(BTreeMap<SocketName, Served>);

/// The listeners this node runs while DNS is on, and the joins each of their connections makes.
/// See [the module](self).
#[derive(Clone)]
pub(crate) struct DnsServing {
    store: Arc<DnsStore>,
    services: Arc<ServicesStore>,
    exposed: Arc<ExposedStore>,
    network: Arc<NetworkStore>,
    endpoint: Endpoint,
    dialled: Dialled,
    member: remote::MemberHandler,
    /// This node, whose own exposed sockets are connected to directly.
    this: NodeId,
    /// How long one join to a member may take, as a `noos forward` one does:
    /// [`Config::ping_limit`](crate::Config::ping_limit).
    ping_limit: Duration,
    serving: Arc<Mutex<Serving>>,
}

impl DnsServing {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        store: Arc<DnsStore>,
        services: Arc<ServicesStore>,
        exposed: Arc<ExposedStore>,
        network: Arc<NetworkStore>,
        endpoint: Endpoint,
        dialled: Dialled,
        member: remote::MemberHandler,
        this: NodeId,
        ping_limit: Duration,
    ) -> DnsServing {
        DnsServing {
            store,
            services,
            exposed,
            network,
            endpoint,
            dialled,
            member,
            this,
            ping_limit,
            serving: Arc::new(Mutex::new(Serving::default())),
        }
    }

    /// Give the names no address yet one, and bring the listeners into step with what is listed
    /// while DNS is on: see [the module](self).
    pub(crate) async fn refresh(&self) {
        let wanting = self.retire_and_want();

        // One it can't bind is tried again the next round, until it can. The listening happens
        // outside the lock, so a slow bind holds up no one else; two rounds at once bind the
        // same address and port only one of them can, the other finding it taken.
        for (name, address, port) in wanting {
            let bound = timeout(BIND_LIMIT, TcpListener::bind((address, port))).await;
            let listener = match bound {
                Ok(Ok(listener)) => listener,
                _ => continue,
            };
            let (stop, stopped) = watch::channel(false);
            let id = NEXT_ID.fetch_add(1, Ordering::SeqCst);
            let me = self.clone();
            tokio::spawn(me.accept_loop(name.clone(), listener, stopped, id));
            self.serving.lock().expect("dns serving lock").0.insert(
                name,
                Served {
                    address,
                    port,
                    stop,
                    id,
                },
            );
        }
    }

    /// Give every name the report lists the address it took, stop the listeners of the names
    /// no longer listed, or of DNS off, and say which names listed have no listener yet.
    fn retire_and_want(&self) -> Vec<(SocketName, Ipv4Addr, u16)> {
        let report = self.services.report(&self.network);

        // The names with no address yet, in the order the node first learned them: for this
        // node's own, the time it exposed them at, which the file says; for a member's, when
        // it was learned, which no file says, so they come before names exposed after they
        // were. Names several learn at once take their addresses in this order.
        let exposed: BTreeMap<SocketName, u64> = self.exposed.times().0.into_iter().collect();
        let mut fresh: Vec<(u64, SocketName)> = report
            .iter()
            .map(|service| service.name.clone())
            .filter(|name| self.store.address(name).is_none())
            .map(|name| {
                let at = exposed.get(&name).copied().unwrap_or(0);
                (at, name)
            })
            .collect();
        fresh.sort();
        // Best effort: a name that can't be kept given an address waits for the next round.
        let _ = self
            .store
            .assign(&fresh.into_iter().map(|(_, name)| name).collect::<Vec<_>>());

        let mut desired: BTreeMap<SocketName, (Ipv4Addr, u16)> = BTreeMap::new();
        if self.store.on() {
            for service in &report {
                if let Some(port) = service.port
                    && let Some(address) = self.store.address(&service.name)
                {
                    desired.insert(service.name.clone(), (address, port));
                }
            }
        }

        let mut serving = self.serving.lock().expect("dns serving lock");
        // Names no longer listed, or DNS off: stop their listeners. Connections already open
        // are on tasks of their own and stay open.
        serving.0.retain(|name, served| {
            let kept = desired
                .get(name)
                .is_some_and(|(address, port)| served.address == *address && served.port == *port);
            if !kept {
                let _ = served.stop.send(true);
            }
            kept
        });
        desired
            .into_iter()
            .filter(|(name, _)| !serving.0.contains_key(name))
            .map(|(name, (address, port))| (name, address, port))
            .collect()
    }

    /// What `noos dns` shows, after a [`refresh`](Self::refresh): see [`Client::dns`](crate::Client::dns).
    ///
    /// [`Client::dns`]: crate::Client::dns
    pub(crate) fn report(&self) -> Dns {
        let on = self.store.on();
        let services = if on {
            self.services
                .report(&self.network)
                .into_iter()
                .filter_map(|service| {
                    let port = service.port?;
                    let address = self.store.address(&service.name)?;
                    let serving = self.serving.lock().expect("dns serving lock");
                    let listening = serving
                        .0
                        .get(&service.name)
                        .is_some_and(|served| served.address == address && served.port == port);
                    Some(DnsService {
                        name: service.name,
                        address,
                        port,
                        listening,
                    })
                })
                .collect()
        } else {
            Vec::new()
        };

        Dns {
            on,
            // Placeholders until #171's DNS server reports where it answers and whether it does.
            address: crate::DnsAddress::default(),
            answering: false,
            services,
        }
    }

    /// Refresh until this node is stopping, so a name is served within a second of appearing.
    pub(crate) async fn run(self) {
        loop {
            self.refresh().await;
            tokio::time::sleep(TICK).await;
        }
    }

    /// Take each connection to the listener for `name` and join it to the socket the name is
    /// exposed at, until the listener stops or an error ends the taking. When the loop ends, the
    /// name's entry in the serving map goes, if it is still this loop's, so the next round binds
    /// the name again and `noos dns` shows `not listening` until it does.
    async fn accept_loop(
        self,
        name: SocketName,
        listener: TcpListener,
        stop: watch::Receiver<bool>,
        id: u64,
    ) {
        let stopped = stopped(stop);
        tokio::pin!(stopped);
        loop {
            tokio::select! {
                () = &mut stopped => break,
                accepted = listener.accept() => match accepted {
                    Ok((stream, _)) => {
                        let me = self.clone();
                        let name = name.clone();
                        tokio::spawn(async move { me.serve(name, stream).await });
                    }
                    // An error here can be transient, such as too many open files on a busy
                    // machine: ending the loop lets the next round bind again, and the name
                    // shows `not listening` until it does.
                    Err(_) => break,
                },
            }
        }
        // The entry goes only if it is still this loop's: a later round may already have
        // replaced it for the same name.
        self.serving
            .lock()
            .expect("dns serving lock")
            .0
            .retain(|_, served| served.id != id);
    }

    /// Join one connection to the socket `name` is exposed at, as `noos forward <NAME>` joins
    /// one: this node's own socket directly, a member's through `noos/forward/1`, the members
    /// that expose it tried in the order the report lists them. A connection none accepts is
    /// closed without any bytes.
    async fn serve(&self, name: SocketName, stream: TcpStream) {
        let nodes: Vec<NodeId> = self
            .services
            .report(&self.network)
            .into_iter()
            .find(|service| service.name == name)
            .map(|service| service.nodes)
            .unwrap_or_default();

        let mut nodes = nodes.into_iter().peekable();
        let mut stream = Some(stream);
        while let Some(node) = nodes.next() {
            // Each try of its own needs a stream of its own, when another try follows: the
            // connection is cloned through its standard form, and the last try takes the one
            // as it is.
            let attempt = if nodes.peek().is_some() {
                let standard = stream
                    .take()
                    .expect("a connection")
                    .into_std()
                    .expect("a live connection");
                let cloned = standard.try_clone().expect("clone the connection");
                stream =
                    Some(TcpStream::from_std(standard).expect("a connection this runtime serves"));
                TcpStream::from_std(cloned).expect("a connection this runtime serves")
            } else {
                stream.take().expect("a connection")
            };
            if self.join(&name, node, attempt).await {
                return;
            }
        }
        // Nothing accepted it: closed without any bytes, which dropping the stream does.
    }

    /// Join `stream` to the socket `name` is exposed at on `node`, and carry the bytes until
    /// either end closes. `false` when this node can't join it.
    async fn join(&self, name: &SocketName, node: NodeId, stream: TcpStream) -> bool {
        if node == self.this {
            let socket = match self.exposed.connect(name.as_str()).await {
                Ok(socket) => socket,
                Err(_) => return false,
            };
            forward::join_streams(stream, socket).await;
            return true;
        }

        let network = match self.network.network_id() {
            Some(network) => network,
            None => return false,
        };
        let member = match self.network.member_addr(node) {
            Some(member) => member,
            None => return false,
        };
        let opened = forward::open(
            &self.endpoint,
            &self.dialled,
            &self.member,
            &member,
            network,
            name.as_str(),
            self.ping_limit,
            FORWARD_ALPN,
        )
        .await;
        let (connection, send, recv) = match opened {
            Ok(joined) => joined,
            Err(_) => return false,
        };
        forward::carry(&connection, stream, send, recv).await;
        connection.close(0u32.into(), b"done");
        true
    }
}

/// Resolves once the listener it is given stops, when its sender is sent `true` or dropped.
async fn stopped(mut stop: watch::Receiver<bool>) {
    loop {
        if *stop.borrow_and_update() {
            return;
        }
        // An error is the sender dropped, which is the entry gone from the serving map.
        if stop.changed().await.is_err() {
            return;
        }
    }
}

/// What `path` kept, or `None` when there is no file or it can't be read.
fn read_file(path: &Path) -> Option<Kept> {
    let text = std::fs::read_to_string(path).ok()?;
    let stored: StoredFile = serde_json::from_str(&text).ok()?;
    if stored.version != FILE_VERSION {
        return None;
    }

    let mut assigned = BTreeMap::new();
    for entry in stored.assigned {
        let name: SocketName = entry.name.parse().ok()?;
        assigned.insert(name, entry.address);
    }

    Some(Kept {
        on: stored.on,
        assigned,
    })
}

/// Save `kept` to `path` the way the other stores are saved: a private temp file, synced,
/// renamed over the old one. Nothing kept is no file at all.
fn write_file(path: &Path, kept: &Kept) -> Result<()> {
    if !kept.on && kept.assigned.is_empty() {
        return fs::remove_if_present(path);
    }

    let stored = StoredFile {
        version: FILE_VERSION,
        on: kept.on,
        assigned: kept
            .assigned
            .iter()
            .map(|(name, address)| StoredAssignment {
                name: name.to_string(),
                address: *address,
            })
            .collect(),
    };
    let bytes = serde_json::to_vec_pretty(&stored).map_err(|err| {
        Error::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("{} could not be encoded: {err}", path.display()),
        ))
    })?;

    let temp = temp_path(path);
    fs::remove_if_present(&temp)?;
    let mut file = fs::create_private_file(&temp)?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    drop(file);

    std::fs::rename(&temp, path)?;
    if let Some(dir) = path.parent() {
        fs::sync_dir(dir)?;
    }

    Ok(())
}

/// The file a half-finished write leaves behind.
fn temp_path(path: &Path) -> PathBuf {
    path.with_extension("json.tmp")
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    fn store(dir: &TempDir, first: Ipv4Addr) -> DnsStore {
        DnsStore::open(dir.path().join("dns.json"), first)
    }

    fn names(names: &[&str]) -> Vec<SocketName> {
        names
            .iter()
            .map(|name| name.parse().expect("a name"))
            .collect()
    }

    /// Names take the lowest address no other name has, counting up from the first one, and the
    /// range ends at `127.77.255.254`: a name past the end learns no address.
    #[test]
    fn the_range_ends_at_127_77_255_254() {
        let dir = TempDir::new().expect("a temp dir");
        let store = store(&dir, Ipv4Addr::new(127, 77, 255, 253));
        let names = names(&["web", "db", "cache"]);

        store.assign(&names).expect("assign the names");

        assert_eq!(
            store.address(&names[0]),
            Some(Ipv4Addr::new(127, 77, 255, 253))
        );
        assert_eq!(
            store.address(&names[1]),
            Some(Ipv4Addr::new(127, 77, 255, 254))
        );
        assert_eq!(store.address(&names[2]), None, "past the end of the range");
    }

    /// A first address above the range leaves it empty: no name learns an address.
    #[test]
    fn a_first_address_above_the_range_gives_no_address() {
        let dir = TempDir::new().expect("a temp dir");
        let store = store(&dir, Ipv4Addr::new(127, 200, 0, 1));
        let names = names(&["web"]);

        store.assign(&names).expect("assign the name");

        assert_eq!(store.address(&names[0]), None);
    }
}
