//! One test for every finding of `docs/SECURITY_AUDIT.md` that this crate had to fix.

use crate::common::{PAN, Pc, QUIET, VOLUME, float};
use mixerlink_app::api::{AppCommand, Phase};
use mixerlink_crypto::{DeviceIdentity, random};
use mixerlink_net::{HostConfig, JoinConfig, NetEvent, NetLimits, Room, Target};
use mixerlink_proto::bulk::BulkMsg;
use mixerlink_proto::compat::Severity;
use mixerlink_proto::control::{
    ControlMsg, DisplayName, FileOffer, Note, OfferKind, Role, RoomName,
};
use mixerlink_proto::daw::{JamEvent, ParamKey, ParamValue, TransportParam};
use mixerlink_proto::hlc::Hlc;
use mixerlink_proto::invite::RoomCode;
use mixerlink_proto::path_rules::SafeRelPath;
use mixerlink_proto::sync_msg::{OpId, SyncMsg, SyncOp};
use mixerlink_proto::{ContentHash, List, OfferId, PeerId, RoomId};
use mixerlink_store::{AuditKind, DataDirs, Store};
use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::runtime::Runtime;

const CODE: &str = "K7QF-9M2X-TR4B";

fn identity() -> Arc<DeviceIdentity> {
    Arc::new(DeviceIdentity::generate().unwrap().0)
}

fn now_ms() -> u64 {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    u64::try_from(now.unwrap().as_millis()).unwrap()
}

/// A host with its own program instead of MixerLink. It lets everybody in and says that its
/// room is empty.
struct Host {
    room: Arc<Room>,
    runtime: Runtime,
}

impl Host {
    fn start(bind: SocketAddr, identity: Arc<DeviceIdentity>, room_id: RoomId) -> Self {
        let runtime = Runtime::new().unwrap();
        let room = runtime.block_on(async {
            let config = HostConfig {
                bind,
                room_name: RoomName::clean("Friday beats"),
                room_id,
                code: RoomCode::parse(CODE).unwrap(),
                identity,
                display_name: DisplayName::clean("Hana"),
                trusted: HashMap::new(),
                banned: HashSet::new(),
                advertise: false,
                limits: NetLimits::default(),
            };
            let (room, mut events) = mixerlink_net::host(config).await.unwrap();
            let room = Arc::new(room);
            let net = Arc::clone(&room);
            tokio::spawn(async move {
                while let Some(event) = events.recv().await {
                    match event {
                        NetEvent::JoinRequest { device, .. } => {
                            let _ = net.approve(device, Role::CoOp).await;
                        }
                        NetEvent::Sync {
                            from,
                            msg: SyncMsg::SnapshotRequest,
                        } => {
                            for msg in [SyncMsg::SnapshotBegin { total: 0 }, SyncMsg::SnapshotEnd] {
                                let _ = net.send_sync(Target::Peer(from), msg).await;
                            }
                        }
                        _ => {}
                    }
                }
            });
            room
        });
        Self { room, runtime }
    }

    fn any() -> Self {
        let bind = "127.0.0.1:0".parse().unwrap();
        Self::start(bind, identity(), random::room_id().unwrap())
    }

    fn edit(&self, seq: u64, key: ParamKey, value: ParamValue) {
        let op = SyncOp {
            id: OpId {
                origin: self.room.me().unwrap(),
                seq,
            },
            hlc: Hlc {
                wall_ms: now_ms(),
                counter: u32::try_from(seq).unwrap(),
            },
            key,
            value,
            guard: 0,
        };
        let msg = SyncMsg::Ops(List::truncated(vec![op]));
        self.runtime
            .block_on(self.room.send_sync(Target::All, msg))
            .unwrap();
    }

    /// Ends without a goodbye, like a program that crashed.
    fn crash(self) {
        self.runtime.shutdown_background();
    }
}

fn enter(guest: &Pc, host: &Host) {
    guest.send(AppCommand::JoinAddress {
        addr: host.room.local_addr(),
        code: CODE.into(),
    });
    guest.wait_phase(Phase::Joined);
}

/// A guest with its own program instead of MixerLink.
struct Guest {
    room: Arc<Room>,
    me: PeerId,
    host: PeerId,
    runtime: Runtime,
}

impl Guest {
    fn enter(pc: &Pc, identity: &Arc<DeviceIdentity>, role: Role, remember: bool) -> Self {
        let runtime = Runtime::new().unwrap();
        let (room, mut events) = runtime.block_on(knock(pc, identity, "Mallory")).unwrap();
        pc.approve_next(role, remember);
        let (me, host) = runtime.block_on(async {
            loop {
                if let NetEvent::Joined { me, host, .. } = events.recv().await.unwrap() {
                    break (me, host);
                }
            }
        });
        runtime.spawn(async move { while events.recv().await.is_some() {} });
        pc.wait("the guest", |s| s.peers.iter().any(|p| p.id == me));
        Self {
            room: Arc::new(room),
            me,
            host,
            runtime,
        }
    }

