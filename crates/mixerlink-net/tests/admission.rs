//! Getting into a room, being kept out, and coming back.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::*;
use mixerlink_crypto::tls;
use mixerlink_net::{NetError, NetEvent, NetLimits, Rate, Target, host, join};
use mixerlink_proto::codec::FrameKind;
use mixerlink_proto::control::{ControlMsg, GoodbyeReason, HandshakeMsg, RefuseReason, Role};
use std::collections::HashSet;
use std::time::Duration;
use tokio::time::timeout;

#[tokio::test]
async fn join_and_approve() {
    let (room, mut events) = open_room().await;
    let me = identity();
    let mut guest = admit(&room, &mut events, &me, Role::CoOp).await;
    assert_eq!(guest.room.me(), Some(guest.id));
    assert_eq!(Some(guest.host), room.me());
    assert_eq!(guest.room.room_id(), room.room_id());
    let roster = wait_for!(guest.events, NetEvent::Control { msg: ControlMsg::Roster(r), .. } => r);
    assert_eq!(roster.len(), 2);
    assert_eq!(roster.to_vec(), room.roster());
    assert_eq!(guest.room.roster(), room.roster());

    guest.room.close().await;
    let reason =
        wait_for!(events, NetEvent::PeerLeft { peer, reason } if peer == guest.id => reason);
    assert_eq!(reason, Some(GoodbyeReason::Left));
    wait_for!(guest.events, NetEvent::Disconnected { .. });
    assert_eq!(room.roster().len(), 1);
}

#[tokio::test]
async fn deny() {
    let (room, mut events) = open_room().await;
    let me = identity();
    let (guest, mut guest_events) = join(join_config(room.local_addr(), &me)).await.unwrap();
    wait_for!(events, NetEvent::JoinRequest { .. });
    assert_eq!(guest.me(), None);
    assert_eq!(
        guest
            .send_control(
                Target::Host,
                ControlMsg::PleasePull(mixerlink_proto::OfferId([0; 16]))
            )
            .await,
        Err(NetError::NotJoined)
    );
    room.deny(me.device_id()).await.unwrap();
    let reason = wait_for!(guest_events, NetEvent::Refused(reason) => reason);
    assert_eq!(reason, RefuseReason::DeniedByHost);
    assert_eq!(
        room.deny(me.device_id()).await,
        Err(NetError::UnknownDevice)
    );
}

#[tokio::test]
async fn wrong_code_then_lockout() {
    let (room, mut events) = open_room().await;
    let me = identity();
    for _ in 0..5 {
        let mut cfg = join_config(room.local_addr(), &me);
        cfg.code = wrong_code();
        assert_eq!(
            join(cfg).await.unwrap_err(),
            NetError::Refused(RefuseReason::Auth)
        );
        wait_for!(events, NetEvent::AuthFailed { .. });
    }
    // Now even the right code has to wait.
    assert_eq!(
        join(join_config(room.local_addr(), &me)).await.unwrap_err(),
        NetError::Refused(RefuseReason::LockedOut)
    );
}

