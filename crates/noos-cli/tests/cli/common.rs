use std::{
    ffi::{OsStr, OsString},
    future::Future,
    io::{self, BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpStream, UdpSocket},
    path::{Path, PathBuf},
    process::{Child, Command as StdCommand, ExitStatus, Output, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use assert_cmd::{Command, assert::Assert};
use clap::CommandFactory;
use iroh::{
    EndpointAddr,
    endpoint::Connection,
    protocol::{AcceptError, ProtocolHandler},
};
use noos_cli::Cli;
use noos_node::{
    Client, Config, ENV_DNS_ADDRESS, ENV_HOME, ENV_NETWORK, Error as NodeError, Invite, Network,
    NetworkId, NetworkMode, Node, NodeId,
};
use tempfile::TempDir;

use crate::dns_lookups::{answer_on_a_port_of_its_own, hold_dns_port};
use crate::tcp::{free_port, v4};

const READY_TIMEOUT: Duration = Duration::from_secs(10);

const POLL: Duration = Duration::from_millis(50);

const LINE_TIMEOUT: Duration = Duration::from_secs(10);

const PLAIN: Spec = Spec {
    name: "",
    about: "",
    long_about: "",
    positionals: &[],
    options: &[],
    sample_args: &[],
    needs: &[],
    unix_only: false,
    exits: true,
    usage: None,
    subcommands: &[],
};

pub struct Spec {
    pub name: &'static str,
    pub about: &'static str,
    pub long_about: &'static str,
    pub positionals: &'static [(&'static str, &'static str)],
    pub options: &'static [(&'static str, &'static str)],
    pub sample_args: &'static [&'static str],
    pub needs: &'static [Need],
    pub unix_only: bool,
    pub exits: bool,
    pub usage: Option<&'static str>,
    pub subcommands: &'static [(&'static str, &'static str)],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Need {
    Invite,
    Node,
    Network,
    Member,
    Exposed,
    Runs,
}

impl Spec {
    pub fn needs(&self, need: Need) -> bool {
        self.needs.contains(&need)
    }
}

pub const SAMPLE_INVITE: &str = "noos1aaaqeayeaudaocajbifqydiob4ibceqtcqkrmfyydenbwha5dypqblsy76edgja2zaww753bcbdo2z5va4wrilcyruagh2kc3gtvkavwaa";

pub const STRANGER_HEX: &str = "ae58ff8833241ac82d6ff7611046ed67b5072d142c588d0063e942d9a75502b6";

pub const OTHER_HEX: &str = "1992d53c02cdc04566e5c0edb1ce83305cd550297953a047a445ea3264b54b18";

pub const SPECS: &[Spec] = &[
    Spec {
        name: "accept-runs",
        about: "Choose which members may run commands on this node",
        long_about: "With no command, prints the members allowed to, one per line. No member may \
                     run commands on this node until it is added, and a member that leaves or is \
                     removed from the network is dropped.",
        usage: Some("Usage: noos accept-runs [COMMAND]"),
        subcommands: &[
            ("add", "Allow a member to run commands on this node"),
            (
                "remove",
                "Stop allowing a member to run commands on this node",
            ),
        ],
        ..PLAIN
    },
    Spec {
        name: "connect",
        about: "Join standard input and output to a member's exposed socket",
        long_about: "Opens one connection to the socket, copies standard input to it and what it \
                     sends to standard output, and exits once the socket's side has closed. The \
                     member may be this node. Without a node ID, it goes to the node that exposes the \
                     name, which may be this node.",
        positionals: &[(
            "<[NODE_ID:]NAME>",
            "Full ID of the member, as `noos net` prints it, and the name it exposes. The ID may be \
             left out to use any node that exposes the name",
        )],
        sample_args: &["ae58ff8833241ac82d6ff7611046ed67b5072d142c588d0063e942d9a75502b6:web"],
        exits: false,
        ..PLAIN
    },
    Spec {
        name: "dns",
        about: "Serve the network's services on addresses of their own on this device",
        long_about: "With no command, prints off, or on, answering on the loopback address and \
                     port it answers DNS queries on, or not answering there, and, for each \
                     service in the network with a port, the address and port this device \
                     serves it on and whether it listens there. Each connection there goes to \
                     the node that exposes the service. It is off until turned on, and stays \
                     on or off across restarts.",
        usage: Some("Usage: noos dns [COMMAND]"),
        subcommands: &[
            (
                "on",
                "Serve each of the network's services on an address of its own on this device",
            ),
            ("off", "Stop serving the network's services on this device"),
            ("remove", "Undo noos dns setup"),
            (
                "setup",
                "Set up this device to reach the network's services by name",
            ),
        ],
        ..PLAIN
    },
    Spec {
        name: "expose",
        about: "Offer a local socket to the members of this network",
        long_about: "They reach it with `noos forward`. Exposing a name again replaces its path, \
                     and the names are kept across restarts. Exposing a name a member exposes takes \
                     it over from that member. Nothing is printed when it works.",
        positionals: &[
            (
                "<NAME>",
                "Name to offer the socket under: lowercase letters, digits and -",
            ),
            (
                "<PATH>",
                "Path of the Unix socket to offer, or tcp:<HOST>:<PORT>",
            ),
        ],
        sample_args: &["web", "web.sock"],
        unix_only: true,
        ..PLAIN
    },
    Spec {
        name: "exposed",
        about: "List the sockets this node offers",
        ..PLAIN
    },
    Spec {
        name: "forward",
        about: "Serve a member's exposed socket at a local path",
        long_about: "Runs until Ctrl+C or SIGTERM, then removes the socket it made or stops \
                     listening. Each connection to it is joined to a new connection to the socket the member \
                     exposes. The member may be this node. Without a node ID, each connection goes to the \
                     node that exposes the name, which may be this node.",
        positionals: &[
            (
                "<[NODE_ID:]NAME>",
                "Full ID or name of the member, as `noos net` prints them, and the name it \
                 exposes. The ID may be left out to use any node that exposes the name",
            ),
            (
                "<PATH>",
                "Path to create the local socket at, or tcp:<HOST>:<PORT> to listen on",
            ),
        ],
        sample_args: &[
            "ae58ff8833241ac82d6ff7611046ed67b5072d142c588d0063e942d9a75502b6:web",
            "web.sock",
        ],
        unix_only: true,
        exits: false,
        ..PLAIN
    },
    Spec {
        name: "invite",
        about: "Print a one-time code another node can use to join this node's network",
        long_about: "The code is valid for 10 minutes and works once. Running `noos invite` \
                     again replaces it, and restarting the node invalidates it.",
        ..PLAIN
    },
    Spec {
        name: "join",
        about: "Join another node's network using an invite from `noos invite`",
        long_about: "A code works once and stops working after 10 minutes. Nothing is printed \
                     when the join succeeds: `noos net` shows what the node joined.",
        positionals: &[(
            "<INVITE>",
            "Invite code printed by `noos invite` on the inviting node",
        )],
        sample_args: &[SAMPLE_INVITE],
        needs: &[Need::Invite],
        ..PLAIN
    },
    Spec {
        name: "leave",
        about: "Leave this node's network",
        long_about: "A node is in at most one network, so this is what frees it to join \
                     another one. Nothing is printed when it works, even if no other member \
                     could be told: they learn it the next time they reach this node.",
        needs: &[Need::Network],
        ..PLAIN
    },
    Spec {
        name: "name",
        about: "Show or set this node's name",
        long_about: "With no name, prints this node's name, or nothing when it has none. Until a \
                     name is set or cleared, a node's name comes from its hostname. Commands that \
                     take a node ID also take its name.",
        positionals: &[(
            "[NAME]",
            "Name to give this node: 1 to 32 lowercase letters, digits and -",
        )],
        options: &[("--clear", "Remove this node's name")],
        sample_args: &["forge"],
        ..PLAIN
    },
    Spec {
        name: "net",
        about: "Show this node's network and the members in it",
        needs: &[Need::Node],
        usage: Some("Usage: noos net [COMMAND]"),
        subcommands: &[("name", "Show or set this network's name")],
        ..PLAIN
    },
    Spec {
        name: "ping",
        about: "Ping another node in the network and wait for its pong",
        long_about: "Prints the node, the round trip, and whether the pong came direct or \
                     relayed. `post-quantum` at the end means the connection's keys were agreed \
                     with a post-quantum key exchange.",
        positionals: &[(
            "<NODE_ID>",
            "Full ID or name of the node to ping, as `noos net` prints them",
        )],
        sample_args: &[STRANGER_HEX],
        needs: &[Need::Node, Need::Member],
        ..PLAIN
    },
    Spec {
        name: "remove",
        about: "Remove a member from this network",
        long_about: "The member can never join this network again. Nothing is printed when it \
                     works: the other members learn of it from any member that knows of it.",
        positionals: &[(
            "<NODE_ID>",
            "Full ID or name of the member to remove, as `noos net` prints them",
        )],
        sample_args: &[STRANGER_HEX],
        needs: &[Need::Network, Need::Member],
        ..PLAIN
    },
    Spec {
        name: "resources",
        about: "Show the hardware of every node in this network",
        long_about: "Lists this node and every member, each with its system, CPU, memory, disks \
                     and GPUs. A member whose hardware this node hasn't received shows unknown. \
                     It never starts a node.",
        needs: &[Need::Node],
        ..PLAIN
    },
    Spec {
        name: "run",
        about: "Run a command on a member",
        long_about: "Starts it there with exactly these arguments and no shell, as the user the \
                     member's node runs as, in that user's home directory. Its output, input and \
                     exit code are this command's. The member must allow this node first, with \
                     `noos accept-runs add`.",
        positionals: &[
            (
                "[NODE_ID]",
                "Full ID or name of the member, as `noos net` prints them. Without it, noos \
                 chooses a node with room",
            ),
            (
                "<COMMAND>...",
                "The command to run there, and its arguments",
            ),
        ],
        options: &[
            (
                "--here",
                "Run in a copy of the current folder, and bring its changes back",
            ),
            ("--cpus <N>", "Free threads the command needs"),
            ("--memory <SIZE>", "Free memory the command needs"),
            (
                "--gpu-memory <SIZE>",
                "Free memory the command needs on one GPU",
            ),
        ],
        sample_args: &[STRANGER_HEX, "--", "noos-test-run"],
        needs: &[Need::Runs],
        usage: Some("Usage: noos run [OPTIONS] [NODE_ID] -- <COMMAND>..."),
        ..PLAIN
    },
    Spec {
        name: "services",
        about: "List the services the network offers, and which nodes offer them",
        long_about: "Prints each name exposed anywhere in the network, this node's included, with \
                     the IDs of the nodes that expose it. A member that can't be reached is listed \
                     with the names it last gave.",
        ..PLAIN
    },
    Spec {
        name: "start",
        about: "Start this node in the background",
        long_about: "Nothing happens if it is already running. With `--foreground` it runs in \
                     this terminal instead, until Ctrl+C, SIGTERM, or `noos stop` stops it.",
        options: &[(
            "--foreground",
            "Run the node in this terminal instead of the background",
        )],
        ..PLAIN
    },
    Spec {
        name: "status",
        about: "Show whether this node is running",
        long_about: "Prints `running` or `not running` and exits 0 either way. It never \
                     starts a node, so a script can ask before it decides to.",
        ..PLAIN
    },
    Spec {
        name: "stop",
        about: "Stop this node",
        long_about: "Waits until the node has exited. Nothing happens if it is not running.",
        needs: &[Need::Node],
        ..PLAIN
    },
    Spec {
        name: "unexpose",
        about: "Stop offering a socket",
        long_about: "Connections already open through it stay open.",
        positionals: &[("<NAME>", "Name of the socket to stop offering")],
        sample_args: &["web"],
        needs: &[Need::Exposed],
        ..PLAIN
    },
];

impl Spec {
    pub fn usage(&self) -> String {
        if let Some(usage) = self.usage {
            return usage.to_owned();
        }
        let mut usage = format!("Usage: noos {}", self.name);
        if !self.options.is_empty() {
            usage.push_str(" [OPTIONS]");
        }
        for (placeholder, _) in self.positionals {
            usage.push(' ');
            usage.push_str(placeholder);
        }
        usage
    }

    pub fn usage_error_code(&self) -> i32 {
        if self.name == "run" { 255 } else { 2 }
    }

    pub fn args_with(&self, extra: &'static str) -> Vec<&'static str> {
        let mut args = vec![self.name];
        let at = self
            .sample_args
            .iter()
            .position(|arg| *arg == "--")
            .unwrap_or(self.sample_args.len());
        args.extend(&self.sample_args[..at]);
        args.push(extra);
        args.extend(&self.sample_args[at..]);
        args
    }
}

pub fn test_run_program() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_noos-test-run"))
}

pub fn noos() -> Noos {
    Noos::new()
}

#[derive(Debug)]
pub struct Noos {
    command: Command,
    program: Option<PathBuf>,
    envs: Vec<(OsString, Option<OsString>)>,
    cwd: Option<PathBuf>,
    config: Config,
    dir: Option<TempDir>,
}

impl Noos {
    pub fn new() -> Self {
        let dir = tempfile::tempdir().expect("create a temp NOOS_HOME");
        Self::at(test_config(dir.path()), Some(dir))
    }

    pub fn in_dir(dir: &TempDir) -> Self {
        Self::at(test_config(dir.path()), None)
    }

    #[cfg(windows)]
    pub fn with_data_dir(data_dir: &Path) -> Self {
        let config = Config {
            network: NetworkMode::LocalOnly,
            ..Config::new(data_dir)
        };
        Self::at(config, None)
    }

    fn at(config: Config, dir: Option<TempDir>) -> Self {
        Self {
            command: cargo_noos(&config),
            program: None,
            envs: Vec::new(),
            cwd: None,
            config,
            dir,
        }
    }

    #[cfg(windows)]
    pub fn program(&mut self, program: impl Into<PathBuf>) -> &mut Self {
        self.program = Some(program.into());
        self.reset_args()
    }

    pub fn env(&mut self, key: impl AsRef<OsStr>, value: impl AsRef<OsStr>) -> &mut Self {
        let (key, value) = (key.as_ref().to_owned(), value.as_ref().to_owned());
        self.command.env(&key, &value);
        self.envs.push((key, Some(value)));
        self
    }

    #[cfg(windows)]
    pub fn env_remove(&mut self, key: impl AsRef<OsStr>) -> &mut Self {
        let key = key.as_ref().to_owned();
        self.command.env_remove(&key);
        self.envs.push((key, None));
        self
    }

    pub fn current_dir(&mut self, dir: impl Into<PathBuf>) -> &mut Self {
        let dir = dir.into();
        self.command.current_dir(&dir);
        self.cwd = Some(dir);
        self
    }

    pub fn arg(&mut self, arg: impl AsRef<OsStr>) -> &mut Self {
        self.command.arg(arg);
        self
    }

    #[cfg(unix)]
    pub fn output_under(&self, wrapper: &[&str]) -> io::Result<Output> {
        let (program, rest) = wrapper.split_first().expect("a wrapper names a program");
        let mut command = StdCommand::new(program);
        command
            .args(rest)
            .arg(self.command.get_program())
            .args(self.command.get_args());
        for (key, value) in self.command.get_envs() {
            if let Some(value) = value {
                command.env(key, value);
            }
        }
        command.stdin(Stdio::null());
        output_showing_node_log(&mut command)
    }

    pub fn args<I, S>(&mut self, args: I) -> &mut Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.command.args(args);
        self
    }

    pub fn reset_args(&mut self) -> &mut Self {
        self.command = match &self.program {
            Some(program) => noos_at(Command::new(program), &self.config),
            None => cargo_noos(&self.config),
        };
        for (key, value) in &self.envs {
            match value {
                Some(value) => self.command.env(key, value),
                None => self.command.env_remove(key),
            };
        }
        if let Some(dir) = &self.cwd {
            self.command.current_dir(dir);
        }
        self
    }

    pub fn assert(&mut self) -> Assert {
        let assert = self.command.assert();
        show_node_log(&assert.get_output().stderr);
        assert
    }

    pub fn output(&mut self) -> io::Result<Output> {
        let output = self.command.output()?;
        show_node_log(&output.stderr);
        Ok(output)
    }

    pub fn spawn(&mut self) -> Running {
        let mut command = self.std_command();
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let mut child = command.spawn().expect("spawn the noos binary");
        let stdout = read_lines(child.stdout.take().expect("piped stdout"), |_| ());
        let stderr = read_lines(child.stderr.take().expect("piped stderr"), show_node_log);

        Running {
            child,
            stdout,
            stderr,
        }
    }

    pub fn std_command(&self) -> StdCommand {
        let mut command = StdCommand::new(self.command.get_program());
        command.args(self.command.get_args());
        if let Some(dir) = &self.cwd {
            command.current_dir(dir);
        }
        for (key, value) in self.command.get_envs() {
            match value {
                Some(value) => command.env(key, value),
                None => command.env_remove(key),
            };
        }
        command
    }

    pub fn config(&self) -> &Config {
        &self.config
    }

    pub fn client(&self) -> Client {
        wait_for_client(&self.config)
    }

    pub fn owning(mut self, dir: TempDir) -> Self {
        self.dir = Some(dir);
        self
    }

    pub fn stop_node(&self) {
        let watch = NodeWatch::open(&self.config);
        let _ = shutdown_node(&self.config);
        if let Some(watch) = watch
            && !runs_in_this_process(&self.config)
        {
            watch.wait_stopped(&self.config);
        }
    }
}

