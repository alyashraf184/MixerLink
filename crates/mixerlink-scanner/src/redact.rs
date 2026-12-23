//! Removes personal details (user name, computer name, folder names) from paths and logs.
//!
//! Two jobs, two strictness levels:
//! * [`Redactor::redact_path`] is for the plugin locations other people see. It keeps only
//!   well-known folders and the end of the path.
//! * [`Redactor::redact_text`] is for support logs. It also hides room codes and invites.

use std::net::{IpAddr, SocketAddr};
use std::path::Path;

const USER_PROFILE: &str = "%USERPROFILE%";
const USER_NAME: &str = "%USERNAME%";
const COMPUTER_NAME: &str = "%COMPUTERNAME%";
const HIDDEN_CODE: &str = "<room code hidden>";
const HIDDEN_INVITE: &str = "<invite hidden>";
const HIDDEN_IP: &str = "<address hidden>";
const INVITE_PREFIX: &str = "MXLK1-";
/// Shorter names are only replaced as whole words: "al" is part of too many ordinary words.
const MIN_CHARS_INSIDE_WORDS: usize = 3;

/// Well-known folders: the environment variable that holds the path is also the token.
const KNOWN_FOLDERS: [&str; 7] = [
    "ProgramFiles(x86)",
    "ProgramFiles",
    "ProgramData",
    "LOCALAPPDATA",
    "APPDATA",
    "PUBLIC",
    "USERPROFILE",
];

#[derive(Clone, Default)]
pub struct Redactor {
    /// Path parts and the token that replaces them, longest path first.
    folders: Vec<(Vec<String>, String)>,
    user_names: Vec<String>,
    computer_name: Option<String>,
    hide_ips: bool,
}

/// Prints nothing useful on purpose: the fields are exactly what must not reach a log.
impl std::fmt::Debug for Redactor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Redactor(hidden)")
    }
}

fn is_slash(c: char) -> bool {
    matches!(c, '\\' | '/')
}

