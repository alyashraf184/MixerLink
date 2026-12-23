//! Reads the first facts of an FL Studio project (`.flp`): version, tempo, channel count.
//!
//! A project is a header followed by a long list of events. The event number decides how much
//! data follows, so events we do not know (from future versions) can simply be skipped.

use crate::ScanError;
use crate::bytes::{u16_at, u32_at};
use mixerlink_proto::Text;
use std::fs::File;
use std::io::{BufReader, ErrorKind, Read, Seek};
use std::path::Path;

pub const MAX_FLP_BYTES: u64 = 250 * 1024 * 1024;
const MAX_EVENTS: u32 = 2_000_000;
const EVENT_TEMPO: u8 = 156;
const EVENT_VERSION: u8 = 199;
const MAX_VERSION_BYTES: u32 = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlpInfo {
    /// Version of FL Studio that saved the file, e.g. `24.1.2.4394`.
    pub fl_version: Option<Text<32>>,
    /// Thousandths of a beat per minute: 128000 is 128 BPM.
    pub tempo_milli_bpm: Option<u32>,
    pub channels: u16,
    /// Time resolution: ticks per quarter note.
    pub ppq: u16,
}

impl FlpInfo {
    #[must_use]
    pub fn tempo_bpm(&self) -> Option<f64> {
        self.tempo_milli_bpm.map(|t| f64::from(t) / 1000.0)
    }
}

pub fn read_info(path: &Path) -> Result<FlpInfo, ScanError> {
    let file = File::open(path)?;
    if file.metadata()?.len() > MAX_FLP_BYTES {
        return Err(ScanError::TooLarge {
            max_mb: MAX_FLP_BYTES / (1024 * 1024),
        });
    }
    read_from(BufReader::new(file))
}

/// Same as [`read_info`] for any source. A file that ends too early gives what was found.
pub fn read_from<R: Read + Seek>(source: R) -> Result<FlpInfo, ScanError> {
    let mut reader = BufReader::new(source);
    let header = read_header(&mut reader)?;
    let mut info = FlpInfo {
        fl_version: None,
        tempo_milli_bpm: None,
        channels: header.channels,
        ppq: header.ppq,
    };
    match read_events(&mut reader, header.data_bytes, &mut info) {
        Err(e) if e.kind() != ErrorKind::UnexpectedEof => Err(e.into()),
        _ => Ok(info),
    }
}

struct Header {
    channels: u16,
    ppq: u16,
    data_bytes: u64,
}

fn read_header(reader: &mut (impl Read + Seek)) -> Result<Header, ScanError> {
    let mut chunk = [0u8; 14];
    read_or(reader, &mut chunk)?;
    let length = u32_at(&chunk, 4).unwrap_or(0);
    let is_header = chunk.starts_with(b"FLhd") && (6..=1024).contains(&length);
    let (Some(channels), Some(ppq), true) = (u16_at(&chunk, 10), u16_at(&chunk, 12), is_header)
    else {
        return Err(ScanError::NotAnFlp);
    };
    reader.seek_relative(i64::from(length) - 6)?;
    let mut data = [0u8; 8];
    read_or(reader, &mut data)?;
    if !data.starts_with(b"FLdt") {
        return Err(ScanError::NotAnFlp);
    }
    Ok(Header {
        channels,
        ppq,
        data_bytes: u64::from(u32_at(&data, 4).unwrap_or(0)),
    })
}

/// A file that is too short for its header is "not a project", not a disk error.
fn read_or(reader: &mut impl Read, buffer: &mut [u8]) -> Result<(), ScanError> {
    reader.read_exact(buffer).map_err(|e| match e.kind() {
        ErrorKind::UnexpectedEof => ScanError::NotAnFlp,
        _ => e.into(),
    })
}

fn read_byte(reader: &mut impl Read) -> std::io::Result<u8> {
    let mut byte = [0u8];
    reader.read_exact(&mut byte)?;
    let [byte] = byte;
    Ok(byte)
}

/// Lengths are stored 7 bits at a time; the top bit says "more follows".
fn read_length(reader: &mut impl Read) -> std::io::Result<u32> {
    let mut length = 0u32;
    for shift in [0, 7, 14, 21, 28] {
        let byte = read_byte(reader)?;
        length |= u32::from(byte & 0x7F) << shift;
        if byte & 0x80 == 0 {
            return Ok(length);
        }
    }
    // Five bytes and still not finished: damaged, treat it like the end of the file.
    Err(ErrorKind::UnexpectedEof.into())
}

