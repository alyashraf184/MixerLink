# MixerLink architecture

MixerLink is a Windows program that runs next to FL Studio. Producers on the same
local network join an encrypted room, compare setups, exchange project files after
saying yes, and see each other's fader, knob and step edits live.

This file is the contract between the crates. Change it first, then the code.

## The big picture

```mermaid
flowchart LR
  subgraph PC1["Producer A (host)"]
    FL1["FL Studio + device_MixerLink.py"] <-- "SysEx over 2 virtual MIDI ports" --> B1[fl-bridge]
    B1 <--> APP1["app (coordinator)"]
    APP1 <--> S1[sync]
    APP1 <--> UI1["ui / cli"]
    APP1 <--> D1["store, assets, scanner"]
    APP1 <--> N1[net]
  end
  subgraph PC2["Producer B"]
    N2[net] <--> APP2[app] <--> B2[fl-bridge] <--> FL2["FL Studio"]
  end
  N1 <== "QUIC, TLS 1.3 + room code" ==> N2
```

Rooms are a **star**: everyone connects to the host, and the host forwards. This keeps
one place that checks permissions. The price is that participants must trust the host
to forward honestly (see `THREAT_MODEL.md`).

## Crates

| Crate | One job | May depend on |
|---|---|---|
| `mixerlink-proto` | Message types, limits, encoders. No I/O. | – |
| `mixerlink-crypto` | Device key, certificates, room-code handshake. No I/O. | proto |
| `mixerlink-scanner` | Finds FL Studio and plugins, builds the comparison. Never loads a plugin. | proto |
| `mixerlink-fl-bridge` | MIDI ports, SysEx link state, the user's MIDI keyboard, script installer, fake FL Studio for tests. | proto |
| `mixerlink-sync` | Clocks, conflict rules, echo suppression. Pure logic. | proto |
| `mixerlink-net` | QUIC rooms, admission, discovery, rate limits. | proto, crypto |
| `mixerlink-assets` | File name sandbox, chunks, hashing, verified saving. | proto |
| `mixerlink-store` | `config.toml`, database, device key file, backups. | proto |
| `mixerlink-app` | The coordinator: one task that owns all state. | all above |
| `mixerlink-ui`, `mixerlink-cli` | Front ends. Use only `mixerlink_app::api`. | app, proto |
| `mixerlink-sim` | Fake peers, bad networks, hostile peers, fuzzing. | everything |

Rules for all crates: `unsafe` is forbidden; library code never unwraps, expects or
panics; text from outside goes through `proto::text`; blocking disk work runs in
`spawn_blocking`; every channel is bounded.

## Interfaces

Names and shapes below are fixed; crates may add more public items.

### `mixerlink-crypto`

```rust
pub struct DeviceIdentity;                       // Ed25519, long-term
impl DeviceIdentity {
    pub fn generate() -> Result<(Self, Zeroizing<Vec<u8>>), CryptoError>; // + PKCS#8 bytes to store
    pub fn from_pkcs8(bytes: &[u8]) -> Result<Self, CryptoError>;
    pub fn device_id(&self) -> DeviceId;         // SHA-256(public key)
}
pub mod random { pub fn room_code(); peer_id(); room_id(); offer_id(); bytes32(); /* all -> Result */ }
pub mod tls {    // one fresh self-signed Ed25519 certificate per room session
    pub fn server_config() -> Result<TlsServer, CryptoError>;  // { config: rustls::ServerConfig, fingerprint: [u8; 32] }
    pub fn client_config() -> Result<TlsClient, CryptoError>;
    pub fn fingerprint(cert: &CertificateDer) -> [u8; 32];
}
pub mod handshake {   // state machines, no I/O; see PROTOCOL.md
    pub struct ChannelBinding { pub exporter: [u8; 32], pub joiner_cert: [u8; 32], pub host_cert: [u8; 32] }
    pub struct Joiner; pub struct Host;
}
```

### `mixerlink-net`

