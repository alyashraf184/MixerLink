//! Builds small but valid Windows program files, so no real plugin has to be in the repo.
#![allow(dead_code)] // Each test file uses a different part.

const SECTION_RVA: u32 = 0x1000;
const SECTION_FILE_OFFSET: u32 = 0x400;

pub struct FakePe {
    pub is_64_bit: bool,
    pub exports: Vec<&'static str>,
    pub version: Option<[u16; 4]>,
    pub strings: Vec<(&'static str, String)>,
}

impl Default for FakePe {
    fn default() -> Self {
        Self {
            is_64_bit: true,
            exports: Vec::new(),
            version: None,
            strings: Vec::new(),
        }
    }
}

fn put32(out: &mut Vec<u8>, value: u32) {
    out.extend(value.to_le_bytes());
}
fn put16(out: &mut Vec<u8>, value: u16) {
    out.extend(value.to_le_bytes());
}
fn pad4(out: &mut Vec<u8>) {
    while !out.len().is_multiple_of(4) {
        out.push(0);
    }
}
fn len32(data: &[u8]) -> u32 {
    data.len().try_into().unwrap()
}

/// One node of the version details: length, value length, type, name, value, children.
fn node(key: &str, value: &[u8], text: bool, children: &[Vec<u8>]) -> Vec<u8> {
    let mut out = vec![0, 0];
    let value_length = if text { value.len() / 2 } else { value.len() };
    put16(&mut out, value_length.try_into().unwrap());
    put16(&mut out, text.into());
    for unit in key.encode_utf16().chain([0]) {
        put16(&mut out, unit);
    }
    pad4(&mut out);
    out.extend(value);
    for child in children {
        pad4(&mut out);
        out.extend(child);
    }
    let length: u16 = out.len().try_into().unwrap();
    out[..2].copy_from_slice(&length.to_le_bytes());
    out
}

impl FakePe {
    pub fn plugin(version: [u16; 4], company: &str) -> Self {
        Self {
            exports: vec!["VSTPluginMain"],
            version: Some(version),
            strings: vec![("CompanyName", company.to_owned())],
            ..Self::default()
        }
    }

    fn version_resource(&self) -> Vec<u8> {
        let mut fixed = Vec::new();
        if let Some([a, b, c, d]) = self.version {
            put32(&mut fixed, 0xFEEF_04BD);
            put32(&mut fixed, 0x0001_0000);
            put32(&mut fixed, u32::from(a) << 16 | u32::from(b));
            put32(&mut fixed, u32::from(c) << 16 | u32::from(d));
            fixed.resize(52, 0);
        }
        let strings: Vec<Vec<u8>> = self
            .strings
            .iter()
            .map(|(key, value)| {
                let wide: Vec<u8> = value
                    .encode_utf16()
                    .chain([0])
                    .flat_map(u16::to_le_bytes)
                    .collect();
                node(key, &wide, true, &[])
            })
            .collect();
        let table = node("040904b0", &[], true, &strings);
        let file_info = node("StringFileInfo", &[], true, &[table]);
        node("VS_VERSION_INFO", &fixed, false, &[file_info])
    }

    pub fn build(&self) -> Vec<u8> {
        let mut section = Vec::new();
        // --- exports: header, table of name addresses, names ---
        let mut names = self.exports.clone();
        names.sort_unstable();
        let table_at = 40;
        let mut name_rva = SECTION_RVA + table_at + 4 * u32::try_from(names.len()).unwrap();
        section.resize(40, 0);
        section[24..28].copy_from_slice(&u32::try_from(names.len()).unwrap().to_le_bytes());
        section[32..36].copy_from_slice(&(SECTION_RVA + table_at).to_le_bytes());
        for name in &names {
            put32(&mut section, name_rva);
            name_rva += u32::try_from(name.len()).unwrap() + 1;
        }
        for name in &names {
            section.extend(name.as_bytes());
            section.push(0);
        }
        pad4(&mut section);
        let export_size = len32(&section);

        // --- resources: three folder levels, one data entry, the data ---
        let resource_rva = SECTION_RVA + len32(&section);
        let version = self.version_resource();
        for (id, target) in [(16u32, 0x8000_0018u32), (1, 0x8000_0030), (0x409, 0x48)] {
            section.extend([0; 12]);
            put16(&mut section, 0);
            put16(&mut section, 1);
            put32(&mut section, id);
            put32(&mut section, target);
        }
        put32(&mut section, resource_rva + 0x58);
        put32(&mut section, len32(&version));
        section.extend([0; 8]);
        section.extend(&version);
        let resource_size = SECTION_RVA + len32(&section) - resource_rva;
        section.resize(section.len().next_multiple_of(0x200), 0);

        // --- headers ---
        let mut out = b"MZ".to_vec();
        out.resize(60, 0);
        put32(&mut out, 0x80);
        out.resize(0x80, 0);
        out.extend(b"PE\0\0");
        put16(&mut out, if self.is_64_bit { 0x8664 } else { 0x14C });
        put16(&mut out, 1);
        out.extend([0; 12]);
        let (table_at, magic) = if self.is_64_bit {
            (112, 0x20b)
        } else {
            (96, 0x10b)
        };
        put16(&mut out, table_at + 16 * 8);
        put16(&mut out, 0x2022);
        let optional = out.len();
        put16(&mut out, magic);
        out.resize(optional + usize::from(table_at) - 4, 0);
        put32(&mut out, 16);
        if self.exports.is_empty() {
            out.extend([0; 8]);
        } else {
            put32(&mut out, SECTION_RVA);
            put32(&mut out, export_size);
        }
        out.extend([0; 8]);
        put32(&mut out, resource_rva);
        put32(&mut out, resource_size);
        out.resize(optional + usize::from(table_at) + 16 * 8, 0);
        out.extend(b".rdata\0\0");
        for value in [
            len32(&section),
            SECTION_RVA,
            len32(&section),
            SECTION_FILE_OFFSET,
            0,
            0,
            0,
            0x4000_0040,
        ] {
            put32(&mut out, value);
        }
        out.resize(usize::try_from(SECTION_FILE_OFFSET).unwrap(), 0);
        out.extend(section);
        out
    }
}
