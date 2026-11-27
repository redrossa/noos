//! Shared helpers and the expected command table.
//!
//! Every subprocess these helpers run gets a `NOOS_HOME` of its own in a temp directory
//! and `NOOS_NETWORK=local`, so no test can touch the node in `~/.local/share/noos` or
//! ask n0's servers anything.
//!
//! A [`Noos`] owns that directory and stops whatever node its command started before
//! the directory goes away, including when the test fails on the way out: a test that
//! starts a daemon leaves no daemon and no directory behind.

use std::{
    ffi::OsStr,
    future::Future,
    io,
    path::Path,
    process::{Child, Command as StdCommand, Output},
    time::{Duration, Instant},
};

use assert_cmd::{Command, assert::Assert};
use clap::CommandFactory;
use noos_cli::Cli;
use noos_node::{
    Client, Config, ENV_HOME, ENV_NETWORK, Error as NodeError, NetworkMode, Node, NodeId,
};
use tempfile::TempDir;

/// How long a test waits for a node to answer.
///
/// Longer than the CLI's own wait, so a test blames the CLI rather than its own
/// patience.
const READY_TIMEOUT: Duration = Duration::from_secs(10);

/// How often to ask while waiting.
const POLL: Duration = Duration::from_millis(50);

/// What a command is expected to look like from the outside.
pub struct Spec {
    pub name: &'static str,
    /// One-line description shown in `noos --help`.
    pub about: &'static str,
    /// Positional arguments as `(placeholder, description)`, in order.
    pub positionals: &'static [(&'static str, &'static str)],
    /// Arguments for an invocation that should succeed.
    pub sample_args: &'static [&'static str],
    /// This command runs until it is interrupted, so a test cannot simply run it to
    /// completion: it is covered by `daemon.rs` instead.
    pub foreground: bool,
}

/// Every user-facing command. `registry_matches_specs` keeps this in sync with the real
/// CLI, so a new command can't be added without tests noticing.
pub const SPECS: &[Spec] = &[
    Spec {
        name: "daemon",
        about: "Run this node in the foreground",
        positionals: &[],
        sample_args: &[],
        foreground: true,
    },
    Spec {
        name: "invite",
        about: "Create an invite for another node to join this node's network",
        positionals: &[],
        sample_args: &[],
        foreground: false,
    },
    Spec {
        name: "join",
        about: "Join another node's network using an invite from `noos invite`",
        positionals: &[(
            "<INVITE_ID>",
            "Invite ID printed by `noos invite` on the inviting node",
        )],
        sample_args: &["abc123"],
        foreground: false,
    },
    Spec {
        name: "leave",
        about: "Leave this node's network",
        positionals: &[],
        sample_args: &[],
        foreground: false,
    },
    Spec {
        name: "net",
        about: "Show this node's network and the members in it",
        positionals: &[],
        sample_args: &[],
        foreground: false,
    },
    Spec {
        name: "ping",
        about: "Ping another node in the network and wait for its pong",
        positionals: &[("<NODE_ID>", "ID of the node to ping")],
        sample_args: &["abc123"],
        foreground: false,
    },
];

impl Spec {
    /// The usage line clap prints for this command.
    pub fn usage(&self) -> String {
        let mut usage = format!("Usage: noos {}", self.name);
        for (placeholder, _) in self.positionals {
            usage.push(' ');
            usage.push_str(placeholder);
        }
        usage
    }

    /// Commands no test may run to completion, because they do not exit by themselves.
    pub fn foreground() -> impl Iterator<Item = &'static Spec> {
        SPECS.iter().filter(|spec| spec.foreground)
    }
}

/// The `noos` binary built by cargo, ready to run as a subprocess in its own
/// `NOOS_HOME`.
///
/// Dropping the returned value stops any node the command started, so a test that
/// auto-starts a daemon cannot leave it running.
pub fn noos() -> Noos {
    Noos::new()
}

/// A `noos` subprocess with a data directory of its own and no network access.
///
/// Build it, add arguments, then `assert`, `spawn` or `output`. Dropping it shuts down
/// any node that is running in its `NOOS_HOME`.
#[derive(Debug)]
pub struct Noos {
    command: Command,
    /// The config this run's node uses: the same `NOOS_HOME` the subprocess sees, so a
    /// test can connect to that node with `noos_node::Client`.
    config: Config,
    /// The directory, when this value created it. [`Noos::in_dir`] borrows one the
    /// test owns, so several runs can share it.
    dir: Option<TempDir>,
}

impl Noos {
    /// A run in a fresh data directory, removed when this is dropped.
    pub fn new() -> Self {
        let dir = tempfile::tempdir().expect("create a temp NOOS_HOME");
        Self::at(test_config(dir.path()), Some(dir))
    }

    /// A run whose node state lives in `dir`, which the caller keeps.
    ///
    /// This is how two commands are made to talk about the same node.
    pub fn in_dir(dir: &TempDir) -> Self {
        Self::at(test_config(dir.path()), None)
    }

    fn at(config: Config, dir: Option<TempDir>) -> Self {
        let mut command = assert_cmd::cargo::cargo_bin_cmd!("noos");
        command
            // The data directory, so nothing here touches the one under ~/.local.
            .env(ENV_HOME, &config.data_dir)
            // Local-only network mode: no relays, no address lookup, no internet.
            .env(ENV_NETWORK, "local");

        Self {
            command,
            config,
            dir,
        }
    }

    pub fn arg(&mut self, arg: impl AsRef<OsStr>) -> &mut Self {
        self.command.arg(arg);
        self
    }

