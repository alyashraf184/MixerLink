#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use mixerlink_store::{IdentityFile, IdentityOutcome, StoreError};
use std::fs;
use std::sync::Barrier;
use zeroize::Zeroizing;

type Made = Result<Zeroizing<Vec<u8>>, String>;

fn key(byte: u8) -> Made {
    Ok(Zeroizing::new(vec![byte; 85]))
}
fn must_not_run() -> Made {
    panic!("must not make a new key")
}

#[test]
fn created_once_then_loaded() {
    let dir = tempfile::tempdir().unwrap();
    let file = IdentityFile::new(&dir.path().join("device.key"));
    let (made, outcome) = file.load_or_create(|| key(7)).unwrap();
    assert_eq!(outcome, IdentityOutcome::Created);
    let (loaded, outcome) = file.load_or_create(must_not_run).unwrap();
    assert_eq!(outcome, IdentityOutcome::Loaded);
    assert_eq!(made, loaded);
}

#[test]
fn damaged_file_is_reported_and_kept() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("device.key");
    let file = IdentityFile::new(&path);
    file.load_or_create(|| key(7)).unwrap();
    let good = fs::read(&path).unwrap();
    let mut flipped = good.clone();
    *flipped.last_mut().unwrap() ^= 1;
    let cases = [
        vec![],
        b"hello".to_vec(),
        good[..20].to_vec(),
        good[..40].to_vec(),
        good[..good.len() - 1].to_vec(),
        flipped,
        vec![0; 100_000],
    ];
    for bad in cases {
        fs::write(&path, &bad).unwrap();
        let err = file.load_or_create(must_not_run).unwrap_err();
        assert!(matches!(err, StoreError::IdentityDamaged(_)), "{err}");
        assert_eq!(fs::read(&path).unwrap(), bad);
    }
}

#[test]
fn failing_or_silly_generator() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("device.key");
    let file = IdentityFile::new(&path);
    for made in [
        Err("no randomness".to_owned()),
        Ok(Zeroizing::new(vec![])),
        Ok(Zeroizing::new(vec![1; 5000])),
    ] {
        let err = file.load_or_create(|| made).unwrap_err();
        assert!(matches!(err, StoreError::IdentityNotCreated(_)));
        assert!(!path.exists());
    }
}

#[test]
fn everybody_gets_the_same_key_in_a_race() {
    let dir = tempfile::tempdir().unwrap();
    let file = IdentityFile::new(&dir.path().join("device.key"));
    let start = Barrier::new(8);
    let results: Vec<_> = std::thread::scope(|s| {
        let threads: Vec<_> = (0..8u8)
            .map(|i| {
                let (file, start) = (&file, &start);
                s.spawn(move || {
                    start.wait();
                    file.load_or_create(|| key(i)).unwrap()
                })
            })
            .collect();
        threads.into_iter().map(|t| t.join().unwrap()).collect()
    });
    assert!(results.iter().all(|(k, _)| *k == results[0].0));
    let made = results.iter().filter(|r| r.1 == IdentityOutcome::Created);
    assert_eq!(made.count(), 1);
}
