//! The script installer, in temporary folders. Never touches the real FL Studio.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use mixerlink_fl_bridge::installer::*;
use std::fs;
use std::path::PathBuf;
use tempfile::TempDir;

const NAMES: [&str; 4] = [
    "device_MixerLink.py",
    "ml_capabilities.py",
    "ml_codec.py",
    "ml_state.py",
];

fn user_data() -> (TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join("Settings/Hardware")).unwrap();
    let folder = script_folder(dir.path());
    (dir, folder)
}

fn sorted(mut names: Vec<String>) -> Vec<String> {
    names.sort();
    names
}

/// Pretends the installed files came from another version, with or without a record.
fn make_older(folder: &std::path::Path, with_manifest: bool) {
    let mut files = serde_json::Map::new();
    for name in NAMES {
        let path = folder.join(name);
        let text = fs::read_to_string(&path).unwrap();
        let text = text.replace("ML_FILE_VERSION = \"", "ML_FILE_VERSION = \"0.0.1-");
        fs::write(&path, &text).unwrap();
        let hash = ring::digest::digest(&ring::digest::SHA256, text.as_bytes());
        let hex: String = hash.as_ref().iter().map(|b| format!("{b:02x}")).collect();
        files.insert(name.into(), hex.into());
    }
    let manifest = folder.join(MANIFEST_FILE);
    if with_manifest {
        let json = serde_json::json!({"schema": 1, "files": files});
        fs::write(manifest, serde_json::to_string_pretty(&json).unwrap()).unwrap();
    } else {
        fs::remove_file(manifest).unwrap();
    }
}

#[test]
fn install_status_uninstall() {
    let (dir, folder) = user_data();
    assert_eq!(status(dir.path()).unwrap(), ScriptStatus::NotInstalled);
    let report = install(dir.path()).unwrap();
    assert_eq!(sorted(report.written), NAMES);
    assert_eq!(report.backup, None);
    assert_eq!(status(dir.path()).unwrap(), ScriptStatus::UpToDate);
    // Again: nothing to do.
    assert_eq!(install(dir.path()).unwrap(), InstallReport::default());
    // The record names exactly our files.
    let json: serde_json::Value =
        serde_json::from_slice(&fs::read(folder.join(MANIFEST_FILE)).unwrap()).unwrap();
    assert_eq!(json["schema"], 1);
    assert_eq!(json["files"].as_object().unwrap().len(), 4);

    fs::create_dir(folder.join("__pycache__")).unwrap();
    fs::write(folder.join("__pycache__/ml_state.cpython-312.pyc"), "x").unwrap();
    let report = uninstall(dir.path()).unwrap();
    assert_eq!(sorted(report.removed), NAMES);
    assert!(!folder.exists());
    assert_eq!(uninstall(dir.path()).unwrap(), UninstallReport::default());
}

#[test]
fn versions_agree() {
    let (dir, folder) = user_data();
    install(dir.path()).unwrap();
    let line = format!("VERSION = \"{}\"", env!("CARGO_PKG_VERSION"));
    for name in NAMES {
        let text = fs::read_to_string(folder.join(name)).unwrap();
        assert!(text.contains(&format!("ML_FILE_{line}")), "{name}");
    }
    let state = fs::read_to_string(folder.join("ml_state.py")).unwrap();
    assert!(state.contains(&format!("SCRIPT_{line}")));
}

#[test]
fn the_old_prototype_is_backed_up() {
    let (dir, folder) = user_data();
    fs::create_dir(&folder).unwrap();
    let old = "# name=MixerLink Bridge\n";
    fs::write(folder.join(NAMES[0]), old).unwrap();
    assert_eq!(status(dir.path()).unwrap(), ScriptStatus::LegacyScript);
    let backup = install(dir.path()).unwrap().backup.unwrap();
    assert_eq!(backup.parent(), Some(folder.as_path()));
    let kept = backup.join("device_MixerLink.py.bak");
    assert_eq!(fs::read_to_string(kept).unwrap(), old);
    assert_eq!(status(dir.path()).unwrap(), ScriptStatus::UpToDate);
    // Uninstalling keeps the backup.
    uninstall(dir.path()).unwrap();
    assert!(backup.exists());
}

