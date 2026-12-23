//! One admitted connection: its outgoing queues and the tasks that serve its streams.
//! Used by both the host and the joiner; [`Rules`] holds what differs.

use crate::bulk::BulkStream;
use crate::config::NetLimits;
use crate::frame::{FrameReader, encode, write};
use crate::transport::{
    PRIORITY_BULK, PRIORITY_LIVE, PRIORITY_MANIFEST, goodbye_code, goodbye_from,
};
use crate::{NetError, NetEvent, lock};
use bytes::Bytes;
use mixerlink_proto::codec::FrameKind;
use mixerlink_proto::control::{ControlMsg, GoodbyeReason, StreamOpen};
use mixerlink_proto::manifest::SetupManifest;
use mixerlink_proto::sync_msg::SyncMsg;
use mixerlink_proto::{OfferId, PeerId};
use quinn::{Connection, RecvStream, SendStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc, oneshot, watch};
use tokio::task::JoinSet;
use tokio::time::timeout;

/// How long we try to deliver the goodbye before closing anyway.
const GOODBYE_TIMEOUT: Duration = Duration::from_millis(500);
/// Time for opening a stream and for its first frame.
const OPEN_TIMEOUT: Duration = Duration::from_secs(10);
/// Time for one whole manifest (at most 4 MiB).
const MANIFEST_TIMEOUT: Duration = Duration::from_secs(60);

const CONTROL_QUEUE_BYTES: usize = 4 * 1024 * 1024;
const MANIFEST_QUEUE_BYTES: usize = 32 * 1024 * 1024;

/// What to do with a received message.
#[derive(Debug, PartialEq)]
pub(crate) enum Verdict<T> {
    Pass(T),
    Drop,
    Disconnect(GoodbyeReason),
}

/// Checks every received message before the app sees it.
pub(crate) trait Rules: Send + Sync + 'static {
    /// The other end of this connection.
    fn peer(&self) -> PeerId;
    fn control(&self, msg: ControlMsg) -> Verdict<ControlMsg>;
    fn sync(&self, msg: SyncMsg) -> Verdict<SyncMsg>;
    /// Asked before the manifest itself is read.
    fn manifest(&self, owner: PeerId) -> Verdict<PeerId>;
    /// Asked for every file transfer the peer opens.
    fn bulk(&self) -> Verdict<()>;
    /// The reason a peer may claim when it says goodbye.
    fn goodbye(&self, claimed: GoodbyeReason) -> GoodbyeReason;
}

/// A queue limited by bytes. Whoever fills it is too slow.
#[derive(Debug)]
struct Outbox<T> {
    queue: mpsc::Sender<Queued<T>>,
    bytes: Arc<Semaphore>,
}

#[derive(Debug)]
struct Queued<T> {
    item: T,
    _space: OwnedSemaphorePermit,
}

impl<T> Outbox<T> {
    fn new(max_bytes: usize) -> (Self, mpsc::Receiver<Queued<T>>) {
        let (queue, rx) = mpsc::channel(8_192);
        let bytes = Arc::new(Semaphore::new(max_bytes.min(Semaphore::MAX_PERMITS)));
        (Self { queue, bytes }, rx)
    }

    fn push(&self, item: T, size: usize) -> Result<(), NetError> {
        let size = u32::try_from(size).map_err(|_| NetError::TooSlow)?;
        let space = Arc::clone(&self.bytes)
            .try_acquire_many_owned(size)
            .map_err(|_| NetError::TooSlow)?;
        let queued = Queued {
            item,
            _space: space,
        };
        self.queue.try_send(queued).map_err(|e| match e {
            mpsc::error::TrySendError::Full(_) => NetError::TooSlow,
            mpsc::error::TrySendError::Closed(_) => NetError::Closed,
        })
    }
}

/// Why a connection ends.
#[derive(Debug, Clone, Copy)]
struct Ending {
    reason: Option<GoodbyeReason>,
    /// The other side said goodbye first, so we need not.
    by_peer: bool,
}

