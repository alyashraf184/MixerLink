//! The engine itself. Order of work: inputs only update the tables below; `poll` turns
//! what is due into actions.

use crate::activity::Activity;
use crate::cell::{Cell, Register, merge};
use crate::clock::{HybridClock, is_acceptable};
use crate::echo::{EchoFilter, Verdict, is_close};
use crate::timing::{Budget, SteadyTime, Timers};
use crate::undo::{Entry, Source, UndoLog};
use crate::{EditOutcome, EditRecord};
use mixerlink_proto::PeerId;
use mixerlink_proto::bridge::{Change, MAX_CHANGES, RejectReason};
use mixerlink_proto::daw::{LockTarget, ParamGroup, ParamKey, ParamValue, PluginHost};
use mixerlink_proto::hlc::Hlc;
use mixerlink_proto::limits::{MAX_OPS_PER_BATCH, MAX_SYNC_FRAME};
use mixerlink_proto::sync_msg::SyncOp;
use std::collections::{BTreeMap, BTreeSet};

/// Most controls we remember. Further ones are ignored, so a hostile peer cannot fill memory.
pub const MAX_KEYS: usize = 200_000;
/// Most entries one guest may add to the host's table. Controls that the host's own
/// FL Studio has reported do not count.
pub const MAX_KEYS_PER_PEER: usize = 25_000;
/// Most senders whose sequence numbers we remember.
const MAX_ORIGINS: usize = 1_024;
/// Upper bound for one encoded op without its text.
const OP_BYTES: usize = 80;

#[derive(Debug, Clone)]
pub struct SyncConfig {
    pub me: PeerId,
    pub is_host: bool,
    /// Most messages per second for one fader or knob.
    pub max_rate_hz: u8,
    /// How long FL Studio may take to report our own writes back.
    pub echo_window_ms: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SyncAction {
    /// Send to the room. At most `MAX_OPS_PER_BATCH`, and fits one frame.
    Broadcast(Vec<SyncOp>),
    /// Write to the local FL Studio. At most `MAX_CHANGES`.
    WriteDaw(Vec<Change>),
    /// Show in the activity feed.
    Edited(EditRecord),
}

/// Ops and changes that were ignored, for diagnostics.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SyncStats {
    pub invalid: u64,
    pub duplicate: u64,
    /// The stamp was implausibly far in the future.
    pub future: u64,
    /// The table of controls was full.
    pub full: u64,
    /// The sender had used up its share of the table.
    pub over_share: u64,
    /// An edit of a channel or plugin without a fingerprint.
    pub no_guard: u64,
}

/// Why a control is waiting to be written. A larger one replaces a smaller one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Cause {
    /// FL Studio ended up on another value than intended; see `echo.rs`.
    Settle,
    Snapshot,
    /// A live edit from earlier, for a control FL Studio has only just shown.
    CatchUp,
    /// A live edit that had to wait for a lock, pause or similar.
    Released,
    /// A live edit that arrived just now.
    Live,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Block {
    Group,
    Lock,
    Recording,
    DryRun,
}

/// The room's state as it arrives after joining.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Live,
    /// Chunks are still arriving.
    Collecting,
    /// Waiting for the user's answer.
    Asking,
}

/// Cuts ops into batches that fit one frame, by count and by size: 256 long track names
/// would be too large. The host uses it for snapshot chunks too.
#[must_use]
pub fn split_ops(ops: Vec<SyncOp>) -> Vec<Vec<SyncOp>> {
    let mut batches = Vec::new();
    let mut batch: Vec<SyncOp> = Vec::new();
    let mut bytes = 0;
    for op in ops {
        let text = match &op.value {
            ParamValue::Text(t) => t.as_str().len(),
            _ => 0,
        };
        let size = OP_BYTES + text;
        if batch.len() >= MAX_OPS_PER_BATCH || bytes + size > MAX_SYNC_FRAME - 64 {
            batches.push(std::mem::take(&mut batch));
            bytes = 0;
        }
        bytes += size;
        batch.push(op);
    }
    if !batch.is_empty() {
        batches.push(batch);
    }
    batches
}

#[derive(Debug)]
pub struct SyncEngine {
    cfg: SyncConfig,
    may_send: bool,
    receives: bool,
    paused: bool,
    dry_run: bool,
    allow_recording: bool,
    groups: BTreeSet<ParamGroup>,
    locks: BTreeSet<LockTarget>,

    clock: HybridClock,
    time: SteadyTime,
    seq: u64,
    seen: BTreeMap<PeerId, u64>,
    baselines: u32,
    phase: Phase,

