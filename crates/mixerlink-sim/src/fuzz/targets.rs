//! The decoders under test, each with the rules it must keep for any input.
//!
//! This file only uses `mixerlink-proto`, `mixerlink-scanner` and `serde_json`, because the
//! `cargo-fuzz` project in `fuzz/` includes the very same file.
//!
//! A rule that is broken is returned as `Err`. A panic counts as broken too. `Ok(true)` means
//! that the decoder accepted the input, `Ok(false)` that it was refused, which is just as fine.

use mixerlink_proto::bridge::BridgeMsg;
use mixerlink_proto::bulk::BulkMsg;
use mixerlink_proto::codec::{FrameKind, Validate, check_header, decode_body, encode_frame};
use mixerlink_proto::compat::AliasRule;
use mixerlink_proto::control::{ControlMsg, HandshakeMsg, StreamOpen};
use mixerlink_proto::invite::{ALPHABET, Invite, RoomCode};
use mixerlink_proto::limits::{MAX_NOTE, MAX_PLUGINS, SYSEX_CHUNK_RAW, SYSEX_MAX_MESSAGE};
use mixerlink_proto::manifest::{PluginEntry, PluginFormat, PluginKind, SetupManifest};
use mixerlink_proto::path_rules::SafeRelPath;
use mixerlink_proto::sync_msg::SyncMsg;
use mixerlink_proto::sysex::{Reassembler, decode_frame, encode_message, pack7, unpack7};
use mixerlink_proto::{List, PeerId, Text};
use mixerlink_scanner::redact::Redactor;
use mixerlink_scanner::version::{Difference, Version};
use mixerlink_scanner::{compare, export, flp, moduleinfo, names, nfo, pe};
use serde::Serialize;
use serde::de::DeserializeOwned;
use std::fmt::Debug;
use std::io::Cursor;
use std::path::Path;

pub type Outcome = Result<bool, String>;

/// One decoder and its rules.
#[derive(Debug, Clone, Copy)]
pub struct Target {
    pub name: &'static str,
    pub run: fn(&[u8]) -> Outcome,
}

pub const ALL: [Target; 23] = [
    target("handshake", |d| {
        frame::<HandshakeMsg>(FrameKind::Handshake, d)
    }),
    target("stream-open", |d| {
        frame::<StreamOpen>(FrameKind::Handshake, d)
    }),
    target("control", |d| frame::<ControlMsg>(FrameKind::Control, d)),
    target("sync", |d| frame::<SyncMsg>(FrameKind::Sync, d)),
    target("manifest", |d| {
        frame::<SetupManifest>(FrameKind::Manifest, d)
    }),
    target("bulk", |d| frame::<BulkMsg>(FrameKind::Bulk, d)),
    target("sysex-frame", sysex_frame),
    target("sysex-stream", sysex_stream),
    target("sysex-message", sysex_message),
    target("bridge-body", bridge_body),
    target("room-code", room_code),
    target("invite", invite),
    target("invite-body", invite_body),
    target("path", path),
    target("text", text),
    target("flp", flp_file),
    target("nfo", nfo_file),
    target("moduleinfo", module_info),
    target("pe", pe_file),
    target("names", names_and_versions),
    target("manifest-json", manifest_json),
    target("compare", compare_setups),
    target("redact", redact),
];

const fn target(name: &'static str, run: fn(&[u8]) -> Outcome) -> Target {
    Target { name, run }
}

fn rule(holds: bool, broken: &str) -> Result<(), String> {
    if holds {
        Ok(())
    } else {
        Err(broken.to_owned())
    }
}

/// Text from outside always passes through this first.
fn lossy(data: &[u8]) -> String {
    String::from_utf8_lossy(data).into_owned()
}

/// `value` must survive being sent on: encode, decode, and encode to the same bytes again.
fn stable<T, E: Debug>(
    value: &T,
    encode: impl Fn(&T) -> Result<Vec<u8>, E>,
    decode: impl Fn(&[u8]) -> Result<T, E>,
) -> Result<Vec<u8>, String>
where
    T: PartialEq + Debug,
{
    let bytes = encode(value).map_err(|e| format!("accepted, but cannot be encoded: {e:?}"))?;
    let again = decode(&bytes).map_err(|e| format!("its own encoding is refused: {e:?}"))?;
    rule(
        again == *value,
        "decoding its own encoding gives another value",
    )?;
    let twice = encode(&again).map_err(|e| format!("cannot be encoded again: {e:?}"))?;
    rule(twice == bytes, "the second encoding differs")?;
    Ok(bytes)
}