/// Sending half of a connection. Never blocks, so the app can use it freely.
#[derive(Debug)]
pub(crate) struct Link {
    pub conn: Connection,
    control: Outbox<Bytes>,
    sync: Outbox<Bytes>,
    manifests: Outbox<(PeerId, Bytes)>,
    bulk_incoming: Arc<Semaphore>,
    bulk_outgoing: Arc<Semaphore>,
    ending: watch::Sender<Option<Ending>>,
}

/// Receiving ends of the queues in [`Link`], for [`run`].
#[derive(Debug)]
pub(crate) struct Queues {
    control: mpsc::Receiver<Queued<Bytes>>,
    sync: mpsc::Receiver<Queued<Bytes>>,
    manifests: mpsc::Receiver<Queued<(PeerId, Bytes)>>,
}

impl Link {
    pub fn new(conn: Connection, limits: &NetLimits) -> (Arc<Self>, Queues) {
        let (control, control_rx) = Outbox::new(CONTROL_QUEUE_BYTES);
        let (sync, sync_rx) = Outbox::new(limits.sync_queue_bytes);
        let (manifests, manifests_rx) = Outbox::new(MANIFEST_QUEUE_BYTES);
        let slots = || Arc::new(Semaphore::new(usize::from(limits.bulk_streams)));
        let link = Self {
            conn,
            control,
            sync,
            manifests,
            bulk_incoming: slots(),
            bulk_outgoing: slots(),
            ending: watch::Sender::new(None),
        };
        let queues = Queues {
            control: control_rx,
            sync: sync_rx,
            manifests: manifests_rx,
        };
        (Arc::new(link), queues)
    }

    pub fn push_control(&self, frame: Bytes) -> Result<(), NetError> {
        let size = frame.len();
        self.check(self.control.push(frame, size))
    }

    pub fn push_sync(&self, frame: Bytes) -> Result<(), NetError> {
        let size = frame.len();
        self.check(self.sync.push(frame, size))
    }

    pub fn push_manifest(&self, owner: PeerId, frame: Bytes) -> Result<(), NetError> {
        let size = frame.len();
        self.check(self.manifests.push((owner, frame), size))
    }

    /// Skipping messages would leave the peer with wrong values, so a peer whose queue
    /// is full is disconnected. It can come back and ask for a snapshot.
    fn check(&self, result: Result<(), NetError>) -> Result<(), NetError> {
        if result == Err(NetError::TooSlow) {
            self.stop(Some(GoodbyeReason::RateLimited));
        }
        result
    }

    /// Ends the connection with a goodbye. Only the first call counts.
    pub fn stop(&self, reason: Option<GoodbyeReason>) {
        self.end(Ending {
            reason,
            by_peer: false,
        });
    }

    fn end(&self, ending: Ending) {
        self.ending.send_if_modified(|current| {
            let first = current.is_none();
            if first {
                *current = Some(ending);
            }
            first
        });
    }

    fn is_ending(&self) -> bool {
        self.ending.borrow().is_some()
    }

    async fn ended(&self) -> Ending {
        let mut rx = self.ending.subscribe();
        match rx.wait_for(Option::is_some).await.map(|e| *e) {
            Ok(Some(ending)) => ending,
            // Cannot happen: the sender lives in `self`.
            _ => Ending {
                reason: None,
                by_peer: false,
            },
        }
    }

    /// Resolves with our own reason once somebody called [`Self::stop`].
    pub async fn stopped(&self) -> Option<GoodbyeReason> {
        self.ended().await.reason
    }

