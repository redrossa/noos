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
    Config, Error, Invite, NetworkMode, NodeId, Result, Shared, SocketName,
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
    network_name::{NETWORK_NAME_ALPN, NetworkNameHandler, NetworkNameStore},
    network_store::NetworkStore,
    network_store::Removal,
    probe::{Meter, Os, Probe},
    protocol::{
        Failure, PROTOCOL_VERSION, Reply, ReportedDnsService, ReportedHardware, ReportedMember,
        ReportedNode, ReportedService, ReportedSocket, ReportedUsage, Request,
    },
    remote::{self, JoinBudget, JoinHandler},
    removals::{REMOVALS_ALPN, RemovalsHandler},
    resources::{self, HardwareStore, RESOURCES_ALPN, ResourcesHandler},
    run::{RUN_ALPN, RunHandler},
    runs_log::RunsLog,
    services::{SERVICES_ALPN, ServicesHandler, ServicesStore},
    sockets::{Duplex, ExposedStore, Exposing},
    usage::{USAGE_ALPN, UsageHandler, UsageStore},
};

const RELAY_WAIT: Duration = Duration::from_secs(3);

const CLOSE_WAIT: Duration = Duration::from_secs(1);

#[derive(Debug)]
pub struct Node {
    endpoint: Endpoint,
    config: Config,
    lock: NodeLock,
    shutdown_tx: watch::Sender<bool>,
    shutdown_rx: watch::Receiver<bool>,
    invites: Arc<InviteSlot>,
    router: Router,
    accept: JoinHandle<()>,
    closed: mpsc::Receiver<()>,
    start_up: JoinHandle<()>,
    probing: AbortOnDrop,
    sharing: Option<JoinHandle<()>>,
    removing: Option<JoinHandle<()>>,
    measuring: Option<JoinHandle<()>>,
    naming: Option<JoinHandle<()>>,
    named: Option<JoinHandle<()>>,
    dnsd: JoinHandle<()>,
    dns: DnsServing,
    net_named: Option<JoinHandle<()>>,
    #[cfg(unix)]
    tree: Option<TreeServer>,
    tcp_tree: Option<TcpTreeServer>,
}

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

fn tree_token() -> String {
    use rand::Rng;
    use std::fmt::Write as _;

    let mut bytes = [0u8; 16];
    rand::rng().fill_bytes(&mut bytes);
    bytes.iter().fold(String::new(), |mut token, byte| {
        let _ = write!(token, "{byte:02x}");
        token
    })
}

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

#[derive(Debug)]
struct RemoveOnDrop(Option<std::path::PathBuf>);

