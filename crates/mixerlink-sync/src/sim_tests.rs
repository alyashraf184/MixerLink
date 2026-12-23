//! Several engines, a star relay and fake FL Studios, driven by one seeded random source.
//! A failing run prints its seed and can be repeated exactly.

use crate::*;
use mixerlink_proto::PeerId;
use mixerlink_proto::bridge::Change;
use mixerlink_proto::daw::{LockTarget, MixerParam, ParamKey, ParamValue, TransportParam};
use mixerlink_proto::sync_msg::SyncOp;
use std::collections::{BTreeMap, BTreeSet, VecDeque};

const T: u64 = 1_800_000_000_000;
const WINDOW: u64 = 400;

struct Rng(u64);
impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) % n
    }
}

fn config(i: usize) -> SyncConfig {
    SyncConfig {
        me: PeerId([i as u8 + 1; 16]),
        is_host: i == 0,
        max_rate_hz: 30,
        echo_window_ms: WINDOW,
    }
}

fn keys() -> Vec<ParamKey> {
    let mixer = |track, param| ParamKey::Mixer { track, param };
    vec![
        mixer(1, MixerParam::Volume),
        mixer(1, MixerParam::Pan),
        mixer(1, MixerParam::Mute),
        mixer(2, MixerParam::Volume),
        mixer(1, MixerParam::Armed),
        ParamKey::Transport(TransportParam::Recording),
    ]
}

/// Rounds like FL Studio, applies writes late and reports only what it sees when it looks.
struct FakeDaw {
    grid: f32,
    values: BTreeMap<ParamKey, ParamValue>,
    reported: BTreeMap<ParamKey, ParamValue>,
    incoming: VecDeque<(u64, Change)>,
    /// `true` = state shown for the first time, not an edit.
    outgoing: VecDeque<(u64, Change, bool)>,
    /// Not visible to the script yet, like steps of a pattern nobody opened. Writes to
    /// these are lost without a word.
    hidden: BTreeSet<ParamKey>,
    allow_recording: bool,
    look_every: u64,
}

impl FakeDaw {
    fn round(&self, v: ParamValue) -> ParamValue {
        match v {
            ParamValue::Float(x) => ParamValue::Float((x / self.grid).round() * self.grid),
            other => other,
        }
    }
    fn set(&mut self, key: ParamKey, v: ParamValue) {
        let v = self.round(v);
        self.values.insert(key, v);
    }
    /// Returns the reports that reach MixerLink now.
    fn run(&mut self, now: u64, delay: u64) -> Vec<(Change, bool)> {
        while self.incoming.front().is_some_and(|(at, _)| *at <= now) {
            if let Some((_, c)) = self.incoming.pop_front()
                && !self.hidden.contains(&c.key)
            {
                assert!(
                    self.allow_recording || !c.key.enables_recording(&c.value),
                    "somebody else started a recording"
                );
                self.set(c.key, c.value);
            }
        }
        if now.is_multiple_of(self.look_every) {
            for (key, v) in &self.values {
                if !self.hidden.contains(key) && self.reported.get(key) != Some(v) {
                    let first = self.reported.insert(*key, v.clone()).is_none();
                    let c = Change {
                        key: *key,
                        guard: 1,
                        value: v.clone(),
                    };
                    self.outgoing.push_back((now + delay, c, first));
                }
            }
        }
        let mut out = Vec::new();
        while self.outgoing.front().is_some_and(|(at, ..)| *at <= now) {
            out.extend(self.outgoing.pop_front().map(|(_, c, first)| (c, first)));
        }
        out
    }
}

#[derive(Clone)]
enum Msg {
    Ops(Vec<SyncOp>),
    Snapshot(Vec<SyncOp>),
}

struct Peer {
    engine: SyncEngine,
    daw: FakeDaw,
    /// How wrong this PC's clock is.
    skew: i64,
    /// Ordered link from the host (index 0 unused) and to the host.
    down: VecDeque<(u64, Msg)>,
    up: VecDeque<(u64, Vec<SyncOp>)>,
}

struct World {
    peers: Vec<Peer>,
    rng: Rng,
    now: u64,
    messages: usize,
}

