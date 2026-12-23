//! Copies of project files, made before anything could replace them.
//!
//! A backup is two files: `<id> <name>` (the copy) and `<id>.json` (name, size, hash).

use crate::{StoreError, fsutil};
use mixerlink_proto::ContentHash;
use mixerlink_proto::limits::MAX_FILE_NAME;
use mixerlink_proto::path_rules::check_component;
use mixerlink_proto::text::Text;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::fs::{self, File};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};
use tempfile::TempPath;
use time::OffsetDateTime;

const SIDECAR_VERSION: u32 = 1;
const MAX_SIDECAR: usize = 16 * 1024;
/// Enough for any sensible setting of `keep`; stops a flooded folder from stalling us.
const MAX_FOLDER_ENTRIES: usize = 20_000;
const LEFTOVER_AGE: Duration = Duration::from_secs(24 * 60 * 60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BackupLimits {
    /// How many backups are kept.
    pub keep: usize,
    /// Most disk space for all backups together.
    pub max_total_bytes: u64,
}

impl Default for BackupLimits {
    fn default() -> Self {
        Self {
            keep: 50,
            max_total_bytes: 5 * 1024 * 1024 * 1024,
        }
    }
}

/// `20261223-101112-123-00`: UTC time with milliseconds and a counter. Only digits and
/// dashes are accepted, so an id can never point outside the backup folder.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct BackupId(String);

impl BackupId {
    pub fn parse(text: &str) -> Result<Self, StoreError> {
        let mut parts = text.split('-');
        let shape_ok = [8, 6, 3, 2].into_iter().all(|len| {
            parts
                .next()
                .is_some_and(|p| p.len() == len && p.bytes().all(|b| b.is_ascii_digit()))
        });
        if shape_ok && parts.next().is_none() {
            Ok(Self(text.to_owned()))
        } else {
            Err(StoreError::BadBackupId)
        }
    }

    fn new(now: OffsetDateTime, counter: u8) -> Self {
        let (time, ms) = (fsutil::stamp(now), now.millisecond());
        Self(format!("{time}-{ms:03}-{:02}", counter.min(99)))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for BackupId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
impl TryFrom<String> for BackupId {
    type Error = StoreError;
    fn try_from(text: String) -> Result<Self, StoreError> {
        Self::parse(&text)
    }
}
impl From<BackupId> for String {
    fn from(id: BackupId) -> Self {
        id.0
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupInfo {
    pub id: BackupId,
    /// Name of the file that was backed up, for display.
    pub original_name: String,
    pub size: u64,
    pub hash: ContentHash,
    pub created_unix_ms: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Sidecar {
    version: u32,
    id: BackupId,
    /// Name of the copy inside the backup folder.
    file: String,
    original_name: Text<MAX_FILE_NAME>,
    size: u64,
    /// BLAKE3, lowercase hex.
    hash: String,
    created_unix_ms: u64,
}

/// The backup folder. All methods block.
#[derive(Debug, Clone)]
pub struct Backups {
    dir: PathBuf,
    limits: BackupLimits,
}

impl Backups {
    /// Creates the folder if needed.
    pub fn open(dir: &Path, limits: BackupLimits) -> Result<Self, StoreError> {
        fs::create_dir_all(dir).map_err(StoreError::io("create the backup folder"))?;
        Ok(Self {
            dir: dir.to_path_buf(),
            limits,
        })
    }

    /// Copies `source` into the backup folder, then removes the oldest backups that are
    /// over the limits. The new backup itself is never removed.
    pub fn create(&self, source: &Path) -> Result<BackupInfo, StoreError> {
        let fail = StoreError::io("read the file to back up");
        let mut input = File::open(source).map_err(&fail)?;
        let before = input.metadata().map_err(&fail)?;
        if !before.is_file() {
            return Err(StoreError::NotAFile);
        }
        if before.len() > self.limits.max_total_bytes {
            return Err(StoreError::BackupTooLarge);
        }
        let (copy, size, hash) = copy_hashed(&mut input, &self.dir, before.len())?;
        let after = input.metadata().map_err(&fail)?;
        // The user may have pressed Save in FL Studio during the copy.
        if size != before.len()
            || after.len() != before.len()
            || after.modified().ok() != before.modified().ok()
        {
            return Err(StoreError::SourceChanged);
        }

        let now = OffsetDateTime::now_utc();
        let original = source.file_name().unwrap_or_default().to_string_lossy();
        let mut copy = Some(copy);
        for counter in 0..=99 {
            let id = BackupId::new(now, counter);
            let sidecar = Sidecar {
                version: SIDECAR_VERSION,
                file: format!("{id} {}", tidy_name(&original)),
                original_name: Text::clean(&original),
                size,
                hash: hash.to_hex(),
                created_unix_ms: fsutil::unix_ms(now),
                id,
            };
            let json = serde_json::to_vec_pretty(&sidecar).map_err(|_| StoreError::Encode)?;
            let json_path = self.sidecar_path(&sidecar.id);
            // Creating the sidecar reserves the id.
            match fsutil::write_new(&json_path, &json) {
                Ok(()) => {}
                Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(StoreError::io("save the backup")(e)),
            }
            let Some(copy) = copy.take() else { break };
            if let Err(e) = copy.persist_noclobber(self.dir.join(&sidecar.file)) {
                let _ = fs::remove_file(&json_path);
                return Err(StoreError::io("save the backup")(e.error));
            }
            let info = to_info(&sidecar, hash);
            // The backup is safe already; not being able to tidy up must not look like a failure.
            if let Err(e) = self.prune(&info.id) {
                tracing::warn!("could not remove old backups: {e}");
            }
            return Ok(info);
        }
        Err(StoreError::NoFreeName)
    }

    /// Newest first. Entries that are damaged or incomplete are left out.
    pub fn list(&self) -> Result<Vec<BackupInfo>, StoreError> {
        let fail = StoreError::io("read the backup folder");
        let mut found = Vec::new();
        for entry in fs::read_dir(&self.dir)
            .map_err(&fail)?
            .take(MAX_FOLDER_ENTRIES)
        {
            let name = entry.map_err(&fail)?.file_name();
            let id = name
                .to_str()
                .and_then(|n| n.strip_suffix(".json"))
                .and_then(|n| BackupId::parse(n).ok());
            let Some(id) = id else { continue };
            match self.read_sidecar(&id) {
                Ok((sidecar, hash)) if self.dir.join(&sidecar.file).is_file() => {
                    found.push(to_info(&sidecar, hash));
                }
                _ => tracing::warn!(%id, "skipped an incomplete backup"),
            }
        }
        found.sort_by(|a, b| b.id.cmp(&a.id));
        Ok(found)
    }

    /// Copies a backup to `destination`, or to `name (2).flp`, ... if that name is taken.
    /// Nothing is overwritten, and nothing appears there unless the hash is right.
    pub fn restore(&self, id: &BackupId, destination: &Path) -> Result<PathBuf, StoreError> {
        let (sidecar, expected) = self.read_sidecar(id)?;
        let dir = destination
            .parent()
            .filter(|_| destination.is_absolute())
            .ok_or(StoreError::NotLocalPath)?;
        let stem = destination.file_stem().ok_or(StoreError::NotLocalPath)?;
        let ext = destination.extension().map(|e| e.to_string_lossy());
        let mut input = match File::open(self.dir.join(&sidecar.file)) {
            Ok(file) => file,
            Err(e) if e.kind() == ErrorKind::NotFound => return Err(StoreError::BackupMissing),
            Err(e) => return Err(StoreError::io("read the backup")(e)),
        };
        let (copy, size, hash) = copy_hashed(&mut input, dir, sidecar.size)?;
        if size != sidecar.size || hash != expected {
            return Err(StoreError::BackupDamaged);
        }
        fsutil::move_to_free_name(copy, dir, &stem.to_string_lossy(), ext.as_deref())
    }

    pub fn delete(&self, id: &BackupId) -> Result<(), StoreError> {
        let fail = StoreError::io("delete the backup");
        let sidecar = self.read_sidecar(id)?.0;
        match fs::remove_file(self.dir.join(&sidecar.file)) {
            Err(e) if e.kind() != ErrorKind::NotFound => return Err(fail(e)),
            _ => {}
        }
        fs::remove_file(self.sidecar_path(id)).map_err(fail)
    }

    fn sidecar_path(&self, id: &BackupId) -> PathBuf {
        self.dir.join(format!("{id}.json"))
    }

    fn read_sidecar(&self, id: &BackupId) -> Result<(Sidecar, ContentHash), StoreError> {
        let bytes = match fsutil::read_limited(&self.sidecar_path(id), MAX_SIDECAR) {
            Ok(Some(bytes)) => bytes,
            Ok(None) => return Err(StoreError::BackupDamaged),
            Err(e) if e.kind() == ErrorKind::NotFound => return Err(StoreError::BackupMissing),
            Err(e) => return Err(StoreError::io("read the backup")(e)),
        };
        let sidecar: Sidecar =
            serde_json::from_slice(&bytes).map_err(|_| StoreError::BackupDamaged)?;
        // The sidecar is a plain file anybody can edit, so its file name is checked again.
        let name_ok = check_component(&sidecar.file).is_ok()
            && sidecar.file.starts_with(&format!("{id} "))
            && sidecar.id == *id;
        match ContentHash::from_hex(&sidecar.hash) {
            Some(hash) if name_ok && sidecar.version == SIDECAR_VERSION => Ok((sidecar, hash)),
            _ => Err(StoreError::BackupDamaged),
        }
    }

    /// `newest` is passed in because a wrong PC clock could make it look like the oldest.
    fn prune(&self, newest: &BackupId) -> Result<(), StoreError> {
        let all = self.list()?;
        let mut kept = 1;
        let mut total = all.iter().find(|b| b.id == *newest).map_or(0, |b| b.size);
        for old in all.iter().filter(|b| b.id != *newest) {
            total = total.saturating_add(old.size);
            if kept < self.limits.keep && total <= self.limits.max_total_bytes {
                kept += 1;
            } else {
                total = total.saturating_sub(old.size);
                self.delete(&old.id)?;
            }
        }
        self.remove_leftovers();
        Ok(())
    }

    /// Deletes half-finished copies from a crash. Best effort.
    fn remove_leftovers(&self) {
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return;
        };
        for entry in entries.take(MAX_FOLDER_ENTRIES).flatten() {
            let is_temp = entry.file_name().to_str().is_some_and(fsutil::is_temp_name);
            let age = entry
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| SystemTime::now().duration_since(t).ok());
            if is_temp && age.is_some_and(|a| a > LEFTOVER_AGE) {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
}

fn to_info(sidecar: &Sidecar, hash: ContentHash) -> BackupInfo {
    BackupInfo {
        id: sidecar.id.clone(),
        original_name: sidecar.original_name.as_str().to_owned(),
        size: sidecar.size,
        hash,
        created_unix_ms: sidecar.created_unix_ms,
    }
}

/// Copies at most `max` + 1 bytes into a temporary file in `dir` and hashes them.
fn copy_hashed(
    input: &mut File,
    dir: &Path,
    max: u64,
) -> Result<(TempPath, u64, ContentHash), StoreError> {
    let read_fail = StoreError::io("read the file");
    let write_fail = StoreError::io("write the copy");
    let mut temp = fsutil::temp_in(dir).map_err(&write_fail)?;
    let mut input = input.take(max.saturating_add(1));
    let mut hasher = blake3::Hasher::new();
    let mut buffer = vec![0u8; 256 * 1024];
    let mut size = 0u64;
    loop {
        let n = match input.read(&mut buffer) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => return Err(read_fail(e)),
        };
        let data = buffer.get(..n).unwrap_or_default();
        hasher.update(data);
        temp.write_all(data).map_err(&write_fail)?;
        size = size.saturating_add(data.len() as u64);
    }
    temp.as_file().sync_all().map_err(&write_fail)?;
    let hash = ContentHash(*hasher.finalize().as_bytes());
    Ok((temp.into_temp_path(), size, hash))
}

/// A short name that is valid after the id. Odd characters become `_`.
fn tidy_name(original: &str) -> String {
    let safe = |text: &str, max: usize| -> String {
        text.chars()
            .take(max)
            .map(|c| {
                if c.is_ascii_alphanumeric() || "-_ ()".contains(c) {
                    c
                } else {
                    '_'
                }
            })
            .collect()
    };
    let (stem, ext) = original.rsplit_once('.').unwrap_or((original, "bak"));
    let (stem, ext) = (safe(stem, 60), safe(ext, 8));
    let stem = stem.trim();
    let stem = if stem.is_empty() { "project" } else { stem };
    let ext = ext.replace(' ', "_");
    let ext = if ext.is_empty() { "bak" } else { &ext };
    format!("{stem}.{ext}")
}
