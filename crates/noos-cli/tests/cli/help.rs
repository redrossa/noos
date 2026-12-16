//! Help pages list the right commands, descriptions, and arguments.

use crate::common::{SPECS, help_section, noos};

fn stdout_of(args: &[&str]) -> String {
    let output = noos().args(args).output().expect("noos should run");
    assert!(output.status.success(), "`noos {}` failed", args.join(" "));
    String::from_utf8(output.stdout).expect("help should be UTF-8")
}

/// The `Options:` section of a help page as `(flag, description)` rows.
///
/// Flags are indented to line up with short ones (`-h, --help`), deeper than the rows
/// [`help_section`] reads, and with a long description a page puts each description on the
/// line under its flag and a blank line between flags. Both layouts are one row per flag here.
fn option_rows(help: &str) -> Vec<(String, String)> {
    let mut rows: Vec<(String, String)> = Vec::new();

    for line in help
        .lines()
        .skip_while(|line| *line != "Options:")
        .skip(1)
        .take_while(|line| line.is_empty() || line.starts_with(' '))
    {
        let line = line.trim();
        if line.starts_with('-') {
            let (flag, description) = line.split_once("  ").unwrap_or((line, ""));
            rows.push((flag.to_owned(), description.trim().to_owned()));
        } else if let Some((_, description)) = rows.last_mut()
            && !line.is_empty()
        {
            if !description.is_empty() {
                description.push(' ');
            }
            description.push_str(line);
        }
    }

    rows
}

#[test]
fn top_level_help_lists_every_command() {
    let help = stdout_of(&["--help"]);

    let mut expected: Vec<_> = SPECS
        .iter()
        .map(|spec| (spec.name.to_owned(), spec.about.to_owned()))
        .collect();
    expected.push((
        "help".to_owned(),
        "Print this message or the help of the given subcommand(s)".to_owned(),
    ));

    assert_eq!(help_section(&help, "Commands:"), expected);
    assert!(help.contains("Usage: noos <COMMAND>"));
}

/// The first lines of `noos --help`: the description, a blank line, and usage.
const TOP_LEVEL_HEAD: [&str; 3] = [
    "Private distributed harness for personal assistant agents.",
    "",
    "Usage: noos <COMMAND>",
];

#[test]
fn top_level_long_help_starts_with_description_then_usage() {
    let help = stdout_of(&["--help"]);

    let head: Vec<_> = help.lines().take(3).collect();
    assert_eq!(head, TOP_LEVEL_HEAD, "`noos --help` printed:\n{help}");
}

/// `noos -h` keeps its own, shorter description: the package's.
#[test]
fn top_level_short_help_starts_with_description_then_usage() {
    let help = stdout_of(&["-h"]);

    let head: Vec<_> = help.lines().take(3).collect();
    assert_eq!(
        head,
        [
            "Command-line interface for Noös",
            "",
            "Usage: noos <COMMAND>"
        ],
        "`noos -h` printed:\n{help}"
    );
}

#[test]
fn command_help_shows_description_usage_and_arguments() {
    for spec in SPECS {
        let help = stdout_of(&[spec.name, "--help"]);

        assert!(
            help.starts_with(spec.about),
            "`noos {} --help` should start with its description, got:\n{help}",
            spec.name
        );
        assert!(
            help.lines().any(|line| line == spec.usage()),
            "`noos {} --help` should contain `{}`, got:\n{help}",
            spec.name,
            spec.usage()
        );

        if !spec.long_about.is_empty() {
            assert!(
                help.contains(spec.long_about),
                "`noos {} --help` should say `{}`, got:\n{help}",
                spec.name,
                spec.long_about,
            );
        }

        // Each flag is listed, in the words the table has for it, next to the `--help` every
        // command has.
        let options = option_rows(&help);
        for (flag, description) in spec.options {
            assert!(
                options.contains(&(flag.to_string(), description.to_string())),
                "`noos {} --help` should list `{flag}  {description}`, got:\n{help}",
                spec.name,
            );
        }
        assert_eq!(
            options.len(),
            spec.options.len() + 1,
            "`noos {}` takes the flags the table lists and `--help`, got:\n{help}",
            spec.name,
        );

        let expected: Vec<_> = spec
            .positionals
            .iter()
            .map(|(placeholder, description)| (placeholder.to_string(), description.to_string()))
            .collect();
        assert_eq!(
            help_section(&help, "Arguments:"),
            expected,
            "arguments of `noos {}`",
            spec.name
        );

        let expected: Vec<_> = spec
            .subcommands
            .iter()
            .map(|(name, description)| (name.to_string(), description.to_string()))
            .collect();
        assert_eq!(
            help_section(&help, "Commands:"),
            expected,
            "commands of `noos {}`",
            spec.name
        );
    }
}

#[test]
fn help_subcommand_matches_help_flag() {
    for spec in SPECS {
        assert_eq!(
            stdout_of(&["help", spec.name]),
            stdout_of(&[spec.name, "--help"]),
            "`noos help {0}` vs `noos {0} --help`",
            spec.name
        );
    }
}

