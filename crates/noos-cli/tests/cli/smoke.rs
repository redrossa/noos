//! Every command (and the built-in flags) runs and exits 0.

use crate::common::{
    Inviter, Need, Noos, SPECS, exposed_node, joined_node, live_args, node_id, node_running, noos,
};

#[test]
fn every_command_exits_zero() {
    // Every command exits by itself. `noos start --foreground` is the one way to run one that
    // does not, and `foreground.rs` starts it, waits for its socket, and stops it.
    for spec in SPECS {
        // `noos forward` runs until a signal stops it, and `forward.rs` runs it; `noos connect`
        // runs until its socket closes, and `connect.rs` runs it. `noos expose`
        // refuses to run on Windows, and with it `noos unexpose` has nothing to stop offering.
        if !spec.exits || (cfg!(windows) && (spec.unix_only || spec.needs(Need::Exposed))) {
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
        let prepared =
            (spec.needs(Need::Node) || spec.needs(Need::Network) || spec.needs(Need::Runs))
                .then(|| joined_node(&dir, &inviter));
        // `noos run` runs its command on the inviter, which has to let this node do it.
        if let Some(prepared) = prepared.as_ref().filter(|_| spec.needs(Need::Runs)) {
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

        // Kept alive like `prepared`: a run dropped straight after `noos expose` would stop the
        // node that exposed the name, and the command would find it still stopping.
        let _exposed = spec
            .needs(Need::Exposed)
            .then(|| exposed_node(&dir, "web", "web.sock"));

        let mut run = Noos::in_dir(&dir);
        run.arg(spec.name)
            .args(live_args(spec, &inviter))
            .assert()
            .success()
            .stderr("");
    }
}

/// The node `noos unexpose` needs is the one that exposed the name, still running when it runs.
///
/// `noos expose` refuses to run on Windows, so there is no such node there.
#[cfg(unix)]
#[test]
fn an_exposed_node_keeps_running_with_its_name_exposed() {
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let exposed = exposed_node(&dir, "web", "web.sock");

    assert!(
        node_running(exposed.config()),
        "the node that exposed `web` is still running in {:?}",
        exposed.config().data_dir,
    );
    let listed = Noos::in_dir(&dir)
        .arg("exposed")
        .output()
        .expect("run noos exposed");
    assert!(
        String::from_utf8_lossy(&listed.stdout).starts_with("web "),
        "`web` is exposed: {listed:?}",
    );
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
