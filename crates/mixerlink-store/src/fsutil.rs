//! Small file helpers. New content is always written to a temporary file in the same
//! folder first and then moved into place, so a crash never leaves a half-written file.

use crate::StoreError;
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf, Prefix};
use std::time::Duration;
use tempfile::{NamedTempFile, TempPath};
use time::OffsetDateTime;

const TEMP_PREFIX: &str = ".mixerlink-";
const TEMP_SUFFIX: &str = ".tmp";
const MAX_NUMBERED: u32 = 999;

/// `C:\...` without `..`. Network paths are refused because merely opening
/// `\\server\share` can send the user's Windows login to that server.
pub fn is_local_absolute(path: &Path) -> bool {
    let mut parts = path.components();
    let drive = matches!(
        parts.next(),
        Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_))
    );
    drive
        && matches!(parts.next(), Some(Component::RootDir))
        && parts.all(|c| matches!(c, Component::Normal(_)))
}

/// Reads at most `max` bytes; `None` when the file is larger.
pub fn read_limited(path: &Path, max: usize) -> io::Result<Option<Vec<u8>>> {
    let limit = u64::try_from(max).unwrap_or(u64::MAX).saturating_add(1);
    let mut data = Vec::new();
    File::open(path)?.take(limit).read_to_end(&mut data)?;
    Ok((data.len() <= max).then_some(data))
}

pub fn temp_in(dir: &Path) -> io::Result<NamedTempFile> {
    tempfile::Builder::new()
        .prefix(TEMP_PREFIX)
        .suffix(TEMP_SUFFIX)
        .tempfile_in(dir)
}

/// Is this a leftover from [`temp_in`] after a crash?
pub fn is_temp_name(name: &str) -> bool {
    name.starts_with(TEMP_PREFIX) && name.ends_with(TEMP_SUFFIX)
}

fn temp_with(path: &Path, bytes: &[u8]) -> io::Result<TempPath> {
    let dir = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let mut temp = temp_in(dir)?;
    temp.write_all(bytes)?;
    temp.as_file().sync_all()?;
    Ok(temp.into_temp_path())
}

/// Replaces `path` in one step: readers see the old or the new content, never a mix.
pub fn write_replacing(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut temp = temp_with(path, bytes)?;
    let mut tries = 0;
    loop {
        match temp.persist(path) {
            Ok(()) => return Ok(()),
            // Virus scanners and indexers hold fresh files open for a moment.
            Err(e) if e.error.kind() == io::ErrorKind::PermissionDenied && tries < 5 => {
                tries += 1;
                temp = e.path;
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(e) => return Err(e.error),
        }
    }
}

/// Creates `path`; fails with `AlreadyExists` instead of overwriting.
pub fn write_new(path: &Path, bytes: &[u8]) -> io::Result<()> {
    temp_with(path, bytes)?
        .persist_noclobber(path)
        .map_err(|e| e.error)
}

/// Moves `temp` to `dir\stem.ext`, or `stem (2).ext`, ... if the name is taken.
/// The move itself refuses to overwrite, so there is no gap between check and move.
pub fn move_to_free_name(
    mut temp: TempPath,
    dir: &Path,
    stem: &str,
    ext: Option<&str>,
) -> Result<PathBuf, StoreError> {
    let ext = ext.map(|e| format!(".{e}")).unwrap_or_default();
    for n in 1..=MAX_NUMBERED {
        let target = if n == 1 {
            dir.join(format!("{stem}{ext}"))
        } else {
            dir.join(format!("{stem} ({n}){ext}"))
        };
        match temp.persist_noclobber(&target) {
            Ok(()) => return Ok(target),
            Err(e) if e.error.kind() == io::ErrorKind::AlreadyExists => temp = e.path,
            Err(e) => return Err(StoreError::io("save the file")(e.error)),
        }
    }
    Err(StoreError::NoFreeName)
}

/// Renames a damaged file to `name.broken-<time>.ext` next to it.
pub fn set_aside(path: &Path) -> Result<PathBuf, StoreError> {
    let fail = StoreError::io("set the damaged file aside");
    let dir = path.parent().ok_or(StoreError::NotLocalPath)?;
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let ext = path.extension().map(|e| e.to_string_lossy());
    let mut old = TempPath::try_from_path(path).map_err(fail)?;
    // This is the user's data, not a throw-away file: never delete it when the move fails.
    old.disable_cleanup(true);
    let name = format!("{stem}.broken-{}", stamp(OffsetDateTime::now_utc()));
    move_to_free_name(old, dir, &name, ext.as_deref())
}

/// `20261223-101112`, UTC.
pub fn stamp(t: OffsetDateTime) -> String {
    format!(
        "{:04}{:02}{:02}-{:02}{:02}{:02}",
        t.year(),
        u8::from(t.month()),
        t.day(),
        t.hour(),
        t.minute(),
        t.second()
    )
}

pub fn unix_ms(t: OffsetDateTime) -> u64 {
    u64::try_from(t.unix_timestamp_nanos() / 1_000_000).unwrap_or(0)
}
