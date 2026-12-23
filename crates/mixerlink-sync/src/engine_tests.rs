//! One test per rule in the crate documentation.

use crate::*;
use mixerlink_proto::PeerId;
use mixerlink_proto::bridge::{Change, MAX_CHANGES, RejectReason};
use mixerlink_proto::daw::*;
use mixerlink_proto::hlc::Hlc;
use mixerlink_proto::limits::MAX_OPS_PER_BATCH;
use mixerlink_proto::sync_msg::{OpId, SyncOp};
use std::collections::BTreeSet;

const ME: PeerId = PeerId([1; 16]);
const BOB: PeerId = PeerId([2; 16]);
const EVE: PeerId = PeerId([3; 16]);
const T: u64 = 1_800_000_000_000;
const WINDOW: u64 = 400;

const VOL: ParamKey = vol(1);
const MUTE: ParamKey = ParamKey::Mixer {
    track: 1,
    param: MixerParam::Mute,
};

const fn vol(track: u16) -> ParamKey {
    ParamKey::Mixer {
        track,
        param: MixerParam::Volume,
    }
}
fn step(n: usize) -> ParamKey {
    ParamKey::Step {
        pattern: (n / 512 / 500 + 1) as u16,
        channel: (n / 512 % 500) as u16,
        step: (n % 512) as u16,
    }
}
fn f(v: f32) -> ParamValue {
    ParamValue::Float(v)
}
fn ch(key: ParamKey, value: ParamValue) -> Change {
    Change {
        key,
        guard: 7,
        value,
    }
}
fn op(origin: PeerId, seq: u64, wall_ms: u64, key: ParamKey, value: ParamValue) -> SyncOp {
    SyncOp {
        id: OpId { origin, seq },
        hlc: Hlc {
            wall_ms,
            counter: 0,
        },
        key,
        value,
        guard: 9,
    }
}
fn engine_with(is_host: bool) -> SyncEngine {
    SyncEngine::new(SyncConfig {
        me: ME,
        is_host,
        max_rate_hz: 20,
        echo_window_ms: WINDOW,
    })
}
/// A joiner whose volume is 0.5 and mute is off.
fn engine() -> SyncEngine {
    let mut e = engine_with(false);
    assert_eq!(
        e.load_baseline(vec![ch(VOL, f(0.5)), ch(MUTE, ParamValue::Bool(false))]),
        0
    );
    e
}

#[derive(Default, Debug)]
struct Out {
    sent: Vec<SyncOp>,
    written: Vec<Change>,
    records: Vec<EditRecord>,
}
fn poll(e: &mut SyncEngine, now: u64) -> Out {
    let mut out = Out::default();
    for a in e.poll(now) {
        match a {
            SyncAction::Broadcast(ops) => {
                assert!(!ops.is_empty() && ops.len() <= MAX_OPS_PER_BATCH);
                out.sent.extend(ops);
            }
            SyncAction::WriteDaw(c) => {
                assert!(!c.is_empty() && c.len() <= MAX_CHANGES);
                out.written.extend(c);
            }
            SyncAction::Edited(r) => out.records.push(r),
        }
    }
    out
}
/// Follows `next_wakeup` until nothing is left to do.
fn drain(e: &mut SyncEngine, mut now: u64) -> (Out, usize) {
    let mut all = Out::default();
    let mut polls = 0;
    while let Some(at) = e.next_wakeup() {
        now = now.max(at);
        let o = poll(e, now);
        all.sent.extend(o.sent);
        all.written.extend(o.written);
        all.records.extend(o.records);
        polls += 1;
        assert!(polls < 10_000, "busy loop");
    }
    (all, polls)
}
fn values(written: &[Change]) -> Vec<ParamValue> {
    written.iter().map(|c| c.value.clone()).collect()
}

// ---- sending ------------------------------------------------------------------------

#[test]
fn local_edit_is_sent_with_guard_and_growing_numbers() {
    let mut e = engine();
    e.local_changes(vec![ch(VOL, f(0.7))], T);
    let a = poll(&mut e, T).sent;
    e.local_changes(vec![ch(MUTE, ParamValue::Bool(true))], T);
    let b = poll(&mut e, T).sent;
    assert_eq!((a.len(), b.len()), (1, 1));
    assert_eq!((a[0].guard, a[0].id.origin, &a[0].value), (7, ME, &f(0.7)));
    assert!(b[0].id.seq > a[0].id.seq && b[0].hlc > a[0].hlc);
}

#[test]
fn bad_values_noise_and_disabled_groups_are_not_sent() {
    let mut e = engine();
    e.local_changes(
        vec![
            ch(VOL, f(f32::NAN)),
            ch(VOL, ParamValue::Bool(true)),
            ch(vol(999), f(0.1)),
            ch(VOL, f(0.5003)),
            ch(ParamKey::SelectedChannel, ParamValue::Int(3)),
        ],
        T,
    );
    assert!(poll(&mut e, T).sent.is_empty());
    assert_eq!(e.stats().invalid, 3);
}

#[test]
fn slow_creep_is_not_lost_in_the_deadband() {
    let mut e = engine();
    for i in 1..=10 {
        e.local_changes(vec![ch(VOL, f(0.5 + 0.0003 * i as f32))], T + i);
    }
    let (out, _) = drain(&mut e, T + 10);
    let last = out.sent.last().unwrap();
    assert!(VOL.same_value(&last.value, &f(0.503)));
}

#[test]
fn sweep_is_thinned_out_and_the_last_value_always_goes_out() {
    let mut e = engine();
    let mut sent = Vec::new();
    for i in 0..500_u64 {
        e.local_changes(vec![ch(VOL, f(i as f32 / 500.0))], T + i);
        sent.extend(poll(&mut e, T + i).sent);
    }
    assert!((10..=11).contains(&sent.len()), "{}", sent.len());
    let due = e.next_wakeup().unwrap();
    assert!(due > T + 499 && due <= T + 550);
    assert_eq!(poll(&mut e, due).sent[0].value, f(499.0 / 500.0));
}

