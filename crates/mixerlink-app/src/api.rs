//! The only interface between the engine and its front ends.
//!
//! A front end reads an immutable [`AppSnapshot`] as often as it likes and sends
//! [`AppCommand`]s. It never touches the network, FL Studio or the disk itself.

pub use mixerlink_fl_bridge::KeyboardState;
use mixerlink_proto::bridge::Capabilities;
use mixerlink_proto::compat::{AliasRule, CompatReport, Severity};
use mixerlink_proto::control::{DisplayName, FileOffer, Note, PeerStatus, Role, RoomName};
pub use mixerlink_proto::daw::LockTarget;
use mixerlink_proto::daw::ParamKey;
use mixerlink_proto::invite::RoomCode;
use mixerlink_proto::manifest::SetupManifest;
use mixerlink_proto::{DeviceId, OfferId, PeerId, RoomId};
use mixerlink_store::Config;
pub use mixerlink_sync::EditOutcome;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

/// Implemented by the real engine and by the demo.
pub trait Backend: Send + Sync {
    /// Cheap; call once per UI frame.
    fn snapshot(&self) -> Arc<AppSnapshot>;
    /// Never blocks. Problems come back as [`Notice`]s.
    fn send(&self, command: AppCommand);
    /// Called from any thread whenever a new snapshot is ready.
    fn on_change(&self, wake: Box<dyn Fn() + Send + Sync>);
}

#[derive(Debug, Clone, Default)]
pub struct AppSnapshot {
    /// True when everything shown is made up.
    pub demo: bool,
    pub phase: Phase,
    pub room: Option<RoomView>,
    pub me: Option<PeerId>,
    /// This PC's device number. People compare it when somebody asks to join.
    pub my_device: Option<DeviceId>,
    pub my_role: Option<Role>,
    /// Everyone in the room, local user included.
    pub peers: Vec<PeerView>,
    /// People waiting for the host's approval (host only).
    pub pending: Vec<PendingView>,
    pub discovered: Vec<DiscoveredRoom>,
    pub bridge: BridgeView,
    pub keyboard: KeyboardView,
    pub sync: SyncView,
    /// Newest last, at most [`MAX_ACTIVITY`].
    pub activity: Arc<Vec<ActivityItem>>,
    pub scan: ScanView,
    pub compat: Option<Arc<CompatReport>>,
    pub aliases: Vec<AliasRule>,
    pub offers: Vec<OfferView>,
    pub backups: Vec<BackupView>,
    pub health: Vec<HealthCheck>,
    pub trusted: Vec<TrustedView>,
    pub banned: Vec<BannedView>,
    pub config: Config,
    /// Messages for the user, newest last.
    pub notices: Vec<Notice>,
}

pub const MAX_ACTIVITY: usize = 500;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Phase {
    #[default]
    Idle,
    Opening,
    Hosting,
    Connecting,
    /// Room code accepted; waiting for the host to click Approve.
    WaitingForApproval,
    Joined,
    /// Connection lost; retrying automatically.
    Reconnecting,
}

impl Phase {
    #[must_use]
    pub const fn in_room(self) -> bool {
        matches!(self, Self::Hosting | Self::Joined | Self::Reconnecting)
    }
}

#[derive(Debug, Clone)]
pub struct RoomView {
    pub id: RoomId,
    pub name: RoomName,
    /// Host only.
    pub code: Option<RoomCode>,
    /// Host only: full invite string for copy/QR.
    pub invite: Option<String>,
    pub addrs: Vec<SocketAddr>,
}

#[derive(Debug, Clone)]
pub struct PeerView {
    pub id: PeerId,
    pub device: DeviceId,
    pub name: DisplayName,
    pub role: Role,
    pub is_me: bool,
    /// Index into the UI's peer colour palette.
    pub color: u8,
    pub status: PeerStatus,
    pub rtt_ms: Option<u32>,
    pub loss_permille: Option<u16>,
    pub trusted: bool,
}

