#![allow(clippy::unwrap_used, missing_docs)]
use criterion::{Criterion, criterion_group, criterion_main};
use mixerlink_proto::bridge::{BridgeMsg, Change};
use mixerlink_proto::daw::{MixerParam, ParamKey, ParamValue};
use mixerlink_proto::sysex::{decode_frame, encode_message};
use std::hint::black_box;

fn bench(c: &mut Criterion) {
    let msg = BridgeMsg::Set(vec![Change {
        key: ParamKey::Mixer {
            track: 3,
            param: MixerParam::Volume,
        },
        guard: 0,
        value: ParamValue::Float(0.5),
    }]);
    let encode = || {
        let (t, body) = msg.encode().unwrap();
        encode_message(t, 1, &body).unwrap()
    };
    c.bench_function("sysex_encode_one_fader_move", |b| {
        b.iter(|| black_box(encode()))
    });
    let frame = encode().remove(0);
    c.bench_function("sysex_decode_one_fader_move", |b| {
        b.iter(|| {
            let f = decode_frame(black_box(&frame)).unwrap();
            BridgeMsg::decode(f.msg_type, &f.payload).unwrap()
        });
    });
}
criterion_group!(benches, bench);
criterion_main!(benches);
