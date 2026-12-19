//! Command-line interface for Noös.
//!
//! Parsing ([`Cli`]) is separate from behavior ([`Handler`]), so tests can drive
//! [`run`] with parsed arguments, an in-memory output stream, and a fake handler.
//!
//! Commands that need a local node go through [`noos_node::Client`], and [`App`] runs
//! them on a small tokio runtime while [`Handler`] stays synchronous. `invite`, `join`,
//! `leave` and `remove` start the node in the background first if none is running, silently, the
//! same way `noos start` does; `net` and `ping` only ever talk to a node that is already
//! there. A node in the background is `noos start --foreground` with no terminal, and on Linux
//! and macOS in a session of its own, so the two are one node run two ways.
//!
//! `noos start` and `noos stop` say nothing and exit 0 when the node ends up the way they
//! were asked for, including when it already was: a running node for `start`, and none for
//! `stop`. `noos stop` returns once the node has exited, so a `noos start` straight after it
//! starts a node rather than finding the old one on its way out; a node that answers the
//! request and is still there after about 5 seconds is reported as `noos: the node did not
//! stop`, exit 1.
//!
//! `noos status` prints `running` or `not running` and exits 0 either way, without starting
//! a node. It reads the data directory's lock rather than the socket, because the lock goes
//! with the node's process while a killed node's socket file stays behind. That makes it the
//! check a script, such as `install.sh` deciding whether to restart a node, can rely on.
//!
//! Every command answers and exits. `noos invite` prints one invite code on stdout, and
//! nothing anywhere else, because the code is the thing to copy, pipe, or paste into
//! another node: the node it came from keeps that code valid for 10 minutes on its own, so
//! nothing has to stay running to honour it.
//!
//! `noos join` prints nothing at all when it works, because what changed is the node's
//! network, which `noos net` reports. A join that did not work says why on stderr and exits
//! non-zero, so a script can tell the two apart: an argument that is not a code is clap's
//! usage error (exit 2, before anything runs), and every other failure is this node's own
//! answer.
//!
//! `noos leave` is the same: nothing printed when it works, which it does whenever the node
//! was in a network, even if no other member could be told, because telling them is best
//! effort and they learn it when they next reach this node. A node in no network has nothing
//! to leave, so it says `noos: this node is not in a network` on stderr and exits 1.
//!
//! `noos remove <NODE_ID>` is the same again: nothing printed when it works, and the member is
//! gone from this node's `noos net` and `noos resources` once it has exited. The other members
//! learn of it afterwards, from this node or from any member that knows of it, and a removed
//! node can never join that network again. What it refuses it says on stderr with exit 1: no
//! network, this node's own ID, and a node this node doesn't list, in that order. Like `noos
//! ping`, it takes a full node ID, so anything else is clap's usage error.
//!
//! `noos net` prints a node's network as rows: which network it is in, this node's own ID, and
//! every member it lists with the link this node currently holds to it — `direct` or `relayed`, or
//! `-` for a member it trusts and holds no connection to. `noos ping` prints one line for one
//! member: its short ID, how long its answer took in whole milliseconds, and which link the answer
//! travelled on, then `, post-quantum` when that connection agreed its keys with X25519MLKEM768,
//! as it does unless the member is on noos 0.1.14 or earlier. A route is only something a live
//! connection can say, so a network fresh from a join reports `-` for every member, and a
//! `noos ping` is what changes that.
//!
//! Neither of those two starts a node, so with none running each says `noos: the node is not
//! running` on stderr and exits 1. What is not a node ID is clap's usage error instead, exit 2,
//! before anything reaches a node: a ping goes to one node, so it takes its ID in full, the way
//! `noos net` prints it, rather than a prefix that could name any number of nodes.
//!
//! `noos resources` prints one block per node: this node first, as its full ID and ` (self)`,
//! then every member by node ID, with an empty line between blocks. Each block lists the
//! node's system, CPU, memory, disks and GPUs, one labelled line each, and a member whose
//! hardware this node has not received is the one line `unknown`. A `busy` line after the CPU
//! and a `free` line after the memory, and each `nvidia-smi` GPU's free memory, say how much of
//! it is in use, as the node last measured it or the member last gave it. Like `noos net`, it
//! reports a node that is already running and starts none.
//!
//! `noos expose <NAME> <PATH>` offers a Unix socket on this machine to the members of this
//! node's network, `noos unexpose <NAME>` stops offering it, and `noos exposed` lists what is
//! offered; the first two print nothing when they work. `noos forward <NODE_ID>:<NAME> <PATH>`
//! serves a member's exposed socket, or this node's own, at a local path, until Ctrl+C or SIGTERM:
//! it prints nothing while it works, and one line on stderr for each connection it couldn't join.
//! All four start the node like `noos invite`.
//!
//! `noos connect <[NODE_ID:]NAME>` joins its own standard input and output to one connection to
//! the socket a member exposes, chosen as `noos forward` chooses it, so a program that runs a proxy
//! command, such as `ssh` with `ProxyCommand`, reaches the socket through it. It copies both ways,
//! unchanged, keeps copying what the socket sends after its standard input ends, and exits 0 once
//! the socket's side has closed and everything it sent is written. A connection it can't open is
//! `noos forward`'s error for the same case, with nothing written to standard output, and exit 1.
//! Like `noos forward`, it starts the node.
//!
//! `noos forward <NAME> <PATH>`, with no node ID, serves the node that exposes the name as each
//! connection arrives, which may be this node. A name is exposed on one node at a time, the one
//! that exposed it last, so exposing a name a member exposes takes it over. Only members on noos
//! 0.1.37 or earlier, which don't give it up, can leave a name with several nodes, tried in turn
//! by node ID. A connection the node can't be reached for, or that it doesn't accept, is closed
//! without any bytes, and `noos: no node serves <NAME>` printed, and it starts even when no node
//! exposes the name yet. A name never has a `:`, which is how the two forms are told apart.
//! `noos services` lists every name exposed in the network, this node's included, with the ID of
//! the node that exposes it, from the names each member last gave this node; like `noos exposed`,
//! it starts the node.
//!
//! `noos dns` serves every name in the network on a loopback address of its own on this device, so
//! a program reaches each at one fixed address and port, wherever in the network it runs. It is
//! off until `noos dns on` turns it on, and `noos dns off` turns it off; both print nothing, and
//! the choice is kept across restarts. While it is on, the node also answers DNS lookups of the
//! names by name, over UDP and TCP on `127.0.0.1:53` on Windows and `127.0.0.1:5380` elsewhere, or
//! the loopback address and port in `NOOS_DNS_ADDRESS`: a query of type A for
//! `<SERVICE>.<NETWORK>.noos`, where `<NETWORK>` is the network's name and `<SERVICE>` a name with
//! a port, is answered with the address `noos dns` shows for it. `noos dns` prints `off`, or `on`,
//! answering on the address it answers queries on or not, and one line per name with a port: the
//! name, its `<ADDRESS>:<PORT>`, and whether the node listens there. Each connection goes to the
//! node that exposes the name, as `noos forward <NAME>` sends one, and one no node accepts is
//! closed without any bytes. Like `noos services`, it starts the node.
//!
//! `noos dns setup` sets the device up to reach the names by name, in any program, and turns `noos
//! dns` on; `noos dns remove` undoes it and turns it off. Both print nothing. On macOS and Linux
//! they reach a name at any port, with administrator rights from `sudo`; on Windows they run from
//! an elevated shell, and a name is reached at the port it was exposed at.
//!
//! Wherever they take a `<PATH>`, `noos expose` and `noos forward` also take a TCP address,
//! `tcp:<HOST>:<PORT>`; text starting with `tcp:` that isn't one is clap's usage error. `noos
//! forward` listens on a TCP address only on loopback, `127.0.0.1`, `[::1]` or `localhost`, which
//! is both of the others, and refuses any other host as a usage error, exit 2, before anything
//! else. Windows has no Unix sockets, so there both commands refuse a path, and take only TCP
//! addresses.
//!
//! `noos run <NODE_ID> -- <COMMAND> [ARGS...]` runs a command on a member, with no shell in
//! between, and is that command as far as its caller can tell: the command's stdout and stderr
//! are written to its own as they arrive, its stdin is sent to the command's, and it exits with
//! the command's exit code, 128 + `N` for a command ended by signal `N`. On Ctrl+C or SIGTERM it
//! stops the command and exits 130 or 143; on Windows, Ctrl+C and Ctrl+Break exit 130 and closing
//! its console 143. Its own failures, usage errors included, print one line and exit 255 rather
//! than 1 or 2, so they can't be mistaken for the command's exit code.
//!
//! `noos run <NODE_ID> --here -- <COMMAND> [ARGS...]` runs it in a copy of the current folder on
//! the member instead of its user's home directory, without the paths a `.noosignore` in the
//! folder matches, and brings the changes it made there back before it exits, Ctrl+C and SIGTERM
//! included. A path that was changed here too while it ran keeps the version here, and the run's
//! is written beside it, as `<PATH>.noos-<RUN_ID>`, with `noos: kept your <PATH>; the run's
//! version is at <PATH>.noos-<RUN_ID>` on stderr for each.
//!
//! `noos run [--cpus <N>] [--memory <SIZE>] [--gpu-memory <SIZE>] -- <COMMAND> [ARGS...]`, with no
//! node ID, runs it on a node with room for what the options ask, chosen as
//! [`placement`] describes: this node when it fits, which runs the command itself in the current
//! folder with this command's environment, and otherwise a member, as `noos run <NODE_ID> --here`
//! would, trying the next one that fits when one can't be reached or doesn't accept it. When none
//! fits, it fails with `noos: no node has room for this command`, exit 255. It says nothing about
//! which node it chose.
//!
//! A member runs commands only for the nodes its owner allowed with `noos accept-runs add
//! <NODE_ID>`, and `noos accept-runs remove <NODE_ID>` stops allowing one; both print nothing.
//! `noos accept-runs` lists the allowed node IDs, one per line. Like `noos invite`, both commands
//! start the node.
//!
//! `noos name` prints this node's name, `noos name <NAME>` sets it and `noos name --clear` removes
//! it; the last two print nothing. Like `noos invite`, all three start the node. A name that isn't
//! valid is a usage error, `noos: '<NAME>' is not a valid name; ...`, exit 2, before a node is
//! started. Every command that takes a `<NODE_ID>`, and the `NODE_ID:` part of `noos forward`,
//! also takes a node's name ([`NodeArg`]): the one node in this node's network, this node included,
//! with that name. A name more than one node has is refused with `noos: '<NAME>' names more than
//! one node: <NODE_ID>, <NODE_ID>`, the IDs in order, exit 1, and a name no node has fails as a
//! well-formed node ID this node doesn't know does, naming the name.
//!
//! Naming follows one rule: a subcommand is short (`noos net`), while what it reports
//! is a *network*, spelled out in prose and in `noos_node`'s API
//! ([`noos_node::Network`]).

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

/// What `noos dns setup` and `noos dns remove`'s machine work shares on the two Unix platforms.
#[cfg(unix)]
mod dns_setup_shared;

#[cfg(target_os = "linux")]
mod dns_setup_linux;

#[cfg(windows)]
mod dns_setup_windows;

/// The file in a node's data directory that says `noos dns remove` undid the device's setup but
/// hasn't turned DNS off yet: see `App::dns_remove`.
const DNS_REMOVE_PENDING: &str = "dns-remove-pending";

use node_log::StopReason;
use placement::Place;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(unix)]
use tokio::signal::unix::{SignalKind, signal};

/// How long the CLI waits for a node it started to answer on its socket.
///
/// The node binds its socket last, so an answering socket is the only readiness signal
/// there is.
const START_TIMEOUT: Duration = Duration::from_secs(5);

/// How long a command run from an elevated shell on Windows waits for a node it started as the
/// user to answer on its socket: `runas` starts `noos --start-as-user`, which starts the node and
/// waits for it, up to [`START_TIMEOUT`], itself.
#[cfg(windows)]
const START_AS_USER_TIMEOUT: Duration = Duration::from_secs(10);

