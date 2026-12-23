//! Lists folders without getting lost: limited depth, limited number of entries, and no way
//! out of the starting folder through links.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

pub(crate) const MAX_DEPTH: usize = 6;
/// For one whole scan, all folders together.
pub(crate) const MAX_ENTRIES: usize = 200_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Visit {
    /// Look inside this folder.
    Enter,
    /// Nothing more to see here (files, plugin bundles).
    Done,
}

/// Something worth telling the user about.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Notice {
    /// A link that points outside the scanned folder was not followed.
    LinkSkipped(PathBuf),
    TooManyEntries,
}

/// Shared by all folders of a scan, so overlapping folders are listed only once.
#[derive(Debug)]
pub(crate) struct Walker<'a> {
    seen: HashSet<PathBuf>,
    entries_left: usize,
    cancel: &'a AtomicBool,
    pub(crate) notices: Vec<Notice>,
}

impl<'a> Walker<'a> {
    pub(crate) fn new(cancel: &'a AtomicBool) -> Self {
        Self {
            seen: HashSet::new(),
            entries_left: MAX_ENTRIES,
            cancel,
            notices: Vec::new(),
        }
    }

    /// Marks a folder as already handled. Returns false if it was seen before.
    pub(crate) fn mark_seen(&mut self, real_path: &Path) -> bool {
        self.seen.insert(real_path.to_path_buf())
    }

    /// Calls `visit(path, is_dir)` for everything below `root`. Paths are real, absolute paths.
    pub(crate) fn walk(&mut self, root: &Path, mut visit: impl FnMut(&Path, bool) -> Visit) {
        // The real path resolves links, which makes the "still inside?" check below reliable.
        let Ok(root) = root.canonicalize() else {
            return;
        };
        let mut waiting = vec![(root.clone(), 0usize)];
        while let Some((folder, depth)) = waiting.pop() {
            if !self.mark_seen(&folder) {
                continue;
            }
            let Ok(entries) = std::fs::read_dir(&folder) else {
                continue;
            };
            for entry in entries.flatten() {
                if self.cancel.load(Ordering::Relaxed) {
                    return;
                }
                let Some(left) = self.entries_left.checked_sub(1) else {
                    if !self.notices.contains(&Notice::TooManyEntries) {
                        self.notices.push(Notice::TooManyEntries);
                    }
                    return;
                };
                self.entries_left = left;
                let Ok(kind) = entry.file_type() else {
                    continue;
                };
                let mut path = entry.path();
                let mut is_dir = kind.is_dir();
                // True for symbolic links and junctions alike.
                if kind.is_symlink() {
                    let Some(target) = resolve_inside(&path, &root) else {
                        self.notices.push(Notice::LinkSkipped(path));
                        continue;
                    };
                    is_dir = target.is_dir();
                    path = target;
                }
                if visit(&path, is_dir) == Visit::Enter && is_dir && depth < MAX_DEPTH {
                    waiting.push((path, depth + 1));
                }
            }
        }
    }
}

/// The real location of a link, if it stays inside `root`.
fn resolve_inside(link: &Path, root: &Path) -> Option<PathBuf> {
    link.canonicalize().ok().filter(|t| t.starts_with(root))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(walker: &mut Walker<'_>, root: &Path) -> Vec<String> {
        let mut found = Vec::new();
        walker.walk(root, |path, _| {
            found.push(path.file_name().unwrap().to_string_lossy().into_owned());
            Visit::Enter
        });
        found.sort();
        found
    }

    /// Makes a junction, which unlike a symbolic link needs no special rights on Windows.
    /// Rust cannot create one itself, so `mklink` from the command prompt does it.
    #[cfg(windows)]
    fn link_dir(target: &Path, link: &Path) -> std::io::Result<()> {
        let done = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .args([link, target])
            .output()?;
        if done.status.success() {
            Ok(())
        } else {
            Err(std::io::Error::other("mklink failed"))
        }
    }
    #[cfg(unix)]
    fn link_dir(target: &Path, link: &Path) -> std::io::Result<()> {
        std::os::unix::fs::symlink(target, link)
    }

    #[test]
    fn folders_are_listed_once_even_when_roots_overlap() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(temp.path().join("a/b")).unwrap();
        let cancel = AtomicBool::new(false);
        let mut walker = Walker::new(&cancel);
        assert_eq!(names(&mut walker, temp.path()), ["a", "b"]);
        assert!(names(&mut walker, &temp.path().join("a")).is_empty());
        assert!(names(&mut walker, temp.path()).is_empty());
    }

    #[test]
    fn depth_entries_and_cancel_are_respected() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(temp.path().join("1/2/3/4/5/6/7/8/9")).unwrap();
        let cancel = AtomicBool::new(false);
        // Folders up to level 6 are opened, so level 7 is the last one seen.
        assert_eq!(names(&mut Walker::new(&cancel), temp.path()).len(), 7);

        let mut tired = Walker::new(&cancel);
        tired.entries_left = 2;
        assert_eq!(names(&mut tired, temp.path()).len(), 2);
        assert_eq!(tired.notices, [Notice::TooManyEntries]);

        cancel.store(true, Ordering::Relaxed);
        assert!(names(&mut Walker::new(&cancel), temp.path()).is_empty());
    }

    #[test]
    fn links_cannot_loop_or_escape() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("root");
        let outside = temp.path().join("outside");
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::create_dir_all(outside.join("secret")).unwrap();
        link_dir(&root, &root.join("sub").join("loop")).unwrap();
        link_dir(&outside, &root.join("escape")).unwrap();
        let cancel = AtomicBool::new(false);
        let mut walker = Walker::new(&cancel);
        let found = names(&mut walker, &root);
        assert!(!found.contains(&"secret".to_owned()), "{found:?}");
        assert_eq!(found.iter().filter(|n| *n == "sub").count(), 1);
        assert_eq!(walker.notices.len(), 1);
    }
}
