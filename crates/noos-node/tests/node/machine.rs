use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    time::{Duration, Instant},
};

use noos_node::{Client, Config, NetworkId, NodeId, Resources, Shared};
use tempfile::TempDir;

use crate::common::{
    Status, TRIO_ANNOUNCE_LIMIT, TestNode, record_entry, seeded_node_with, spawn_changing_config,
    temp_config, until_network, write_record,
};
use crate::protocols::Peer;

pub struct Machine {
    dir: TempDir,
}

impl Machine {
    pub fn new(model: &str) -> Machine {
        let dir = tempfile::tempdir().expect("a temp dir for a machine");
        let machine = Machine { dir };
        fs::create_dir_all(machine.bin()).expect("a tools dir");
        machine.set_model(model);
        machine
    }

    pub fn root(&self) -> PathBuf {
        self.dir.path().join("root")
    }

    pub fn bin(&self) -> PathBuf {
        self.dir.path().join("bin")
    }

    pub fn file(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    pub fn tool(&self, name: &str, script: &str) {
        let at = self.bin().join(name);
        fs::write(&at, format!("#!/bin/sh\n{script}\n")).expect("write a tool");
        fs::set_permissions(&at, fs::Permissions::from_mode(0o755)).expect("make it runnable");
    }

    pub fn set_model(&self, model: &str) {
        let proc = self.root().join("proc");
        fs::create_dir_all(&proc).expect("a proc dir in the root");
        fs::write(
            proc.join("cpuinfo"),
            format!("processor\t: 0\nmodel name\t: {model}\n"),
        )
        .expect("write a cpuinfo");

        let quoted = model.replace('\'', "'\\''");
        self.tool(
            "sysctl",
            &format!(
                "case \"$2\" in\n\
                 machdep.cpu.brand_string) echo '{quoted}' ;;\n\
                 hw.logicalcpu) echo 1 ;;\n\
                 *) exit 1 ;;\n\
                 esac"
            ),
        );
    }

    pub fn host(&self, config: &mut Config) {
        config.test_root = Some(self.root());
        config.tool_path = Some(self.bin().into_os_string());
        config.announce_timeout = TRIO_ANNOUNCE_LIMIT;
    }
}

pub async fn node_on(machine: &Machine) -> TestNode {
    spawn_changing_config(|config| machine.host(config)).await
}

pub async fn old_node_on(machine: &Machine, withheld: Shared) -> TestNode {
    spawn_changing_config(|config| {
        machine.host(config);
        config.withhold(withheld);
    })
    .await
}

pub async fn member_node_on(machine: &Machine) -> (Peer, TestNode, NetworkId) {
    let member = Peer::bind().await;
    let (a, network) = seeded_node_with(&[member.addr()], |config| machine.host(config)).await;
    (member, a, network)
}

pub fn config_with_a_left_node(
    machine: &Machine,
    left: &Peer,
    member: &Peer,
) -> (Config, NetworkId, TempDir) {
    let (mut config, dir) = temp_config();
    machine.host(&mut config);
    let network = NetworkId::generate();
    let nodes = [
        record_entry(&left.addr(), Status::Left, 3, left.id()),
        record_entry(&member.addr(), Status::Joined, 1, member.id()),
    ];
    write_record(&config, 3, Some(network), &nodes);
    (config, network, dir)
}

pub async fn resources(client: &mut Client) -> Resources {
    client
        .resources()
        .await
        .expect("the node reports resources")
}

pub async fn until_shown(
    client: &mut Client,
    within: Duration,
    what: &str,
    settled: impl Fn(&Resources) -> bool,
) -> (Instant, Resources) {
    let deadline = Instant::now() + within;
    loop {
        let shown = resources(client).await;
        if settled(&shown) {
            return (Instant::now(), shown);
        }
        assert!(
            Instant::now() < deadline,
            "{what}: still not so after {within:?}: {shown:?}",
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

pub fn listed(resources: &Resources) -> Vec<NodeId> {
    resources.members.iter().map(|member| member.node).collect()
}

pub async fn all_list_and_ping_each_other(
    new: &TestNode,
    old: &TestNode,
    new_2: &TestNode,
) -> Client {
    let mut client_new = new.client().await;
    let mut client_old = old.client().await;
    let mut client_new_2 = new_2.client().await;
    for (client, others) in [
        (&mut client_new, [old.id(), new_2.id()]),
        (&mut client_old, [new.id(), new_2.id()]),
        (&mut client_new_2, [new.id(), old.id()]),
    ] {
        let network = until_network(client, "every node lists the others", |network| {
            others.iter().all(|other| network.is_member(*other))
        })
        .await;
        assert_eq!(network.members.len(), 2, "{network:?}");
        for other in others {
            client.ping(other).await.expect("a member answers a ping");
        }
    }
    client_new
}
