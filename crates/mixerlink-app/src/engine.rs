//! Starting and stopping.

use crate::api::{AppCommand, AppSnapshot, Backend, BannedView};
use crate::coordinator::{Coordinator, Parts};
use crate::disk::{Disk, Shelf};
use crate::env::EnvSettings;
use crate::published::Published;
use crate::{AppError, LogLevel, logging};
use mixerlink_crypto::DeviceIdentity;
use mixerlink_fl_bridge::{
    BridgeError, FrameSink, LOOK_EVERY, MidiPorts, MidirPorts, OnFrame, PortList, TO_FL, Timing,
};
use mixerlink_proto::DeviceId;
use mixerlink_proto::compat::Severity;
use mixerlink_scanner::ScanRoots;
use mixerlink_store::{
    AuditKind, BackupLimits, Backups, Config, DataDirs, IdentityFile, IdentityOutcome, LoadOutcome,
    OpenOutcome, Store,
};
use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::runtime::Runtime;
use tokio::sync::{Notify, mpsc};
use tracing_appender::non_blocking::WorkerGuard;

const COMMAND_QUEUE: usize = 256;
const WORKER_THREADS: usize = 2;
/// Closing the room, the MIDI ports and the database normally takes far less.
const STOP_LIMIT: Duration = Duration::from_secs(8);

/// Milliseconds since 1970.
pub type Clock = Arc<dyn Fn() -> u64 + Send + Sync>;

/// How to start. The default is the real thing; tests and the simulator replace parts.
#[derive(Clone)]
pub struct EngineOptions {
    /// Instead of `%LOCALAPPDATA%\MixerLink`.
    pub data_dir: Option<PathBuf>,
    pub ports: Arc<dyn MidiPorts>,
    pub bridge_timing: Timing,
    /// How often to look for MIDI keyboards.
    pub keyboard_every: Duration,
    /// Where to look for FL Studio and plugins. `None` = on this PC.
    pub scan_roots: Option<ScanRoots>,
    /// Address for hosting, instead of all network cards and the port in the settings.
    /// A port given with `CreateRoom` still counts.
    pub bind: Option<SocketAddr>,
    /// Port for hosting, instead of the one in the settings.
    pub port: Option<u16>,
    pub clock: Clock,
    /// `false` switches room discovery off, whatever the settings say.
    pub mdns: bool,
    /// `None` = no log file. A program can only have one log file at a time.
    pub log_level: Option<LogLevel>,
}

impl std::fmt::Debug for EngineOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EngineOptions")
            .field("bind", &self.bind)
            .field("port", &self.port)
            .field("mdns", &self.mdns)
            .field("log_level", &self.log_level)
            .finish_non_exhaustive()
    }
}

impl Default for EngineOptions {
    fn default() -> Self {
        Self {
            data_dir: None,
            ports: Arc::new(MidirPorts),
            bridge_timing: Timing::default(),
            keyboard_every: LOOK_EVERY,
            scan_roots: None,
            bind: None,
            port: None,
            clock: Arc::new(system_time_ms),
            mdns: true,
            log_level: Some(LogLevel::default()),
        }
    }
}

impl EngineOptions {
    /// The defaults, changed by the `MIXERLINK_*` environment variables.
    pub fn from_env() -> Result<Self, AppError> {
        let env = EnvSettings::read()?;
        Ok(Self {
            data_dir: env.data_dir,
            port: env.port,
            mdns: !env.disable_mdns,
            log_level: Some(env.log_level),
            ..Self::default()
        })
    }
}

fn unknown_ban(device: DeviceId) -> (DeviceId, BannedView) {
    let view = BannedView {
        device,
        name: "Unknown".to_owned(),
        banned_unix_ms: 0,
    };
    (device, view)
}

fn system_time_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// No MIDI at all: MixerLink then runs without FL Studio.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoMidiPorts;

impl MidiPorts for NoMidiPorts {
    fn list(&self) -> Result<PortList, BridgeError> {
        Ok(PortList::default())
    }
    fn open(&self, _: OnFrame) -> Result<Box<dyn FrameSink>, BridgeError> {
        Err(BridgeError::PortMissing(TO_FL))
    }
}

/// Becomes true when the coordinator has ended, in whatever way.
#[derive(Default)]
struct Finished {
    done: Mutex<bool>,
    changed: Condvar,
}

impl Finished {
    fn wait(&self) -> bool {
        let done = self.done.lock().unwrap_or_else(PoisonError::into_inner);
        let (done, _) = self
            .changed
            .wait_timeout_while(done, STOP_LIMIT, |done| !*done)
            .unwrap_or_else(PoisonError::into_inner);
        *done
    }
}

struct FinishOnDrop(Arc<Finished>);

impl Drop for FinishOnDrop {
    fn drop(&mut self) {
        *self.0.done.lock().unwrap_or_else(PoisonError::into_inner) = true;
        self.0.changed.notify_all();
    }
}

/// The running engine. Dropping it leaves the room, releases FL Studio and saves everything;
/// that takes a few seconds at most.
pub struct Engine {
    published: Arc<Published>,
    commands: mpsc::Sender<AppCommand>,
    stop: Arc<Notify>,
    finished: Arc<Finished>,
    runtime: Option<Runtime>,
    _log: Option<WorkerGuard>,
}

impl std::fmt::Debug for Engine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Engine").finish_non_exhaustive()
    }
}

