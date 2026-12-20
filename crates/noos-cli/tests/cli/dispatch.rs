//! Parsed commands reach their own handler with the right arguments.
//!
//! Runs [`noos_cli::run`] in-process with a recording handler, so this checks routing
//! and argument parsing without depending on what handlers print.

use std::io::{self, Write};

use clap::Parser;
use clap::error::ErrorKind;
use std::ffi::OsString;

use noos_cli::{
    AcceptRunsAction, AcceptRunsArgs, AcceptRunsNode, Address, Cli, ConnectArgs, DnsAction,
    DnsArgs, ExposeArgs, ForwardArgs, ForwardTarget, Handler, JoinArgs, NameArgs, NetNameArgs,
    NodeArg, PingArgs, RemoveArgs, RunArgs, StartArgs, UnexposeArgs, run,
};

use crate::common::{OTHER_HEX, SAMPLE_INVITE, SPECS, STRANGER_HEX, sample_code_with_addr};

/// A handler call, with the arguments it received.
#[derive(Debug, PartialEq, Eq)]
enum Call {
    AcceptRuns(AcceptRunsArgs),
    Connect(ConnectArgs),
    Dns(DnsArgs),
    Expose(ExposeArgs),
    Exposed,
    Forward(ForwardArgs),
    Invite,
    Join(JoinArgs),
    Leave,
    Name(NameArgs),
    Net,
    NetName(NetNameArgs),
    Ping(PingArgs),
    Remove(RemoveArgs),
    Resources,
    Run(RunArgs),
    Services,
    Start(StartArgs),
    Status,
    Stop,
    Unexpose(UnexposeArgs),
}

impl Call {
    fn command_name(&self) -> &'static str {
        match self {
            Call::AcceptRuns(_) => "accept-runs",
            Call::Connect(_) => "connect",
            Call::Dns(_) => "dns",
            Call::Expose(_) => "expose",
            Call::Exposed => "exposed",
            Call::Forward(_) => "forward",
            Call::Invite => "invite",
            Call::Join(_) => "join",
            Call::Leave => "leave",
            Call::Name(_) => "name",
            Call::Net | Call::NetName(_) => "net",
            Call::Ping(_) => "ping",
            Call::Remove(_) => "remove",
            Call::Resources => "resources",
            Call::Run(_) => "run",
            Call::Services => "services",
            Call::Start(_) => "start",
            Call::Status => "status",
            Call::Stop => "stop",
            Call::Unexpose(_) => "unexpose",
        }
    }
}

/// Records every call and writes nothing.
#[derive(Default)]
struct Recorder {
    calls: Vec<Call>,
}

impl Handler for Recorder {
    fn accept_runs(&mut self, args: &AcceptRunsArgs, _out: &mut dyn Write) -> io::Result<()> {
        self.calls.push(Call::AcceptRuns(args.clone()));
        Ok(())
    }

    fn connect(&mut self, args: &ConnectArgs, _out: &mut dyn Write) -> io::Result<()> {
        self.calls.push(Call::Connect(args.clone()));
        Ok(())
    }

    fn dns(&mut self, args: &DnsArgs, _out: &mut dyn Write) -> io::Result<()> {
        self.calls.push(Call::Dns(args.clone()));
        Ok(())
    }

    fn run(&mut self, args: &RunArgs, _out: &mut dyn Write) -> io::Result<()> {
        self.calls.push(Call::Run(args.clone()));
        Ok(())
    }

    fn expose(&mut self, args: &ExposeArgs, _out: &mut dyn Write) -> io::Result<()> {
        self.calls.push(Call::Expose(args.clone()));
        Ok(())
    }

    fn exposed(&mut self, _out: &mut dyn Write) -> io::Result<()> {
        self.calls.push(Call::Exposed);
        Ok(())
    }

    fn forward(&mut self, args: &ForwardArgs, _out: &mut dyn Write) -> io::Result<()> {
        self.calls.push(Call::Forward(args.clone()));
        Ok(())
    }

    fn invite(&mut self, _out: &mut dyn Write) -> io::Result<()> {
        self.calls.push(Call::Invite);
        Ok(())
    }

    fn join(&mut self, args: &JoinArgs, _out: &mut dyn Write) -> io::Result<()> {
        self.calls.push(Call::Join(args.clone()));
        Ok(())
    }

    fn leave(&mut self, _out: &mut dyn Write) -> io::Result<()> {
        self.calls.push(Call::Leave);
        Ok(())
    }

    fn name(&mut self, args: &NameArgs, _out: &mut dyn Write) -> io::Result<()> {
        self.calls.push(Call::Name(args.clone()));
        Ok(())
    }

    fn net(&mut self, _out: &mut dyn Write) -> io::Result<()> {
        self.calls.push(Call::Net);
        Ok(())
    }

    fn net_name(&mut self, args: &NetNameArgs, _out: &mut dyn Write) -> io::Result<()> {
        self.calls.push(Call::NetName(args.clone()));
        Ok(())
    }

    fn ping(&mut self, args: &PingArgs, _out: &mut dyn Write) -> io::Result<()> {
        self.calls.push(Call::Ping(args.clone()));
        Ok(())
    }

    fn remove(&mut self, args: &RemoveArgs, _out: &mut dyn Write) -> io::Result<()> {
        self.calls.push(Call::Remove(args.clone()));
        Ok(())
    }

    fn resources(&mut self, _out: &mut dyn Write) -> io::Result<()> {
        self.calls.push(Call::Resources);
        Ok(())
    }

    fn services(&mut self, _out: &mut dyn Write) -> io::Result<()> {
        self.calls.push(Call::Services);
        Ok(())
    }

    fn start(&mut self, args: &StartArgs, _out: &mut dyn Write) -> io::Result<()> {
        self.calls.push(Call::Start(args.clone()));
        Ok(())
    }

