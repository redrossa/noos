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

fn calls_for(args: &[&str]) -> Vec<Call> {
    let cli = Cli::try_parse_from(std::iter::once("noos").chain(args.iter().copied()))
        .unwrap_or_else(|err| panic!("`noos {}` should parse: {err}", args.join(" ")));
    let mut recorder = Recorder::default();
    run(cli, &mut recorder, &mut io::sink()).expect("recorder never fails");
    recorder.calls
}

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

fn name_call(name: Option<&str>, clear: bool) -> Call {
    Call::Name(NameArgs {
        name: name.map(str::to_owned),
        clear,
    })
}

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

const TRICKY_VALUES: &[&[&str]] = &[
    &["abc123"],
    &["with space"],
    &["nöde-ünïcödé"],
    &["--", "-starts-with-dash"],
    &["--", "--looks-like-a-flag"],
];

fn value_of(tokens: &[&str]) -> String {
    tokens.last().unwrap().to_string()
}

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

        let Call::Join(args) = &calls[0] else {
            panic!("join should reach the join handler: {calls:?}");
        };
        assert_eq!(args.invite.to_string(), code, "the code, round-tripped");
    }
}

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

const USAGE_ERROR: i32 = 2;

#[test]
fn join_refuses_a_value_that_is_not_an_invite() {
    for tokens in TRICKY_VALUES {
        assert_value_refused("join", tokens);
    }
}

fn sample_ids() -> Vec<String> {
    vec![STRANGER_HEX.to_owned(), OTHER_HEX.to_owned()]
}

#[test]
fn ping_receives_the_node_id_it_was_given() {
    for id in sample_ids() {
        let calls = calls_for(&["ping", &id]);
        assert_eq!(calls, [ping(&id)], "`noos ping {id}`");

        let Call::Ping(args) = &calls[0] else {
            panic!("ping should reach the ping handler: {calls:?}");
        };
        assert_eq!(args.node_id.to_string(), id, "the node ID, round-tripped");
    }
}

const NOT_NODES: &[&[&str]] = &[
    &[""],
    &["with space"],
    &["nöde-ünïcödé"],
    &["Forge"],
    &["forge_1"],
    &["forge.local"],
    &["forge-"],
    &["forge:web"],
    &["abcdefghijklmnopqrstuvwxyz0123456"],
    &["AE58FF8833241AC82D6FF7611046ED67B5072D142C588D0063E942D9A75502B6"],
    &["--", "-starts-with-dash"],
    &["--", "--looks-like-a-flag"],
];

const NODE_NAMES: &[&str] = &[
    "a",
    "0",
    "forge",
    "laptop-2",
    "a--b",
    "abc123",
    "ae58ff8833",
    "abcdefghijklmnopqrstuvwxyz012345",
];

#[test]
fn ping_refuses_a_value_that_is_not_a_node_id_or_a_name() {
    for tokens in NOT_NODES {
        assert_value_refused("ping", tokens);
    }
}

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

#[test]
fn remove_refuses_a_value_that_is_not_a_node_id_or_a_name() {
    for tokens in NOT_NODES {
        assert_value_refused("remove", tokens);
    }
}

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

const GOOD_NAMES: &[&str] = &[
    "a",
    "web",
    "postgres-2",
    "z-",
    "abcdefghijklmnopqrstuvwxyz012345",
];

const BAD_NAMES: &[&[&str]] = &[
    &[""],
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

#[test]
fn forward_refuses_a_name_alone_that_is_not_valid() {
    for tokens in BAD_NAMES {
        let name = value_of(tokens);
        if name.contains(':') {
            continue;
        }
        let mut args = tokens.to_vec();
        args.push("web.sock");
        assert_value_refused_named("forward", &args, &name);
    }
}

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

fn expose_tcp(address: &str) -> Call {
    Call::Expose(ExposeArgs {
        name: "web".parse().expect("a name"),
        address: Address::Tcp(address.parse().expect("a TCP address")),
    })
}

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

#[test]
fn text_starting_with_tcp_that_is_not_an_address_is_refused() {
    let target = format!("{STRANGER_HEX}:web");
    for address in BAD_TCP {
        assert_value_refused_named("expose", &["web", address], address);
        assert_value_refused_named("forward", &[&target, address], address);
    }
}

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
