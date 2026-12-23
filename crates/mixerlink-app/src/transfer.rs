//! Moves files between a network stream and the disk. Each transfer is its own task, so the
//! coordinator never waits for one.
//!
//! * [`pull`]: we receive a file we accepted.
//! * [`serve`]: we send a file we offered.
//! * [`relay`]: as host, we pass a file on. Nothing is stored; at most one message is held.
//!
//! Every wait has a limit, so a silent peer cannot keep a transfer open forever.

use mixerlink_assets::{AssetError, AssetLimits, Download, Offered, STALE_AFTER, Sandbox};
use mixerlink_net::{BulkStream, NetError, Room};
use mixerlink_proto::bulk::{BulkMsg, BulkRefusal};
use mixerlink_proto::control::{FileOffer, OfferKind};
use mixerlink_proto::limits::CHUNK_SIZE;
use mixerlink_proto::path_rules::check_component;
use mixerlink_proto::{OfferId, PeerId};
use mixerlink_store::{BackupInfo, Backups};
use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use thiserror::Error;
use tokio::sync::oneshot;
use tokio::time::{sleep, timeout};

/// Without any progress for this long, a transfer fails.
const STALL_LIMIT: Duration = Duration::from_secs(30);
/// Before answering, the receiver checks what it already has of a large file.
const WANT_LIMIT: Duration = Duration::from_secs(180);
const BUSY_PAUSE: Duration = Duration::from_secs(3);
const BUSY_TRIES: u32 = 20;
/// A cancelled transfer needs a moment to let go of its unfinished file.
const LOCKED_PAUSE: Duration = Duration::from_millis(300);
const LOCKED_TRIES: u32 = 10;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub(crate) enum TransferError {
    #[error("cancelled")]
    Cancelled,
    #[error("the connection was lost; accept again to continue where it stopped")]
    ConnectionLost,
    #[error("the other side stopped the transfer")]
    StoppedByOther,
    #[error("nothing arrived for 30 seconds; accept again to continue where it stopped")]
    Stalled,
    #[error("the other side is busy with other transfers; try again later")]
    Busy,
    #[error("{0}")]
    File(#[from] AssetError),
    #[error("{0}")]
    Net(NetError),
    #[error("an internal problem stopped the transfer")]
    Internal,
}

impl From<NetError> for TransferError {
    fn from(e: NetError) -> Self {
        match e {
            NetError::Closed | NetError::NotJoined | NetError::UnknownPeer => Self::ConnectionLost,
            NetError::StreamReset => Self::StoppedByOther,
            NetError::Timeout => Self::Stalled,
            NetError::TooManyStreams => Self::Busy,
            other => Self::Net(other),
        }
    }
}

/// Dropping the sender cancels.
pub(crate) type Cancel = oneshot::Receiver<()>;

async fn within<T>(
    limit: Duration,
    step: impl Future<Output = Result<T, NetError>>,
) -> Result<T, TransferError> {
    match timeout(limit, step).await {
        Ok(result) => Ok(result?),
        Err(_) => Err(TransferError::Stalled),
    }
}

async fn receive(stream: &mut BulkStream, limit: Duration) -> Result<BulkMsg, TransferError> {
    within(limit, stream.recv())
        .await?
        .ok_or(TransferError::StoppedByOther)
}

/// Runs disk work on tokio's threads for blocking work.
async fn on_disk<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, TransferError> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|_| TransferError::Internal)
}

fn add(progress: &AtomicU64, bytes: usize) {
    progress.fetch_add(u64::try_from(bytes).unwrap_or(0), Ordering::Relaxed);
}

const UNEXPECTED: TransferError = TransferError::File(AssetError::UnexpectedMessage);

// ----- receiving -----

/// Where a file goes.
#[derive(Debug, Clone)]
pub(crate) enum Destination {
    /// Chosen by the user.
    Folder(PathBuf),
    /// `Documents\MixerLink\<room name>`.
    ForRoom(String),
}

impl Destination {
    fn open(&self) -> Result<Sandbox, AssetError> {
        let folder = match self {
            Self::Folder(folder) => folder.clone(),
            Self::ForRoom(name) => {
                let dirs = directories::UserDirs::new().ok_or(AssetError::BadFolder)?;
                let documents = dirs.document_dir().ok_or(AssetError::BadFolder)?;
                documents.join("MixerLink").join(folder_name(name))
            }
        };
        Sandbox::open(&folder)
    }
}