impl RemoveOnDrop {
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

#[derive(Debug)]
struct AbortOnDrop(JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

struct Opened {
    lock: NodeLock,
    tree_listeners: Option<Vec<tokio::net::TcpListener>>,
    secret_key: SecretKey,
    stores: Stores,
}

struct Stores {
    network: Arc<NetworkStore>,
    exposed: Arc<ExposedStore>,
    services: Arc<ServicesStore>,
    names: Arc<NamesStore>,
    network_name: Arc<NetworkNameStore>,
    accept_runs: Arc<AcceptRuns>,
}

impl Opened {
    async fn open(config: &Config) -> Result<Opened> {
        config.create_data_dir()?;

        let lock = NodeLock::acquire(config)?;

        crate::folder::remove_all(&config.runs_path());

        fs::remove_if_present(&config.tree_token_path())?;
        let tree_listeners = match &config.tree_address {
            Some(address) => Some(crate::ninep::bind_tcp(address).await?),
            None => None,
        };

        let secret_key = load_or_create_secret_key(&config.secret_key_path())?;
        let stores = Stores::open(config, NodeId::from(secret_key.public()))?;

        Ok(Opened {
            lock,
            tree_listeners,
            secret_key,
            stores,
        })
    }
}

impl Stores {
    fn open(config: &Config, this: NodeId) -> Result<Stores> {
        let network = Arc::new(NetworkStore::open(config.network_path(), this)?);

        let exposed = Arc::new(
            ExposedStore::open(config.exposed_path(), &config.data_dir)?
                .clocked(config.test_exposed_at),
        );
        let services = Arc::new(ServicesStore::open(
            config.services_path(),
            Arc::clone(&exposed),
            this,
            config.shares(Shared::ExposureTimes),
        ));

        let hostname = match &config.test_hostname {
            Some(hostname) => Some(hostname.clone()),
            None => names::machine_hostname(),
        };
        let names = Arc::new(
            NamesStore::open(config.name_path(), hostname.as_deref()).held(
                config.test_names_answer_hold.clone(),
                config.test_names_message_hold.clone(),
                config.test_names_idle.clone(),
            ),
        );

        let network_name = Arc::new(NetworkNameStore::new(Arc::clone(&network)).holding(
            crate::config::network_name_hold(|name| std::env::var(name).ok())?,
        ));

        let accept_runs = AcceptRuns::open(config.accept_runs_path(), &network)?;

        Ok(Stores {
            network,
            exposed,
            services,
            names,
            network_name,
            accept_runs,
        })
    }
}

struct Probed {
    hardware: Arc<HardwareStore>,
    usage: Arc<UsageStore>,
    probing: AbortOnDrop,
}

impl Probed {
    fn start(config: &Config) -> (Probed, Option<Meter>) {
        let probe = Probe::new(
            Os::host(),
            config.test_root.clone(),
            config.tool_path.clone(),
        );
        let hardware = Arc::new(HardwareStore::open(config.resources_path()));
        let meter = config
            .shares(Shared::Usage)
            .then(|| Meter::start(probe.clone()));
        let usage = Arc::new(UsageStore::default());
        let probing = {
            let hardware = Arc::clone(&hardware);
            AbortOnDrop(tokio::spawn(async move {
                hardware.set_own(probe.hardware().await);
            }))
        };
        let probed = Probed {
            hardware,
            usage,
            probing,
        };
        (probed, meter)
    }
}

struct Handlers {
    member: remote::MemberHandler,
    resources: Option<ResourcesHandler>,
    removals: RemovalsHandler,
    services: Option<ServicesHandler>,
    names: Option<NamesHandler>,
    network_name: Option<NetworkNameHandler>,
    usage: Option<(UsageHandler, Meter)>,
}

impl Handlers {
    fn new(
        config: &Config,
        stores: &Stores,
        probed: &Probed,
        meter: Option<Meter>,
        connections: &Connections,
        (endpoint, dialled): (&Endpoint, &Dialled),
    ) -> Handlers {
        let network = &stores.network;
        let resources = config.shares(Shared::Hardware).then(|| {
            ResourcesHandler::new(
                Arc::clone(network),
                Arc::clone(&probed.hardware),
                endpoint.clone(),
                dialled.clone(),
            )
        });
        let services = config.shares(Shared::Services).then(|| {
            ServicesHandler::new(
                Arc::clone(network),
                Arc::clone(&stores.services),
                endpoint.clone(),
                dialled.clone(),
            )
        });
        let names = config.shares(Shared::Names).then(|| {
            NamesHandler::new(
                Arc::clone(network),
                Arc::clone(&stores.names),
                endpoint.clone(),
                dialled.clone(),
            )
        });
        let network_name = config.shares(Shared::NetworkName).then(|| {
            NetworkNameHandler::new(
                Arc::clone(network),
                Arc::clone(&stores.network_name),
                endpoint.clone(),
                dialled.clone(),
            )
        });
        let usage = meter.map(|meter| {
            let handler = UsageHandler::new(
                Arc::clone(network),
                Arc::clone(&probed.usage),
                endpoint.clone(),
                dialled.clone(),
            );
            (handler, meter)
        });
        Handlers {
            member: remote::MemberHandler::new(
                Arc::clone(network),
                connections.clone(),
                endpoint.clone(),
            ),
            resources,
            removals: RemovalsHandler::new(
                Arc::clone(network),
                Arc::clone(&probed.hardware),
                connections.clone(),
                endpoint.clone(),
                dialled.clone(),
            ),
            services,
            names,
            network_name,
            usage,
        }
    }

    fn router(
        &self,
        config: &Config,
        stores: &Stores,
        endpoint: &Endpoint,
        invites: &Arc<InviteSlot>,
    ) -> Router {
        let network = &stores.network;
        let mut router = Router::builder(endpoint.clone())
            .accept(
                remote::JOIN_ALPN,
                JoinHandler::new(
                    Arc::clone(network),
                    Arc::clone(invites),
                    endpoint.clone(),
                    config.announce_timeout,
                    config.join_limit,
                    self.member.clone(),
                ),
            )
            .accept(remote::MEMBER_ALPN, self.member.clone());
        if let Some(resources) = &self.resources {
            router = router.accept(RESOURCES_ALPN, resources.clone());
        }
        if config.shares(Shared::Removals) {
            router = router.accept(REMOVALS_ALPN, self.removals.clone());
        }
        if config.shares(Shared::Sockets) {
            router = router.accept(
                FORWARD_ALPN,
                ForwardHandler::new(
                    Arc::clone(network),
                    Arc::clone(&stores.exposed),
                    FORWARD_ALPN,
                ),
            );
            router = router.accept(
                CONNECT_ALPN,
                ForwardHandler::new(
                    Arc::clone(network),
                    Arc::clone(&stores.exposed),
                    CONNECT_ALPN,
                ),
            );
        }
        if config.shares(Shared::Runs) {
            router = router.accept(
                RUN_ALPN,
                RunHandler::new(
                    Arc::clone(network),
                    Arc::clone(&stores.accept_runs),
                    Arc::new(RunsLog::new(config.runs_log_path())),
                    config.runs_path(),
                ),
            );
        }
        if let Some(handler) = &self.services {
            router = router.accept(SERVICES_ALPN, handler.clone());
        }
        if let Some(handler) = &self.names {
            router = router.accept(names::NAMES_ALPN, handler.clone());
        }
        if let Some(handler) = &self.network_name {
            router = router.accept(NETWORK_NAME_ALPN, handler.clone());
        }
        if let Some((handler, _)) = &self.usage {
            router = router.accept(USAGE_ALPN, handler.clone());
        }
        router.spawn()
    }
}

fn dns_serving(
    config: &Config,
    stores: &Stores,
    endpoint: &Endpoint,
    dialled: &Dialled,
    handlers: &Handlers,
) -> DnsServing {
    let dns = Arc::new(DnsStore::open(config.dns_path(), config.dns_addresses));
    DnsServing::new(
        dns,
        Arc::clone(&stores.services),
        Arc::clone(&stores.exposed),
        Arc::clone(&stores.network),
        remote::Dialler {
            endpoint,
            dialled,
            members: &handlers.member,
        },
        config,
    )
}

fn network_tree(
    config: &Config,
    stores: &Stores,
    probed: &Probed,
    endpoint: &Endpoint,
    handlers: &Handlers,
) -> Arc<crate::tree::NetworkTree> {
    Arc::new(crate::tree::NetworkTree {
        this: NodeId::from(endpoint.id()),
        endpoint: endpoint.clone(),
        store: Arc::clone(&stores.network),
        hardware: Arc::clone(&probed.hardware),
        usage: Arc::clone(&probed.usage),
        exposed: Arc::clone(&stores.exposed),
        member: handlers.member.clone(),
        ping_limit: config.ping_limit,
        runs: crate::tree_runs::TreeRuns::new(config.clone(), NodeId::from(endpoint.id())),
    })
}

struct Bound {
    #[cfg(unix)]
    tree_socket: (RemoveOnDrop, tokio::net::UnixListener),
    tcp_tree: Option<(Vec<tokio::net::TcpListener>, String, RemoveOnDrop)>,
    listener: Listener,
}

struct Served {
    #[cfg(unix)]
    tree: TreeServer,
    tcp_tree: Option<TcpTreeServer>,
    accept: JoinHandle<()>,
}

impl Bound {
    fn bind(
        config: &Config,
        tree_listeners: Option<Vec<tokio::net::TcpListener>>,
    ) -> Result<Bound> {
        #[cfg(unix)]
        let tree_socket = {
            let socket = config.tree_path();
            let listener = crate::ninep::bind(&socket)?;
            (RemoveOnDrop(Some(socket)), listener)
        };
        let tcp_tree = match tree_listeners {
            Some(listeners) => {
                let token = tree_token();
                let path = config.tree_token_path();
                write_tree_token(&path, &token)?;
                Some((listeners, token, RemoveOnDrop(Some(path))))
            }
            None => None,
        };
        let listener = Listener::bind(&config.socket_path)?;
        Ok(Bound {
            #[cfg(unix)]
            tree_socket,
            tcp_tree,
            listener,
        })
    }

    fn serve(self, network_tree: Arc<crate::tree::NetworkTree>, requests: LocalRequests) -> Served {
        #[cfg(unix)]
        let tree = {
            let (socket, listener) = self.tree_socket;
            TreeServer {
                task: crate::ninep::serve(listener, Arc::clone(&network_tree)),
                socket: socket.keep(),
            }
        };
        let tcp_tree = self.tcp_tree.map(|(listeners, token, path)| TcpTreeServer {
            task: crate::ninep::serve_tcp(listeners, network_tree, token),
            token: path.keep(),
        });
        Served {
            #[cfg(unix)]
            tree,
            tcp_tree,
            accept: serve_local_requests(self.listener, requests),
        }
    }
}

const PROBE_WAIT: Duration = Duration::from_secs(1);

impl Node {
    pub async fn spawn(config: Config) -> Result<Node> {
        Self::spawn_then(config, || ()).await
    }

    pub async fn spawn_then(config: Config, started: impl FnOnce()) -> Result<Node> {
        Box::pin(Self::start(config, started)).await
    }

    async fn start(config: Config, started: impl FnOnce()) -> Result<Node> {
        let Opened {
            lock,
            tree_listeners,
            secret_key,
            stores,
        } = Opened::open(&config).await?;
        let (probed, meter) = Probed::start(&config);

        let (endpoint, dialled) = bind_endpoint(&config, secret_key).await?;

        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let invites = Arc::new(InviteSlot::new(config.invite_ttl));

        let connections = Connections::new(config.idle_limit);
        let handlers = Handlers::new(
            &config,
            &stores,
            &probed,
            meter,
            &connections,
            (&endpoint, &dialled),
        );

        let dns_serving = dns_serving(&config, &stores, &endpoint, &dialled, &handlers);

        let router = handlers.router(&config, &stores, &endpoint, &invites);

        let _ = tokio::time::timeout(PROBE_WAIT, probed.hardware.own()).await;

        let network_tree = network_tree(&config, &stores, &probed, &endpoint, &handlers);
        let bound = Bound::bind(&config, tree_listeners)?;

        started();

        let (open, closed) = mpsc::channel(1);
        let requests = LocalRequests {
            endpoint: endpoint.clone(),
            dialled,
            invites: Arc::clone(&invites),
            store: stores.network,
            hardware: Arc::clone(&probed.hardware),
            usage: probed.usage,
            connections,
            member: handlers.member.clone(),
            removals: handlers.removals.clone(),
            exposed: stores.exposed,
            accept_runs: stores.accept_runs,
            services: stores.services,
            names: stores.names,
            dns_serving: dns_serving.clone(),
            network_name: stores.network_name,
            network: config.network,
            takes_network_name: config.shares(Shared::NetworkName),
            join_limit: config.join_limit,
            ping_limit: config.ping_limit,
            announce_timeout: config.announce_timeout,
            shutdown: shutdown_tx.clone(),
            _open: open,
        };
        let served = bound.serve(network_tree, requests);

        let start_up = {
            let member = handlers.member.clone();
            let within = config.announce_timeout;
            tokio::spawn(async move { member.sync_with_members(within).await })
        };
        let shares_removals = config.shares(Shared::Removals);

        Ok(Node {
            config,
            endpoint,
            lock,
            shutdown_tx,
            shutdown_rx,
            invites,
            router,
            accept: served.accept,
            closed,
            start_up,
            probing: probed.probing,
            sharing: handlers
                .resources
                .map(|resources| tokio::spawn(resources::share(resources))),
            removing: shares_removals.then(|| tokio::spawn(handlers.removals.share())),
            measuring: handlers
                .usage
                .map(|(handler, meter)| tokio::spawn(handler.share(meter))),
            naming: handlers
                .services
                .map(|handler| tokio::spawn(handler.share())),
            named: handlers.names.map(|handler| tokio::spawn(handler.share())),
            dnsd: tokio::spawn(dns_serving.clone().run()),
            dns: dns_serving,
            net_named: handlers
                .network_name
                .map(|handler| tokio::spawn(handler.share())),
            #[cfg(unix)]
            tree: Some(served.tree),
            tcp_tree: served.tcp_tree,
        })
    }

    #[must_use]
    pub fn id(&self) -> NodeId {
        NodeId::from(self.endpoint.id())
    }

    #[must_use]
    pub fn addr(&self) -> EndpointAddr {
        self.endpoint.addr()
    }

    #[must_use]
    pub fn holds_invite(&self, secret: &[u8]) -> bool {
        self.invites.holds(secret)
    }

    pub fn shutdown_requested(&self) -> impl Future<Output = ()> + '_ {
        let mut changed = self.shutdown_rx.clone();

        async move {
            if *changed.borrow_and_update() {
                return;
            }
            let _ = changed.changed().await;
        }
    }

    pub async fn shutdown(self) -> Result<()> {
        self.shutdown_then(|| ()).await
    }

    pub async fn shutdown_then(mut self, stopped: impl FnOnce()) -> Result<()> {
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
        let _ = timeout(CLOSE_WAIT, self.dns.stop_queries()).await;
        if let Some(net_named) = &self.net_named {
            net_named.abort();
        }

        let _ = (&mut self.accept).await;
        let _ = timeout(CLOSE_WAIT, self.closed.recv()).await;

        let _ = timeout(CLOSE_WAIT, async {
            let _ = self.router.shutdown().await;
            self.endpoint.close().await;
        })
        .await;

        #[cfg(unix)]
        drop(self.tree.take());
        drop(self.tcp_tree.take());
        let removed = local::remove(&self.config.socket_path);
        stopped();
        removed?;
        self.lock.release()?;

        Ok(())
    }
}

#[derive(Clone)]
struct LocalRequests {
    dialled: Dialled,
    endpoint: Endpoint,
    invites: Arc<InviteSlot>,
    store: Arc<NetworkStore>,
    hardware: Arc<HardwareStore>,
    usage: Arc<UsageStore>,
    connections: Connections,
    member: remote::MemberHandler,
    removals: RemovalsHandler,
    exposed: Arc<ExposedStore>,
    accept_runs: Arc<AcceptRuns>,
    services: Arc<ServicesStore>,
    names: Arc<NamesStore>,
    network_name: Arc<NetworkNameStore>,
    dns_serving: DnsServing,
    network: NetworkMode,
    takes_network_name: bool,
    join_limit: Duration,
    ping_limit: Duration,
    announce_timeout: Duration,
    shutdown: watch::Sender<bool>,
    _open: mpsc::Sender<()>,
}

impl LocalRequests {
    fn dialler(&self) -> remote::Dialler<'_> {
        remote::Dialler {
            endpoint: &self.endpoint,
            dialled: &self.dialled,
            members: &self.member,
        }
    }
}