impl World {
    fn new(n: u8, seed: u64, grids: &[f32]) -> Self {
        let mut rng = Rng(seed * 0x9E37_79B9 + 1);
        let peers = (0..n)
            .map(|i| {
                let mut engine = SyncEngine::new(config(usize::from(i)));
                let mut daw = FakeDaw {
                    grid: grids[usize::from(i) % grids.len()],
                    values: BTreeMap::new(),
                    reported: BTreeMap::new(),
                    incoming: VecDeque::new(),
                    outgoing: VecDeque::new(),
                    hidden: BTreeSet::new(),
                    allow_recording: false,
                    look_every: 5 + 5 * rng.below(6),
                };
                for key in keys() {
                    let v = if key.is_continuous() {
                        ParamValue::Float(0.0)
                    } else {
                        ParamValue::Bool(false)
                    };
                    daw.set(key, v);
                }
                daw.reported = daw.values.clone();
                let state = daw.values.iter().map(|(k, v)| Change {
                    key: *k,
                    guard: 1,
                    value: v.clone(),
                });
                engine.load_baseline(state.collect());
                Peer {
                    engine,
                    daw,
                    skew: rng.below(7_200_000) as i64 - 3_600_000,
                    down: VecDeque::new(),
                    up: VecDeque::new(),
                }
            })
            .collect();
        Self {
            peers,
            rng,
            now: 0,
            messages: 0,
        }
    }

    /// Reloads the project of `i` with some controls not visible yet.
    fn hide_some(&mut self, i: usize) {
        let hidden: BTreeSet<ParamKey> = keys()
            .into_iter()
            .filter(|_| self.rng.below(2) == 0)
            .collect();
        let Peer { daw, engine, .. } = &mut self.peers[i];
        daw.reported.retain(|k, _| !hidden.contains(k));
        daw.hidden = hidden;
        let state = daw.reported.iter().map(|(k, v)| Change {
            key: *k,
            guard: 1,
            value: v.clone(),
        });
        engine.load_baseline(state.collect());
    }

    fn clock(&self, i: usize) -> u64 {
        (T + self.now).saturating_add_signed(self.peers[i].skew)
    }

    fn relay(&mut self, from: usize, ops: &[SyncOp]) {
        for i in (1..self.peers.len()).filter(|i| *i != from) {
            self.send_down(i, Msg::Ops(ops.to_vec()));
        }
    }

    fn send_down(&mut self, i: usize, msg: Msg) {
        self.messages += 1;
        // Random per link, so peers see edits in different orders; one link stays in order.
        let at = self.now + 1 + self.rng.below(40);
        let link = &mut self.peers[i].down;
        let at = link.back().map_or(at, |(last, _)| at.max(*last));
        link.push_back((at, msg));
    }

    /// The program restarts, rejoins under its old id and asks for the state.
    fn restart(&mut self, i: usize) {
        let p = &mut self.peers[i];
        p.engine = SyncEngine::new(config(i));
        p.engine.set_allow_recording(p.daw.allow_recording);
        let state = p.daw.reported.iter().map(|(k, v)| Change {
            key: *k,
            guard: 1,
            value: v.clone(),
        });
        p.engine.load_baseline(state.collect());
        p.engine.snapshot_begin();
        p.daw.outgoing.clear();
        // The old connection is gone, and with it everything still on its way.
        p.up.clear();
        p.down.clear();
        let snapshot = self.peers[0].engine.snapshot();
        self.send_down(i, Msg::Snapshot(snapshot));
    }

