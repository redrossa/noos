use noos_node::{Client, Invite, NodeId, Route};

use crate::common::{Inviter, LocalNode, Noos, block_on, listed, network, node_id, wait_until};

fn ping_from(config: &noos_node::Config, member: NodeId) -> Route {
    block_on(async {
        let mut client = Client::connect(config).await.expect("connect to the node");
        client.ping(member).await.expect("the member answers").route
    })
}

fn noos_pings(run: &mut Noos, member: NodeId) {
    let output = run
        .reset_args()
        .args(["ping", &member.to_string()])
        .output()
        .expect("run the noos binary");

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "`noos ping` failed: {stderr}");
    assert!(stderr.is_empty(), "`noos ping` said: {stderr}");

    let line = stdout
        .strip_suffix('\n')
        .unwrap_or_else(|| panic!("one line: {stdout:?}"));
    let prefix = format!("{}: ", member.fmt_short());
    let rest = line
        .strip_prefix(&prefix)
        .unwrap_or_else(|| panic!("{line:?} names {prefix:?}"));
    assert!(
        rest.ends_with(" ms, direct, post-quantum") || rest.ends_with(" ms, relayed, post-quantum"),
        "{line:?} gives a time and a route",
    );
}

#[test]
fn another_node_joins_with_a_code_from_noos_invite() {
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut run = Noos::in_dir(&dir);
    let output = run.arg("invite").output().expect("run the noos binary");
    assert!(output.status.success(), "`noos invite` failed");
    let code: Invite = String::from_utf8_lossy(&output.stdout)
        .trim_end()
        .parse()
        .expect("`noos invite` prints a code");
    let this = node_id(run.config());

    let other = LocalNode::spawn();
    block_on(async {
        let mut client = Client::connect(other.config())
            .await
            .expect("connect to the other node");
        client
            .join(&code)
            .await
            .expect("join with the printed code");
    });

    wait_until("the noos node to list the other node", || {
        listed(&network(run.config())).contains(&other.id())
    });
    wait_until("the other node to list the noos node", || {
        listed(&network(other.config())).contains(&this)
    });

    noos_pings(&mut run, other.id());
    ping_from(other.config(), this);
}

#[test]
fn noos_joins_with_a_code_from_another_node() {
    let other = Inviter::spawn();
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut run = Noos::in_dir(&dir);

    run.args(["join", &other.invite().to_string()])
        .assert()
        .success()
        .stdout("")
        .stderr("");
    let this = node_id(run.config());

    wait_until("the noos node to list the other node", || {
        listed(&network(run.config())).contains(&other.id())
    });
    wait_until("the other node to list the noos node", || {
        listed(&network(other.config())).contains(&this)
    });

    noos_pings(&mut run, other.id());
    ping_from(other.config(), this);
}