/// Network frames: four bytes length, then the body.
fn frame<T>(kind: FrameKind, data: &[u8]) -> Outcome
where
    T: Serialize + DeserializeOwned + Validate + PartialEq + Debug,
{
    let Some((header, body)) = data.split_first_chunk::<4>() else {
        return Ok(false);
    };
    if let Ok(len) = check_header(kind, *header) {
        rule(
            len > 0 && len <= kind.max_len(),
            "an impossible length was accepted",
        )?;
    }
    let Ok(msg) = decode_body::<T>(kind, body) else {
        return Ok(false);
    };
    let bytes = stable(
        &msg,
        |m| encode_frame(kind, m),
        |b| decode_body(kind, b.get(4..).unwrap_or_default()),
    )?;
    // What a message holds in memory is described by its bytes. If the clean encoding were
    // longer than the input, a small message could unfold into a big one.
    rule(
        bytes.len() <= data.len(),
        "a short message became a longer one",
    )?;
    Ok(true)
}

// ----- the MIDI link -----

fn crc32(data: &[u8]) -> u32 {
    !data.iter().fold(!0u32, |crc, byte| {
        (0..8).fold(crc ^ u32::from(*byte), |crc, _| {
            (crc >> 1) ^ (0xEDB8_8320 & (crc & 1).wrapping_neg())
        })
    })
}

/// Makes the checksum right, or random damage would never get past it.
fn sealed(content: &[u8]) -> Vec<u8> {
    let content: Vec<u8> = content.iter().map(|b| b & 0x7F).collect();
    let crc = crc32(&content);
    let mut out = vec![0xF0, 0x7D, b'M', b'L', b'K'];
    out.extend(content);
    out.extend((0..5).map(|i| ((crc >> (7 * i)) & 0x7F) as u8));
    out.push(0xF7);
    out
}

fn check_frame(bytes: &[u8]) -> Outcome {
    let Ok(frame) = decode_frame(bytes) else {
        return Ok(false);
    };
    rule(
        frame.payload.len() <= SYSEX_CHUNK_RAW,
        "too much data in one frame",
    )?;
    rule(frame.index < frame.total, "a frame after the last one")?;
    let whole = usize::from(frame.total) * SYSEX_CHUNK_RAW;
    rule(
        whole < SYSEX_MAX_MESSAGE + SYSEX_CHUNK_RAW,
        "too many frames",
    )?;
    if frame.total == 1 {
        let same = encode_message(frame.msg_type, frame.msg_id, &frame.payload);
        rule(
            same == Ok(vec![bytes.to_vec()]),
            "two spellings of one frame",
        )?;
    }
    Ok(true)
}

fn sysex_frame(data: &[u8]) -> Outcome {
    let raw = check_frame(data)?;
    let content = data.get(5..data.len().saturating_sub(6)).unwrap_or(data);
    let resealed = check_frame(&sealed(content))?;
    if let Ok(unpacked) = unpack7(data) {
        rule(pack7(&unpacked) == data, "two spellings of one 7-bit text")?;
    }
    rule(
        unpack7(&pack7(data)).as_deref() == Ok(data),
        "7-bit packing loses data",
    )?;
    Ok(raw || resealed)
}

/// A stream of frames, also with repeated, missing and foreign ones.
fn sysex_stream(data: &[u8]) -> Outcome {
    let mut reassembler = Reassembler::default();
    let mut complete = false;
    for (now, piece) in (0u64..).zip(data.split_inclusive(|b| *b == 0xF7)) {
        let content = piece.get(5..piece.len().saturating_sub(6));
        for bytes in [piece.to_vec(), sealed(content.unwrap_or_default())] {
            let Ok(frame) = decode_frame(&bytes) else {
                continue;
            };
            if let Some((msg_type, body)) = reassembler.push(frame, now * 100) {
                complete = true;
                rule(body.len() <= SYSEX_MAX_MESSAGE, "a message above the limit")?;
                check_body(msg_type, &body)?;
            }
        }
    }
    Ok(complete)
}

