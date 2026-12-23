//! Length-checked framing for the network.
//!
//! A frame is a 4-byte little-endian length followed by a postcard body.

use crate::{ProtoError, limits};
use serde::{Serialize, de::DeserializeOwned};

/// Which stream a frame belongs to; decides its size limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameKind {
    Handshake,
    Control,
    Sync,
    Manifest,
    Bulk,
}

impl FrameKind {
    #[must_use]
    pub const fn max_len(self) -> usize {
        match self {
            Self::Handshake => limits::MAX_HANDSHAKE_FRAME,
            Self::Control => limits::MAX_CONTROL_FRAME,
            Self::Sync => limits::MAX_SYNC_FRAME,
            Self::Manifest => limits::MAX_MANIFEST_FRAME,
            Self::Bulk => limits::MAX_BULK_FRAME,
        }
    }
}

/// Semantic checks that serde cannot express. Called by [`decode_body`].
pub trait Validate {
    fn validate(&self) -> Result<(), ProtoError>;
}

/// Encodes a message as a complete frame, header included.
pub fn encode_frame<T: Serialize>(kind: FrameKind, msg: &T) -> Result<Vec<u8>, ProtoError> {
    let mut out = postcard::to_extend(msg, vec![0u8; 4]).map_err(|_| ProtoError::Encode)?;
    let body = out.len().saturating_sub(4);
    if body > kind.max_len() {
        return Err(ProtoError::TooLarge {
            actual: body,
            max: kind.max_len(),
        });
    }
    let len = u32::try_from(body).map_err(|_| ProtoError::Encode)?;
    if let Some(head) = out.get_mut(..4) {
        head.copy_from_slice(&len.to_le_bytes());
    }
    Ok(out)
}

/// Checks a frame header *before* any buffer is allocated for the body.
pub fn check_header(kind: FrameKind, header: [u8; 4]) -> Result<usize, ProtoError> {
    let len = usize::try_from(u32::from_le_bytes(header)).map_err(|_| ProtoError::Malformed)?;
    match len {
        0 => Err(ProtoError::Truncated),
        n if n > kind.max_len() => Err(ProtoError::TooLarge {
            actual: n,
            max: kind.max_len(),
        }),
        n => Ok(n),
    }
}

/// Decodes and validates a frame body. Rejects leftover bytes.
pub fn decode_body<T: DeserializeOwned + Validate>(
    kind: FrameKind,
    body: &[u8],
) -> Result<T, ProtoError> {
    if body.len() > kind.max_len() {
        return Err(ProtoError::TooLarge {
            actual: body.len(),
            max: kind.max_len(),
        });
    }
    let (msg, rest) = postcard::take_from_bytes::<T>(body).map_err(|e| match e {
        postcard::Error::DeserializeUnexpectedEnd => ProtoError::Truncated,
        _ => ProtoError::Malformed,
    })?;
    if !rest.is_empty() {
        return Err(ProtoError::TrailingBytes);
    }
    msg.validate()?;
    Ok(msg)
}