impl Drop for Noos {
    fn drop(&mut self) {
        self.stop_node();

        if let Some(dir) = &self.dir {
            assert!(
                self.config.data_dir.starts_with(dir.path()),
                "{} is not inside the directory {} this run owns",
                self.config.data_dir.display(),
                dir.path().display(),
            );
        }
    }
}

fn cargo_noos(config: &Config) -> Command {
    noos_at(assert_cmd::cargo::cargo_bin_cmd!("noos"), config)
}

fn noos_at(mut command: Command, config: &Config) -> Command {
    command
        .env(ENV_HOME, &config.data_dir)
        .env(ENV_NETWORK, "local")
        .env_remove(ENV_DNS_ADDRESS);

    command
}

#[derive(Debug)]
pub struct Running {
    child: Child,
    stdout: Lines,
    stderr: Lines,
}

impl Running {
    #[cfg(unix)]
    pub fn signal(&self, name: &str) {
        signal(self.child.id(), name);
    }

    pub fn try_wait(&mut self) -> Option<ExitStatus> {
        self.child.try_wait().expect("poll the noos binary")
    }

    #[cfg(windows)]
    pub fn kill(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }

    pub fn wait(&mut self) -> ExitStatus {
        self.child.wait().expect("wait for the noos binary")
    }