fn serve_local_requests(mut listener: Listener, requests: LocalRequests) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut stopping = requests.shutdown.subscribe();
        loop {
            tokio::select! {
                () = stopped(&mut stopping) => break,
                accepted = listener.accept() => match accepted {
                    Ok(stream) => {
                        let requests = requests.clone();
                        let mut stopping = requests.shutdown.subscribe();
                        tokio::spawn(async move {
                            tokio::select! {
                                () = answer_local_requests(stream, requests.clone()) => (),
                                () = stopped(&mut stopping) => (),
                            }
                        });
                    }
                    Err(_) => break,
                },
            }
        }
    })
}

async fn answer_local_requests(mut stream: ServerStream, requests: LocalRequests) {
    loop {
        let Ok(Some(request)) = frame::recv(&mut stream).await else {
            return;
        };

        let reply = match request {
            Request::Shutdown => {
                let _ = frame::send(&mut stream, &Reply::Shutdown).await;
                let _ = requests.shutdown.send(true);
                return;
            }
            Request::Forward { node, name } => {
                match forward_to(&mut stream, &requests, node, &name).await {
                    Ok(()) => return,
                    Err(refused) => Reply::Failed(refused),
                }
            }
            Request::Connect { node, name } => {
                match connect_to(&mut stream, &requests, node, &name).await {
                    Ok(()) => return,
                    Err(refused) => Reply::Failed(refused),
                }
            }
            Request::Run { node, command } => {
                match run_on(&mut stream, &requests, node, command).await {
                    Ok(()) => return,
                    Err(refused) => Reply::Failed(refused),
                }
            }
            Request::RunHere {
                node,
                command,
                ignore,
            } => match run_here_on(&mut stream, &requests, node, command, ignore).await {
                Ok(()) => return,
                Err(refused) => Reply::Failed(refused),
            },
            request => answer(&requests, request).await,
        };

        if frame::send(&mut stream, &reply).await.is_err() {
            return;
        }
    }
}

