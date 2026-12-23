//! Merges the many small steps of a fader sweep into one activity line per second.

use crate::{EditOutcome, EditRecord};
use mixerlink_proto::PeerId;
use mixerlink_proto::daw::{ParamKey, ParamValue};
use std::collections::{BTreeMap, VecDeque};

const MERGE_MS: u64 = 1_000;

type Slot = (ParamKey, Option<PeerId>);

#[derive(Debug, Default)]
pub(crate) struct Activity {
    open: BTreeMap<Slot, EditRecord>,
    /// Open records in the order they are due. Time is steady, so this stays sorted.
    due: VecDeque<(u64, Slot)>,
}

impl Activity {
    pub fn add(&mut self, record: EditRecord, now: u64) {
        let slot = (record.key, record.peer);
        if let Some(open) = self.open.get_mut(&slot) {
            open.new = record.new;
            // FL Studio refuses after we reported `Applied`; the next step of the same
            // sweep must not hide that.
            if open.outcome != EditOutcome::Refused {
                open.outcome = record.outcome;
            }
            return;
        }
        self.due.push_back((now.saturating_add(MERGE_MS), slot));
        self.open.insert(slot, record);
    }

    pub fn take_due(&mut self, now: u64) -> Vec<EditRecord> {
        let mut out = Vec::new();
        while let Some((at, slot)) = self.due.front().copied() {
            if at > now {
                break;
            }
            self.due.pop_front();
            out.extend(self.open.remove(&slot));
        }
        out
    }

    pub fn next(&self) -> Option<u64> {
        self.due.front().map(|(at, _)| *at)
    }

    pub fn refused(
        &mut self,
        peer: Option<PeerId>,
        key: ParamKey,
        old: Option<ParamValue>,
        new: ParamValue,
        now: u64,
    ) {
        self.add(
            EditRecord {
                peer,
                key,
                old,
                new,
                outcome: EditOutcome::Refused,
            },
            now,
        );
    }
}
