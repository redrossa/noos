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
//!
//! [`DnsServing`] answers DNS lookups of the names by name too. While DNS is on it listens for
//! DNS queries, over UDP and TCP, on every address [`Config::dns_address`](crate::Config::dns_address)
//! stands for, and stops answering the moment DNS goes off: the listeners end, and the connections
//! they took end with them, so nothing answers there while it is off. When the node stops, the
//! listeners and the connections end with it too, and the node waits for them, so the next node
//! in the same runtime finds the port free and the old state gone, without the choice on disk
//! changing. A query of type A for `<SERVICE>.<NETWORK>.noos`, in any letter case and with or without
//! a final `.`, where `<NETWORK>` is the network's name and `<SERVICE>` a name the report lists,
//! is answered with one A record: the address the report shows for the name, with a TTL of
//! [`TTL`] seconds; queries of other types for that name are answered with no records and no
//! error. Every other name ending in `.noos`, and every name ending in `.noos` while the network
//! has no name, is answered NXDOMAIN; a name that doesn't end in `.noos` is answered REFUSED. An
//! answer copies the query's ID, its question as asked and its RD bit, and has QR set, opcode 0,
//! TC, RA and the Z bits clear, AA for a name under `.noos` and not for REFUSED, and no records
//! in the authority or additional sections. Answers follow the network's name, the services and
//! their ports, read as each query arrives.
//!
//! A query listener it can't bind, such as on a port in use, is tried again the next time round,
//! until it can, and the node answers on the listeners it can bind while `noos dns` says `not
//! answering` until it can bind all of them: an address after the first of a `localhost` host's
//! that the system doesn't have, as `::1` where there is no IPv6, is not one it waits for, as
//! for the 9P tree's [`bind_tcp`](crate::ninep::bind_tcp). A query this node can't read — one
//! that isn't a DNS message as [RFC 1035](https://datatracker.ietf.org/doc/html/rfc1035) lays it
//! out, that is a response rather than a query, that asks not exactly one question, or that uses a
//! compression pointer — gets no answer, and over TCP ends the connection.

use std::{
    collections::BTreeMap,
    io,
    io::Write,
    net::{Ipv4Addr, SocketAddr},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    time::Duration,
};

use iroh::Endpoint;
use serde::{Deserialize, Serialize};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream, UdpSocket},
    sync::watch,
    time::timeout,
};

use crate::{
    Config, DNS_SETUP_FIRST_ADDRESS, DNS_SETUP_LAST_ADDRESS, DNS_SETUP_LINUX_PORT_FILE,
    DNS_SETUP_PLIST, DNS_SETUP_PORT_FILE, DNS_SETUP_UNIT_FILE, Dns, DnsAddress, DnsService, Error,
    NodeId, Result, SocketName,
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

/// The TTL an A record is answered with, in seconds: what #171 asks, and short enough that a
/// change to a name's address is noticed within it.
const TTL: u32 = 10;

/// The most bytes one DNS message may be, a UDP datagram's limit: a query over it is not one
/// this node reads.
const MAX_MESSAGE: usize = 65_535;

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

/// One of the two transports a DNS query arrives on: UDP's datagram, or TCP's message after its
/// two-byte length, as RFC 1035 has them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Transport {
    Udp,
    Tcp,
}

/// One query listener: what stops the task that serves it, and what marks its entry in the
/// serving map, so the loop of an old listener never removes a newer one's, as for a name's.
#[derive(Debug)]
struct QueryListener {
    /// Sent, or dropped, to stop the task, which takes it from there.
    stop: watch::Sender<bool>,
    id: u64,
}

/// A query listener a round wants to start: one address and transport not listening yet.
struct Wanted {
    /// The address's place among the ones [`DnsAddress`] stands for, which says whether an
    /// address the system doesn't have is one to wait for.
    at: usize,
    addr: SocketAddr,
    transport: Transport,
}

/// The query listeners the node runs while DNS is on, and whether it answers on all of them.
#[derive(Debug, Default)]
struct Queries {
    /// The listeners running now, by the socket address and transport they listen on.
    listening: BTreeMap<(SocketAddr, Transport), QueryListener>,
    /// Whether the node answers DNS queries on every address [`DnsAddress`] stands for, over
    /// both transports: `false` while DNS is off, and while it can't listen on one of them, such
    /// as on a port in use. A transport or address it can listen on answers all the same.
    answering: bool,
}

/// What marks one query listener's entry in the serving map, so the loop of an old listener
/// never removes a newer one's.
static NEXT_QUERY_ID: AtomicU64 = AtomicU64::new(1);

/// One proxy listener, for one name: the address and the setup's port it listens on, what stops
/// the task that serves it, and what marks its entry in the proxy map, so the loop of an old
/// listener never removes a newer one's, as for a name's.
#[derive(Debug)]
struct ProxyListener {
    address: Ipv4Addr,
    port: u16,
    /// Sent, or dropped, to stop the task, which takes it from there.
    stop: watch::Sender<bool>,
    id: u64,
}

/// The proxy listeners the node runs on a device set up with `noos dns setup` while DNS is on, by
/// name: one for each name whose address is one the setup sets the ports of, on that address at
/// the port the setup picked. The rule the setup sets sends every TCP port on such an address
/// there, so a connection to any port of the address reaches the node, and is served as a
/// connection to the name's own port. A name exposed at that port itself needs none: its own
/// listener is there. Elsewhere, and on a device that isn't set up, the node runs none.
#[derive(Debug, Default)]
struct Proxies(BTreeMap<SocketName, ProxyListener>);