/// How often [`App::start_daemon`] asks whether the node it started is answering yet.
const START_POLL: Duration = Duration::from_millis(50);

/// How long `noos stop` waits for the node it asked to stop to exit.
///
/// A node waits at most a second for its connections to close, so this is the rest of the
/// node's shutdown with plenty to spare.
pub const STOP_TIMEOUT: Duration = Duration::from_secs(5);

/// How often `noos stop` checks whether the node has exited.
const STOP_POLL: Duration = Duration::from_millis(20);

/// The column `noos net` starts each row's values in: its longest label, `network`, and then two
/// spaces.
const NET_COLUMNS: usize = "network".len() + 2;

/// Private distributed harness for personal assistant agents.
//
// Only the `///` lines above are help text: clap prints every paragraph of them in `--help`, so
// notes for developers go in `//` comments like this one. `long_about` prints them in `--help`,
// and `about` is the package description, which `-h` prints.
//
// `bin_name` too, because clap otherwise names the program after the file it was run from,
// which on Windows is `noos.exe`: usage lines and errors read `noos` on every platform.
#[derive(Debug, Parser)]
#[command(name = "noos", bin_name = "noos", version, about, long_about)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Choose which members may run commands on this node.
    ///
    /// With no command, prints the members allowed to, one per line. No member may run commands
    /// on this node until it is added, and a member that leaves or is removed from the network is
    /// dropped.
    #[command(disable_help_subcommand = true)]
    AcceptRuns(AcceptRunsArgs),
    /// Join standard input and output to a member's exposed socket.
    ///
    /// Opens one connection to the socket, copies standard input to it and what it sends to
    /// standard output, and exits once the socket's side has closed. The member may be this
    /// node. Without a node ID, it goes to the node that exposes the name, which may be this
    /// node.
    ///
    /// For example, as SSH's proxy command, to log in to an sshd a member exposes as `ssh`:
    ///
    /// ssh -o ProxyCommand='noos connect ssh' me@any-host
    Connect(ConnectArgs),
    /// Serve the network's services on addresses of their own on this device
    ///
    /// With no command, prints off, or on, answering on the loopback address and port it
    /// answers DNS queries on, or not answering there, and, for each service in the network
    /// with a port, the address and port this device serves it on and whether it listens
    /// there. Each connection there goes to the node that exposes the service. It is off
    /// until turned on, and stays on or off across restarts.
    #[command(disable_help_subcommand = true)]
    Dns(DnsArgs),
    /// Offer a local socket to the members of this network.
    ///
    /// They reach it with `noos forward`. Exposing a name again replaces its path, and the
    /// names are kept across restarts. Exposing a name a member exposes takes it over from that
    /// member. Nothing is printed when it works.
    Expose(ExposeArgs),
    /// List the sockets this node offers.
    Exposed,
    /// Serve a member's exposed socket at a local path.
    ///
    /// Runs until Ctrl+C or SIGTERM, then removes the socket it made or stops listening. Each
    /// connection to it is joined to a new connection to the socket the member exposes. The
    /// member may be this node. Without a node ID, each connection goes to the node that exposes
    /// the name, which may be this node.
    Forward(ForwardArgs),
    /// Print a one-time code another node can use to join this node's network.
    ///
    /// The code is valid for 10 minutes and works once. Running `noos invite` again
    /// replaces it, and restarting the node invalidates it.
    Invite,
    /// Join another node's network using an invite from `noos invite`.
    ///
    /// A code works once and stops working after 10 minutes. Nothing is printed when the
    /// join succeeds: `noos net` shows what the node joined.
    Join(JoinArgs),
    /// Leave this node's network.
    ///
    /// A node is in at most one network, so this is what frees it to join another
    /// one. Nothing is printed when it works, even if no other member could be told:
    /// they learn it the next time they reach this node.
    Leave,
    /// Show or set this node's name.
    ///
    /// With no name, prints this node's name, or nothing when it has none. Until a name is set or
    /// cleared, a node's name comes from its hostname. Commands that take a node ID also take its
    /// name.
    // The usage line its usage errors print too, which clap otherwise gives with only the
    // arguments that were given.
    #[command(override_usage = "noos name [OPTIONS] [NAME]")]
    Name(NameArgs),
    /// Show this node's network and the members in it.
    // `noos net name`, and not `noos net help`: `noos net --help` is the help.
    #[command(disable_help_subcommand = true)]
    Net(NetArgs),
    /// Ping another node in the network and wait for its pong.
    ///
    /// Prints the node, the round trip, and whether the pong came direct or relayed.
    /// `post-quantum` at the end means the connection's keys were agreed with a post-quantum key
    /// exchange.
    Ping(PingArgs),
    /// Remove a member from this network.
    ///
    /// The member can never join this network again. Nothing is printed when it works: the
    /// other members learn of it from any member that knows of it.
    Remove(RemoveArgs),
    /// Show the hardware of every node in this network.
    ///
    /// Lists this node and every member, each with its system, CPU, memory, disks and GPUs.
    /// A member whose hardware this node hasn't received shows unknown. It never starts a
    /// node.
    Resources,
    /// Run a command on a member.
    ///
    /// Starts it there with exactly these arguments and no shell, as the user the member's node
    /// runs as, in that user's home directory. Its output, input and exit code are this
    /// command's. The member must allow this node first, with `noos accept-runs add`.
    ///
    /// With `--here`, it runs in a copy of the current folder instead, without the paths a
    /// `.noosignore` file in it matches, and what it changes there is changed here too before
    /// this command exits. A path that was changed here as well keeps this version, and the
    /// run's is written beside it, as `<PATH>.noos-<RUN_ID>`.
    ///
    /// Without a node ID, it runs on a node with room for what `--cpus`, `--memory` and
    /// `--gpu-memory` ask: this node, in the current folder, when it has room, and otherwise the
    /// member with the most free memory that has room and accepts it, as with `--here`. A size is
    /// a whole number and a unit, B, KiB, MiB, GiB or TiB, such as `16GiB`.
    // The usage line its usage errors print too, which clap otherwise gives without the options.
    #[command(override_usage = "noos run [OPTIONS] [NODE_ID] -- <COMMAND>...")]
    Run(RunArgs),
    /// List the services the network offers, and which nodes offer them.
    ///
    /// Prints each name exposed anywhere in the network, this node's included, with the IDs of
    /// the nodes that expose it. A member that can't be reached is listed with the names it last
    /// gave.
    Services,
    /// Start this node in the background.
    ///
    /// Nothing happens if it is already running. With `--foreground` it runs in this
    /// terminal instead, until Ctrl+C, SIGTERM, or `noos stop` stops it.
    Start(StartArgs),
    /// Show whether this node is running.
    ///
    /// Prints `running` or `not running` and exits 0 either way. It never starts a node, so
    /// a script can ask before it decides to.
    Status,
    /// Stop this node.
    ///
    /// Waits until the node has exited. Nothing happens if it is not running.
    Stop,
    /// Stop offering a socket.
    ///
    /// Connections already open through it stay open.
    Unexpose(UnexposeArgs),
}

#[derive(Debug, Clone, Args, PartialEq, Eq)]
pub struct ExposeArgs {
    /// Name to offer the socket under: lowercase letters, digits and -
    pub name: SocketName,
    // The help is an attribute rather than a doc comment, which rustdoc would read `<HOST>` in as
    // HTML.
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

/// What `noos expose` and `noos forward` take as `<PATH>`: a Unix socket's path, or a TCP address
/// written `tcp:<HOST>:<PORT>`.
///
/// Text starting with `tcp:` is a TCP address or nothing: one not of that form is refused, rather
/// than taken for a path.
pub fn parse_address(input: &str) -> Result<Address, String> {
    if input.starts_with("tcp:") {
        return input
            .parse()
            .map(Address::Tcp)
            .map_err(|err: NodeError| err.to_string());
    }
    Ok(Address::Unix(PathBuf::from(input)))
}

/// A usage error a handler found, rather than clap: printed as `noos: <message>`, like any other
/// failure, and exiting 2 rather than 1.
#[derive(Debug)]
pub struct UsageError(pub String);

impl std::fmt::Display for UsageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for UsageError {}

/// `message` as a [`UsageError`].
fn usage_error(message: &str) -> io::Error {
    io::Error::other(UsageError(message.to_owned()))
}

/// Whether `err` is a [`UsageError`], which exits 2.
pub fn is_usage_error(err: &io::Error) -> bool {
    err.get_ref()
        .is_some_and(|inner| inner.downcast_ref::<UsageError>().is_some())
}

/// What `noos run` exits with for a failure of its own, rather than of the command it ran, usage
/// errors included: a code a command rarely exits with, so the two are hard to mistake.
pub const RUN_FAILURE: u8 = 255;

/// The exit code of a command `noos run` ran, other than 0, which `noos run` exits with and
/// prints nothing about.
#[derive(Debug)]
pub struct CommandExit(pub i32);

impl std::fmt::Display for CommandExit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the command exited with {}", self.0)
    }
}

impl std::error::Error for CommandExit {}

/// A failure of `noos run` itself, printed as `noos: <message>` and exiting [`RUN_FAILURE`].
#[derive(Debug)]
pub struct RunFailure(pub String);

impl std::fmt::Display for RunFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for RunFailure {}

/// The exit code of the command `noos run` ran, when `err` carries one.
pub fn command_exit(err: &io::Error) -> Option<i32> {
    err.get_ref()
        .and_then(|inner| inner.downcast_ref::<CommandExit>())
        .map(|exit| exit.0)
}

/// Whether `err` is a [`RunFailure`], which exits [`RUN_FAILURE`].
pub fn is_run_failure(err: &io::Error) -> bool {
    err.get_ref()
        .is_some_and(|inner| inner.downcast_ref::<RunFailure>().is_some())
}

/// The exit code of a usage error clap found in `args`, the program's arguments with the program
/// first: [`RUN_FAILURE`] for `noos run`, and clap's own otherwise.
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

/// What `noos accept-runs` changes, if anything.
#[derive(Debug, Clone, Subcommand, PartialEq, Eq)]
pub enum AcceptRunsAction {
    /// Allow a member to run commands on this node
    Add(AcceptRunsNode),
    /// Stop allowing a member to run commands on this node
    Remove(AcceptRunsNode),
}

#[derive(Debug, Clone, Args, PartialEq, Eq)]
pub struct AcceptRunsNode {
    /// Full ID or name of the member, as `noos net` prints them
    #[arg(value_name = "NODE_ID")]
    pub node_id: NodeArg,
}

#[derive(Debug, Clone, Args, PartialEq, Eq)]
pub struct DnsArgs {
    #[command(subcommand)]
    pub action: Option<DnsAction>,
}

/// What `noos dns` changes, if anything.
#[derive(Debug, Clone, Subcommand, PartialEq, Eq)]
pub enum DnsAction {
    /// Serve each of the network's services on an address of its own on this device
    On,
    /// Stop serving the network's services on this device
    Off,
    /// Undo noos dns setup
    Remove(DnsRemoveArgs),
    /// Set up this device to reach the network's services by name
    Setup(DnsSetupArgs),
}

/// What `noos dns remove` does beyond undoing `noos dns setup`, hidden from its help: the machine
/// work itself runs as root, through `sudo`, as [`App::dns`] says.
#[derive(Debug, Clone, Args, PartialEq, Eq)]
pub struct DnsRemoveArgs {
    /// Do the machine work as root, which `noos dns remove` does through `sudo`.
    #[arg(long, hide = true)]
    pub apply: bool,
}

