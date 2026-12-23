//! File transfer messages. One stream per file, so a large project never delays faders.
//!
//! Requester opens the stream, then:
//! `Header` (or `Refused`) from the owner, `Want` from the requester, then one
//! `Chunk` per wanted index and a final `Done` from the owner.

use crate::codec::Validate;
use crate::limits::{CHUNK_SIZE, MAX_CHUNKS, MAX_FILE_BYTES};
use crate::{ContentHash, List, ProtoError};
use core::fmt;
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};

/// Chunk bytes; at most [`CHUNK_SIZE`].
#[derive(Clone, PartialEq, Eq)]
pub struct ChunkData(pub Vec<u8>);

impl fmt::Debug for ChunkData {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ChunkData({} bytes)", self.0.len())
    }
}
impl Serialize for ChunkData {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_bytes(&self.0)
    }
}
impl<'de> Deserialize<'de> for ChunkData {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl de::Visitor<'_> for V {
            type Value = ChunkData;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("file chunk")
            }
            fn visit_bytes<E: de::Error>(self, v: &[u8]) -> Result<ChunkData, E> {
                if v.is_empty() || v.len() > CHUNK_SIZE {
                    return Err(E::custom("bad chunk size"));
                }
                Ok(ChunkData(v.to_vec()))
            }
        }
        d.deserialize_bytes(V)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BulkRefusal {
    UnknownOffer,
    NotAllowed,
    /// The file changed or disappeared after it was offered.
    Unavailable,
    Busy,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum BulkMsg {
    Header {
        size: u64,
        hash: ContentHash,
        chunk_hashes: List<ContentHash, MAX_CHUNKS>,
    },
    Refused(BulkRefusal),
    /// Inclusive-start, count ranges of chunk indices, ascending and not overlapping.
    Want(List<(u32, u32), MAX_CHUNKS>),
    Chunk {
        index: u32,
        data: ChunkData,
    },
    Done,
}

/// Number of chunks for a file of `size` bytes.
#[must_use]
pub fn chunk_count(size: u64) -> usize {
    usize::try_from(size.div_ceil(CHUNK_SIZE as u64)).unwrap_or(usize::MAX)
}

/// Exact length of chunk `index`, or `None` if there is no such chunk.
#[must_use]
pub fn chunk_len(size: u64, index: u32) -> Option<usize> {
    let start = u64::from(index).checked_mul(CHUNK_SIZE as u64)?;
    let left = size.checked_sub(start).filter(|n| *n > 0)?;
    usize::try_from(left.min(CHUNK_SIZE as u64)).ok()
}

impl Validate for BulkMsg {
    fn validate(&self) -> Result<(), ProtoError> {
        let ok = match self {
            Self::Header {
                size, chunk_hashes, ..
            } => (1..=MAX_FILE_BYTES).contains(size) && chunk_hashes.len() == chunk_count(*size),
            Self::Want(ranges) => {
                let mut next = 0u32;
                ranges.iter().all(|&(start, count)| {
                    let end = start.checked_add(count);
                    let ok =
                        count > 0 && start >= next && end.is_some_and(|e| e as usize <= MAX_CHUNKS);
                    next = end.unwrap_or(u32::MAX);
                    ok
                })
            }
            _ => true,
        };
        if ok {
            Ok(())
        } else {
            Err(ProtoError::BadValue)
        }
    }
}