async fn answer(requests: &LocalRequests, request: Request) -> Reply {
    match request {
        Request::Hello => Reply::Hello {
            node: *requests.endpoint.id().as_bytes(),
            protocol: PROTOCOL_VERSION,
        },
        Request::Invite => invite(requests).await,
        Request::Network => network_reply(requests),
        Request::Join { secret, inviter } => join(requests, secret, &inviter).await,
        Request::PingWithKeyExchange { node } => ping(requests, node, true).await,
        Request::Ping { node } => ping(requests, node, false).await,
        Request::Resources => resources_reply(requests).await,
        Request::Usage => usage_reply(requests),
        Request::Remove { node } => replied(remove(requests, node), Reply::Removed),
        Request::Expose { name, path } => replied(expose(requests, &name, &path), Reply::Exposed),
        Request::ExposeTcp { name, address } => {
            replied(expose_tcp(requests, &name, &address), Reply::Exposed)
        }
        Request::Unexpose { name } => replied(unexpose(requests, &name), Reply::Unexposed),
        Request::Exposed => exposed_reply(requests),
        Request::Services => services_reply(requests),
        Request::AcceptRuns => Reply::AcceptedRuns {
            nodes: requests
                .accept_runs
                .list()
                .into_iter()
                .map(|node| *EndpointId::from(node).as_bytes())
                .collect(),
        },
        Request::AcceptRunsAdd { node } => {
            replied(accept_runs_add(requests, node), Reply::AcceptRunsChanged)
        }
        Request::AcceptRunsRemove { node } => {
            replied(accept_runs_remove(requests, node), Reply::AcceptRunsChanged)
        }
        Request::Names => names_reply(requests),
        Request::SetName { name } => set_name(requests, name.as_deref()),
        Request::Dns => dns_reply(requests).await,
        Request::SetDns { on } => match requests.dns_serving.set_on(on) {
            Ok(()) => Reply::DnsSet,
            Err(err) => Reply::Failed(io_failure(&err)),
        },
        Request::NetworkName => network_name_reply(requests),
        Request::SetNetworkName { name } => set_network_name(requests, name.as_deref()),
        Request::Leave => replied(leave(requests).await, Reply::Left),
        Request::Shutdown
        | Request::Forward { .. }
        | Request::Connect { .. }
        | Request::Run { .. }
        | Request::RunHere { .. } => unreachable!("answered with the connection"),
    }
}

