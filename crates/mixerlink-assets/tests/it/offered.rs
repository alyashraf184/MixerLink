use crate::common::{CHUNK, chunk_bytes, make_offer, wav};
use mixerlink_assets::{AssetError, Offered};
use mixerlink_proto::codec::Validate;
use mixerlink_proto::control::OfferKind;
use proptest::prelude::*;
use std::fs::{self, File};

fn prepare(name: &str, data: &[u8], kind: OfferKind) -> Result<Offered, AssetError> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(name);
    fs::write(&path, data).unwrap();
    Offered::prepare(&path, kind)
}

#[test]
fn content_must_fit_the_extension() {
    let sample = OfferKind::Sample;
    let good: [(&str, &[u8]); 11] = [
        ("a.wav", b"RIFF....WAVEfmt "),
        ("a.WAV", b"RF64....WAVEfmt "),
        ("a.flac", b"fLaC...."),
        ("a.ogg", b"OggS...."),
        ("a.mp3", b"ID3\x04...."),
        ("a.mp3", b"\xFF\xFB\x90\x00...."),
        ("a.mp3", b"\xFF\xF3\x40\xC0...."),
        ("a.aif", b"FORM....AIFFCOMM"),
        ("a.aiff", b"FORM....AIFCCOMM"),
        ("a.aiff", b"FORM....AIFFCOMM"),
        ("a.b.wav", b"RIFF....WAVEfmt "),
    ];
    for (name, data) in good {
        prepare(name, data, sample).unwrap();
    }
    let bad: [(&str, &[u8]); 10] = [
        ("a.wav", b"MZ\x90\0............"),
        ("a.wav", b"RIFF....AVI ...."),
        ("a.wav", b"RIFF"),
        ("a.flac", b"RIFF....WAVEfmt "),
        ("a.ogg", b"ogg"),
        ("a.aif", b"FORM....ILBM"),
        ("a.mp3", b"\xFF"),
        ("a.mp3", b"\xFF\xE8\x90\x00"),
        ("a.mp3", b"\xFF\xF9\x90\x00"),
        ("a.mp3", b"\xFF\xFB\xF0\x00"),
    ];
    for (name, data) in bad {
        assert_eq!(
            prepare(name, data, sample).err(),
            Some(AssetError::WrongContent),
            "{name} {data:?}"
        );
    }
}

#[test]
fn type_and_kind() {
    let flp = b"FLhd....";
    prepare("a.flp", flp, OfferKind::Checkpoint).unwrap();
    for (name, kind) in [
        ("a.flp", OfferKind::Sample),
        ("a.wav", OfferKind::Checkpoint),
        ("a.exe", OfferKind::Sample),
        ("a", OfferKind::Sample),
        (".flp", OfferKind::Checkpoint),
    ] {
        assert_eq!(prepare(name, flp, kind).err(), Some(AssetError::WrongType));
    }
    assert_eq!(
        prepare("a.flp", b"", OfferKind::Checkpoint).err(),
        Some(AssetError::Empty)
    );
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("folder.wav");
    fs::create_dir(&folder).unwrap();
    assert!(Offered::prepare(&folder, OfferKind::Sample).is_err());
    assert!(Offered::prepare(&dir.path().join("none.wav"), OfferKind::Sample).is_err());
}

#[test]
fn too_large_file_is_refused_without_reading_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("big.wav");
    let size = 4 * 1024 * 1024 * 1024 + 1;
    // Only the length is set; nothing is written. Fails when the disk is nearly full.
    if File::create(&path).unwrap().set_len(size).is_err() {
        return;
    }
    assert!(matches!(
        Offered::prepare(&path, OfferKind::Sample),
        Err(AssetError::TooLarge { .. })
    ));
}

#[test]
fn changed_file_is_never_sent() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.wav");
    let data = wav(2 * CHUNK + 10, 1);
    fs::write(&path, &data).unwrap();
    let offered = Offered::prepare(&path, OfferKind::Sample).unwrap();
    offered.header().validate().unwrap();
    assert_eq!(chunk_bytes(&offered, 2), data[2 * CHUNK..]);
    assert_eq!(offered.chunk(3), Err(AssetError::UnexpectedChunk));
    assert_eq!(offered.chunk(u32::MAX), Err(AssetError::UnexpectedChunk));

    let mut changed = data.clone();
    changed[CHUNK + 1] ^= 1;
    fs::write(&path, &changed).unwrap();
    assert!(offered.chunk(0).is_ok());
    assert_eq!(offered.chunk(1), Err(AssetError::Unavailable));
    fs::write(&path, &data[..CHUNK]).unwrap();
    assert_eq!(offered.chunk(2), Err(AssetError::Unavailable));
    fs::remove_file(&path).unwrap();
    assert_eq!(offered.chunk(0), Err(AssetError::Unavailable));
}

#[test]
fn offers_have_safe_names() {
    let long = format!("{}.wav", "x".repeat(200));
    for (local, expected) in [
        ("Kick 01.wav", "Kick 01.wav"),
        ("Kick.WAV", "Kick.WAV"),
        (" leading.wav", "leading.wav"),
        ("e\u{301}.wav", "é.wav"),
        ("a\u{202E}b.wav", "ab.wav"),
        ("\u{200B}.wav", "sample.wav"),
        (&long, &format!("{}.wav", "x".repeat(115))),
    ] {
        let offered = prepare(local, &wav(100, 1), OfferKind::Sample).unwrap();
        let offer = make_offer(&offered);
        assert_eq!(offer.path.as_str(), expected);
        offer.check().unwrap();
        assert_eq!((offer.size, offer.hash), (offered.size(), offered.hash()));
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    #[test]
    fn any_local_name_can_be_offered(stem in "[^<>:\"/\\\\|?*\\x00-\\x1F]{1,60}") {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(format!("{stem}.wav"));
        prop_assume!(fs::write(&path, wav(50, 1)).is_ok());
        let offered = Offered::prepare(&path, OfferKind::Sample).unwrap();
        prop_assert!(make_offer(&offered).check().is_ok());
    }
}
