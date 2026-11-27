//! Parsed commands reach their own handler with the right arguments.
//!
//! Runs [`noos_cli::run`] in-process with a recording handler, so this checks routing
//! and argument parsing without depending on what handlers print.

use std::io::{self, Write};

use clap::Parser;
use noos_cli::{Cli, Handler, JoinArgs, PingArgs, run};

use crate::common::SPECS;

/// A handler call, with the arguments it received.
#[derive(Debug, PartialEq, Eq)]
enum Call {
    Daemon,
    Invite,
    Join(JoinArgs),
    Leave,
    Net,
    Ping(PingArgs),
}

impl Call {
    fn command_name(&self) -> &'static str {
        match self {
            Call::Daemon => "daemon",
            Call::Invite => "invite",
            Call::Join(_) => "join",
            Call::Leave => "leave",
            Call::Net => "net",
            Call::Ping(_) => "ping",
        }
    }
}

/// Records every call and writes nothing.
#[derive(Default)]
struct Recorder {
    calls: Vec<Call>,
}

impl Handler for Recorder {
    fn daemon(&mut self, _out: &mut dyn Write) -> io::Result<()> {
        self.calls.push(Call::Daemon);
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
}

/// Parses `noos <args>` and runs it against a fresh recorder.
fn calls_for(args: &[&str]) -> Vec<Call> {
    let cli = Cli::try_parse_from(std::iter::once("noos").chain(args.iter().copied()))
        .unwrap_or_else(|err| panic!("`noos {}` should parse: {err}", args.join(" ")));
    let mut recorder = Recorder::default();
    run(cli, &mut recorder, &mut io::sink()).expect("recorder never fails");
    recorder.calls
}

fn join(invite_id: &str) -> Call {
    Call::Join(JoinArgs {
        invite_id: invite_id.into(),
    })
}

fn ping(node_id: &str) -> Call {
    Call::Ping(PingArgs {
        node_id: node_id.into(),
    })
}

#[test]
fn every_command_runs_its_own_handler() {
    let cases = [
        (&["daemon"][..], Call::Daemon),
        (&["invite"][..], Call::Invite),
        (&["join", "abc123"], join("abc123")),
        (&["leave"], Call::Leave),
        (&["net"], Call::Net),
        (&["ping", "abc123"], ping("abc123")),
    ];

    let covered: Vec<_> = cases.iter().map(|(_, call)| call.command_name()).collect();
    let all: Vec<_> = SPECS.iter().map(|spec| spec.name).collect();
    assert_eq!(covered, all, "every command needs a dispatch case");

    for (args, expected) in cases {
        assert_eq!(calls_for(args), [expected], "`noos {}`", args.join(" "));
    }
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

#[test]
fn join_receives_invite_id() {
    for tokens in TRICKY_VALUES {
        let args: Vec<_> = std::iter::once("join")
            .chain(tokens.iter().copied())
            .collect();
        assert_eq!(calls_for(&args), [join(&value_of(tokens))]);
    }
}

#[test]
fn ping_receives_node_id() {
    for tokens in TRICKY_VALUES {
        let args: Vec<_> = std::iter::once("ping")
            .chain(tokens.iter().copied())
            .collect();
        assert_eq!(calls_for(&args), [ping(&value_of(tokens))]);
    }
}