fn replied(result: Result<(), Failure>, done: Reply) -> Reply {
    match result {
        Ok(()) => done,
        Err(failure) => Reply::Failed(failure),
    }
}

async fn invite(requests: &LocalRequests) -> Reply {
    let secret = requests.invites.issue();
    let invite = Invite::new(
        reachable_addr(&requests.endpoint, requests.network).await,
        secret,
    );
    Reply::Invite {
        ticket: invite.to_string(),
    }
}

fn network_reply(requests: &LocalRequests) -> Reply {
    let report = requests.store.network();
    Reply::Network {
        network: report.network.map(|id| *id.as_bytes()),
        members: report
            .members
            .iter()
            .map(|member| ReportedMember {
                node: *EndpointId::from(member.node).as_bytes(),
                route: requests.connections.route(member.node),
            })
            .collect(),
    }
}

async fn join(
    requests: &LocalRequests,
    secret: [u8; Invite::SECRET_LEN],
    inviter: &EndpointAddr,
) -> Reply {
    let budget = JoinBudget::start(requests.join_limit);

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
            inviter,
            &secret,
            &budget,
            requests.takes_network_name,
        )
        .await
    };

    replied(joined.await, Reply::Joined)
}

async fn ping(requests: &LocalRequests, node: [u8; 32], with_key_exchange: bool) -> Reply {
    let target = match EndpointId::from_bytes(&node) {
        Ok(id) => NodeId::from(id),
        Err(err) => {
            return Reply::Failed(Failure::Io {
                message: format!("that is not a node id: {err}"),
            });
        }
    };

    let Some(member) = requests.store.member_addr(target) else {
        return Reply::Failed(Failure::NotMember { node });
    };

    let pong = requests
        .member
        .ping(&requests.endpoint, &member, requests.ping_limit)
        .await;

    match pong {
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
    }
}

