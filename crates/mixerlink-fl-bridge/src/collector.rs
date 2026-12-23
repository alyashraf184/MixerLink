//! Cuts a stream of MIDI bytes into complete SysEx frames.
//!
//! Drivers may deliver one SysEx message in several pieces, or several in one piece.

use mixerlink_proto::limits::SYSEX_MAX_FRAME;

#[derive(Debug, Default)]
pub(crate) struct Collector {
    /// Empty, or an unfinished frame that starts with `F0`.
    partial: Vec<u8>,
}

impl Collector {
    /// Calls `emit` for every complete frame. Anything that is not SysEx is ignored.
    pub(crate) fn feed(&mut self, bytes: &[u8], mut emit: impl FnMut(Vec<u8>)) {
        for &byte in bytes {
            match byte {
                0xF0 => self.partial = vec![byte],
                0xF7 if !self.partial.is_empty() => {
                    self.partial.push(byte);
                    emit(std::mem::take(&mut self.partial));
                }
                // Real-time messages may legally appear in the middle of a SysEx message.
                0xF8..=0xFF => {}
                0x80..=0xF7 => self.partial.clear(),
                // One byte is reserved for the closing F7.
                _ if self.partial.len() + 1 >= SYSEX_MAX_FRAME => self.partial.clear(),
                _ if !self.partial.is_empty() => self.partial.push(byte),
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mixerlink_proto::sysex::encode_message;
    use proptest::prelude::*;

    fn collect(pieces: &[&[u8]]) -> Vec<Vec<u8>> {
        let (mut c, mut out) = (Collector::default(), Vec::new());
        for p in pieces {
            c.feed(p, |f| out.push(f));
        }
        out
    }

    #[test]
    fn noise_between_frames_is_ignored() {
        let out = collect(&[&[
            0x90, 60, 100, 0xF0, 1, 0xFE, 2, 0xF7, 5, 0xF7, 0xF0, 0xF0, 3, 0xF7,
        ]]);
        assert_eq!(out, [vec![0xF0, 1, 2, 0xF7], vec![0xF0, 3, 0xF7]]);
    }

    #[test]
    fn a_frame_without_end_uses_bounded_memory() {
        let mut c = Collector::default();
        c.feed(&[0xF0], |_| ());
        c.feed(&vec![1; 100_000], |_| panic!("not a frame"));
        assert!(c.partial.len() < SYSEX_MAX_FRAME);
    }

    proptest! {
        #[test]
        fn frames_survive_any_split(raw in proptest::collection::vec(any::<u8>(), 0..600), size in 1usize..300) {
            let frames = encode_message(1, 2, &raw).unwrap();
            let joined = frames.concat();
            let pieces: Vec<&[u8]> = joined.chunks(size).collect();
            prop_assert_eq!(collect(&pieces), frames);
        }
    }
}
