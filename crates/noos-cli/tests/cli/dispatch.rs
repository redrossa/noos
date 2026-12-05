//! Parsed commands reach their own handler with the right arguments.
//!
//! Runs [`noos_cli::run`] in-process with a recording handler, so this checks routing
//! and argument parsing without depending on what handlers print.

use std::io::{self, Write};

use clap::Parser;
use clap::error::ErrorKind;
use noos_cli::{
    Cli, ExposeArgs, ForwardArgs, Handler, JoinArgs, PingArgs, RemoveArgs, StartArgs, UnexposeArgs,
    run,
};

use crate::common::{OTHER_HEX, SAMPLE_INVITE, SPECS, STRANGER_HEX, sample_code_with_addr};

/// A handler call, with the arguments it received.
#[derive(Debug, PartialEq, Eq)]
enum Call {
    Expose(ExposeArgs),
    Exposed,
    Forward(ForwardArgs),
    Invite,
    Join(JoinArgs),
    Leave,
    Net,
    Ping(PingArgs),
    Remove(RemoveArgs),
    Resources,
    Start(StartArgs),
    Status,
    Stop,
    Unexpose(UnexposeArgs),
}

impl Call {
    fn command_name(&self) -> &'static str {
        match self {
            Call::Expose(_) => "expose",
            Call::Exposed => "exposed",
            Call::Forward(_) => "forward",
            Call::Invite => "invite",
            Call::Join(_) => "join",
            Call::Leave => "leave",
            Call::Net => "net",
            Call::Ping(_) => "ping",
            Call::Remove(_) => "remove",
            Call::Resources => "resources",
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

    fn net(&mut self, _out: &mut dyn Write) -> io::Result<()> {
        self.calls.push(Call::Net);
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
        path: path.into(),
    })
}

fn forward(node_id: &str, name: &str, path: &str) -> Call {
    Call::Forward(ForwardArgs {
        target: noos_cli::ForwardTarget {
            node: node_id.parse().expect("a node id"),
            name: name.parse().expect("a name"),
        },
        path: path.into(),
    })
}

fn unexpose(name: &str) -> Call {
    Call::Unexpose(UnexposeArgs {
        name: name.parse().expect("a name"),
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
        (
            &["expose", "web", "web.sock"][..],
            expose("web", "web.sock"),
        ),
        (&["exposed"], Call::Exposed),
        (
            &["forward", &target, "web.sock"],
            forward(STRANGER_HEX, "web", "web.sock"),
        ),
        (&["invite"], Call::Invite),
        (&["join", SAMPLE_INVITE], join(SAMPLE_INVITE)),
        (&["leave"], Call::Leave),
        (&["net"], Call::Net),
        (&["ping", STRANGER_HEX], ping(STRANGER_HEX)),
        (&["remove", STRANGER_HEX], remove(STRANGER_HEX)),
        (&["resources"], Call::Resources),
        (&["start"], Call::Start(StartArgs { foreground: false })),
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

/// `--foreground` reaches the same handler as `noos start`, with the flag set.
#[test]
fn start_receives_the_foreground_flag() {
    assert_eq!(
        calls_for(&["start", "--foreground"]),
        [Call::Start(StartArgs { foreground: true })],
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

/// A node ID that is not one — nonsense, and a prefix of a real ID — is refused the same way an
/// invite that is not one is, because `noos ping` takes its argument as a node ID rather than as a
/// string to pass on.
#[test]
fn ping_refuses_a_value_that_is_not_a_node_id() {
    for tokens in TRICKY_VALUES {
        assert_value_refused("ping", tokens);
    }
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

/// `noos remove` takes a full node ID, as `noos net` prints it, the way `noos ping` does: anything
/// else, a prefix of a real ID included, is a usage error before a handler or a node is involved.
#[test]
fn remove_refuses_a_value_that_is_not_a_node_id() {
    for tokens in TRICKY_VALUES {
        assert_value_refused("remove", tokens);
    }

    let prefix = &STRANGER_HEX[..16];
    assert_value_refused("remove", &[prefix]);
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

/// A target that isn't a full node ID, as `noos net` prints it, then `:`, then a valid name, is a
/// usage error, exit 2.
#[test]
fn forward_refuses_a_target_that_is_not_a_node_id_and_a_name() {
    let prefix = &STRANGER_HEX[..16];
    let upper = STRANGER_HEX.to_uppercase();
    let targets = [
        STRANGER_HEX.to_owned(),
        format!("{STRANGER_HEX}:"),
        format!("{STRANGER_HEX}:Web"),
        format!("{STRANGER_HEX}:web:1"),
        format!("{prefix}:web"),
        format!("{upper}:web"),
        ":web".to_owned(),
        "web".to_owned(),
        format!("{STRANGER_HEX} :web"),
    ];

    for target in &targets {
        assert_value_refused_named("forward", &[target, "web.sock"], target);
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
