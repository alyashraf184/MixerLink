//! Does the content look like the file extension says?

use mixerlink_proto::ContentHash;

/// How many bytes [`matches_extension`] needs to see.
pub const HEAD: usize = 12;

/// `ext` must be lowercase. Only the first [`HEAD`] bytes are looked at; this stops a
/// renamed program, but does not prove that a file is harmless.
pub fn matches_extension(ext: &str, head: &[u8]) -> bool {
    let tag = |at: usize, options: &[&[u8; 4]]| {
        head.get(at..at + 4)
            .is_some_and(|found| options.iter().any(|o| found == o.as_slice()))
    };
    match ext {
        "flp" => tag(0, &[b"FLhd"]),
        "wav" => tag(0, &[b"RIFF", b"RF64"]) && tag(8, &[b"WAVE"]),
        "flac" => tag(0, &[b"fLaC"]),
        "ogg" => tag(0, &[b"OggS"]),
        "aif" | "aiff" => tag(0, &[b"FORM"]) && tag(8, &[b"AIFF", b"AIFC"]),
        "mp3" => head.starts_with(b"ID3") || is_mpeg_audio(head),
        _ => false,
    }
}

/// An MPEG audio frame starts with 11 set bits; some of the following values are reserved.
fn is_mpeg_audio(head: &[u8]) -> bool {
    let &[a, b, c, ..] = head else { return false };
    let version = (b >> 3) & 0b11;
    let layer = (b >> 1) & 0b11;
    let bitrate = c >> 4;
    let sample_rate = (c >> 2) & 0b11;
    a == 0xFF
        && b & 0xE0 == 0xE0
        && version != 0b01
        && layer != 0
        && bitrate != 0xF
        && sample_rate != 0b11
}

pub fn hash(data: &[u8]) -> ContentHash {
    ContentHash(*blake3::hash(data).as_bytes())
}
