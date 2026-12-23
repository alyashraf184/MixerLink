//! Keeps `tests/golden_vectors/sysex.json` in step with the Rust codec. The Python
//! script is tested against the same file, which proves both sides agree byte for byte.
//!
//! After an intended format change: `MIXERLINK_UPDATE_GOLDEN=1 cargo test -p mixerlink-proto`.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use mixerlink_proto::bridge::*;
use mixerlink_proto::daw::*;
use mixerlink_proto::sysex::{Reassembler, decode_frame, encode_message};
use serde_json::{Value, json};

fn hex(b: &[u8]) -> String {
    data_encoding::HEXLOWER.encode(b)
}

fn change_json(c: &Change) -> Value {
    let (tag, a, b, cc) = key_to_parts(&c.key).unwrap();
    let (kind, value) = match &c.value {
        ParamValue::Bool(v) => (1, json!(v)),
        ParamValue::Float(v) => (2, json!(v)),
        ParamValue::Int(v) => (3, json!(v)),
        ParamValue::Text(v) => (4, json!(v.as_str())),
        ParamValue::Color(v) => (5, json!(v)),
    };
    json!({"key": [tag, a, b, cc], "guard": c.guard, "kind": kind, "value": value})
}

fn messages() -> Vec<(&'static str, BridgeMsg, Value)> {
    let text = |s: &str| Label::clean(s);
    let long = |s: &str| BridgeText::clean(s);
    let changes = vec![
        Change {
            key: ParamKey::Transport(TransportParam::Tempo),
            guard: 0,
            value: ParamValue::Float(140.5),
        },
        Change {
            key: ParamKey::Mixer {
                track: 7,
                param: MixerParam::Volume,
            },
            guard: 0,
            value: ParamValue::Float(0.8),
        },
        Change {
            key: ParamKey::Mixer {
                track: 3,
                param: MixerParam::EqGain(2),
            },
            guard: 0,
            value: ParamValue::Float(0.25),
        },
        Change {
            key: ParamKey::Channel {
                channel: 5,
                param: ChannelParam::Mute,
            },
            guard: 0xDEAD_BEEF,
            value: ParamValue::Bool(true),
        },
        Change {
            key: ParamKey::Channel {
                channel: 5,
                param: ChannelParam::MixerTarget,
            },
            guard: 0xDEAD_BEEF,
            value: ParamValue::Int(12),
        },
        Change {
            key: ParamKey::Step {
                pattern: 2,
                channel: 1,
                step: 15,
            },
            guard: 1,
            value: ParamValue::Bool(true),
        },
        Change {
            key: ParamKey::Mixer {
                track: 1,
                param: MixerParam::Name,
            },
            guard: 0,
            value: ParamValue::Text(text("Kick é 🥁")),
        },
        Change {
            key: ParamKey::Pattern {
                pattern: 4,
                param: PatternParam::Color,
            },
            guard: 0,
            value: ParamValue::Color(0x00_33_66_FF),
        },
        Change {
            key: ParamKey::Plugin {
                host: PluginHost::MixerSlot { track: 9, slot: 3 },
                param: 300,
            },
            guard: 77,
            value: ParamValue::Float(1.0),
        },
    ];
    let big: Vec<Change> = (0..100)
        .map(|i| Change {
            key: ParamKey::Mixer {
                track: i,
                param: MixerParam::Pan,
            },
            guard: u32::from(i),
            value: ParamValue::Float(-0.5),
        })
        .collect();
    let list = |c: &[Change]| json!({"changes": c.iter().map(change_json).collect::<Vec<_>>()});
    vec![
        (
            "hello",
            BridgeMsg::Hello {
                session: 0x1234_5678,
                app_version: long("0.1.0"),
            },
            json!({"session": 0x1234_5678, "app_version": "0.1.0"}),
        ),
        (
            "ping",
            BridgeMsg::Ping { nonce: 0xFFFF_FFFF },
            json!({"nonce": 0xFFFF_FFFFu32}),
        ),
        ("pong", BridgeMsg::Pong { nonce: 1 }, json!({"nonce": 1})),
        (
            "set_all_kinds",
            BridgeMsg::Set(changes.clone()),
            list(&changes),
        ),
        (
            "changed_multi_frame",
            BridgeMsg::Changed(big.clone()),
            list(&big),
        ),
        ("request_state", BridgeMsg::RequestState, json!({})),
        ("state_begin", BridgeMsg::StateBegin, json!({})),
        ("state_end", BridgeMsg::StateEnd, json!({})),
        ("project_loaded", BridgeMsg::ProjectLoaded, json!({})),
        (
            "jam_note_on",
            BridgeMsg::Jam(JamEvent::NoteOn {
                note: 60,
                velocity: 100,
            }),
            json!({"event": [0, 60, 100]}),
        ),
        (
            "jam_pitch_bend",
            BridgeMsg::Jam(JamEvent::PitchBend(8192)),
            json!({"event": [3, 0, 64]}),
        ),
        (
            "configure",
            BridgeMsg::Configure {
                groups: 0b0111_1111,
            },
            json!({"groups": 0b0111_1111}),
        ),
        (
            "hint",
            BridgeMsg::Hint(long("Synced ✓")),
            json!({"text": "Synced ✓"}),
        ),
        (
            "log",
            BridgeMsg::Log(long("loaded")),
            json!({"text": "loaded"}),
        ),
        (
            "capabilities",
            BridgeMsg::Capabilities(Capabilities {
                session: 9,
                api_version: 38,
                features: feature::TRANSPORT | feature::MIXER | feature::SELECTION,
                script_version: long("0.1.0"),
                fl_version: long("24.1.2"),
            }),
            json!({"session": 9, "api_version": 38, "features": 0x1_0011,
                   "script_version": "0.1.0", "fl_version": "24.1.2"}),
        ),
        (
            "rejected",
            BridgeMsg::Rejected {
                key: ParamKey::Channel {
                    channel: 2,
                    param: ChannelParam::Volume,
                },
                reason: RejectReason::OutOfRange,
            },
            json!({"key": [3, 2, 0, 0], "reason": 1}),
        ),
    ]
}

