//! People who know the code, or at least the address, and do not play fair.
#![allow(clippy::unwrap_used)]

mod common;

use common::*;
use mixerlink_net::{HostConfig, KnownHost, NetError, NetEvent, Rate, Target, host, join};
use mixerlink_proto::OfferId;
use mixerlink_proto::codec::FrameKind;
use mixerlink_proto::control::{ControlMsg, GoodbyeReason, HandshakeMsg, RefuseReason, Role};
use mixerlink_proto::sync_msg::SyncMsg;
use std::time::Duration;
use tokio::time::{sleep, timeout};

const LOCKED: NetError = NetError::Refused(RefuseReason::LockedOut);

fn asks(event: &NetEvent) -> bool {
    matches!(event, NetEvent::JoinRequest { .. })
}

fn few(burst: u32) -> Rate {
    Rate {
        per_minute: 1,
        burst,
    }
}

// ----- somebody else pretends to be the host -----

#[tokio::test]
async fn coming_back_works_only_with_the_same_host() {
    let real = host_config();
    let room_id = real.room_id;
    let (real_room, mut real_events) = host(real).await.unwrap();
    let me = identity();
    let guest = admit(&real_room, &mut real_events, &me, Role::CoOp).await;
    let known = guest.room.known_host().unwrap();
    assert_eq!(known.room, room_id);
    assert_eq!(real_room.known_host(), None);
    guest.room.close().await;

    // The impostor was in the room, so it knows both the code and the room id.
    let impostor = HostConfig {
        room_id,
        ..host_config()
    };
    let (impostor_room, _impostor_events) = host(impostor).await.unwrap();
    let mut cfg = join_config(impostor_room.local_addr(), &me);
    cfg.expect = Some(known);
    assert_eq!(join(cfg).await.unwrap_err(), NetError::DifferentHost);

    // With both addresses the real one is found.
    let mut cfg = join_config(impostor_room.local_addr(), &me);
    cfg.addrs.push(real_room.local_addr());
    cfg.expect = Some(known);
    let (again, mut again_events) = join(cfg).await.unwrap();
    wait_for!(again_events, NetEvent::Joined { .. });
    assert_eq!(again.known_host(), Some(known));
}

#[tokio::test]
async fn another_room_is_left_before_we_say_who_we_are() {
    let (room, mut events) = open_room().await;
    let me = identity();
    let mut cfg = join_config(room.local_addr(), &me);
    cfg.expect = Some(KnownHost {
        device: identity().device_id(),
        room: mixerlink_crypto::random::room_id().unwrap(),
    });
    assert_eq!(join(cfg).await.unwrap_err(), NetError::DifferentHost);
    // No request: the host never got as far as learning our device key.
    stays_quiet(&mut events, asks).await;
}

// ----- flooding, leaving and coming back -----

#[tokio::test]
async fn coming_back_does_not_refill_the_limits() {
    let mut cfg = host_config();
    cfg.limits.sync_ops = few(5);
    let (room, mut events) = host(cfg).await.unwrap();
    let me = identity();
    let guest = admit(&room, &mut events, &me, Role::CoOp).await;
    let burst = || edits(guest.id, 1..=5);
    guest.room.send_sync(Target::Host, burst()).await.unwrap();
    wait_for!(events, NetEvent::Sync { .. });
    guest.room.close().await;
    wait_for!(events, NetEvent::PeerLeft { .. });

    let (again, mut again_events) = join(join_config(room.local_addr(), &me)).await.unwrap();
    wait_for!(again_events, NetEvent::Joined { .. });
    again.send_sync(Target::Host, burst()).await.unwrap();
    stays_quiet(&mut events, |e| matches!(e, NetEvent::Sync { .. })).await;

    // Somebody else has their own.
    let other = admit(&room, &mut events, &identity(), Role::CoOp).await;
    let msg = edits(other.id, 1..=5);
    other.room.send_sync(Target::Host, msg).await.unwrap();
    wait_for!(events, NetEvent::Sync { from, .. } if from == other.id);
}

#[tokio::test]
async fn whoever_floods_waits_before_coming_back() {
    let wait = Duration::from_secs(2);
    let mut cfg = host_config();
    cfg.limits.control = few(2);
    cfg.limits.abuse_window = Duration::from_millis(200);
    cfg.limits.flood_wait_first = wait;
    let (room, mut events) = host(cfg).await.unwrap();
    let me = identity();
    let guest = admit(&room, &mut events, &me, Role::CoOp).await;
    let flood = async {
        let msg = || ControlMsg::OfferDeclined(OfferId([5; 16]));
        while guest.room.send_control(Target::Host, msg()).await.is_ok() {
            sleep(Duration::from_millis(10)).await;
        }
    };
    let left = async { wait_for!(events, NetEvent::PeerLeft { reason, .. } => reason) };
    let (reason, _) = tokio::join!(left, timeout(PATIENCE, flood));
    assert_eq!(reason, Some(GoodbyeReason::RateLimited));

    let (_early, mut early_events) = join(join_config(room.local_addr(), &me)).await.unwrap();
    let refused = wait_for!(early_events, NetEvent::Refused(reason) => reason);
    assert_eq!(refused, RefuseReason::LockedOut);
    sleep(wait).await;
    let (_later, mut later_events) = join(join_config(room.local_addr(), &me)).await.unwrap();
    wait_for!(later_events, NetEvent::Joined { .. });
}

