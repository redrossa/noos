//! Bad input exits non-zero and explains itself on stderr, not stdout.

use predicates::prelude::*;
use predicates::str::contains;

use crate::common::{SPECS, noos};

/// clap's exit code for usage errors.
const USAGE_ERROR: i32 = 2;

/// Asserts `noos <args>` fails with `message`, the usage line `usage`, and a pointer to
/// `--help`, all on stderr.
fn assert_usage_error(args: &[&str], message: &str, usage: &str) {
    assert_usage_error_code(args, message, usage, USAGE_ERROR);
}

/// [`assert_usage_error`], for a command whose usage errors exit `code`: `noos run`'s exit 255.
fn assert_usage_error_code(args: &[&str], message: &str, usage: &str, code: i32) {
    noos()
        .args(args)
        .assert()
        .code(code)
        .stdout("")
        .stderr(contains("error:").and(contains(message)))
        .stderr(contains(usage))
        .stderr(contains("For more information, try '--help'."));
}

#[test]
fn no_command_prints_help_to_stderr() {
    noos()
        .assert()
        .code(USAGE_ERROR)
        .stdout("")
        .stderr(contains("Usage: noos <COMMAND>").and(contains("Commands:")));
}

#[test]
fn unknown_command() {
    assert_usage_error(
        &["bogus"],
        "unrecognized subcommand 'bogus'",
        "Usage: noos <COMMAND>",
    );
}

#[test]
fn missing_positional() {
    for spec in SPECS {
        // The first the command can't go without: `[NODE_ID]` may be left out.
        let required = spec.positionals.iter().find(|(p, _)| !p.starts_with('['));
        if let Some((placeholder, _)) = required {
            assert_usage_error_code(
                &[spec.name],
                &format!("the following required arguments were not provided:\n  {placeholder}"),
                &spec.usage(),
                spec.usage_error_code(),
            );
        }
    }
}

#[test]
fn unexpected_positional() {
    for spec in SPECS {
        // A command that takes commands of its own reads a word it doesn't know as one of them.
        let message = if spec.subcommands.is_empty() {
            "unexpected argument 'extra' found"
        } else {
            "unrecognized subcommand 'extra'"
        };
        assert_usage_error_code(
            &spec.args_with("extra"),
            message,
            &spec.usage(),
            spec.usage_error_code(),
        );
    }
}

#[test]
fn invalid_top_level_flag() {
    assert_usage_error(
        &["--bogus"],
        "unexpected argument '--bogus' found",
        "Usage: noos <COMMAND>",
    );
}

#[test]
fn invalid_command_flag() {
    for spec in SPECS {
        assert_usage_error_code(
            &spec.args_with("--bogus"),
            "unexpected argument '--bogus' found",
            &spec.usage(),
            spec.usage_error_code(),
        );
    }
}
