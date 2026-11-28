//! Command-line interface for Noös.
//!
//! Parsing ([`Cli`]) is separate from behavior ([`Handler`]), so tests can drive
//! [`run`] with parsed arguments, an in-memory output stream, and a fake handler.
//!
//! Commands that need a local node go through [`noos_node::Client`], and [`App`] runs
//! them on a small tokio runtime while [`Handler`] stays synchronous. `invite`, `join`
//! and `leave` start the node in the background first if none is running, silently;
//! `net` and `ping` only ever talk to a node that is already there, and `noos daemon`
//! is the same node running in the foreground instead of the background.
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
//! `noos net` prints a node's network as rows: which network it is in, this node's own ID, and
//! every member it lists with the link this node currently holds to it — `direct` or `relayed`, or
//! `-` for a member it trusts and holds no connection to. `noos ping` prints one line for one
//! member: its short ID, how long its answer took in whole milliseconds, and which link the answer
//! travelled on. A route is only something a live connection can say, so a network fresh from a
//! join reports `-` for every member, and a `noos ping` is what changes that.
//!
//! Neither of those two starts a node, so with none running each says `noos: the node is not
//! running` on stderr and exits 1. What is not a node ID is clap's usage error instead, exit 2,
//! before anything reaches a node: a ping goes to one node, so it takes its ID in full, the way
//! `noos net` prints it, rather than a prefix that could name any number of nodes.
//!
//! Naming follows one rule: a subcommand is short (`noos net`), while what it reports
//! is a *network*, spelled out in prose and in `noos_node`'s API
//! ([`noos_node::Network`]).

use std::{
    io::{self, Write},
    process::{Command as ProcessCommand, Stdio},
    time::{Duration, Instant},
};

use clap::{Args, Parser, Subcommand};
use noos_node::{
    Client, Config, ENV_HOME, ENV_NETWORK, Error as NodeError, Invite, Node, NodeId, Route,
};
use tokio::runtime::{Builder, Runtime};

#[cfg(unix)]
use std::os::unix::process::CommandExt;

#[cfg(unix)]
use tokio::signal::unix::{SignalKind, signal};

/// How long the CLI waits for a node it started to answer on its socket.
///
/// The node binds its socket last, so an answering socket is the only readiness signal
/// there is.
const START_TIMEOUT: Duration = Duration::from_secs(5);

/// How often [`App::start_daemon`] asks whether the node it started is answering yet.
const START_POLL: Duration = Duration::from_millis(50);

/// The column `noos net` starts each row's values in: its longest label, `network`, and then two
/// spaces.
const NET_COLUMNS: usize = "network".len() + 2;

/// Private distributed harness for personal assistant agents.
#[derive(Debug, Parser)]
#[command(name = "noos", version, about)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Run this node in the foreground.
    ///
    /// It runs until Ctrl+C, SIGTERM, or a shutdown request from another `noos`
    /// command stops it. Commands that need a node start it in the background by
    /// themselves, so this is only needed to watch the node or to keep it tied to a
    /// terminal.
    Daemon,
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
    /// Show this node's network and the members in it.
    Net,
    /// Ping another node in the network and wait for its pong.
    Ping(PingArgs),
}

#[derive(Debug, Clone, Args, PartialEq, Eq)]
pub struct JoinArgs {
    /// Invite code printed by `noos invite` on the inviting node
    pub invite: Invite,
}

#[derive(Debug, Clone, Args, PartialEq, Eq)]
pub struct PingArgs {
    /// Full ID of the node to ping, as `noos net` prints it
    pub node_id: NodeId,
}

/// Behavior behind each command. [`App`] is the real implementation.
///
/// `out` is stdout: what a command prints that the user is meant to read or copy.
pub trait Handler {
    fn daemon(&mut self, out: &mut dyn Write) -> io::Result<()>;
    fn invite(&mut self, out: &mut dyn Write) -> io::Result<()>;
    fn join(&mut self, args: &JoinArgs, out: &mut dyn Write) -> io::Result<()>;
    fn leave(&mut self, out: &mut dyn Write) -> io::Result<()>;
    fn net(&mut self, out: &mut dyn Write) -> io::Result<()>;
    fn ping(&mut self, args: &PingArgs, out: &mut dyn Write) -> io::Result<()>;
}