#[tokio::test]
async fn snapshot_requests_and_transfers_are_limited() {
    let mut cfg = host_config();
    cfg.limits.snapshots = few(2);
    cfg.limits.bulk_opens = few(2);
    let (room, mut events) = host(cfg).await.unwrap();
    let guest = admit(&room, &mut events, &identity(), Role::CoOp).await;
    for _ in 0..3 {
        let msg = SyncMsg::SnapshotRequest;
        guest.room.send_sync(Target::Host, msg).await.unwrap();
    }
    for _ in 0..2 {
        wait_for!(events, NetEvent::Sync { .. });
    }
    stays_quiet(&mut events, |e| matches!(e, NetEvent::Sync { .. })).await;

    // One after the other, so the number of open streams is never the reason.
    for _ in 0..2 {
        let _stream = guest.room.open_bulk(guest.host, OfferId([5; 16])).await;
        wait_for!(events, NetEvent::BulkRequest { .. });
    }
    let _stream = guest.room.open_bulk(guest.host, OfferId([5; 16])).await;
    let bulk = |e: &NetEvent| matches!(e, NetEvent::BulkRequest { .. });
    stays_quiet(&mut events, bulk).await;
}

// ----- crowding the door -----

#[tokio::test]
async fn silent_connections_do_not_keep_others_out() {
    let (room, mut events) = open_room().await;
    let addr = room.local_addr();
    let mut silent = Vec::new();
    for _ in 0..3 {
        silent.push(Wire::silent_from(ELSEWHERE, addr).await);
    }
    // The fourth is refused, and the host hears about it, but only once.
    for _ in 0..5 {
        let client = mixerlink_crypto::tls::client_config().unwrap();
        let endpoint = raw_client_from(ELSEWHERE, client.config);
        let connecting = endpoint.connect(addr, mixerlink_crypto::tls::SERVER_NAME);
        assert!(connecting.unwrap().await.is_err());
    }
    let crowd = wait_for!(events, NetEvent::DoorCrowded { addr } => addr);
    assert_eq!(crowd.ip(), ELSEWHERE);
    let crowded = |e: &NetEvent| matches!(e, NetEvent::DoorCrowded { .. });
    stays_quiet(&mut events, crowded).await;
    // A friend at another address still gets in at once.
    admit(&room, &mut events, &identity(), Role::CoOp).await;
    assert!(silent.iter().all(|wire| wire.conn.close_reason().is_none()));
}

#[tokio::test]
async fn silence_is_cut_short_and_repeated_silence_locks_out() {
    let mut cfg = host_config();
    cfg.limits.first_message_timeout = Duration::from_millis(200);
    cfg.limits.failures_before_lockout = 2;
    let (room, mut events) = host(cfg).await.unwrap();
    let addr = room.local_addr();
    let silence = || async {
        let wire = Wire::silent_from(HOME, addr).await;
        // Much sooner than the 10 s for the whole handshake.
        let closed = timeout(Duration::from_secs(5), wire.conn.closed()).await;
        closed.unwrap();
    };
    // Being slow once is forgiven, and a good try wipes the slate clean.
    for _ in 0..2 {
        silence().await;
        join(join_config(addr, &identity())).await.unwrap();
    }
    silence().await;
    silence().await;
    assert_eq!(
        join(join_config(addr, &identity())).await.unwrap_err(),
        LOCKED
    );
    let crowd = wait_for!(events, NetEvent::DoorCrowded { addr } => addr);
    assert_eq!(crowd.ip(), HOME);
}

// ----- pestering the host with requests -----

#[tokio::test]
async fn one_address_cannot_fill_the_waiting_room() {
    let (room, mut events) = open_room().await;
    let addr = room.local_addr();
    let mut waiting = Vec::new();
    for _ in 0..2 {
        waiting.push(Wire::proven_from(ELSEWHERE, addr, &identity()).await);
        wait_for!(events, NetEvent::JoinRequest { .. });
    }
    let mut third = Wire::proven_from(ELSEWHERE, addr, &identity()).await;
    let answer: HandshakeMsg = read(&mut third.recv, FrameKind::Handshake).await.unwrap();
    assert_eq!(answer, HandshakeMsg::Refused(RefuseReason::RoomFull));
    stays_quiet(&mut events, asks).await;
    admit(&room, &mut events, &identity(), Role::CoOp).await;
}

#[tokio::test]
async fn denied_device_does_not_ask_again_for_a_while() {
    let wait = Duration::from_secs(2);
    let mut cfg = host_config();
    cfg.limits.deny_wait_first = wait;
    let (room, mut events) = host(cfg).await.unwrap();
    let me = identity();
    let (_first, _first_events) = join(join_config(room.local_addr(), &me)).await.unwrap();
    wait_for!(events, NetEvent::JoinRequest { .. });
    room.deny(me.device_id()).await.unwrap();

    let (_again, mut again_events) = join(join_config(room.local_addr(), &me)).await.unwrap();
    let reason = wait_for!(again_events, NetEvent::Refused(reason) => reason);
    assert_eq!(reason, RefuseReason::DeniedByHost);
    stays_quiet(&mut events, asks).await;

    // Later it may ask, and the host may say yes; then it comes and goes freely.
    sleep(wait).await;
    let guest = admit(&room, &mut events, &me, Role::CoOp).await;
    guest.room.close().await;
    wait_for!(events, NetEvent::PeerLeft { .. });
    let (_back, mut back_events) = join(join_config(room.local_addr(), &me)).await.unwrap();
    wait_for!(back_events, NetEvent::Joined { .. });
}