    fn status(&mut self, _out: &mut dyn Write) -> io::Result<()> {
        self.calls.push(Call::Status);
        Ok(())
    }

    fn stop(&mut self, _out: &mut dyn Write) -> io::Result<()> {
        self.calls.push(Call::Stop);
        Ok(())
    }

    fn unexpose(&mut self, args: &UnexposeArgs, _out: &mut dyn Write) -> io::Result<()> {
        self.calls.push(Call::Unexpose(args.clone()));
        Ok(())
    }
}

/// Parses `noos <args>` and runs it against a fresh recorder.
fn calls_for(args: &[&str]) -> Vec<Call> {
    let cli = Cli::try_parse_from(std::iter::once("noos").chain(args.iter().copied()))
        .unwrap_or_else(|err| panic!("`noos {}` should parse: {err}", args.join(" ")));
    let mut recorder = Recorder::default();
    run(cli, &mut recorder, &mut io::sink()).expect("recorder never fails");
    recorder.calls
}

/// The call `noos join <code>` should make, with the code parsed the way clap parses it.
fn join(code: &str) -> Call {
    Call::Join(JoinArgs {
        invite: code.parse().expect("a sample invite code"),
    })
}

fn ping(node_id: &str) -> Call {
    Call::Ping(PingArgs {
        node_id: node_id.parse().expect("a node id"),
    })
}

fn expose(name: &str, path: &str) -> Call {
    Call::Expose(ExposeArgs {
        name: name.parse().expect("a name"),
        address: Address::Unix(path.into()),
    })
}

fn forward(node_id: &str, name: &str, path: &str) -> Call {
    Call::Forward(ForwardArgs {
        target: noos_cli::ForwardTarget {
            node: Some(node_id.parse().expect("a node id")),
            name: name.parse().expect("a name"),
        },
        address: Address::Unix(path.into()),
    })
}

/// The call `noos connect <target>` should make: `node` is `None` for a name alone.
fn connect(node_id: Option<&str>, name: &str) -> Call {
    Call::Connect(ConnectArgs {
        target: ForwardTarget {
            node: node_id.map(|id| id.parse().expect("a node id")),
            name: name.parse().expect("a name"),
        },
    })
}

fn unexpose(name: &str) -> Call {
    Call::Unexpose(UnexposeArgs {
        name: name.parse().expect("a name"),
    })
}

/// The call `noos accept-runs [add|remove <node_id>]` should make.
fn accept_runs(action: Option<(&str, &str)>) -> Call {
    let action = action.map(|(action, node_id)| {
        let node = AcceptRunsNode {
            node_id: node_id.parse().expect("a node id"),
        };
        match action {
            "add" => AcceptRunsAction::Add(node),
            "remove" => AcceptRunsAction::Remove(node),
            other => panic!("no such action {other}"),
        }
    });
    Call::AcceptRuns(AcceptRunsArgs { action })
}

/// The call `noos run <node_id> -- <command...>` should make.
fn run_call(node_id: &str, command: &[&str]) -> Call {
    Call::Run(RunArgs {
        node_id: Some(node_id.parse().expect("a node id")),
        here: false,
        cpus: None,
        memory: None,
        gpu_memory: None,
        command: command.iter().map(OsString::from).collect(),
    })
}

/// The call `noos run --here <node_id> -- <command...>` should make.
fn run_here_call(node_id: &str, command: &[&str]) -> Call {
    Call::Run(RunArgs {
        node_id: Some(node_id.parse().expect("a node id")),
        here: true,
        cpus: None,
        memory: None,
        gpu_memory: None,
        command: command.iter().map(OsString::from).collect(),
    })
}

/// The call `noos run [--cpus <cpus>] [--memory <memory>] [--gpu-memory <gpu_memory>] --
/// <command...>` should make, with the sizes in bytes.
fn run_anywhere_call(
    cpus: Option<u64>,
    memory: Option<u64>,
    gpu_memory: Option<u64>,
    command: &[&str],
) -> Call {
    Call::Run(RunArgs {
        node_id: None,
        here: false,
        cpus,
        memory,
        gpu_memory,
        command: command.iter().map(OsString::from).collect(),
    })
}

/// The call `noos name [<name>] [--clear]` should make.
fn name_call(name: Option<&str>, clear: bool) -> Call {
    Call::Name(NameArgs {
        name: name.map(str::to_owned),
        clear,
    })
}

/// The call `noos net name [<name>] [--clear]` should make.
fn net_name_call(name: Option<&str>, clear: bool) -> Call {
    Call::NetName(NetNameArgs {
        name: name.map(str::to_owned),
        clear,
    })
}

fn remove(node_id: &str) -> Call {
    Call::Remove(RemoveArgs {
        node_id: node_id.parse().expect("a node id"),
    })
}

#[test]
fn every_command_runs_its_own_handler() {
    let target = format!("{STRANGER_HEX}:web");
    let cases = [
        (&["accept-runs"][..], accept_runs(None)),
        (&["connect", &target], connect(Some(STRANGER_HEX), "web")),
        (&["dns"], Call::Dns(DnsArgs { action: None })),
        (&["expose", "web", "web.sock"], expose("web", "web.sock")),
        (&["exposed"], Call::Exposed),
        (
            &["forward", &target, "web.sock"],
            forward(STRANGER_HEX, "web", "web.sock"),
        ),
        (&["invite"], Call::Invite),
        (&["join", SAMPLE_INVITE], join(SAMPLE_INVITE)),
        (&["leave"], Call::Leave),
        (&["name", "forge"], name_call(Some("forge"), false)),
        (&["net"], Call::Net),
        (&["ping", STRANGER_HEX], ping(STRANGER_HEX)),
        (&["remove", STRANGER_HEX], remove(STRANGER_HEX)),
        (&["resources"], Call::Resources),
        (
            &["run", STRANGER_HEX, "--", "uname", "-a"],
            run_call(STRANGER_HEX, &["uname", "-a"]),
        ),
        (&["services"], Call::Services),
        (
            &["start"],
            Call::Start(StartArgs {
                foreground: false,
                detach: false,
                unelevated: false,
            }),
        ),
        (&["status"], Call::Status),
        (&["stop"], Call::Stop),
        (&["unexpose", "web"], unexpose("web")),
    ];

    let covered: Vec<_> = cases.iter().map(|(_, call)| call.command_name()).collect();
    let all: Vec<_> = SPECS.iter().map(|spec| spec.name).collect();
    assert_eq!(covered, all, "every command needs a dispatch case");

    for (args, expected) in cases {
        assert_eq!(calls_for(args), [expected], "`noos {}`", args.join(" "));
    }
}