    pub fn stdout_line(&mut self) -> String {
        self.stdout.next_line()
    }

    pub fn stderr_line(&mut self) -> String {
        self.stderr.next_line()
    }

    pub fn stdout_text(&mut self) -> String {
        self.stdout.rest()
    }

    pub fn stderr_text(&mut self) -> String {
        self.stderr.rest()
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[derive(Debug)]
struct Lines {
    lines: mpsc::Receiver<Option<String>>,
}

impl Lines {
    fn next_line(&mut self) -> String {
        let Ok(line) = self.lines.recv_timeout(LINE_TIMEOUT) else {
            panic!("the command printed nothing within {LINE_TIMEOUT:?}");
        };
        let line = line.expect("the command closed its output without printing a line");

        line.trim_end_matches(['\r', '\n']).to_owned()
    }

    fn rest(&mut self) -> String {
        let mut text = String::new();
        loop {
            match self.lines.recv_timeout(LINE_TIMEOUT) {
                Ok(Some(line)) => text.push_str(&line),
                Ok(None) | Err(_) => return text,
            }
        }
    }
}

fn read_lines<S: Read + Send + 'static>(stream: S, inspect: fn(&[u8])) -> Lines {
    let (tx, rx) = mpsc::channel();

    thread::spawn(move || {
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => (),
            }

            inspect(line.as_bytes());

            if tx.send(Some(line.clone())).is_err() {
                break;
            }
        }
        let _ = tx.send(None);
    });

    Lines { lines: rx }
}

const FAILED_TO_START: &str = "noos: the node failed to start; see ";

pub fn show_node_log(stderr: &[u8]) {
    for line in String::from_utf8_lossy(stderr).lines() {
        if let Some(report) = node_log_report(line) {
            eprintln!("{report}");
        }
    }
}

pub fn output_showing_node_log(command: &mut StdCommand) -> io::Result<Output> {
    let output = command.output()?;
    show_node_log(&output.stderr);
    Ok(output)
}

pub struct StderrFile {
    path: PathBuf,
    _dir: TempDir,
}

impl StderrFile {
    pub fn new() -> Self {
        let dir = tempfile::tempdir().expect("a temp folder for a command's stderr");
        let path = dir.path().join("stderr.txt");
        std::fs::write(&path, "").expect("create the stderr file");
        Self { path, _dir: dir }
    }

    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn stdio(&self) -> Stdio {
        std::fs::OpenOptions::new()
            .append(true)
            .open(&self.path)
            .expect("open the stderr file")
            .into()
    }
}

impl Drop for StderrFile {
    fn drop(&mut self) {
        let deadline = Instant::now() + READY_TIMEOUT;
        loop {
            let stderr = std::fs::read(&self.path).unwrap_or_default();
            let named = String::from_utf8_lossy(&stderr).contains(FAILED_TO_START);
            if named || !thread::panicking() || Instant::now() >= deadline {
                show_node_log(&stderr);
                return;
            }
            thread::sleep(POLL);
        }
    }
}

fn node_log_report(line: &str) -> Option<String> {
    let path = line.trim_end_matches('\r').strip_prefix(FAILED_TO_START)?;
    let heading = format!("noos failed to start a node; its log at {path}");

    Some(match std::fs::read(path) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => format!("{heading} is missing"),
        Err(err) => format!("{heading} can't be read: {err}"),
        Ok(log) if log.is_empty() => format!("{heading} is empty"),
        Ok(log) => {
            let log = String::from_utf8_lossy(&log);
            format!("{heading} reads:\n{}", log.trim_end_matches(['\r', '\n']))
        }
    })
}

fn test_config(root: &Path) -> Config {
    Config {
        network: NetworkMode::LocalOnly,
        ..Config::new(root.join("noos"))
    }
}

pub fn block_on<F: Future>(future: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build a test runtime")
        .block_on(future)
}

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

pub fn node_id(config: &Config) -> NodeId {
    wait_for_client(config).node_id()
}

pub fn data_dir_is_taken(config: &Config) -> bool {
    block_on(async {
        match Node::spawn(config.clone()).await {
            Ok(node) => {
                node.shutdown().await.expect("give the data dir back");
                false
            }
            Err(NodeError::AlreadyRunning { .. }) => true,
            Err(err) => panic!(
                "spawning a node in {} failed: {err}",
                config.data_dir.display()
            ),
        }
    })
}

pub fn shutdown_node(config: &Config) -> Result<(), NodeError> {
    block_on(async {
        let mut client = Client::connect(config).await?;
        client.shutdown().await
    })
}

pub fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + READY_TIMEOUT;
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(POLL);
    }
}

#[cfg(target_os = "linux")]
#[derive(Debug)]
pub struct NodeProcess {
    pub pid: u32,
    pub args: Vec<String>,
}

#[cfg(target_os = "linux")]
pub fn node_processes(config: &Config) -> Vec<NodeProcess> {
    let home = format!("{ENV_HOME}={}", config.data_dir.display());
    let mut found = Vec::new();

    for entry in std::fs::read_dir("/proc").expect("read /proc") {
        let Ok(entry) = entry else { continue };
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse().ok())
        else {
            continue;
        };
        let Ok(environ) = std::fs::read(entry.path().join("environ")) else {
            continue;
        };
        if !environ
            .split(|byte| *byte == 0)
            .any(|var| var == home.as_bytes())
        {
            continue;
        }
        let Ok(cmdline) = std::fs::read(entry.path().join("cmdline")) else {
            continue;
        };
        let args = cmdline
            .split(|byte| *byte == 0)
            .filter(|arg| !arg.is_empty())
            .map(|arg| String::from_utf8_lossy(arg).into_owned())
            .collect();

        found.push(NodeProcess { pid, args });
    }

    found
}