/// What `noos dns setup` does beyond setting the device up, hidden from its help: the machine work
/// itself runs as root, through `sudo`, as [`App::dns`] says.
///
/// `--apply` is the work `sudo` runs now, with the nameserver and port the lookups of `.noos`
/// names go to, `/etc/resolver/noos` on a Mac and the network link `noos-dns`'s DNS server on
/// Linux; `--boot` is the work the boot job runs at every boot: the launchd job
/// `com.github.redrossa.noos.loopback` on a Mac, the loopback addresses and the firewall rule for
/// their ports, and the systemd unit `noos-dns.service` on Linux, the firewall rule for the ports
/// and the link `noos-dns`.
#[derive(Debug, Clone, Args, PartialEq, Eq)]
pub struct DnsSetupArgs {
    /// Do the machine work as root, which `noos dns setup` does through `sudo`.
    #[arg(long, hide = true, conflicts_with = "boot")]
    pub apply: bool,
    /// Do the work the boot job runs at every boot: on a Mac, the launchd job's loopback
    /// addresses and the firewall rule for their ports; on Linux, the systemd unit's rule for
    /// the ports and the link `noos-dns`.
    #[arg(long, hide = true)]
    pub boot: bool,
    /// The nameserver the lookups of `.noos` names go to, with `--apply`: `/etc/resolver/noos`
    /// on a Mac and the network link `noos-dns`'s DNS server on Linux.
    #[arg(hide = true, value_name = "NAMESERVER")]
    pub nameserver: Option<String>,
    /// The port of those nameserver settings, with `--apply`.
    #[arg(hide = true, value_name = "PORT")]
    pub port: Option<u16>,
}

#[derive(Debug, Clone, Args, PartialEq, Eq)]
pub struct NameArgs {
    /// Name to give this node: 1 to 32 lowercase letters, digits and -
    // Taken as it is given, so that the handler, not clap, refuses a name that isn't valid, in the
    // words `noos name` uses for it.
    #[arg(value_name = "NAME", conflicts_with = "clear")]
    pub name: Option<String>,
    /// Remove this node's name
    #[arg(long)]
    pub clear: bool,
}

#[derive(Debug, Clone, Args, PartialEq, Eq)]
pub struct NetArgs {
    #[command(subcommand)]
    pub action: Option<NetAction>,
}

/// What `noos net` does other than show the network, if anything.
#[derive(Debug, Clone, Subcommand, PartialEq, Eq)]
pub enum NetAction {
    /// Show or set this network's name.
    ///
    /// With no name, prints this network's name, or nothing when it has none. Any member may set
    /// or clear it, and every member learns it.
    // The usage line its usage errors print too, which clap otherwise gives with only the
    // arguments that were given.
    #[command(override_usage = "noos net name [OPTIONS] [NAME]")]
    Name(NetNameArgs),
}

#[derive(Debug, Clone, Args, PartialEq, Eq)]
pub struct NetNameArgs {
    /// Name to give this network: 1 to 32 lowercase letters, digits and -
    // Taken as it is given, so that the handler, not clap, refuses a name that isn't valid, in the
    // words `noos net name` uses for it.
    #[arg(value_name = "NAME", conflicts_with = "clear")]
    pub name: Option<String>,
    /// Remove this network's name
    #[arg(long)]
    pub clear: bool,
}

#[derive(Debug, Clone, Args, PartialEq, Eq)]
pub struct RunArgs {
    /// Full ID or name of the member, as `noos net` prints them. Without it, noos chooses a node
    /// with room
    #[arg(value_name = "NODE_ID")]
    pub node_id: Option<NodeArg>,
    /// Run in a copy of the current folder, and bring its changes back
    #[arg(long, requires = "node_id", conflicts_with_all = ["cpus", "memory", "gpu_memory"])]
    pub here: bool,
    /// Free threads the command needs
    #[arg(long, value_name = "N", value_parser = placement::parse_cpus, conflicts_with = "node_id")]
    pub cpus: Option<u64>,
    /// Free memory the command needs
    #[arg(long, value_name = "SIZE", value_parser = placement::parse_size, conflicts_with = "node_id")]
    pub memory: Option<u64>,
    /// Free memory the command needs on one GPU
    #[arg(
        long,
        value_name = "SIZE",
        value_parser = placement::parse_size,
        conflicts_with = "node_id"
    )]
    pub gpu_memory: Option<u64>,
    /// The command to run there, and its arguments
    #[arg(
        value_name = "COMMAND",
        last = true,
        required = true,
        num_args = 1..,
        value_parser = clap::value_parser!(OsString)
    )]
    pub command: Vec<OsString>,
}

/// A node ID in full, as 64 lowercase hex characters, the way `noos net` prints it: not a prefix,
/// and not the other forms an ID can be written in.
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

/// A node as the commands that take a `<NODE_ID>` take it: its full ID, as 64 lowercase hex
/// characters the way `noos net` prints it, or its name, as `noos net` prints it too.
///
/// A name is at most 32 characters, so nothing is both. Anything that is neither is a usage error,
/// before anything reaches a node. Which node a name stands for is only known to a node, so the
/// command asks its node: see [`Client::names`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NodeArg {
    /// A node by its full ID.
    Id(NodeId),
    /// A node by its name.
    Name(NodeName),
}

impl FromStr for NodeArg {
    type Err = String;

    /// 64 lowercase hex characters are a node ID, read as [`parse_full_node_id`] reads one, and
    /// anything else is a name, as [`NodeName`] reads one.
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
    /// As it was given: the full ID, or the name.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NodeArg::Id(id) => write!(f, "{id}"),
            NodeArg::Name(name) => write!(f, "{name}"),
        }
    }
}

/// What `noos ping` and `noos remove` read a `<NODE_ID>` as: a [`NodeArg`], plus any ID
/// [`NodeId`] itself reads, the way those two commands read an ID before nodes had names: the
/// full ID and the base32 form iroh accepts. A name is at most 32 characters and no ID is
/// shorter than 52, so nothing is read as both.
fn parse_node_id_or_name(input: &str) -> Result<NodeArg, String> {
    match NodeArg::from_str(input) {
        Ok(node) => Ok(node),
        Err(err) => input.parse::<NodeId>().map(NodeArg::Id).map_err(|_| err),
    }
}

#[derive(Debug, Clone, Args, PartialEq, Eq)]
pub struct UnexposeArgs {
    /// Name of the socket to stop offering
    pub name: SocketName,
}

/// What `noos forward` serves: a node's full ID or name, as `noos net` prints them, then `:`, then
/// a name that node exposes; or the name alone, for any node that exposes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForwardTarget {
    /// The node, or `None` for any node that exposes the name.
    pub node: Option<NodeArg>,
    pub name: SocketName,
}

impl FromStr for ForwardTarget {
    type Err = String;

    /// The node as [`NodeArg`] reads it: its ID in full, as 64 lowercase hex characters the way
    /// `noos net` prints it, or its name. Text with no `:` is a socket's name alone, since a name
    /// never has one.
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
    /// Invite code printed by `noos invite` on the inviting node
    pub invite: Invite,
}

#[derive(Debug, Clone, Args, PartialEq, Eq)]
pub struct PingArgs {
    /// Full ID or name of the node to ping, as `noos net` prints them
    #[arg(value_name = "NODE_ID", value_parser = parse_node_id_or_name)]
    pub node_id: NodeArg,
}

#[derive(Debug, Clone, Args, PartialEq, Eq)]
pub struct RemoveArgs {
    /// Full ID or name of the member to remove, as `noos net` prints them
    #[arg(value_name = "NODE_ID", value_parser = parse_node_id_or_name)]
    pub node_id: NodeArg,
}

#[derive(Debug, Clone, Args, PartialEq, Eq)]
pub struct StartArgs {
    /// Run the node in this terminal instead of the background
    #[arg(long)]
    pub foreground: bool,
    /// Only for the node `noos start` starts in the background: with `--foreground`, run the
    /// node in a new session of its own on Linux and macOS, out of reach of the signals sent to
    /// the session `noos start` ran in. Hidden, because it is how noos starts itself.
    #[arg(long, hide = true, requires = "foreground")]
    pub detach: bool,
}

/// Behavior behind each command. [`App`] is the real implementation.
///
/// `out` is stdout: what a command prints that the user is meant to read or copy.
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

/// Sends a parsed command to its handler.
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

/// The real command handlers.
///
/// The node API in `noos-node` is async, so `App` owns one small single-threaded
/// runtime and runs each call on it. [`Handler`] stays synchronous, which is what lets
/// the dispatch tests drive a fake handler with no runtime and no node at all.
#[derive(Debug)]
pub struct App {
    runtime: Runtime,
}

impl App {
    /// Build the runtime every node-touching command runs on.
    ///
    /// One thread is enough: each command waits on one node, and the runtime keeps
    /// polling that node's tasks while it waits.
    pub fn new() -> Self {
        Self {
            runtime: Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("start a tokio runtime"),
        }
    }

    /// The node this command talks to, from `NOOS_HOME`, `NOOS_NETWORK` and `NOOS_9P_ADDRESS`.
    ///
    /// A value none of them takes fails every command here, before it starts a node.
    fn config() -> io::Result<Config> {
        Config::from_env().map_err(node_error)
    }

    /// Make sure a local node is running, starting one in the background if not.
    ///
    /// Silently: a command that had to start its node says nothing about it. Returns the
    /// [`Config`] that node runs under, which is what the command then talks to.
    fn ensure_node(&mut self) -> io::Result<Config> {
        let config = Self::config()?;

        if !self.node_answers(&config) {
            self.start_daemon(&config)?;
        }

        Ok(config)
    }

    /// Whether a node answers on this config's socket right now.
    fn node_answers(&mut self, config: &Config) -> bool {
        self.runtime.block_on(Client::connect(config)).is_ok()
    }

    /// Start `noos start --foreground` in the background and wait until its socket answers.
    ///
    /// The child gets no terminal and, on Linux and macOS, a session of its own, which it starts
    /// itself because of `--detach`, so it survives this command: Ctrl+C in the shell that ran
    /// the command, or the terminal closing, must not reach the node. A terminal that closes
    /// sends SIGHUP and SIGTERM to every process of its session, as a herdr pane does, so a
    /// process group of its own is not enough. On Windows that is no console at all: a console
    /// is a window there, and Ctrl+C and closing it reach every process attached to it.
    fn start_daemon(&mut self, config: &Config) -> io::Result<()> {
        // The directory has to exist before its log can be opened, and this is the
        // same call the daemon itself makes, with the same mode.
        config.create_data_dir().map_err(node_error)?;

        // A node started from an elevated shell would be elevated too: it runs as the user
        // instead, as `dns_setup_windows` says.
        #[cfg(windows)]
        if dns_setup_windows::elevated() {
            return self.start_daemon_as_user(config);
        }

        self.spawn_daemon(config, None)
    }

