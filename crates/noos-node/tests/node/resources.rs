use std::{
    fs,
    os::unix::fs::PermissionsExt,
    time::{Duration, Instant},
};

use noos_node::{Client, Hardware, NodeId, Resources};
use serde::{Deserialize, Serialize};

use crate::common::{TestNode, bounded, join, seeded_node_with};
use crate::machine::{
    Machine, all_list_and_ping_each_other, config_with_a_left_node, listed, member_node_on,
    node_on, old_node_on, resources, until_shown,
};
use crate::protocols::{
    Peer, assert_refused_before_anything_was_sent, read_frame, refusal, write_frame,
};

const RESOURCES_ALPN: &[u8] = b"noos/resources/1";

#[derive(Debug, Serialize, Deserialize)]
enum ResourcesWire {
    Ask { network: [u8; 16] },
    Hardware { hardware: Hardware },
    Ack,
}

const WITHIN: Duration = Duration::from_secs(10);

fn model(hardware: Option<&Hardware>) -> Option<String> {
    hardware.and_then(|hardware| hardware.cpu.as_ref().map(|cpu| cpu.model.clone()))
}

fn member_model(resources: &Resources, node: NodeId) -> Option<String> {
    let member = resources
        .members
        .iter()
        .find(|member| member.node == node)
        .unwrap_or_else(|| panic!("{node} is not listed: {resources:?}"));
    model(member.hardware.as_ref())
}

async fn until_resources(
    client: &mut Client,
    what: &str,
    settled: impl Fn(&Resources) -> bool,
) -> Resources {
    until_shown(client, WITHIN, what, settled).await.1
}

async fn until_shows(client: &mut Client, node: NodeId, expected: &str) -> Resources {
    until_resources(client, &format!("shows {node} on {expected}"), |shown| {
        shown.members.iter().any(|member| {
            member.node == node && model(member.hardware.as_ref()).as_deref() == Some(expected)
        })
    })
    .await
}

async fn three_joined() -> ([Machine; 3], TestNode, TestNode, TestNode) {
    let machines = [
        Machine::new("CPU A"),
        Machine::new("CPU B"),
        Machine::new("CPU C"),
    ];
    let a = node_on(&machines[0]).await;
    let b = node_on(&machines[1]).await;
    let c = node_on(&machines[2]).await;
    join(&b, &a).await;
    join(&c, &a).await;
    (machines, a, b, c)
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

#[tokio::test(flavor = "multi_thread")]
async fn a_slow_tool_does_not_hold_up_a_node_starting() {
    bounded(async {
        let machine = Machine::new("Slow CPU");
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

        join(&b, &a).await;

        until_shows(&mut a.client().await, b.id(), "CPU B").await;
        let shown = until_shows(&mut b.client().await, a.id(), "CPU A").await;
        assert_eq!(model(Some(&shown.hardware)).as_deref(), Some("CPU B"));
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn members_see_a_new_member_they_never_dialled_within_10_seconds() {
    bounded(async {
        let (_machines, _a, b, c) = three_joined().await;

        until_shows(&mut b.client().await, c.id(), "CPU C").await;
        until_shows(&mut c.client().await, b.id(), "CPU B").await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn members_are_reported_in_node_id_order() {
    bounded(async {
        let (_machines, a, b, c) = three_joined().await;

        let shown = resources(&mut a.client().await).await;

        let mut sorted = vec![b.id(), c.id()];
        sorted.sort();
        assert_eq!(listed(&shown), sorted);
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
        join(&b, &a).await;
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
        join(&b, &a).await;
        let mut client_b = b.client().await;
        until_shows(&mut client_b, a.id(), "Old A").await;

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
        join(&b, &a).await;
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
        join(&b, &a).await;
        join(&c, &a).await;
        until_shows(&mut a.client().await, c.id(), "CPU C").await;
        until_shows(&mut b.client().await, c.id(), "CPU C").await;

        let c_id = c.id();
        let _c = c.stop().await;
        let d = node_on(&machines[3]).await;
        join(&d, &a).await;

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
        let member = Peer::bind().await;
        let member_id = member.id();
        let member_addr = member.addr();
        member.close().await;

        let machine = Machine::new("CPU A");
        let (a, _network) = seeded_node_with(&[member_addr], |config| machine.host(config)).await;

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
        let old = old_node_on(&machines[1], noos_node::Shared::Hardware).await;
        let c = node_on(&machines[2]).await;
        join(&old, &a).await;
        join(&c, &a).await;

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
        let old = old_node_on(&machines[1], noos_node::Shared::Hardware).await;
        let new_2 = node_on(&machines[2]).await;

        join(&old, &new).await;
        join(&new_2, &old).await;

        all_list_and_ping_each_other(&new, &old, &new_2).await;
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
        let (_machines, a, b, c) = three_joined().await;
        let mut client_a = a.client().await;
        until_shows(&mut client_a, c.id(), "CPU C").await;

        c.client().await.leave().await.expect("C leaves");
        let c_id = c.id();
        let shown = until_resources(&mut client_a, "A no longer lists C", |shown| {
            shown.members.iter().all(|member| member.node != c_id)
        })
        .await;
        assert_eq!(shown.members.len(), 1, "{shown:?}");

        let mut stopped = c.stop().await;
        stopped.config.withhold(noos_node::Shared::Hardware);
        let c = stopped.start().await;
        join(&c, &a).await;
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
        let (_machines, a, b, c) = three_joined().await;
        let mut client_a = a.client().await;
        until_shows(&mut client_a, b.id(), "CPU B").await;
        until_shows(&mut client_a, c.id(), "CPU C").await;

        let c_id = c.id();
        let _c = c.stop().await;
        client_a.leave().await.expect("A leaves");

        let shown = resources(&mut client_a).await;
        assert_eq!(shown.members, [], "after a leave, only this node");
        assert_eq!(model(Some(&shown.hardware)).as_deref(), Some("CPU A"));

        join(&a, &b).await;
        let shown = until_shows(&mut client_a, b.id(), "CPU B").await;
        assert_eq!(member_model(&shown, c_id), None, "{shown:?}");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stranger_is_given_no_hardware_and_is_never_listed() {
    bounded(async {
        let machine = Machine::new("CPU A");
        let (member, a, network) = member_node_on(&machine).await;
        let stranger = Peer::bind().await;

        let connection = stranger.open(&a, RESOURCES_ALPN).await;
        let (mut send, mut recv) = connection.open_bi().await.expect("open a stream");
        write_frame(
            &mut send,
            &ResourcesWire::Ask {
                network: *network.as_bytes(),
            },
        )
        .await
        .expect("ask for hardware");

        assert_refused_before_anything_was_sent(&connection, &mut recv).await;

        let shown = resources(&mut a.client().await).await;
        assert_eq!(
            listed(&shown),
            [member.id()],
            "the stranger is never listed"
        );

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
        let (config, network, dir) = config_with_a_left_node(&machine, &left, &member);
        let a = TestNode::spawn_in(config, dir).await;

        let connection = left.open(&a, RESOURCES_ALPN).await;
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

#[tokio::test(flavor = "multi_thread")]
async fn a_member_that_asks_is_given_hardware_and_gives_its_own() {
    bounded(async {
        let machine = Machine::new("CPU A");
        let (member, a, network) = member_node_on(&machine).await;

        let connection = member.open(&a, RESOURCES_ALPN).await;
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
