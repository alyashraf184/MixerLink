//! Local storage: settings, database, device key, backups.
//!
//! Everything here is **blocking** disk work: async code must call it through
//! `spawn_blocking`. Error messages never contain full paths, so they can be shown and logged.

pub mod backups;
pub mod config;
pub mod db;
pub mod dirs;
pub mod error;
mod fsutil;
pub mod identity;

pub use backups::{BackupId, BackupInfo, BackupLimits, Backups};
pub use config::{Config, ConfigProblem, LoadOutcome};
pub use db::{
    AuditEntry, AuditKind, BannedDevice, OpenOutcome, RoomHistoryEntry, Store, TrustedDevice,
};
pub use dirs::DataDirs;
pub use error::StoreError;
pub use identity::{IdentityFile, IdentityOutcome};