    /// The work of [`App::start_daemon`] once the node is to be started here: start `noos start
    /// --foreground` and wait until it answers. With `env`, the node has that environment and no
    /// other, as `noos --start-as-user` gives it.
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
            // No terminal to keep it tied to: its output goes to the log that a failed
            // start points at.
            .stdin(Stdio::null())
            .stdout(Stdio::from(log.try_clone()?))
            .stderr(Stdio::from(log))
            // The same data directory, so it is the node this command wanted.
            .env(ENV_HOME, &config.data_dir);
        // The same network mode, so it reaches other nodes the way this command does. A given
        // environment has this command's already.
        if env.is_none()
            && let Ok(value) = std::env::var(ENV_NETWORK)
        {
            command.env(ENV_NETWORK, value);
        }
        // `--detach` makes the child start a session of its own, and with it a process group
        // of its own, before the node starts. It has to be the child's own call: std can't
        // start a session for it, and a process that already leads its process group, as
        // `process_group(0)` would make it, can't start a session.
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
                // Not going to answer. Our child is stopped rather than left running,
                // and its own output is where the reason is.
                let _ = child.kill();
                let _ = child.wait();
                return Err(node_error(NodeError::DaemonFailedToStart { log: log_path }));
            }

            // Our child is gone, but another command may have started the node we are
            // waiting for and won the data directory, so keep asking until the deadline
            // instead of calling this a failure.
            std::thread::sleep(START_POLL);
        }
    }

    /// [`App::start_daemon`] from an elevated shell: `noos --start-as-user` run as this user,
    /// through `runas`, with this command's environment and data directory, as
    /// `dns_setup_windows` says. It waits until the node answers, as `start_daemon` does.
    #[cfg(windows)]
    fn start_daemon_as_user(&mut self, config: &Config) -> io::Result<()> {
        let started = dns_setup_windows::start_as_user(
            &std::env::current_exe()?,
            &config.data_dir,
            &environment_for(config),
            None,
        )?;

        let deadline = Instant::now() + START_AS_USER_TIMEOUT;
        while !self.node_answers(config) {
            if Instant::now() >= deadline {
                drop(started);
                return Err(node_error(NodeError::DaemonFailedToStart {
                    log: config.log_path(),
                }));
            }
            std::thread::sleep(START_POLL);
        }
        Ok(())
    }

    /// `noos --start-as-user <FILE>`: read the environment in `FILE`, delete it, and start the
    /// node in the background with that environment, as `noos start` does, unless one is running.
    /// It is what `runas` runs for a command run from an elevated shell, as this user, so the node
    /// it starts runs as the user: see `dns_setup_windows`. It is no command of the CLI's:
    /// [`start_as_user_file`] finds it before clap parses anything.
    ///
    /// With `foreground`, the pipe of a `noos start --foreground` run from an elevated shell, it
    /// starts `noos --foreground-for <PIPE>` instead, with that environment, and doesn't wait:
    /// that node is the foreground command's, which waits for it. See
    /// [`App::run_in_foreground_as_user`].
    #[cfg(windows)]
    pub fn start_as_user(
        &mut self,
        file: &std::path::Path,
        foreground: Option<&std::path::Path>,
    ) -> io::Result<()> {
        let env = dns_setup_windows::read_environment(file)?;
        if let Some(pipe) = foreground {
            let mut command = ProcessCommand::new(std::env::current_exe()?);
            command
                .env_clear()
                .envs(env.iter().map(|(key, value)| (key, value)))
                .arg("--foreground-for")
                .arg(pipe)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            spawn_detached(&mut command)?;
            return Ok(());
        }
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

/// The forms of `noos` that only noos runs, on Windows, to run the node as the user from an
/// elevated shell: `noos --start-as-user <FILE> [<PIPE>]` ([`App::start_as_user`]) and `noos
/// --foreground-for <PIPE>` ([`App::foreground_for`]). When `args` are one of them, this runs it
/// and returns what the process exits with; otherwise `None`, and they are the CLI's. The CLI
/// never shows them.
#[cfg(windows)]
pub fn run_internal(args: &[std::ffi::OsString]) -> Option<u8> {
    let started = match args {
        [_, flag, file] if flag == "--start-as-user" => {
            App::new().start_as_user(std::path::Path::new(file), None)
        }
        [_, flag, file, pipe] if flag == "--start-as-user" => {
            App::new().start_as_user(std::path::Path::new(file), Some(std::path::Path::new(pipe)))
        }
        [_, flag, pipe] if flag == "--foreground-for" => {
            return Some(App::new().foreground_for(std::path::Path::new(pipe)));
        }
        _ => return None,
    };
    Some(match started {
        Ok(()) => 0,
        Err(err) => {
            eprintln!("noos: {err}");
            1
        }
    })
}

/// This command's environment, for a node started as the user from an elevated shell, with
/// `config`'s data directory: what [`App::start_daemon`] gives the node it starts itself.
#[cfg(windows)]
fn environment_for(config: &Config) -> Vec<(std::ffi::OsString, std::ffi::OsString)> {
    let mut vars: Vec<(std::ffi::OsString, std::ffi::OsString)> = std::env::vars_os()
        .filter(|(key, _)| !key.to_string_lossy().eq_ignore_ascii_case(ENV_HOME))
        .collect();
    vars.push((ENV_HOME.into(), config.data_dir.clone().into()));
    vars
}

/// What the command in the foreground asks of a node it runs as the user, through their pipe,
/// one byte each: a console event its console had, which the node stops for as if it were its
/// own. The pipe ending is the command ending, as if killed with the node in it: the node ends at
/// once, as it would have.
#[cfg(windows)]
async fn foreground_event(
    reader: &mut tokio::io::ReadHalf<tokio::net::windows::named_pipe::NamedPipeClient>,
) -> StopReason {
    use tokio::io::AsyncReadExt;

    let mut byte = [0u8; 1];
    loop {
        match reader.read(&mut byte).await {
            Ok(1) => match byte[0] {
                FOREGROUND_CTRL_C => return StopReason::CtrlC,
                FOREGROUND_CTRL_BREAK => return StopReason::CtrlBreak,
                FOREGROUND_CONSOLE_CLOSING => return StopReason::ConsoleClosing,
                _ => continue,
            },
            _ => std::process::exit(1),
        }
    }
}

/// The bytes of [`foreground_event`].
#[cfg(windows)]
const FOREGROUND_CTRL_C: u8 = b'c';
#[cfg(windows)]
const FOREGROUND_CTRL_BREAK: u8 = b'b';
#[cfg(windows)]
const FOREGROUND_CONSOLE_CLOSING: u8 = b'x';

impl Default for App {
    fn default() -> Self {
        Self::new()
    }
}

impl App {
    /// Run this node until a signal or a shutdown request stops it.
    ///
    /// With `detach`, it first starts a session of its own, as the node `noos start` starts in
    /// the background does, so signals sent to the session it was started in don't reach it.
    ///
    /// Its log, `node.log` in the data folder, says when it started and why it stopped: see
    /// [`node_log`]. A start that fails writes neither line, and a node killed with no chance
    /// to shut down leaves its `started` line alone.
    #[cfg(unix)]
    fn run_in_foreground(&mut self, detach: bool) -> io::Result<()> {
        if detach {
            rustix::process::setsid()?;
        }
        let config = Self::config()?;

        self.runtime.block_on(async move {
            // The started line is written once the node has started, before it answers anyone,
            // so it is there by the time `noos start` returns. A failed start writes none.
            let node = Node::spawn_then(config.clone(), || node_log::append_started(&config))
                .await
                .map_err(node_error)?;

            let mut sigterm = catch_signal(SignalKind::terminate())?;
            // SIGHUP is caught and then dropped, so closing the terminal that
            // auto-started this node does not kill it.
            let _sighup = catch_signal(SignalKind::hangup())?;

            let reason = tokio::select! {
                _ = node.shutdown_requested() => StopReason::NoosStop,
                _ = tokio::signal::ctrl_c() => StopReason::CtrlC,
                _ = sigterm.recv() => StopReason::Sigterm,
            };

            // The stopped line comes once the node has shut down, before it lets go of its data
            // folder, so it is there by the time `noos stop` returns and before the next node's
            // started line.
            node.shutdown_then(|| node_log::append_stopped(&config, reason))
                .await
                .map_err(node_error)
        })
    }

    /// Run this node until Ctrl+C, Ctrl+Break, its console closing, or a shutdown request
    /// stops it.
    ///
    /// Windows has no SIGTERM: what a console sends is a console event, and these are the
    /// ones a person makes. A console that closes ends its processes a few seconds after it
    /// says so, which is time to shut down rather than be cut off.
    ///
    /// `detach` changes nothing here: a node in the background already has no console.
    ///
    /// Its log, `node.log` in the data folder, says when it started and why it stopped: see
    /// [`node_log`]. A start that fails writes neither line, and a node killed with no chance
    /// to shut down leaves its `started` line alone.
    ///
    /// From an elevated shell, the node runs as the user instead, in a process of its own, and
    /// this command stays in the foreground for it: see [`App::run_in_foreground_as_user`].
    #[cfg(windows)]
    fn run_in_foreground(&mut self, _detach: bool) -> io::Result<()> {
        let config = Self::config()?;
        if dns_setup_windows::elevated() {
            return self.run_in_foreground_as_user(&config);
        }
        self.serve_in_foreground(config, None)
    }

    /// The work of [`App::run_in_foreground`]: run the node here, with `config`, until a console
    /// event, a shutdown request, or, with `control`, what the command in the foreground asks
    /// through it ([`foreground_event`]) stops it.
    #[cfg(windows)]
    fn serve_in_foreground(
        &mut self,
        config: Config,
        control: Option<tokio::io::ReadHalf<tokio::net::windows::named_pipe::NamedPipeClient>>,
    ) -> io::Result<()> {
        use tokio::signal::windows::{ctrl_break, ctrl_c, ctrl_close};

        self.runtime.block_on(async move {
            // The started line is written once the node has started, before it answers anyone,
            // so it is there by the time `noos start` returns. A failed start writes none.
            let node = Node::spawn_then(config.clone(), || node_log::append_started(&config))
                .await
                .map_err(node_error)?;

            honour_ctrl_c();
            // Listened for at once, rather than when the node first waits for them. A node with
            // no console, which is every node started in the background, gets none of them, so
            // one that cannot be listened for is one that never comes.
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

            let control = async move {
                match control {
                    Some(mut reader) => foreground_event(&mut reader).await,
                    None => std::future::pending().await,
                }
            };

            let reason = tokio::select! {
                _ = node.shutdown_requested() => StopReason::NoosStop,
                _ = ctrl_c => StopReason::CtrlC,
                _ = ctrl_break => StopReason::CtrlBreak,
                _ = ctrl_close => StopReason::ConsoleClosing,
                reason = control => reason,
            };

            // The stopped line comes once the node has shut down, before it lets go of its data
            // folder, so it is there by the time `noos stop` returns and before the next node's
            // started line.
            node.shutdown_then(|| node_log::append_stopped(&config, reason))
                .await
                .map_err(node_error)
        })
    }

    /// [`App::run_in_foreground`] from an elevated shell: the node runs as the user, in a process
    /// of its own, and this command stays in the foreground for it, as if it were the node.
    ///
    /// `runas` runs `noos --start-as-user <FILE> <PIPE>` as the user, which starts `noos
    /// --foreground-for <PIPE>`, the node, with this command's environment and no console. The
    /// pipe is this command's, open to this user only, and joins the two: the console events this
    /// command gets go to the node ([`foreground_event`]), which stops for them as for its own and
    /// logs them so; and the node says how it ended, `ok` or `err <message>`, which this command
    /// then ends with, as the node would have. A node that ends saying nothing, killed, ends this
    /// command with exit code 1 and nothing said; and this command ending ends the node.
    #[cfg(windows)]
    fn run_in_foreground_as_user(&mut self, config: &Config) -> io::Result<()> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::signal::windows::{ctrl_break, ctrl_c, ctrl_close};

        config.create_data_dir().map_err(node_error)?;
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| since.as_nanos());
        let pipe = PathBuf::from(format!(
            r"\\.\pipe\noos-foreground-{}-{nanos}",
            std::process::id()
        ));
        let exe = std::env::current_exe()?;
        let vars = environment_for(config);
        let failed = || {
            node_error(NodeError::DaemonFailedToStart {
                log: config.log_path(),
            })
        };

        let answer = self.runtime.block_on(async {
            let server = noos_sys::windows::Private::object()?.pipe_instance(&pipe, true)?;
            let started =
                dns_setup_windows::start_as_user(&exe, &config.data_dir, &vars, Some(&pipe))?;
            match tokio::time::timeout(START_AS_USER_TIMEOUT, server.connect()).await {
                Ok(Ok(())) => {}
                _ => return Err(failed()),
            }
            drop(started);

            honour_ctrl_c();
            let (mut ctrl_c, mut ctrl_break, mut ctrl_close) =
                (ctrl_c().ok(), ctrl_break().ok(), ctrl_close().ok());
            let (mut reader, mut writer) = tokio::io::split(server);
            let mut answer = Vec::new();
            let read = reader.read_to_end(&mut answer);
            tokio::pin!(read);
            loop {
                let event = tokio::select! {
                    _ = &mut read => break,
                    Some(()) = async {
                        match ctrl_c.as_mut() {
                            Some(events) => events.recv().await,
                            None => std::future::pending().await,
                        }
                    } => FOREGROUND_CTRL_C,
                    Some(()) = async {
                        match ctrl_break.as_mut() {
                            Some(events) => events.recv().await,
                            None => std::future::pending().await,
                        }
                    } => FOREGROUND_CTRL_BREAK,
                    Some(()) = async {
                        match ctrl_close.as_mut() {
                            Some(events) => events.recv().await,
                            None => std::future::pending().await,
                        }
                    } => FOREGROUND_CONSOLE_CLOSING,
                };
                // A node that can't be told has ended, which the read finds.
                let _ = writer.write_all(&[event]).await;
                let _ = writer.flush().await;
            }
            Ok(answer)
        })?;

        let answer = String::from_utf8_lossy(&answer);
        let answer = answer.strip_suffix('\n').unwrap_or(&answer);
        match answer.strip_prefix("err ") {
            _ if answer == "ok" => Ok(()),
            Some(message) => Err(io::Error::other(message.to_owned())),
            None => std::process::exit(1),
        }
    }

    /// `noos --foreground-for <PIPE>`: run the node in the foreground for the elevated `noos start
    /// --foreground` that serves `pipe`, as the user, and tell it how the node ended: see
    /// [`App::run_in_foreground_as_user`]. Returns the exit code. A pipe that isn't this user's
    /// is no command's of this user, and this ends at once.
    #[cfg(windows)]
    pub fn foreground_for(&mut self, pipe: &std::path::Path) -> u8 {
        use tokio::io::AsyncWriteExt;

        let connected = self.runtime.block_on(async {
            let client = tokio::net::windows::named_pipe::ClientOptions::new().open(pipe)?;
            if !noos_sys::windows::owned_by_this_user(&client)? {
                return Err(io::Error::other("the pipe isn't this user's"));
            }
            Ok::<_, io::Error>(client)
        });
        let Ok(client) = connected else {
            return 1;
        };
        let (reader, mut writer) = tokio::io::split(client);

        let result =
            Self::config().and_then(|config| self.serve_in_foreground(config, Some(reader)));

        let answer = match &result {
            Ok(()) => "ok\n".to_owned(),
            Err(err) => format!("err {err}\n"),
        };
        let _ = self.runtime.block_on(async {
            writer.write_all(answer.as_bytes()).await?;
            writer.flush().await
        });
        u8::from(result.is_err())
    }
}