async fn resources_reply(requests: &LocalRequests) -> Reply {
    let members = requests
        .hardware
        .report(&requests.store)
        .into_iter()
        .map(|(node, hardware)| ReportedHardware {
            node: *EndpointId::from(node).as_bytes(),
            hardware,
        })
        .collect();
    Reply::Resources {
        hardware: requests.hardware.own().await,
        members,
    }
}

fn usage_reply(requests: &LocalRequests) -> Reply {
    let members = requests
        .usage
        .report(&requests.store)
        .into_iter()
        .map(|(node, usage)| ReportedUsage {
            node: *EndpointId::from(node).as_bytes(),
            usage,
        })
        .collect();
    Reply::Usage {
        usage: requests.usage.own(),
        members,
    }
}

fn exposed_reply(requests: &LocalRequests) -> Reply {
    let sockets = requests
        .exposed
        .list()
        .into_iter()
        .map(|socket| ReportedSocket {
            name: socket.name.to_string(),
            path: crate::sockets::address_text(&socket.address),
        })
        .collect();
    Reply::Sockets { sockets }
}

fn services_reply(requests: &LocalRequests) -> Reply {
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
    Reply::Services { services }
}

fn names_reply(requests: &LocalRequests) -> Reply {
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
    Reply::Names { nodes }
}

fn set_name(requests: &LocalRequests, name: Option<&str>) -> Reply {
    let parsed = match name {
        Some(text) => text.parse::<crate::NodeName>().map(Some),
        None => Ok(None),
    };
    let name = match parsed {
        Ok(name) => name,
        Err(err) => return Reply::Failed(io_failure(&err)),
    };

    match requests.names.set(name) {
        Ok(()) => Reply::NameSet,
        Err(err) => Reply::Failed(io_failure(&err)),
    }
}

