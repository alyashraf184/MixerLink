use crate::common::{PAN, Pc, QUIET, VOLUME, float};
use mixerlink_app::api::{ActivityKind, AppCommand, EditOutcome, LockTarget};
use mixerlink_crypto::DeviceIdentity;
use mixerlink_net::{JoinConfig, NetEvent, NetLimits, Target};
use mixerlink_proto::control::{DisplayName, Role};
use mixerlink_proto::daw::{JamEvent, ParamValue};
use mixerlink_proto::invite::RoomCode;
use mixerlink_proto::sync_msg::SyncMsg;
use std::sync::Arc;

#[test]
fn a_fader_move_reaches_everybody_once() {
    let (host, a, b) = (Pc::new("Hana"), Pc::new("Ari"), Pc::new("Bo"));
    host.open_room();
    a.join(&host, Role::CoOp);
    b.join(&host, Role::CoOp);
    a.wait("everybody", |s| s.peers.len() == 3);

    a.fl.user_edit(VOLUME, float(0.5));
    host.wait_value(VOLUME, &float(0.5));
    b.wait_value(VOLUME, &float(0.5));
    b.wait("the edit in the list", |s| {
        s.activity.iter().any(|item| {
            item.peer == a.now().me
                && matches!(&item.kind, ActivityKind::Edit { new, outcome, .. }
                    if new == "50 %" && *outcome == EditOutcome::Applied)
        })
    });

    // Every fake FL Studio reports what was written to it. Nobody may send that on.
    let sent = || [&host, &a, &b].map(|pc| pc.now().sync.ops_out);
    std::thread::sleep(QUIET);
    assert_eq!(sent(), [0, 1, 0]);
    assert_eq!(b.fl.applied(), 1);

    b.fl.user_edit(VOLUME, float(0.25));
    a.wait_value(VOLUME, &float(0.25));
    host.wait_value(VOLUME, &float(0.25));
}

#[test]
fn a_late_guest_decides_about_the_differences() {
    let (host, yes, no) = (Pc::new("Hana"), Pc::new("Yes"), Pc::new("No"));
    host.open_room();
    host.fl.user_edit(VOLUME, float(0.5));
    host.wait("the edit", |s| s.sync.ops_out == 1);

    for guest in [&yes, &no] {
        guest.join(&host, Role::CoOp);
        guest.wait("the question", |s| s.sync.pending_snapshot == Some(1));
        guest.stays(VOLUME, &float(0.8));
    }
    yes.send(AppCommand::ResolveSnapshot { apply: true });
    yes.wait_value(VOLUME, &float(0.5));
    no.send(AppCommand::ResolveSnapshot { apply: false });
    no.wait("the answer", |s| s.sync.pending_snapshot.is_none());
    no.stays(VOLUME, &float(0.8));

    // New edits arrive in both cases.
    host.fl.user_edit(PAN, float(-0.5));
    yes.wait_value(PAN, &float(-0.5));
    no.wait_value(PAN, &float(-0.5));
}

#[test]
fn undoing_a_takeover_stays_here_and_can_be_taken_back() {
    let (host, guest) = (Pc::new("Hana"), Pc::new("Gus"));
    host.open_room();
    host.fl.user_edit(VOLUME, float(0.5));
    host.wait("the edit", |s| s.sync.ops_out == 1);
    guest.join(&host, Role::CoOp);
    guest.wait("the question", |s| s.sync.pending_snapshot == Some(1));
    guest.send(AppCommand::ResolveSnapshot { apply: true });
    guest.wait_value(VOLUME, &float(0.5));

    guest.send(AppCommand::UndoLastRemoteBatch);
    guest.wait_value(VOLUME, &float(0.8));
    guest.wait("the question again", |s| s.sync.pending_snapshot == Some(1));
    host.stays(VOLUME, &float(0.5));
    assert_eq!(guest.now().sync.ops_out, 0);

    guest.send(AppCommand::ResolveSnapshot { apply: true });
    guest.wait_value(VOLUME, &float(0.5));
}