#[test]
fn switches_are_not_thinned_out() {
    let mut e = engine();
    for i in 0..10 {
        e.local_changes(vec![ch(MUTE, ParamValue::Bool(i % 2 == 0))], T + i);
        assert_eq!(poll(&mut e, T + i).sent.len(), 1);
    }
}

#[test]
fn a_huge_local_change_stays_below_the_hosts_rate_limit() {
    let mut e = engine();
    let all: Vec<_> = (0..10_000)
        .map(|n| ch(step(n), ParamValue::Bool(true)))
        .collect();
    e.local_changes(all, T);
    let first = poll(&mut e, T).sent.len();
    assert!(first <= 4_000);
    let mut total = first;
    let mut now = T;
    let mut polls = 0;
    while total < 10_000 {
        now = e.next_wakeup().unwrap();
        total += poll(&mut e, now).sent.len();
        polls += 1;
        assert!(total as u64 <= 4_000 + (now - T) * 3 / 2);
    }
    assert!(
        polls < 200 && now - T < 7_000,
        "{polls} polls, {} ms",
        now - T
    );
}

#[test]
fn long_names_never_make_a_frame_too_large() {
    let mut e = engine();
    let name = ParamValue::Text(Label::clean(&"𝄞".repeat(64)));
    let all = (0..1_000)
        .map(|channel| {
            ch(
                ParamKey::Channel {
                    channel,
                    param: ChannelParam::Name,
                },
                name.clone(),
            )
        })
        .collect();
    e.local_changes(all, T);
    let mut ops = 0;
    for a in e.poll(T) {
        if let SyncAction::Broadcast(batch) = a {
            ops += batch.len();
            let msg =
                mixerlink_proto::sync_msg::SyncMsg::Ops(mixerlink_proto::List::new(batch).unwrap());
            mixerlink_proto::codec::encode_frame(mixerlink_proto::codec::FrameKind::Sync, &msg)
                .unwrap();
        }
    }
    assert_eq!(ops, 1_000);
}

#[test]
fn viewer_edits_stay_local() {
    let mut e = engine();
    e.remote_ops(vec![op(BOB, 1, T, VOL, f(0.6))], T);
    poll(&mut e, T);
    e.set_permissions(false, true);
    e.local_changes(vec![ch(VOL, f(0.6)), ch(VOL, f(0.9))], T + 1);
    assert!(poll(&mut e, T + 1).sent.is_empty());
    assert_eq!(e.diverged(), 1);
    e.set_permissions(true, true);
    assert!(drain(&mut e, T + 2).0.sent.is_empty(), "not sent later");
    e.resolve_snapshot(true, T + 5_000);
    assert_eq!(values(&poll(&mut e, T + 5_000).written), [f(0.6)]);
    assert_eq!(e.diverged(), 0);
}

#[test]
fn losing_the_permission_drops_unsent_edits() {
    let mut e = engine();
    e.local_changes(vec![ch(VOL, f(0.9))], T);
    e.set_permissions(false, true);
    assert!(drain(&mut e, T).0.sent.is_empty());
    // An older stamp than the dropped edit still wins, because the room never saw ours.
    e.remote_ops(vec![op(BOB, 1, T - 500, VOL, f(0.2))], T + 1);
    assert_eq!(values(&poll(&mut e, T + 1).written), [f(0.2)]);
}

// ---- echoes -------------------------------------------------------------------------

#[test]
fn echoes_are_dropped_but_a_person_breaks_through() {
    let mut e = engine();
    e.remote_ops(vec![op(BOB, 1, T, VOL, f(0.80004))], T);
    let w = poll(&mut e, T).written;
    assert_eq!((w.len(), w[0].guard), (1, 9));
    e.local_changes(vec![ch(VOL, f(0.8))], T + 20);
    assert!(poll(&mut e, T + 20).sent.is_empty());
    e.local_changes(vec![ch(VOL, f(0.3))], T + 30);
    assert_eq!(poll(&mut e, T + 30).sent[0].value, f(0.3));
}

#[test]
fn late_echo_after_a_local_edit_is_repaired_without_network_traffic() {
    let mut e = engine();
    e.remote_ops(vec![op(BOB, 1, T, VOL, f(0.8))], T);
    poll(&mut e, T);
    // The user's report was already on its way when FL Studio carried out our write.
    e.local_changes(vec![ch(VOL, f(0.3))], T + 5);
    assert_eq!(poll(&mut e, T + 5).sent.len(), 1);
    e.local_changes(vec![ch(VOL, f(0.8))], T + 10);
    let (out, _) = drain(&mut e, T + 10);
    assert!(out.sent.is_empty());
    assert_eq!(values(&out.written), [f(0.3)]);
}

// ---- receiving ----------------------------------------------------------------------

#[test]
fn newest_stamp_wins_and_repeats_are_ignored() {
    let mut e = engine();
    let new = op(BOB, 1, T + 5, VOL, f(0.8));
    let old = op(EVE, 1, T + 4, VOL, f(0.2));
    assert_eq!(e.remote_ops(vec![new.clone(), old], T).len(), 2);
    assert!(e.remote_ops(vec![new], T).is_empty());
    assert_eq!(e.stats().duplicate, 1);
    assert_eq!(values(&poll(&mut e, T).written), [f(0.8)]);
}

#[test]
fn many_remote_steps_become_one_write() {
    let mut e = engine();
    let ops = (1..=100)
        .map(|i| op(BOB, i, T + i, VOL, f(i as f32 / 100.0)))
        .collect();
    e.remote_ops(ops, T);
    assert_eq!(values(&poll(&mut e, T).written), [f(1.0)]);
}

#[test]
fn a_fast_clock_does_not_win_forever() {
    let mut e = engine_with(true);
    e.load_baseline(vec![ch(VOL, f(0.5))]);
    let hour = 3_600_000;
    assert_eq!(
        e.remote_ops(vec![op(BOB, 1, T + hour, VOL, f(0.8))], T)
            .len(),
        1
    );
    poll(&mut e, T);
    e.local_changes(vec![ch(VOL, f(0.8)), ch(VOL, f(0.1))], T + 1);
    let sent = poll(&mut e, T + 1).sent;
    assert!(sent[0].hlc.wall_ms >= T + hour);
    // Other controls are not dragged an hour ahead.
    e.local_changes(vec![ch(MUTE, ParamValue::Bool(true))], T + 2);
    assert!(poll(&mut e, T + 2).sent[0].hlc.wall_ms <= T + 2 + MAX_PULL_MS);
}

