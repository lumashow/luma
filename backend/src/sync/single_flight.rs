use std::collections::HashMap;
use std::sync::{Arc, Weak};

use tokio::sync::{Mutex, OwnedMutexGuard};

/// One download at a time per key. Whoever waited finds the file there.
#[derive(Default)]
pub(super) struct SingleFlight(Mutex<HashMap<String, Weak<Mutex<()>>>>);

impl SingleFlight {
    pub(super) async fn enter(&self, key: &str) -> OwnedMutexGuard<()> {
        let lock = {
            let mut held = self.0.lock().await;
            held.retain(|_, lock| lock.strong_count() > 0);
            let entry = held.entry(key.to_owned()).or_default();
            entry.upgrade().unwrap_or_else(|| {
                let lock = Arc::new(Mutex::new(()));
                *entry = Arc::downgrade(&lock);
                lock
            })
        };
        lock.lock_owned().await
    }
}
