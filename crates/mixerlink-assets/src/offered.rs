//! The sending side: a local file that others may ask for.

use crate::{AssetError, content};
use mixerlink_proto::bulk::{BulkMsg, ChunkData, chunk_len};
use mixerlink_proto::control::{FileOffer, Note, OfferKind};
use mixerlink_proto::limits::{CHUNK_SIZE, MAX_CHUNKS, MAX_FILE_BYTES, MAX_FILE_NAME};
use mixerlink_proto::path_rules::{PROJECT_EXTENSION, SAMPLE_EXTENSIONS, SafeRelPath, extension};
use mixerlink_proto::{ContentHash, List, OfferId, PeerId, ProtoError, Text};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// A local file that was checked and hashed. The file is not kept open, so FL Studio can
/// still save it; every chunk is checked against its hash again before it is sent.
#[derive(Debug, Clone)]
pub struct Offered {
    path: PathBuf,
    kind: OfferKind,
    name: SafeRelPath,
    size: u64,
    hash: ContentHash,
    chunk_hashes: List<ContentHash, MAX_CHUNKS>,
}

impl Offered {
    /// Reads the whole file once to check and hash it.
    pub fn prepare(path: &Path, kind: OfferKind) -> Result<Self, AssetError> {
        let fail = AssetError::io("read the file");
        let local_name = path.file_name().unwrap_or_default().to_string_lossy();
        let ext = extension(&local_name).ok_or(AssetError::WrongType)?;
        let type_ok = match kind {
            OfferKind::Checkpoint => ext == PROJECT_EXTENSION,
            OfferKind::Sample => SAMPLE_EXTENSIONS.contains(&ext.as_str()),
        };
        if !type_ok {
            return Err(AssetError::WrongType);
        }

        let mut file = File::open(path).map_err(&fail)?;
        let meta = file.metadata().map_err(&fail)?;
        if !meta.is_file() {
            return Err(AssetError::NotAFile);
        }
        let size = meta.len();
        if size == 0 {
            return Err(AssetError::Empty);
        }
        if size > MAX_FILE_BYTES {
            return Err(AssetError::TooLarge {
                max: MAX_FILE_BYTES,
            });
        }

        let mut whole = blake3::Hasher::new();
        let mut hashes = Vec::new();
        let mut chunk = Vec::with_capacity(CHUNK_SIZE);
        let mut index = 0u32;
        while let Some(expected) = chunk_len(size, index) {
            chunk.clear();
            (&mut file)
                .take(CHUNK_SIZE as u64)
                .read_to_end(&mut chunk)
                .map_err(&fail)?;
            // Shorter or longer than a moment ago: somebody is writing to it.
            if chunk.len() != expected {
                return Err(AssetError::Unavailable);
            }
            if index == 0 && !content::matches_extension(&ext, &chunk) {
                return Err(AssetError::WrongContent);
            }
            whole.update(&chunk);
            hashes.push(content::hash(&chunk));
            index += 1;
        }
        Ok(Self {
            path: path.to_path_buf(),
            kind,
            name: safe_name(&local_name, &ext, kind).map_err(|_| AssetError::WrongType)?,
            size,
            hash: ContentHash(*whole.finalize().as_bytes()),
            chunk_hashes: List::new(hashes).map_err(|_| AssetError::TooLarge {
                max: MAX_FILE_BYTES,
            })?,
        })
    }

    #[must_use]
    pub fn header(&self) -> BulkMsg {
        BulkMsg::Header {
            size: self.size,
            hash: self.hash,
            chunk_hashes: self.chunk_hashes.clone(),
        }
    }

    /// Reads one chunk. [`AssetError::Unavailable`] when the file is no longer the one that
    /// was offered, so wrong data is never sent.
    pub fn chunk(&self, index: u32) -> Result<BulkMsg, AssetError> {
        let len = chunk_len(self.size, index).ok_or(AssetError::UnexpectedChunk)?;
        let expected = usize::try_from(index)
            .ok()
            .and_then(|i| self.chunk_hashes.get(i))
            .ok_or(AssetError::UnexpectedChunk)?;
        let mut data = vec![0u8; len];
        let start = u64::from(index).saturating_mul(CHUNK_SIZE as u64);
        let read = File::open(&self.path).and_then(|mut file| {
            file.seek(SeekFrom::Start(start))?;
            file.read_exact(&mut data)
        });
        if read.is_err() || content::hash(&data) != *expected {
            return Err(AssetError::Unavailable);
        }
        Ok(BulkMsg::Chunk {
            index,
            data: ChunkData(data),
        })
    }

    /// The announcement for the room. Only the file name is shared, never the folder.
    #[must_use]
    pub fn to_offer(
        &self,
        id: OfferId,
        owner: PeerId,
        note: Note,
        fl_version: Option<Text<32>>,
        created_unix_ms: u64,
    ) -> FileOffer {
        FileOffer {
            id,
            owner,
            kind: self.kind,
            path: self.name.clone(),
            size: self.size,
            hash: self.hash,
            note,
            fl_version,
            created_unix_ms,
        }
    }

    #[must_use]
    pub fn size(&self) -> u64 {
        self.size
    }
    #[must_use]
    pub fn hash(&self) -> ContentHash {
        self.hash
    }
}

/// Turns a local file name into one that every receiver accepts.
fn safe_name(local: &str, ext: &str, kind: OfferKind) -> Result<SafeRelPath, ProtoError> {
    if let Ok(name) = SafeRelPath::parse(local) {
        return Ok(name);
    }
    let stem = local.rsplit_once('.').map_or(local, |(stem, _)| stem);
    let room = MAX_FILE_NAME.saturating_sub(ext.len() + 2);
    let mut units = 0;
    let stem: String = Text::<MAX_FILE_NAME>::clean(stem)
        .chars()
        .map(|c| if r#"<>:"/\|?*"#.contains(c) { '_' } else { c })
        .take_while(|c| {
            units += c.len_utf16();
            units <= room
        })
        .collect();
    let stem = match (stem.is_empty(), kind) {
        (false, _) => stem.as_str(),
        (true, OfferKind::Checkpoint) => "project",
        (true, OfferKind::Sample) => "sample",
    };
    // The underscore turns a device name such as `CON` into an ordinary one.
    SafeRelPath::parse(&format!("{stem}.{ext}"))
        .or_else(|_| SafeRelPath::parse(&format!("_{stem}.{ext}")))
}