#[test]
fn host_refuses_absurd_stamps_and_does_not_relay_them() {
    let mut e = engine_with(true);
    let absurd = op(EVE, 1, T + HOST_MAX_FUTURE_MS + 1_000, VOL, f(1.0));
    let pin = SyncOp {
        hlc: Hlc {
            wall_ms: T + HOST_MAX_FUTURE_MS,
            counter: u32::MAX,
        },
        ..op(EVE, 2, 0, MUTE, ParamValue::Bool(true))
    };
    assert_eq!(e.remote_ops(vec![absurd, pin.clone()], T), [pin]);
    assert_eq!(e.stats().future, 1);
    // Even the largest accepted stamp can be beaten a moment later.
    let mut next = op(
        BOB,
        1,
        T + HOST_MAX_FUTURE_MS + 1,
        MUTE,
        ParamValue::Bool(false),
    );
    next.hlc.counter = 0;
    assert_eq!(e.remote_ops(vec![next], T + 1).len(), 1);
    assert_eq!(e.snapshot()[0].value, ParamValue::Bool(false));
}

/// Lets `peer` add controls number `from..to` and returns how many were accepted.
fn fill(e: &mut SyncEngine, peer: PeerId, from: usize, to: usize) -> usize {
    let mut accepted = 0;
    for start in (from..to).step_by(1_000) {
        let ops = (start..to.min(start + 1_000))
            .map(|n| op(peer, n as u64 + 1, T, step(n), ParamValue::Bool(true)))
            .collect();
        accepted += e.remote_ops(ops, T).len();
    }
    accepted
}

#[test]
fn table_size_is_bounded() {
    let mut e = engine_with(true);
    let mut accepted = 0;
    for i in 0..9 {
        let from = i * MAX_KEYS_PER_PEER;
        let peer = PeerId([10 + i as u8; 16]);
        assert_eq!(e.is_nearly_full(), accepted >= MAX_KEYS / 10 * 9);
        accepted += fill(&mut e, peer, from, from + MAX_KEYS_PER_PEER);
    }
    assert_eq!(accepted, MAX_KEYS);
    assert_eq!(e.stats().full, MAX_KEYS_PER_PEER as u64);
}

#[test]
fn one_guest_cannot_fill_the_table() {
    let mut e = engine_with(true);
    e.load_baseline(vec![ch(VOL, f(0.5))]);
    assert_eq!(
        fill(&mut e, EVE, 0, MAX_KEYS_PER_PEER + 3_000),
        MAX_KEYS_PER_PEER
    );
    assert_eq!(e.stats().over_share, 3_000);
    let far = step(MAX_KEYS);
    let on = ParamValue::Bool(true);
    let again = op(EVE, 900_000, T + 1, step(0), ParamValue::Bool(false));
    let known = op(EVE, 900_001, T + 1, VOL, f(0.6));
    assert_eq!(
        e.remote_ops(vec![again, known], T).len(),
        2,
        "existing ones"
    );
    assert_eq!(
        e.remote_ops(vec![op(BOB, 1, T, far, on.clone())], T).len(),
        1
    );

    // A control our own project really has does not count.
    let next = step(MAX_KEYS + 1);
    e.learned(vec![ch(step(5), on.clone())], T);
    assert_eq!(
        e.remote_ops(vec![op(EVE, 900_002, T, next, on)], T).len(),
        1
    );
}

#[test]
fn a_guest_relays_on_the_hosts_count() {
    // Otherwise a guest could refuse what the host has accepted for everybody.
    let mut e = engine();
    let all = MAX_KEYS_PER_PEER + 1_000;
    assert_eq!(fill(&mut e, EVE, 0, all), all);
}

#[test]
fn forgetting_a_guest_resets_the_share_but_keeps_the_room_state() {
    let mut e = engine_with(true);
    fill(&mut e, EVE, 0, MAX_KEYS_PER_PEER);
    let before = e.snapshot();
    e.forget_origin(EVE);
    assert_eq!(e.snapshot(), before, "the others still have these values");
    let from = MAX_KEYS_PER_PEER;
    assert_eq!(fill(&mut e, EVE, from, from + 10), 10);
}

#[test]
fn lock_holds_back_and_unlock_catches_up() {
    let mut e = engine();
    e.set_lock(LockTarget::MixerTrack(1), true);
    e.remote_ops(vec![op(BOB, 1, T, VOL, f(0.8))], T);
    assert!(poll(&mut e, T).written.is_empty());
    e.remote_ops(vec![op(BOB, 2, T + 1, VOL, f(0.9))], T + 1);
    let (out, _) = drain(&mut e, T + 1);
    assert!(out.written.is_empty());
    assert_eq!(out.records.len(), 1);
    assert_eq!(out.records[0].outcome, EditOutcome::Locked);
    e.set_lock(LockTarget::MixerTrack(1), false);
    assert_eq!(values(&poll(&mut e, T + 9_000).written), [f(0.9)]);
}

#[test]
fn a_lock_right_after_an_unconfirmed_write_is_made_good_later() {
    let lock = LockTarget::MixerTrack(1);
    let mut e = engine();
    e.remote_ops(vec![op(BOB, 1, T, MUTE, ParamValue::Bool(true))], T);
    poll(&mut e, T);
    // The user flips it back before the script looks, then locks the track.
    e.set_lock(lock, true);
    assert!(drain(&mut e, T + 1).0.written.is_empty());
    e.set_lock(lock, false);
    let written = poll(&mut e, T + 5_000).written;
    assert_eq!(values(&written), [ParamValue::Bool(true)]);
}

