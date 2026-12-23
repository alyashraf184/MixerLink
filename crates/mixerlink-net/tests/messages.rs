//! What happens to messages once people are in the room.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::*;
use mixerlink_net::{NetError, NetEvent, Rate, Target, host};
use mixerlink_proto::bulk::{BulkMsg, ChunkData, chunk_count, chunk_len};
use mixerlink_proto::codec::FrameKind;
use mixerlink_proto::control::{ControlMsg, GoodbyeReason, Note, PeerStatus, Role, StreamOpen};
use mixerlink_proto::limits::CHUNK_SIZE;
use mixerlink_proto::manifest::{PluginEntry, PluginFormat, PluginKind, SetupManifest};
use mixerlink_proto::sync_msg::SyncMsg;
use mixerlink_proto::{ContentHash, List, OfferId, PeerId, Text};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::time::timeout;

const OFFER: OfferId = OfferId([5; 16]);

fn left(event: &NetEvent) -> bool {
    matches!(event, NetEvent::PeerLeft { .. })
}

async fn left_reason(events: &mut Events, who: PeerId) -> Option<GoodbyeReason> {
    wait_for!(events, NetEvent::PeerLeft { peer, reason } if peer == who => reason)
}

#[tokio::test]
async fn three_peers_and_a_broadcast() {
    let (room, mut events) = open_room().await;
    let mut a = admit(&room, &mut events, &identity(), Role::CoOp).await;
    let mut b = admit(&room, &mut events, &identity(), Role::CoOp).await;
    let mut c = admit(&room, &mut events, &identity(), Role::Follow).await;
    for guest in [&mut a, &mut b, &mut c] {
        wait_for!(guest.events, NetEvent::Control { msg: ControlMsg::Roster(r), .. } if r.len() == 4);
    }

    let msg = edits(a.id, [1, 2, 3]);
    a.room.send_sync(Target::Host, msg.clone()).await.unwrap();
    let got = wait_for!(events, NetEvent::Sync { from, msg } if from == a.id => msg);
    assert_eq!(got, msg);
    // The app forwards; net only delivers.
    room.send_sync(Target::AllExcept(a.id), got).await.unwrap();
    for guest in [&mut b, &mut c] {
        let got =
            wait_for!(guest.events, NetEvent::Sync { from, msg } if from == guest.host => msg);
        assert_eq!(got, msg);
    }
    stays_quiet(&mut a.events, |e| matches!(e, NetEvent::Sync { .. })).await;

    room.send_sync(Target::Peer(b.id), SyncMsg::SnapshotBegin { total: 0 })
        .await
        .unwrap();
    wait_for!(
        b.events,
        NetEvent::Sync {
            msg: SyncMsg::SnapshotBegin { .. },
            ..
        }
    );
    assert_eq!(
        room.send_sync(Target::Peer(PeerId([0; 16])), SyncMsg::SnapshotEnd)
            .await,
        Err(NetError::UnknownPeer)
    );
    assert_eq!(
        a.room.send_sync(Target::Peer(b.id), edits(a.id, [4])).await,
        Err(NetError::UnknownPeer)
    );
}

#[tokio::test]
async fn status_and_roles_reach_everybody() {
    let (room, mut events) = open_room().await;
    let mut a = admit(&room, &mut events, &identity(), Role::Follow).await;
    let mut b = admit(&room, &mut events, &identity(), Role::Follow).await;
    let status = PeerStatus {
        paused: true,
        dry_run: false,
        bridge_connected: true,
    };
    a.room.set_status(status).await.unwrap();
    wait_for!(events, NetEvent::Control { msg: ControlMsg::Status(s), .. } => assert_eq!(s, status));
    room.set_status(status).await.unwrap();
    room.set_role(a.id, Role::CoOp).await.unwrap();
    let expected = room.roster();
    assert!(expected.iter().filter(|p| p.status == status).count() == 2);
    for guest in [&mut a, &mut b] {
        wait_for!(guest.events, NetEvent::Control { msg: ControlMsg::Roster(r), .. } if r.to_vec() == expected);
    }
}

#[tokio::test]
async fn connection_quality_is_reported() {
    let mut cfg = host_config();
    cfg.limits.stats_interval = Duration::from_millis(50);
    let (room, mut events) = host(cfg).await.unwrap();
    let mut guest = admit(&room, &mut events, &identity(), Role::CoOp).await;
    let stats =
        wait_for!(guest.events, NetEvent::Control { msg: ControlMsg::PeerStats(s), .. } => s);
    assert_eq!(stats[0].id, guest.id);
    assert_eq!(room.stats()[0].id, guest.id);
    assert_eq!(guest.room.stats().len(), 1);
}

