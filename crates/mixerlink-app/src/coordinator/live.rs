//! Live sync: connects FL Studio, the sync engine and the room.
//!
//! ```text
//! FL Studio --edit--> engine --Broadcast--> room
//! FL Studio <-WriteDaw- engine <--ops------ room   (a host also passes the ops on)
//! ```

use super::room::{Live, Stage};
use super::{Coordinator, Done, Limiter};
use crate::api::ActivityKind;
use crate::wording;
use mixerlink_fl_bridge::{BridgeEvent, LinkState};
use mixerlink_net::Target;
use mixerlink_proto::bridge::{Capabilities, Change};
use mixerlink_proto::compat::Severity;
use mixerlink_proto::control::{GoodbyeReason, Role};
use mixerlink_proto::daw::{JamEvent, LockTarget, ParamKey};
use mixerlink_proto::hlc::Hlc;
use mixerlink_proto::sync_msg::{SyncMsg, SyncOp};
use mixerlink_proto::{List, PeerId};
use mixerlink_sync::{EditRecord, MAX_KEYS, SyncAction, SyncConfig, SyncEngine, split_ops};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::Duration;
use tokio::time::Instant;

/// How long FL Studio may take to report our own writes back.
const ECHO_WINDOW_MS: u64 = 400;
/// Ask again when the room's state does not arrive.
const SNAPSHOT_PATIENCE: Duration = Duration::from_secs(10);
const PING_LIMIT: Duration = Duration::from_secs(3);

/// What we know about the local FL Studio.
#[derive(Debug, Default)]
pub(super) struct FlStudio {
    /// `None` until the first check.
    pub link: Option<LinkState>,
    pub capabilities: Option<Capabilities>,
    /// The open project as last reported. A room starts with this.
    values: BTreeMap<ParamKey, Change>,
    pinging: bool,
}

impl FlStudio {
    pub fn connected(&self) -> bool {
        self.link == Some(LinkState::Connected)
    }

    fn remember(&mut self, changes: &[Change]) {
        for change in changes {
            if self.values.len() < MAX_KEYS || self.values.contains_key(&change.key) {
                self.values.insert(change.key, change.clone());
            }
        }
    }
}

/// Which version of each control the host has.
type HostState = HashMap<ParamKey, (Hlc, PeerId)>;

/// Live sync in one room.
pub(super) struct Sync {
    pub engine: SyncEngine,
    /// Number of differing controls while the user has not decided yet.
    pub question: Option<usize>,
    /// Set while the room's state is on its way: when to ask again.
    waiting_until: Option<Instant>,
    /// Collected while coming back, to find edits that got lost with the connection.
    host_state: Option<HostState>,
    snapshots_sent: HashMap<PeerId, Limiter>,
    /// The user was told that the engine's table is nearly full.
    warned_full: bool,
    /// People whose live notes may still sound.
    pub playing: HashSet<PeerId>,
    pub ops_in: u64,
    pub ops_out: u64,
    pub last_edit_ms: Option<u64>,
}

impl Sync {
    fn new(engine: SyncEngine) -> Self {
        Self {
            engine,
            question: None,
            waiting_until: None,
            host_state: None,
            snapshots_sent: HashMap::new(),
            warned_full: false,
            playing: HashSet::new(),
            ops_in: 0,
            ops_out: 0,
            last_edit_ms: None,
        }
    }

    pub fn ask_again_at(&self) -> Option<Instant> {
        self.waiting_until
    }

    pub fn peer_arrived(&mut self, peer: PeerId) {
        self.snapshots_sent
            .insert(peer, Limiter::new(3, Duration::from_secs(10)));
    }

    pub fn peer_gone(&mut self, peer: PeerId, reason: Option<GoodbyeReason>) {
        self.snapshots_sent.remove(&peer);
        if matches!(reason, Some(GoodbyeReason::Kicked | GoodbyeReason::Banned)) {
            self.engine.forget_origin(peer);
        }
    }

    /// `true` once per room, when the engine's table is nearly full.
    fn fills_up(&mut self) -> bool {
        let news = !self.warned_full && self.engine.is_nearly_full();
        self.warned_full |= news;
        news
    }
}

fn count(n: usize) -> u64 {
    u64::try_from(n).unwrap_or(u64::MAX)
}