#[derive(Debug, Clone)]
pub struct PendingView {
    pub device: DeviceId,
    pub name: DisplayName,
    pub addr: SocketAddr,
    /// This device was remembered in an earlier session.
    pub trusted: bool,
    /// Somebody else in the room, waiting, or remembered has the same name.
    pub name_in_use: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredRoom {
    pub id: RoomId,
    pub name: RoomName,
    pub addrs: Vec<SocketAddr>,
    /// The room runs a protocol version we can talk to.
    pub compatible: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BridgeState {
    /// The two virtual MIDI ports do not exist.
    #[default]
    PortsMissing,
    /// Ports exist but another program holds them.
    PortsBusy,
    /// Ports are open; the FL Studio script has not answered yet.
    WaitingForScript,
    Connected,
}

#[derive(Debug, Clone, Default)]
pub struct BridgeView {
    pub state: BridgeState,
    pub capabilities: Option<Capabilities>,
    pub last_ping_ms: Option<f32>,
    pub frames_in: u64,
    pub frames_out: u64,
    /// Damaged or foreign frames that were ignored.
    pub frames_bad: u64,
}

/// The MIDI keyboard for sending live notes. [`Config::keyboard`] says which one is wanted.
#[derive(Debug, Clone, Default)]
pub struct KeyboardView {
    /// Names of the keyboards that are plugged in.
    pub found: Vec<String>,
    pub state: KeyboardState,
}

#[derive(Debug, Clone, Default)]
pub struct SyncView {
    pub paused: bool,
    pub dry_run: bool,
    pub locks: Vec<LockTarget>,
    /// Set after joining when the room's state differs from the open project: the
    /// number of controls that would change. Nothing is written until the user
    /// answers with [`AppCommand::ResolveSnapshot`].
    pub pending_snapshot: Option<usize>,
    /// Number of remote batches that can be reverted.
    pub undo_depth: usize,
    pub ops_in: u64,
    pub ops_out: u64,
    /// Unix milliseconds of the last edit in either direction.
    pub last_activity_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ActivityItem {
    pub at_unix_ms: u64,
    /// `None` = MixerLink itself.
    pub peer: Option<PeerId>,
    pub kind: ActivityKind,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ActivityKind {
    Edit {
        key: ParamKey,
        old: Option<String>,
        new: String,
        outcome: EditOutcome,
    },
    Note(String),
    Info(String),
    Warning(String),
}

#[derive(Debug, Clone, Default)]
pub struct ScanView {
    pub running: bool,
    /// Exactly what is shared with the room, after privacy redaction.
    pub manifest: Option<Arc<SetupManifest>>,
    pub finished_unix_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum TransferState {
    /// Waiting for a decision, here or on the other side.
    Offered,
    Declined,
    Active {
        done: u64,
        total: u64,
    },
    /// Verified and saved.
    Finished {
        path: PathBuf,
    },
    Failed(String),
    Withdrawn,
}

#[derive(Debug, Clone)]
pub struct OfferView {
    pub offer: FileOffer,
    pub mine: bool,
    pub state: TransferState,
    /// The host asked everyone to pull this one.
    pub requested_by_host: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupView {
    /// File name inside the backup folder; also its id.
    pub id: String,
    pub original_name: String,
    pub created_unix_ms: u64,
    pub size: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HealthState {
    Ok,
    Warning,
    Failed,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HealthId {
    FlStudio,
    FlScript,
    MidiPorts,
    ScriptLink,
    NetworkProfile,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HealthCheck {
    pub id: HealthId,
    pub state: HealthState,
    pub title: String,
    pub detail: String,
    /// What to do about it, in plain words.
    pub fix: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustedView {
    pub device: DeviceId,
    pub name: String,
    pub last_seen_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BannedView {
    pub device: DeviceId,
    pub name: String,
    /// 0 if unknown.
    pub banned_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    pub id: u64,
    pub severity: Severity,
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReportFormat {
    Markdown,
    Json,
}

#[derive(Debug, Clone)]
pub enum AppCommand {
    // Room
    CreateRoom {
        name: String,
        port: Option<u16>,
        default_role: Role,
    },
    /// Full invite string (`MXLK1-...`).
    JoinInvite(String),
    JoinAddress {
        addr: SocketAddr,
        code: String,
    },
    JoinDiscovered {
        room: RoomId,
        code: String,
    },
    LeaveRoom,
    // Host controls
    Approve {
        device: DeviceId,
        role: Role,
        remember: bool,
    },
    Deny {
        device: DeviceId,
    },
    SetRole {
        peer: PeerId,
        role: Role,
    },
    Kick(PeerId),
    Ban(PeerId),
    AskEveryoneToPull(OfferId),
    // Live sync
    SetPaused(bool),
    SetDryRun(bool),
    SetLock {
        target: LockTarget,
        locked: bool,
    },
    /// Answer to [`SyncView::pending_snapshot`]: take over the room's values, or keep
    /// mine and only follow new changes.
    ResolveSnapshot {
        apply: bool,
    },
    UndoLastRemoteBatch,
    SendNote(Note),
    // Setup comparison
    Rescan,
    SetAliases(Vec<AliasRule>),
    ExportCompat {
        path: PathBuf,
        format: ReportFormat,
    },
    // Files
    OfferCheckpoint {
        path: PathBuf,
        note: String,
    },
    OfferSamples(Vec<PathBuf>),
    WithdrawOffer(OfferId),
    AcceptOffer {
        offer: OfferId,
        folder: Option<PathBuf>,
    },
    DeclineOffer(OfferId),
    CancelTransfer(OfferId),
    RestoreBackup {
        id: String,
        destination: PathBuf,
    },
    DeleteBackup {
        id: String,
    },
    // FL Studio link
    InstallScript,
    UninstallScript,
    ReconnectBridge,
    PingBridge,
    RefreshHealth,
    ExportSupportLog {
        path: PathBuf,
    },
    // Settings
    SaveConfig(Box<Config>),
    ForgetDevice(DeviceId),
    /// The device may ask to join again.
    Unban(DeviceId),
    DismissNotice(u64),
    Shutdown,
}
