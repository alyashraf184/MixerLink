//! Safe file transfer: a folder sandbox, chunk and file hashes, verified saving.
//!
//! No networking: the app moves [`mixerlink_proto::bulk::BulkMsg`]s between these types and
//! the network. All functions **block** on the disk, so async code must use `spawn_blocking`.
//! Error messages never contain full paths.

mod content;
mod download;
mod error;
mod offered;
mod sandbox;

pub use download::{AssetLimits, Download, Progress};
pub use error::AssetError;
pub use offered::Offered;
pub use sandbox::{STALE_AFTER, Sandbox};
