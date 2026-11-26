//! Shared helpers and the expected command table.

use assert_cmd::Command;
use clap::CommandFactory;
use noos_cli::Cli;

/// The `noos` binary built by cargo, ready to run as a subprocess.
pub fn noos() -> Command {
    assert_cmd::cargo::cargo_bin_cmd!("noos")
}

/// What a command is expected to look like from the outside.
pub struct Spec {
    pub name: &'static str,
    /// One-line description shown in `noos --help`.
    pub about: &'static str,
    /// Positional arguments as `(placeholder, description)`, in order.
    pub positionals: &'static [(&'static str, &'static str)],
    /// Arguments for an invocation that should succeed.
    pub sample_args: &'static [&'static str],
}

/// Every user-facing command. `registry_matches_specs` keeps this in sync with
/// the real CLI, so a new command can't be added without tests noticing.
pub const SPECS: &[Spec] = &[
    Spec {
        name: "invite",
        about: "Create an invite for another node to join this node's network",
        positionals: &[],
        sample_args: &[],
    },
    Spec {
        name: "join",
        about: "Join another node's network using an invite from `noos invite`",
        positionals: &[(
            "<INVITE_ID>",
            "Invite ID printed by `noos invite` on the inviting node",
        )],
        sample_args: &["abc123"],
    },
    Spec {
        name: "leave",
        about: "Leave this node's network",
        positionals: &[],
        sample_args: &[],
    },
    Spec {
        name: "net",
        about: "Show this node's network and the members in it",
        positionals: &[],
        sample_args: &[],
    },
    Spec {
        name: "ping",
        about: "Ping another node in the network and wait for its pong",
        positionals: &[("<NODE_ID>", "ID of the node to ping")],
        sample_args: &["abc123"],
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
