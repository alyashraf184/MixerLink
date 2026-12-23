//! Live synchronisation logic. Pure: no I/O, no clock of its own, no threads.
//!
//! The app feeds [`SyncEngine`] with what FL Studio reports and what the network delivers,
//! calls [`SyncEngine::poll`] and carries out the returned [`SyncAction`]s.
//!
//! # The rules in plain words
//!
//! **Who wins.** Every control is a small box holding one value and a stamp `(clock, peer)`.
//! The highest stamp wins. All computers compare the *original* stamps, never a locally
//! corrected copy, so they all pick the same winner whatever order edits arrive in.
//!
//! **Wrong PC clocks.** Correcting a far-future stamp on arrival looks tempting, but each
//! computer would correct it differently and they could end up with different values.
//! Instead there are three separate rules:
//! 1. A foreign stamp can pull our own clock at most 60 s ahead of our PC's time.
//! 2. A new local edit always gets a stamp above the one already in the box. So a fast
//!    clock can win while two people move the same fader at once, but the next person to
//!    touch it wins again.
//! 3. The host refuses stamps more than ten years ahead. It is the only relay, so what it
//!    refuses reaches nobody. This stops a hostile peer from using the largest possible
//!    stamp, above which there would be no room for rule 2.
//!
//! **Echoes.** FL Studio reports our own writes back. See `echo.rs`.
//!
//! **Pause.** Local edits made while paused are kept with their original stamp. If somebody
//! else changes the same control later, theirs replaces ours. On resume, whatever is left
//! and still differs from the room is sent with a fresh stamp; remote edits are written.
//!
//! **Locks, dry-run, Inspector, switched-off groups.** Remote edits are always recorded but
//! not written. When the obstacle goes away, the room's *current* value is written once.
//!
//! **State seen late.** FL Studio reports some controls only later, e.g. when a pattern is
//! opened for the first time. That is state, not an edit ([`SyncEngine::learned`]): it is
//! never sent. A live edit that was meant for such a control is written now; a value that
//! only came from somebody's project never overwrites the local one.
//!
//! **Recording.** Somebody else's Record on or record arm is not written unless the user
//! allows it ([`SyncEngine::set_allow_recording`]); switching them off always is. Even when
//! allowed, Record starts only from an edit that arrives right now, never as a catch-up
//! after a lock, pause, snapshot, undo or repeated write.
//!
//! **Fingerprints.** Edits of channels, steps and plugins must carry a guard. 0 would switch
//! off the "right plugin?" check, so such edits are refused, and never sent by us.
//!
//! **Full table.** On the host, each guest may add [`MAX_KEYS_PER_PEER`] entries. Only the
//! host counts: it is the relay, and guests counting for themselves could refuse different
//! edits and drift apart.
//!
//! **Not allowed to send.** Local edits stay local: this FL Studio then differs from the
//! room ([`SyncEngine::diverged`]) until somebody edits that control, or the app calls
//! `resolve_snapshot(true)` to take over the room's values. They are not sent later.

mod activity;
mod cell;
mod clock;
mod echo;
mod engine;
mod timing;
mod undo;

#[cfg(test)]
mod engine_tests;
#[cfg(test)]
mod sim_tests;

pub use clock::{HOST_MAX_FUTURE_MS, HybridClock, MAX_PULL_MS};
pub use engine::{
    MAX_KEYS, MAX_KEYS_PER_PEER, SyncAction, SyncConfig, SyncEngine, SyncStats, split_ops,
};

use mixerlink_proto::PeerId;
use mixerlink_proto::daw::{ParamKey, ParamValue};

/// What happened to one edit, for the activity feed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditOutcome {
    /// Written to the local FL Studio (or made here).
    Applied,
    /// Skipped because of a local lock.
    Locked,
    /// Shown only, because dry-run or Inspector mode is on.
    DryRun,
    /// FL Studio refused it, e.g. a different plugin sits there.
    Refused,
}

/// One line for the activity feed. A fader sweep becomes about one record per second.
#[derive(Debug, Clone, PartialEq)]
pub struct EditRecord {
    /// `None` = made on this computer.
    pub peer: Option<PeerId>,
    pub key: ParamKey,
    /// Value before the sweep, if it was known.
    pub old: Option<ParamValue>,
    pub new: ParamValue,
    pub outcome: EditOutcome,
}
