#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use mixerlink_proto::control::{DisplayName, Role};
use mixerlink_store::{Config, DataDirs, LoadOutcome, StoreError};
use std::fs;
use std::path::{Path, PathBuf};

fn files_in(dir: &Path) -> usize {
    fs::read_dir(dir).unwrap().count()
}

/// Loads `text` and expects it to be set aside unchanged.
fn assert_reset(text: &[u8]) -> String {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    fs::write(&path, text).unwrap();
    let (config, outcome) = Config::load(&path).unwrap();
    assert_eq!(config, Config::default());
    let LoadOutcome::Reset { backup, reason } = outcome else {
        panic!("expected a reset, got {outcome:?}");
    };
    let name = backup.file_name().unwrap().to_str().unwrap();
    assert!(name.starts_with("config.broken-") && name.ends_with(".toml"));
    assert_eq!(fs::read(&backup).unwrap(), text);
    assert_eq!(Config::load(&path).unwrap().1, LoadOutcome::Loaded);
    reason
}

#[test]
fn first_start_writes_defaults() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let (config, outcome) = Config::load(&path).unwrap();
    assert_eq!(outcome, LoadOutcome::CreatedDefault);
    assert_eq!(config, Config::default());
    assert_eq!(Config::load(&path).unwrap(), (config, LoadOutcome::Loaded));
}

#[test]
fn round_trip_with_everything_set() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let config = Config {
        display_name: DisplayName::clean("Zoë 🎹"),
        port: 1024,
        default_role: Role::Follow,
        scan_dirs: vec![PathBuf::from(r"D:\VST Plugins")],
        fl_user_data_dir: Some(PathBuf::from(r"C:\FL Data")),
        asset_dir: Some(PathBuf::from(r"E:\Räume")),
        sample_rate: Some(48_000),
        buffer_size: Some(512),
        ui_scale_percent: 200,
        ..Config::default()
    };
    config.save(&path).unwrap();
    config.save(&path).unwrap();
    assert_eq!(Config::load(&path).unwrap(), (config, LoadOutcome::Loaded));
    assert_eq!(files_in(dir.path()), 1, "no temporary files stay behind");
}

#[test]
fn every_invalid_field_is_named() {
    type Edit = fn(&mut Config);
    let cases: &[(&str, Edit)] = &[
        ("version", |c| c.version = 2),
        ("display_name", |c| c.display_name = DisplayName::clean("")),
        ("port", |c| c.port = 1023),
        ("default_role", |c| c.default_role = Role::Host),
        ("scan_dirs", |c| {
            c.scan_dirs = vec![PathBuf::from(r"C:\x"); 33]
        }),
        ("scan_dirs", |c| {
            c.scan_dirs = vec![PathBuf::from("relative")]
        }),
        ("scan_dirs", |c| {
            c.scan_dirs = vec![PathBuf::from(r"\\server\share")]
        }),
        ("fl_user_data_dir", |c| {
            c.fl_user_data_dir = Some(PathBuf::from(r"\\?\UNC\server\share"))
        }),
        ("fl_user_data_dir", |c| {
            c.fl_user_data_dir = Some(PathBuf::from(r"C:relative"))
        }),
        ("asset_dir", |c| {
            c.asset_dir = Some(PathBuf::from(r"\\.\C:\x"))
        }),
        ("asset_dir", |c| {
            c.asset_dir = Some(PathBuf::from(r"C:\a\..\b"))
        }),
        ("asset_dir", |c| {
            c.asset_dir = Some(PathBuf::from("C:\\a\u{202E}b"))
        }),
        ("sync_rate_hz", |c| c.sync_rate_hz = 4),
        ("sync_rate_hz", |c| c.sync_rate_hz = 61),
        ("max_file_mib", |c| c.max_file_mib = 0),
        ("max_file_mib", |c| c.max_file_mib = 4097),
        ("asset_quota_mib", |c| c.asset_quota_mib = 0),
        ("asset_quota_mib", |c| c.asset_quota_mib = u32::MAX),
        ("sample_rate", |c| c.sample_rate = Some(7_999)),
        ("sample_rate", |c| c.sample_rate = Some(768_001)),
        ("buffer_size", |c| c.buffer_size = Some(0)),
        ("buffer_size", |c| c.buffer_size = Some(65_537)),
        ("ui_scale_percent", |c| c.ui_scale_percent = 74),
        ("ui_scale_percent", |c| c.ui_scale_percent = 201),
    ];
    let dir = tempfile::tempdir().unwrap();
    for (i, (field, edit)) in cases.iter().enumerate() {
        let mut config = Config::default();
        edit(&mut config);
        let err = config.validate().unwrap_err();
        assert!(
            matches!(err, StoreError::InvalidConfig(p) if p.field == *field),
            "case {i}: {err}"
        );
        assert_eq!(config.save(&dir.path().join("config.toml")), Err(err));
    }
    assert_eq!(files_in(dir.path()), 0, "invalid settings are never saved");
}

#[test]
fn broken_files_are_set_aside() {
    assert!(assert_reset(b"port = 5000\nthis is not toml").contains("line 2"));
    assert!(assert_reset(b"prot = 5000\n").contains("line 1"));
    assert!(assert_reset(b"port = 80\n").contains("port"));
    assert!(assert_reset(b"version = 99\nnew_thing = 1\n").contains("version"));
    assert!(assert_reset(b"port = 70000\n").contains("mistake"));
    assert!(assert_reset(b"\xFF\xFE\x00").contains("text"));
    assert!(assert_reset(&vec![b'#'; 256 * 1024 + 1]).contains("large"));
}

#[test]
fn two_broken_files_in_one_second_are_both_kept() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    for text in ["one", "two", "three"] {
        fs::write(&path, text).unwrap();
        Config::load(&path).unwrap();
    }
    assert_eq!(files_in(dir.path()), 4);
}

#[test]
fn missing_fields_use_defaults() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    fs::write(&path, "port = 5000").unwrap();
    let (config, outcome) = Config::load(&path).unwrap();
    assert_eq!(outcome, LoadOutcome::Loaded);
    assert_eq!((config.port, config.sync_rate_hz), (5000, 30));
    // SA-15: also for files from before this setting existed.
    assert!(!config.allow_remote_record);
}

#[test]
fn data_dirs() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("data");
    let dirs = DataDirs::locate(Some(&root)).unwrap();
    dirs.create().unwrap();
    assert!(dirs.backups.is_dir() && dirs.logs.is_dir());
    assert!(dirs.config_file.starts_with(&root));
    for bad in ["relative", r"\\server\share", ""] {
        assert_eq!(
            DataDirs::locate(Some(Path::new(bad))),
            Err(StoreError::NotLocalPath)
        );
    }
    assert!(DataDirs::locate(None).unwrap().root.ends_with("MixerLink"));
}
