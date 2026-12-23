//! Moves files between the simulated people, the way the app does: the owner serves chunks,
//! the host passes them on, the receiver checks everything and saves inside its sandbox.

use anyhow::{Context, Result, bail};
use mixerlink_assets::{AssetLimits, Download, Offered, Sandbox};
use mixerlink_net::{BulkStream, Room};
use mixerlink_proto::PeerId;
use mixerlink_proto::bulk::BulkMsg;
use mixerlink_proto::control::FileOffer;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::task::spawn_blocking;

/// Owner's side of one transfer.
pub(crate) async fn serve(mut stream: BulkStream, file: Arc<Offered>) -> Result<()> {
    stream.send(file.header()).await?;
    let Some(BulkMsg::Want(ranges)) = stream.recv().await? else {
        bail!("the receiver did not say what it wants");
    };
    for (start, count) in ranges.iter().copied() {
        for index in start..start.saturating_add(count) {
            let file = Arc::clone(&file);
            let chunk = spawn_blocking(move || file.chunk(index)).await??;
            stream.send(chunk).await?;
        }
    }
    stream.send(BulkMsg::Done).await?;
    stream.finish().await?;
    Ok(())
}

/// Host's side when the file belongs to somebody else.
pub(crate) async fn relay(
    mut receiver: BulkStream,
    room: Room,
    owner: PeerId,
    offer: FileOffer,
) -> Result<()> {
    let mut source = room.open_bulk(owner, offer.id).await?;
    loop {
        // `recv` may be cancelled safely; `send` runs to its end inside the branch.
        tokio::select! {
            msg = source.recv() => match msg? {
                Some(msg) => {
                    let last = msg == BulkMsg::Done;
                    receiver.send(msg).await?;
                    if last {
                        break;
                    }
                }
                None => bail!("the owner stopped early"),
            },
            msg = receiver.recv() => match msg? {
                Some(msg) => source.send(msg).await?,
                None => bail!("the receiver stopped early"),
            },
        }
    }
    receiver.finish().await?;
    // The owner already has all it needs; only a tidy end is missing.
    let _ = source.finish().await;
    Ok(())
}

/// Receiver's side. A broken transfer keeps its parts, so calling this again goes on.
pub(crate) async fn fetch(
    room: Room,
    ask: PeerId,
    offer: FileOffer,
    folder: PathBuf,
) -> Result<PathBuf> {
    let mut stream = room.open_bulk(ask, offer.id).await?;
    let mut download = spawn_blocking(move || {
        let sandbox = Sandbox::open(&folder)?;
        Download::start(&sandbox, &offer, &AssetLimits::default())
    })
    .await??;
    let header = stream.recv().await?.context("no header arrived")?;
    let want;
    (download, want) = spawn_blocking(move || {
        let want = download.on_header(header);
        (download, want)
    })
    .await?;
    stream.send(want?).await?;
    loop {
        match stream.recv().await?.context("the transfer ended early")? {
            BulkMsg::Chunk { index, data } => {
                let progress;
                (download, progress) = spawn_blocking(move || {
                    let progress = download.on_chunk(index, &data.0);
                    (download, progress)
                })
                .await?;
                progress?;
            }
            BulkMsg::Done => break,
            other => bail!("unexpected message during a transfer: {other:?}"),
        }
    }
    let saved = spawn_blocking(move || download.finish()).await?;
    let _ = stream.finish().await;
    Ok(saved?)
}