/// What marks one proxy listener's entry in the proxy map, so the loop of an old listener
/// never removes a newer one's.
static NEXT_PROXY_ID: AtomicU64 = AtomicU64::new(1);

/// The listeners the node runs while DNS is on, by name.
#[derive(Debug, Default)]
struct Serving(BTreeMap<SocketName, Served>);

/// The listeners this node runs while DNS is on, and the joins each of their connections makes.
/// See [the module](self).
#[derive(Clone, Debug)]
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
    /// The loopback address and port the node answers DNS queries on, over UDP and TCP, while
    /// DNS is on, as it read it when it started: [`Config::dns_address`](crate::Config::dns_address).
    dns_address: DnsAddress,
    serving: Arc<Mutex<Serving>>,
    /// The listeners that answer DNS queries while DNS is on.
    queries: Arc<Mutex<Queries>>,
    /// The proxy listeners the node runs on a device set up with `noos dns setup`, by name.
    proxies: Arc<Mutex<Proxies>>,
    /// Whether DNS is on, as [`set_on`](Self::set_on) sets it: a connection a query listener took
    /// ends when it sees the change, so DNS going off stops it answering, as its listener does.
    /// Only off sends a change: a repeat of `noos dns on` while it is on leaves the connections
    /// that are answering alone.
    dns_on: watch::Sender<bool>,
    /// Sent when the node stops: the connections a query listener took end with it, as DNS off
    /// ends them, without the choice on disk changing.
    stopping: watch::Sender<bool>,
    /// The query tasks running now: each listener and each connection it took. Each counts one,
    /// and [`stop_queries`](Self::stop_queries) waits for the count to reach zero.
    running: Arc<AtomicUsize>,
    /// Sent when the last query task ends, which is what [`stop_queries`](Self::stop_queries)
    /// waits for.
    drained: watch::Sender<bool>,
}

impl DnsServing {
    /// The listeners of the node that `dialler` dials from, with the limits and the address in
    /// its `config`.
    pub(crate) fn new(
        store: Arc<DnsStore>,
        services: Arc<ServicesStore>,
        exposed: Arc<ExposedStore>,
        network: Arc<NetworkStore>,
        dialler: remote::Dialler<'_>,
        config: &Config,
    ) -> DnsServing {
        let dns_on = watch::channel(store.on()).0;
        let (stopping, _) = watch::channel(false);
        let (drained, _) = watch::channel(false);
        DnsServing {
            store,
            services,
            exposed,
            network,
            endpoint: dialler.endpoint.clone(),
            dialled: dialler.dialled.clone(),
            member: dialler.members.clone(),
            this: NodeId::from(dialler.endpoint.id()),
            ping_limit: config.ping_limit,
            dns_address: config.dns_address.clone(),
            serving: Arc::new(Mutex::new(Serving::default())),
            queries: Arc::new(Mutex::new(Queries::default())),
            proxies: Arc::new(Mutex::new(Proxies::default())),
            dns_on,
            stopping,
            running: Arc::new(AtomicUsize::new(0)),
            drained,
        }
    }

    /// Turn DNS on or off, as `noos dns on` and `noos dns off` do. Turning it off stops the
    /// answering at once: every query listener ends, and the connections it took end with it,
    /// while the streams the name listeners forward stay open. Turning it on waits for the next
    /// round's listeners, as a restarted node's does.
    pub(crate) fn set_on(&self, on: bool) -> Result<()> {
        self.store.set_on(on)?;
        if !on {
            // Only off notifies: a repeat of `noos dns on` while it is on sends no change, and
            // the connections that are answering go on.
            let _ = self.dns_on.send(false);
            self.stop_query_listeners();
        }
        Ok(())
    }

    /// End every query listener and say the node no longer answers on all of them, as DNS off
    /// does: the next round binds them again while DNS is on.
    fn stop_query_listeners(&self) {
        let mut queries = self.queries.lock().expect("dns queries lock");
        for (_, listener) in std::mem::take(&mut queries.listening) {
            let _ = listener.stop.send(true);
        }
        queries.answering = false;
    }