```rust
pub struct HostConfig { pub bind: SocketAddr, pub room_name: RoomName, pub room_id: RoomId,
    pub code: RoomCode, pub identity: Arc<DeviceIdentity>, pub display_name: DisplayName,
    pub trusted: HashMap<DeviceId, Role>, pub banned: HashSet<DeviceId>,
    pub advertise: bool, pub limits: NetLimits }
pub struct JoinConfig { pub addrs: Vec<SocketAddr>, pub code: RoomCode,
    pub identity: Arc<DeviceIdentity>, pub display_name: DisplayName, pub limits: NetLimits }

pub async fn host(cfg: HostConfig) -> Result<(Room, mpsc::Receiver<NetEvent>), NetError>;
/// Returns once the room code is proven on both sides; `Joined` arrives after approval.
pub async fn join(cfg: JoinConfig) -> Result<(Room, mpsc::Receiver<NetEvent>), NetError>;

#[derive(Clone)] pub struct Room;
impl Room {
    pub fn me(&self) -> Option<PeerId>;  pub fn room_id(&self) -> RoomId;
    pub fn local_addr(&self) -> SocketAddr;
    pub async fn send_control(&self, to: Target, msg: ControlMsg) -> Result<(), NetError>;
    pub async fn send_sync(&self, to: Target, msg: SyncMsg) -> Result<(), NetError>;
    pub async fn send_manifest(&self, to: Target, owner: PeerId, m: Arc<SetupManifest>) -> Result<(), NetError>;
    pub async fn open_bulk(&self, to: PeerId, offer: OfferId) -> Result<BulkStream, NetError>;
    // host only
    pub async fn approve(&self, device: DeviceId, role: Role) -> Result<PeerId, NetError>;
    pub async fn deny(&self, device: DeviceId) -> Result<(), NetError>;
    pub async fn set_role(&self, peer: PeerId, role: Role) -> Result<(), NetError>;
    pub async fn remove(&self, peer: PeerId, why: GoodbyeReason) -> Result<(), NetError>; // Kicked or Banned
    pub fn stats(&self) -> Vec<PeerStat>;
    pub async fn close(&self);
}
pub enum Target { Host, Peer(PeerId), All, AllExcept(PeerId) }
pub enum NetEvent {
    // host side
    JoinRequest { device: DeviceId, name: DisplayName, addr: SocketAddr },
    JoinRequestGone { device: DeviceId },
    PeerJoined { info: PeerInfo }, PeerLeft { peer: PeerId, reason: Option<GoodbyeReason> },
    AuthFailed { addr: SocketAddr },
    // joiner side
    Joined { me: PeerId, role: Role, room_name: RoomName, host: PeerId },
    Refused(RefuseReason), Disconnected { reason: Option<GoodbyeReason> },
    // both
    Control { from: PeerId, msg: ControlMsg }, Sync { from: PeerId, msg: SyncMsg },
    Manifest { from: PeerId, owner: PeerId, manifest: SetupManifest },
    BulkRequest { from: PeerId, offer: OfferId, stream: BulkStream },
}
pub struct BulkStream; impl BulkStream { async fn send(&mut self, BulkMsg); async fn recv(&mut self) -> Result<Option<BulkMsg>>; async fn finish(self); }
pub mod discovery { pub struct Browser; // -> mpsc::Receiver<DiscoveryEvent::{Found{room,name,addrs,version},Lost{room}}> }
```

The host side of `net` enforces, before the app sees a message: the sender's identity is
stamped (`SyncOp.id.origin`, `Jam.origin`, `Offer.owner`, `Note.origin` must be the
sender, otherwise disconnect), role permissions, message direction, sequence numbers
that only grow, and per-peer rate limits. `net` never forwards; the app does.

A device approved earlier in the same session is re-admitted without a new question and
gets its old `PeerId` back, unless it was kicked or banned.

### `mixerlink-sync`

```rust
pub struct SyncConfig { pub me: PeerId, pub is_host: bool, pub max_rate_hz: u8, pub echo_window_ms: u64 }
impl SyncEngine {
    pub fn new(cfg: SyncConfig) -> Self;
    pub fn set_permissions(&mut self, may_send: bool, receives: bool);
    pub fn set_paused(&mut self, paused: bool, now_ms: u64);
    pub fn set_dry_run(&mut self, on: bool);  pub fn set_rate_hz(&mut self, hz: u8);
    pub fn set_groups(&mut self, groups: BTreeSet<ParamGroup>);
    pub fn set_lock(&mut self, target: LockTarget, locked: bool);
    /// State FL Studio reported after connecting or loading a project. Never broadcast.
    pub fn load_baseline(&mut self, state: Vec<Change>);
    pub fn learned(&mut self, state: Vec<Change>, now_ms: u64); // first-seen state, never broadcast
    pub fn local_changes(&mut self, changes: Vec<Change>, now_ms: u64);
    /// Ops that `net` has already authenticated.
    pub fn remote_ops(&mut self, ops: Vec<SyncOp>, now_ms: u64);
    pub fn snapshot(&self) -> Vec<SyncOp>;                 // host -> late joiner
    pub fn snapshot_begin(&mut self); pub fn snapshot_chunk(&mut self, ops: Vec<SyncOp>, now_ms: u64);
    pub fn snapshot_end(&mut self, now_ms: u64) -> usize;  // number of local controls that differ
    pub fn resolve_snapshot(&mut self, apply: bool, now_ms: u64);
    pub fn rejected(&mut self, key: ParamKey, reason: RejectReason, now_ms: u64);
    pub fn undo_last_remote_batch(&mut self, now_ms: u64) -> bool;  pub fn undo_depth(&self) -> usize;
    pub fn poll(&mut self, now_ms: u64) -> Vec<SyncAction>;
    pub fn next_wakeup(&self) -> Option<u64>;              // absolute ms
}
pub enum SyncAction { Broadcast(Vec<SyncOp>), WriteDaw(Vec<Change>), Edited(EditRecord) }
pub struct EditRecord { pub peer: Option<PeerId>, pub key: ParamKey, pub old: Option<ParamValue>, pub new: ParamValue, pub outcome: EditOutcome }
```

### `mixerlink-fl-bridge`

