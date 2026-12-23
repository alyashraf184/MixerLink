//! Reads `moduleinfo.json`, the description that VST3 plugins may ship next to their code.

use mixerlink_proto::manifest::PluginKind;
use serde_json::Value;

/// Files larger than this are ignored.
pub const MAX_MODULEINFO_BYTES: u64 = 2 * 1024 * 1024;
const MAX_CLASSES: usize = 256;

/// One plugin inside a VST3 module. A module can hold several.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleClass {
    pub name: String,
    pub vendor: Option<String>,
    pub version: Option<String>,
    /// 32 uppercase hex digits.
    pub class_id: Option<String>,
    pub kind: PluginKind,
}

/// The official tool writes trailing commas, and hand-written files have comments. Neither is
/// allowed in JSON, so both are removed first. Text inside quotes is left alone.
fn to_plain_json(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut in_string = false;
    // A comma is held back until we know that something other than `}` or `]` follows.
    let mut comma_waiting = false;
    while let Some(c) = chars.next() {
        if in_string {
            out.push(c);
            match c {
                '\\' => out.extend(chars.next()),
                '"' => in_string = false,
                _ => {}
            }
            continue;
        }
        match (c, chars.peek()) {
            ('/', Some('/')) => {
                while chars.next_if(|c| *c != '\n').is_some() {}
                continue;
            }
            ('/', Some('*')) => {
                chars.next();
                let mut previous = ' ';
                for c in chars.by_ref() {
                    if previous == '*' && c == '/' {
                        break;
                    }
                    previous = c;
                }
                continue;
            }
            _ => {}
        }
        if c.is_whitespace() {
            out.push(c);
            continue;
        }
        if comma_waiting && !matches!(c, '}' | ']') {
            out.push(',');
        }
        comma_waiting = c == ',';
        if !comma_waiting {
            out.push(c);
        }
        in_string = c == '"';
    }
    out
}

fn text(value: &Value, key: &str) -> Option<String> {
    let text = value.get(key)?.as_str()?.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

/// Returns 32 uppercase hex digits, or nothing for text that is not a (non-zero) class id.
/// Accepts the `{XXXXXXXX-XXXX-...}` spelling too.
#[must_use]
pub fn clean_class_id(raw: &str) -> Option<String> {
    let id: String = raw
        .chars()
        .filter(|c| !matches!(c, '{' | '}' | '-'))
        .take(33)
        .collect();
    let valid =
        id.len() == 32 && id.chars().all(|c| c.is_ascii_hexdigit()) && id.chars().any(|c| c != '0');
    valid.then(|| id.to_ascii_uppercase())
}

fn kind_of(class: &Value) -> PluginKind {
    let Some(categories) = class.get("Sub Categories").and_then(Value::as_array) else {
        return PluginKind::Unknown;
    };
    let has = |wanted: &str| categories.iter().any(|c| c.as_str() == Some(wanted));
    if has("Instrument") {
        PluginKind::Generator
    } else if has("Fx") {
        PluginKind::Effect
    } else {
        PluginKind::Unknown
    }
}

/// Lists the plugins described by a `moduleinfo.json`. `None` when the text is not usable.
#[must_use]
pub fn parse(data: &[u8]) -> Option<Vec<ModuleClass>> {
    if u64::try_from(data.len()).ok()? > MAX_MODULEINFO_BYTES {
        return None;
    }
    let source = String::from_utf8_lossy(data);
    let source = source.trim_start_matches('\u{FEFF}');
    // serde_json refuses deeply nested input, so a crafted file cannot exhaust the stack.
    let root: Value = serde_json::from_str(&to_plain_json(source)).ok()?;
    let factory_vendor = root.get("Factory Info").and_then(|f| text(f, "Vendor"));
    let module_version = text(&root, "Version");
    let classes = root
        .get("Classes")?
        .as_array()?
        .iter()
        .filter(|c| c.get("Category").and_then(Value::as_str) == Some("Audio Module Class"))
        .take(MAX_CLASSES)
        .filter_map(|class| {
            Some(ModuleClass {
                name: text(class, "Name")?,
                vendor: text(class, "Vendor").or_else(|| factory_vendor.clone()),
                version: text(class, "Version").or_else(|| module_version.clone()),
                class_id: text(class, "CID").and_then(|id| clean_class_id(&id)),
                kind: kind_of(class),
            })
        })
        .collect();
    Some(classes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    const GOOD: &[u8] = include_bytes!("../../../tests/fixtures/moduleinfo_relaxed.json");
    const BROKEN: &[u8] = include_bytes!("../../../tests/fixtures/moduleinfo_broken.json");

    #[test]
    fn reads_trailing_commas_and_comments() {
        let classes = parse(GOOD).unwrap();
        assert_eq!(classes.len(), 2);
        assert_eq!(classes[0].name, "Test, Synth // not a comment ,]");
        assert_eq!(classes[0].vendor.as_deref(), Some("Example Audio"));
        assert_eq!(classes[0].version.as_deref(), Some("1.4.2"));
        assert_eq!(
            classes[0].class_id.as_deref(),
            Some("0123456789ABCDEF0123456789ABCDEF")
        );
        assert_eq!(classes[0].kind, PluginKind::Generator);
        assert_eq!(classes[1].version.as_deref(), Some("1.4.0"));
        assert_eq!(classes[1].kind, PluginKind::Effect);
        assert_eq!(classes[1].class_id, None);
    }

    #[test]
    fn refuses_broken_deep_and_huge_files() {
        assert_eq!(parse(BROKEN), None);
        assert_eq!(parse("[".repeat(100_000).as_bytes()), None);
        assert_eq!(parse(&vec![b' '; 2 * 1024 * 1024 + 1]), None);
        assert_eq!(parse(b"{}"), None);
    }

    #[test]
    fn class_ids_are_checked() {
        let id = "{56535458-6673-5873-6572-756d00000000}";
        assert_eq!(
            clean_class_id(id).as_deref(),
            Some("56535458667358736572756D00000000")
        );
        assert_eq!(clean_class_id(&"0".repeat(32)), None);
        assert_eq!(clean_class_id(&"A".repeat(33)), None);
    }

    proptest! {
        #[test]
        fn valid_json_keeps_its_meaning(name in "\\PC{0,30}", items in prop::collection::vec(any::<i32>(), 0..5)) {
            let value = serde_json::json!({ "a": name, "b": items, "c": { "d": [name] } });
            let round: Value = serde_json::from_str(&to_plain_json(&value.to_string())).unwrap();
            prop_assert_eq!(round, value);
        }

        #[test]
        fn never_panics(data in prop::collection::vec(any::<u8>(), 0..300), text in "[\\[\\]{},:\"/*\\\\ a1\n]{0,80}") {
            let _ = parse(&data);
            let _ = parse(text.as_bytes());
        }
    }
}
