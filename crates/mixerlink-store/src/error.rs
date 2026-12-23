use crate::config::ConfigProblem;
use std::io;
use thiserror::Error;

/// Everything that can go wrong in local storage. Safe to show and to log.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum StoreError {
    /// Only the kind is kept: some system errors carry the full path in their text.
    #[error("could not {action}: {kind}")]
    Io {
        action: &'static str,
        kind: io::ErrorKind,
    },
    #[error("Windows did not say where this user's app data folder is")]
    NoDataFolder,
    #[error("the folder must be a full path on this computer, such as C:\\Music")]
    NotLocalPath,
    #[error("this setting is not valid: {0}")]
    InvalidConfig(ConfigProblem),
    #[error("the data could not be converted for saving")]
    Encode,

    #[error("the device key file is damaged ({0}); it was left as it is")]
    IdentityDamaged(&'static str),
    #[error("a new device key could not be created: {0}")]
    IdentityNotCreated(String),

    #[error("MixerLink is already running")]
    AlreadyRunning,
    #[error("the database was made by a newer MixerLink (format {found}); please update")]
    NewerDatabase { found: u32 },
    #[error("database problem: {0}")]
    Database(String),
    #[error("nobody can be remembered as host")]
    HostRole,
    #[error("this device is banned; remove the ban first")]
    DeviceBanned,
    #[error("too many {what}; the limit is {max}")]
    LimitReached { what: &'static str, max: usize },

    #[error("an alias needs two different, non-empty names")]
    InvalidAlias,
    #[error("the alias file is larger than 1 MB")]
    AliasFileTooLarge,
    #[error("this is not a valid MixerLink alias file")]
    AliasFileInvalid,

    #[error("this is not a backup number")]
    BadBackupId,
    #[error("the backup does not exist any more")]
    BackupMissing,
    #[error("the backup is damaged and was not restored")]
    BackupDamaged,
    #[error("the file is not an ordinary file")]
    NotAFile,
    #[error("the file changed while it was being copied; please try again")]
    SourceChanged,
    #[error("the file is larger than the space allowed for backups")]
    BackupTooLarge,
    #[error("too many files with this name already exist")]
    NoFreeName,
}

impl StoreError {
    /// For `map_err`: remembers what was being done, drops the path.
    pub(crate) fn io(action: &'static str) -> impl Fn(io::Error) -> Self {
        move |e| Self::Io {
            action,
            kind: e.kind(),
        }
    }
}
