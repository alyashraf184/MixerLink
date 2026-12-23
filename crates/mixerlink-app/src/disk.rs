//! One thread for the database, the settings file and the backup folder.
//!
//! A single thread keeps the order: "remember this device" followed by "forget it" must
//! never be carried out the other way round.

use crate::coordinator::Done;
use mixerlink_proto::DeviceId;
use mixerlink_proto::Text;
use mixerlink_store::{AuditEntry, AuditKind, DataDirs, Store, StoreError};
use std::sync::mpsc::{SyncSender, TrySendError, sync_channel};
use std::thread::JoinHandle;
use tokio::sync::mpsc;

const QUEUE: usize = 1_024;

/// What the thread works with.
pub(crate) struct Shelf {
    pub store: Store,
    pub dirs: DataDirs,
}

/// Returns a message for the coordinator, or `None` if there is nothing to say.
type Job = Box<dyn FnOnce(&Shelf) -> Option<Done> + Send>;

pub(crate) struct Disk {
    jobs: SyncSender<Job>,
    thread: JoinHandle<()>,
}

impl Disk {
    pub fn start(shelf: Shelf) -> std::io::Result<(Self, mpsc::Receiver<Done>)> {
        let (jobs, queue) = sync_channel::<Job>(QUEUE);
        let (done, done_rx) = mpsc::channel(QUEUE);
        let thread = std::thread::Builder::new()
            .name("mixerlink-disk".into())
            .spawn(move || {
                for job in queue {
                    if let Some(message) = job(&shelf) {
                        // Fails only while shutting down; the work itself still counts.
                        let _ = done.blocking_send(message);
                    }
                }
            })?;
        Ok((Self { jobs, thread }, done_rx))
    }

    /// Never waits. `false` means the disk is so slow that the queue is full.
    pub fn run(&self, job: impl FnOnce(&Shelf) -> Option<Done> + Send + 'static) -> bool {
        match self.jobs.try_send(Box::new(job)) {
            Ok(()) => true,
            Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => {
                tracing::error!("the disk thread does not keep up; a change was not saved");
                false
            }
        }
    }

    /// Writes a line into the audit log.
    pub fn audit(&self, at_unix_ms: u64, kind: AuditKind, device: Option<DeviceId>, detail: &str) {
        let entry = AuditEntry {
            at_unix_ms,
            kind,
            device,
            detail: Text::clean(detail),
        };
        self.run(move |shelf| {
            log_failure("audit log", shelf.store.audit(&entry));
            None
        });
    }

    /// Finishes what is queued, then closes the database. Blocks.
    pub fn finish(self) {
        drop(self.jobs);
        if self.thread.join().is_err() {
            tracing::error!("the disk thread failed");
        }
    }
}

pub(crate) fn log_failure<T>(what: &str, result: Result<T, StoreError>) {
    if let Err(error) = result {
        tracing::error!(%error, what, "could not be saved");
    }
}