    /// End the query tasks — the listeners and the connections they took — as the node stops, and
    /// wait for every one, so the next node in the same runtime finds the port free and the old
    /// state gone. The choice on disk doesn't change: a node turned on is still on after this.
    pub(crate) async fn stop_queries(&self) {
        // The connections take the signal before the listeners stop, so one accepted in between
        // sees it when it starts, and takes no query.
        let _ = self.stopping.send(true);
        self.stop_query_listeners();

        // Every task ends on the signals above, and the last one to end says so; the count is
        // checked too, for when no task ever ran.
        let mut drained = self.drained.subscribe();
        while self.running.load(Ordering::SeqCst) > 0 && !*drained.borrow_and_update() {
            let _ = drained.changed().await;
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
            let Ok(Ok(listener)) = bound else {
                continue;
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

        self.refresh_queries().await;
        self.refresh_proxies().await;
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
                    && !above_mac_limit(address)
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
        let setup_port = setup_port();
        let services = if on {
            self.listed()
                .into_iter()
                .map(|(name, address, port)| {
                    // A name whose ports reach the node through the setup is listening once the
                    // node takes the connections there, whether or not it could listen at the
                    // name's own port, such as a port below 1024, which a node that isn't root
                    // can't. A name the setup doesn't reach listens only at its own listener.
                    let listening = if needs_proxy(setup_port, address, port) {
                        self.proxies
                            .lock()
                            .expect("dns proxies lock")
                            .0
                            .get(&name)
                            .is_some_and(|proxy| {
                                proxy.address == address && Some(proxy.port) == setup_port
                            })
                    } else {
                        self.serving
                            .lock()
                            .expect("dns serving lock")
                            .0
                            .get(&name)
                            .is_some_and(|served| served.address == address && served.port == port)
                    };
                    DnsService {
                        name,
                        address,
                        port,
                        listening,
                    }
                })
                .collect()
        } else {
            Vec::new()
        };
        // Nothing answers while DNS is off, whatever the last round left: the listeners go with
        // it, and a report before the round that stops them says so.
        let answering = on && self.queries.lock().expect("dns queries lock").answering;

        Dns {
            on,
            address: self.dns_address.clone(),
            answering,
            services,
        }
    }

    /// The names `noos dns` lists, while DNS is on, in the report's order: each with the address
    /// it took and its port. A name with no port, as only a member on the previous release
    /// gives, or one with no address yet, is not listed.
    fn listed(&self) -> Vec<(SocketName, Ipv4Addr, u16)> {
        self.services
            .report(&self.network)
            .into_iter()
            .filter_map(|service| {
                let port = service.port?;
                let address = self.store.address(&service.name)?;
                Some((service.name, address, port))
            })
            .collect()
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
            .map_or_default(|service| service.nodes);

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
            let Ok(socket) = self.exposed.connect(name.as_str()).await else {
                return false;
            };
            forward::join_streams(stream, socket).await;
            return true;
        }

        let Some(network) = self.network.network_id() else {
            return false;
        };
        let Some(member) = self.network.member_addr(node) else {
            return false;
        };
        let dialler = remote::Dialler {
            endpoint: &self.endpoint,
            dialled: &self.dialled,
            members: &self.member,
        };
        let opened = forward::open(
            dialler,
            &member,
            network,
            name.as_str(),
            self.ping_limit,
            FORWARD_ALPN,
        )
        .await;
        let Ok((connection, send, recv)) = opened else {
            return false;
        };
        forward::carry(&connection, stream, send, recv).await;
        connection.close(0u32.into(), b"done");
        true
    }

    /// Bring the query listeners into step with what DNS is: while it is on, listen for queries
    /// on every address [`dns_address`](Self::dns_address) stands for, over UDP and TCP; while it
    /// is off, stop listening, so nothing answers there. A listener it can't bind, such as on a
    /// port in use, is tried again the next round, until it can; an address after the first of a
    /// `localhost` host's that the system doesn't have, as `::1` where there is no IPv6, is not
    /// one the node waits for, as for the 9P tree's [`bind_tcp`](crate::ninep::bind_tcp).
    async fn refresh_queries(&self) {
        let on = self.store.on();
        let addrs = self.dns_address.socket_addrs();
        let localhost = self.dns_address.is_localhost();

        if !on {
            // Nothing answers while DNS is off: every listener's task ends with it.
            self.stop_query_listeners();
            return;
        }

        // What is missing, decided under the lock; the binding happens outside it, so a slow
        // bind holds up no one else, and two rounds at once bind the same address and transport
        // only one of them can, the other finding it taken.
        let wanting: Vec<Wanted> = {
            let mut queries = self.queries.lock().expect("dns queries lock");
            queries
                .listening
                .retain(|(addr, _), _| addrs.contains(addr));
            let mut wanting = Vec::new();
            for (at, addr) in addrs.iter().enumerate() {
                for transport in [Transport::Udp, Transport::Tcp] {
                    if !queries.listening.contains_key(&(*addr, transport)) {
                        wanting.push(Wanted {
                            at,
                            addr: *addr,
                            transport,
                        });
                    }
                }
            }
            wanting
        };

        // The listeners the node doesn't wait for, as `::1` where there is no IPv6.
        let mut absent_from = Vec::new();
        for wanted in wanting {
            let bound = timeout(BIND_LIMIT, self.bind_query(wanted.addr, wanted.transport)).await;
            let listener = match bound {
                Ok(Ok(listener)) => listener,
                Ok(Err(err)) => {
                    // An address the system doesn't have, after the first of a `localhost`
                    // host's: not one the node waits for. Anything else, a port in use say, is
                    // tried again the next round, and until it can the node doesn't answer on
                    // all of them.
                    let absent = localhost
                        && wanted.at > 0
                        && !matches!(
                            err.kind(),
                            io::ErrorKind::AddrInUse | io::ErrorKind::PermissionDenied
                        );
                    if absent {
                        absent_from.push((wanted.addr, wanted.transport));
                    }
                    continue;
                }
                // A bind that stalled: tried again the next round.
                Err(_) => continue,
            };
            let mut queries = self.queries.lock().expect("dns queries lock");
            // A round that ran at the same time may have bound it first: that one answers.
            queries
                .listening
                .entry((wanted.addr, wanted.transport))
                .or_insert(listener);
        }

        // Whether it answers on all of them, from the listeners there are now rather than from
        // this round's binds alone: a round that ran at the same time may have bound one this
        // round found taken.
        let mut queries = self.queries.lock().expect("dns queries lock");
        queries.answering = addrs.iter().all(|addr| {
            [Transport::Udp, Transport::Tcp]
                .into_iter()
                .all(|transport| {
                    queries.listening.contains_key(&(*addr, transport))
                        || absent_from.contains(&(*addr, transport))
                })
        });
    }

    /// Bind one query listener on `addr`, over `transport`, and spawn the task that serves it
    /// until it is stopped or an error ends it, which lets the next round bind again.
    async fn bind_query(
        &self,
        addr: SocketAddr,
        transport: Transport,
    ) -> io::Result<QueryListener> {
        let (stop, stopped) = watch::channel(false);
        let id = NEXT_QUERY_ID.fetch_add(1, Ordering::SeqCst);
        let me = self.clone();
        match transport {
            Transport::Udp => {
                let socket = UdpSocket::bind(addr).await?;
                let task = QueryTask::new(self);
                tokio::spawn(async move {
                    let _task = task;
                    me.serve_udp(socket, stopped, id).await;
                });
            }
            Transport::Tcp => {
                let listener = TcpListener::bind(addr).await?;
                let task = QueryTask::new(self);
                tokio::spawn(async move {
                    let _task = task;
                    me.serve_tcp(listener, stopped, id).await;
                });
            }
        }
        Ok(QueryListener { stop, id })
    }

    /// Answer every query the UDP socket receives, until it is stopped or an error ends it: a
    /// query this node can't read gets no answer, and the socket goes on with the next. Each
    /// answer goes back from the same socket, so it arrives from the address the query went to.
    async fn serve_udp(self, socket: UdpSocket, stop: watch::Receiver<bool>, id: u64) {
        let stopped = stopped(stop);
        tokio::pin!(stopped);
        let mut buffer = vec![0u8; MAX_MESSAGE];
        loop {
            tokio::select! {
                () = &mut stopped => break,
                received = socket.recv_from(&mut buffer) => {
                    let Ok((len, from)) = received else {
                        // An error here can be transient, such as too many open files on a busy
                        // machine: ending the loop lets the next round bind again.
                        break;
                    };
                    let Some(answer) = self.answer(&buffer[..len]) else {
                        continue;
                    };
                    // Where an answer goes is no one's business but the query's: a send that
                    // fails ends nothing, and the next query is answered.
                    let _ = socket.send_to(&answer, from).await;
                }
            }
        }
        self.retire_query(id);
    }

    /// Take each connection to the TCP listener, and answer the queries it carries, until the
    /// listener is stopped or an error ends it. Connections already open are on tasks of their
    /// own, so they stay open when a listener stops, as the name listeners' do.
    async fn serve_tcp(self, listener: TcpListener, stop: watch::Receiver<bool>, id: u64) {
        let stopped = stopped(stop);
        tokio::pin!(stopped);
        loop {
            tokio::select! {
                () = &mut stopped => break,
                accepted = listener.accept() => match accepted {
                    Ok((stream, _)) => {
                        let me = self.clone();
                        let task = QueryTask::new(&self);
                        tokio::spawn(async move {
                            let _task = task;
                            me.serve_connection(stream).await;
                        });
                    }
                    // An error here can be transient: ending the loop lets the next round
                    // bind again.
                    Err(_) => break,
                },
            }
        }
        self.retire_query(id);
    }

    /// Answer the queries one TCP connection carries, each after its two-byte length, until the
    /// connection closes, DNS goes off, a query this node can't read ends it, or writing an
    /// answer fails.
    async fn serve_connection(self, mut stream: TcpStream) {
        // A connection taken as the node stops sees the signal when it starts, not only on the
        // next change, and so takes no query.
        let mut stopping = self.stopping.subscribe();
        if *stopping.borrow_and_update() {
            return;
        }
        let mut dns_on = self.dns_on.subscribe();
        loop {
            // One query, after its two-byte length. DNS going off ends the connection even while
            // it waits for a query, and so does the node stopping; a read the end cancels leaves
            // the stream half-read, and the connection ends either way. A repeat of `noos dns on`
            // while it is on sends no change, and the connection goes on.
            let query = tokio::select! {
                changed = dns_on.changed() => {
                    let _ = changed;
                    return;
                }
                changed = stopping.changed() => {
                    let _ = changed;
                    return;
                }
                read = read_query(&mut stream) => match read {
                    Ok(query) => query,
                    Err(_) => return,
                },
            };
            let Some(answer) = self.answer(&query) else {
                // A query that isn't a DNS message this node can read, or one asked after DNS
                // went off, ends the connection, as RFC 1035's TCP transport has it.
                return;
            };
            let mut framed = Vec::with_capacity(answer.len() + 2);
            let length = u16::try_from(answer.len()).expect("an answer is one A record at most");
            framed.extend_from_slice(&length.to_be_bytes());
            framed.extend_from_slice(&answer);
            if stream.write_all(&framed).await.is_err() {
                return;
            }
        }
    }

    /// The answer to one DNS query, or `None` when the bytes aren't a query this node can read,
    /// or DNS is off: one that isn't gets no answer, over UDP and over TCP alike.
    fn answer(&self, bytes: &[u8]) -> Option<Vec<u8>> {
        if !self.store.on() {
            return None;
        }
        let query = Query::parse(bytes)?;
        Some(encode(&query, self.outcome(&query)))
    }

    /// What `query` is answered with, from what this node holds now: a name that doesn't end in
    /// `.noos` is refused; under `.noos`, this node answers only `<SERVICE>.<NETWORK>.noos`, in
    /// any case, where `<NETWORK>` is the network's name and `<SERVICE>` a name it lists, and
    /// every other name is NXDOMAIN, a network with no name included.
    fn outcome(&self, query: &Query) -> Outcome {
        let question = &query.question;
        let ends_in_noos = question.labels.len() >= 2
            && question
                .labels
                .last()
                .is_some_and(|label| label.eq_ignore_ascii_case(b"noos"));
        if !ends_in_noos {
            return Outcome::Refused;
        }
        // Under `.noos` this node answers authoritatively, but only for its network's services:
        // a network with no name has none, and so has a node in no network.
        let network = self
            .network
            .network_name()
            .and_then(|(_, change)| change.and_then(|change| change.name));
        let Some(network) = network else {
            return Outcome::NxDomain;
        };
        if question.labels.len() != 3
            || !question.labels[1].eq_ignore_ascii_case(network.as_str().as_bytes())
        {
            return Outcome::NxDomain;
        }
        let listed = self.listed().into_iter().find(|(name, _, _)| {
            name.as_str()
                .as_bytes()
                .eq_ignore_ascii_case(&question.labels[0])
        });
        let Some((_, address, _)) = listed else {
            return Outcome::NxDomain;
        };
        if question.qtype != A {
            return Outcome::NoRecords;
        }
        Outcome::A(address)
    }

    /// Take the entry of the query listener whose loop just ended, if it is still its own: a
    /// later round may already have replaced it for the same address and transport.
    fn retire_query(&self, id: u64) {
        self.queries
            .lock()
            .expect("dns queries lock")
            .listening
            .retain(|_, listener| listener.id != id);
    }

    /// Bring the proxy listeners into step with what is listed on a device set up with `noos dns
    /// setup`, while DNS is on: listen for each name that needs one, as [`Proxies`] says, and stop
    /// the listeners of names that no longer do, or of DNS off. A listener it can't bind, such as
    /// one another program holds, is tried again the next round, until it can, and until then the
    /// name shows `not listening`, since its ports don't reach the node. Elsewhere, and on a
    /// device that isn't set up, the node runs none, and this does nothing.
    async fn refresh_proxies(&self) {
        let setup_port = setup_port().filter(|_| self.store.on());
        let desired: BTreeMap<SocketName, (Ipv4Addr, u16)> = match setup_port {
            Some(proxy_port) => self
                .listed()
                .into_iter()
                .filter(|(_, address, port)| needs_proxy(setup_port, *address, *port))
                .map(|(name, address, _)| (name, (address, proxy_port)))
                .collect(),
            None => BTreeMap::new(),
        };

        // The listeners to start are decided under the lock, and the binding happens outside it,
        // so a slow bind holds up no one else.
        let wanting: Vec<(SocketName, (Ipv4Addr, u16))> = {
            let mut proxies = self.proxies.lock().expect("dns proxies lock");
            proxies.0.retain(|name, proxy| {
                let kept = desired.get(name) == Some(&(proxy.address, proxy.port));
                if !kept {
                    let _ = proxy.stop.send(true);
                }
                kept
            });
            desired
                .into_iter()
                .filter(|(name, _)| !proxies.0.contains_key(name))
                .collect()
        };

        for (name, (address, port)) in wanting {
            let addr = SocketAddr::from((address, port));
            let bound = timeout(BIND_LIMIT, TcpListener::bind(addr)).await;
            // A bind that failed or stalled, such as on an address and port in use: tried
            // again the next round.
            let Ok(Ok(listener)) = bound else {
                continue;
            };
            let (stop, stopped) = watch::channel(false);
            let id = NEXT_PROXY_ID.fetch_add(1, Ordering::SeqCst);
            let me = self.clone();
            tokio::spawn(me.proxy_accept_loop(name.clone(), listener, stopped, id));
            self.proxies
                .lock()
                .expect("dns proxies lock")
                .0
                .entry(name)
                .or_insert(ProxyListener {
                    address,
                    port,
                    stop,
                    id,
                });
        }
    }

    /// Take each connection to the proxy listener of `name` and join it to the socket the name is
    /// exposed at, as a connection to the name's own listener is. Until the listener stops or an
    /// error ends the taking; when the loop ends, the name's entry in the proxy map goes, if it is
    /// still this loop's, so the next round binds it again.
    async fn proxy_accept_loop(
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
                    // machine: ending the loop lets the next round bind again.
                    Err(_) => break,
                },
            }
        }
        self.retire_proxy(id);
    }

    /// Take the entry of the proxy listener whose loop just ended, if it is still its own: a
    /// later round may already have replaced it for the same port.
    fn retire_proxy(&self, id: u64) {
        self.proxies
            .lock()
            .expect("dns proxies lock")
            .0
            .retain(|_, listener| listener.id != id);
    }
}