    cells: BTreeMap<ParamKey, Cell>,
    /// How many entries of `cells` are charged to each guest. Host only.
    shares: BTreeMap<PeerId, usize>,
    /// Exactly the controls with an unsent local edit (`Cell::mine`).
    outbox: Timers,
    to_write: BTreeMap<ParamKey, Cause>,
    /// Values restored by undo. Written regardless of locks: the user asked for it here.
    restore: BTreeMap<ParamKey, (ParamValue, u32)>,
    /// Remote edits a lock, dry-run or switched-off group kept from FL Studio.
    missed: BTreeSet<ParamKey>,
    settle: Timers,

    budget: Budget,
    activity: Activity,
    undo: UndoLog,
    touch: u64,
    stats: SyncStats,
}

impl SyncEngine {
    /// Starts with permission to send and receive and every group except `Selection`.
    #[must_use]
    pub fn new(cfg: SyncConfig) -> Self {
        Self {
            cfg,
            may_send: true,
            receives: true,
            paused: false,
            dry_run: false,
            allow_recording: false,
            groups: ParamGroup::ALL
                .into_iter()
                .filter(|g| *g != ParamGroup::Selection)
                .collect(),
            locks: BTreeSet::new(),
            clock: HybridClock::default(),
            time: SteadyTime::default(),
            seq: 0,
            seen: BTreeMap::new(),
            baselines: 0,
            phase: Phase::Live,
            cells: BTreeMap::new(),
            shares: BTreeMap::new(),
            outbox: Timers::default(),
            to_write: BTreeMap::new(),
            restore: BTreeMap::new(),
            missed: BTreeSet::new(),
            settle: Timers::default(),
            budget: Budget::default(),
            activity: Activity::default(),
            undo: UndoLog::default(),
            touch: 0,
            stats: SyncStats::default(),
        }
    }

    // ---- settings -------------------------------------------------------------------

    pub fn set_permissions(&mut self, may_send: bool, receives: bool) {
        self.may_send = may_send;
        self.receives = receives;
        if !may_send {
            self.drop_unsent(|_| true);
        }
        self.retry_missed();
    }

    pub fn set_paused(&mut self, paused: bool, now_ms: u64) {
        let now = self.time.advance(now_ms);
        if self.paused && !paused {
            let held: Vec<ParamKey> = self.outbox.keys().copied().collect();
            for key in held {
                let Some(cell) = self.cells.get_mut(&key) else {
                    continue;
                };
                // Edits equal to the room's value are dropped when the outbox is emptied.
                if let Some(mine) = cell.mine.as_mut() {
                    let floor = cell.room.as_ref().map(|r| r.hlc.max(mine.hlc));
                    mine.hlc = self.clock.tick_above(now_ms, floor);
                }
                self.outbox.set(key, now);
            }
        }
        self.paused = paused;
        self.hold_live_writes();
    }

    /// Whether other people may switch on Record and arm tracks for recording here. Off by
    /// default. Allowing it applies held-back track arming, but never starts Record.
    pub fn set_allow_recording(&mut self, allow: bool) {
        self.allow_recording = allow;
        self.retry_missed();
    }

    /// Call after kicking or banning somebody. Their share of the table is counted afresh
    /// should they be let in again.
    ///
    /// Their entries stay. Everybody else in the room still has them, so dropping them only
    /// here would let the room drift apart: a later edit with a lower stamp would win here
    /// and lose there, and people who join later would miss values the others have.
    pub fn forget_origin(&mut self, peer: PeerId) {
        if self.shares.remove(&peer).is_some() {
            for cell in self.cells.values_mut() {
                if cell.charged_to == Some(peer) {
                    cell.charged_to = None;
                }
            }
        }
    }

    /// The table is 90 % full. When it is full, controls nobody used yet no longer sync;
    /// opening a new room starts with an empty table.
    #[must_use]
    pub fn is_nearly_full(&self) -> bool {
        self.cells.len() >= MAX_KEYS / 10 * 9
    }

    pub fn set_dry_run(&mut self, on: bool) {
        self.dry_run = on;
        self.retry_missed();
    }

    /// Most messages per second for one fader or knob. 0 counts as 1.
    pub fn set_rate_hz(&mut self, hz: u8) {
        self.cfg.max_rate_hz = hz;
    }

    pub fn set_groups(&mut self, groups: BTreeSet<ParamGroup>) {
        self.drop_unsent(|key| !groups.contains(&key.group()));
        self.groups = groups;
        self.retry_missed();
    }

    /// Protects controls from remote edits. Local edits are still sent. Unlocking writes
    /// the room's current value if remote edits were held back.
    pub fn set_lock(&mut self, target: LockTarget, locked: bool) {
        if locked {
            self.locks.insert(target);
        } else {
            self.locks.remove(&target);
            self.retry_missed();
        }
    }

    // ---- inputs ---------------------------------------------------------------------

