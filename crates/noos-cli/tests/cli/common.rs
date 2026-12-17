//! Shared helpers and the expected command table.
//!
//! Every subprocess these helpers run gets a `NOOS_HOME` of its own in a temp directory
//! and `NOOS_NETWORK=local`, so no test can touch the node in `~/.local/share/noos` or
//! ask n0's servers anything. It has no `NOOS_DNS_ADDRESS` of the developer's either: a test
//! that wants one sets its own.
//!
//! A [`Noos`] owns that directory and stops whatever node its command started before
//! the directory goes away, including when the test fails on the way out: a test that
//! starts a node leaves no node and no directory behind. A command that fails to start its node
//! names that node's log, which goes with the directory, so [`show_node_log`] shows it first.
//!
//! The node a command talks to is either one a command started itself ([`joined_node`]) or one this
//! process started in the same directory ([`LocalNode`], [`Inviter`]). [`seed_network`] writes the
//! record a node starts from, which is how a test gets a member list that disagrees with the
//! network — the one state a join cannot produce, because a join enrolls both ends.

use std::{
    ffi::{OsStr, OsString},
    future::Future,
    io::{self, BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream, UdpSocket},
    path::{Path, PathBuf},
    process::{Child, Command as StdCommand, ExitStatus, Output, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use assert_cmd::{Command, assert::Assert};
use clap::CommandFactory;
use noos_cli::Cli;
// Only to build invite tickets a failure test has to name exactly: the node ID and the
// addresses a code says to dial.
use iroh::{
    Endpoint, EndpointAddr,
    endpoint::{Connection, PortmapperConfig, presets},
    protocol::{AcceptError, ProtocolHandler, Router},
};
use noos_node::{
    Client, Config, ENV_DNS_ADDRESS, ENV_HOME, ENV_NETWORK, Error as NodeError, Invite, Network,
    NetworkId, NetworkMode, Node, NodeId,
};
use tempfile::TempDir;

use crate::dns_lookups::{answer_on_a_port_of_its_own, dns_port};
use crate::tcp::{free_port, v4};

/// How long a test waits for a node to answer.
///
/// Longer than the CLI's own wait, so a test blames the CLI rather than its own
/// patience.
const READY_TIMEOUT: Duration = Duration::from_secs(10);

/// How often to ask while waiting.
const POLL: Duration = Duration::from_millis(50);

/// How long a test waits for a running command to print a line before it blames the
/// command rather than its own patience.
const LINE_TIMEOUT: Duration = Duration::from_secs(10);

/// What a command is expected to look like from the outside.
pub struct Spec {
    pub name: &'static str,
    /// One-line description shown in `noos --help`.
    pub about: &'static str,
    /// The paragraph `noos <command> --help` shows after the description, or `""` for a
    /// command with only its one-line description.
    pub long_about: &'static str,
    /// Positional arguments as `(placeholder, description)`, in order.
    pub positionals: &'static [(&'static str, &'static str)],
    /// Flags as `(flag, description)`, as `noos <command> --help` lists them under
    /// `Options:`, leaving out the `--help` every command has.
    pub options: &'static [(&'static str, &'static str)],
    /// Arguments for an invocation that should succeed.
    ///
    /// They only have to be arguments clap accepts. `needs_invite` says when that is not
    /// enough to *run* the command, and [`live_args`] is what a test runs it with then.
    pub sample_args: &'static [&'static str],
    /// Whether running this command well needs another node: `noos join` needs a code some
    /// node will honour, and a sample code deliberately belongs to nobody.
    pub needs_invite: bool,
    /// Whether running this command well needs a node already running.
    ///
    /// `noos net` and `noos ping` never start one, so a test that wants them to work has to put
    /// a node there first, which is what [`joined_node`] does. Every other command starts one
    /// when it needs one, so its sample arguments are enough to run it.
    pub needs_node: bool,
    /// Whether running this command well needs a node that is in a network.
    ///
    /// `noos leave` starts its node like any command that changes one, but a node in no network
    /// has nothing to leave and fails, so a test that wants it to work puts a node in a network
    /// first, the same way [`joined_node`] does for `needs_node`.
    pub needs_network: bool,
    /// Whether the arguments have to name a member of that node's network.
    ///
    /// A node only pings members it lists, so `noos ping`'s sample ID — which only has to parse
    /// — names a node no test runs, and [`live_args`] swaps in the inviter, which a node prepared
    /// by [`joined_node`] does list.
    pub needs_member: bool,
    /// Whether the command needs a name exposed to work: `noos unexpose` stops offering one, and
    /// fails for a name that isn't.
    pub needs_exposed: bool,
    /// Whether the command's sample arguments only work on Unix: `noos expose` and `noos forward`
    /// take a Unix socket's path there, which they refuse on Windows, where they take only TCP
    /// addresses.
    pub unix_only: bool,
    /// Whether the command exits by itself. `noos forward` runs until a signal stops it, and
    /// `forward.rs` starts it, uses it, and stops it. `noos connect` runs until the socket it joins
    /// closes, and `connect.rs` gives it one.
    pub exits: bool,
    /// The usage line `noos <command> --help` prints, when it isn't the command's name followed by
    /// its options and positionals: `noos run` takes its command after `--`, and `noos
    /// accept-runs` takes commands of its own.
    pub usage: Option<&'static str>,
    /// The commands this command takes, as `(name, description)`, as `noos <command> --help`
    /// lists them under `Commands:`.
    pub subcommands: &'static [(&'static str, &'static str)],
    /// Whether running this command well needs a member that lets this node run commands on it:
    /// `noos run`. [`live_args`] names the inviter, which the test lets this node run on.
    pub needs_runs: bool,
}

/// A well-formed invite code, for the tests that need clap to *accept* one.
///
/// It belongs to no node anyone runs: its inviter is [`STRANGER_HEX`], and its secret is
/// fixed, so nobody holds it and nothing can redeem it. It is here because `noos join`
/// parses its argument as an invite, so `noos join <INVITE> extra` only tests the extra
/// argument if the code itself parses. `sample_invites_parse` keeps it well-formed.
pub const SAMPLE_INVITE: &str = "noos1aaaqeayeaudaocajbifqydiob4ibceqtcqkrmfyydenbwha5dypqblsy76edgja2zaww753bcbdo2z5va4wrilcyruagh2kc3gtvkavwaa";

/// A valid node ID no test ever runs a node for.
///
/// Codes for it are well-formed and redeemable by nobody, which is what a test wants from
/// an invite it knows will be refused.
pub const STRANGER_HEX: &str = "ae58ff8833241ac82d6ff7611046ed67b5072d142c588d0063e942d9a75502b6";

/// A second node ID nobody runs, so two sample codes can differ by more than their port.
pub const OTHER_HEX: &str = "1992d53c02cdc04566e5c0edb1ce83305cd550297953a047a445ea3264b54b18";

/// Every user-facing command. `registry_matches_specs` keeps this in sync with the real
/// CLI, so a new command can't be added without tests noticing.
pub const SPECS: &[Spec] = &[
    Spec {
        name: "accept-runs",
        about: "Choose which members may run commands on this node",
        long_about: "With no command, prints the members allowed to, one per line. No member may \
                     run commands on this node until it is added, and a member that leaves or is \
                     removed from the network is dropped.",
        positionals: &[],
        options: &[],
        // The list, which is empty on a node nobody was added to.
        sample_args: &[],
        needs_invite: false,
        needs_node: false,
        needs_network: false,
        needs_member: false,
        needs_exposed: false,
        unix_only: false,
        exits: true,
        usage: Some("Usage: noos accept-runs [COMMAND]"),
        subcommands: &[
            ("add", "Allow a member to run commands on this node"),
            (
                "remove",
                "Stop allowing a member to run commands on this node",
            ),
        ],
        needs_runs: false,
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
        options: &[],
        // [`STRANGER_HEX`] and a name: it only has to parse.
        sample_args: &["ae58ff8833241ac82d6ff7611046ed67b5072d142c588d0063e942d9a75502b6:web"],
        needs_invite: false,
        needs_node: false,
        needs_network: false,
        needs_member: false,
        needs_exposed: false,
        unix_only: false,
        exits: false,
        usage: None,
        subcommands: &[],
        needs_runs: false,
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
        positionals: &[],
        options: &[],
        // What it shows, which is `off` on a node it was never turned on for.
        sample_args: &[],
        needs_invite: false,
        // It starts a node, like `noos services`.
        needs_node: false,
        needs_network: false,
        needs_member: false,
        needs_exposed: false,
        unix_only: false,
        exits: true,
        usage: Some("Usage: noos dns [COMMAND]"),
        subcommands: &[
            (
                "on",
                "Serve each of the network's services on an address of its own on this device",
            ),
            ("off", "Stop serving the network's services on this device"),
            // The commands #172 adds come after the ones before them, in alphabetical order.
            ("remove", "Undo noos dns setup"),
            (
                "setup",
                "Set up this device to reach the network's services by name",
            ),
        ],
        needs_runs: false,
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
        options: &[],
        // A relative path, which need not exist: exposing only records it.
        sample_args: &["web", "web.sock"],
        needs_invite: false,
        needs_node: false,
        needs_network: false,
        needs_member: false,
        needs_exposed: false,
        unix_only: true,
        exits: true,
        usage: None,
        subcommands: &[],
        needs_runs: false,
    },
    Spec {
        name: "exposed",
        about: "List the sockets this node offers",
        long_about: "",
        positionals: &[],
        options: &[],
        sample_args: &[],
        needs_invite: false,
        needs_node: false,
        needs_network: false,
        needs_member: false,
        needs_exposed: false,
        unix_only: false,
        exits: true,
        usage: None,
        subcommands: &[],
        needs_runs: false,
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
        options: &[],
        // [`STRANGER_HEX`] and a name: it only has to parse.
        sample_args: &[
            "ae58ff8833241ac82d6ff7611046ed67b5072d142c588d0063e942d9a75502b6:web",
            "web.sock",
        ],
        needs_invite: false,
        needs_node: false,
        needs_network: false,
        needs_member: false,
        needs_exposed: false,
        unix_only: true,
        exits: false,
        usage: None,
        subcommands: &[],
        needs_runs: false,
    },
    Spec {
        name: "invite",
        about: "Print a one-time code another node can use to join this node's network",
        long_about: "The code is valid for 10 minutes and works once. Running `noos invite` \
                     again replaces it, and restarting the node invalidates it.",
        positionals: &[],
        options: &[],
        sample_args: &[],
        needs_invite: false,
        needs_node: false,
        needs_network: false,
        needs_member: false,
        needs_exposed: false,
        unix_only: false,
        exits: true,
        usage: None,
        subcommands: &[],
        needs_runs: false,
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
        options: &[],
        sample_args: &[SAMPLE_INVITE],
        needs_invite: true,
        needs_node: false,
        needs_network: false,
        needs_member: false,
        needs_exposed: false,
        unix_only: false,
        exits: true,
        usage: None,
        subcommands: &[],
        needs_runs: false,
    },
    Spec {
        name: "leave",
        about: "Leave this node's network",
        long_about: "A node is in at most one network, so this is what frees it to join \
                     another one. Nothing is printed when it works, even if no other member \
                     could be told: they learn it the next time they reach this node.",
        positionals: &[],
        options: &[],
        sample_args: &[],
        needs_invite: false,
        needs_node: false,
        needs_network: true,
        needs_member: false,
        needs_exposed: false,
        unix_only: false,
        exits: true,
        usage: None,
        subcommands: &[],
        needs_runs: false,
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
        // A name to set: `noos name` alone would read the extra argument the usage tests add as
        // the name.
        sample_args: &["forge"],
        needs_invite: false,
        needs_node: false,
        needs_network: false,
        needs_member: false,
        needs_exposed: false,
        unix_only: false,
        exits: true,
        usage: None,
        subcommands: &[],
        needs_runs: false,
    },
    Spec {
        name: "net",
        about: "Show this node's network and the members in it",
        long_about: "",
        positionals: &[],
        options: &[],
        sample_args: &[],
        needs_invite: false,
        needs_node: true,
        needs_network: false,
        needs_member: false,
        needs_exposed: false,
        unix_only: false,
        exits: true,
        usage: Some("Usage: noos net [COMMAND]"),
        subcommands: &[("name", "Show or set this network's name")],
        needs_runs: false,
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
        options: &[],
        // A node ID parses and belongs to no node any test runs: `noos ping` refuses a value
        // that is not a node ID at all, and running it well needs a member, which is what
        // `needs_member` and `live_args` are for.
        sample_args: &[STRANGER_HEX],
        needs_invite: false,
        needs_node: true,
        needs_network: false,
        needs_member: true,
        needs_exposed: false,
        unix_only: false,
        exits: true,
        usage: None,
        subcommands: &[],
        needs_runs: false,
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
        options: &[],
        // Like `noos ping`: the sample only has to parse, and running it well needs a member of
        // a network this node is in, which `needs_network`, `needs_member` and `live_args` give it.
        sample_args: &[STRANGER_HEX],
        needs_invite: false,
        needs_node: false,
        needs_network: true,
        needs_member: true,
        needs_exposed: false,
        unix_only: false,
        exits: true,
        usage: None,
        subcommands: &[],
        needs_runs: false,
    },
    Spec {
        name: "resources",
        about: "Show the hardware of every node in this network",
        long_about: "Lists this node and every member, each with its system, CPU, memory, disks \
                     and GPUs. A member whose hardware this node hasn't received shows unknown. \
                     It never starts a node.",
        positionals: &[],
        options: &[],
        sample_args: &[],
        needs_invite: false,
        // It never starts a node, so a run that works needs one running.
        needs_node: true,
        needs_network: false,
        needs_member: false,
        needs_exposed: false,
        unix_only: false,
        exits: true,
        usage: None,
        subcommands: &[],
        needs_runs: false,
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
        // [`STRANGER_HEX`] and a command: they only have to parse. Running it well needs a member
        // that lets this node run commands on it, which `needs_runs` and `live_args` give it.
        sample_args: &[STRANGER_HEX, "--", "noos-test-run"],
        needs_invite: false,
        needs_node: false,
        needs_network: false,
        needs_member: false,
        needs_exposed: false,
        unix_only: false,
        exits: true,
        usage: Some("Usage: noos run [OPTIONS] [NODE_ID] -- <COMMAND>..."),
        subcommands: &[],
        needs_runs: true,
    },
    Spec {
        name: "services",
        about: "List the services the network offers, and which nodes offer them",
        long_about: "Prints each name exposed anywhere in the network, this node's included, with \
                     the IDs of the nodes that expose it. A member that can't be reached is listed \
                     with the names it last gave.",
        positionals: &[],
        options: &[],
        sample_args: &[],
        needs_invite: false,
        // It starts a node, like `noos exposed`.
        needs_node: false,
        needs_network: false,
        needs_member: false,
        needs_exposed: false,
        unix_only: false,
        exits: true,
        usage: None,
        subcommands: &[],
        needs_runs: false,
    },
    Spec {
        name: "start",
        about: "Start this node in the background",
        long_about: "Nothing happens if it is already running. With `--foreground` it runs in \
                     this terminal instead, until Ctrl+C, SIGTERM, or `noos stop` stops it.",
        positionals: &[],
        options: &[(
            "--foreground",
            "Run the node in this terminal instead of the background",
        )],
        sample_args: &[],
        needs_invite: false,
        needs_node: false,
        needs_network: false,
        needs_member: false,
        needs_exposed: false,
        unix_only: false,
        exits: true,
        usage: None,
        subcommands: &[],
        needs_runs: false,
    },
    Spec {
        name: "status",
        about: "Show whether this node is running",
        long_about: "Prints `running` or `not running` and exits 0 either way. It never \
                     starts a node, so a script can ask before it decides to.",
        positionals: &[],
        options: &[],
        sample_args: &[],
        needs_invite: false,
        // Either answer is a success, so this runs without a node too.
        needs_node: false,
        needs_network: false,
        needs_member: false,
        needs_exposed: false,
        unix_only: false,
        exits: true,
        usage: None,
        subcommands: &[],
        needs_runs: false,
    },
    Spec {
        name: "stop",
        about: "Stop this node",
        long_about: "Waits until the node has exited. Nothing happens if it is not running.",
        positionals: &[],
        options: &[],
        sample_args: &[],
        needs_invite: false,
        // A node with nothing running is already stopped, so this works without one too; a
        // run that stops something is the one worth making.
        needs_node: true,
        needs_network: false,
        needs_member: false,
        needs_exposed: false,
        unix_only: false,
        exits: true,
        usage: None,
        subcommands: &[],
        needs_runs: false,
    },
    Spec {
        name: "unexpose",
        about: "Stop offering a socket",
        long_about: "Connections already open through it stay open.",
        positionals: &[("<NAME>", "Name of the socket to stop offering")],
        options: &[],
        sample_args: &["web"],
        needs_invite: false,
        needs_node: false,
        needs_network: false,
        needs_member: false,
        // A name that isn't exposed is a failure, so a run that works exposes one first.
        needs_exposed: true,
        unix_only: false,
        exits: true,
        usage: None,
        subcommands: &[],
        needs_runs: false,
    },
];

impl Spec {
    /// The usage line clap prints for this command.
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

    /// What a usage error of this command exits with: 2, as clap's do, except for `noos run`,
    /// whose own failures all exit 255 so they can't be mistaken for the command's exit code.
    pub fn usage_error_code(&self) -> i32 {
        if self.name == "run" { 255 } else { 2 }
    }

    /// This command's sample arguments with `extra` added where clap reads them as this command's:
    /// last, or before `--` for a command that takes everything after it as its own.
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

/// The path of `noos-test-run`, the command the tests of `noos run` run on a member: see
/// `tests/stub/run.rs`. Cargo builds it for the tests, as it builds `noos`.
pub fn test_run_program() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_noos-test-run"))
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
    /// The program to run instead of the `noos` cargo built, set by [`Noos::program`].
    program: Option<PathBuf>,
    /// Variables set or removed on top of [`cargo_noos`]'s, in order, kept so
    /// [`Noos::reset_args`] keeps them too.
    envs: Vec<(OsString, Option<OsString>)>,
    /// The directory the command runs in, set by [`Noos::current_dir`], kept the same way.
    cwd: Option<PathBuf>,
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

    // Only the Windows tests need these so far.
    #[cfg(windows)]
    /// A run whose node keeps its state in `data_dir` itself, which the caller keeps, rather than
    /// in a `noos` folder this creates: for a test that needs the data directory to be a folder
    /// that already exists.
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

    // Only the Windows tests need these so far.
    #[cfg(windows)]
    /// Run `program` instead of the `noos` cargo built: a copy of it somewhere else, say.
    pub fn program(&mut self, program: impl Into<PathBuf>) -> &mut Self {
        self.program = Some(program.into());
        self.reset_args()
    }

    /// Set a variable for this run, on top of the `NOOS_HOME` and `NOOS_NETWORK` it has, and
    /// for any node it starts in the background, which inherits it. It stays set after
    /// [`reset_args`](Self::reset_args), like the program does.
    pub fn env(&mut self, key: impl AsRef<OsStr>, value: impl AsRef<OsStr>) -> &mut Self {
        let (key, value) = (key.as_ref().to_owned(), value.as_ref().to_owned());
        self.command.env(&key, &value);
        self.envs.push((key, Some(value)));
        self
    }

    // Only the Windows tests need these so far.
    #[cfg(windows)]
    /// Remove a variable for this run, including one this process has.
    pub fn env_remove(&mut self, key: impl AsRef<OsStr>) -> &mut Self {
        let key = key.as_ref().to_owned();
        self.command.env_remove(&key);
        self.envs.push((key, None));
        self
    }

    /// Run this command in `dir`, and every command after [`reset_args`](Self::reset_args)
    /// too: for a command that takes a relative path, or works on the folder it runs in.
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

    /// Run this command under `wrapper`, such as `taskset -c 0`, and wait for it: the same
    /// program, arguments and environment, started by the wrapper.
    // Only the Linux `noos resources` tests and the Unix session tests of `noos start` need it so
    // far.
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

    /// Forget the arguments built so far, so one run drives several commands against one node.
    ///
    /// The program and the `NOOS_HOME` stay, which is the point: this value owns the cleanup of
    /// the node in that directory, and letting it go between two commands would stop the node the
    /// second one needs.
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

    /// Run it and assert it succeeded, which is what `Assert` checks.
    ///
    /// Like every way to run it here, it shows the log of a node the command failed to start: see
    /// [`show_node_log`].
    pub fn assert(&mut self) -> Assert {
        let assert = self.command.assert();
        show_node_log(&assert.get_output().stderr);
        assert
    }

    /// Run it and wait, without asserting anything about the result.
    pub fn output(&mut self) -> io::Result<Output> {
        let output = self.command.output()?;
        show_node_log(&output.stderr);
        Ok(output)
    }

    /// Run it without waiting, and read what it prints as it prints it.
    ///
    /// For the command that does not exit by itself (`noos start --foreground`), and for
    /// starting two commands together to see which node they end up sharing.
    /// `assert_cmd::Command` has no `spawn`, so this rebuilds the same program, the same
    /// arguments and the same environment as a plain std command, with its output in pipes
    /// on a background thread each.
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

    /// The same program, arguments and environment as a plain std command, for a test that has
    /// to start it some way [`Noos::spawn`] does not.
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
    /// The point of the [`Drop`]: a test that started a node, or that auto-started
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

/// The `noos` binary cargo built, pointed at the node in `config`'s data directory and at no
/// network but a local one.
fn cargo_noos(config: &Config) -> Command {
    noos_at(assert_cmd::cargo::cargo_bin_cmd!("noos"), config)
}

/// `command`, pointed at the node in `config`'s data directory and at no network but a local one.
fn noos_at(mut command: Command, config: &Config) -> Command {
    command
        // The data directory, so nothing here touches the one under ~/.local.
        .env(ENV_HOME, &config.data_dir)
        // Local-only network mode: no relays, no address lookup, no internet.
        .env(ENV_NETWORK, "local")
        // No DNS address of the developer's: a test that wants one sets it on top.
        .env_remove(ENV_DNS_ADDRESS);

    command
}

/// A `noos` subprocess that is running, or has just finished, with its output already
/// being read.
///
/// [`Noos::spawn`] returns one. Dropping it kills the process, so a test that fails
/// partway leaves no command running.
#[derive(Debug)]
pub struct Running {
    child: Child,
    stdout: Lines,
    stderr: Lines,
}

impl Running {
    /// Send this process a signal, by name: `"INT"`, `"TERM"`, `"KILL"`.
    #[cfg(unix)]
    pub fn signal(&self, name: &str) {
        signal(self.child.id(), name);
    }

    /// Whether it has exited, without waiting.
    pub fn try_wait(&mut self) -> Option<ExitStatus> {
        self.child.try_wait().expect("poll the noos binary")
    }

    /// End it now, the way Task Manager would, and wait for it to exit.
    // Only the Windows tests need it so far: Unix ones send a signal.
    #[cfg(windows)]
    pub fn kill(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }

    /// Wait for it to exit.
    pub fn wait(&mut self) -> ExitStatus {
        self.child.wait().expect("wait for the noos binary")
    }

    /// The next line on stdout, without its newline.
    pub fn stdout_line(&mut self) -> String {
        self.stdout.next_line()
    }

    /// The next line on stderr, without its newline.
    pub fn stderr_line(&mut self) -> String {
        self.stderr.next_line()
    }

    /// Whatever is left on stdout, up to EOF.
    pub fn stdout_text(&mut self) -> String {
        self.stdout.rest()
    }

    /// Whatever is left on stderr, up to EOF.
    pub fn stderr_text(&mut self) -> String {
        self.stderr.rest()
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        // Stop the process first, so nothing outlives the test. A command that already
        // exited makes this an error, which is nothing to report.
        let _ = self.child.kill();
        let _ = self.child.wait();
        // The reader threads end when the pipes close with the process.
    }
}

/// One output stream of a subprocess, read line by line on a thread of its own.
///
/// Reading on another thread is what lets a test take a line from a command that is still
/// waiting, and still fail rather than hang if that line never comes.
#[derive(Debug)]
struct Lines {
    /// `None` means the stream ended.
    lines: mpsc::Receiver<Option<String>>,
}

impl Lines {
    /// The next line, without its newline.
    fn next_line(&mut self) -> String {
        let line = match self.lines.recv_timeout(LINE_TIMEOUT) {
            Ok(Some(line)) => line,
            Ok(None) => panic!("the command closed its output without printing a line"),
            Err(_) => panic!("the command printed nothing within {LINE_TIMEOUT:?}"),
        };

        // The reader keeps the newline; a test comparing a line wants the line.
        line.trim_end_matches(['\r', '\n']).to_owned()
    }

    /// The rest of the stream, newlines included.
    fn rest(&mut self) -> String {
        let mut text = String::new();
        loop {
            match self.lines.recv_timeout(LINE_TIMEOUT) {
                Ok(Some(line)) => text.push_str(&line),
                // EOF, the reader thread gone, or too long: either way this is the end.
                Ok(None) | Err(_) => return text,
            }
        }
    }
}

/// Read `stream` on a thread, sending each line and then `None` when it ends.
///
/// Each line goes to `inspect` first, so what it does is done by the time a test has the line.
/// The thread prints where the test that started it does, so [`show_node_log`] works there too.
fn read_lines<S: Read + Send + 'static>(stream: S, inspect: fn(&[u8])) -> Lines {
    let (tx, rx) = mpsc::channel();

    thread::spawn(move || {
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                // EOF: nothing more will come.
                Ok(0) => break,
                Ok(_) => (),
                // The stream broke, which is as good an end as any.
                Err(_) => break,
            }

            inspect(line.as_bytes());

            // The test stopped reading, so there is no point carrying on.
            if tx.send(Some(line.clone())).is_err() {
                break;
            }
        }
        let _ = tx.send(None);
    });

    Lines { lines: rx }
}