impl Engine {
    /// Opens the data folder and starts the background work. Blocks for a moment.
    pub fn start(options: EngineOptions) -> Result<Self, AppError> {
        let dirs = DataDirs::locate(options.data_dir.as_deref())?;
        dirs.create()?;
        let log = options
            .log_level
            .and_then(|level| logging::start(&dirs.logs, level));

        let mut greeting = Greeting::default();
        // The database comes first: opening it proves that no other MixerLink is running.
        let (store, opened) = Store::open(&dirs.database)?;
        if let OpenOutcome::Recovered { .. } = opened {
            greeting.audit.push(AuditKind::StorageRecovered);
            greeting.notices.push((
                Severity::Problem,
                "The database was damaged. It was set aside and a new one was made. Remembered devices, bans and aliases are gone, so ban unwanted devices again."
                    .to_owned(),
            ));
        }
        let (config, loaded) = Config::load(&dirs.config_file)?;
        if let LoadOutcome::Reset { reason, .. } = loaded {
            greeting.notices.push((
                Severity::Warning,
                format!(
                    "The settings could not be used: {reason}. The old file was kept next to the new one, and the standard settings are active."
                ),
            ));
        }
        let identity = load_identity(&dirs, &mut greeting)?;
        let backups = Backups::open(&dirs.backups, BackupLimits::default())?;
        let trusted = store.trusted_devices()?;
        // The bare ids decide who is banned, so a ban counts even if its details are damaged.
        let mut banned: BTreeMap<DeviceId, BannedView> =
            store.banned_ids()?.into_iter().map(unknown_ban).collect();
        for row in store.banned_devices()? {
            if let Some(view) = banned.get_mut(&row.device) {
                view.name = row.name.to_string();
                view.banned_unix_ms = row.banned_unix_ms;
            }
        }
        let aliases = store.aliases()?;

        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(WORKER_THREADS)
            .thread_name("mixerlink")
            .enable_all()
            .build()
            .map_err(|e| AppError::Runtime(e.kind()))?;
        let logs = dirs.logs.clone();
        let (disk, disk_done) =
            Disk::start(Shelf { store, dirs }).map_err(|e| AppError::Runtime(e.kind()))?;

        let published = Arc::new(Published::default());
        let stop = Arc::new(Notify::new());
        let finished = Arc::new(Finished::default());
        let (commands, command_rx) = mpsc::channel(COMMAND_QUEUE);
        let parts = Parts {
            options,
            published: Arc::clone(&published),
            commands: command_rx,
            stop: Arc::clone(&stop),
            disk,
            disk_done,
            identity,
            config,
            trusted,
            banned,
            aliases,
            backups,
            logs,
            greeting,
        };
        let guard = FinishOnDrop(Arc::clone(&finished));
        {
            // The FL Studio link starts its own task, which needs the runtime.
            let _inside = runtime.enter();
            let coordinator = Coordinator::new(parts);
            runtime.spawn(async move {
                let _guard = guard;
                coordinator.run().await;
            });
        }
        tracing::info!(version = env!("CARGO_PKG_VERSION"), "MixerLink started");
        Ok(Self {
            published,
            commands,
            stop,
            finished,
            runtime: Some(runtime),
            _log: log,
        })
    }

    /// Stops and waits until everything is closed and saved. `false` if that took too long.
    pub fn shutdown(&self) -> bool {
        self.stop.notify_one();
        self.finished.wait()
    }
}

impl Backend for Engine {
    fn snapshot(&self) -> Arc<AppSnapshot> {
        self.published.get()
    }

    fn send(&self, command: AppCommand) {
        match self.commands.try_send(command) {
            Ok(()) => {}
            Err(mpsc::error::TrySendError::Full(_)) => self.published.count_lost_command(),
            Err(mpsc::error::TrySendError::Closed(_)) => {
                tracing::debug!("a command came after the shutdown");
            }
        }
    }

    fn on_change(&self, wake: Box<dyn Fn() + Send + Sync>) {
        self.published.on_change(wake);
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        if !self.shutdown() {
            tracing::error!("stopping took too long");
        }
        if let Some(runtime) = self.runtime.take() {
            // Does not wait, so it is also allowed inside another async runtime.
            runtime.shutdown_background();
        }
    }
}

/// What happened while starting, told to the user as soon as there is a window.
#[derive(Debug, Default)]
pub(crate) struct Greeting {
    pub notices: Vec<(Severity, String)>,
    pub audit: Vec<AuditKind>,
}

/// A damaged key is never replaced: that would make this PC a stranger to everybody who
/// remembers it. Until the user decides, a key that is not saved is used.
fn load_identity(
    dirs: &DataDirs,
    greeting: &mut Greeting,
) -> Result<Arc<DeviceIdentity>, AppError> {
    let file = IdentityFile::new(&dirs.identity);
    let stored = file.load_or_create(|| DeviceIdentity::generate().map(|(_, bytes)| bytes));
    let problem = match stored {
        Ok((bytes, outcome)) => match DeviceIdentity::from_pkcs8(&bytes) {
            Ok(identity) => {
                if outcome == IdentityOutcome::Created {
                    greeting.audit.push(AuditKind::DeviceKeyCreated);
                }
                return Ok(Arc::new(identity));
            }
            Err(error) => error.to_string(),
        },
        Err(error) => error.to_string(),
    };
    tracing::error!(problem, "the device key cannot be used");
    greeting.notices.push((
        Severity::Problem,
        "This PC's device key (device.key in the MixerLink data folder) cannot be read, so a temporary one is used until you close MixerLink. Hosts who remember this PC will ask again. Restore the file from a backup, or delete it to get a new key."
            .to_owned(),
    ));
    let (identity, _) = DeviceIdentity::generate().map_err(|_| AppError::DeviceKey)?;
    Ok(Arc::new(identity))
}