#[derive(Debug)]
pub struct NodeWatch(std::fs::File);

impl NodeWatch {
    pub fn of(config: &Config) -> Self {
        Self::open(config)
            .unwrap_or_else(|| panic!("no node lock in {}", config.data_dir.display()))
    }

    fn open(config: &Config) -> Option<Self> {
        std::fs::File::open(config.lock_path()).ok().map(Self)
    }

    fn wait_stopped(&self, config: &Config) {
        let deadline = Instant::now() + READY_TIMEOUT;
        while self.running() {
            if Instant::now() >= deadline {
                assert!(
                    thread::panicking(),
                    "the node in {} still runs {READY_TIMEOUT:?} after its shutdown",
                    config.data_dir.display(),
                );
                return;
            }
            thread::sleep(POLL);
        }
    }

    pub fn running(&self) -> bool {
        match self.0.try_lock() {
            Ok(()) => {
                self.0.unlock().expect("unlock the node lock");
                false
            }
            Err(std::fs::TryLockError::WouldBlock) => true,
            Err(std::fs::TryLockError::Error(err)) => panic!("try the node lock: {err}"),
        }
    }
}

static NODES_IN_THIS_PROCESS: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());

fn in_this_process() -> std::sync::MutexGuard<'static, Vec<PathBuf>> {
    NODES_IN_THIS_PROCESS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn runs_in_this_process(config: &Config) -> bool {
    in_this_process().contains(&config.data_dir)
}

pub fn node_running(config: &Config) -> bool {
    block_on(Client::connect(config)).is_ok()
}

#[cfg(unix)]
pub fn signal(pid: u32, name: &str) {
    let status = StdCommand::new("kill")
        .args([format!("-{name}"), pid.to_string()])
        .status()
        .expect("run `kill` to signal a test process");

    assert!(status.success(), "`kill -{name} {pid}` failed");
}

#[cfg(unix)]
pub fn output_in_new_session(run: &Noos) -> (u32, Output) {
    let mut output = run
        .output_under(&[env!("CARGO_BIN_EXE_noos-test-session")])
        .expect("run noos-test-session");
    let stdout = String::from_utf8(std::mem::take(&mut output.stdout)).expect("UTF-8 stdout");
    let (session, rest) = stdout
        .split_once('\n')
        .unwrap_or_else(|| panic!("no session ID in {stdout:?}: {output:?}"));
    let session = session.parse().expect("a session ID");
    output.stdout = rest.as_bytes().to_vec();
    (session, output)
}

#[cfg(unix)]
pub fn signal_session(session: u32, signal: rustix::process::Signal) {
    use rustix::process::{Pid, kill_process};

    let output = StdCommand::new("ps")
        .args(["-A", "-o", "pid="])
        .output()
        .expect("run `ps` to list processes");
    assert!(
        output.status.success(),
        "`ps -A -o pid=` failed: {output:?}"
    );

    for pid in String::from_utf8_lossy(&output.stdout)
        .split_whitespace()
        .filter_map(|pid| pid.parse::<u32>().ok())
    {
        if session_of(pid) == Some(session)
            && let Some(pid) = Pid::from_raw(pid.try_into().expect("a process ID"))
        {
            let _ = kill_process(pid, signal);
        }
    }
}

#[cfg(target_os = "linux")]
fn session_of(pid: u32) -> Option<u32> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let (_, fields) = stat.rsplit_once(')')?;
    fields.split_whitespace().nth(3)?.parse().ok()
}

#[cfg(all(unix, not(target_os = "linux")))]
fn session_of(pid: u32) -> Option<u32> {
    use rustix::process::{Pid, getsid};

    let pid = Pid::from_raw(pid.try_into().ok()?)?;
    let session = getsid(Some(pid)).ok()?;
    u32::try_from(session.as_raw_nonzero().get()).ok()
}

pub fn section_lines<'a>(help: &'a str, header: &str) -> impl Iterator<Item = &'a str> {
    help.lines()
        .skip_while(move |line| *line != header)
        .skip(1)
        .take_while(|line| line.trim().is_empty() || line.starts_with(' '))
}

pub fn top_level_help() -> String {
    let output = noos().arg("--help").output().expect("run the noos binary");
    assert!(output.status.success());
    String::from_utf8(output.stdout).expect("UTF-8 help")
}

pub fn command_names(help: &str) -> Vec<String> {
    help_section(help, "Commands:")
        .into_iter()
        .map(|(name, _)| name)
        .filter(|name| name != "help")
        .collect()
}

#[track_caller]
pub fn assert_listed_between(help: &str, row: &str, (before, after): (&str, &str)) {
    assert!(
        help.lines().any(|line| line == row),
        "`noos --help` lists {row:?} aligned with the other commands:\n{help}"
    );
    let name = row.split_whitespace().next().expect("a command name");
    let names = command_names(help);
    let at = names
        .iter()
        .position(|listed| listed == name)
        .unwrap_or_else(|| panic!("{name} is listed: {names:?}"));
    assert_eq!(
        (names[at - 1].as_str(), names[at + 1].as_str()),
        (before, after),
        "between {before} and {after}: {names:?}"
    );
}

pub fn help_section(help: &str, header: &str) -> Vec<(String, String)> {
    let mut rows: Vec<(String, String)> = Vec::new();

    for line in section_lines(help, header).filter(|line| !line.trim().is_empty()) {
        let starts_a_row = line.starts_with("  ") && !line.starts_with("    ");

        if starts_a_row {
            let (name, description) = line.trim().split_once("  ").unwrap_or((line.trim(), ""));
            rows.push((name.to_owned(), description.trim().to_owned()));
        } else if let Some((_, description)) = rows.last_mut() {
            let more = line.trim();
            if description.is_empty() {
                description.push_str(more);
            } else {
                description.push(' ');
                description.push_str(more);
            }
        }
    }

    rows
}

pub fn live_args(spec: &Spec, inviter: &Inviter) -> Vec<String> {
    if spec.needs(Need::Invite) {
        return vec![inviter.invite().to_string()];
    }

    if spec.needs(Need::Runs) {
        return vec![
            inviter.id().to_string(),
            "--".to_owned(),
            test_run_program().display().to_string(),
            "exit".to_owned(),
            "0".to_owned(),
        ];
    }

    if spec.needs(Need::Member) {
        return vec![inviter.id().to_string()];
    }

    spec.sample_args
        .iter()
        .map(std::string::ToString::to_string)
        .collect()
}

pub fn run(noos: &mut Noos, args: &[&str]) -> std::process::Output {
    noos.reset_args()
        .args(args)
        .output()
        .expect("run the noos binary")
}

#[track_caller]
pub fn stdout_of(noos: &mut Noos, args: &[&str]) -> String {
    crate::support::outputs::quiet_success(run(noos, args), args)
}

#[track_caller]
pub fn quiet(noos: &mut Noos, args: &[&str]) {
    assert_eq!(
        stdout_of(noos, args),
        "",
        "`noos {}` printed",
        args.join(" ")
    );
}

#[track_caller]
pub fn fails_with(noos: &mut Noos, args: &[&str], stderr: &str) {
    fails_with_code(noos, args, 1, stderr);
}

#[track_caller]
pub fn fails_with_code(noos: &mut Noos, args: &[&str], code: i32, stderr: &str) {
    crate::support::outputs::assert_failed_with(&run(noos, args), args, code, stderr);
}

pub fn listing_of<T: std::fmt::Display>(entries: &[(&str, T)]) -> String {
    use std::fmt::Write as _;
    let width = entries
        .iter()
        .map(|(name, _)| name.len())
        .max()
        .unwrap_or(0)
        + 2;
    entries
        .iter()
        .fold(String::new(), |mut text, (name, shown)| {
            let _ = writeln!(text, "{name:width$}{shown}");
            text
        })
}

#[track_caller]
pub fn assert_errno<T: std::fmt::Debug>(
    request: Result<T, crate::ninep::Error>,
    errno: u32,
    what: &str,
) {
    match request {
        Err(crate::ninep::Error::Errno(got)) => assert_eq!(got, errno, "{what}"),
        other => panic!("{what}: expected errno {errno}, got {other:?}"),
    }
}