async fn dns_reply(requests: &LocalRequests) -> Reply {
    requests.dns_serving.refresh().await;
    let dns = requests.dns_serving.report();
    Reply::Dns {
        on: dns.on,
        address: dns.address.to_string(),
        answering: dns.answering,
        services: dns
            .services
            .into_iter()
            .map(|service| ReportedDnsService {
                name: service.name.to_string(),
                address: service.address.octets(),
                address6: service.address6.map(|address| address.octets()),
                port: service.port,
                listening: service.listening,
            })
            .collect(),
    }
}

fn network_name_reply(requests: &LocalRequests) -> Reply {
    match requests.network_name.current() {
        Ok(name) => Reply::NetworkName {
            name: name.map(|name| name.to_string()),
        },
        Err(Error::NotInNetwork) => Reply::Failed(Failure::NotInNetwork),
        Err(err) => Reply::Failed(io_failure(&err)),
    }
}

fn set_network_name(requests: &LocalRequests, name: Option<&str>) -> Reply {
    let parsed = match name {
        Some(text) => text.parse::<crate::NetworkName>().map(Some),
        None => Ok(None),
    };
    match parsed.and_then(|name| requests.network_name.set(name)) {
        Ok(()) => Reply::NetworkNameSet,
        Err(Error::NotInNetwork) => Reply::Failed(Failure::NotInNetwork),
        Err(err) => Reply::Failed(io_failure(&err)),
    }
}

async fn leave(requests: &LocalRequests) -> Result<(), Failure> {
    let stamped = requests
        .store
        .stamp_leave()
        .map_err(|err| io_failure(&err))?;
    let Some((left, members)) = stamped else {
        return Err(Failure::NotInNetwork);
    };

    requests.invites.retire();

    requests
        .member
        .leave(
            &requests.endpoint,
            &members,
            &left,
            requests.announce_timeout,
        )
        .await;

    requests
        .store
        .forget_network()
        .map_err(|err| io_failure(&err))?;
    requests.connections.forget_all();
    requests.hardware.forget_all();
    requests.usage.forget_all();
    requests.services.forget_all();
    requests.names.forget_received();

    Ok(())
}

fn remove(requests: &LocalRequests, node: [u8; 32]) -> Result<(), Failure> {
    let target = EndpointId::from_bytes(&node)
        .map(NodeId::from)
        .map_err(|err| Failure::Io {
            message: format!("that is not a node id: {err}"),
        })?;

    match requests
        .removals
        .remove(target)
        .map_err(|err| io_failure(&err))?
    {
        Removal::Removed => Ok(()),
        Removal::NotInNetwork => Err(Failure::NotInNetwork),
        Removal::Itself => Err(Failure::RemoveSelf),
        Removal::NotMember => Err(Failure::NotMember { node }),
    }
}