    pub async fn open_bulk(&self, offer: OfferId) -> Result<BulkStream, NetError> {
        if self.is_ending() {
            return Err(NetError::Closed);
        }
        let slot = Arc::clone(&self.bulk_outgoing)
            .try_acquire_owned()
            .map_err(|_| NetError::TooManyStreams)?;
        let open = async {
            let (send, recv) = open_stream(&self.conn, StreamOpen::Bulk { offer }).await?;
            set_priority(&send, PRIORITY_BULK);
            Ok(BulkStream::new(send, recv, slot))
        };
        timeout(OPEN_TIMEOUT, open)
            .await
            .map_err(|_| NetError::Timeout)?
    }
}

/// Opens a two-way stream and says what it is for.
pub(crate) async fn open_stream(
    conn: &Connection,
    purpose: StreamOpen,
) -> Result<(SendStream, FrameReader), NetError> {
    let (mut send, recv) = conn.open_bi().await.map_err(|_| NetError::Closed)?;
    write(&mut send, encode(FrameKind::Handshake, &purpose)?).await?;
    Ok((send, FrameReader::new(recv)))
}

pub(crate) fn set_priority(stream: &SendStream, priority: i32) {
    // Fails only if the stream is already closed.
    let _ = stream.set_priority(priority);
}

/// The streams that exist when [`run`] starts.
pub(crate) struct Streams {
    pub control: (SendStream, FrameReader),
    /// The joiner opens the sync stream itself; the host waits for it.
    pub sync: Option<(SendStream, FrameReader)>,
}

struct Context<R> {
    link: Arc<Link>,
    rules: Arc<R>,
    events: mpsc::Sender<NetEvent>,
}

impl<R> Clone for Context<R> {
    fn clone(&self) -> Self {
        Self {
            link: Arc::clone(&self.link),
            rules: Arc::clone(&self.rules),
            events: self.events.clone(),
        }
    }
}

type SyncQueue = mpsc::Receiver<Queued<Bytes>>;

/// Serves the connection until it ends, then returns why. No event is sent afterwards.
pub(crate) async fn run<R: Rules>(
    link: Arc<Link>,
    queues: Queues,
    streams: Streams,
    rules: Arc<R>,
    events: mpsc::Sender<NetEvent>,
) -> Option<GoodbyeReason> {
    let cx = Context {
        link: Arc::clone(&link),
        rules: Arc::clone(&rules),
        events,
    };
    let (control_send, control_recv) = streams.control;
    set_priority(&control_send, PRIORITY_LIVE);
    let (goodbye, goodbye_rx) = oneshot::channel();
    let mut writer = tokio::spawn(write_control(control_send, queues.control, goodbye_rx));

    let mut tasks = JoinSet::new();
    tasks.spawn(cx.clone().read_control(control_recv));
    tasks.spawn(write_manifests(link.conn.clone(), queues.manifests));
    tasks.spawn(cx.clone().accept_manifests());
    let mut sync_queue = Some(queues.sync);
    if let Some((send, recv)) = streams.sync
        && let Some(queue) = sync_queue.take()
    {
        tasks.spawn(cx.clone().serve_sync(send, recv, queue));
    }
    tasks.spawn(cx.accept_streams(sync_queue));

    let ending = tokio::select! {
        ending = link.ended() => ending,
        error = link.conn.closed() => Ending {
            reason: goodbye_from(&error).map(|r| rules.goodbye(r)),
            by_peer: true,
        },
    };
    // From here on the readers pass nothing to the app any more.
    link.end(ending);
    if !ending.by_peer
        && let Some(reason) = ending.reason
        && goodbye.send(reason).is_ok()
    {
        let _ = timeout(GOODBYE_TIMEOUT, &mut writer).await;
    }
    writer.abort();
    link.conn.close(goodbye_code(ending.reason), b"");
    // Only after closing: stopping a task ends its stream, and the other side would take
    // that for a broken message.
    tasks.shutdown().await;
    ending.reason
}

