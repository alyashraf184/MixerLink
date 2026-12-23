//! Carries messages over MIDI System Exclusive.
//!
//! ```text
//! F0 7D 4D 4C 4B | ver type | msg_id(2) index(2) total(2) len(2) | packed | crc(5) | F7
//! ```
//! Every byte between `F0` and `F7` is below `0x80`, as MIDI requires. Two-byte
//! numbers are 14-bit, low seven bits first. The CRC-32 covers `ver` up to the end
//! of `packed`, sent as five 7-bit groups, lowest first. `packed` stores each
//! group of up to seven raw bytes as one byte of high bits (bit 0 = first byte)
//! followed by the low seven bits of each.
//!
//! The Python twin is `fl_bridge/MixerLink/ml_codec.py`; both are tested against
//! `tests/golden_vectors/sysex.json`.

use crate::ProtoError;
use crate::limits::{
    SYSEX_CHUNK_RAW, SYSEX_MAX_FRAME, SYSEX_MAX_MESSAGE, SYSEX_REASSEMBLY_TIMEOUT_MS,
};

pub const SYSEX_VERSION: u8 = 1;
const HEADER: [u8; 5] = [0xF0, 0x7D, b'M', b'L', b'K'];
/// `HEADER` + ver + type + id + index + total + len.
const PREFIX_LEN: usize = 15;
const CRC_LEN: usize = 5;
const MAX_U14: u16 = 0x3FFF;

/// Packs arbitrary bytes into 7-bit bytes.
#[must_use]
pub fn pack7(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw.len() + raw.len() / 7 + 1);
    for group in raw.chunks(7) {
        let high = group
            .iter()
            .enumerate()
            .fold(0u8, |acc, (i, b)| acc | ((b >> 7) << i));
        out.push(high);
        out.extend(group.iter().map(|b| b & 0x7F));
    }
    out
}

/// Reverses [`pack7`]. Refuses anything `pack7` could not have produced.
pub fn unpack7(packed: &[u8]) -> Result<Vec<u8>, ProtoError> {
    let mut out = Vec::with_capacity(packed.len());
    for group in packed.chunks(8) {
        let (high, low) = group.split_first().ok_or(ProtoError::Malformed)?;
        if low.is_empty() || group.iter().any(|b| *b > 0x7F) || u32::from(*high) >> low.len() != 0 {
            return Err(ProtoError::Malformed);
        }
        out.extend(
            low.iter()
                .enumerate()
                .map(|(i, b)| b | (((high >> i) & 1) << 7)),
        );
    }
    Ok(out)
}

fn push_u14(out: &mut Vec<u8>, v: u16) {
    out.push((v & 0x7F) as u8);
    out.push(((v >> 7) & 0x7F) as u8);
}

fn read_u14([lo, hi]: &[u8; 2]) -> u16 {
    u16::from(*lo) | (u16::from(*hi) << 7)
}

fn crc_groups(data: &[u8]) -> [u8; CRC_LEN] {
    let crc = crc32fast::hash(data);
    core::array::from_fn(|i| ((crc >> (7 * i)) & 0x7F) as u8)
}

/// One decoded frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub msg_type: u8,
    pub msg_id: u16,
    pub index: u16,
    pub total: u16,
    pub payload: Vec<u8>,
}

