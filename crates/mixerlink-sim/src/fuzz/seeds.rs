//! Valid input for every target. Damaging something valid gets much deeper into a decoder
//! than random bytes, which already fail at the first check.

use mixerlink_proto::bridge::{BridgeMsg, Capabilities, Change, RejectReason};
use mixerlink_proto::bulk::{BulkMsg, BulkRefusal, ChunkData};
use mixerlink_proto::codec::{FrameKind, encode_frame};
use mixerlink_proto::control::{
    ControlMsg, FileOffer, GoodbyeReason, HandshakeMsg, Note, OfferKind, PeerInfo, PeerStat,
    PeerStatus, RefuseReason, Role, StreamOpen,
};
use mixerlink_proto::daw::{
    ChannelParam, JamEvent, MixerParam, ParamKey, ParamValue, PatternParam, PlaylistParam,
    PluginHost, TransportParam,
};
use mixerlink_proto::hlc::Hlc;
use mixerlink_proto::invite::{Invite, RoomCode};
use mixerlink_proto::manifest::{FlInstall, PluginEntry, PluginFormat, PluginKind, SetupManifest};
use mixerlink_proto::path_rules::SafeRelPath;
use mixerlink_proto::sync_msg::{OpId, SyncMsg, SyncOp};
use mixerlink_proto::{ContentHash, DeviceId, List, OfferId, PeerId, RoomId, Text};
use serde::Serialize;
use serde_json::Value;
use std::net::SocketAddr;

const GOLDEN: &str = include_str!("../../../../tests/golden_vectors/sysex.json");
const MODULEINFO: [&[u8]; 2] = [
    include_bytes!("../../../../tests/fixtures/moduleinfo_relaxed.json"),
    include_bytes!("../../../../tests/fixtures/moduleinfo_broken.json"),
];
const NFO: &[u8] = include_bytes!("../../../../tests/fixtures/plugin_database.nfo");

const ME: PeerId = PeerId([1; 16]);

pub(super) fn of(target: &str) -> Vec<Vec<u8>> {
    match target {
        "handshake" => frames(FrameKind::Handshake, &handshakes()),
        "stream-open" => frames(
            FrameKind::Handshake,
            &[
                StreamOpen::Sync,
                StreamOpen::Manifest { peer: ME },
                StreamOpen::Bulk {
                    offer: OfferId([2; 16]),
                },
            ],
        ),
        "control" => frames(FrameKind::Control, &controls()),
        "sync" => frames(FrameKind::Sync, &syncs()),
        "manifest" => frames(FrameKind::Manifest, &[manifest(3), manifest(200)]),
        "bulk" => frames(FrameKind::Bulk, &bulks()),
        "sysex-frame" => golden_frames().into_iter().flatten().collect(),
        "sysex-stream" => {
            let mut all: Vec<_> = golden_frames().into_iter().map(|f| f.concat()).collect();
            all.push(all.concat());
            all
        }
        "sysex-message" => {
            let long = (0..5_000u32).map(|i| (i % 251) as u8);
            vec![vec![1, 2], b"\x10\x05hello".to_vec(), long.collect()]
        }
        "bridge-body" => bridge_bodies(),
        "room-code" => texts(&["K7QF-9M2X-TR4B", "k7qf 9m2x tr4b", "oil0 1234-5678"]),
        "invite" => invites().iter().filter_map(encoded_invite).collect(),
        "invite-body" => {
            let bodies = frames(FrameKind::Handshake, &invites());
            bodies
                .iter()
                .filter_map(|f| f.get(4..))
                .map(<[u8]>::to_vec)
                .collect()
        }
        "path" | "sandbox" => texts(&[
            "Kick.wav",
            "Drums/Kick 01.wav",
            "a/b/c/d/e/f/g/loop.ogg",
            "My Song.flp",
            "Ünïcode – ドラム.wav",
        ]),
        "text" => texts(&[
            "Lead",
            "Ünïcode – ドラム",
            "two\nlines",
            "",
            &"long ".repeat(80),
        ]),
        "flp" => vec![project(), project().repeat(3)],
        "nfo" => vec![NFO.to_vec()],
        "moduleinfo" => MODULEINFO.map(<[u8]>::to_vec).to_vec(),
        "pe" => vec![program(true), program(false)],
        "names" => texts(&[
            "Serum_x64",
            "FabFilter Pro-Q 3 (VST3)",
            "1.3.5.7",
            "v24.1.2 [build 4394]",
            "The Example Audio Company",
            "{01234567-89AB-CDEF-0123-456789ABCDEF}",
        ]),
        "manifest-json" => [manifest(0), manifest(3)]
            .iter()
            .filter_map(|m| serde_json::to_vec(m).ok())
            .collect(),
        "compare" => texts(&[
            "7\x02Serum|Xfer Records|1.3.5|0123456789ABCDEF0123456789ABCDEF\n\
             1\x06Serum_x64|Xfer|1.4\n2\x07Vital||1.5.5\n4\x01Fruity Limiter",
        ]),
        "redact" => texts(&[
            "C:\\Users\\Zaphod\\Documents\\song.flp",
            "error on HEARTOFGOLD for zaphod at 192.168.1.20:47800",
            "\\\\?\\C:\\USERS\\ZAPHOD\\x and [fe80::1]:80",
        ]),
        _ => Vec::new(),
    }
}