impl Coordinator {
    pub(super) fn new_sync(&self, me: PeerId, is_host: bool) -> Sync {
        let mut engine = SyncEngine::new(SyncConfig {
            me,
            is_host,
            max_rate_hz: self.config.sync_rate_hz,
            echo_window_ms: ECHO_WINDOW_MS,
        });
        engine.set_groups(self.config.sync_groups.clone());
        engine.set_dry_run(self.dry_run);
        engine.set_allow_recording(self.config.allow_remote_record);
        for lock in &self.locks {
            engine.set_lock(*lock, true);
        }
        engine.load_baseline(self.fl.values.values().cloned().collect());
        Sync::new(engine)
    }

    // ----- FL Studio -----

    pub(super) async fn bridge_event(&mut self, event: BridgeEvent) {
        match event {
            BridgeEvent::Link(state) => self.link_changed(state).await,
            BridgeEvent::Capabilities(capabilities) => {
                self.fl.capabilities = Some(capabilities);
            }
            BridgeEvent::Baseline(state) => {
                self.fl.values.clear();
                self.fl.remember(&state);
                if let Some(live) = self.live_mut() {
                    let differing = live.sync.engine.load_baseline(state);
                    self.ask_about(differing);
                }
            }
            BridgeEvent::Learned(state) => {
                self.fl.remember(&state);
                let now = self.now_ms();
                if let Some(live) = self.live_mut() {
                    live.sync.engine.learned(state, now);
                }
            }
            BridgeEvent::Changed(changes) => {
                self.fl.remember(&changes);
                let now = self.now_ms();
                if let Some(live) = self.live_mut() {
                    live.sync.engine.local_changes(changes, now);
                }
            }
            BridgeEvent::Rejected { key, reason } => {
                let now = self.now_ms();
                if let Some(live) = self.live_mut() {
                    live.sync.engine.rejected(key, reason, now);
                }
            }
            BridgeEvent::ProjectLoaded => self.project_loaded().await,
            BridgeEvent::Log(text) => {
                tracing::debug!(text, "message from the FL Studio script");
                return;
            }
        }
        self.changed();
    }

    async fn link_changed(&mut self, state: LinkState) {
        let was_connected = self.fl.connected();
        self.fl.link = Some(state);
        if self.fl.connected() {
            self.info("Connected to FL Studio.");
        } else {
            // Whatever comes back later is reported from scratch.
            self.fl.capabilities = None;
            self.fl.values.clear();
            if was_connected {
                self.warn("The link to FL Studio was lost.");
                if let Some(live) = self.live_mut() {
                    live.sync.playing.clear();
                }
            }
        }
        self.refresh_own_setup().await;
        self.changed_now();
    }

    /// Another project is open now, so edits of the room could hit the wrong controls.
    async fn project_loaded(&mut self) {
        self.fl.values.clear();
        if self.live().is_none() {
            return;
        }
        self.set_paused(true).await;
        self.notice(
            Severity::Warning,
            "Another project was opened in FL Studio, so live sync is paused. Make sure everybody has the same project open, then click Resume.",
        );
    }

    pub(super) fn ping_bridge(&mut self) {
        if self.fl.pinging {
            return;
        }
        self.fl.pinging = true;
        let bridge = std::sync::Arc::clone(&self.bridge);
        let done = self.done.clone();
        tokio::spawn(async move {
            let answer = tokio::time::timeout(PING_LIMIT, bridge.ping()).await;
            drop(bridge);
            let _ = done.send(Done::Pong(answer.ok().flatten())).await;
        });
    }

    pub(super) fn pong(&mut self, answer: Option<Duration>) {
        self.fl.pinging = false;
        match answer {
            Some(time) => self.info(format!(
                "FL Studio answered after {:.1} ms.",
                time.as_secs_f64() * 1_000.0
            )),
            None => self.notice(
                Severity::Warning,
                "FL Studio did not answer. The Setup page shows what to check.",
            ),
        }
        self.changed();
    }

    // ----- engine -----

    pub(super) fn engine_wake(&self) -> Option<Instant> {
        let at = self.live()?.sync.engine.next_wakeup()?;
        let wait = at.saturating_sub(self.now_ms());
        Instant::now().checked_add(Duration::from_millis(wait))
    }

    pub(super) async fn run_engine(&mut self) {
        let now = self.now_ms();
        let Some(live) = self.live_mut() else { return };
        let engine = &mut live.sync.engine;
        if engine.next_wakeup().is_none_or(|at| at > now) {
            return;
        }
        let actions = engine.poll(now);
        self.perform(actions).await;
    }

    async fn perform(&mut self, actions: Vec<SyncAction>) {
        if actions.is_empty() {
            return;
        }
        let now = self.now_ms();
        for action in actions {
            match action {
                SyncAction::Broadcast(ops) => {
                    let Some(live) = self.live_mut() else { return };
                    live.sync.ops_out += count(ops.len());
                    live.sync.last_edit_ms = Some(now);
                    live.send_ops(Target::All, ops).await;
                }
                SyncAction::WriteDaw(changes) => self.bridge.set(changes).await,
                SyncAction::Edited(record) => self.show_edit(record),
            }
        }
        self.changed();
    }

