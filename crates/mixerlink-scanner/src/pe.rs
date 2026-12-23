//! A tiny reader for Windows program files (`.dll`, `.exe`, `.vst3`, `.clap`), a format
//! called PE.
//!
//! Plugins can be hundreds of megabytes, so this jumps straight to the few hundred bytes
//! that matter: the CPU type, one exported function name, and the version details. Files
//! are untrusted: each read is bounds-checked, and a budget on the number of reads and
//! bytes guarantees that a crafted file cannot keep us busy.

use crate::bytes::{u16_at, u32_at};
use std::io::{Read, Seek, SeekFrom};

const MAX_READS: u32 = 512;
const MAX_TOTAL_BYTES: usize = 4 * 1024 * 1024;
const MAX_SECTIONS: u16 = 96;
const MAX_OPTIONAL_HEADER: u16 = 1024;
const MAX_RESOURCE_ENTRIES: usize = 4096;
const MAX_VERSION_BYTES: u32 = 64 * 1024;
const MAX_VERSION_STRINGS: usize = 256;
const MAX_STRING_CHARS: usize = 256;
const RT_VERSION: u32 = 16;
const SUBDIRECTORY: u32 = 0x8000_0000;

#[derive(Debug, thiserror::Error)]
pub enum PeError {
    #[error("not a Windows program file")]
    NotPe,
    #[error("the program file is damaged")]
    Damaged,
    #[error("the program file could not be read: {0}")]
    Io(#[from] std::io::Error),
}

/// The version details that Explorer shows under Properties > Details.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VersionInfo {
    /// Four dotted numbers. `None` when the file only has zeros.
    pub file_version: Option<String>,
    pub company: Option<String>,
    pub product: Option<String>,
}

#[derive(Debug, Clone, Copy)]
struct Section {
    virtual_address: u32,
    raw_offset: u32,
    raw_size: u32,
}

#[derive(Debug, Clone, Copy)]
struct Directory {
    rva: u32,
    size: u32,
}

#[derive(Debug)]
struct Source<R> {
    inner: R,
    reads_left: u32,
    bytes_left: usize,
}

impl<R: Read + Seek> Source<R> {
    /// Reads up to `max` bytes; fewer only at the end of the file.
    fn read_up_to(&mut self, offset: u64, max: usize) -> Result<Vec<u8>, PeError> {
        self.reads_left = self.reads_left.checked_sub(1).ok_or(PeError::Damaged)?;
        self.bytes_left = self.bytes_left.checked_sub(max).ok_or(PeError::Damaged)?;
        self.inner.seek(SeekFrom::Start(offset))?;
        let limit = u64::try_from(max).map_err(|_| PeError::Damaged)?;
        let mut out = Vec::new();
        self.inner.by_ref().take(limit).read_to_end(&mut out)?;
        Ok(out)
    }

    fn read_exact_at(&mut self, offset: u64, len: usize) -> Result<Vec<u8>, PeError> {
        let out = self.read_up_to(offset, len)?;
        if out.len() == len {
            Ok(out)
        } else {
            Err(PeError::Damaged)
        }
    }
}

/// An opened program file whose headers have been checked.
#[derive(Debug)]
pub struct PeFile<R> {
    source: Source<R>,
    machine: u16,
    sections: Vec<Section>,
    exports: Option<Directory>,
    resources: Option<Directory>,
}

impl<R: Read + Seek> PeFile<R> {
    pub fn open(inner: R) -> Result<Self, PeError> {
        let mut source = Source {
            inner,
            reads_left: MAX_READS,
            bytes_left: MAX_TOTAL_BYTES,
        };
        let dos = source.read_up_to(0, 64)?;
        if dos.get(..2) != Some(b"MZ".as_slice()) {
            return Err(PeError::NotPe);
        }
        let nt_offset = u64::from(u32_at(&dos, 60).ok_or(PeError::NotPe)?);
        // Signature (4 bytes) and file header (20 bytes).
        let nt = source.read_up_to(nt_offset, 24)?;
        if nt.get(..4) != Some(b"PE\0\0".as_slice()) {
            return Err(PeError::NotPe);
        }
        let field = |offset| u16_at(&nt, offset).ok_or(PeError::Damaged);
        let (machine, section_count, optional_size) = (field(4)?, field(6)?, field(20)?);
        if section_count > MAX_SECTIONS || optional_size > MAX_OPTIONAL_HEADER {
            return Err(PeError::Damaged);
        }

        let optional_offset = nt_offset.saturating_add(24);
        let optional = source.read_exact_at(optional_offset, usize::from(optional_size))?;
        // 32-bit and 64-bit files keep the table of directories at different places.
        let (count_at, table_at) = match u16_at(&optional, 0) {
            Some(0x10b) => (92, 96),
            Some(0x20b) => (108, 112),
            _ => return Err(PeError::Damaged),
        };
        let directory_count = u32_at(&optional, count_at).unwrap_or(0);
        let directory = |index: u8| {
            if u32::from(index) >= directory_count {
                return None;
            }
            let at = table_at + usize::from(index) * 8;
            let rva = u32_at(&optional, at)?;
            let size = u32_at(&optional, at + 4)?;
            (rva != 0 && size != 0).then_some(Directory { rva, size })
        };
        let (exports, resources) = (directory(0), directory(2));

        let table_offset = optional_offset.saturating_add(u64::from(optional_size));
        let table = source.read_exact_at(table_offset, usize::from(section_count) * 40)?;
        let sections = table
            .as_chunks::<40>()
            .0
            .iter()
            .filter_map(|s| {
                Some(Section {
                    virtual_address: u32_at(s, 12)?,
                    raw_size: u32_at(s, 16)?,
                    raw_offset: u32_at(s, 20)?,
                })
            })
            .collect();
        Ok(Self {
            source,
            machine,
            sections,
            exports,
            resources,
        })
    }