#[cfg(unix)]
pub fn tree(config: &noos_node::Config) -> crate::ninep::Client {
    crate::ninep::Client::connect(&config.tree_path())
        .unwrap_or_else(|err| panic!("no tree served on {}: {err}", config.tree_path().display()))
}

pub const TREE_ROOT: [&str; 6] = ["network", "nodes", "resources", "run", "self", "version"];

pub fn assert_tree_root(client: &mut crate::ninep::Client, this: NodeId) {
    assert_eq!(client.list("").unwrap(), TREE_ROOT);
    assert_eq!(client.read_text("version").unwrap(), "noos-9p-v0\n");
    assert_eq!(client.read_text("self").unwrap(), format!("{this}\n"));
}

#[cfg(unix)]
pub fn seeded_with_a_stranger() -> (NodeId, TempDir) {
    let stranger: NodeId = STRANGER_HEX.parse().expect("a valid node id");
    let home = tempfile::tempdir().expect("temp NOOS_HOME");
    seed_network(&home, &[iroh::EndpointAddr::new(stranger.into())]);
    (stranger, home)
}

pub fn same_dir(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

pub fn started_node() -> (TempDir, Noos, NodeId) {
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut run = Noos::in_dir(&dir);
    run.arg("start").assert().success();
    let id = node_id(run.config());
    (dir, run, id)
}

pub fn one_home_twice() -> (TempDir, Noos, Noos) {
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let one = Noos::in_dir(&dir);
    let two = Noos::in_dir(&dir);
    (dir, one, two)
}

pub fn output_with_stdin(noos: &Noos, input: Vec<u8>) -> Output {
    let mut child = noos
        .std_command()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start noos");
    let mut stdin = child.stdin.take().expect("piped stdin");
    let writer = std::thread::spawn(move || {
        stdin.write_all(&input).expect("write stdin");
    });
    let output = child.wait_with_output().expect("wait for noos");
    writer.join().expect("the writer finished");
    output
}

pub fn lines_ran_in<'a>(stdout: &'a str, count: usize, dir: &Path) -> Vec<&'a str> {
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), count, "{stdout}");
    assert!(
        same_dir(Path::new(lines[0]), dir),
        "ran in {}, not {}",
        lines[0],
        dir.display()
    );
    lines
}

pub fn run_to_exit(noos: &mut Noos, args: &[&str]) -> (Option<i32>, String, String) {
    let mut running = noos.reset_args().args(args).spawn();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    let status = loop {
        if let Some(status) = running.try_wait() {
            break status;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "`noos {}` is still running",
            args.join(" ")
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    };
    (status.code(), running.stdout_text(), running.stderr_text())
}

#[track_caller]
pub fn refuses_to_start(
    home: &TempDir,
    noos: &mut Noos,
    every: &[&[&str]],
    value: &str,
    invalid: &str,
) {
    for args in every {
        let (code, stdout, stderr) = run_to_exit(noos, args);
        assert_eq!(stderr, invalid, "`noos {}` with {value:?}", args.join(" "));
        assert_eq!(code, Some(1), "{value:?}");
        assert_eq!(stdout, "", "{value:?}");
        assert!(!node_running(noos.config()), "a node started on {value:?}");
    }

    let mut plain = Noos::in_dir(home);
    assert_eq!(stdout_of(&mut plain, &["status"]), "not running\n");
}

#[track_caller]
pub fn refused_before_starting(run: &mut Noos, args: &[&str], code: i32, stderr: &str) {
    fails_with_code(run, args, code, stderr);
    assert_started_nothing(run, args);
}

pub fn assert_invalid_values(cases: &[Vec<&str>], says: &[&str]) {
    use predicates::prelude::PredicateBooleanExt;

    for args in cases {
        let mut run = Noos::new();
        let mut assert = run
            .args(args)
            .assert()
            .code(2)
            .stdout("")
            .stderr(
                predicates::str::contains("error:").and(predicates::str::contains("invalid value")),
            )
            .stderr(predicates::str::contains(
                "For more information, try '--help'.",
            ));
        for text in says {
            assert = assert.stderr(predicates::str::contains(*text));
        }

        assert_started_nothing(&run, args);
    }
}

#[track_caller]
pub fn assert_started_nothing(run: &Noos, args: &[&str]) {
    assert!(
        !node_running(run.config()),
        "`noos {}` started a node",
        args.join(" "),
    );
    assert!(
        !run.config().data_dir.exists(),
        "`noos {}` created {}",
        args.join(" "),
        run.config().data_dir.display(),
    );
}

#[track_caller]
pub fn assert_clap_refuses(output: &std::process::Output, what: &str, starts: &str) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert_eq!(output.status.code(), Some(2), "{what}: {stderr}");
    assert!(
        stderr.starts_with(starts),
        "clap's error for {what}: {stderr}"
    );
    stderr
}

#[cfg(unix)]
pub fn web_socket() -> (TempDir, std::path::PathBuf) {
    let sockets = tempfile::tempdir().expect("a folder for sockets");
    let exposed = sockets.path().join("web.sock");
    (sockets, exposed)
}

pub fn impatient_node(home: &TempDir, inviter: &Inviter) -> (LocalNode, Noos) {
    let node = LocalNode::in_dir_with(home, |config| {
        config.ping_limit = std::time::Duration::from_secs(2);
    });
    node.join(inviter);
    (node, Noos::in_dir(home))
}

pub fn assert_usage_error(output: &std::process::Output, target: &str) {
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "{target}: {stderr}");
    assert!(stderr.starts_with("error: invalid value"), "{stderr}");
}

pub struct NotListed {
    pub member: LocalNode,
    pub run: Noos,
    _member_home: TempDir,
    _home: TempDir,
    _node: LocalNode,
}

impl NotListed {
    pub fn exposing(expose: impl FnOnce(&LocalNode)) -> Self {
        let network = NetworkId::generate();
        let member_home = tempfile::tempdir().expect("the member's NOOS_HOME");
        seed_network_in(&member_home, network, &[]);
        let member = LocalNode::in_dir(&member_home);
        expose(&member);
        let home = tempfile::tempdir().expect("temp NOOS_HOME");
        seed_network_in(&home, network, &[member.addr()]);
        let node = LocalNode::in_dir(&home);
        let run = Noos::in_dir(&home);
        Self {
            member,
            run,
            _member_home: member_home,
            _home: home,
            _node: node,
        }
    }
}

pub struct TwoNodes {
    pub run: Noos,
    pub inviter: Inviter,
}

impl TwoNodes {
    pub fn start() -> Self {
        Self::joining(Inviter::spawn(), joined_node)
    }

    pub fn joining(inviter: Inviter, join: impl FnOnce(&TempDir, &Inviter) -> Noos) -> Self {
        let home = tempfile::tempdir().expect("temp NOOS_HOME");
        let run = join(&home, &inviter).owning(home);
        Self { run, inviter }
    }

    pub fn this(&self) -> NodeId {
        node_id(self.run.config())
    }
}

pub fn joined_node(dir: &TempDir, inviter: &Inviter) -> Noos {
    let mut noos = Noos::in_dir(dir);
    noos.args(["join", &inviter.invite().to_string()])
        .assert()
        .success();

    assert!(
        node_running(noos.config()),
        "`noos join` left no node running in {}",
        noos.config().data_dir.display(),
    );

    noos
}

pub fn exposed_node(dir: &TempDir, name: &str, path: &str) -> Noos {
    let mut noos = Noos::in_dir(dir);
    noos.args(["expose", name, path]).assert().success();

    noos
}

#[derive(Debug)]
pub struct LocalNode {
    dir: Option<TempDir>,
    config: Config,
    runtime: tokio::runtime::Runtime,
    node: Option<Node>,
}

impl LocalNode {
    pub fn spawn() -> Self {
        let dir = tempfile::tempdir().expect("temp NOOS_HOME for a node");

        Self::start(test_config(dir.path()), Some(dir))
    }

    pub fn in_dir(dir: &TempDir) -> Self {
        Self::start(test_config(dir.path()), None)
    }

    pub fn in_dir_with(dir: &TempDir, change: impl FnOnce(&mut Config)) -> Self {
        let mut config = test_config(dir.path());
        change(&mut config);

        Self::start(config, None)
    }

    pub fn join(&self, inviter: &Inviter) {
        let invite = inviter.invite();

        self.with_client(async |client: &mut Client| {
            client.join(&invite).await.expect("join the inviter");
        });
    }