    fn show_edit(&mut self, record: EditRecord) {
        let EditRecord {
            peer,
            key,
            old,
            new,
            outcome,
        } = record;
        let peer = peer.or_else(|| self.live().map(|live| live.me));
        let kind = ActivityKind::Edit {
            old: old.map(|v| wording::value(&key, &v)),
            new: wording::value(&key, &new),
            key,
            outcome,
        };
        self.log(peer, kind);
    }

    // ----- messages -----

    pub(super) async fn sync_message(&mut self, from: PeerId, msg: SyncMsg) {
        let now = self.now_ms();
        let Some(live) = self.live_mut() else { return };
        let sync = &mut live.sync;
        match msg {
            SyncMsg::Ops(ops) => {
                let accepted = sync.engine.remote_ops(ops.into_vec(), now);
                if accepted.is_empty() {
                    return;
                }
                sync.ops_in += count(accepted.len());
                sync.last_edit_ms = Some(now);
                if live.is_host() {
                    live.send_ops(Target::AllExcept(from), accepted).await;
                }
            }
            SyncMsg::SnapshotRequest => {
                self.send_snapshot(from).await;
                return;
            }
            SyncMsg::SnapshotBegin { .. } => {
                sync.engine.snapshot_begin();
                sync.waiting_until = Some(Instant::now() + SNAPSHOT_PATIENCE);
                if let Some(state) = &mut sync.host_state {
                    state.clear();
                }
            }
            SyncMsg::SnapshotChunk(ops) => {
                if let Some(state) = &mut sync.host_state {
                    state.extend(ops.iter().map(|op| (op.key, (op.hlc, op.id.origin))));
                }
                sync.engine.snapshot_chunk(ops.into_vec(), now);
            }
            SyncMsg::SnapshotEnd => {
                sync.waiting_until = None;
                let differing = sync.engine.snapshot_end(now);
                self.ask_about(differing);
                self.send_lost_edits().await;
                self.apply_pause();
            }
            SyncMsg::Jam { origin, event } => self.play(from, origin, event).await,
        }
        self.changed();
    }

    /// Shows the question whether to take over the room's values, if there is one.
    fn ask_about(&mut self, differing: usize) {
        let now = self.now_ms();
        let Some(live) = self.live_mut() else { return };
        // Nothing is ever written for an Inspector, so there is nothing to decide.
        let ask = differing > 0 && live.my_role().receives_edits();
        if differing > 0 && !ask {
            live.sync.engine.resolve_snapshot(false, now);
        }
        live.sync.question = ask.then_some(differing);
        self.changed_now();
    }

    async fn send_snapshot(&mut self, to: PeerId) {
        let now = self.now_ms();
        let allowed = self.live_mut().is_some_and(|live| {
            live.is_host()
                && live
                    .sync
                    .snapshots_sent
                    .get_mut(&to)
                    .is_some_and(Limiter::allow)
        });
        if !allowed {
            return;
        }
        // Edits that are already in the tables but not sent yet go out first. Everything
        // later reaches the new person after the snapshot.
        let actions = match self.live_mut() {
            Some(live) => live.sync.engine.poll(now),
            None => return,
        };
        self.perform(actions).await;
        let Some(live) = self.live() else { return };
        let Some(net) = &live.net else { return };
        let ops = live.sync.engine.snapshot();
        let total = u32::try_from(ops.len()).unwrap_or(u32::MAX);
        let chunks = split_ops(ops)
            .into_iter()
            .map(|ops| SyncMsg::SnapshotChunk(List::truncated(ops)));
        let messages = std::iter::once(SyncMsg::SnapshotBegin { total })
            .chain(chunks)
            .chain(std::iter::once(SyncMsg::SnapshotEnd));
        for msg in messages {
            if let Err(error) = net.send_sync(Target::Peer(to), msg).await {
                tracing::debug!(%error, "a snapshot was not sent");
                return;
            }
        }
    }

    // ----- joining and coming back (guest) -----

    /// Brings a guest up to date after joining or reconnecting.
    pub(super) async fn catch_up(&mut self) {
        if let Some(live) = self.live_mut() {
            live.sync.host_state = Some(HostState::new());
        }
        self.request_snapshot().await;
        self.apply_pause();
        self.roster_changed().await;
        self.offer_again().await;
        self.setup_changed().await;
    }

