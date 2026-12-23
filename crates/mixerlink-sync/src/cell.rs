//! Everything we remember about one control.

use crate::echo::EchoFilter;
use mixerlink_proto::PeerId;
use mixerlink_proto::daw::{ParamKey, ParamValue};
use mixerlink_proto::hlc::Hlc;
use mixerlink_proto::sync_msg::{OpId, SyncOp};

/// One stamped value. Higher `(hlc, origin)` wins.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Register {
    pub hlc: Hlc,
    pub origin: PeerId,
    pub seq: u64,
    pub value: ParamValue,
    pub guard: u32,
}

impl Register {
    pub fn from_op(op: &SyncOp, value: ParamValue) -> Self {
        Self {
            hlc: op.hlc,
            origin: op.id.origin,
            seq: op.id.seq,
            value,
            guard: op.guard,
        }
    }

    pub fn to_op(&self, key: ParamKey) -> SyncOp {
        SyncOp {
            id: OpId {
                origin: self.origin,
                seq: self.seq.max(1),
            },
            hlc: self.hlc,
            key,
            value: self.value.clone(),
            guard: self.guard,
        }
    }

    /// Baselines are stamped `(1, n)`, far below any real edit.
    pub fn is_baseline(&self) -> bool {
        self.hlc.wall_ms <= 1
    }

    pub fn beats(&self, other: &Self) -> bool {
        (self.hlc, self.origin) > (other.hlc, other.origin)
    }
}

/// Keeps the winner in `slot`. Returns whether `new` won.
pub(crate) fn merge(slot: &mut Option<Register>, new: Register) -> bool {
    let wins = slot.as_ref().is_none_or(|old| new.beats(old));
    if wins {
        *slot = Some(new);
    }
    wins
}

#[derive(Debug, Default)]
pub(crate) struct Cell {
    /// The value the room agrees on.
    pub room: Option<Register>,
    /// `room` was edited live, or the user agreed to take it over, so it belongs in the local
    /// FL Studio even if the control only shows up there later.
    pub wanted: bool,
    /// A local edit that has not been sent yet. Always beats `room`.
    pub mine: Option<Register>,
    /// What we believe the local FL Studio shows.
    pub daw: Option<ParamValue>,
    /// The guest who added this entry to the host's table, until our own FL Studio shows
    /// that the control exists. Counts towards that guest's share.
    pub charged_to: Option<PeerId>,
    pub last_sent: Option<u64>,
    /// Number of the last edit the local user made here; lets undo skip newer local work.
    pub local_touch: u64,
    pub echo: EchoFilter,
}

impl Cell {
    /// The local FL Studio has this control and shows something else than the room.
    pub fn differs(&self, key: &ParamKey) -> bool {
        match (&self.mine, &self.room, &self.daw) {
            (None, Some(room), Some(daw)) => !key.same_value(&room.value, daw),
            _ => false,
        }
    }

    /// The room's value is a real edit, not just what the host's project contained.
    pub fn room_was_edited(&self) -> bool {
        self.room.as_ref().is_some_and(|r| !r.is_baseline())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    /// `(hlc, origin)` identifies an edit, so the value is derived from it.
    fn register() -> impl Strategy<Value = Register> {
        (0u64..6, 0u32..3, 0u8..4).prop_map(|(wall_ms, counter, peer)| Register {
            hlc: Hlc { wall_ms, counter },
            origin: PeerId([peer; 16]),
            seq: 1,
            value: ParamValue::Int(
                (wall_ms * 100) as i32 + (counter * 10) as i32 + i32::from(peer),
            ),
            guard: 0,
        })
    }

    fn fold(items: impl IntoIterator<Item = Register>) -> Option<Register> {
        let mut slot = None;
        for r in items {
            merge(&mut slot, r);
        }
        slot
    }

    proptest! {
        #[test]
        fn order_and_repeats_do_not_matter(
            (ops, shuffled) in prop::collection::vec(register(), 1..30).prop_flat_map(|ops| {
                let twice: Vec<_> = ops.iter().chain(&ops).cloned().collect();
                (Just(ops), Just(twice).prop_shuffle())
            })
        ) {
            prop_assert_eq!(fold(ops), fold(shuffled));
        }

        #[test]
        fn grouping_does_not_matter(
            a in prop::collection::vec(register(), 1..10),
            b in prop::collection::vec(register(), 1..10),
            c in prop::collection::vec(register(), 1..10),
        ) {
            let ab_c = fold(fold(a.iter().chain(&b).cloned()).into_iter().chain(c.clone()));
            let a_bc = fold(a.into_iter().chain(fold(b.into_iter().chain(c))));
            prop_assert_eq!(ab_c, a_bc);
        }
    }
}