    #[cfg(unix)]
    pub fn expose(&self, name: &str, path: &Path) {
        let name: noos_node::SocketName = name.parse().expect("a valid name");

        self.with_client(async |client: &mut Client| {
            client.expose(&name, path).await.expect("expose a socket");
        });
    }

    pub fn expose_tcp(&self, name: &str, address: &str) {
        let name: noos_node::SocketName = name.parse().expect("a valid name");
        let address: noos_node::TcpAddress = address.parse().expect("a TCP address");

        self.with_client(async |client: &mut Client| {
            client
                .expose_tcp(&name, &address)
                .await
                .expect("expose a TCP address");
        });
    }

    pub fn unexpose(&self, name: &str) {
        let name: noos_node::SocketName = name.parse().expect("a valid name");

        self.with_client(async |client: &mut Client| {
            client.unexpose(&name).await.expect("unexpose a socket");
        });
    }

    pub fn accept_runs(&self, node: NodeId) {
        self.with_client(async |client: &mut Client| {
            client
                .accept_runs_add(node)
                .await
                .expect("let a member run commands");
        });
    }

    pub fn services(&self) -> Vec<noos_node::Service> {
        self.with_client(async |client: &mut Client| {
            client.services().await.expect("list the services")
        })
    }

    pub fn set_name(&self, name: Option<&str>) {
        let name: Option<noos_node::NodeName> =
            name.map(|name| name.parse().expect("a valid name"));

        self.with_client(async |client: &mut Client| {
            client
                .set_name(name.as_ref())
                .await
                .expect("set the node's name");
        });
    }

    pub fn names(&self) -> Vec<(NodeId, String)> {
        self.with_client(async |client: &mut Client| {
            client
                .names()
                .await
                .expect("list the names")
                .into_iter()
                .map(|named| (named.node, named.name.as_str().to_owned()))
                .collect()
        })
    }

    pub fn set_network_name(&self, name: Option<&str>) {
        let name: Option<noos_node::NetworkName> =
            name.map(|name| name.parse().expect("a valid network name"));

        self.with_client(async |client: &mut Client| {
            client
                .set_network_name(name.as_ref())
                .await
                .expect("set the network's name");
        });
    }

    pub fn network_name(&self) -> Option<String> {
        self.with_client(async |client: &mut Client| {
            client
                .network_name()
                .await
                .expect("the network's name")
                .map(|name| name.as_str().to_owned())
        })
    }

    pub fn leave(&self) {
        self.with_client(async |client: &mut Client| {
            client.leave().await.expect("leave the network");
        });
    }

    fn start(config: Config, dir: Option<TempDir>) -> Self {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("start a runtime for a node");
        let node = runtime
            .block_on(Node::spawn(config.clone()))
            .expect("start a node");
        in_this_process().push(config.data_dir.clone());

        Self {
            dir,
            config,
            runtime,
            node: Some(node),
        }
    }

    pub fn block_on<F: Future>(&self, future: F) -> F::Output {
        self.runtime.block_on(future)
    }

    pub fn join_with_code(&self, code: &str) {
        self.with_client(async |client: &mut Client| {
            client
                .join(&code.trim_end().parse().expect("an invite"))
                .await
                .expect("the old member joins");
        });
    }

    pub fn with_client<T>(&self, ask: impl AsyncFnOnce(&mut Client) -> T) -> T {
        self.block_on(async {
            let mut client = Client::connect(&self.config)
                .await
                .expect("connect to the node");
            ask(&mut client).await
        })
    }

    pub fn config(&self) -> &Config {
        &self.config
    }

    pub fn id(&self) -> NodeId {
        self.running().id()
    }

    pub fn addr(&self) -> EndpointAddr {
        self.running().addr()
    }

    fn running(&self) -> &Node {
        self.node.as_ref().expect("the node is running")
    }
}

impl Drop for LocalNode {
    fn drop(&mut self) {
        if let Some(node) = self.node.take() {
            self.runtime
                .block_on(node.shutdown())
                .expect("stop the node");
            let mut nodes = in_this_process();
            if let Some(at) = nodes.iter().position(|dir| *dir == self.config.data_dir) {
                nodes.swap_remove(at);
            }
        }

        if let Some(dir) = &self.dir {
            assert!(
                self.config.data_dir.starts_with(dir.path()),
                "{} is not inside the directory {} this node owns",
                self.config.data_dir.display(),
                dir.path().display(),
            );
        }
    }
}

#[derive(Debug)]
pub struct Inviter(LocalNode);

impl Inviter {
    pub fn spawn() -> Self {
        Self(LocalNode::spawn())
    }

    pub fn spawn_with(change: impl FnOnce(&mut Config)) -> Self {
        let dir = tempfile::tempdir().expect("temp NOOS_HOME for a node");
        let mut config = test_config(dir.path());
        change(&mut config);

        Self(LocalNode::start(config, Some(dir)))
    }

    pub fn id(&self) -> NodeId {
        self.0.id()
    }

    pub fn node(&self) -> &LocalNode {
        &self.0
    }

    pub fn addr(&self) -> EndpointAddr {
        self.0.addr()
    }

    pub fn config(&self) -> &Config {
        self.0.config()
    }

    #[cfg(target_os = "linux")]
    pub fn join(&self, inviter: &Inviter) {
        self.0.join(inviter);
    }

    pub fn invite(&self) -> Invite {
        let config = self.config();

        self.0.block_on(async {
            let mut client = Client::connect(config)
                .await
                .expect("connect to the inviting node");
            client.invite().await.expect("issue an invite")
        })
    }
}

pub fn sample_code_with_addr(hex: &str, port: u16) -> String {
    let id: NodeId = hex.parse().expect("a valid node id");
    let addr = EndpointAddr::from_parts(
        id.into(),
        [iroh::TransportAddr::Ip(([127, 0, 0, 1], port).into())],
    );

    Invite::new(addr, test_secret()).to_string()
}

pub fn test_secret() -> [u8; Invite::SECRET_LEN] {
    std::array::from_fn(|i| u8::try_from(i).expect("32 bytes"))
}

pub fn seed_network(dir: &TempDir, members: &[EndpointAddr]) -> NetworkId {
    seed_network_in(dir, NetworkId::generate(), members)
}

pub fn seed_network_in(dir: &TempDir, network: NetworkId, members: &[EndpointAddr]) -> NetworkId {
    let config = test_config(dir.path());
    config
        .create_data_dir()
        .expect("create the data directory to write a record into");

    let nodes: Vec<serde_json::Value> = members
        .iter()
        .map(|addr| {
            serde_json::json!({
                "id": addr.id,
                "addr": { "stamp": 1, "addrs": addr.addrs },
                "change": { "status": "joined", "stamp": 1, "by": addr.id },
            })
        })
        .collect();
    let record = serde_json::json!({
        "version": 2,
        "counter": 1,
        "network": network.to_string(),
        "nodes": nodes,
    })
    .to_string();

    std::fs::write(config.network_path(), record).expect("write the network record");

    network
}

#[derive(Debug)]
pub struct SilentMember {
    runtime: tokio::runtime::Runtime,
    peer: Option<crate::peer::Peer>,
}

impl SilentMember {
    pub fn spawn() -> Self {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("start a runtime for a silent member");
        let peer = runtime.block_on(crate::peer::Peer::bind_member(AnswersNothing));

        Self {
            runtime,
            peer: Some(peer),
        }
    }

    fn peer(&self) -> &crate::peer::Peer {
        self.peer.as_ref().expect("a member until it is dropped")
    }

    pub fn id(&self) -> NodeId {
        self.peer().id()
    }

    pub fn addr(&self) -> EndpointAddr {
        self.peer().addr()
    }
}

impl Drop for SilentMember {
    fn drop(&mut self) {
        if let Some(peer) = self.peer.take() {
            self.runtime.block_on(peer.close());
        }
    }
}

#[derive(Debug, Clone)]
struct AnswersNothing;

impl ProtocolHandler for AnswersNothing {
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        let _streams = connection
            .accept_bi()
            .await
            .map_err(AcceptError::from_err)?;
        connection.close(0u32.into(), b"nothing to say");

        Ok(())
    }
}

