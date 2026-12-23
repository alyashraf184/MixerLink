use mixerlink_crypto::DeviceIdentity;
use mixerlink_proto::control::{DisplayName, Role, RoomName};
use mixerlink_proto::invite::RoomCode;
use mixerlink_proto::limits::MAX_PEERS;
use mixerlink_proto::{DeviceId, RoomId};
use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct HostConfig {
    /// Used exactly as given. `0.0.0.0:47820` listens on every IPv4 network card.
    pub bind: SocketAddr,
    pub room_name: RoomName,
    pub room_id: RoomId,
    pub code: RoomCode,
    pub identity: Arc<DeviceIdentity>,
    pub display_name: DisplayName,
    /// Devices let in without asking. They still need the room code.
    pub trusted: HashMap<DeviceId, Role>,
    pub banned: HashSet<DeviceId>,
    /// Announce the room (never its code) on the local network.
    pub advertise: bool,
    pub limits: NetLimits,
}

/// The host of a room we were in before.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KnownHost {
    pub device: DeviceId,
    pub room: RoomId,
}

#[derive(Debug, Clone)]
pub struct JoinConfig {
    /// Tried in this order, slightly staggered; the first that answers is used.
    pub addrs: Vec<SocketAddr>,
    pub code: RoomCode,
    pub identity: Arc<DeviceIdentity>,
    pub display_name: DisplayName,
    /// For coming back: only this host and this room will do. Everybody who was in the
    /// room knows the code, so the code alone does not tell the host from an impostor.
    pub expect: Option<KnownHost>,
    pub limits: NetLimits,
}

/// How many things may happen per minute, and how many at once after a quiet time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rate {
    pub per_minute: u32,
    pub burst: u32,
}

/// Every number that protects a room from floods. The defaults are those of
/// `docs/PROTOCOL.md`; tests use smaller ones.
#[derive(Debug, Clone)]
pub struct NetLimits {
    pub handshake_timeout: Duration,
    /// From the first packet to the first complete message; an honest joiner needs far less.
    pub first_message_timeout: Duration,
    /// How long a join request waits for the host's click.
    pub approval_timeout: Duration,
    pub max_pending: usize,
    pub max_pending_per_address: usize,
    /// How long a denied device is refused without asking the host again. Doubles.
    pub deny_wait_first: Duration,
    /// How long a device thrown out for flooding stays out. Doubles.
    pub flood_wait_first: Duration,
    /// Longest of the two waits above.
    pub wait_max: Duration,
    /// Including the host. Never more than `MAX_PEERS`.
    pub max_peers: usize,
    /// Connections that have not proven the room code yet, all together.
    pub max_unauthenticated: usize,
    pub unauthenticated: Rate,
    /// The share of one address (IPv6: one /64 network).
    pub max_unauthenticated_per_address: usize,
    pub unauthenticated_per_address: Rate,
    /// Wrong proofs, or none in time.
    pub failures_before_lockout: u32,
    pub lockout_first: Duration,
    pub lockout_max: Duration,
    pub sync_ops: Rate,
    pub control: Rate,
    pub manifests: Rate,
    pub jam: Rate,
    pub snapshots: Rate,
    pub bulk_opens: Rate,
    /// Open file transfers per peer and direction.
    pub bulk_streams: u8,
    /// Going over a rate for this long disconnects.
    pub abuse_window: Duration,
    /// Bytes waiting for one peer before it counts as too slow.
    pub sync_queue_bytes: usize,
    /// Events waiting for the app. When full, reading from the network pauses.
    pub event_queue: usize,
    /// Quiet time between two `DoorCrowded` events.
    pub door_notice_pause: Duration,
    pub stats_interval: Duration,
}

impl Default for NetLimits {
    fn default() -> Self {
        let per_second = |n: u32, burst| Rate {
            per_minute: n.saturating_mul(60),
            burst,
        };
        Self {
            handshake_timeout: Duration::from_secs(10),
            first_message_timeout: Duration::from_secs(4),
            approval_timeout: Duration::from_secs(120),
            max_pending: 8,
            max_pending_per_address: 2,
            deny_wait_first: Duration::from_secs(30),
            flood_wait_first: Duration::from_secs(10),
            wait_max: Duration::from_secs(15 * 60),
            max_peers: MAX_PEERS,
            max_unauthenticated: 32,
            unauthenticated: per_second(20, 40),
            max_unauthenticated_per_address: 3,
            unauthenticated_per_address: per_second(3, 10),
            failures_before_lockout: 5,
            lockout_first: Duration::from_secs(30),
            lockout_max: Duration::from_secs(15 * 60),
            sync_ops: per_second(1_500, 4_000),
            control: per_second(20, 60),
            manifests: Rate {
                per_minute: 6,
                burst: 6,
            },
            jam: per_second(500, 1_000),
            snapshots: Rate {
                per_minute: 30,
                burst: 10,
            },
            bulk_opens: per_second(5, 200),
            bulk_streams: 4,
            abuse_window: Duration::from_secs(10),
            sync_queue_bytes: 16 * 1024 * 1024,
            event_queue: 1_024,
            door_notice_pause: Duration::from_secs(30),
            stats_interval: Duration::from_secs(2),
        }
    }
}

impl NetLimits {
    /// Pulls nonsensical values back into a range that cannot break anything.
    pub(crate) fn sane(mut self) -> Self {
        self.max_peers = self.max_peers.clamp(2, MAX_PEERS);
        self.max_unauthenticated = self.max_unauthenticated.clamp(1, 1_000);
        self.bulk_streams = self.bulk_streams.clamp(1, 16);
        self.event_queue = self.event_queue.clamp(16, 65_536);
        self.stats_interval = self.stats_interval.max(Duration::from_millis(50));
        self
    }
}
