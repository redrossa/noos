use std::{
    ffi::OsString,
    io::{self, Write},
    path::PathBuf,
    process::{Command as ProcessCommand, Stdio},
    str::FromStr,
    time::{Duration, Instant},
};

use clap::{Args, Parser, Subcommand};
pub use noos_node::{Address, TcpAddress, format_rtt, format_size};
use noos_node::{
    Client, Config, ConnectEvent, ENV_HOME, ENV_NETWORK, Error as NodeError, Invite, NetworkName,
    Node, NodeId, NodeName, Route, RunEvent, SocketName, exposed_text, ping_line, resources_text,
    route_word,
};
use tokio::runtime::{Builder, Runtime};

pub mod node_log;
pub mod placement;

#[cfg(target_os = "macos")]
mod dns_setup;

#[cfg(unix)]
mod dns_setup_shared;

#[cfg(target_os = "linux")]
mod dns_setup_linux;

#[cfg(windows)]
mod dns_setup_windows;

const DNS_REMOVE_PENDING: &str = "dns-remove-pending";

use node_log::StopReason;
use placement::Place;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(unix)]
use tokio::signal::unix::{SignalKind, signal};

const START_TIMEOUT: Duration = Duration::from_secs(5);

#[cfg(windows)]
const START_AS_USER_TIMEOUT: Duration = Duration::from_secs(10);

const START_POLL: Duration = Duration::from_millis(50);

pub const STOP_TIMEOUT: Duration = Duration::from_secs(5);

const STOP_POLL: Duration = Duration::from_millis(20);

const NET_COLUMNS: usize = "network".len() + 2;

const CONNECT_LONG_ABOUT: &str = "Join standard input and output to a member's exposed socket.\n\n\
     Opens one connection to the socket, copies standard input to it and what it sends to \
     standard output, and exits once the socket's side has closed. The member may be this node. \
     Without a node ID, it goes to the node that exposes the name, which may be this node.\n\n\
     For example, as SSH's proxy command, to log in to an sshd a member exposes as `ssh`:\n\n\
     ssh -o ProxyCommand='noos connect ssh' me@any-host";

#[derive(Debug, Parser)]
#[command(
    name = "noos",
    bin_name = "noos",
    version,
    about,
    long_about = "Private distributed harness for personal assistant agents."
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    #[command(
        about = "Choose which members may run commands on this node",
        long_about = "Choose which members may run commands on this node.\n\n\
            With no command, prints the members allowed to, one per line. No member may run commands on \
            this node until it is added, and a member that leaves or is removed from the network is \
            dropped.",
        disable_help_subcommand = true
    )]
    AcceptRuns(AcceptRunsArgs),
    #[command(
        about = "Join standard input and output to a member's exposed socket",
        long_about = CONNECT_LONG_ABOUT,
    )]
    Connect(ConnectArgs),
    #[command(
        about = "Serve the network's services on addresses of their own on this device",
        long_about = "Serve the network's services on addresses of their own on this device\n\n\
            With no command, prints off, or on, answering on the loopback address and port it answers \
            DNS queries on, or not answering there, and, for each service in the network with a port, \
            the address and port this device serves it on and whether it listens there. Each connection \
            there goes to the node that exposes the service. It is off until turned on, and stays on or \
            off across restarts.",
        disable_help_subcommand = true
    )]
    Dns(DnsArgs),
    #[command(
        about = "Offer a local socket to the members of this network",
        long_about = "Offer a local socket to the members of this network.\n\n\
            They reach it with `noos forward`. Exposing a name again replaces its path, and the names \
            are kept across restarts. Exposing a name a member exposes takes it over from that member. \
            Nothing is printed when it works."
    )]
    Expose(ExposeArgs),
    #[command(about = "List the sockets this node offers")]
    Exposed,
    #[command(
        about = "Serve a member's exposed socket at a local path",
        long_about = "Serve a member's exposed socket at a local path.\n\n\
            Runs until Ctrl+C or SIGTERM, then removes the socket it made or stops listening. Each \
            connection to it is joined to a new connection to the socket the member exposes. The member \
            may be this node. Without a node ID, each connection goes to the node that exposes the name, \
            which may be this node."
    )]
    Forward(ForwardArgs),
    #[command(
        about = "Print a one-time code another node can use to join this node's network",
        long_about = "Print a one-time code another node can use to join this node's network.\n\n\
            The code is valid for 10 minutes and works once. Running `noos invite` again replaces it, \
            and restarting the node invalidates it."
    )]
    Invite,
    #[command(
        about = "Join another node's network using an invite from `noos invite`",
        long_about = "Join another node's network using an invite from `noos invite`.\n\n\
            A code works once and stops working after 10 minutes. Nothing is printed when the join \
            succeeds: `noos net` shows what the node joined."
    )]
    Join(JoinArgs),
    #[command(
        about = "Leave this node's network",
        long_about = "Leave this node's network.\n\n\
            A node is in at most one network, so this is what frees it to join another one. Nothing is \
            printed when it works, even if no other member could be told: they learn it the next time \
            they reach this node."
    )]
    Leave,
    #[command(
        about = "Show or set this node's name",
        long_about = "Show or set this node's name.\n\n\
            With no name, prints this node's name, or nothing when it has none. Until a name is set or \
            cleared, a node's name comes from its hostname. Commands that take a node ID also take its \
            name.",
        override_usage = "noos name [OPTIONS] [NAME]"
    )]
    Name(NameArgs),
    #[command(
        about = "Show this node's network and the members in it",
        disable_help_subcommand = true
    )]
    Net(NetArgs),
    #[command(
        about = "Ping another node in the network and wait for its pong",
        long_about = "Ping another node in the network and wait for its pong.\n\n\
            Prints the node, the round trip, and whether the pong came direct or relayed. `post-quantum` \
            at the end means the connection's keys were agreed with a post-quantum key exchange."
    )]
    Ping(PingArgs),
    #[command(
        about = "Remove a member from this network",
        long_about = "Remove a member from this network.\n\n\
            The member can never join this network again. Nothing is printed when it works: the other \
            members learn of it from any member that knows of it."
    )]
    Remove(RemoveArgs),
    #[command(
        about = "Show the hardware of every node in this network",
        long_about = "Show the hardware of every node in this network.\n\n\
            Lists this node and every member, each with its system, CPU, memory, disks and GPUs. A \
            member whose hardware this node hasn't received shows unknown. It never starts a node."
    )]
    Resources,
    #[command(
        about = "Run a command on a member",
        long_about = "Run a command on a member.\n\n\
            Starts it there with exactly these arguments and no shell, as the user the member's node \
            runs as, in that user's home directory. Its output, input and exit code are this command's. \
            The member must allow this node first, with `noos accept-runs add`.\n\n\
            With `--here`, it runs in a copy of the current folder instead, without the paths a \
            `.noosignore` file in it matches, and what it changes there is changed here too before this \
            command exits. A path that was changed here as well keeps this version, and the run's is \
            written beside it, as `<PATH>.noos-<RUN_ID>`.\n\n\
            Without a node ID, it runs on a node with room for what `--cpus`, `--memory` and \
            `--gpu-memory` ask: this node, in the current folder, when it has room, and otherwise the \
            member with the most free memory that has room and accepts it, as with `--here`. A size is a \
            whole number and a unit, B, KiB, MiB, GiB or TiB, such as `16GiB`.",
        override_usage = "noos run [OPTIONS] [NODE_ID] -- <COMMAND>..."
    )]
    Run(RunArgs),
    #[command(
        about = "List the services the network offers, and which nodes offer them",
        long_about = "List the services the network offers, and which nodes offer them.\n\n\
            Prints each name exposed anywhere in the network, this node's included, with the IDs of the \
            nodes that expose it. A member that can't be reached is listed with the names it last gave."
    )]
    Services,
    #[command(
        about = "Start this node in the background",
        long_about = "Start this node in the background.\n\n\
            Nothing happens if it is already running. With `--foreground` it runs in this terminal \
            instead, until Ctrl+C, SIGTERM, or `noos stop` stops it."
    )]
    Start(StartArgs),
    #[command(
        about = "Show whether this node is running",
        long_about = "Show whether this node is running.\n\n\
            Prints `running` or `not running` and exits 0 either way. It never starts a node, so a \
            script can ask before it decides to."
    )]
    Status,
    #[command(
        about = "Stop this node",
        long_about = "Stop this node.\n\n\
            Waits until the node has exited. Nothing happens if it is not running."
    )]
    Stop,
    #[command(
        about = "Stop offering a socket",
        long_about = "Stop offering a socket.\n\n\
            Connections already open through it stay open."
    )]
    Unexpose(UnexposeArgs),
}

#[derive(Debug, Clone, Args, PartialEq, Eq)]
pub struct ExposeArgs {
    #[arg(help = "Name to offer the socket under: lowercase letters, digits and -")]
    pub name: SocketName,
    #[arg(
        value_name = "PATH",
        value_parser = parse_address,
        help = "Path of the Unix socket to offer, or tcp:<HOST>:<PORT>"
    )]
    pub address: Address,
}

#[derive(Debug, Clone, Args, PartialEq, Eq)]
pub struct ConnectArgs {
    #[arg(
        value_name = "[NODE_ID:]NAME",
        help = "Full ID of the member, as `noos net` prints it, and the name it exposes. The ID \
                may be left out to use any node that exposes the name"
    )]
    pub target: ForwardTarget,
}

#[derive(Debug, Clone, Args, PartialEq, Eq)]
pub struct ForwardArgs {
    #[arg(
        value_name = "[NODE_ID:]NAME",
        help = "Full ID or name of the member, as `noos net` prints them, and the name it exposes. \
                The ID may be left out to use any node that exposes the name"
    )]
    pub target: ForwardTarget,
    #[arg(
        value_name = "PATH",
        value_parser = parse_address,
        help = "Path to create the local socket at, or tcp:<HOST>:<PORT> to listen on"
    )]
    pub address: Address,
}

pub fn parse_address(input: &str) -> Result<Address, String> {
    if input.starts_with("tcp:") {
        return input
            .parse()
            .map(Address::Tcp)
            .map_err(|err: NodeError| err.to_string());
    }
    Ok(Address::Unix(PathBuf::from(input)))
}

#[derive(Debug)]
pub struct UsageError(pub String);

impl std::fmt::Display for UsageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for UsageError {}

fn usage_error(message: &str) -> io::Error {
    io::Error::other(UsageError(message.to_owned()))
}

#[must_use]
pub fn is_usage_error(err: &io::Error) -> bool {
    err.get_ref()
        .is_some_and(|inner| inner.downcast_ref::<UsageError>().is_some())
}

pub const RUN_FAILURE: u8 = 255;

#[derive(Debug)]
pub struct CommandExit(pub i32);

impl std::fmt::Display for CommandExit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the command exited with {}", self.0)
    }
}

