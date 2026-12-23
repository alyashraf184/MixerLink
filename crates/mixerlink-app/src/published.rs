//! The latest snapshot, and who wants to know about new ones.

use crate::api::AppSnapshot;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock};

type Listener = Arc<dyn Fn() + Send + Sync>;
const MAX_LISTENERS: usize = 16;

#[derive(Default)]
pub(crate) struct Published {
    snapshot: RwLock<Arc<AppSnapshot>>,
    listeners: Mutex<Vec<Listener>>,
    /// Commands that did not fit into the queue.
    lost_commands: AtomicU64,
}

impl Published {
    pub fn get(&self) -> Arc<AppSnapshot> {
        Arc::clone(&self.snapshot.read().unwrap_or_else(PoisonError::into_inner))
    }

    pub fn set(&self, snapshot: AppSnapshot) {
        let fresh = Arc::new(snapshot);
        *self
            .snapshot
            .write()
            .unwrap_or_else(PoisonError::into_inner) = fresh;
        // Called without holding a lock: a listener may read the snapshot at once.
        let listeners = self
            .listeners
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        for wake in listeners {
            wake();
        }
    }

    pub fn on_change(&self, wake: Box<dyn Fn() + Send + Sync>) {
        let mut listeners = self
            .listeners
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if listeners.len() < MAX_LISTENERS {
            listeners.push(Arc::from(wake));
        }
    }

    pub fn count_lost_command(&self) {
        self.lost_commands.fetch_add(1, Ordering::Relaxed);
    }

    pub fn take_lost_commands(&self) -> u64 {
        self.lost_commands.swap(0, Ordering::Relaxed)
    }
}