/// The line a command prints when the node it started in the background never answered, up to
/// the path of that node's log.
const FAILED_TO_START: &str = "noos: the node failed to start; see ";

/// Show the log of each node `stderr` says failed to start, where the test harness keeps this
/// test's output.
///
/// The log is in the test's temporary folder, which is gone by the time anyone reads the failure,
/// so it is read now, while the command that named it has just printed the line. The harness shows
/// what a test printed only when the test fails, after it, so a test that passes, or that never
/// sees such a line, shows nothing more. A missing or empty log is said to be one.
pub fn show_node_log(stderr: &[u8]) {
    for line in String::from_utf8_lossy(stderr).lines() {
        if let Some(report) = node_log_report(line) {
            eprintln!("{report}");
        }
    }
}

/// Run `command` and wait, for a test that runs a `noos` binary, or a script that runs one,
/// without [`Noos`]: it shows the log of a node the command failed to start, as [`Noos::output`]
/// does. See [`show_node_log`].
pub fn output_showing_node_log(command: &mut StdCommand) -> io::Result<Output> {
    let output = command.output()?;
    show_node_log(&output.stderr);
    Ok(output)
}

/// A file to send a command's stderr to, for a test that can't read it through a pipe: one that
/// runs `noos start` in a console window of its own, say. Dropped, it shows the log of a node that
/// the command said there failed to start, as [`show_node_log`] does.
///
/// So a test that waits for such a node and times out still shows why. Create it after the folder
/// the node keeps its log in, so it is dropped, and reads the log, before that folder goes.
pub struct StderrFile {
    path: PathBuf,
    // Holds the file, apart from the test's folder, so the two go away in their own order.
    _dir: TempDir,
}