/// `noos dns on` and `noos dns off` reach the `noos dns` handler with their action.
#[test]
fn dns_receives_on_and_off() {
    assert_eq!(
        calls_for(&["dns", "on"]),
        [Call::Dns(DnsArgs {
            action: Some(DnsAction::On)
        })],
    );
    assert_eq!(
        calls_for(&["dns", "off"]),
        [Call::Dns(DnsArgs {
            action: Some(DnsAction::Off)
        })],
    );
}

/// `--foreground` reaches the same handler as `noos start`, with the flag set.
#[test]
fn start_receives_the_foreground_flag() {
    assert_eq!(
        calls_for(&["start", "--foreground"]),
        [Call::Start(StartArgs {
            foreground: true,
            detach: false,
            unelevated: false,
        })],
    );
}

/// `--detach`, the hidden flag of the node `noos start` starts in the background, reaches the
/// handler with `--foreground`, and is a usage error without it.
#[test]
fn start_receives_the_detach_flag_only_with_foreground() {
    assert_eq!(
        calls_for(&["start", "--foreground", "--detach"]),
        [Call::Start(StartArgs {
            foreground: true,
            detach: true,
            unelevated: false,
        })],
    );
    assert!(
        Cli::try_parse_from(["noos", "start", "--detach"]).is_err(),
        "--detach without --foreground",
    );
}

/// `--unelevated`, the hidden flag of the node `noos start --foreground` starts again without
/// administrator rights from an elevated shell on Windows, reaches the handler with
/// `--foreground`, and is a usage error without it.
#[test]
fn start_receives_the_unelevated_flag_only_with_foreground() {
    assert_eq!(
        calls_for(&["start", "--foreground", "--unelevated"]),
        [Call::Start(StartArgs {
            foreground: true,
            detach: false,
            unelevated: true,
        })],
    );
    assert!(
        Cli::try_parse_from(["noos", "start", "--unelevated"]).is_err(),
        "--unelevated without --foreground",
    );
}

/// Values that are easy to mangle: whitespace, non-ASCII, and values that look like
/// flags (only passable after `--`).
const TRICKY_VALUES: &[&[&str]] = &[
    &["abc123"],
    &["with space"],
    &["nöde-ünïcödé"],
    &["--", "-starts-with-dash"],
    &["--", "--looks-like-a-flag"],
];

/// The value a positional should receive: the last token, after any `--`.
fn value_of(tokens: &[&str]) -> String {
    tokens.last().unwrap().to_string()
}

/// Codes clap has to accept: one with no addresses behind it, one with a direct address,
/// the two shapes a real `noos invite` output can have.
fn sample_codes() -> Vec<String> {
    vec![
        SAMPLE_INVITE.to_owned(),
        sample_code_with_addr(OTHER_HEX, 12345),
    ]
}

#[test]
fn join_receives_the_invite_it_was_given() {
    for code in sample_codes() {
        let calls = calls_for(&["join", &code]);
        assert_eq!(calls, [join(&code)], "`noos join {code}`");

        // What the handler holds prints back as what was typed, so a code can be copied out
        // of `noos invite` and pasted into `noos join` untouched.
        let Call::Join(args) = &calls[0] else {
            panic!("join should reach the join handler: {calls:?}");
        };
        assert_eq!(args.invite.to_string(), code, "the code, round-tripped");
    }
}

/// clap's refusal of a positional whose value the command's own parser rejects: exit 2, clap's own
/// words, and the refused value named in them.
///
/// `noos join` and `noos ping` each parse their argument into a type of its own, so both refuse a
/// value that way, before a handler or a node is involved anywhere.
fn assert_value_refused(command: &str, tokens: &[&str]) {
    let args: Vec<_> = std::iter::once(command)
        .chain(tokens.iter().copied())
        .collect();
    let err = Cli::try_parse_from(std::iter::once("noos").chain(args.iter().copied()))
        .expect_err("a value the command's parser rejects must not parse");

    assert_eq!(
        err.kind(),
        ErrorKind::ValueValidation,
        "`noos {}` should be refused as a bad argument: {err}",
        args.join(" "),
    );
    assert!(
        err.to_string().contains(&value_of(tokens)),
        "the complaint should name the value it refused: {err}",
    );
    assert_eq!(err.exit_code(), USAGE_ERROR, "`noos {}`", args.join(" "));
}

/// clap's exit code for usage errors.
const USAGE_ERROR: i32 = 2;

/// An argument that is not an invite never reaches a handler, which is where `join.rs`'s exit code
/// 2 comes from.
#[test]
fn join_refuses_a_value_that_is_not_an_invite() {
    for tokens in TRICKY_VALUES {
        assert_value_refused("join", tokens);
    }
}

/// Node IDs clap has to accept, both printed the way `noos net` prints them and both belonging to
/// no node these tests run.
fn sample_ids() -> Vec<String> {
    vec![STRANGER_HEX.to_owned(), OTHER_HEX.to_owned()]
}

