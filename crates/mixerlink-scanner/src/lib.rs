//! Finds FL Studio and the installed plugins, and compares the setups of several people.
//!
//! The scanner only ever *reads* files. It never loads or runs a plugin, because plugin
//! code is code we do not trust. Everything it learns about this PC passes through
//! [`redact::Redactor`] before it reaches the manifest that other people receive.

pub mod compare;
pub mod export;
pub mod flp;
pub mod moduleinfo;
pub mod names;
pub mod nfo;
pub mod pe;
pub mod redact;
pub mod version;

mod bytes;
mod scan;
mod system;
mod walk;

pub use compare::compare;
pub use export::{to_json, to_markdown};
pub use scan::{ScanOptions, ScanResult, fl_user_data_dir, scan};
pub use system::{ScanRoots, is_local_path, os_label};

/// Errors never contain a path, so they are safe to log.
#[derive(Debug, thiserror::Error)]
pub enum ScanError {
    #[error("the file could not be read: {0}")]
    Io(#[from] std::io::Error),
    #[error("this is not an FL Studio project file")]
    NotAnFlp,
    #[error("the file is larger than the {max_mb} MB limit")]
    TooLarge { max_mb: u64 },
}
