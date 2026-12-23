//! The support log: a text file the user can read and attach to a bug report.
//!
//! It holds versions, checks, counters and the last log lines. It never holds room codes,
//! names of people, rooms or files, folders, or addresses.

use crate::api::{HealthCheck, Phase};
use crate::logging;
use mixerlink_fl_bridge::Counters;
use mixerlink_proto::bridge::Capabilities;
use mixerlink_proto::control::Role;
use mixerlink_proto::limits::PROTOCOL_VERSION;
use mixerlink_proto::manifest::SetupManifest;
use mixerlink_scanner::redact::Redactor;
use mixerlink_store::Config;
use mixerlink_sync::SyncStats;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;

const MAX_LOG_LINES: usize = 500;

pub(crate) struct Facts {
    pub created_unix_ms: u64,
    pub phase: Phase,
    pub role: Option<Role>,
    pub people: usize,
    pub health: Vec<HealthCheck>,
    pub counters: Counters,
    pub capabilities: Option<Capabilities>,
    pub sync: Option<SyncStats>,
    pub ops: (u64, u64),
    pub config: Config,
    pub manifest: Option<Arc<SetupManifest>>,
    pub logs: PathBuf,
}

/// Blocks.
pub(crate) fn write(facts: &Facts, path: &Path) -> std::io::Result<()> {
    let text = serde_json::to_string_pretty(&build(facts, Redactor::system()))?;
    std::fs::write(path, text)
}

fn build(facts: &Facts, redactor: Redactor) -> Value {
    // The user's chosen name must not appear either, should a log line ever contain it.
    let name = facts.config.display_name.as_str();
    let redactor = if name == Config::default().display_name.as_str() {
        redactor
    } else {
        redactor.with_user_name(name)
    };
    // Version numbers look like addresses, so they are only kept outside the log lines.
    let strict = redactor.clone().hide_ip_addresses(true);
    let log: Vec<String> = logging::last_lines(&facts.logs, MAX_LOG_LINES)
        .iter()
        .map(|line| strict.redact_text(line))
        .collect();
    let health: Vec<Value> = facts
        .health
        .iter()
        .map(|h| {
            json!({
                "check": format!("{:?}", h.id),
                "state": format!("{:?}", h.state),
                "detail": redactor.redact_text(&h.detail),
            })
        })
        .collect();
    let manifest = facts.manifest.as_deref();
    let c = &facts.counters;
    let config = &facts.config;
    json!({
        "about": "MixerLink support log. Read it before you share it.",
        "created_unix_ms": facts.created_unix_ms,
        "versions": {
            "mixerlink": env!("CARGO_PKG_VERSION"),
            "protocol": PROTOCOL_VERSION,
            "windows": manifest.map(|m| m.os.to_string()),
            "architecture": manifest.map(|m| m.arch.to_string()),
            "fl_studio": manifest.map(|m| {
                m.fl_installs.iter().map(|i| i.version.to_string()).collect::<Vec<_>>()
            }),
            "script": facts.capabilities.as_ref().map(|c| c.script_version.to_string()),
            "script_api": facts.capabilities.as_ref().map(|c| c.api_version),
            "script_features": facts.capabilities.as_ref().map(|c| c.features),
        },
        "state": {
            "phase": format!("{:?}", facts.phase),
            "role": facts.role.map(Role::label),
            "people": facts.people,
            "plugins": manifest.map(|m| m.plugins.len()),
        },
        "health": health,
        "fl_studio_link": {
            "frames_sent": c.frames_sent,
            "frames_received": c.frames_received,
            "bad_frames": c.bad_frames,
            "lost_messages": c.lost_messages,
            "dropped_frames": c.dropped_frames,
            "dropped_events": c.dropped_events,
            "dropped_commands": c.dropped_commands,
            "replaced_sets": c.replaced_sets,
            "connects": c.connects,
            "last_round_trip_ms": c.last_rtt.map(|d| d.as_secs_f64() * 1000.0),
        },
        "live_sync": {
            "ops_in": facts.ops.0,
            "ops_out": facts.ops.1,
            "invalid": facts.sync.map(|s| s.invalid),
            "duplicate": facts.sync.map(|s| s.duplicate),
            "future": facts.sync.map(|s| s.future),
            "full": facts.sync.map(|s| s.full),
        },
        "settings": {
            "discovery": config.mdns_enabled,
            "rate_hz": config.sync_rate_hz,
            "groups": config.sync_groups.iter().map(|g| g.label()).collect::<Vec<_>>(),
            "dry_run_at_start": config.start_in_dry_run,
            "jam": config.jam_enabled,
            "own_fl_folder": config.fl_user_data_dir.is_some(),
            "extra_plugin_folders": config.scan_dirs.len(),
        },
        "log": log,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use mixerlink_proto::control::DisplayName;

    #[test]
    fn nothing_private_gets_through() {
        let logs = tempfile::tempdir().unwrap();
        std::fs::write(
            logs.path().join("mixerlink.2026-01-01.log"),
            "code K7QF-9M2X-TR4B\ninvite MXLK1-ABCDEF123\npeer 192.168.1.20:47820\n\
             file C:\\Users\\Zorblax\\Music\\kick.wav\nhello Moonbeam\n",
        )
        .unwrap();
        let facts = Facts {
            created_unix_ms: 1,
            phase: Phase::Idle,
            role: None,
            people: 0,
            health: Vec::new(),
            counters: Counters::default(),
            capabilities: None,
            sync: None,
            ops: (0, 0),
            config: Config {
                display_name: DisplayName::clean("Moonbeam"),
                ..Config::default()
            },
            manifest: None,
            logs: logs.path().to_path_buf(),
        };
        let text = build(&facts, Redactor::default()).to_string();
        for secret in [
            "K7QF",
            "ABCDEF123",
            "192.168",
            "47820",
            "Zorblax",
            "Moonbeam",
        ] {
            assert!(!text.contains(secret), "{secret} leaked: {text}");
        }
        assert!(text.contains("kick.wav") && text.contains("hidden"));
    }
}