impl std::error::Error for CommandExit {}

#[derive(Debug)]
pub struct RunFailure(pub String);

impl std::fmt::Display for RunFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for RunFailure {}

#[must_use]
pub fn command_exit(err: &io::Error) -> Option<i32> {
    err.get_ref()
        .and_then(|inner| inner.downcast_ref::<CommandExit>())
        .map(|exit| exit.0)
}

#[must_use]
pub fn is_run_failure(err: &io::Error) -> bool {
    err.get_ref()
        .is_some_and(|inner| inner.downcast_ref::<RunFailure>().is_some())
}

#[must_use]
pub fn usage_exit_code(args: &[OsString], clap_code: i32) -> i32 {
    if args.get(1).is_some_and(|command| command == "run") {
        i32::from(RUN_FAILURE)
    } else {
        clap_code
    }
}

#[derive(Debug, Clone, Args, PartialEq, Eq)]
pub struct AcceptRunsArgs {
    #[command(subcommand)]
    pub action: Option<AcceptRunsAction>,
}

#[derive(Debug, Clone, Subcommand, PartialEq, Eq)]
pub enum AcceptRunsAction {
    #[command(about = "Allow a member to run commands on this node")]
    Add(AcceptRunsNode),
    #[command(about = "Stop allowing a member to run commands on this node")]
    Remove(AcceptRunsNode),
}

#[derive(Debug, Clone, Args, PartialEq, Eq)]
pub struct AcceptRunsNode {
    #[arg(
        help = "Full ID or name of the member, as `noos net` prints them",
        value_name = "NODE_ID"
    )]
    pub node_id: NodeArg,
}

#[derive(Debug, Clone, Args, PartialEq, Eq)]
pub struct DnsArgs {
    #[command(subcommand)]
    pub action: Option<DnsAction>,
}

#[derive(Debug, Clone, Subcommand, PartialEq, Eq)]
pub enum DnsAction {
    #[command(
        about = "Serve each of the network's services on an address of its own on this device"
    )]
    On,
    #[command(about = "Stop serving the network's services on this device")]
    Off,
    #[command(about = "Undo noos dns setup")]
    Remove(DnsRemoveArgs),
    #[command(about = "Set up this device to reach the network's services by name")]
    Setup(DnsSetupArgs),
}

#[derive(Debug, Clone, Args, PartialEq, Eq)]
pub struct DnsRemoveArgs {
    #[arg(long, hide = true)]
    pub apply: bool,
}

#[derive(Debug, Clone, Args, PartialEq, Eq)]
pub struct DnsSetupArgs {
    #[arg(long, hide = true, conflicts_with = "boot")]
    pub apply: bool,
    #[arg(long, hide = true)]
    pub boot: bool,
    #[arg(hide = true, value_name = "NAMESERVER")]
    pub nameserver: Option<String>,
    #[arg(hide = true, value_name = "PORT")]
    pub port: Option<u16>,
}

#[derive(Debug, Clone, Args, PartialEq, Eq)]
pub struct NameArgs {
    #[arg(
        help = "Name to give this node: 1 to 32 lowercase letters, digits and -",
        value_name = "NAME",
        conflicts_with = "clear"
    )]
    pub name: Option<String>,
    #[arg(help = "Remove this node's name", long)]
    pub clear: bool,
}

#[derive(Debug, Clone, Args, PartialEq, Eq)]
pub struct NetArgs {
    #[command(subcommand)]
    pub action: Option<NetAction>,
}

#[derive(Debug, Clone, Subcommand, PartialEq, Eq)]
pub enum NetAction {
    #[command(
        about = "Show or set this network's name",
        long_about = "Show or set this network's name.\n\n\
            With no name, prints this network's name, or nothing when it has none. Any member may set or \
            clear it, and every member learns it.",
        override_usage = "noos net name [OPTIONS] [NAME]"
    )]
    Name(NetNameArgs),
}

#[derive(Debug, Clone, Args, PartialEq, Eq)]
pub struct NetNameArgs {
    #[arg(
        help = "Name to give this network: 1 to 32 lowercase letters, digits and -",
        value_name = "NAME",
        conflicts_with = "clear"
    )]
    pub name: Option<String>,
    #[arg(help = "Remove this network's name", long)]
    pub clear: bool,
}

#[derive(Debug, Clone, Args, PartialEq, Eq)]
pub struct RunArgs {
    #[arg(
        help = "Full ID or name of the member, as `noos net` prints them. Without it, noos chooses a node \
            with room",
        value_name = "NODE_ID"
    )]
    pub node_id: Option<NodeArg>,
    #[arg(
        help = "Run in a copy of the current folder, and bring its changes back",
        long, requires = "node_id", conflicts_with_all = ["cpus", "memory", "gpu_memory"],
    )]
    pub here: bool,
    #[arg(
        help = "Free threads the command needs",
        long, value_name = "N", value_parser = placement::parse_cpus, conflicts_with = "node_id",
    )]
    pub cpus: Option<u64>,
    #[arg(
        help = "Free memory the command needs",
        long, value_name = "SIZE", value_parser = placement::parse_size, conflicts_with = "node_id",
    )]
    pub memory: Option<u64>,
    #[arg(
        help = "Free memory the command needs on one GPU",
        long,
        value_name = "SIZE",
        value_parser = placement::parse_size,
        conflicts_with = "node_id"
    )]
    pub gpu_memory: Option<u64>,
    #[arg(
        help = "The command to run there, and its arguments",
        value_name = "COMMAND",
        last = true,
        required = true,
        num_args = 1..,
        value_parser = clap::value_parser!(OsString)
    )]
    pub command: Vec<OsString>,
}

pub fn parse_full_node_id(input: &str) -> Result<NodeId, String> {
    let printed = input.len() == 64
        && input
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    if !printed {
        return Err("expected the node's full ID, as `noos net` prints it".to_owned());
    }
    input.parse().map_err(|err: NodeError| err.to_string())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NodeArg {
    Id(NodeId),
    Name(NodeName),
}

impl FromStr for NodeArg {
    type Err = String;

    fn from_str(input: &str) -> Result<Self, Self::Err> {
        let hex = input.len() == 64
            && input
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
        if hex {
            return parse_full_node_id(input).map(NodeArg::Id);
        }
        input.parse().map(NodeArg::Name).map_err(|_: NodeError| {
            "expected the node's full ID or name, as `noos net` prints them".to_owned()
        })
    }
}

impl std::fmt::Display for NodeArg {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NodeArg::Id(id) => write!(f, "{id}"),
            NodeArg::Name(name) => write!(f, "{name}"),
        }
    }
}

fn parse_node_id_or_name(input: &str) -> Result<NodeArg, String> {
    match NodeArg::from_str(input) {
        Ok(node) => Ok(node),
        Err(err) => input.parse::<NodeId>().map(NodeArg::Id).map_err(|_| err),
    }
}

#[derive(Debug, Clone, Args, PartialEq, Eq)]
pub struct UnexposeArgs {
    #[arg(help = "Name of the socket to stop offering")]
    pub name: SocketName,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForwardTarget {
    pub node: Option<NodeArg>,
    pub name: SocketName,
}

impl FromStr for ForwardTarget {
    type Err = String;

    fn from_str(input: &str) -> Result<Self, Self::Err> {
        if !input.contains(':') {
            return Ok(ForwardTarget {
                node: None,
                name: input.parse().map_err(|err: NodeError| err.to_string())?,
            });
        }
        let expected = || {
            "expected <NODE_ID>:<NAME>, with the node's full ID or name as `noos net` prints them"
                .to_owned()
        };
        let (node, name) = input.split_once(':').ok_or_else(expected)?;
        let node: NodeArg = node.parse().map_err(|_| expected())?;

        Ok(ForwardTarget {
            node: Some(node),
            name: name.parse().map_err(|err: NodeError| err.to_string())?,
        })
    }
}

#[derive(Debug, Clone, Args, PartialEq, Eq)]
pub struct JoinArgs {
    #[arg(help = "Invite code printed by `noos invite` on the inviting node")]
    pub invite: Invite,
}

#[derive(Debug, Clone, Args, PartialEq, Eq)]
pub struct PingArgs {
    #[arg(
        help = "Full ID or name of the node to ping, as `noos net` prints them",
        value_name = "NODE_ID", value_parser = parse_node_id_or_name,
    )]
    pub node_id: NodeArg,
}

#[derive(Debug, Clone, Args, PartialEq, Eq)]
pub struct RemoveArgs {
    #[arg(
        help = "Full ID or name of the member to remove, as `noos net` prints them",
        value_name = "NODE_ID", value_parser = parse_node_id_or_name,
    )]
    pub node_id: NodeArg,
}

#[derive(Debug, Clone, Args, PartialEq, Eq)]
pub struct StartArgs {
    #[arg(help = "Run the node in this terminal instead of the background", long)]
    pub foreground: bool,
    #[arg(long, hide = true, requires = "foreground")]
    pub detach: bool,
    #[arg(long, hide = true, requires = "foreground")]
    pub unelevated: bool,
}

pub trait Handler {
    fn accept_runs(&mut self, args: &AcceptRunsArgs, out: &mut dyn Write) -> io::Result<()>;
    fn connect(&mut self, args: &ConnectArgs, out: &mut dyn Write) -> io::Result<()>;
    fn dns(&mut self, args: &DnsArgs, out: &mut dyn Write) -> io::Result<()>;
    fn expose(&mut self, args: &ExposeArgs, out: &mut dyn Write) -> io::Result<()>;
    fn exposed(&mut self, out: &mut dyn Write) -> io::Result<()>;
    fn forward(&mut self, args: &ForwardArgs, out: &mut dyn Write) -> io::Result<()>;
    fn invite(&mut self, out: &mut dyn Write) -> io::Result<()>;
    fn join(&mut self, args: &JoinArgs, out: &mut dyn Write) -> io::Result<()>;
    fn leave(&mut self, out: &mut dyn Write) -> io::Result<()>;
    fn name(&mut self, args: &NameArgs, out: &mut dyn Write) -> io::Result<()>;
    fn net(&mut self, out: &mut dyn Write) -> io::Result<()>;
    fn net_name(&mut self, args: &NetNameArgs, out: &mut dyn Write) -> io::Result<()>;
    fn ping(&mut self, args: &PingArgs, out: &mut dyn Write) -> io::Result<()>;
    fn remove(&mut self, args: &RemoveArgs, out: &mut dyn Write) -> io::Result<()>;
    fn resources(&mut self, out: &mut dyn Write) -> io::Result<()>;
    fn run(&mut self, args: &RunArgs, out: &mut dyn Write) -> io::Result<()>;
    fn services(&mut self, out: &mut dyn Write) -> io::Result<()>;
    fn start(&mut self, args: &StartArgs, out: &mut dyn Write) -> io::Result<()>;
    fn status(&mut self, out: &mut dyn Write) -> io::Result<()>;
    fn stop(&mut self, out: &mut dyn Write) -> io::Result<()>;
    fn unexpose(&mut self, args: &UnexposeArgs, out: &mut dyn Write) -> io::Result<()>;
}

