use std::{
    collections::BTreeMap,
    io,
    net::{Ipv4Addr, Ipv6Addr, SocketAddr},
    path::{Path, PathBuf},
    process::Command,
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

#[cfg(target_os = "linux")]
use crate::dns_interface;
use crate::{
    Config, DNS_INTERFACE, DNS_INTERFACE_NET_PREFIX, DNS_SETUP_FIRST_ADDRESS,
    DNS_SETUP_FIRST_PORT_FILE, DNS_SETUP_LAST_ADDRESS, DNS_SETUP_LINUX_INTERFACE_FILE,
    DNS_SETUP_LINUX_PORT_FILE, DNS_SETUP_PLIST, DNS_SETUP_PORT_FILE, DNS_SETUP_UNIT_FILE, Dns,
    DnsAddress, DnsService, NodeId, Result, SocketName, dns_interface_address,
    dns_interface_address6, dns_setup_port,
    forward::{self, FORWARD_ALPN},
    fs,
    key_exchange::Dialled,
    network_store::NetworkStore,
    remote,
    services::ServicesStore,
    sockets::ExposedStore,
};

const LAST_ADDRESS: u32 = 0x7f_4d_ff_fe;

const TTL: u32 = 10;

const MAX_MESSAGE: usize = 65_535;

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

const TICK: Duration = Duration::from_secs(1);

const BIND_LIMIT: Duration = Duration::from_secs(1);

const FILE_VERSION: u32 = 1;

#[derive(Serialize, Deserialize)]
struct StoredFile {
    version: u32,
    on: bool,
    assigned: Vec<StoredAssignment>,
    #[serde(default)]
    interface: Vec<StoredAssignment>,
    #[serde(default)]
    learned: Vec<String>,
}

#[derive(Serialize, Deserialize)]
struct StoredAssignment {
    name: String,
    address: u32,
}

#[derive(Debug, Clone, Default)]
struct Kept {
    on: bool,
    assigned: BTreeMap<SocketName, u32>,
    interface: BTreeMap<SocketName, u32>,
    learned: Vec<SocketName>,
}

#[derive(Debug)]
pub(crate) struct DnsStore {
    path: PathBuf,
    first: u32,
    kept: Mutex<Kept>,
}

impl DnsStore {
    pub(crate) fn open(path: PathBuf, first: Ipv4Addr) -> DnsStore {
        let _ = fs::remove_if_present(&fs::temp_path(&path));
        let kept = read_file(&path).unwrap_or_default();
        DnsStore {
            path,
            first: u32::from(first),
            kept: Mutex::new(kept),
        }
    }

    pub(crate) fn on(&self) -> bool {
        self.lock().on
    }

    pub(crate) fn set_on(&self, on: bool) -> Result<()> {
        let mut kept = self.lock();
        if kept.on == on {
            return Ok(());
        }
        kept.on = on;
        let changed = kept.clone();
        write_file(&self.path, &changed)
    }

    pub(crate) fn assign(&self, names: &[SocketName]) -> Result<()> {
        let mut kept = self.lock();
        let mut changed = kept.clone();
        let mut given = false;
        let mut taken: Vec<u32> = changed.assigned.values().copied().collect();
        for name in names {
            if !changed.learned.contains(name) {
                changed.learned.push(name.clone());
                given = true;
            }
            if changed.assigned.contains_key(name) {
                continue;
            }
            let mut address = self.first;
            while taken.contains(&address) {
                address = match address.checked_add(1) {
                    Some(next) if next <= LAST_ADDRESS => next,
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

    pub(crate) fn assign_interface(
        &self,
        names: &[SocketName],
        routed_elsewhere: impl Fn(Ipv4Addr) -> bool,
    ) -> Result<()> {
        let mut kept = self.lock();
        let mut changed = kept.clone();
        let mut ordered = changed.learned.clone();
        let mut given = false;
        for name in names {
            if !ordered.contains(name) {
                ordered.push(name.clone());
                changed.learned.push(name.clone());
                given = true;
            }
        }
        let before = changed.interface.len();
        changed
            .interface
            .retain(|_, address| !routed_elsewhere(Ipv4Addr::from(*address)));
        given |= changed.interface.len() != before;
        let mut taken: std::collections::BTreeSet<Ipv4Addr> = changed
            .interface
            .values()
            .copied()
            .map(Ipv4Addr::from)
            .collect();
        for name in ordered {
            if !names.contains(&name) || changed.interface.contains_key(&name) {
                continue;
            }
            let Some(address) = dns_interface_address(&taken, &routed_elsewhere) else {
                continue;
            };
            changed.interface.insert(name, u32::from(address));
            taken.insert(address);
            given = true;
        }
        if !given {
            return Ok(());
        }
        let written = write_file(&self.path, &changed);
        *kept = changed;
        written
    }

    pub(crate) fn address(&self, name: &SocketName) -> Option<Ipv4Addr> {
        self.lock().assigned.get(name).copied().map(Ipv4Addr::from)
    }

    pub(crate) fn interface_address(&self, name: &SocketName) -> Option<Ipv4Addr> {
        self.lock().interface.get(name).copied().map(Ipv4Addr::from)
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn name_at_interface(&self, address: std::net::IpAddr) -> Option<SocketName> {
        self.lock().interface.iter().find_map(|(name, value)| {
            let candidate = Ipv4Addr::from(*value);
            let matches = match address {
                std::net::IpAddr::V4(address) => candidate == address,
                std::net::IpAddr::V6(address) => dns_interface_address6(candidate) == Some(address),
            };
            matches.then(|| name.clone())
        })
    }

    fn lock(&self) -> MutexGuard<'_, Kept> {
        self.kept.lock().expect("dns store lock")
    }
}

#[derive(Debug)]
struct Served {
    address: Ipv4Addr,
    port: u16,
    stop: watch::Sender<bool>,
    id: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Transport {
    Udp,
    Tcp,
}

#[derive(Debug)]
struct QueryListener {
    stop: watch::Sender<bool>,
    id: u64,
}

struct Wanted {
    at: usize,
    addr: SocketAddr,
    transport: Transport,
}

#[derive(Debug, Default)]
struct Queries {
    listening: BTreeMap<(SocketAddr, Transport), QueryListener>,
    answering: bool,
}

static NEXT_QUERY_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Debug)]
struct ProxyListener {
    at: SocketAddr,
    stop: watch::Sender<bool>,
    id: u64,
}

#[derive(Debug, Default)]
struct Proxies(BTreeMap<SocketName, ProxyListener>);

static NEXT_PROXY_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Default)]
struct Serving(BTreeMap<SocketName, Served>);

#[cfg(target_os = "linux")]
#[derive(Debug)]
struct InterfaceShared {
    sender: tokio::sync::mpsc::UnboundedSender<dns_interface::Connection>,
    receiver: tokio::sync::Mutex<tokio::sync::mpsc::UnboundedReceiver<dns_interface::Connection>>,
    task: Mutex<Option<dns_interface::InterfaceTask>>,
}

#[cfg(target_os = "linux")]
impl InterfaceShared {
    fn new() -> Self {
        let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
        Self {
            sender,
            receiver: tokio::sync::Mutex::new(receiver),
            task: Mutex::new(None),
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct DnsServing {
    store: Arc<DnsStore>,
    services: Arc<ServicesStore>,
    exposed: Arc<ExposedStore>,
    network: Arc<NetworkStore>,
    endpoint: Endpoint,
    dialled: Dialled,
    member: remote::MemberHandler,
    this: NodeId,
    ping_limit: Duration,
    dns_address: DnsAddress,
    test_root: Option<PathBuf>,
    serving: Arc<Mutex<Serving>>,
    queries: Arc<Mutex<Queries>>,
    proxies: Arc<Mutex<Proxies>>,
    dns_on: watch::Sender<bool>,
    stopping: watch::Sender<bool>,
    running: Arc<AtomicUsize>,
    drained: watch::Sender<bool>,
    refreshing: Arc<tokio::sync::Mutex<()>>,
    #[cfg(target_os = "linux")]
    interface: Arc<InterfaceShared>,
}

impl DnsServing {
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
        #[cfg(target_os = "linux")]
        let interface = Arc::new(InterfaceShared::new());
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
            test_root: config.test_root.clone(),
            serving: Arc::new(Mutex::new(Serving::default())),
            queries: Arc::new(Mutex::new(Queries::default())),
            proxies: Arc::new(Mutex::new(Proxies::default())),
            dns_on,
            stopping,
            running: Arc::new(AtomicUsize::new(0)),
            drained,
            refreshing: Arc::default(),
            #[cfg(target_os = "linux")]
            interface,
        }
    }

    pub(crate) fn set_on(&self, on: bool) -> Result<()> {
        self.store.set_on(on)?;
        if !on {
            let _ = self.dns_on.send(false);
            self.stop_query_listeners();
            #[cfg(target_os = "linux")]
            self.stop_interface();
        }
        Ok(())
    }

    fn stop_query_listeners(&self) {
        let mut queries = self.queries.lock().expect("dns queries lock");
        for (_, listener) in std::mem::take(&mut queries.listening) {
            let _ = listener.stop.send(true);
        }
        queries.answering = false;
    }

    pub(crate) async fn stop_queries(&self) {
        let _ = self.stopping.send(true);
        self.stop_query_listeners();
        #[cfg(target_os = "linux")]
        self.stop_interface();

        let mut drained = self.drained.subscribe();
        while self.running.load(Ordering::SeqCst) > 0 && !*drained.borrow_and_update() {
            let _ = drained.changed().await;
        }
    }

    pub(crate) async fn refresh(&self) {
        let _refreshing = self.refreshing.lock().await;
        let wanting = self.retire_and_want();
        #[cfg(target_os = "linux")]
        self.refresh_interface();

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

    fn retire_and_want(&self) -> Vec<(SocketName, Ipv4Addr, u16)> {
        let report = self.services.report(&self.network);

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
        let _ = self
            .store
            .assign(&fresh.into_iter().map(|(_, name)| name).collect::<Vec<_>>());

        let setup = self.setup();
        if matches!(setup, Some(Setup::Interface { .. })) {
            let names: Vec<SocketName> =
                report.iter().map(|service| service.name.clone()).collect();
            let routes = std::cell::OnceCell::new();
            let _ = self.store.assign_interface(&names, |address| {
                routed_elsewhere(routes.get_or_init(system_routes), address)
            });
        }

        let mut desired: BTreeMap<SocketName, (Ipv4Addr, u16)> = BTreeMap::new();
        if self.store.on() {
            for service in &report {
                if let Some(port) = service.port
                    && let Some(address) = self.address_for(&service.name, setup)
                    && !above_mac_limit(address)
                    && (serves_directly(setup, address, port)
                        || matches!(setup, Some(Setup::Localhost(_))))
                {
                    desired.insert(service.name.clone(), (address, port));
                }
            }
        }

        let mut serving = self.serving.lock().expect("dns serving lock");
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

    pub(crate) fn report(&self) -> Dns {
        let on = self.store.on();
        let setup = self.setup();
        let services = if on {
            self.listed()
                .into_iter()
                .map(|(name, address, port)| {
                    let interface = matches!(setup, Some(Setup::Interface { .. }));
                    let listening = if interface {
                        Self::interface_listening(self)
                    } else if let Some(at) = proxy_at(setup, address, port) {
                        self.proxies
                            .lock()
                            .expect("dns proxies lock")
                            .0
                            .get(&name)
                            .is_some_and(|proxy| proxy.at == at)
                    } else {
                        self.serving
                            .lock()
                            .expect("dns serving lock")
                            .0
                            .get(&name)
                            .is_some_and(|served| served.address == address && served.port == port)
                    };
                    let address6 = match setup {
                        Some(Setup::Interface { ipv6: true }) => dns_interface_address6(address),
                        _ => None,
                    };
                    DnsService {
                        name,
                        address,
                        address6,
                        port,
                        listening,
                    }
                })
                .collect()
        } else {
            Vec::new()
        };
        let answering = on && self.queries.lock().expect("dns queries lock").answering;

        Dns {
            on,
            address: self.dns_address.clone(),
            answering,
            services,
        }
    }

    fn setup(&self) -> Option<Setup> {
        read_setup(setup_os()?, |path| self.inside(path))
    }

    #[cfg(target_os = "linux")]
    fn interface_listening(serving: &Self) -> bool {
        serving
            .interface
            .task
            .lock()
            .expect("dns interface lock")
            .as_ref()
            .is_some_and(dns_interface::InterfaceTask::listening)
    }

    #[cfg(not(target_os = "linux"))]
    fn interface_listening(_: &Self) -> bool {
        false
    }

    #[cfg(target_os = "linux")]
    fn stop_interface(&self) {
        if let Some(task) = self
            .interface
            .task
            .lock()
            .expect("dns interface lock")
            .take()
        {
            drop(task);
        }
    }

    #[cfg(target_os = "linux")]
    fn refresh_interface(&self) {
        let desired = match self.setup() {
            Some(Setup::Interface { .. }) if self.store.on() => self.interface_name(),
            _ => None,
        };
        let mut slot = self.interface.task.lock().expect("dns interface lock");
        let replace = slot.as_mut().is_some_and(|task| {
            if desired.as_deref() == Some(task.name.as_str()) && !task.finished() {
                false
            } else {
                task.stop();
                true
            }
        });
        if replace {
            *slot = None;
        }
        if slot.is_none()
            && let Some(name) = desired
            && let Ok(task) = dns_interface::InterfaceTask::start(
                name,
                self.store.clone(),
                self.interface.sender.clone(),
            )
        {
            *slot = Some(task);
        }
    }

    #[cfg(target_os = "linux")]
    fn interface_name(&self) -> Option<String> {
        let text = std::fs::read_to_string(self.inside(DNS_SETUP_LINUX_INTERFACE_FILE)).ok()?;
        interface_settings(&text).map(|(name, _)| name)
    }

    fn inside(&self, path: &str) -> PathBuf {
        match &self.test_root {
            Some(root) => root.join(path.trim_start_matches('/')),
            None => PathBuf::from(path),
        }
    }

    fn address_for(&self, name: &SocketName, setup: Option<Setup>) -> Option<Ipv4Addr> {
        match setup {
            Some(Setup::Interface { .. }) => self.store.interface_address(name),
            _ => self.store.address(name),
        }
    }

    fn listed(&self) -> Vec<(SocketName, Ipv4Addr, u16)> {
        let setup = self.setup();
        self.services
            .report(&self.network)
            .into_iter()
            .filter_map(|service| {
                let port = service.port?;
                let address = self.address_for(&service.name, setup)?;
                Some((service.name, address, port))
            })
            .collect()
    }

    pub(crate) async fn run(self) {
        #[cfg(target_os = "linux")]
        {
            let me = self.clone();
            tokio::spawn(async move {
                let mut stopping = me.stopping.subscribe();
                if *stopping.borrow_and_update() {
                    return;
                }
                let mut receiver = me.interface.receiver.lock().await;
                loop {
                    let connection = tokio::select! {
                        changed = stopping.changed() => {
                            let _ = changed;
                            break;
                        }
                        connection = receiver.recv() => connection,
                    };
                    let Some(connection) = connection else {
                        break;
                    };
                    let me = me.clone();
                    tokio::spawn(async move {
                        let Ok(stream) = tokio::net::TcpStream::from_std(connection.stream) else {
                            return;
                        };
                        me.serve(connection.name, stream).await;
                    });
                }
            });
        }
        loop {
            self.refresh().await;
            tokio::time::sleep(TICK).await;
        }
    }

    async fn accept_loop(
        self,
        name: SocketName,
        listener: TcpListener,
        stop: watch::Receiver<bool>,
        id: u64,
    ) {
        self.serve_name(&name, &listener, stop).await;
        self.serving
            .lock()
            .expect("dns serving lock")
            .0
            .retain(|_, served| served.id != id);
    }

    async fn serve_name(
        &self,
        name: &SocketName,
        listener: &TcpListener,
        stop: watch::Receiver<bool>,
    ) {
        accept_until_stopped(listener, stop, |stream| {
            let me = self.clone();
            let name = name.clone();
            tokio::spawn(async move { me.serve(name, stream).await });
        })
        .await;
    }

    async fn serve(&self, name: SocketName, stream: TcpStream) {
        if !self.store.on() {
            return;
        }
        let nodes: Vec<NodeId> = self
            .services
            .report(&self.network)
            .into_iter()
            .find(|service| service.name == name)
            .map_or_default(|service| service.nodes);

        let mut nodes = nodes.into_iter().peekable();
        let mut stream = Some(stream);
        while let Some(node) = nodes.next() {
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
    }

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

    async fn refresh_queries(&self) {
        let on = self.store.on();
        let addrs = self.dns_address.socket_addrs();
        let localhost = self.dns_address.is_localhost();

        if !on {
            self.stop_query_listeners();
            return;
        }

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

        let mut absent_from = Vec::new();
        for wanted in wanting {
            let bound = timeout(BIND_LIMIT, self.bind_query(wanted.addr, wanted.transport)).await;
            let listener = match bound {
                Ok(Ok(listener)) => listener,
                Ok(Err(err)) => {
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
                Err(_) => continue,
            };
            let mut queries = self.queries.lock().expect("dns queries lock");
            queries
                .listening
                .entry((wanted.addr, wanted.transport))
                .or_insert(listener);
        }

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

    async fn serve_udp(self, socket: UdpSocket, stop: watch::Receiver<bool>, id: u64) {
        let stopped = stopped(stop);
        tokio::pin!(stopped);
        let mut buffer = vec![0u8; MAX_MESSAGE];
        loop {
            tokio::select! {
                () = &mut stopped => break,
                received = socket.recv_from(&mut buffer) => {
                    let Ok((len, from)) = received else {
                        break;
                    };
                    let Some(answer) = self.answer(&buffer[..len]) else {
                        continue;
                    };
                    let _ = socket.send_to(&answer, from).await;
                }
            }
        }
        self.retire_query(id);
    }

    async fn serve_tcp(self, listener: TcpListener, stop: watch::Receiver<bool>, id: u64) {
        accept_until_stopped(&listener, stop, |stream| {
            let me = self.clone();
            let task = QueryTask::new(&self);
            tokio::spawn(async move {
                let _task = task;
                me.serve_connection(stream).await;
            });
        })
        .await;
        self.retire_query(id);
    }

    async fn serve_connection(self, mut stream: TcpStream) {
        let mut stopping = self.stopping.subscribe();
        if *stopping.borrow_and_update() {
            return;
        }
        let mut dns_on = self.dns_on.subscribe();
        loop {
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

    fn answer(&self, bytes: &[u8]) -> Option<Vec<u8>> {
        if !self.store.on() {
            return None;
        }
        let query = Query::parse(bytes)?;
        Some(encode(&query, self.outcome(&query)))
    }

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
        match question.qtype {
            A => Outcome::A(address),
            AAAA => match self.setup() {
                Some(Setup::Interface { ipv6: true }) => {
                    dns_interface_address6(address).map_or(Outcome::NoRecords, Outcome::Aaaa)
                }
                _ => Outcome::NoRecords,
            },
            _ => Outcome::NoRecords,
        }
    }

    fn retire_query(&self, id: u64) {
        self.queries
            .lock()
            .expect("dns queries lock")
            .listening
            .retain(|_, listener| listener.id != id);
    }

    async fn refresh_proxies(&self) {
        let setup = self.setup().filter(|_| self.store.on());
        let desired: BTreeMap<SocketName, SocketAddr> = self
            .listed()
            .into_iter()
            .filter_map(|(name, address, port)| Some((name, proxy_at(setup, address, port)?)))
            .collect();

        let wanting: Vec<(SocketName, SocketAddr)> = {
            let mut proxies = self.proxies.lock().expect("dns proxies lock");
            proxies.0.retain(|name, proxy| {
                let kept = desired.get(name) == Some(&proxy.at);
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

        for (name, at) in wanting {
            let bound = timeout(BIND_LIMIT, TcpListener::bind(at)).await;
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
                .or_insert(ProxyListener { at, stop, id });
        }
    }

    async fn proxy_accept_loop(
        self,
        name: SocketName,
        listener: TcpListener,
        stop: watch::Receiver<bool>,
        id: u64,
    ) {
        self.serve_name(&name, &listener, stop).await;
        self.retire_proxy(id);
    }

    fn retire_proxy(&self, id: u64) {
        self.proxies
            .lock()
            .expect("dns proxies lock")
            .0
            .retain(|_, listener| listener.id != id);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Setup {
    Localhost(u16),
    Aliases(u16),
    Interface { ipv6: bool },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SetupOs {
    Mac,
    Linux,
}

fn setup_os() -> Option<SetupOs> {
    if cfg!(target_os = "macos") {
        Some(SetupOs::Mac)
    } else if cfg!(target_os = "linux") {
        Some(SetupOs::Linux)
    } else {
        None
    }
}

fn read_setup(os: SetupOs, inside: impl Fn(&str) -> PathBuf) -> Option<Setup> {
    let port = |file: &str| -> Option<u16> {
        std::fs::read_to_string(inside(file))
            .ok()?
            .trim()
            .parse()
            .ok()
    };
    match os {
        SetupOs::Mac if inside(DNS_SETUP_PLIST).exists() => port(DNS_SETUP_FIRST_PORT_FILE)
            .map(Setup::Localhost)
            .or_else(|| port(DNS_SETUP_PORT_FILE).map(Setup::Aliases)),
        SetupOs::Linux if inside(DNS_SETUP_UNIT_FILE).exists() => {
            if inside(DNS_SETUP_LINUX_INTERFACE_FILE).exists() {
                std::fs::read_to_string(inside(DNS_SETUP_LINUX_INTERFACE_FILE))
                    .ok()
                    .and_then(|text| interface_settings(&text))
                    .map(|(_, ipv6)| Setup::Interface { ipv6 })
            } else {
                port(DNS_SETUP_LINUX_PORT_FILE).map(Setup::Aliases)
            }
        }
        _ => None,
    }
}

fn interface_settings(text: &str) -> Option<(String, bool)> {
    let mut name = None;
    let mut ipv4_route = false;
    let mut ipv6_route = false;
    for line in text.lines() {
        match line.split_once(' ') {
            Some(("interface", value)) if !value.is_empty() => name = Some(value.to_owned()),
            Some(("route", "100.77.0.0/24")) => ipv4_route = true,
            Some(("route", "fd6e:6f6f:7300:77::/64")) => ipv6_route = true,
            _ => {}
        }
    }
    let name = name?;
    ipv4_route.then_some((name, ipv6_route))
}

fn proxy_at(setup: Option<Setup>, address: Ipv4Addr, port: u16) -> Option<SocketAddr> {
    match setup? {
        Setup::Localhost(first) => {
            let port = dns_setup_port(first, address)?;
            Some(SocketAddr::from((Ipv4Addr::LOCALHOST, port)))
        }
        Setup::Aliases(setup_port) => {
            let in_range =
                (DNS_SETUP_FIRST_ADDRESS..=Ipv4Addr::from(LAST_ADDRESS)).contains(&address);
            (in_range && port != setup_port).then(|| SocketAddr::from((address, setup_port)))
        }
        Setup::Interface { .. } => None,
    }
}

fn serves_directly(setup: Option<Setup>, address: Ipv4Addr, port: u16) -> bool {
    match setup {
        Some(Setup::Localhost(_)) => proxy_at(setup, address, port).is_none(),
        Some(Setup::Interface { .. }) => false,
        _ => true,
    }
}

fn above_mac_limit(address: Ipv4Addr) -> bool {
    cfg!(target_os = "macos") && address > DNS_SETUP_LAST_ADDRESS
}

fn system_routes() -> String {
    ["/usr/sbin/ip", "/usr/bin/ip", "/sbin/ip", "/bin/ip"]
        .into_iter()
        .find_map(|ip| {
            Command::new(ip)
                .args(["-4", "route", "show", "table", "all"])
                .output()
                .ok()
                .filter(|output| output.status.success())
        })
        .map_or_else(String::new, |output| {
            String::from_utf8_lossy(&output.stdout).into_owned()
        })
}

fn routed_elsewhere(routes: &str, address: Ipv4Addr) -> bool {
    routes.lines().any(|line| {
        let mut words = line.split_whitespace().peekable();
        if words.peek().is_some_and(|word| ROUTE_TYPES.contains(word)) {
            words.next();
        }
        let Some((net, prefix)) = words.next().and_then(route_net) else {
            return false;
        };
        let dev = line
            .split_whitespace()
            .skip_while(|word| *word != "dev")
            .nth(1);
        prefix > DNS_INTERFACE_NET_PREFIX
            && dev != Some(DNS_INTERFACE)
            && u32::from(address) >> (32 - u32::from(prefix))
                == u32::from(net) >> (32 - u32::from(prefix))
    })
}

const ROUTE_TYPES: [&str; 9] = [
    "unicast",
    "local",
    "broadcast",
    "multicast",
    "anycast",
    "blackhole",
    "unreachable",
    "prohibit",
    "throw",
];

fn route_net(text: &str) -> Option<(Ipv4Addr, u8)> {
    let (net, prefix) = text.split_once('/').unwrap_or((text, "32"));
    let prefix: u8 = prefix.parse().ok()?;
    (prefix <= 32).then_some((net.parse().ok()?, prefix))
}

async fn read_query(stream: &mut TcpStream) -> io::Result<Vec<u8>> {
    let mut len = [0u8; 2];
    stream.read_exact(&mut len).await?;
    let mut query = vec![0u8; u16::from_be_bytes(len) as usize];
    stream.read_exact(&mut query).await?;
    Ok(query)
}

#[derive(Debug)]
struct Query {
    id: u16,
    rd: bool,
    question: Question,
}

#[derive(Debug)]
struct Question {
    labels: Vec<Vec<u8>>,
    qtype: u16,
    class: u16,
}

impl Query {
    fn parse(bytes: &[u8]) -> Option<Self> {
        let mut reader = Reader { bytes, at: 0 };
        let id = reader.u16()?;
        let flags = reader.u16()?;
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
        for count in &counts[1..] {
            for _ in 0..*count {
                reader.record()?;
            }
        }
        if reader.at != bytes.len() {
            return None;
        }

        let rd = flags & RD != 0;
        Some(Query {
            id,
            rd,
            question: question?,
        })
    }
}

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

    fn name(&mut self) -> Option<Vec<Vec<u8>>> {
        let mut labels = Vec::new();
        let mut total = 0;
        loop {
            let len = *self.bytes.get(self.at)?;
            self.at += 1;
            total += len as usize + 1;
            if total > 255 {
                return None;
            }
            if len == 0 {
                return Some(labels);
            }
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    A(Ipv4Addr),
    Aaaa(Ipv6Addr),
    NoRecords,
    NxDomain,
    Refused,
}

const QR: u16 = 0x8000;
const AA: u16 = 0x0400;
const RD: u16 = 0x0100;

const NOERROR: u16 = 0;
const NXDOMAIN: u16 = 3;
const REFUSED: u16 = 5;

const A: u16 = 1;

const AAAA: u16 = 28;

const IN: u16 = 1;

fn encode(query: &Query, outcome: Outcome) -> Vec<u8> {
    let (authoritative, rcode) = match &outcome {
        Outcome::A(_) | Outcome::Aaaa(_) | Outcome::NoRecords => (AA, NOERROR),
        Outcome::NxDomain => (AA, NXDOMAIN),
        Outcome::Refused => (0, REFUSED),
    };
    let flags = QR | authoritative | rcode | if query.rd { RD } else { 0 };

    let answers = match &outcome {
        Outcome::A(_) | Outcome::Aaaa(_) => 1,
        _ => 0,
    };
    let mut bytes = Vec::new();
    for value in [query.id, flags, 1, answers, 0, 0] {
        bytes.extend_from_slice(&value.to_be_bytes());
    }
    encode_name(&query.question.labels, &mut bytes);
    bytes.extend_from_slice(&query.question.qtype.to_be_bytes());
    bytes.extend_from_slice(&query.question.class.to_be_bytes());
    let record = match outcome {
        Outcome::A(address) => Some((A, address.octets().to_vec())),
        Outcome::Aaaa(address) => Some((AAAA, address.octets().to_vec())),
        _ => None,
    };
    if let Some((rtype, data)) = record {
        encode_name(&query.question.labels, &mut bytes);
        bytes.extend_from_slice(&rtype.to_be_bytes());
        bytes.extend_from_slice(&IN.to_be_bytes());
        bytes.extend_from_slice(&TTL.to_be_bytes());
        bytes.extend_from_slice(&u16::try_from(data.len()).unwrap_or(u16::MAX).to_be_bytes());
        bytes.extend_from_slice(&data);
    }
    bytes
}

fn encode_name(labels: &[Vec<u8>], bytes: &mut Vec<u8>) {
    for label in labels {
        bytes.push(u8::try_from(label.len()).expect("a label of at most 63 bytes"));
        bytes.extend_from_slice(label);
    }
    bytes.push(0);
}

async fn accept_until_stopped(
    listener: &TcpListener,
    stop: watch::Receiver<bool>,
    mut accepted: impl FnMut(TcpStream),
) {
    let stopped = stopped(stop);
    tokio::pin!(stopped);
    loop {
        tokio::select! {
            () = &mut stopped => break,
            next = listener.accept() => match next {
                Ok((stream, _)) => accepted(stream),
                Err(_) => break,
            },
        }
    }
}

async fn stopped(mut stop: watch::Receiver<bool>) {
    loop {
        if *stop.borrow_and_update() {
            return;
        }
        if stop.changed().await.is_err() {
            return;
        }
    }
}

struct QueryTask {
    running: Arc<AtomicUsize>,
    drained: watch::Sender<bool>,
}

impl QueryTask {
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
            let _ = self.drained.send(true);
        }
    }
}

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
    let mut interface = BTreeMap::new();
    for entry in stored.interface {
        let name: SocketName = entry.name.parse().ok()?;
        interface.insert(name, entry.address);
    }
    let mut learned = Vec::new();
    for name in stored.learned {
        let name: SocketName = name.parse().ok()?;
        if !learned.contains(&name) {
            learned.push(name);
        }
    }
    let mut by_address: Vec<_> = assigned.iter().collect();
    by_address.sort_by_key(|(_, address)| **address);
    for (name, _) in by_address {
        if !learned.contains(name) {
            learned.push(name.clone());
        }
    }
    for name in interface.keys() {
        if !learned.contains(name) {
            learned.push(name.clone());
        }
    }

    Some(Kept {
        on: stored.on,
        assigned,
        interface,
        learned,
    })
}

fn write_file(path: &Path, kept: &Kept) -> Result<()> {
    if !kept.on && kept.assigned.is_empty() && kept.interface.is_empty() && kept.learned.is_empty()
    {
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
        interface: kept
            .interface
            .iter()
            .map(|(name, address)| StoredAssignment {
                name: name.to_string(),
                address: *address,
            })
            .collect(),
        learned: kept.learned.iter().map(ToString::to_string).collect(),
    };
    fs::write_json(path, &stored)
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

    const NAMED: Ipv4Addr = Ipv4Addr::new(127, 77, 0, 3);

    fn at(address: Ipv4Addr, port: u16) -> SocketAddr {
        SocketAddr::from((address, port))
    }

    #[test]
    fn a_mac_setup_sends_each_setup_address_to_its_own_port_on_localhost_at_every_port() {
        let setup = Some(Setup::Localhost(40_000));
        for port in [80, 40_000, 40_002] {
            assert_eq!(
                proxy_at(setup, NAMED, port),
                Some(at(Ipv4Addr::LOCALHOST, 40_002))
            );
            assert!(!serves_directly(setup, NAMED, port), "port {port}");
        }
    }

    #[test]
    fn a_mac_setup_leaves_addresses_past_127_77_0_254_alone() {
        let setup = Some(Setup::Localhost(40_000));
        let past = Ipv4Addr::new(127, 77, 1, 1);
        assert_eq!(proxy_at(setup, past, 80), None);
        assert!(serves_directly(setup, past, 80));
    }

    #[test]
    fn an_aliases_setup_sends_other_ports_to_the_setup_port_of_the_same_address() {
        let setup = Some(Setup::Aliases(40_000));
        let far = Ipv4Addr::new(127, 77, 255, 254);
        assert_eq!(proxy_at(setup, NAMED, 80), Some(at(NAMED, 40_000)));
        assert_eq!(proxy_at(setup, far, 80), Some(at(far, 40_000)));
        assert_eq!(
            proxy_at(setup, NAMED, 40_000),
            None,
            "the setup port itself"
        );
        assert_eq!(proxy_at(setup, Ipv4Addr::new(127, 78, 0, 1), 80), None);
        assert!(serves_directly(setup, NAMED, 80));
        assert!(serves_directly(setup, NAMED, 40_000));
    }

    fn flat(dir: &TempDir, path: &str) -> PathBuf {
        dir.path().join(path.replace('/', "_"))
    }

    fn read_in(os: SetupOs, files: &[(&str, &str)]) -> Option<Setup> {
        let dir = TempDir::new().expect("a temp dir");
        for (path, text) in files {
            std::fs::write(flat(&dir, path), text).expect("write the file");
        }
        read_setup(os, |path| flat(&dir, path))
    }

    #[test]
    fn a_mac_setup_with_a_first_port_sends_to_localhost_ports() {
        let new = [
            (DNS_SETUP_PLIST, ""),
            (DNS_SETUP_FIRST_PORT_FILE, "40100\n"),
        ];
        assert_eq!(read_in(SetupOs::Mac, &new), Some(Setup::Localhost(40_100)));
        let both = [
            (DNS_SETUP_PLIST, ""),
            (DNS_SETUP_FIRST_PORT_FILE, "40100\n"),
            (DNS_SETUP_PORT_FILE, "40000\n"),
        ];
        assert_eq!(read_in(SetupOs::Mac, &both), Some(Setup::Localhost(40_100)));
    }

    #[test]
    fn an_older_mac_setup_with_only_a_port_keeps_its_aliases() {
        let old = [(DNS_SETUP_PLIST, ""), (DNS_SETUP_PORT_FILE, "40000\n")];
        assert_eq!(read_in(SetupOs::Mac, &old), Some(Setup::Aliases(40_000)));
    }

    #[test]
    fn a_setup_without_its_marker_or_port_is_no_setup() {
        let unmarked = [
            (DNS_SETUP_FIRST_PORT_FILE, "40100\n"),
            (DNS_SETUP_PORT_FILE, "40000\n"),
            (DNS_SETUP_LINUX_PORT_FILE, "40000\n"),
        ];
        assert_eq!(read_in(SetupOs::Mac, &unmarked), None);
        assert_eq!(read_in(SetupOs::Linux, &unmarked), None);
        assert_eq!(read_in(SetupOs::Mac, &[(DNS_SETUP_PLIST, "")]), None);
        assert_eq!(read_in(SetupOs::Linux, &[(DNS_SETUP_UNIT_FILE, "")]), None);
    }

    #[test]
    fn a_linux_setup_keeps_its_aliases() {
        let linux = [
            (DNS_SETUP_UNIT_FILE, ""),
            (DNS_SETUP_LINUX_PORT_FILE, " 40001\n"),
        ];
        assert_eq!(
            read_in(SetupOs::Linux, &linux),
            Some(Setup::Aliases(40_001))
        );
        let mac = [
            (DNS_SETUP_PLIST, ""),
            (DNS_SETUP_FIRST_PORT_FILE, "40100\n"),
        ];
        assert_eq!(read_in(SetupOs::Linux, &mac), None);
    }

    #[test]
    fn without_a_setup_every_name_is_served_directly() {
        assert_eq!(proxy_at(None, NAMED, 80), None);
        assert!(serves_directly(None, NAMED, 80));
    }

    #[test]
    fn a_first_address_above_the_range_gives_no_address() {
        let dir = TempDir::new().expect("a temp dir");
        let store = store(&dir, Ipv4Addr::new(127, 200, 0, 1));
        let names = names(&["web"]);

        store.assign(&names).expect("assign the name");

        assert_eq!(store.address(&names[0]), None);
    }

    fn a_query() -> Vec<u8> {
        let mut bytes = vec![
            0x12, 0x34, 0x01, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        ];
        for label in ["web", "reno", "noos"] {
            bytes.push(u8::try_from(label.len()).expect("a short label"));
            bytes.extend_from_slice(label.as_bytes());
        }
        bytes.push(0);
        bytes.extend_from_slice(&[0x00, 0x01, 0x00, 0x01]);
        bytes
    }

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

    fn message(counts: [u16; 4], body: &[u8]) -> Vec<u8> {
        let mut bytes = vec![0x12, 0x34];
        bytes.extend_from_slice(&0x0100u16.to_be_bytes());
        for count in counts {
            bytes.extend_from_slice(&count.to_be_bytes());
        }
        bytes.extend_from_slice(body);
        bytes
    }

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

        let mut no_rd = a_query();
        no_rd[2] &= 0xfe;
        let query = Query::parse(&no_rd).expect("a query");
        let answer = encode(&query, Outcome::NxDomain);
        assert_eq!(
            u16::from_be_bytes([answer[2], answer[3]]),
            QR | AA | NXDOMAIN
        );
    }

    #[test]
    fn a_response_gets_no_answer() {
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

        let mut response = a_query();
        response[2] |= 0x80;
        assert!(Query::parse(&response).is_none(), "QR set");
    }

    #[test]
    fn a_name_of_255_bytes_is_a_query_and_256_is_not() {
        let name = |lengths: [usize; 4]| {
            let mut bytes = Vec::new();
            for len in lengths {
                bytes.push(u8::try_from(len).expect("a label of 63 bytes at most"));
                bytes.extend(std::iter::repeat_n(b'a', len));
            }
            bytes.push(0);
            bytes.extend_from_slice(&[0x00, 0x01, 0x00, 0x01]);
            let mut message = vec![
                0x12, 0x34, 0x01, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            ];
            message.extend_from_slice(&bytes);
            message
        };

        assert!(Query::parse(&name([63, 63, 63, 61])).is_some(), "255 bytes");
        assert!(Query::parse(&name([63, 63, 63, 62])).is_none(), "256 bytes");
    }

    const PEER: Ipv4Addr = Ipv4Addr::new(100, 77, 0, 5);

    #[test]
    fn an_address_another_interface_has_a_more_specific_route_for_is_routed_elsewhere() {
        for routes in [
            "local 100.77.0.5 dev noos-peer0 table local proto kernel scope host src 100.77.0.5",
            "100.77.0.5 dev noos-peer0 scope link",
            "100.77.0.5/32 dev noos-peer0 table 5277",
            "unicast 100.77.0.4/30 dev tailscale0 table 52",
            "100.77.0.0/25 via 10.0.0.1 dev eth0",
        ] {
            assert!(routed_elsewhere(routes, PEER), "{routes}");
        }
    }

    #[test]
    fn routes_no_more_specific_than_noos0_or_through_it_leave_an_address_free() {
        for routes in [
            "",
            "default via 10.0.0.1 dev eth0 proto dhcp",
            "100.64.0.0/10 dev tailscale0 table 52",
            "100.77.0.0/24 dev noos0 scope link",
            "100.77.0.0/24 dev eth0 scope link",
            "local 100.77.0.5 dev noos0 table local proto kernel scope host src 100.77.0.5",
            "100.77.0.6 dev noos-peer0 scope link",
            "100.77.0.128/25 dev eth0",
            "broadcast 10.0.0.255 dev eth0 table local proto kernel scope link src 10.0.0.2",
            "100.77.0.5/33 dev eth0",
            "not-an-address dev eth0",
        ] {
            assert!(!routed_elsewhere(routes, PEER), "{routes}");
        }
    }

    #[test]
    fn any_line_of_the_routes_can_take_an_address() {
        let routes = "default via 10.0.0.1 dev eth0\n100.77.0.5 dev noos-peer0\n";
        assert!(routed_elsewhere(routes, PEER));
        assert!(!routed_elsewhere(routes, Ipv4Addr::new(100, 77, 0, 6)));
    }

    fn on_interface(n: u8) -> Ipv4Addr {
        Ipv4Addr::new(100, 77, 0, n)
    }

    #[test]
    fn a_name_whose_address_another_interface_takes_a_route_for_moves_to_a_free_one() {
        let dir = TempDir::new().expect("a temp dir");
        let store = store(&dir, Ipv4Addr::new(127, 77, 0, 1));
        let names = names(&["web", "db"]);
        store
            .assign_interface(&names, |_| false)
            .expect("give the names addresses");
        assert_eq!(store.interface_address(&names[0]), Some(on_interface(1)));
        assert_eq!(store.interface_address(&names[1]), Some(on_interface(2)));

        store
            .assign_interface(&names, |address| address == on_interface(1))
            .expect("look at the routes again");

        assert_eq!(
            store.interface_address(&names[0]),
            Some(on_interface(3)),
            "web leaves the address the peer has a route for"
        );
        assert_eq!(
            store.interface_address(&names[1]),
            Some(on_interface(2)),
            "db keeps its address"
        );
    }

    #[test]
    fn a_name_moves_off_a_routed_address_after_the_node_restarts() {
        let dir = TempDir::new().expect("a temp dir");
        let names = names(&["web", "db"]);
        {
            let store = store(&dir, Ipv4Addr::new(127, 77, 0, 1));
            store
                .assign_interface(&names, |_| false)
                .expect("give the names addresses");
        }

        let store = store(&dir, Ipv4Addr::new(127, 77, 0, 1));
        assert_eq!(store.interface_address(&names[1]), Some(on_interface(2)));
        store
            .assign_interface(&names, |address| address == on_interface(2))
            .expect("look at the routes after the restart");

        assert_eq!(store.interface_address(&names[0]), Some(on_interface(1)));
        assert_eq!(store.interface_address(&names[1]), Some(on_interface(3)));
        let again = self::store(&dir, Ipv4Addr::new(127, 77, 0, 1));
        assert_eq!(
            again.interface_address(&names[1]),
            Some(on_interface(3)),
            "the move is kept"
        );
    }

    #[test]
    fn a_name_not_served_now_leaves_a_routed_address_too() {
        let dir = TempDir::new().expect("a temp dir");
        let store = store(&dir, Ipv4Addr::new(127, 77, 0, 1));
        let both = names(&["web", "db"]);
        store
            .assign_interface(&both, |_| false)
            .expect("give the names addresses");

        store
            .assign_interface(&both[1..], |address| address == on_interface(1))
            .expect("look at the routes with web gone");

        assert_eq!(store.interface_address(&both[0]), None);
        store
            .assign_interface(&both, |address| address == on_interface(1))
            .expect("web comes back");
        assert_eq!(store.interface_address(&both[0]), Some(on_interface(3)));
    }
}