pub fn network(config: &Config) -> Network {
    let deadline = Instant::now() + READY_TIMEOUT;
    loop {
        let answer = block_on(async {
            let mut client = Client::connect(config).await?;
            client.network().await
        });

        match answer {
            Ok(network) => return network,
            Err(err) if Instant::now() >= deadline => {
                panic!("no network from {}: {err}", config.socket_path.display());
            }
            Err(_) => std::thread::sleep(POLL),
        }
    }
}

pub fn listed(network: &Network) -> Vec<NodeId> {
    network
        .members
        .iter()
        .map(|member| member.node)
        .collect::<Vec<_>>()
}

#[test]
fn sample_invites_parse() {
    let sample: Invite = SAMPLE_INVITE
        .parse()
        .expect("`noos join` sample arguments must be a real invite code");

    assert_eq!(
        sample.node_id(),
        STRANGER_HEX.parse().expect("a valid stranger"),
        "the sample code should invite a node no test runs",
    );
    assert_eq!(
        sample.secret(),
        &test_secret(),
        "the sample code should be the one `test_secret` describes",
    );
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

const DNS_WAIT: Duration = Duration::from_secs(10);

const DNS_PROBE: Duration = Duration::from_millis(250);

const DNS_A: u16 = 1;

const DNS_IN: u16 = 1;

const DNS_NOERROR: u16 = 0;
const DNS_NXDOMAIN: u16 = 3;
const DNS_REFUSED: u16 = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DnsTransport {
    Udp,
    Tcp,
}

const DNS_BOTH: [DnsTransport; 2] = [DnsTransport::Udp, DnsTransport::Tcp];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DnsAnswer {
    rcode: u16,
    address: Option<Ipv4Addr>,
}

fn is_a_record(answer: DnsAnswer) -> bool {
    answer.rcode == DNS_NOERROR && answer.address.is_some()
}

fn is_nx_domain(answer: DnsAnswer) -> bool {
    answer.rcode == DNS_NXDOMAIN && answer.address.is_none()
}

fn dns_query(name: &str, qtype: u16, id: u16) -> Vec<u8> {
    let mut bytes = vec![
        (id >> 8) as u8,
        (id & 0xff) as u8,
        0x01,
        0x00,
        0x00,
        0x01,
        0x00,
        0x00,
        0x00,
        0x00,
        0x00,
        0x00,
    ];
    for label in name.split('.') {
        if label.is_empty() {
            continue;
        }
        bytes.push(u8::try_from(label.len()).expect("a length that fits"));
        bytes.extend_from_slice(label.as_bytes());
    }
    bytes.push(0);
    bytes.extend_from_slice(&qtype.to_be_bytes());
    bytes.extend_from_slice(&DNS_IN.to_be_bytes());
    bytes
}

fn dns_skip_name(bytes: &[u8], at: &mut usize) -> Result<(), String> {
    loop {
        let len = *bytes
            .get(*at)
            .ok_or_else(|| "a name that runs past the message".to_owned())?
            as usize;
        *at += 1;
        if len == 0 {
            return Ok(());
        }
        if len & 0xc0 != 0 {
            return Err("a compression pointer".to_owned());
        }
        if *at + len > bytes.len() {
            return Err("a name that runs past the message".to_owned());
        }
        *at += len;
    }
}

fn dns_decode(bytes: &[u8]) -> Result<DnsAnswer, String> {
    if bytes.len() < 12 {
        return Err("an answer shorter than a header".to_owned());
    }
    let rcode = u16::from_be_bytes([bytes[2], bytes[3]]) & 0x0f;
    let answers = u16::from_be_bytes([bytes[6], bytes[7]]);
    let mut at = 12;
    dns_skip_name(bytes, &mut at)?;
    at += 4;
    let mut address = None;
    for _ in 0..answers {
        dns_skip_name(bytes, &mut at)?;
        let head = bytes
            .get(at..at + 10)
            .ok_or_else(|| "an answer record that runs past the message".to_owned())?;
        let rtype = u16::from_be_bytes([head[0], head[1]]);
        let rdlen = u16::from_be_bytes([head[8], head[9]]) as usize;
        let data = bytes
            .get(at + 10..at + 10 + rdlen)
            .ok_or_else(|| "an answer record that runs past the message".to_owned())?;
        if rtype == DNS_A && rdlen == 4 {
            address = Some(Ipv4Addr::new(data[0], data[1], data[2], data[3]));
        }
        at += 10 + rdlen;
    }
    Ok(DnsAnswer { rcode, address })
}

fn dns_probe(
    transport: DnsTransport,
    server: SocketAddr,
    name: &str,
    qtype: u16,
    id: u16,
    timeout: Duration,
) -> Result<DnsAnswer, String> {
    let bytes = dns_query(name, qtype, id);
    let answer = match transport {
        DnsTransport::Udp => udp_exchange(server, &bytes, timeout)?,
        DnsTransport::Tcp => tcp_exchange(server, &bytes, timeout)?,
    };
    dns_decode(&answer).map_err(|err| format!("an answer that isn't a DNS message: {err}"))
}

pub fn udp_exchange(
    server: SocketAddr,
    bytes: &[u8],
    timeout: Duration,
) -> Result<Vec<u8>, String> {
    let local: SocketAddr = if server.is_ipv4() {
        SocketAddr::from(([127, 0, 0, 1], 0))
    } else {
        SocketAddr::from((std::net::Ipv6Addr::LOCALHOST, 0))
    };
    let socket = UdpSocket::bind(local).map_err(|err| format!("bind {local}: {err}"))?;
    socket
        .connect(server)
        .map_err(|err| format!("connect to {server}: {err}"))?;
    socket
        .set_read_timeout(Some(timeout))
        .expect("a read timeout");
    socket
        .set_write_timeout(Some(timeout))
        .expect("a write timeout");
    socket
        .send(bytes)
        .map_err(|err| format!("send to {server}: {err}"))?;
    let mut buffer = vec![0; 65_535];
    let len = socket
        .recv(&mut buffer)
        .map_err(|err| format!("no answer from {server} over UDP: {err}"))?;
    buffer.truncate(len);
    Ok(buffer)
}

pub fn tcp_exchange(
    server: SocketAddr,
    bytes: &[u8],
    timeout: Duration,
) -> Result<Vec<u8>, String> {
    let mut stream = TcpStream::connect_timeout(&server, timeout)
        .map_err(|err| format!("connect to {server}: {err}"))?;
    stream
        .set_read_timeout(Some(timeout))
        .expect("a read timeout");
    stream
        .set_write_timeout(Some(timeout))
        .expect("a write timeout");
    let mut framed = u16::try_from(bytes.len())
        .expect("a length that fits")
        .to_be_bytes()
        .to_vec();
    framed.extend_from_slice(bytes);
    stream
        .write_all(&framed)
        .map_err(|err| format!("send to {server}: {err}"))?;
    let mut len = [0; 2];
    stream
        .read_exact(&mut len)
        .map_err(|err| format!("no answer from {server} over TCP: {err}"))?;
    let mut buffer = vec![0; u16::from_be_bytes(len) as usize];
    stream
        .read_exact(&mut buffer)
        .map_err(|err| format!("a short answer from {server} over TCP: {err}"))?;
    Ok(buffer)
}

#[track_caller]
fn assert_refused_on(stream: &mut TcpStream, id: u16, what: &str) {
    let query = dns_query("example.com", DNS_A, id);
    let mut framed = u16::try_from(query.len())
        .expect("a length that fits")
        .to_be_bytes()
        .to_vec();
    framed.extend_from_slice(&query);
    stream
        .write_all(&framed)
        .expect("the query goes on the connection");
    let mut len = [0; 2];
    stream.read_exact(&mut len).expect("an answer to the query");
    let mut buffer = vec![0; u16::from_be_bytes(len) as usize];
    stream.read_exact(&mut buffer).expect("a whole answer");
    assert_eq!(
        dns_decode(&buffer).expect("an answer").rcode,
        DNS_REFUSED,
        "{what}"
    );
}

#[track_caller]
fn dns_until(
    what: &str,
    deadline: Instant,
    server: SocketAddr,
    transports: &[DnsTransport],
    name: &str,
    qtype: u16,
    want: impl Fn(DnsAnswer) -> bool,
) -> Vec<DnsAnswer> {
    let mut last = String::from("no answer yet");
    loop {
        let now = Instant::now();
        assert!(now < deadline, "within {DNS_WAIT:?}: {what}: {last}");
        let timeout = DNS_PROBE.min(deadline.saturating_duration_since(now));
        let mut answers = Vec::with_capacity(transports.len());
        let mut satisfied = true;
        for &transport in transports {
            match dns_probe(transport, server, name, qtype, 0x1234, timeout) {
                Ok(answer) if want(answer) => answers.push(answer),
                Ok(answer) => {
                    satisfied = false;
                    last = format!("{transport:?} answered {answer:?}");
                }
                Err(err) => {
                    satisfied = false;
                    last = err;
                }
            }
        }
        if satisfied {
            return answers;
        }
        thread::sleep(POLL);
    }
}

fn dns_command(run: &mut Noos, args: &[&str]) -> String {
    let output = run
        .reset_args()
        .args(args)
        .output()
        .expect("run the noos binary");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "`noos {}` failed: {stderr}",
        args.join(" ")
    );
    String::from_utf8(output.stdout).expect("UTF-8 output")
}