/// The port the setup's rule sends every TCP port of its addresses to, on a device set up with
/// `noos dns setup`: on a Mac, the plist of its launchd job is there and [`DNS_SETUP_PORT_FILE`]
/// has the port; on Linux, the file of its systemd unit is there and [`DNS_SETUP_LINUX_PORT_FILE`]
/// has the port. `None` elsewhere, and on a device that isn't set up.
fn setup_port() -> Option<u16> {
    let (marked, port_file) = if cfg!(target_os = "macos") {
        (Path::new(DNS_SETUP_PLIST).exists(), DNS_SETUP_PORT_FILE)
    } else if cfg!(target_os = "linux") {
        (
            Path::new(DNS_SETUP_UNIT_FILE).exists(),
            DNS_SETUP_LINUX_PORT_FILE,
        )
    } else {
        return None;
    };
    if !marked {
        return None;
    }
    std::fs::read_to_string(port_file).ok()?.trim().parse().ok()
}

/// Whether a name at `address` and `port` needs a proxy listener, on a device set up with the
/// setup port `setup_port`: its address is one the setup sets the ports of, and its own listener
/// isn't at that port already.
fn needs_proxy(setup_port: Option<u16>, address: Ipv4Addr, port: u16) -> bool {
    setup_port.is_some_and(|setup_port| in_setup_range(address) && port != setup_port)
}

