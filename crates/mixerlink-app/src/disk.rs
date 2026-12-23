//! One thread for the database and the settings file.
//!
//! There are two waiting lines:
//!
//! * **Decisions** of the local user, such as a ban or a changed setting. They always go
//!   first and are never thrown away. A failed save is tried again, and if it still fails
//!   the user is told. Only the local user can add to this line.
//! * **Side notes**, such as "a file was sent". Other people can cause many of these, so
//!   this line has a limit. When it is full, or MixerLink closes, some may be lost.
//!
//! Within the first line the order is kept: "remember this device" followed by "forget it"
//! must never be carried out the other way round.

use crate::coordinator::Done;
use mixerlink_proto::compat::Severity;
use mixerlink_proto::{DeviceId, Text};
use mixerlink_store::{AuditEntry, AuditKind, DataDirs, Store, StoreError};
use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

const MAX_SIDE_NOTES: usize = 1_024;
const MESSAGES: usize = 1_024;
const TRIES: u32 = 4;
const RETRY_PAUSE: Duration = Duration::from_millis(150);
/// How long closing may take for side notes. Decisions are always finished.
const SIDE_NOTES_AT_END: Duration = Duration::from_secs(2);

/// What the thread works with.
pub(crate) struct Shelf {
    pub store: Store,
    pub dirs: DataDirs,
}

/// Returns a message for the coordinator, or `None` if there is nothing to say.
type Job = Box<dyn FnOnce(&Shelf) -> Option<Done> + Send>;

#[derive(Default)]
struct Lines {
    decisions: VecDeque<Job>,
    side_notes: VecDeque<Job>,
    /// Set when MixerLink closes.
    side_notes_until: Option<Instant>,
}

#[derive(Default)]
struct Queue {
    lines: Mutex<Lines>,
    changed: Condvar,
}

impl Queue {
    fn lock(&self) -> MutexGuard<'_, Lines> {
        self.lines.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Waits for the next job. `None` when everything is done and MixerLink closes.
    fn next(&self) -> Option<Job> {
        let mut lines = self.lock();
        loop {
            if let Some(job) = lines.decisions.pop_front() {
                return Some(job);
            }
            let in_time = lines
                .side_notes_until
                .is_none_or(|end| Instant::now() < end);
            if in_time && let Some(job) = lines.side_notes.pop_front() {
                return Some(job);
            }
            if lines.side_notes_until.is_some() {
                return None;
            }
            lines = self
                .changed
                .wait(lines)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }
}

pub(crate) struct Disk {
    queue: Arc<Queue>,
    thread: JoinHandle<()>,
}

impl Disk {
    pub fn start(shelf: Shelf) -> std::io::Result<(Self, mpsc::Receiver<Done>)> {
        let queue = Arc::new(Queue::default());
        let (done, done_rx) = mpsc::channel(MESSAGES);
        let jobs = Arc::clone(&queue);
        let thread = std::thread::Builder::new()
            .name("mixerlink-disk".into())
            .spawn(move || {
                while let Some(job) = jobs.next() {
                    // One crashing job must not take all later decisions with it.
                    let message = catch_unwind(AssertUnwindSafe(|| job(&shelf)));
                    let message = message.unwrap_or_else(|_| {
                        Some(problem(
                            "Something could not be saved because of an internal problem. Restart MixerLink and check your remembered and banned devices",
                            None,
                        ))
                    });
                    if let Some(message) = message {
                        // Fails only while closing; the work itself still counts.
                        let _ = done.blocking_send(message);
                    }
                }
            })?;
        Ok((Self { queue, thread }, done_rx))
    }

    /// Carries out something the local user decided. Never lost and never waits here.
    pub fn decide(&self, job: impl FnOnce(&Shelf) -> Option<Done> + Send + 'static) {
        self.queue.lock().decisions.push_back(Box::new(job));
        self.queue.changed.notify_one();
    }

    /// Like [`Disk::decide`], for a simple save. Tries again when the disk has a problem,
    /// and shows `failure` with the reason if nothing helps.
    pub fn save(
        &self,
        failure: &'static str,
        work: impl Fn(&Shelf) -> Result<(), StoreError> + Send + 'static,
    ) {
        self.decide(move |shelf| {
            let error = persist(|| work(shelf)).err()?;
            tracing::error!(%error, "a decision could not be saved");
            Some(problem(failure, Some(&error)))
        });
    }

    /// Does something that may be lost when there is too much of it.
    pub fn side_note(&self, job: impl FnOnce(&Shelf) -> Option<Done> + Send + 'static) {
        let mut lines = self.queue.lock();
        if lines.side_notes.len() >= MAX_SIDE_NOTES {
            drop(lines);
            tracing::warn!("too much to write; a side note was not saved");
            return;
        }
        lines.side_notes.push_back(Box::new(job));
        drop(lines);
        self.queue.changed.notify_one();
    }

