//! Remembers what remote edits overwrote.

use mixerlink_proto::PeerId;
use mixerlink_proto::daw::{ParamKey, ParamValue};
use std::collections::{BTreeMap, VecDeque};

const MAX_BATCHES: usize = 50;
const MAX_ENTRIES: usize = 200_000;
const QUIET_MS: u64 = 1_500;

/// Who caused a batch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Source {
    Peer(PeerId),
    /// The user took over the room's state. Undoing that is a private decision, so it is
    /// not broadcast: otherwise one click would push a whole project onto everybody.
    Snapshot,
}

#[derive(Debug)]
pub(crate) struct Entry {
    pub before: ParamValue,
    pub guard: u32,
    /// Local edits numbered higher than this are newer than the write.
    pub touch: u64,
}

#[derive(Debug)]
pub(crate) struct Batch {
    pub source: Source,
    last_write: u64,
    pub entries: BTreeMap<ParamKey, Entry>,
}

#[derive(Debug, Default)]
pub(crate) struct UndoLog {
    batches: VecDeque<Batch>,
    total: usize,
}

impl UndoLog {
    pub fn record(&mut self, source: Source, key: ParamKey, entry: Entry, now: u64) {
        let fits = self
            .batches
            .back()
            .is_some_and(|b| b.source == source && now.saturating_sub(b.last_write) <= QUIET_MS);
        if !fits {
            self.batches.push_back(Batch {
                source,
                last_write: now,
                entries: BTreeMap::new(),
            });
        }
        if let Some(batch) = self.batches.back_mut() {
            batch.last_write = now;
            if let Some(old) = batch.entries.get_mut(&key) {
                // Keep the value from before the sweep, unless the user moved it in between.
                if entry.touch > old.touch {
                    *old = entry;
                }
            } else {
                batch.entries.insert(key, entry);
                self.total += 1;
            }
        }
        while self.batches.len() > MAX_BATCHES
            || (self.total > MAX_ENTRIES && self.batches.len() > 1)
        {
            if let Some(b) = self.batches.pop_front() {
                self.total = self.total.saturating_sub(b.entries.len());
            }
        }
    }

    pub fn pop(&mut self) -> Option<Batch> {
        let batch = self.batches.pop_back()?;
        self.total = self.total.saturating_sub(batch.entries.len());
        Some(batch)
    }

    /// FL Studio refused a write to `key` and still shows `shown`. If that is what the
    /// newest entry would restore, there is nothing left to undo.
    pub fn forget(&mut self, key: &ParamKey, shown: &ParamValue) {
        let Some(i) = self
            .batches
            .iter()
            .rposition(|b| b.entries.contains_key(key))
        else {
            return;
        };
        let changed = self
            .batches
            .get(i)
            .and_then(|b| b.entries.get(key))
            .is_some_and(|e| !key.same_value(&e.before, shown));
        if changed {
            return;
        }
        if let Some(batch) = self.batches.get_mut(i) {
            batch.entries.remove(key);
            self.total = self.total.saturating_sub(1);
            if batch.entries.is_empty() {
                self.batches.remove(i);
            }
        }
    }

    pub fn depth(&self) -> usize {
        self.batches.len()
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }
}
