use mixerlink_proto::bulk::BulkRefusal;
use std::io;
use thiserror::Error;

/// Everything that can go wrong with a file transfer. Safe to show and to log.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum AssetError {
    /// Only the kind is kept: some system errors carry the full path in their text.
    #[error("could not {action}: {kind}")]
    Io {
        action: &'static str,
        kind: io::ErrorKind,
    },
    #[error("the disk is full")]
    DiskFull,

    #[error("the folder for received files must be a normal folder on this computer")]
    BadFolder,
    #[error("a folder in the path is a link to somewhere else")]
    LinkInPath,
    #[error("the file would end up outside the folder for received files")]
    OutsideFolder,
    #[error("the file name is too long for this folder")]
    PathTooLong,
    #[error("too many files with this name already exist")]
    NoFreeName,
    #[error("the folder for received files contains too many files")]
    TooManyFiles,

    #[error("this is not an ordinary file")]
    NotAFile,
    #[error("the file is empty")]
    Empty,
    #[error("the file is larger than allowed ({max} bytes)")]
    TooLarge { max: u64 },
    #[error("this file type cannot be shared here")]
    WrongType,
    #[error("the content does not fit the file type")]
    WrongContent,
    #[error("the file changed or disappeared after it was offered")]
    Unavailable,

    #[error("the offer is not valid")]
    BadOffer,
    #[error("the folder for received files has reached its size limit")]
    QuotaExceeded,
    #[error("there is not enough free disk space")]
    NotEnoughSpace,
    #[error("this file is already being downloaded")]
    AlreadyDownloading,
    #[error("the other side cannot send the file: {0:?}")]
    Refused(BulkRefusal),
    #[error("the other side sent something unexpected")]
    UnexpectedMessage,
    #[error("the file is not the one that was offered")]
    OfferMismatch,
    #[error("a part of the file arrived that was not asked for")]
    UnexpectedChunk,
    #[error("a part of the file has the wrong size")]
    WrongChunkSize,
    #[error("a part of the file arrived damaged")]
    ChunkDamaged,
    #[error("the file is not complete yet")]
    Incomplete,
    #[error("the complete file does not match its checksum and was deleted")]
    HashMismatch,
    #[error("the backup of the existing project failed, so nothing was saved: {0}")]
    BackupFailed(String),
}

impl AssetError {
    /// For `map_err`: remembers what was being done, drops the path.
    pub(crate) fn io(action: &'static str) -> impl Fn(io::Error) -> Self {
        move |e| match e.kind() {
            io::ErrorKind::StorageFull => Self::DiskFull,
            kind => Self::Io { action, kind },
        }
    }
}
