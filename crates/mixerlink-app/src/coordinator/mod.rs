//! The task that owns all state.
//!
//! It waits for the next thing to happen (a command, a network or FL Studio event, a
//! finished job, a timer), updates the state, and publishes a new snapshot when something
//! visible changed. Slow work runs elsewhere and reports back with a [`Done`] message.
//!
//! * `room`: opening, joining, leaving, reconnecting, and the host's decisions
//! * `live`: edits, snapshots and everything about the FL Studio link
//! * `notes`: live notes, played by others and on the user's own keyboard
//! * `files`: offers and transfers
//! * `setup`: scans, comparison, checks, settings, backups, exports
//! * `view`: turns the state into an `AppSnapshot`

mod files;
mod live;
mod notes;
mod room;
mod setup;
mod view;

use crate::api::{ActivityKind, AppCommand, BannedView, DiscoveredRoom};
use crate::disk::Disk;
use crate::engine::{EngineOptions, Greeting};
use crate::feed::Feed;
use crate::published::Published;
use crate::transfer::{Pulled, TransferError};
use mixerlink_assets::{AssetError, Offered};
use mixerlink_crypto::DeviceIdentity;
use mixerlink_fl_bridge::{Bridge, BridgeEvent, Keyboard, KeyboardEvent};
use mixerlink_net::{NetError, NetEvent, Room, discovery};
use mixerlink_proto::compat::{AliasRule, CompatReport, Severity};
use mixerlink_proto::control::Note;
use mixerlink_proto::daw::LockTarget;
use mixerlink_proto::manifest::SetupManifest;
use mixerlink_proto::{DeviceId, PeerId};
use mixerlink_store::{AuditKind, BackupInfo, Backups, Config, TrustedDevice};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::ops::ControlFlow;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Notify, mpsc};
use tokio::task::JoinHandle;
use tokio::time::{Instant, sleep_until, timeout};

/// At most about 30 snapshots per second.
const PUBLISH_GAP: Duration = Duration::from_millis(33);
/// How often counters and connection quality are refreshed.
const STATS_EVERY: Duration = Duration::from_secs(2);
const PROGRESS_EVERY: Duration = Duration::from_millis(250);
const DONE_QUEUE: usize = 256;
const CLOSE_LIMIT: Duration = Duration::from_secs(3);
const FAR_AWAY: Duration = Duration::from_secs(3_600);

/// What the coordinator starts with.
pub(crate) struct Parts {
    pub options: EngineOptions,
    pub published: Arc<Published>,
    pub commands: mpsc::Receiver<AppCommand>,
    pub stop: Arc<Notify>,
    pub disk: Disk,
    pub disk_done: mpsc::Receiver<Done>,
    pub identity: Arc<DeviceIdentity>,
    pub config: Config,
    pub trusted: Vec<TrustedDevice>,
    pub banned: BTreeMap<DeviceId, BannedView>,
    pub aliases: Vec<AliasRule>,
    pub backups: Backups,
    pub logs: PathBuf,
    pub greeting: Greeting,
}

/// A finished background job.
pub(crate) enum Done {
    Say(Severity, String),
    Opened {
        attempt: u64,
        result: Result<Box<room::Opened>, String>,
    },
    Connected {
        attempt: u64,
        result: Result<(Room, mpsc::Receiver<NetEvent>), NetError>,
    },
    Aliases(Vec<AliasRule>),
    Backups(Vec<BackupInfo>),
    /// `None`: the scan failed or was cancelled.
    Scanned(Option<Box<SetupManifest>>),
    Compared(Option<Arc<CompatReport>>),
    Probed(crate::health::Probed),
    /// The script was installed or removed.
    ScriptChanged {
        kind: AuditKind,
        text: String,
    },
    Pong(Option<Duration>),
    Prepared {
        attempt: u64,
        note: Note,
        result: Result<Box<Offered>, AssetError>,
    },
    Pulled {
        job: u64,
        result: Result<Pulled, TransferError>,
    },
    Sent {
        job: u64,
        result: Result<(), TransferError>,
    },
}

/// Allows `max` things per `window`.
#[derive(Debug)]
struct Limiter {
    hits: VecDeque<Instant>,
    max: usize,
    window: Duration,
}

impl Limiter {
    fn new(max: usize, window: Duration) -> Self {
        Self {
            hits: VecDeque::new(),
            max,
            window,
        }
    }

    fn allow(&mut self) -> bool {
        self.allow_at(Instant::now())
    }

    /// Nothing happened during the last window.
    fn is_quiet(&self) -> bool {
        self.hits
            .back()
            .is_none_or(|at| at.elapsed() >= self.window)
    }

