use crate::NetError;
use crate::frame::{FrameReader, encode, write};
use mixerlink_proto::bulk::BulkMsg;
use mixerlink_proto::codec::FrameKind;
use quinn::SendStream;
use std::time::Duration;
use tokio::sync::OwnedSemaphorePermit;
use tokio::time::timeout;

const FINISH_TIMEOUT: Duration = Duration::from_secs(10);

/// One file transfer. Dropping it without [`BulkStream::finish`] cancels the transfer,
/// and the other side sees an error instead of a normal end.
#[derive(Debug)]
pub struct BulkStream {
    send: SendStream,
    recv: FrameReader,
    finished: bool,
    /// Frees the slot for another transfer when dropped.
    _slot: OwnedSemaphorePermit,
}

impl BulkStream {
    pub(crate) fn new(send: SendStream, recv: FrameReader, slot: OwnedSemaphorePermit) -> Self {
        Self {
            send,
            recv,
            finished: false,
            _slot: slot,
        }
    }

    /// Waits while the other side is slower than us. Do not cancel this call halfway:
    /// the frame would be cut off.
    pub async fn send(&mut self, msg: BulkMsg) -> Result<(), NetError> {
        write(&mut self.send, encode(FrameKind::Bulk, &msg)?).await
    }

    /// The next message, or `None` when the other side finished. Safe to cancel.
    pub async fn recv(&mut self) -> Result<Option<BulkMsg>, NetError> {
        self.recv.next(FrameKind::Bulk).await
    }

    /// Ends our direction and waits until everything we sent has arrived.
    pub async fn finish(mut self) -> Result<(), NetError> {
        self.finished = true;
        self.send.finish().map_err(|_| NetError::StreamReset)?;
        match timeout(FINISH_TIMEOUT, self.send.stopped()).await {
            // "Stopped" only means the other side already has what it wanted.
            Ok(Ok(_)) => Ok(()),
            Ok(Err(_)) => Err(NetError::Closed),
            Err(_) => Err(NetError::Timeout),
        }
    }
}

impl Drop for BulkStream {
    fn drop(&mut self) {
        if !self.finished {
            // quinn would otherwise end the stream normally, as if all was sent.
            let _ = self.send.reset(1u32.into());
        }
    }
}
