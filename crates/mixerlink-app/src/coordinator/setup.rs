//! Setup scans and their comparison, checks, settings, backups and exports.

use super::room::Stage;
use super::{Coordinator, Done, crashed};
use crate::api::{BackupView, HealthCheck, ReportFormat};
use crate::health::{self, Probed};
use crate::support::{self, Facts};
use mixerlink_fl_bridge::{LinkState, installer};
use mixerlink_net::Target;
use mixerlink_proto::PeerId;
use mixerlink_proto::compat::{AliasRule, CompatReport, Severity};
use mixerlink_proto::limits::MAX_PEERS;
use mixerlink_proto::manifest::SetupManifest;
use mixerlink_scanner::{ScanOptions, compare, fl_user_data_dir, scan, to_json, to_markdown};
use mixerlink_store::{AuditKind, BackupId, BackupInfo, Backups, Config, Store, StoreError};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::time::Instant;

/// The host accepts six setups per minute.
const SHARE_GAP: Duration = Duration::from_secs(11);
/// Stands for the local user while there is no room.
const NOBODY: PeerId = PeerId([0; 16]);
const NO_USER_DATA: &str = "FL Studio's user data folder was not found. Start FL Studio once, or enter the folder in the settings.";

/// What we know about this PC.
#[derive(Debug, Default)]
pub(super) struct Setup {
    /// Set while a scan is running; raising the flag stops it.
    scanning: Option<Arc<AtomicBool>>,
    /// The settings changed during a scan.
    scan_again: bool,
    pub manifest: Option<Arc<SetupManifest>>,
    pub finished_unix_ms: Option<u64>,
    pub probed: Probed,
    pub compat: Option<Arc<CompatReport>>,
    comparing: bool,
    compare_again: bool,
    pub backups: Vec<BackupView>,
}

impl Setup {
    pub fn scanning(&self) -> bool {
        self.scanning.is_some()
    }

    pub fn cancel_scan(&self) {
        if let Some(flag) = &self.scanning {
            flag.store(true, Ordering::Relaxed);
        }
    }
}

/// The setups of the others in the room.
#[derive(Debug, Default)]
pub(super) struct Setups {
    theirs: HashMap<PeerId, Arc<SetupManifest>>,
    /// When to send ours again.
    pub send_at: Option<Instant>,
    last_sent: Option<Instant>,
}

/// Runs a change of the backup folder and reports the new list.
fn list_backups(backups: &Backups) -> Option<Done> {
    match backups.list() {
        Ok(list) => Some(Done::Backups(list)),
        Err(error) => Some(Done::Say(
            Severity::Warning,
            format!("The backups could not be listed: {error}."),
        )),
    }
}

/// Makes the stored rules equal to `wanted`. Additions come first and are all or nothing,
/// so a rule that is refused does not cost the user the old ones.
fn replace_aliases(store: &Store, wanted: &[AliasRule]) -> Result<Vec<AliasRule>, StoreError> {
    let file = serde_json::json!({ "version": 1, "aliases": wanted });
    store.import_aliases(&file.to_string())?;
    for old in store.aliases()? {
        if !wanted.iter().any(|rule| rule.from == old.from) {
            store.remove_alias(&old.from)?;
        }
    }
    store.aliases()
}

impl Coordinator {
    fn scan_options(&self) -> ScanOptions {
        health::scan_options(
            self.options.scan_roots.clone(),
            self.config.scan_dirs.clone(),
            self.config.fl_user_data_dir.clone(),
        )
    }

    // ----- scan -----