    pub(super) async fn request_snapshot(&mut self) {
        let Some(live) = self.live_mut() else { return };
        live.sync.waiting_until = Some(Instant::now() + SNAPSHOT_PATIENCE);
        let Some(net) = &live.net else { return };
        if let Err(error) = net.send_sync(Target::Host, SyncMsg::SnapshotRequest).await {
            tracing::debug!(%error, "the room's state was not requested");
        }
    }

    /// Edits that went into a dying connection: ours, newest in our table, but unknown to
    /// the host. They keep their old stamps, so newer edits of others still win.
    async fn send_lost_edits(&mut self) {
        let Some(live) = self.live_mut() else { return };
        let Some(host_state) = live.sync.host_state.take() else {
            return;
        };
        if !live.my_role().may_send_edits() {
            return;
        }
        let me = live.me;
        let mut lost: Vec<SyncOp> = live
            .sync
            .engine
            .snapshot()
            .into_iter()
            .filter(|op| op.id.origin == me && host_state.get(&op.key) != Some(&(op.hlc, me)))
            .collect();
        lost.sort_by_key(|op| op.id.seq);
        for batch in split_ops(lost) {
            live.send_ops(Target::Host, batch).await;
        }
    }

    pub(super) async fn my_role_changed(&mut self, before: Option<Role>, now: Role) {
        let Some(live) = self.live_mut() else { return };
        live.sync
            .engine
            .set_permissions(now.may_send_edits(), now.receives_edits());
        let Some(before) = before else { return };
        self.notice(Severity::Info, format!("Your role is now {}.", now.label()));
        if !now.receives_edits() {
            self.silence().await;
        }
        if now.receives_edits() && !before.receives_edits() {
            // Until now nothing was written here, so ask before taking over anything.
            self.request_snapshot().await;
        } else if !now.receives_edits() {
            self.ask_about(0);
        }
    }

    // ----- user's switches -----

    /// The engine also rests while the connection is down, so that no edit gets lost.
    pub(super) fn apply_pause(&mut self) {
        let (paused, now) = (self.paused, self.now_ms());
        if let Some(live) = self.live_mut() {
            let offline = live.net.is_none() || live.sync.host_state.is_some();
            live.sync.engine.set_paused(paused || offline, now);
        }
        self.changed();
    }

    pub(super) async fn set_paused(&mut self, paused: bool) {
        self.paused = paused;
        self.apply_pause();
        if paused {
            self.silence().await;
        }
        self.changed_now();
    }

    pub(super) async fn set_dry_run(&mut self, on: bool) {
        self.dry_run = on;
        if let Some(live) = self.live_mut() {
            live.sync.engine.set_dry_run(on);
        }
        if on {
            self.silence().await;
        }
        self.changed_now();
    }

    pub(super) fn set_lock(&mut self, target: LockTarget, locked: bool) {
        if locked {
            self.locks.insert(target);
        } else {
            self.locks.remove(&target);
        }
        if let Some(live) = self.live_mut() {
            live.sync.engine.set_lock(target, locked);
        }
        self.changed_now();
    }

    pub(super) fn resolve_snapshot(&mut self, apply: bool) {
        let now = self.now_ms();
        let Some(live) = self.live_mut() else { return };
        if live.sync.question.take().is_none() {
            return;
        }
        live.sync.engine.resolve_snapshot(apply, now);
        self.info(if apply {
            "You took over the room's values."
        } else {
            "You kept your own values. New edits still arrive."
        });
        self.changed_now();
    }

    pub(super) async fn undo(&mut self) {
        let now = self.now_ms();
        let before = self.live().map_or(0, |live| live.sync.engine.diverged());
        let undone = self
            .live_mut()
            .is_some_and(|live| live.sync.engine.undo_last_remote_batch(now));
        if undone {
            self.info("The last edits of the others were undone.");
            self.run_engine().await;
            // Undoing "take over the room's values" is not shared with the others, so this
            // project now differs from theirs. Offer the way back.
            let after = self.live().map_or(0, |live| live.sync.engine.diverged());
            if after > before {
                self.ask_about(after);
            }
        } else {
            self.notice(Severity::Info, "There was nothing to undo.");
        }
        self.changed_now();
    }

    // ----- live notes -----