async fn write_control(
    mut stream: SendStream,
    mut queue: mpsc::Receiver<Queued<Bytes>>,
    mut goodbye: oneshot::Receiver<GoodbyeReason>,
) {
    let reason = loop {
        tokio::select! {
            biased;
            Some(frame) = queue.recv() => {
                if write(&mut stream, frame.item).await.is_err() {
                    return;
                }
            }
            reason = &mut goodbye => break reason,
        }
    };
    let Ok(reason) = reason else { return };
    let Ok(frame) = encode(FrameKind::Control, &ControlMsg::Goodbye(reason)) else {
        return;
    };
    if write(&mut stream, frame).await.is_ok() && stream.finish().is_ok() {
        // Wait until it arrived; closing the connection discards what is on its way.
        let _ = stream.stopped().await;
    }
}

async fn write_sync(mut stream: SendStream, mut queue: SyncQueue) {
    while let Some(frame) = queue.recv().await {
        if write(&mut stream, frame.item).await.is_err() {
            return;
        }
    }
}

/// One at a time, so two manifests of the same person arrive in the right order.
async fn write_manifests(conn: Connection, mut queue: mpsc::Receiver<Queued<(PeerId, Bytes)>>) {
    while let Some(queued) = queue.recv().await {
        let (peer, body) = queued.item;
        let Ok(head) = encode(FrameKind::Handshake, &StreamOpen::Manifest { peer }) else {
            continue;
        };
        let Ok(mut stream) = conn.open_uni().await else {
            return;
        };
        set_priority(&stream, PRIORITY_MANIFEST);
        // The receiver may refuse this one (rate limit); the next may be fine.
        if write(&mut stream, head).await.is_ok() && write(&mut stream, body).await.is_ok() {
            let _ = stream.finish();
        }
    }
}

impl<R: Rules> Context<R> {
    /// Hands an event to the app, waiting while the app is busy. False: stop reading.
    async fn emit(&self, event: NetEvent) -> bool {
        if self.link.is_ending() {
            return false;
        }
        if self.events.send(event).await.is_err() {
            // Nobody listens any more, so the room is over.
            self.link.stop(Some(GoodbyeReason::Left));
            return false;
        }
        true
    }

    /// A stream could not be read. If the whole connection is gone, `run` notices itself.
    fn read_failed(&self, error: &NetError) {
        if *error != NetError::Closed {
            tracing::warn!(peer = %self.rules.peer(), %error, "disconnecting: protocol error");
            self.link.stop(Some(GoodbyeReason::ProtocolError));
        }
    }

    /// The message if it may pass. `Err` means the connection is ending.
    fn judge<T>(&self, verdict: Verdict<T>) -> Result<Option<T>, ()> {
        match verdict {
            Verdict::Pass(msg) => Ok(Some(msg)),
            Verdict::Drop => Ok(None),
            Verdict::Disconnect(reason) => {
                tracing::warn!(peer = %self.rules.peer(), ?reason, "disconnecting");
                self.link.stop(Some(reason));
                Err(())
            }
        }
    }

    async fn read_control(self, mut stream: FrameReader) {
        loop {
            let msg = match stream.expect(FrameKind::Control).await {
                Ok(ControlMsg::Goodbye(claimed)) => {
                    return self.link.end(Ending {
                        reason: Some(self.rules.goodbye(claimed)),
                        by_peer: true,
                    });
                }
                Ok(msg) => msg,
                Err(e) => return self.read_failed(&e),
            };
            let from = self.rules.peer();
            let Ok(passed) = self.judge(self.rules.control(msg)) else {
                return;
            };
            if let Some(msg) = passed
                && !self.emit(NetEvent::Control { from, msg }).await
            {
                return;
            }
        }
    }

    async fn serve_sync(self, send: SendStream, recv: FrameReader, queue: SyncQueue) {
        set_priority(&send, PRIORITY_LIVE);
        tokio::join!(write_sync(send, queue), self.read_sync(recv));
    }