    /// State FL Studio reported after connecting or loading a project. Never broadcast.
    ///
    /// Forgets everything about the previous project: echoes, unsent edits and undo.
    /// Returns how many controls differ from the room. If that is not 0, nothing is written
    /// until [`resolve_snapshot`](Self::resolve_snapshot), exactly as after joining.
    pub fn load_baseline(&mut self, state: Vec<Change>) -> usize {
        self.outbox.clear();
        self.to_write.clear();
        self.restore.clear();
        self.missed.clear();
        self.settle.clear();
        self.undo.clear();
        let me = self.cfg.me;
        self.cells.retain(|_, cell| {
            cell.mine = None;
            cell.daw = None;
            cell.echo = EchoFilter::default();
            // It may be another project now, so old edits need the user's consent again.
            cell.wanted = false;
            let old_baseline = |r: &Register| r.origin == me && r.is_baseline();
            if self.cfg.is_host && cell.room.as_ref().is_some_and(old_baseline) {
                cell.room = None;
            }
            cell.room.is_some()
        });
        // A second project must beat the first one in the tables of peers that ask for a
        // new snapshot, hence the counter.
        let hlc = Hlc {
            wall_ms: 1,
            counter: self.baselines,
        };
        self.baselines = self.baselines.saturating_add(1);
        for Change { key, guard, value } in state {
            let Ok(value) = key.sanitize(value) else {
                self.stats.invalid += 1;
                continue;
            };
            if !self.has_room_for(&key) {
                continue;
            }
            self.refund(&key);
            let shareable = guard != 0 || !key.has_guard();
            let cell = self.cells.entry(key).or_default();
            if self.cfg.is_host
                && shareable
                && cell
                    .room
                    .as_ref()
                    .is_none_or(|r| r.origin == me && r.hlc == hlc)
            {
                cell.room = Some(Register {
                    hlc,
                    origin: me,
                    seq: 1,
                    value: value.clone(),
                    guard,
                });
            }
            cell.echo = EchoFilter::starting_at(value.clone());
            cell.daw = Some(value);
        }
        let differing = self.count_would_change();
        if self.phase != Phase::Collecting {
            self.phase = if differing > 0 {
                Phase::Asking
            } else {
                Phase::Live
            };
        }
        differing
    }

    /// State FL Studio reported for the first time after the baseline: a pattern opened for
    /// the first time, a new or moved channel, plugin knobs. Not an edit: it is never
    /// broadcast and makes no activity record, and it changes nothing else we remember.
    ///
    /// * No room value: on the host it joins the baseline, so later snapshots contain it.
    /// * The room holds a live edit (or a real edit from a snapshot the user took over):
    ///   it could not land before, so it is written now. Pause, locks, dry-run and groups
    ///   hold it back like any remote edit, and it can be undone.
    /// * The room only holds somebody's project value, or a snapshot value the user has not
    ///   accepted: the local value stays. [`diverged`](Self::diverged) counts it.
    pub fn learned(&mut self, state: Vec<Change>, now_ms: u64) {
        self.time.advance(now_ms);
        let me = self.cfg.me;
        let mut replaced_baseline = false;
        self.baselines = self.baselines.max(1);
        for Change { key, guard, value } in state {
            let Ok(value) = key.sanitize(value) else {
                self.stats.invalid += 1;
                continue;
            };
            if !self.has_room_for(&key) {
                continue;
            }
            self.refund(&key);
            let shareable = guard != 0 || !key.has_guard();
            let cell = self.cells.entry(key).or_default();
            cell.echo.on_state(value.clone());
            cell.daw = Some(value.clone());
            if self.cfg.is_host && shareable {
                let outdated = cell.room.as_ref().is_some_and(|r| {
                    r.origin == me && r.is_baseline() && (r.value != value || r.guard != guard)
                });
                if cell.room.is_none() || outdated {
                    // Same stamp must mean same value, so a changed one needs a higher stamp.
                    let step = u32::from(!outdated);
                    replaced_baseline |= outdated;
                    cell.room = Some(Register {
                        hlc: Hlc {
                            wall_ms: 1,
                            counter: self.baselines.saturating_sub(step),
                        },
                        origin: me,
                        seq: 1,
                        value,
                        guard,
                    });
                }
            }
            // With another guard something else sits there now, e.g. after moving a channel.
            // FL Studio would refuse the write.
            let fits = cell
                .room
                .as_ref()
                .is_some_and(|r| !key.has_guard() || r.guard == guard);
            if cell.wanted && fits && cell.differs(&key) {
                let cause = self.to_write.entry(key).or_insert(Cause::CatchUp);
                *cause = (*cause).max(Cause::CatchUp);
            }
        }
        if replaced_baseline {
            self.baselines = self.baselines.saturating_add(1);
        }
    }