    async fn play(&mut self, from: PeerId, origin: PeerId, event: JamEvent) {
        let may_play = self.config.jam_enabled && !self.paused && !self.dry_run;
        let Some(live) = self.live_mut() else { return };
        let origin = if live.is_host() { from } else { origin };
        // A note can still be on its way when its player loses the right to play. Nobody
        // would ever end it. Ending notes is always fine.
        let may_start = live.peer(origin).is_some_and(|p| p.role.may_send_edits());
        if !may_start && !matches!(event, JamEvent::NoteOff { .. } | JamEvent::AllNotesOff) {
            return;
        }
        if live.is_host()
            && let Some(net) = &live.net
        {
            let msg = SyncMsg::Jam { origin, event };
            let _ = net.send_sync(Target::AllExcept(from), msg).await;
        }
        if !may_play || !live.my_role().receives_edits() {
            return;
        }
        if event == JamEvent::AllNotesOff {
            live.sync.playing.remove(&origin);
        } else if may_start {
            live.sync.playing.insert(origin);
        }
        self.bridge.jam(event).await;
    }

    /// Ends all live notes of others in the local FL Studio.
    pub(super) async fn silence(&mut self) {
        let playing = self
            .live_mut()
            .is_some_and(|live| live.sync.playing.drain().count() > 0);
        if playing {
            self.bridge.jam(JamEvent::AllNotesOff).await;
        }
    }

    /// Host: says it once per room, because only a new room helps.
    pub(super) fn check_table(&mut self) {
        if self
            .live_mut()
            .is_some_and(|live| live.is_host() && live.sync.fills_up())
        {
            self.notice(
                Severity::Warning,
                "This room has changed almost as many different controls as MixerLink can remember. When the list is full, new controls no longer sync. Everybody saves, then you open a new room.",
            );
        }
    }

    pub(super) fn has_stats(&self) -> bool {
        self.fl.connected() || matches!(self.stage, Stage::InRoom(_))
    }
}

impl Live {
    async fn send_ops(&self, to: Target, ops: Vec<SyncOp>) {
        if let Some(net) = &self.net
            && let Err(error) = net.send_sync(to, SyncMsg::Ops(List::truncated(ops))).await
        {
            tracing::debug!(%error, "edits were not sent");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mixerlink_proto::daw::ParamValue;
    use mixerlink_proto::sync_msg::OpId;
    use mixerlink_sync::MAX_KEYS_PER_PEER;

    const NOW: u64 = 1_800_000_000_000;
    const GUEST: PeerId = PeerId([2; 16]);

    fn host() -> Sync {
        Sync::new(SyncEngine::new(SyncConfig {
            me: PeerId([1; 16]),
            is_host: true,
            max_rate_hz: 30,
            echo_window_ms: ECHO_WINDOW_MS,
        }))
    }

    /// A different step of the step sequencer for every number.
    fn step(n: usize) -> ParamKey {
        let part = |n: usize| u16::try_from(n).unwrap();
        ParamKey::Step {
            pattern: part(n / 12_800 + 1),
            channel: part(n / 128 % 100),
            step: part(n % 128),
        }
    }

    /// Sends the guest's edit of every step in `range` and counts the accepted ones.
    fn edits(sync: &mut Sync, range: std::ops::Range<usize>) -> usize {
        let ops: Vec<SyncOp> = range
            .map(|n| SyncOp {
                id: OpId {
                    origin: GUEST,
                    seq: n as u64 + 1,
                },
                hlc: Hlc {
                    wall_ms: NOW,
                    counter: 0,
                },
                key: step(n),
                value: ParamValue::Bool(true),
                guard: 1,
            })
            .collect();
        sync.engine.remote_ops(ops, NOW).len()
    }

    /// SA-04: only throwing somebody out frees their share; leaving does not.
    #[test]
    fn a_removed_person_starts_with_a_new_share() {
        let mut sync = host();
        let many = MAX_KEYS_PER_PEER + 10;
        assert_eq!(edits(&mut sync, 0..many), MAX_KEYS_PER_PEER);
        sync.peer_gone(GUEST, None);
        assert_eq!(edits(&mut sync, many..many + 10), 0);
        sync.peer_gone(GUEST, Some(GoodbyeReason::Kicked));
        assert_eq!(edits(&mut sync, many + 10..many + 20), 10);
    }

    /// SA-04: the warning comes before the table is full, and once.
    #[test]
    fn a_full_table_is_announced_once() {
        let mut sync = host();
        let state = |n: usize| -> Vec<Change> {
            (0..n)
                .map(|n| Change {
                    key: step(n),
                    value: ParamValue::Bool(true),
                    guard: 1,
                })
                .collect()
        };
        sync.engine.load_baseline(state(1_000));
        assert!(!sync.fills_up());
        sync.engine.load_baseline(state(MAX_KEYS - 1_000));
        assert!(sync.fills_up());
        assert!(!sync.fills_up());
    }
}