    async fn read_sync(&self, mut stream: FrameReader) {
        loop {
            let msg = match stream.expect(FrameKind::Sync).await {
                Ok(msg) => msg,
                Err(e) => return self.read_failed(&e),
            };
            let from = self.rules.peer();
            let Ok(passed) = self.judge(self.rules.sync(msg)) else {
                return;
            };
            if let Some(msg) = passed
                && !self.emit(NetEvent::Sync { from, msg }).await
            {
                return;
            }
        }
    }

    /// Two-way streams opened by the other side. QUIC limits how many can be open, which
    /// also limits the number of tasks here.
    async fn accept_streams(self, sync_queue: Option<SyncQueue>) {
        let sync_queue = Arc::new(Mutex::new(sync_queue));
        let mut tasks = JoinSet::new();
        while let Ok((send, recv)) = self.link.conn.accept_bi().await {
            while tasks.try_join_next().is_some() {}
            tasks.spawn(
                self.clone()
                    .serve_stream(send, recv, Arc::clone(&sync_queue)),
            );
        }
    }

    async fn serve_stream(
        self,
        mut send: SendStream,
        recv: RecvStream,
        sync_queue: Arc<Mutex<Option<SyncQueue>>>,
    ) {
        let mut recv = FrameReader::new(recv);
        let purpose = match timeout(OPEN_TIMEOUT, recv.expect(FrameKind::Handshake)).await {
            Ok(Ok(purpose)) => purpose,
            Ok(Err(NetError::StreamReset)) | Err(_) => return,
            Ok(Err(e)) => return self.read_failed(&e),
        };
        match purpose {
            StreamOpen::Sync => {
                let queue = lock(&sync_queue).take();
                match queue {
                    Some(queue) => self.serve_sync(send, recv, queue).await,
                    // Only one sync stream, and only the joiner opens it.
                    None => self.link.stop(Some(GoodbyeReason::ProtocolError)),
                }
            }
            StreamOpen::Bulk { offer } => {
                let allowed = matches!(self.judge(self.rules.bulk()), Ok(Some(())));
                let slot = Arc::clone(&self.link.bulk_incoming).try_acquire_owned();
                if let Ok(slot) = slot
                    && allowed
                {
                    set_priority(&send, PRIORITY_BULK);
                    let from = self.rules.peer();
                    let stream = BulkStream::new(send, recv, slot);
                    self.emit(NetEvent::BulkRequest {
                        from,
                        offer,
                        stream,
                    })
                    .await;
                } else {
                    // An error for the other side; just dropping would look like a normal end.
                    let _ = send.reset(1u32.into());
                }
            }
            StreamOpen::Manifest { .. } => self.link.stop(Some(GoodbyeReason::ProtocolError)),
        }
    }

    /// Reads one manifest at a time: keeps the order and at most 4 MiB in memory.
    async fn accept_manifests(self) {
        while let Ok(recv) = self.link.conn.accept_uni().await {
            let mut recv = FrameReader::new(recv);
            match timeout(MANIFEST_TIMEOUT, self.read_manifest(&mut recv)).await {
                Ok(Ok(Some((owner, manifest)))) => {
                    let from = self.rules.peer();
                    let event = NetEvent::Manifest {
                        from,
                        owner,
                        manifest,
                    };
                    if !self.emit(event).await {
                        return;
                    }
                }
                Ok(Ok(None)) | Ok(Err(NetError::StreamReset)) | Err(_) => recv.stop(),
                Ok(Err(e)) => return self.read_failed(&e),
            }
        }
    }

    async fn read_manifest(
        &self,
        recv: &mut FrameReader,
    ) -> Result<Option<(PeerId, SetupManifest)>, NetError> {
        let StreamOpen::Manifest { peer } = recv.expect(FrameKind::Handshake).await? else {
            self.link.stop(Some(GoodbyeReason::ProtocolError));
            return Ok(None);
        };
        match self.judge(self.rules.manifest(peer)) {
            Ok(Some(owner)) => Ok(Some((owner, recv.expect(FrameKind::Manifest).await?))),
            Ok(None) | Err(()) => Ok(None),
        }
    }
}
