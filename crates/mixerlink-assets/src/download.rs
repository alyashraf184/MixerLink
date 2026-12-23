//! The receiving side. Nothing the sender says is trusted: every chunk is checked on
//! arrival and the whole file again before it gets its real name.

use crate::sandbox::{Sandbox, open_exclusive, plain};
use crate::{AssetError, content};
use mixerlink_proto::ContentHash;
use mixerlink_proto::List;
use mixerlink_proto::bulk::{BulkMsg, chunk_len};
use mixerlink_proto::codec::Validate;
use mixerlink_proto::control::FileOffer;
use mixerlink_proto::limits::{CHUNK_SIZE, MAX_CHUNKS, MAX_FILE_BYTES};
use mixerlink_proto::path_rules::{SafeRelPath, extension};
use std::ffi::OsString;
use std::fmt::Display;
use std::fs::{self, File};
use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use tempfile::TempPath;

const MIB: u64 = 1024 * 1024;
const MAX_NUMBERED: u32 = 999;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AssetLimits {
    /// Largest single file.
    pub max_file_bytes: u64,
    /// Most space for the whole folder.
    pub quota_bytes: u64,
    /// Disk space that must stay free after the download.
    pub min_free_bytes: u64,
}

impl Default for AssetLimits {
    fn default() -> Self {
        Self {
            max_file_bytes: 500 * MIB,
            quota_bytes: 10 * 1024 * MIB,
            min_free_bytes: 512 * MIB,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Progress {
    /// Includes parts kept from an earlier attempt.
    pub received_bytes: u64,
    pub total_bytes: u64,
}

impl Progress {
    #[must_use]
    pub fn is_complete(&self) -> bool {
        self.received_bytes == self.total_bytes
    }
}

#[derive(Debug)]
struct Chunk {
    hash: ContentHash,
    received: bool,
}

/// One running download.
///
/// Dropping it keeps the unfinished file, so the next [`Download::start`] for the same
/// content continues where this one stopped.
#[derive(Debug)]
pub struct Download {
    folder: Sandbox,
    target: SafeRelPath,
    size: u64,
    hash: ContentHash,
    part: PathBuf,
    /// Held open until the very end: this is the lock against a second download.
    file: File,
    /// Whether `file` had content from an earlier attempt.
    resuming: bool,
    /// Empty until the header arrives.
    chunks: Vec<Chunk>,
    received_bytes: u64,
}

impl Download {
    /// Call only after the user accepted `offer`. Checks limits and reserves disk space.
    pub fn start(
        folder: &Sandbox,
        offer: &FileOffer,
        limits: &AssetLimits,
    ) -> Result<Self, AssetError> {
        offer.check().map_err(|_| AssetError::BadOffer)?;
        let max = limits.max_file_bytes.min(MAX_FILE_BYTES);
        if offer.size > max {
            return Err(AssetError::TooLarge { max });
        }
        // Better to fail now than after the transfer. `finish` checks again.
        folder.folder_for(&offer.path, false)?;

        let part = folder.part_path(&offer.hash)?;
        let present = fs::symlink_metadata(&part).map_or(0, |m| m.len());
        let needed = offer.size.saturating_sub(present);
        if folder.used_bytes()?.saturating_add(needed) > limits.quota_bytes {
            return Err(AssetError::QuotaExceeded);
        }
        let free = fs4::available_space(folder.root())
            .map_err(AssetError::io("check the free disk space"))?;
        if free < needed.saturating_add(limits.min_free_bytes) {
            return Err(AssetError::NotEnoughSpace);
        }

        let file = open_exclusive(&part, true)?;
        let fail = AssetError::io("reserve disk space");
        let resuming = file.metadata().map_err(&fail)?.len() > 0;
        file.set_len(offer.size).map_err(&fail)?;
        Ok(Self {
            folder: folder.clone(),
            target: offer.path.clone(),
            size: offer.size,
            hash: offer.hash,
            part,
            file,
            resuming,
            chunks: Vec::new(),
            received_bytes: 0,
        })
    }

    /// Takes the sender's first message and returns the `Want` to answer with. Parts that
    /// are already on disk with the right hash are not asked for again.
    pub fn on_header(&mut self, msg: BulkMsg) -> Result<BulkMsg, AssetError> {
        if !self.chunks.is_empty() {
            return Err(AssetError::UnexpectedMessage);
        }
        msg.validate().map_err(|_| AssetError::UnexpectedMessage)?;
        let hashes = match msg {
            BulkMsg::Header {
                size,
                hash,
                chunk_hashes,
            } => {
                if size != self.size || hash != self.hash {
                    return Err(AssetError::OfferMismatch);
                }
                chunk_hashes.into_vec()
            }
            BulkMsg::Refused(why) => return Err(AssetError::Refused(why)),
            _ => return Err(AssetError::UnexpectedMessage),
        };

        let mut chunks = Vec::with_capacity(hashes.len());
        let mut want: Vec<(u32, u32)> = Vec::new();
        for (index, hash) in (0u32..).zip(hashes) {
            let received = self.resuming && self.read_chunk(index)? == Some(hash);
            if received {
                let len = chunk_len(self.size, index).unwrap_or(0);
                self.received_bytes = self.received_bytes.saturating_add(len as u64);
            } else {
                match want.last_mut() {
                    Some((start, count)) if *start + *count == index => *count += 1,
                    _ => want.push((index, 1)),
                }
            }
            chunks.push(Chunk { hash, received });
        }
        self.chunks = chunks;
        let want: List<_, MAX_CHUNKS> =
            List::new(want).map_err(|_| AssetError::UnexpectedMessage)?;
        Ok(BulkMsg::Want(want))
    }

    /// Checks and stores one chunk. Any error means the sender is broken or hostile, or the
    /// disk failed; stop the transfer. Data stored so far stays usable.
    pub fn on_chunk(&mut self, index: u32, data: &[u8]) -> Result<Progress, AssetError> {
        let chunk = usize::try_from(index)
            .ok()
            .and_then(|i| self.chunks.get_mut(i))
            .filter(|c| !c.received)
            .ok_or(AssetError::UnexpectedChunk)?;
        if chunk_len(self.size, index) != Some(data.len()) {
            return Err(AssetError::WrongChunkSize);
        }
        if content::hash(data) != chunk.hash {
            return Err(AssetError::ChunkDamaged);
        }
        self.file
            .seek(SeekFrom::Start(chunk_start(index)))
            .and_then(|_| self.file.write_all(data))
            .map_err(AssetError::io("save the received data"))?;
        chunk.received = true;
        self.received_bytes = self.received_bytes.saturating_add(data.len() as u64);
        Ok(self.progress())
    }

    #[must_use]
    pub fn progress(&self) -> Progress {
        Progress {
            received_bytes: self.received_bytes,
            total_bytes: self.size,
        }
    }

    /// Verifies the whole file and gives it its real name; returns the final path. An
    /// existing file is never replaced: the new one becomes `name (2).wav` and so on.
    pub fn finish(mut self) -> Result<PathBuf, AssetError> {
        if let Err(e) = self.verify() {
            return Err(self.reject(e));
        }
        self.publish()
    }

    /// Like [`Download::finish`], but first lets the caller back up the user's own copy of
    /// the project. `backup` runs only when the received file is proven good, and if it
    /// fails, nothing is saved under a real name (the download can be resumed).
    pub fn finish_after_backup<E: Display>(
        mut self,
        existing: &Path,
        backup: impl FnOnce(&Path) -> Result<(), E>,
    ) -> Result<PathBuf, AssetError> {
        if let Err(e) = self.verify() {
            return Err(self.reject(e));
        }
        backup(existing).map_err(|e| AssetError::BackupFailed(e.to_string()))?;
        self.publish()
    }

    /// Stops and deletes what was received so far.
    pub fn discard(self) -> Result<(), AssetError> {
        let Self { file, part, .. } = self;
        drop(file);
        fs::remove_file(part).map_err(AssetError::io("delete the unfinished download"))
    }

    /// Hash of a chunk already on disk; `None` if there is no such chunk.
    fn read_chunk(&mut self, index: u32) -> Result<Option<ContentHash>, AssetError> {
        let Some(len) = chunk_len(self.size, index) else {
            return Ok(None);
        };
        let mut data = vec![0u8; len];
        self.file
            .seek(SeekFrom::Start(chunk_start(index)))
            .and_then(|_| self.file.read_exact(&mut data))
            .map_err(AssetError::io("read the unfinished download"))?;
        Ok(Some(content::hash(&data)))
    }

    fn verify(&mut self) -> Result<(), AssetError> {
        if self.chunks.is_empty() || self.chunks.iter().any(|c| !c.received) {
            return Err(AssetError::Incomplete);
        }
        let fail = AssetError::io("check the received file");
        self.file.sync_all().map_err(&fail)?;
        self.file.seek(SeekFrom::Start(0)).map_err(&fail)?;
        let mut hasher = blake3::Hasher::new();
        let mut buffer = vec![0u8; CHUNK_SIZE];
        let mut left = self.size;
        while left > 0 {
            let want = usize::try_from(left).unwrap_or(usize::MAX).min(CHUNK_SIZE);
            let data = buffer.get_mut(..want).ok_or(AssetError::Incomplete)?;
            self.file.read_exact(data).map_err(&fail)?;
            if left == self.size {
                let ext = extension(self.target.file_name()).unwrap_or_default();
                let head = data.get(..content::HEAD).unwrap_or(data);
                if !content::matches_extension(&ext, head) {
                    return Err(AssetError::WrongContent);
                }
            }
            hasher.update(data);
            left = left.saturating_sub(want as u64);
        }
        if *hasher.finalize().as_bytes() == self.hash.0 {
            Ok(())
        } else {
            Err(AssetError::HashMismatch)
        }
    }

    /// A complete but wrong file can never become right, so it is deleted.
    fn reject(self, error: AssetError) -> AssetError {
        if matches!(error, AssetError::HashMismatch | AssetError::WrongContent)
            && let Err(e) = self.discard()
        {
            tracing::warn!("{e}");
        }
        error
    }

    /// Moves the verified file to its real name.
    ///
    /// "Is the name free?" followed by a rename would leave a gap in which another file can
    /// appear, and Rust's `fs::rename` would then overwrite it. `persist_noclobber` uses the
    /// Windows move that fails when the target exists, so check and move are one step. The
    /// file stays locked meanwhile, so no second download can write to it.
    fn publish(self) -> Result<PathBuf, AssetError> {
        let fail = AssetError::io("save the file under its name");
        let dir = self.folder.folder_for(&self.target, true)?;
        mark_as_downloaded(&self.part);
        let name = self.target.file_name();
        let (stem, ext) = name.rsplit_once('.').ok_or(AssetError::WrongType)?;

        let mut part = TempPath::try_from_path(&self.part).map_err(&fail)?;
        // Keep the data for another attempt if moving fails.
        part.disable_cleanup(true);
        for n in 1..=MAX_NUMBERED {
            let target = if n == 1 {
                dir.join(name)
            } else {
                dir.join(format!("{stem} ({n}).{ext}"))
            };
            match part.persist_noclobber(&target) {
                Ok(()) => return Ok(plain(&target)),
                Err(e) if e.error.kind() == ErrorKind::AlreadyExists => part = e.path,
                Err(e) => return Err(fail(e.error)),
            }
        }
        Err(AssetError::NoFreeName)
    }
}

fn chunk_start(index: u32) -> u64 {
    u64::from(index).saturating_mul(CHUNK_SIZE as u64)
}

/// Adds the note Windows attaches to files from the internet ("Mark of the Web"), so other
/// programs treat the file with care. Best effort: USB sticks (FAT) cannot store it.
fn mark_as_downloaded(path: &Path) {
    let mut stream = OsString::from(path);
    stream.push(":Zone.Identifier");
    if fs::write(stream, "[ZoneTransfer]\r\nZoneId=3\r\n").is_err() {
        tracing::debug!("the received file could not be marked as downloaded");
    }
}