    /// What FL Studio reported: edits made by the user, and echoes of our own writes.
    pub fn local_changes(&mut self, changes: Vec<Change>, now_ms: u64) {
        let now = self.time.advance(now_ms);
        for change in changes {
            self.local_change(change, now_ms, now);
        }
    }

    fn local_change(&mut self, change: Change, now_ms: u64, now: u64) {
        let Change { key, guard, value } = change;
        let Ok(value) = key.sanitize(value) else {
            self.stats.invalid += 1;
            return;
        };
        if !self.has_room_for(&key) {
            return;
        }
        self.refund(&key);
        let window = self.cfg.echo_window_ms;
        let cell = self.cells.entry(key).or_default();
        let verdict = cell
            .echo
            .classify(&key, &value, cell.daw.as_ref(), now, window);
        if verdict != Verdict::Edit {
            if verdict == Verdict::Rounded {
                cell.daw = Some(value);
            } else if verdict == Verdict::Echo
                && !cell.daw.as_ref().is_some_and(|d| key.same_value(d, &value))
            {
                self.settle
                    .set(key, now.saturating_add(window).saturating_add(1));
            }
            return;
        }

        let old = cell.daw.replace(value.clone());
        self.touch += 1;
        cell.local_touch = self.touch;
        if !self.may_send || !self.groups.contains(&key.group()) {
            return;
        }
        if guard == 0 && key.has_guard() {
            // Everybody would refuse it. The script never does this for a real control.
            self.stats.no_guard += 1;
            return;
        }
        self.activity.add(
            EditRecord {
                peer: None,
                key,
                old,
                new: value.clone(),
                outcome: EditOutcome::Applied,
            },
            now,
        );
        self.queue_edit(key, value, guard, now_ms, now);
    }

    /// Stamps a new local value and schedules it. It replaces an unsent older one, which is
    /// how a sweep is thinned out while its last value is still guaranteed to go out.
    fn queue_edit(&mut self, key: ParamKey, value: ParamValue, guard: u32, now_ms: u64, now: u64) {
        let gap = 1_000_u64.div_ceil(u64::from(self.cfg.max_rate_hz.max(1)));
        let cell = self.cells.entry(key).or_default();
        let floor = cell
            .room
            .iter()
            .chain(cell.mine.iter())
            .map(|r| r.hlc)
            .max();
        cell.mine = Some(Register {
            hlc: self.clock.tick_above(now_ms, floor),
            origin: self.cfg.me,
            seq: 0,
            value,
            guard,
        });
        let due = match cell.last_sent {
            Some(sent) if key.is_continuous() => now.max(sent.saturating_add(gap)),
            _ => now,
        };
        self.outbox.set(key, due);
        self.to_write.remove(&key);
        self.missed.remove(&key);
    }

    /// Ops that `net` has already authenticated.
    ///
    /// Returns the ops that were accepted. The host must forward exactly these: an op the
    /// host ignored must not reach anybody else, or the room would drift apart.
    pub fn remote_ops(&mut self, ops: Vec<SyncOp>, now_ms: u64) -> Vec<SyncOp> {
        self.time.advance(now_ms);
        let mut accepted = Vec::with_capacity(ops.len());
        for op in ops {
            if op.id.origin == self.cfg.me {
                self.stats.duplicate += 1;
                continue;
            }
            if self
                .seen
                .get(&op.id.origin)
                .is_some_and(|last| op.id.seq <= *last)
            {
                self.stats.duplicate += 1;
                continue;
            }
            let Some(register) = self.check(&op, now_ms) else {
                continue;
            };
            if self.seen.len() >= MAX_ORIGINS && !self.seen.contains_key(&op.id.origin) {
                // Safe: the stamps alone already make repeats harmless.
                self.seen.clear();
            }
            self.seen.insert(op.id.origin, op.id.seq);
            if self.merge_remote(op.key, register, true) {
                let cause = if self.may_write() {
                    Cause::Live
                } else {
                    Cause::Released
                };
                self.to_write.insert(op.key, cause);
            }
            accepted.push(op);
        }
        accepted
    }

    fn check(&mut self, op: &SyncOp, now_ms: u64) -> Option<Register> {
        let value = match op.key.sanitize(op.value.clone()) {
            // Everybody must store the identical value, so an unclean one is refused.
            Ok(v) if v == op.value && op.id.seq > 0 => v,
            _ => {
                self.stats.invalid += 1;
                return None;
            }
        };
        if op.guard == 0 && op.key.has_guard() {
            self.stats.no_guard += 1;
            return None;
        }
        if !is_acceptable(op.hlc, self.cfg.is_host, now_ms.max(self.time.now())) {
            self.stats.future += 1;
            return None;
        }
        if !self.has_room_for(&op.key) || !self.charge(op) {
            return None;
        }
        self.clock.observe(op.hlc, now_ms);
        Some(Register::from_op(op, value))
    }

