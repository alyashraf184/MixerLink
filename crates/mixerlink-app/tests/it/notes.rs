//! Live notes from a real keyboard to everybody else.

use crate::common::{Pc, QUIET};
use mixerlink_app::api::{AppCommand, KeyboardState};
use mixerlink_proto::control::Role;

const KEYS: &str = "Tiny Keys";

/// Somebody with a MIDI keyboard who also wants to hear the others.
fn player(name: &str) -> Pc {
    let pc = Pc::with_config(name, |c| {
        c.jam_enabled = true;
        c.keyboard = Some(KEYS.into());
    });
    pc.fl.plug_keyboard(KEYS);
    pc.wait("the keyboard", |s| s.keyboard.state == KeyboardState::Ready);
    pc
}

fn down(pc: &Pc, note: u8) {
    assert!(pc.fl.press_key(&[0x90, note, 100]));
}

fn up(pc: &Pc, note: u8) {
    assert!(pc.fl.press_key(&[0x80, note, 0]));
}

#[track_caller]
fn hears(pc: &Pc, notes: &[u8]) {
    pc.wait(&format!("the notes {notes:?}"), |_| {
        pc.fl.held_notes() == notes
    });
}

#[track_caller]
fn keeps_hearing(pc: &Pc, notes: &[u8]) {
    std::thread::sleep(QUIET);
    assert_eq!(pc.fl.held_notes(), notes);
}

#[test]
fn notes_travel_in_every_direction_and_end() {
    let (host, a, b) = (player("Hana"), player("Ari"), player("Bo"));
    host.open_room();
    a.join(&host, Role::CoOp);
    b.join(&host, Role::CoOp);
    for pc in [&host, &a, &b] {
        pc.wait_people(3);
    }
    for (from, note) in [(&host, 60), (&a, 62), (&b, 64)] {
        down(from, note);
        for pc in [&host, &a, &b] {
            hears(pc, &[note]);
        }
        up(from, note);
        for pc in [&host, &a, &b] {
            hears(pc, &[]);
        }
    }
}

#[test]
fn stopping_one_player_keeps_the_notes_of_the_others() {
    let (host, a, b) = (player("Hana"), player("Ari"), player("Bo"));
    host.open_room();
    a.join(&host, Role::CoOp);
    b.join(&host, Role::CoOp);
    for pc in [&host, &a, &b] {
        pc.wait_people(3);
    }
    down(&host, 60);
    down(&a, 60);
    down(&a, 62);
    down(&b, 64);
    for pc in [&host, &a, &b] {
        hears(pc, &[60, 62, 64]);
    }
    // Ari becomes a listener. The host still holds 60, Bo still holds 64.
    host.send(AppCommand::SetRole {
        peer: a.id(),
        role: Role::Follow,
    });
    hears(&host, &[60, 64]);
    hears(&b, &[60, 64]);
    // Ari may go on playing alone; nobody else hears it.
    a.wait("the new role", |s| s.my_role == Some(Role::Follow));
    down(&a, 70);
    hears(&a, &[60, 62, 64, 70]);
    keeps_hearing(&host, &[60, 64]);

    // An unplugged keyboard ends its notes everywhere.
    b.fl.unplug_keyboard();
    hears(&host, &[60]);
    hears(&b, &[60]);
    b.wait("the missing keyboard", |s| {
        s.keyboard.state == KeyboardState::Missing
    });
}

#[test]
fn pausing_and_leaving_end_my_notes_at_the_others() {
    let (host, guest) = (player("Hana"), player("Gus"));
    host.open_room();
    guest.join(&host, Role::CoOp);
    down(&guest, 60);
    hears(&host, &[60]);
    guest.send(AppCommand::SetPaused(true));
    hears(&host, &[]);
    guest.wait("the pause", |s| s.sync.paused);
    down(&guest, 61);
    hears(&guest, &[60, 61]);
    keeps_hearing(&host, &[]);

    guest.send(AppCommand::SetPaused(false));
    guest.wait("the end of the pause", |s| !s.sync.paused);
    down(&guest, 62);
    hears(&host, &[62]);
    guest.send(AppCommand::LeaveRoom);
    hears(&host, &[]);
}

#[test]
fn a_flood_of_knob_turns_does_not_cost_the_connection() {
    let (host, guest) = (player("Hana"), player("Gus"));
    host.open_room();
    guest.join(&host, Role::CoOp);
    // Far more than the 500 messages per second that a room allows.
    for i in 0..20_000_u32 {
        let value = u8::try_from(i % 128).unwrap();
        let knob = u8::try_from(i % 7).unwrap();
        assert!(guest.fl.press_key(&[0xB0, knob, value]));
        if i % 100 == 0 {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
    for _ in 0..500 {
        down(&guest, 60);
        up(&guest, 60);
    }
    std::thread::sleep(std::time::Duration::from_millis(1_100));
    down(&guest, 72);
    hears(&host, &[72]);
    assert_eq!(host.now().peers.len(), 2);
}

#[test]
fn choosing_a_keyboard_and_hearing_it() {
    let pc = Pc::new("Kim");
    pc.fl.plug_keyboard(KEYS);
    // It is offered, but not opened without being asked for.
    let s = pc.wait("the list", |s| s.keyboard.found == [KEYS]);
    assert_eq!(s.keyboard.state, KeyboardState::Off);
    assert!(!pc.fl.press_key(&[0x90, 60, 100]));

    let mut config = s.config.clone();
    config.keyboard = Some(KEYS.into());
    pc.send(AppCommand::SaveConfig(Box::new(config.clone())));
    pc.wait("the keyboard", |s| s.keyboard.state == KeyboardState::Ready);
    down(&pc, 60);
    hears(&pc, &[60]);
    // Switching the local sound off also ends what sounds now.
    config.keyboard_plays_here = false;
    pc.send(AppCommand::SaveConfig(Box::new(config)));
    hears(&pc, &[]);
    down(&pc, 61);
    keeps_hearing(&pc, &[]);
}

#[test]
fn a_keyboard_in_use_is_explained() {
    let pc = Pc::with_config("Kim", |c| c.keyboard = Some(KEYS.into()));
    pc.fl.set_keyboard_busy(true);
    pc.fl.plug_keyboard(KEYS);
    pc.wait_notice("uses your MIDI keyboard");
    pc.fl.set_keyboard_busy(false);
    pc.wait("the keyboard", |s| s.keyboard.state == KeyboardState::Ready);
}