#[test]
fn ping_receives_the_node_id_it_was_given() {
    for id in sample_ids() {
        let calls = calls_for(&["ping", &id]);
        assert_eq!(calls, [ping(&id)], "`noos ping {id}`");

        // What the handler holds prints back as what was typed, which is what lets the ID a person
        // read off `noos net` be pasted into `noos ping`.
        let Call::Ping(args) = &calls[0] else {
            panic!("ping should reach the ping handler: {calls:?}");
        };
        assert_eq!(args.node_id.to_string(), id, "the node ID, round-tripped");
    }
}

/// Values that are neither a full node ID nor a node's name: not 1 to 32 lowercase letters, digits
/// and `-`, or starting or ending with `-`, and not 64 lowercase hex characters either.
const NOT_NODES: &[&[&str]] = &[
    &[""],
    &["with space"],
    &["nöde-ünïcödé"],
    &["Forge"],
    &["forge_1"],
    &["forge.local"],
    &["forge-"],
    &["forge:web"],
    // 33 characters: too long for a name, too short for an ID.
    &["abcdefghijklmnopqrstuvwxyz0123456"],
    // 64 characters, hex, and in capitals.
    &["AE58FF8833241AC82D6FF7611046ED67B5072D142C588D0063E942D9A75502B6"],
    &["--", "-starts-with-dash"],
    &["--", "--looks-like-a-flag"],
];

/// Names a node may have, which every command that takes a `<NODE_ID>` takes too: 1 to 32
/// lowercase letters, digits and `-`, not starting or ending with `-`. A prefix of a node ID is a
/// name like any other, not a prefix.
const NODE_NAMES: &[&str] = &[
    "a",
    "0",
    "forge",
    "laptop-2",
    "a--b",
    "abc123",
    "ae58ff8833",
    // 32 characters, the most a name may have.
    "abcdefghijklmnopqrstuvwxyz012345",
];

/// Something that is neither a node ID nor a name is refused the same way an invite that is not one
/// is, because `noos ping` takes its argument as a node rather than as a string to pass on.
#[test]
fn ping_refuses_a_value_that_is_not_a_node_id_or_a_name() {
    for tokens in NOT_NODES {
        assert_value_refused("ping", tokens);
    }
}

/// `noos ping <NAME>` reaches the ping handler with the name, which reads back as it was given.
#[test]
fn ping_receives_the_name_it_was_given() {
    for name in NODE_NAMES {
        let calls = calls_for(&["ping", name]);
        assert_eq!(
            calls,
            [Call::Ping(PingArgs {
                node_id: NodeArg::Name(name.parse().expect("a node name")),
            })],
            "`noos ping {name}`"
        );
        let Call::Ping(args) = &calls[0] else {
            panic!("ping should reach the ping handler: {calls:?}");
        };
        assert_eq!(args.node_id.to_string(), *name, "the name, round-tripped");
    }
}

/// A full node ID is a node ID, never a name, and anything shorter is a name, never an ID.
#[test]
fn a_full_node_id_is_an_id_and_a_name_is_a_name() {
    let id: NodeArg = STRANGER_HEX.parse().expect("a node ID");
    assert_eq!(id, NodeArg::Id(STRANGER_HEX.parse().expect("a node ID")));

    let name: NodeArg = STRANGER_HEX[..32].parse().expect("a name");
    assert_eq!(
        name,
        NodeArg::Name(STRANGER_HEX[..32].parse().expect("a name"))
    );
}

#[test]
fn remove_receives_the_node_id_it_was_given() {
    for id in sample_ids() {
        let calls = calls_for(&["remove", &id]);
        assert_eq!(calls, [remove(&id)], "`noos remove {id}`");

        let Call::Remove(args) = &calls[0] else {
            panic!("remove should reach the remove handler: {calls:?}");
        };
        assert_eq!(args.node_id.to_string(), id, "the node ID, round-tripped");
    }
}

/// `noos remove` takes a full node ID or a name, as `noos net` prints them, the way `noos ping`
/// does: anything else is a usage error before a handler or a node is involved.
#[test]
fn remove_refuses_a_value_that_is_not_a_node_id_or_a_name() {
    for tokens in NOT_NODES {
        assert_value_refused("remove", tokens);
    }
}

/// `noos remove <NAME>` reaches the remove handler with the name.
#[test]
fn remove_receives_the_name_it_was_given() {
    for name in NODE_NAMES {
        assert_eq!(
            calls_for(&["remove", name]),
            [Call::Remove(RemoveArgs {
                node_id: NodeArg::Name(name.parse().expect("a node name")),
            })],
            "`noos remove {name}`"
        );
    }
}

/// Names a socket may have: 1 to 32 lowercase ASCII letters, digits and `-`, starting with a
/// letter.
const GOOD_NAMES: &[&str] = &[
    "a",
    "web",
    "postgres-2",
    "z-",
    // 32 characters, the most a name may have.
    "abcdefghijklmnopqrstuvwxyz012345",
];

/// Names a socket may not have: empty, too long, not starting with a letter, or with a
/// character other than a lowercase ASCII letter, a digit or `-`.
const BAD_NAMES: &[&[&str]] = &[
    &[""],
    // 33 characters.
    &["abcdefghijklmnopqrstuvwxyz0123456"],
    &["1web"],
    &["--", "-web"],
    &["Web"],
    &["web_1"],
    &["web.sock"],
    &["with space"],
    &["wéb"],
    &["web:1"],
];

#[test]
fn expose_receives_the_name_and_path_it_was_given() {
    for name in GOOD_NAMES {
        for path in ["web.sock", "/tmp/web.sock", "../with space/web.sock"] {
            assert_eq!(
                calls_for(&["expose", name, path]),
                [expose(name, path)],
                "`noos expose {name} {path}`",
            );
        }
    }
}