    /// Returns whether FL Studio should now show the room's value.
    fn merge_remote(&mut self, key: ParamKey, register: Register, live: bool) -> bool {
        let cell = self.cells.entry(key).or_default();
        if cell.mine.as_ref().is_some_and(|m| m.beats(&register)) {
            if merge(&mut cell.room, register) {
                cell.wanted = live;
            }
            return false;
        }
        let won = merge(&mut cell.room, register);
        if won {
            cell.wanted = live;
        }
        if won && cell.mine.take().is_some() {
            self.outbox.cancel(&key);
        }
        won
    }

    // ---- snapshot -------------------------------------------------------------------

    /// The room's complete state, for a late joiner.
    #[must_use]
    pub fn snapshot(&self) -> Vec<SyncOp> {
        self.cells
            .iter()
            .filter_map(|(key, cell)| cell.room.as_ref().map(|r| r.to_op(*key)))
            .collect()
    }

    /// Until the snapshot is resolved nothing is written to FL Studio.
    pub fn snapshot_begin(&mut self) {
        self.phase = Phase::Collecting;
        self.hold_live_writes();
    }

    pub fn snapshot_chunk(&mut self, ops: Vec<SyncOp>, now_ms: u64) {
        self.time.advance(now_ms);
        if self.phase != Phase::Collecting {
            return;
        }
        for op in ops {
            // Snapshot ops are old by nature, so the sequence check does not apply.
            let Some(register) = self.check(&op, now_ms) else {
                continue;
            };
            if op.id.origin == self.cfg.me {
                // We were in this room before a restart; continue our numbering.
                self.seq = self.seq.max(op.id.seq);
            }
            self.merge_remote(op.key, register, false);
        }
    }

    /// Returns how many local controls would change. 0 needs no answer from the user.
    /// Controls this FL Studio never reported are not counted and not written.
    pub fn snapshot_end(&mut self, now_ms: u64) -> usize {
        self.time.advance(now_ms);
        if self.phase != Phase::Collecting {
            return 0;
        }
        let differing = self.count_would_change();
        self.phase = if differing > 0 {
            Phase::Asking
        } else {
            Phase::Live
        };
        differing
    }

    /// `true` takes over the room's values. `false` keeps the local ones and follows only
    /// new edits, including those that arrived while the question was open.
    /// Also ends an interrupted snapshot, e.g. after a lost connection.
    pub fn resolve_snapshot(&mut self, apply: bool, now_ms: u64) {
        self.time.advance(now_ms);
        if apply {
            for (key, cell) in &mut self.cells {
                cell.wanted |= cell.room_was_edited();
                if cell.differs(key) {
                    let cause = self.to_write.entry(*key).or_insert(Cause::Snapshot);
                    *cause = (*cause).max(Cause::Snapshot);
                }
            }
        } else if self.phase != Phase::Live {
            self.missed.clear();
        }
        self.phase = Phase::Live;
    }

    /// Controls where this FL Studio shows something else than the room.
    #[must_use]
    pub fn diverged(&self) -> usize {
        self.cells.iter().filter(|(k, c)| c.differs(k)).count()
    }

    fn count_would_change(&self) -> usize {
        self.cells
            .iter()
            .filter(|(key, cell)| {
                cell.differs(key)
                    && !matches!(
                        self.block(key),
                        Some(Block::Group | Block::Lock | Block::Recording)
                    )
                    && !cell
                        .room
                        .as_ref()
                        .is_some_and(|r| is_record_on(key, &r.value))
                    && self.to_write.get(key).is_none_or(|c| *c < Cause::CatchUp)
            })
            .count()
    }

    // ---- feedback and undo ----------------------------------------------------------

    /// FL Studio refused a write.
    pub fn rejected(&mut self, key: ParamKey, reason: RejectReason, now_ms: u64) {
        let now = self.time.advance(now_ms);
        let Some(cell) = self.cells.get_mut(&key) else {
            return;
        };
        let Some(refusal) = cell.echo.on_rejected() else {
            return;
        };
        if refusal.last {
            if let Some(shown) = &refusal.shown {
                self.undo.forget(&key, shown);
            }
            cell.daw = refusal.shown.clone();
            self.settle.cancel(&key);
        }
        tracing::debug!(control = %key.label(), ?reason, "FL Studio refused an edit");
        let author = cell
            .room
            .as_ref()
            .map(|r| r.origin)
            .filter(|p| *p != self.cfg.me);
        self.activity
            .refused(author, key, refusal.shown, refusal.attempted, now);
    }

