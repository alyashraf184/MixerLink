//! The one folder that received files may go to.

use crate::AssetError;
use mixerlink_proto::ContentHash;
use mixerlink_proto::path_rules::SafeRelPath;
use std::ffi::OsStr;
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::ErrorKind;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Component, Path, PathBuf, Prefix};
use std::time::{Duration, SystemTime};

/// Unfinished downloads live here until they are complete and verified.
const INCOMING: &str = ".incoming";
const PART: &str = "part";
/// Unfinished downloads older than this can be deleted.
pub const STALE_AFTER: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// Longest path most Windows programs, FL Studio included, can open.
const MAX_WINDOWS_PATH: usize = 259;
/// Room for " (999)", in case the name is taken.
const NUMBER_ROOM: usize = 6;
const MAX_ENTRIES: usize = 200_000;

// Windows constants for `OpenOptionsExt`.
const FILE_SHARE_DELETE: u32 = 0x4;
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
const ERROR_SHARING_VIOLATION: i32 = 32;

/// A folder that nothing can be written outside of.
///
/// This protects against hostile file names and against links inside the folder. It does not
/// protect against another program on this computer that swaps folders at the same moment;
/// such a program could write the files itself.
#[derive(Debug, Clone)]
pub struct Sandbox {
    /// Canonical, so it starts with `\\?\` and long paths work.
    root: PathBuf,
}

impl Sandbox {
    /// Opens `root` and creates it if it is missing.
    pub fn open(root: &Path) -> Result<Self, AssetError> {
        // Checked before touching the disk: opening `\\server\share` can already send
        // the user's Windows login to that server.
        if !has_prefix(root, |p| {
            matches!(p, Prefix::Disk(_) | Prefix::VerbatimDisk(_))
        }) || !root.is_absolute()
        {
            return Err(AssetError::BadFolder);
        }
        let fail = AssetError::io("open the folder for received files");
        fs::create_dir_all(root).map_err(&fail)?;
        check_folder(&fs::symlink_metadata(root).map_err(&fail)?)?;
        let root = root.canonicalize().map_err(&fail)?;
        // A mapped network drive (`Z:`) shows its true nature only now.
        if !has_prefix(&root, |p| matches!(p, Prefix::VerbatimDisk(_))) {
            return Err(AssetError::BadFolder);
        }
        Ok(Self { root })
    }

    /// The folder in the usual notation, for display and for other programs.
    #[must_use]
    pub fn root(&self) -> PathBuf {
        plain(&self.root)
    }

