//! Puts the script into FL Studio's user data folder, and takes it out again.
//!
//! The files are part of this program, so nothing is downloaded. Existing files that
//! differ are moved to a backup folder, never deleted. All functions block on disk work;
//! call them from `spawn_blocking`.
//!
//! `scripts/install_fl_script.ps1` does the same job. Both leave the same record of what
//! they installed, [`MANIFEST_FILE`], so either one can update or remove the other's files.

use ring::digest::{SHA256, digest};
use std::collections::BTreeMap;
use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use thiserror::Error;
use time::macros::format_description;

const MAIN_FILE: &str = "device_MixerLink.py";
/// File name and contents of everything that belongs to the script.
const FILES: [(&str, &str); 4] = [
    // The main file comes last, so FL Studio never finds it without its helpers.
    (
        "ml_codec.py",
        include_str!("../../../fl_bridge/MixerLink/ml_codec.py"),
    ),
    (
        "ml_capabilities.py",
        include_str!("../../../fl_bridge/MixerLink/ml_capabilities.py"),
    ),
    (
        "ml_state.py",
        include_str!("../../../fl_bridge/MixerLink/ml_state.py"),
    ),
    (
        MAIN_FILE,
        include_str!("../../../fl_bridge/MixerLink/device_MixerLink.py"),
    ),
];
/// Every file of ours has a line `ML_FILE_VERSION = "x.y.z"`.
const VERSION_MARKER: &str = "ML_FILE_VERSION = \"";
/// Files of ours are far smaller; anything bigger is certainly not one of them.
const MAX_SCRIPT_BYTES: u64 = 1024 * 1024;
/// `{"schema":1,"files":{"<name>":"<SHA-256, lowercase hex>"}}`
pub const MANIFEST_FILE: &str = "mixerlink-manifest.json";
const MAX_MANIFEST_BYTES: u64 = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScriptStatus {
    NotInstalled,
    UpToDate,
    /// Installed by another version of MixerLink and not edited since, as far as we know.
    Outdated {
        installed: String,
    },
    /// A file is missing or was edited after installing.
    Modified,
    /// A script with the same name that is not from this program, for example from the
    /// old MixerLink prototype.
    LegacyScript,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct InstallReport {
    /// Names of the files that were written; empty when everything was up to date.
    pub written: Vec<String>,
    /// Where replaced files went, if there were any.
    pub backup: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UninstallReport {
    pub removed: Vec<String>,
    /// Files with our names that were left alone because their contents differ.
    pub kept: Vec<String>,
}

/// The messages name no folders, so they are safe to log.
#[derive(Debug, Error)]
pub enum InstallError {
    #[error("this is not an FL Studio user data folder")]
    NotUserData,
    #[error("{0} is a link to another place; MixerLink does not follow links here")]
    IsLink(&'static str),
    #[error("{0} is in the way")]
    InTheWay(&'static str),
    #[error("the installed file {0} could not be verified")]
    Verify(&'static str),
    #[error("file problem: {0}")]
    Io(#[from] std::io::Error),
}

/// `...\Settings\Hardware\MixerLink` inside FL Studio's user data folder.
#[must_use]
pub fn script_folder(user_data: &Path) -> PathBuf {
    user_data
        .join("Settings")
        .join("Hardware")
        .join("MixerLink")
}

/// What exists at a path, without following links.
#[derive(PartialEq)]
enum Found {
    Nothing,
    Folder,
    File,
}

fn look(path: &Path, what: &'static str) -> Result<Found, InstallError> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(Found::Nothing),
        Err(e) => Err(e.into()),
        // On Windows this covers symbolic links and junctions, but not OneDrive's cloud
        // files, which are harmless and common in the Documents folder.
        Ok(meta) if meta.file_type().is_symlink() => Err(InstallError::IsLink(what)),
        Ok(meta) if meta.is_dir() => Ok(Found::Folder),
        Ok(_) => Ok(Found::File),
    }
}

/// Checks every folder on the way. Returns the script folder and whether it exists.
fn checked_folder(user_data: &Path) -> Result<(PathBuf, bool), InstallError> {
    let settings = user_data.join("Settings");
    let hardware = settings.join("Hardware");
    for (path, what) in [
        (user_data, "the user data folder"),
        (&settings, "the Settings folder"),
        (&hardware, "the Hardware folder"),
    ] {
        if look(path, what)? != Found::Folder {
            return Err(InstallError::NotUserData);
        }
    }
    let folder = script_folder(user_data);
    match look(&folder, "the MixerLink folder")? {
        Found::File => Err(InstallError::InTheWay("a file named MixerLink")),
        found => Ok((folder, found == Found::Folder)),
    }
}

/// Contents of a script file, or `None` if there is none.
fn read_script(folder: &Path, name: &'static str) -> Result<Option<Vec<u8>>, InstallError> {
    let path = folder.join(name);
    match look(&path, name)? {
        Found::Nothing => Ok(None),
        Found::Folder => Err(InstallError::InTheWay(name)),
        Found::File => {
            let mut contents = Vec::new();
            fs::File::open(&path)?
                .take(MAX_SCRIPT_BYTES)
                .read_to_end(&mut contents)?;
            Ok(Some(contents))
        }
    }
}

fn sha256_hex(data: &[u8]) -> String {
    digest(&SHA256, data)
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The record an earlier installation left behind: file name -> SHA-256.
///
/// Anybody could have edited it. It can only ever say something about our own four file
/// names, and a damaged one counts as empty.
fn read_manifest(folder: &Path) -> Result<BTreeMap<&'static str, String>, InstallError> {
    let mut known = BTreeMap::new();
    let path = folder.join(MANIFEST_FILE);
    match look(&path, MANIFEST_FILE)? {
        Found::Nothing => return Ok(known),
        Found::Folder => return Err(InstallError::InTheWay(MANIFEST_FILE)),
        Found::File => {}
    }
    let mut text = Vec::new();
    fs::File::open(&path)?
        .take(MAX_MANIFEST_BYTES + 1)
        .read_to_end(&mut text)?;
    if text.len() as u64 > MAX_MANIFEST_BYTES {
        return Ok(known);
    }
    let Ok(json) = serde_json::from_slice::<serde_json::Value>(&text) else {
        return Ok(known);
    };
    for (name, _) in FILES {
        let hash = json.get("files").and_then(|f| f.get(name)?.as_str());
        if let Some(hash) = hash
            && hash.len() == 64
            && hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        {
            known.insert(name, hash.to_owned());
        }
    }
    Ok(known)
}

fn write_manifest(folder: &Path) -> Result<(), InstallError> {
    let files: BTreeMap<_, _> = FILES
        .iter()
        .map(|(name, contents)| (*name, sha256_hex(contents.as_bytes())))
        .collect();
    if read_manifest(folder)? == files {
        return Ok(());
    }
    let text = serde_json::json!({ "schema": 1, "files": files }).to_string();
    write_atomic(folder, MANIFEST_FILE, text.as_bytes())
}

fn version_of(contents: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(contents).ok()?;
    let line = text.lines().find_map(|l| l.strip_prefix(VERSION_MARKER))?;
    let version = line.split('"').next()?;
    // It is shown on screen, so accept nothing strange.
    let ok = !version.is_empty()
        && version.len() <= 32
        && version
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || ".-+".contains(c));
    ok.then(|| version.to_owned())
}

/// Looks without changing anything.
pub fn status(user_data: &Path) -> Result<ScriptStatus, InstallError> {
    let (folder, exists) = checked_folder(user_data)?;
    if !exists {
        return Ok(ScriptStatus::NotInstalled);
    }
    let Some(main) = read_script(&folder, MAIN_FILE)? else {
        return Ok(ScriptStatus::NotInstalled);
    };
    let Some(installed) = version_of(&main) else {
        return Ok(ScriptStatus::LegacyScript);
    };
    let manifest = read_manifest(&folder)?;
    let (mut current, mut known) = (true, true);
    for (name, contents) in FILES {
        let found = read_script(&folder, name)?;
        if found.as_deref() != Some(contents.as_bytes()) {
            current = false;
            known &= found.is_some_and(|f| manifest.get(name) == Some(&sha256_hex(&f)));
        }
    }
    // Without a manifest we cannot tell an old version from an edited one, so the version
    // number written in the file decides.
    let other_version = manifest.is_empty() && installed != env!("CARGO_PKG_VERSION");
    Ok(if current {
        ScriptStatus::UpToDate
    } else if known || other_version {
        ScriptStatus::Outdated { installed }
    } else {
        ScriptStatus::Modified
    })
}

/// Writes the script files. FL Studio has to be restarted, or its MIDI scripts reloaded,
/// before it uses them.
pub fn install(user_data: &Path) -> Result<InstallReport, InstallError> {
    let (folder, _) = checked_folder(user_data)?;
    // Look at everything first, so that a problem stops us before the first change.
    let mut to_write = Vec::new();
    let mut to_back_up = Vec::new();
    for (name, contents) in FILES {
        match read_script(&folder, name)? {
            Some(old) if old == contents.as_bytes() => {}
            Some(_) => {
                to_back_up.push(name);
                to_write.push((name, contents));
            }
            None => to_write.push((name, contents)),
        }
    }
    read_manifest(&folder)?;
    let mut report = InstallReport::default();
    if to_write.is_empty() {
        write_manifest(&folder)?;
        return Ok(report);
    }
    fs::create_dir_all(&folder)?;
    if !to_back_up.is_empty() {
        let backup = new_backup_folder(&folder)?;
        for name in to_back_up {
            // The extra ending keeps FL Studio from ever loading a backup.
            fs::copy(folder.join(name), backup.join(format!("{name}.bak")))?;
        }
        report.backup = Some(backup);
    }
    for (name, contents) in to_write {
        write_atomic(&folder, name, contents.as_bytes())?;
        if read_script(&folder, name)?.as_deref() != Some(contents.as_bytes()) {
            return Err(InstallError::Verify(name));
        }
        report.written.push(name.to_owned());
    }
    write_manifest(&folder)?;
    remove_compiled(&folder);
    Ok(report)
}

/// Removes our files: those that are exactly what this or an earlier installation wrote.
/// Files that were changed, and everything else, stay.
pub fn uninstall(user_data: &Path) -> Result<UninstallReport, InstallError> {
    let (folder, exists) = checked_folder(user_data)?;
    let mut report = UninstallReport::default();
    if !exists {
        return Ok(report);
    }
    let manifest = read_manifest(&folder)?;
    // The main file goes first, so FL Studio never finds it without its helpers.
    for (name, contents) in FILES.into_iter().rev() {
        match read_script(&folder, name)? {
            Some(found)
                if found == contents.as_bytes()
                    || manifest.get(name) == Some(&sha256_hex(&found)) =>
            {
                fs::remove_file(folder.join(name))?;
                report.removed.push(name.to_owned());
            }
            Some(_) => report.kept.push(name.to_owned()),
            None => {}
        }
    }
    remove_compiled(&folder);
    // The record stays as long as one of the files it describes stays.
    if report.kept.is_empty() && look(&folder.join(MANIFEST_FILE), MANIFEST_FILE)? == Found::File {
        fs::remove_file(folder.join(MANIFEST_FILE))?;
    }
    // Works only if the folder is empty, so backups and other files are safe.
    let _ = fs::remove_dir(&folder);
    Ok(report)
}

fn new_backup_folder(folder: &Path) -> Result<PathBuf, InstallError> {
    let format = format_description!("[year][month][day]-[hour][minute][second]");
    let stamp = time::OffsetDateTime::now_utc()
        .format(&format)
        .map_err(std::io::Error::other)?;
    for n in 0..100 {
        let name = match n {
            0 => format!("backup-{stamp}"),
            n => format!("backup-{stamp}-{n}"),
        };
        let path = folder.join(name);
        // `create_dir` fails if it exists, so an older backup is never touched.
        match fs::create_dir(&path) {
            Ok(()) => return Ok(path),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.into()),
        }
    }
    Err(InstallError::InTheWay("a backup folder"))
}

/// Writes to a temporary file first and renames it, so a crash never leaves half a script.
fn write_atomic(folder: &Path, name: &'static str, contents: &[u8]) -> Result<(), InstallError> {
    let temporary = folder.join(format!("{name}.mixerlink-tmp"));
    if look(&temporary, "a temporary file")? == Found::File {
        // Left over from an interrupted installation.
        fs::remove_file(&temporary)?;
    }
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)?;
    let result = file.write_all(contents).and_then(|()| file.sync_all());
    drop(file);
    let result = result.and_then(|()| fs::rename(&temporary, folder.join(name)));
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    Ok(result?)
}

/// Python keeps compiled copies of our files. Old ones must not survive an update.
/// Failing is harmless: Python also compares the dates of the source files.
fn remove_compiled(folder: &Path) {
    let cache = folder.join("__pycache__");
    if !matches!(look(&cache, "the cache folder"), Ok(Found::Folder)) {
        return;
    }
    let Ok(entries) = fs::read_dir(&cache) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let is_ours = FILES.iter().any(|(file, _)| {
            name.strip_prefix(file.trim_end_matches("py"))
                .is_some_and(|rest| rest.ends_with(".pyc"))
        });
        if is_ours {
            let _ = fs::remove_file(entry.path());
        }
    }
    let _ = fs::remove_dir(&cache);
}
