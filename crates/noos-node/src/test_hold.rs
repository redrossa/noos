use std::sync::Arc;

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
