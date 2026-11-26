//! Bad input exits non-zero and explains itself on stderr, not stdout.

use predicates::prelude::*;
use predicates::str::contains;

use crate::common::{SPECS, noos};

/// clap's exit code for usage errors.
const USAGE_ERROR: i32 = 2;

/// Asserts `noos <args>` fails with `message`, the usage line `usage`, and a
/// pointer to `--help`, all on stderr.
fn assert_usage_error(args: &[&str], message: &str, usage: &str) {
    noos()
        .args(args)
        .assert()
        .code(USAGE_ERROR)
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
        if let Some((placeholder, _)) = spec.positionals.first() {
            assert_usage_error(
                &[spec.name],
                &format!("the following required arguments were not provided:\n  {placeholder}"),
                &spec.usage(),
            );
        }
    }
}

#[test]
fn unexpected_positional() {
    for spec in SPECS {
        let mut args = vec![spec.name];
        args.extend(spec.sample_args);
        args.push("extra");
        assert_usage_error(&args, "unexpected argument 'extra' found", &spec.usage());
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
        let mut args = vec![spec.name];
        args.extend(spec.sample_args);
        args.push("--bogus");
        assert_usage_error(&args, "unexpected argument '--bogus' found", &spec.usage());
    }
}
