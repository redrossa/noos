use crate::common::{
    Inviter, Need, Noos, SPECS, exposed_node, joined_node, live_args, node_id, node_running, noos,
};

#[test]
fn every_command_exits_zero() {
    for spec in SPECS {
        if !spec.exits || (cfg!(windows) && (spec.unix_only || spec.needs(Need::Exposed))) {
            continue;
        }

        let dir = tempfile::tempdir().expect("temp NOOS_HOME");
        let inviter = Inviter::spawn();

        let prepared =
            (spec.needs(Need::Node) || spec.needs(Need::Network) || spec.needs(Need::Runs))
                .then(|| joined_node(&dir, &inviter));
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