#[test]
fn locks_cover_group_track_channel_and_plugins() {
    let on_track = ParamKey::Plugin {
        host: PluginHost::MixerSlot { track: 1, slot: 0 },
        param: 0,
    };
    let on_channel = ParamKey::Plugin {
        host: PluginHost::Channel(4),
        param: 0,
    };
    let cases = [
        (LockTarget::MixerTrack(1), on_track, true),
        (LockTarget::MixerTrack(2), on_track, false),
        (LockTarget::Channel(4), on_channel, true),
        (LockTarget::Channel(4), step(4 * 512), true),
        (LockTarget::Group(ParamGroup::Mixer), VOL, true),
        (LockTarget::Group(ParamGroup::Mixer), on_track, false),
    ];
    for (lock, key, blocked) in cases {
        let mut e = engine();
        e.set_lock(lock, true);
        let v = if key.is_continuous() {
            f(0.9)
        } else {
            ParamValue::Bool(true)
        };
        e.remote_ops(vec![op(BOB, 1, T, key, v)], T);
        assert_eq!(
            poll(&mut e, T).written.is_empty(),
            blocked,
            "{lock:?} {key:?}"
        );
    }
}

#[test]
fn local_edit_on_a_locked_control_is_sent_and_ends_the_catch_up() {
    let mut e = engine();
    e.set_lock(LockTarget::MixerTrack(1), true);
    e.remote_ops(vec![op(BOB, 1, T, VOL, f(0.8))], T);
    poll(&mut e, T);
    e.local_changes(vec![ch(VOL, f(0.2))], T + 1);
    assert_eq!(poll(&mut e, T + 1).sent.len(), 1);
    e.set_lock(LockTarget::MixerTrack(1), false);
    assert!(poll(&mut e, T + 2).written.is_empty());
}

#[test]
fn dry_run_and_inspector_only_show() {
    for inspector in [false, true] {
        let mut e = engine();
        if inspector {
            e.set_permissions(false, false);
        } else {
            e.set_dry_run(true);
        }
        e.remote_ops(vec![op(BOB, 1, T, VOL, f(0.8))], T);
        let (out, _) = drain(&mut e, T);
        assert!(out.written.is_empty());
        assert_eq!(out.records[0].outcome, EditOutcome::DryRun);
        assert_eq!(out.records[0].old, Some(f(0.5)));
        assert_eq!(e.undo_depth(), 0);
        if inspector {
            e.set_permissions(true, true);
        } else {
            e.set_dry_run(false);
        }
        assert_eq!(values(&poll(&mut e, T + 9_000).written), [f(0.8)]);
    }
}

#[test]
fn switched_off_group_is_silent_until_switched_on() {
    let mut e = engine();
    e.set_groups(BTreeSet::new());
    e.remote_ops(vec![op(BOB, 1, T, VOL, f(0.8))], T);
    let (out, _) = drain(&mut e, T);
    assert!(out.written.is_empty() && out.records.is_empty());
    e.set_groups(BTreeSet::from([ParamGroup::Mixer]));
    assert_eq!(values(&poll(&mut e, T + 1).written), [f(0.8)]);
}

// ---- pause --------------------------------------------------------------------------

#[test]
fn pause_holds_both_directions() {
    let mut e = engine();
    e.set_paused(true, T);
    e.local_changes(vec![ch(VOL, f(0.9))], T + 1);
    e.remote_ops(vec![op(BOB, 1, T + 2, MUTE, ParamValue::Bool(true))], T + 2);
    let (out, _) = drain(&mut e, T + 2);
    assert!(out.sent.is_empty() && out.written.is_empty());
    assert_eq!(e.next_wakeup(), None);
    e.set_paused(false, T + 60_000);
    let out = poll(&mut e, T + 60_000);
    assert_eq!(out.sent[0].value, f(0.9));
    assert_eq!(out.sent[0].hlc.wall_ms, T + 60_000, "fresh stamp");
    assert_eq!(out.written[0].key, MUTE);
}

#[test]
fn paused_edits_that_no_longer_differ_are_not_sent() {
    let mut e = engine();
    e.remote_ops(vec![op(BOB, 1, T, VOL, f(0.6))], T);
    poll(&mut e, T);
    e.set_paused(true, T + 1_000);
    e.local_changes(vec![ch(VOL, f(0.9))], T + 1_000);
    e.local_changes(vec![ch(VOL, f(0.6))], T + 1_100);
    e.set_paused(false, T + 2_000);
    assert!(drain(&mut e, T + 2_000).0.sent.is_empty());
}

#[test]
fn both_touched_during_pause_the_later_one_wins() {
    for (remote_at, local_wins) in [(T + 5, true), (T + 50, false)] {
        let mut e = engine();
        e.set_paused(true, T);
        e.local_changes(vec![ch(VOL, f(0.9))], T + 20);
        e.remote_ops(vec![op(BOB, 1, remote_at, VOL, f(0.1))], T + 60);
        e.set_paused(false, T + 1_000);
        let out = poll(&mut e, T + 1_000);
        assert_eq!(!out.sent.is_empty(), local_wins);
        assert_eq!(!out.written.is_empty(), !local_wins);
    }
}

// ---- baseline and snapshot ----------------------------------------------------------

#[test]
fn host_baseline_is_the_reference_and_any_edit_beats_it() {
    let mut host = engine_with(true);
    host.load_baseline(vec![ch(VOL, f(0.5))]);
    let s = host.snapshot();
    assert_eq!(
        s[0].hlc,
        Hlc {
            wall_ms: 1,
            counter: 0
        }
    );
    assert!(poll(&mut host, T).sent.is_empty());
    host.load_baseline(vec![ch(VOL, f(0.4))]);
    assert!(
        host.snapshot()[0].hlc > s[0].hlc,
        "a new project beats the old"
    );
    assert!(engine().snapshot().is_empty(), "joiners offer nothing");
}

