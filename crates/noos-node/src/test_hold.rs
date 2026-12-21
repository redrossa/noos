use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use tokio::sync::watch;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Stage {
    #[default]
    Open,
    Armed,
    Held,
    Released,
    Passed,
}

#[derive(Debug, Clone, Default)]
pub struct TestHold(Arc<watch::Sender<Stage>>);

impl TestHold {
    pub fn arm(&self) {
        self.0.send_replace(Stage::Armed);
    }

    pub async fn until_held(&self) {
        self.until(|stage| stage == Stage::Held).await;
    }

    pub fn release(&self) {
        self.0.send_if_modified(|stage| {
            let held = *stage == Stage::Held;
            if held {
                *stage = Stage::Released;
            }
            held
        });
    }

    pub async fn until_passed(&self) {
        self.until(|stage| stage == Stage::Passed).await;
    }

    pub(crate) async fn pass<T>(hold: Option<&TestHold>, take: impl FnOnce() -> T) -> T {
        let Some(hold) = hold.filter(|hold| hold.catch()) else {
            return take();
        };
        hold.until(|stage| stage == Stage::Released).await;
        let taken = take();
        hold.0.send_replace(Stage::Passed);
        taken
    }

    fn catch(&self) -> bool {
        self.0.send_if_modified(|stage| {
            let armed = *stage == Stage::Armed;
            if armed {
                *stage = Stage::Held;
            }
            armed
        })
    }

    async fn until(&self, reached: impl Fn(Stage) -> bool) {
        let mut stages = self.0.subscribe();
        let _ = stages.wait_for(|stage| reached(*stage)).await;
    }
}

#[derive(Debug, Clone, Default)]
pub struct TestBlock(Arc<AtomicBool>);

impl TestBlock {
    pub fn block(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    pub(crate) fn blocks(block: Option<&TestBlock>) -> bool {
        block.is_some_and(|block| block.0.load(Ordering::SeqCst))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Exchanges {
    pub(crate) members: usize,
    pub(crate) dialling: usize,
    pub(crate) ungiven: usize,
}

#[derive(Debug, Clone, Default)]
pub struct TestIdle(Arc<watch::Sender<Option<Exchanges>>>);

impl TestIdle {
    #[must_use]
    pub fn is_idle_with(&self, members: usize) -> bool {
        self.0.borrow().is_some_and(|exchanges| {
            exchanges.members == members && exchanges.dialling == 0 && exchanges.ungiven == 0
        })
    }

    pub(crate) fn report(&self, exchanges: Exchanges) {
        self.0.send_replace(Some(exchanges));
    }
}

#[cfg(test)]
mod tests {
    use std::{future::Future, time::Duration};

    use super::*;

    const BRIEF: Duration = Duration::from_millis(100);

    const LONG: Duration = Duration::from_secs(10);

    async fn still_waiting(wait: impl Future<Output = ()>) -> bool {
        tokio::time::timeout(BRIEF, wait).await.is_err()
    }

    async fn done(wait: impl Future<Output = ()>, what: &str) {
        assert!(
            tokio::time::timeout(LONG, wait).await.is_ok(),
            "{what} after {LONG:?}"
        );
    }

    #[tokio::test]
    async fn a_hold_waits_until_something_is_held_and_then_until_it_is_taken() {
        let hold = TestHold::default();
        hold.arm();
        assert!(
            still_waiting(hold.until_held()).await,
            "nothing is held yet"
        );
        assert!(
            still_waiting(hold.until_passed()).await,
            "nothing passed yet"
        );

        let passing = tokio::spawn({
            let hold = hold.clone();
            async move { TestHold::pass(Some(&hold), || 7).await }
        });
        done(hold.until_held(), "something is held").await;
        assert!(
            still_waiting(hold.until_passed()).await,
            "what is held is not taken until it is let go"
        );

        hold.release();
        done(hold.until_passed(), "what was held is taken").await;
        assert_eq!(taken(passing).await, 7);
    }

    async fn taken(passing: tokio::task::JoinHandle<u32>) -> u32 {
        tokio::time::timeout(LONG, passing)
            .await
            .expect("what was let go is taken")
            .expect("the pass ends")
    }

    async fn passes_at_once(hold: Option<&TestHold>, what: &str) {
        let passed = tokio::time::timeout(BRIEF, TestHold::pass(hold, || 1)).await;
        assert_eq!(passed.ok(), Some(1), "{what}");
    }

    #[tokio::test]
    async fn without_an_armed_hold_everything_passes_at_once() {
        passes_at_once(None, "no hold").await;
        let hold = TestHold::default();
        passes_at_once(Some(&hold), "a hold never armed").await;

        hold.arm();
        let passing = tokio::spawn({
            let hold = hold.clone();
            async move { TestHold::pass(Some(&hold), || 2).await }
        });
        done(hold.until_held(), "something is held").await;
        passes_at_once(Some(&hold), "a hold already holding one").await;
        hold.release();
        assert_eq!(taken(passing).await, 2);
        passes_at_once(Some(&hold), "a hold that let its one go").await;
    }

    #[test]
    fn a_block_blocks_once_it_is_set_and_from_then_on() {
        assert!(!TestBlock::blocks(None), "no block");
        let block = TestBlock::default();
        assert!(!TestBlock::blocks(Some(&block)), "a block never set");
        block.block();
        assert!(TestBlock::blocks(Some(&block)));
        assert!(
            TestBlock::blocks(Some(&block.clone())),
            "and every copy of it"
        );
    }

    fn reported(members: usize, dialling: usize, ungiven: usize) -> TestIdle {
        let idle = TestIdle::default();
        idle.report(Exchanges {
            members,
            dialling,
            ungiven,
        });
        idle
    }

    #[test]
    fn a_node_is_idle_once_it_gave_every_member_its_change_and_dials_none() {
        assert!(!TestIdle::default().is_idle_with(0), "nothing reported");
        assert!(reported(1, 0, 0).is_idle_with(1));
        assert!(!reported(1, 0, 0).is_idle_with(2), "another member count");
        assert!(!reported(1, 1, 0).is_idle_with(1), "a dial is outstanding");
        assert!(!reported(1, 0, 1).is_idle_with(1), "a member isn't given");
    }
}