pub fn run(cli: Cli, handler: &mut impl Handler, out: &mut dyn Write) -> io::Result<()> {
    match cli.command {
        Command::AcceptRuns(args) => handler.accept_runs(&args, out),
        Command::Connect(args) => handler.connect(&args, out),
        Command::Dns(args) => handler.dns(&args, out),
        Command::Expose(args) => handler.expose(&args, out),
        Command::Exposed => handler.exposed(out),
        Command::Forward(args) => handler.forward(&args, out),
        Command::Invite => handler.invite(out),
        Command::Join(args) => handler.join(&args, out),
        Command::Leave => handler.leave(out),
        Command::Name(args) => handler.name(&args, out),
        Command::Net(args) => match args.action {
            None => handler.net(out),
            Some(NetAction::Name(args)) => handler.net_name(&args, out),
        },
        Command::Ping(args) => handler.ping(&args, out),
        Command::Remove(args) => handler.remove(&args, out),
        Command::Resources => handler.resources(out),
        Command::Run(args) => handler.run(&args, out),
        Command::Services => handler.services(out),
        Command::Start(args) => handler.start(&args, out),
        Command::Status => handler.status(out),
        Command::Stop => handler.stop(out),
        Command::Unexpose(args) => handler.unexpose(&args, out),
    }
}

#[derive(Debug)]
pub struct App {
    runtime: Runtime,
}

impl App {
    #[must_use]
    pub fn new() -> Self {
        Self {
            runtime: Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("start a tokio runtime"),
        }
    }

    fn config() -> io::Result<Config> {
        Config::from_env().map_err(node_error)
    }

    fn ensure_node(&mut self) -> io::Result<Config> {
        let config = Self::config()?;

        if !self.node_answers(&config) {
            self.start_daemon(&config)?;
        }

        Ok(config)
    }

    fn node_answers(&mut self, config: &Config) -> bool {
        self.runtime.block_on(Client::connect(config)).is_ok()
    }

    fn start_daemon(&mut self, config: &Config) -> io::Result<()> {
        config.create_data_dir().map_err(node_error)?;

        #[cfg(windows)]
        if dns_setup_windows::elevated() {
            return self.start_daemon_as_user(config);
        }

        self.spawn_daemon(config, None)
    }

    fn spawn_daemon(
        &mut self,
        config: &Config,
        env: Option<&[(std::ffi::OsString, std::ffi::OsString)]>,
    ) -> io::Result<()> {
        let log_path = config.log_path();
        let log = config.open_log().map_err(node_error)?;

        let mut command = ProcessCommand::new(std::env::current_exe()?);
        if let Some(env) = env {
            command
                .env_clear()
                .envs(env.iter().map(|(key, value)| (key, value)));
        }
        command
            .args(["start", "--foreground"])
            .stdin(Stdio::null())
            .stdout(Stdio::from(log.try_clone()?))
            .stderr(Stdio::from(log))
            .env(ENV_HOME, &config.data_dir);
        if env.is_none()
            && let Ok(value) = std::env::var(ENV_NETWORK)
        {
            command.env(ENV_NETWORK, value);
        }
        #[cfg(unix)]
        command.arg("--detach");

        #[cfg(unix)]
        let mut child = command.spawn()?;
        #[cfg(windows)]
        let mut child = spawn_detached(&mut command)?;

        let deadline = Instant::now() + START_TIMEOUT;
        let mut failed = None;
        loop {
            if self.node_answers(config) {
                return Ok(());
            }

            if failed.is_none() {
                failed = child.try_wait()?;
            }

            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                return Err(node_error(NodeError::DaemonFailedToStart { log: log_path }));
            }

            std::thread::sleep(START_POLL);
        }
    }

    #[cfg(windows)]
    fn start_daemon_as_user(&mut self, config: &Config) -> io::Result<()> {
        let mut vars: Vec<(std::ffi::OsString, std::ffi::OsString)> = std::env::vars_os()
            .filter(|(key, _)| !key.to_string_lossy().eq_ignore_ascii_case(ENV_HOME))
            .collect();
        vars.push((ENV_HOME.into(), config.data_dir.clone().into()));
        dns_setup_windows::start_as_user(&std::env::current_exe()?, &config.data_dir, &vars)?;

        let deadline = Instant::now() + START_AS_USER_TIMEOUT;
        while !self.node_answers(config) {
            if Instant::now() >= deadline {
                return Err(node_error(NodeError::DaemonFailedToStart {
                    log: config.log_path(),
                }));
            }
            std::thread::sleep(START_POLL);
        }
        Ok(())
    }

    #[cfg(windows)]
    pub fn start_as_user(&mut self, file: &std::path::Path) -> io::Result<()> {
        let env = dns_setup_windows::read_environment(file)?;
        let config = Config::from_vars(|name| {
            env.iter()
                .find(|(key, _)| key.to_string_lossy().eq_ignore_ascii_case(name))
                .map(|(_, value)| value.to_string_lossy().into_owned())
        })
        .map_err(node_error)?;
        if self.node_answers(&config) {
            return Ok(());
        }
        config.create_data_dir().map_err(node_error)?;
        self.spawn_daemon(&config, Some(&env))
    }
}

#[cfg(windows)]
#[must_use]
pub fn start_as_user_file(args: &[std::ffi::OsString]) -> Option<PathBuf> {
    match args {
        [_, flag, file] if flag == "--start-as-user" => Some(PathBuf::from(file)),
        _ => None,
    }
}

impl Default for App {
    fn default() -> Self {
        Self::new()
    }
}

impl App {
    #[cfg(unix)]
    fn run_in_foreground(&mut self, detach: bool) -> io::Result<()> {
        if detach {
            rustix::process::setsid()?;
        }
        let config = Self::config()?;

        self.runtime.block_on(async move {
            let node = Node::spawn_then(config.clone(), || node_log::append_started(&config))
                .await
                .map_err(node_error)?;

            let mut sigterm = catch_signal(SignalKind::terminate())?;
            let _sighup = catch_signal(SignalKind::hangup())?;

            let reason = tokio::select! {
                () = node.shutdown_requested() => StopReason::NoosStop,
                _ = tokio::signal::ctrl_c() => StopReason::CtrlC,
                _ = sigterm.recv() => StopReason::Sigterm,
            };

            node.shutdown_then(|| node_log::append_stopped(&config, reason))
                .await
                .map_err(node_error)
        })
    }

    #[cfg(windows)]
    fn run_in_foreground(&mut self, _detach: bool) -> io::Result<()> {
        use tokio::signal::windows::{ctrl_break, ctrl_c, ctrl_close};

        let config = Self::config()?;

        self.runtime.block_on(async move {
            let node = Node::spawn_then(config.clone(), || {
                dns_setup_windows::clear_administrator_mark(&config);
                node_log::append_started(&config);
            })
            .await
            .map_err(node_error)?;

            honour_ctrl_c();
            let (ctrl_c, ctrl_break, ctrl_close) =
                (ctrl_c().ok(), ctrl_break().ok(), ctrl_close().ok());
            let ctrl_c = async move {
                match ctrl_c {
                    Some(mut events) => drop(events.recv().await),
                    None => std::future::pending().await,
                }
            };
            let ctrl_break = async move {
                match ctrl_break {
                    Some(mut events) => drop(events.recv().await),
                    None => std::future::pending().await,
                }
            };
            let ctrl_close = async move {
                match ctrl_close {
                    Some(mut events) => drop(events.recv().await),
                    None => std::future::pending().await,
                }
            };

            let reason = tokio::select! {
                () = node.shutdown_requested() => StopReason::NoosStop,
                () = ctrl_c => StopReason::CtrlC,
                () = ctrl_break => StopReason::CtrlBreak,
                () = ctrl_close => StopReason::ConsoleClosing,
            };

            node.shutdown_then(|| node_log::append_stopped(&config, reason))
                .await
                .map_err(node_error)
        })
    }
}

#[cfg(windows)]
impl App {
    fn run_in_foreground_unelevated(&mut self) -> io::Result<()> {
        use tokio::signal::windows::{ctrl_break, ctrl_c, ctrl_close};

        let failed = |err: io::Error| {
            io::Error::other(format!("{}: {err}", dns_setup_windows::UNELEVATED_FAILED))
        };
        let exe = std::env::current_exe().map_err(failed)?;
        let code = self.runtime.block_on(async move {
            let _events = (ctrl_c().ok(), ctrl_break().ok(), ctrl_close().ok());
            let args: [&std::ffi::OsStr; 3] = [
                "start".as_ref(),
                "--foreground".as_ref(),
                "--unelevated".as_ref(),
            ];
            noos_sys::windows::detach_std_handles();
            let mut node = noos_sys::basic_user::spawn(&exe, &args).map_err(failed)?;
            tokio::task::spawn_blocking(move || node.wait())
                .await
                .map_err(io::Error::other)?
        })?;
        match code {
            0 => Ok(()),
            code => Err(io::Error::other(CommandExit(i32::from_ne_bytes(
                code.to_ne_bytes(),
            )))),
        }
    }
}

impl App {
    pub fn stop_node(&mut self, config: &Config, limit: Duration) -> io::Result<()> {
        let asked = self.runtime.block_on(async {
            let mut client = match Client::connect(config).await {
                Ok(client) => client,
                Err(NodeError::NodeNotRunning { .. }) => return Ok(false),
                Err(err) => return Err(node_error(err)),
            };

            client.shutdown().await.map_err(node_error)?;
            Ok(true)
        })?;

        let deadline = Instant::now() + limit;
        loop {
            let socket_left = cfg!(unix) && asked && config.socket_path.exists();
            let gone = !lock_is_held(config)? && !socket_left;
            if gone {
                return Ok(());
            }

            if Instant::now() >= deadline {
                return Err(io::Error::other("the node did not stop"));
            }

            std::thread::sleep(STOP_POLL);
        }
    }
}

impl App {
    fn resolve_node(
        &mut self,
        config: &Config,
        node: &NodeArg,
        unknown: impl FnOnce(&str, bool) -> io::Error,
    ) -> io::Result<NodeId> {
        let name = match node {
            NodeArg::Id(id) => return Ok(*id),
            NodeArg::Name(name) => name,
        };

        let (in_network, named) = self.runtime.block_on(async {
            let mut client = Client::connect(config).await.map_err(node_error)?;
            let network = client.network().await.map_err(node_error)?;
            let named = client.names().await.map_err(node_error)?;

            Ok::<_, io::Error>((network.network.is_some(), named))
        })?;

        let mut matches: Vec<NodeId> = named
            .iter()
            .filter(|named| &named.name == name)
            .map(|named| named.node)
            .collect();
        matches.sort();

        match matches.as_slice() {
            [node] => Ok(*node),
            [] => Err(unknown(name.as_str(), in_network)),
            nodes => {
                let nodes: Vec<String> = nodes.iter().map(NodeId::to_string).collect();
                Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    AmbiguousNode(format!(
                        "'{name}' names more than one node: {}",
                        nodes.join(", ")
                    )),
                ))
            }
        }
    }
}