    /// Restores what the newest remote batch overwrote, and shares that with the room as
    /// new edits. Controls the user changed since are left alone, and recording is never
    /// switched back on unless allowed. Returns whether anything was restored. Does nothing in dry-run mode, which promises not to write.
    pub fn undo_last_remote_batch(&mut self, now_ms: u64) -> bool {
        let now = self.time.advance(now_ms);
        if self.dry_run {
            return false;
        }
        let Some(batch) = self.undo.pop() else {
            return false;
        };
        let mut restored = false;
        for (key, entry) in batch.entries {
            let Some(cell) = self.cells.get(&key) else {
                continue;
            };
            if cell.local_touch > entry.touch {
                continue;
            }
            if is_record_on(&key, &entry.before)
                || (!self.allow_recording && key.enables_recording(&entry.before))
            {
                self.activity.add(
                    EditRecord {
                        peer: None,
                        key,
                        old: cell.daw.clone(),
                        new: entry.before,
                        outcome: EditOutcome::Locked,
                    },
                    now,
                );
                continue;
            }
            restored = true;
            self.activity.add(
                EditRecord {
                    peer: None,
                    key,
                    old: cell.daw.clone(),
                    new: entry.before.clone(),
                    outcome: EditOutcome::Applied,
                },
                now,
            );
            if self.may_send
                && batch.source != Source::Snapshot
                && self.groups.contains(&key.group())
            {
                self.queue_edit(key, entry.before.clone(), entry.guard, now_ms, now);
            }
            self.restore.insert(key, (entry.before, entry.guard));
        }
        restored
    }

    #[must_use]
    pub fn undo_depth(&self) -> usize {
        self.undo.depth()
    }

    #[must_use]
    pub fn stats(&self) -> SyncStats {
        self.stats
    }

    // ---- output ---------------------------------------------------------------------

    pub fn poll(&mut self, now_ms: u64) -> Vec<SyncAction> {
        let now = self.time.advance(now_ms);
        let mut actions = Vec::new();

        self.settle_due(now);
        let writes = self.take_writes(now);
        actions.extend(
            writes
                .chunks(MAX_CHANGES)
                .map(|c| SyncAction::WriteDaw(c.to_vec())),
        );
        self.take_broadcasts(now_ms, now, &mut actions);
        actions.extend(
            self.activity
                .take_due(now)
                .into_iter()
                .map(SyncAction::Edited),
        );
        actions
    }

    /// Absolute time (same clock as `now_ms`) of the next useful `poll`.
    #[must_use]
    pub fn next_wakeup(&self) -> Option<u64> {
        let now = self.time.now();
        let write_now = !self.restore.is_empty() || (self.may_write() && !self.to_write.is_empty());
        let send = self
            .outbox
            .next()
            .filter(|_| !self.paused)
            .map(|due| due.max(self.budget.ready_at(self.outbox.len())));
        [
            write_now.then_some(now),
            send,
            self.settle.next(),
            self.activity.next(),
        ]
        .into_iter()
        .flatten()
        .min()
        .map(|at| self.time.to_pc(at.max(now)))
    }

    /// Makes sure FL Studio ends up on the right value when its last report did not match.
    fn settle_due(&mut self, now: u64) {
        while let Some(key) = self.settle.pop_due(now) {
            let Some(cell) = self.cells.get_mut(&key) else {
                continue;
            };
            if let Some(later) = cell.echo.busy_until(now, self.cfg.echo_window_ms) {
                self.settle.set(key, later);
                continue;
            }
            let Some(shown) = cell.echo.reported().cloned() else {
                continue;
            };
            let right = cell.daw.as_ref().is_some_and(|d| is_close(&key, d, &shown));
            if !right && !cell.echo.rewritten {
                cell.echo.rewritten = true;
                self.to_write.entry(key).or_insert(Cause::Settle);
            } else if !cell.echo.unconfirmed() {
                cell.daw = Some(shown);
            }
        }
    }

    fn take_writes(&mut self, now: u64) -> Vec<Change> {
        let window = self.cfg.echo_window_ms;
        let check_at = now.saturating_add(window).saturating_add(1);
        let mut out = Vec::new();
        for (key, (value, guard)) in std::mem::take(&mut self.restore) {
            if let Some(cell) = self.cells.get_mut(&key) {
                cell.echo
                    .on_write(value.clone(), cell.daw.as_ref(), now, window);
                cell.echo.rewritten = false;
                cell.daw = Some(value.clone());
                self.settle.set(key, check_at);
                out.push(Change { key, guard, value });
            }
        }
        if !self.may_write() {
            return out;
        }
        // Grouped by author, so that two people editing at once make two undo batches
        // instead of dozens of tiny ones.
        let mut queue: Vec<(Option<PeerId>, ParamKey, Cause)> = std::mem::take(&mut self.to_write)
            .into_iter()
            .map(|(key, cause)| {
                let room = self.cells.get(&key).and_then(|c| c.room.as_ref());
                (room.map(|r| r.origin), key, cause)
            })
            .collect();
        queue.sort_unstable();
        for (_, key, cause) in queue {
            out.extend(self.write_one(key, cause, now, window));
        }
        out
    }