fn texts(all: &[&str]) -> Vec<Vec<u8>> {
    all.iter().map(|t| t.as_bytes().to_vec()).collect()
}

fn frames<T: Serialize>(kind: FrameKind, all: &[T]) -> Vec<Vec<u8>> {
    all.iter()
        .filter_map(|m| encode_frame(kind, m).ok())
        .collect()
}

fn hex(text: &str) -> Vec<u8> {
    let digits: Vec<u8> = text
        .chars()
        .filter_map(|c| c.to_digit(16))
        .filter_map(|d| u8::try_from(d).ok())
        .collect();
    let pairs = digits.as_chunks::<2>().0.iter();
    pairs.map(|[high, low]| (high << 4) | low).collect()
}

/// The messages that both the Rust and the Python side are tested against.
fn golden(part: &str) -> Vec<Value> {
    let all: Value = serde_json::from_str(GOLDEN).unwrap_or_default();
    all.get(part)
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

fn golden_frames() -> Vec<Vec<Vec<u8>>> {
    let valid = golden("valid").into_iter().map(|message| {
        let frames = message.get("frames").and_then(Value::as_array).cloned();
        let frames = frames.unwrap_or_default();
        frames.iter().filter_map(Value::as_str).map(hex).collect()
    });
    let invalid = golden("invalid").into_iter().filter_map(|m| {
        let frame = m.get("frame").and_then(Value::as_str)?;
        Some(vec![hex(frame)])
    });
    valid.chain(invalid).collect()
}

fn bridge_bodies() -> Vec<Vec<u8>> {
    let golden = golden("valid").into_iter().filter_map(|m| {
        let msg_type = u8::try_from(m.get("type")?.as_u64()?).ok()?;
        let mut body = vec![msg_type];
        body.extend(hex(m.get("body")?.as_str()?));
        Some(body)
    });
    let own = [
        BridgeMsg::Capabilities(Capabilities {
            session: 1,
            api_version: 38,
            features: 0xFF,
            script_version: Text::clean("0.1.0"),
            fl_version: Text::clean("24.1.2.4394"),
        }),
        BridgeMsg::Rejected {
            key: ParamKey::SelectedPattern,
            reason: RejectReason::GuardMismatch,
        },
        BridgeMsg::Jam(JamEvent::PitchBend(8_192)),
        BridgeMsg::Set(
            controls_and_values()
                .into_iter()
                .map(|(key, value)| Change {
                    key,
                    guard: 7,
                    value,
                })
                .collect(),
        ),
    ];
    let own = own
        .iter()
        .filter_map(|m| m.encode().ok())
        .map(|(t, mut body)| {
            body.insert(0, t);
            body
        });
    own.chain(golden).collect()
}

/// One control of every kind.
fn controls_and_values() -> Vec<(ParamKey, ParamValue)> {
    vec![
        (
            ParamKey::Transport(TransportParam::Tempo),
            ParamValue::Float(128.0),
        ),
        (
            ParamKey::Transport(TransportParam::Playing),
            ParamValue::Bool(true),
        ),
        (
            ParamKey::Mixer {
                track: 3,
                param: MixerParam::Volume,
            },
            ParamValue::Float(0.8),
        ),
        (
            ParamKey::Mixer {
                track: 126,
                param: MixerParam::Color,
            },
            ParamValue::Color(0x12_34_56),
        ),
        (
            ParamKey::Channel {
                channel: 5,
                param: ChannelParam::Name,
            },
            ParamValue::Text(Text::clean("Kick ドラム")),
        ),
        (
            ParamKey::Channel {
                channel: 5,
                param: ChannelParam::MixerTarget,
            },
            ParamValue::Int(9),
        ),
        (
            ParamKey::Step {
                pattern: 1,
                channel: 2,
                step: 15,
            },
            ParamValue::Bool(true),
        ),
        (
            ParamKey::Pattern {
                pattern: 2,
                param: PatternParam::Name,
            },
            ParamValue::Text(Text::clean("Chorus")),
        ),
        (
            ParamKey::Playlist {
                track: 500,
                param: PlaylistParam::Mute,
            },
            ParamValue::Bool(false),
        ),
        (
            ParamKey::Plugin {
                host: PluginHost::MixerSlot { track: 1, slot: 9 },
                param: 4_239,
            },
            ParamValue::Float(1.0),
        ),
        (ParamKey::SelectedChannel, ParamValue::Int(4)),
    ]
}

fn handshakes() -> Vec<HandshakeMsg> {
    vec![
        HandshakeMsg::Hello {
            version: 1,
            nonce: [3; 32],
            pake: List::truncated(vec![4; 33]),
        },
        HandshakeMsg::HelloReply {
            version: 1,
            room: RoomId([5; 16]),
            nonce: [6; 32],
            pake: List::truncated(vec![7; 33]),
        },
        HandshakeMsg::Confirm { mac: [8; 32] },
        HandshakeMsg::ConfirmReply { mac: [9; 32] },
        HandshakeMsg::Identity {
            public_key: [1; 32],
            signature: List::truncated(vec![2; 64]),
            name: Text::clean("blob"),
        },
        HandshakeMsg::Pending,
        HandshakeMsg::Approved {
            your_id: ME,
            role: Role::CoOp,
            room_name: Text::clean("My room"),
        },
        HandshakeMsg::Refused(RefuseReason::LockedOut),
    ]
}

fn controls() -> Vec<ControlMsg> {
    let person = |n: u8, role| PeerInfo {
        id: PeerId([n; 16]),
        device: DeviceId([n; 32]),
        name: Text::clean("Somebody"),
        role,
        status: PeerStatus::default(),
    };
    let mut all = vec![
        ControlMsg::Roster(List::truncated(vec![
            person(1, Role::Host),
            person(2, Role::CoOp),
            person(3, Role::Inspector),
        ])),
        ControlMsg::PeerStats(List::truncated(vec![PeerStat {
            id: ME,
            rtt_ms: 12,
            loss_permille: 3,
        }])),
        ControlMsg::Status(PeerStatus::default()),
        ControlMsg::OfferDeclined(OfferId([2; 16])),
        ControlMsg::PleasePull(OfferId([2; 16])),
        ControlMsg::Note {
            origin: ME,
            text: Note::clean("the drop is too loud"),
        },
        ControlMsg::Goodbye(GoodbyeReason::Left),
    ];
    for (kind, path) in [
        (OfferKind::Sample, "Drums/Kick.wav"),
        (OfferKind::Checkpoint, "Song.flp"),
    ] {
        if let Ok(path) = SafeRelPath::parse(path) {
            all.push(ControlMsg::Offer(FileOffer {
                id: OfferId([2; 16]),
                owner: ME,
                kind,
                path,
                size: 1_000_000,
                hash: ContentHash([3; 32]),
                note: Note::clean("new version"),
                fl_version: Some(Text::clean("24.1.2")),
                created_unix_ms: 1_700_000_000_000,
            }));
        }
    }
    all
}

fn syncs() -> Vec<SyncMsg> {
    let ops: Vec<SyncOp> = (1u64..)
        .zip(controls_and_values())
        .map(|(seq, (key, value))| SyncOp {
            id: OpId { origin: ME, seq },
            hlc: Hlc {
                wall_ms: 1_700_000_000_000 + seq,
                counter: 1,
            },
            key,
            value,
            guard: 5,
        })
        .collect();
    vec![
        SyncMsg::Ops(List::truncated(ops.clone())),
        SyncMsg::SnapshotRequest,
        SyncMsg::SnapshotBegin { total: 300 },
        SyncMsg::SnapshotChunk(List::truncated(vec![ops; 20].concat())),
        SyncMsg::SnapshotEnd,
        SyncMsg::Jam {
            origin: ME,
            event: JamEvent::NoteOn {
                note: 60,
                velocity: 100,
            },
        },
    ]
}

fn bulks() -> Vec<BulkMsg> {
    vec![
        BulkMsg::Header {
            size: 600_000,
            hash: ContentHash([1; 32]),
            chunk_hashes: List::truncated(vec![ContentHash([2; 32]); 3]),
        },
        BulkMsg::Want(List::truncated(vec![(0, 2), (5, 1)])),
        BulkMsg::Chunk {
            index: 1,
            data: ChunkData(vec![7; 2_000]),
        },
        BulkMsg::Refused(BulkRefusal::Busy),
        BulkMsg::Done,
    ]
}

fn manifest(plugins: usize) -> SetupManifest {
    let entry = |i: usize| PluginEntry {
        name: Text::clean(&format!("Synth {i}")),
        vendor: Some(Text::clean("Example Audio")),
        version: Some(Text::clean("1.2.3")),
        format: PluginFormat::Vst3,
        kind: PluginKind::Generator,
        class_id: Some(Text::clean("0123456789ABCDEF0123456789ABCDEF")),
        is_64_bit: Some(true),
        location: Some(Text::clean("%COMMONPROGRAMFILES%/VST3/Synth.vst3")),
    };
    SetupManifest {
        fl_installs: List::truncated(vec![FlInstall {
            product: Text::clean("FL Studio 2024"),
            version: Text::clean("24.1.2.4394"),
        }]),
        os: Text::clean("Windows 11"),
        arch: Text::clean("x86_64"),
        sample_rate: Some(48_000),
        buffer_size: Some(512),
        midi_ports_ready: true,
        plugins: List::truncated((0..plugins).map(entry).collect()),
    }
}

fn invites() -> Vec<Invite> {
    let addrs = |all: &[&str]| {
        let parsed: Vec<SocketAddr> = all.iter().filter_map(|a| a.parse().ok()).collect();
        List::truncated(parsed)
    };
    vec![
        Invite {
            code: RoomCode::from_random([7; 12]),
            addrs: addrs(&["192.168.1.20:47800"]),
        },
        Invite {
            code: RoomCode::from_random([200, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11]),
            addrs: addrs(&["10.0.0.1:1", "[fe80::1]:47800", "[2001:db8::7]:65535"]),
        },
    ]
}

fn encoded_invite(invite: &Invite) -> Option<Vec<u8>> {
    invite.encode().ok().map(String::into_bytes)
}

/// A tiny FL Studio project: header, then version, tempo and an unknown event.
fn project() -> Vec<u8> {
    let mut events = vec![199, 12];
    events.extend(b"24.1.2.4394\0");
    events.push(156);
    events.extend(128_000u32.to_le_bytes());
    events.extend([5, 1, 70, 2, 0, 200, 0x83, 0x01]);
    events.resize(events.len() + 131, b'x');
    let mut out = b"FLhd\x06\0\0\0\0\0\x07\0\x60\0FLdt".to_vec();
    out.extend((events.len() as u32).to_le_bytes());
    out.extend(events);
    out
}

// ----- a tiny Windows program file with one export and version details -----

fn put16(out: &mut Vec<u8>, value: usize) {
    out.extend((value as u16).to_le_bytes());
}
fn put32(out: &mut Vec<u8>, value: usize) {
    out.extend((value as u32).to_le_bytes());
}
fn align(out: &mut Vec<u8>, to: usize) {
    out.resize(out.len().next_multiple_of(to), 0);
}

/// One node of the version details: length, value length, type, name, value, children.
fn node(key: &str, value: &[u8], is_text: bool, children: &[Vec<u8>]) -> Vec<u8> {
    let mut rest = Vec::new();
    put16(
        &mut rest,
        if is_text {
            value.len() / 2
        } else {
            value.len()
        },
    );
    put16(&mut rest, usize::from(is_text));
    rest.extend(wide(key));
    // Positions count from the length field, which comes first.
    let pad = |rest: &mut Vec<u8>| rest.resize((rest.len() + 2).next_multiple_of(4) - 2, 0);
    pad(&mut rest);
    rest.extend(value);
    for child in children {
        pad(&mut rest);
        rest.extend(child);
    }
    let mut out = Vec::new();
    put16(&mut out, rest.len() + 2);
    out.extend(rest);
    out
}

fn wide(text: &str) -> Vec<u8> {
    text.encode_utf16()
        .chain([0])
        .flat_map(u16::to_le_bytes)
        .collect()
}

fn program(is_64_bit: bool) -> Vec<u8> {
    const RVA: usize = 0x1000;
    const FILE: usize = 0x400;
    // Exports: a header of 40 bytes, one name address, the name.
    let mut section = vec![0; 24];
    put32(&mut section, 1);
    put32(&mut section, 0);
    put32(&mut section, RVA + 40);
    put32(&mut section, 0);
    put32(&mut section, RVA + 44);
    section.extend(b"VSTPluginMain\0");
    align(&mut section, 4);
    let exports_len = section.len();

    // Resources: three folder levels, one data entry, the version details.
    let resources = RVA + section.len();
    let mut fixed = Vec::new();
    for value in [0xFEEF_04BD, 0x0001_0000, 0x0001_0002, 0x0003_0004] {
        put32(&mut fixed, value);
    }
    fixed.resize(52, 0);
    let company = node("CompanyName", &wide("Example Audio"), true, &[]);
    let product = node("ProductName", &wide("Synth"), true, &[]);
    let table = node("040904b0", &[], true, &[company, product]);
    let info = node("StringFileInfo", &[], true, &[table]);
    let version = node("VS_VERSION_INFO", &fixed, false, &[info]);
    for (id, target) in [(16, 0x8000_0018), (1, 0x8000_0030), (0x409, 0x48)] {
        section.extend([0; 12]);
        put16(&mut section, 0);
        put16(&mut section, 1);
        put32(&mut section, id);
        put32(&mut section, target);
    }
    put32(&mut section, resources + 0x58);
    put32(&mut section, version.len());
    section.extend([0; 8]);
    section.extend(&version);
    let resources_len = RVA + section.len() - resources;
    align(&mut section, 0x200);

    let mut out = b"MZ".to_vec();
    out.resize(60, 0);
    put32(&mut out, 0x80);
    out.resize(0x80, 0);
    out.extend(b"PE\0\0");
    put16(&mut out, if is_64_bit { 0x8664 } else { 0x14C });
    put16(&mut out, 1);
    out.extend([0; 12]);
    let (table_at, magic) = if is_64_bit { (112, 0x20B) } else { (96, 0x10B) };
    put16(&mut out, table_at + 16 * 8);
    put16(&mut out, 0x2022);
    let optional = out.len();
    put16(&mut out, magic);
    out.resize(optional + table_at - 4, 0);
    for value in [16, RVA, exports_len, 0, 0, resources, resources_len] {
        put32(&mut out, value);
    }
    out.resize(optional + table_at + 16 * 8, 0);
    out.extend(b".rdata\0\0");
    for value in [
        section.len(),
        RVA,
        section.len(),
        FILE,
        0,
        0,
        0,
        0x4000_0040,
    ] {
        put32(&mut out, value);
    }
    out.resize(FILE, 0);
    out.extend(section);
    out
}
