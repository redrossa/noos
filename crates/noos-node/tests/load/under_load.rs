//! The steps of `network_name::a_node_that_joins_another_network_takes_its_name`, with its
//! assertions and time limits, in [`COPIES`] copies on [`THREADS`] threads: see
//! [the binary](crate).

use std::{
    future::Future,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use noos_node::{Config, NetworkName};
use tokio::{
    sync::{Barrier, Semaphore},
    task::JoinSet,
};

use crate::common::{
    SETTLE_TIMEOUT, TRIO_ANNOUNCE_LIMIT, TestNode, bounded, issue, spawn_changing_config,
};

/// How many copies of a test run.
pub(crate) const COPIES: usize = 32;

/// How many threads they share.
pub(crate) const THREADS: usize = 2;

/// How many copies are set up at a time. Setting up is not what a test here checks, so it is
/// spared the load the step it checks is taken under.
const SETTING_UP: usize = 4;

/// How long the test watches the nodes once B has the name, before it checks that every node
/// still has the name it should: as long as `network_name`'s tests do.
const QUIET: Duration = Duration::from_secs(3);

/// Held by the test that runs, so that a test added here later doesn't run beside it and add to
/// its load.
static ALONE: Mutex<()> = Mutex::new(());

/// Set up [`COPIES`] copies of a test with `setup`, [`SETTING_UP`] at a time, then, once every
/// copy is set up, take the test's `step` in every copy at once, all on a runtime of [`THREADS`]
/// threads. Setting up and the step are each bounded as every node test is, and the test fails as
/// the first copy that failed did.
fn under_load<S, SF, F>(setup: impl Fn() -> SF, step: impl Fn(S) -> F + Clone + Send + 'static)
where
    S: Send + 'static,
    SF: Future<Output = S> + Send + 'static,
    F: Future<Output = ()> + Send + 'static,
{
    let _alone = ALONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(THREADS)
        .enable_all()
        .build()
        .expect("a runtime");
    runtime.block_on(async {
        let set_up = Arc::new(Barrier::new(COPIES));
        let setting_up = Arc::new(Semaphore::new(SETTING_UP));
        let mut copies = JoinSet::new();
        for _ in 0..COPIES {
            let setting = setup();
            let set_up = Arc::clone(&set_up);
            let setting_up = Arc::clone(&setting_up);
            let step = step.clone();
            copies.spawn(async move {
                let turn = setting_up.acquire_owned().await.expect("a turn to set up");
                let state = bounded(setting).await;
                drop(turn);
                set_up.wait().await;
                bounded(step(state)).await;
            });
        }
        while let Some(copy) = copies.join_next().await {
            if let Err(err) = copy {
                std::panic::resume_unwind(err.into_panic());
            }
        }
    });
}

/// A node that waits [`TRIO_ANNOUNCE_LIMIT`] for a member it tells something, as the network name
/// tests' nodes do.
async fn spawn() -> TestNode {
    spawn_changing_config(|config: &mut Config| {
        config.announce_timeout = TRIO_ANNOUNCE_LIMIT;
    })
    .await
}

/// `joiner` joins `inviter`'s network with a code `inviter` issued.
async fn join(joiner: &TestNode, inviter: &TestNode) {
    let invite = issue(inviter).await;
    joiner
        .client()
        .await
        .join(&invite)
        .await
        .expect("join the inviter's network");
}

/// Two nodes in one network: the second joined the first's, and reached it.
async fn pair() -> [TestNode; 2] {
    let first = spawn().await;
    let second = spawn().await;
    join(&second, &first).await;
    second
        .client()
        .await
        .ping(first.id())
        .await
        .expect("the joiner reaches its inviter");
    [first, second]
}

/// `node`'s network's name, as `noos net name` asks for it.
async fn name_of(node: &TestNode) -> Option<String> {
    node.client()
        .await
        .network_name()
        .await
        .expect("the node says its network's name")
        .map(|name| name.as_str().to_owned())
}

/// Give `node`'s network the name `text`, as `noos net name` asks.
async fn set(node: &TestNode, text: &str) {
    let name: NetworkName = text.parse().expect("a valid network name");
    node.client()
        .await
        .set_network_name(Some(&name))
        .await
        .expect("the node takes its network's name");
}

/// Ask `node` for its network's name until it is `expected`, which it has to be within
/// [`SETTLE_TIMEOUT`], 10 seconds, the time a member has to learn it: a read that finds it after
/// that fails too.
async fn until_named(node: &TestNode, what: &str, expected: &str) {
    let deadline = Instant::now() + SETTLE_TIMEOUT;
    let mut client = node.client().await;
    loop {
        let known = client
            .network_name()
            .await
            .expect("the node says its network's name")
            .map(|name| name.as_str().to_owned());
        let late = Instant::now() > deadline;
        if known.as_deref() == Some(expected) {
            assert!(
                !late,
                "{what}: the node learned {expected:?} past the deadline"
            );
            return;
        }
        assert!(
            !late,
            "{what}: by the deadline the node has {known:?}, not {expected:?}",
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// A node that leaves a network with a name and joins another network that has one takes that
/// network's name within 10 seconds of joining, in each of [`COPIES`] copies that join at once on
/// [`THREADS`] threads: the steps of `network_name::a_node_that_joins_another_network_takes_its_name`.
#[test]
fn a_node_that_joins_another_network_takes_its_name() {
    under_load(
        || async {
            let [a, b] = pair().await;
            set(&a, "reno").await;
            until_named(&b, "B learns the name", "reno").await;

            let others = pair().await;
            set(&others[0], "home").await;
            until_named(&others[1], "the other network is named", "home").await;

            b.client().await.leave().await.expect("B leaves");
            (a, b, others)
        },
        |(a, b, others)| async move {
            join(&b, &others[1]).await;

            until_named(&b, "B takes the other network's name", "home").await;
            tokio::time::sleep(QUIET).await;
            for node in [&b, &others[0], &others[1]] {
                assert_eq!(name_of(node).await.as_deref(), Some("home"));
            }
            assert_eq!(name_of(&a).await.as_deref(), Some("reno"));
        },
    );
}