impl StderrFile {
    pub fn new() -> Self {
        let dir = tempfile::tempdir().expect("a temp folder for a command's stderr");
        let path = dir.path().join("stderr.txt");
        std::fs::write(&path, "").expect("create the stderr file");
        Self { path, _dir: dir }
    }

    /// Where the command writes its stderr: for a shell to redirect it to.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The file as a command's stderr, which the command appends to.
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
        // A test that timed out waiting for the command's node can get here before the command
        // gives up on that node and says so, which takes it up to 5 seconds more. So a failing
        // test waits a little for the line; a passing one doesn't wait at all.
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

/// What [`show_node_log`] prints for one line of stderr, if it names a node that failed to start.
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

/// Wait up to [`READY_TIMEOUT`] for `done`, and panic naming `what` if it never is.
pub fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + READY_TIMEOUT;
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(POLL);
    }
}

/// A process running with `config`'s data directory as its `NOOS_HOME`: its ID and its
/// arguments, program first.
#[cfg(target_os = "linux")]
#[derive(Debug)]
pub struct NodeProcess {
    pub pid: u32,
    pub args: Vec<String>,
}

/// Every live process whose `NOOS_HOME` is `config`'s data directory.
///
/// Once the commands a test ran have exited, that is the nodes running there, which is how a
/// test counts them and sees that one went away. A node started in the background is nobody's
/// child the test could wait on, so this reads `/proc`: an exited process that has not been reaped
/// yet has no environment left there, so it is not counted.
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
        // Another user's process, or one that exited while this looked: not a node of this test.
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