impl App {
    fn serve_forward(&mut self, args: &ForwardArgs) -> io::Result<()> {
        let config = self.ensure_node()?;
        let ForwardTarget { node, name } = args.target.clone();
        let node = match node {
            Some(node) => Some(self.resolve_node(&config, &node, |name, in_network| {
                not_a_member_error(name, in_network)
            })?),
            None => None,
        };

        let path = match &args.address {
            Address::Unix(path) => {
                let path = noos_node::absolute_path(path)?;
                if std::fs::symlink_metadata(&path).is_ok() {
                    return Err(io::Error::other(format!(
                        "{} already exists",
                        path.display()
                    )));
                }
                Some(path)
            }
            Address::Tcp(_) => None,
        };

        self.runtime.block_on(async {
            let tcp = match &args.address {
                Address::Tcp(address) => Some(bind_tcp(address).await?),
                Address::Unix(_) => None,
            };

            let mut client = Client::connect(&config).await.map_err(node_error)?;
            if let Some(node) = node
                && node != client.node_id()
            {
                let network = client.network().await.map_err(node_error)?;
                if network.network.is_none() {
                    return Err(io::Error::other("this node is not in a network"));
                }
                if !network.is_member(node) {
                    return Err(io::Error::other(format!(
                        "{node} is not a member of this network"
                    )));
                }
            }
            drop(client);

            #[cfg(unix)]
            let signals = Signals::catch()?;
            #[cfg(windows)]
            let signals = Signals::catch();

            let listener = match (tcp, path) {
                (Some(listeners), _) => LocalListener::Tcp(listeners),
                #[cfg(unix)]
                (None, Some(path)) => LocalListener::Unix(PrivateListener::bind(&path)?),
                _ => return Err(no_unix_sockets()),
            };
            let served = serve_connections(&listener, signals, &config, node, &name).await;
            listener.close();

            served
        })
    }
}

impl App {
    fn run_on_member(
        &mut self,
        config: &Config,
        nodes: &[NodeId],
        here: bool,
        command: &[OsString],
        out: &mut dyn Write,
    ) -> io::Result<i32> {
        let program = command[0].to_string_lossy().into_owned();
        let command: Vec<Vec<u8>> = command.iter().map(|arg| os_bytes(arg)).collect();
        let folder = if here {
            Some(std::env::current_dir().map_err(|_| {
                io::Error::other(RunFailure("could not copy the current folder".to_owned()))
            })?)
        } else {
            None
        };
        let lost = match folder {
            Some(_) => "the command was stopped and its changes were not brought back",
            None => "the command was stopped",
        };

        self.runtime.block_on(async {
            #[cfg(unix)]
            let mut signals = Signals::catch()?;
            #[cfg(windows)]
            let mut signals = Signals::catch();

            let started = start_run(
                config,
                nodes,
                folder.as_ref(),
                &command,
                &program,
                &mut signals,
            );
            let (node, mut input, mut output) = match started.await? {
                Ok(started) => started,
                Err(code) => return Ok(code),
            };
            let run_stop = input.stopper();

            let (events_sent, mut events) = tokio::sync::mpsc::channel(16);
            let reading = tokio::spawn(async move {
                loop {
                    let received = output.next().await;
                    let ends = !matches!(
                        received,
                        Ok(RunEvent::Stdout(_) | RunEvent::Stderr(_) | RunEvent::Kept { .. })
                    );
                    if events_sent.send(received).await.is_err() || ends {
                        return;
                    }
                }
            });
            let feeding = tokio::spawn(async move {
                let mut stdin = read_stdin();
                while let Some(bytes) = stdin.recv().await {
                    if input.stdin(&bytes).await.is_err() {
                        return;
                    }
                }
                let _ = input.end_stdin().await;
                std::future::pending::<()>().await;
            });
            let _stop = AbortOnDrop([reading, feeding]);

            let mut stopped = None;
            loop {
                tokio::select! {
                    code = signals.recv(), if stopped.is_none() => {
                        if folder.is_none() {
                            return Ok(code);
                        }
                        stopped = Some(code);
                        if run_stop.stop().await.is_err() {
                            return Ok(code);
                        }
                    }
                    event = events.recv() => match event {
                        Some(Ok(RunEvent::Stdout(bytes))) => {
                            out.write_all(&bytes)?;
                            out.flush()?;
                        }
                        Some(Ok(RunEvent::Stderr(bytes))) => {
                            let mut stderr = io::stderr().lock();
                            stderr.write_all(&bytes)?;
                            stderr.flush()?;
                        }
                        Some(Ok(RunEvent::Kept { path, beside })) => {
                            let mut stderr = io::stderr().lock();
                            writeln!(
                                stderr,
                                "noos: kept your {}; the run's version is at {}",
                                path.display(),
                                beside.display()
                            )?;
                            stderr.flush()?;
                        }
                        Some(Ok(RunEvent::Exited(code))) => return Ok(stopped.unwrap_or(code)),
                        Some(Err(err @ NodeError::CouldNotBringBack { .. })) => {
                            return Err(io::Error::other(RunFailure(err.to_string())));
                        }
                        Some(Ok(RunEvent::Lost) | Err(_)) | None => {
                            return Err(io::Error::other(RunFailure(format!(
                                "lost the connection to {node}; {lost}"
                            ))));
                        }
                    },
                }
            }
        })
    }
}

async fn start_run(
    config: &Config,
    nodes: &[NodeId],
    folder: Option<&PathBuf>,
    command: &[Vec<u8>],
    program: &str,
    signals: &mut Signals,
) -> io::Result<Result<(NodeId, noos_node::RunInput, noos_node::RunOutput), i32>> {
    for (at, node) in nodes.iter().copied().enumerate() {
        let client = Client::connect(config).await.map_err(node_error)?;
        let command = command.to_vec();
        let starting = async {
            match folder {
                Some(folder) => client.run_here(node, command, folder).await,
                None => client.run(node, command).await,
            }
        };
        let tried = tokio::select! {
            tried = starting => tried,
            code = signals.recv() => return Ok(Err(code)),
        };
        match tried {
            Ok((input, output)) => return Ok(Ok((node, input, output))),
            Err(err) if placement::tries_next(&err) && at + 1 < nodes.len() => {}
            Err(err) => return Err(run_error(err, node, program)),
        }
    }
    Err(io::Error::other(RunFailure(NO_ROOM.to_owned())))
}

impl App {
    fn run_anywhere(&mut self, args: &RunArgs, out: &mut dyn Write) -> io::Result<i32> {
        let config = self.ensure_node()?;
        let needs = placement::Needs {
            cpus: args.cpus,
            memory: args.memory,
            gpu_memory: args.gpu_memory,
        };

        let (this_node, resources) = self.runtime.block_on(async {
            let mut client = Client::connect(&config).await.map_err(node_error)?;
            let this_node = client.node_id();
            let resources = client.resources().await.map_err(node_error)?;
            Ok::<_, io::Error>((this_node, resources))
        })?;

        let places = placement::places(&needs, &resources);
        match places.first() {
            None => Err(io::Error::other(RunFailure(NO_ROOM.to_owned()))),
            Some(Place::Here) => self.run_on_this_node(this_node, &args.command),
            Some(Place::Member(_)) => {
                let members: Vec<NodeId> = places
                    .iter()
                    .filter_map(|place| match place {
                        Place::Member(node) => Some(*node),
                        Place::Here => None,
                    })
                    .collect();
                self.run_on_member(&config, &members, true, &args.command, out)
            }
        }
    }

    fn run_on_this_node(&mut self, this_node: NodeId, command: &[OsString]) -> io::Result<i32> {
        let program = command[0].to_string_lossy().into_owned();

        self.runtime.block_on(async {
            #[cfg(unix)]
            let mut signals = Signals::catch()?;
            #[cfg(windows)]
            let mut signals = Signals::catch();

            let mut child = tokio::process::Command::new(&command[0])
                .args(&command[1..])
                .kill_on_drop(true)
                .spawn()
                .map_err(|_| {
                    io::Error::other(RunFailure(format!("{this_node} could not start {program}")))
                })?;

            tokio::select! {
                status = child.wait() => Ok(exit_code(status?)),
                code = signals.recv() => {
                    let _ = child.kill().await;
                    Ok(code)
                }
            }
        })
    }
}

const NO_ROOM: &str = "no node has room for this command";

fn exit_code(status: std::process::ExitStatus) -> i32 {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            return 128 + signal;
        }
    }
    status.code().unwrap_or(1)
}

struct AbortOnDrop<const N: usize>([tokio::task::JoinHandle<()>; N]);

impl<const N: usize> Drop for AbortOnDrop<N> {
    fn drop(&mut self) {
        for task in &self.0 {
            task.abort();
        }
    }
}

fn os_bytes(arg: &std::ffi::OsStr) -> Vec<u8> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        arg.as_bytes().to_vec()
    }
    #[cfg(not(unix))]
    {
        arg.to_string_lossy().into_owned().into_bytes()
    }
}

fn read_stdin() -> tokio::sync::mpsc::Receiver<Vec<u8>> {
    let (chunks, received) = tokio::sync::mpsc::channel(4);

    std::thread::spawn(move || {
        let mut stdin = io::stdin().lock();
        let mut chunk = vec![0; 32 * 1024];
        loop {
            match std::io::Read::read(&mut stdin, &mut chunk) {
                Ok(0) => return,
                Ok(read) => {
                    if chunks.blocking_send(chunk[..read].to_vec()).is_err() {
                        return;
                    }
                }
                Err(err) if err.kind() == io::ErrorKind::Interrupted => (),
                Err(_) => return,
            }
        }
    });

    received
}

impl Handler for App {
    fn accept_runs(&mut self, args: &AcceptRunsArgs, out: &mut dyn Write) -> io::Result<()> {
        let config = self.ensure_node()?;
        let action = match &args.action {
            None => None,
            Some(AcceptRunsAction::Add(member)) => Some((
                true,
                self.resolve_node(&config, &member.node_id, |name, _| {
                    not_a_member_error(name, true)
                })?,
            )),
            Some(AcceptRunsAction::Remove(member)) => Some((
                false,
                self.resolve_node(&config, &member.node_id, |name, _| {
                    io::Error::other(format!(
                        "{name} is not allowed to run commands on this node"
                    ))
                })?,
            )),
        };

        let listed = self.runtime.block_on(async {
            let mut client = Client::connect(&config).await.map_err(node_error)?;

            match action {
                None => client.accept_runs().await.map(Some),
                Some((true, node)) => client.accept_runs_add(node).await.map(|()| None),
                Some((false, node)) => client.accept_runs_remove(node).await.map(|()| None),
            }
            .map_err(accept_runs_error)
        })?;

        for node in listed.into_iter().flatten() {
            writeln!(out, "{node}")?;
        }
        Ok(())
    }