fn expose(requests: &LocalRequests, name: &str, path: &str) -> Result<(), Failure> {
    let name: SocketName = name.parse().map_err(|err| io_failure(&err))?;

    match requests
        .exposed
        .expose(name, Path::new(path))
        .map_err(|err| io_failure(&err))?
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

fn expose_tcp(requests: &LocalRequests, name: &str, address: &str) -> Result<(), Failure> {
    let name: SocketName = name.parse().map_err(|err| io_failure(&err))?;
    let address = address.parse().map_err(|err| io_failure(&err))?;

    requests
        .exposed
        .expose_tcp(name, address)
        .map_err(|err| io_failure(&err))?;
    requests.services.changed();
    Ok(())
}

fn unexpose(requests: &LocalRequests, name: &str) -> Result<(), Failure> {
    let not_exposed = || Failure::NotExposed {
        name: name.to_owned(),
    };
    let name: SocketName = name.parse().map_err(|_| not_exposed())?;

    if requests
        .exposed
        .unexpose(&name)
        .map_err(|err| io_failure(&err))?
    {
        requests.services.changed();
        Ok(())
    } else {
        Err(not_exposed())
    }
}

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

enum Joined {
    Own(Box<dyn Duplex>),
    Member {
        connection: Connection,
        send: SendStream,
        recv: RecvStream,
    },
}

async fn join_target(
    requests: &LocalRequests,
    node: [u8; 32],
    name: &str,
    alpn: &[u8],
) -> Result<Joined, Failure> {
    use crate::sockets::Refusal;

    let target = node_from(node)?;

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

    let (network, member) = member_of_network(requests, node, target)?;

    let (connection, send, recv) = crate::forward::open(
        requests.dialler(),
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

fn member_of_network(
    requests: &LocalRequests,
    node: [u8; 32],
    target: NodeId,
) -> Result<(crate::NetworkId, EndpointAddr), Failure> {
    let network = requests.store.network_id().ok_or(Failure::NotInNetwork)?;
    let member = requests
        .store
        .member_addr(target)
        .ok_or(Failure::NotMember { node })?;
    Ok((network, member))
}

fn node_from(node: [u8; 32]) -> Result<NodeId, Failure> {
    EndpointId::from_bytes(&node)
        .map(NodeId::from)
        .map_err(|err| Failure::Io {
            message: format!("that is not a node id: {err}"),
        })
}

fn accept_runs_add(requests: &LocalRequests, node: [u8; 32]) -> Result<(), Failure> {
    let target = node_from(node)?;

    match requests
        .accept_runs
        .add(&requests.store, target)
        .map_err(|err| io_failure(&err))?
    {
        Adding::Added => Ok(()),
        Adding::NotMember => Err(Failure::NotMember { node }),
    }
}

fn accept_runs_remove(requests: &LocalRequests, node: [u8; 32]) -> Result<(), Failure> {
    let target = node_from(node)?;

    if requests
        .accept_runs
        .remove(target)
        .map_err(|err| io_failure(&err))?
    {
        Ok(())
    } else {
        Err(Failure::NotAllowedToRun { node })
    }
}

async fn run_on(
    stream: &mut ServerStream,
    requests: &LocalRequests,
    node: [u8; 32],
    command: Vec<Vec<u8>>,
) -> Result<(), Failure> {
    let (network, member) = member_of_network(requests, node, node_from(node)?)?;

    let (connection, send, recv) = crate::run::open(
        requests.dialler(),
        &member,
        network,
        command,
        None,
        requests.ping_limit,
    )
    .await?;
    carry_run(stream, Reply::Running, connection, send, recv).await;
    Ok(())
}

async fn run_here_on(
    stream: &mut ServerStream,
    requests: &LocalRequests,
    node: [u8; 32],
    command: Vec<Vec<u8>>,
    ignore: Vec<u8>,
) -> Result<(), Failure> {
    let (network, member) = member_of_network(requests, node, node_from(node)?)?;

    let (connection, mut send, mut recv) = crate::run::open(
        requests.dialler(),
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
    carry_run(stream, Reply::RunningHere { run }, connection, send, recv).await;
    Ok(())
}

async fn carry_run(
    stream: &mut ServerStream,
    reply: Reply,
    connection: Connection,
    send: SendStream,
    recv: RecvStream,
) {
    if frame::send(stream, &reply).await.is_ok() {
        crate::run::carry(stream, connection, send, recv).await;
    } else {
        connection.close(0u32.into(), b"stopped");
    }
}

fn io_failure(err: &Error) -> Failure {
    Failure::Io {
        message: err.to_string(),
    }
}

async fn reachable_addr(endpoint: &Endpoint, network: NetworkMode) -> EndpointAddr {
    match network {
        NetworkMode::LocalOnly => endpoint.addr(),
        NetworkMode::N0 => {
            let _ = timeout(RELAY_WAIT, endpoint.online()).await;
            endpoint.addr()
        }
    }
}

async fn stopped(stopping: &mut watch::Receiver<bool>) {
    if *stopping.borrow_and_update() {
        return;
    }
    let _ = stopping.changed().await;
}

async fn bind_endpoint(config: &Config, secret_key: SecretKey) -> Result<(Endpoint, Dialled)> {
    let builder = match config.network {
        NetworkMode::N0 => Endpoint::builder(presets::N0),
        NetworkMode::LocalOnly => {
            Endpoint::builder(presets::Minimal).portmapper_config(PortmapperConfig::Disabled)
        }
    };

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

    let post_quantum = config.post_quantum
        && config.shares(Shared::Hardware)
        && config.shares(Shared::Removals)
        && config.shares(Shared::Usage)
        && config.shares(Shared::Sockets);
    let builder = builder.crypto_provider(key_exchange::provider(post_quantum));
    let dialled = Dialled::default();
    let builder = builder.hooks(dialled.clone());
    let builder = match &config.key_exchange_log {
        None => builder,
        Some(path) => builder.hooks(KeyExchangeLog::new(path.clone())),
    };

    builder
        .secret_key(secret_key)
        .bind()
        .await
        .map(|endpoint| (endpoint, dialled))
        .map_err(|source| Error::Endpoint { source })
}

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
        Err(err) if err.kind() == io::ErrorKind::NotFound => create_secret_key(path),
        Err(err) => Err(err.into()),
    }
}

fn create_secret_key(path: &Path) -> Result<SecretKey> {
    let secret_key = SecretKey::generate();

    let mut file = fs::create_private_file(path)?;
    file.write_all(&secret_key.to_bytes())?;

    Ok(secret_key)
}
