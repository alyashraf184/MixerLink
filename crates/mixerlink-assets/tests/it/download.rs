use crate::common::{CHUNK, Setup, chunk_bytes, fetch, limits, name, wanted, wav};
use mixerlink_assets::{AssetError, AssetLimits, Download, STALE_AFTER};
use mixerlink_proto::bulk::{BulkMsg, BulkRefusal};
use mixerlink_proto::path_rules::SafeRelPath;
use mixerlink_proto::{ContentHash, List};
use proptest::prelude::*;
use std::fs::{self, File};
use std::path::Path;
use std::sync::Barrier;
use std::time::{Duration, SystemTime};

#[test]
fn whole_transfer() {
    let t = Setup::new();
    for (size, chunks) in [(13, 1), (CHUNK, 1), (CHUNK + 1, 2), (3 * CHUNK + 5, 4)] {
        let data = wav(size, 1);
        let (offered, offer) = t.offer(&data, &format!("drums/808/kick {size}.wav"));
        let mut download = t.start(&offer).unwrap();
        assert_eq!(fetch(&offered, &mut download).len(), chunks);
        let path = download.finish().unwrap();
        assert_eq!(fs::read(&path).unwrap(), data);
        assert!(!path.to_str().unwrap().starts_with(r"\\?\"));
        assert_eq!(name(path.parent().unwrap()), "808");
        let mark = format!("{}:Zone.Identifier", path.display());
        assert!(fs::read_to_string(mark).unwrap().contains("ZoneId=3"));
    }
    assert_eq!(t.part_count(), 0);
}

#[test]
fn bad_chunks_are_refused_and_the_transfer_can_go_on() {
    let t = Setup::new();
    let (offered, offer) = t.offer(&wav(2 * CHUNK + 100, 1), "a.wav");
    let mut download = t.start(&offer).unwrap();
    let good = chunk_bytes(&offered, 0);
    let last = chunk_bytes(&offered, 2);
    let mut damaged = good.clone();
    damaged[1000] ^= 1;

    assert_eq!(
        download.on_chunk(0, &good),
        Err(AssetError::UnexpectedChunk)
    );
    download.on_header(offered.header()).unwrap();
    assert_eq!(
        download.on_header(offered.header()),
        Err(AssetError::UnexpectedMessage)
    );
    assert_eq!(
        download.on_chunk(0, &damaged),
        Err(AssetError::ChunkDamaged)
    );
    assert_eq!(download.on_chunk(1, &good), Err(AssetError::ChunkDamaged));
    for (index, bad) in [
        (0, &good[1..]),
        (0, &[][..]),
        (0, &vec![0; CHUNK + 1]),
        (2, &good),
        (2, &last[..99]),
    ] {
        assert_eq!(
            download.on_chunk(index, bad),
            Err(AssetError::WrongChunkSize)
        );
    }
    for index in [3, 4, u32::MAX] {
        assert_eq!(
            download.on_chunk(index, &last),
            Err(AssetError::UnexpectedChunk)
        );
    }
    download.on_chunk(0, &good).unwrap();
    assert_eq!(
        download.on_chunk(0, &good),
        Err(AssetError::UnexpectedChunk)
    );
    assert_eq!(download.progress().received_bytes, CHUNK as u64);
    download.on_chunk(2, &last).unwrap();
    download.on_chunk(1, &chunk_bytes(&offered, 1)).unwrap();
    download.finish().unwrap();
}

#[test]
fn header_must_match_the_accepted_offer() {
    let t = Setup::new();
    let (offered, offer) = t.offer(&wav(100, 1), "a.wav");
    let (other, _) = t.offer(&wav(100, 2), "a.wav");
    let BulkMsg::Header {
        hash, chunk_hashes, ..
    } = offered.header()
    else {
        panic!()
    };
    let header = |size, hash, chunk_hashes| BulkMsg::Header {
        size,
        hash,
        chunk_hashes,
    };
    let cases = [
        (other.header(), AssetError::OfferMismatch),
        (
            header(99, hash, chunk_hashes.clone()),
            AssetError::OfferMismatch,
        ),
        (
            header(100, hash, List::default()),
            AssetError::UnexpectedMessage,
        ),
        (
            header(100, hash, List::new(vec![hash; 2]).unwrap()),
            AssetError::UnexpectedMessage,
        ),
        (BulkMsg::Done, AssetError::UnexpectedMessage),
        (
            BulkMsg::Refused(BulkRefusal::Busy),
            AssetError::Refused(BulkRefusal::Busy),
        ),
    ];
    let mut download = t.start(&offer).unwrap();
    for (msg, expected) in cases {
        assert_eq!(download.on_header(msg), Err(expected));
    }
    fetch(&offered, &mut download);
    download.finish().unwrap();
}

#[test]
fn lying_chunk_hashes_are_caught_by_the_file_hash() {
    let t = Setup::new();
    let (_, offer) = t.offer(&wav(100, 1), "a.wav");
    let evil = wav(100, 2);
    let mut download = t.start(&offer).unwrap();
    let hashes = vec![ContentHash(*blake3::hash(&evil).as_bytes())];
    download
        .on_header(BulkMsg::Header {
            size: 100,
            hash: offer.hash,
            chunk_hashes: List::new(hashes).unwrap(),
        })
        .unwrap();
    download.on_chunk(0, &evil).unwrap();
    assert_eq!(download.finish(), Err(AssetError::HashMismatch));
    assert_eq!(t.part_count(), 0);
    assert!(!t.inbox().join("a.wav").exists());
}

#[test]
fn renamed_program_is_not_saved() {
    let t = Setup::new();
    // The sender's software is modified and offers a WAV file as a project.
    let (offered, mut offer) = t.offer(&wav(100, 1), "a.wav");
    offer.path = SafeRelPath::parse("a.flac").unwrap();
    let mut download = t.start(&offer).unwrap();
    fetch(&offered, &mut download);
    assert_eq!(download.finish(), Err(AssetError::WrongContent));
    assert_eq!(t.part_count(), 0);
}

#[test]
fn resume_asks_only_for_what_is_missing() {
    let t = Setup::new();
    let data = wav(5 * CHUNK + 9, 1);
    let (offered, offer) = t.offer(&data, "a.wav");
    let mut download = t.start(&offer).unwrap();
    download.on_header(offered.header()).unwrap();
    for i in [0, 2, 5] {
        download.on_chunk(i, &chunk_bytes(&offered, i)).unwrap();
    }
    assert_eq!(download.finish(), Err(AssetError::Incomplete));

    // Chunk 2 gets damaged on disk meanwhile.
    let part = t
        .inbox()
        .join(".incoming")
        .join(format!("{}.part", offer.hash.to_hex()));
    let mut bytes = fs::read(&part).unwrap();
    bytes[2 * CHUNK + 5] ^= 1;
    fs::write(&part, bytes).unwrap();

    let mut download = t.start(&offer).unwrap();
    let want = download.on_header(offered.header()).unwrap();
    assert_eq!(
        want,
        BulkMsg::Want(List::new(vec![(1, 4)]).unwrap()),
        "neighbours form one range"
    );
    assert_eq!(download.progress().received_bytes, (CHUNK + 9) as u64);
    for i in wanted(want) {
        download.on_chunk(i, &chunk_bytes(&offered, i)).unwrap();
    }
    // Everything there, but not finished: the next attempt wants nothing.
    drop(download);
    let mut download = t.start(&offer).unwrap();
    assert!(fetch(&offered, &mut download).is_empty());
    assert_eq!(fs::read(download.finish().unwrap()).unwrap(), data);
}

#[test]
fn limits_quota_and_space() {
    let t = Setup::new();
    let (offered, offer) = t.offer(&wav(1000, 1), "a.wav");
    let start = |limits: AssetLimits| Download::start(&t.sandbox, &offer, &limits).map(drop);
    let too_small = AssetLimits {
        max_file_bytes: 999,
        ..limits()
    };
    assert_eq!(start(too_small), Err(AssetError::TooLarge { max: 999 }));
    let no_space = AssetLimits {
        min_free_bytes: u64::MAX,
        ..limits()
    };
    assert_eq!(start(no_space), Err(AssetError::NotEnoughSpace));

    let quota = |bytes| AssetLimits {
        quota_bytes: bytes,
        ..limits()
    };
    fs::create_dir(t.inbox().join("old")).unwrap();
    fs::write(t.inbox().join("old").join("x.wav"), [0; 500]).unwrap();
    assert_eq!(start(quota(1499)), Err(AssetError::QuotaExceeded));
    assert_eq!(t.part_count(), 0);
    start(quota(1500)).unwrap();
    // The unfinished file already counts, so resuming needs no extra space.
    start(quota(1500)).unwrap();

    let mut bad = offer.clone();
    bad.size = 0;
    assert_eq!(t.start(&bad).err(), Some(AssetError::BadOffer));
    let mut download = t.start(&offer).unwrap();
    fetch(&offered, &mut download);
    download.discard().unwrap();
    assert_eq!(t.part_count(), 0);
}

#[test]
fn same_content_cannot_be_downloaded_twice_at_once() {
    let t = Setup::new();
    let (offered, offer) = t.offer(&wav(1000, 1), "a.wav");
    let mut first = t.start(&offer).unwrap();
    assert_eq!(t.start(&offer).err(), Some(AssetError::AlreadyDownloading));
    assert_eq!(t.sandbox.remove_stale_parts(Duration::ZERO).unwrap(), 0);
    fetch(&offered, &mut first);
    first.finish().unwrap();
    // A second round starts from nothing and leaves the finished file alone.
    let mut second = t.start(&offer).unwrap();
    assert_eq!(fetch(&offered, &mut second), [0]);
    assert_eq!(name(&second.finish().unwrap()), "a (2).wav");
}

#[test]
fn existing_files_survive_a_race_for_the_name() {
    let t = Setup::new();
    let theirs = t.inbox().join("a.wav");
    fs::write(&theirs, "mine").unwrap();
    let downloads: Vec<_> = (0..8u8)
        .map(|i| (i, t.complete(&wav(500, i), "a.wav")))
        .collect();
    let start = Barrier::new(downloads.len());
    let mut names: Vec<String> = std::thread::scope(|s| {
        let threads: Vec<_> = downloads
            .into_iter()
            .map(|(i, download)| {
                let start = &start;
                s.spawn(move || {
                    start.wait();
                    let path = download.finish().unwrap();
                    assert_eq!(fs::read(&path).unwrap(), wav(500, i));
                    name(&path).to_owned()
                })
            })
            .collect();
        threads.into_iter().map(|t| t.join().unwrap()).collect()
    });
    names.sort();
    let expected: Vec<_> = (2..=9).map(|n| format!("a ({n}).wav")).collect();
    assert_eq!(names, expected);
    assert_eq!(fs::read(&theirs).unwrap(), b"mine");
}

#[test]
fn a_folder_with_the_same_name_is_in_the_way() {
    let t = Setup::new();
    fs::create_dir(t.inbox().join("a.wav")).unwrap();
    let path = t.complete(&wav(100, 1), "a.wav").finish().unwrap();
    assert_eq!(name(&path), "a (2).wav");
}

#[test]
fn project_is_saved_only_after_the_backup() {
    let t = Setup::new();
    let mine = t.dir.path().join("mine.flp");
    fs::write(&mine, "my work").unwrap();
    let data = b"FLhd project".to_vec();
    let target = t.inbox().join("song.flp");

    let failed = t
        .complete(&data, "song.flp")
        .finish_after_backup(&mine, |_| Err("disk full"));
    assert_eq!(failed, Err(AssetError::BackupFailed("disk full".into())));
    assert!(!target.exists());
    assert_eq!(t.part_count(), 1);

    let saved = t
        .complete(&data, "song.flp")
        .finish_after_backup(&mine, |path: &Path| {
            assert_eq!(path, mine);
            assert!(!target.exists());
            Ok::<_, String>(())
        })
        .unwrap();
    assert_eq!(name(&saved), "song.flp");
    assert_eq!(fs::read(&mine).unwrap(), b"my work");

    // No backup for a file that is thrown away anyway.
    let (_, offer) = t.offer(&data, "song.flp");
    let result = t
        .start(&offer)
        .unwrap()
        .finish_after_backup(&mine, |_| -> Result<(), String> { panic!("too early") });
    assert_eq!(result, Err(AssetError::Incomplete));
}

#[test]
fn only_old_parts_are_removed() {
    let t = Setup::new();
    for (seed, days) in [(1, 0), (2, 6), (3, 8)] {
        let (_, offer) = t.offer(&wav(100, seed), "a.wav");
        drop(t.start(&offer).unwrap());
        let part = t
            .inbox()
            .join(".incoming")
            .join(format!("{}.part", offer.hash.to_hex()));
        let when = SystemTime::now() - Duration::from_secs(days * 24 * 60 * 60);
        File::options()
            .write(true)
            .open(part)
            .unwrap()
            .set_modified(when)
            .unwrap();
    }
    fs::write(t.inbox().join(".incoming").join("notes.part"), "x").unwrap();
    assert_eq!(t.sandbox.remove_stale_parts(STALE_AFTER).unwrap(), 1);
    assert_eq!(t.part_count(), 3);
    assert_eq!(t.sandbox.remove_stale_parts(Duration::ZERO).unwrap(), 2);
    assert_eq!(t.part_count(), 1, "files that are not ours stay");
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(24))]

    /// Any order, with garbage in between and an interruption: the result is exact.
    #[test]
    fn any_order_gives_the_same_file(
        size in 13usize..4 * CHUNK,
        order in Just((0u32..4).collect::<Vec<_>>()).prop_shuffle(),
        stop_after in 0usize..5,
        junk in proptest::collection::vec(any::<u8>(), 0..64),
        junk_index in any::<u32>(),
    ) {
        let t = Setup::new();
        let data = wav(size, 3);
        let (offered, offer) = t.offer(&data, "a.wav");
        let mut download = t.start(&offer).unwrap();
        let want = wanted(download.on_header(offered.header()).unwrap());
        for i in order.iter().filter(|i| want.contains(i)).take(stop_after) {
            prop_assert!(download.on_chunk(junk_index, &junk).is_err());
            download.on_chunk(*i, &chunk_bytes(&offered, *i)).unwrap();
        }
        drop(download);
        let mut download = t.start(&offer).unwrap();
        let rest = fetch(&offered, &mut download);
        prop_assert_eq!(rest.len(), want.len().saturating_sub(stop_after));
        prop_assert_eq!(fs::read(download.finish().unwrap()).unwrap(), data);
    }
}