/// A name that isn't one is a usage error, exit 2, for every command that takes one, before a
/// handler or a node is involved.
#[test]
fn a_name_that_is_not_valid_is_refused() {
    for tokens in BAD_NAMES {
        let name = value_of(tokens);
        let mut expose_args = tokens.to_vec();
        expose_args.push("web.sock");

        assert_value_refused_named("expose", &expose_args, &name);
        assert_value_refused("unexpose", tokens);
    }
}

#[test]
fn unexpose_receives_the_name_it_was_given() {
    for name in GOOD_NAMES {
        assert_eq!(
            calls_for(&["unexpose", name]),
            [unexpose(name)],
            "`noos unexpose {name}`"
        );
    }
}

#[test]
fn forward_receives_the_node_name_and_path_it_was_given() {
    for id in sample_ids() {
        for name in GOOD_NAMES {
            let target = format!("{id}:{name}");
            let calls = calls_for(&["forward", &target, "web.sock"]);
            assert_eq!(
                calls,
                [forward(&id, name, "web.sock")],
                "`noos forward {target}`"
            );
        }
    }
}

/// `noos forward <NODE>:<NAME> <PATH>` takes a node's name where it takes its ID, and still tells
/// the node from the socket's name by the `:`.
#[test]
fn forward_receives_a_node_name_and_a_socket_name() {
    for node in NODE_NAMES {
        let target = format!("{node}:web");
        assert_eq!(
            calls_for(&["forward", &target, "web.sock"]),
            [Call::Forward(ForwardArgs {
                target: noos_cli::ForwardTarget {
                    node: Some(NodeArg::Name(node.parse().expect("a node name"))),
                    name: "web".parse().expect("a name"),
                },
                address: Address::Unix("web.sock".into()),
            })],
            "`noos forward {target}`"
        );
    }
}

/// A target with a `:` that isn't a full node ID or a node's name, as `noos net` prints them, then
/// `:`, then a valid name, is a usage error, exit 2, and so is one without a `:` that isn't a valid
/// name.
#[test]
fn forward_refuses_a_target_that_is_not_a_node_id_and_a_name() {
    let upper = STRANGER_HEX.to_uppercase();
    let targets = [
        STRANGER_HEX.to_owned(),
        format!("{STRANGER_HEX}:"),
        format!("{STRANGER_HEX}:Web"),
        format!("{STRANGER_HEX}:web:1"),
        format!("{upper}:web"),
        ":web".to_owned(),
        format!("{STRANGER_HEX} :web"),
        "Forge:web".to_owned(),
        "forge-:web".to_owned(),
        "forge_1:web".to_owned(),
        "abcdefghijklmnopqrstuvwxyz0123456:web".to_owned(),
        "forge:".to_owned(),
        "forge:Web".to_owned(),
    ];

    for target in &targets {
        assert_value_refused_named("forward", &[target, "web.sock"], target);
    }
}

/// `noos forward <NAME> <PATH>`, with no node ID, reaches the forward handler with the name alone.
#[test]
fn forward_receives_a_name_without_a_node_id() {
    for name in GOOD_NAMES {
        let calls = calls_for(&["forward", name, "web.sock"]);
        assert_eq!(
            calls,
            [Call::Forward(ForwardArgs {
                target: noos_cli::ForwardTarget {
                    node: None,
                    name: name.parse().expect("a name"),
                },
                address: Address::Unix("web.sock".into()),
            })],
            "`noos forward {name}`"
        );
    }
}

/// A name alone that isn't a valid name is a usage error, exit 2, naming what it refused.
#[test]
fn forward_refuses_a_name_alone_that_is_not_valid() {
    for tokens in BAD_NAMES {
        let name = value_of(tokens);
        // Text with a `:` is a node ID and a name, which the test above covers.
        if name.contains(':') {
            continue;
        }
        let mut args = tokens.to_vec();
        args.push("web.sock");
        assert_value_refused_named("forward", &args, &name);
    }
}

/// `noos connect <NODE_ID>:<NAME>` reaches the connect handler with the node and the name, as
/// `noos forward` takes them.
#[test]
fn connect_receives_the_node_and_name_it_was_given() {
    for id in sample_ids() {
        for name in GOOD_NAMES {
            let target = format!("{id}:{name}");
            assert_eq!(
                calls_for(&["connect", &target]),
                [connect(Some(&id), name)],
                "`noos connect {target}`"
            );
        }
    }
}

/// `noos connect <NAME>`, with no node ID, reaches the connect handler with the name alone.
#[test]
fn connect_receives_a_name_without_a_node_id() {
    for name in GOOD_NAMES {
        assert_eq!(
            calls_for(&["connect", name]),
            [connect(None, name)],
            "`noos connect {name}`"
        );
    }
}

/// A target `noos forward` refuses, `noos connect` refuses too, as a usage error, exit 2, naming
/// it: with a `:`, anything but a full node ID, as `noos net` prints it, or a node's name, then
/// `:`, then a valid name; without one, anything but a valid name.
#[test]
fn connect_refuses_a_target_that_is_not_a_node_id_and_a_name() {
    let upper = STRANGER_HEX.to_uppercase();
    let targets = [
        STRANGER_HEX.to_owned(),
        format!("{STRANGER_HEX}:"),
        format!("{STRANGER_HEX}:Web"),
        format!("{STRANGER_HEX}:web:1"),
        format!("{upper}:web"),
        ":web".to_owned(),
        format!("{STRANGER_HEX} :web"),
        "Forge:web".to_owned(),
        "forge-:web".to_owned(),
        "forge_1:web".to_owned(),
        "abcdefghijklmnopqrstuvwxyz0123456:web".to_owned(),
        "forge:".to_owned(),
        "forge:Web".to_owned(),
    ];
    for target in &targets {
        assert_value_refused_named("connect", &[target], target);
    }

    for tokens in BAD_NAMES {
        let name = value_of(tokens);
        assert_value_refused_named("connect", tokens, &name);
    }
}

