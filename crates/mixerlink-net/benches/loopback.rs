//! Round trip of one live edit, and file throughput, over UDP on this computer.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

#[path = "../tests/common/mod.rs"]
mod common;

use common::*;
use criterion::{Criterion, Throughput, criterion_group, criterion_main};
use mixerlink_net::{BulkStream, NetEvent, Target};
use mixerlink_proto::OfferId;
use mixerlink_proto::bulk::{BulkMsg, ChunkData};
use mixerlink_proto::control::Role;
use mixerlink_proto::limits::CHUNK_SIZE;
use mixerlink_proto::sync_msg::SyncMsg;
use std::time::Instant;
use tokio::runtime::Runtime;

/// Joiner → host → joiner, including all checks on both sides.
fn sync_round_trip(c: &mut Criterion) {
    let rt = Runtime::new().unwrap();
    let (room, mut events, mut guest) = rt.block_on(async {
        // The default limit of 1 500 edits per second would slow the measurement down.
        let mut cfg = host_config();
        cfg.limits.sync_ops.per_minute = u32::MAX;
        cfg.limits.sync_ops.burst = u32::MAX;
        let (room, mut events) = mixerlink_net::host(cfg).await.unwrap();
        let guest = admit(&room, &mut events, &identity(), Role::CoOp).await;
        (room, events, guest)
    });
    let me = room.me().unwrap();
    let mut seq = 0u64;
    c.bench_function("sync round trip", |b| {
        b.iter_custom(|rounds| {
            rt.block_on(async {
                let started = Instant::now();
                for _ in 0..rounds {
                    seq += 1;
                    guest
                        .room
                        .send_sync(Target::Host, edits(guest.id, [seq]))
                        .await
                        .unwrap();
                    wait_for!(
                        events,
                        NetEvent::Sync {
                            msg: SyncMsg::Ops(_),
                            ..
                        }
                    );
                    room.send_sync(Target::Peer(guest.id), edits(me, [seq]))
                        .await
                        .unwrap();
                    wait_for!(
                        guest.events,
                        NetEvent::Sync {
                            msg: SyncMsg::Ops(_),
                            ..
                        }
                    );
                }
                started.elapsed()
            })
        });
    });
    rt.block_on(room.close());
}

async fn send_chunks(mut stream: BulkStream, count: u32) -> BulkStream {
    for index in 0..count {
        let data = ChunkData(vec![7; CHUNK_SIZE]);
        stream.send(BulkMsg::Chunk { index, data }).await.unwrap();
    }
    stream
}

fn bulk_throughput(c: &mut Criterion) {
    const CHUNKS: u32 = 64;
    let rt = Runtime::new().unwrap();
    let (room, mut receiver, sender) = rt.block_on(async {
        let (room, mut events) = open_room().await;
        let guest = admit(&room, &mut events, &identity(), Role::CoOp).await;
        let offer = OfferId([1; 16]);
        let receiver = guest.room.open_bulk(guest.host, offer).await.unwrap();
        let sender = wait_for!(events, NetEvent::BulkRequest { stream, .. } => stream);
        // Keep both ends of the room alive for the whole measurement.
        ((room, events, guest), receiver, sender)
    });
    let mut sender = Some(sender);
    let mut group = c.benchmark_group("bulk");
    group.throughput(Throughput::Bytes(u64::from(CHUNKS) * CHUNK_SIZE as u64));
    group.sample_size(20);
    group.bench_function("16 MiB", |b| {
        b.iter(|| {
            rt.block_on(async {
                let sending = tokio::spawn(send_chunks(sender.take().unwrap(), CHUNKS));
                for _ in 0..CHUNKS {
                    receiver.recv().await.unwrap().unwrap();
                }
                sender = Some(sending.await.unwrap());
            });
        });
    });
    group.finish();
    drop((sender, receiver));
    rt.block_on(room.0.close());
}

criterion_group!(benches, sync_round_trip, bulk_throughput);
criterion_main!(benches);