/// Any message must arrive whole after being cut into frames.
fn sysex_message(data: &[u8]) -> Outcome {
    let Some(([msg_type, id], body)) = data.split_first_chunk::<2>() else {
        return Ok(false);
    };
    let Ok(frames) = encode_message(*msg_type, u16::from(*id), body) else {
        return Ok(false);
    };
    let mut reassembler = Reassembler::default();
    let mut arrived = None;
    for bytes in &frames {
        rule(arrived.is_none(), "complete before the last frame")?;
        let frame = decode_frame(bytes).map_err(|e| format!("own frame refused: {e:?}"))?;
        arrived = reassembler.push(frame, 0);
    }
    let same = arrived.is_some_and(|(t, b)| t == *msg_type && b == body);
    rule(same, "a message changed on the way")?;
    Ok(true)
}

fn check_body(msg_type: u8, body: &[u8]) -> Outcome {
    let Ok(msg) = BridgeMsg::decode(msg_type, body) else {
        return Ok(false);
    };
    let bytes = stable(
        &msg,
        |m| {
            m.encode().map(|(t, mut body)| {
                body.insert(0, t);
                body
            })
        },
        |b| {
            BridgeMsg::decode(
                b.first().copied().unwrap_or(0),
                b.get(1..).unwrap_or_default(),
            )
        },
    )?;
    rule(
        bytes.first() == Some(&msg_type),
        "it became another type of message",
    )?;
    Ok(true)
}

fn bridge_body(data: &[u8]) -> Outcome {
    let Some((msg_type, body)) = data.split_first() else {
        return Ok(false);
    };
    check_body(*msg_type, body)
}

// ----- text from people -----

fn room_code(data: &[u8]) -> Outcome {
    let Ok(code) = RoomCode::parse(&lossy(data)) else {
        return Ok(false);
    };
    let shown = code.reveal();
    rule(shown.len() == 14, "a room code of another length")?;
    rule(
        RoomCode::parse(&shown) == Ok(code),
        "the shown code is another one",
    )?;
    Ok(true)
}

fn check_invite(text: &str) -> Outcome {
    let Ok(invite) = Invite::decode(text) else {
        return Ok(false);
    };
    stable(
        &invite,
        |i| i.encode().map(String::into_bytes),
        |b| Invite::decode(&lossy(b)),
    )?;
    Ok(true)
}

fn invite(data: &[u8]) -> Outcome {
    check_invite(&lossy(data))
}

/// The inside of an invite, wrapped so that checksum and base32 are right.
fn invite_body(data: &[u8]) -> Outcome {
    let mut body = data.to_vec();
    body.extend(crc32(data).to_le_bytes());
    let mut text = "MXLK1-".to_owned();
    for group in body.chunks(5) {
        let bits = (0..5).fold(0u64, |bits, i| {
            (bits << 8) | u64::from(group.get(i).copied().unwrap_or(0))
        });
        let characters = (group.len() * 8).div_ceil(5);
        for i in 0..characters {
            let index = usize::try_from((bits >> (35 - 5 * i)) & 31).unwrap_or(0);
            text.push(char::from(ALPHABET.get(index).copied().unwrap_or(b'0')));
        }
    }
    check_invite(&text)
}

fn path(data: &[u8]) -> Outcome {
    let text = lossy(data);
    let Ok(path) = SafeRelPath::parse(&text) else {
        return Ok(false);
    };
    rule(
        path.as_str() == text,
        "a path was changed instead of refused",
    )?;
    let harmless = |part: &str| {
        !part.is_empty()
            && part != "."
            && part != ".."
            && !part.ends_with([' ', '.'])
            && !part.contains(['\\', '/', ':', '*', '?', '"', '<', '>', '|'])
            && !part.chars().any(char::is_control)
    };
    rule(
        path.components().all(harmless),
        "a dangerous path was accepted",
    )?;
    rule(
        path.is_sample() != path.is_project(),
        "neither a sound nor a project",
    )?;
    let known = ["wav", "flac", "ogg", "mp3", "aif", "aiff", "flp"];
    let lower = text.to_lowercase();
    let ending = lower.rsplit('.').next().unwrap_or_default();
    rule(
        known.contains(&ending),
        "a file type that is not on the list",
    )?;
    Ok(true)
}

