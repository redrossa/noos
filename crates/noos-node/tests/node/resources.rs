//! Hardware: what a node reports about its own machine and about each member's, and how a
//! member's hardware reaches it.
//!
//! Each node here runs on a machine of its own: a test root whose `/proc/cpuinfo` names a
//! CPU model, and a tools directory with only a `sysctl` that names the same model, so a
//! node finds it on Linux and on macOS alike, and the model is what tells two machines apart.
//! A node reads its machine once, as it starts, so a node restarted on another machine is a
//! node whose hardware changed.

use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    time::{Duration, Instant},
};

use noos_node::{Client, Config, Hardware, NodeId, Resources};
use serde::{Deserialize, Serialize};
use tempfile::TempDir;

use crate::common::{
    Status, TRIO_ANNOUNCE_LIMIT, TestNode, bounded, issue, record_entry, seeded_config,
    spawn_changing_config, temp_config, write_record,
};
use crate::protocols::{Peer, read_frame, refusal, write_frame};

/// The ALPN members share hardware on, spelled out here rather than read from the crate: it
/// is the name another implementation dials, so renaming it has to be a decision.
const RESOURCES_ALPN: &[u8] = b"noos/resources/1";

/// The messages on the resources protocol, spelled out for the same reason: the order of
/// the variants is part of the encoding.
#[derive(Debug, Serialize, Deserialize)]
enum ResourcesWire {
    /// What the dialler sends first: the network it claims.
    Ask { network: [u8; 16] },
    /// One side's hardware: the answerer's first, then the dialler's.
    Hardware { hardware: Hardware },
    /// "I stored it."
    Ack,
}

/// How long a member may take to show another's hardware: the criterion's 10 seconds.
const WITHIN: Duration = Duration::from_secs(10);

/// A machine for one node: a test root whose CPU is `model`, and no tools but `sysctl`.
struct Machine {
    dir: TempDir,
}

impl Machine {
    fn new(model: &str) -> Machine {
        let dir = tempfile::tempdir().expect("a temp dir for a machine");
        let machine = Machine { dir };
        fs::create_dir_all(machine.bin()).expect("a tools dir");
        machine.set_model(model);
        machine
    }

    fn root(&self) -> PathBuf {
        self.dir.path().join("root")
    }

    fn bin(&self) -> PathBuf {
        self.dir.path().join("bin")
    }

    /// Make this machine's CPU `model`, for the next node that starts on it.
    fn set_model(&self, model: &str) {
        let proc = self.root().join("proc");
        fs::create_dir_all(&proc).expect("a proc dir in the root");
        fs::write(
            proc.join("cpuinfo"),
            format!("processor\t: 0\nmodel name\t: {model}\n"),
        )
        .expect("write a cpuinfo");

        // What a node on macOS reads instead: the model, and one thread.
        let sysctl = self.bin().join("sysctl");
        let quoted = model.replace('\'', "'\\''");
        fs::write(
            &sysctl,
            format!(
                "#!/bin/sh\ncase \"$2\" in\n\
                 machdep.cpu.brand_string) echo '{quoted}' ;;\n\
                 hw.logicalcpu) echo 1 ;;\n\
                 *) exit 1 ;;\n\
                 esac\n"
            ),
        )
        .expect("write a sysctl");
        fs::set_permissions(&sysctl, fs::Permissions::from_mode(0o755)).expect("make it runnable");
    }

    /// Run the node `config` describes on this machine.
    fn host(&self, config: &mut Config) {
        config.test_root = Some(self.root());
        config.tool_path = Some(self.bin().into_os_string());
        config.announce_timeout = TRIO_ANNOUNCE_LIMIT;
    }
}

/// A node on a machine whose CPU is `model`.
async fn node_on(machine: &Machine) -> TestNode {
    spawn_changing_config(|config| machine.host(config)).await
}

/// A node on `machine` standing in for a node on noos 0.1.0: no resources protocol at all.
async fn old_node_on(machine: &Machine) -> TestNode {
    spawn_changing_config(|config| {
        machine.host(config);
        config.withhold(noos_node::Shared::Hardware);
    })
    .await
}

/// The CPU model a hardware report names, if it names one.
fn model(hardware: Option<&Hardware>) -> Option<String> {
    hardware.and_then(|hardware| hardware.cpu.as_ref().map(|cpu| cpu.model.clone()))
}

/// The model `resources` shows for `node`: `None` for a member shown as unknown, and a
/// panic for a node it does not list at all.
fn member_model(resources: &Resources, node: NodeId) -> Option<String> {
    let member = resources
        .members
        .iter()
        .find(|member| member.node == node)
        .unwrap_or_else(|| panic!("{node} is not listed: {resources:?}"));
    model(member.hardware.as_ref())
}