fn dns_shown(run: &mut Noos, name: &str) -> (Ipv4Addr, u16) {
    let line = dns_command(run, &["dns"])
        .lines()
        .find(|line| line.starts_with(name))
        .unwrap_or_else(|| panic!("`noos dns` lists no {name:?}"))
        .to_owned();
    let mut fields = line.split_whitespace();
    assert_eq!(fields.next(), Some(name), "the line starts with the name");
    let address_port = fields.next().expect("an address and port");
    let (host, port) = address_port.rsplit_once(':').expect("a port");
    (
        host.parse().expect("an address"),
        port.parse().expect("a port"),
    )
}

struct DnsJoined {
    run: Noos,
    _home: TempDir,
    inviter: Inviter,
    server: SocketAddr,
}

impl DnsJoined {
    fn start() -> Self {
        let inviter = Inviter::spawn();
        let home = tempfile::tempdir().expect("temp NOOS_HOME");
        let mut run = Noos::in_dir(&home);
        let server: SocketAddr = answer_on_a_port_of_its_own(&mut run)
            .parse()
            .expect("an address");
        dns_command(&mut run, &["join", &inviter.invite().to_string()]);
        Self {
            run,
            _home: home,
            inviter,
            server,
        }
    }
}

#[test]
fn dns_off_stops_a_working_connection_at_once() {
    let mut run = Noos::new();
    let server: SocketAddr = answer_on_a_port_of_its_own(&mut run)
        .parse()
        .expect("an address");
    dns_command(&mut run, &["dns", "on"]);

    let deadline = Instant::now() + DNS_WAIT;
    let mut stream = loop {
        if let Ok(stream) = TcpStream::connect_timeout(&server, DNS_PROBE) {
            break stream;
        }
        assert!(Instant::now() < deadline, "the node to listen on {server}");
        thread::sleep(POLL);
    };
    stream
        .set_read_timeout(Some(DNS_WAIT))
        .expect("a read timeout");
    for id in [0x1234, 0x4321] {
        assert_refused_on(&mut stream, id, "example.com is refused while DNS is on");
    }

    dns_command(&mut run, &["dns", "on"]);
    assert_refused_on(
        &mut stream,
        0x9abc,
        "example.com is still refused while DNS is on",
    );

    dns_command(&mut run, &["dns", "off"]);

    stream
        .set_read_timeout(Some(Duration::from_secs(1)))
        .expect("a read timeout");
    let query = dns_query("example.com", DNS_A, 0x5678);
    let mut framed = u16::try_from(query.len())
        .expect("a length that fits")
        .to_be_bytes()
        .to_vec();
    framed.extend_from_slice(&query);
    let _ = stream.write_all(&framed);
    let mut len = [0; 2];
    match stream.read_exact(&mut len) {
        Err(_) => {}
        Ok(()) => panic!("the connection answered after DNS went off"),
    }
}

fn dns_a_until(
    what: &str,
    deadline: Instant,
    server: SocketAddr,
    name: &str,
    want: impl Fn(DnsAnswer) -> bool,
) -> Vec<DnsAnswer> {
    dns_until(what, deadline, server, &DNS_BOTH, name, DNS_A, want)
}

#[test]
fn dns_lookups_follow_changes_without_a_status_command() {
    let mut nodes = DnsJoined::start();
    dns_command(&mut nodes.run, &["net", "name", "reno"]);
    dns_command(&mut nodes.run, &["dns", "on"]);

    dns_command(
        &mut nodes.run,
        &["expose", "web", &crate::services::tcp(free_port())],
    );
    let deadline = Instant::now() + DNS_WAIT;
    let answers = dns_a_until(
        "web.reno.noos to resolve",
        deadline,
        nodes.server,
        "web.reno.noos",
        is_a_record,
    );
    let web = answers[0].address.expect("an A record");
    assert_eq!(
        answers[1].address,
        Some(web),
        "the same address over UDP and TCP"
    );
    assert_eq!(
        dns_shown(&mut nodes.run, "web").0,
        web,
        "the listing shows it"
    );

    nodes.inviter.node().set_network_name(Some("granite"));
    let deadline = Instant::now() + DNS_WAIT;
    let answers = dns_a_until(
        "web.granite.noos to resolve",
        deadline,
        nodes.server,
        "web.granite.noos",
        is_a_record,
    );
    assert_eq!(answers[0].address, Some(web), "the name keeps its address");
    dns_a_until(
        "web.reno.noos to be NXDOMAIN",
        deadline,
        nodes.server,
        "web.reno.noos",
        is_nx_domain,
    );
    assert_eq!(
        dns_shown(&mut nodes.run, "web").0,
        web,
        "the listing shows it"
    );

    let moved = free_port();
    dns_command(
        &mut nodes.run,
        &["expose", "web", &crate::services::tcp(moved)],
    );
    let deadline = Instant::now() + DNS_WAIT;
    let answers = dns_a_until(
        "web.granite.noos to resolve after the port change",
        deadline,
        nodes.server,
        "web.granite.noos",
        is_a_record,
    );
    assert_eq!(answers[0].address, Some(web), "the port leaves the address");
    assert_eq!(
        dns_shown(&mut nodes.run, "web"),
        (web, moved),
        "the listing shows the new port"
    );

    dns_command(&mut nodes.run, &["unexpose", "web"]);
    let deadline = Instant::now() + DNS_WAIT;
    dns_a_until(
        "web.granite.noos to be NXDOMAIN",
        deadline,
        nodes.server,
        "web.granite.noos",
        is_nx_domain,
    );

    let back = free_port();
    dns_command(
        &mut nodes.run,
        &["expose", "web", &crate::services::tcp(back)],
    );
    let deadline = Instant::now() + DNS_WAIT;
    let answers = dns_a_until(
        "web.granite.noos to resolve again",
        deadline,
        nodes.server,
        "web.granite.noos",
        is_a_record,
    );
    assert_eq!(answers[0].address, Some(web), "the name keeps its address");
    assert_eq!(
        dns_shown(&mut nodes.run, "web"),
        (web, back),
        "the listing shows the address and the port"
    );
}

#[test]
fn a_freed_port_is_answered_on_without_a_status_command() {
    let held = hold_dns_port();
    let server = v4(held.port());

    let mut run = Noos::new();
    run.env(ENV_DNS_ADDRESS, server.to_string());
    dns_command(&mut run, &["dns", "on"]);

    let first = dns_command(&mut run, &["dns"])
        .lines()
        .next()
        .unwrap_or("")
        .to_owned();
    assert_eq!(
        first,
        format!("on, not answering on {server}"),
        "the status while the port is held"
    );

    drop(held);
    let deadline = Instant::now() + DNS_WAIT;
    dns_until(
        "the node to answer on the freed port",
        deadline,
        server,
        &DNS_BOTH,
        "example.com",
        DNS_A,
        |answer| answer.rcode == DNS_REFUSED,
    );

    let first = dns_command(&mut run, &["dns"])
        .lines()
        .next()
        .unwrap_or("")
        .to_owned();
    assert_eq!(
        first,
        format!("on, answering on {server}"),
        "the status after the probes"
    );
}
