use crate::common::Pc;
use crate::room::Cable;
use mixerlink_app::api::{ActivityKind, AppCommand, Phase, TransferState};
use mixerlink_crypto::DeviceIdentity;
use mixerlink_net::{JoinConfig, NetEvent, NetLimits, Target};
use mixerlink_proto::OfferId;
use mixerlink_proto::bulk::{BulkMsg, BulkRefusal};
use mixerlink_proto::control::{ControlMsg, DisplayName, Note, Role};
use mixerlink_proto::invite::RoomCode;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;

const BIG: usize = 48 * 1024 * 1024;

/// Repeatable bytes that do not compress and differ in every chunk.
fn noise(length: usize) -> Vec<u8> {
    let mut x = 0x9E37_79B9_7F4A_7C15_u64;
    let mut out = Vec::with_capacity(length + 8);
    while out.len() < length {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        out.extend_from_slice(&x.to_le_bytes());
    }
    out.truncate(length);
    out
}

fn project(length: usize) -> Vec<u8> {
    let mut data = noise(length);
    data[..4].copy_from_slice(b"FLhd");
    data
}

fn offer_project(pc: &Pc, name: &str, data: &[u8]) -> OfferId {
    let path = pc.path(name);
    std::fs::write(&path, data).unwrap();
    pc.send(AppCommand::OfferCheckpoint {
        path,
        note: "new drop".into(),
    });
    pc.wait_offer(name, |s| *s == TransferState::Offered)
        .offer
        .id
}

fn accept(pc: &Pc, offer: OfferId) {
    pc.send(AppCommand::AcceptOffer {
        offer,
        folder: None,
    });
}

fn finished(pc: &Pc, name: &str) -> PathBuf {
    let done = pc.wait_offer(name, |s| matches!(s, TransferState::Finished { .. }));
    match done.state {
        TransferState::Finished { path } => path,
        _ => unreachable!(),
    }
}

fn files_in(dir: &Path) -> Vec<String> {
    let list = std::fs::read_dir(dir).unwrap();
    list.map(|f| f.unwrap().file_name().into_string().unwrap())
        .collect()
}

#[test]
fn a_project_travels_from_guest_to_guest() {
    let (host, a, b) = (Pc::new("Hana"), Pc::new("Ari"), Pc::new("Bo"));
    host.open_room();
    a.join(&host, Role::CoOp);

    let data = project(3 * 1024 * 1024 + 17);
    let id = offer_project(&a, "Song.flp", &data);
    a.wait_notice("Windows user name");
    host.wait_offer("Song.flp", |s| *s == TransferState::Offered);
    host.send(AppCommand::AskEveryoneToPull(id));
    host.wait_activity("You asked everyone");

    // Somebody who comes later sees the offer and the host's wish too.
    b.join(&host, Role::Follow);
    let offer = b.wait_offer("Song.flp", |s| *s == TransferState::Offered);
    b.wait("the host's wish", |s| s.offers[0].requested_by_host);
    assert_eq!(offer.offer.owner, a.id());
    assert_eq!(offer.offer.note.as_str(), "new drop");
    assert!(files_in(&b.path("received")).is_empty());

    // B has a file with this name already.
    let old = b.path("received").join("Song.flp");
    std::fs::write(&old, b"FLhd my own version").unwrap();
    accept(&b, id);
    let path = finished(&b, "Song.flp");
    assert_ne!(path, old);
    assert_eq!(std::fs::read(&path).unwrap(), data);
    assert_eq!(std::fs::read(&old).unwrap(), b"FLhd my own version");
    let s = b.wait("the backup", |s| s.backups.len() == 1);
    assert_eq!(s.backups[0].original_name, "Song.flp");
    a.wait_activity("was sent");
    // The host only passed it on.
    assert!(files_in(&host.path("received")).is_empty());

    // The backup can be saved somewhere and deleted.
    let id = s.backups[0].id.clone();
    let destination = b.path("restored.flp");
    b.send(AppCommand::RestoreBackup {
        id: id.clone(),
        destination: destination.clone(),
    });
    b.wait_notice("backup was saved");
    assert_eq!(std::fs::read(destination).unwrap(), b"FLhd my own version");
    b.send(AppCommand::DeleteBackup { id });
    b.wait("no backup", |s| s.backups.is_empty());
}