fn text(data: &[u8]) -> Outcome {
    let raw = lossy(data);
    let clean = Text::<MAX_NOTE>::clean(&raw);
    rule(clean.chars().count() <= MAX_NOTE, "too long after cleaning")?;
    rule(
        !clean.chars().any(char::is_control),
        "control characters after cleaning",
    )?;
    rule(
        Text::<MAX_NOTE>::clean(&clean) == clean,
        "cleaning twice changes the text",
    )?;
    rule(
        Text::<MAX_NOTE>::strict(&clean).is_ok(),
        "clean text is refused",
    )?;
    let strict = Text::<MAX_NOTE>::strict(&raw);
    if let Ok(strict) = &strict {
        rule(strict.as_str() == raw, "strict text was changed")?;
    }
    Ok(strict.is_ok())
}

// ----- files on this PC -----

fn flp_file(data: &[u8]) -> Outcome {
    let Ok(info) = flp::read_from(Cursor::new(data)) else {
        return Ok(false);
    };
    rule(
        info.tempo_bpm().is_none_or(f64::is_finite),
        "an impossible tempo",
    )?;
    Ok(true)
}

fn nfo_file(data: &[u8]) -> Outcome {
    let entries = nfo::parse(data);
    rule(entries.len() <= 64, "too many entries")?;
    let sizes = entries.iter().map(|e| {
        let texts = [&e.name, &e.vendor, &e.class_id];
        e.path.len()
            + texts
                .iter()
                .map(|t| t.as_ref().map_or(0, String::len))
                .sum::<usize>()
    });
    // A wrong byte may become a replacement character of three bytes.
    rule(
        sizes.sum::<usize>() <= data.len() * 3,
        "more text than the file holds",
    )?;
    Ok(!entries.is_empty())
}

fn module_info(data: &[u8]) -> Outcome {
    let Some(classes) = moduleinfo::parse(data) else {
        return Ok(false);
    };
    rule(classes.len() <= 256, "too many classes")?;
    for id in classes.iter().filter_map(|c| c.class_id.as_deref()) {
        check_class_id(id)?;
    }
    Ok(true)
}

fn check_class_id(id: &str) -> Result<(), String> {
    let hex = |b: u8| b.is_ascii_digit() || (b'A'..=b'F').contains(&b);
    rule(
        id.len() == 32 && id.bytes().all(hex),
        "a class id is not 32 hex digits",
    )?;
    let again = moduleinfo::clean_class_id(id);
    rule(
        again.as_deref() == Some(id),
        "cleaning a class id twice changes it",
    )
}

fn pe_file(data: &[u8]) -> Outcome {
    let Ok(mut file) = pe::PeFile::open(Cursor::new(data)) else {
        return Ok(false);
    };
    let _ = file.is_64_bit();
    let export = file.has_export("VSTPluginMain");
    let version = file.version_info();
    if let Ok(info) = &version {
        let texts = [&info.file_version, &info.company, &info.product];
        let len: usize = texts
            .iter()
            .map(|t| t.as_ref().map_or(0, String::len))
            .sum();
        rule(len <= data.len() * 3 + 64, "more text than the file holds")?;
    }
    Ok(export.is_ok() || version.is_ok())
}

fn names_and_versions(data: &[u8]) -> Outcome {
    let raw = lossy(data);
    let key = names::normalise(&raw);
    rule(
        names::normalise(&key) == key,
        "normalising a name twice changes it",
    )?;
    let _ = names::display_name(&raw);
    let _ = names::vendor_key(&raw);
    if let Some(id) = moduleinfo::clean_class_id(&raw) {
        check_class_id(&id)?;
    }
    let Some(version) = Version::parse(&raw) else {
        return Ok(false);
    };
    let _ = version.major();
    rule(
        version.difference(&version) == Difference::Same,
        "a version differs from itself",
    )?;
    Ok(true)
}

fn manifest_json(data: &[u8]) -> Outcome {
    let Ok(manifest) = serde_json::from_slice::<SetupManifest>(data) else {
        return Ok(false);
    };
    rule(manifest.plugins.len() <= MAX_PLUGINS, "too many plugins")?;
    stable(
        &manifest,
        |m| serde_json::to_vec(m).map_err(|e| e.to_string()),
        |b| serde_json::from_slice(b).map_err(|e| e.to_string()),
    )?;
    Ok(true)
}