```rust
pub trait MidiPorts: Send + Sync + 'static {   // real = midir, fake = in-memory
    fn list(&self) -> Result<PortList, BridgeError>;
    fn open(&self, on_frame: Box<dyn FnMut(&[u8]) + Send>) -> Result<Box<dyn FrameSink>, BridgeError>;
}
pub trait FrameSink: Send { fn send(&mut self, frame: &[u8]) -> Result<(), BridgeError>; }
pub struct Bridge; // handle to one tokio task
impl Bridge {
    pub fn start(ports: Arc<dyn MidiPorts>, app_version: &str) -> (Bridge, mpsc::Receiver<BridgeEvent>);
    pub async fn set(&self, changes: Vec<Change>); pub async fn request_state(&self);
    pub async fn jam(&self, e: JamEvent); pub async fn configure(&self, groups: &BTreeSet<ParamGroup>);
    pub async fn hint(&self, text: &str); pub async fn ping(&self) -> Option<Duration>;
    pub fn reconnect(&self); pub fn counters(&self) -> Counters; pub async fn stop(self);
}
pub enum LinkState { PortsMissing, PortsBusy, WaitingForScript, Connected }
pub enum BridgeEvent { Link(LinkState), Capabilities(Capabilities), Baseline(Vec<Change>),
    Changed(Vec<Change>), Rejected { key: ParamKey, reason: RejectReason }, ProjectLoaded, Log(String) }
pub mod installer { pub fn status(user_data: &Path) -> ScriptStatus; pub fn install(..); pub fn uninstall(..); }
pub mod fake { pub struct FakeFl; }  // behaves like the script, including feedback echoes
```

### `mixerlink-assets`

No networking: the app moves `BulkMsg`s between these types and a `BulkStream`.

```rust
pub struct Offered;   // a local file: hashed, size-checked, re-verified when served
impl Offered { pub fn prepare(path: &Path, kind: OfferKind) -> Result<Self, AssetError>;
    pub fn header(&self) -> BulkMsg; pub fn chunk(&mut self, index: u32) -> Result<BulkMsg, AssetError>; }
pub struct Download;  // writes only inside the sandbox, `.part` first, atomic rename last
impl Download { pub fn start(folder: &Sandbox, offer: &FileOffer, limits: &AssetLimits) -> Result<Self, AssetError>;
    pub fn on_header(&mut self, msg: BulkMsg) -> Result<BulkMsg /* Want */, AssetError>;
    pub fn on_chunk(&mut self, index: u32, data: &[u8]) -> Result<Progress, AssetError>;
    pub fn finish(self) -> Result<PathBuf, AssetError>; }
pub struct Sandbox; impl Sandbox { pub fn open(root: &Path) -> Result<Self, AssetError>; }
```

### `mixerlink-store`

```rust
pub struct DataDirs { pub root, config_file, database, identity, backups, logs }  // %LOCALAPPDATA%\MixerLink
impl Config { pub fn load(path: &Path) -> Result<(Config, LoadOutcome), StoreError>; pub fn save(&self, path: &Path) -> Result<(), StoreError>; pub fn validate(&self) -> ...; }
pub struct Store;   // redb
impl Store { trusted devices, banned devices, aliases, room history, audit log }
pub struct IdentityFile; pub struct Backups;
```

### `mixerlink-scanner`

```rust
pub struct ScanOptions { pub extra_dirs: Vec<PathBuf>, pub fl_user_data: Option<PathBuf>, pub roots: ScanRoots /* overridable for tests */ }
pub fn scan(opts: &ScanOptions, cancel: &AtomicBool) -> ScanResult;     // blocking; ScanResult { manifest, warnings }
pub fn compare(peers: &[(PeerId, String, &SetupManifest)], aliases: &[AliasRule]) -> CompatReport; // [0] = local user
pub fn to_markdown(r: &CompatReport) -> String;  pub fn to_json(r: &CompatReport) -> ...;
pub mod flp { pub fn read_info(path: &Path) -> Result<FlpInfo, ScanError>; }  // header, tempo, FL version
pub mod redact { pub struct Redactor; }  // also used for support logs
```

### `mixerlink-app`

See `crates/mixerlink-app/src/api.rs`. One tokio task (the *coordinator*) owns all state
and publishes immutable snapshots. Front ends never block.

## Main flows

**Joining.** Connect → TLS → room code proof → host clicks Approve → roster, manifests
and offers are exchanged → the joiner asks for the live state. If the room's values
differ from the open project, the user is asked before anything is written.

**A fader move.** FL Studio → script notices → `Changed` → `sync` stamps and thins it out
→ host → everyone else → `sync` applies last-writer-wins → `Set` → script → FL Studio.
The script then sees its own write as a change; `sync` recognises that echo and drops it.

**Opening another project mid-session.** The script reports `ProjectLoaded`; the app
pauses sync and says so. The new project's values are never sent as if they were edits.

**A project file.** Offer → the other person accepts → they open a bulk stream to the host
(who relays it if somebody else owns the file) → chunks are checked one by one → the
whole file's hash is checked → only then does it get its real name. MixerLink never
overwrites a file and never opens a project by itself.

## Decisions

See `docs/ADR/`.
