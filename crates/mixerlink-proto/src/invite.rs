//! Room codes and invite strings.
//!
//! * Room code: `K7QF-9M2X-TR4B`, 12 characters, 60 random bits. This is the secret.
//! * Invite: `MXLK1-...`, the room code plus the host's addresses, for copy/paste or QR.

use crate::{List, ProtoError};
use core::fmt;
use data_encoding::{Encoding, Specification};
use serde::{Deserialize, Serialize};
use std::net::SocketAddr;
use std::sync::OnceLock;

/// Characters in a room code, without dashes.
pub const ROOM_CODE_LEN: usize = 12;
/// Crockford alphabet: no I, L, O or U, so codes are easy to read aloud.
pub const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
const PREFIX: &str = "MXLK1-";
const MAX_INVITE_CHARS: usize = 400;

/// A room code. Secret: `Debug` hides it. Memory is wiped by `mixerlink-crypto`'s wrapper.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomCode([u8; ROOM_CODE_LEN]);

impl RoomCode {
    /// Builds a code from random bytes; only the low five bits of each are used,
    /// which keeps the result uniform.
    #[must_use]
    pub fn from_random(bytes: [u8; ROOM_CODE_LEN]) -> Self {
        Self(bytes.map(|b| ALPHABET.get(usize::from(b & 31)).copied().unwrap_or(b'0')))
    }

    /// Accepts lowercase, spaces, dashes and the usual look-alikes (O→0, I/L→1).
    pub fn parse(text: &str) -> Result<Self, ProtoError> {
        if text.len() > 64 {
            return Err(ProtoError::BadInvite);
        }
        let mut out = [0u8; ROOM_CODE_LEN];
        let mut n = 0usize;
        for c in text.chars().filter(|c| !matches!(c, '-' | ' ')) {
            let c = match c.to_ascii_uppercase() {
                'O' => '0',
                'I' | 'L' => '1',
                other => other,
            };
            let byte = u8::try_from(c).map_err(|_| ProtoError::BadInvite)?;
            if !ALPHABET.contains(&byte) {
                return Err(ProtoError::BadInvite);
            }
            *out.get_mut(n).ok_or(ProtoError::BadInvite)? = byte;
            n += 1;
        }
        if n == ROOM_CODE_LEN {
            Ok(Self(out))
        } else {
            Err(ProtoError::BadInvite)
        }
    }

    /// The bytes fed to the password-authenticated key exchange.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    /// For showing to the user: `K7QF-9M2X-TR4B`.
    #[must_use]
    pub fn reveal(&self) -> String {
        let mut out = String::with_capacity(ROOM_CODE_LEN + 2);
        for (i, b) in self.0.iter().enumerate() {
            if i > 0 && i % 4 == 0 {
                out.push('-');
            }
            out.push(char::from(*b));
        }
        out
    }
}

impl fmt::Debug for RoomCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("RoomCode(hidden)")
    }
}

/// Everything needed to join. Contains the secret, so `Debug` stays quiet too.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Invite {
    pub code: RoomCode,
    pub addrs: List<SocketAddr, 4>,
}

fn base32() -> Result<&'static Encoding, ProtoError> {
    static ENC: OnceLock<Option<Encoding>> = OnceLock::new();
    ENC.get_or_init(|| {
        let mut spec = Specification::new();
        spec.symbols.push_str(core::str::from_utf8(ALPHABET).ok()?);
        spec.encoding().ok()
    })
    .as_ref()
    .ok_or(ProtoError::Encode)
}

impl Invite {
    /// `MXLK1-` plus base32 of the body and its CRC-32 (typo detection, not security).
    pub fn encode(&self) -> Result<String, ProtoError> {
        let mut body = postcard::to_stdvec(self).map_err(|_| ProtoError::Encode)?;
        body.extend_from_slice(&crc32fast::hash(&body).to_le_bytes());
        Ok(format!("{PREFIX}{}", base32()?.encode(&body)))
    }

    pub fn decode(text: &str) -> Result<Self, ProtoError> {
        let bad = || ProtoError::BadInvite;
        let text = text.trim();
        if text.len() > MAX_INVITE_CHARS || !text.is_ascii() {
            return Err(bad());
        }
        let upper = text.to_ascii_uppercase();
        let raw = upper.strip_prefix(PREFIX).ok_or_else(bad)?;
        let bytes = base32()?.decode(raw.as_bytes()).map_err(|_| bad())?;
        let (body, crc) = bytes.split_last_chunk::<4>().ok_or_else(bad)?;
        if crc32fast::hash(body).to_le_bytes() != *crc {
            return Err(bad());
        }
        let (invite, rest) = postcard::take_from_bytes::<Self>(body).map_err(|_| bad())?;
        // Re-parse so a crafted invite cannot smuggle in odd bytes.
        let text = core::str::from_utf8(invite.code.as_bytes()).map_err(|_| bad())?;
        if !rest.is_empty() || RoomCode::parse(text)? != invite.code {
            return Err(bad());
        }
        Ok(invite)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_round_trip_and_lookalikes() {
        let code = RoomCode::from_random([0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 255]);
        assert_eq!(RoomCode::parse(&code.reveal()).unwrap(), code);
        assert_eq!(
            RoomCode::parse("oil0 1234-5678").unwrap().reveal(),
            "0110-1234-5678"
        );
        assert!(RoomCode::parse("short").is_err());
        assert!(RoomCode::parse("AAAA-AAAA-AAAAA").is_err());
        assert!(!format!("{code:?}").contains(&code.reveal()));
    }

    #[test]
    fn invite_round_trip_and_typo() {
        let invite = Invite {
            code: RoomCode::from_random([9; 12]),
            addrs: List::new(vec!["192.168.1.20:47820".parse().unwrap()]).unwrap(),
        };
        let text = invite.encode().unwrap();
        assert_eq!(Invite::decode(&text.to_lowercase()).unwrap(), invite);
        let mut typo = text.into_bytes();
        let last = typo.len() - 3;
        typo[last] = if typo[last] == b'A' { b'B' } else { b'A' };
        assert!(Invite::decode(core::str::from_utf8(&typo).unwrap()).is_err());
    }
}
