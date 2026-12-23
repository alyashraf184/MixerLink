//! Asks Windows where things are: registry (read-only) and environment variables.

use crate::redact::Redactor;
use std::path::{Path, PathBuf};

const MAX_PATH_CHARS: usize = 1024;

/// Everything about this PC that the scanner depends on. Tests fill it with a fake PC.
#[derive(Debug, Clone, Default)]
pub struct ScanRoots {
    /// Possible locations of `FL64.exe`. Missing ones are skipped.
    pub fl_programs: Vec<PathBuf>,
    /// Possible FL Studio user data folders, best guess first.
    pub fl_user_data: Vec<PathBuf>,
    /// Folders that may contain VST2, VST3 or CLAP plugins.
    pub plugin_dirs: Vec<PathBuf>,
    /// e.g. `Windows 11 (26100)`.
    pub os: String,
    /// e.g. `x86_64`.
    pub arch: String,
    pub redactor: Redactor,
}

/// Only absolute paths on a drive of this PC. Opening a network path (`\\server\share`) would
/// contact that server and send it a form of the user's Windows password.
#[must_use]
pub fn is_local_path(path: &Path) -> bool {
    let text = path.to_string_lossy();
    let text = text.strip_prefix(r"\\?\").unwrap_or(&text);
    let mut chars = text.chars();
    let on_a_drive = chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        && chars.next() == Some(':')
        && chars.next().is_some_and(|c| matches!(c, '\\' | '/'));
    let local = on_a_drive || (cfg!(unix) && text.starts_with('/') && !text.starts_with("//"));
    local && text.len() <= MAX_PATH_CHARS && !text.contains('\0')
}

/// Windows 11 still calls itself "Windows 10" in the registry; the build number tells the truth.
#[must_use]
pub fn os_label(product_name: &str, build: &str) -> String {
    let number: u32 = build.trim().parse().unwrap_or(0);
    let name = if product_name.contains("Server") {
        "Windows Server"
    } else if number >= 22_000 {
        "Windows 11"
    } else if number >= 10_240 {
        "Windows 10"
    } else {
        "Windows"
    };
    if number == 0 {
        name.to_owned()
    } else {
        format!("{name} ({number})")
    }
}

fn env_dir(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .map(PathBuf::from)
        .filter(|p| is_local_path(p))
}

/// Folders where plugin installers put things by convention.
fn standard_plugin_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    for programs in ["ProgramFiles", "ProgramFiles(x86)"] {
        if let Some(base) = env_dir(programs) {
            dirs.extend(
                [
                    "VstPlugins",
                    r"Steinberg\VstPlugins",
                    r"Common Files\VST2",
                    r"Common Files\Steinberg\VST2",
                    r"Common Files\VST3",
                    r"Common Files\CLAP",
                ]
                .map(|sub| base.join(sub)),
            );
        }
    }
    if let Some(base) = env_dir("LOCALAPPDATA") {
        dirs.extend([r"Programs\Common\VST3", r"Programs\Common\CLAP"].map(|sub| base.join(sub)));
    }
    if let Some(list) = std::env::var_os("CLAP_PATH") {
        dirs.extend(std::env::split_paths(&list).take(32));
    }
    dirs
}

/// `C:\Program Files\Image-Line\*\FL64.exe`
fn standard_fl_programs() -> Vec<PathBuf> {
    ["ProgramFiles", "ProgramFiles(x86)"]
        .into_iter()
        .filter_map(env_dir)
        .filter_map(|base| std::fs::read_dir(base.join("Image-Line")).ok())
        .flat_map(|entries| entries.flatten().take(64))
        .map(|entry| entry.path().join("FL64.exe"))
        .collect()
}

impl ScanRoots {
    /// Looks at this PC. Reads the registry and environment; changes nothing.
    #[must_use]
    pub fn system() -> Self {
        let mut roots = Self {
            fl_programs: standard_fl_programs(),
            plugin_dirs: standard_plugin_dirs(),
            arch: std::env::consts::ARCH.to_owned(),
            os: std::env::consts::OS.to_owned(),
            redactor: Redactor::system(),
            ..Self::default()
        };
        #[cfg(windows)]
        registry::add_to(&mut roots);
        if let Some(profile) = env_dir("USERPROFILE") {
            roots
                .fl_user_data
                .push(profile.join(r"Documents\Image-Line\FL Studio"));
        }
        // Registry values can be changed by any program of this user: apply the same rule.
        for list in [
            &mut roots.fl_programs,
            &mut roots.fl_user_data,
            &mut roots.plugin_dirs,
        ] {
            list.retain(|p| is_local_path(p));
        }
        roots
    }
}

