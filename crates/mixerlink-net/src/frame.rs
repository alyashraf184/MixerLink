//! Reading and writing length-checked frames on QUIC streams.

use crate::NetError;
use bytes::Bytes;
use mixerlink_proto::ProtoError;
use mixerlink_proto::codec::{FrameKind, Validate, check_header, decode_body, encode_frame};
use quinn::{ReadError, RecvStream, SendStream, WriteError};
use serde::Serialize;
use serde::de::DeserializeOwned;

const HEADER: usize = 4;

/// Reads one frame at a time and never past its end.
///
/// A half-received frame stays in `buf`, so `next` may be cancelled (for example by
/// `tokio::select!`) and called again without losing data.
#[derive(Debug)]
pub(crate) struct FrameReader {
    stream: RecvStream,
    buf: Vec<u8>,
}

impl FrameReader {
    pub fn new(stream: RecvStream) -> Self {
        Self {
            stream,
            buf: Vec::new(),
        }
    }

    /// `None` when the other side finished the stream cleanly between two frames.
    pub async fn next<T>(&mut self, kind: FrameKind) -> Result<Option<T>, NetError>
    where
        T: DeserializeOwned + Validate,
    {
        loop {
            let missing = match self.buf.split_first_chunk::<HEADER>() {
                None => HEADER.saturating_sub(self.buf.len()),
                Some((header, body)) => {
                    // The length is checked before anything is reserved for it, and the
                    // buffer then grows only as bytes really arrive.
                    let len = check_header(kind, *header)?;
                    if body.len() >= len {
                        let msg = decode_body(kind, body);
                        self.buf.clear();
                        return Ok(Some(msg?));
                    }
                    len.saturating_sub(body.len())
                }
            };
            match self.stream.read_chunk(missing, true).await {
                Ok(Some(chunk)) => self.buf.extend_from_slice(&chunk.bytes),
                Ok(None) if self.buf.is_empty() => return Ok(None),
                Ok(None) => return Err(ProtoError::Truncated.into()),
                Err(ReadError::Reset(_)) => return Err(NetError::StreamReset),
                Err(_) => return Err(NetError::Closed),
            }
        }
    }

    /// Like [`Self::next`], but the end of the stream is an error.
    pub async fn expect<T>(&mut self, kind: FrameKind) -> Result<T, NetError>
    where
        T: DeserializeOwned + Validate,
    {
        self.next(kind)
            .await?
            .ok_or(NetError::Protocol(ProtoError::Truncated))
    }

    /// Tells the other side that we will not read any more.
    pub fn stop(&mut self) {
        // Fails only if the stream already ended.
        let _ = self.stream.stop(0u32.into());
    }
}

pub(crate) fn encode<T: Serialize>(kind: FrameKind, msg: &T) -> Result<Bytes, NetError> {
    Ok(Bytes::from(encode_frame(kind, msg)?))
}

pub(crate) async fn write(stream: &mut SendStream, frame: Bytes) -> Result<(), NetError> {
    stream.write_chunk(frame).await.map_err(|e| match e {
        WriteError::Stopped(_) => NetError::StreamReset,
        _ => NetError::Closed,
    })
}
