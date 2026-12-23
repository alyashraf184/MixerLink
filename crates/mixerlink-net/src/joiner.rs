//! The joiner side: find the host, prove the code, wait to be let in.

use crate::config::{JoinConfig, KnownHost, NetLimits};
use crate::frame::{FrameReader, encode, write};
use crate::link::{self, Link, Queues, Rules, Streams, Verdict, open_stream};
use crate::room::Room;
use crate::rules::{HostChecks, roster_is_sound};
use crate::transport::{self, Side, goodbye_code, goodbye_from, refusal_from};
use crate::{NetError, NetEvent, lock};
use futures_util::StreamExt;
use futures_util::stream::FuturesUnordered;
use mixerlink_crypto::handshake::{self, LocalIdentity, Step};
use mixerlink_crypto::{SecretCode, tls};
use mixerlink_proto::PeerId;
use mixerlink_proto::codec::FrameKind;
use mixerlink_proto::control::{
    ControlMsg, GoodbyeReason, HandshakeMsg, PeerInfo, PeerStat, RefuseReason, Role, RoomName,
    StreamOpen,
};
use mixerlink_proto::sync_msg::SyncMsg;
use quinn::{ClientConfig, Connection, ConnectionError, Endpoint, SendStream};
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::{sleep, timeout};

const MAX_ADDRESSES: usize = 8;
/// Head start of each address over the next one.
const STAGGER: Duration = Duration::from_millis(250);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// Extra patience, so that the host's own "timed out" answer reaches us first.
const APPROVAL_GRACE: Duration = Duration::from_secs(10);
/// From "approved" until the live streams run.
const SETUP_TIMEOUT: Duration = Duration::from_secs(10);
const CLOSE_TIMEOUT: Duration = Duration::from_secs(2);

/// Returns once the room code is proven on both sides. [`NetEvent::Joined`] follows
/// after the host approved, or [`NetEvent::Refused`].
pub async fn join(cfg: JoinConfig) -> Result<(Room, mpsc::Receiver<NetEvent>), NetError> {
    let limits = cfg.limits.sane();
    let mut addrs: Vec<SocketAddr> = Vec::new();
    for addr in cfg.addrs {
        let usable = addr.port() != 0 && !addr.ip().is_unspecified() && !addr.ip().is_multicast();
        if usable && !addrs.contains(&addr) && addrs.len() < MAX_ADDRESSES {
            addrs.push(addr);
        }
    }
    let tls = tls::client_config()?;
    let dialer = Dialer {
        code: SecretCode::new(cfg.code),
        local: LocalIdentity {
            identity: cfg.identity,
            name: cfg.display_name,
        },
        certificate: tls.fingerprint,
        config: transport::client_config(tls.config, &limits)?,
        expect: cfg.expect,
        limits,
    };
    let proven = dialer.dial(&addrs).await?;

    let (events, events_rx) = mpsc::channel(dialer.limits.event_queue);
    let (link, queues) = Link::new(proven.conn.clone(), &dialer.limits);
    let shared = Arc::new(JoinerShared {
        host: proven.host,
        local_addr: proven.local_addr,
        endpoint: proven.endpoint,
        link,
        ids: OnceLock::new(),
        view: Mutex::default(),
    });
    let session = Session {
        shared: Arc::clone(&shared),
        limits: dialer.limits,
        events,
    };
    tokio::spawn(session.run(proven.send, proven.recv, queues));
    Ok((Room::joiner(shared), events_rx))
}

struct Dialer {
    code: SecretCode,
    local: LocalIdentity,
    certificate: [u8; 32],
    config: ClientConfig,
    expect: Option<KnownHost>,
    limits: NetLimits,
}

struct Proven {
    conn: Connection,
    send: SendStream,
    recv: FrameReader,
    host: KnownHost,
    endpoint: Endpoint,
    local_addr: SocketAddr,
}

