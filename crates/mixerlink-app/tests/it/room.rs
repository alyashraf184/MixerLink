use crate::common::{PAN, Pc, QUIET, VOLUME, float};
use mixerlink_app::api::{ActivityKind, AppCommand, Phase};
use mixerlink_app::{AppError, Engine};
use mixerlink_proto::control::{Note, Role};
use std::net::{SocketAddr, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

#[test]
fn a_wrong_code_is_explained() {
    let (host, guest) = (Pc::new("Hana"), Pc::new("Gus"));
    host.open_room();
    guest.send(AppCommand::JoinAddress {
        addr: host.addr(),
        code: "0000-0000-0000".into(),
    });
    guest.wait_notice("The room code is wrong");
    guest.wait_phase(Phase::Idle);
    host.wait_activity("wrong room code");
    assert!(host.now().pending.is_empty());

    guest.send(AppCommand::JoinAddress {
        addr: host.addr(),
        code: "abc".into(),
    });
    guest.wait_notice("not a complete room code");
    guest.send(AppCommand::JoinInvite("hello".into()));
    guest.wait_notice("not a complete invite");
}

#[test]
fn invite_approve_note_and_close() {
    let (host, guest) = (Pc::new("Hana"), Pc::new("Gus"));
    host.open_room();
    let invite = host.now().room.as_ref().unwrap().invite.clone().unwrap();
    guest.send(AppCommand::JoinInvite(invite));
    guest.wait_phase(Phase::WaitingForApproval);
    host.approve_next(Role::CoOp, false);
    let s = guest.wait("both people", |s| s.peers.len() == 2);
    let room = s.room.as_ref().unwrap();
    assert_eq!(room.name.as_str(), "Friday beats");
    assert!(room.code.is_none() && room.invite.is_none());

    guest.send(AppCommand::SendNote(Note::clean("hello there")));
    for pc in [&host, &guest] {
        let s = pc.wait("the note", |s| {
            s.activity
                .iter()
                .any(|a| a.kind == ActivityKind::Note("hello there".into()))
        });
        let note = s
            .activity
            .iter()
            .find(|a| matches!(a.kind, ActivityKind::Note(_)));
        assert_eq!(note.unwrap().peer, guest.now().me);
    }
    host.wait("a hint in FL Studio", |_| {
        host.fl.hints().iter().any(|h| h.contains("Gus joined"))
    });

    host.send(AppCommand::LeaveRoom);
    guest.wait_notice("The host closed the room");
    guest.wait_phase(Phase::Idle);
    assert!(guest.now().peers.is_empty());

    // The same port is free again at once.
    host.open_room();
}

#[test]
fn deny_kick_and_ban() {
    let (mut host, guest) = (Pc::new("Hana"), Pc::new("Gus"));
    host.open_room();
    guest.knock(&host);
    let s = host.wait("a request", |s| s.pending.len() == 1);
    let device = s.pending[0].device;
    host.send(AppCommand::Deny { device });
    guest.wait_notice("did not let you in");
    guest.wait_phase(Phase::Idle);

    // A denied device has to wait before it may ask again, so somebody else goes on.
    let guest = Pc::new("Gil");
    guest.join(&host, Role::CoOp);
    host.send(AppCommand::Kick(guest.id()));
    guest.wait_notice("removed you");
    guest.wait_phase(Phase::Idle);
    host.wait("an empty room", |s| s.peers.len() == 1);

    // After a kick the host is asked again.
    guest.join(&host, Role::CoOp);
    host.send(AppCommand::Ban(guest.id()));
    guest.wait_notice("banned this PC");
    guest.wait_phase(Phase::Idle);

    // The ban outlives a restart.
    host.quit();
    host.start();
    host.open_room();
    guest.knock(&host);
    guest.wait_notice("has banned this PC");
    assert!(host.now().pending.is_empty());
}

#[test]
fn remembered_devices_enter_until_they_are_forgotten() {
    let (mut host, guest) = (Pc::new("Hana"), Pc::new("Gus"));
    host.open_room();
    guest.knock(&host);
    guest.wait_phase(Phase::WaitingForApproval); // says why if the guest got stuck
    host.approve_next(Role::Follow, true);
    guest.wait_phase(Phase::Joined);
    let trusted = host.wait("the memory", |s| s.trusted.len() == 1);
    let device = trusted.trusted[0].device;
    guest.send(AppCommand::LeaveRoom);
    host.wait("an empty room", |s| s.peers.len() == 1);

    host.quit();
    host.start();
    host.open_room();
    guest.knock(&host);
    let s = guest.wait_phase(Phase::Joined);
    assert_eq!(s.my_role, Some(Role::Follow));
    guest.send(AppCommand::LeaveRoom);
    host.wait("an empty room", |s| s.peers.len() == 1);

    // Forgetting counts in the running room already.
    host.send(AppCommand::ForgetDevice(device));
    host.wait("forgotten", |s| s.trusted.is_empty());
    guest.knock(&host);
    host.wait("a request", |s| s.pending.len() == 1);
    guest.wait_phase(Phase::WaitingForApproval);
}

#[test]
fn a_ban_can_be_taken_back() {
    let (mut host, guest) = (Pc::new("Hana"), Pc::new("Gus"));
    host.open_room();
    guest.join(&host, Role::CoOp);
    host.send(AppCommand::Ban(guest.id()));
    guest.wait_notice("banned this PC");
    guest.wait_phase(Phase::Idle);
    let s = host.wait("the ban", |s| s.banned.len() == 1);
    assert_eq!(s.banned[0].name, "Gus");
    let device = s.banned[0].device;

    // In the running room, and still after a restart. They have to ask like anybody else.
    host.send(AppCommand::Unban(device));
    host.wait("no ban", |s| s.banned.is_empty());
    guest.knock(&host);
    host.wait("a request", |s| s.pending.len() == 1);
    host.quit();
    host.start();
    host.wait("a started engine", |s| s.scan.finished_unix_ms.is_some());
    assert!(host.now().banned.is_empty());
}

#[test]
fn a_used_port_is_explained() {
    let taken = UdpSocket::bind("127.0.0.1:0").unwrap();
    let port = taken.local_addr().unwrap().port();
    let host = Pc::new("Hana");
    host.send(AppCommand::CreateRoom {
        name: String::new(),
        port: Some(port),
        default_role: Role::CoOp,
    });
    host.wait_notice(&format!("Port {port} is already used"));
    host.wait_phase(Phase::Idle);
}

#[test]
fn commands_without_a_room_are_harmless() {
    let pc = Pc::new("Solo");
    let peer = mixerlink_proto::PeerId([7; 16]);
    pc.send(AppCommand::Kick(peer));
    pc.wait_notice("Only the host");
    pc.send(AppCommand::SendNote(Note::clean("anyone?")));
    pc.wait_notice("not connected");
    pc.send(AppCommand::OfferCheckpoint {
        path: pc.path("x.flp"),
        note: String::new(),
    });
    pc.wait_notice("Join or open a room first");
    pc.send(AppCommand::LeaveRoom);
    pc.send(AppCommand::UndoLastRemoteBatch);
    pc.wait_notice("nothing to undo");
    pc.open_room();
    pc.send(AppCommand::JoinInvite("MXLK1-x".into()));
    pc.send(AppCommand::CreateRoom {
        name: "Second".into(),
        port: None,
        default_role: Role::CoOp,
    });
    pc.wait_notice("Leave the current room first");
    assert_eq!(pc.now().phase, Phase::Hosting);
}

#[test]
fn only_one_program_per_data_folder() {
    let mut pc = Pc::new("Hana");
    let second = Engine::start(pc.options());
    assert_eq!(second.unwrap_err(), AppError::AlreadyRunning);
    pc.quit();
    pc.start();
}

/// Passes packets between a guest and the host until the "cable is pulled".
pub struct Cable {
    pub front: SocketAddr,
    pub cut: Arc<AtomicBool>,
}

impl Cable {
    pub fn new(host: SocketAddr) -> Self {
        let front = UdpSocket::bind("127.0.0.1:0").unwrap();
        let address = front.local_addr().unwrap();
        let cut = Arc::new(AtomicBool::new(false));
        let is_cut = Arc::clone(&cut);
        // Ends with the test process.
        std::thread::spawn(move || {
            let mut guests: Vec<(SocketAddr, UdpSocket)> = Vec::new();
            let mut packet = [0u8; 65_536];
            loop {
                let Ok((n, guest)) = front.recv_from(&mut packet) else {
                    continue;
                };
                if is_cut.load(Ordering::Relaxed) {
                    continue;
                }
                if !guests.iter().any(|(g, _)| *g == guest) {
                    let back = UdpSocket::bind("127.0.0.1:0").unwrap();
                    back.connect(host).unwrap();
                    let (listen, answer) = (back.try_clone().unwrap(), front.try_clone().unwrap());
                    let is_cut = Arc::clone(&is_cut);
                    std::thread::spawn(move || {
                        let mut packet = [0u8; 65_536];
                        loop {
                            if let Ok(n) = listen.recv(&mut packet)
                                && !is_cut.load(Ordering::Relaxed)
                            {
                                let _ = answer.send_to(&packet[..n], guest);
                            }
                        }
                    });
                    guests.push((guest, back));
                }
                let back = guests.iter().find(|(g, _)| *g == guest).unwrap();
                let _ = back.1.send(&packet[..n]);
            }
        });
        Self {
            front: address,
            cut,
        }
    }
}

#[test]
fn a_lost_connection_comes_back_by_itself() {
    let (host, guest) = (Pc::new("Hana"), Pc::new("Gus"));
    host.open_room();
    let cable = Cable::new(host.addr());
    guest.send(AppCommand::JoinAddress {
        addr: cable.front,
        code: host.code(),
    });
    host.approve_next(Role::CoOp, false);
    guest.wait_phase(Phase::Joined);
    let me = guest.id();
    guest.fl.user_edit(PAN, float(0.5));
    host.wait_value(PAN, &float(0.5));

    cable.cut.store(true, Ordering::Relaxed);
    // This edit goes into the dead connection, the next one is made while offline.
    guest.fl.user_edit(VOLUME, float(0.5));
    guest.wait("the sent edit", |s| s.sync.ops_out == 2);
    guest.wait_phase(Phase::Reconnecting);
    guest.fl.user_edit(PAN, float(-0.5));
    host.wait("the guest gone", |s| s.peers.len() == 1);
    assert_eq!(host.fl.value(&VOLUME), Some(float(0.8)));

    cable.cut.store(false, Ordering::Relaxed);
    let s = guest.wait_phase(Phase::Joined);
    assert_eq!(s.me, Some(me));
    assert!(host.now().pending.is_empty());
    host.wait_value(VOLUME, &float(0.5));
    host.wait_value(PAN, &float(-0.5));
    host.fl.user_edit(PAN, float(0.25));
    guest.wait_value(PAN, &float(0.25));
}

#[test]
fn leaving_while_connecting_stays_left() {
    let guest = Pc::new("Gus");
    // Nobody answers here.
    let silent = UdpSocket::bind("127.0.0.1:0").unwrap();
    guest.send(AppCommand::JoinAddress {
        addr: silent.local_addr().unwrap(),
        code: "K7QF-9M2X-TR4B".into(),
    });
    guest.wait_phase(Phase::Connecting);
    guest.send(AppCommand::LeaveRoom);
    guest.wait_phase(Phase::Idle);
    std::thread::sleep(QUIET.max(Duration::from_millis(200)));
    assert_eq!(guest.now().phase, Phase::Idle);
}