/// Whether `address` is one `noos dns setup` sets the ports of: `127.77.0.1` up to the last
/// address a name may take, `127.77.255.254`. On a Mac the last is `127.77.0.254`, the last
/// address the setup adds to `lo0`: see [`DNS_SETUP_LAST_ADDRESS`].
fn in_setup_range(address: Ipv4Addr) -> bool {
    (DNS_SETUP_FIRST_ADDRESS..=setup_last_address()).contains(&address)
}

/// The last address `noos dns setup` sets the ports of, on this platform.
fn setup_last_address() -> Ipv4Addr {
    if cfg!(target_os = "macos") {
        DNS_SETUP_LAST_ADDRESS
    } else {
        Ipv4Addr::from(LAST_ADDRESS)
    }
}

/// Whether `address` is above the last address `noos dns setup` adds, on a Mac, where a node
/// listens on none such: see [`DNS_SETUP_LAST_ADDRESS`].
fn above_mac_limit(address: Ipv4Addr) -> bool {
    cfg!(target_os = "macos") && address > DNS_SETUP_LAST_ADDRESS
}

/// One query on a TCP connection: the two-byte length, then the message.
async fn read_query(stream: &mut TcpStream) -> io::Result<Vec<u8>> {
    let mut len = [0u8; 2];
    stream.read_exact(&mut len).await?;
    let mut query = vec![0u8; u16::from_be_bytes(len) as usize];
    stream.read_exact(&mut query).await?;
    Ok(query)
}