fn path_parts(path: &str) -> Vec<&str> {
    let path = path
        .strip_prefix(r"\\?\")
        .or_else(|| path.strip_prefix(r"\\.\"))
        .unwrap_or(path);
    path.split(is_slash).filter(|p| !p.is_empty()).collect()
}

/// `C:`
fn is_drive(part: &str) -> bool {
    matches!(part.as_bytes(), [letter, b':'] if letter.is_ascii_alphabetic())
}

fn same_char(a: char, b: char) -> bool {
    a == b || a.to_lowercase().eq(b.to_lowercase())
}

fn same_text(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

/// If `needle` stands at `start` (ignoring case), returns the position after it.
fn match_at(text: &[char], start: usize, needle: &str) -> Option<usize> {
    let mut at = start;
    for wanted in needle.chars() {
        if !same_char(*text.get(at)?, wanted) {
            return None;
        }
        at += 1;
    }
    (at > start).then_some(at)
}

fn word_starts(text: &[char], at: usize) -> bool {
    at.checked_sub(1)
        .and_then(|before| text.get(before))
        .is_none_or(|c| !c.is_alphanumeric())
}

fn word_ends(text: &[char], at: usize) -> bool {
    text.get(at).is_none_or(|c| !c.is_alphanumeric())
}

/// Replaces every match. `find` gets a position and returns where the match ends and what to
/// write instead.
fn replace_all<'t>(
    text: &[char],
    find: impl Fn(&[char], usize) -> Option<(usize, &'t str)>,
) -> Vec<char> {
    let mut out = Vec::with_capacity(text.len());
    let mut at = 0;
    while let Some(c) = text.get(at) {
        match find(text, at) {
            Some((end, token)) if end > at => {
                out.extend(token.chars());
                at = end;
            }
            _ => {
                out.push(*c);
                at += 1;
            }
        }
    }
    out
}

impl Redactor {
    /// A redactor for this PC and the current user.
    #[must_use]
    pub fn system() -> Self {
        let mut redactor = Self::default();
        for name in KNOWN_FOLDERS {
            if let Ok(path) = std::env::var(name) {
                redactor = redactor.with_folder(&path, &format!("%{}%", name.to_uppercase()));
            }
        }
        for name in ["USERNAME", "USER"] {
            if let Ok(user) = std::env::var(name) {
                redactor = redactor.with_user_name(&user);
            }
        }
        // The profile folder can be called differently from the account.
        if let Some(folder) = std::env::var("USERPROFILE")
            .ok()
            .as_deref()
            .and_then(|p| path_parts(p).last().copied().map(str::to_owned))
        {
            redactor = redactor.with_user_name(&folder);
        }
        if let Ok(computer) = std::env::var("COMPUTERNAME") {
            redactor = redactor.with_computer_name(&computer);
        }
        redactor
    }

    /// Adds a folder that is replaced by `token`, e.g. `%PROGRAMFILES%`.
    #[must_use]
    pub fn with_folder(mut self, path: &str, token: &str) -> Self {
        let parts: Vec<String> = path_parts(path).into_iter().map(str::to_owned).collect();
        // A bare drive such as `C:\` would match everything.
        if parts.len() >= 2 {
            self.folders.push((parts, token.to_owned()));
            self.folders
                .sort_by_key(|(parts, _)| std::cmp::Reverse(parts.len()));
        }
        self
    }

    #[must_use]
    pub fn with_user_name(mut self, name: &str) -> Self {
        let name = name.trim();
        if !name.is_empty() && !self.user_names.iter().any(|n| same_text(n, name)) {
            self.user_names.push(name.to_owned());
        }
        self
    }

    #[must_use]
    pub fn with_computer_name(mut self, name: &str) -> Self {
        let name = name.trim();
        self.computer_name = (!name.is_empty()).then(|| name.to_owned());
        self
    }

    /// Whether [`Self::redact_text`] also hides IP addresses. Off by default. Version numbers
    /// such as `1.3.5.7` look the same and are hidden too.
    #[must_use]
    pub fn hide_ip_addresses(mut self, hide: bool) -> Self {
        self.hide_ips = hide;
        self
    }

    fn secret_names(&self) -> impl Iterator<Item = (&str, &'static str)> {
        let users = self.user_names.iter().map(|n| (n.as_str(), USER_NAME));
        let computer = self.computer_name.iter();
        users.chain(computer.map(|n| (n.as_str(), COMPUTER_NAME)))
    }

    /// Replaces the user and computer name where they stand as separate words. For plugin and
    /// vendor names, where replacing parts of words would break the comparison.
    #[must_use]
    pub fn redact_words(&self, text: &str) -> String {
        let chars: Vec<char> = text.chars().collect();
        self.replace_names(&chars, false).into_iter().collect()
    }

    fn replace_names(&self, text: &[char], inside_words: bool) -> Vec<char> {
        replace_all(text, |text, at| {
            self.secret_names().find_map(|(name, token)| {
                let end = match_at(text, at, name)?;
                let whole_word = word_starts(text, at) && word_ends(text, end);
                let long_enough = name.chars().count() >= MIN_CHARS_INSIDE_WORDS;
                (whole_word || (inside_words && long_enough)).then_some((end, token))
            })
        })
    }

    /// Shortens a path to something that is useful but not personal, for example
    /// `%PROGRAMFILES%\VstPlugins\Serum.dll` or `D:\...\Xfer\Serum.dll`.
    #[must_use]
    pub fn redact_path(&self, path: &Path) -> String {
        let text = path.to_string_lossy();
        let parts = path_parts(&text);
        let known = self.folders.iter().find_map(|(folder, token)| {
            let start = parts.get(..folder.len())?;
            let matches = start.iter().zip(folder).all(|(a, b)| same_text(a, b));
            matches.then(|| {
                (
                    token.as_str(),
                    parts.get(folder.len()..).unwrap_or_default(),
                )
            })
        });
        let (start, rest) = match (known, parts.as_slice()) {
            (Some(found), _) => found,
            // Somebody else's profile, or ours under its short name (`C:\Users\JOHNSM~1`).
            (None, [drive, users, _, rest @ ..])
                if is_drive(drive) && same_text(users, "Users") =>
            {
                (USER_PROFILE, rest)
            }
            (None, [drive, rest @ ..]) if is_drive(drive) => (*drive, rest),
            (None, all) => ("", all),
        };
        // Folder names below the profile or on other drives are the user's own business.
        let personal = start == USER_PROFILE || !start.starts_with('%');
        let last_two = rest.len().saturating_sub(2);
        let (shortened, kept) = if personal && last_two > 0 {
            (true, rest.get(last_two..).unwrap_or_default())
        } else {
            (false, rest)
        };

        let mut out: Vec<String> = Vec::with_capacity(kept.len() + 2);
        if !start.is_empty() {
            out.push(start.to_owned());
        }
        if shortened {
            out.push("...".to_owned());
        }
        for part in kept {
            let chars: Vec<char> = part.chars().collect();
            out.push(self.replace_names(&chars, true).into_iter().collect());
        }
        out.join("\\")
    }

    /// Cleans free text such as log lines before it goes into a support file.
    #[must_use]
    pub fn redact_text(&self, text: &str) -> String {
        let mut chars: Vec<char> = text.chars().collect();
        chars = replace_all(&chars, find_invite);
        chars = replace_all(&chars, |text, at| self.find_folder(text, at));
        chars = replace_all(&chars, find_user_folder);
        chars = self.replace_names(&chars, false);
        chars = replace_all(&chars, find_room_code);
        if self.hide_ips {
            chars = replace_all(&chars, find_ip);
        }
        chars.into_iter().collect()
    }

    fn find_folder(&self, text: &[char], at: usize) -> Option<(usize, &str)> {
        // Quick exit: every known folder starts with a drive letter and a colon.
        if text.get(at.checked_add(1)?) != Some(&':') {
            return None;
        }
        self.folders.iter().find_map(|(parts, token)| {
            let mut end = at;
            for (index, part) in parts.iter().enumerate() {
                if index > 0 {
                    end = skip_slashes(text, end)?;
                }
                end = match_at(text, end, part)?;
            }
            word_ends(text, end).then_some((end, token.as_str()))
        })
    }
}

/// Skips one or more slashes; logs often contain doubled backslashes.
fn skip_slashes(text: &[char], start: usize) -> Option<usize> {
    let mut at = start;
    while text.get(at).is_some_and(|c| is_slash(*c)) {
        at += 1;
    }
    (at > start).then_some(at)
}

/// `C:\Users\<anyone>`. Without a slash after the name we cannot tell where it ends, so the
/// rest of the line goes too: hiding too much is better than hiding too little.
fn find_user_folder(text: &[char], at: usize) -> Option<(usize, &'static str)> {
    if !text.get(at)?.is_ascii_alphabetic() || text.get(at.checked_add(1)?) != Some(&':') {
        return None;
    }
    let users = skip_slashes(text, at.checked_add(2)?)?;
    let mut end = skip_slashes(text, match_at(text, users, "Users")?)?;
    let name_start = end;
    while text
        .get(end)
        .is_some_and(|c| !is_slash(*c) && !matches!(c, '"' | '<' | '>' | '|' | '\n' | '\r'))
    {
        end += 1;
    }
    (end > name_start).then_some((end, USER_PROFILE))
}

fn find_invite(text: &[char], at: usize) -> Option<(usize, &'static str)> {
    let mut end = match_at(text, at, INVITE_PREFIX)?;
    while text.get(end).is_some_and(|c| c.is_ascii_alphanumeric()) {
        end += 1;
    }
    Some((end, HIDDEN_INVITE))
}

/// Twelve letters or digits, written `XXXX-XXXX-XXXX`, with spaces, or in one piece. Only the
/// first form is certain; the others must contain a digit or be all capitals, so that ordinary
/// words stay readable.
fn find_room_code(text: &[char], at: usize) -> Option<(usize, &'static str)> {
    if !word_starts(text, at) {
        return None;
    }
    let mut symbols = String::new();
    let mut separators = Vec::new();
    let mut end = at;
    while symbols.len() < 12 {
        let c = *text.get(end)?;
        if c.is_ascii_alphanumeric() {
            symbols.push(c);
        } else if matches!(c, '-' | ' ') && !symbols.is_empty() {
            separators.push((c, symbols.len()));
        } else {
            return None;
        }
        end += 1;
    }
    // Our own tokens, such as %COMPUTERNAME%, can have twelve letters too.
    let is_token = text.get(end) == Some(&'%')
        && at.checked_sub(1).and_then(|before| text.get(before)) == Some(&'%');
    if !word_ends(text, end) || is_token {
        return None;
    }
    // Mixed separators mean that a word before the code was counted: "code K7QF-9M2X-TR4B".
    let all = |wanted| separators.iter().all(|(c, _)| *c == wanted);
    let grouped = separators.iter().map(|(_, n)| *n).eq([4, 8]);
    let looks_random = symbols.chars().any(|c| c.is_ascii_digit())
        || symbols.chars().all(|c| c.is_ascii_uppercase());
    if all('-') && (grouped || looks_random) {
        return Some((end, HIDDEN_CODE));
    }
    if !(all(' ') && grouped && looks_random) {
        return None;
    }
    // With spaces we cannot see where the code starts, so hide all following groups of four.
    while text.get(end) == Some(&' ')
        && text
            .get(end + 1..end + 5)
            .is_some_and(|group| group.iter().all(char::is_ascii_alphanumeric))
        && word_ends(text, end + 5)
    {
        end += 5;
    }
    Some((end, HIDDEN_CODE))
}

fn find_ip(text: &[char], at: usize) -> Option<(usize, &'static str)> {
    let part_of_address = |c: &char| c.is_ascii_hexdigit() || matches!(c, ':' | '.' | '[' | ']');
    let starts_here = at
        .checked_sub(1)
        .and_then(|before| text.get(before))
        .is_none_or(|c| !part_of_address(c) && !c.is_alphanumeric());
    if !starts_here {
        return None;
    }
    // The longest address, `[IPv6]:port`, has fewer than 64 characters.
    let mut candidate: String = text
        .get(at..)?
        .iter()
        .take(64)
        .take_while(|c| part_of_address(c))
        .collect();
    // A sentence may end right after the address.
    while candidate.len() >= 3 {
        let is_address = candidate.parse::<SocketAddr>().is_ok()
            || candidate
                .trim_matches(|c| matches!(c, '[' | ']'))
                .parse::<IpAddr>()
                .is_ok();
        if is_address {
            return Some((at.checked_add(candidate.len())?, HIDDEN_IP));
        }
        if !candidate.ends_with(|c: char| !c.is_ascii_hexdigit()) {
            return None;
        }
        candidate.pop();
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn redactor() -> Redactor {
        Redactor::default()
            .with_folder(r"C:\Program Files", "%PROGRAMFILES%")
            .with_folder(r"C:\Program Files (x86)", "%PROGRAMFILES(X86)%")
            .with_folder(r"C:\Users\Zorblax", "%USERPROFILE%")
            .with_folder(r"C:\Users\Zorblax\AppData\Local", "%LOCALAPPDATA%")
            .with_user_name("Zorblax")
            .with_computer_name("STUDIO-PC")
    }

    fn path(p: &str) -> String {
        redactor().redact_path(Path::new(p))
    }

    #[test]
    fn paths_keep_only_what_is_useful() {
        assert_eq!(
            path(r"\\?\c:\PROGRAM files\Common Files\VST3\Serum.vst3"),
            r"%PROGRAMFILES%\Common Files\VST3\Serum.vst3"
        );
        assert_eq!(
            path("C:/Program Files (x86)/V/a.dll"),
            r"%PROGRAMFILES(X86)%\V\a.dll"
        );
        assert_eq!(
            path(r"C:\Users\zorblax\AppData\Local\Programs\Common\VST3\A.vst3"),
            r"%LOCALAPPDATA%\Programs\Common\VST3\A.vst3"
        );
        assert_eq!(
            path(r"C:\Users\zorblax\Music\My secret band\VST\a.dll"),
            r"%USERPROFILE%\...\VST\a.dll"
        );
        assert_eq!(
            path(r"D:\Clients\Famous Person\Xfer\Serum.dll"),
            r"D:\...\Xfer\Serum.dll"
        );
        assert_eq!(path(r"D:\a.dll"), r"D:\a.dll");
        assert_eq!(path("zorblax:"), "%USERNAME%:");
        assert_eq!(path(r"C:\Users\ZORBLA~1\x\a.dll"), r"%USERPROFILE%\x\a.dll");
        assert_eq!(
            path(r"D:\ZorblaxPlugins\a.dll"),
            r"D:\%USERNAME%Plugins\a.dll"
        );
        assert_eq!(path(r"\\server\share\deep\VST\a.dll"), r"...\VST\a.dll");
    }

    #[test]
    fn log_text_loses_names_and_secrets() {
        let log = "zorblax@studio-pc opened \"c:/users/ZORBLAX/x.flp\" \
                   and C:\\\\Users\\\\Zorblax\\\\y.flp, code k7qf-9m2x-tr4b or K7QF9M2XTR4B \
                   or K7QF 9M2X TR4B, invite mxlk1-ABC123DEF. Then they were mixerlink-net done";
        assert_eq!(
            redactor().redact_text(log),
            "%USERNAME%@%COMPUTERNAME% opened \"%USERPROFILE%/x.flp\" \
             and %USERPROFILE%\\\\y.flp, code <room code hidden> or <room code hidden> \
             or <room code hidden>, invite <invite hidden>. Then they were mixerlink-net done"
        );
        assert_eq!(
            redactor().redact_text(r"D:\Users\Somebody Else\a.txt"),
            r"%USERPROFILE%\a.txt"
        );
        // A similar but different name is not ours.
        assert_eq!(redactor().redact_text("Zorblaxian"), "Zorblaxian");
    }

    #[test]
    fn words_next_to_a_code_do_not_shield_part_of_it() {
        for code in [
            "K7QF-9M2X-TR4B",
            "K7QF 9M2X TR4B",
            "K7QF9M2XTR4B",
            "k7qf-9m2x-tr4b",
        ] {
            for around in [
                "{}",
                "code {}",
                "the code {} done",
                "code: {}.",
                "a-b {} c",
                "room code={}",
            ] {
                let out = redactor()
                    .redact_text(&around.replace("{}", code))
                    .to_lowercase();
                for group in ["k7qf", "9m2x", "tr4b"] {
                    assert!(!out.contains(group), "{out}");
                }
            }
        }
        let normal = "%PROGRAMFILES% keep these ordinary words, some well-known text";
        assert_eq!(redactor().redact_text(normal), normal);
    }

    #[test]
    fn ip_addresses_are_optional() {
        let text = "peer 192.168.1.20:47820, [fe80::1]:9, fe80::1ab. At 12:34:56 v24.1.2.4394";
        assert_eq!(redactor().redact_text(text), text);
        assert_eq!(
            redactor().hide_ip_addresses(true).redact_text(text),
            "peer <address hidden>, <address hidden>, <address hidden>. At 12:34:56 v24.1.2.4394"
        );
    }

    #[test]
    fn real_codes_and_invites_are_recognised() {
        use mixerlink_proto::List;
        use mixerlink_proto::invite::{Invite, RoomCode};
        for seed in 0..=255u8 {
            let code = RoomCode::from_random(std::array::from_fn(|i| {
                seed.wrapping_mul(31)
                    .wrapping_add((i as u8).wrapping_mul(seed | 1))
            }));
            let shown = code.reveal();
            let invite = Invite {
                code,
                addrs: List::new(vec!["10.0.0.1:5000".parse().unwrap()]).unwrap(),
            };
            let invite = invite.encode().unwrap();
            let text = redactor().redact_text(&format!("a {shown} b {invite} c"));
            assert_eq!(text, "a <room code hidden> b <invite hidden> c");
        }
    }

    #[test]
    fn debug_output_is_silent() {
        assert_eq!(format!("{:?}", redactor()), "Redactor(hidden)");
    }

    proptest! {
        #[test]
        fn the_user_name_never_survives_in_a_path(
            before in "[a-z \\\\/:]{0,12}", after in "\\PC{0,12}", upper in any::<bool>()
        ) {
            let name = if upper { "ZORBLAX" } else { "zorblax" };
            for text in [format!("{before}{name}{after}"), format!("C:\\{before}\\{name}\\{after}")] {
                let out = path(&text).to_lowercase();
                prop_assert!(!out.contains("zorblax"), "{}", out);
            }
        }

        #[test]
        fn never_panics(text in "\\PC{0,80}|[C:\\\\/Users a1.\\[\\]-]{0,80}") {
            let r = redactor().hide_ip_addresses(true);
            let _ = r.redact_text(&text);
            let _ = r.redact_words(&text);
            let _ = r.redact_path(Path::new(&text));
        }
    }
}