#[test]
fn snapshot_waits_for_the_answer() {
    let mut e = engine();
    e.snapshot_begin();
    e.snapshot_chunk(
        vec![
            op(BOB, 9, 1, VOL, f(0.8)),
            op(BOB, 9, 1, MUTE, ParamValue::Bool(false)),
            op(BOB, 9, 1, vol(50), f(0.1)), // not in the local project
        ],
        T,
    );
    assert_eq!(e.snapshot_end(T), 1);
    assert!(poll(&mut e, T).written.is_empty());
    assert_eq!(e.next_wakeup(), None);
    e.resolve_snapshot(true, T);
    let out = poll(&mut e, T);
    assert_eq!(values(&out.written), [f(0.8)]);
    assert_eq!(e.diverged(), 0);
    // Undoing it is private.
    assert!(e.undo_last_remote_batch(T + 1));
    let out = poll(&mut e, T + 1);
    assert_eq!(values(&out.written), [f(0.5)]);
    assert!(out.sent.is_empty());
}

#[test]
fn keeping_local_values_still_follows_new_edits() {
    let mut e = engine();
    e.snapshot_begin();
    // A live edit overtakes the snapshot.
    e.remote_ops(vec![op(EVE, 5, T, MUTE, ParamValue::Bool(true))], T);
    e.snapshot_chunk(
        vec![
            op(BOB, 1, 1, VOL, f(0.8)),
            op(BOB, 1, 1, MUTE, ParamValue::Bool(false)),
        ],
        T,
    );
    assert_eq!(e.snapshot_end(T), 1);
    e.resolve_snapshot(false, T);
    let out = poll(&mut e, T);
    assert_eq!(out.written.len(), 1);
    assert_eq!(out.written[0].key, MUTE);
    assert_eq!(e.diverged(), 1);
    e.remote_ops(vec![op(BOB, 2, T + 1, VOL, f(0.7))], T + 1);
    assert_eq!(values(&poll(&mut e, T + 1).written), [f(0.7)]);
}

#[test]
fn equal_snapshot_resolves_itself() {
    let mut e = engine();
    e.snapshot_begin();
    e.snapshot_chunk(vec![op(BOB, 1, 1, VOL, f(0.5001))], T);
    assert_eq!(e.snapshot_end(T), 0);
    e.remote_ops(vec![op(BOB, 2, T, VOL, f(0.6))], T);
    assert_eq!(poll(&mut e, T).written.len(), 1);
}

#[test]
fn script_reconnect_asks_like_a_snapshot() {
    let mut e = engine();
    e.remote_ops(vec![op(BOB, 1, T, VOL, f(0.8))], T);
    poll(&mut e, T);
    let n = e.load_baseline(vec![ch(VOL, f(0.5)), ch(MUTE, ParamValue::Bool(false))]);
    assert_eq!(n, 1);
    assert!(poll(&mut e, T + 1).written.is_empty());
    e.resolve_snapshot(true, T + 2);
    assert_eq!(values(&poll(&mut e, T + 2).written), [f(0.8)]);
}

#[test]
fn numbering_continues_after_a_restart() {
    let mut e = engine();
    let high = T * 1_024 + 1_000_000;
    e.snapshot_begin();
    e.snapshot_chunk(vec![op(ME, high, T, VOL, f(0.5))], T);
    e.snapshot_end(T);
    e.local_changes(vec![ch(VOL, f(0.9))], T + 1);
    assert!(poll(&mut e, T + 1).sent[0].id.seq > high);
}

// ---- undo, refusals, activity -------------------------------------------------------

#[test]
fn undo_restores_and_shares() {
    let mut e = engine();
    e.remote_ops(vec![op(BOB, 1, T, VOL, f(0.8))], T);
    poll(&mut e, T);
    e.remote_ops(vec![op(BOB, 2, T + 100, VOL, f(0.9))], T + 100);
    e.remote_ops(
        vec![op(BOB, 3, T + 100, MUTE, ParamValue::Bool(true))],
        T + 100,
    );
    poll(&mut e, T + 100);
    assert_eq!(e.undo_depth(), 1);
    // The user changed mute since, so undo must not touch it.
    e.local_changes(
        vec![ch(VOL, f(0.9)), ch(MUTE, ParamValue::Bool(true))],
        T + 150,
    );
    e.local_changes(vec![ch(MUTE, ParamValue::Bool(false))], T + 200);
    poll(&mut e, T + 200);
    assert!(e.undo_last_remote_batch(T + 300));
    let out = poll(&mut e, T + 300);
    assert_eq!(values(&out.written), [f(0.5)]);
    assert_eq!(values_of(&out.sent), [f(0.5)]);
    e.local_changes(vec![ch(VOL, f(0.5))], T + 320);
    assert!(drain(&mut e, T + 320).0.sent.is_empty(), "echo of the undo");
    assert!(!e.undo_last_remote_batch(T + 400));
}
fn values_of(ops: &[SyncOp]) -> Vec<ParamValue> {
    ops.iter().map(|o| o.value.clone()).collect()
}

#[test]
fn undo_batches_split_by_silence_and_peer_and_are_bounded() {
    let mut e = engine();
    let mut go = |peer, i: u64, at: u64| {
        let v = f((i % 10) as f32 / 10.0);
        e.remote_ops(vec![op(peer, i, at, VOL, v)], at);
        poll(&mut e, at);
        e.undo_depth()
    };
    assert_eq!(go(BOB, 1, T), 1);
    assert_eq!(go(BOB, 2, T + 1_500), 1);
    assert_eq!(go(BOB, 3, T + 3_100), 2);
    assert_eq!(go(EVE, 4, T + 3_200), 3);
    for i in 5..100 {
        go(BOB, i, T + i * 2_000);
    }
    assert_eq!(e.undo_depth(), 50);
}

#[test]
fn refused_write_is_reported_and_forgotten() {
    let mut e = engine();
    e.remote_ops(vec![op(BOB, 1, T, VOL, f(0.8))], T);
    poll(&mut e, T);
    e.rejected(VOL, RejectReason::GuardMismatch, T + 5);
    assert_eq!(e.undo_depth(), 0);
    // No echo is expected any more: this is the user.
    e.local_changes(vec![ch(VOL, f(0.8))], T + 10);
    let (out, _) = drain(&mut e, T + 10);
    let refused: Vec<_> = out.records.iter().filter(|r| r.peer == Some(BOB)).collect();
    assert_eq!(refused.len(), 1);
    assert_eq!(refused[0].outcome, EditOutcome::Refused);
    assert_eq!(
        (refused[0].old.clone(), refused[0].new.clone()),
        (Some(f(0.5)), f(0.8))
    );
    e.rejected(VOL, RejectReason::Failed, T + 9_000);
    assert_eq!(e.next_wakeup(), None, "unexpected refusals are ignored");
}