/// A DNS query, as RFC 1035 lays it out, read without following compression pointers: a query
/// that uses one isn't one this node reads.
#[derive(Debug)]
struct Query {
    /// The query's ID, copied into the answer.
    id: u16,
    /// The query's RD (recursion desired) bit, copied into the answer.
    rd: bool,
    /// The one question the query asks, as asked: the answer is for it, and carries it as the
    /// query asked.
    question: Question,
}

/// One question of a query.
#[derive(Debug)]
struct Question {
    /// The name's labels, as asked, letters' case kept, without the final empty root label:
    /// `web.reno.noos` is `web`, `reno`, `noos`, and the root name is none.
    labels: Vec<Vec<u8>>,
    qtype: u16,
    class: u16,
}

impl Query {
    /// The query `bytes` holds, or `None` when it isn't one: shorter than a header, a response
    /// rather than a query, a name or a record that runs past the message, a compression pointer,
    /// a name over 255 bytes, bytes after the message, or not exactly one question: a query this
    /// node answers asks one.
    fn parse(bytes: &[u8]) -> Option<Self> {
        let mut reader = Reader { bytes, at: 0 };
        let id = reader.u16()?;
        let flags = reader.u16()?;
        // QR, the answer's bit, says this is a response: one this node sent, sent back to it,
        // gets no answer, so an answer cannot elicit another.
        if flags & QR != 0 {
            return None;
        }
        let counts = [reader.u16()?, reader.u16()?, reader.u16()?, reader.u16()?];

        let mut question = None;
        for _ in 0..counts[0] {
            let labels = reader.name()?;
            let qtype = reader.u16()?;
            let class = reader.u16()?;
            if question.is_some() {
                return None;
            }
            question = Some(Question {
                labels,
                qtype,
                class,
            });
        }
        // The record sections a query carries, read and left: a query holds none in practice,
        // and one that carries some is read the same way any other message is.
        for count in &counts[1..] {
            for _ in 0..*count {
                reader.record()?;
            }
        }
        if reader.at != bytes.len() {
            return None;
        }

        // QR, the opcode, AA, TC, RA and the Z bits are the answer's to set; only RD travels
        // from the query.
        let rd = flags & RD != 0;
        Some(Query {
            id,
            rd,
            question: question?,
        })
    }
}

/// Reading a DNS message's bytes, one value at a time, each checked to lie in the message.
struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl Reader<'_> {
    fn u16(&mut self) -> Option<u16> {
        let bytes = self.bytes.get(self.at..self.at.checked_add(2)?)?;
        self.at += 2;
        Some(u16::from_be_bytes([bytes[0], bytes[1]]))
    }

    fn u32(&mut self) -> Option<u32> {
        let bytes = self.bytes.get(self.at..self.at.checked_add(4)?)?;
        self.at += 4;
        Some(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    /// The name at the current position: each label after its length, then the empty root
    /// label. A compression pointer isn't followed, and a name is at most 255 bytes on the wire,
    /// the final root label included.
    fn name(&mut self) -> Option<Vec<Vec<u8>>> {
        let mut labels = Vec::new();
        let mut total = 0;
        loop {
            let len = *self.bytes.get(self.at)?;
            self.at += 1;
            // The name's bytes on the wire, the length bytes and the final root label included:
            // at most 255 of them.
            total += len as usize + 1;
            if total > 255 {
                return None;
            }
            if len == 0 {
                return Some(labels);
            }
            // The top two bits of a length say what follows the label: a pointer, which this
            // node doesn't follow, or a type no DNS name uses.
            if len & 0xc0 != 0 {
                return None;
            }
            let label = self
                .bytes
                .get(self.at..self.at.checked_add(len as usize)?)?;
            labels.push(label.to_vec());
            self.at += len as usize;
        }
    }

    /// One record: a name, a type, a class, a TTL, and data of the length it names.
    fn record(&mut self) -> Option<()> {
        self.name()?;
        self.u16()?;
        self.u16()?;
        self.u32()?;
        let len = self.u16()? as usize;
        self.bytes.get(self.at..self.at.checked_add(len)?)?;
        self.at += len;
        Some(())
    }
}

/// What a query is answered with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    /// One A record with this address, and no error.
    A(Ipv4Addr),
    /// No records and no error.
    NoRecords,
    /// NXDOMAIN, with no records.
    NxDomain,
    /// REFUSED, with no records.
    Refused,
}