/// Whether some node answers on `config`'s socket right now.
pub fn node_running(config: &Config) -> bool {
    block_on(Client::connect(config)).is_ok()
}

/// Send a signal to a process, because [`Child`] can only SIGKILL its own child.
#[cfg(unix)]
pub fn signal(pid: u32, name: &str) {
    let status = StdCommand::new("kill")
        .args([format!("-{name}"), pid.to_string()])
        .status()
        .expect("run `kill` to signal a test process");

    assert!(status.success(), "`kill -{name} {pid}` failed");
}

/// Run `noos` with `noos_args` in a session of its own, as a terminal runs its shell, and wait for
/// it: the session's ID and the command's output, after the line with that ID.
///
/// `noos-test-session` starts the session and then becomes `noos`, so the session is the one the
/// command ran in, and the test's own session is not it. See `tests/stub/session.rs`.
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

/// Send a signal to every process of `session`, as a terminal does to its session when it
/// closes, and as `pkill -<signal> -s <session>` does on Linux. A session with no process left is
/// fine.
///
/// macOS's `pkill` has no `-s`, so this lists every process with `ps -A -o pid=` and finds each
/// one's session with [`session_of`]. A process that exits on the way is not in the session any
/// more.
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

/// The session process `pid` is in, or `None` if it has exited.
///
/// On Linux it is read from `/proc/<pid>/stat`, because `getsid` can't be asked there: Linux's
/// kernel threads are in session 0, which rustix's `getsid` can't return as a process ID.
#[cfg(target_os = "linux")]
fn session_of(pid: u32) -> Option<u32> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // `<pid> (<name>) <state> <ppid> <pgrp> <session> ...`, where the name may hold anything,
    // spaces and parentheses included, so the fields are counted from its last `)`.
    let (_, fields) = stat.rsplit_once(')')?;
    fields.split_whitespace().nth(3)?.parse().ok()
}

/// The session process `pid` is in, or `None` if it has exited.
#[cfg(all(unix, not(target_os = "linux")))]
fn session_of(pid: u32) -> Option<u32> {
    use rustix::process::{Pid, getsid};

    let pid = Pid::from_raw(pid.try_into().ok()?)?;
    let session = getsid(Some(pid)).ok()?;
    u32::try_from(session.as_raw_nonzero().get()).ok()
}

