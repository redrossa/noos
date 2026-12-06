//! Every command (and the built-in flags) runs and exits 0.

use crate::common::{Inviter, Noos, SPECS, joined_node, live_args, node_id, node_running, noos};

#[test]
fn every_command_exits_zero() {
    // Every command exits by itself. `noos start --foreground` is the one way to run one that
    // does not, and `foreground.rs` starts it, waits for its socket, and stops it.
    for spec in SPECS {
        // `noos forward` runs until a signal stops it, and `forward.rs` runs it. `noos expose`
        // refuses to run on Windows, and with it `noos unexpose` has nothing to stop offering.
        if !spec.exits || (cfg!(windows) && (spec.unix_only || spec.needs_exposed)) {
            continue;
        }

        let dir = tempfile::tempdir().expect("temp NOOS_HOME");
        // A world of its own per command. `noos join` needs a code some node will honour; `noos net`
        // and `noos ping` need a node that is already running, since neither starts one; and
        // `noos ping`'s sample ID names no member, so its argument comes from an inviter that
        // invited this node. `noos leave` starts its own node, but needs one in a network to have
        // something to leave, and `noos stop` is worth running against a node it can stop. Sharing one inviter across commands would also leave it announcing
        // every later join to members that stopped running, which a join waits for.
        let inviter = Inviter::spawn();

        // Kept alive for as long as the command that needs the node it started: dropping it stops
        // that node.
        let prepared = (spec.needs_node || spec.needs_network || spec.needs_runs)
            .then(|| joined_node(&dir, &inviter));
        // `noos run` runs its command on the inviter, which has to let this node do it.
        if let Some(prepared) = prepared.as_ref().filter(|_| spec.needs_runs) {
            inviter.node().accept_runs(node_id(prepared.config()));
        }
        if let Some(prepared) = &prepared {
            assert!(
                node_running(prepared.config()),
                "`noos {}` reports on a node, and none is running in {:?}",
                spec.name,
                prepared.config().data_dir,
            );
        }

        if spec.needs_exposed {
            Noos::in_dir(&dir)
                .args(["expose", "web", "web.sock"])
                .assert()
                .success();
        }

        let mut run = Noos::in_dir(&dir);
        run.arg(spec.name)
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