impl App {
    /// Stop the node `config` names and wait up to `limit` for it to exit.
    ///
    /// A node is asked with the same `Shutdown` request every build has sent, so this also
    /// stops a node an older `noos` started. The node answers before it stops, so the answer
    /// is not the end: this waits for the two things the next node needs, the socket file gone
    /// and the data directory's lock let go. A node still there after `limit` is an error,
    /// `the node did not stop`.
    ///
    /// With no node answering there is nothing to ask, and nothing to wait for unless a node
    /// still holds the lock: one that another `noos stop` is already stopping, say.
    ///
    /// `noos stop` waits [`STOP_TIMEOUT`]; the limit is a parameter so that the wait can be
    /// tested without sitting through it.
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
            // A socket file left behind by a node that was killed is no node: only one this
            // command asked to stop has a socket to remove on its way out. A Windows node has a
            // pipe rather than a file, which it closes before it lets go of the lock.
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
    /// The node `node` stands for, asked of the node in `config`: the ID itself, or the one node in
    /// that node's network, itself included, whose name it is, from [`Client::names`].
    ///
    /// A name more than one node has fails with `'<NAME>' names more than one node: <NODE_ID>,
    /// <NODE_ID>`, the IDs in order, which exits 1, `noos run` included. A name no node has fails
    /// with `unknown(name, in_network)`, which says what the well-formed node ID this node doesn't
    /// know would say there: each command names its own failure's words.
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
    /// `noos forward`: serve the socket `args` names at its path, or listen on its TCP address,
    /// until Ctrl+C or SIGTERM.
    ///
    /// It fails before it creates anything, in this order: something is at the path, or it can't
    /// listen on the TCP address; this node is in no network; the node named isn't a member. The
    /// last two are only about another node: a node forwards its own sockets whether or not it is
    /// in a network, and a name with no node ID is looked up as each connection arrives, so neither
    /// is checked for it (see `join_any`). A TCP address is listened on first, since that is the
    /// only way to find out it can be, and let go again when a later check fails.
    ///
    /// Each connection to it then gets a connection of its own to this node, which joins it to the
    /// socket (see [`noos_node::Client::forward`]). One that can't be joined is closed without any
    /// bytes, and its reason is printed on stderr, and the rest carry on. A node that stops closes
    /// the connections through it, and those made while none runs are refused the same way, `the
    /// node is not running`, until one runs again: `noos forward` doesn't start it again itself.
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
            // A name alone is looked up as each connection arrives, so there is nothing to check.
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

            // Caught before the socket exists, so a signal sent as soon as it appears is a stop
            // like any other, rather than the end of a process that leaves its socket behind.
            let signals = Signals::catch()?;

            let listener = match (tcp, path) {
                (Some(listeners), _) => LocalListener::Tcp(listeners),
                #[cfg(unix)]
                (None, Some(path)) => LocalListener::Unix(PrivateListener::bind(&path)?),
                // Windows has no Unix sockets, and `forward` refuses a path there.
                _ => return Err(no_unix_sockets()),
            };
            // Removed, or let go, however serving ends.
            let served = serve_connections(&listener, signals, &config, node, &name).await;
            listener.close();

            served
        })
    }
}

impl App {
    /// `noos run`: run `command` on the first of `nodes`, members, that takes it, through the node
    /// in `config`, and return its exit code. A member that can't be reached or doesn't accept the
    /// run is passed over while there is another to try; the last one's failure is the error.
    ///
    /// What the command writes to stdout and stderr is written to this command's as it arrives, and
    /// what this command reads from stdin is sent to the command's, until stdin ends, which ends
    /// the command's. On Ctrl+C or SIGTERM, or on Windows Ctrl+C, Ctrl+Break or its console
    /// closing, this command hangs up on its node, which stops the command on the member, and
    /// returns 130 for Ctrl+C or Ctrl+Break and 143 for the others.
    ///
    /// With `here` it runs in a copy of the current folder, and its changes are brought back
    /// before this returns: a path changed here too keeps the version here, and the run's version
    /// is written beside it, with a line on stderr for each. Ctrl+C and SIGTERM stop the command
    /// and still bring its changes back.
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
        let folder = match here {
            true => Some(std::env::current_dir().map_err(|_| {
                io::Error::other(RunFailure("could not copy the current folder".to_owned()))
            })?),
            false => None,
        };
        let lost = match folder {
            Some(_) => "the command was stopped and its changes were not brought back",
            None => "the command was stopped",
        };

