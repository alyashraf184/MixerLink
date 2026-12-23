//! Is this network "Private" or "Public" for Windows? MixerLink's firewall rule only works
//! on private ones. Reads the registry, changes nothing.
//!
//! The registry lists every network this PC ever joined, but not which one is connected now.
//! So the answer is only given when all of them agree; otherwise we say that we do not know.

use crate::api::{HealthCheck, HealthId, HealthState};
use winreg::RegKey;
use winreg::enums::{HKEY_LOCAL_MACHINE, KEY_READ};

const PROFILES: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\NetworkList\Profiles";
const MAX_PROFILES: usize = 1_000;
const HOW_TO: &str = "At home or in your studio, open Windows Settings > Network & internet, click your connection and choose Private network. Leave it on Public in cafes and hotels.";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Category {
    Public,
    /// Also networks of a company domain.
    Private,
}

#[derive(Debug, Clone, Copy)]
struct Profile {
    category: Category,
    /// Local time as year, month, weekday, day, hour, minute, second, millisecond.
    last_connected: Option<[u16; 8]>,
}

pub(crate) fn check() -> HealthCheck {
    judge(&read())
}

fn read() -> Vec<Profile> {
    let Ok(list) = RegKey::predef(HKEY_LOCAL_MACHINE).open_subkey_with_flags(PROFILES, KEY_READ)
    else {
        return Vec::new();
    };
    list.enum_keys()
        .take(MAX_PROFILES)
        .flatten()
        .filter_map(|name| {
            let key = list.open_subkey_with_flags(name, KEY_READ).ok()?;
            let category = match key.get_value::<u32, _>("Category").ok()? {
                0 => Category::Public,
                1 | 2 => Category::Private,
                _ => return None,
            };
            let date = key.get_raw_value("DateLastConnected").ok();
            Some(Profile {
                category,
                last_connected: date.and_then(|d| system_time(&d.bytes)),
            })
        })
        .collect()
}

fn system_time(bytes: &[u8]) -> Option<[u16; 8]> {
    let bytes: &[u8; 16] = bytes.try_into().ok()?;
    let mut out = [0u16; 8];
    for (number, pair) in out.iter_mut().zip(bytes.as_chunks::<2>().0) {
        *number = u16::from_le_bytes(*pair);
    }
    Some(out)
}

fn judge(profiles: &[Profile]) -> HealthCheck {
    let result = |state, detail: &str, fix: Option<&str>| HealthCheck {
        id: HealthId::NetworkProfile,
        state,
        title: "Network type".to_owned(),
        detail: detail.to_owned(),
        fix: fix.map(str::to_owned),
    };
    let all_are = |category| profiles.iter().all(|p| p.category == category);
    if profiles.is_empty() {
        return result(
            HealthState::Unknown,
            "Windows did not say whether this network is private or public.",
            Some(HOW_TO),
        );
    }
    if all_are(Category::Private) {
        return result(
            HealthState::Ok,
            "Windows treats this network as private.",
            None,
        );
    }
    if all_are(Category::Public) {
        return result(
            HealthState::Warning,
            "Windows treats this network as public, so its firewall may keep others out of your room.",
            Some(HOW_TO),
        );
    }
    // The weekday is left out of the comparison.
    let newest = profiles
        .iter()
        .filter_map(|p| p.last_connected.map(|t| (t, p.category)))
        .max_by_key(|([y, mo, _, d, h, mi, s, ms], _)| [*y, *mo, *d, *h, *mi, *s, *ms]);
    let hint = match newest {
        Some((_, Category::Public)) => " The one joined most recently is set to public.",
        Some((_, Category::Private)) => " The one joined most recently is set to private.",
        None => "",
    };
    result(
        HealthState::Unknown,
        &format!(
            "This PC knows private and public networks, and MixerLink cannot tell for sure which one is in use.{hint}"
        ),
        Some(HOW_TO),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile(category: Category, day: u16) -> Profile {
        Profile {
            category,
            last_connected: Some([2026, 5, 0, day, 0, 0, 0, 0]),
        }
    }

    #[test]
    fn only_a_certain_answer_is_given() {
        use Category::{Private, Public};
        let state = |list: &[Profile]| judge(list).state;
        assert_eq!(state(&[]), HealthState::Unknown);
        let private = profile(Private, 1);
        let public = profile(Public, 2);
        assert_eq!(state(&[private, private]), HealthState::Ok);
        assert_eq!(state(&[public]), HealthState::Warning);
        let mixed = judge(&[private, public]);
        assert_eq!(mixed.state, HealthState::Unknown);
        assert!(mixed.detail.contains("recently is set to public"));
        assert!(mixed.fix.is_some());
    }

    #[test]
    fn dates_are_read_carefully() {
        let bytes = [0xEA, 7, 5, 0, 1, 0, 4, 0, 1, 0, 2, 0, 3, 0, 4, 0];
        assert_eq!(system_time(&bytes), Some([2026, 5, 1, 4, 1, 2, 3, 4]));
        assert_eq!(system_time(&bytes[..15]), None);
    }

    #[test]
    fn reading_this_pc_works() {
        assert_eq!(check().id, HealthId::NetworkProfile);
    }
}
