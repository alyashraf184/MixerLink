#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod common;

use common::FakePe;
use mixerlink_scanner::pe::{PeError, PeFile, VersionInfo};
use proptest::prelude::*;
use std::io::{Cursor, Read, Seek, SeekFrom};

fn sample(is_64_bit: bool) -> FakePe {
    FakePe {
        is_64_bit,
        exports: vec!["zz_last", "VSTPluginMain", "Alpha", "VSTPluginMainOther"],
        version: Some([1, 36, 8, 70_00]),
        strings: vec![
            ("CompanyName", "Example Audio".into()),
            ("ProductName", "Tést Synth".into()),
            ("FileVersion", "ignored".into()),
        ],
    }
}

#[test]
fn reads_32_and_64_bit_files() {
    for is_64_bit in [true, false] {
        let mut file = PeFile::open(Cursor::new(sample(is_64_bit).build())).unwrap();
        assert_eq!(file.is_64_bit(), Some(is_64_bit));
        for name in ["VSTPluginMain", "Alpha", "zz_last"] {
            assert!(file.has_export(name).unwrap(), "{name}");
        }
        for name in ["main", "VSTPlugin", "VSTPluginMainO", "zzz"] {
            assert!(!file.has_export(name).unwrap(), "{name}");
        }
        let expected = VersionInfo {
            file_version: Some("1.36.8.7000".into()),
            company: Some("Example Audio".into()),
            product: Some("Tést Synth".into()),
        };
        assert_eq!(file.version_info().unwrap(), expected);
    }
}

#[test]
fn zero_versions_count_as_unknown() {
    let read = |pe: FakePe| {
        let mut file = PeFile::open(Cursor::new(pe.build())).unwrap();
        file.version_info().unwrap().file_version
    };
    let with = |version, text: &str| FakePe {
        version,
        strings: vec![("FileVersion", text.into())],
        ..FakePe::default()
    };
    assert_eq!(read(with(Some([0; 4]), "0.0.0.0")), None);
    assert_eq!(read(with(Some([0; 4]), "2.1")).as_deref(), Some("2.1"));
    assert_eq!(read(with(None, "see website")), None);
}

#[test]
fn other_files_are_refused() {
    for bad in [b"".as_slice(), b"MZ", b"\x7FELF and more", &[0; 4096]] {
        assert!(matches!(
            PeFile::open(Cursor::new(bad)),
            Err(PeError::NotPe | PeError::Damaged)
        ));
    }
}

/// Pretends to be a file of several gigabytes and counts how much is really read.
struct Huge {
    start: Cursor<Vec<u8>>,
    read: usize,
}
impl Read for Huge {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let mut got = self.start.read(buf)?;
        if got == 0 {
            buf.fill(0x41);
            got = buf.len();
        }
        self.read += got;
        Ok(got)
    }
}
impl Seek for Huge {
    fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
        self.start.seek(to)
    }
}

#[test]
fn only_a_little_of_a_huge_file_is_read() {
    let mut source = Huge {
        start: Cursor::new(sample(true).build()),
        read: 0,
    };
    let mut file = PeFile::open(&mut source).unwrap();
    assert!(file.has_export("VSTPluginMain").unwrap());
    file.version_info().unwrap();
    assert!(source.read < 8 * 1024, "{} bytes", source.read);
}

fn use_everything(data: Vec<u8>) {
    if let Ok(mut file) = PeFile::open(Cursor::new(data)) {
        let _ = file.is_64_bit();
        let _ = file.has_export("VSTPluginMain");
        let _ = file.version_info();
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(2000))]

    #[test]
    fn random_bytes_never_panic(mut data in prop::collection::vec(any::<u8>(), 0..600)) {
        use_everything(data.clone());
        // Get past the first check, so the rest is reached too.
        data.splice(0..0, *b"MZ");
        use_everything(data);
    }

    #[test]
    fn damaged_files_never_panic(
        is_64_bit in any::<bool>(),
        changes in prop::collection::vec((any::<prop::sample::Index>(), any::<u8>()), 1..12),
        cut in any::<prop::sample::Index>(),
        cut_it in any::<bool>(),
    ) {
        let mut data = sample(is_64_bit).build();
        for (at, value) in changes {
            let at = at.index(data.len());
            data[at] = value;
        }
        if cut_it {
            data.truncate(cut.index(data.len()));
        }
        use_everything(data);
    }

    /// Big numbers in the headers are what usually breaks parsers.
    #[test]
    fn extreme_numbers_never_panic(
        at in any::<prop::sample::Index>(),
        value in prop::sample::select(vec![0u32, 1, 0x7FFF_FFFF, 0x8000_0000, 0xFFFF_FFFF, 0x1000]),
    ) {
        let mut data = sample(true).build();
        let at = at.index(data.len() - 4);
        data[at..at + 4].copy_from_slice(&value.to_le_bytes());
        use_everything(data);
    }
}