    fn write_one(&mut self, key: ParamKey, cause: Cause, now: u64, window: u64) -> Option<Change> {
        let block = self.block(&key);
        let cell = self.cells.get_mut(&key)?;
        if cause == Cause::Settle {
            let record_on = cell.daw.as_ref().is_some_and(|d| {
                is_record_on(&key, d) || (!self.allow_recording && key.enables_recording(d))
            });
            return self.settle_one(key, block.is_some() || record_on, now, window);
        }
        let source = cell.room.as_ref()?;
        let (value, guard, author) = (source.value.clone(), source.guard, source.origin);
        // Recording must not start long after somebody pressed the button.
        let too_late = cause != Cause::Live && is_record_on(&key, &value);
        let block = block.or(too_late.then_some(Block::Recording));
        let old = cell.daw.clone();
        // Our idea of what FL Studio shows can be wrong: this may have replaced a repeated
        // write that was still waiting. And stopping a recording must always work, so "off"
        // is skipped only if FL Studio itself reported it.
        let repeat_waiting = cell.echo.rewritten
            && cell.echo.reported() != old.as_ref()
            && cell.echo.reported().is_some();
        let stop_unsure = key.enables_recording(&ParamValue::Bool(true))
            && value == ParamValue::Bool(false)
            && (cell.echo.unconfirmed() || cell.echo.reported() != Some(&value));
        let doubtful = repeat_waiting || stop_unsure;
        if !doubtful && old.as_ref().is_some_and(|d| key.same_value(d, &value)) {
            self.missed.remove(&key);
            return None;
        }
        let record = |old, new, outcome| EditRecord {
            peer: Some(author).filter(|p| *p != self.cfg.me),
            key,
            old,
            new,
            outcome,
        };
        if let Some(block) = block {
            if too_late {
                self.missed.remove(&key);
            } else {
                self.missed.insert(key);
            }
            let outcome = match block {
                Block::Group => return None,
                Block::Lock | Block::Recording => EditOutcome::Locked,
                Block::DryRun => EditOutcome::DryRun,
            };
            if cause >= Cause::Released {
                self.activity.add(record(old, value, outcome), now);
            }
            return None;
        }

        self.missed.remove(&key);
        cell.echo.on_write(value.clone(), old.as_ref(), now, window);
        cell.daw = Some(value.clone());
        cell.echo.rewritten = false;
        self.settle
            .set(key, now.saturating_add(window).saturating_add(1));
        if let Some(before) = old.clone() {
            let source = match cause {
                Cause::Snapshot => Source::Snapshot,
                _ => Source::Peer(author),
            };
            let entry = Entry {
                before,
                guard,
                touch: self.touch,
            };
            self.undo.record(source, key, entry, now);
        }
        // Taking over a snapshot can change thousands of controls; the app reports that
        // as one line instead.
        if cause >= Cause::Released {
            self.activity
                .add(record(old, value.clone(), EditOutcome::Applied), now);
        }
        Some(Change { key, guard, value })
    }

    /// Writes what FL Studio should be showing once more.
    fn settle_one(
        &mut self,
        key: ParamKey,
        blocked: bool,
        now: u64,
        window: u64,
    ) -> Option<Change> {
        let cell = self.cells.get_mut(&key)?;
        if blocked {
            // The user protected this control, so do not write. If nothing was reported, we
            // cannot know what it shows. The room's value is written after unlocking.
            let meant_for_room = cell.room.as_ref().is_some_and(|r| {
                !is_record_on(&key, &r.value)
                    && cell
                        .daw
                        .as_ref()
                        .is_some_and(|d| key.same_value(d, &r.value))
            });
            cell.daw = cell
                .echo
                .reported()
                .filter(|_| !cell.echo.unconfirmed())
                .cloned();
            if meant_for_room {
                self.missed.insert(key);
            }
            return None;
        }
        let value = cell.daw.clone()?;
        let guard = cell.mine.as_ref().or(cell.room.as_ref())?.guard;
        let shown = cell.echo.reported().cloned();
        cell.echo
            .on_write(value.clone(), shown.as_ref(), now, window);
        self.settle
            .set(key, now.saturating_add(window).saturating_add(1));
        Some(Change { key, guard, value })
    }

