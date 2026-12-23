#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use mixerlink_store::{BackupId, BackupLimits, Backups, StoreError};
use proptest::prelude::*;
use std::fs;
use std::path::PathBuf;
use tempfile::TempDir;

struct Setup {
    dir: TempDir,
    source: PathBuf,
}

impl Setup {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("My Beat.flp");
        fs::write(&source, b"FLhd one").unwrap();
        Self { dir, source }
    }
    fn folder(&self) -> PathBuf {
        self.dir.path().join("backups")
    }
    fn backups(&self, limits: BackupLimits) -> Backups {
        Backups::open(&self.folder(), limits).unwrap()
    }
}

#[test]
fn create_list_restore_delete() {
    let t = Setup::new();
    let backups = t.backups(BackupLimits::default());
    let info = backups.create(&t.source).unwrap();
    assert_eq!(info.original_name, "My Beat.flp");
    assert_eq!(info.size, 8);
    assert_eq!(backups.list().unwrap(), std::slice::from_ref(&info));

    fs::write(&t.source, b"FLhd two").unwrap();
    let restored = backups.restore(&info.id, &t.source).unwrap();
    assert_eq!(restored.file_name().unwrap(), "My Beat (2).flp");
    assert_eq!(fs::read(&restored).unwrap(), b"FLhd one");
    assert_eq!(fs::read(&t.source).unwrap(), b"FLhd two");
    let third = backups.restore(&info.id, &t.source).unwrap();
    assert_eq!(third.file_name().unwrap(), "My Beat (3).flp");

    backups.delete(&info.id).unwrap();
    assert!(backups.list().unwrap().is_empty());
    assert_eq!(fs::read_dir(t.folder()).unwrap().count(), 0);
    assert_eq!(
        backups.restore(&info.id, &t.source),
        Err(StoreError::BackupMissing)
    );
    assert_eq!(backups.delete(&info.id), Err(StoreError::BackupMissing));
}

#[test]
fn damaged_backup_is_not_restored() {
    let t = Setup::new();
    let backups = t.backups(BackupLimits::default());
    let info = backups.create(&t.source).unwrap();
    let copy = t.folder().join(format!("{} My Beat.flp", info.id));
    for bad in [&b"FLhd onE"[..], b"FLhd", b"FLhd one and more"] {
        fs::write(&copy, bad).unwrap();
        let target = t.dir.path().join("restored.flp");
        assert_eq!(
            backups.restore(&info.id, &target),
            Err(StoreError::BackupDamaged)
        );
        assert!(!target.exists());
    }
    // Only the source and the backup folder: temporary copies are gone.
    assert_eq!(fs::read_dir(t.dir.path()).unwrap().count(), 2);
}

#[test]
fn edited_sidecar_cannot_reach_other_files() {
    let t = Setup::new();
    let backups = t.backups(BackupLimits::default());
    let info = backups.create(&t.source).unwrap();
    let sidecar = t.folder().join(format!("{}.json", info.id));
    let good = fs::read_to_string(&sidecar).unwrap();
    let file = format!("{} My Beat.flp", info.id);
    for evil in [
        "../My Beat.flp".to_owned(),
        format!("{} /../../My Beat.flp", info.id),
        "My Beat.flp".to_owned(),
    ] {
        fs::write(&sidecar, good.replace(&file, &evil)).unwrap();
        assert_eq!(backups.delete(&info.id), Err(StoreError::BackupDamaged));
        assert!(backups.list().unwrap().is_empty());
    }
    assert!(t.source.exists());
    fs::write(&sidecar, vec![b' '; 20_000]).unwrap();
    assert!(backups.list().unwrap().is_empty());
}

