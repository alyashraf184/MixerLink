//! Turning plugin and vendor names into keys that can be compared.

/// Words at the end of a file name that describe the build, not the plugin.
const BUILD_WORDS: [&str; 13] = [
    "x64", "x86", "win64", "win32", "amd64", "arm64", "64bit", "32bit", "64bits", "32bits", "vst",
    "vst2", "vst3",
];

fn is_separator(c: char) -> bool {
    c.is_whitespace() || matches!(c, '_' | '-')
}

/// The words of a name without its trailing build words. Never drops the first word.
fn significant_words(name: &str) -> Vec<&str> {
    let mut words: Vec<&str> = name.split(is_separator).filter(|w| !w.is_empty()).collect();
    loop {
        let bare = |word: &&str| {
            word.trim_matches(|c| matches!(c, '(' | ')' | '[' | ']'))
                .to_lowercase()
        };
        let drop = match words.as_slice() {
            [_, .., number, unit]
                if matches!(bare(unit).as_str(), "bit" | "bits")
                    && matches!(bare(number).as_str(), "32" | "64") =>
            {
                2
            }
            [_, .., family, bits] if bare(family) == "x86" && bare(bits) == "64" => 2,
            [_, .., last] => {
                let last = bare(last);
                usize::from(last == "clap" || BUILD_WORDS.contains(&last.as_str()))
            }
            _ => 0,
        };
        if drop == 0 {
            return words;
        }
        words.truncate(words.len().saturating_sub(drop));
    }
}

/// Key for comparing plugin names: `Serum_x64`, `SERUM (x64)` and `Serum VST3` are all `serum`.
/// Applying it twice changes nothing.
#[must_use]
pub fn normalise(name: &str) -> String {
    let words = significant_words(name);
    if words.is_empty() {
        return name.trim().to_lowercase();
    }
    words.join(" ").to_lowercase()
}

/// A nicer name for people, made from a file name: `Serum_x64` becomes `Serum`.
#[must_use]
pub fn display_name(file_stem: &str) -> String {
    let words = significant_words(file_stem);
    // Keep the original spelling (dashes, underscores) up to the last word that counts.
    let end = words.last().and_then(|last| {
        let start = (last.as_ptr() as usize).checked_sub(file_stem.as_ptr() as usize)?;
        start.checked_add(last.len())
    });
    let kept = end
        .and_then(|end| file_stem.get(..end))
        .unwrap_or(file_stem);
    kept.trim().to_owned()
}

/// Key for comparing vendors: the first word only, because the same company appears as
/// `Xfer Records`, `XFER / support@...` and so on depending on where the name was found.
#[must_use]
pub fn vendor_key(vendor: &str) -> Option<String> {
    vendor
        .split(|c: char| !c.is_alphanumeric())
        .find(|word| !word.is_empty() && !word.eq_ignore_ascii_case("the"))
        .map(str::to_lowercase)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn build_details_do_not_matter() {
        for same in [
            "Serum",
            "serum",
            " Serum  ",
            "Serum_x64",
            "Serum (x64)",
            "Serum 64bit",
            "Serum 64-bit",
            "Serum VST3",
            "Serum_VST3_x64",
            "Serum x86_64",
            "SERUM [32 bit]",
        ] {
            assert_eq!(normalise(same), "serum", "{same}");
        }
        assert_eq!(normalise("FabFilter Pro-Q 3"), "fabfilter pro q 3");
    }

    #[test]
    fn different_products_stay_different() {
        assert_ne!(normalise("Serum"), normalise("Serum 2"));
        assert_ne!(normalise("Serum"), normalise("SerumFX"));
        assert_ne!(
            normalise("FL Studio VSTi"),
            normalise("FL Studio VSTi (Multi)")
        );
        assert_eq!(normalise("VST"), "vst");
        assert_eq!(normalise("Channel 64"), "channel 64");
    }

    #[test]
    fn display_name_keeps_the_spelling() {
        assert_eq!(display_name("Serum_x64"), "Serum");
        assert_eq!(display_name("Pro-Q 3 (x64)"), "Pro-Q 3");
        assert_eq!(display_name("My_Synth"), "My_Synth");
        assert_eq!(display_name("___"), "___");
    }

    #[test]
    fn vendors_match_loosely() {
        assert_eq!(
            vendor_key("Xfer Records"),
            vendor_key("XFER  / help@xfer.example")
        );
        assert_eq!(vendor_key(" - "), None);
    }

    proptest! {
        #[test]
        fn normalising_twice_changes_nothing(
            s in "\\PC{0,40}|([Aa]b|64|bit|x86|VST3?|\\(x64\\)|[ _-]){0,8}"
        ) {
            let once = normalise(&s);
            prop_assert_eq!(normalise(&once), once);
            let _ = display_name(&s);
            let _ = vendor_key(&s);
        }
    }
}