#[test]
fn the_host_shares_and_receives_too() {
    let (host, guest) = (Pc::new("Hana"), Pc::new("Gus"));
    host.open_room();
    guest.join(&host, Role::CoOp);
    let id = offer_project(&host, "Host.flp", &project(300_000));
    guest.wait_offer("Host.flp", |s| *s == TransferState::Offered);
    accept(&guest, id);
    finished(&guest, "Host.flp");

    let mut wav = noise(5_000);
    wav[..12].copy_from_slice(b"RIFF\0\0\0\0WAVE");
    std::fs::write(guest.path("kick.wav"), &wav).unwrap();
    guest.send(AppCommand::OfferSamples(vec![guest.path("kick.wav")]));
    let id = host
        .wait_offer("kick.wav", |s| *s == TransferState::Offered)
        .offer
        .id;
    accept(&host, id);
    assert_eq!(std::fs::read(finished(&host, "kick.wav")).unwrap(), wav);
}

#[test]
fn wrong_files_and_wrong_roles_are_refused() {
    let (host, guest) = (Pc::new("Hana"), Pc::new("Gus"));
    host.open_room();
    guest.join(&host, Role::Follow);
    std::fs::write(guest.path("kick.wav"), b"RIFF\0\0\0\0WAVEdata").unwrap();
    guest.send(AppCommand::OfferSamples(vec![guest.path("kick.wav")]));
    guest.wait_notice("does not allow offering files");

    std::fs::write(host.path("tool.exe"), b"MZ something").unwrap();
    host.send(AppCommand::OfferSamples(vec![host.path("tool.exe")]));
    host.wait_notice("file type cannot be shared");
    // A program with another name does not get through either.
    std::fs::write(host.path("fake.wav"), b"MZ something else").unwrap();
    host.send(AppCommand::OfferSamples(vec![host.path("fake.wav")]));
    host.wait_notice("content does not fit");
    assert!(host.now().offers.is_empty() && guest.now().offers.is_empty());
}

#[test]
fn a_cancelled_download_goes_on_where_it_stopped() {
    let (host, a, b) = (Pc::new("Hana"), Pc::new("Ari"), Pc::new("Bo"));
    host.open_room();
    a.join(&host, Role::CoOp);
    b.join(&host, Role::CoOp);
    let data = project(BIG);
    let id = offer_project(&a, "Big.flp", &data);
    b.wait_offer("Big.flp", |s| *s == TransferState::Offered);
    accept(&b, id);
    let moving = |s: &TransferState| matches!(s, TransferState::Active { done, .. } if *done > 0);
    b.wait_offer("Big.flp", moving);
    b.send(AppCommand::CancelTransfer(id));
    b.wait_offer("Big.flp", |s| *s == TransferState::Offered);
    a.wait_offer("Big.flp", |s| *s == TransferState::Offered);
    let parts = files_in(&b.path("received"));
    assert!(!parts.iter().any(|name| name == "Big.flp"), "{parts:?}");
    assert!(!parts.is_empty());

    accept(&b, id);
    // The sender starts counting at what B already has.
    let first = a.wait_offer("Big.flp", moving);
    assert!(matches!(first.state, TransferState::Active { done, .. } if done > 0));
    assert_eq!(std::fs::read(finished(&b, "Big.flp")).unwrap(), data);
}

#[test]
fn offers_end_with_their_owner() {
    let (host, a, b) = (Pc::new("Hana"), Pc::new("Ari"), Pc::new("Bo"));
    host.open_room();
    a.join(&host, Role::CoOp);
    b.join(&host, Role::CoOp);
    let first = offer_project(&a, "One.flp", &project(1_000));
    let second = offer_project(&a, "Two.flp", &project(2_000));
    b.wait_offer("Two.flp", |s| *s == TransferState::Offered);

    b.send(AppCommand::DeclineOffer(second));
    a.wait_activity("declined Two.flp");
    b.wait_offer("Two.flp", |s| *s == TransferState::Declined);

    a.send(AppCommand::WithdrawOffer(first));
    b.wait_offer("One.flp", |s| *s == TransferState::Withdrawn);
    accept(&b, first);
    a.send(AppCommand::LeaveRoom);
    for pc in [&host, &b] {
        pc.wait_offer("Two.flp", |s| *s == TransferState::Withdrawn);
    }
    assert!(files_in(&b.path("received")).is_empty());
}

