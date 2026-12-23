//! Moving plugin aliases between people, for the command line.

use crate::AppError;
use mixerlink_store::{DataDirs, Store};
use std::path::Path;

fn open(data_dir: Option<&Path>) -> Result<Store, AppError> {
    let dirs = DataDirs::locate(data_dir)?;
    dirs.create()?;
    Ok(Store::open(&dirs.database)?.0)
}

/// All alias rules as a JSON text. Blocks; fails while MixerLink is running.
pub fn export_aliases(data_dir: Option<&Path>) -> Result<String, AppError> {
    Ok(open(data_dir)?.export_aliases()?)
}

/// Adds the rules of an exported text and returns how many there were. All or nothing.
pub fn import_aliases(data_dir: Option<&Path>, json: &str) -> Result<usize, AppError> {
    Ok(open(data_dir)?.import_aliases(json)?)
}