fn read_events(
    reader: &mut (impl Read + Seek),
    data_bytes: u64,
    info: &mut FlpInfo,
) -> std::io::Result<()> {
    let start = reader.stream_position()?;
    let end = start.saturating_add(data_bytes);
    let mut position = start;
    for _ in 0..MAX_EVENTS {
        let both_found = info.fl_version.is_some() && info.tempo_milli_bpm.is_some();
        if both_found || position >= end {
            return Ok(());
        }
        let id = read_byte(reader)?;
        position = position.saturating_add(1);
        let size = match id {
            0..=63 => 1,
            64..=127 => 2,
            128..=191 => 4,
            192..=255 => {
                let length = read_length(reader)?;
                position = reader.stream_position()?;
                length
            }
        };
        position = position.saturating_add(u64::from(size));
        match id {
            EVENT_TEMPO => {
                let mut value = [0u8; 4];
                reader.read_exact(&mut value)?;
                info.tempo_milli_bpm = Some(u32::from_le_bytes(value));
            }
            EVENT_VERSION if size <= MAX_VERSION_BYTES => {
                let mut text = Vec::new();
                reader
                    .by_ref()
                    .take(u64::from(size))
                    .read_to_end(&mut text)?;
                let text = String::from_utf8_lossy(&text);
                info.fl_version = Some(Text::clean(&text)).filter(|t| !t.is_empty());
            }
            _ => reader.seek_relative(i64::from(size))?,
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use std::io::Cursor;

    fn project(events: &[u8]) -> Vec<u8> {
        let mut out = b"FLhd\x06\0\0\0\0\0\x07\0\x60\0FLdt".to_vec();
        out.extend(u32::try_from(events.len()).unwrap().to_le_bytes());
        out.extend(events);
        out
    }

    fn sample_events() -> Vec<u8> {
        let mut events = vec![9, 1, 66, 1, 2]; // one byte event, two byte event
        events.extend([255, 0x80, 0x02]); // unknown future event with 256 bytes
        events.extend([199; 256]);
        events.extend(b"\xC7\x0C24.1.2.4394\0");
        events.extend([156, 0x00, 0xF4, 0x01, 0x00]); // 128000
        events
    }

    #[test]
    fn finds_version_and_tempo() {
        let info = read_from(Cursor::new(project(&sample_events()))).unwrap();
        assert_eq!(info.fl_version.as_deref(), Some("24.1.2.4394"));
        assert_eq!(info.tempo_bpm(), Some(128.0));
        assert_eq!((info.channels, info.ppq), (7, 96));
    }

    #[test]
    fn a_cut_off_project_gives_what_is_there() {
        let mut data = project(&sample_events());
        data.truncate(data.len() - 2);
        let info = read_from(Cursor::new(data)).unwrap();
        assert_eq!(info.fl_version.as_deref(), Some("24.1.2.4394"));
        assert_eq!(info.tempo_milli_bpm, None);
    }

    #[test]
    fn other_files_are_refused() {
        for bad in [
            b"".as_slice(),
            b"FLhd",
            b"PK\x03\x04 zip file, not a project.....",
        ] {
            assert!(matches!(
                read_from(Cursor::new(bad)),
                Err(ScanError::NotAnFlp)
            ));
        }
    }

    #[test]
    fn huge_files_are_refused_without_reading() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("big.flp");
        // Only sets the size; no data is written.
        File::create(&path)
            .unwrap()
            .set_len(MAX_FLP_BYTES + 1)
            .unwrap();
        assert!(matches!(
            read_info(&path),
            Err(ScanError::TooLarge { max_mb: 250 })
        ));
    }

    proptest! {
        #[test]
        fn never_panics(events in prop::collection::vec(any::<u8>(), 0..400), flip in any::<(usize, u8)>()) {
            let _ = read_from(Cursor::new(&events));
            let mut data = project(&events);
            let _ = read_from(Cursor::new(&data));
            let at = flip.0 % data.len();
            data[at] = flip.1;
            let _ = read_from(Cursor::new(&data));
        }
    }
}