#[test]
fn a_download_survives_a_lost_connection() {
    let (host, guest) = (Pc::new("Hana"), Pc::new("Gus"));
    host.open_room();
    let cable = Cable::new(host.addr());
    guest.send(AppCommand::JoinAddress {
        addr: cable.front,
        code: host.code(),
    });
    host.approve_next(Role::CoOp, false);
    guest.wait_phase(Phase::Joined);
    let data = project(BIG);
    let id = offer_project(&host, "Big.flp", &data);
    guest.wait_offer("Big.flp", |s| *s == TransferState::Offered);
    accept(&guest, id);
    guest.wait_offer(
        "Big.flp",
        |s| matches!(s, TransferState::Active { done, .. } if *done > 0),
    );
    cable.cut.store(true, Ordering::Relaxed);
    guest.wait_phase(Phase::Reconnecting);
    cable.cut.store(false, Ordering::Relaxed);
    // Nobody clicks anything: the user has already agreed to this very file.
    assert_eq!(std::fs::read(finished(&guest, "Big.flp")).unwrap(), data);
}

/// A guest with its own program instead of MixerLink.
#[test]
fn a_hostile_guest_gets_nothing_and_fills_nothing() {
    let (host, other) = (Pc::new("Hana"), Pc::new("Gus"));
    host.open_room();
    other.join(&host, Role::CoOp);
    let withdrawn = offer_project(&host, "Old.flp", &project(1_000));
    other.wait_offer("Old.flp", |s| *s == TransferState::Offered);
    host.send(AppCommand::WithdrawOffer(withdrawn));
    other.wait_offer("Old.flp", |s| *s == TransferState::Withdrawn);
    let theirs = offer_project(&other, "Mine.flp", &project(1_000));
    let theirs_offer = host.wait_offer("Mine.flp", |s| *s == TransferState::Offered);

    let config = JoinConfig {
        addrs: vec![host.addr()],
        code: RoomCode::parse(&host.code()).unwrap(),
        identity: Arc::new(DeviceIdentity::generate().unwrap().0),
        display_name: DisplayName::clean("Mallory"),
        expect: None,
        limits: NetLimits::default(),
    };
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (room, mut events) = runtime.block_on(mixerlink_net::join(config)).unwrap();
    host.approve_next(Role::CoOp, false);
    runtime.block_on(async {
        let host_id = loop {
            if let NetEvent::Joined { host, .. } = events.recv().await.unwrap() {
                break host;
            }
        };
        let me = room.me().unwrap();
        for id in [withdrawn, OfferId([9; 16])] {
            let mut stream = room.open_bulk(host_id, id).await.unwrap();
            let answer = stream.recv().await.unwrap();
            assert_eq!(answer, Some(BulkMsg::Refused(BulkRefusal::Unavailable)));
        }
        let tell = |msg| room.send_control(Target::Host, msg);
        // Taking over or withdrawing somebody else's offer.
        let mut stolen = theirs_offer.offer.clone();
        stolen.owner = me;
        tell(ControlMsg::Offer(stolen)).await.unwrap();
        tell(ControlMsg::OfferWithdrawn(theirs)).await.unwrap();
        // More offers than anybody may have.
        for n in 0..55_u8 {
            let mut offer = theirs_offer.offer.clone();
            offer.owner = me;
            offer.id = OfferId([100 + n; 16]);
            tell(ControlMsg::Offer(offer)).await.unwrap();
        }
        let origin = me;
        let text = Note::clean("done");
        tell(ControlMsg::Note { origin, text }).await.unwrap();
    });
    let s = host.wait("the last message", |s| {
        s.activity
            .iter()
            .any(|a| a.kind == ActivityKind::Note("done".into()))
    });
    let mallory = room.me().unwrap();
    let count = s.offers.iter().filter(|o| o.offer.owner == mallory).count();
    assert_eq!(count, 50);
    let kept = s.offers.iter().find(|o| o.offer.id == theirs).unwrap();
    assert_eq!(kept.offer.owner, other.id());
    assert_eq!(kept.state, TransferState::Offered);
}