/// A room name is chosen by a stranger, so it must follow the same rules as a file name.
fn folder_name(room: &str) -> String {
    let tidy: String = room
        .chars()
        .map(|c| if r#"<>:"/\|?*"#.contains(c) { '_' } else { c })
        .collect();
    let tidy = tidy.trim_matches(|c| c == ' ' || c == '.');
    if check_component(tidy).is_ok() {
        tidy.to_owned()
    } else {
        "Room".to_owned()
    }
}

pub(crate) struct Pull {
    pub room: Room,
    /// The host, or for the host itself the owner.
    pub from: PeerId,
    pub offer: FileOffer,
    pub destination: Destination,
    pub limits: AssetLimits,
    pub backups: Backups,
    /// Bytes on disk so far.
    pub progress: Arc<AtomicU64>,
}

#[derive(Debug, Clone)]
pub(crate) struct Pulled {
    pub path: PathBuf,
    /// Copy of the file with the same name that was already there.
    pub backup: Option<BackupInfo>,
}

pub(crate) async fn pull(job: Pull, cancel: Cancel) -> Result<Pulled, TransferError> {
    let download = tokio::select! {
        biased;
        _ = cancel => return Err(TransferError::Cancelled),
        result = download(&job) => result?,
    };
    // From here on it takes a moment only, so it is not interrupted half-way.
    let Pull { offer, backups, .. } = job;
    let (sandbox, download) = download;
    on_disk(move || save(&sandbox, download, &offer, &backups)).await?
}

fn save(
    sandbox: &Sandbox,
    download: Download,
    offer: &FileOffer,
    backups: &Backups,
) -> Result<Pulled, TransferError> {
    let mut existing = sandbox.root();
    existing.extend(offer.path.components());
    if offer.kind != OfferKind::Checkpoint || !existing.is_file() {
        let path = download.finish()?;
        return Ok(Pulled { path, backup: None });
    }
    let mut backup = None;
    let path = download.finish_after_backup(&existing, |file| {
        backups.create(file).map(|info| backup = Some(info))
    })?;
    Ok(Pulled { path, backup })
}

async fn download(job: &Pull) -> Result<(Sandbox, Download), TransferError> {
    let (sandbox, mut download) = start_download(job).await?;
    let mut tries = 0;
    let (mut stream, header) = loop {
        let opened = async {
            let mut stream = job.room.open_bulk(job.from, job.offer.id).await?;
            match receive(&mut stream, STALL_LIMIT).await? {
                BulkMsg::Refused(BulkRefusal::Busy) => Err(TransferError::Busy),
                header => Ok((stream, header)),
            }
        };
        match opened.await {
            Err(TransferError::Busy) if tries < BUSY_TRIES => {
                tries += 1;
                sleep(BUSY_PAUSE).await;
            }
            other => break other?,
        }
    };

    // The download travels to the disk thread and back, because it is used by one at a time.
    let (returned, want) = on_disk(move || {
        let want = download.on_header(header);
        (download, want)
    })
    .await?;
    download = returned;
    let want = want?;
    let report = |d: &Download| {
        job.progress
            .store(d.progress().received_bytes, Ordering::Relaxed);
    };
    report(&download);
    within(STALL_LIMIT, stream.send(want)).await?;
    loop {
        match receive(&mut stream, STALL_LIMIT).await? {
            BulkMsg::Chunk { index, data } => {
                let (returned, result) = on_disk(move || {
                    let result = download.on_chunk(index, &data.0);
                    (download, result)
                })
                .await?;
                download = returned;
                result?;
                report(&download);
            }
            BulkMsg::Done => break,
            BulkMsg::Refused(why) => return Err(AssetError::Refused(why).into()),
            _ => return Err(UNEXPECTED),
        }
    }
    // The file is complete; how the stream ends does not matter any more.
    let _ = stream.finish().await;
    Ok((sandbox, download))
}

async fn start_download(job: &Pull) -> Result<(Sandbox, Download), TransferError> {
    let mut tries = 0;
    loop {
        let (destination, offer, limits) = (job.destination.clone(), job.offer.clone(), job.limits);
        let started = on_disk(move || {
            let sandbox = destination.open()?;
            if let Err(error) = sandbox.remove_stale_parts(STALE_AFTER) {
                tracing::warn!(%error, "old unfinished downloads were not removed");
            }
            let download = Download::start(&sandbox, &offer, &limits)?;
            Ok((sandbox, download))
        })
        .await?;
        match started {
            Err(AssetError::AlreadyDownloading) if tries < LOCKED_TRIES => {
                tries += 1;
                sleep(LOCKED_PAUSE).await;
            }
            other => return Ok(other?),
        }
    }
}

// ----- sending -----

pub(crate) async fn serve(
    stream: BulkStream,
    file: Arc<Offered>,
    progress: Arc<AtomicU64>,
    cancel: Cancel,
) -> Result<(), TransferError> {
    tokio::select! {
        biased;
        _ = cancel => Err(TransferError::Cancelled),
        result = send_file(stream, file, &progress) => result,
    }
}

async fn send_file(
    mut stream: BulkStream,
    file: Arc<Offered>,
    progress: &AtomicU64,
) -> Result<(), TransferError> {
    within(STALL_LIMIT, stream.send(file.header())).await?;
    let BulkMsg::Want(ranges) = receive(&mut stream, WANT_LIMIT).await? else {
        return Err(UNEXPECTED);
    };
    // What the receiver already has counts as done.
    let missing: u64 = ranges.iter().map(|(_, count)| u64::from(*count)).sum();
    let missing = missing.saturating_mul(CHUNK_SIZE as u64);
    progress.store(file.size().saturating_sub(missing), Ordering::Relaxed);
    let wanted = ranges
        .iter()
        .flat_map(|(start, count)| *start..start.saturating_add(*count));
    for index in wanted {
        let source = Arc::clone(&file);
        let chunk = on_disk(move || source.chunk(index)).await?;
        let chunk = match chunk {
            Ok(chunk) => chunk,
            Err(error) => {
                refuse(stream, BulkRefusal::Unavailable).await;
                return Err(error.into());
            }
        };
        let size = match &chunk {
            BulkMsg::Chunk { data, .. } => data.0.len(),
            _ => 0,
        };
        within(STALL_LIMIT, stream.send(chunk)).await?;
        add(progress, size);
    }
    within(STALL_LIMIT, stream.send(BulkMsg::Done)).await?;
    Ok(stream.finish().await?)
}

/// Says no politely. Best effort.
pub(crate) async fn refuse(mut stream: BulkStream, why: BulkRefusal) {
    if within(STALL_LIMIT, stream.send(BulkMsg::Refused(why)))
        .await
        .is_ok()
    {
        let _ = stream.finish().await;
    }
}

// ----- passing on -----

pub(crate) async fn relay(
    room: Room,
    owner: PeerId,
    offer: OfferId,
    requester: BulkStream,
    cancel: Cancel,
) -> Result<(), TransferError> {
    tokio::select! {
        biased;
        _ = cancel => Err(TransferError::Cancelled),
        result = pass_on(room, owner, offer, requester) => result,
    }
}

/// Follows the order of the protocol strictly, so neither side can keep the other busy with
/// messages that do not belong here.
async fn pass_on(
    room: Room,
    owner: PeerId,
    offer: OfferId,
    mut requester: BulkStream,
) -> Result<(), TransferError> {
    let mut source = match room.open_bulk(owner, offer).await {
        Ok(source) => source,
        Err(error) => {
            let why = match error {
                NetError::TooManyStreams => BulkRefusal::Busy,
                _ => BulkRefusal::Unavailable,
            };
            refuse(requester, why).await;
            return Err(error.into());
        }
    };
    match receive(&mut source, STALL_LIMIT).await? {
        BulkMsg::Refused(why) => {
            refuse(requester, why).await;
            return Ok(());
        }
        header @ BulkMsg::Header { .. } => {
            within(STALL_LIMIT, requester.send(header)).await?;
        }
        _ => return Err(UNEXPECTED),
    }
    let want = receive(&mut requester, WANT_LIMIT).await?;
    let BulkMsg::Want(ranges) = &want else {
        return Err(UNEXPECTED);
    };
    let mut left: u64 = ranges.iter().map(|(_, count)| u64::from(*count)).sum();
    within(STALL_LIMIT, source.send(want)).await?;
    loop {
        let message = receive(&mut source, STALL_LIMIT).await?;
        let last = match &message {
            BulkMsg::Chunk { .. } => {
                left = left.checked_sub(1).ok_or(UNEXPECTED)?;
                false
            }
            BulkMsg::Done | BulkMsg::Refused(_) => true,
            BulkMsg::Header { .. } | BulkMsg::Want(_) => return Err(UNEXPECTED),
        };
        within(STALL_LIMIT, requester.send(message)).await?;
        if last {
            let (a, b) = tokio::join!(source.finish(), requester.finish());
            a.and(b)?;
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn room_names_become_safe_folder_names() {
        assert_eq!(folder_name("Friday beats"), "Friday beats");
        assert_eq!(folder_name(r"..\..\Startup"), "_.._Startup");
        assert_eq!(folder_name("CON"), "Room");
        assert_eq!(folder_name("..."), "Room");
        assert_eq!(folder_name("a:b"), "a_b");
    }
}