#[tokio::test]
async fn follower_cannot_edit() {
    let (room, mut events) = open_room().await;
    let guest = admit(&room, &mut events, &identity(), Role::Follow).await;
    guest
        .room
        .send_sync(Target::Host, edits(guest.id, [1]))
        .await
        .unwrap();
    // Same stream, so when this arrives the edit has been dealt with.
    guest
        .room
        .send_sync(Target::Host, SyncMsg::SnapshotRequest)
        .await
        .unwrap();
    let first = wait_for!(events, NetEvent::Sync { msg, .. } => msg);
    assert_eq!(first, SyncMsg::SnapshotRequest);
    assert_eq!(room.dropped_messages(guest.id), 1);

    room.set_role(guest.id, Role::CoOp).await.unwrap();
    guest
        .room
        .send_sync(Target::Host, edits(guest.id, [2]))
        .await
        .unwrap();
    wait_for!(
        events,
        NetEvent::Sync {
            msg: SyncMsg::Ops(_),
            ..
        }
    );
}

#[tokio::test]
async fn speaking_for_others_disconnects() {
    let (room, mut events) = open_room().await;
    let other = PeerId([9; 16]);
    let note = ControlMsg::Note {
        origin: other,
        text: Note::clean("hello"),
    };

    let mut guest = admit(&room, &mut events, &identity(), Role::CoOp).await;
    guest
        .room
        .send_sync(Target::Host, edits(other, [1]))
        .await
        .unwrap();
    let expected = Some(GoodbyeReason::ProtocolError);
    assert_eq!(left_reason(&mut events, guest.id).await, expected);
    let reason = wait_for!(guest.events, NetEvent::Disconnected { reason } => reason);
    assert_eq!(reason, expected);

    let guest = admit(&room, &mut events, &identity(), Role::CoOp).await;
    guest.room.send_control(Target::Host, note).await.unwrap();
    assert_eq!(left_reason(&mut events, guest.id).await, expected);

    let guest = admit(&room, &mut events, &identity(), Role::CoOp).await;
    guest
        .room
        .send_manifest(Target::Host, other, Arc::new(SetupManifest::default()))
        .await
        .unwrap();
    assert_eq!(left_reason(&mut events, guest.id).await, expected);
}

#[tokio::test]
async fn broken_frames_disconnect() {
    let (room, mut events) = open_room().await;
    let too_long = (FrameKind::Control.max_len() as u32 + 1).to_le_bytes();
    for bad in [&too_long[..], &[0xff; 32], &[2, 0, 0, 0, 0xee, 0xee]] {
        // On the control stream ...
        let (mut wire, id) = Wire::admitted(&room, &mut events, Role::CoOp).await;
        wire.send.write_all(bad).await.unwrap();
        let expected = Some(GoodbyeReason::ProtocolError);
        assert_eq!(left_reason(&mut events, id).await, expected);

        // ... and on the sync stream.
        let (wire, id) = Wire::admitted(&room, &mut events, Role::CoOp).await;
        let (mut send, _recv) = wire.conn.open_bi().await.unwrap();
        write(&mut send, FrameKind::Handshake, &StreamOpen::Sync).await;
        send.write_all(bad).await.unwrap();
        assert_eq!(left_reason(&mut events, id).await, expected);
    }
}

#[tokio::test]
async fn second_sync_stream_disconnects() {
    let (room, mut events) = open_room().await;
    let (wire, id) = Wire::admitted(&room, &mut events, Role::CoOp).await;
    let mut streams = Vec::new();
    for _ in 0..2 {
        let (mut send, recv) = wire.conn.open_bi().await.unwrap();
        write(&mut send, FrameKind::Handshake, &StreamOpen::Sync).await;
        streams.push((send, recv));
    }
    let expected = Some(GoodbyeReason::ProtocolError);
    assert_eq!(left_reason(&mut events, id).await, expected);
}