#[test]
fn a_sweep_gives_one_record_per_second() {
    let mut e = engine();
    let mut records = Vec::new();
    for i in 1..=90_u64 {
        let at = T + i * 10;
        e.remote_ops(vec![op(BOB, i, at, VOL, f(i as f32 / 100.0))], at);
        records.extend(poll(&mut e, at).records);
    }
    records.extend(drain(&mut e, T + 900).0.records);
    assert_eq!(records.len(), 1);
    assert_eq!((&records[0].old, &records[0].new), (&Some(f(0.5)), &f(0.9)));
}

// ---- time ---------------------------------------------------------------------------

#[test]
fn a_backward_clock_jump_neither_freezes_nor_loses_edits() {
    let mut e = engine();
    e.local_changes(vec![ch(VOL, f(0.6))], T);
    let first = poll(&mut e, T).sent.remove(0);
    e.local_changes(vec![ch(VOL, f(0.7))], T + 10);
    poll(&mut e, T + 10);
    let back = T - 3_600_000;
    e.local_changes(vec![ch(VOL, f(0.8))], back);
    poll(&mut e, back);
    let due = e.next_wakeup().unwrap();
    assert!(due >= back && due <= back + 50);
    let second = poll(&mut e, due).sent.remove(0);
    assert_eq!(second.value, f(0.8));
    assert!(second.hlc > first.hlc && second.id.seq > first.id.seq);
}

#[test]
fn an_idle_engine_does_not_ask_to_be_woken() {
    let mut e = engine();
    assert_eq!(e.next_wakeup(), None);
    e.local_changes(vec![ch(VOL, f(0.6))], T);
    assert_eq!(e.next_wakeup(), Some(T));
    let (_, polls) = drain(&mut e, T);
    assert!(polls <= 2, "{polls}");
}

#[test]
fn a_write_nobody_confirms_is_repeated_once() {
    let mut e = engine();
    e.remote_ops(vec![op(BOB, 1, T, MUTE, ParamValue::Bool(true))], T);
    // The user flipped it back before the script looked, so no report ever comes.
    let (out, _) = drain(&mut e, T);
    assert_eq!(
        values(&out.written),
        [ParamValue::Bool(true), ParamValue::Bool(true)]
    );
    assert!(out.sent.is_empty());
}

#[test]
fn a_waiting_repeat_is_not_lost_to_an_equal_edit() {
    let on = ParamValue::Bool(true);
    let mut e = engine();
    e.remote_ops(vec![op(BOB, 1, T, MUTE, on.clone())], T);
    poll(&mut e, T);
    // Never confirmed. The repeat becomes due during a pause, then an equal edit arrives.
    e.set_paused(true, T + 10);
    drain(&mut e, T + 10);
    e.remote_ops(vec![op(EVE, 1, T + 900, MUTE, on.clone())], T + 900);
    e.set_paused(false, T + 1_000);
    assert_eq!(values(&poll(&mut e, T + 1_000).written), [on]);
}

#[test]
fn a_private_undo_is_not_overwritten_by_settling() {
    let mut e = engine();
    e.snapshot_begin();
    e.snapshot_chunk(vec![op(BOB, 1, 1, MUTE, ParamValue::Bool(true))], T);
    e.snapshot_end(T);
    e.resolve_snapshot(true, T);
    poll(&mut e, T);
    e.local_changes(vec![ch(MUTE, ParamValue::Bool(true))], T + 10);
    e.undo_last_remote_batch(T + 20);
    let (out, _) = drain(&mut e, T + 20);
    assert!(
        out.written
            .iter()
            .all(|c| c.value == ParamValue::Bool(false))
    );
    assert_eq!(e.diverged(), 1);
}

// ---- state seen late ----------------------------------------------------------------

const LATE: ParamKey = vol(9);
fn late(v: f32, guard: u32) -> Vec<Change> {
    vec![Change {
        key: LATE,
        guard,
        value: f(v),
    }]
}

#[test]
fn learned_state_is_never_sent_or_shown_as_an_edit() {
    for is_host in [false, true] {
        let mut e = engine_with(is_host);
        e.load_baseline(vec![ch(VOL, f(0.5))]);
        e.local_changes(vec![ch(VOL, f(0.6))], T);
        let mut state = late(0.3, 7);
        state.push(ch(LATE, f(f32::NAN)));
        state.push(ch(vol(999), f(0.1)));
        e.learned(state, T);
        let (out, _) = drain(&mut e, T);
        assert_eq!(values_of(&out.sent), [f(0.6)], "the pending edit survives");
        assert!(out.written.is_empty());
        assert!(out.records.iter().all(|r| r.key == VOL));
        assert_eq!(e.stats().invalid, 2);
        let in_snapshot = e.snapshot().into_iter().find(|o| o.key == LATE);
        assert_eq!(
            in_snapshot.map(|o| (o.hlc.wall_ms, o.hlc.counter)),
            is_host.then_some((1, 0))
        );
        // From now on it is an ordinary control.
        e.local_changes(vec![ch(LATE, f(0.4))], T + 5_000);
        let sent = drain(&mut e, T + 5_000).0;
        assert_eq!(values_of(&sent.sent), [f(0.4)]);
        assert_eq!(sent.records[0].old, Some(f(0.3)));
    }
}

#[test]
fn learned_again_on_the_host_beats_its_older_baseline() {
    let mut e = engine_with(true);
    e.load_baseline(vec![ch(LATE, f(0.5))]);
    let old = e.snapshot().remove(0);
    e.learned(late(0.2, 7), T);
    let new = e.snapshot().remove(0);
    assert!(new.hlc > old.hlc && new.value == f(0.2));
    e.load_baseline(vec![ch(LATE, f(0.1))]);
    assert!(e.snapshot()[0].hlc > new.hlc);
}