#[cfg(windows)]
mod registry {
    use super::{ScanRoots, os_label};
    use std::path::PathBuf;
    use winreg::RegKey;
    use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ};

    const SOFTWARE: [(winreg::HKEY, &str); 4] = [
        (HKEY_CURRENT_USER, "SOFTWARE"),
        (HKEY_CURRENT_USER, r"SOFTWARE\WOW6432Node"),
        (HKEY_LOCAL_MACHINE, "SOFTWARE"),
        (HKEY_LOCAL_MACHINE, r"SOFTWARE\WOW6432Node"),
    ];

    fn open(hive: winreg::HKEY, path: &str) -> Option<RegKey> {
        RegKey::predef(hive)
            .open_subkey_with_flags(path, KEY_READ)
            .ok()
    }

    fn text(key: &RegKey, name: &str) -> Option<String> {
        let value: String = key.get_value(name).ok()?;
        let value = value.trim().trim_matches('"').to_owned();
        (!value.is_empty()).then_some(value)
    }

    fn path(key: &RegKey, name: &str) -> Option<PathBuf> {
        text(key, name).map(|value| PathBuf::from(expand(&value)))
    }

    /// Replaces a leading `%NAME%`, the only form used by the values read here.
    fn expand(value: &str) -> String {
        value
            .strip_prefix('%')
            .and_then(|rest| rest.split_once('%'))
            .and_then(|(name, rest)| Some(format!("{}{rest}", std::env::var(name).ok()?)))
            .unwrap_or_else(|| value.to_owned())
    }

    pub(super) fn add_to(roots: &mut ScanRoots) {
        for (hive, software) in SOFTWARE {
            if let Some(key) = open(hive, &format!(r"{software}\Image-Line\Shared\Paths")) {
                roots.fl_programs.extend(path(&key, "FL Studio"));
                roots.plugin_dirs.extend(path(&key, "VST plugins"));
                roots
                    .fl_user_data
                    .extend(path(&key, "Shared data").map(|p| p.join("FL Studio")));
            }
            // The folders listed in FL Studio's own Plugin Manager.
            let list = format!(r"{software}\Image-Line\Shared\Plugin search paths\List");
            if let Some(key) = open(hive, &list) {
                let folders = key.enum_keys().flatten().take(64).filter_map(|name| {
                    let entry = key.open_subkey_with_flags(name, KEY_READ).ok()?;
                    path(&entry, "path")
                });
                roots.plugin_dirs.extend(folders);
            }
            if let Some(key) = open(hive, &format!(r"{software}\VST")) {
                roots.plugin_dirs.extend(path(&key, "VSTPluginsPath"));
            }
        }
        let folders = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\User Shell Folders";
        if let Some(documents) = open(HKEY_CURRENT_USER, folders).and_then(|k| path(&k, "Personal"))
        {
            roots
                .fl_user_data
                .push(documents.join(r"Image-Line\FL Studio"));
        }
        let windows = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";
        if let Some(key) = open(HKEY_LOCAL_MACHINE, windows) {
            let product = text(&key, "ProductName").unwrap_or_default();
            let build = text(&key, "CurrentBuildNumber").unwrap_or_default();
            roots.os = os_label(&product, &build);
        }
        let machine = r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment";
        let arch =
            open(HKEY_LOCAL_MACHINE, machine).and_then(|k| text(&k, "PROCESSOR_ARCHITECTURE"));
        match arch.as_deref() {
            Some("AMD64") => "x86_64".clone_into(&mut roots.arch),
            Some("ARM64") => "arm64".clone_into(&mut roots.arch),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_11_is_recognised_by_build_number() {
        assert_eq!(os_label("Windows 10 Pro", "26100"), "Windows 11 (26100)");
        assert_eq!(os_label("Windows 10 Home", "19045"), "Windows 10 (19045)");
        assert_eq!(
            os_label("Windows Server 2022", "20348"),
            "Windows Server (20348)"
        );
        assert_eq!(os_label("", "junk"), "Windows");
    }

    #[test]
    fn network_and_relative_paths_are_refused() {
        for bad in [
            r"\\server\share",
            "//server/share",
            r"\\?\UNC\server\share",
            r"\\.\PhysicalDrive0",
            r"C:relative",
            "relative",
            "",
        ] {
            assert!(!is_local_path(Path::new(bad)), "{bad}");
        }
        assert!(is_local_path(Path::new(r"C:\VST")));
        assert!(is_local_path(Path::new(r"\\?\D:\VST")));
    }
}
