//! Helpers shared by the integration tests. Everything runs over real UDP on 127.0.0.1.
#![allow(dead_code)]

use mixerlink_crypto::handshake::{ChannelBinding, EXPORTER_LABEL, Joiner, LocalIdentity, Step};
use mixerlink_crypto::{DeviceIdentity, SecretCode, random, tls};
use mixerlink_net::{HostConfig, JoinConfig, NetError, NetEvent, NetLimits, Rate, Room};
use mixerlink_proto::codec::{FrameKind, Validate, check_header, decode_body, encode_frame};
use mixerlink_proto::control::{DisplayName, HandshakeMsg, Role, RoomName};
use mixerlink_proto::daw::{MixerParam, ParamKey, ParamValue};
use mixerlink_proto::hlc::Hlc;
use mixerlink_proto::invite::RoomCode;
use mixerlink_proto::sync_msg::{OpId, SyncMsg, SyncOp};
use mixerlink_proto::{DeviceId, List, PeerId};
use quinn::crypto::rustls::{QuicClientConfig, QuicServerConfig};
use quinn::{Connection, Endpoint, RecvStream, SendStream};
use rustls::pki_types::CertificateDer;
use serde::Serialize;
use serde::de::DeserializeOwned;
use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc::Receiver;
use tokio::time::timeout;

/// Generous: only reached when something is broken.
pub const PATIENCE: Duration = Duration::from_secs(15);
/// How long we watch for something that must *not* happen.
pub const QUIET: Duration = Duration::from_millis(300);

pub type Events = Receiver<NetEvent>;