#[test]
fn edited_files_are_noticed_and_kept() {
    let (dir, folder) = user_data();
    install(dir.path()).unwrap();
    let path = folder.join("ml_state.py");
    let mut text = fs::read_to_string(&path).unwrap();
    text.push_str("# my change\n");
    fs::write(&path, &text).unwrap();
    assert_eq!(status(dir.path()).unwrap(), ScriptStatus::Modified);
    let report = uninstall(dir.path()).unwrap();
    assert_eq!(report.kept, ["ml_state.py"]);
    assert_eq!(fs::read_to_string(&path).unwrap(), text);
    assert!(folder.join(MANIFEST_FILE).exists());
}

#[test]
fn files_of_an_older_version_are_recognised() {
    for with_manifest in [true, false] {
        let (dir, folder) = user_data();
        install(dir.path()).unwrap();
        make_older(&folder, with_manifest);
        assert!(matches!(
            status(dir.path()).unwrap(),
            ScriptStatus::Outdated { installed } if installed.starts_with("0.0.1-")
        ));
        let report = uninstall(dir.path()).unwrap();
        // Only the record proves that nobody edited them.
        let (removed, kept) = if with_manifest { (4, 0) } else { (0, 4) };
        assert_eq!((report.removed.len(), report.kept.len()), (removed, kept));
        assert_eq!(folder.exists(), !with_manifest);
    }
}

#[test]
fn a_hostile_manifest_changes_nothing_else() {
    let (dir, folder) = user_data();
    install(dir.path()).unwrap();
    fs::write(folder.join("other.py"), "").unwrap();
    fs::write(dir.path().join("Settings/victim.txt"), "").unwrap();
    let empty = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
    let deep = "[".repeat(50_000);
    let huge = format!("{{\"files\":{{}},\"x\":\"{}\"}}", "a".repeat(70_000));
    let paths = format!(
        r#"{{"schema":1,"files":{{"other.py":"{empty}","../../victim.txt":"{empty}","ml_codec.py":7}}}}"#
    );
    for bad in ["", "not json", "[]", "{\"files\":3}", &deep, &huge, &paths] {
        fs::write(folder.join(MANIFEST_FILE), bad).unwrap();
        assert_eq!(status(dir.path()).unwrap(), ScriptStatus::UpToDate);
    }
    uninstall(dir.path()).unwrap();
    assert!(folder.join("other.py").exists());
    assert!(dir.path().join("Settings/victim.txt").exists());
}

#[test]
fn wrong_folders_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    for path in [dir.path().to_owned(), dir.path().join("missing")] {
        assert!(matches!(status(&path), Err(InstallError::NotUserData)));
        assert!(matches!(install(&path), Err(InstallError::NotUserData)));
        assert!(matches!(uninstall(&path), Err(InstallError::NotUserData)));
    }
    let (dir, folder) = user_data();
    fs::write(&folder, "a file").unwrap();
    assert!(matches!(
        install(dir.path()),
        Err(InstallError::InTheWay(_))
    ));
}

/// A junction is a link that needs no special rights to create.
#[cfg(windows)]
#[test]
fn links_are_refused() {
    let (dir, folder) = user_data();
    let elsewhere = tempfile::tempdir().unwrap();
    let made = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(&folder)
        .arg(elsewhere.path())
        .output()
        .unwrap();
    assert!(made.status.success());
    assert!(matches!(install(dir.path()), Err(InstallError::IsLink(_))));
    assert!(matches!(
        uninstall(dir.path()),
        Err(InstallError::IsLink(_))
    ));
    assert_eq!(fs::read_dir(elsewhere.path()).unwrap().count(), 0);
    fs::remove_dir(&folder).unwrap();
}