    pub(super) fn start_scan(&mut self) {
        if self.setup.scanning() {
            self.setup.scan_again = true;
            return;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        self.setup.scanning = Some(Arc::clone(&cancel));
        self.setup.scan_again = false;
        let options = self.scan_options();
        self.in_background(
            move || {
                let result = scan(&options, &cancel);
                for warning in &result.warnings {
                    tracing::info!(warning, "scan");
                }
                let complete = (!result.cancelled).then(|| Box::new(result.manifest));
                Some(Done::Scanned(complete))
            },
            || Done::Scanned(None),
        );
        self.changed();
    }

    pub(super) async fn scan_finished(&mut self, manifest: Option<Box<SetupManifest>>) {
        self.setup.scanning = None;
        match manifest {
            Some(mut manifest) => {
                self.fill_in(&mut manifest);
                let plugins = manifest.plugins.len();
                self.setup.finished_unix_ms = Some(self.now_ms());
                self.info(format!("Setup scan finished: {plugins} plugins found."));
                if self.setup.manifest.as_deref() != Some(&*manifest) {
                    self.setup.manifest = Some(Arc::from(manifest));
                    self.setup_changed().await;
                    self.compare_setups();
                }
            }
            None => self.notice(Severity::Warning, "The setup scan did not finish."),
        }
        if self.setup.scan_again {
            self.start_scan();
        }
        self.changed_now();
    }

    /// The parts of a setup that a scan cannot find out.
    fn fill_in(&self, manifest: &mut SetupManifest) {
        manifest.sample_rate = self.config.sample_rate;
        manifest.buffer_size = self.config.buffer_size;
        manifest.midi_ports_ready = self.fl.link.is_some_and(|l| l != LinkState::PortsMissing);
    }

    /// After the settings or the MIDI ports changed.
    pub(super) async fn refresh_own_setup(&mut self) {
        let Some(old) = self.setup.manifest.clone() else {
            return;
        };
        let mut fresh = (*old).clone();
        self.fill_in(&mut fresh);
        if fresh != *old {
            self.setup.manifest = Some(Arc::new(fresh));
            self.setup_changed().await;
            self.compare_setups();
        }
    }

    // ----- sharing setups -----

    /// Sends our setup to the others: now, or as soon as the host accepts another one.
    pub(super) async fn setup_changed(&mut self) {
        if let Some(live) = self.live_mut() {
            let now = Instant::now();
            let setups = &mut live.setups;
            setups.send_at = Some(setups.last_sent.map_or(now, |t| (t + SHARE_GAP).max(now)));
        }
        self.share_setup().await;
    }

    pub(super) async fn share_setup(&mut self) {
        let manifest = self.setup.manifest.clone();
        let Some(live) = self.live_mut() else { return };
        let now = Instant::now();
        let (Some(at), Some(net)) = (live.setups.send_at, &live.net) else {
            return;
        };
        if at > now {
            return;
        }
        live.setups.send_at = None;
        // Without a scan result there is nothing to send yet; the scan calls this again.
        let Some(manifest) = manifest else { return };
        live.setups.last_sent = Some(now);
        if let Err(error) = net.send_manifest(Target::All, live.me, manifest).await {
            tracing::debug!(%error, "the setup was not sent");
        }
    }

    pub(super) async fn setup_arrived(
        &mut self,
        from: PeerId,
        owner: PeerId,
        manifest: SetupManifest,
    ) {
        let Some(live) = self.live_mut() else { return };
        let owner = if live.is_host() { from } else { owner };
        let manifest = Arc::new(manifest);
        // A setup can arrive before the new list of people, so strangers are kept too,
        // but not many.
        let theirs = &mut live.setups.theirs;
        if theirs.len() >= MAX_PEERS * 2 && !theirs.contains_key(&owner) {
            let roster = &live.roster;
            theirs.retain(|id, _| roster.iter().any(|p| p.id == *id));
        }
        theirs.insert(owner, Arc::clone(&manifest));
        if live.is_host()
            && let Some(net) = &live.net
        {
            let to = Target::AllExcept(from);
            if let Err(error) = net.send_manifest(to, owner, manifest).await {
                tracing::debug!(%error, "a setup was not passed on");
            }
        }
        self.compare_setups();
    }

    /// Host: everything known goes to somebody who has just joined.
    pub(super) async fn send_setups_to(&mut self, peer: PeerId) {
        let own = self.setup.manifest.clone();
        let Some(live) = self.live() else { return };
        let Some(net) = &live.net else { return };
        let theirs = live
            .setups
            .theirs
            .iter()
            .filter(|(id, _)| **id != peer && live.peer(**id).is_some())
            .map(|(id, m)| (*id, Arc::clone(m)));
        for (owner, manifest) in own.map(|m| (live.me, m)).into_iter().chain(theirs) {
            if let Err(error) = net.send_manifest(Target::Peer(peer), owner, manifest).await {
                tracing::debug!(%error, "a setup was not sent");
            }
        }
    }

    // ----- comparison -----

    /// Compares on another thread. Requests during a comparison are combined into one.
    pub(super) fn compare_setups(&mut self) {
        if self.setup.comparing {
            self.setup.compare_again = true;
            return;
        }
        let Some(own) = self.setup.manifest.clone() else {
            return;
        };
        let mut list: Vec<(PeerId, String, Arc<SetupManifest>)> = Vec::new();
        match &self.stage {
            Stage::InRoom(live) => {
                for peer in &live.roster {
                    let manifest = if peer.id == live.me {
                        Some(&own)
                    } else {
                        live.setups.theirs.get(&peer.id)
                    };
                    if let Some(manifest) = manifest {
                        list.push((peer.id, peer.name.to_string(), Arc::clone(manifest)));
                    }
                }
            }
            _ => list.push((NOBODY, self.config.display_name.to_string(), own)),
        }
        let aliases = self.aliases.clone();
        self.setup.comparing = true;
        self.setup.compare_again = false;
        self.in_background(
            move || {
                let peers: Vec<(PeerId, String, &SetupManifest)> = list
                    .iter()
                    .map(|(id, name, m)| (*id, name.clone(), &**m))
                    .collect();
                Some(Done::Compared(Some(Arc::new(compare(&peers, &aliases)))))
            },
            || Done::Compared(None),
        );
    }

    pub(super) fn compared(&mut self, report: Option<Arc<CompatReport>>) {
        self.setup.comparing = false;
        if report.is_some() {
            self.setup.compat = report;
        }
        if self.setup.compare_again {
            self.compare_setups();
        }
        self.changed();
    }

    pub(super) fn set_aliases(&mut self, rules: Vec<AliasRule>) {
        self.disk.decide(move |shelf| {
            Some(match replace_aliases(&shelf.store, &rules) {
                Ok(stored) => Done::Aliases(stored),
                Err(error) => Done::Say(
                    Severity::Warning,
                    format!("The aliases were not changed: {error}."),
                ),
            })
        });
    }

    pub(super) fn aliases_changed(&mut self, rules: Vec<AliasRule>) {
        self.aliases = rules;
        self.compare_setups();
        self.changed_now();
    }

    pub(super) fn export_compat(&mut self, path: PathBuf, format: ReportFormat) {
        let Some(report) = self.setup.compat.clone() else {
            self.notice(
                Severity::Info,
                "There is no comparison yet. Wait until the setup scan has finished.",
            );
            return;
        };
        self.in_background(
            move || {
                let text = match format {
                    ReportFormat::Markdown => Ok(to_markdown(&report)),
                    ReportFormat::Json => to_json(&report).map_err(std::io::Error::from),
                };
                let saved = text.and_then(|text| std::fs::write(path, text));
                Some(saved_or_not("The report", saved))
            },
            crashed,
        );
    }

    // ----- checks -----

    pub(super) fn start_probe(&mut self) {
        let options = self.scan_options();
        self.in_background(move || Some(Done::Probed(health::probe(&options))), crashed);
    }

    pub(super) fn health(&self) -> Vec<HealthCheck> {
        vec![
            health::fl_studio(self.setup.manifest.as_deref()),
            self.setup.probed.script.clone(),
            health::midi_ports(self.fl.link),
            health::script_link(self.fl.link),
            self.setup.probed.network.clone(),
        ]
    }

    pub(super) fn change_script(&mut self, install: bool) {
        let options = self.scan_options();
        self.in_background(
            move || {
                let Some(user_data) = fl_user_data_dir(&options) else {
                    return Some(Done::Say(Severity::Warning, NO_USER_DATA.to_owned()));
                };
                Some(if install {
                    install_script(&user_data)
                } else {
                    uninstall_script(&user_data)
                })
            },
            crashed,
        );
    }

    // ----- settings -----

    /// Writes the current settings to the disk.
    pub(super) fn store_config(&self) {
        let config = self.config.clone();
        self.disk.save(
            "The settings only count until you close MixerLink, because they could not be saved",
            move |shelf| config.save(&shelf.dirs.config_file),
        );
    }

    pub(super) async fn save_config(&mut self, config: Config) {
        // A front end may send anything.
        if let Err(error) = config.validate() {
            self.notice(
                Severity::Warning,
                format!("The settings were not saved: {error}."),
            );
            return;
        }
        let old = std::mem::replace(&mut self.config, config);
        self.store_config();

        if old.sync_groups != self.config.sync_groups {
            self.bridge.configure(&self.config.sync_groups).await;
        }
        let (groups, rate) = (self.config.sync_groups.clone(), self.config.sync_rate_hz);
        let record = self.config.allow_remote_record;
        if let Some(live) = self.live_mut() {
            live.sync.engine.set_groups(groups);
            live.sync.engine.set_rate_hz(rate);
            live.sync.engine.set_allow_recording(record);
        }
        if old.jam_enabled && !self.config.jam_enabled {
            self.silence().await;
        }
        self.keyboard_settings(old.keyboard.as_deref()).await;
        if old.scan_dirs != self.config.scan_dirs
            || old.fl_user_data_dir != self.config.fl_user_data_dir
        {
            self.start_scan();
            self.start_probe();
        }
        self.follow_discovery_setting();
        self.refresh_own_setup().await;
        let next_time = old.display_name != self.config.display_name
            || old.port != self.config.port
            || old.mdns_enabled != self.config.mdns_enabled;
        if next_time && self.live().is_some() {
            self.notice(
                Severity::Info,
                "Settings saved. Your name, the port and the visibility of the room change with the next room.",
            );
        } else {
            self.notice(Severity::Info, "Settings saved.");
        }
        if old.display_name != self.config.display_name {
            self.compare_setups();
        }
    }

    // ----- backups -----

    pub(super) fn load_backups(&self) {
        let backups = self.backup_store.clone();
        self.in_background(move || list_backups(&backups), crashed);
    }

    pub(super) fn backups_loaded(&mut self, list: Vec<BackupInfo>) {
        self.setup.backups = list
            .into_iter()
            .map(|b| BackupView {
                id: b.id.as_str().to_owned(),
                original_name: b.original_name,
                created_unix_ms: b.created_unix_ms,
                size: b.size,
            })
            .collect();
        self.changed();
    }

    pub(super) fn restore_backup(&mut self, id: &str, destination: PathBuf) {
        let Ok(id) = BackupId::parse(id) else {
            self.notice(Severity::Warning, "There is no such backup.");
            return;
        };
        let backups = self.backup_store.clone();
        self.audit(AuditKind::BackupRestored, None, id.as_str());
        self.in_background(
            move || {
                Some(match backups.restore(&id, &destination) {
                    Ok(path) => Done::Say(
                        Severity::Info,
                        format!(
                            "The backup was saved as {}.",
                            path.file_name().unwrap_or_default().to_string_lossy()
                        ),
                    ),
                    Err(error) => Done::Say(
                        Severity::Warning,
                        format!("The backup was not restored: {error}."),
                    ),
                })
            },
            crashed,
        );
    }

    pub(super) fn delete_backup(&mut self, id: &str) {
        let Ok(id) = BackupId::parse(id) else {
            self.notice(Severity::Warning, "There is no such backup.");
            return;
        };
        let backups = self.backup_store.clone();
        self.audit(AuditKind::BackupDeleted, None, id.as_str());
        self.in_background(
            move || match backups.delete(&id) {
                Ok(()) => list_backups(&backups),
                Err(error) => Some(Done::Say(
                    Severity::Warning,
                    format!("The backup was not deleted: {error}."),
                )),
            },
            crashed,
        );
    }

    // ----- support log -----

    pub(super) fn export_support_log(&mut self, path: PathBuf) {
        let live = self.live();
        let facts = Facts {
            created_unix_ms: self.now_ms(),
            phase: self.phase(),
            role: live.map(super::room::Live::my_role),
            people: live.map_or(0, |live| live.roster.len()),
            health: self.health(),
            counters: self.bridge.counters(),
            capabilities: self.fl.capabilities.clone(),
            sync: live.map(|live| live.sync.engine.stats()),
            ops: live.map_or((0, 0), |live| (live.sync.ops_in, live.sync.ops_out)),
            config: self.config.clone(),
            manifest: self.setup.manifest.clone(),
            logs: self.logs.clone(),
        };
        self.in_background(
            move || {
                let saved = support::write(&facts, &path);
                Some(saved_or_not("The support log", saved))
            },
            crashed,
        );
    }

    pub(super) fn trusted_views(&self) -> Vec<crate::api::TrustedView> {
        self.trusted
            .values()
            .map(|d| crate::api::TrustedView {
                device: d.device,
                name: d.name.to_string(),
                last_seen_unix_ms: d.last_seen_unix_ms,
            })
            .collect()
    }
}

fn saved_or_not(what: &str, result: std::io::Result<()>) -> Done {
    match result {
        Ok(()) => Done::Say(Severity::Info, format!("{what} was saved.")),
        // Only the kind: the full error may contain the path.
        Err(error) => Done::Say(
            Severity::Warning,
            format!("{what} could not be saved: {}.", error.kind()),
        ),
    }
}

fn install_script(user_data: &std::path::Path) -> Done {
    match installer::install(user_data) {
        Ok(report) if report.written.is_empty() => Done::Say(
            Severity::Info,
            "The FL Studio script is already up to date.".to_owned(),
        ),
        Ok(report) => {
            let backup = if report.backup.is_some() {
                " The files that were there before are in a backup folder next to it."
            } else {
                ""
            };
            Done::ScriptChanged {
                kind: AuditKind::ScriptInstalled,
                text: format!("The FL Studio script was installed. Restart FL Studio.{backup}"),
            }
        }
        Err(error) => Done::Say(
            Severity::Warning,
            format!("The FL Studio script was not installed: {error}."),
        ),
    }
}

fn uninstall_script(user_data: &std::path::Path) -> Done {
    match installer::uninstall(user_data) {
        Ok(report) => {
            let kept = if report.kept.is_empty() {
                String::new()
            } else {
                format!(
                    " Files that were changed by hand stayed: {}.",
                    report.kept.join(", ")
                )
            };
            Done::ScriptChanged {
                kind: AuditKind::ScriptRemoved,
                text: format!("The FL Studio script was removed. Restart FL Studio.{kept}"),
            }
        }
        Err(error) => Done::Say(
            Severity::Warning,
            format!("The FL Studio script was not removed: {error}."),
        ),
    }
}