#[tokio::test]
async fn long_flood_disconnects() {
    let mut cfg = host_config();
    cfg.limits.control = Rate {
        per_minute: 60,
        burst: 2,
    };
    cfg.limits.abuse_window = Duration::from_millis(300);
    let (room, mut events) = host(cfg).await.unwrap();
    let guest = admit(&room, &mut events, &identity(), Role::CoOp).await;
    let flood = async {
        while guest
            .room
            .send_control(Target::Host, ControlMsg::OfferDeclined(OFFER))
            .await
            .is_ok()
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    let flooding = timeout(PATIENCE, flood);
    let (reason, _) = tokio::join!(left_reason(&mut events, guest.id), flooding);
    assert_eq!(reason, Some(GoodbyeReason::RateLimited));
}

#[tokio::test]
async fn slow_reader_is_disconnected_and_others_are_not() {
    let mut cfg = host_config();
    cfg.limits.sync_queue_bytes = 256 * 1024;
    let (room, mut events) = host(cfg).await.unwrap();
    let mut good = admit(&room, &mut events, &identity(), Role::CoOp).await;
    // Opens the sync stream but never reads from it.
    let (wire, slow) = Wire::admitted(&room, &mut events, Role::CoOp).await;
    let (mut send, _recv) = wire.conn.open_bi().await.unwrap();
    write(&mut send, FrameKind::Handshake, &StreamOpen::Sync).await;

    let mut seq = 0u64;
    let reason = timeout(PATIENCE, async {
        loop {
            let batch = edits(room.me().unwrap(), seq + 1..=seq + 256);
            seq += 256;
            room.send_sync(Target::All, batch).await.unwrap();
            // The good peer keeps up all the time.
            wait_for!(good.events, NetEvent::Sync { msg: SyncMsg::Ops(ops), .. } if ops[255].id.seq == seq);
            while let Ok(event) = events.try_recv() {
                if let NetEvent::PeerLeft { peer, reason } = event {
                    assert_eq!(peer, slow);
                    return reason;
                }
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(reason, Some(GoodbyeReason::RateLimited));
    assert_eq!(room.roster().len(), 2);
}

fn big_manifest() -> SetupManifest {
    let plugin = |i: usize| PluginEntry {
        name: Text::clean(&format!("Plugin number {i}")),
        vendor: Some(Text::clean("Some vendor")),
        version: Some(Text::clean("1.2.3")),
        format: PluginFormat::Vst3,
        kind: PluginKind::Effect,
        class_id: Some(Text::clean(&"0123456789ABCDEF".repeat(2))),
        is_64_bit: Some(true),
        location: Some(Text::clean(&"x".repeat(200))),
    };
    SetupManifest {
        plugins: List::new((0..4_000).map(plugin).collect()).unwrap(),
        ..SetupManifest::default()
    }
}

#[tokio::test]
async fn manifests_travel_both_ways() {
    let (room, mut events) = open_room().await;
    let mut a = admit(&room, &mut events, &identity(), Role::Inspector).await;
    let mut b = admit(&room, &mut events, &identity(), Role::CoOp).await;
    let sent = Arc::new(big_manifest());
    a.room
        .send_manifest(Target::Host, a.id, Arc::clone(&sent))
        .await
        .unwrap();
    let (from, owner, got) =
        wait_for!(events, NetEvent::Manifest { from, owner, manifest } => (from, owner, manifest));
    assert_eq!((from, owner), (a.id, a.id));
    assert_eq!(got, *sent);

    room.send_manifest(Target::All, a.id, sent.clone())
        .await
        .unwrap();
    let (from, owner, got) = wait_for!(b.events, NetEvent::Manifest { from, owner, manifest } => (from, owner, manifest));
    assert_eq!((from, owner), (b.host, a.id));
    assert_eq!(got, *sent);
    stays_quiet(&mut a.events, |e| matches!(e, NetEvent::Manifest { .. })).await;
    stays_quiet(&mut events, left).await;
}

#[tokio::test]
async fn seventh_manifest_in_a_minute_is_dropped() {
    let (room, mut events) = open_room().await;
    let guest = admit(&room, &mut events, &identity(), Role::CoOp).await;
    for _ in 0..7 {
        guest
            .room
            .send_manifest(Target::Host, guest.id, Arc::new(SetupManifest::default()))
            .await
            .unwrap();
    }
    for _ in 0..6 {
        wait_for!(events, NetEvent::Manifest { .. });
    }
    stays_quiet(&mut events, |e| {
        matches!(e, NetEvent::Manifest { .. }) || left(e)
    })
    .await;
}

/// Serves `size` bytes the way the app does: header, wait for the wish, chunks, done.
async fn serve_file(mut events: Events, size: u64) -> Events {
    let mut stream = wait_for!(events, NetEvent::BulkRequest { offer, stream, .. } => {
        assert_eq!(offer, OFFER);
        stream
    });
    let hashes = vec![ContentHash([1; 32]); chunk_count(size)];
    let header = BulkMsg::Header {
        size,
        hash: ContentHash([2; 32]),
        chunk_hashes: List::new(hashes).unwrap(),
    };
    stream.send(header).await.unwrap();
    let Some(BulkMsg::Want(ranges)) = stream.recv().await.unwrap() else {
        panic!("no wish");
    };
    for (start, count) in ranges {
        for index in start..start + count {
            let data = ChunkData(vec![index as u8; chunk_len(size, index).unwrap()]);
            stream.send(BulkMsg::Chunk { index, data }).await.unwrap();
        }
    }
    stream.send(BulkMsg::Done).await.unwrap();
    stream.finish().await.unwrap();
    events
}

async fn fetch_file(room: &mixerlink_net::Room, from: PeerId) -> u64 {
    let mut stream = room.open_bulk(from, OFFER).await.unwrap();
    let Some(BulkMsg::Header { size, .. }) = stream.recv().await.unwrap() else {
        panic!("no header");
    };
    let all = List::new(vec![(0, chunk_count(size) as u32)]).unwrap();
    stream.send(BulkMsg::Want(all)).await.unwrap();
    let mut got = 0u64;
    let mut next = 0u32;
    loop {
        match stream.recv().await.unwrap() {
            Some(BulkMsg::Chunk { index, data }) => {
                assert_eq!(index, next);
                assert!(data.0.iter().all(|b| *b == index as u8));
                got += data.0.len() as u64;
                next += 1;
            }
            Some(BulkMsg::Done) => break,
            other => panic!("unexpected {other:?}"),
        }
    }
    stream.finish().await.unwrap();
    got
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn file_transfer_does_not_slow_down_edits() {
    const SIZE: u64 = 40 * 1024 * 1024 + 123;
    let (room, mut events) = open_room().await;
    let mut a = admit(&room, &mut events, &identity(), Role::CoOp).await;
    let mut b = admit(&room, &mut events, &identity(), Role::CoOp).await;
    let owner = tokio::spawn(serve_file(events, SIZE));

    let host = a.host;
    let fetching = {
        let room = a.room.clone();
        tokio::spawn(async move { fetch_file(&room, host).await })
    };
    // Meanwhile edits go from the host to both.
    let me = room.me().unwrap();
    let mut slowest = Duration::ZERO;
    let mut rounds = 0u64;
    while !fetching.is_finished() || rounds < 20 {
        rounds += 1;
        let started = Instant::now();
        room.send_sync(Target::All, edits(me, [rounds]))
            .await
            .unwrap();
        for guest in [&mut a, &mut b] {
            wait_for!(guest.events, NetEvent::Sync { msg: SyncMsg::Ops(ops), .. } if ops[0].id.seq == rounds);
        }
        slowest = slowest.max(started.elapsed());
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(timeout(PATIENCE, fetching).await.unwrap().unwrap(), SIZE);
    timeout(PATIENCE, owner).await.unwrap().unwrap();
    // Far above the usual few milliseconds, but far below the length of the transfer
    // on a slow network, and safe on a busy test machine.
    assert!(slowest < Duration::from_millis(500), "{slowest:?}");
}

#[tokio::test]
async fn host_can_fetch_from_a_joiner() {
    let (room, mut events) = open_room().await;
    let guest = admit(&room, &mut events, &identity(), Role::CoOp).await;
    let owner = tokio::spawn(serve_file(guest.events, 3 * CHUNK_SIZE as u64));
    let got = timeout(PATIENCE, fetch_file(&room, guest.id))
        .await
        .unwrap();
    assert_eq!(got, 3 * CHUNK_SIZE as u64);
    timeout(PATIENCE, owner).await.unwrap().unwrap();
}

#[tokio::test]
async fn cancelled_transfer_is_an_error_not_an_end() {
    let (room, mut events) = open_room().await;
    let guest = admit(&room, &mut events, &identity(), Role::CoOp).await;
    let mut stream = guest.room.open_bulk(guest.host, OFFER).await.unwrap();
    let served = wait_for!(events, NetEvent::BulkRequest { stream, .. } => stream);
    drop(served);
    let error = timeout(PATIENCE, stream.recv()).await.unwrap().unwrap_err();
    assert_eq!(error, NetError::StreamReset);
}

#[tokio::test]
async fn at_most_four_transfers_at_once() {
    let (room, mut events) = open_room().await;
    let guest = admit(&room, &mut events, &identity(), Role::CoOp).await;
    let mut streams = Vec::new();
    for _ in 0..4 {
        streams.push(guest.room.open_bulk(guest.host, OFFER).await.unwrap());
        streams.push(wait_for!(events, NetEvent::BulkRequest { stream, .. } => stream));
    }
    assert_eq!(
        guest
            .room
            .open_bulk(guest.host, OFFER)
            .await
            .map(|_| ())
            .unwrap_err(),
        NetError::TooManyStreams
    );
    // Finished ones make room for new ones.
    drop(streams);
    let _next = guest.room.open_bulk(guest.host, OFFER).await.unwrap();
    wait_for!(events, NetEvent::BulkRequest { .. });
}
