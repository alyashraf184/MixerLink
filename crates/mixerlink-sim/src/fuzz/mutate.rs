//! Damages valid input in the ways that most often break decoders.

use crate::rng::Rng;

/// No input grows beyond this, or the big ones would eat all the time.
const MAX_INPUT: usize = 256 * 1024;

/// Pieces that random damage would hardly ever produce.
const TOKENS: [&[u8]; 28] = [
    b"..",
    b"../",
    b"..\\",
    b"\\\\?\\",
    b"C:",
    b"CON",
    b"nul.wav",
    b".wav",
    b".flp",
    b":",
    b"\0",
    b"\r\n",
    b"|",
    b"=",
    b"\"",
    b"{",
    b"]",
    b"//",
    b"/*",
    b"\xEF\xBB\xBF",
    b"\xE2\x80\xAE",
    b"\xCC\x81",
    b"\xC4\xB0",
    b"\xFF\xFF\xFF\xFF\x0F",
    b"\xFF\xFF\xFF\xFF\xFF\xFF\xFF\xFF\xFF\x01",
    b"\x80\x80\x80\x80\x00",
    b"99999999999999999999",
    b"Zaphod",
];
const BYTES: [u8; 8] = [0, 1, 0x7F, 0x80, 0xFF, 0xF0, 0xF7, b' '];
const NUMBERS: [u32; 10] = [
    0,
    1,
    0x7F,
    0x80,
    0xFFFF,
    0x1_0000,
    0x7FFF_FFFF,
    0x8000_0000,
    0xFFFF_FFFE,
    0xFFFF_FFFF,
];

/// Input `number` for one target. The same arguments always give the same bytes.
pub(super) fn input(seeds: &[Vec<u8>], seed: u64, number: u64) -> Vec<u8> {
    let mut rng = Rng::fork(seed, number);
    // First all valid messages as they are.
    if let Some(valid) = usize::try_from(number).ok().and_then(|i| seeds.get(i)) {
        return valid.clone();
    }
    if rng.chance(20) {
        let len = rng.index(300);
        return (0..len).map(|_| rng.byte()).collect();
    }
    let mut data = rng.pick(seeds).cloned().unwrap_or_default();
    for _ in 0..rng.between(1, 6) {
        damage(&mut data, seeds, &mut rng);
    }
    data.truncate(MAX_INPUT);
    data
}

fn damage(data: &mut Vec<u8>, seeds: &[Vec<u8>], rng: &mut Rng) {
    let at = rng.index(data.len() + 1);
    // Mostly short pieces, sometimes up to everything.
    let reach = if rng.chance(900) { 16 } else { data.len() + 1 };
    let end = (at + rng.index(reach)).min(data.len());
    match rng.below(11) {
        0 | 1 => {
            if let Some(byte) = data.get_mut(at) {
                *byte ^= 1 << rng.below(8);
            }
        }
        2 => {
            if let (Some(byte), Some(new)) = (data.get_mut(at), rng.pick(&BYTES)) {
                *byte = *new;
            }
        }
        3 => {
            if let Some(byte) = data.get_mut(at) {
                *byte = rng.byte();
            }
        }
        4 => {
            data.drain(at..end);
        }
        5 => {
            let piece = data.get(at..end).unwrap_or_default().to_vec();
            data.splice(at..at, piece);
        }
        6 => {
            let token = rng.pick(&TOKENS).copied().unwrap_or_default();
            data.splice(at..at, token.iter().copied());
        }
        7 => {
            let token = rng.pick(&TOKENS).copied().unwrap_or_default();
            overwrite(data, at, token);
        }
        8 => {
            let number = rng.pick(&NUMBERS).copied().unwrap_or_default();
            let width = if rng.chance(500) { 2 } else { 4 };
            overwrite(
                data,
                at,
                number.to_le_bytes().get(..width).unwrap_or_default(),
            );
        }
        9 => data.truncate(at),
        _ => {
            // The start of this input and the end of another one.
            let other = rng.pick(seeds).map_or(&[][..], Vec::as_slice);
            let from = rng.index(other.len() + 1);
            data.truncate(at);
            data.extend(other.get(from..).unwrap_or_default());
        }
    }
}

fn overwrite(data: &mut [u8], at: usize, new: &[u8]) {
    for (byte, new) in data.iter_mut().skip(at).zip(new) {
        *byte = *new;
    }
}