impl Dialer {
    /// Connects to all addresses, slightly staggered. The first one that answers *and*
    /// proves the room code wins, so an old address now used by somebody else is skipped.
    async fn dial(&self, addrs: &[SocketAddr]) -> Result<Proven, NetError> {
        let mut attempts = FuturesUnordered::new();
        for (i, addr) in addrs.iter().enumerate() {
            let head_start = STAGGER.saturating_mul(u32::try_from(i).unwrap_or(u32::MAX));
            attempts.push(async move {
                sleep(head_start).await;
                timeout(CONNECT_TIMEOUT, self.connect(*addr))
                    .await
                    .unwrap_or(Err(NetError::Unreachable))
            });
        }
        let mut best_error = NetError::NoAddress;
        while let Some(result) = attempts.next().await {
            let result = match result {
                Ok((endpoint, conn)) => self.prove(endpoint, conn).await,
                Err(e) => Err(e),
            };
            match result {
                Ok(proven) => return Ok(proven),
                // The most important news: somebody else sits at the host's address.
                Err(NetError::DifferentHost) => best_error = NetError::DifferentHost,
                // "Refused" or "wrong code" tells the user more than "nobody answered".
                Err(e) if matches!(best_error, NetError::NoAddress | NetError::Unreachable) => {
                    best_error = e;
                }
                Err(_) => {}
            }
        }
        Err(best_error)
    }

    async fn connect(&self, addr: SocketAddr) -> Result<(Endpoint, Connection), NetError> {
        let any: SocketAddr = match addr {
            SocketAddr::V4(_) => (Ipv4Addr::UNSPECIFIED, 0).into(),
            SocketAddr::V6(_) => (Ipv6Addr::UNSPECIFIED, 0).into(),
        };
        let endpoint = Endpoint::client(any).map_err(|e| NetError::Bind(e.kind()))?;
        let conn = endpoint
            .connect_with(self.config.clone(), addr, tls::SERVER_NAME)
            .map_err(|_| NetError::Unreachable)?
            .await
            .map_err(|e| refusal_from(&e).map_or(NetError::Unreachable, NetError::Refused))?;
        Ok((endpoint, conn))
    }

    async fn prove(&self, endpoint: Endpoint, conn: Connection) -> Result<Proven, NetError> {
        let result = timeout(self.limits.handshake_timeout, self.exchange(&conn))
            .await
            .unwrap_or(Err(NetError::Timeout));
        match result {
            Ok((send, recv, host)) => {
                let local_addr = endpoint
                    .local_addr()
                    .map_err(|e| NetError::Bind(e.kind()))?;
                Ok(Proven {
                    conn,
                    send,
                    recv,
                    host,
                    endpoint,
                    local_addr,
                })
            }
            Err(NetError::Closed) => {
                // The host's "no" may arrive as the reason for closing.
                let reason = conn.close_reason().as_ref().and_then(refusal_from);
                Err(reason.map_or(NetError::Closed, NetError::Refused))
            }
            Err(e) => {
                conn.close(0u32.into(), b"");
                Err(e)
            }
        }
    }

    async fn exchange(
        &self,
        conn: &Connection,
    ) -> Result<(SendStream, FrameReader, KnownHost), NetError> {
        let binding = transport::channel_binding(conn, Side::Joiner, self.certificate)?;
        let (mut machine, hello) =
            handshake::Joiner::start(&self.code, binding, self.local.clone())?;
        let (mut send, recv) = conn.open_bi().await.map_err(|_| NetError::Closed)?;
        let mut recv = FrameReader::new(recv);
        write(&mut send, encode(FrameKind::Handshake, &hello)?).await?;
        loop {
            let msg = recv.expect(FrameKind::Handshake).await?;
            if let HandshakeMsg::Refused(reason) = msg {
                return Err(NetError::Refused(reason));
            }
            // The room is named before we have to say anything about ourselves.
            if let HandshakeMsg::HelloReply { room, .. } = &msg
                && self.expect.is_some_and(|known| known.room != *room)
            {
                return Err(NetError::DifferentHost);
            }
            match machine.on_message(msg)? {
                Step::Reply(reply) => {
                    write(&mut send, encode(FrameKind::Handshake, &reply)?).await?;
                }
                Step::Done { peer, room, .. } => {
                    // The host shows its device key last, so an impostor has seen our
                    // device key and name by now, but it gets nothing more.
                    let host = KnownHost {
                        device: peer.device,
                        room,
                    };
                    if self.expect.is_some_and(|known| known != host) {
                        return Err(NetError::DifferentHost);
                    }
                    return Ok((send, recv, host));
                }
            }
        }
    }
}