async fn resources(client: &mut Client) -> Resources {
    client
        .resources()
        .await
        .expect("the node reports resources")
}

/// Ask `client`'s node for its resources until `settled` holds, failing after [`WITHIN`]
/// with what it showed last.
async fn until_resources(
    client: &mut Client,
    what: &str,
    settled: impl Fn(&Resources) -> bool,
) -> Resources {
    let deadline = Instant::now() + WITHIN;
    loop {
        let shown = resources(client).await;
        if settled(&shown) {
            return shown;
        }
        assert!(
            Instant::now() < deadline,
            "{what}: still not so after {WITHIN:?}: {shown:?}",
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Wait until `client`'s node shows `node` on a CPU named `expected`.
async fn until_shows(client: &mut Client, node: NodeId, expected: &str) -> Resources {
    until_resources(client, &format!("shows {node} on {expected}"), |shown| {
        shown.members.iter().any(|member| {
            member.node == node && model(member.hardware.as_ref()).as_deref() == Some(expected)
        })
    })
    .await
}

/// `joiner` joins `inviter`'s network.
async fn join(inviter: &TestNode, joiner: &TestNode) {
    let invite = issue(inviter).await;
    joiner
        .client()
        .await
        .join(&invite)
        .await
        .expect("join the inviter");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_node_in_no_network_reports_only_its_own_hardware() {
    bounded(async {
        let machine = Machine::new("Lonely CPU");
        let a = node_on(&machine).await;

        let shown = resources(&mut a.client().await).await;

        assert_eq!(model(Some(&shown.hardware)).as_deref(), Some("Lonely CPU"));
        assert_eq!(shown.members, [], "no network, no members");
    })
    .await;
}

/// A tool that takes long doesn't hold up a node starting: it answers at once, and reports
/// its hardware once the tool is done.
#[tokio::test(flavor = "multi_thread")]
async fn a_slow_tool_does_not_hold_up_a_node_starting() {
    bounded(async {
        let machine = Machine::new("Slow CPU");
        // The tools each system runs whatever it finds: GPUs on Linux, GPUs on macOS.
        for tool in ["nvidia-smi", "system_profiler"] {
            let at = machine.bin().join(tool);
            fs::write(&at, "#!/bin/sh\n/bin/sleep 6\n").expect("write a slow tool");
            fs::set_permissions(&at, fs::Permissions::from_mode(0o755)).expect("make it runnable");
        }

        let started = Instant::now();
        let a = node_on(&machine).await;
        let mut client = a.client().await;
        client
            .network()
            .await
            .expect("the node answers while its tool runs");
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "the node took {:?} to answer",
            started.elapsed(),
        );

        let shown = resources(&mut client).await;
        assert_eq!(model(Some(&shown.hardware)).as_deref(), Some("Slow CPU"));
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_joiner_and_its_inviter_see_each_other_within_10_seconds() {
    bounded(async {
        let (machine_a, machine_b) = (Machine::new("CPU A"), Machine::new("CPU B"));
        let a = node_on(&machine_a).await;
        let b = node_on(&machine_b).await;

        join(&a, &b).await;

        until_shows(&mut a.client().await, b.id(), "CPU B").await;
        let shown = until_shows(&mut b.client().await, a.id(), "CPU A").await;
        assert_eq!(model(Some(&shown.hardware)).as_deref(), Some("CPU B"));
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn members_see_a_new_member_they_never_dialled_within_10_seconds() {
    bounded(async {
        let machines = [
            Machine::new("CPU A"),
            Machine::new("CPU B"),
            Machine::new("CPU C"),
        ];
        let a = node_on(&machines[0]).await;
        let b = node_on(&machines[1]).await;
        let c = node_on(&machines[2]).await;

        join(&a, &b).await;
        join(&a, &c).await;

        until_shows(&mut b.client().await, c.id(), "CPU C").await;
        until_shows(&mut c.client().await, b.id(), "CPU B").await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn members_are_reported_in_node_id_order() {
    bounded(async {
        let machines = [
            Machine::new("CPU A"),
            Machine::new("CPU B"),
            Machine::new("CPU C"),
        ];
        let a = node_on(&machines[0]).await;
        let b = node_on(&machines[1]).await;
        let c = node_on(&machines[2]).await;
        join(&a, &b).await;
        join(&a, &c).await;

        let shown = resources(&mut a.client().await).await;

        let listed: Vec<NodeId> = shown.members.iter().map(|member| member.node).collect();
        let mut sorted = vec![b.id(), c.id()];
        sorted.sort();
        assert_eq!(listed, sorted);
        assert!(
            sorted
                .windows(2)
                .all(|pair| pair[0].to_string() < pair[1].to_string()),
            "node ID order is the order of the IDs as printed",
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_member_restarted_with_new_hardware_is_seen_within_10_seconds() {
    bounded(async {
        let (machine_a, machine_b) = (Machine::new("CPU A"), Machine::new("Old CPU"));
        let a = node_on(&machine_a).await;
        let b = node_on(&machine_b).await;
        join(&a, &b).await;
        let mut client_a = a.client().await;
        until_shows(&mut client_a, b.id(), "Old CPU").await;

        let b_id = b.id();
        let stopped = b.stop().await;
        machine_b.set_model("New CPU");
        let b = stopped.start().await;

        until_shows(&mut client_a, b_id, "New CPU").await;
        let shown = until_shows(&mut b.client().await, a.id(), "CPU A").await;
        assert_eq!(model(Some(&shown.hardware)).as_deref(), Some("New CPU"));
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_restarted_node_is_given_its_members_hardware_again_within_10_seconds() {
    bounded(async {
        let (machine_a, machine_b) = (Machine::new("Old A"), Machine::new("CPU B"));
        let a = node_on(&machine_a).await;
        let b = node_on(&machine_b).await;
        join(&a, &b).await;
        let mut client_b = b.client().await;
        until_shows(&mut client_b, a.id(), "Old A").await;

        // A comes back on a new machine while B keeps running: B dialled nobody, and still
        // sees A's new hardware.
        let a_id = a.id();
        let stopped = a.stop().await;
        machine_a.set_model("New A");
        let a = stopped.start().await;

        until_shows(&mut client_b, a_id, "New A").await;
        until_shows(&mut a.client().await, b.id(), "CPU B").await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unreachable_member_shows_what_it_last_gave_across_restarts() {
    bounded(async {
        let (machine_a, machine_b) = (Machine::new("CPU A"), Machine::new("CPU B"));
        let a = node_on(&machine_a).await;
        let b = node_on(&machine_b).await;
        join(&a, &b).await;
        until_shows(&mut a.client().await, b.id(), "CPU B").await;

        let b_id = b.id();
        let _b = b.stop().await;
        let shown = resources(&mut a.client().await).await;
        assert_eq!(
            member_model(&shown, b_id).as_deref(),
            Some("CPU B"),
            "B is stopped"
        );

        let a = a.restart().await;
        let shown = resources(&mut a.client().await).await;
        assert_eq!(
            member_model(&shown, b_id).as_deref(),
            Some("CPU B"),
            "and A restarted",
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_members_hardware_is_never_passed_on_by_another_member() {
    bounded(async {
        let machines = [
            Machine::new("CPU A"),
            Machine::new("CPU B"),
            Machine::new("CPU C"),
            Machine::new("CPU D"),
        ];
        let a = node_on(&machines[0]).await;
        let b = node_on(&machines[1]).await;
        let c = node_on(&machines[2]).await;
        join(&a, &b).await;
        join(&a, &c).await;
        until_shows(&mut a.client().await, c.id(), "CPU C").await;
        until_shows(&mut b.client().await, c.id(), "CPU C").await;

        // C goes away, and D joins: A and B both hold C's hardware, and neither gives it on.
        let c_id = c.id();
        let _c = c.stop().await;
        let d = node_on(&machines[3]).await;
        join(&a, &d).await;

        let mut client_d = d.client().await;
        until_shows(&mut client_d, a.id(), "CPU A").await;
        let shown = until_shows(&mut client_d, b.id(), "CPU B").await;
        assert_eq!(
            member_model(&shown, c_id),
            None,
            "D never heard from C: {shown:?}"
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_member_that_has_given_nothing_shows_unknown() {
    bounded(async {
        // A member nobody runs: listed, and never heard from.
        let member = Peer::bind().await;
        let member_id = member.id();
        let member_addr = member.addr();
        member.close().await;

        let machine = Machine::new("CPU A");
        let (mut config, _network, dir) = seeded_config(&[member_addr]);
        machine.host(&mut config);
        let a = TestNode::spawn_in(config, dir).await;

        let shown = resources(&mut a.client().await).await;

        assert_eq!(shown.members.len(), 1);
        assert_eq!(shown.members[0].node, member_id);
        assert_eq!(shown.members[0].hardware, None);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_member_on_noos_0_1_0_shows_unknown() {
    bounded(async {
        let machines = [
            Machine::new("CPU A"),
            Machine::new("Old"),
            Machine::new("CPU C"),
        ];
        let a = node_on(&machines[0]).await;
        let old = old_node_on(&machines[1]).await;
        let c = node_on(&machines[2]).await;
        join(&a, &old).await;
        join(&a, &c).await;

        // C's hardware arriving is what says A had the time to hear from both.
        let shown = until_shows(&mut a.client().await, c.id(), "CPU C").await;
        tokio::time::sleep(Duration::from_secs(2)).await;
        let shown_later = resources(&mut a.client().await).await;

        assert_eq!(member_model(&shown, old.id()), None, "{shown:?}");
        assert_eq!(
            member_model(&shown_later, old.id()),
            None,
            "{shown_later:?}"
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn members_on_noos_0_1_0_still_join_net_and_ping_this_version() {
    bounded(async {
        let machines = [
            Machine::new("New"),
            Machine::new("Old"),
            Machine::new("New 2"),
        ];
        let new = node_on(&machines[0]).await;
        let old = old_node_on(&machines[1]).await;
        let new_2 = node_on(&machines[2]).await;

        // An old node joins a new one, and a new one joins through the old one.
        join(&new, &old).await;
        join(&old, &new_2).await;

        let mut client_new = new.client().await;
        let mut client_old = old.client().await;
        let mut client_new_2 = new_2.client().await;
        for (client, others) in [
            (&mut client_new, [old.id(), new_2.id()]),
            (&mut client_old, [new.id(), new_2.id()]),
            (&mut client_new_2, [new.id(), old.id()]),
        ] {
            let network =
                crate::common::until_network(client, "every node lists the others", |network| {
                    others.iter().all(|other| network.is_member(*other))
                })
                .await;
            assert_eq!(network.members.len(), 2, "{network:?}");
            for other in others {
                client.ping(other).await.expect("a member answers a ping");
            }
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_node_reports_the_hardware_it_had_when_it_started() {
    bounded(async {
        let machine = Machine::new("At Start");
        let a = node_on(&machine).await;

        machine.set_model("Changed Later");
        let shown = resources(&mut a.client().await).await;
        assert_eq!(model(Some(&shown.hardware)).as_deref(), Some("At Start"));

        let a = a.restart().await;
        let shown = resources(&mut a.client().await).await;
        assert_eq!(
            model(Some(&shown.hardware)).as_deref(),
            Some("Changed Later"),
            "a restart reads the machine again",
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_member_that_leaves_is_forgotten_until_its_hardware_comes_again() {
    bounded(async {
        let machines = [
            Machine::new("CPU A"),
            Machine::new("CPU B"),
            Machine::new("CPU C"),
        ];
        let a = node_on(&machines[0]).await;
        let b = node_on(&machines[1]).await;
        let c = node_on(&machines[2]).await;
        join(&a, &b).await;
        join(&a, &c).await;
        let mut client_a = a.client().await;
        until_shows(&mut client_a, c.id(), "CPU C").await;

        c.client().await.leave().await.expect("C leaves");
        let c_id = c.id();
        let shown = until_resources(&mut client_a, "A no longer lists C", |shown| {
            shown.members.iter().all(|member| member.node != c_id)
        })
        .await;
        assert_eq!(shown.members.len(), 1, "{shown:?}");

        // C comes back as a node that gives no hardware, so anything A shows for it now is
        // something A kept from before C left.
        let mut stopped = c.stop().await;
        stopped.config.withhold(noos_node::Shared::Hardware);
        let c = stopped.start().await;
        join(&a, &c).await;
        until_shows(&mut client_a, b.id(), "CPU B").await;
        tokio::time::sleep(Duration::from_secs(2)).await;

        let shown = resources(&mut client_a).await;
        assert_eq!(member_model(&shown, c_id), None, "{shown:?}");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn leaving_forgets_every_members_hardware() {
    bounded(async {
        let machines = [
            Machine::new("CPU A"),
            Machine::new("CPU B"),
            Machine::new("CPU C"),
        ];
        let a = node_on(&machines[0]).await;
        let b = node_on(&machines[1]).await;
        let c = node_on(&machines[2]).await;
        join(&a, &b).await;
        join(&a, &c).await;
        let mut client_a = a.client().await;
        until_shows(&mut client_a, b.id(), "CPU B").await;
        until_shows(&mut client_a, c.id(), "CPU C").await;

        let c_id = c.id();
        let _c = c.stop().await;
        client_a.leave().await.expect("A leaves");

        let shown = resources(&mut client_a).await;
        assert_eq!(shown.members, [], "after a leave, only this node");
        assert_eq!(model(Some(&shown.hardware)).as_deref(), Some("CPU A"));

        // Back in through B, while C is still away: C was a member all along, and A shows it
        // as unknown, not as what C gave it before A left.
        join(&b, &a).await;
        let shown = until_shows(&mut client_a, b.id(), "CPU B").await;
        assert_eq!(member_model(&shown, c_id), None, "{shown:?}");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stranger_is_given_no_hardware_and_is_never_listed() {
    bounded(async {
        let member = Peer::bind().await;
        let machine = Machine::new("CPU A");
        let (mut config, network, dir) = seeded_config(&[member.addr()]);
        machine.host(&mut config);
        let a = TestNode::spawn_in(config, dir).await;
        let stranger = Peer::bind().await;

        let connection = stranger
            .dial(a.addr(), RESOURCES_ALPN)
            .await
            .expect("a node offers the resources protocol to anyone who asks");
        let (mut send, mut recv) = connection.open_bi().await.expect("open a stream");
        write_frame(
            &mut send,
            &ResourcesWire::Ask {
                network: *network.as_bytes(),
            },
        )
        .await
        .expect("ask for hardware");

        let reason = refusal(&connection).await;
        assert!(reason.contains("not a member"), "refused: {reason:?}");
        let rest = recv.read_to_end(1 << 16).await.unwrap_or_default();
        assert!(rest.is_empty(), "nothing was sent before the refusal");

        let shown = resources(&mut a.client().await).await;
        let listed: Vec<NodeId> = shown.members.iter().map(|member| member.node).collect();
        assert_eq!(listed, [member.id()], "the stranger is never listed");

        stranger.close().await;
        member.close().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_node_that_left_is_given_no_hardware() {
    bounded(async {
        let left = Peer::bind().await;
        let member = Peer::bind().await;
        let machine = Machine::new("CPU A");
        let (mut config, dir) = temp_config();
        machine.host(&mut config);
        let network = noos_node::NetworkId::generate();
        let nodes = [
            record_entry(&left.addr(), Status::Left, 3, left.id()),
            record_entry(&member.addr(), Status::Joined, 1, member.id()),
        ];
        write_record(&config, 3, Some(network), &nodes);
        let a = TestNode::spawn_in(config, dir).await;

        let connection = left
            .dial(a.addr(), RESOURCES_ALPN)
            .await
            .expect("a node offers the resources protocol to anyone who asks");
        let (mut send, _recv) = connection.open_bi().await.expect("open a stream");
        write_frame(
            &mut send,
            &ResourcesWire::Ask {
                network: *network.as_bytes(),
            },
        )
        .await
        .expect("ask for hardware");

        let reason = refusal(&connection).await;
        assert!(reason.contains("not a member"), "refused: {reason:?}");

        left.close().await;
        member.close().await;
    })
    .await;
}

/// A member that asks is answered with the node's hardware first, then gives its own, and
/// the node shows it: only after the answerer saw a member does it say anything.
#[tokio::test(flavor = "multi_thread")]
async fn a_member_that_asks_is_given_hardware_and_gives_its_own() {
    bounded(async {
        let member = Peer::bind().await;
        let machine = Machine::new("CPU A");
        let (mut config, network, dir) = seeded_config(&[member.addr()]);
        machine.host(&mut config);
        let a = TestNode::spawn_in(config, dir).await;

        let connection = member
            .dial(a.addr(), RESOURCES_ALPN)
            .await
            .expect("a member may open the resources protocol");
        let (mut send, mut recv) = connection.open_bi().await.expect("open a stream");
        write_frame(
            &mut send,
            &ResourcesWire::Ask {
                network: *network.as_bytes(),
            },
        )
        .await
        .expect("ask for hardware");

        let ResourcesWire::Hardware { hardware } = read_frame(&mut recv).await else {
            panic!("a member's ask is answered with hardware");
        };
        assert_eq!(model(Some(&hardware)).as_deref(), Some("CPU A"));

        let mut given = hardware.clone();
        given.cpu.as_mut().expect("a cpu").model = "Peer CPU".to_owned();
        write_frame(&mut send, &ResourcesWire::Hardware { hardware: given })
            .await
            .expect("give hardware back");
        send.finish().expect("finish the stream");
        let answer: ResourcesWire = read_frame(&mut recv).await;
        assert!(matches!(answer, ResourcesWire::Ack), "answered {answer:?}");
        connection.close(0u32.into(), b"done");

        let shown = resources(&mut a.client().await).await;
        assert_eq!(
            member_model(&shown, member.id()).as_deref(),
            Some("Peer CPU")
        );

        member.close().await;
    })
    .await;
}
