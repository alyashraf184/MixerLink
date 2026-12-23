//! The link task against the pretend FL Studio.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use mixerlink_fl_bridge::fake::{FakeFl, FakeProject};
use mixerlink_fl_bridge::{Bridge, BridgeEvent, LinkState, Timing, groups_to_bits};
use mixerlink_proto::bridge::{Change, RejectReason};
use mixerlink_proto::daw::*;
use std::collections::BTreeSet;
use std::time::Duration;
use tokio::sync::mpsc::Receiver;
use tokio::time::timeout;

const LIMIT: Duration = Duration::from_secs(10);

fn fast() -> Timing {
    let ms = Duration::from_millis;
    Timing {
        hello_every: ms(40),
        ping_every: ms(40),
        pong_limit: ms(300),
        retry_min: ms(20),
        retry_max: ms(60),
        port_check_every: ms(50),
        reopen_after: ms(1500),
        state_limit: ms(300),
    }
}

fn start(fl: &FakeFl) -> (Bridge, Receiver<BridgeEvent>) {
    Bridge::start_with(fl.ports(), "test", fast())
}

fn volume(track: u16) -> ParamKey {
    ParamKey::Mixer {
        track,
        param: MixerParam::Volume,
    }
}

fn set(key: ParamKey, v: f32) -> Vec<Change> {
    vec![Change {
        key,
        guard: 0,
        value: ParamValue::Float(v),
    }]
}

/// Skips events until one matches.
async fn wait<T>(
    events: &mut Receiver<BridgeEvent>,
    mut pick: impl FnMut(BridgeEvent) -> Option<T>,
) -> T {
    timeout(LIMIT, async {
        loop {
            if let Some(found) = pick(events.recv().await.expect("link ended")) {
                return found;
            }
        }
    })
    .await
    .expect("event did not arrive")
}

async fn wait_state(events: &mut Receiver<BridgeEvent>, state: LinkState) {
    wait(events, |e| (e == BridgeEvent::Link(state)).then_some(())).await;
}

async fn baseline(events: &mut Receiver<BridgeEvent>) -> Vec<Change> {
    wait(events, |e| match e {
        BridgeEvent::Baseline(changes) => Some(changes),
        _ => None,
    })
    .await
}