    fn connect(&mut self, args: &ConnectArgs, out: &mut dyn Write) -> io::Result<()> {
        let config = self.ensure_node()?;
        let target = args.target.clone();
        let chosen = match &target.node {
            Some(node) => Some(self.resolve_node(&config, node, |name, in_network| {
                not_a_member_error(name, in_network)
            })?),
            None => None,
        };

        self.runtime.block_on(async {
            let nodes = connect_targets(&config, chosen, &target.name).await?;

            let mut joined = None;
            for (at, node) in nodes.iter().copied().enumerate() {
                let tried = async {
                    let client = Client::connect(&config).await.map_err(node_error)?;
                    client.proxy(node, &target.name).await
                };
                match tried.await {
                    Ok(halves) => {
                        joined = Some(halves);
                        break;
                    }
                    Err(_err) if chosen.is_none() && at + 1 < nodes.len() => {}
                    Err(err) => {
                        return Err(match chosen {
                            Some(_) => forward_error(err, node, &target.name),
                            None => io::Error::other(format!("no node serves {}", target.name)),
                        });
                    }
                }
            }
            let Some((mut input, mut output)) = joined else {
                return Err(io::Error::other(format!("no node serves {}", target.name)));
            };

            let mut stdin = read_stdin();
            let feeding = tokio::spawn(async move {
                while let Some(bytes) = stdin.recv().await {
                    if input.send(&bytes).await.is_err() {
                        return;
                    }
                }
                let _ = input.end().await;
            });

            let mut result = Ok(());
            loop {
                match output.next().await {
                    Ok(ConnectEvent::Bytes(bytes)) => {
                        if let Err(err) = out.write_all(&bytes).and_then(|()| out.flush()) {
                            result = Err(err);
                            break;
                        }
                    }
                    Ok(ConnectEvent::Closed) => break,
                    Err(err) => {
                        result = Err(node_error(err));
                        break;
                    }
                }
            }
            feeding.abort();

            result
        })
    }

    fn dns(&mut self, args: &DnsArgs, out: &mut dyn Write) -> io::Result<()> {
        match args.action {
            Some(DnsAction::Setup(ref setup)) => return self.dns_setup(setup),
            Some(DnsAction::Remove(ref remove)) => return self.dns_remove(remove),
            _ => (),
        }

        let config = self.ensure_node()?;

        match args.action {
            Some(DnsAction::On) => self.runtime.block_on(async {
                let mut client = Client::connect(&config).await.map_err(node_error)?;
                client.set_dns(true).await.map_err(node_error)
            })?,
            Some(DnsAction::Off) => self.runtime.block_on(async {
                let mut client = Client::connect(&config).await.map_err(node_error)?;
                client.set_dns(false).await.map_err(node_error)
            })?,
            None => {
                let dns = self.runtime.block_on(async {
                    let mut client = Client::connect(&config).await.map_err(node_error)?;
                    client.dns().await.map_err(node_error)
                })?;

                writeln!(
                    out,
                    "{}",
                    if !dns.on {
                        "off".to_owned()
                    } else if dns.answering {
                        format!("on, answering on {}", dns.address)
                    } else {
                        format!("on, not answering on {}", dns.address)
                    }
                )?;
                if dns.on {
                    let width = dns
                        .services
                        .iter()
                        .map(|service| service.name.as_str().len())
                        .max()
                        .unwrap_or(0)
                        + 2;
                    let address = |service: &noos_node::DnsService| -> String {
                        format!("{}:{}", service.address, service.port)
                    };
                    let address_width = dns
                        .services
                        .iter()
                        .map(|service| address(service).len())
                        .max()
                        .unwrap_or(0)
                        + 2;
                    for service in &dns.services {
                        writeln!(
                            out,
                            "{:width$}{:address_width$}{}",
                            service.name.as_str(),
                            address(service),
                            if service.listening {
                                "listening"
                            } else {
                                "not listening"
                            },
                        )?;
                    }
                }
            }
            _ => (),
        }

        Ok(())
    }

    fn run(&mut self, args: &RunArgs, out: &mut dyn Write) -> io::Result<()> {
        let ran = match &args.node_id {
            Some(node) => self.ensure_node().and_then(|config| {
                let node = self.resolve_node(&config, node, |name, in_network| {
                    io::Error::other(RunFailure(not_a_member_error(name, in_network).to_string()))
                })?;
                self.run_on_member(&config, &[node], args.here, &args.command, out)
            }),
            None => self.run_anywhere(args, out),
        };
        match ran {
            Ok(0) => Ok(()),
            Ok(code) => Err(io::Error::other(CommandExit(code))),
            Err(err) if is_run_failure(&err) || err.kind() == io::ErrorKind::BrokenPipe => Err(err),
            Err(err) if is_ambiguous_node(&err) => Err(err),
            Err(err) => Err(io::Error::other(RunFailure(err.to_string()))),
        }
    }

    fn expose(&mut self, args: &ExposeArgs, _out: &mut dyn Write) -> io::Result<()> {
        if cfg!(windows) && matches!(args.address, Address::Unix(_)) {
            return Err(no_unix_sockets());
        }
        let config = self.ensure_node()?;

        self.runtime.block_on(async {
            let mut client = Client::connect(&config).await.map_err(node_error)?;

            match &args.address {
                Address::Unix(path) => client.expose(&args.name, path).await,
                Address::Tcp(address) => client.expose_tcp(&args.name, address).await,
            }
            .map_err(sockets_error)
        })
    }

    fn exposed(&mut self, out: &mut dyn Write) -> io::Result<()> {
        let config = self.ensure_node()?;

        let sockets = self.runtime.block_on(async {
            let mut client = Client::connect(&config).await.map_err(node_error)?;

            client.exposed().await.map_err(node_error)
        })?;

        out.write_all(exposed_text(&sockets).as_bytes())?;

        Ok(())
    }

    fn forward(&mut self, args: &ForwardArgs, _out: &mut dyn Write) -> io::Result<()> {
        match &args.address {
            Address::Tcp(address) if !address.is_loopback() => Err(usage_error(
                "noos forward listens only on 127.0.0.1, [::1] or localhost",
            )),
            Address::Unix(_) if cfg!(windows) => Err(no_unix_sockets()),
            _ => self.serve_forward(args),
        }
    }

    fn unexpose(&mut self, args: &UnexposeArgs, _out: &mut dyn Write) -> io::Result<()> {
        let config = self.ensure_node()?;

        self.runtime.block_on(async {
            let mut client = Client::connect(&config).await.map_err(node_error)?;

            client.unexpose(&args.name).await.map_err(sockets_error)
        })
    }

    fn invite(&mut self, out: &mut dyn Write) -> io::Result<()> {
        let config = self.ensure_node()?;

        let invite = self.runtime.block_on(async {
            let mut client = Client::connect(&config).await.map_err(node_error)?;
            client.invite().await.map_err(node_error)
        })?;

        writeln!(out, "{invite}")
    }

    fn join(&mut self, args: &JoinArgs, _out: &mut dyn Write) -> io::Result<()> {
        let config = self.ensure_node()?;

        self.runtime.block_on(async {
            let mut client = Client::connect(&config).await.map_err(node_error)?;

            client.join(&args.invite).await.map_err(join_error)
        })
    }

    fn leave(&mut self, _out: &mut dyn Write) -> io::Result<()> {
        let config = self.ensure_node()?;

        self.runtime.block_on(async {
            let mut client = Client::connect(&config).await.map_err(node_error)?;

            client.leave().await.map_err(leave_error)
        })
    }

    fn name(&mut self, args: &NameArgs, out: &mut dyn Write) -> io::Result<()> {
        let name = match &args.name {
            Some(text) => Some(
                text.parse::<NodeName>()
                    .map_err(|err: NodeError| usage_error(&err.to_string()))?,
            ),
            None => None,
        };

        let config = self.ensure_node()?;

        self.runtime.block_on(async {
            let mut client = Client::connect(&config).await.map_err(node_error)?;

            match (name, args.clear) {
                (Some(name), false) => client.set_name(Some(&name)).await.map_err(node_error),
                (None, true) => client.set_name(None).await.map_err(node_error),
                (None, false) => match client.name().await {
                    Ok(Some(name)) => writeln!(out, "{name}"),
                    Ok(None) => Ok(()),
                    Err(err) => Err(node_error(err)),
                },
                (Some(_), true) => Ok(()),
            }
        })
    }

    fn net(&mut self, out: &mut dyn Write) -> io::Result<()> {
        let config = Self::config()?;

        let (this_node, network, names, network_name) = self.runtime.block_on(async {
            let mut client = Client::connect(&config).await.map_err(node_error)?;
            let this_node = client.node_id();
            let network = client.network().await.map_err(node_error)?;
            let names = client.names().await.map_err(node_error)?;
            let network_name = if network.network.is_some() {
                match client.network_name().await {
                    Ok(name) => name,
                    Err(NodeError::NodeOutdated { .. }) => None,
                    Err(err) => return Err(node_error(err)),
                }
            } else {
                None
            };

            Ok::<_, io::Error>((this_node, network, names, network_name))
        })?;

        let Some(network_id) = network.network else {
            return writeln!(out, "not in a network");
        };

        let name_of = |node: NodeId| {
            names
                .iter()
                .find(|named| named.node == node)
                .map_or("-".to_owned(), |named| named.name.to_string())
        };

        writeln!(
            out,
            "{:NET_COLUMNS$}{network_id}  {}",
            "network",
            network_name.map_or("-".to_owned(), |name| name.to_string())
        )?;
        writeln!(
            out,
            "{:NET_COLUMNS$}{this_node}  {}",
            "self",
            name_of(this_node)
        )?;

        for member in network.members {
            writeln!(
                out,
                "{:NET_COLUMNS$}{}  {}  {}",
                "member",
                member.node,
                link_word(member.connection),
                name_of(member.node),
            )?;
        }

        Ok(())
    }