#[test]
fn oldest_are_removed_first() {
    let t = Setup::new();
    let backups = t.backups(BackupLimits {
        keep: 3,
        ..BackupLimits::default()
    });
    let ids: Vec<_> = (0..6)
        .map(|_| backups.create(&t.source).unwrap().id)
        .collect();
    let left: Vec<_> = backups.list().unwrap().into_iter().map(|b| b.id).collect();
    assert_eq!(left, [ids[5].clone(), ids[4].clone(), ids[3].clone()]);
}

#[test]
fn total_size_is_capped() {
    let t = Setup::new();
    let backups = t.backups(BackupLimits {
        keep: 50,
        max_total_bytes: 20,
    });
    for _ in 0..4 {
        backups.create(&t.source).unwrap();
    }
    assert_eq!(backups.list().unwrap().len(), 2);
    fs::write(&t.source, [0; 21]).unwrap();
    assert_eq!(backups.create(&t.source), Err(StoreError::BackupTooLarge));
    assert_eq!(backups.list().unwrap().len(), 2);
}

#[test]
fn new_backup_survives_a_wrong_clock() {
    let t = Setup::new();
    let backups = t.backups(BackupLimits {
        keep: 1,
        ..BackupLimits::default()
    });
    // A backup "from the future".
    let info = backups.create(&t.source).unwrap();
    let future = "29990101-000000-000-00";
    let old = |suffix: &str| t.folder().join(format!("{}{suffix}", info.id));
    let new = |suffix: &str| t.folder().join(format!("{future}{suffix}"));
    let json = fs::read_to_string(old(".json")).unwrap();
    fs::write(new(".json"), json.replace(info.id.as_str(), future)).unwrap();
    fs::rename(old(" My Beat.flp"), new(" My Beat.flp")).unwrap();
    fs::remove_file(old(".json")).unwrap();
    assert_eq!(backups.list().unwrap()[0].id.as_str(), future);

    let latest = backups.create(&t.source).unwrap();
    assert_eq!(backups.list().unwrap(), [latest]);
}

#[test]
fn parallel_backups_do_not_collide() {
    let t = Setup::new();
    let backups = t.backups(BackupLimits::default());
    std::thread::scope(|s| {
        for _ in 0..8 {
            s.spawn(|| backups.create(&t.source).unwrap());
        }
    });
    assert_eq!(backups.list().unwrap().len(), 8);
}

#[test]
fn folders_and_missing_files_are_refused() {
    let t = Setup::new();
    let backups = t.backups(BackupLimits::default());
    assert!(backups.create(t.dir.path()).is_err());
    let err = backups.create(&t.dir.path().join("none.flp")).unwrap_err();
    assert!(!err.to_string().contains(t.dir.path().to_str().unwrap()));
}

#[test]
fn awkward_names_are_backed_up() {
    let t = Setup::new();
    let backups = t.backups(BackupLimits::default());
    let long = format!("{}.flp", "x".repeat(200));
    for name in ["ビート.flp", "no extension", ".flp", "a.b.c;d.flp", &long] {
        let source = t.dir.path().join(name);
        fs::write(&source, name).unwrap();
        let info = backups.create(&source).unwrap();
        let target = t.dir.path().join("back.flp");
        let restored = backups.restore(&info.id, &target).unwrap();
        assert_eq!(fs::read_to_string(restored).unwrap(), name);
    }
}

proptest! {
    #[test]
    fn ids_cannot_leave_the_folder(text in "\\PC{0,40}|[0-9./\\\\: -]{0,30}|[0-9]{8}-[0-9]{6}-[0-9]{3}-[0-9]{2}.{0,3}") {
        if let Ok(id) = BackupId::parse(&text) {
            prop_assert_eq!(id.as_str().len(), 22);
            prop_assert!(id.as_str().bytes().all(|b| b.is_ascii_digit() || b == b'-'));
        }
    }

    #[test]
    fn well_formed_ids_are_accepted(text in "[0-9]{8}-[0-9]{6}-[0-9]{3}-[0-9]{2}") {
        prop_assert_eq!(BackupId::parse(&text).unwrap().to_string(), text);
    }
}
