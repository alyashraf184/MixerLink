#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use mixerlink_proto::compat::AliasRule;
use mixerlink_proto::control::{Role, RoomName};
use mixerlink_proto::{DeviceId, RoomId, Text};
use mixerlink_store::{AuditEntry, AuditKind, OpenOutcome, RoomHistoryEntry, Store, StoreError};
use std::fs;
use std::path::PathBuf;
use tempfile::TempDir;

fn setup() -> (TempDir, PathBuf, Store) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mixerlink.redb");
    let (store, outcome) = Store::open(&path).unwrap();
    assert_eq!(outcome, OpenOutcome::Created);
    (dir, path, store)
}
fn device(n: u8) -> DeviceId {
    DeviceId([n; 32])
}
fn alias(from: &str, to: &str) -> AliasRule {
    AliasRule {
        from: Text::clean(from),
        to: Text::clean(to),
    }
}
fn event(n: u64) -> AuditEntry {
    event_of(AuditKind::Kicked, n)
}
fn event_of(kind: AuditKind, n: u64) -> AuditEntry {
    AuditEntry {
        at_unix_ms: n,
        kind,
        device: Some(device(1)),
        detail: Text::clean("test"),
    }
}
fn room(n: u8, at: u64) -> RoomHistoryEntry {
    RoomHistoryEntry {
        room: RoomId([n; 16]),
        name: RoomName::clean("Studio"),
        hosted: false,
        host_addr: Some("192.168.1.5:47820".parse().unwrap()),
        started_unix_ms: at,
        ended_unix_ms: None,
    }
}

#[test]
fn everything_survives_a_restart() {
    let (_dir, path, store) = setup();
    let name = Text::clean("Ana");
    store
        .trust_device(device(1), &name, Role::CoOp, 100)
        .unwrap();
    store.ban_device(device(2), &name, 100).unwrap();
    store.set_alias(&alias("a", "b")).unwrap();
    store.record_room(&room(1, 5)).unwrap();
    store.audit(&event(9)).unwrap();
    drop(store);

    let (store, outcome) = Store::open(&path).unwrap();
    assert_eq!(outcome, OpenOutcome::Opened);
    assert_eq!(
        store.trusted_roles().unwrap(),
        [(device(1), Role::CoOp)].into()
    );
    assert_eq!(store.banned_ids().unwrap(), [device(2)].into());
    assert_eq!(store.banned_devices().unwrap()[0].name, name);
    assert_eq!(store.aliases().unwrap(), [alias("a", "b")]);
    assert_eq!(store.room_history().unwrap(), [room(1, 5)]);
    assert_eq!(store.audit_log(10).unwrap(), [event(9)]);
}

#[test]
fn trust_rules() {
    let (_dir, _path, store) = setup();
    let (ana, ben) = (Text::clean("Ana"), Text::clean("Ben"));
    let d = device(1);
    assert_eq!(
        store.trust_device(d, &ana, Role::Host, 1),
        Err(StoreError::HostRole)
    );
    assert!(!store.mark_seen(d, &ana, 1).unwrap());
    store.trust_device(d, &ana, Role::CoOp, 1).unwrap();
    store.trust_device(d, &ana, Role::Follow, 2).unwrap();
    assert!(store.mark_seen(d, &ben, 3).unwrap());
    let row = &store.trusted_devices().unwrap()[0];
    assert_eq!((row.first_seen_unix_ms, row.last_seen_unix_ms), (1, 3));
    assert_eq!((row.role, &row.name), (Role::Follow, &ben));

    store.ban_device(d, &ana, 4).unwrap();
    assert!(store.trusted_devices().unwrap().is_empty());
    assert_eq!(
        store.trust_device(d, &ana, Role::CoOp, 5),
        Err(StoreError::DeviceBanned)
    );
    assert!(store.unban_device(d).unwrap());
    assert!(!store.unban_device(d).unwrap());
    store.trust_device(d, &ana, Role::CoOp, 6).unwrap();
    assert!(store.forget_device(d).unwrap());
    assert!(!store.forget_device(d).unwrap());
}

#[test]
fn second_open_says_already_running() {
    let (_dir, path, store) = setup();
    assert_eq!(Store::open(&path).unwrap_err(), StoreError::AlreadyRunning);
    drop(store);
    Store::open(&path).unwrap();
}

#[test]
fn damaged_databases_are_set_aside() {
    let (dir, path, store) = setup();
    for i in 0..50 {
        store.audit(&event(i)).unwrap();
    }
    drop(store);
    let good = fs::read(&path).unwrap();
    let mut header = good.clone();
    header[..64].fill(0xAB);
    let mut middle = good.clone();
    middle[4096..].iter_mut().for_each(|b| *b ^= 0xFF);
    let cases = [
        b"this is not a database".to_vec(),
        good[..good.len() / 2].to_vec(),
        good[..100].to_vec(),
        header,
        middle,
    ];
    for (i, bad) in cases.iter().enumerate() {
        fs::write(&path, bad).unwrap();
        let (store, outcome) = Store::open(&path).unwrap();
        let OpenOutcome::Recovered { backup } = outcome else {
            panic!("case {i}: {outcome:?}");
        };
        assert_eq!(backup.parent().unwrap(), dir.path());
        assert!(fs::metadata(&backup).unwrap().len() > 0);
        assert!(store.audit_log(1).unwrap().is_empty());
        store.audit(&event(1)).unwrap();
    }
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), cases.len() + 1);
}