    fn net_name(&mut self, args: &NetNameArgs, out: &mut dyn Write) -> io::Result<()> {
        let name = match &args.name {
            Some(text) => Some(
                text.parse::<NetworkName>()
                    .map_err(|err: NodeError| usage_error(&err.to_string()))?,
            ),
            None => None,
        };

        let config = self.ensure_node()?;

        self.runtime.block_on(async {
            let mut client = Client::connect(&config).await.map_err(node_error)?;

            match (name, args.clear) {
                (Some(name), false) => client
                    .set_network_name(Some(&name))
                    .await
                    .map_err(node_error),
                (None, true) => client.set_network_name(None).await.map_err(node_error),
                (None, false) => match client.network_name().await {
                    Ok(Some(name)) => writeln!(out, "{name}"),
                    Ok(None) => Ok(()),
                    Err(err) => Err(node_error(err)),
                },
                (Some(_), true) => Ok(()),
            }
        })
    }

    fn ping(&mut self, args: &PingArgs, out: &mut dyn Write) -> io::Result<()> {
        let config = Self::config()?;
        let node = self.resolve_node(&config, &args.node_id, |name, _| {
            io::Error::other(format!("{name} is not a member of this network"))
        })?;

        let pong = self.runtime.block_on(async {
            let mut client = Client::connect(&config).await.map_err(node_error)?;

            client.ping(node).await.map_err(|err| ping_error(err, node))
        })?;

        out.write_all(ping_line(node, &pong).as_bytes())
    }

    fn remove(&mut self, args: &RemoveArgs, _out: &mut dyn Write) -> io::Result<()> {
        let config = self.ensure_node()?;
        let node = self.resolve_node(&config, &args.node_id, |name, in_network| {
            not_a_member_error(name, in_network)
        })?;

        self.runtime.block_on(async {
            let mut client = Client::connect(&config).await.map_err(node_error)?;

            client
                .remove(node)
                .await
                .map_err(|err| remove_error(err, node))
        })
    }

    fn resources(&mut self, out: &mut dyn Write) -> io::Result<()> {
        let config = Self::config()?;

        let (this_node, resources) = self.runtime.block_on(async {
            let mut client = Client::connect(&config).await.map_err(node_error)?;
            let this_node = client.node_id();
            let resources = client.resources().await.map_err(node_error)?;

            Ok::<_, io::Error>((this_node, resources))
        })?;

        out.write_all(resources_text(this_node, &resources).as_bytes())
    }

    fn services(&mut self, out: &mut dyn Write) -> io::Result<()> {
        let config = self.ensure_node()?;

        let services = self.runtime.block_on(async {
            let mut client = Client::connect(&config).await.map_err(node_error)?;

            client.services().await.map_err(node_error)
        })?;

        let port_text =
            |port: Option<u16>| port.map_or_else(|| "-".to_owned(), |port| port.to_string());
        let width = services
            .iter()
            .map(|service| service.name.as_str().len())
            .max()
            .unwrap_or(0)
            + 2;
        let port_width = services
            .iter()
            .map(|service| port_text(service.port).len())
            .max()
            .unwrap_or(0)
            + 2;
        for service in services {
            let nodes: Vec<String> = service.nodes.iter().map(NodeId::to_string).collect();
            writeln!(
                out,
                "{:width$}{:port_width$}{}",
                service.name.as_str(),
                port_text(service.port),
                nodes.join(" ")
            )?;
        }

        Ok(())
    }

    fn start(&mut self, args: &StartArgs, _out: &mut dyn Write) -> io::Result<()> {
        #[cfg(windows)]
        if args.foreground {
            Self::config()?;
            if dns_setup_windows::elevated() {
                if args.unelevated {
                    return Err(io::Error::other(format!(
                        "{}: it still has them",
                        dns_setup_windows::UNELEVATED_FAILED
                    )));
                }
                return self.run_in_foreground_unelevated();
            }
        }
        if args.foreground {
            return self.run_in_foreground(args.detach);
        }

        self.ensure_node().map(drop)
    }

    fn status(&mut self, out: &mut dyn Write) -> io::Result<()> {
        let running = lock_is_held(&Self::config()?)?;

        writeln!(out, "{}", if running { "running" } else { "not running" })
    }

    fn stop(&mut self, _out: &mut dyn Write) -> io::Result<()> {
        self.stop_node(&Self::config()?, STOP_TIMEOUT)
    }
}

impl App {
    #[cfg(unix)]
    fn dns_setup(&mut self, setup: &DnsSetupArgs) -> io::Result<()> {
        #[cfg(target_os = "macos")]
        {
            if setup.boot {
                dns_setup::boot();
                return Ok(());
            }
            if setup.apply {
                dns_setup::apply(setup.nameserver.as_deref(), setup.port);
                return Ok(());
            }
            let config = Self::config()?;
            let address = if self.node_answers(&config) {
                self.runtime.block_on(async {
                    let mut client = Client::connect(&config).await.map_err(node_error)?;
                    let dns = client.dns().await.map_err(node_error)?;
                    Ok::<_, io::Error>(dns.address)
                })?
            } else {
                config.dns_address.clone()
            };
            dns_setup::setup(&self.runtime, &address)?;
            self.set_dns_on_node(true).map_err(|err| {
                io::Error::other(format!(
                    "{err}; this Mac is set up, but noos dns isn't on; run `noos dns setup` again \
                     once the node starts, or `noos dns remove` to undo the setup"
                ))
            })
        }
        #[cfg(target_os = "linux")]
        {
            if setup.boot {
                dns_setup_linux::boot();
                return Ok(());
            }
            if setup.apply {
                dns_setup_linux::apply(setup.nameserver.as_deref(), setup.port);
                return Ok(());
            }
            dns_setup_linux::check_system()?;
            let config = Self::config()?;
            let address = if self.node_answers(&config) {
                self.runtime.block_on(async {
                    let mut client = Client::connect(&config).await.map_err(node_error)?;
                    let dns = client.dns().await.map_err(node_error)?;
                    Ok::<_, io::Error>(dns.address)
                })?
            } else {
                config.dns_address.clone()
            };
            dns_setup_linux::setup(&self.runtime, &address)?;
            self.set_dns_on_node(true).map_err(|err| {
                io::Error::other(format!(
                    "{err}; this device is set up, but noos dns isn't on; run `noos dns setup` \
                     again once the node starts, or `noos dns remove` to undo the setup"
                ))
            })
        }
    }

    #[cfg(windows)]
    fn dns_setup(&mut self, _setup: &DnsSetupArgs) -> io::Result<()> {
        if !dns_setup_windows::elevated() {
            return Err(dns_setup_windows::needs_rights("setup"));
        }
        let config = Self::config()?;
        self.refuse_an_administrator_node(&config)?;
        let address = if self.node_answers(&config) {
            self.runtime.block_on(async {
                let mut client = Client::connect(&config).await.map_err(node_error)?;
                let dns = client.dns().await.map_err(node_error)?;
                Ok::<_, io::Error>(dns.address)
            })?
        } else {
            config.dns_address.clone()
        };
        let name_server = dns_setup_windows::name_server(&address)?;
        dns_setup_windows::setup(&name_server)?;
        self.set_dns_on_node(true).map_err(|err| {
            io::Error::other(format!(
                "{err}; this device is set up, but noos dns isn't on; run `noos dns setup` again \
                 once the node starts, or `noos dns remove` to undo the setup"
            ))
        })
    }

    #[cfg(windows)]
    fn refuse_an_administrator_node(&mut self, config: &Config) -> io::Result<()> {
        if self.node_answers(config) && dns_setup_windows::marked_administrator(config) {
            return Err(io::Error::other(dns_setup_windows::ADMINISTRATOR_NODE));
        }
        Ok(())
    }

    fn set_dns_on_node(&mut self, on: bool) -> io::Result<()> {
        let config = self.ensure_node()?;
        self.runtime.block_on(async {
            let mut client = Client::connect(&config).await.map_err(node_error)?;
            client.set_dns(on).await.map_err(node_error)
        })
    }

    #[cfg(unix)]
    fn dns_remove(&mut self, remove: &DnsRemoveArgs) -> io::Result<()> {
        #[cfg(target_os = "macos")]
        {
            if remove.apply {
                dns_setup::undo();
                return Ok(());
            }
            let config = Self::config()?;
            let pending = config.data_dir.join(DNS_REMOVE_PENDING);
            let set_up = dns_setup::is_set_up();
            if !set_up && !pending.exists() {
                return Ok(());
            }
            let left = |err: io::Error| {
                io::Error::other(format!(
                    "{err}; this Mac's setup is undone, but noos dns may still be on; run `noos \
                     dns remove` again once the node starts"
                ))
            };
            if set_up {
                let made = Note::make(&config, &pending)?;
                if let Err(err) = dns_setup::remove(&self.runtime) {
                    made.take_back();
                    return Err(err);
                }
            }
            self.set_dns_on_node(false).map_err(left)?;
            match std::fs::remove_file(&pending) {
                Err(err) if err.kind() != io::ErrorKind::NotFound => Err(left(err)),
                _ => Ok(()),
            }
        }
        #[cfg(target_os = "linux")]
        {
            if remove.apply {
                dns_setup_linux::undo();
                return Ok(());
            }
            let config = Self::config()?;
            let pending = config.data_dir.join(DNS_REMOVE_PENDING);
            let set_up = dns_setup_linux::is_set_up();
            if !set_up && !pending.exists() {
                return Ok(());
            }
            let left = |err: io::Error| {
                io::Error::other(format!(
                    "{err}; this device's setup is undone, but noos dns may still be on; run \
                     `noos dns remove` again once the node starts"
                ))
            };
            if set_up {
                let made = Note::make(&config, &pending)?;
                if let Err(err) = dns_setup_linux::remove(&self.runtime) {
                    made.take_back();
                    return Err(err);
                }
            }
            self.set_dns_on_node(false).map_err(left)?;
            match std::fs::remove_file(&pending) {
                Err(err) if err.kind() != io::ErrorKind::NotFound => Err(left(err)),
                _ => Ok(()),
            }
        }
    }

    #[cfg(windows)]
    fn dns_remove(&mut self, _remove: &DnsRemoveArgs) -> io::Result<()> {
        if !dns_setup_windows::elevated() {
            return Err(dns_setup_windows::needs_rights("remove"));
        }
        let config = Self::config()?;
        let pending = config.data_dir.join(DNS_REMOVE_PENDING);
        let set_up = dns_setup_windows::is_set_up()?;
        if !set_up && !pending.exists() {
            return Ok(());
        }
        self.refuse_an_administrator_node(&config)?;
        let left = |err: io::Error| {
            io::Error::other(format!(
                "{err}; this device's setup is undone, but noos dns may still be on; run `noos \
                 dns remove` again once the node starts"
            ))
        };
        if set_up {
            let made = Note::make(&config, &pending)?;
            if let Err(err) = dns_setup_windows::remove() {
                made.take_back();
                return Err(err);
            }
        }
        self.set_dns_on_node(false).map_err(left)?;
        match std::fs::remove_file(&pending) {
            Err(err) if err.kind() != io::ErrorKind::NotFound => Err(left(err)),
            _ => Ok(()),
        }
    }
}

