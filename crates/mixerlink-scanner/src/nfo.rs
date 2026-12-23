//! Reads the small `.nfo` text files of FL Studio's own plugin database.
//!
//! FL Studio has already run each plugin once, so these files know the real name, vendor and
//! class id, even for VST2 plugins, which carry none of that in their file. They are only used
//! to add details to a plugin that was found on disk. The paths written in them are never
//! opened: a crafted file could otherwise make us contact another computer.

use crate::moduleinfo::clean_class_id;
use std::collections::BTreeMap;

/// Files larger than this are ignored.
pub const MAX_NFO_BYTES: u64 = 256 * 1024;
const MAX_FILES: usize = 64;

/// What FL Studio knows about one plugin file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NfoEntry {
    pub path: String,
    pub name: Option<String>,
    pub vendor: Option<String>,
    pub class_id: Option<String>,
}

/// Parses lines such as `ps_file_vendorname_0=Xfer Records`; the number says which file is meant.
#[must_use]
pub fn parse(data: &[u8]) -> Vec<NfoEntry> {
    let text = String::from_utf8_lossy(data);
    let mut files: BTreeMap<u16, NfoEntry> = BTreeMap::new();
    for line in text.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let Some((field, index)) = key
            .trim()
            .strip_prefix("ps_file_")
            .and_then(|rest| rest.rsplit_once('_'))
        else {
            continue;
        };
        let (Ok(index), value) = (index.parse::<u16>(), value.trim()) else {
            continue;
        };
        if value.is_empty() || (files.len() >= MAX_FILES && !files.contains_key(&index)) {
            continue;
        }
        let entry = files.entry(index).or_default();
        match field {
            "filename" => value.clone_into(&mut entry.path),
            "name" => entry.name = Some(value.to_owned()),
            "vendorname" => entry.vendor = Some(value.to_owned()),
            "guid" => entry.class_id = clean_class_id(value),
            _ => {}
        }
    }
    files
        .into_values()
        .filter(|entry| !entry.path.is_empty())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn reads_every_file_of_a_plugin() {
        let entries = parse(include_bytes!(
            "../../../tests/fixtures/plugin_database.nfo"
        ));
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].path, r"C:\Plugins\TestSynth_x64.dll");
        assert_eq!(entries[0].name.as_deref(), Some("Test Synth"));
        assert_eq!(entries[0].vendor.as_deref(), Some("Example Audio"));
        assert_eq!(
            entries[0].class_id.as_deref(),
            Some("0123456789ABCDEF0123456789ABCDEF")
        );
        assert_eq!(entries[1].class_id, None);
    }

    #[test]
    fn number_of_files_is_limited() {
        let text: String = (0..1000)
            .map(|i| format!("ps_file_filename_{i}=C:\\{i}.dll\n"))
            .collect();
        assert_eq!(parse(text.as_bytes()).len(), MAX_FILES);
    }

    proptest! {
        #[test]
        fn never_panics(data in prop::collection::vec(any::<u8>(), 0..200), text in "(ps_file_(name|guid|filename)_[0-9]{0,6}=?.{0,9}\n){0,9}") {
            let _ = parse(&data);
            let _ = parse(text.as_bytes());
        }
    }
}
