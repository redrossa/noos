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
//! Naming follows one rule: a subcommand is short (`noos net`), while what it reports
//! is a *network*, spelled out in prose and in `noos_node`'s API
//! ([`noos_node::Network`]).

use std::{
    io::{self, Write},
    process::{Command as ProcessCommand, Stdio},
    time::{Duration, Instant},
};

use clap::{Args, Parser, Subcommand};
use noos_node::{Client, Config, ENV_HOME, ENV_NETWORK, Error as NodeError, Node};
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
    /// Create an invite for another node to join this node's network.
    ///
    /// If this node is not in a network yet, a new one is formed between the
    /// two nodes when the invite is accepted.
    Invite,
    /// Join another node's network using an invite from `noos invite`.
    Join(JoinArgs),
    /// Leave this node's network.
    ///
    /// A node is in at most one network, so this is what frees it to join another
    /// one.
    Leave,
    /// Show this node's network and the members in it.
    Net,
    /// Ping another node in the network and wait for its pong.
    Ping(PingArgs),
}

#[derive(Debug, Clone, Args, PartialEq, Eq)]
pub struct JoinArgs {
    /// Invite ID printed by `noos invite` on the inviting node.
    // TODO: parse into a dedicated invite ID type once the format is decided.
    pub invite_id: String,
}

#[derive(Debug, Clone, Args, PartialEq, Eq)]
pub struct PingArgs {
    /// ID of the node to ping.
    // TODO: parse into a dedicated node ID type once the format is decided.
    pub node_id: String,
}

/// Behavior behind each command. [`App`] is the real implementation.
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
    /// Silently: a command that had to start its node says nothing about it.
    fn ensure_node(&mut self) -> io::Result<()> {
        let config = Self::config()?;

        if self.node_answers(&config) {
            return Ok(());
        }

        self.start_daemon(&config)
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

    fn invite(&mut self, out: &mut dyn Write) -> io::Result<()> {
        self.ensure_node()?;

        // TODO: print the real invite ID the node issues.
        let invite_id = "<invite-id>";
        writeln!(out, "Run this on the node you want to invite:")?;
        writeln!(out)?;
        writeln!(out, "    noos join {invite_id}")
    }

    fn join(&mut self, args: &JoinArgs, out: &mut dyn Write) -> io::Result<()> {
        self.ensure_node()?;

        writeln!(
            out,
            "Requesting to join the network with invite {}...",
            args.invite_id
        )
    }

    fn leave(&mut self, out: &mut dyn Write) -> io::Result<()> {
        self.ensure_node()?;

        // TODO: ask the node to leave its network.
        writeln!(out, "Leaving this node's network...")
    }

    fn net(&mut self, out: &mut dyn Write) -> io::Result<()> {
        // TODO: ask the node for its network and its members. This command never
        // starts a node: there is nothing to show that it did not already have.
        writeln!(out, "Not connected to any nodes.")?;
        writeln!(out)?;
        writeln!(out, "Run `noos invite` to invite another node.")
    }

    fn ping(&mut self, args: &PingArgs, out: &mut dyn Write) -> io::Result<()> {
        // TODO: ping through the node. Like `net`, this never starts one.
        writeln!(out, "Pinging node {}...", args.node_id)
    }
}

/// Turn a `noos-node` error into something the CLI can print.
fn node_error(err: NodeError) -> io::Error {
    match err {
        // Already an OS error with its own message.
        NodeError::Io(err) => err,
        err => io::Error::other(err),
    }
}

/// Catch a Unix signal, so the default action (killing the node) does not happen.
#[cfg(unix)]
fn catch_signal(kind: SignalKind) -> io::Result<tokio::signal::unix::Signal> {
    signal(kind)
}