#[test]
fn newer_database_is_not_touched() {
    let (dir, path, store) = setup();
    drop(store);
    {
        let db = redb::Database::open(&path).unwrap();
        let tx = db.begin_write().unwrap();
        tx.open_table(redb::TableDefinition::<&str, u32>::new("meta"))
            .unwrap()
            .insert("schema_version", 2)
            .unwrap();
        tx.commit().unwrap();
    }
    assert_eq!(
        Store::open(&path).unwrap_err(),
        StoreError::NewerDatabase { found: 2 }
    );
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
}

#[test]
fn unreadable_rows_are_skipped_but_bans_still_count() {
    let (_dir, path, store) = setup();
    store.ban_device(device(1), &Text::clean("x"), 1).unwrap();
    drop(store);
    {
        let db = redb::Database::open(&path).unwrap();
        let tx = db.begin_write().unwrap();
        tx.open_table(redb::TableDefinition::<&[u8; 32], &[u8]>::new(
            "banned_devices",
        ))
        .unwrap()
        .insert(&[9; 32], b"\x07junk".as_slice())
        .unwrap();
        tx.commit().unwrap();
    }
    let (store, _) = Store::open(&path).unwrap();
    assert_eq!(store.banned_devices().unwrap().len(), 1);
    assert_eq!(store.banned_ids().unwrap(), [device(1), device(9)].into());
}

#[test]
fn aliases_export_import_and_limits() {
    let (_dir, _path, store) = setup();
    store
        .set_alias(&alias("Pro-Q 3", "FabFilter Pro-Q 3"))
        .unwrap();
    store.set_alias(&alias("Ö", "O")).unwrap();
    let json = store.export_aliases().unwrap();
    assert!(store.remove_alias("Ö").unwrap());
    assert!(!store.remove_alias("Ö").unwrap());
    assert_eq!(store.import_aliases(&json).unwrap(), 2);
    assert_eq!(store.aliases().unwrap().len(), 2);

    for bad in [alias("", "x"), alias("x", ""), alias("x", "x")] {
        assert_eq!(store.set_alias(&bad), Err(StoreError::InvalidAlias));
    }
    for bad in [
        "",
        "[]",
        r#"{"version":2,"aliases":[]}"#,
        r#"{"version":1,"aliases":[],"extra":1}"#,
        r#"{"version":1,"aliases":[{"from":"a\u202e","to":"b"}]}"#,
    ] {
        assert_eq!(store.import_aliases(bad), Err(StoreError::AliasFileInvalid));
    }
    assert_eq!(
        store.import_aliases(&" ".repeat(1024 * 1024 + 1)),
        Err(StoreError::AliasFileTooLarge)
    );

    // One bad or one too many rule: nothing at all is imported.
    let many = |n: usize| {
        let rules: Vec<_> = (0..n).map(|i| alias(&format!("p{i}"), "x")).collect();
        serde_json::json!({ "version": 1, "aliases": rules }).to_string()
    };
    assert_eq!(
        store.import_aliases(&many(1999)),
        Err(StoreError::LimitReached {
            what: "aliases",
            max: 2000
        })
    );
    assert_eq!(store.aliases().unwrap().len(), 2);
    assert_eq!(store.import_aliases(&many(1998)).unwrap(), 1998);
    assert_eq!(store.import_aliases(&many(1998)).unwrap(), 1998);
}

#[test]
fn room_history_keeps_100_and_updates_in_place() {
    let (_dir, _path, store) = setup();
    for i in 0..105u8 {
        store.record_room(&room(i, u64::from(i))).unwrap();
    }
    let mut ended = room(104, 104);
    ended.ended_unix_ms = Some(999);
    store.record_room(&ended).unwrap();
    let rooms = store.room_history().unwrap();
    assert_eq!(rooms.len(), 100);
    assert_eq!(rooms[0], ended);
    assert_eq!(rooms[99], room(5, 5));
    store.clear_room_history().unwrap();
    assert!(store.room_history().unwrap().is_empty());
}

#[test]
fn frequent_events_cannot_push_out_important_ones() {
    let (_dir, path, store) = setup();
    // SA-14: the oldest entry of all is a ban.
    let ban = event_of(AuditKind::Banned, 0);
    store.audit(&ban).unwrap();
    drop(store);
    // Filling 5000 rows through the public API would sync the disk 5000 times.
    {
        let db = redb::Database::open(&path).unwrap();
        let tx = db.begin_write().unwrap();
        {
            let mut table = tx
                .open_table(redb::TableDefinition::<u64, &[u8]>::new("audit_log"))
                .unwrap();
            for i in 1..5_010u64 {
                let mut row = vec![1u8];
                row.extend(serde_json::to_vec(&event_of(AuditKind::FileSent, i)).unwrap());
                table.insert(i, row.as_slice()).unwrap();
            }
        }
        tx.commit().unwrap();
    }
    let (store, _) = Store::open(&path).unwrap();
    store.audit(&event_of(AuditKind::FileSent, 5_010)).unwrap();
    let log = store.audit_log(usize::MAX).unwrap();
    assert_eq!(log.len(), 5_001);
    assert_eq!(log[0].at_unix_ms, 5_010);
    assert_eq!(log[4_999].at_unix_ms, 11);
    assert_eq!(log[5_000], ban);
    assert_eq!(store.audit_log(3).unwrap().len(), 3);
}
