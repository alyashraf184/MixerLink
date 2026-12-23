//! Reading little-endian numbers from untrusted bytes without ever panicking.

pub(crate) fn u16_at(data: &[u8], offset: usize) -> Option<u16> {
    let bytes = data.get(offset..offset.checked_add(2)?)?;
    Some(u16::from_le_bytes(bytes.try_into().ok()?))
}

pub(crate) fn u32_at(data: &[u8], offset: usize) -> Option<u32> {
    let bytes = data.get(offset..offset.checked_add(4)?)?;
    Some(u32::from_le_bytes(bytes.try_into().ok()?))
}

/// Reads a whole small file, or nothing when it is larger than `max` bytes.
pub(crate) fn read_small_file(path: &std::path::Path, max: u64) -> Option<Vec<u8>> {
    use std::io::Read;
    let mut data = Vec::new();
    let file = std::fs::File::open(path).ok()?;
    // Read one byte more than allowed instead of trusting the reported size.
    let read = file.take(max.checked_add(1)?).read_to_end(&mut data).ok()?;
    (u64::try_from(read).ok()? <= max).then_some(data)
}
