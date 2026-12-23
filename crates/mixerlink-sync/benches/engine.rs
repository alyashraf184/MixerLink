#![allow(missing_docs)]
use criterion::{BatchSize, Criterion, Throughput, criterion_group, criterion_main};
use mixerlink_proto::PeerId;
use mixerlink_proto::bridge::Change;
use mixerlink_proto::daw::{MixerParam, ParamKey, ParamValue};
use mixerlink_proto::hlc::Hlc;
use mixerlink_proto::sync_msg::{OpId, SyncOp};
use mixerlink_sync::{SyncConfig, SyncEngine};

const T: u64 = 1_800_000_000_000;

fn engine() -> SyncEngine {
    SyncEngine::new(SyncConfig {
        me: PeerId([1; 16]),
        is_host: false,
        max_rate_hz: 30,
        echo_window_ms: 400,
    })
}

fn benches(c: &mut Criterion) {
    let mut g = c.benchmark_group("engine");
    g.throughput(Throughput::Elements(10_000));

    let sweep: Vec<Change> = (0..10_000_u32)
        .map(|i| Change {
            key: ParamKey::Mixer {
                track: (i % 100) as u16,
                param: MixerParam::Volume,
            },
            guard: 0,
            value: ParamValue::Float((i / 100) as f32 / 100.0),
        })
        .collect();
    // Refused work would look wonderfully fast, so make sure that the work is really done.
    let mut e = engine();
    e.local_changes(sweep.clone(), T);
    assert!(!e.poll(T).is_empty(), "nothing was sent");
    g.bench_function("coalesce_10k_local_changes", |b| {
        b.iter_batched(
            || (engine(), sweep.clone()),
            |(mut e, s)| {
                e.local_changes(s, T);
                (e.poll(T), e)
            },
            BatchSize::LargeInput,
        );
    });

    let ops: Vec<SyncOp> = (0..10_000_u64)
        .map(|i| SyncOp {
            id: OpId {
                origin: PeerId([2; 16]),
                seq: i + 1,
            },
            hlc: Hlc {
                wall_ms: T + i,
                counter: 0,
            },
            key: ParamKey::Step {
                pattern: 1,
                channel: (i / 500) as u16,
                step: (i % 500) as u16,
            },
            value: ParamValue::Bool(true),
            guard: 1,
        })
        .collect();
    let accepted = engine().remote_ops(ops.clone(), T).len();
    assert_eq!(accepted, ops.len(), "the engine refused edits");
    g.bench_function("apply_10k_remote_ops", |b| {
        b.iter_batched(
            || (engine(), ops.clone()),
            |(mut e, o)| {
                e.remote_ops(o, T);
                (e.poll(T), e)
            },
            BatchSize::LargeInput,
        );
    });
    g.finish();
}

criterion_group!(group, benches);
criterion_main!(group);