/// Sends a parsed command to its handler.
pub fn run(cli: Cli, handler: &mut impl Handler, out: &mut dyn Write) -> io::Result<()> {
    match cli.command {
        Command::Daemon => handler.daemon(out),
        Command::Invite => handler.invite(out),
        Command::Join(args) => handler.join(&args, out),
        Command::Leave => handler.leave(out),
        Command::Net => handler.net(out),
        Command::Ping(args) => handler.ping(&args, out),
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

    /// The node this command talks to, from `NOOS_HOME` and `NOOS_NETWORK`.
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

    /// Start `noos daemon` in the background and wait until its socket answers.
    ///
    /// The child gets a process group of its own and no terminal, so it survives this
    /// command: Ctrl+C in the shell that ran the command, or the terminal closing,
    /// must not reach the node.
    fn start_daemon(&mut self, config: &Config) -> io::Result<()> {
        // The directory has to exist before its log can be opened, and this is the
        // same call the daemon itself makes, with the same mode.
        config.create_data_dir().map_err(node_error)?;

        let log_path = config.log_path();
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)?;

        let mut command = ProcessCommand::new(std::env::current_exe()?);
        command
            .arg("daemon")
            // No terminal to keep it tied to: its output goes to the log that a failed
            // start points at.
            .stdin(Stdio::null())
            .stdout(Stdio::from(log.try_clone()?))
            .stderr(Stdio::from(log))
            // The same data directory, so it is the node this command wanted.
            .env(ENV_HOME, &config.data_dir);
        // The same network mode, so it reaches other nodes the way this command does.
        if let Ok(value) = std::env::var(ENV_NETWORK) {
            command.env(ENV_NETWORK, value);
        }
        #[cfg(unix)]
        command.process_group(0);

        let mut child = command.spawn()?;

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
}

impl Default for App {
    fn default() -> Self {
        Self::new()
    }
}

impl Handler for App {
    /// Run this node until a signal or a shutdown request stops it.
    #[cfg(unix)]
    fn daemon(&mut self, _out: &mut dyn Write) -> io::Result<()> {
        let config = Self::config()?;

        self.runtime.block_on(async move {
            let node = Node::spawn(config).await.map_err(node_error)?;

            let mut sigterm = catch_signal(SignalKind::terminate())?;
            // SIGHUP is caught and then dropped, so closing the terminal that
            // auto-started this node does not kill it.
            let _sighup = catch_signal(SignalKind::hangup())?;

            tokio::select! {
                _ = node.shutdown_requested() => (),
                _ = tokio::signal::ctrl_c() => (),
                _ = sigterm.recv() => (),
            }

            node.shutdown().await.map_err(node_error)
        })
    }

    /// The node has no local socket protocol and no signal handling outside Unix.
    #[cfg(not(unix))]
    fn daemon(&mut self, _out: &mut dyn Write) -> io::Result<()> {
        Err(io::Error::other("`noos daemon` is only supported on Unix"))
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

    /// Print the network of a node that is already running, in rows.
    ///
    /// A network, this node's own ID, and then one row per member: what that member's link looks
    /// like from this node right now. Nothing here dials anyone to find out, because a link is a
    /// fact about a connection this node already has, and `noos ping` is the command that makes one.
    fn net(&mut self, out: &mut dyn Write) -> io::Result<()> {
        // This command reports a node rather than making one: there is nothing to show about a
        // node that was not already there, so a node that is not running is the failure, not an
        // empty report.
        let config = Self::config()?;

        let (this_node, network) = self.runtime.block_on(async {
            let mut client = Client::connect(&config).await.map_err(node_error)?;
            let this_node = client.node_id();
            let network = client.network().await.map_err(node_error)?;

            Ok::<_, io::Error>((this_node, network))
        })?;

        // Not being in a network is a state, not a failure, and it says so on stdout.
        let Some(network_id) = network.network else {
            return writeln!(out, "not in a network");
        };

        writeln!(out, "{:NET_COLUMNS$}{network_id}", "network")?;
        writeln!(out, "{:NET_COLUMNS$}{this_node}", "self")?;

        // In the node's own order, which is the order of its member list: IDs. A node lists only
        // the members it trusts, never itself.
        for member in network.members {
            writeln!(
                out,
                "{:NET_COLUMNS$}{}  {}",
                "member",
                member.node,
                link_word(member.connection),
            )?;
        }

        Ok(())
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
        let node = args.node_id;

        let pong = self.runtime.block_on(async {
            let mut client = Client::connect(&config).await.map_err(node_error)?;

            client.ping(node).await.map_err(|err| ping_error(err, node))
        })?;

        writeln!(
            out,
            "{}: {}, {}",
            node.fmt_short(),
            format_rtt(pong.rtt),
            route_word(pong.route),
        )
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

/// A round-trip time as `noos ping` prints it: milliseconds with one decimal place.
///
/// One decimal place keeps a link faster than a millisecond (a reused connection on one
/// machine) from reading as `0 ms`, without implying more accuracy than the measurement has.
pub fn format_rtt(rtt: Duration) -> String {
    format!("{:.1} ms", rtt.as_secs_f64() * 1000.0)
}

/// The words for a route, in the lower case of a column rather than the name of a variant.
fn route_word(route: Route) -> &'static str {
    match route {
        Route::Direct => "direct",
        Route::Relayed => "relayed",
    }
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

/// Catch a Unix signal, so the default action (killing the node) does not happen.
#[cfg(unix)]
fn catch_signal(kind: SignalKind) -> io::Result<tokio::signal::unix::Signal> {
    signal(kind)
}