fn join_error(err: NodeError) -> io::Error {
    match err {
        NodeError::AlreadyInNetwork { .. } => {
            io::Error::other("this node is already in a network; run noos leave first")
        }
        NodeError::Removed { .. } => io::Error::other("this node was removed from that network"),
        NodeError::Rejected { .. } => io::Error::other("the invite code is invalid or expired"),
        NodeError::Unreachable { .. } => io::Error::other("could not reach the inviting node"),
        err => node_error(err),
    }
}

fn leave_error(err: NodeError) -> io::Error {
    match err {
        NodeError::NotInNetwork => io::Error::other("this node is not in a network"),
        err => node_error(err),
    }
}

fn remove_error(err: NodeError, node: NodeId) -> io::Error {
    match err {
        NodeError::NotInNetwork => io::Error::other("this node is not in a network"),
        NodeError::RemoveSelf => io::Error::other("this node can't remove itself; run noos leave"),
        NodeError::NotMember { .. } => {
            io::Error::other(format!("{node} is not a member of this network"))
        }
        err => node_error(err),
    }
}

#[cfg(unix)]
struct Signals {
    interrupt: tokio::signal::unix::Signal,
    terminate: tokio::signal::unix::Signal,
}

#[cfg(unix)]
impl Signals {
    fn catch() -> io::Result<Self> {
        Ok(Self {
            interrupt: catch_signal(SignalKind::interrupt())?,
            terminate: catch_signal(SignalKind::terminate())?,
        })
    }

    async fn recv(&mut self) -> i32 {
        tokio::select! {
            _ = self.interrupt.recv() => INTERRUPTED,
            _ = self.terminate.recv() => TERMINATED,
        }
    }
}

#[cfg(windows)]
struct Signals {
    interrupt: Option<tokio::signal::windows::CtrlC>,
    break_key: Option<tokio::signal::windows::CtrlBreak>,
    closing: Option<tokio::signal::windows::CtrlClose>,
}

#[cfg(windows)]
impl Signals {
    fn catch() -> Self {
        use tokio::signal::windows::{ctrl_break, ctrl_c, ctrl_close};

        honour_ctrl_c();
        Self {
            interrupt: ctrl_c().ok(),
            break_key: ctrl_break().ok(),
            closing: ctrl_close().ok(),
        }
    }

    async fn recv(&mut self) -> i32 {
        let ctrl_c = async {
            match &mut self.interrupt {
                Some(events) => drop(events.recv().await),
                None => std::future::pending().await,
            }
        };
        let ctrl_break = async {
            match &mut self.break_key {
                Some(events) => drop(events.recv().await),
                None => std::future::pending().await,
            }
        };
        let ctrl_close = async {
            match &mut self.closing {
                Some(events) => drop(events.recv().await),
                None => std::future::pending().await,
            }
        };

        tokio::select! {
            () = ctrl_c => INTERRUPTED,
            () = ctrl_break => INTERRUPTED,
            () = ctrl_close => TERMINATED,
        }
    }
}

const INTERRUPTED: i32 = 130;

const TERMINATED: i32 = 143;

trait LocalStream: tokio::io::AsyncRead + tokio::io::AsyncWrite + Send + Unpin {}

impl<T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Send + Unpin> LocalStream for T {}

enum LocalListener {
    #[cfg(unix)]
    Unix(PrivateListener),
    Tcp(Vec<tokio::net::TcpListener>),
}

impl LocalListener {
    async fn accept(&self) -> io::Result<Box<dyn LocalStream>> {
        match self {
            #[cfg(unix)]
            LocalListener::Unix(listener) => {
                let (stream, _) = listener.listener.accept().await?;
                Ok(Box::new(stream))
            }
            LocalListener::Tcp(listeners) => {
                let second = async {
                    match listeners.get(1) {
                        Some(listener) => listener.accept().await,
                        None => std::future::pending().await,
                    }
                };
                let (stream, _) = tokio::select! {
                    accepted = listeners[0].accept() => accepted?,
                    accepted = second => accepted?,
                };
                let _ = stream.set_nodelay(true);
                Ok(Box::new(stream))
            }
        }
    }

    fn close(self) {
        match self {
            #[cfg(unix)]
            LocalListener::Unix(listener) => listener.remove(),
            LocalListener::Tcp(listeners) => drop(listeners),
        }
    }
}

async fn bind_tcp(address: &TcpAddress) -> io::Result<Vec<tokio::net::TcpListener>> {
    let could_not_listen = || io::Error::other(format!("could not listen on {address}"));
    let mut listeners = Vec::new();

    for (at, addr) in address.socket_addrs().into_iter().enumerate() {
        match tokio::net::TcpListener::bind(addr).await {
            Ok(listener) => listeners.push(listener),
            Err(err)
                if address.is_localhost()
                    && at > 0
                    && !matches!(
                        err.kind(),
                        io::ErrorKind::AddrInUse | io::ErrorKind::PermissionDenied
                    ) => {}
            Err(_) => return Err(could_not_listen()),
        }
    }

    Ok(listeners)
}

#[cfg(unix)]
struct PrivateListener {
    listener: tokio::net::UnixListener,
    path: std::path::PathBuf,
    file: (u64, u64),
}

#[cfg(unix)]
impl PrivateListener {
    fn bind(path: &std::path::Path) -> io::Result<Self> {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};

        use rustix::{fs::Mode, process::umask};

        let previous = umask(Mode::from_raw_mode(0o177));
        let bound = tokio::net::UnixListener::bind(path);
        umask(previous);
        let listener = bound?;

        let meta = match std::fs::symlink_metadata(path) {
            Ok(meta) => meta,
            Err(err) => {
                let _ = std::fs::remove_file(path);
                return Err(err);
            }
        };
        let bound = Self {
            listener,
            path: path.to_owned(),
            file: (meta.dev(), meta.ino()),
        };