/// Waits for an event matching the pattern and skips all others.
#[macro_export]
macro_rules! wait_for {
    ($events:expr, $pattern:pat $(if $guard:expr)?) => {
        $crate::wait_for!($events, $pattern $(if $guard)? => {})
    };
    ($events:expr, $pattern:pat $(if $guard:expr)? => $value:expr) => {
        tokio::time::timeout($crate::common::PATIENCE, async {
            loop {
                match $events.recv().await {
                    Some($pattern) $(if $guard)? => break $value,
                    Some(_) => {}
                    None => panic!("events ended while waiting for {}", stringify!($pattern)),
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {}", stringify!($pattern)))
    };
}

pub fn identity() -> Arc<DeviceIdentity> {
    Arc::new(DeviceIdentity::generate().unwrap().0)
}

pub fn code() -> RoomCode {
    RoomCode::parse("K7QF-9M2X-TR4B").unwrap()
}

pub fn wrong_code() -> RoomCode {
    RoomCode::parse("0000-0000-0000").unwrap()
}

/// The real limits, except that a test may connect as often as it likes.
pub fn limits() -> NetLimits {
    let plenty = Rate {
        per_minute: 60_000,
        burst: 1_000,
    };
    NetLimits {
        unauthenticated: plenty,
        unauthenticated_per_address: plenty,
        ..NetLimits::default()
    }
}

pub fn host_config() -> HostConfig {
    HostConfig {
        bind: "127.0.0.1:0".parse().unwrap(),
        room_name: RoomName::clean("Test room"),
        room_id: random::room_id().unwrap(),
        code: code(),
        identity: identity(),
        display_name: DisplayName::clean("Host"),
        trusted: HashMap::new(),
        banned: HashSet::new(),
        advertise: false,
        limits: limits(),
    }
}

pub fn join_config(addr: SocketAddr, identity: &Arc<DeviceIdentity>) -> JoinConfig {
    JoinConfig {
        addrs: vec![addr],
        code: code(),
        identity: Arc::clone(identity),
        display_name: DisplayName::clean("Guest"),
        expect: None,
        limits: limits(),
    }
}

pub async fn open_room() -> (Room, Events) {
    mixerlink_net::host(host_config()).await.unwrap()
}

pub struct Guest {
    pub room: Room,
    pub events: Events,
    pub id: PeerId,
    pub host: PeerId,
}

/// Joins with the right code and has the host approve it.
pub async fn admit(
    host: &Room,
    host_events: &mut Events,
    identity: &Arc<DeviceIdentity>,
    role: Role,
) -> Guest {
    let (room, mut events) = mixerlink_net::join(join_config(host.local_addr(), identity))
        .await
        .unwrap();
    let device = wait_for!(host_events, NetEvent::JoinRequest { device, .. } => device);
    assert_eq!(device, identity.device_id());
    let approved = host.approve(device, role).await.unwrap();
    wait_for!(host_events, NetEvent::PeerJoined { info } if info.id == approved);
    let (id, host) = wait_for!(events, NetEvent::Joined { me, host, .. } => (me, host));
    assert_eq!(id, approved);
    Guest {
        room,
        events,
        id,
        host,
    }
}

pub fn op(origin: PeerId, seq: u64) -> SyncOp {
    SyncOp {
        id: OpId { origin, seq },
        hlc: Hlc {
            wall_ms: 1,
            counter: 0,
        },
        key: ParamKey::Mixer {
            track: 1,
            param: MixerParam::Volume,
        },
        value: ParamValue::Float(0.5),
        guard: 0,
    }
}

pub fn edits(origin: PeerId, seqs: impl IntoIterator<Item = u64>) -> SyncMsg {
    SyncMsg::Ops(List::new(seqs.into_iter().map(|s| op(origin, s)).collect()).unwrap())
}

/// Nothing matching may arrive during a short while.
pub async fn stays_quiet(events: &mut Events, unwanted: impl Fn(&NetEvent) -> bool) {
    let _ = timeout(QUIET, async {
        while let Some(event) = events.recv().await {
            assert!(!unwanted(&event), "unexpected {event:?}");
        }
    })
    .await;
}

// ----- a hand-made client, for sending things the real one never would -----

pub fn raw_client(config: rustls::ClientConfig) -> Endpoint {
    raw_client_from(HOME, config)
}

pub const HOME: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);
/// Also this computer, but another address for the host.
pub const ELSEWHERE: IpAddr = IpAddr::V4(Ipv4Addr::new(127, 0, 0, 2));

pub fn raw_client_from(ip: IpAddr, config: rustls::ClientConfig) -> Endpoint {
    let mut endpoint = Endpoint::client(SocketAddr::new(ip, 0)).unwrap();
    let crypto = QuicClientConfig::try_from(config).unwrap();
    endpoint.set_default_client_config(quinn::ClientConfig::new(Arc::new(crypto)));
    endpoint
}

pub fn raw_server(config: rustls::ServerConfig) -> Endpoint {
    let crypto = QuicServerConfig::try_from(config).unwrap();
    Endpoint::server(
        quinn::ServerConfig::with_crypto(Arc::new(crypto)),
        "127.0.0.1:0".parse().unwrap(),
    )
    .unwrap()
}

pub struct Wire {
    pub conn: Connection,
    pub send: SendStream,
    pub recv: RecvStream,
    _endpoint: Endpoint,
}

pub async fn write<T: Serialize>(send: &mut SendStream, kind: FrameKind, msg: &T) {
    let frame = encode_frame(kind, msg).unwrap();
    send.write_all(&frame).await.unwrap();
}

pub async fn read<T: DeserializeOwned + Validate>(
    recv: &mut RecvStream,
    kind: FrameKind,
) -> Result<T, NetError> {
    let mut header = [0u8; 4];
    let closed = |_| NetError::Closed;
    recv.read_exact(&mut header).await.map_err(closed)?;
    let mut body = vec![0u8; check_header(kind, header)?];
    recv.read_exact(&mut body).await.map_err(closed)?;
    Ok(decode_body(kind, &body)?)
}

impl Wire {
    pub async fn connect(addr: SocketAddr) -> (Self, [u8; 32]) {
        Self::connect_from(HOME, addr).await
    }

    /// Connected, and the host waits for the rest of our first message.
    pub async fn silent_from(ip: IpAddr, addr: SocketAddr) -> Self {
        let (mut wire, _) = Self::connect_from(ip, addr).await;
        wire.send.write_all(&[1]).await.unwrap();
        wire
    }

    pub async fn connect_from(ip: IpAddr, addr: SocketAddr) -> (Self, [u8; 32]) {
        let client = tls::client_config().unwrap();
        let endpoint = raw_client_from(ip, client.config);
        let conn = endpoint
            .connect(addr, tls::SERVER_NAME)
            .unwrap()
            .await
            .unwrap();
        let (send, recv) = conn.open_bi().await.unwrap();
        let wire = Self {
            conn,
            send,
            recv,
            _endpoint: endpoint,
        };
        (wire, client.fingerprint)
    }

    /// Runs the real handshake and returns when the host wants to be asked.
    pub async fn proven(addr: SocketAddr, identity: &Arc<DeviceIdentity>) -> Self {
        Self::proven_from(HOME, addr, identity).await
    }

    pub async fn proven_from(ip: IpAddr, addr: SocketAddr, identity: &Arc<DeviceIdentity>) -> Self {
        let (mut wire, own_cert) = Self::connect_from(ip, addr).await;
        let mut exporter = [0u8; 32];
        wire.conn
            .export_keying_material(&mut exporter, EXPORTER_LABEL, b"")
            .unwrap();
        let certs = wire.conn.peer_identity().unwrap();
        let certs = certs.downcast::<Vec<CertificateDer<'static>>>().unwrap();
        let binding = ChannelBinding {
            exporter,
            joiner_cert: own_cert,
            host_cert: tls::fingerprint(&certs[0]),
        };
        let local = LocalIdentity {
            identity: Arc::clone(identity),
            name: DisplayName::clean("Raw"),
        };
        let (mut machine, hello) = Joiner::start(&SecretCode::new(code()), binding, local).unwrap();
        write(&mut wire.send, FrameKind::Handshake, &hello).await;
        loop {
            let msg: HandshakeMsg = read(&mut wire.recv, FrameKind::Handshake).await.unwrap();
            match machine.on_message(msg).unwrap() {
                Step::Reply(reply) => write(&mut wire.send, FrameKind::Handshake, &reply).await,
                Step::Done { .. } => return wire,
            }
        }
    }

    /// A raw client that is in the room.
    pub async fn admitted(host: &Room, host_events: &mut Events, role: Role) -> (Self, PeerId) {
        let identity = identity();
        let mut wire = Self::proven(host.local_addr(), &identity).await;
        let device: DeviceId =
            wait_for!(host_events, NetEvent::JoinRequest { device, .. } => device);
        let id = host.approve(device, role).await.unwrap();
        wait_for!(host_events, NetEvent::PeerJoined { .. });
        let msg: HandshakeMsg = read(&mut wire.recv, FrameKind::Handshake).await.unwrap();
        assert_eq!(msg, HandshakeMsg::Pending);
        let msg: HandshakeMsg = read(&mut wire.recv, FrameKind::Handshake).await.unwrap();
        assert!(matches!(msg, HandshakeMsg::Approved { your_id, .. } if your_id == id));
        (wire, id)
    }
}