/// [`assert_value_refused`] for a value that isn't the last argument.
fn assert_value_refused_named(command: &str, tokens: &[&str], value: &str) {
    let args: Vec<_> = std::iter::once(command)
        .chain(tokens.iter().copied())
        .collect();
    let err = Cli::try_parse_from(std::iter::once("noos").chain(args.iter().copied()))
        .expect_err("a value the command's parser rejects must not parse");

    assert_eq!(
        err.kind(),
        ErrorKind::ValueValidation,
        "`noos {}` should be refused as a bad argument: {err}",
        args.join(" "),
    );
    assert!(
        err.to_string().contains(value),
        "the complaint should name the value it refused: {err}",
    );
    assert_eq!(err.exit_code(), USAGE_ERROR, "`noos {}`", args.join(" "));
}

/// TCP addresses `noos expose` and `noos forward` take: `tcp:`, then an IPv4 address, an IPv6
/// address in brackets, or `localhost`, then `:` and a port from 1 to 65535. Whether `noos forward`
/// may listen there is its handler's to say, not the parser's.
const GOOD_TCP: &[&str] = &[
    "tcp:127.0.0.1:1",
    "tcp:127.0.0.1:65535",
    "tcp:10.0.0.5:8080",
    "tcp:0.0.0.0:80",
    "tcp:[::1]:11434",
    "tcp:[fe80::1:2]:80",
    "tcp:[0:0:0:0:0:0:0:1]:80",
    "tcp:localhost:11434",
];

/// Text starting with `tcp:` that isn't of that form: a missing or bad host, a missing port, a
/// port of 0, above 65535 or with a leading zero or sign, an IPv6 address without brackets, a
/// hostname other than `localhost`, or anything more.
const BAD_TCP: &[&str] = &[
    "tcp:",
    "tcp::80",
    "tcp:127.0.0.1",
    "tcp:127.0.0.1:",
    "tcp:127.0.0.1:0",
    "tcp:127.0.0.1:080",
    "tcp:127.0.0.1:65536",
    "tcp:127.0.0.1:99999999999",
    "tcp:127.0.0.1:+80",
    "tcp:127.0.0.1:-1",
    "tcp:127.0.0.1:8o",
    "tcp:127.0.0.1:80:80",
    "tcp:127.0.0.01:80",
    "tcp:1.2.3:80",
    "tcp:256.0.0.1:80",
    "tcp:::1:80",
    "tcp:[::1]",
    "tcp:[::1]80",
    "tcp:[::1:80",
    "tcp:[127.0.0.1]:80",
    "tcp:[fe80::1%1]:80",
    "tcp:host:80",
    "tcp:LOCALHOST:80",
    "tcp:localhost.:80",
    "tcp: localhost:80",
    "tcp:localhost :80",
];

/// The call `noos expose web <address>` should make, with a TCP address.
fn expose_tcp(address: &str) -> Call {
    Call::Expose(ExposeArgs {
        name: "web".parse().expect("a name"),
        address: Address::Tcp(address.parse().expect("a TCP address")),
    })
}

/// `noos expose` takes a TCP address where it takes a path, and keeps it as it was given.
#[test]
fn expose_receives_a_tcp_address_as_given() {
    for address in GOOD_TCP {
        let calls = calls_for(&["expose", "web", address]);
        assert_eq!(calls, [expose_tcp(address)], "`noos expose web {address}`");

        let Call::Expose(args) = &calls[0] else {
            panic!("expose should reach the expose handler: {calls:?}");
        };
        assert_eq!(args.address.to_string(), *address, "the address as given");
    }
}

/// `noos forward` takes a TCP address where it takes a path, and keeps it as it was given.
#[test]
fn forward_receives_a_tcp_address_as_given() {
    let target = format!("{STRANGER_HEX}:web");
    for address in GOOD_TCP {
        let calls = calls_for(&["forward", &target, address]);
        assert_eq!(
            calls,
            [Call::Forward(ForwardArgs {
                target: target.parse().expect("a target"),
                address: Address::Tcp(address.parse().expect("a TCP address")),
            })],
            "`noos forward {target} {address}`"
        );

        let Call::Forward(args) = &calls[0] else {
            panic!("forward should reach the forward handler: {calls:?}");
        };
        assert_eq!(args.address.to_string(), *address, "the address as given");
    }
}

/// Text starting with `tcp:` that isn't a TCP address of the stated form is a usage error, exit 2,
/// for both commands, rather than a path.
#[test]
fn text_starting_with_tcp_that_is_not_an_address_is_refused() {
    let target = format!("{STRANGER_HEX}:web");
    for address in BAD_TCP {
        assert_value_refused_named("expose", &["web", address], address);
        assert_value_refused_named("forward", &[&target, address], address);
    }
}

/// Text that only looks like the start of a TCP address is still a path.
#[test]
fn text_not_starting_with_tcp_is_a_path() {
    let target = format!("{STRANGER_HEX}:web");
    for path in ["TCP:127.0.0.1:80", "tcp", "./tcp:127.0.0.1:80", "tcp.sock"] {
        assert_eq!(calls_for(&["expose", "web", path]), [expose("web", path)]);
        assert_eq!(
            calls_for(&["forward", &target, path]),
            [forward(STRANGER_HEX, "web", path)]
        );
    }
}

/// `noos run` hands its handler the member's ID and, after `--`, the command and its arguments
/// exactly as given: spaces, quotes, globs, variables, empty arguments and what looks like a flag
/// are the command's, not a shell's or noos's own.
#[test]
fn run_receives_the_node_id_and_the_command_as_given() {
    for id in sample_ids() {
        for command in [
            &["uname"][..],
            &[
                "echo",
                "two words",
                "",
                "'quoted'",
                "\"double\"",
                "*",
                "$HOME",
                "nöde",
            ],
            &["ls", "--help", "-l", "--", "-"],
            &["--", "starts-with-dashes"],
            &["run", "--", "x"],
        ] {
            let mut args = vec!["run", id.as_str(), "--"];
            args.extend(command);
            assert_eq!(
                calls_for(&args),
                [run_call(&id, command)],
                "`noos {}`",
                args.join(" ")
            );
        }
    }
}

