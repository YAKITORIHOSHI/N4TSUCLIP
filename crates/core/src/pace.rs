use std::{sync::Arc, time::Duration};

use tokio::{sync::watch, time};

/// How often background work runs. A phone rests while its app is closed, to save battery.
#[derive(Clone)]
pub(crate) struct Pace(Arc<watch::Sender<bool>>);

impl Pace {
    pub fn new() -> Self {
        Self(Arc::new(watch::channel(false).0))
    }

    pub fn rest(&self, resting: bool) {
        self.0.send_if_modified(|current| {
            let changed = *current != resting;
            *current = resting;
            changed
        });
    }

    pub fn resting(&self) -> bool {
        *self.0.borrow()
    }

    /// Waits until this much time has passed since `last`, or the pace changes.
    pub async fn wait(&self, last: Option<time::Instant>, active: Duration, resting: Duration) {
        let Some(last) = last else { return };
        let mut changes = self.0.subscribe();
        let wait = if *changes.borrow_and_update() {
            resting
        } else {
            active
        };
        tokio::select! {
            _ = time::sleep_until(last + wait) => {}
            _ = changes.changed() => {}
        }
    }
}