pub(crate) struct JoinerShared {
    pub host: KnownHost,
    pub local_addr: SocketAddr,
    endpoint: Endpoint,
    link: Arc<Link>,
    /// Our id and the host's, known after approval.
    ids: OnceLock<(PeerId, PeerId)>,
    view: Mutex<View>,
}

/// The latest the host told us.
#[derive(Default)]
struct View {
    roster: Vec<PeerInfo>,
    stats: Vec<PeerStat>,
}

impl JoinerShared {
    pub fn me(&self) -> Option<PeerId> {
        self.ids.get().map(|(me, _)| *me)
    }

    pub fn host_id(&self) -> Option<PeerId> {
        self.ids.get().map(|(_, host)| *host)
    }

    /// The connection to the host, once we are in the room.
    pub fn link(&self) -> Result<&Arc<Link>, NetError> {
        match self.ids.get() {
            Some(_) => Ok(&self.link),
            None => Err(NetError::NotJoined),
        }
    }

    pub fn roster(&self) -> Vec<PeerInfo> {
        lock(&self.view).roster.clone()
    }

    pub fn stats(&self) -> Vec<PeerStat> {
        lock(&self.view).stats.clone()
    }

    pub fn shut_down(&self) {
        self.link.stop(Some(GoodbyeReason::Left));
    }

    pub async fn close(&self) {
        self.shut_down();
        let _ = timeout(CLOSE_TIMEOUT, self.endpoint.wait_idle()).await;
        self.endpoint.close(0u32.into(), b"");
    }
}

/// Why we never got into the room.
enum NotIn {
    Refused(RefuseReason),
    Ended(Option<GoodbyeReason>),
}

impl NotIn {
    fn from_close(error: &ConnectionError) -> Self {
        match refusal_from(error) {
            Some(reason) => Self::Refused(reason),
            None => Self::Ended(goodbye_from(error)),
        }
    }
}

struct Welcome {
    me: PeerId,
    host: PeerId,
    role: Role,
    room_name: RoomName,
    roster: ControlMsg,
    sync: (SendStream, FrameReader),
}

/// The task behind a joined room.
struct Session {
    shared: Arc<JoinerShared>,
    limits: NetLimits,
    events: mpsc::Sender<NetEvent>,
}

impl Session {
    async fn run(self, send: SendStream, mut recv: FrameReader, queues: Queues) {
        let link = Arc::clone(&self.shared.link);
        let entered = tokio::select! {
            entered = self.enter(&mut recv) => entered,
            reason = link.stopped() => Err(NotIn::Ended(reason)),
        };
        let last = match entered {
            Ok(welcome) => {
                let reason = self.stay(welcome, send, recv, queues).await;
                NetEvent::Disconnected { reason }
            }
            Err(not_in) => {
                let (event, code) = match not_in {
                    NotIn::Refused(reason) => (NetEvent::Refused(reason), None),
                    NotIn::Ended(reason) => (NetEvent::Disconnected { reason }, reason),
                };
                link.conn.close(goodbye_code(code), b"");
                event
            }
        };
        let _ = self.events.send(last).await;
    }

    async fn enter(&self, recv: &mut FrameReader) -> Result<Welcome, NotIn> {
        let patience = self.limits.approval_timeout.saturating_add(APPROVAL_GRACE);
        let (me, role, room_name) = timeout(patience, self.wait_for_approval(recv))
            .await
            .unwrap_or(Err(NotIn::Refused(RefuseReason::Timeout)))?;
        let broken = NotIn::Ended(Some(GoodbyeReason::ProtocolError));
        match timeout(SETUP_TIMEOUT, self.set_up(recv, me)).await {
            Ok(Ok((host, roster, sync))) => Ok(Welcome {
                me,
                host,
                role,
                room_name,
                roster,
                sync,
            }),
            Ok(Err(NetError::Closed)) => Err(self.why_closed().await),
            Ok(Err(_)) => Err(broken),
            Err(_) => Err(NotIn::Ended(None)),
        }
    }