    fn allow_at(&mut self, now: Instant) -> bool {
        let window = self.window;
        self.hits
            .retain(|at| now.saturating_duration_since(*at) < window);
        let ok = self.hits.len() < self.max;
        if ok {
            self.hits.push_back(now);
        }
        ok
    }
}

pub(crate) struct Coordinator {
    options: EngineOptions,
    published: Arc<Published>,
    commands: mpsc::Receiver<AppCommand>,
    stop: Arc<Notify>,
    disk: Disk,
    disk_done: mpsc::Receiver<Done>,
    done: mpsc::Sender<Done>,
    done_rx: mpsc::Receiver<Done>,
    bridge: Arc<Bridge>,
    bridge_events: mpsc::Receiver<BridgeEvent>,
    keyboard_events: mpsc::Receiver<KeyboardEvent>,
    identity: Arc<DeviceIdentity>,
    backup_store: Backups,
    logs: PathBuf,

    config: Config,
    trusted: BTreeMap<DeviceId, TrustedDevice>,
    banned: BTreeMap<DeviceId, BannedView>,
    aliases: Vec<AliasRule>,
    feed: Feed,
    fl: live::FlStudio,
    notes: notes::LiveNotes,
    setup: setup::Setup,

    /// Raised for every new or abandoned attempt, so late answers can be recognised.
    attempt: u64,
    stage: room::Stage,
    net_events: Option<mpsc::Receiver<NetEvent>>,
    /// The previous room while it is being closed.
    closing: Option<JoinHandle<()>>,
    browser: Option<discovery::Browser>,
    found_events: Option<mpsc::Receiver<discovery::DiscoveryEvent>>,
    discovered: Vec<DiscoveredRoom>,

    /// These three outlive a room.
    paused: bool,
    dry_run: bool,
    locks: BTreeSet<LockTarget>,
    warned_about_flp: bool,
    /// Number of the newest transfer.
    next_job: u64,
    hints: Limiter,

    publish_at: Option<Instant>,
    last_published: Instant,
    next_stats: Instant,
    next_progress: Instant,
}

impl Coordinator {
    /// Must be called inside the runtime.
    pub fn new(parts: Parts) -> Self {
        let (bridge, bridge_events) = Bridge::start_with(
            Arc::clone(&parts.options.ports),
            env!("CARGO_PKG_VERSION"),
            parts.options.bridge_timing,
        );
        let (keyboard, keyboard_events) = Keyboard::start(
            Arc::clone(&parts.options.ports),
            parts.options.keyboard_every,
        );
        keyboard.listen_to(parts.config.keyboard.clone());
        let (done, done_rx) = mpsc::channel(DONE_QUEUE);
        let now = Instant::now();
        let mut this = Self {
            options: parts.options,
            published: parts.published,
            commands: parts.commands,
            stop: parts.stop,
            disk: parts.disk,
            disk_done: parts.disk_done,
            done,
            done_rx,
            bridge: Arc::new(bridge),
            bridge_events,
            keyboard_events,
            identity: parts.identity,
            backup_store: parts.backups,
            logs: parts.logs,
            dry_run: parts.config.start_in_dry_run,
            config: parts.config,
            trusted: parts.trusted.into_iter().map(|d| (d.device, d)).collect(),
            banned: parts.banned,
            aliases: parts.aliases,
            feed: Feed::default(),
            fl: live::FlStudio::default(),
            notes: notes::LiveNotes::new(keyboard),
            setup: setup::Setup::default(),
            attempt: 0,
            stage: room::Stage::Idle,
            net_events: None,
            closing: None,
            browser: None,
            found_events: None,
            discovered: Vec::new(),
            paused: false,
            locks: BTreeSet::new(),
            warned_about_flp: false,
            next_job: 0,
            hints: Limiter::new(1, Duration::from_secs(3)),
            publish_at: None,
            last_published: now,
            next_stats: now,
            next_progress: now,
        };
        for (severity, text) in parts.greeting.notices {
            this.notice(severity, text);
        }
        for kind in parts.greeting.audit {
            this.audit(kind, None, "");
        }
        this.start_scan();
        this.start_probe();
        this.load_backups();
        this.follow_discovery_setting();
        this.publish();
        this
    }