    fn take_broadcasts(&mut self, now_ms: u64, now: u64, actions: &mut Vec<SyncAction>) {
        self.budget.refill(now);
        if self.paused {
            return;
        }
        let mut ops = Vec::new();
        while self.budget.available() {
            let Some(key) = self.outbox.pop_due(now) else {
                break;
            };
            let Some(cell) = self.cells.get_mut(&key) else {
                continue;
            };
            let Some(mut mine) = cell.mine.take() else {
                continue;
            };
            let unchanged = cell
                .room
                .as_ref()
                .is_some_and(|r| key.same_value(&r.value, &mine.value));
            if unchanged {
                continue;
            }
            // Based on time, so that numbers keep growing if MixerLink restarts and rejoins
            // under the same peer id.
            self.seq = self
                .seq
                .saturating_add(1)
                .max(now_ms.min(1 << 50).saturating_mul(1_024));
            mine.seq = self.seq;
            let op = mine.to_op(key);
            cell.room = Some(mine);
            cell.wanted = true;
            cell.last_sent = Some(now);
            self.budget.take();

            ops.push(op);
        }
        actions.extend(split_ops(ops).into_iter().map(SyncAction::Broadcast));
    }

    // ---- helpers --------------------------------------------------------------------

    fn may_write(&self) -> bool {
        !self.paused && self.phase == Phase::Live
    }

    /// What keeps the room's value of this control from being written.
    fn block(&self, key: &ParamKey) -> Option<Block> {
        let group = key.group();
        if !self.groups.contains(&group) {
            return Some(Block::Group);
        }
        let place = match *key {
            ParamKey::Mixer { track, .. }
            | ParamKey::Plugin {
                host: PluginHost::MixerSlot { track, .. },
                ..
            } => Some(LockTarget::MixerTrack(track)),
            ParamKey::Channel { channel, .. }
            | ParamKey::Step { channel, .. }
            | ParamKey::Plugin {
                host: PluginHost::Channel(channel),
                ..
            } => Some(LockTarget::Channel(channel)),
            _ => None,
        };
        if self.locks.contains(&LockTarget::Group(group))
            || place.is_some_and(|p| self.locks.contains(&p))
        {
            return Some(Block::Lock);
        }
        let room = self.cells.get(key).and_then(|c| c.room.as_ref());
        if !self.allow_recording && room.is_some_and(|r| key.enables_recording(&r.value)) {
            return Some(Block::Recording);
        }
        (self.dry_run || !self.receives).then_some(Block::DryRun)
    }

    /// Edits that could not be written at once are no longer "just now".
    fn hold_live_writes(&mut self) {
        if !self.may_write() {
            for cause in self.to_write.values_mut() {
                *cause = (*cause).min(Cause::Released);
            }
        }
    }

    /// Counts a new entry towards the sender's share. `false` = the share is used up.
    fn charge(&mut self, op: &SyncOp) -> bool {
        if !self.cfg.is_host || self.cells.contains_key(&op.key) {
            return true;
        }
        let share = self.shares.entry(op.id.origin).or_default();
        if *share >= MAX_KEYS_PER_PEER {
            self.stats.over_share += 1;
            return false;
        }
        *share += 1;
        self.cells.entry(op.key).or_default().charged_to = Some(op.id.origin);
        true
    }

    /// Our own FL Studio has this control, so it no longer counts towards anybody's share.
    fn refund(&mut self, key: &ParamKey) {
        let charged = self.cells.get_mut(key).and_then(|c| c.charged_to.take());
        if let Some(share) = charged.and_then(|peer| self.shares.get_mut(&peer)) {
            *share = share.saturating_sub(1);
        }
    }

    fn has_room_for(&mut self, key: &ParamKey) -> bool {
        let ok = self.cells.len() < MAX_KEYS || self.cells.contains_key(key);
        if !ok {
            self.stats.full += 1;
        }
        ok
    }

    /// Forgets unsent edits that may no longer be sent. FL Studio keeps showing them.
    fn drop_unsent(&mut self, gone: impl Fn(&ParamKey) -> bool) {
        let keys: Vec<ParamKey> = self.outbox.keys().filter(|k| gone(k)).copied().collect();
        for key in keys {
            self.outbox.cancel(&key);
            if let Some(cell) = self.cells.get_mut(&key) {
                cell.mine = None;
            }
        }
    }

    fn retry_missed(&mut self) {
        let free: Vec<ParamKey> = self
            .missed
            .iter()
            .filter(|k| self.block(k).is_none())
            .copied()
            .collect();
        for key in free {
            self.missed.remove(&key);
            self.to_write.insert(key, Cause::Released);
        }
    }
}

/// The transport's Record button, switched on.
fn is_record_on(key: &ParamKey, value: &ParamValue) -> bool {
    matches!(key, ParamKey::Transport(_)) && key.enables_recording(value)
}
