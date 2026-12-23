//! Which file names a peer may suggest. Pure text rules; `mixerlink-assets`
//! adds the checks that need a real file system.

use crate::ProtoError;
use crate::limits::MAX_FILE_NAME;
use crate::text::is_forbidden_char;
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use unicode_normalization::is_nfc;

/// Audio formats that may be shared.
pub const SAMPLE_EXTENSIONS: [&str; 6] = ["wav", "flac", "ogg", "mp3", "aif", "aiff"];
/// FL Studio project files.
pub const PROJECT_EXTENSION: &str = "flp";

const MAX_DEPTH: usize = 8;
const MAX_TOTAL: usize = 200;

/// Checks one file or folder name against Windows' special cases.
pub fn check_component(name: &str) -> Result<(), ProtoError> {
    let bad = ProtoError::BadPath;
    if name.is_empty() {
        return Err(bad("empty name"));
    }
    if name.chars().count() > MAX_FILE_NAME || name.encode_utf16().count() > MAX_FILE_NAME {
        return Err(bad("name too long"));
    }
    if name == "." || name == ".." {
        return Err(bad("folder traversal"));
    }
    if name
        .chars()
        .any(|c| is_forbidden_char(c) || r#"<>:"/\|?*"#.contains(c))
    {
        return Err(bad("forbidden character"));
    }
    if name.ends_with('.') || name.ends_with(' ') || name.starts_with(' ') {
        return Err(bad("leading space or trailing dot/space"));
    }
    if !is_nfc(name) {
        return Err(bad("text is not normalised"));
    }
    // Windows treats `NUL`, `nul.txt` and `NUL .txt` alike as devices.
    let stem = name
        .split('.')
        .next()
        .unwrap_or(name)
        .trim_end()
        .to_uppercase();
    let numbered = |prefix: &str| {
        stem.strip_prefix(prefix).is_some_and(|rest| {
            let mut it = rest.chars();
            matches!(
                (it.next(), it.next()),
                (Some('0'..='9' | '¹' | '²' | '³'), None)
            )
        })
    };
    if matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$" | "CLOCK$"
    ) || numbered("COM")
        || numbered("LPT")
    {
        return Err(bad("reserved Windows device name"));
    }
    Ok(())
}

/// Lowercase extension after the last dot.
#[must_use]
pub fn extension(name: &str) -> Option<String> {
    let (stem, ext) = name.rsplit_once('.')?;
    if stem.is_empty() || ext.is_empty() {
        None
    } else {
        Some(ext.to_ascii_lowercase())
    }
}

/// A relative path such as `drums/kick.wav`, always with `/` separators, that
/// passed every rule above and ends in an allowed extension.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SafeRelPath(String);

impl SafeRelPath {
    pub fn parse(text: &str) -> Result<Self, ProtoError> {
        if text.len() > MAX_TOTAL * 4 || text.chars().count() > MAX_TOTAL {
            return Err(ProtoError::BadPath("path too long"));
        }
        let mut depth = 0usize;
        for part in text.split('/') {
            depth += 1;
            if depth > MAX_DEPTH {
                return Err(ProtoError::BadPath("too many folders"));
            }
            check_component(part)?;
        }
        let path = Self(text.to_owned());
        if path.is_project() || path.is_sample() {
            Ok(path)
        } else {
            Err(ProtoError::BadPath("file type not allowed"))
        }
    }
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
    #[must_use]
    pub fn file_name(&self) -> &str {
        self.0.rsplit('/').next().unwrap_or(&self.0)
    }
    pub fn components(&self) -> impl Iterator<Item = &str> {
        self.0.split('/')
    }
    #[must_use]
    pub fn is_project(&self) -> bool {
        extension(self.file_name()).as_deref() == Some(PROJECT_EXTENSION)
    }
    #[must_use]
    pub fn is_sample(&self) -> bool {
        extension(self.file_name()).is_some_and(|e| SAMPLE_EXTENSIONS.contains(&e.as_str()))
    }
}

impl core::fmt::Display for SafeRelPath {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(&self.0)
    }
}
impl Serialize for SafeRelPath {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.0)
    }
}
impl<'de> Deserialize<'de> for SafeRelPath {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        Self::parse(&s).map_err(de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn hostile_paths_are_refused() {
        for p in [
            "",
            "/",
            "..",
            "../a.wav",
            "a/../b.wav",
            "C:/a.wav",
            "C:a.wav",
            r"\\srv\s\a.wav",
            r"a\b.wav",
            "/abs.wav",
            "//srv/x.wav",
            "a//b.wav",
            "a.wav:hidden",
            "a.wav::$DATA",
            "a.wav ",
            "a.wav.",
            "CON.wav",
            "nul.wav",
            "com1.wav",
            "LPT9.flac",
            "aux/a.wav",
            "COM¹.wav",
            "NUL .wav",
            "a.exe",
            "a.wav.exe",
            "a.dll",
            "a.vst3",
            "a.lnk",
            "a.py",
            "wav",
            ".wav",
            "a\0.wav",
            "a\u{202E}vaw.exe",
            "a.wav\u{202E}",
            "a?.wav",
            "./a.wav",
            "1/2/3/4/5/6/7/8/9.wav",
            "CONIN$.wav",
        ] {
            assert!(SafeRelPath::parse(p).is_err(), "accepted {p:?}");
        }
    }

    #[test]
    fn normal_paths_are_accepted() {
        for p in [
            "kick.wav",
            "drums/808 Kick #2.WAV",
            "beat v2.flp",
            "drums/ночь.ogg",
            "console.wav",
        ] {
            assert!(SafeRelPath::parse(p).is_ok(), "refused {p:?}");
        }
    }

    proptest! {
        #[test]
        fn accepted_paths_never_escape(p in r"[a-zA-Z.:/\\ ~$0-9]{0,30}\.(wav|flp|exe)") {
            if let Ok(ok) = SafeRelPath::parse(&p) {
                for c in ok.components() {
                    prop_assert!(c != "." && c != ".." && !c.contains([':', '\\']) && !c.is_empty());
                    prop_assert!(!c.ends_with(['.', ' ']));
                }
                prop_assert!(!ok.as_str().starts_with('/'));
                prop_assert!(!ok.as_str().ends_with(".exe"));
            }
        }
    }
}