/// `noos run --here` tells its handler to run in a copy of the current folder, wherever the flag is
/// before `--`; after `--`, `--here` is the command's own.
#[test]
fn run_receives_here_before_the_command() {
    for id in sample_ids() {
        assert_eq!(
            calls_for(&["run", "--here", &id, "--", "make", "test"]),
            [run_here_call(&id, &["make", "test"])]
        );
        assert_eq!(
            calls_for(&["run", &id, "--here", "--", "make"]),
            [run_here_call(&id, &["make"])]
        );
        assert_eq!(
            calls_for(&["run", &id, "--", "echo", "--here"]),
            [run_call(&id, &["echo", "--here"])]
        );
    }
}

/// `noos run <NAME> -- <COMMAND>` reaches the run handler with the member's name, with or without
/// `--here`.
#[test]
fn run_receives_a_node_name_and_the_command() {
    for name in NODE_NAMES {
        let node = Some(NodeArg::Name(name.parse().expect("a node name")));
        assert_eq!(
            calls_for(&["run", name, "--", "uname", "-a"]),
            [Call::Run(RunArgs {
                node_id: node.clone(),
                here: false,
                cpus: None,
                memory: None,
                gpu_memory: None,
                command: vec!["uname".into(), "-a".into()],
            })],
            "`noos run {name}`"
        );
        assert_eq!(
            calls_for(&["run", "--here", name, "--", "make"]),
            [Call::Run(RunArgs {
                node_id: node,
                here: true,
                cpus: None,
                memory: None,
                gpu_memory: None,
                command: vec!["make".into()],
            })],
            "`noos run --here {name}`"
        );
    }
}

/// `noos run` takes the member's full ID or name, as `noos net` prints them, and a command after
/// `--`: anything else is a usage error before a handler or a node is involved.
#[test]
fn run_refuses_what_is_not_a_full_node_id_and_a_command() {
    let upper = STRANGER_HEX.to_uppercase();
    let refused: &[&[&str]] = &[
        &["run"],
        &["run", STRANGER_HEX],
        &["run", STRANGER_HEX, "--"],
        &["run", STRANGER_HEX, "uname"],
        &["run", STRANGER_HEX, "uname", "--", "-a"],
        &["run", &upper, "--", "uname"],
        &["run", "Forge", "--", "uname"],
        &["run", "forge-", "--", "uname"],
        &["run", "forge", "--cpus", "1", "--", "uname"],
        &["run", "--"],
        &["run", "uname"],
    ];

    for args in refused {
        let err = Cli::try_parse_from(std::iter::once("noos").chain(args.iter().copied()))
            .expect_err("not a member and a command");
        assert!(
            err.use_stderr(),
            "`noos {}` is an error: {err}",
            args.join(" ")
        );
    }
}

/// `noos run` without a node ID hands its handler the requirements given, sizes in bytes, and the
/// command, wherever the options are before `--`; after `--`, they are the command's own.
#[test]
fn run_without_a_node_id_receives_its_requirements_and_the_command() {
    const GIB: u64 = 1 << 30;

    assert_eq!(
        calls_for(&["run", "--", "make", "test"]),
        [run_anywhere_call(None, None, None, &["make", "test"])]
    );
    assert_eq!(
        calls_for(&[
            "run",
            "--cpus",
            "4",
            "--memory",
            "16GiB",
            "--gpu-memory",
            "512MiB",
            "--",
            "train"
        ]),
        [run_anywhere_call(
            Some(4),
            Some(16 * GIB),
            Some(512 << 20),
            &["train"]
        )]
    );
    assert_eq!(
        calls_for(&["run", "--memory=2TiB", "--cpus=1", "--", "x"]),
        [run_anywhere_call(Some(1), Some(2 << 40), None, &["x"])]
    );
    assert_eq!(
        calls_for(&["run", "--gpu-memory", "0B", "--", "x"]),
        [run_anywhere_call(None, None, Some(0), &["x"])]
    );
    assert_eq!(
        calls_for(&["run", "--", "echo", "--cpus", "4", "--here"]),
        [run_anywhere_call(
            None,
            None,
            None,
            &["echo", "--cpus", "4", "--here"]
        )]
    );
}

/// `--cpus` takes a whole number from 1, and `--memory` and `--gpu-memory` a whole number and a
/// unit; they go only without a node ID, and `--here` only with one. Anything else is a usage
/// error, before a handler or a node is involved.
#[test]
fn run_refuses_requirements_that_are_not_valid_or_go_with_a_node_id() {
    let refused: &[&[&str]] = &[
        &["run", "--cpus", "0", "--", "x"],
        &["run", "--cpus", "-1", "--", "x"],
        &["run", "--cpus", "1.5", "--", "x"],
        &["run", "--cpus", "four", "--", "x"],
        &["run", "--cpus", "", "--", "x"],
        &["run", "--cpus", "--", "x"],
        &["run", "--memory", "16", "--", "x"],
        &["run", "--memory", "16GB", "--", "x"],
        &["run", "--memory", "16gib", "--", "x"],
        &["run", "--memory", "1.5GiB", "--", "x"],
        &["run", "--memory", "16 GiB", "--", "x"],
        &["run", "--memory", "-1GiB", "--", "x"],
        &["run", "--memory", "GiB", "--", "x"],
        &["run", "--gpu-memory", "8PiB", "--", "x"],
        &["run", "--gpu-memory", "8G", "--", "x"],
        &["run", "--cpus", "1", STRANGER_HEX, "--", "x"],
        &["run", STRANGER_HEX, "--memory", "1GiB", "--", "x"],
        &["run", STRANGER_HEX, "--gpu-memory", "1GiB", "--", "x"],
        &["run", "--here", "--", "x"],
        &["run", "--here", "--cpus", "1", "--", "x"],
    ];

    for args in refused {
        let err = Cli::try_parse_from(std::iter::once("noos").chain(args.iter().copied()))
            .expect_err("not a run");
        assert!(
            err.use_stderr(),
            "`noos {}` is an error: {err}",
            args.join(" ")
        );
    }
}