    /// `None` for CPU types that FL Studio does not run on.
    #[must_use]
    pub fn is_64_bit(&self) -> Option<bool> {
        match self.machine {
            0x8664 | 0xAA64 => Some(true),
            0x014C => Some(false),
            _ => None,
        }
    }

    /// Translates an address "as loaded in memory" to a position in the file.
    fn file_offset(&self, rva: u32) -> Result<u64, PeError> {
        self.sections
            .iter()
            .find_map(|s| {
                let inside = rva.checked_sub(s.virtual_address)?;
                (inside < s.raw_size).then(|| u64::from(s.raw_offset) + u64::from(inside))
            })
            .ok_or(PeError::Damaged)
    }

    /// Whether the file offers a function called `wanted` to other programs.
    ///
    /// Windows needs the names sorted to find them itself, so a binary search is enough.
    pub fn has_export(&mut self, wanted: &str) -> Result<bool, PeError> {
        let Some(exports) = self.exports else {
            return Ok(false);
        };
        let header_offset = self.file_offset(exports.rva)?;
        let header = self.source.read_exact_at(header_offset, 40)?;
        let mut low = 0u32;
        let mut high = u32_at(&header, 24).ok_or(PeError::Damaged)?;
        let names_rva = u32_at(&header, 32).ok_or(PeError::Damaged)?;
        while low < high {
            let middle = low + (high - low) / 2;
            let pointer_rva = middle
                .checked_mul(4)
                .and_then(|step| names_rva.checked_add(step))
                .ok_or(PeError::Damaged)?;
            let pointer_offset = self.file_offset(pointer_rva)?;
            let pointer = self.source.read_exact_at(pointer_offset, 4)?;
            let name_rva = u32_at(&pointer, 0).ok_or(PeError::Damaged)?;
            let name_offset = self.file_offset(name_rva)?;
            let raw = self.source.read_up_to(name_offset, wanted.len() + 1)?;
            let name = raw.split(|b| *b == 0).next().unwrap_or_default();
            match name.cmp(wanted.as_bytes()) {
                std::cmp::Ordering::Equal => return Ok(true),
                std::cmp::Ordering::Less => low = middle + 1,
                std::cmp::Ordering::Greater => high = middle,
            }
        }
        Ok(false)
    }

    /// Reads the version details; empty when the file has none.
    pub fn version_info(&mut self) -> Result<VersionInfo, PeError> {
        let Some(resources) = self.resources else {
            return Ok(VersionInfo::default());
        };
        // The tree always has three levels (type, name, language), so there is no loop to fear.
        let Some(names) = self.resource_entry(resources, 0, Some(RT_VERSION))? else {
            return Ok(VersionInfo::default());
        };
        let Some(languages) = self.resource_entry(resources, names, None)? else {
            return Ok(VersionInfo::default());
        };
        let Some(leaf) = self.resource_entry(resources, languages, None)? else {
            return Ok(VersionInfo::default());
        };
        let leaf_rva = resources.rva.checked_add(leaf).ok_or(PeError::Damaged)?;
        let leaf_offset = self.file_offset(leaf_rva)?;
        let entry = self.source.read_exact_at(leaf_offset, 8)?;
        let data_rva = u32_at(&entry, 0).ok_or(PeError::Damaged)?;
        let size = u32_at(&entry, 4)
            .ok_or(PeError::Damaged)?
            .min(MAX_VERSION_BYTES);
        let data_offset = self.file_offset(data_rva)?;
        let size = usize::try_from(size).map_err(|_| PeError::Damaged)?;
        let data = self.source.read_up_to(data_offset, size)?;
        Ok(parse_version_info(&data))
    }