#[test]
fn a_live_edit_lands_when_the_control_appears() {
    for refused in [false, true] {
        let mut e = engine();
        e.remote_ops(vec![op(BOB, 1, T, LATE, f(0.8))], T);
        poll(&mut e, T);
        if refused {
            e.rejected(LATE, RejectReason::OutOfRange, T + 5);
        }
        drain(&mut e, T + 5);
        e.learned(late(0.3, 9), T + 9_000);
        assert_eq!(e.next_wakeup(), Some(T + 9_000));
        let (out, _) = drain(&mut e, T + 9_000);
        assert_eq!(out.written[0].value, f(0.8));
        assert!(out.sent.is_empty() && out.records.is_empty());
        assert!(e.undo_last_remote_batch(T + 20_000));
        assert_eq!(values(&poll(&mut e, T + 20_000).written), [f(0.3)]);
    }
}

#[test]
fn a_live_edit_for_something_else_at_that_place_is_not_written() {
    let key = guarded_keys()[0].0;
    for (guard, written) in [(1234, false), (9, true)] {
        let mut e = engine();
        e.remote_ops(vec![op(BOB, 1, T, key, f(0.8))], T);
        drain(&mut e, T);
        let state = Change {
            key,
            guard,
            value: f(0.3),
        };
        e.learned(vec![state], T + 9_000);
        let out = drain(&mut e, T + 9_000).0;
        assert_eq!(!out.written.is_empty(), written);
    }
}

#[test]
fn project_values_and_unaccepted_snapshots_never_overwrite_learned_state() {
    // (stamp of the room's value, the user's answer, is it written?)
    let cases = [
        (1, Some(true), false),
        (1, Some(false), false),
        (T, Some(true), true),
        (T, Some(false), false),
        (T, None, false),
    ];
    for (wall_ms, answer, written) in cases {
        let mut e = engine();
        e.snapshot_begin();
        e.snapshot_chunk(
            vec![
                op(BOB, 1, 1, VOL, f(0.9)),
                op(BOB, 1, wall_ms, LATE, f(0.8)),
            ],
            T,
        );
        assert_eq!(e.snapshot_end(T), 1);
        if let Some(apply) = answer {
            e.resolve_snapshot(apply, T);
        }
        drain(&mut e, T);
        e.learned(late(0.3, 9), T + 9_000);
        let out = drain(&mut e, T + 9_000).0;
        assert_eq!(!out.written.is_empty(), written, "{wall_ms} {answer:?}");
    }
}

#[test]
fn an_old_edit_does_not_land_in_a_newly_loaded_project() {
    let mut e = engine();
    e.remote_ops(vec![op(BOB, 1, T, LATE, f(0.8))], T);
    drain(&mut e, T);
    assert_eq!(e.load_baseline(vec![ch(VOL, f(0.5))]), 0);
    e.learned(late(0.3, 9), T + 9_000);
    assert!(drain(&mut e, T + 9_000).0.written.is_empty());
    assert_eq!(e.diverged(), 1);
}

#[test]
fn learned_state_respects_pause_locks_and_dry_run() {
    let lock = LockTarget::MixerTrack(9);
    for obstacle in 0..3 {
        let mut e = engine();
        e.remote_ops(vec![op(BOB, 1, T, LATE, f(0.8))], T);
        drain(&mut e, T);
        let now = T + 9_000;
        let set = |e: &mut SyncEngine, on| match obstacle {
            0 => e.set_paused(on, now),
            1 => e.set_lock(lock, on),
            _ => e.set_dry_run(on),
        };
        set(&mut e, true);
        e.learned(late(0.3, 9), now);
        let out = drain(&mut e, now).0;
        assert!(
            out.written.is_empty() && out.records.is_empty(),
            "{obstacle}"
        );
        set(&mut e, false);
        assert_eq!(values(&poll(&mut e, now).written), [f(0.8)], "{obstacle}");
    }
}

// ---- fingerprints -------------------------------------------------------------------

fn guarded_keys() -> [(ParamKey, ParamValue); 4] {
    let plugin = |host| ParamKey::Plugin { host, param: 0 };
    let volume = ParamKey::Channel {
        channel: 1,
        param: ChannelParam::Volume,
    };
    [
        (volume, f(0.9)),
        (step(1), ParamValue::Bool(true)),
        (plugin(PluginHost::Channel(1)), f(0.9)),
        (plugin(PluginHost::MixerSlot { track: 1, slot: 0 }), f(0.9)),
    ]
}

#[test]
fn edits_without_a_fingerprint_are_refused() {
    for is_host in [false, true] {
        for (key, value) in guarded_keys() {
            let mut e = engine_with(is_host);
            let bad = SyncOp {
                guard: 0,
                ..op(EVE, 1, T, key, value.clone())
            };
            assert!(e.remote_ops(vec![bad.clone()], T).is_empty(), "{key:?}");
            assert!(poll(&mut e, T).written.is_empty());
            e.snapshot_begin();
            e.snapshot_chunk(vec![bad], T);
            assert!(e.snapshot().is_empty(), "{key:?}");
            assert_eq!(e.stats().no_guard, 2);
        }
        // Mixer controls have no fingerprint.
        let plain = SyncOp {
            guard: 0,
            ..op(EVE, 1, T, VOL, f(0.9))
        };
        assert_eq!(engine_with(is_host).remote_ops(vec![plain], T).len(), 1);
    }
}

#[test]
fn we_never_offer_what_others_would_refuse() {
    for (key, value) in guarded_keys() {
        let bare = |value| Change {
            key,
            guard: 0,
            value,
        };
        let mut e = engine_with(true);
        let off = if key.is_continuous() {
            f(0.1)
        } else {
            ParamValue::Bool(false)
        };
        e.load_baseline(vec![bare(off.clone())]);
        e.learned(vec![bare(off)], T);
        e.local_changes(vec![bare(value)], T);
        assert!(drain(&mut e, T).0.sent.is_empty());
        assert!(e.snapshot().is_empty());
    }
}

// ---- recording ----------------------------------------------------------------------

const RECORD: ParamKey = ParamKey::Transport(TransportParam::Recording);
const ARM: ParamKey = ParamKey::Mixer {
    track: 1,
    param: MixerParam::Armed,
};
const ON: ParamValue = ParamValue::Bool(true);
const OFF: ParamValue = ParamValue::Bool(false);