/// Splits one message into ready-to-send SysEx frames.
pub fn encode_message(msg_type: u8, msg_id: u16, raw: &[u8]) -> Result<Vec<Vec<u8>>, ProtoError> {
    if raw.len() > SYSEX_MAX_MESSAGE {
        return Err(ProtoError::TooLarge {
            actual: raw.len(),
            max: SYSEX_MAX_MESSAGE,
        });
    }
    if msg_type > 0x7F || msg_id > MAX_U14 {
        return Err(ProtoError::Encode);
    }
    let total = raw.len().div_ceil(SYSEX_CHUNK_RAW).max(1);
    let total14 = u16::try_from(total).map_err(|_| ProtoError::Encode)?;
    let mut frames = Vec::with_capacity(total);
    for index in 0..total14 {
        let start = usize::from(index) * SYSEX_CHUNK_RAW;
        let end = (start + SYSEX_CHUNK_RAW).min(raw.len());
        let packed = pack7(raw.get(start..end).ok_or(ProtoError::Encode)?);
        let mut f = Vec::with_capacity(PREFIX_LEN + packed.len() + CRC_LEN + 1);
        f.extend_from_slice(&HEADER);
        f.push(SYSEX_VERSION);
        f.push(msg_type);
        push_u14(&mut f, msg_id);
        push_u14(&mut f, index);
        push_u14(&mut f, total14);
        push_u14(
            &mut f,
            u16::try_from(packed.len()).map_err(|_| ProtoError::Encode)?,
        );
        f.extend_from_slice(&packed);
        let crc = crc_groups(f.get(HEADER.len()..).ok_or(ProtoError::Encode)?);
        f.extend_from_slice(&crc);
        f.push(0xF7);
        frames.push(f);
    }
    Ok(frames)
}

/// Checks and decodes one complete `F0 ... F7` frame.
pub fn decode_frame(bytes: &[u8]) -> Result<Frame, ProtoError> {
    if bytes.len() > SYSEX_MAX_FRAME {
        return Err(ProtoError::TooLarge {
            actual: bytes.len(),
            max: SYSEX_MAX_FRAME,
        });
    }
    let rest = bytes
        .strip_prefix(HEADER.as_slice())
        .ok_or(ProtoError::NotOurs)?;
    let body = rest.strip_suffix(&[0xF7]).ok_or(ProtoError::Truncated)?;
    if body.iter().any(|b| *b > 0x7F) {
        return Err(ProtoError::Malformed);
    }
    let (covered, crc) = body
        .split_last_chunk::<CRC_LEN>()
        .ok_or(ProtoError::Truncated)?;
    let (head, packed) = covered.split_at_checked(10).ok_or(ProtoError::Truncated)?;
    if crc_groups(covered) != *crc {
        return Err(ProtoError::BadChecksum);
    }
    let [version, msg_type, nums @ ..] = head else {
        return Err(ProtoError::Truncated);
    };
    if *version != SYSEX_VERSION {
        return Err(ProtoError::BadVersion(u16::from(*version)));
    }
    let mut it = nums.as_chunks::<2>().0.iter().map(read_u14);
    let (Some(msg_id), Some(index), Some(total), Some(len)) =
        (it.next(), it.next(), it.next(), it.next())
    else {
        return Err(ProtoError::Truncated);
    };
    if usize::from(len) != packed.len() {
        return Err(ProtoError::Malformed);
    }
    let max_total = SYSEX_MAX_MESSAGE.div_ceil(SYSEX_CHUNK_RAW);
    if total == 0 || usize::from(total) > max_total || index >= total {
        return Err(ProtoError::Malformed);
    }
    let payload = unpack7(packed)?;
    // Only the last frame may be short, so nobody can send thousands of tiny pieces.
    let is_last = index.checked_add(1) == Some(total);
    if payload.len() > SYSEX_CHUNK_RAW || (!is_last && payload.len() != SYSEX_CHUNK_RAW) {
        return Err(ProtoError::Malformed);
    }
    Ok(Frame {
        msg_type: *msg_type,
        msg_id,
        index,
        total,
        payload,
    })
}

/// Puts multi-frame messages back together.
///
/// MIDI ports keep order, so only one message is ever in progress: a frame that
/// does not continue it starts over. Memory use is bounded by `SYSEX_MAX_MESSAGE`.
#[derive(Debug, Default)]
pub struct Reassembler {
    current: Option<Partial>,
    /// Messages abandoned because a frame was lost or late.
    pub dropped: u64,
}

#[derive(Debug)]
struct Partial {
    msg_type: u8,
    msg_id: u16,
    total: u16,
    next: u16,
    started_ms: u64,
    data: Vec<u8>,
}