    /// Finds entry `id` (or simply the first one) in one level of the resource tree and
    /// returns the position it points to, relative to the start of the tree.
    fn resource_entry(
        &mut self,
        resources: Directory,
        position: u32,
        id: Option<u32>,
    ) -> Result<Option<u32>, PeError> {
        let position = position & !SUBDIRECTORY;
        if position >= resources.size {
            return Err(PeError::Damaged);
        }
        let rva = resources
            .rva
            .checked_add(position)
            .ok_or(PeError::Damaged)?;
        let offset = self.file_offset(rva)?;
        let header = self.source.read_exact_at(offset, 16)?;
        let count = usize::from(u16_at(&header, 12).unwrap_or(0))
            + usize::from(u16_at(&header, 14).unwrap_or(0));
        let entries = self
            .source
            .read_up_to(offset + 16, count.min(MAX_RESOURCE_ENTRIES) * 8)?;
        Ok(entries
            .as_chunks::<8>()
            .0
            .iter()
            .find(|e| id.is_none() || u32_at(e.as_slice(), 0) == id)
            .and_then(|e| u32_at(e.as_slice(), 4)))
    }
}

/// One node of the nested "version info" format: a name, a value and child nodes.
struct Block<'a> {
    key: String,
    value: &'a [u8],
    children: &'a [u8],
}

fn align4(n: usize) -> usize {
    n.saturating_add(3) & !3
}

/// UTF-16 text up to the first zero, limited in length.
fn wide_text(data: &[u8]) -> String {
    let units = data
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u16::from_le_bytes(*pair))
        .take_while(|unit| *unit != 0)
        .take(MAX_STRING_CHARS);
    char::decode_utf16(units)
        .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect()
}

/// Splits `data` into sibling nodes.
fn blocks(mut data: &[u8]) -> impl Iterator<Item = Block<'_>> {
    std::iter::from_fn(move || {
        let length = usize::from(u16_at(data, 0)?);
        let value_length = usize::from(u16_at(data, 2)?);
        let is_text = u16_at(data, 4)? == 1;
        // `get` fails for lengths below 6, so every step moves forward.
        let body = data.get(..length)?;
        let key_bytes = body.get(6..)?;
        let key_units = key_bytes
            .as_chunks::<2>()
            .0
            .iter()
            .take_while(|pair| **pair != [0, 0])
            .count();
        let value_start = align4(6 + (key_units + 1) * 2);
        let rest = body.get(value_start..).unwrap_or_default();
        // Text values are counted in 2-byte units, but some tools write bytes. Text ends at
        // a zero anyway, so hand over everything that is left.
        let (value, children) = if is_text && value_length > 0 {
            (rest, [].as_slice())
        } else {
            (
                rest.get(..value_length).unwrap_or(rest),
                rest.get(align4(value_length)..).unwrap_or_default(),
            )
        };
        let block = Block {
            key: wide_text(key_bytes),
            value,
            children,
        };
        data = data.get(align4(length)..).unwrap_or_default();
        Some(block)
    })
}

fn parse_version_info(data: &[u8]) -> VersionInfo {
    let mut info = VersionInfo::default();
    let Some(root) = blocks(data).next().filter(|b| b.key == "VS_VERSION_INFO") else {
        return info;
    };
    if u32_at(root.value, 0) == Some(0xFEEF_04BD)
        && let (Some(high), Some(low)) = (u32_at(root.value, 8), u32_at(root.value, 12))
        && (high, low) != (0, 0)
    {
        let (a, b, c, d) = (high >> 16, high & 0xFFFF, low >> 16, low & 0xFFFF);
        info.file_version = Some(format!("{a}.{b}.{c}.{d}"));
    }
    let strings = blocks(root.children)
        .filter(|b| b.key == "StringFileInfo")
        .flat_map(|b| blocks(b.children))
        .flat_map(|table| blocks(table.children))
        .take(MAX_VERSION_STRINGS);
    let mut text_version = None;
    for string in strings {
        let slot = match string.key.as_str() {
            "CompanyName" => &mut info.company,
            "ProductName" => &mut info.product,
            "FileVersion" => &mut text_version,
            _ => continue,
        };
        let text = wide_text(string.value).trim().to_owned();
        if slot.is_none() && !text.is_empty() {
            *slot = Some(text);
        }
    }
    if info.file_version.is_none() {
        // Some files fill in only the text. Accept it when it is a real version number.
        info.file_version = text_version.filter(|v| {
            v.chars().all(|c| c.is_ascii_digit() || c == '.')
                && v.chars().any(|c| ('1'..='9').contains(&c))
        });
    }
    info
}
