//! Runs the (possibly blocking) MIDI calls on their own thread, away from tokio.

use crate::collector::Collector;
use crate::ports::{BridgeError, MidiPorts};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{SyncSender, TrySendError, sync_channel};
use tokio::sync::{mpsc, oneshot};

/// Frames that may wait for the MIDI driver. Small, so that congestion is noticed early
/// and newer values can still replace older ones in our own queue.
const TO_FL_QUEUE: usize = 32;
const FROM_FL_QUEUE: usize = 1024;
const THREAD_NAME: &str = "mixerlink-midi";

/// Both ports, open. Dropping it ends the thread, which closes the ports.
#[derive(Debug)]
pub(crate) struct Wire {
    to_fl: SyncSender<Vec<u8>>,
    pub(crate) from_fl: mpsc::Receiver<Vec<u8>>,
}

pub(crate) enum SendResult {
    Sent,
    /// The driver is busy; try this frame again later.
    Busy(Vec<u8>),
    /// The port failed.
    Lost,
}

impl Wire {
    pub(crate) fn send(&self, frame: Vec<u8>) -> SendResult {
        match self.to_fl.try_send(frame) {
            Ok(()) => SendResult::Sent,
            Err(TrySendError::Full(frame)) => SendResult::Busy(frame),
            Err(TrySendError::Disconnected(_)) => SendResult::Lost,
        }
    }
}

/// Opens the ports on a new thread, which afterwards stays to send frames.
/// A closed channel instead of an answer means the thread could not run.
pub(crate) fn open(
    ports: Arc<dyn MidiPorts>,
    dropped: Arc<AtomicU64>,
) -> oneshot::Receiver<Result<Wire, BridgeError>> {
    let (answer, result) = oneshot::channel();
    let work = move || {
        let (to_task, from_fl) = mpsc::channel(FROM_FL_QUEUE);
        let mut collector = Collector::default();
        // Runs on a thread that belongs to Windows: never wait here.
        let on_bytes = move |bytes: &[u8]| {
            collector.feed(bytes, |frame| {
                if to_task.try_send(frame).is_err() {
                    dropped.fetch_add(1, Ordering::Relaxed);
                }
            });
        };
        let mut sink = match ports.open(Box::new(on_bytes)) {
            Ok(sink) => sink,
            Err(e) => {
                let _ = answer.send(Err(e));
                return;
            }
        };
        let (to_fl, queue) = sync_channel::<Vec<u8>>(TO_FL_QUEUE);
        if answer.send(Ok(Wire { to_fl, from_fl })).is_err() {
            return;
        }
        for frame in queue {
            if let Err(e) = sink.send(&frame) {
                tracing::warn!("sending to FL Studio failed: {e}");
                return;
            }
        }
    };
    if let Err(e) = std::thread::Builder::new()
        .name(THREAD_NAME.into())
        .spawn(work)
    {
        tracing::error!("could not start the MIDI thread: {e}");
    }
    result
}

/// Checks on another thread whether both ports still exist.
pub(crate) fn ports_exist(ports: Arc<dyn MidiPorts>) -> oneshot::Receiver<bool> {
    let (answer, result) = oneshot::channel();
    let work = move || {
        // If Windows cannot tell, assume nothing changed.
        let _ = answer.send(ports.list().map_or(true, |l| l.has_mixerlink()));
    };
    if let Err(e) = std::thread::Builder::new()
        .name(THREAD_NAME.into())
        .spawn(work)
    {
        tracing::error!("could not start the MIDI thread: {e}");
    }
    result
}