/// `noos accept-runs` lists, `add` and `remove` each take one full node ID or name.
#[test]
fn accept_runs_receives_its_action_and_node_id() {
    let names = NODE_NAMES.iter().map(std::string::ToString::to_string);
    for id in sample_ids().into_iter().chain(names) {
        assert_eq!(calls_for(&["accept-runs"]), [accept_runs(None)]);
        for action in ["add", "remove"] {
            assert_eq!(
                calls_for(&["accept-runs", action, &id]),
                [accept_runs(Some((action, &id)))],
                "`noos accept-runs {action} {id}`"
            );
        }
    }
}

/// Anything else given to `noos accept-runs` is a usage error, exit 2, before a handler or a node
/// is involved.
#[test]
fn accept_runs_refuses_anything_else() {
    let upper = STRANGER_HEX.to_uppercase();
    let refused: &[&[&str]] = &[
        &["accept-runs", "list"],
        &["accept-runs", STRANGER_HEX],
        &["accept-runs", "add"],
        &["accept-runs", "remove"],
        &["accept-runs", "add", "Forge"],
        &["accept-runs", "remove", "forge-"],
        &["accept-runs", "add", &upper],
        &["accept-runs", "add", STRANGER_HEX, OTHER_HEX],
        &["accept-runs", "remove", STRANGER_HEX, "extra"],
        &["accept-runs", "help"],
    ];

    for args in refused {
        let err = Cli::try_parse_from(std::iter::once("noos").chain(args.iter().copied()))
            .expect_err("not an accept-runs command");
        assert_eq!(
            err.exit_code(),
            USAGE_ERROR,
            "`noos {}`: {err}",
            args.join(" ")
        );
    }
}

/// `noos name` reaches its handler with no name, with the name as it was given, or with
/// `--clear`. Whether a name is valid is the handler's to say, in its own words, so a name that
/// isn't valid reaches it too.
#[test]
fn name_receives_the_name_or_clear() {
    assert_eq!(calls_for(&["name"]), [name_call(None, false)]);
    assert_eq!(calls_for(&["name", "--clear"]), [name_call(None, true)]);
    for name in ["forge", "laptop-2", "Forge", "my_box", "", "a-"] {
        assert_eq!(
            calls_for(&["name", name]),
            [name_call(Some(name), false)],
            "`noos name {name}`"
        );
    }
    assert_eq!(
        calls_for(&["name", "--", "-forge"]),
        [name_call(Some("-forge"), false)]
    );
}

/// A name and `--clear` together, or two names, are clap's usage error, exit 2.
#[test]
fn name_refuses_a_name_with_clear_or_two_names() {
    for args in [
        &["name", "forge", "--clear"][..],
        &["name", "--clear", "forge"],
        &["name", "forge", "laptop"],
        &["name", "--clear", "--clear"],
    ] {
        let err = Cli::try_parse_from(std::iter::once("noos").chain(args.iter().copied()))
            .expect_err("not a name command");
        assert_eq!(
            err.exit_code(),
            USAGE_ERROR,
            "`noos {}`: {err}",
            args.join(" ")
        );
    }
}

/// `noos net` alone shows the network, as before, and `noos net name` reaches its own handler: with
/// no name, with a name, and with `--clear`. The name is passed as it was given, so that the
/// handler, not clap, refuses one that isn't valid, in the words `noos net name` has for it.
#[test]
fn net_name_runs_its_own_handler() {
    assert_eq!(calls_for(&["net"]), [Call::Net]);
    assert_eq!(calls_for(&["net", "name"]), [net_name_call(None, false)]);
    assert_eq!(
        calls_for(&["net", "name", "reno"]),
        [net_name_call(Some("reno"), false)]
    );
    assert_eq!(
        calls_for(&["net", "name", "--clear"]),
        [net_name_call(None, true)]
    );
    for name in ["Reno", "reno-", "my_net", ""] {
        assert_eq!(
            calls_for(&["net", "name", name]),
            [net_name_call(Some(name), false)],
            "`noos net name {name:?}`"
        );
    }
    assert_eq!(
        calls_for(&["net", "name", "--", "-reno"]),
        [net_name_call(Some("-reno"), false)]
    );
}

/// Anything else given to `noos net` or `noos net name` is clap's usage error, exit 2, before a
/// handler or a node is involved: a word that isn't a command of `noos net`, `noos net help`, a
/// name with `--clear`, and a second name.
#[test]
fn anything_else_given_to_net_is_a_usage_error() {
    for args in [
        &["net", "names"][..],
        &["net", "help"],
        &["net", "reno"],
        &["net", "name", "reno", "--clear"],
        &["net", "name", "--clear", "reno"],
        &["net", "name", "reno", "home"],
        &["net", "name", "--bogus"],
    ] {
        let err = Cli::try_parse_from(std::iter::once("noos").chain(args.iter().copied()))
            .expect_err(&format!("`noos {}` is a usage error", args.join(" ")));
        assert_eq!(err.exit_code(), 2, "`noos {}`: {err}", args.join(" "));
        assert!(
            !matches!(
                err.kind(),
                ErrorKind::DisplayHelp | ErrorKind::DisplayVersion
            ),
            "`noos {}`: {err}",
            args.join(" ")
        );
    }
}