/// The flags of a DNS header, from RFC 1035 and the RFCs that added the others.
const QR: u16 = 0x8000;
const AA: u16 = 0x0400;
const RD: u16 = 0x0100;

/// The response codes an answer carries.
const NOERROR: u16 = 0;
const NXDOMAIN: u16 = 3;
const REFUSED: u16 = 5;

/// The record type an A record is in.
const A: u16 = 1;

/// The class every record here is in: the Internet.
const IN: u16 = 1;

/// `query` answered with `outcome`: the query's ID, its question as asked and its RD bit, QR
/// set, the response code and, for a name under `.noos`, AA. One A record for [`Outcome::A`],
/// and no records in the authority or additional sections, as the answer has none to carry.
fn encode(query: &Query, outcome: Outcome) -> Vec<u8> {
    let (authoritative, rcode) = match &outcome {
        Outcome::A(_) | Outcome::NoRecords => (AA, NOERROR),
        Outcome::NxDomain => (AA, NXDOMAIN),
        Outcome::Refused => (0, REFUSED),
    };
    let flags = QR | authoritative | rcode | if query.rd { RD } else { 0 };

    let answers = match &outcome {
        Outcome::A(_) => 1,
        _ => 0,
    };
    let mut bytes = Vec::new();
    for value in [query.id, flags, 1, answers, 0, 0] {
        bytes.extend_from_slice(&value.to_be_bytes());
    }
    encode_name(&query.question.labels, &mut bytes);
    bytes.extend_from_slice(&query.question.qtype.to_be_bytes());
    bytes.extend_from_slice(&query.question.class.to_be_bytes());
    if let Outcome::A(address) = outcome {
        // The A record's name is the question's as asked: type A, class IN, and a TTL of
        // [`TTL`] seconds.
        encode_name(&query.question.labels, &mut bytes);
        bytes.extend_from_slice(&A.to_be_bytes());
        bytes.extend_from_slice(&IN.to_be_bytes());
        bytes.extend_from_slice(&TTL.to_be_bytes());
        bytes.extend_from_slice(&4u16.to_be_bytes());
        bytes.extend_from_slice(&address.octets());
    }
    bytes
}