fn recorder(record: ParamValue) -> SyncEngine {
    let mut e = engine_with(false);
    e.load_baseline(vec![ch(RECORD, record.clone()), ch(ARM, record)]);
    e
}

#[test]
fn others_cannot_start_a_recording_by_default() {
    for key in [RECORD, ARM] {
        let mut e = recorder(OFF);
        assert_eq!(e.remote_ops(vec![op(BOB, 1, T, key, ON)], T).len(), 1);
        let (out, _) = drain(&mut e, T);
        assert!(out.written.is_empty(), "{key:?}");
        assert_eq!(out.records[0].outcome, EditOutcome::Locked);
        assert_eq!(out.records[0].peer, Some(BOB));
        assert_eq!(e.snapshot()[0].value, ON, "the room still agrees");
    }
}

#[test]
fn others_can_always_stop_a_recording() {
    for key in [RECORD, ARM] {
        let mut e = recorder(ON);
        e.remote_ops(vec![op(BOB, 1, T, key, OFF)], T);
        assert_eq!(values(&poll(&mut e, T).written), [OFF]);
        assert!(!e.undo_last_remote_batch(T + 1), "undo must not restart it");
        let (out, _) = drain(&mut e, T + 1);
        assert!(out.sent.is_empty());
        assert!(out.written.iter().all(|c| c.value == OFF));
    }
}

#[test]
fn stop_is_written_even_if_we_believe_it_is_already_off() {
    // Once at once, while echoes may still arrive, and once long after.
    for (key, off_at) in [
        (RECORD, T + 150),
        (ARM, T + 150),
        (RECORD, T + 5_000),
        (ARM, T + 5_000),
    ] {
        let mut e = recorder(ON);
        e.remote_ops(vec![op(BOB, 1, T, key, OFF)], T);
        poll(&mut e, T);
        // The user switched it on again before the script looked, so nothing was reported.
        // Then somebody else switches it on (held back) and off.
        e.remote_ops(vec![op(BOB, 2, T + 100, key, ON)], T + 100);
        assert!(poll(&mut e, T + 100).written.is_empty());
        if off_at > T + 1_000 {
            assert!(drain(&mut e, T + 100).0.written.is_empty());
        }
        e.remote_ops(vec![op(BOB, 3, off_at, key, OFF)], off_at);
        assert_eq!(values(&poll(&mut e, off_at).written), [OFF], "{key:?}");
    }
}

#[test]
fn allowed_recording_starts_at_once_and_only_once() {
    for confirmed in [true, false] {
        let mut e = recorder(OFF);
        e.set_allow_recording(true);
        e.remote_ops(vec![op(BOB, 1, T, RECORD, ON)], T);
        assert_eq!(values(&poll(&mut e, T).written), [ON]);
        if confirmed {
            e.local_changes(vec![ch(RECORD, ON)], T + 10);
        }
        assert!(drain(&mut e, T + 10).0.written.is_empty(), "no repeat");
        e.remote_ops(vec![op(BOB, 2, T + 9_000, RECORD, OFF)], T + 9_000);
        assert_eq!(values(&poll(&mut e, T + 9_000).written), [OFF]);
    }
}

#[test]
fn allowing_later_arms_tracks_but_does_not_start_record() {
    let mut e = recorder(OFF);
    e.remote_ops(vec![op(BOB, 1, T, RECORD, ON), op(BOB, 2, T, ARM, ON)], T);
    drain(&mut e, T);
    e.set_allow_recording(true);
    let (out, _) = drain(&mut e, T + 9_000);
    assert!(!out.written.is_empty());
    assert!(out.written.iter().all(|c| c.key == ARM));
}

#[test]
fn record_never_starts_as_a_catch_up() {
    let group = LockTarget::Group(ParamGroup::Transport);
    for obstacle in 0..4 {
        let mut e = recorder(OFF);
        e.set_allow_recording(true);
        let set = |e: &mut SyncEngine, on: bool| match obstacle {
            0 => e.set_paused(on, T),
            1 => e.set_lock(group, on),
            2 => e.set_dry_run(on),
            _ => e.set_groups(if on {
                BTreeSet::new()
            } else {
                BTreeSet::from(ParamGroup::ALL)
            }),
        };
        set(&mut e, true);
        e.remote_ops(vec![op(BOB, 1, T, RECORD, ON)], T);
        drain(&mut e, T);
        set(&mut e, false);
        assert!(drain(&mut e, T).0.written.is_empty(), "{obstacle}");
    }
    // Pausing right after it arrived, before it was written.
    let mut e = recorder(OFF);
    e.set_allow_recording(true);
    e.remote_ops(vec![op(BOB, 1, T, RECORD, ON)], T);
    e.set_paused(true, T);
    e.set_paused(false, T + 60_000);
    assert!(drain(&mut e, T + 60_000).0.written.is_empty());
}

#[test]
fn snapshots_and_learned_state_do_not_start_a_recording() {
    for allow in [false, true] {
        let mut e = recorder(OFF);
        e.set_allow_recording(allow);
        e.snapshot_begin();
        e.snapshot_chunk(vec![op(BOB, 1, T, RECORD, ON), op(BOB, 2, T, ARM, ON)], T);
        assert_eq!(
            e.snapshot_end(T),
            usize::from(allow),
            "only the arming counts"
        );
        e.resolve_snapshot(true, T);
        let written = drain(&mut e, T).0.written;
        assert_eq!(!written.is_empty(), allow);
        assert!(written.iter().all(|c| c.key == ARM));

        let mut e = engine();
        e.set_allow_recording(allow);
        e.remote_ops(vec![op(BOB, 1, T, RECORD, ON), op(BOB, 2, T, ARM, ON)], T);
        drain(&mut e, T);
        e.learned(vec![ch(RECORD, OFF), ch(ARM, OFF)], T + 9_000);
        let written = drain(&mut e, T + 9_000).0.written;
        assert_eq!(!written.is_empty(), allow);
        assert!(written.iter().all(|c| c.key == ARM));
    }
}