#[test]
fn golden_vectors_match() {
    let mut out = Vec::new();
    for (i, (name, msg, fields)) in messages().into_iter().enumerate() {
        let (t, body) = msg.encode().unwrap();
        let id = u16::try_from(i * 1000 + 1).unwrap();
        let frames = encode_message(t, id, &body).unwrap();
        // The vector itself must survive the trip back.
        let mut r = Reassembler::default();
        let mut back = None;
        for f in &frames {
            back = r.push(decode_frame(f).unwrap(), 0);
        }
        let (t2, body2) = back.unwrap();
        assert_eq!(BridgeMsg::decode(t2, &body2).unwrap(), msg, "{name}");
        out.push(json!({
            "name": name, "type": t, "msg_id": id, "body": hex(&body), "fields": fields,
            "frames": frames.iter().map(|f| hex(f)).collect::<Vec<_>>(),
        }));
    }
    let good = encode_message(0x02, 1, &[1, 2, 3, 4]).unwrap().remove(0);
    let mut bad_crc = good.clone();
    bad_crc[16] ^= 1;
    let mut high_bit = good.clone();
    high_bit[16] |= 0x80;
    let mut wrong_version = good.clone();
    wrong_version[5] = 2;
    let bad = json!([
        {"name": "bad_crc", "frame": hex(&bad_crc)},
        {"name": "high_bit", "frame": hex(&high_bit)},
        {"name": "truncated", "frame": hex(&good[..good.len() - 4])},
        {"name": "no_end", "frame": hex(&good[..good.len() - 1])},
        {"name": "other_vendor", "frame": "f07e7f0601f7"},
        {"name": "wrong_version", "frame": hex(&wrong_version)},
        {"name": "empty", "frame": ""},
    ]);
    for b in bad.as_array().unwrap() {
        let bytes = data_encoding::HEXLOWER
            .decode(b["frame"].as_str().unwrap().as_bytes())
            .unwrap();
        assert!(decode_frame(&bytes).is_err(), "{}", b["name"]);
    }
    let text = serde_json::to_string_pretty(&json!({"valid": out, "invalid": bad})).unwrap() + "\n";

    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/golden_vectors/sysex.json"
    );
    if std::env::var_os("MIXERLINK_UPDATE_GOLDEN").is_some() {
        std::fs::write(path, &text).unwrap();
    }
    let on_disk = std::fs::read_to_string(path).unwrap().replace("\r\n", "\n");
    assert_eq!(on_disk, text, "golden vectors are out of date");
}