/// The commands that offer and serve sockets, and those that run commands on members, read as
/// their issues give them in `noos --help`, aligned with the other commands, and in alphabetical
/// order with them. `accept-runs` is the longest name, so the column is the one it sets.
#[test]
fn top_level_help_lists_the_socket_commands_aligned() {
    let help = stdout_of(&["--help"]);
    let lines: Vec<&str> = help.lines().collect();

    for line in [
        "  accept-runs  Choose which members may run commands on this node",
        "  connect      Join standard input and output to a member's exposed socket",
        "  expose       Offer a local socket to the members of this network",
        "  exposed      List the sockets this node offers",
        "  forward      Serve a member's exposed socket at a local path",
        "  run          Run a command on a member",
        "  unexpose     Stop offering a socket",
        // An existing command, to show the column is the one they all share.
        "  resources    Show the hardware of every node in this network",
    ] {
        assert!(
            lines.contains(&line),
            "`noos --help` lists {line:?}:\n{help}"
        );
    }

    let names: Vec<String> = help_section(&help, "Commands:")
        .into_iter()
        .map(|(name, _)| name)
        .filter(|name| name != "help")
        .collect();
    let mut sorted = names.clone();
    sorted.sort();
    assert_eq!(names, sorted, "commands in alphabetical order");
}

/// `services` reads as the issue gives it in `noos --help`, aligned with the other commands and in
/// alphabetical order with them.
#[test]
fn top_level_help_lists_services_aligned() {
    let help = stdout_of(&["--help"]);
    let lines: Vec<&str> = help.lines().collect();

    let services =
        "  services     List the services the network offers, and which nodes offer them";
    assert!(
        lines.contains(&services),
        "`noos --help` lists {services:?}:\n{help}"
    );

    let names: Vec<String> = help_section(&help, "Commands:")
        .into_iter()
        .map(|(name, _)| name)
        .filter(|name| name != "help")
        .collect();
    let at = names
        .iter()
        .position(|name| name == "services")
        .expect("services is listed");
    assert_eq!(
        (names[at - 1].as_str(), names[at + 1].as_str()),
        ("run", "start"),
        "between run and start: {names:?}"
    );
}

/// `noos forward --help` says that the node ID may be left out to use any node that exposes the
/// name, and still shows the `<NODE_ID>:<NAME>` form.
#[test]
fn forward_help_says_the_node_id_may_be_left_out() {
    let help = stdout_of(&["forward", "--help"]);

    assert!(
        help.lines()
            .any(|line| line == "Usage: noos forward <[NODE_ID:]NAME> <PATH>"),
        "{help}"
    );
    let arguments = help_section(&help, "Arguments:");
    let (placeholder, description) = &arguments[0];
    assert_eq!(placeholder, "<[NODE_ID:]NAME>");
    assert!(
        description.contains("The ID may be left out to use any node that exposes the name"),
        "{description}"
    );
}

/// `connect` reads as given in `noos --help`, aligned with the other commands and in alphabetical
/// order with them: between `accept-runs` and `expose`.
#[test]
fn top_level_help_lists_connect_aligned() {
    let help = stdout_of(&["--help"]);

    let connect = "  connect      Join standard input and output to a member's exposed socket";
    assert!(
        help.lines().any(|line| line == connect),
        "`noos --help` lists {connect:?}:\n{help}"
    );

    let names: Vec<String> = help_section(&help, "Commands:")
        .into_iter()
        .map(|(name, _)| name)
        .collect();
    let at = names
        .iter()
        .position(|name| name == "connect")
        .expect("connect is listed");
    assert_eq!(
        (names[at - 1].as_str(), names[at + 1].as_str()),
        ("accept-runs", "expose"),
        "between accept-runs and expose: {names:?}"
    );
}

/// `noos connect --help` says what it does, shows the `<[NODE_ID:]NAME>` form, and gives the SSH
/// `ProxyCommand` example, on a line of its own, after the description and before the usage.
#[test]
fn connect_help_gives_the_ssh_proxy_command_example() {
    let help = stdout_of(&["connect", "--help"]);
    let lines: Vec<&str> = help.lines().collect();

    assert_eq!(
        lines.first().copied(),
        Some("Join standard input and output to a member's exposed socket."),
        "{help}"
    );
    let example = lines
        .iter()
        .position(|line| line.trim() == "ssh -o ProxyCommand='noos connect ssh' me@any-host")
        .unwrap_or_else(|| panic!("`noos connect --help` gives the SSH example:\n{help}"));
    assert_eq!(
        lines[example - 2].trim(),
        "For example, as SSH's proxy command, to log in to an sshd a member exposes as `ssh`:",
        "{help}"
    );
    let usage = lines
        .iter()
        .position(|line| *line == "Usage: noos connect <[NODE_ID:]NAME>")
        .unwrap_or_else(|| panic!("`noos connect --help` shows its usage:\n{help}"));
    assert!(
        example < usage,
        "the example is part of the description:\n{help}"
    );
}

/// `dns` reads as the issue gives it in `noos --help`, aligned with the other commands and in
/// alphabetical order with them: between `connect` and `expose`.
#[test]
fn top_level_help_lists_dns_aligned() {
    let help = stdout_of(&["--help"]);

    let dns =
        "  dns          Serve the network's services on addresses of their own on this device";
    assert!(
        help.lines().any(|line| line == dns),
        "`noos --help` lists {dns:?}:\n{help}"
    );

    let names: Vec<String> = help_section(&help, "Commands:")
        .into_iter()
        .map(|(name, _)| name)
        .collect();
    let at = names
        .iter()
        .position(|name| name == "dns")
        .expect("dns is listed");
    assert_eq!(
        (names[at - 1].as_str(), names[at + 1].as_str()),
        ("connect", "expose"),
        "between connect and expose: {names:?}"
    );
}