async fn until(mut done: impl FnMut() -> bool) {
    timeout(LIMIT, async {
        while !done() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("condition was never met");
}

#[tokio::test]
async fn connects_and_reads_everything() {
    let fl = FakeFl::default();
    let (bridge, mut events) = start(&fl);
    assert_eq!(
        events.recv().await,
        Some(BridgeEvent::Link(LinkState::WaitingForScript))
    );
    assert_eq!(
        events.recv().await,
        Some(BridgeEvent::Link(LinkState::Connected))
    );
    let caps = events.recv().await.unwrap();
    assert!(matches!(caps, BridgeEvent::Capabilities(c) if c.api_version == 38));
    let state = baseline(&mut events).await;
    let knobs = fl
        .project()
        .values
        .keys()
        .filter(|k| matches!(k, ParamKey::Plugin { .. }))
        .count();
    assert_eq!(state.len(), fl.project().values.len() - knobs);
    assert!(bridge.ping().await.is_some());
    let c = bridge.counters();
    assert_eq!((c.connects, c.bad_frames, c.lost_messages), (1, 0, 0));
    assert!(c.last_rtt.is_some());
    bridge.stop().await;
}

#[tokio::test]
async fn edits_travel_both_ways() {
    let fl = FakeFl::default();
    let (bridge, mut events) = start(&fl);
    baseline(&mut events).await;
    assert!(fl.user_edit(volume(2), ParamValue::Float(0.25)));
    let changed = wait(&mut events, |e| match e {
        BridgeEvent::Changed(c) => Some(c),
        _ => None,
    })
    .await;
    assert_eq!(changed, set(volume(2), 0.25));

    bridge.set(set(volume(3), 0.123_456)).await;
    // The echo comes back rounded.
    let echo = wait(&mut events, |e| match e {
        BridgeEvent::Changed(c) => Some(c),
        _ => None,
    })
    .await;
    assert_ne!(echo, set(volume(3), 0.123_456));
    assert!(
        volume(3).same_value(&echo[0].value, &ParamValue::Float(0.123_456)),
        "{echo:?}"
    );
    bridge.hint("hello").await;
    until(|| fl.hints() == ["hello"]).await;
    bridge.stop().await;
}

#[tokio::test]
async fn refused_edits_are_reported() {
    let fl = FakeFl::default();
    let (bridge, mut events) = start(&fl);
    baseline(&mut events).await;
    let channel = ParamKey::Channel {
        channel: 4,
        param: ChannelParam::Volume,
    };
    let mut wrong_plugin = set(channel, 0.1);
    wrong_plugin[0].guard = fl.guard(&channel) ^ 1;
    let cases = [
        (wrong_plugin, RejectReason::GuardMismatch),
        (set(volume(100), 0.1), RejectReason::OutOfRange),
        (set(volume(500), 0.1), RejectReason::OutOfRange),
        (set(volume(1), f32::NAN), RejectReason::Failed),
    ];
    for (change, expected) in cases {
        let wanted = change[0].key;
        bridge.set(change).await;
        let got = wait(&mut events, |e| match e {
            BridgeEvent::Rejected { key, reason } => Some((key, reason)),
            _ => None,
        })
        .await;
        assert_eq!(got, (wanted, expected));
    }
    bridge.stop().await;
}

/// SA-10: guard 0 must not mean "do not check".
#[tokio::test]
async fn a_missing_guard_is_refused() {
    let fl = FakeFl::default();
    let (bridge, mut events) = start(&fl);
    let state = baseline(&mut events).await;
    let has_guard = |k: &ParamKey| matches!(k, ParamKey::Channel { .. } | ParamKey::Step { .. });
    assert!(state.iter().any(|c| has_guard(&c.key)));
    assert!(state.iter().all(|c| (c.guard != 0) == has_guard(&c.key)));
    // Channel 0 is a sampler without a plugin, channel 4 holds one.
    let keys = [
        ParamKey::Channel {
            channel: 0,
            param: ChannelParam::Volume,
        },
        ParamKey::Plugin {
            host: PluginHost::Channel(4),
            param: 0,
        },
    ];
    for key in keys {
        let before = fl.value(&key);
        bridge.set(set(key, 0.1)).await;
        let got = wait(&mut events, |e| match e {
            BridgeEvent::Rejected { key, reason } => Some((key, reason)),
            BridgeEvent::Changed(_) => panic!("the edit was made"),
            _ => None,
        })
        .await;
        assert_eq!(got, (key, RejectReason::GuardMismatch));
        assert_eq!(fl.value(&key), before);
        let mut honest = set(key, 0.1);
        honest[0].guard = fl.guard(&key);
        bridge.set(honest).await;
        wait(&mut events, |e| {
            matches!(e, BridgeEvent::Changed(_)).then_some(())
        })
        .await;
    }
    bridge.stop().await;
}

/// SA-11: a lost or forbidden "note off" must not leave a note sounding.
#[tokio::test]
async fn every_note_ends_by_itself() {
    let fl = FakeFl::default();
    fl.set_longest_note(Duration::from_millis(400));
    let (bridge, mut events) = start(&fl);
    baseline(&mut events).await;
    let note = JamEvent::NoteOn {
        note: 60,
        velocity: 100,
    };
    let started = std::time::Instant::now();
    bridge.jam(note).await;
    until(|| fl.held_notes() == [60]).await;
    // Playing the same note again must not buy it more time.
    while started.elapsed() < Duration::from_millis(300) {
        tokio::time::sleep(Duration::from_millis(50)).await;
        bridge.jam(note).await;
    }
    until(|| fl.held_notes().is_empty()).await;
    assert!(started.elapsed() < Duration::from_millis(650));
    bridge.stop().await;
}

#[tokio::test]
async fn a_flood_is_thinned_out_and_ends_right() {
    let fl = FakeFl::default();
    let (bridge, mut events) = start(&fl);
    baseline(&mut events).await;
    for i in 0..5000u16 {
        bridge.set(set(volume(i % 8), f32::from(i) / 5000.0)).await;
    }
    let last = |t: u16| ParamValue::Float(f32::from(4992 + t) / 5000.0);
    until(|| (0..8).all(|t| volume(t).same_value(&fl.value(&volume(t)).unwrap(), &last(t)))).await;
    assert!(bridge.counters().replaced_sets > 1000);
    assert!(fl.applied() < 4000);
    bridge.stop().await;
}

#[tokio::test]
async fn ports_come_and_go() {
    let fl = FakeFl::default();
    fl.set_ports_exist(false);
    let (bridge, mut events) = start(&fl);
    wait_state(&mut events, LinkState::PortsMissing).await;
    assert_eq!(bridge.ping().await, None);
    fl.set_ports_busy(true);
    fl.set_ports_exist(true);
    wait_state(&mut events, LinkState::PortsBusy).await;
    fl.set_ports_busy(false);
    wait_state(&mut events, LinkState::Connected).await;
    fl.set_ports_exist(false);
    wait_state(&mut events, LinkState::PortsMissing).await;
    fl.set_ports_exist(true);
    wait_state(&mut events, LinkState::Connected).await;
    baseline(&mut events).await;
    bridge.reconnect();
    baseline(&mut events).await;
    bridge.stop().await;
}

#[tokio::test]
async fn a_silent_script_is_noticed_and_found_again() {
    let fl = FakeFl::default();
    let (bridge, mut events) = start(&fl);
    baseline(&mut events).await;
    fl.set_script_running(false);
    wait_state(&mut events, LinkState::WaitingForScript).await;
    bridge.set(set(volume(1), 0.1)).await;
    until(|| bridge.counters().dropped_commands == 1).await;
    fl.set_script_running(true);
    wait_state(&mut events, LinkState::Connected).await;
    baseline(&mut events).await;

    // FL Studio shows a dialog for a while, then answers everything at once.
    fl.set_stalled(true);
    wait_state(&mut events, LinkState::WaitingForScript).await;
    fl.set_stalled(false);
    wait_state(&mut events, LinkState::Connected).await;
    baseline(&mut events).await;
    bridge.stop().await;
}

#[tokio::test]
async fn lost_and_damaged_frames_do_not_hurt() {
    let fl = FakeFl::default();
    let (bridge, mut events) = start(&fl);
    let full = baseline(&mut events).await.len();
    for damage in [FakeFl::drop_frames, FakeFl::corrupt_frames] {
        for skip in 0..12 {
            damage(&fl, skip, 2);
            bridge.request_state().await;
            assert_eq!(baseline(&mut events).await.len(), full);
        }
    }
    let c = bridge.counters();
    assert!(c.bad_frames + c.lost_messages > 0);
    bridge.stop().await;
}

#[tokio::test]
async fn opening_a_project_brings_a_new_baseline() {
    let fl = FakeFl::default();
    let (bridge, mut events) = start(&fl);
    baseline(&mut events).await;
    let mut project = FakeProject::default();
    let tempo = ParamKey::Transport(TransportParam::Tempo);
    project.values.insert(tempo, ParamValue::Float(90.0));
    fl.load_project(project);
    wait(&mut events, |e| {
        assert!(!matches!(e, BridgeEvent::Changed(_)));
        (e == BridgeEvent::ProjectLoaded).then_some(())
    })
    .await;
    let state = baseline(&mut events).await;
    assert!(
        state
            .iter()
            .any(|c| c.key == tempo && c.value == ParamValue::Float(90.0))
    );
    bridge.stop().await;
}

#[tokio::test]
async fn a_newly_opened_pattern_is_state_not_an_edit() {
    let step = |step| ParamKey::Step {
        pattern: 2,
        channel: 0,
        step,
    };
    let mut project = FakeProject::default();
    for n in 0..16 {
        project.values.insert(step(n), ParamValue::Bool(n == 3));
    }
    let fl = FakeFl::new(project);
    let (bridge, mut events) = start(&fl);
    let state = baseline(&mut events).await;
    assert!(!state.iter().any(|c| c.key == step(3)));
    fl.open_pattern(2);
    let learned = wait(&mut events, |e| match e {
        BridgeEvent::Learned(c) => Some(c),
        BridgeEvent::Changed(_) | BridgeEvent::Baseline(_) => panic!("not an edit"),
        _ => None,
    })
    .await;
    assert_eq!(learned.len(), 16);
    // Known by now, so nothing is reported when it is opened again.
    fl.open_pattern(1);
    fl.open_pattern(2);
    assert!(fl.user_edit(step(4), ParamValue::Bool(true)));
    let changed = wait(&mut events, |e| match e {
        BridgeEvent::Changed(c) => Some(c),
        BridgeEvent::Learned(_) => panic!("already known"),
        _ => None,
    })
    .await;
    assert_eq!(changed[0].key, step(4));
    bridge.stop().await;
}

#[tokio::test]
async fn groups_are_remembered() {
    let fl = FakeFl::default();
    fl.set_script_running(false);
    let (bridge, mut events) = start(&fl);
    let groups = BTreeSet::from([ParamGroup::Mixer]);
    assert_eq!(groups_to_bits(&groups), 2);
    bridge.configure(&groups).await;
    fl.set_script_running(true);
    let state = baseline(&mut events).await;
    assert!(state.iter().all(|c| c.key.group() == ParamGroup::Mixer));
    assert!(!state.is_empty());
    bridge.stop().await;
}

#[tokio::test]
async fn stopping_releases_live_notes() {
    let fl = FakeFl::default();
    let (bridge, mut events) = start(&fl);
    baseline(&mut events).await;
    bridge
        .jam(JamEvent::NoteOn {
            note: 60,
            velocity: 100,
        })
        .await;
    until(|| fl.held_notes() == [60]).await;
    bridge.stop().await;
    until(|| fl.held_notes().is_empty()).await;
    // The task is over: no more events.
    timeout(LIMIT, async { while events.recv().await.is_some() {} })
        .await
        .unwrap();
}

#[tokio::test]
async fn a_slow_app_loses_no_final_value() {
    let fl = FakeFl::default();
    let (bridge, mut events) = start(&fl);
    baseline(&mut events).await;
    for i in 0..20_000u16 {
        fl.user_edit(
            volume(i % 9),
            ParamValue::Float(f32::from(i % 1000) / 1000.0),
        );
        if i % 500 == 0 {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    }
    fl.user_edit(volume(0), ParamValue::Float(0.777));
    wait(&mut events, |e| match e {
        BridgeEvent::Changed(c) => c
            .iter()
            .any(|c| {
                c.key == volume(0) && volume(0).same_value(&c.value, &ParamValue::Float(0.777))
            })
            .then_some(()),
        _ => None,
    })
    .await;
    assert_eq!(bridge.counters().dropped_events, 0);
    bridge.stop().await;
}