    async fn why_closed(&self) -> NotIn {
        NotIn::from_close(&self.shared.link.conn.closed().await)
    }

    async fn wait_for_approval(
        &self,
        recv: &mut FrameReader,
    ) -> Result<(PeerId, Role, RoomName), NotIn> {
        let mut told_to_wait = false;
        loop {
            match recv.expect(FrameKind::Handshake).await {
                Ok(HandshakeMsg::Pending) if !told_to_wait => told_to_wait = true,
                Ok(HandshakeMsg::Approved {
                    your_id,
                    role,
                    room_name,
                }) => return Ok((your_id, role, room_name)),
                Ok(HandshakeMsg::Refused(reason)) => return Err(NotIn::Refused(reason)),
                Err(NetError::Closed) => return Err(self.why_closed().await),
                Ok(_) | Err(_) => {
                    return Err(NotIn::Ended(Some(GoodbyeReason::ProtocolError)));
                }
            }
        }
    }

    /// The host's first message is the roster; it also tells us the host's id.
    async fn set_up(
        &self,
        recv: &mut FrameReader,
        me: PeerId,
    ) -> Result<(PeerId, ControlMsg, (SendStream, FrameReader)), NetError> {
        let conn = &self.shared.link.conn;
        transport::open_up(conn, Side::Joiner, &self.limits);
        let first: ControlMsg = recv.expect(FrameKind::Control).await?;
        let nonsense = NetError::Protocol(mixerlink_proto::ProtoError::BadValue);
        let ControlMsg::Roster(peers) = &first else {
            return Err(nonsense);
        };
        let host = peers.iter().find(|p| p.role == Role::Host).map(|p| p.id);
        let host = host
            .filter(|host| roster_is_sound(peers, me, *host))
            .ok_or(nonsense)?;
        let sync = open_stream(conn, StreamOpen::Sync).await?;
        Ok((host, first, sync))
    }

    async fn stay(
        &self,
        welcome: Welcome,
        send: SendStream,
        recv: FrameReader,
        queues: Queues,
    ) -> Option<GoodbyeReason> {
        let Welcome {
            me,
            host,
            role,
            room_name,
            roster,
            sync,
        } = welcome;
        let rules = Arc::new(JoinerRules {
            checks: HostChecks::new(me, host),
            shared: Arc::clone(&self.shared),
        });
        rules.remember(&roster);
        let _ = self.shared.ids.set((me, host));
        let joined = NetEvent::Joined {
            me,
            role,
            room_name,
            host,
        };
        let _ = self.events.send(joined).await;
        let roster = NetEvent::Control {
            from: host,
            msg: roster,
        };
        let _ = self.events.send(roster).await;
        let streams = Streams {
            control: (send, recv),
            sync: Some(sync),
        };
        let link = Arc::clone(&self.shared.link);
        link::run(link, queues, streams, rules, self.events.clone()).await
    }
}

struct JoinerRules {
    checks: HostChecks,
    shared: Arc<JoinerShared>,
}

impl JoinerRules {
    fn remember(&self, msg: &ControlMsg) {
        match msg {
            ControlMsg::Roster(peers) => lock(&self.shared.view).roster = peers.to_vec(),
            ControlMsg::PeerStats(stats) => lock(&self.shared.view).stats = stats.to_vec(),
            _ => {}
        }
    }
}

impl Rules for JoinerRules {
    fn peer(&self) -> PeerId {
        self.checks.host()
    }

    fn control(&self, msg: ControlMsg) -> Verdict<ControlMsg> {
        let verdict = self.checks.control(msg);
        if let Verdict::Pass(msg) = &verdict {
            self.remember(msg);
        }
        verdict
    }

    fn sync(&self, msg: SyncMsg) -> Verdict<SyncMsg> {
        self.checks.sync(msg)
    }

    fn manifest(&self, owner: PeerId) -> Verdict<PeerId> {
        self.checks.manifest(owner)
    }

    fn bulk(&self) -> Verdict<()> {
        // The number of open streams is limited, and we chose this host.
        Verdict::Pass(())
    }

    fn goodbye(&self, claimed: GoodbyeReason) -> GoodbyeReason {
        claimed
    }
}
