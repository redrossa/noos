//! Every command (and the built-in flags) runs and exits 0.

use crate::common::{Inviter, SPECS, live_args, noos};

#[test]
fn every_command_exits_zero() {
    // Only `noos join` needs it: its sample argument is a code that parses and belongs to
    // nobody, and exiting 0 needs a code some node will honour.
    let inviter = Inviter::spawn();

    for spec in SPECS {
        // A command that runs the node in the foreground does not exit by itself, so
        // `daemon.rs` starts it, waits for its socket, and stops it.
        if spec.foreground {
            continue;
        }

        noos()
            .arg(spec.name)
            .args(live_args(spec, &inviter))
            .assert()
            .success()
            .stderr("");
    }
}

#[test]
fn every_command_help_exits_zero() {
    for spec in SPECS {
        for flag in ["--help", "-h"] {
            noos().args([spec.name, flag]).assert().success().stderr("");
        }
        noos()
            .args(["help", spec.name])
            .assert()
            .success()
            .stderr("");
    }
}

#[test]
fn top_level_help_exits_zero() {
    for args in [&["--help"][..], &["-h"], &["help"]] {
        noos().args(args).assert().success().stderr("");
    }
}

#[test]
fn version_flag_prints_package_version() {
    let expected = format!("noos {}\n", env!("CARGO_PKG_VERSION"));
    for flag in ["--version", "-V"] {
        noos()
            .arg(flag)
            .assert()
            .success()
            .stdout(expected.clone())
            .stderr("");
    }
}