    /// Deletes unfinished downloads that nobody touched for `age`, except ones in use.
    /// Returns how many were deleted.
    pub fn remove_stale_parts(&self, age: Duration) -> Result<usize, AssetError> {
        let fail = AssetError::io("clean up unfinished downloads");
        let mut removed = 0;
        for entry in fs::read_dir(self.incoming()?).map_err(&fail)? {
            let path = entry.map_err(&fail)?.path();
            let ours = path.extension() == Some(OsStr::new(PART))
                && path
                    .file_stem()
                    .and_then(OsStr::to_str)
                    .is_some_and(|s| ContentHash::from_hex(s).is_some());
            if !ours {
                continue;
            }
            // Opening it proves that no download is using it.
            let Ok(file) = open_exclusive(&path, false) else {
                continue;
            };
            let idle = file
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| SystemTime::now().duration_since(t).ok());
            if idle.is_some_and(|idle| idle >= age) && fs::remove_file(&path).is_ok() {
                removed += 1;
            }
        }
        Ok(removed)
    }

    /// Where the unfinished download of this content is kept.
    pub(crate) fn part_path(&self, hash: &ContentHash) -> Result<PathBuf, AssetError> {
        Ok(self.incoming()?.join(format!("{}.{PART}", hash.to_hex())))
    }

    /// Checks every existing folder on the way to `rel` and returns the folder the file
    /// belongs in. Missing folders are created only if `create` is set.
    pub(crate) fn folder_for(
        &self,
        rel: &SafeRelPath,
        create: bool,
    ) -> Result<PathBuf, AssetError> {
        let fail = AssetError::io("open the target folder");
        let length = |s: &OsStr| s.encode_wide().count();
        let full = length(self.root().as_os_str()) + 1 + length(OsStr::new(rel.as_str()));
        if full + NUMBER_ROOM > MAX_WINDOWS_PATH {
            return Err(AssetError::PathTooLong);
        }

        let mut folders: Vec<&str> = rel.components().collect();
        folders.pop();
        // Refused before the transfer starts, even if the folder does not exist yet.
        if folders
            .first()
            .is_some_and(|f| f.eq_ignore_ascii_case(INCOMING))
        {
            return Err(AssetError::OutsideFolder);
        }
        let mut dir = self.root.clone();
        for name in folders {
            dir.push(name);
            let meta = match fs::symlink_metadata(&dir) {
                Err(e) if e.kind() == ErrorKind::NotFound && create => match fs::create_dir(&dir) {
                    Err(e) if e.kind() != ErrorKind::AlreadyExists => return Err(fail(e)),
                    _ => fs::symlink_metadata(&dir),
                },
                // Nothing below a missing folder can exist, so there is nothing to check.
                Err(e) if e.kind() == ErrorKind::NotFound => return Ok(dir),
                other => other,
            };
            check_folder(&meta.map_err(&fail)?)?;
        }
        // Asking Windows for the real location also catches short names (`INCOMI~1`) and
        // any kind of redirection the check above does not know.
        let real = dir.canonicalize().map_err(&fail)?;
        if !real.starts_with(&self.root) || real.starts_with(self.root.join(INCOMING)) {
            return Err(AssetError::OutsideFolder);
        }
        Ok(real)
    }

    /// Size of everything in the folder, unfinished downloads included.
    pub(crate) fn used_bytes(&self) -> Result<u64, AssetError> {
        let fail = AssetError::io("measure the folder for received files");
        let mut total = 0u64;
        let mut seen = 0usize;
        let mut todo = vec![self.root.clone()];
        while let Some(dir) = todo.pop() {
            for entry in fs::read_dir(dir).map_err(&fail)? {
                let entry = entry.map_err(&fail)?;
                seen += 1;
                if seen > MAX_ENTRIES {
                    return Err(AssetError::TooManyFiles);
                }
                // Like symlink_metadata, this describes links instead of following them.
                let meta = match entry.metadata() {
                    Ok(meta) => meta,
                    Err(e) if e.kind() == ErrorKind::NotFound => continue,
                    Err(e) => return Err(fail(e)),
                };
                if meta.is_dir() {
                    todo.push(entry.path());
                } else if meta.is_file() {
                    total = total.saturating_add(meta.len());
                }
            }
        }
        Ok(total)
    }

    fn incoming(&self) -> Result<PathBuf, AssetError> {
        let fail = AssetError::io("open the folder for unfinished downloads");
        let dir = self.root.join(INCOMING);
        match fs::create_dir(&dir) {
            Err(e) if e.kind() != ErrorKind::AlreadyExists => return Err(fail(e)),
            _ => {}
        }
        check_folder(&fs::symlink_metadata(&dir).map_err(fail)?)?;
        Ok(dir)
    }
}

/// `C:\Music` instead of `\\?\C:\Music`; many programs do not understand the second form.
pub(crate) fn plain(path: &Path) -> PathBuf {
    path.to_str()
        .and_then(|s| s.strip_prefix(r"\\?\"))
        .map_or_else(|| path.to_path_buf(), PathBuf::from)
}

/// Opens a `.part` file so that nobody else can read or write it, in this program or any
/// other. Deleting and renaming stay possible, because the finished file is renamed while
/// it is still held open.
pub(crate) fn open_exclusive(path: &Path, create: bool) -> Result<File, AssetError> {
    let fail = AssetError::io("open the unfinished download");
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(create)
        .truncate(false)
        .share_mode(FILE_SHARE_DELETE)
        // If somebody put a link here, open the link itself; it is refused below.
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .map_err(|e| match e.raw_os_error() {
            Some(ERROR_SHARING_VIOLATION) => AssetError::AlreadyDownloading,
            _ => fail(e),
        })?;
    let meta = file.metadata().map_err(&fail)?;
    if meta.is_symlink() {
        Err(AssetError::LinkInPath)
    } else if meta.is_file() {
        Ok(file)
    } else {
        Err(AssetError::NotAFile)
    }
}

/// `is_symlink` is true for every link that leads elsewhere: symbolic links, junctions and
/// mounted folders. It is false for OneDrive folders, which carry a similar mark although
/// they are ordinary folders; refusing those would break a `Documents` kept in OneDrive.
fn check_folder(meta: &Metadata) -> Result<(), AssetError> {
    if meta.is_symlink() {
        Err(AssetError::LinkInPath)
    } else if meta.is_dir() {
        Ok(())
    } else {
        Err(AssetError::BadFolder)
    }
}

fn has_prefix(path: &Path, ok: impl Fn(&Prefix<'_>) -> bool) -> bool {
    matches!(path.components().next(), Some(Component::Prefix(p)) if ok(&p.kind()))
}