    pub async fn run(mut self) {
        self.bridge.configure(&self.config.sync_groups).await;
        loop {
            self.run_engine().await;
            self.share_status().await;
            self.publish_if_due();
            let wake = self.next_wake();
            tokio::select! {
                () = self.stop.notified() => break,
                Some(command) = self.commands.recv() => {
                    if self.command(command).await.is_break() {
                        break;
                    }
                }
                event = next(&mut self.net_events) => self.net_event(event).await,
                Some(event) = self.bridge_events.recv() => self.bridge_event(event).await,
                Some(event) = self.keyboard_events.recv() => self.keyboard_event(event).await,
                Some(done) = self.disk_done.recv() => self.job_done(done).await,
                Some(done) = self.done_rx.recv() => self.job_done(done).await,
                found = next(&mut self.found_events) => self.discovery(found),
                () = sleep_until(wake) => self.timers().await,
            }
        }
        self.finish().await;
    }

    async fn finish(mut self) {
        self.setup.cancel_scan();
        self.end_room().await;
        self.publish();
        let closing = self.closing.take();
        let bridge = Arc::try_unwrap(self.bridge);
        let close = async {
            if let Some(task) = closing {
                let _ = timeout(CLOSE_LIMIT, task).await;
            }
        };
        let release = async {
            // Fails only while a ping is waiting; then the last owner ends the link.
            if let Ok(bridge) = bridge {
                bridge.stop().await;
            }
        };
        tokio::join!(close, release);
        // Without a reader the disk thread cannot get stuck on its last messages.
        drop(self.disk_done);
        let disk = self.disk;
        let _ = tokio::task::spawn_blocking(move || disk.finish()).await;
        tracing::info!("MixerLink stopped");
    }

    async fn command(&mut self, command: AppCommand) -> ControlFlow<()> {
        use AppCommand as C;
        match command {
            C::Shutdown => return ControlFlow::Break(()),
            C::CreateRoom {
                name,
                port,
                default_role,
            } => self.create_room(&name, port, default_role),
            C::JoinInvite(text) => self.join_invite(&text),
            C::JoinAddress { addr, code } => self.join_address(vec![addr], &code),
            C::JoinDiscovered { room, code } => self.join_discovered(room, &code),
            C::LeaveRoom => self.leave_room().await,
            C::Approve {
                device,
                role,
                remember,
            } => self.approve(device, role, remember).await,
            C::Deny { device } => self.deny(device).await,
            C::SetRole { peer, role } => self.set_role(peer, role).await,
            C::Kick(peer) => self.remove_peer(peer, false).await,
            C::Ban(peer) => self.remove_peer(peer, true).await,
            C::ForgetDevice(device) => self.forget_device(device),
            C::Unban(device) => self.unban_device(device),
            C::SetPaused(on) => self.set_paused(on).await,
            C::SetDryRun(on) => self.set_dry_run(on).await,
            C::SetLock { target, locked } => self.set_lock(target, locked),
            C::ResolveSnapshot { apply } => self.resolve_snapshot(apply),
            C::UndoLastRemoteBatch => self.undo().await,
            C::SendNote(text) => self.send_note(text).await,
            C::Rescan => self.start_scan(),
            C::SetAliases(rules) => self.set_aliases(rules),
            C::ExportCompat { path, format } => self.export_compat(path, format),
            C::OfferCheckpoint { path, note } => self.offer_checkpoint(path, &note),
            C::OfferSamples(paths) => self.offer_samples(paths),
            C::WithdrawOffer(id) => self.withdraw_offer(id).await,
            C::AcceptOffer { offer, folder } => self.accept_offer(offer, folder),
            C::DeclineOffer(id) => self.decline_offer(id).await,
            C::CancelTransfer(id) => self.cancel_transfer(id),
            C::AskEveryoneToPull(id) => self.ask_everyone_to_pull(id).await,
            C::RestoreBackup { id, destination } => self.restore_backup(&id, destination),
            C::DeleteBackup { id } => self.delete_backup(&id),
            C::InstallScript => self.change_script(true),
            C::UninstallScript => self.change_script(false),
            C::ReconnectBridge => self.bridge.reconnect(),
            C::PingBridge => self.ping_bridge(),
            C::RefreshHealth => self.start_probe(),
            C::ExportSupportLog { path } => self.export_support_log(path),
            C::SaveConfig(config) => self.save_config(*config).await,
            C::DismissNotice(id) => {
                self.feed.dismiss(id);
                self.changed_now();
            }
        }
        ControlFlow::Continue(())
    }

    async fn job_done(&mut self, done: Done) {
        match done {
            Done::Say(severity, text) => self.notice(severity, text),
            Done::Opened { attempt, result } => self.room_opened(attempt, result).await,
            Done::Connected { attempt, result } => self.connected(attempt, result),
            Done::Aliases(rules) => self.aliases_changed(rules),
            Done::Backups(list) => self.backups_loaded(list),
            Done::Scanned(manifest) => self.scan_finished(manifest).await,
            Done::Compared(report) => self.compared(report),
            Done::Probed(probed) => {
                self.setup.probed = probed;
                self.changed();
            }
            Done::ScriptChanged { kind, text } => {
                self.audit(kind, None, "");
                self.notice(Severity::Info, text);
                self.start_probe();
            }
            Done::Pong(answer) => self.pong(answer),
            Done::Prepared {
                attempt,
                note,
                result,
            } => self.offer_prepared(attempt, note, result).await,
            Done::Pulled { job, result } => self.pulled(job, result),
            Done::Sent { job, result } => self.sent(job, &result),
        }
    }