#[tokio::test]
async fn lockout_ends() {
    let mut cfg = host_config();
    cfg.limits.failures_before_lockout = 1;
    cfg.limits.lockout_first = Duration::from_millis(200);
    let (room, _events) = host(cfg).await.unwrap();
    let me = identity();
    let mut wrong = join_config(room.local_addr(), &me);
    wrong.code = wrong_code();
    join(wrong).await.unwrap_err();
    timeout(PATIENCE, async {
        while join(join_config(room.local_addr(), &me)).await.is_err() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn too_many_attempts_per_second() {
    let mut cfg = host_config();
    cfg.limits.unauthenticated = Rate {
        per_minute: 1,
        burst: 2,
    };
    let (room, _events) = host(cfg).await.unwrap();
    for _ in 0..2 {
        join(join_config(room.local_addr(), &identity()))
            .await
            .unwrap();
    }
    assert_eq!(
        join(join_config(room.local_addr(), &identity()))
            .await
            .unwrap_err(),
        NetError::Refused(RefuseReason::LockedOut)
    );
}

#[tokio::test]
async fn silent_connections_time_out_and_free_their_place() {
    let mut cfg = host_config();
    cfg.limits.max_unauthenticated = 1;
    cfg.limits.handshake_timeout = Duration::from_millis(400);
    let (room, _events) = host(cfg).await.unwrap();
    let (mut silent, _) = Wire::connect(room.local_addr()).await;
    // The host only sees the stream once something was written on it.
    silent.send.write_all(&[1]).await.unwrap();
    assert_eq!(
        join(join_config(room.local_addr(), &identity()))
            .await
            .unwrap_err(),
        NetError::Refused(RefuseReason::LockedOut)
    );
    timeout(PATIENCE, silent.conn.closed()).await.unwrap();
    timeout(PATIENCE, async {
        while join(join_config(room.local_addr(), &identity()))
            .await
            .is_err()
        {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn unanswered_request_times_out() {
    let mut cfg = host_config();
    cfg.limits.approval_timeout = Duration::from_millis(200);
    let (room, mut events) = host(cfg).await.unwrap();
    let me = identity();
    let (_guest, mut guest_events) = join(join_config(room.local_addr(), &me)).await.unwrap();
    wait_for!(events, NetEvent::JoinRequestGone { device } => assert_eq!(device, me.device_id()));
    let reason = wait_for!(guest_events, NetEvent::Refused(reason) => reason);
    assert_eq!(reason, RefuseReason::Timeout);
    assert_eq!(
        room.approve(me.device_id(), Role::CoOp).await,
        Err(NetError::UnknownDevice)
    );
}

#[tokio::test]
async fn giving_up_withdraws_the_request() {
    let (room, mut events) = open_room().await;
    let (guest, _guest_events) = join(join_config(room.local_addr(), &identity()))
        .await
        .unwrap();
    wait_for!(events, NetEvent::JoinRequest { .. });
    guest.close().await;
    wait_for!(events, NetEvent::JoinRequestGone { .. });
}

#[tokio::test]
async fn newer_request_of_the_same_device_replaces_the_older() {
    let (room, mut events) = open_room().await;
    let me = identity();
    let (_old, mut old_events) = join(join_config(room.local_addr(), &me)).await.unwrap();
    wait_for!(events, NetEvent::JoinRequest { .. });
    let (_new, mut new_events) = join(join_config(room.local_addr(), &me)).await.unwrap();
    wait_for!(events, NetEvent::JoinRequest { .. });
    wait_for!(old_events, NetEvent::Refused(_));
    room.approve(me.device_id(), Role::CoOp).await.unwrap();
    wait_for!(new_events, NetEvent::Joined { .. });
}

#[tokio::test]
async fn at_most_eight_requests_wait() {
    let mut cfg = host_config();
    cfg.limits.max_pending_per_address = 100;
    let (room, mut events) = host(cfg).await.unwrap();
    let mut waiting = Vec::new();
    for _ in 0..8 {
        waiting.push(
            join(join_config(room.local_addr(), &identity()))
                .await
                .unwrap(),
        );
        wait_for!(events, NetEvent::JoinRequest { .. });
    }
    let (_ninth, mut ninth_events) = join(join_config(room.local_addr(), &identity()))
        .await
        .unwrap();
    let reason = wait_for!(ninth_events, NetEvent::Refused(reason) => reason);
    assert_eq!(reason, RefuseReason::RoomFull);
}

#[tokio::test]
async fn room_full() {
    let mut cfg = host_config();
    cfg.limits.max_peers = 2;
    let (room, mut events) = host(cfg).await.unwrap();
    // Both wait at the door, but there is only one place.
    let (a, b) = (identity(), identity());
    let _a = join(join_config(room.local_addr(), &a)).await.unwrap();
    wait_for!(events, NetEvent::JoinRequest { .. });
    let _b = join(join_config(room.local_addr(), &b)).await.unwrap();
    wait_for!(events, NetEvent::JoinRequest { .. });
    room.approve(a.device_id(), Role::CoOp).await.unwrap();
    assert_eq!(
        room.approve(b.device_id(), Role::CoOp).await,
        Err(NetError::RoomFull)
    );
    // A third is told right away.
    let (_c, mut c_events) = join(join_config(room.local_addr(), &identity()))
        .await
        .unwrap();
    let reason = wait_for!(c_events, NetEvent::Refused(reason) => reason);
    assert_eq!(reason, RefuseReason::RoomFull);
}

#[tokio::test]
async fn trusted_device_needs_no_click_but_the_code() {
    let me = identity();
    let mut cfg = host_config();
    cfg.trusted.insert(me.device_id(), Role::Follow);
    let (room, mut events) = host(cfg).await.unwrap();
    let mut wrong = join_config(room.local_addr(), &me);
    wrong.code = wrong_code();
    join(wrong).await.unwrap_err();

    let (_guest, mut guest_events) = join(join_config(room.local_addr(), &me)).await.unwrap();
    let role = wait_for!(guest_events, NetEvent::Joined { role, .. } => role);
    assert_eq!(role, Role::Follow);
    wait_for!(events, NetEvent::PeerJoined { .. });
}

#[tokio::test]
async fn reconnect_keeps_the_peer_id() {
    let (room, mut events) = open_room().await;
    let me = identity();
    let guest = admit(&room, &mut events, &me, Role::Follow).await;
    room.set_role(guest.id, Role::CoOp).await.unwrap();
    guest.room.close().await;
    wait_for!(events, NetEvent::PeerLeft { .. });

    let (_again, mut again_events) = join(join_config(room.local_addr(), &me)).await.unwrap();
    let (id, role) = wait_for!(again_events, NetEvent::Joined { me, role, .. } => (me, role));
    assert_eq!((id, role), (guest.id, Role::CoOp));
}

#[tokio::test]
async fn reconnect_while_the_old_connection_still_looks_alive() {
    let (room, mut events) = open_room().await;
    let me = identity();
    let mut old = admit(&room, &mut events, &me, Role::CoOp).await;
    let (new, mut new_events) = join(join_config(room.local_addr(), &me)).await.unwrap();
    // First the old one leaves, then the new one arrives, with the same id.
    timeout(PATIENCE, async {
        let mut left = false;
        loop {
            match events.recv().await.unwrap() {
                NetEvent::PeerLeft { peer, .. } => {
                    assert_eq!(peer, old.id);
                    left = true;
                }
                NetEvent::PeerJoined { info } => {
                    assert!(left, "joined before the old connection left");
                    assert_eq!(info.id, old.id);
                    break;
                }
                NetEvent::JoinRequest { .. } => panic!("asked again"),
                _ => {}
            }
        }
    })
    .await
    .unwrap();
    wait_for!(old.events, NetEvent::Disconnected { .. });
    wait_for!(new_events, NetEvent::Joined { .. });
    assert_eq!(room.roster().len(), 2);
    new.send_sync(Target::Host, edits(old.id, [1]))
        .await
        .unwrap();
    wait_for!(events, NetEvent::Sync { from, .. } => assert_eq!(from, old.id));
}

#[tokio::test]
async fn kicked_device_must_ask_again() {
    let me = identity();
    let mut cfg = host_config();
    cfg.trusted.insert(me.device_id(), Role::CoOp);
    let (room, mut events) = host(cfg).await.unwrap();
    let (_guest, mut guest_events) = join(join_config(room.local_addr(), &me)).await.unwrap();
    let id = wait_for!(events, NetEvent::PeerJoined { info } => info.id);
    room.remove(id, GoodbyeReason::Kicked).await.unwrap();
    let reason = wait_for!(guest_events, NetEvent::Disconnected { reason } => reason);
    assert_eq!(reason, Some(GoodbyeReason::Kicked));
    let reason = wait_for!(events, NetEvent::PeerLeft { reason, .. } => reason);
    assert_eq!(reason, Some(GoodbyeReason::Kicked));

    let again = admit(&room, &mut events, &me, Role::CoOp).await;
    assert_ne!(again.id, id);
}

#[tokio::test]
async fn banned_device_stays_out() {
    let (room, mut events) = open_room().await;
    let me = identity();
    let mut guest = admit(&room, &mut events, &me, Role::CoOp).await;
    room.remove(guest.id, GoodbyeReason::Banned).await.unwrap();
    let reason = wait_for!(guest.events, NetEvent::Disconnected { reason } => reason);
    assert_eq!(reason, Some(GoodbyeReason::Banned));

    let (_again, mut again_events) = join(join_config(room.local_addr(), &me)).await.unwrap();
    let reason = wait_for!(again_events, NetEvent::Refused(reason) => reason);
    assert_eq!(reason, RefuseReason::Banned);

    // Changing the list at runtime works in both directions.
    room.set_banned(HashSet::new()).unwrap();
    let mut guest = admit(&room, &mut events, &me, Role::CoOp).await;
    room.set_banned(HashSet::from([me.device_id()])).unwrap();
    let reason = wait_for!(guest.events, NetEvent::Disconnected { reason } => reason);
    assert_eq!(reason, Some(GoodbyeReason::Banned));
}

#[tokio::test]
async fn closing_the_room_tells_everybody() {
    let (room, mut events) = open_room().await;
    let mut guest = admit(&room, &mut events, &identity(), Role::CoOp).await;
    room.close().await;
    let reason = wait_for!(guest.events, NetEvent::Disconnected { reason } => reason);
    assert_eq!(reason, Some(GoodbyeReason::RoomClosed));
}

#[tokio::test]
async fn dropping_the_handle_leaves_the_room() {
    let (room, mut events) = open_room().await;
    let guest = admit(&room, &mut events, &identity(), Role::CoOp).await;
    drop(guest.room);
    wait_for!(events, NetEvent::PeerLeft { .. });
}

#[tokio::test]
async fn dead_and_foreign_addresses_are_skipped() {
    let (room, mut events) = open_room().await;
    // Another room answers here, but it has a different code.
    let mut other = host_config();
    other.code = wrong_code();
    let (other, _other_events) = host(other).await.unwrap();
    let mut cfg = join_config(room.local_addr(), &identity());
    cfg.addrs = vec![
        "127.0.0.1:9".parse().unwrap(),
        "[::1]:9".parse().unwrap(),
        other.local_addr(),
        room.local_addr(),
    ];
    let (guest, _guest_events) = join(cfg).await.unwrap();
    assert_eq!(guest.room_id(), room.room_id());
    wait_for!(events, NetEvent::JoinRequest { .. });
}

#[tokio::test]
async fn ipv6() {
    let mut cfg = host_config();
    cfg.bind = "[::1]:0".parse().unwrap();
    // Some computers have IPv6 switched off.
    let Ok((room, mut events)) = host(cfg).await else {
        return;
    };
    admit(&room, &mut events, &identity(), Role::CoOp).await;
}

#[tokio::test]
async fn bad_arguments() {
    let (room, mut events) = open_room().await;
    let mut cfg = host_config();
    cfg.bind = room.local_addr();
    assert!(matches!(host(cfg).await, Err(NetError::Bind(_))));

    let mut nowhere = join_config(room.local_addr(), &identity());
    nowhere.addrs = vec!["0.0.0.0:0".parse().unwrap()];
    assert_eq!(join(nowhere).await.unwrap_err(), NetError::NoAddress);

    let guest = admit(&room, &mut events, &identity(), Role::CoOp).await;
    assert!(room.set_role(guest.id, Role::Host).await.is_err());
    assert!(room.remove(guest.id, GoodbyeReason::Left).await.is_err());
    assert_eq!(
        guest.room.set_role(guest.id, Role::Host).await,
        Err(NetError::HostOnly)
    );
}

// ----- attackers -----

#[derive(Debug)]
struct NoCertificate;

impl rustls::client::ResolvesClientCert for NoCertificate {
    fn resolve(
        &self,
        _: &[&[u8]],
        _: &[rustls::SignatureScheme],
    ) -> Option<std::sync::Arc<rustls::sign::CertifiedKey>> {
        None
    }

    fn has_certs(&self) -> bool {
        false
    }
}

#[tokio::test]
async fn client_without_certificate_is_refused() {
    let (room, _events) = open_room().await;
    let mut config = tls::client_config().unwrap().config;
    config.client_auth_cert_resolver = std::sync::Arc::new(NoCertificate);
    let endpoint = raw_client(config);
    let outcome = timeout(PATIENCE, async {
        // The client may believe it is connected until the host's refusal arrives.
        match endpoint
            .connect(room.local_addr(), tls::SERVER_NAME)
            .unwrap()
            .await
        {
            Ok(conn) => conn.closed().await,
            Err(e) => e,
        }
    });
    let error = outcome.await.unwrap();
    assert!(
        matches!(error, quinn::ConnectionError::ConnectionClosed(_)),
        "{error:?}"
    );
}

#[tokio::test]
async fn other_application_protocol_is_refused() {
    let (room, _events) = open_room().await;
    let mut config = tls::client_config().unwrap().config;
    config.alpn_protocols = vec![b"h3".to_vec()];
    let endpoint = raw_client(config);
    let connecting = endpoint
        .connect(room.local_addr(), tls::SERVER_NAME)
        .unwrap();
    assert!(timeout(PATIENCE, connecting).await.unwrap().is_err());
}

/// Somebody in the middle with a TLS session to each side, forwarding every byte.
#[tokio::test]
async fn man_in_the_middle_is_refused() {
    let (room, mut events) = open_room().await;
    let proxy = raw_server(tls::server_config().unwrap().config);
    let proxy_addr = proxy.local_addr().unwrap();
    let target = room.local_addr();
    tokio::spawn(async move {
        let victim = proxy.accept().await.unwrap().await.unwrap();
        let (mut to_host, _) = Wire::connect(target).await;
        let (mut victim_send, mut victim_recv) = victim.accept_bi().await.unwrap();
        let _ = tokio::join!(
            tokio::io::copy(&mut victim_recv, &mut to_host.send),
            tokio::io::copy(&mut to_host.recv, &mut victim_send),
        );
        victim.closed().await;
    });
    let error = timeout(PATIENCE, join(join_config(proxy_addr, &identity())))
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(error, NetError::Refused(RefuseReason::Auth));
    wait_for!(events, NetEvent::AuthFailed { .. });
    stays_quiet(&mut events, |e| matches!(e, NetEvent::JoinRequest { .. })).await;
}

/// An impostor that does not know the code cannot get the joiner's name or device key.
#[tokio::test]
async fn fake_host_is_refused_by_the_joiner() {
    let mut cfg = host_config();
    cfg.code = wrong_code();
    let (fake, _events) = host(cfg).await.unwrap();
    assert!(
        join(join_config(fake.local_addr(), &identity()))
            .await
            .is_err()
    );

    // This one skips checking the joiner's proof and answers with a made-up one.
    let server = raw_server(tls::server_config().unwrap().config);
    let addr = server.local_addr().unwrap();
    let impostor = tokio::spawn(async move {
        let conn = server.accept().await.unwrap().await.unwrap();
        let (mut send, mut recv) = conn.accept_bi().await.unwrap();
        let hello: HandshakeMsg = read(&mut recv, FrameKind::Handshake).await.unwrap();
        let HandshakeMsg::Hello {
            nonce, mut pake, ..
        } = hello
        else {
            panic!("no hello");
        };
        let mut bytes = pake.to_vec();
        bytes[0] = b'B';
        pake = mixerlink_proto::List::new(bytes).unwrap();
        let reply = HandshakeMsg::HelloReply {
            version: 1,
            room: mixerlink_proto::RoomId([0; 16]),
            nonce,
            pake,
        };
        write(&mut send, FrameKind::Handshake, &reply).await;
        let confirm: HandshakeMsg = read(&mut recv, FrameKind::Handshake).await.unwrap();
        let HandshakeMsg::Confirm { mac } = confirm else {
            panic!("no proof");
        };
        let echo = HandshakeMsg::ConfirmReply { mac };
        write(&mut send, FrameKind::Handshake, &echo).await;
        // Nothing more may come, in particular no identity.
        read::<HandshakeMsg>(&mut recv, FrameKind::Handshake)
            .await
            .unwrap_err();
    });
    assert_eq!(
        join(join_config(addr, &identity())).await.unwrap_err(),
        NetError::HostNotProven
    );
    timeout(PATIENCE, impostor).await.unwrap().unwrap();
}

#[tokio::test]
async fn garbage_instead_of_a_handshake() {
    let (room, mut events) = open_room().await;
    for garbage in [
        &[0xffu8; 64][..],               // absurd length
        &[0, 0, 0, 0],                   // empty frame
        &[3, 0, 0, 0, 0xff, 0xff, 0xff], // unknown message
        &[0x01, 0x10, 0, 0],             // one byte over the 4 KiB limit
    ] {
        let (mut wire, _) = Wire::connect(room.local_addr()).await;
        wire.send.write_all(garbage).await.unwrap();
        timeout(PATIENCE, wire.conn.closed()).await.unwrap();
        wait_for!(events, NetEvent::AuthFailed { .. });
        assert_eq!(room.roster().len(), 1);
        room_forgives(&room).await;
    }
}

/// A successful proof clears the failure counter, so the loop above is not locked out.
async fn room_forgives(room: &mixerlink_net::Room) {
    let (guest, _events) = join(join_config(room.local_addr(), &identity()))
        .await
        .unwrap();
    guest.close().await;
}

#[tokio::test]
async fn no_second_stream_before_admission() {
    let (room, _events) = open_room().await;
    let wire = Wire::proven(room.local_addr(), &identity()).await;
    assert!(timeout(QUIET, wire.conn.open_bi()).await.is_err());
    assert!(timeout(QUIET, wire.conn.open_uni()).await.is_err());
}

#[test]
fn default_limits_match_the_document() {
    let l = NetLimits::default();
    assert_eq!(
        (l.max_pending, l.max_peers, l.max_unauthenticated),
        (8, 8, 32)
    );
    assert_eq!(
        (l.max_pending_per_address, l.max_unauthenticated_per_address),
        (2, 3)
    );
    let (all, each) = (l.unauthenticated, l.unauthenticated_per_address);
    assert_eq!((all.per_minute, all.burst), (1_200, 40));
    assert_eq!((each.per_minute, each.burst), (180, 10));
    assert_eq!((l.snapshots.per_minute, l.snapshots.burst), (30, 10));
    assert_eq!((l.bulk_opens.per_minute, l.bulk_opens.burst), (300, 200));
    let seconds = [
        l.first_message_timeout,
        l.handshake_timeout,
        l.lockout_first,
        l.deny_wait_first,
        l.flood_wait_first,
        l.wait_max,
    ];
    assert_eq!(seconds.map(|s| s.as_secs()), [4, 10, 30, 30, 10, 900]);
    assert_eq!((l.sync_ops.per_minute, l.sync_ops.burst), (90_000, 4_000));
    assert_eq!((l.control.per_minute, l.control.burst), (1_200, 60));
    assert_eq!((l.manifests.per_minute, l.manifests.burst), (6, 6));
    assert_eq!((l.jam.per_minute, l.jam.burst), (30_000, 1_000));
    assert_eq!((l.bulk_streams, l.failures_before_lockout), (4, 5));
}