/// Parses a help section such as `Commands:` into `(name, description)` rows.
///
/// A command with only a one-line description gets its arguments inline
/// (`<NODE_ID>  ID of the node to ping`); a command with a longer description gets clap's
/// roomier layout, where the name stands alone and its description follows on the next
/// line, with an empty line between rows when there are several. Both are one row here, so a test
/// does not have to know which layout clap chose. The section ends at the next header.
pub fn help_section(help: &str, header: &str) -> Vec<(String, String)> {
    let mut rows: Vec<(String, String)> = Vec::new();

    for line in help
        .lines()
        .skip_while(|line| *line != header)
        .skip(1)
        .take_while(|line| line.trim().is_empty() || line.starts_with(' '))
        .filter(|line| !line.trim().is_empty())
    {
        // A row starts at the section's indentation; a deeper line continues the row before
        // it rather than naming anything of its own.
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

/// The arguments a run of `spec` should use: its own sample arguments, except that a command
/// needing an invite gets a fresh, real one from `inviter`.
///
/// A sample code is only required to parse, so running a command that redeems one needs the
/// code of a node that is actually there.
pub fn live_args(spec: &Spec, inviter: &Inviter) -> Vec<String> {
    if spec.needs_invite {
        return vec![inviter.invite().to_string()];
    }

    if spec.needs_runs {
        return vec![
            inviter.id().to_string(),
            "--".to_owned(),
            test_run_program().display().to_string(),
            "exit".to_owned(),
            "0".to_owned(),
        ];
    }

    if spec.needs_member {
        return vec![inviter.id().to_string()];
    }

    spec.sample_args.iter().map(|arg| arg.to_string()).collect()
}

/// A `noos` run whose node is already running and already in `inviter`'s network.
///
/// `noos net` and `noos ping` never start a node, so a test that wants one running has to put
/// one there. This does it the way a person would: `noos join`, which starts the node in the
/// background and enrolls it, so what the command under test finds is a node a real command
/// made, with a member list a real join wrote.
///
/// Keep the returned value alive for as long as the commands that need that node: dropping it
/// stops the node.
pub fn joined_node(dir: &TempDir, inviter: &Inviter) -> Noos {
    let mut noos = Noos::in_dir(dir);
    noos.args(["join", &inviter.invite().to_string()])
        .assert()
        .success();

    assert!(
        node_running(noos.config()),
        "`noos join` left no node running in {:?}",
        noos.config().data_dir,
    );

    noos
}

/// A `noos` run that exposed `name` at `path` in `dir`, with the node it started still running.
///
/// Like [`joined_node`], keep the returned value alive for as long as the commands that need that
/// node: dropping it stops the node, and a command run while that node is still stopping finds
/// neither it nor a data directory a new node can take.
pub fn exposed_node(dir: &TempDir, name: &str, path: &str) -> Noos {
    let mut noos = Noos::in_dir(dir);
    noos.args(["expose", name, path]).assert().success();

    noos
}

/// A node running inside the test process, in a data directory of its own or in one the test
/// owns.
///
/// This is the node a `Noos::in_dir` run talks to. A command that needs a node starts one itself;
/// a test that needs a node in a state it prepared — a network record it wrote — can start that
/// node here instead of running a command whose only job would be starting it.
///
/// Dropping it stops the node, so a test that fails partway leaves no node running.
#[derive(Debug)]
pub struct LocalNode {
    /// The directory, when this value created it. [`LocalNode::in_dir`] borrows one the test owns.
    dir: Option<TempDir>,
    config: Config,
    /// Kept for as long as the node is: a node's endpoint only makes progress while the runtime it
    /// was spawned on is still running it, so a node that has to stay reachable between calls
    /// cannot live on the throwaway runtime [`block_on`] uses.
    runtime: tokio::runtime::Runtime,
    /// `None` once this has been dropped and its node stopped.
    node: Option<Node>,
}

impl LocalNode {
    /// A node in a data directory of its own, removed when this is dropped.
    pub fn spawn() -> Self {
        let dir = tempfile::tempdir().expect("temp NOOS_HOME for a node");

        Self::start(test_config(dir.path()), Some(dir))
    }

    /// A node in `dir`, which the caller keeps: how a `noos` run and this test end up agreeing on
    /// one node.
    pub fn in_dir(dir: &TempDir) -> Self {
        Self::start(test_config(dir.path()), None)
    }

    /// A node in `dir`, like [`LocalNode::in_dir`], with `change` made to its config first: a
    /// limit a `noos` command cannot set, say, because no environment variable does.
    pub fn in_dir_with(dir: &TempDir, change: impl FnOnce(&mut Config)) -> Self {
        let mut config = test_config(dir.path());
        change(&mut config);

        Self::start(config, None)
    }

    /// Join `inviter`'s network with one of its codes, the way `noos join` would ask.
    pub fn join(&self, inviter: &Inviter) {
        let invite = inviter.invite();

        self.block_on(async {
            let mut client = Client::connect(&self.config)
                .await
                .expect("connect to the joining node");
            client.join(&invite).await.expect("join the inviter");
        });
    }

    /// Expose the socket at `path` as `name`, the way `noos expose` would ask.
    #[cfg(unix)]
    pub fn expose(&self, name: &str, path: &Path) {
        let name: noos_node::SocketName = name.parse().expect("a valid name");

        self.block_on(async {
            let mut client = Client::connect(&self.config)
                .await
                .expect("connect to the node");
            client.expose(&name, path).await.expect("expose a socket");
        });
    }

    /// Expose the TCP address `address`, `tcp:<HOST>:<PORT>`, as `name`, the way `noos expose`
    /// would ask.
    pub fn expose_tcp(&self, name: &str, address: &str) {
        let name: noos_node::SocketName = name.parse().expect("a valid name");
        let address: noos_node::TcpAddress = address.parse().expect("a TCP address");

        self.block_on(async {
            let mut client = Client::connect(&self.config)
                .await
                .expect("connect to the node");
            client
                .expose_tcp(&name, &address)
                .await
                .expect("expose a TCP address");
        });
    }

    /// Stop exposing `name`, the way `noos unexpose` would ask.
    pub fn unexpose(&self, name: &str) {
        let name: noos_node::SocketName = name.parse().expect("a valid name");

        self.block_on(async {
            let mut client = Client::connect(&self.config)
                .await
                .expect("connect to the node");
            client.unexpose(&name).await.expect("unexpose a socket");
        });
    }

    /// Let `node` run commands on this node, the way `noos accept-runs add` would ask.
    pub fn accept_runs(&self, node: NodeId) {
        self.block_on(async {
            let mut client = Client::connect(&self.config)
                .await
                .expect("connect to the node");
            client
                .accept_runs_add(node)
                .await
                .expect("let a member run commands");
        });
    }

    /// The names exposed anywhere in this node's network, each with the nodes that expose it, the
    /// way `noos services` asks for them.
    pub fn services(&self) -> Vec<noos_node::Service> {
        self.block_on(async {
            let mut client = Client::connect(&self.config)
                .await
                .expect("connect to the node");
            client.services().await.expect("list the services")
        })
    }

    /// Give this node the name `name`, or clear its name, the way `noos name` would ask.
    pub fn set_name(&self, name: Option<&str>) {
        let name: Option<noos_node::NodeName> =
            name.map(|name| name.parse().expect("a valid name"));

        self.block_on(async {
            let mut client = Client::connect(&self.config)
                .await
                .expect("connect to the node");
            client
                .set_name(name.as_ref())
                .await
                .expect("set the node's name");
        });
    }

    /// The names this node knows, its own included, as `(node, name)` ordered by node ID, the way
    /// `noos net` asks for them.
    pub fn names(&self) -> Vec<(NodeId, String)> {
        self.block_on(async {
            let mut client = Client::connect(&self.config)
                .await
                .expect("connect to the node");
            client
                .names()
                .await
                .expect("list the names")
                .into_iter()
                .map(|named| (named.node, named.name.as_str().to_owned()))
                .collect()
        })
    }

    /// Give this node's network the name `name`, or clear its name, the way `noos net name` would
    /// ask.
    pub fn set_network_name(&self, name: Option<&str>) {
        let name: Option<noos_node::NetworkName> =
            name.map(|name| name.parse().expect("a valid network name"));

        self.block_on(async {
            let mut client = Client::connect(&self.config)
                .await
                .expect("connect to the node");
            client
                .set_network_name(name.as_ref())
                .await
                .expect("set the network's name");
        });
    }

    /// This node's network's name, or `None` when it has none, the way `noos net name` asks for
    /// it. The node has to be in a network.
    pub fn network_name(&self) -> Option<String> {
        self.block_on(async {
            let mut client = Client::connect(&self.config)
                .await
                .expect("connect to the node");
            client
                .network_name()
                .await
                .expect("the network's name")
                .map(|name| name.as_str().to_owned())
        })
    }

    /// Leave this node's network, the way `noos leave` would ask.
    pub fn leave(&self) {
        self.block_on(async {
            let mut client = Client::connect(&self.config)
                .await
                .expect("connect to the node");
            client.leave().await.expect("leave the network");
        });
    }

    fn start(config: Config, dir: Option<TempDir>) -> Self {
        // Worker threads, so this node keeps answering dials while the test is doing something else
        // on the test thread.
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("start a runtime for a node");
        let node = runtime
            .block_on(Node::spawn(config.clone()))
            .expect("start a node");

        Self {
            dir,
            config,
            runtime,
            node: Some(node),
        }
    }

    /// Run `future` on this node's own runtime, which is the one its socket lives on.
    pub fn block_on<F: Future>(&self, future: F) -> F::Output {
        self.runtime.block_on(future)
    }

    /// This node's config, for [`network`] and [`node_id`].
    pub fn config(&self) -> &Config {
        &self.config
    }

    pub fn id(&self) -> NodeId {
        self.running().id()
    }

    /// Where this node can be dialed, for a test that names it in a network record of its own.
    pub fn addr(&self) -> EndpointAddr {
        self.running().addr()
    }

    fn running(&self) -> &Node {
        self.node.as_ref().expect("the node is running")
    }
}

impl Drop for LocalNode {
    fn drop(&mut self) {
        // The node goes first: it is still using the directory this value may own, and it can only
        // be shut down from the runtime it runs on.
        if let Some(node) = self.node.take() {
            self.runtime
                .block_on(node.shutdown())
                .expect("stop the node");
        }

        if let Some(dir) = &self.dir {
            assert!(
                self.config.data_dir.starts_with(dir.path()),
                "{} is not inside the directory {} this node owns",
                self.config.data_dir.display(),
                dir.path().display(),
            );
        }
        // `self.runtime` and `self.dir` are gone with this value, in declaration order.
    }
}

/// A [`LocalNode`] that hands out invite codes for a `noos join` subprocess to redeem.
///
/// A second `noos` subprocess as the inviter would make every join test depend on `noos invite`
/// being right first. Codes come from `noos_node::Client::invite`, the same request `noos invite`
/// sends.
#[derive(Debug)]
pub struct Inviter(LocalNode);

impl Inviter {
    pub fn spawn() -> Self {
        Self(LocalNode::spawn())
    }

    /// An inviter in a data directory of its own, with `change` made to its config first.
    pub fn spawn_with(change: impl FnOnce(&mut Config)) -> Self {
        let dir = tempfile::tempdir().expect("temp NOOS_HOME for a node");
        let mut config = test_config(dir.path());
        change(&mut config);

        Self(LocalNode::start(config, Some(dir)))
    }

    /// The inviting node's ID.
    pub fn id(&self) -> NodeId {
        self.0.id()
    }

    /// The node itself, for what a test asks of it beyond invites.
    pub fn node(&self) -> &LocalNode {
        &self.0
    }

    /// Where the inviting node can be dialed, for a test that writes a code of its own.
    pub fn addr(&self) -> EndpointAddr {
        self.0.addr()
    }

    /// The config of the node in this test's `NOOS_HOME`, for [`network`] and [`node_id`].
    pub fn config(&self) -> &Config {
        self.0.config()
    }

    /// Join `inviter`'s network, the way `noos join` would ask.
    #[cfg(target_os = "linux")]
    pub fn join(&self, inviter: &Inviter) {
        self.0.join(inviter);
    }

    /// A fresh code from this node, as `noos invite` would print it.
    ///
    /// On that node's own runtime, which is the one its socket lives on.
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

/// A sample invite code naming `hex` at a direct address, the way a real code names the
/// addresses its node is reachable on.
///
/// As unredeemable as [`SAMPLE_INVITE`]: the node it names is not running anywhere, and its
/// secret is [`test_secret`].
pub fn sample_code_with_addr(hex: &str, port: u16) -> String {
    let id: NodeId = hex.parse().expect("a valid node id");
    let addr = EndpointAddr::from_parts(
        id.into(),
        [iroh::TransportAddr::Ip(([127, 0, 0, 1], port).into())],
    );

    Invite::new(addr, test_secret()).to_string()
}

/// The secret an invite a test builds itself carries.
///
/// Fixed, and the secret of no node any test runs, which is what makes an invite built here
/// obviously not the code in anyone's slot. [`SAMPLE_INVITE`] is one of these.
pub fn test_secret() -> [u8; Invite::SECRET_LEN] {
    std::array::from_fn(|i| i as u8)
}

/// Write a network record naming `members` into `dir`, so the node started there lists them
/// without having met them.
///
/// A join puts a member on both sides, which is the ordinary state and not the interesting one.
/// What a person runs into is a member list that disagrees at one end — a member that does not
/// list this node back, or one that is no longer there — and a node's own record is where that
/// state lives. So a test that wants it writes one, in the shape [`Node::spawn`] reads
/// (`version`, `counter`, `network`, `nodes`), the same way `noos-node`'s own tests seed a node.
pub fn seed_network(dir: &TempDir, members: &[EndpointAddr]) -> NetworkId {
    seed_network_in(dir, NetworkId::generate(), members)
}

/// [`seed_network`] for a network the test names, so two nodes can be seeded into one network
/// with member lists that disagree.
pub fn seed_network_in(dir: &TempDir, network: NetworkId, members: &[EndpointAddr]) -> NetworkId {
    let config = test_config(dir.path());
    config
        .create_data_dir()
        .expect("create the data directory to write a record into");

    // One version 2 entry per member: joined at stamp 1, recorded by the member itself.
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

/// A member that answers `noos/member/2` by answering nothing.
///
/// A real node either answers a ping or refuses it, so the only way to see what a node makes of
/// a member that took the connection and said nothing is to be one: this is an iroh endpoint with
/// no network record and no local socket, holding the member protocol and hanging up on it.
///
/// Dropping it stops it.
#[derive(Debug)]
pub struct SilentMember {
    /// Kept for as long as this member is: an endpoint only answers dials while the runtime it
    /// was bound on is running it, which is what [`Inviter`] keeps for the same reason.
    runtime: tokio::runtime::Runtime,
    endpoint: Endpoint,
    router: Option<Router>,
}

impl SilentMember {
    pub fn spawn() -> Self {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("start a runtime for a silent member");
        let endpoint = runtime.block_on(async {
            let endpoint = Endpoint::builder(presets::Minimal)
                // No UPnP and no multicast looking for an address this member never needs.
                .portmapper_config(PortmapperConfig::Disabled)
                .bind()
                .await
                .expect("bind a silent member");
            // Spawning the router needs this runtime, which is also the one that keeps the
            // endpoint answering dials after this returns.
            let router = Router::builder(endpoint.clone())
                .accept(MEMBER_ALPN, AnswersNothing)
                .spawn();

            (endpoint, router)
        });
        let (endpoint, router) = endpoint;

        Self {
            runtime,
            endpoint,
            router: Some(router),
        }
    }

    /// The ID a node has to list before it will dial this member at all.
    pub fn id(&self) -> NodeId {
        self.endpoint.id().into()
    }

    /// Where to dial it, for [`seed_network`].
    pub fn addr(&self) -> EndpointAddr {
        self.endpoint.addr()
    }
}

impl Drop for SilentMember {
    fn drop(&mut self) {
        let router = self.router.take();

        self.runtime.block_on(async {
            if let Some(router) = router {
                let _ = router.shutdown().await;
            }
            self.endpoint.close().await;
        });
    }
}

/// The ALPN a node dials its members on, spelled out here rather than read from the crate: it is
/// the name another implementation dials, so renaming it has to be a decision.
const MEMBER_ALPN: &[u8] = b"noos/member/2";

/// A member protocol handler that takes what it is asked and answers nothing.
#[derive(Debug, Clone)]
struct AnswersNothing;

impl ProtocolHandler for AnswersNothing {
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        // Take the stream, say nothing, and hang up: there was a connection, and it produced no
        // answer, which is the difference this member exists to make.
        let _streams = connection
            .accept_bi()
            .await
            .map_err(AcceptError::from_err)?;
        connection.close(0u32.into(), b"nothing to say");

        Ok(())
    }
}

/// The network the node in `config` reports, waiting for the node if it is still starting.
///
/// This is how a test checks what a command actually did to its node.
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

/// The IDs a network lists, in some order.
pub fn listed(network: &Network) -> Vec<NodeId> {
    network
        .members
        .iter()
        .map(|member| member.node)
        .collect::<Vec<_>>()
}

#[test]
fn sample_invites_parse() {
    // A `Spec::sample_args` value has to survive clap's parser, or a usage test ends up
    // testing the wrong complaint.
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

// DNS lookups of the network's services by name, checked without `noos dns` in the way: the
// node answers queries on its own, and the lookups below ask it directly, under the deadline the
// answers' criterion gives, so a status command cannot stand in for the node's own work.

/// How long a lookup has to come back after the change that decides it: the same 10 seconds the
/// answers' criterion gives.
const DNS_WAIT: Duration = Duration::from_secs(10);

/// How long one attempt at a lookup may take, a fraction of [`DNS_WAIT`]: one lost probe costs
/// little, and the next follows quickly, until the deadline passes.
const DNS_PROBE: Duration = Duration::from_millis(250);

/// The record type a lookup asks for, from RFC 1035.
const DNS_A: u16 = 1;

/// The class every lookup here asks in: the Internet.
const DNS_IN: u16 = 1;

// Response codes, from RFC 1035.
const DNS_NOERROR: u16 = 0;
const DNS_NXDOMAIN: u16 = 3;
const DNS_REFUSED: u16 = 5;

/// How a lookup is sent: UDP's datagram, or TCP's message after its two-byte length.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DnsTransport {
    Udp,
    Tcp,
}

/// Both of them.
const DNS_BOTH: [DnsTransport; 2] = [DnsTransport::Udp, DnsTransport::Tcp];

/// What a lookup's answer says: its response code, and the address of the A record it carries,
/// when it carries one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DnsAnswer {
    rcode: u16,
    address: Option<Ipv4Addr>,
}

/// One A record with an address, and no error.
fn is_a_record(answer: &DnsAnswer) -> bool {
    answer.rcode == DNS_NOERROR && answer.address.is_some()
}

/// NXDOMAIN, with no records.
fn is_nx_domain(answer: &DnsAnswer) -> bool {
    answer.rcode == DNS_NXDOMAIN && answer.address.is_none()
}

/// The query for `name`, as type `qtype`, with RD set, as a lookup sends one.
fn dns_query(name: &str, qtype: u16, id: u16) -> Vec<u8> {
    let mut bytes = vec![
        (id >> 8) as u8,
        (id & 0xff) as u8,
        0x01,
        0x00, // RD set
        0x00,
        0x01, // one question
        0x00,
        0x00,
        0x00,
        0x00,
        0x00,
        0x00, // no records
    ];
    for label in name.split('.') {
        if label.is_empty() {
            continue;
        }
        bytes.push(label.len() as u8);
        bytes.extend_from_slice(label.as_bytes());
    }
    bytes.push(0);
    bytes.extend_from_slice(&qtype.to_be_bytes());
    bytes.extend_from_slice(&DNS_IN.to_be_bytes());
    bytes
}

/// Skip the name at `at`: each label after its length, then the empty root label. A compression
/// pointer isn't one this node sends.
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

/// What an answer says: its response code, and the address of its one A record when it has one.
/// A message this can't read is an error.
fn dns_decode(bytes: &[u8]) -> Result<DnsAnswer, String> {
    if bytes.len() < 12 {
        return Err("an answer shorter than a header".to_owned());
    }
    let rcode = u16::from_be_bytes([bytes[2], bytes[3]]) & 0x0f;
    let answers = u16::from_be_bytes([bytes[6], bytes[7]]);
    let mut at = 12;
    dns_skip_name(bytes, &mut at)?;
    at += 4; // the question's type and class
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

/// Send the query for `name` to `server` over `transport`, and read the answer, each within
/// `timeout`: no answer in time, a refused connection, or a failed read is an error, and the
/// caller tries again.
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
        DnsTransport::Udp => {
            let socket = UdpSocket::bind(v4(0)).map_err(|err| format!("bind: {err}"))?;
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
                .send(&bytes)
                .map_err(|err| format!("send to {server}: {err}"))?;
            let mut buffer = vec![0; 65_535];
            let len = socket
                .recv(&mut buffer)
                .map_err(|err| format!("no answer from {server} over UDP: {err}"))?;
            buffer.truncate(len);
            buffer
        }
        DnsTransport::Tcp => {
            let mut stream = TcpStream::connect_timeout(&server, timeout)
                .map_err(|err| format!("connect to {server}: {err}"))?;
            stream
                .set_read_timeout(Some(timeout))
                .expect("a read timeout");
            stream
                .set_write_timeout(Some(timeout))
                .expect("a write timeout");
            let mut framed = (bytes.len() as u16).to_be_bytes().to_vec();
            framed.extend_from_slice(&bytes);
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
            buffer
        }
    };
    dns_decode(&answer).map_err(|err| format!("an answer that isn't a DNS message: {err}"))
}

/// Look `name` up at `server` until the answer over every transport in `transports` satisfies
/// `want`, within the deadline: one attempt per transport per round, each within [`DNS_PROBE`] or
/// the time left, whichever is less. The answers, one per transport, say it succeeded.
#[track_caller]
fn dns_until(
    what: &str,
    deadline: Instant,
    server: SocketAddr,
    transports: &[DnsTransport],
    name: &str,
    qtype: u16,
    want: impl Fn(&DnsAnswer) -> bool,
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
                Ok(answer) if want(&answer) => answers.push(answer),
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

/// Run `noos <args>` on `run`'s node and expect it to exit 0: its stdout, printed with the
/// command when it fails.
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

/// The address and port `noos dns` shows for `name` on `run`, from its
/// `<NAME>  <ADDRESS>:<PORT>  listening` line.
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

/// This node, run by the `noos` binary, in a network with an inviter inside the test, answering
/// DNS queries on a port of its own.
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

/// A connection that is working goes on while DNS stays on, and stops at once when it goes off:
/// a repeat of `noos dns on` leaves the connection answering, and a query over TCP after
/// `noos dns off` gets no reply, with the connection ending with it and no `noos dns` command
/// between the off and the query to refresh the node first.
#[test]
fn dns_off_stops_a_working_connection_at_once() {
    let mut run = Noos::new();
    let server: SocketAddr = answer_on_a_port_of_its_own(&mut run)
        .parse()
        .expect("an address");
    dns_command(&mut run, &["dns", "on"]);

    // A connection that works: a query on it gets an answer, and a second query on the same
    // connection gets one too.
    let deadline = Instant::now() + DNS_WAIT;
    let mut stream = loop {
        match TcpStream::connect_timeout(&server, DNS_PROBE) {
            Ok(stream) => break stream,
            Err(_) => {
                assert!(Instant::now() < deadline, "the node to listen on {server}");
                thread::sleep(POLL);
            }
        }
    };
    stream
        .set_read_timeout(Some(DNS_WAIT))
        .expect("a read timeout");
    for id in [0x1234, 0x4321] {
        let mut framed = (dns_query("example.com", DNS_A, id).len() as u16)
            .to_be_bytes()
            .to_vec();
        framed.extend_from_slice(&dns_query("example.com", DNS_A, id));
        stream
            .write_all(&framed)
            .expect("the query goes on the connection");
        let mut len = [0; 2];
        stream
            .read_exact(&mut len)
            .expect("an answer to the first queries");
        let mut buffer = vec![0; u16::from_be_bytes(len) as usize];
        stream.read_exact(&mut buffer).expect("a whole answer");
        assert_eq!(
            dns_decode(&buffer).expect("an answer").rcode,
            DNS_REFUSED,
            "example.com is refused while DNS is on"
        );
    }

    // The owner repeats `noos dns on` while it is on: DNS never went off, so the connection
    // goes on, and the next query on it is answered.
    dns_command(&mut run, &["dns", "on"]);
    let query = dns_query("example.com", DNS_A, 0x9abc);
    let mut framed = (query.len() as u16).to_be_bytes().to_vec();
    framed.extend_from_slice(&query);
    stream
        .write_all(&framed)
        .expect("the query goes on the connection");
    let mut len = [0; 2];
    stream
        .read_exact(&mut len)
        .expect("an answer after the repeated `dns on`");
    let mut buffer = vec![0; u16::from_be_bytes(len) as usize];
    stream.read_exact(&mut buffer).expect("a whole answer");
    assert_eq!(
        dns_decode(&buffer).expect("an answer").rcode,
        DNS_REFUSED,
        "example.com is still refused while DNS is on"
    );

    // DNS off, and no `noos dns` command since.
    dns_command(&mut run, &["dns", "off"]);

    // A query on the same connection gets no reply: the connection ends, or goes quiet for
    // good, and either way no answer arrives.
    stream
        .set_read_timeout(Some(Duration::from_secs(1)))
        .expect("a read timeout");
    let query = dns_query("example.com", DNS_A, 0x5678);
    let mut framed = (query.len() as u16).to_be_bytes().to_vec();
    framed.extend_from_slice(&query);
    let _ = stream.write_all(&framed);
    let mut len = [0; 2];
    match stream.read_exact(&mut len) {
        Err(_) => {}
        Ok(()) => panic!("the connection answered after DNS went off"),
    }
}

/// Within 10 seconds of a service appearing, the network's name, a service's port, or a service
/// going and coming back changing, lookups give the new result, with no `noos dns` command in
/// between to refresh the node: every change is looked up directly, over UDP and TCP, under one
/// deadline, and the address a lookup returns is the one `noos dns` lists for the name
/// afterwards.
#[test]
fn dns_lookups_follow_changes_without_a_status_command() {
    let mut nodes = DnsJoined::start();
    dns_command(&mut nodes.run, &["net", "name", "reno"]);
    dns_command(&mut nodes.run, &["dns", "on"]);

    // A service appearing: the lookup gives its address over UDP and TCP within one deadline,
    // and the listing shows the same address.
    dns_command(
        &mut nodes.run,
        &["expose", "web", &crate::services::tcp(free_port())],
    );
    let deadline = Instant::now() + DNS_WAIT;
    let answers = dns_until(
        "web.reno.noos to resolve",
        deadline,
        nodes.server,
        &DNS_BOTH,
        "web.reno.noos",
        DNS_A,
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

    // The network's name changing on a member: the new name resolves and the old one is
    // NXDOMAIN over UDP and TCP, within one deadline that covers the name's travel too.
    nodes.inviter.node().set_network_name(Some("granite"));
    let deadline = Instant::now() + DNS_WAIT;
    let answers = dns_until(
        "web.granite.noos to resolve",
        deadline,
        nodes.server,
        &DNS_BOTH,
        "web.granite.noos",
        DNS_A,
        is_a_record,
    );
    assert_eq!(answers[0].address, Some(web), "the name keeps its address");
    dns_until(
        "web.reno.noos to be NXDOMAIN",
        deadline,
        nodes.server,
        &DNS_BOTH,
        "web.reno.noos",
        DNS_A,
        is_nx_domain,
    );
    assert_eq!(
        dns_shown(&mut nodes.run, "web").0,
        web,
        "the listing shows it"
    );

    // A service's port changing: the lookup keeps giving the address within one deadline, and
    // the listing shows the new port with the same address.
    let moved = free_port();
    dns_command(
        &mut nodes.run,
        &["expose", "web", &crate::services::tcp(moved)],
    );
    let deadline = Instant::now() + DNS_WAIT;
    let answers = dns_until(
        "web.granite.noos to resolve after the port change",
        deadline,
        nodes.server,
        &DNS_BOTH,
        "web.granite.noos",
        DNS_A,
        is_a_record,
    );
    assert_eq!(answers[0].address, Some(web), "the port leaves the address");
    assert_eq!(
        dns_shown(&mut nodes.run, "web"),
        (web, moved),
        "the listing shows the new port"
    );

    // A service going away: the lookup is NXDOMAIN over UDP and TCP within one deadline.
    dns_command(&mut nodes.run, &["unexpose", "web"]);
    let deadline = Instant::now() + DNS_WAIT;
    dns_until(
        "web.granite.noos to be NXDOMAIN",
        deadline,
        nodes.server,
        &DNS_BOTH,
        "web.granite.noos",
        DNS_A,
        is_nx_domain,
    );

    // A service coming back, at a port of its own: the lookup resolves within one deadline, to
    // the address it had, which the listing shows again.
    let back = free_port();
    dns_command(
        &mut nodes.run,
        &["expose", "web", &crate::services::tcp(back)],
    );
    let deadline = Instant::now() + DNS_WAIT;
    let answers = dns_until(
        "web.granite.noos to resolve again",
        deadline,
        nodes.server,
        &DNS_BOTH,
        "web.granite.noos",
        DNS_A,
        is_a_record,
    );
    assert_eq!(answers[0].address, Some(web), "the name keeps its address");
    assert_eq!(
        dns_shown(&mut nodes.run, "web"),
        (web, back),
        "the listing shows the address and the port"
    );
}

/// When the port a query listener couldn't bind is freed, the node answers there again within
/// 10 seconds on its own: while the port is held, `noos dns` says `not answering`, which says
/// the bind was tried and failed; once it is free, a UDP probe and a TCP probe get answers
/// inside one deadline, before any status command asks the node to try again, and `noos dns`,
/// after the probes, says the node answers there.
#[test]
fn a_freed_port_is_answered_on_without_a_status_command() {
    let server = v4(dns_port());
    // Something else holds the port, over UDP and TCP, until the test frees it.
    let held_udp = UdpSocket::bind(server).expect("hold the UDP port");
    let held_tcp = TcpListener::bind(server).expect("hold the TCP port");

    let mut run = Noos::new();
    run.env(ENV_DNS_ADDRESS, server.to_string());
    dns_command(&mut run, &["dns", "on"]);

    // While the port is held, the node says it isn't answering there: the bind was tried and
    // failed, and the next round tries again on its own.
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

    // The port is free: the node answers there within 10 seconds, probed directly, over UDP
    // and TCP, before any status command asks it to try the bind again.
    drop(held_udp);
    drop(held_tcp);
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

    // And `noos dns`, after the probes, says the node answers there.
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