impl Reassembler {
    /// Feeds one frame; returns `(type, bytes)` when a message is complete.
    pub fn push(&mut self, frame: Frame, now_ms: u64) -> Option<(u8, Vec<u8>)> {
        self.expire(now_ms);
        if frame.index == 0 {
            if self.current.take().is_some() {
                self.dropped += 1;
            }
            if frame.total == 1 {
                return Some((frame.msg_type, frame.payload));
            }
            self.current = Some(Partial {
                msg_type: frame.msg_type,
                msg_id: frame.msg_id,
                total: frame.total,
                next: 1,
                started_ms: now_ms,
                data: frame.payload,
            });
            return None;
        }
        let mut p = self.current.take()?;
        let continues = p.msg_id == frame.msg_id
            && p.msg_type == frame.msg_type
            && p.total == frame.total
            && p.next == frame.index
            && p.data.len() + frame.payload.len() <= SYSEX_MAX_MESSAGE;
        if !continues {
            self.dropped += 1;
            return None;
        }
        p.data.extend_from_slice(&frame.payload);
        p.next += 1;
        if p.next == p.total {
            return Some((p.msg_type, p.data));
        }
        self.current = Some(p);
        None
    }

    /// Drops a message whose frames stopped arriving.
    pub fn expire(&mut self, now_ms: u64) {
        let late = |p: &Partial| now_ms.saturating_sub(p.started_ms) > SYSEX_REASSEMBLY_TIMEOUT_MS;
        if self.current.as_ref().is_some_and(late) {
            self.current = None;
            self.dropped += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn join(frames: Vec<Vec<u8>>) -> Option<(u8, Vec<u8>)> {
        let mut r = Reassembler::default();
        let mut out = None;
        for f in frames {
            out = r.push(decode_frame(&f).unwrap(), 0);
        }
        out
    }

    #[test]
    fn lost_frame_drops_the_message_and_recovers() {
        let frames = encode_message(1, 5, &[0xAA; 500]).unwrap();
        let mut r = Reassembler::default();
        assert!(r.push(decode_frame(&frames[0]).unwrap(), 0).is_none());
        assert!(r.push(decode_frame(&frames[2]).unwrap(), 0).is_none());
        assert_eq!(r.dropped, 1);
        let one = encode_message(2, 6, b"ok").unwrap();
        assert_eq!(
            r.push(decode_frame(&one[0]).unwrap(), 0),
            Some((2, b"ok".to_vec()))
        );
    }

    #[test]
    fn slow_message_times_out() {
        let frames = encode_message(1, 5, &[1; 300]).unwrap();
        let mut r = Reassembler::default();
        assert!(r.push(decode_frame(&frames[0]).unwrap(), 0).is_none());
        assert!(r.push(decode_frame(&frames[1]).unwrap(), 10_000).is_none());
        assert_eq!(r.dropped, 1);
    }

    proptest! {
        #[test]
        fn any_bytes_round_trip(raw in proptest::collection::vec(any::<u8>(), 0..2000), id in 0u16..0x4000) {
            let frames = encode_message(0x10, id, &raw).unwrap();
            for f in &frames {
                prop_assert!(f.len() <= SYSEX_MAX_FRAME);
                prop_assert!(f[1..f.len() - 1].iter().all(|b| *b < 0x80));
            }
            prop_assert_eq!(join(frames), Some((0x10, raw)));
        }

        #[test]
        fn any_single_byte_change_is_noticed(raw in proptest::collection::vec(any::<u8>(), 0..160), pos in any::<prop::sample::Index>(), flip in 1u8..=255) {
            let mut f = encode_message(0x10, 3, &raw).unwrap().remove(0);
            let i = pos.index(f.len());
            f[i] ^= flip;
            prop_assert!(decode_frame(&f).is_err());
        }

        #[test]
        fn garbage_never_panics(raw in proptest::collection::vec(any::<u8>(), 0..300)) {
            let _ = decode_frame(&raw);
            let _ = unpack7(&raw);
        }
    }
}