        if let Err(err) = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)) {
            bound.remove();
            return Err(err);
        }
        Ok(bound)
    }

    fn remove(self) {
        use std::os::unix::fs::MetadataExt;

        let ours = std::fs::symlink_metadata(&self.path)
            .is_ok_and(|meta| (meta.dev(), meta.ino()) == self.file);
        if ours {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

async fn serve_connections(
    listener: &LocalListener,
    mut signals: Signals,
    config: &Config,
    node: Option<NodeId>,
    name: &SocketName,
) -> io::Result<()> {
    let mut connections = tokio::task::JoinSet::new();

    loop {
        tokio::select! {
            _ = signals.recv() => break,
            accepted = listener.accept() => match accepted {
                Ok(local) => match node {
                    Some(node) => {
                        connections.spawn(join_connection(local, config.clone(), node, name.clone()));
                    }
                    None => {
                        connections.spawn(join_any(local, config.clone(), name.clone()));
                    }
                },
                Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
            },
            Some(_) = connections.join_next(), if !connections.is_empty() => (),
        }
    }

    connections.shutdown().await;
    Ok(())
}

async fn join_connection(
    local: Box<dyn LocalStream>,
    config: Config,
    node: NodeId,
    name: SocketName,
) {
    let joined = async {
        let client = Client::connect(&config).await?;
        client.forward(node, &name).await
    };

    match joined.await {
        Ok(remote) => noos_node::join_streams(local, remote).await,
        Err(err) => {
            drop(local);
            eprintln!("noos: {}", forward_error(err, node, &name));
        }
    }
}

async fn join_any(local: Box<dyn LocalStream>, config: Config, name: SocketName) {
    let nodes = async {
        let mut client = Client::connect(&config).await?;
        let services = client.services().await?;

        let nodes = services
            .into_iter()
            .find(|service| service.name == name)
            .map_or_default(|service| service.nodes);
        Ok::<_, NodeError>(nodes)
    };
    let nodes = match nodes.await {
        Ok(nodes) => nodes,
        Err(err) => {
            drop(local);
            eprintln!("noos: {}", node_error(err));
            return;
        }
    };

    for node in nodes {
        let joined = async {
            let client = Client::connect(&config).await?;
            client.forward(node, &name).await
        };
        if let Ok(remote) = joined.await {
            noos_node::join_streams(local, remote).await;
            return;
        }
    }

    drop(local);
    eprintln!("noos: no node serves {name}");
}

async fn connect_targets(
    config: &Config,
    node: Option<NodeId>,
    name: &SocketName,
) -> io::Result<Vec<NodeId>> {
    let mut client = Client::connect(config).await.map_err(node_error)?;
    let this = client.node_id();

    match node {
        Some(node) if node != this => {
            let network = client.network().await.map_err(node_error)?;
            if network.network.is_none() {
                return Err(io::Error::other("this node is not in a network"));
            }
            if !network.is_member(node) {
                return Err(io::Error::other(format!(
                    "{node} is not a member of this network"
                )));
            }
            Ok(vec![node])
        }
        Some(node) => Ok(vec![node]),
        None => {
            let services = client.services().await.map_err(node_error)?;
            let nodes = services
                .into_iter()
                .find(|service| &service.name == name)
                .map_or_default(|service| service.nodes);
            Ok(nodes)
        }
    }
}

fn forward_error(err: NodeError, node: NodeId, name: &SocketName) -> io::Error {
    match err {
        NodeError::NotInNetwork => io::Error::other("this node is not in a network"),
        NodeError::NotMember { .. } | NodeError::Rejected { .. } => {
            io::Error::other(format!("{node} is not a member of this network"))
        }
        NodeError::Unreachable { .. } | NodeError::Timeout { .. } => {
            io::Error::other(format!("could not reach {node}"))
        }
        NodeError::DoesNotExpose { .. } => {
            io::Error::other(format!("{node} does not expose {name}"))
        }
        NodeError::CouldNotConnect { .. } => {
            io::Error::other(format!("{node} could not connect to {name}"))
        }
        err => node_error(err),
    }
}

fn no_unix_sockets() -> io::Error {
    io::Error::other("Unix sockets are not supported on Windows")
}

fn sockets_error(err: NodeError) -> io::Error {
    match err {
        NodeError::InsideDataDir { path } => io::Error::other(format!(
            "{} is inside the node's data folder",
            path.display()
        )),
        NodeError::NotExposed { name } => io::Error::other(format!("{name} is not exposed")),
        err => node_error(err),
    }
}

fn run_error(err: NodeError, node: NodeId, program: &str) -> io::Error {
    let message = match err {
        NodeError::NotInNetwork => "this node is not in a network".to_owned(),
        NodeError::NotMember { .. } => format!("{node} is not a member of this network"),
        NodeError::Unreachable { .. } | NodeError::Timeout { .. } => {
            format!("could not reach {node}")
        }
        NodeError::Rejected { .. } | NodeError::DoesNotAcceptRuns { .. } => {
            format!("{node} does not accept noos run from this node")
        }
        NodeError::CouldNotStart { .. } => format!("{node} could not start {program}"),
        err => node_error(err).to_string(),
    };
    io::Error::other(RunFailure(message))
}

fn accept_runs_error(err: NodeError) -> io::Error {
    match err {
        NodeError::NotMember { node } => {
            io::Error::other(format!("{node} is not a member of this network"))
        }
        NodeError::NotAllowedToRun { node } => io::Error::other(format!(
            "{node} is not allowed to run commands on this node"
        )),
        err => node_error(err),
    }
}

fn ping_error(err: NodeError, node: NodeId) -> io::Error {
    match err {
        NodeError::NotMember { .. } => {
            io::Error::other(format!("{node} is not a member of this network"))
        }
        NodeError::Unreachable { .. } => io::Error::other(format!("could not reach {node}")),
        NodeError::Rejected { .. } => io::Error::other(format!("{node} refused the ping")),
        NodeError::Timeout { .. } => io::Error::other(format!("{node} did not answer")),
        err => node_error(err),
    }
}

fn link_word(link: Option<Route>) -> &'static str {
    link.map_or("-", route_word)
}

fn not_a_member_error(name: &str, in_network: bool) -> io::Error {
    if in_network {
        io::Error::other(format!("{name} is not a member of this network"))
    } else {
        io::Error::other("this node is not in a network")
    }
}

#[derive(Debug)]
struct AmbiguousNode(String);

impl std::fmt::Display for AmbiguousNode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for AmbiguousNode {}

fn is_ambiguous_node(err: &io::Error) -> bool {
    err.get_ref()
        .is_some_and(|inner| inner.downcast_ref::<AmbiguousNode>().is_some())
}

fn node_error(err: NodeError) -> io::Error {
    match err {
        NodeError::Io(err) => err,
        NodeError::NodeNotRunning { .. } => io::Error::other("the node is not running"),
        err => io::Error::other(err),
    }
}

struct Note {
    note: Option<PathBuf>,
    folders: Vec<PathBuf>,
}

impl Note {
    fn make(config: &Config, pending: &std::path::Path) -> io::Result<Note> {
        let folders: Vec<PathBuf> = config
            .data_dir
            .ancestors()
            .take_while(|folder| !folder.as_os_str().is_empty() && !folder.exists())
            .map(std::path::Path::to_path_buf)
            .collect();
        let mut made = Note {
            note: None,
            folders,
        };
        let result = (|| {
            config.create_data_dir().map_err(node_error)?;
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(pending)
            {
                Ok(_) => made.note = Some(pending.to_path_buf()),
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists && pending.is_file() => {}
                Err(err) => {
                    return Err(io::Error::other(format!("{}: {err}", pending.display())));
                }
            }
            Ok(())
        })();
        match result {
            Ok(()) => Ok(made),
            Err(err) => {
                made.take_back();
                Err(err)
            }
        }
    }

    fn take_back(self) {
        if let Some(note) = &self.note {
            let _ = std::fs::remove_file(note);
        }
        for folder in &self.folders {
            let _ = std::fs::remove_dir(folder);
        }
    }
}

fn lock_is_held(config: &Config) -> io::Result<bool> {
    let file = match std::fs::File::open(config.lock_path()) {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(err),
    };

    match file.try_lock() {
        Ok(()) => {
            file.unlock()?;
            Ok(false)
        }
        Err(std::fs::TryLockError::WouldBlock) => Ok(true),
        Err(std::fs::TryLockError::Error(err)) => Err(err),
    }
}

#[cfg(unix)]
fn catch_signal(kind: SignalKind) -> io::Result<tokio::signal::unix::Signal> {
    signal(kind)
}

#[cfg(windows)]
fn spawn_detached(command: &mut ProcessCommand) -> io::Result<std::process::Child> {
    use windows_sys::Win32::{
        Foundation::ERROR_ACCESS_DENIED,
        System::Threading::{
            CREATE_BREAKAWAY_FROM_JOB, CREATE_NEW_PROCESS_GROUP, DETACHED_PROCESS,
        },
    };

    noos_sys::windows::detach_std_handles();

    let detached = DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP;
    match command
        .creation_flags(detached | CREATE_BREAKAWAY_FROM_JOB)
        .spawn()
    {
        Err(err) if err.raw_os_error() == Some(ERROR_ACCESS_DENIED.cast_signed()) => {
            command.creation_flags(detached).spawn()
        }
        spawned => spawned,
    }
}

#[cfg(windows)]
fn honour_ctrl_c() {
    noos_sys::windows::honour_ctrl_c();
}

#[cfg(test)]
mod tests {
    use noos_node::{Cpu, Disk, Gpu, GpuMemory, Hardware, Usage, hardware_lines};

    const GIB: u64 = 1 << 30;

    fn block(hardware: &Hardware, usage: &Usage) -> String {
        use std::fmt::Write as _;
        hardware_lines(Some(hardware), usage)
            .lines()
            .fold(String::new(), |mut text, line| {
                let _ = writeln!(text, "  {line}");
                text
            })
    }

    fn linux() -> Hardware {
        Hardware {
            os: "linux".to_owned(),
            arch: Some("x86_64".to_owned()),
            cpu: Some(Cpu {
                model: "Intel(R) Core(TM) i7-8850H CPU @ 2.60GHz".to_owned(),
                cores: Some(6),
                threads: 12,
            }),
            memory: Some(32 * GIB),
            disks: vec![Disk {
                path: "/".to_owned(),
                size: 512 * GIB,
            }],
            gpus: vec![
                Gpu {
                    name: "NVIDIA GeForce RTX 4090".to_owned(),
                    memory: GpuMemory::Bytes(24 * GIB),
                },
                Gpu {
                    name: "Tesla T4".to_owned(),
                    memory: GpuMemory::Unknown,
                },
            ],
        }
    }

    #[test]
    fn busy_follows_cpu_and_free_follows_memory() {
        let usage = Usage {
            busy: Some(7),
            free: Some(45 * GIB / 2),
            gpus: vec![Some(22 * GIB), Some(GIB / 2)],
        };

        assert_eq!(
            block(&linux(), &usage),
            "  system  linux x86_64\n\
             \x20 cpu     Intel(R) Core(TM) i7-8850H CPU @ 2.60GHz, 6 cores, 12 threads\n\
             \x20 busy    7%\n\
             \x20 memory  32.0 GiB\n\
             \x20 free    22.5 GiB\n\
             \x20 disk    512.0 GiB at /\n\
             \x20 gpu     NVIDIA GeForce RTX 4090, 24.0 GiB, 22.0 GiB free\n\
             \x20 gpu     Tesla T4, unknown, 512.0 MiB free\n",
        );
    }

    #[test]
    fn busy_is_a_whole_percent_from_0_to_100() {
        for (busy, shown) in [(0, "0%"), (100, "100%")] {
            let usage = Usage {
                busy: Some(busy),
                ..Usage::default()
            };
            let lines = block(&linux(), &usage);
            assert!(lines.contains(&format!("\n  busy    {shown}\n")), "{lines}");
        }
    }

    #[test]
    fn usage_that_is_not_known_shows_unknown() {
        let mut hardware = linux();
        hardware.cpu = None;
        hardware.memory = None;

        assert_eq!(
            block(&hardware, &Usage::default()),
            "  system  linux x86_64\n\
             \x20 cpu     unknown\n\
             \x20 busy    unknown\n\
             \x20 memory  unknown\n\
             \x20 free    unknown\n\
             \x20 disk    512.0 GiB at /\n\
             \x20 gpu     NVIDIA GeForce RTX 4090, 24.0 GiB, unknown free\n\
             \x20 gpu     Tesla T4, unknown, unknown free\n",
        );
    }

    #[test]
    fn a_gpu_missing_from_the_usage_shows_unknown_free() {
        let usage = Usage {
            busy: Some(1),
            free: Some(GIB),
            gpus: vec![Some(GIB)],
        };

        let lines = block(&linux(), &usage);

        assert!(
            lines.ends_with(
                "  gpu     NVIDIA GeForce RTX 4090, 24.0 GiB, 1.0 GiB free\n\
                 \x20 gpu     Tesla T4, unknown, unknown free\n"
            ),
            "{lines}",
        );
    }

    #[test]
    fn gpu_lines_off_linux_are_unchanged() {
        let hardware = Hardware {
            os: "macos".to_owned(),
            arch: Some("aarch64".to_owned()),
            cpu: None,
            memory: Some(16 * GIB),
            disks: Vec::new(),
            gpus: vec![
                Gpu {
                    name: "Apple M2 Pro".to_owned(),
                    memory: GpuMemory::Shared,
                },
                Gpu {
                    name: "Radeon Pro 560X".to_owned(),
                    memory: GpuMemory::Bytes(4 * GIB),
                },
            ],
        };
        let usage = Usage {
            busy: Some(42),
            free: Some(8 * GIB),
            gpus: Vec::new(),
        };

        assert_eq!(
            block(&hardware, &usage),
            "  system  macos aarch64\n\
             \x20 cpu     unknown\n\
             \x20 busy    42%\n\
             \x20 memory  16.0 GiB\n\
             \x20 free    8.0 GiB\n\
             \x20 gpu     Apple M2 Pro, shared memory\n\
             \x20 gpu     Radeon Pro 560X, 4.0 GiB\n",
        );
    }

    #[test]
    fn a_windows_node_shows_busy_and_free_unknown() {
        let hardware = Hardware {
            os: "windows".to_owned(),
            arch: None,
            cpu: None,
            memory: None,
            disks: Vec::new(),
            gpus: Vec::new(),
        };

        assert_eq!(
            block(&hardware, &Usage::default()),
            "  system  windows unknown\n\
             \x20 cpu     unknown\n\
             \x20 busy    unknown\n\
             \x20 memory  unknown\n\
             \x20 free    unknown\n",
        );
    }

    #[test]
    fn ping_and_remove_read_the_ids_node_id_reads() {
        use super::{NodeArg, parse_node_id_or_name};

        let hex = "ae58ff8833241ac82d6ff7611046ed67b5072d142c588d0063e942d9a75502b6";
        let base32 = "vzmp7cbteqnmqllp65qrarxnm62qoliufrmi2add5fbntj2vak3a";

        for input in [hex, base32, &base32.to_uppercase()] {
            let node = parse_node_id_or_name(input).expect("an ID `NodeId` reads");
            assert_eq!(
                node,
                NodeArg::Id(
                    input
                        .parse::<noos_node::NodeId>()
                        .expect("the ID as `NodeId` reads it")
                ),
                "`{input}`"
            );
        }

        assert_eq!(
            parse_node_id_or_name("forge").expect("a name"),
            NodeArg::Name("forge".parse::<noos_node::NodeName>().expect("a node name"))
        );
        assert!(parse_node_id_or_name(&hex.to_uppercase()).is_err());
        assert!(parse_node_id_or_name("forge-").is_err());
    }
}