#[test]
fn opening_another_project_pauses_and_is_not_sent() {
    let (host, guest) = (Pc::new("Hana"), Pc::new("Gus"));
    host.open_room();
    guest.join(&host, Role::CoOp);

    let mut other = guest.fl.project();
    other.values.insert(VOLUME, float(0.1));
    guest.fl.load_project(other);
    guest.wait_notice("Another project was opened");
    let s = guest.wait("the pause", |s| s.sync.paused);
    assert_eq!(s.sync.ops_out, 0);
    host.wait("the guest's status", |s| {
        s.peers.iter().any(|p| !p.is_me && p.status.paused)
    });
    host.stays(VOLUME, &float(0.8));

    // Edits of others wait while paused.
    host.fl.user_edit(PAN, float(0.5));
    guest.wait("the edit", |s| s.sync.ops_in == 1);
    guest.stays(PAN, &float(0.0));
    guest.send(AppCommand::SetPaused(false));
    // The new project has another volume, so nothing is written before the user decides.
    guest.wait("the question", |s| s.sync.pending_snapshot.is_some());
    guest.stays(PAN, &float(0.0));
    guest.send(AppCommand::ResolveSnapshot { apply: false });
    guest.wait_value(PAN, &float(0.5));
    guest.stays(VOLUME, &float(0.1));
    assert_eq!(guest.now().sync.ops_out, 0);
}

#[test]
fn roles_decide_who_sends_and_who_receives() {
    let (host, follow, look) = (Pc::new("Hana"), Pc::new("Fay"), Pc::new("Ivy"));
    host.open_room();
    follow.join(&host, Role::Follow);
    look.join(&host, Role::Inspector);

    host.fl.user_edit(VOLUME, float(0.5));
    follow.wait_value(VOLUME, &float(0.5));
    look.wait("the edit", |s| s.sync.ops_in == 1);
    look.stays(VOLUME, &float(0.8));

    follow.fl.user_edit(PAN, float(1.0));
    look.fl.user_edit(PAN, float(1.0));
    host.stays(PAN, &float(0.0));
    assert_eq!(follow.now().sync.ops_out + look.now().sync.ops_out, 0);

    // A new role counts at once. The former Inspector is asked before anything is written.
    host.send(AppCommand::SetRole {
        peer: look.id(),
        role: Role::CoOp,
    });
    look.wait("the new role", |s| s.my_role == Some(Role::CoOp));
    look.wait("the question", |s| s.sync.pending_snapshot.is_some());
    look.send(AppCommand::ResolveSnapshot { apply: true });
    look.wait_value(VOLUME, &float(0.5));
    look.fl.user_edit(PAN, float(-1.0));
    host.wait_value(PAN, &float(-1.0));
}

#[test]
fn undo_lock_and_dry_run() {
    let (host, guest) = (Pc::new("Hana"), Pc::new("Gus"));
    host.open_room();
    guest.join(&host, Role::CoOp);

    host.fl.user_edit(VOLUME, float(0.5));
    guest.wait_value(VOLUME, &float(0.5));
    guest.wait("something to undo", |s| s.sync.undo_depth == 1);
    guest.send(AppCommand::UndoLastRemoteBatch);
    guest.wait_value(VOLUME, &float(0.8));
    host.wait_value(VOLUME, &float(0.8));

    let lock = |locked| AppCommand::SetLock {
        target: LockTarget::MixerTrack(3),
        locked,
    };
    guest.send(lock(true));
    guest.wait("the lock", |s| s.sync.locks.len() == 1);
    host.fl.user_edit(VOLUME, float(0.4));
    guest.wait("the refused edit", |s| {
        s.activity.iter().any(|a| {
            matches!(&a.kind, ActivityKind::Edit { outcome, .. } if *outcome == EditOutcome::Locked)
        })
    });
    guest.stays(VOLUME, &float(0.8));
    guest.send(lock(false));
    guest.wait_value(VOLUME, &float(0.4));

    guest.send(AppCommand::SetDryRun(true));
    host.wait("the guest's status", |s| {
        s.peers.iter().any(|p| !p.is_me && p.status.dry_run)
    });
    host.fl.user_edit(VOLUME, float(0.3));
    guest.wait("the shown edit", |s| {
        s.activity.iter().any(|a| {
            matches!(&a.kind, ActivityKind::Edit { outcome, .. } if *outcome == EditOutcome::DryRun)
        })
    });
    guest.stays(VOLUME, &float(0.4));
}

