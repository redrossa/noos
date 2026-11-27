//! Help pages list the right commands, descriptions, and arguments.

use crate::common::{SPECS, help_section, noos};

fn stdout_of(args: &[&str]) -> String {
    let output = noos().args(args).output().expect("noos should run");
    assert!(output.status.success(), "`noos {}` failed", args.join(" "));
    String::from_utf8(output.stdout).expect("help should be UTF-8")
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
