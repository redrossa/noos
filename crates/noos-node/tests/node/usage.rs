//! Usage: how busy a node's machine is, which it measures every 10 seconds, and how each
//! member's reaches the others.
//!
//! Each node here runs on a machine of its own whose free memory a test sets and changes: a
//! test root whose `/proc/meminfo` names it, for a node on Linux, and a `vm_stat` that prints
//! it, for a node on macOS. Its CPU model, named the same two ways as in the hardware tests,
//! tells two machines apart.
//!
//! These tests wait for real measurements, 10 seconds apart, so they get longer than
//! [`TEST_TIMEOUT`](crate::common::TEST_TIMEOUT) to finish in.

use std::{
    fs,
    future::Future,
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use iroh::{
    endpoint::Connection,
    protocol::{AcceptError, ProtocolHandler},
};
use noos_node::{Client, Config, NodeId, Resources, Usage};
use serde::{Deserialize, Serialize};
use tempfile::TempDir;

use crate::common::{
    Status, TRIO_ANNOUNCE_LIMIT, TestNode, issue, record_entry, seeded_config,
    spawn_changing_config, temp_config, write_record,
};
use crate::protocols::{Peer, read_frame, refusal, write_frame};

/// The ALPN members give each other their usage on, spelled out here rather than read from
/// the crate: it is the name another implementation dials, so renaming it has to be a
/// decision.
const USAGE_ALPN: &[u8] = b"noos/usage/1";

/// The messages on the usage protocol, spelled out for the same reason: the order of the
/// variants is part of the encoding.
#[derive(Debug, Clone, Serialize, Deserialize)]
enum UsageWire {
    /// What the dialler sends: the network it claims, and its usage.
    Usage { network: [u8; 16], usage: Usage },
    /// "I stored it."
    Ack,
}

/// How often a node measures its usage.
const EVERY: Duration = Duration::from_secs(10);

/// How long a member's usage may take to reach another member once measured.
const REACHES_WITHIN: Duration = Duration::from_secs(15);

/// How long a member's usage is shown after it was received.
const KEPT_FOR: Duration = Duration::from_secs(30);

/// Await `test`, failing it if it is still going after `limit`.
/// The body is boxed, as [`bounded`](crate::common::bounded) boxes it.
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

/// A machine for one node: a test root and a tools directory.
struct Machine {
    dir: TempDir,
}

impl Machine {
    /// A machine whose CPU is `model`, with `free` KiB of memory free.
    fn new(model: &str, free: u64) -> Machine {
        let dir = tempfile::tempdir().expect("a temp dir for a machine");
        let machine = Machine { dir };
        fs::create_dir_all(machine.bin()).expect("a tools dir");

        let proc = machine.root().join("proc");
        fs::create_dir_all(&proc).expect("a proc dir in the root");
        fs::write(
            proc.join("cpuinfo"),
            format!("processor\t: 0\nmodel name\t: {model}\n"),
        )
        .expect("write a cpuinfo");
        let quoted = model.replace('\'', "'\\''");
        machine.tool(
            "sysctl",
            &format!(
                "case \"$2\" in\n\
                 machdep.cpu.brand_string) echo '{quoted}' ;;\n\
                 hw.logicalcpu) echo 1 ;;\n\
                 *) exit 1 ;;\n\
                 esac"
            ),
        );
        let vm_stat = machine.dir.path().join("vm_stat.txt");
        machine.tool("vm_stat", &format!("cat '{}'", vm_stat.display()));

        machine.set_free(free);
        machine
    }

    fn root(&self) -> PathBuf {
        self.dir.path().join("root")
    }

    fn bin(&self) -> PathBuf {
        self.dir.path().join("bin")
    }

    fn tool(&self, name: &str, script: &str) {
        let at = self.bin().join(name);
        fs::write(&at, format!("#!/bin/sh\n{script}\n")).expect("write a tool");
        fs::set_permissions(&at, fs::Permissions::from_mode(0o755)).expect("make it runnable");
    }

    /// Make `free` KiB of this machine's memory free, a multiple of 4: available to new
    /// work on Linux, and free 4 KiB pages on macOS.
    fn set_free(&self, free: u64) {
        fs::write(
            self.root().join("proc/meminfo"),
            format!("MemTotal:       33554432 kB\nMemAvailable:   {free} kB\n"),
        )
        .expect("write a meminfo");
        fs::write(
            self.dir.path().join("vm_stat.txt"),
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

    /// Run the node `config` describes on this machine.
    fn host(&self, config: &mut Config) {
        config.test_root = Some(self.root());
        config.tool_path = Some(self.bin().into_os_string());
        config.announce_timeout = TRIO_ANNOUNCE_LIMIT;
    }
}

async fn node_on(machine: &Machine) -> TestNode {
    spawn_changing_config(|config| machine.host(config)).await
}

/// A node on `machine` standing in for a node on noos 0.1.11 or earlier: no usage protocol.
async fn old_node_on(machine: &Machine) -> TestNode {
    spawn_changing_config(|config| {
        machine.host(config);
        config.withhold(noos_node::Shared::Usage);
    })
    .await
}

async fn join(inviter: &TestNode, joiner: &TestNode) {
    let invite = issue(inviter).await;
    joiner
        .client()
        .await
        .join(&invite)
        .await
        .expect("join the inviter");
}

async fn resources(client: &mut Client) -> Resources {
    client
        .resources()
        .await
        .expect("the node reports resources")
}

/// The usage `resources` shows for the member `node`.
fn member_usage(resources: &Resources, node: NodeId) -> Usage {
    resources
        .members
        .iter()
        .find(|member| member.node == node)
        .unwrap_or_else(|| panic!("{node} is not listed: {resources:?}"))
        .usage
        .clone()
}

/// The CPU model `resources` shows for the member `node`.
fn member_model(resources: &Resources, node: NodeId) -> Option<String> {
    resources
        .members
        .iter()
        .find(|member| member.node == node)
        .and_then(|member| member.hardware.as_ref())
        .and_then(|hardware| hardware.cpu.as_ref())
        .map(|cpu| cpu.model.clone())
}

/// Ask `client`'s node until `settled` holds, failing after `within` with what it showed
/// last. When it holds, as close to that moment as asking every 50 ms gets.
async fn until(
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

/// Wait until `client`'s node shows its own free memory as `kib` KiB.
async fn until_own_free(client: &mut Client, within: Duration, kib: u64) -> Instant {
    let (at, _) = until(client, within, &format!("own free is {kib} KiB"), |shown| {
        shown.usage.free == Some(kib * 1024)
    })
    .await;
    at
}

/// Wait until `client`'s node shows `node`'s free memory as `kib` KiB.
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

/// Until it first measures, 10 seconds after it starts, a node knows none of its usage.
#[tokio::test(flavor = "multi_thread")]
async fn a_nodes_own_usage_is_unknown_until_its_first_measurement() {
    bounded_for(Duration::from_secs(60), async {
        let machine = Machine::new("CPU A", 8 * GIB_KIB);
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
        let machine = Machine::new("CPU A", 8 * GIB_KIB);
        let a = node_on(&machine).await;
        let mut client = a.client().await;
        let first = until_own_free(&mut client, Duration::from_secs(13), 8 * GIB_KIB).await;

        machine.set_free(6 * GIB_KIB);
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

/// A member's usage reaches another member within 15 seconds of the member measuring it,
/// which is when the member itself shows it.
#[tokio::test(flavor = "multi_thread")]
async fn a_members_usage_reaches_another_member_within_15_seconds_of_being_measured() {
    bounded_for(Duration::from_secs(90), async {
        let (machine_a, machine_b) = (
            Machine::new("CPU A", 8 * GIB_KIB),
            Machine::new("CPU B", 4 * GIB_KIB),
        );
        let a = node_on(&machine_a).await;
        let b = node_on(&machine_b).await;
        join(&a, &b).await;
        let (mut client_a, mut client_b) = (a.client().await, b.client().await);
        until_own_free(&mut client_b, Duration::from_secs(13), 4 * GIB_KIB).await;

        machine_b.set_free(2 * GIB_KIB);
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

        // And the other way round.
        until_member_free(&mut client_b, REACHES_WITHIN, a.id(), 8 * GIB_KIB).await;
    })
    .await;
}

/// A member that stops is shown with the usage it last gave until 30 seconds after that,
/// then with its usage unknown, and still with its hardware.
#[tokio::test(flavor = "multi_thread")]
async fn a_member_not_heard_from_in_30_seconds_shows_unknown_usage_and_keeps_its_hardware() {
    bounded_for(Duration::from_secs(120), async {
        let (machine_a, machine_b) = (
            Machine::new("CPU A", 8 * GIB_KIB),
            Machine::new("CPU B", 4 * GIB_KIB),
        );
        let a = node_on(&machine_a).await;
        let b = node_on(&machine_b).await;
        join(&a, &b).await;
        let mut client_a = a.client().await;
        until_member_free(&mut client_a, Duration::from_secs(30), b.id(), 4 * GIB_KIB).await;

        let b_id = b.id();
        let _b = b.stop().await;
        let stopped = Instant::now();

        // B gave its usage at most 10 seconds before it stopped, so it is still shown 15
        // seconds after.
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

/// A member that never gave any usage, such as one that is never there, shows it unknown.
#[tokio::test(flavor = "multi_thread")]
async fn a_member_never_heard_from_shows_unknown_usage() {
    bounded_for(Duration::from_secs(60), async {
        let member = Peer::bind().await;
        let member_id = member.id();
        let member_addr = member.addr();
        member.close().await;

        let machine = Machine::new("CPU A", 8 * GIB_KIB);
        let (mut config, _network, dir) = seeded_config(&[member_addr]);
        machine.host(&mut config);
        let a = TestNode::spawn_in(config, dir).await;
        let mut client = a.client().await;
        until_own_free(&mut client, Duration::from_secs(13), 8 * GIB_KIB).await;

        let shown = resources(&mut client).await;
        assert_eq!(member_usage(&shown, member_id), Usage::default());
    })
    .await;
}

/// A usage protocol handler that keeps every message it is given, and acknowledges it.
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

/// A node gives its usage to the members its record lists, and not to a node that left.
#[tokio::test(flavor = "multi_thread")]
async fn a_node_gives_its_usage_only_to_members_of_its_network() {
    bounded_for(Duration::from_secs(60), async {
        let (to_member, to_left) = (Collector::default(), Collector::default());
        let member = Peer::bind_with(USAGE_ALPN, to_member.clone()).await;
        let left = Peer::bind_with(USAGE_ALPN, to_left.clone()).await;
        let machine = Machine::new("CPU A", 8 * GIB_KIB);
        let (mut config, dir) = temp_config();
        machine.host(&mut config);
        let network = noos_node::NetworkId::generate();
        let nodes = [
            record_entry(&left.addr(), Status::Left, 3, left.id()),
            record_entry(&member.addr(), Status::Joined, 1, member.id()),
        ];
        write_record(&config, 3, Some(network), &nodes);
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

/// A member that gives its usage is acknowledged, and shown with it.
#[tokio::test(flavor = "multi_thread")]
async fn a_member_that_gives_its_usage_is_shown_with_it() {
    bounded_for(Duration::from_secs(30), async {
        let member = Peer::bind().await;
        let machine = Machine::new("CPU A", 8 * GIB_KIB);
        let (mut config, network, dir) = seeded_config(&[member.addr()]);
        machine.host(&mut config);
        let a = TestNode::spawn_in(config, dir).await;

        let given = Usage {
            busy: Some(42),
            free: Some(3 << 30),
            gpus: vec![Some(1 << 30), None],
        };
        let connection = member
            .dial(a.addr(), USAGE_ALPN)
            .await
            .expect("a member may open the usage protocol");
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

/// A stranger, or a member claiming another network, is refused, and what it gave is
/// never shown.
#[tokio::test(flavor = "multi_thread")]
async fn a_stranger_is_refused_and_its_usage_is_never_kept() {
    bounded_for(Duration::from_secs(30), async {
        let member = Peer::bind().await;
        let machine = Machine::new("CPU A", 8 * GIB_KIB);
        let (mut config, network, dir) = seeded_config(&[member.addr()]);
        machine.host(&mut config);
        let a = TestNode::spawn_in(config, dir).await;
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
            let connection = dialler
                .dial(a.addr(), USAGE_ALPN)
                .await
                .expect("a node offers the usage protocol to anyone who asks");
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

            let reason = refusal(&connection).await;
            assert!(reason.contains("not a member"), "refused: {reason:?}");
            let rest = recv.read_to_end(1 << 16).await.unwrap_or_default();
            assert!(rest.is_empty(), "nothing was sent before the refusal");
        }

        let shown = resources(&mut a.client().await).await;
        let listed: Vec<NodeId> = shown.members.iter().map(|member| member.node).collect();
        assert_eq!(listed, [member.id()], "the stranger is never listed");
        assert_eq!(member_usage(&shown, member.id()), Usage::default());

        stranger.close().await;
        member.close().await;
    })
    .await;
}

/// A member on noos 0.1.11 or earlier gives no usage, so it shows its hardware with its
/// usage unknown, and still joins, lists and pings as before.
#[tokio::test(flavor = "multi_thread")]
async fn members_on_noos_0_1_11_show_unknown_usage_and_still_join_net_and_ping() {
    bounded_for(Duration::from_secs(90), async {
        let machines = [
            Machine::new("New", 8 * GIB_KIB),
            Machine::new("Old", 4 * GIB_KIB),
            Machine::new("New 2", 2 * GIB_KIB),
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

        // New 2's usage arriving is what says New had the time to hear from both.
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