    /// Writes a line into the audit log.
    pub fn audit(&self, at_unix_ms: u64, kind: AuditKind, device: Option<DeviceId>, detail: &str) {
        let entry = AuditEntry {
            at_unix_ms,
            kind,
            device,
            detail: Text::clean(detail),
        };
        if kind.is_frequent() {
            self.side_note(move |shelf| {
                log_failure("audit log", shelf.store.audit(&entry));
                None
            });
        } else {
            self.save("The security log could not be written", move |shelf| {
                shelf.store.audit(&entry)
            });
        }
    }

    /// Finishes what is queued, then closes the database. Blocks.
    pub fn finish(self) {
        self.queue.lock().side_notes_until = Some(Instant::now() + SIDE_NOTES_AT_END);
        self.queue.changed.notify_one();
        if self.thread.join().is_err() {
            tracing::error!("the disk thread failed");
        }
    }
}

fn problem(what: &str, why: Option<&StoreError>) -> Done {
    let why = why.map(|e| format!(": {e}")).unwrap_or_default();
    Done::Say(Severity::Problem, format!("{what}{why}."))
}

/// Tries again a few times, but only when that can help.
fn persist(mut work: impl FnMut() -> Result<(), StoreError>) -> Result<(), StoreError> {
    let mut tries = 1;
    loop {
        match work() {
            Err(StoreError::Io { .. } | StoreError::Database(_)) if tries < TRIES => {
                tries += 1;
                std::thread::sleep(RETRY_PAUSE);
            }
            result => return result,
        }
    }
}

pub(crate) fn log_failure<T>(what: &str, result: Result<T, StoreError>) {
    if let Err(error) = result {
        tracing::error!(%error, what, "could not be saved");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::mpsc::channel;

    const ANA: DeviceId = DeviceId([1; 32]);

    fn disk(dir: &tempfile::TempDir) -> (Disk, mpsc::Receiver<Done>) {
        let dirs = DataDirs::locate(Some(dir.path())).unwrap();
        dirs.create().unwrap();
        let (store, _) = Store::open(&dirs.database).unwrap();
        Disk::start(Shelf { store, dirs }).unwrap()
    }

    fn ban(disk: &Disk) {
        disk.save("The ban", |shelf| {
            shelf.store.ban_device(ANA, &Text::clean("Ana"), 1)
        });
    }

    /// SA-01: far more side notes than fit must neither push out nor delay a ban.
    #[test]
    fn a_full_line_of_side_notes_cannot_stop_a_ban() {
        let dir = tempfile::tempdir().unwrap();
        let (disk, _messages) = disk(&dir);
        let (go, wait) = channel::<()>();
        disk.side_note(move |_| {
            let _ = wait.recv();
            None
        });
        let written = Arc::new(AtomicU32::new(0));
        for _ in 0..MAX_SIDE_NOTES * 2 {
            let written = Arc::clone(&written);
            disk.side_note(move |_| {
                written.fetch_add(1, Ordering::Relaxed);
                None
            });
        }
        ban(&disk);
        let (seen, before) = channel();
        let notes = Arc::clone(&written);
        disk.decide(move |shelf| {
            let banned = shelf.store.banned_ids().unwrap().contains(&ANA);
            let _ = seen.send((banned, notes.load(Ordering::Relaxed)));
            None
        });
        go.send(()).unwrap();
        assert_eq!(before.recv().unwrap(), (true, 0));
        disk.finish();
        assert!(written.load(Ordering::Relaxed) < MAX_SIDE_NOTES as u32 + 1);
    }

    #[test]
    fn closing_finishes_decisions_but_not_endless_side_notes() {
        let dir = tempfile::tempdir().unwrap();
        let (disk, _messages) = disk(&dir);
        for _ in 0..200 {
            disk.side_note(|_| {
                std::thread::sleep(Duration::from_millis(50));
                None
            });
        }
        ban(&disk);
        let start = Instant::now();
        disk.finish();
        assert!(start.elapsed() < SIDE_NOTES_AT_END * 2);
        let dirs = DataDirs::locate(Some(dir.path())).unwrap();
        let (store, _) = Store::open(&dirs.database).unwrap();
        assert!(store.banned_ids().unwrap().contains(&ANA));
    }

    #[test]
    fn failed_saves_are_repeated_and_then_reported() {
        let dir = tempfile::tempdir().unwrap();
        let (disk, mut messages) = disk(&dir);
        let tries = Arc::new(AtomicU32::new(0));
        let fails = |times: u32| {
            let tries = Arc::clone(&tries);
            move |_: &Shelf| match tries.fetch_add(1, Ordering::Relaxed) {
                n if n < times => Err(StoreError::Database("busy".into())),
                _ => Ok(()),
            }
        };
        disk.save("First", fails(2));
        disk.save("Second", |_| Err(StoreError::Database("broken".into())));
        disk.decide(|_| panic!("a bug"));
        ban(&disk);
        let mut next = || match messages.blocking_recv() {
            Some(Done::Say(Severity::Problem, text)) => text,
            _ => panic!("expected a problem"),
        };
        // The first one succeeded in the end, so it says nothing.
        assert!(next().starts_with("Second: "));
        assert!(next().contains("internal problem"));
        disk.finish();
        assert_eq!(tries.load(Ordering::Relaxed), 3);
    }
}