    // ----- timers -----

    fn next_wake(&self) -> Instant {
        let mut wake = Instant::now() + FAR_AWAY;
        let mut consider = |at: Option<Instant>| wake = at.map_or(wake, |at| at.min(wake));
        consider(self.publish_at);
        consider(self.notes.wake_at());
        consider(self.has_stats().then_some(self.next_stats));
        consider(self.transfers_running().then_some(self.next_progress));
        for at in self.room_timers() {
            consider(at);
        }
        wake
    }

    async fn timers(&mut self) {
        let now = Instant::now();
        self.send_knobs(now).await;
        if self.has_stats() && now >= self.next_stats {
            self.next_stats = now + STATS_EVERY;
            self.check_table();
            self.changed();
        }
        if self.transfers_running() && now >= self.next_progress {
            self.next_progress = now + PROGRESS_EVERY;
            self.changed();
        }
        self.run_room_timers(now).await;
    }

    // ----- helpers for all parts -----

    fn now_ms(&self) -> u64 {
        (self.options.clock)()
    }

    /// Something visible changed.
    fn changed(&mut self) {
        let at = self.last_published + PUBLISH_GAP;
        self.publish_at = Some(self.publish_at.map_or(at, |old| old.min(at)));
    }

    /// Something important changed: show it without delay.
    fn changed_now(&mut self) {
        self.publish_at = Some(Instant::now());
    }

    fn publish_if_due(&mut self) {
        let lost = self.published.take_lost_commands();
        if lost > 0 {
            self.notice(
                Severity::Warning,
                "MixerLink was too busy and ignored a click. Try it again.",
            );
        }
        if self.publish_at.is_some_and(|at| at <= Instant::now()) {
            self.publish();
        }
    }

    fn publish(&mut self) {
        self.publish_at = None;
        self.last_published = Instant::now();
        let snapshot = self.view();
        self.published.set(snapshot);
    }

    fn notice(&mut self, severity: Severity, text: impl Into<String>) {
        self.feed.notice(severity, text.into());
        self.changed_now();
    }

    fn log(&mut self, peer: Option<PeerId>, kind: ActivityKind) {
        let now = self.now_ms();
        self.feed.log(now, peer, kind);
        self.changed();
    }

    fn info(&mut self, text: impl Into<String>) {
        self.log(None, ActivityKind::Info(text.into()));
    }

    fn warn(&mut self, text: impl Into<String>) {
        self.log(None, ActivityKind::Warning(text.into()));
    }

    fn audit(&self, kind: AuditKind, device: Option<DeviceId>, detail: &str) {
        self.disk.audit(self.now_ms(), kind, device, detail);
    }

    /// Shows a short text in FL Studio, but not a stream of them.
    async fn hint(&mut self, text: &str) {
        if self.hints.allow() {
            self.bridge.hint(text).await;
        }
    }

    /// Runs slow work on another thread. `failed` is reported if it crashes.
    fn in_background(
        &self,
        work: impl FnOnce() -> Option<Done> + Send + 'static,
        failed: fn() -> Done,
    ) {
        let done = self.done.clone();
        tokio::spawn(async move {
            let result = tokio::task::spawn_blocking(work).await;
            if let Some(message) = result.unwrap_or_else(|_| Some(failed())) {
                let _ = done.send(message).await;
            }
        });
    }
}

/// The usual `failed` for [`Coordinator::in_background`].
fn crashed() -> Done {
    Done::Say(
        Severity::Problem,
        "An internal problem stopped this action. A support log helps to find out why.".to_owned(),
    )
}

/// The next event, or `None` when the channel ended. Waits forever without a channel.
async fn next<T>(events: &mut Option<mpsc::Receiver<T>>) -> Option<T> {
    match events {
        Some(events) => events.recv().await,
        None => std::future::pending().await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limiter_opens_again_after_the_window() {
        let mut limiter = Limiter::new(2, Duration::from_secs(10));
        let start = Instant::now();
        assert!(limiter.allow_at(start) && limiter.allow_at(start));
        assert!(!limiter.allow_at(start + Duration::from_secs(9)));
        assert!(limiter.allow_at(start + Duration::from_secs(11)));
    }
}