    pub fn args<I, S>(&mut self, args: I) -> &mut Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.command.args(args);
        self
    }

    /// Run it and assert it succeeded, which is what `Assert` checks.
    pub fn assert(&mut self) -> Assert {
        self.command.assert()
    }

    /// Run it and wait, without asserting anything about the result.
    pub fn output(&mut self) -> io::Result<Output> {
        self.command.output()
    }

    /// Run it without waiting, for `noos daemon`, which does not exit by itself.
    ///
    /// `assert_cmd::Command` has no `spawn`, so this rebuilds the same program, the
    /// same arguments and the same environment as a plain std command.
    pub fn spawn(&mut self) -> Child {
        let mut command = StdCommand::new(self.command.get_program());
        command.args(self.command.get_args());
        for (key, value) in self.command.get_envs() {
            if let Some(value) = value {
                command.env(key, value);
            }
        }

        command.spawn().expect("spawn the noos binary")
    }

    /// The config this run's node uses.
    pub fn config(&self) -> &Config {
        &self.config
    }

    /// A client connected to this run's node, waiting for it to appear.
    ///
    /// Good for reading the node ID only; see [`wait_for_client`].
    pub fn client(&self) -> Client {
        wait_for_client(&self.config)
    }

    /// Ask this run's node to stop, if one is running.
    ///
    /// The point of the [`Drop`]: a test that started a daemon, or that auto-started
    /// one, must not leave it running in a directory that is about to be deleted.
    pub fn stop_node(&self) {
        // Nothing to report if there is no node, or if it already went away.
        let _ = shutdown_node(&self.config);
    }
}

impl Drop for Noos {
    fn drop(&mut self) {
        // The node goes first: it is still using the directory this value may own.
        self.stop_node();

        if let Some(dir) = &self.dir {
            assert!(
                self.config.data_dir.starts_with(dir.path()),
                "{} is not inside the directory {} this run owns",
                self.config.data_dir.display(),
                dir.path().display(),
            );
        }
        // `self.dir` is removed by its own Drop, after this one runs.
    }
}

/// The config for a node whose state lives under `root`, in local-only mode.
///
/// A subdirectory of `root`, so the node has to create it and the test can check the
/// mode it used.
fn test_config(root: &Path) -> Config {
    Config {
        network: NetworkMode::LocalOnly,
        ..Config::new(root.join("noos"))
    }
}

/// Run a future on a fresh single-threaded runtime.
///
/// These tests are synchronous, so they need a runtime of their own to reach a node.
pub fn block_on<F: Future>(future: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build a test runtime")
        .block_on(future)
}

/// Connect to the node in `config`, waiting up to [`READY_TIMEOUT`] for one to appear.
///
/// Panics if none does. The returned [`Client`] is only good for reading its node ID: a
/// connection belongs to the runtime that opened it, so to send it a request, open it
/// again inside [`block_on`].
pub fn wait_for_client(config: &Config) -> Client {
    let deadline = Instant::now() + READY_TIMEOUT;
    loop {
        match block_on(Client::connect(config)) {
            Ok(client) => return client,
            Err(err) if Instant::now() >= deadline => {
                panic!(
                    "no node answering on {}: {err}",
                    config.socket_path.display()
                );
            }
            Err(_) => std::thread::sleep(POLL),
        }
    }
}

/// The ID of the node in `config`.
pub fn node_id(config: &Config) -> NodeId {
    wait_for_client(config).node_id()
}

/// Whether a node already owns `config`'s data directory.
///
/// This is how a test counts daemons: a node that cannot take the lock exits, so a
/// directory that is held belongs to exactly one running node. Asking from the test
/// process is safe: a free directory is taken and given straight back.
pub fn data_dir_is_taken(config: &Config) -> bool {
    block_on(async {
        match Node::spawn(config.clone()).await {
            Ok(node) => {
                node.shutdown().await.expect("give the data dir back");
                false
            }
            Err(NodeError::AlreadyRunning { .. }) => true,
            Err(err) => panic!("spawning a node in {:?} failed: {err}", config.data_dir),
        }
    })
}

/// Ask the node in `config` to stop itself.
///
/// Connect and request in one runtime, because a connection only works on the runtime
/// that opened it.
pub fn shutdown_node(config: &Config) -> Result<(), NodeError> {
    block_on(async {
        let mut client = Client::connect(config).await?;
        client.shutdown().await
    })
}

/// Whether some node answers on `config`'s socket right now.
pub fn node_running(config: &Config) -> bool {
    block_on(Client::connect(config)).is_ok()
}

/// Send a signal to a process, because [`Child`] can only SIGKILL its own child.
pub fn signal(pid: u32, name: &str) {
    let status = StdCommand::new("kill")
        .args([format!("-{name}"), pid.to_string()])
        .status()
        .expect("run `kill` to signal a test process");

    assert!(status.success(), "`kill -{name} {pid}` failed");
}

/// Parses a help section such as `Commands:` into `(name, description)` rows.
pub fn help_section(help: &str, header: &str) -> Vec<(String, String)> {
    help.lines()
        .skip_while(|line| *line != header)
        .skip(1)
        .take_while(|line| !line.trim().is_empty())
        .map(|line| {
            let (name, description) = line.trim().split_once("  ").unwrap_or((line.trim(), ""));
            (name.to_owned(), description.trim().to_owned())
        })
        .collect()
}

#[test]
fn registry_matches_specs() {
    let registered: Vec<_> = Cli::command()
        .get_subcommands()
        .map(|cmd| cmd.get_name().to_owned())
        .collect();
    let specified: Vec<_> = SPECS.iter().map(|spec| spec.name.to_owned()).collect();
    assert_eq!(registered, specified, "SPECS is out of sync with the CLI");
}

#[test]
fn cli_definition_is_valid() {
    Cli::command().debug_assert();
}