/// `labels` in the wire's form: each label after its length, then the empty root label.
fn encode_name(labels: &[Vec<u8>], bytes: &mut Vec<u8>) {
    for label in labels {
        bytes.push(u8::try_from(label.len()).expect("a label of at most 63 bytes"));
        bytes.extend_from_slice(label);
    }
    bytes.push(0);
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

/// Counts one query task while it runs: the count goes down, and the node waiting on
/// [`DnsServing::stop_queries`] wakes, when this drops, whichever way the task ends.
struct QueryTask {
    running: Arc<AtomicUsize>,
    drained: watch::Sender<bool>,
}

impl QueryTask {
    /// Count one more query task, to be held until the task ends.
    fn new(serving: &DnsServing) -> QueryTask {
        serving.running.fetch_add(1, Ordering::SeqCst);
        QueryTask {
            running: serving.running.clone(),
            drained: serving.drained.clone(),
        }
    }
}

impl Drop for QueryTask {
    fn drop(&mut self) {
        if self.running.fetch_sub(1, Ordering::SeqCst) == 1 {
            // The last query task ended: the node waiting on its shutdown wakes.
            let _ = self.drained.send(true);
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

    /// `web.reno.noos`, type A, class IN, RD set: a query as a lookup sends one.
    fn a_query() -> Vec<u8> {
        let mut bytes = vec![
            0x12, 0x34, // the ID
            0x01, 0x00, // RD set
            0x00, 0x01, // one question
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // no records
        ];
        for label in ["web", "reno", "noos"] {
            bytes.push(u8::try_from(label.len()).expect("a short label"));
            bytes.extend_from_slice(label.as_bytes());
        }
        bytes.push(0);
        bytes.extend_from_slice(&[0x00, 0x01, 0x00, 0x01]);
        bytes
    }

    /// A query is read as RFC 1035 lays it out: the ID, the RD bit, and the one question as
    /// asked, the name's labels in their case.
    #[test]
    fn a_query_is_read_as_rfc_1035_lays_it_out() {
        let query = Query::parse(&a_query()).expect("a query");

        assert_eq!(query.id, 0x1234);
        assert!(query.rd);
        assert_eq!(
            query.question.labels,
            vec![b"web".to_vec(), b"reno".to_vec(), b"noos".to_vec(),]
        );
        assert_eq!(query.question.qtype, A);
        assert_eq!(query.question.class, IN);
    }

    /// A message with a header of these counts, the RD bit set, and these bytes after them.
    fn message(counts: [u16; 4], body: &[u8]) -> Vec<u8> {
        let mut bytes = vec![0x12, 0x34];
        bytes.extend_from_slice(&0x0100u16.to_be_bytes());
        for count in counts {
            bytes.extend_from_slice(&count.to_be_bytes());
        }
        bytes.extend_from_slice(body);
        bytes
    }

    /// A message that isn't a query gets no answer: one shorter than a header, with bytes after
    /// it, asking no question or more than one, using a compression pointer, naming a name over
    /// 255 bytes, or carrying a record section that runs past the message.
    #[test]
    fn a_message_that_is_not_a_query_gets_no_answer() {
        let query = a_query();
        let question = &query[12..];

        let mut truncated = query.clone();
        truncated.pop();
        let mut trailing = query.clone();
        trailing.push(0x00);

        let mut pointer = query.clone();
        pointer[12] = 0xc0;

        // Four labels of 63 bytes: the name is over 255 bytes before it ends.
        let mut long = Vec::new();
        for _ in 0..4 {
            long.push(63);
            long.extend(std::iter::repeat_n(b'a', 63));
        }
        long.extend_from_slice(&[0x00, 0x01, 0x00, 0x01]);

        for bytes in [
            truncated,
            trailing,
            message([0, 0, 0, 0], &[]),
            message([2, 0, 0, 0], &[question, question].concat()),
            pointer,
            message([1, 0, 0, 0], &long),
            message([1, 1, 0, 0], question),
        ] {
            assert!(Query::parse(&bytes).is_none(), "{bytes:?}");
        }
    }

    /// An answer copies the query's ID, its question as asked and its RD bit, and says what the
    /// outcome is: QR set, AA for a name under `.noos` and not for REFUSED, the response code,
    /// and one A record with the address and a TTL of [`TTL`](super::TTL) seconds, for `A` only.
    #[test]
    fn an_answer_copies_the_query_and_says_the_outcome() {
        let query = Query::parse(&a_query()).expect("a query");
        let question = &a_query()[12..];
        let name_len = question.len() - 4;

        let answer = encode(&query, Outcome::A(Ipv4Addr::new(127, 77, 0, 1)));
        assert_eq!(&answer[0..2], &0x1234u16.to_be_bytes());
        assert_eq!(
            u16::from_be_bytes([answer[2], answer[3]]),
            QR | AA | RD | NOERROR
        );
        assert_eq!(
            &answer[4..12],
            &[0x00, 0x01, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00]
        );
        assert_eq!(
            &answer[12..12 + question.len()],
            question,
            "the question as asked"
        );

        let record = &answer[12 + question.len()..];
        assert_eq!(
            &record[..name_len],
            &question[..name_len],
            "the name as asked"
        );
        assert_eq!(
            u16::from_be_bytes([record[name_len], record[name_len + 1]]),
            A
        );
        assert_eq!(
            u16::from_be_bytes([record[name_len + 2], record[name_len + 3]]),
            IN
        );
        assert_eq!(
            u32::from_be_bytes([
                record[name_len + 4],
                record[name_len + 5],
                record[name_len + 6],
                record[name_len + 7],
            ]),
            TTL
        );
        assert_eq!(
            u16::from_be_bytes([record[name_len + 8], record[name_len + 9]]),
            4
        );
        assert_eq!(&record[name_len + 10..], &[127, 77, 0, 1]);
        assert_eq!(record.len(), name_len + 14);

        for (outcome, flags) in [
            (Outcome::NoRecords, QR | AA | RD | NOERROR),
            (Outcome::NxDomain, QR | AA | RD | NXDOMAIN),
            (Outcome::Refused, QR | RD | REFUSED),
        ] {
            let what = format!("{outcome:?}");
            let answer = encode(&query, outcome);
            assert_eq!(u16::from_be_bytes([answer[2], answer[3]]), flags, "{what}");
            assert_eq!(u16::from_be_bytes([answer[6], answer[7]]), 0, "no answers");
            assert_eq!(answer.len(), 12 + question.len());
            assert_eq!(&answer[12..], question, "the question as asked");
        }

        // Without the query's RD bit, the answer has none either.
        let mut no_rd = a_query();
        no_rd[2] &= 0xfe;
        let query = Query::parse(&no_rd).expect("a query");
        let answer = encode(&query, Outcome::NxDomain);
        assert_eq!(
            u16::from_be_bytes([answer[2], answer[3]]),
            QR | AA | NXDOMAIN
        );
    }

    /// A response is not a query: a packet with QR set gets no answer, so an answer this node
    /// sent, sent back to its socket, cannot elicit another.
    #[test]
    fn a_response_gets_no_answer() {
        // An answer as this node encodes one, however it is answered.
        let query = Query::parse(&a_query()).expect("a query");
        for outcome in [
            Outcome::A(Ipv4Addr::LOCALHOST),
            Outcome::NoRecords,
            Outcome::NxDomain,
            Outcome::Refused,
        ] {
            let what = format!("{outcome:?}");
            let answer = encode(&query, outcome);
            assert!(Query::parse(&answer).is_none(), "{what} encoded as a query");
        }

        // A query's bytes with QR set, and nothing else changed.
        let mut response = a_query();
        response[2] |= 0x80;
        assert!(Query::parse(&response).is_none(), "QR set");
    }

    /// A name is at most 255 bytes on the wire, the final root label included: a 255-byte name
    /// with complete question fields is a query, and one byte more of label is not.
    #[test]
    fn a_name_of_255_bytes_is_a_query_and_256_is_not() {
        // Four labels of the lengths given, then the root, then the question's type and class.
        let name = |lengths: [usize; 4]| {
            let mut bytes = Vec::new();
            for len in lengths {
                bytes.push(u8::try_from(len).expect("a label of 63 bytes at most"));
                bytes.extend(std::iter::repeat_n(b'a', len));
            }
            bytes.push(0);
            bytes.extend_from_slice(&[0x00, 0x01, 0x00, 0x01]);
            let mut message = vec![
                0x12, 0x34, // the ID
                0x01, 0x00, // RD set
                0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            ];
            message.extend_from_slice(&bytes);
            message
        };

        // 63 + 63 + 63 + 61 bytes of label, then the root: 64 * 3 + 62 + 1 = 255 bytes.
        assert!(Query::parse(&name([63, 63, 63, 61])).is_some(), "255 bytes");
        // One byte more of label: 256 on the wire.
        assert!(Query::parse(&name([63, 63, 63, 62])).is_none(), "256 bytes");
    }
}