    fn play(&self, event: JamEvent) {
        let msg = SyncMsg::Jam {
            origin: self.me,
            event,
        };
        self.runtime
            .block_on(self.room.send_sync(Target::Host, msg))
            .unwrap();
    }
}

type Knocked = Result<(Room, tokio::sync::mpsc::Receiver<NetEvent>), mixerlink_net::NetError>;

async fn knock(pc: &Pc, identity: &Arc<DeviceIdentity>, name: &str) -> Knocked {
    let code = RoomCode::parse(&pc.code()).unwrap();
    knock_with(pc.addr(), code, identity, name).await
}

async fn knock_with(
    addr: SocketAddr,
    code: RoomCode,
    identity: &Arc<DeviceIdentity>,
    name: &str,
) -> Knocked {
    mixerlink_net::join(JoinConfig {
        addrs: vec![addr],
        code,
        identity: Arc::clone(identity),
        display_name: DisplayName::clean(name),
        expect: None,
        limits: NetLimits::default(),
    })
    .await
}

/// Downloads without end; every one leaves a trace in the security log.
async fn download_forever(room: Arc<Room>, host: PeerId, offer: OfferId) {
    loop {
        if let Ok(mut stream) = room.open_bulk(host, offer).await
            && let Ok(Some(BulkMsg::Header { .. })) = stream.recv().await
        {
            // "I already have all parts."
            let _ = stream.send(BulkMsg::Want(List::truncated(vec![]))).await;
            let _ = stream.recv().await;
        } else {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }
}

#[test]
fn sa01_a_ban_is_saved_while_a_guest_floods_the_disk() {
    let mut pc = Pc::new("Hana");
    pc.open_room();
    let identity = identity();
    let device = identity.device_id();
    let guest = Guest::enter(&pc, &identity, Role::Follow, true);
    std::fs::write(pc.path("kick.wav"), b"RIFF\0\0\0\0WAVEdata").unwrap();
    pc.send(AppCommand::OfferSamples(vec![pc.path("kick.wav")]));
    let offer = pc.wait_offer("kick.wav", |_| true).offer.id;
    for _ in 0..3 {
        let room = Arc::clone(&guest.room);
        guest
            .runtime
            .spawn(download_forever(room, guest.host, offer));
    }
    pc.wait_activity("kick.wav was sent");
    std::thread::sleep(Duration::from_secs(1));
    pc.send(AppCommand::Ban(guest.me));
    pc.wait("the ban", |s| s.banned.iter().any(|b| b.device == device));
    // Closed at once: the ban must not depend on the time that is left.
    pc.quit();

    let dirs = DataDirs::locate(Some(&pc.path("data"))).unwrap();
    {
        let (store, _) = Store::open(&dirs.database).unwrap();
        assert!(store.trusted_devices().unwrap().is_empty());
        let log = store.audit_log(usize::MAX).unwrap();
        let count = |kind| log.iter().filter(|e| e.kind == kind).count();
        assert_eq!(count(AuditKind::Banned), 1);
        assert_eq!(count(AuditKind::JoinApproved), 1);
        // One line for the first download and one for all others.
        assert!(count(AuditKind::FileSent) <= 2, "{log:?}");
    }
    pc.start();
    assert!(pc.now().banned.iter().any(|b| b.device == device));
    pc.open_room();
    let answer = guest.runtime.block_on(async {
        let (_room, mut events) = knock(&pc, &identity, "Mallory").await?;
        Ok::<_, mixerlink_net::NetError>(events.recv().await)
    });
    let refused = format!("{answer:?}");
    assert!(refused.contains("Banned"), "{refused}");
    assert!(pc.now().pending.is_empty());
}

#[test]
fn sa02_only_the_same_host_gets_the_guest_back() {
    let guest = Pc::new("Gus");
    let first = Host::any();
    let addr = first.room.local_addr();
    let room_id = first.room.room_id();
    enter(&guest, &first);
    first.crash();
    // Knows the code, the address and even the number of the room, but has another key.
    let impostor = Host::start(addr, identity(), room_id);
    guest.wait_notice("A different PC answered");
    guest.wait_phase(Phase::Idle);
    let s = guest.now();
    let notice = s.notices.iter().find(|n| n.text.contains("different PC"));
    assert_eq!(notice.unwrap().severity, Severity::Problem);
    let end = Instant::now() + Duration::from_secs(20);
    while impostor.room.roster().len() > 1 {
        assert!(Instant::now() < end, "the guest is still with the impostor");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn sa03_pause_and_events_survive_coming_back_with_a_new_number() {
    let guest = Pc::new("Gus");
    let key = identity();
    let first = Host::start(
        "127.0.0.1:0".parse().unwrap(),
        Arc::clone(&key),
        random::room_id().unwrap(),
    );
    let (addr, room_id) = (first.room.local_addr(), first.room.room_id());
    enter(&guest, &first);
    let before = guest.id();
    guest.send(AppCommand::SetPaused(true));
    guest.send(AppCommand::SetDryRun(true));
    let lock = mixerlink_proto::daw::LockTarget::MixerTrack(3);
    guest.send(AppCommand::SetLock {
        target: lock,
        locked: true,
    });
    guest.wait("the switches", |s| {
        s.sync.paused && s.sync.dry_run && !s.sync.locks.is_empty()
    });
    first.crash();

    // The same host, started again: it no longer knows the number of the guest.
    let second = Host::start(addr, key, room_id);
    guest.wait("a new number", |s| {
        s.phase == Phase::Joined && s.me.is_some_and(|me| me != before)
    });
    let s = guest.now();
    assert!(s.sync.paused && s.sync.dry_run && !s.sync.locks.is_empty());
    guest.wait("the host's state", |s| s.peers.len() == 2);
    std::thread::sleep(QUIET);
    second.edit(1, PAN, float(-0.5));
    guest.wait("the edit", |s| s.sync.ops_in == 1);
    guest.stays(PAN, &float(0.0));

    // The end of the room is noticed too.
    second.runtime.block_on(second.room.close());
    guest.wait_notice("The host closed the room");
    guest.wait_phase(Phase::Idle);

    // A room the user chooses starts without Pause.
    guest.open_room();
    assert!(!guest.now().sync.paused);
}

#[test]
fn sa08_asking_again_right_after_deny_shows_no_card() {
    let pc = Pc::new("Hana");
    pc.open_room();
    let runtime = Runtime::new().unwrap();
    let identity = identity();
    let first = runtime.block_on(knock(&pc, &identity, "Mallory")).unwrap();
    let s = pc.wait("a request", |s| s.pending.len() == 1);
    pc.send(AppCommand::Deny {
        device: s.pending[0].device,
    });
    pc.wait("no card", |s| s.pending.is_empty());
    drop(first);
    // The answer arrives as an error or as the first event, depending on the timing.
    let refused = runtime.block_on(async {
        match knock(&pc, &identity, "Mallory").await {
            Err(_) => true,
            Ok((_room, mut events)) => {
                assert!(pc.now().pending.is_empty());
                matches!(events.recv().await, Some(NetEvent::Refused(_)))
            }
        }
    });
    assert!(refused);
    std::thread::sleep(QUIET);
    let s = pc.now();
    assert!(s.pending.is_empty());
    let asked =
        |a: &&mixerlink_app::api::ActivityItem| format!("{:?}", a.kind).contains("wants to join");
    assert_eq!(s.activity.iter().filter(asked).count(), 1);
}

#[test]
fn sa08_a_crowded_door_is_reported_once() {
    let pc = Pc::new("Hana");
    pc.open_room();
    let (addr, runtime) = (pc.addr(), Runtime::new().unwrap());
    for _ in 0..2 {
        for _ in 0..40 {
            runtime.spawn(async move {
                let code = RoomCode::parse("0000-0000-0000").unwrap();
                let _ = knock_with(addr, code, &identity(), "Mallory").await;
            });
        }
        pc.wait_notice("Somebody at 127.0.0.1 keeps knocking");
    }
    std::thread::sleep(QUIET);
    let notices = &pc.now().notices;
    let crowded = |text: &str| text.contains("keeps knocking");
    assert_eq!(notices.iter().filter(|n| crowded(&n.text)).count(), 1);
}

#[test]
fn sa09_offers_of_invented_people_are_ignored() {
    let guest = Pc::new("Gus");
    let host = Host::any();
    enter(&guest, &host);
    let me = host.room.me().unwrap();
    let offer = |n: u8, owner| {
        ControlMsg::Offer(FileOffer {
            id: OfferId([n; 16]),
            owner,
            kind: OfferKind::Sample,
            path: SafeRelPath::parse("kick.wav").unwrap(),
            size: 1_000,
            hash: ContentHash([1; 32]),
            note: Note::default(),
            fl_version: None,
            created_unix_ms: 1,
        })
    };
    host.runtime.block_on(async {
        for n in 1..=100 {
            let msg = offer(n, PeerId([n; 16]));
            host.room.send_control(Target::All, msg).await.unwrap();
        }
        let msg = offer(200, me);
        host.room.send_control(Target::All, msg).await.unwrap();
    });
    guest.wait("the honest offer", |s| {
        s.offers.iter().any(|o| o.offer.owner == me)
    });
    assert_eq!(guest.now().offers.len(), 1);
}

/// The bridge ends every note after 30 seconds anyway, so only quick silence counts.
#[track_caller]
fn wait_quick_silence(pc: &Pc) {
    let start = Instant::now();
    pc.wait("silence", |_| pc.fl.held_notes().is_empty());
    assert!(
        start.elapsed() < Duration::from_secs(10),
        "only the time limit ended it"
    );
}

#[test]
fn sa11_a_note_ends_when_its_player_may_no_longer_play() {
    let pc = Pc::with_config("Hana", |c| c.jam_enabled = true);
    pc.open_room();
    let guest = Guest::enter(&pc, &identity(), Role::CoOp, false);
    let note_on = JamEvent::NoteOn {
        note: 60,
        velocity: 100,
    };
    guest.play(note_on);
    pc.wait("the note", |_| pc.fl.held_notes() == [60]);
    pc.send(AppCommand::SetRole {
        peer: guest.me,
        role: Role::Follow,
    });
    wait_quick_silence(&pc);
    guest.play(note_on);
    std::thread::sleep(QUIET);
    assert!(pc.fl.held_notes().is_empty());

    pc.send(AppCommand::SetRole {
        peer: guest.me,
        role: Role::CoOp,
    });
    pc.wait("the role", |s| {
        s.peers
            .iter()
            .any(|p| p.id == guest.me && p.role == Role::CoOp)
    });
    guest.play(note_on);
    pc.wait("the note", |_| pc.fl.held_notes() == [60]);
    guest.runtime.block_on(guest.room.close());
    wait_quick_silence(&pc);
}

/// Nobody could ever end such a note, because its player does not exist.
#[test]
fn sa11_notes_of_invented_people_are_ignored() {
    let guest = Pc::with_config("Gus", |c| c.jam_enabled = true);
    let host = Host::any();
    enter(&guest, &host);
    let play = |origin, note| {
        let event = JamEvent::NoteOn {
            note,
            velocity: 100,
        };
        let msg = SyncMsg::Jam { origin, event };
        host.runtime
            .block_on(host.room.send_sync(Target::All, msg))
            .unwrap();
    };
    play(PeerId([9; 16]), 60);
    play(host.room.me().unwrap(), 62);
    guest.wait("the honest note", |_| guest.fl.held_notes().contains(&62));
    assert_eq!(guest.fl.held_notes(), [62]);
}

#[test]
fn sa12_a_copied_name_is_pointed_out() {
    let (pc, ari) = (Pc::new("Hana"), Pc::new("Ari"));
    pc.open_room();
    ari.knock(&pc);
    let s = pc.wait("the first request", |s| s.pending.len() == 1);
    assert!(!s.pending[0].name_in_use);
    // Both sides can compare the number.
    assert_eq!(ari.now().my_device, Some(s.pending[0].device));
    pc.approve_next(Role::CoOp, true);
    ari.wait_phase(Phase::Joined);

    let runtime = Runtime::new().unwrap();
    let key = identity();
    let _copy = runtime.block_on(knock(&pc, &key, " ARI")).unwrap();
    let s = pc.wait("the second request", |s| s.pending.len() == 1);
    assert!(s.pending[0].name_in_use);
    assert_eq!(s.pending[0].device, key.device_id());
    pc.wait_activity("somebody else already has this name");

    // Remembered people count even when they are not here.
    ari.send(AppCommand::LeaveRoom);
    pc.wait("Ari gone", |s| s.peers.len() == 1);
    assert!(pc.now().pending[0].name_in_use);
    let device = ari.now().my_device.unwrap();
    pc.send(AppCommand::ForgetDevice(device));
    pc.wait("a free name", |s| !s.pending[0].name_in_use);
}

#[test]
fn sa15_nobody_starts_a_recording_without_permission() {
    let recording = ParamKey::Transport(TransportParam::Recording);
    let guest = Pc::new("Gus");
    let host = Host::any();
    enter(&guest, &host);
    guest.wait("the host's state", |s| s.peers.len() == 2);
    std::thread::sleep(QUIET);
    host.edit(1, recording, ParamValue::Bool(true));
    host.edit(2, VOLUME, float(0.25));
    guest.wait_value(VOLUME, &float(0.25));
    guest.stays(recording, &ParamValue::Bool(false));

    let mut config = guest.now().config.clone();
    assert!(!config.allow_remote_record);
    config.allow_remote_record = true;
    guest.send(AppCommand::SaveConfig(Box::new(config)));
    guest.wait_notice("Settings saved");
    // Allowing it does not start what was asked for earlier.
    guest.stays(recording, &ParamValue::Bool(false));
    host.edit(3, recording, ParamValue::Bool(false));
    host.edit(4, recording, ParamValue::Bool(true));
    guest.wait_value(recording, &ParamValue::Bool(true));
}