#[test]
fn live_notes_are_played_passed_on_and_ended() {
    let jam = |name| Pc::with_config(name, |c| c.jam_enabled = true);
    let (host, guest, quiet) = (jam("Hana"), jam("Gus"), Pc::new("Quinn"));
    host.open_room();
    guest.join(&host, Role::CoOp);
    quiet.join(&host, Role::CoOp);

    // A bare network guest, so that the notes are exactly these.
    let config = JoinConfig {
        addrs: vec![host.addr()],
        code: RoomCode::parse(&host.code()).unwrap(),
        identity: Arc::new(DeviceIdentity::generate().unwrap().0),
        display_name: DisplayName::clean("Keys"),
        expect: None,
        limits: NetLimits::default(),
    };
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (room, mut events) = runtime.block_on(mixerlink_net::join(config)).unwrap();
    host.approve_next(Role::CoOp, false);
    runtime.block_on(async {
        while !matches!(events.recv().await.unwrap(), NetEvent::Joined { .. }) {}
    });
    for pc in [&host, &guest] {
        pc.wait_people(4);
    }
    runtime.block_on(async {
        let event = JamEvent::NoteOn {
            note: 60,
            velocity: 100,
        };
        let origin = room.me().unwrap();
        let msg = SyncMsg::Jam { origin, event };
        room.send_sync(Target::Host, msg).await.unwrap();
    });
    for pc in [&host, &guest] {
        pc.wait("the note", |_| pc.fl.held_notes() == [60]);
    }
    assert!(quiet.fl.held_notes().is_empty());

    // Pausing ends it here; the player leaving ends it at the host.
    guest.send(AppCommand::SetPaused(true));
    guest.wait("silence", |_| guest.fl.held_notes().is_empty());
    runtime.block_on(room.close());
    host.wait("silence", |_| host.fl.held_notes().is_empty());
}

#[test]
fn state_seen_later_is_not_an_edit() {
    let (host, guest) = (Pc::new("Hana"), Pc::new("Gus"));
    host.open_room();
    guest.join(&host, Role::CoOp);
    guest.fl.open_pattern(2);
    guest.fl.user_edit(VOLUME, float(0.5));
    host.wait_value(VOLUME, &float(0.5));
    std::thread::sleep(QUIET);
    assert_eq!(guest.now().sync.ops_out, 1);
}

#[test]
fn losing_fl_studio_does_not_end_the_room() {
    let (host, guest) = (Pc::new("Hana"), Pc::new("Gus"));
    host.open_room();
    guest.join(&host, Role::CoOp);
    guest.fl.set_ports_exist(false);
    host.wait("no FL Studio", |s| {
        s.peers
            .iter()
            .any(|p| !p.is_me && !p.status.bridge_connected)
    });
    host.fl.user_edit(VOLUME, float(0.5));
    guest.wait("the edit", |s| s.sync.ops_in == 1);
    guest.fl.set_ports_exist(true);
    // The project comes back with its old value, so the user decides.
    guest.wait("the question", |s| s.sync.pending_snapshot == Some(1));
    guest.send(AppCommand::ResolveSnapshot { apply: true });
    guest.wait_value(VOLUME, &float(0.5));
    assert_eq!(host.fl.value(&VOLUME), Some(ParamValue::Float(0.5)));
}