    fn step(&mut self) {
        self.now += 1;
        for i in 0..self.peers.len() {
            let clock = self.clock(i);
            while self.peers[i].down.front().is_some_and(|m| m.0 <= self.now) {
                let next = self.peers[i].down.pop_front();
                let engine = &mut self.peers[i].engine;
                match next {
                    Some((_, Msg::Ops(ops))) => {
                        engine.remote_ops(ops, clock);
                    }
                    Some((_, Msg::Snapshot(ops))) => {
                        for chunk in split_ops(ops) {
                            engine.snapshot_chunk(chunk, clock);
                        }
                        engine.snapshot_end(clock);
                        engine.resolve_snapshot(true, clock);
                    }
                    None => {}
                }
            }
            while self.peers[i].up.front().is_some_and(|m| m.0 <= self.now) {
                if let Some((_, ops)) = self.peers[i].up.pop_front() {
                    let host_clock = self.clock(0);
                    let accepted = self.peers[0].engine.remote_ops(ops, host_clock);
                    self.relay(i, &accepted);
                }
            }
            let delay = 1 + self.rng.below(60);
            let p = &mut self.peers[i];
            let reports = p.daw.run(self.now, delay);
            for (change, first) in reports {
                if first {
                    p.engine.learned(vec![change], clock);
                } else {
                    p.engine.local_changes(vec![change], clock);
                }
            }
            if p.engine.next_wakeup().is_none_or(|at| at > clock) {
                continue;
            }
            for action in p.engine.poll(clock) {
                match action {
                    SyncAction::WriteDaw(changes) => {
                        let at = self.now + 1 + self.rng.below(30);
                        let q = &mut self.peers[i].daw.incoming;
                        let at = q.back().map_or(at, |(last, _)| at.max(*last));
                        q.extend(changes.into_iter().map(|c| (at, c)));
                    }
                    SyncAction::Broadcast(ops) if i == 0 => self.relay(0, &ops),
                    SyncAction::Broadcast(ops) => {
                        self.messages += 1;
                        let at = self.now + 1 + self.rng.below(40);
                        let q = &mut self.peers[i].up;
                        let at = q.back().map_or(at, |(last, _)| at.max(*last));
                        q.push_back((at, ops));
                    }
                    SyncAction::Edited(_) => {}
                }
            }
        }
    }

    fn everybody_moves(&mut self, steps: u64, only_first_key: bool) {
        let keys = keys();
        for _ in 0..steps {
            for i in 0..self.peers.len() {
                if self.rng.below(8) != 0 {
                    continue;
                }
                let pick = if only_first_key {
                    0
                } else {
                    self.rng.below(keys.len() as u64) as usize
                };
                let key = keys[pick];
                let v = if key.is_continuous() {
                    ParamValue::Float(self.rng.below(1_001) as f32 / 1_000.0)
                } else {
                    ParamValue::Bool(self.rng.below(2) == 0)
                };
                if !self.peers[i].daw.hidden.contains(&key) {
                    self.peers[i].daw.set(key, v);
                } else if self.rng.below(40) == 0 {
                    // Opened rarely, so that edits do get lost before.
                    self.peers[i].daw.hidden.remove(&key);
                }
            }
            self.step();
        }
    }

    /// Runs until nothing is in flight and no engine wants to be woken.
    fn settle(&mut self) {
        let mut quiet = 0;
        for _ in 0..60_000 {
            self.step();
            let busy = self.peers.iter().any(|p| {
                !p.up.is_empty()
                    || !p.down.is_empty()
                    || !p.daw.incoming.is_empty()
                    || !p.daw.outgoing.is_empty()
                    || p.engine.next_wakeup().is_some()
            });
            quiet = if busy { 0 } else { quiet + 1 };
            if quiet > 100 {
                return;
            }
        }
        panic!("the room never became quiet");
    }

    fn assert_converged(&self, seed: u64, tolerance: f32) {
        let state = |p: &Peer| -> BTreeMap<ParamKey, ParamValue> {
            let real = p
                .engine
                .snapshot()
                .into_iter()
                .filter(|o| o.hlc.wall_ms > 1);
            real.map(|o| (o.key, o.value)).collect()
        };
        let room = state(&self.peers[0]);
        assert!(!room.is_empty());
        for (i, p) in self.peers.iter().enumerate() {
            assert_eq!(state(p), room, "seed {seed}: peer {i} disagrees");
            for (key, want) in &room {
                let armed = matches!(key, ParamKey::Mixer { .. });
                if key.enables_recording(want) && !(armed && p.daw.allow_recording) {
                    continue; // Held back on purpose.
                }
                let ok = match (want, &p.daw.values[key]) {
                    (ParamValue::Float(a), ParamValue::Float(b)) => (a - b).abs() <= tolerance,
                    (a, b) => a == b,
                };
                assert!(
                    ok,
                    "seed {seed}: FL Studio {i} shows {:?} for {key:?}, room has {want:?}",
                    p.daw.values[key]
                );
            }
        }
    }
}

