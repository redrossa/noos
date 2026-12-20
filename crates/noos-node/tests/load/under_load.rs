use std::{
    future::Future,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use noos_node::Config;
use tokio::{
    sync::{Barrier, Semaphore},
    task::JoinSet,
};

use crate::common::{
    SETTLE_TIMEOUT, TRIO_ANNOUNCE_LIMIT, TestNode, bounded, join, network_name_of,
    set_network_name, spawn_changing_config, until_network_named_by,
};

pub(crate) const COPIES: usize = 32;

pub(crate) const THREADS: usize = 2;

const SETTING_UP: usize = 4;

const QUIET: Duration = Duration::from_secs(3);

static ALONE: Mutex<()> = Mutex::new(());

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

async fn spawn() -> TestNode {
    spawn_changing_config(|config: &mut Config| {
        config.announce_timeout = TRIO_ANNOUNCE_LIMIT;
    })
    .await
}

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

async fn name_of(node: &TestNode) -> Option<String> {
    network_name_of(node).await
}

async fn set(node: &TestNode, text: &str) {
    set_network_name(node, Some(text)).await;
}

async fn until_named(node: &TestNode, what: &str, expected: &str) {
    until_network_named_by(node, what, Some(expected), Instant::now() + SETTLE_TIMEOUT).await;
}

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
