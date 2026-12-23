//! Environment variables. Only the four below are read, and only here.
//!
//! | Variable | Meaning |
//! |---|---|
//! | `MIXERLINK_DATA_DIR` | Folder for settings, database, key and logs (full local path) |
//! | `MIXERLINK_LOG` | `error`, `warn`, `info`, `debug` or `trace` |
//! | `MIXERLINK_PORT` | UDP port for hosting, instead of the one in the settings |
//! | `MIXERLINK_DISABLE_MDNS` | `1` or `0`: do not search for or announce rooms |

use crate::AppError;
use mixerlink_scanner::is_local_path;
use std::ffi::OsString;
use std::path::PathBuf;

pub const DATA_DIR: &str = "MIXERLINK_DATA_DIR";
pub const LOG: &str = "MIXERLINK_LOG";
pub const PORT: &str = "MIXERLINK_PORT";
pub const DISABLE_MDNS: &str = "MIXERLINK_DISABLE_MDNS";

/// How much is written to the log file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LogLevel {
    Error,
    Warn,
    #[default]
    Info,
    Debug,
    Trace,
}

impl LogLevel {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warn => "warn",
            Self::Info => "info",
            Self::Debug => "debug",
            Self::Trace => "trace",
        }
    }

    fn parse(text: &str) -> Option<Self> {
        [
            Self::Error,
            Self::Warn,
            Self::Info,
            Self::Debug,
            Self::Trace,
        ]
        .into_iter()
        .find(|level| level.as_str().eq_ignore_ascii_case(text))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct EnvSettings {
    pub data_dir: Option<PathBuf>,
    pub log_level: LogLevel,
    pub port: Option<u16>,
    pub disable_mdns: bool,
}

impl EnvSettings {
    /// Reads the real environment. A wrong value is an error, never silently ignored.
    pub fn read() -> Result<Self, AppError> {
        Self::from_lookup(|name| std::env::var_os(name))
    }

    /// An empty variable counts as not set.
    fn from_lookup(lookup: impl Fn(&str) -> Option<OsString>) -> Result<Self, AppError> {
        let get = |name| lookup(name).filter(|v| !v.is_empty());
        let text = |name| get(name).map(|v| v.to_string_lossy().trim().to_owned());
        let bad = |name, problem| AppError::Environment { name, problem };

        let data_dir = get(DATA_DIR).map(PathBuf::from);
        if data_dir.as_deref().is_some_and(|dir| !is_local_path(dir)) {
            return Err(bad(
                DATA_DIR,
                "it must be a full path on this computer, such as C:\\MixerLinkData",
            ));
        }
        let log_level = match text(LOG) {
            None => LogLevel::default(),
            Some(t) => LogLevel::parse(&t)
                .ok_or_else(|| bad(LOG, "use error, warn, info, debug or trace"))?,
        };
        let port = match text(PORT) {
            None => None,
            Some(t) => Some(
                t.parse()
                    .ok()
                    .filter(|port| *port >= 1024)
                    .ok_or_else(|| bad(PORT, "use a number from 1024 to 65535"))?,
            ),
        };
        let disable_mdns = match text(DISABLE_MDNS)
            .map(|t| t.to_ascii_lowercase())
            .as_deref()
        {
            None | Some("0" | "false" | "no" | "off") => false,
            Some("1" | "true" | "yes" | "on") => true,
            Some(_) => return Err(bad(DISABLE_MDNS, "use 1 or 0")),
        };
        Ok(Self {
            data_dir,
            log_level,
            port,
            disable_mdns,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(pairs: &[(&str, &str)]) -> Result<EnvSettings, AppError> {
        EnvSettings::from_lookup(|name| {
            let found = pairs.iter().find(|(n, _)| *n == name);
            found.map(|(_, v)| OsString::from(v))
        })
    }

    #[test]
    fn nothing_set_gives_the_defaults() {
        assert_eq!(read(&[]).unwrap(), EnvSettings::default());
        assert_eq!(
            read(&[(PORT, ""), (LOG, "")]).unwrap(),
            EnvSettings::default()
        );
    }

    #[test]
    fn good_values() {
        let all = [
            (DATA_DIR, r"C:\data"),
            (LOG, "Debug"),
            (PORT, "50000"),
            (DISABLE_MDNS, "yes"),
        ];
        let expected = EnvSettings {
            data_dir: Some(r"C:\data".into()),
            log_level: LogLevel::Debug,
            port: Some(50_000),
            disable_mdns: true,
        };
        assert_eq!(read(&all).unwrap(), expected);
    }

    #[test]
    fn wrong_values_name_the_variable_but_not_the_value() {
        for (name, value) in [
            (DATA_DIR, "relative"),
            (DATA_DIR, r"\\server\share"),
            (LOG, "loud"),
            (PORT, "80"),
            (PORT, "70000"),
            (PORT, "abc"),
            (DISABLE_MDNS, "maybe"),
        ] {
            let error = read(&[(name, value)]).unwrap_err();
            assert!(matches!(error, AppError::Environment { name: n, .. } if n == name));
            assert!(!error.to_string().contains(value));
        }
    }
}