/// Three setups whose plugins are named by the input, one plugin per line.
fn setups(data: &[u8]) -> [SetupManifest; 3] {
    let mut plugins: [Vec<PluginEntry>; 3] = Default::default();
    for line in data.split(|b| *b == b'\n').take(300) {
        let Some(([who, kind], rest)) = line.split_first_chunk::<2>() else {
            continue;
        };
        let rest = lossy(rest);
        let mut fields = rest.split('|');
        let mut next = || fields.next().filter(|f| !f.is_empty());
        let entry = PluginEntry {
            name: Text::clean(next().unwrap_or("?")),
            vendor: next().map(Text::clean),
            version: next().map(Text::clean),
            format: match kind % 4 {
                0 => PluginFormat::Native,
                1 => PluginFormat::Vst2,
                2 => PluginFormat::Vst3,
                _ => PluginFormat::Clap,
            },
            kind: match (kind >> 2) % 3 {
                0 => PluginKind::Generator,
                1 => PluginKind::Effect,
                _ => PluginKind::Unknown,
            },
            class_id: next().map(Text::clean),
            is_64_bit: Some(kind & 16 == 0),
            location: next().map(Text::clean),
        };
        // Bits of `who` say which people have it.
        for (bit, list) in plugins.iter_mut().enumerate() {
            if who & (1 << bit) != 0 {
                list.push(entry.clone());
            }
        }
    }
    plugins.map(|plugins| SetupManifest {
        plugins: List::truncated(plugins),
        ..SetupManifest::default()
    })
}

fn compare_setups(data: &[u8]) -> Outcome {
    let setups = setups(data);
    let mut peers = Vec::new();
    for (i, setup) in (1u8..).zip(&setups) {
        peers.push((PeerId([i; 16]), format!("Person {i}"), setup));
    }
    let name = |i: usize| {
        setups
            .first()
            .and_then(|s| s.plugins.get(i))
            .map(|p| p.name.clone())
    };
    let aliases: Vec<AliasRule> = name(0)
        .zip(name(1))
        .map(|(from, to)| AliasRule { from, to })
        .into_iter()
        .collect();
    let report = compare::compare(&peers, &aliases);
    let _ = export::to_markdown(&report);
    let json = export::to_json(&report).map_err(|e| format!("no JSON: {e}"))?;
    let parsed = serde_json::from_str::<serde_json::Value>(&json);
    rule(parsed.is_ok(), "the exported JSON is broken")?;
    let again = export::to_json(&compare::compare(&peers, &aliases));
    rule(
        again.is_ok_and(|again| again == json),
        "the same setups gave two results",
    )?;
    Ok(setups.iter().any(|s| !s.plugins.is_empty()))
}

/// Whether `name` stands in `text` as a separate word. Inside a longer word it may stay: the
/// scanner promises only whole words, so that ordinary words remain readable.
fn has_word(text: &str, name: &str) -> bool {
    let chars: Vec<char> = text.chars().collect();
    let len = name.chars().count();
    let is_letter = |at: Option<usize>| {
        let char = at.and_then(|at| chars.get(at));
        char.is_some_and(|c| c.is_alphanumeric())
    };
    chars.windows(len).enumerate().any(|(at, window)| {
        let same = window
            .iter()
            .zip(name.chars())
            .all(|(a, b)| a.eq_ignore_ascii_case(&b));
        same && !is_letter(at.checked_sub(1)) && !is_letter(at.checked_add(len))
    })
}

fn redact(data: &[u8]) -> Outcome {
    let raw = lossy(data);
    let redactor = Redactor::default()
        .with_folder("C:\\Users\\Zaphod", "%USERPROFILE%")
        .with_user_name("Zaphod")
        .with_computer_name("HEARTOFGOLD");
    let hidden = redactor.redact_text(&raw);
    rule(!has_word(&hidden, "Zaphod"), "the user name is still there")?;
    rule(
        !has_word(&hidden, "HEARTOFGOLD"),
        "the computer name is still there",
    )?;
    let words = redactor.redact_words(&raw);
    rule(
        !has_word(&words, "Zaphod"),
        "the user name is still there as a word",
    )?;
    let path = redactor.redact_path(Path::new(&raw)).to_lowercase();
    rule(
        !path.contains("users\\zaphod"),
        "the profile folder is still there",
    )?;
    // Only checked for panics and a known address: hiding "[fe80::1]:80" in "[fe80::1]:80Zaphod"
    // makes a separate word out of something that was none.
    let without_addresses = redactor
        .hide_ip_addresses(true)
        .redact_text(&format!("192.0.2.7 {raw}"));
    rule(
        !without_addresses.starts_with("192.0.2.7"),
        "an address is still there",
    )?;
    let lower = raw.to_lowercase();
    Ok(lower.contains("zaphod") || lower.contains("heartofgold"))
}
