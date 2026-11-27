//! Every command (and the built-in flags) runs and exits 0.

use crate::common::{SPECS, noos};

#[test]
fn every_command_exits_zero() {
    for spec in SPECS {
        // A foreground command does not exit by itself: `daemon.rs` runs it and stops
        // it with a signal instead.
        if spec.foreground {
            continue;
        }

        noos()
            .arg(spec.name)
            .args(spec.sample_args)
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
