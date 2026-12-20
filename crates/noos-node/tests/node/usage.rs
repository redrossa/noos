use std::{
    fs,
    future::Future,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use iroh::{
    endpoint::Connection,
    protocol::{AcceptError, ProtocolHandler},
};
use noos_node::{Client, NodeId, Resources, Usage};
use serde::{Deserialize, Serialize};

use crate::common::{TestNode, join, seeded_node_with};
use crate::machine::{
    Machine, all_list_and_ping_each_other, config_with_a_left_node, listed, member_node_on,
    node_on, old_node_on, resources, until_shown,
};
use crate::protocols::{Peer, assert_refused_before_anything_was_sent, read_frame, write_frame};

const USAGE_ALPN: &[u8] = b"noos/usage/1";

#[derive(Debug, Clone, Serialize, Deserialize)]
enum UsageWire {
    Usage { network: [u8; 16], usage: Usage },
    Ack,
}

const EVERY: Duration = Duration::from_secs(10);

const REACHES_WITHIN: Duration = Duration::from_secs(15);

const KEPT_FOR: Duration = Duration::from_secs(30);

fn bounded_for<T>(limit: Duration, test: impl Future<Output = T>) -> impl Future<Output = T> {
    let test = Box::pin(test);
    async move {
        let Ok(done) = tokio::time::timeout(limit, test).await else {
            panic!("hung: nothing happened in {limit:?}");
        };
        done
    }
}

const GIB_KIB: u64 = 1 << 20;

fn machine_with_free(model: &str, free: u64) -> Machine {
    let machine = Machine::new(model);
    let vm_stat = machine.outside("vm_stat.txt");
    machine.tool("vm_stat", &format!("cat '{}'", vm_stat.display()));
    set_free(&machine, free);
    machine
}

fn set_free(machine: &Machine, free: u64) {
    fs::write(
        machine.root().join("proc/meminfo"),
        format!("MemTotal:       33554432 kB\nMemAvailable:   {free} kB\n"),
    )
    .expect("write a meminfo");
    fs::write(
        machine.outside("vm_stat.txt"),
        format!(
            "Mach Virtual Memory Statistics: (page size of 4096 bytes)\n\
             Pages free:                               {}.\n\
             Pages active:                             1000.\n\
             Pages inactive:                              0.\n\
             Pages speculative:                           0.\n",
            free / 4
        ),
    )
    .expect("write what vm_stat prints");
}

async fn two_joined(free_a: u64, free_b: u64) -> (Machine, Machine, TestNode, TestNode) {
    let machine_a = machine_with_free("CPU A", free_a);
    let machine_b = machine_with_free("CPU B", free_b);
    let a = node_on(&machine_a).await;
    let b = node_on(&machine_b).await;
    join(&b, &a).await;
    (machine_a, machine_b, a, b)
}

fn member_usage(resources: &Resources, node: NodeId) -> Usage {
    resources
        .members
        .iter()
        .find(|member| member.node == node)
        .unwrap_or_else(|| panic!("{node} is not listed: {resources:?}"))
        .usage
        .clone()
}

fn member_model(resources: &Resources, node: NodeId) -> Option<String> {
    resources
        .members
        .iter()
        .find(|member| member.node == node)
        .and_then(|member| member.hardware.as_ref())
        .and_then(|hardware| hardware.cpu.as_ref())
        .map(|cpu| cpu.model.clone())
}

async fn until(
    client: &mut Client,
    within: Duration,
    what: &str,
    settled: impl Fn(&Resources) -> bool,
) -> (Instant, Resources) {
    until_shown(client, within, what, settled).await
}

async fn until_own_free(client: &mut Client, within: Duration, kib: u64) -> Instant {
    let (at, _) = until(client, within, &format!("own free is {kib} KiB"), |shown| {
        shown.usage.free == Some(kib * 1024)
    })
    .await;
    at
}

async fn until_member_free(
    client: &mut Client,
    within: Duration,
    node: NodeId,
    kib: u64,
) -> Instant {
    let (at, _) = until(
        client,
        within,
        &format!("{node}'s free is {kib} KiB"),
        |shown| {
            shown
                .members
                .iter()
                .any(|member| member.node == node && member.usage.free == Some(kib * 1024))
        },
    )
    .await;
    at
}

#[tokio::test(flavor = "multi_thread")]
async fn a_nodes_own_usage_is_unknown_until_its_first_measurement() {
    bounded_for(Duration::from_secs(60), async {
        let machine = machine_with_free("CPU A", 8 * GIB_KIB);
        let started = Instant::now();
        let a = node_on(&machine).await;
        let mut client = a.client().await;

        let shown = resources(&mut client).await;
        assert_eq!(shown.usage, Usage::default(), "{shown:?}");

        let measured = until_own_free(&mut client, Duration::from_secs(13), 8 * GIB_KIB).await;
        let after = measured - started;
        assert!(
            after >= Duration::from_millis(9500),
            "measured {after:?} after it started"
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_node_measures_its_usage_every_10_seconds() {
    bounded_for(Duration::from_secs(60), async {
        let machine = machine_with_free("CPU A", 8 * GIB_KIB);
        let a = node_on(&machine).await;
        let mut client = a.client().await;
        let first = until_own_free(&mut client, Duration::from_secs(13), 8 * GIB_KIB).await;

        set_free(&machine, 6 * GIB_KIB);
        let second = until_own_free(&mut client, Duration::from_secs(12), 6 * GIB_KIB).await;

        let apart = second - first;
        assert!(
            apart >= EVERY.checked_sub(Duration::from_millis(1500)).unwrap()
                && apart <= EVERY + Duration::from_millis(1500),
            "measured {apart:?} apart",
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_members_usage_reaches_another_member_within_15_seconds_of_being_measured() {
    bounded_for(Duration::from_secs(90), async {
        let (_machine_a, machine_b, a, b) = two_joined(8 * GIB_KIB, 4 * GIB_KIB).await;
        let (mut client_a, mut client_b) = (a.client().await, b.client().await);
        until_own_free(&mut client_b, Duration::from_secs(13), 4 * GIB_KIB).await;

        set_free(&machine_b, 2 * GIB_KIB);
        let measured = until_own_free(&mut client_b, Duration::from_secs(12), 2 * GIB_KIB).await;
        let arrived = until_member_free(
            &mut client_a,
            REACHES_WITHIN + Duration::from_secs(1),
            b.id(),
            2 * GIB_KIB,
        )
        .await;

        let took = arrived.saturating_duration_since(measured);
        assert!(took <= REACHES_WITHIN, "took {took:?} to arrive");

        until_member_free(&mut client_b, REACHES_WITHIN, a.id(), 8 * GIB_KIB).await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_member_not_heard_from_in_30_seconds_shows_unknown_usage_and_keeps_its_hardware() {
    bounded_for(Duration::from_secs(120), async {
        let (_machine_a, _machine_b, a, b) = two_joined(8 * GIB_KIB, 4 * GIB_KIB).await;
        let mut client_a = a.client().await;
        until_member_free(&mut client_a, Duration::from_secs(30), b.id(), 4 * GIB_KIB).await;

        let b_id = b.id();
        let _b = b.stop().await;
        let stopped = Instant::now();

        tokio::time::sleep(Duration::from_secs(15)).await;
        let shown = resources(&mut client_a).await;
        assert_eq!(
            member_usage(&shown, b_id).free,
            Some(4 * GIB_KIB * 1024),
            "{shown:?}"
        );

        let (_, shown) = until(
            &mut client_a,
            (stopped + KEPT_FOR + Duration::from_secs(1)) - Instant::now(),
            "B's usage is unknown",
            |shown| member_usage(shown, b_id) == Usage::default(),
        )
        .await;
        assert_eq!(
            member_model(&shown, b_id).as_deref(),
            Some("CPU B"),
            "{shown:?}"
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_member_never_heard_from_shows_unknown_usage() {
    bounded_for(Duration::from_secs(60), async {
        let member = Peer::bind().await;
        let member_id = member.id();
        let member_addr = member.addr();
        member.close().await;

        let machine = machine_with_free("CPU A", 8 * GIB_KIB);
        let (a, _network) = seeded_node_with(&[member_addr], |config| machine.host(config)).await;
        let mut client = a.client().await;
        until_own_free(&mut client, Duration::from_secs(13), 8 * GIB_KIB).await;

        let shown = resources(&mut client).await;
        assert_eq!(member_usage(&shown, member_id), Usage::default());
    })
    .await;
}

#[derive(Debug, Clone, Default)]
struct Collector(Arc<Mutex<Vec<UsageWire>>>);

impl Collector {
    fn given(&self) -> Vec<UsageWire> {
        self.0.lock().expect("collector lock").clone()
    }
}

impl ProtocolHandler for Collector {
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        let (mut send, mut recv) = connection.accept_bi().await?;
        let message: UsageWire = read_frame(&mut recv).await;
        self.0.lock().expect("collector lock").push(message);
        write_frame(&mut send, &UsageWire::Ack)
            .await
            .map_err(AcceptError::from_err)?;
        send.finish().map_err(AcceptError::from_err)?;
        let _ = connection.closed().await;
        Ok(())
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_node_gives_its_usage_only_to_members_of_its_network() {
    bounded_for(Duration::from_secs(60), async {
        let (to_member, to_left) = (Collector::default(), Collector::default());
        let member = Peer::bind_with(USAGE_ALPN, to_member.clone()).await;
        let left = Peer::bind_with(USAGE_ALPN, to_left.clone()).await;
        let machine = machine_with_free("CPU A", 8 * GIB_KIB);
        let (config, network, dir) = config_with_a_left_node(&machine, &left, &member);
        let _a = TestNode::spawn_in(config, dir).await;

        let deadline = Instant::now() + EVERY + REACHES_WITHIN;
        while to_member.given().is_empty() {
            assert!(Instant::now() < deadline, "the member was given no usage");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;

        let UsageWire::Usage {
            network: claimed,
            usage,
        } = to_member.given()[0].clone()
        else {
            panic!("given {:?}", to_member.given());
        };
        assert_eq!(claimed, *network.as_bytes());
        assert_eq!(usage.free, Some(8 * GIB_KIB * 1024));
        assert!(
            to_left.given().is_empty(),
            "a node that left was given usage"
        );

        member.close().await;
        left.close().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_member_that_gives_its_usage_is_shown_with_it() {
    bounded_for(Duration::from_secs(30), async {
        let machine = machine_with_free("CPU A", 8 * GIB_KIB);
        let (member, a, network) = member_node_on(&machine).await;

        let given = Usage {
            busy: Some(42),
            free: Some(3 << 30),
            gpus: vec![Some(1 << 30), None],
        };
        let connection = member.open(&a, USAGE_ALPN).await;
        let (mut send, mut recv) = connection.open_bi().await.expect("open a stream");
        write_frame(
            &mut send,
            &UsageWire::Usage {
                network: *network.as_bytes(),
                usage: given.clone(),
            },
        )
        .await
        .expect("give usage");
        send.finish().expect("finish the stream");
        let answer: UsageWire = read_frame(&mut recv).await;
        assert!(matches!(answer, UsageWire::Ack), "answered {answer:?}");
        connection.close(0u32.into(), b"done");

        let shown = resources(&mut a.client().await).await;
        assert_eq!(member_usage(&shown, member.id()), given);

        member.close().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stranger_is_refused_and_its_usage_is_never_kept() {
    bounded_for(Duration::from_secs(30), async {
        let machine = machine_with_free("CPU A", 8 * GIB_KIB);
        let (member, a, network) = member_node_on(&machine).await;
        let stranger = Peer::bind().await;
        let given = Usage {
            busy: Some(42),
            free: Some(3 << 30),
            gpus: Vec::new(),
        };

        for (dialler, claimed) in [
            (&stranger, *network.as_bytes()),
            (&member, *noos_node::NetworkId::generate().as_bytes()),
        ] {
            let connection = dialler.open(&a, USAGE_ALPN).await;
            let (mut send, mut recv) = connection.open_bi().await.expect("open a stream");
            write_frame(
                &mut send,
                &UsageWire::Usage {
                    network: claimed,
                    usage: given.clone(),
                },
            )
            .await
            .expect("give usage");

            assert_refused_before_anything_was_sent(&connection, &mut recv).await;
        }

        let shown = resources(&mut a.client().await).await;
        assert_eq!(
            listed(&shown),
            [member.id()],
            "the stranger is never listed"
        );
        assert_eq!(member_usage(&shown, member.id()), Usage::default());

        stranger.close().await;
        member.close().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn members_on_noos_0_1_11_show_unknown_usage_and_still_join_net_and_ping() {
    bounded_for(Duration::from_secs(90), async {
        let machines = [
            machine_with_free("New", 8 * GIB_KIB),
            machine_with_free("Old", 4 * GIB_KIB),
            machine_with_free("New 2", 2 * GIB_KIB),
        ];
        let new = node_on(&machines[0]).await;
        let old = old_node_on(&machines[1], noos_node::Shared::Usage).await;
        let new_2 = node_on(&machines[2]).await;

        join(&old, &new).await;
        join(&new_2, &old).await;

        let mut client_new = all_list_and_ping_each_other(&new, &old, &new_2).await;

        until_member_free(
            &mut client_new,
            EVERY + REACHES_WITHIN,
            new_2.id(),
            2 * GIB_KIB,
        )
        .await;
        let (_, shown) = until(
            &mut client_new,
            Duration::from_secs(10),
            "New shows Old's hardware",
            |shown| member_model(shown, old.id()).as_deref() == Some("Old"),
        )
        .await;
        assert_eq!(
            member_usage(&shown, old.id()),
            Usage::default(),
            "{shown:?}"
        );
    })
    .await;
}