        self.runtime.block_on(async {
            let mut signals = Signals::catch()?;

            // Each node in turn, passing over one that can't be reached or doesn't accept the run
            // while there is another to try.
            let mut started = None;
            for (at, node) in nodes.iter().copied().enumerate() {
                let client = Client::connect(config).await.map_err(node_error)?;
                let command = command.clone();
                let starting = async {
                    match &folder {
                        Some(folder) => client.run_here(node, command, folder).await,
                        None => client.run(node, command).await,
                    }
                };
                let tried = tokio::select! {
                    tried = starting => tried,
                    code = signals.recv() => return Ok(code),
                };
                match tried {
                    Ok(halves) => {
                        started = Some((node, halves));
                        break;
                    }
                    Err(err) if placement::tries_next(&err) && at + 1 < nodes.len() => continue,
                    Err(err) => return Err(run_error(err, node, &program)),
                }
            }
            let Some((node, (mut input, mut output))) = started else {
                return Err(io::Error::other(RunFailure(NO_ROOM.to_owned())));
            };
            let stopper = input.stopper();

            // Read in a task of their own, since a read that is cut short loses what it had read.
            let (events_sent, mut events) = tokio::sync::mpsc::channel(16);
            let reading = tokio::spawn(async move {
                loop {
                    let event = output.next().await;
                    let last = !matches!(
                        event,
                        Ok(RunEvent::Stdout(_) | RunEvent::Stderr(_) | RunEvent::Kept { .. })
                    );
                    if events_sent.send(event).await.is_err() || last {
                        return;
                    }
                }
            });
            // Sent from a task of its own too: a command that doesn't read its stdin makes sending
            // wait, and the signals and the command's output mustn't.
            let feeding = tokio::spawn(async move {
                let mut stdin = read_stdin();
                while let Some(bytes) = stdin.recv().await {
                    if input.stdin(&bytes).await.is_err() {
                        return;
                    }
                }
                let _ = input.end_stdin().await;
                // Kept until the run is over: both halves gone is a run stopped.
                std::future::pending::<()>().await;
            });
            // However this ends, the halves go with their tasks, which hangs up on the node.
            let _stop = AbortOnDrop([reading, feeding]);

            // The exit code of a signal that stopped a run in a copy, which brings its changes
            // back before it exits with it.
            let mut stopped = None;
            loop {
                tokio::select! {
                    // Once a run in a copy is stopped, what is left is bringing its changes back.
                    code = signals.recv(), if stopped.is_none() => {
                        if folder.is_none() {
                            return Ok(code);
                        }
                        stopped = Some(code);
                        if stopper.stop().await.is_err() {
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
                        Some(Ok(RunEvent::Lost)) | Some(Err(_)) | None => {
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

impl App {
    /// `noos run` without a node ID: run `args`' command on the first node [`placement::places`]
    /// gives for its requirements, and return its exit code.
    ///
    /// This node runs it itself, in the current folder, as a child of this command with its
    /// environment, stdin, stdout and stderr, and records nothing in `runs.log`, which is for runs
    /// members ask for. A member runs it as `noos run <NODE_ID> --here` would, and the next one is
    /// tried when it can't be reached or doesn't accept it. With no node to try, it fails with
    /// [`NO_ROOM`].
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

    /// Run `command` on this node, `this_node`, in the current folder, and return its exit code:
    /// 128 + `N` for a command ended by signal `N`. On Ctrl+C or SIGTERM, or on Windows Ctrl+C,
    /// Ctrl+Break or its console closing, it kills the command, and returns 130 or 143 as for a
    /// member's.
    fn run_on_this_node(&mut self, this_node: NodeId, command: &[OsString]) -> io::Result<i32> {
        let program = command[0].to_string_lossy().into_owned();

        self.runtime.block_on(async {
            let mut signals = Signals::catch()?;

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

/// What `noos run` says when no node has room for its command.
const NO_ROOM: &str = "no node has room for this command";

/// What a command that exited with `status` makes `noos run` exit with: its exit code, or 128 +
/// `N` for a command ended by signal `N`.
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

/// Tasks stopped when this is dropped.
struct AbortOnDrop<const N: usize>([tokio::task::JoinHandle<()>; N]);

impl<const N: usize> Drop for AbortOnDrop<N> {
    fn drop(&mut self) {
        for task in &self.0 {
            task.abort();
        }
    }
}

/// The bytes of a command's argument as the member gets them: exactly as given on Unix, and as
/// UTF-8 on Windows.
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

/// This process's stdin, read on a thread of its own as it arrives, ending with its end.
///
/// A thread rather than a task of the runtime, because a read of a terminal can't be cut short,
/// and the runtime would wait for it to finish before this command could exit.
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
    /// Print the members allowed to run commands on this node, one per line, ordered as their IDs
    /// are written; or allow one, or stop allowing one, and print nothing. This starts a node when
    /// none is running, like `noos invite`.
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

    /// Join this command's standard input and output, `out`, to one connection to the socket
    /// `args` names, and return once the socket's side has closed and everything it sent has been
    /// written to `out`.
    ///
    /// It must start this node when none is running, like `noos forward`, and choose the socket as
    /// `noos forward` chooses it for one connection: the given node's, which may be this node; or
    /// with no node ID, the node's that exposes the name, or with several, as only members on
    /// noos 0.1.37 or earlier leave them, each in turn until one accepts the connection. Every
    /// byte read from standard input is written to the socket, and every byte the socket sends to
    /// `out`, unchanged and in order, as raw bytes on every platform. When standard input ends, it
    /// stops writing to the socket, so the socket's side reads its end, and keeps copying what the
    /// socket sends until that side closes. When the socket's side closes first, it returns once
    /// what it sent is written, without waiting for standard input to end.
    ///
    /// That end of standard input has to travel the whole way to the socket while the other
    /// direction keeps going, which `noos forward`'s path doesn't do today: `noos_node`'s `carry`
    /// and [`noos_node::join_streams`] close both directions once either one ends, and a Windows
    /// node's local connection is a named pipe, which can't be closed one way only.
    ///
    /// A connection it can't open fails, with nothing written to `out`, with `noos forward`'s
    /// error for the same case: with a node ID, `forward_error`'s, and the network checks
    /// `serve_forward` makes for another node, `this node is not in a network` and `<NODE_ID> is
    /// not a member of this network`; with a name alone, `no node serves <NAME>`.
    fn connect(&mut self, args: &ConnectArgs, out: &mut dyn Write) -> io::Result<()> {
        let config = self.ensure_node()?;
        let target = args.target.clone();
        // A node's name stands for its ID, resolved as `noos forward` resolves it.
        let chosen = match &target.node {
            Some(node) => Some(self.resolve_node(&config, node, |name, in_network| {
                not_a_member_error(name, in_network)
            })?),
            None => None,
        };

        self.runtime.block_on(async {
            let nodes = connect_targets(&config, chosen, &target.name).await?;

            // Each node in turn, passing over one that can't be reached or doesn't accept the
            // connection while there is another to try, as `noos forward` does; with a node
            // ID there is one node to try, and its failure is the error.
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
                    Err(_err) if chosen.is_none() && at + 1 < nodes.len() => continue,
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

            // This command's standard input goes to the socket as it arrives, and its end
            // ends the socket's reading of it, while what the socket sends is written to
            // `out` below, until the socket's side closes.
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
            // However this ends, the standard input is no longer sent anywhere.
            feeding.abort();

            result
        })
    }

    /// `noos dns`: with no action, print `off`, or `on, answering on <ADDRESS>:<PORT>` — or `on,
    /// not answering on <ADDRESS>:<PORT>` while the node can't listen there — and then one line
    /// for each name `noos services` lists with a port, in its order: the name, padded with spaces
    /// to the longest name's length plus two, then `<ADDRESS>:<PORT>`, padded to the longest of
    /// those plus two, then `listening` or `not listening` (see [`Client::dns`]). With `on` or
    /// `off`, turn it on or off and print nothing (see [`Client::set_dns`]). All three start a
    /// node when none is running, like `noos services`.
    ///
    /// With `setup`, on macOS and Linux: first ask for administrator rights by running `sudo`,
    /// found on `PATH`, with the terminal, so it prompts as it does, saying nothing of what it
    /// says on stderr; then send every lookup of a name ending in `.noos` to the address and
    /// port `noos dns` shows the node answering on, and make a connection to any TCP port on a
    /// name's address reach the node, which serves it as a connection to the port of the name
    /// with that address, the lookups going to the numeric address the node answers on. What is
    /// set up is kept by the system, not by the node: on a Mac, the addresses on `lo0` and the
    /// rule for the ports are set up at every boot by the launchd job
    /// `com.github.redrossa.noos.loopback`; on Linux, the rule for the ports is set up at every
    /// boot by the systemd unit `noos-dns.service`, enabled. Firewall rules and settings already
    /// on the device stay as they were. Then start the node when none is running, turn DNS on,
    /// and print nothing. A step of the machine work that fails is the error, with what it left
    /// and what to run. Run again, it succeeds and points lookups at the address the node
    /// answers on now, even while it can't answer there (`on, not answering`), as `noos dns on`
    /// succeeds then. A refused `sudo`, one that exits non-zero or is killed, fails with `noos
    /// dns setup needs administrator rights`, changing nothing. On Linux, before all of it, the
    /// system is checked: systemd-resolved running and `nft` installed, systemd-resolved first,
    /// failing with `noos dns setup needs <what's missing>` before anything else.
    ///
    /// With `remove`, on macOS and Linux: ask for administrator rights the same way, undo
    /// everything `setup` did, turn DNS off, and print nothing. On a device that isn't set up, it
    /// does nothing at all and succeeds, asking for no rights and starting no node. A refused
    /// `sudo` fails with `noos dns remove needs administrator rights`, changing nothing.
    ///
    /// On Windows, both need an elevated shell, and fail with `noos dns <setup|remove> needs
    /// administrator rights` before anything else without one. `setup` then fails with `Windows
    /// sends lookups only to port 53; unset NOOS_DNS_ADDRESS or give it port 53`, changing
    /// nothing, when the node answers on another port; otherwise it adds an NRPT rule sending
    /// every lookup of a name ending in `.noos` to the node's address, which Windows keeps, starts
    /// the node when none is running, turns DNS on, and prints nothing. `remove` takes the rule
    /// away and turns DNS off, and on a device that isn't set up does nothing at all. A node
    /// either starts runs as the user, not as an administrator. See `dns_setup_windows`.
    fn dns(&mut self, args: &DnsArgs, out: &mut dyn Write) -> io::Result<()> {
        match args.action {
            // Both do their work here, asking for administrator rights before anything else.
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

    /// Run a command on a member: see `App::run_on_member`. Exit 0 is `Ok`; any other exit code
    /// is a [`CommandExit`], which says nothing; and every failure of `noos run` itself, whatever
    /// it is, is a [`RunFailure`], which exits 255. A stdout that is gone, `noos run | head` say,
    /// stops the command, and exits as every command does then.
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
            // An ambiguous name exits 1, not 255: it is refused before the run, like every
            // command's, rather than said as a failure of this one.
            Err(err) if is_run_failure(&err) || err.kind() == io::ErrorKind::BrokenPipe => Err(err),
            Err(err) if is_ambiguous_node(&err) => Err(err),
            Err(err) => Err(io::Error::other(RunFailure(err.to_string()))),
        }
    }

    /// Offer a Unix socket or a TCP address to the members of this network under a name, and
    /// print nothing.
    ///
    /// A path is made absolute here, against the directory this command runs in, because the
    /// node runs somewhere else. Windows has no Unix sockets to offer, so there a path is refused
    /// before anything starts. A TCP address is kept as it was given, and nothing need listen
    /// there yet.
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

    /// Print the sockets this node offers, one line each, ordered by name: the name, padded to
    /// the longest name's length plus two, then the path. Nothing at all when there are none.
    fn exposed(&mut self, out: &mut dyn Write) -> io::Result<()> {
        let config = self.ensure_node()?;

        let sockets = self.runtime.block_on(async {
            let mut client = Client::connect(&config).await.map_err(node_error)?;

            client.exposed().await.map_err(node_error)
        })?;

        out.write_all(exposed_text(&sockets).as_bytes())?;

        Ok(())
    }

    /// Serve a member's exposed socket at a local path, or on a TCP address, until Ctrl+C or
    /// SIGTERM, printing nothing while it works: see `App::serve_forward`.
    ///
    /// Before anything else, a TCP address must be a loopback one, since only programs on this
    /// machine are meant to reach it; anything else is a usage error. Windows has no Unix sockets
    /// to serve, so there a path is refused before anything starts.
    fn forward(&mut self, args: &ForwardArgs, _out: &mut dyn Write) -> io::Result<()> {
        match &args.address {
            Address::Tcp(address) if !address.is_loopback() => Err(usage_error(
                "noos forward listens only on 127.0.0.1, [::1] or localhost",
            )),
            Address::Unix(_) if cfg!(windows) => Err(no_unix_sockets()),
            _ => self.serve_forward(args),
        }
    }

    /// Stop offering a socket, and print nothing. Connections already open through it stay open.
    fn unexpose(&mut self, args: &UnexposeArgs, _out: &mut dyn Write) -> io::Result<()> {
        let config = self.ensure_node()?;

        self.runtime.block_on(async {
            let mut client = Client::connect(&config).await.map_err(node_error)?;

            client.unexpose(&args.name).await.map_err(sockets_error)
        })
    }

    /// Print one invite code from this node.
    ///
    /// The code is the whole answer, so it goes to stdout alone and nothing else is said:
    /// the node holds that code, not this command, for [`Config::invite_ttl`] and until a
    /// newer invite replaces it or a join uses it up.
    ///
    /// [`Config::invite_ttl`]: noos_node::Config::invite_ttl
    fn invite(&mut self, out: &mut dyn Write) -> io::Result<()> {
        let config = self.ensure_node()?;

        let invite = self.runtime.block_on(async {
            let mut client = Client::connect(&config).await.map_err(node_error)?;
            client.invite().await.map_err(node_error)
        })?;

        writeln!(out, "{invite}")
    }

    /// Join the network the invite names, and print nothing.
    ///
    /// A join either happened or it did not, and the difference lives in the node rather
    /// than in what this command says: `noos net` is where a network is read, so a sentence
    /// about a network the user can ask for is noise. What a failed join has to say goes to
    /// stderr with a non-zero exit, which is what `noos join` in a script can test.
    ///
    /// This starts a node when none is running, like `noos invite`, so a code pasted into a
    /// fresh `NOOS_HOME` joins from a node that had none.
    fn join(&mut self, args: &JoinArgs, _out: &mut dyn Write) -> io::Result<()> {
        let config = self.ensure_node()?;

        self.runtime.block_on(async {
            let mut client = Client::connect(&config).await.map_err(node_error)?;

            client.join(&args.invite).await.map_err(join_error)
        })
    }

    /// Leave this node's network, and print nothing.
    ///
    /// Like `noos join`, what changed lives in the node, and `noos net` is where it is read.
    /// The node tells the members it can reach and leaves either way, so a member that was
    /// offline does not make this fail. This starts a node when none is running, like every
    /// command that changes one, so with none running the answer is that the node it started
    /// is in no network.
    fn leave(&mut self, _out: &mut dyn Write) -> io::Result<()> {
        let config = self.ensure_node()?;

        self.runtime.block_on(async {
            let mut client = Client::connect(&config).await.map_err(node_error)?;

            client.leave().await.map_err(leave_error)
        })
    }

    /// `noos name`: print this node's name and a newline, or nothing when it has none; with a
    /// name, give this node that name; with `--clear`, remove its name. The last two print
    /// nothing. All three start a node when none is running, like `noos invite`.
    ///
    /// A name that isn't valid is a [`UsageError`], `'<NAME>' is not a valid name; it takes 1 to 32
    /// lowercase letters, digits and -, not starting or ending with -`, found before a node is
    /// started or anything is created.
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
                // A name with `--clear` is clap's usage error, so this cannot happen.
                (Some(_), true) => Ok(()),
            }
        })
    }

    /// Print the network of a node that is already running, in rows.
    ///
    /// A network, this node's own ID, and then one row per member: what that member's link looks
    /// like from this node right now. The `network` row ends with two spaces and the network's name,
    /// from [`Client::network_name`], or `-` for a network with none, and the `self` row and every `member` row end with two spaces and
    /// that node's name, from [`Client::names`], or `-` for a node with none. Nothing here dials anyone to find out, because a link is a
    /// fact about a connection this node already has, and `noos ping` is the command that makes one.
    fn net(&mut self, out: &mut dyn Write) -> io::Result<()> {
        // This command reports a node rather than making one: there is nothing to show about a
        // node that was not already there, so a node that is not running is the failure, not an
        // empty report.
        let config = Self::config()?;

        let (this_node, network, names, network_name) = self.runtime.block_on(async {
            let mut client = Client::connect(&config).await.map_err(node_error)?;
            let this_node = client.node_id();
            let network = client.network().await.map_err(node_error)?;
            let names = client.names().await.map_err(node_error)?;
            // Only a node in a network has one to show; a node in none says so below.
            let network_name = if network.network.is_some() {
                match client.network_name().await {
                    Ok(name) => name,
                    // A node on noos 0.1.40 or earlier has no network names: its networks show
                    // without one, as they did before.
                    Err(NodeError::NodeOutdated { .. }) => None,
                    Err(err) => return Err(node_error(err)),
                }
            } else {
                None
            };

            Ok::<_, io::Error>((this_node, network, names, network_name))
        })?;

        // Not being in a network is a state, not a failure, and it says so on stdout.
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

        // In the node's own order, which is the order of its member list: IDs. A node lists only
        // the members it trusts, never itself.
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

    /// `noos net name`: print this node's network's name and a newline, or nothing when it has
    /// none; with a name, give the network that name; with `--clear`, remove its name. The last two
    /// print nothing. All three start a node when none is running, like `noos name`, and fail with
    /// `this node is not in a network` when it is in none.
    ///
    /// A name that isn't valid is a [`UsageError`], `'<NAME>' is not a valid name; it takes 1 to 32
    /// lowercase letters, digits and -, not starting or ending with -`, found before a node is
    /// started or anything is created, whether or not the node is in a network.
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
                // A name with `--clear` is clap's usage error, so this cannot happen.
                (Some(_), true) => Ok(()),
            }
        })
    }

    /// Ask this node to ping a member, and print the one line its pong is worth.
    ///
    /// The time and the route are the node's, measured on its own connection to the member: what
    /// this command could add to that line is the hop between the node and this command, which says
    /// nothing about the member.
    ///
    /// Like `noos net`, this reports through a node that is already running rather than starting
    /// one, because a ping is asked *of* a node.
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

    /// Remove a member from this node's network for good, and print nothing.
    ///
    /// Like `noos leave`, what changed lives in the node, and `noos net` is where it is read.
    /// The node stops taking the member before it answers, and tells the other members after,
    /// so the command does not wait for them. This starts a node when none is running, like
    /// `noos invite`.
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

    /// Print the hardware of this node and of every member it lists, one block each.
    ///
    /// This node first, then the members by node ID, with an empty line between blocks. Like
    /// `noos net`, this reports a node that is already there, so it starts none.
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

    /// Print the names exposed anywhere in this node's network, one line each, ordered by name:
    /// the name, padded to the longest name's length plus two, then its port, or `-` when it has
    /// none, padded to the longest of those plus two, then the ID of the node that exposes it, or
    /// the IDs of several, ordered by node ID, as only members on noos 0.1.37 or earlier leave
    /// them. Nothing at all when there are none.
    ///
    /// Like `noos exposed`, this starts a node when none is running: a node's own names, and the
    /// names its members last gave it, are kept across restarts, so it has them to list.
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

    /// Start this node in the background unless it is running, and print nothing.
    ///
    /// The same start every command that needs a node makes, so a node started here is the
    /// node they would have started. With `--foreground`, run it here instead.
    fn start(&mut self, args: &StartArgs, _out: &mut dyn Write) -> io::Result<()> {
        if args.foreground {
            return self.run_in_foreground(args.detach);
        }

        self.ensure_node().map(drop)
    }

    /// Print whether a node holds this node's data directory: `running` or `not running`.
    ///
    /// The lock, not the socket, because a node holds the lock for exactly as long as its
    /// process lives, and a killed node leaves a socket file that nothing answers on. Nothing
    /// is created or started, so asking changes nothing.
    fn status(&mut self, out: &mut dyn Write) -> io::Result<()> {
        let running = lock_is_held(&Self::config()?)?;

        writeln!(out, "{}", if running { "running" } else { "not running" })
    }

    /// Stop this node and wait until it has exited, printing nothing: [`App::stop_node`]
    /// with [`STOP_TIMEOUT`].
    fn stop(&mut self, _out: &mut dyn Write) -> io::Result<()> {
        self.stop_node(&Self::config()?, STOP_TIMEOUT)
    }
}

impl App {
    /// `noos dns setup`: on macOS and Linux, ask for administrator rights by running `sudo` once,
    /// before anything else, which does the machine work, then start the node when none is
    /// running and turn DNS on, as `App::dns` says. On Linux, what the system has is checked
    /// first: systemd-resolved running and `nft` installed, systemd-resolved first. The lookups
    /// go to the address the running node answers on, or, with none running, to the one a node
    /// started now answers on. A refused `sudo` changes nothing: no node is started, and DNS
    /// stays as it was.
    ///
    /// Under `sudo`, `--apply` is the machine work itself, and `--boot` the work the boot job
    /// runs at every boot: the launchd job on a Mac, the systemd unit `noos-dns.service` on
    /// Linux.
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
            // The address the node answers DNS queries on, as it read it when it started: where
            // `/etc/resolver/noos` sends the lookups, even while the node can't answer there.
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
            // Running `noos dns setup` again is the retry: the machine work is the same again.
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
            // What the system has is checked before anything else: no node is started and no
            // `sudo` is run when systemd-resolved isn't running or `nft` isn't installed.
            dns_setup_linux::check_system()?;
            let config = Self::config()?;
            // The address the node answers DNS queries on, as it read it when it started: where
            // the settings send the lookups of `.noos` names, even while the node can't answer
            // there.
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
            // Running `noos dns setup` again is the retry: the machine work is the same again.
            self.set_dns_on_node(true).map_err(|err| {
                io::Error::other(format!(
                    "{err}; this device is set up, but noos dns isn't on; run `noos dns setup` \
                     again once the node starts, or `noos dns remove` to undo the setup"
                ))
            })
        }
    }

    /// `noos dns setup` on Windows: check that the shell is elevated, before anything else, then
    /// that the node answers DNS queries on port 53, the running node's port or, with none
    /// running, the one a node started now answers on; then add the NRPT rule that sends the
    /// lookups of `.noos` names to the node, unless it is there already, start the node as the
    /// user when none is running, and turn DNS on, as `dns_setup_windows` says.
    #[cfg(windows)]
    fn dns_setup(&mut self, _setup: &DnsSetupArgs) -> io::Result<()> {
        if !dns_setup_windows::elevated() {
            return Err(dns_setup_windows::needs_rights("setup"));
        }
        let config = Self::config()?;
        // The address the node answers DNS queries on, as it read it when it started: where the
        // rule sends the lookups, even while the node can't answer there.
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
        // Running `noos dns setup` again is the retry: the rule is there already then.
        self.set_dns_on_node(true).map_err(|err| {
            io::Error::other(format!(
                "{err}; this device is set up, but noos dns isn't on; run `noos dns setup` again \
                 once the node starts, or `noos dns remove` to undo the setup"
            ))
        })
    }

    /// Start the node when none is running, and turn DNS on or off on it.
    fn set_dns_on_node(&mut self, on: bool) -> io::Result<()> {
        let config = self.ensure_node()?;
        self.runtime.block_on(async {
            let mut client = Client::connect(&config).await.map_err(node_error)?;
            client.set_dns(on).await.map_err(node_error)
        })
    }

    /// `noos dns remove`: on macOS and Linux, when the device is set up, undo the machine work
    /// through `sudo`, then turn DNS off, as `App::dns` says. The machine work goes first: a
    /// refused `sudo` changes nothing, DNS on included. On a device that isn't set up, it does
    /// nothing at all, but for turning DNS off after a removal whose node step failed. A node
    /// step that fails says the setup is undone and to run it again.
    ///
    /// The note that DNS is left to turn off, [`DNS_REMOVE_PENDING`], is written before the
    /// machine work, so a removal that can't write it fails having changed nothing, and one that
    /// can always finds it when run again. A `sudo` that fails puts the data directory back as it
    /// was: the note goes when this removal made it, and so do the folders it made for it, as for
    /// a device set up by another account or with another `NOOS_HOME`, while a note that was there
    /// already stays as it was. The device is still set up then, so the next removal runs the
    /// machine work anyway.
    #[cfg(unix)]
    fn dns_remove(&mut self, remove: &DnsRemoveArgs) -> io::Result<()> {
        #[cfg(target_os = "macos")]
        {
            if remove.apply {
                dns_setup::undo();
                return Ok(());
            }
            let config = Self::config()?;
            // Kept from when the machine work is undone until DNS is off, so a removal whose node
            // step fails can be run again, and turns DNS off then.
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
            // Kept from when the machine work is undone until DNS is off, so a removal whose node
            // step fails can be run again, and turns DNS off then.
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

    /// `noos dns remove` on Windows: check that the shell is elevated, before anything else; then,
    /// when the device is set up, take the NRPT rule away and turn DNS off, starting the node as
    /// the user when none is running, as on macOS and Linux, with the same note,
    /// [`DNS_REMOVE_PENDING`], for a removal whose node step failed. On a device that isn't set
    /// up, it does nothing at all.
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

/// The `noos join` failures a person can act on, said in their words.
///
/// What `noos-node` reports says what happened to a join; these say what to do next. The
/// code itself is never repeated back, and a refusal is never explained further than that
/// the code did not work: a mistyped code, a replaced one, a spent one and an expired one
/// are the same failure to whoever holds the ticket, and a node answers all four the same
/// way so that trying codes cannot find out how close a guess came.
///
/// Anything else keeps the node's own words, because it is about the node rather than about
/// the invite: a join that reached an inviter which then answered nothing, say.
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

/// The `noos leave` failure a person can act on, said in their words: there was no network
/// to leave.
///
/// Spelled out here rather than taken from `noos-node`, so what `noos leave` prints is this
/// command's decision. Anything else keeps the node's own words.
fn leave_error(err: NodeError) -> io::Error {
    match err {
        NodeError::NotInNetwork => io::Error::other("this node is not in a network"),
        err => node_error(err),
    }
}

/// The `noos remove` failures a person can act on, said in their words: there is no network, the
/// node named is this one, or it is not a member. Anything else keeps the node's own words.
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

/// The signals that stop `noos forward`: Ctrl+C and SIGTERM on Unix; on Windows, which has no
/// SIGTERM, Ctrl+C, Ctrl+Break and its console closing, as for a node in the foreground.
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

    /// Wait for the first of them, and return what a process it ended would exit with: 130 for
    /// Ctrl+C, SIGINT, and 143 for SIGTERM.
    async fn recv(&mut self) -> i32 {
        tokio::select! {
            _ = self.interrupt.recv() => INTERRUPTED,
            _ = self.terminate.recv() => TERMINATED,
        }
    }
}

#[cfg(windows)]
struct Signals {
    ctrl_c: Option<tokio::signal::windows::CtrlC>,
    ctrl_break: Option<tokio::signal::windows::CtrlBreak>,
    ctrl_close: Option<tokio::signal::windows::CtrlClose>,
}

#[cfg(windows)]
impl Signals {
    fn catch() -> io::Result<Self> {
        use tokio::signal::windows::{ctrl_break, ctrl_c, ctrl_close};

        honour_ctrl_c();
        // A process with no console gets none of these, so one that cannot be listened for is
        // one that never comes.
        Ok(Self {
            ctrl_c: ctrl_c().ok(),
            ctrl_break: ctrl_break().ok(),
            ctrl_close: ctrl_close().ok(),
        })
    }

    /// Wait for the first of them, and return what a process it ended would exit with: 130 for
    /// Ctrl+C and Ctrl+Break, and 143 for its console closing, as for SIGTERM.
    async fn recv(&mut self) -> i32 {
        let ctrl_c = async {
            match &mut self.ctrl_c {
                Some(events) => drop(events.recv().await),
                None => std::future::pending().await,
            }
        };
        let ctrl_break = async {
            match &mut self.ctrl_break {
                Some(events) => drop(events.recv().await),
                None => std::future::pending().await,
            }
        };
        let ctrl_close = async {
            match &mut self.ctrl_close {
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

/// What `noos run` exits with on Ctrl+C: 128 + SIGINT's 2.
const INTERRUPTED: i32 = 130;

/// What `noos run` exits with on SIGTERM: 128 + its 15.
const TERMINATED: i32 = 143;

/// A connection a program made to `noos forward`, on its socket or its TCP address.
trait LocalStream: tokio::io::AsyncRead + tokio::io::AsyncWrite + Send + Unpin {}

impl<T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Send + Unpin> LocalStream for T {}

/// Where `noos forward` accepts connections.
enum LocalListener {
    /// A socket at a path.
    #[cfg(unix)]
    Unix(PrivateListener),
    /// A TCP address: one listener for each address its host stands for.
    Tcp(Vec<tokio::net::TcpListener>),
}

impl LocalListener {
    /// The next connection.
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
                // Small writes, such as a request line, go out as they are written.
                let _ = stream.set_nodelay(true);
                Ok(Box::new(stream))
            }
        }
    }

    /// Remove the socket, or stop listening.
    fn close(self) {
        match self {
            #[cfg(unix)]
            LocalListener::Unix(listener) => listener.remove(),
            LocalListener::Tcp(listeners) => drop(listeners),
        }
    }
}

/// Listen on `address`, on each address its host stands for: `localhost` is 127.0.0.1 and `::1`.
///
/// A machine with no IPv6 can't listen on `::1`, and there `localhost` is 127.0.0.1 alone; any
/// other failure, such as a port in use on either, fails it all.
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

/// The socket `noos forward` serves, which only the user running it can connect to.
#[cfg(unix)]
struct PrivateListener {
    listener: tokio::net::UnixListener,
    path: std::path::PathBuf,
    /// Which file it is, so that only this socket is removed, not whatever replaced it.
    file: (u64, u64),
}

#[cfg(unix)]
impl PrivateListener {
    /// Bind a socket at `path` with mode `0600` from the moment it exists: under a umask that
    /// leaves the user alone, so nobody else can connect to it before its mode is set.
    fn bind(path: &std::path::Path) -> io::Result<Self> {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};

        use rustix::{fs::Mode, process::umask};

        // umask swaps this process's mask, and nothing else in this process creates files
        // while it is swapped: the command's one thread is here.
        let previous = umask(Mode::from_raw_mode(0o177));
        let bound = tokio::net::UnixListener::bind(path);
        umask(previous);
        let listener = bound?;

        // The file this just bound, which nothing else can have replaced yet: if it can't be
        // read, it is removed by its path.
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

    /// Remove the socket, if it is still the one this bound.
    fn remove(self) {
        use std::os::unix::fs::MetadataExt;

        let ours = std::fs::symlink_metadata(&self.path)
            .is_ok_and(|meta| (meta.dev(), meta.ino()) == self.file);
        if ours {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// Accept connections on `listener` until one of `signals`, joining each to the socket `node`
/// exposes as `name`, or with no `node` to a node that exposes it, through the node in `config`;
/// then close them all.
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
                // Out of file descriptors, say: the connection is gone, and the next may work.
                Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
            },
            Some(_) = connections.join_next(), if !connections.is_empty() => (),
        }
    }

    // Dropping each task closes both ends of its connection.
    connections.shutdown().await;
    Ok(())
}

/// Join `local` to the socket `node` exposes as `name`, and carry its bytes until either end
/// closes; or close it without any, and say why on stderr.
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

/// Join `local` to the socket a node exposes as `name`, and carry its bytes until either end
/// closes; or close it without any, and say why on stderr.
///
/// The node is the one that exposes `name` as this connection arrives, which may be this node, or
/// with several, as only members on noos 0.1.37 or earlier leave them, each in turn by node ID
/// until one accepts the connection. When none does, or none exposes the name, that is
/// `no node serves <NAME>`.
async fn join_any(local: Box<dyn LocalStream>, config: Config, name: SocketName) {
    let nodes = async {
        let mut client = Client::connect(&config).await?;
        let services = client.services().await?;

        let nodes = services
            .into_iter()
            .find(|service| service.name == name)
            .map(|service| service.nodes)
            .unwrap_or_default();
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

/// The nodes `noos connect <target>` tries, in order: the given node's, which may be this
/// node; or with no node ID, the node that exposes the name, or the several that do, by node ID,
/// as only members on noos 0.1.37 or earlier leave them. As `noos forward` chooses them for one
/// connection, and with the same checks for another node's: this node in a network, and the node
/// a member.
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
                .map(|service| service.nodes)
                .unwrap_or_default();
            Ok(nodes)
        }
    }
}

/// Why a connection through `noos forward` couldn't be joined, in a person's words.
fn forward_error(err: NodeError, node: NodeId, name: &SocketName) -> io::Error {
    match err {
        NodeError::NotInNetwork => io::Error::other("this node is not in a network"),
        // This node doesn't list it, or it doesn't list this node.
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

/// What `noos expose` and `noos forward` refuse with on Windows, which has no
/// Unix sockets for them to offer or serve.
fn no_unix_sockets() -> io::Error {
    io::Error::other("Unix sockets are not supported on Windows")
}

/// The `noos expose` and `noos unexpose` failures a person can act on, said in their words: the
/// path is inside the data folder, or the name isn't exposed. Anything else keeps the node's own
/// words.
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

/// The `noos run` failures of its own, said in a person's words, each as a [`RunFailure`]: this
/// node is in no network, the node named isn't a member, can't be reached, doesn't accept runs
/// from this node, or couldn't start `program`. Anything else keeps the node's own words.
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

/// The `noos accept-runs` failures a person can act on, said in their words: the node to add isn't
/// a member, or the node to remove isn't allowed. Anything else keeps the node's own words.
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

/// The `noos ping` failures a person can act on, said in their words.
///
/// Each one names the node the person asked about, in full, because that is the ID they typed and
/// the ID `noos net` prints. What differs between them is who said no:
///
/// - this node, which will not dial a node it does not list,
/// - nothing at that node's address,
/// - a node that is there and does not list this one back, and
/// - a node that took the connection and produced no answer on it.
///
/// The last two are a member list disagreeing at one end, and only dialling tells them apart, which
/// is why they are two messages rather than one.
///
/// Anything else keeps the node's own words, because it is about the node rather than about the
/// member: a local request this node never answered, say.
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

/// What `noos net` says about a member's link: the route the connection this node holds to it
/// travels on, or `-` for a member it lists and holds no connection to.
///
/// `-` is the common case, and it says nothing about the member: a route is only something a live
/// connection can report, so a member nobody has dialled since this node started has none, and a
/// `noos ping` is what changes that.
fn link_word(link: Option<Route>) -> &'static str {
    link.map_or("-", route_word)
}

/// What a command says about a name no node has, where a well-formed node ID this node doesn't
/// know would say it: the member failure in a network, and the no-network failure without one.
fn not_a_member_error(name: &str, in_network: bool) -> io::Error {
    if in_network {
        io::Error::other(format!("{name} is not a member of this network"))
    } else {
        io::Error::other("this node is not in a network")
    }
}

/// A name more than one node in the network has, which `resolve_node` refuses with. `noos run`
/// lets it through unwrapped: it exits 1, like every command's, rather than 255 as its own.
#[derive(Debug)]
struct AmbiguousNode(String);

impl std::fmt::Display for AmbiguousNode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for AmbiguousNode {}

/// Whether `err` is an [`AmbiguousNode`], which exits 1.
fn is_ambiguous_node(err: &io::Error) -> bool {
    err.get_ref()
        .is_some_and(|inner| inner.downcast_ref::<AmbiguousNode>().is_some())
}

/// Turn a `noos-node` error into something the CLI can print.
fn node_error(err: NodeError) -> io::Error {
    match err {
        // Already an OS error with its own message.
        NodeError::Io(err) => err,
        // The commands that never start a node — `noos net` and `noos ping` — have this as their
        // ordinary failure, and it is worth fewer words than the socket path the node names.
        NodeError::NodeNotRunning { .. } => io::Error::other("the node is not running"),
        err => io::Error::other(err),
    }
}

/// The note [`DNS_REMOVE_PENDING`] that `noos dns remove` makes before its machine work, and what
/// it made for it: the note itself, unless it was there already, and the folders of the data
/// directory that weren't there, so a refused `sudo` can take back exactly those.
struct Note {
    /// The note, when this removal made it.
    note: Option<PathBuf>,
    /// The folders this removal made, the deepest first.
    folders: Vec<PathBuf>,
}

impl Note {
    /// Make the note at `pending`, in `config`'s data directory, keeping one that is there
    /// already as it is. A note that can't be made is the error, having made nothing.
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

    /// Take back what [`Note::make`] made: the note, then the folders, the deepest first, each
    /// only while empty.
    fn take_back(self) {
        if let Some(note) = &self.note {
            let _ = std::fs::remove_file(note);
        }
        for folder in &self.folders {
            let _ = std::fs::remove_dir(folder);
        }
    }
}

/// Whether a node holds `config`'s data directory: the lock on [`Config::lock_path`], which a
/// node holds for as long as it runs and which goes with its process if it is killed.
///
/// The only way to ask is to try to take it, so a lock that is free is taken and given straight
/// back. A node starting in that instant would find it taken and exit, which is the same as two
/// nodes starting at once: the command that started it reports it failed to start.
fn lock_is_held(config: &Config) -> io::Result<bool> {
    let file = match std::fs::File::open(config.lock_path()) {
        Ok(file) => file,
        // No lock file means no node ever ran here, or none does now.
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

/// Catch a Unix signal, so the default action (killing the node) does not happen.
#[cfg(unix)]
fn catch_signal(kind: SignalKind) -> io::Result<tokio::signal::unix::Signal> {
    signal(kind)
}

/// Start `command` with no console, in a process group of its own, and outside the job this
/// command runs in where that job allows it.
///
/// No console is what keeps the node out of reach of the console this command ran in: Ctrl+C
/// there, and closing it, reach only the processes attached to it, and a node with no console
/// shows no window either. A job is how some terminals and remote shells end everything they
/// started when they close; a job that does not let a process leave refuses the start, which
/// is then made inside it.
///
/// A child on Windows also inherits every handle of its parent that may be inherited, which
/// includes this command's own stdin, stdout and stderr. A node holding them would hold open
/// whatever reads this command's output, a pipe in a script say, so `noos start | more` would
/// never end. They stop being inheritable first; the node gets its log and nothing else.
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
        Err(err) if err.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32) => {
            command.creation_flags(detached).spawn()
        }
        spawned => spawned,
    }
}

/// Let Ctrl+C reach this process's handlers even if whatever started it chose to ignore it.
#[cfg(windows)]
fn honour_ctrl_c() {
    noos_sys::windows::honour_ctrl_c();
}

#[cfg(test)]
mod tests {
    use noos_node::{Cpu, Disk, Gpu, GpuMemory, Hardware, Usage, hardware_lines};

    const GIB: u64 = 1 << 30;

    /// The lines `noos resources` prints for `hardware` and `usage`, after a block's first.
    fn block(hardware: &Hardware, usage: &Usage) -> String {
        hardware_lines(Some(hardware), usage)
            .lines()
            .map(|line| format!("  {line}\n"))
            .collect()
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

    /// A GPU the usage has no entry for, as when `nvidia-smi` listed fewer, is unknown.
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

    /// A Mac's GPUs come from `system_profiler`, not `nvidia-smi`: their lines are unchanged.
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

    /// `noos ping` and `noos remove` read every ID [`NodeId`] reads, as they did before nodes had
    /// names: the full ID, and the base32 form iroh accepts, in either case. A name is at most 32
    /// characters, so nothing is read as both.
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

        // A name is still a name, and 64 characters in capitals are neither an ID `NodeId` reads
        // nor a name, as they never were.
        assert_eq!(
            parse_node_id_or_name("forge").expect("a name"),
            NodeArg::Name("forge".parse::<noos_node::NodeName>().expect("a node name"))
        );
        assert!(parse_node_id_or_name(&hex.to_uppercase()).is_err());
        assert!(parse_node_id_or_name("forge-").is_err());
    }
}