#[test]
fn everybody_sweeps_the_same_fader() {
    for seed in 0..60 {
        let n = 2 + (seed % 4) as u8;
        let mut w = World::new(n, seed, &[0.0001, 0.001, 1.0 / 128.0, 0.0005]);
        w.everybody_moves(2_000, true);
        w.settle();
        w.assert_converged(seed, 0.011);
        // 30 per second and sender, plus relays: (n-1) links per edit, 2 s plus slack.
        let limit = usize::from(n) * usize::from(n) * 30 * 4;
        assert!(w.messages <= limit, "seed {seed}: {} messages", w.messages);
    }
}

#[test]
fn everybody_edits_everything() {
    for seed in 100..160 {
        let n = 2 + (seed % 4) as u8;
        let mut w = World::new(n, seed, &[0.0001, 0.004, 1.0 / 128.0]);
        w.everybody_moves(1_500, false);
        w.settle();
        w.assert_converged(seed, 0.011);
    }
}

/// Knobs with a few fixed steps, different on every computer: the worst case for ping-pong.
#[test]
fn very_coarse_rounding_ends_after_a_few_messages() {
    for seed in 200..240 {
        let mut w = World::new(3, seed, &[0.25, 1.0 / 3.0, 0.2]);
        w.peers[0]
            .daw
            .set(keys()[0], ParamValue::Float(0.25 * (1 + seed % 4) as f32));
        w.settle();
        assert!(w.messages <= 24, "seed {seed}: {} messages", w.messages);
        w.assert_converged(seed, 0.34);
    }
}

#[test]
fn clocks_jumping_backwards_do_not_break_the_room() {
    for seed in 300..330 {
        let mut w = World::new(4, seed, &[0.001]);
        for _ in 0..6 {
            w.everybody_moves(200, false);
            let i = w.rng.below(4) as usize;
            w.peers[i].skew -= w.rng.below(600_000) as i64;
        }
        w.settle();
        w.assert_converged(seed, 0.011);
    }
}

#[test]
fn random_pauses_locks_and_restarts_still_converge() {
    for seed in 400..440 {
        let mut w = World::new(4, seed, &[0.001, 1.0 / 128.0]);
        let lock = LockTarget::MixerTrack(1);
        for p in w.peers.iter_mut().skip(seed as usize % 4) {
            p.daw.allow_recording = true;
            p.engine.set_allow_recording(true);
        }
        for _ in 0..8 {
            w.everybody_moves(150, false);
            let i = w.rng.below(4) as usize;
            let clock = w.clock(i);
            match w.rng.below(5) {
                0 => w.peers[i].engine.set_paused(true, clock),
                1 => w.peers[i].engine.set_paused(false, clock),
                2 => w.peers[i].engine.set_lock(lock, true),
                3 => w.peers[i].engine.set_lock(lock, false),
                _ => w.restart(i.max(1)),
            }
        }
        for i in 0..4 {
            let clock = w.clock(i);
            w.peers[i].engine.set_paused(false, clock);
            w.peers[i].engine.set_lock(lock, false);
        }
        w.settle();
        w.assert_converged(seed, 0.011);
    }
}

#[test]
fn controls_that_appear_late_still_converge() {
    for seed in 500..540 {
        let mut w = World::new(4, seed, &[0.001, 1.0 / 128.0]);
        for i in 0..4 {
            w.hide_some(i);
        }
        for round in 0..6 {
            w.everybody_moves(60, false);
            let i = w.rng.below(4) as usize;
            let clock = w.clock(i);
            match w.rng.below(3) {
                0 => w.restart(i.max(1)),
                n => w.peers[i].engine.set_paused(n == 1 && round < 5, clock),
            }
        }
        for i in 0..4 {
            let clock = w.clock(i);
            w.peers[i].engine.set_paused(false, clock);
        }
        w.settle();
        for p in &mut w.peers {
            p.daw.hidden.clear();
        }
        w.settle();
        w.assert_converged(seed, 0.011);
    }
}
