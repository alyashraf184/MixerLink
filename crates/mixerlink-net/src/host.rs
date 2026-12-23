//! The host side: who may enter, who is in the room, and what everybody is told about it.

use crate::config::{HostConfig, NetLimits};
use crate::devices::Devices;
use crate::discovery::Advertiser;
use crate::frame::{FrameReader, encode, write};
use crate::link::{self, Link, Queues, Rules, Streams, Verdict};
use crate::rate::{Door, address_key};
use crate::room::Room;
use crate::rules::{JoinerChecks, joiner_goodbye};
use crate::transport::{self, Side};
use crate::{NetError, NetEvent, Target, lock};
use bytes::Bytes;
use mixerlink_crypto::handshake::{self, LocalIdentity, Step, VerifiedPeer};
use mixerlink_crypto::{SecretCode, random, tls};
use mixerlink_proto::codec::FrameKind;
use mixerlink_proto::control::{
    ControlMsg, DisplayName, GoodbyeReason, HandshakeMsg, PeerInfo, PeerStat, PeerStatus,
    RefuseReason, Role, RoomName,
};
use mixerlink_proto::sync_msg::SyncMsg;
use mixerlink_proto::{DeviceId, List, PeerId, RoomId};
use quinn::{Connection, Endpoint, Incoming, SendStream};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::{sleep, timeout, timeout_at};

/// How long a "no" may take to arrive before we hang up.
const REFUSE_TIMEOUT: Duration = Duration::from_secs(1);
const APPROVED_TIMEOUT: Duration = Duration::from_secs(5);
const CLOSE_TIMEOUT: Duration = Duration::from_secs(2);

/// Opens a room and starts listening.
pub async fn host(cfg: HostConfig) -> Result<(Room, mpsc::Receiver<NetEvent>), NetError> {
    let limits = cfg.limits.sane();
    let tls = tls::server_config()?;
    let config = transport::server_config(tls.config, &limits)?;
    let endpoint = Endpoint::server(config, cfg.bind).map_err(|e| NetError::Bind(e.kind()))?;
    let local_addr = endpoint
        .local_addr()
        .map_err(|e| NetError::Bind(e.kind()))?;
    let advertiser = cfg
        .advertise
        .then(|| Advertiser::start(cfg.room_id, &cfg.room_name, local_addr))
        .and_then(|started| {
            // The room still works by typing its address.
            started
                .inspect_err(|error| tracing::warn!(%error, "room is not announced"))
                .ok()
        });

    let (events, events_rx) = mpsc::channel(limits.event_queue);
    let now = Instant::now();
    let shared = Arc::new(HostShared {
        me: random::peer_id()?,
        room_id: cfg.room_id,
        room_name: cfg.room_name,
        code: SecretCode::new(cfg.code),
        local: LocalIdentity {
            identity: cfg.identity,
            name: cfg.display_name,
        },
        certificate: tls.fingerprint,
        endpoint,
        local_addr,
        events,
        door: Mutex::new(Door::new(limits.clone(), now)),
        state: Mutex::new(State {
            status: PeerStatus::default(),
            peers: BTreeMap::new(),
            pending: HashMap::new(),
            approved: HashMap::new(),
            trusted: cfg.trusted,
            banned: cfg.banned,
            kicked: HashSet::new(),
            devices: Devices::new(limits.clone()),
            closed: false,
            next_ticket: 0,
            stats: Vec::new(),
        }),
        closed: watch::Sender::new(false),
        limits,
    });
    tokio::spawn(accept_loop(Arc::clone(&shared)));
    tokio::spawn(stats_loop(Arc::clone(&shared)));
    Ok((Room::host(shared, advertiser), events_rx))
}

pub(crate) struct HostShared {
    pub me: PeerId,
    pub room_id: RoomId,
    pub local_addr: SocketAddr,
    room_name: RoomName,
    code: SecretCode,
    local: LocalIdentity,
    certificate: [u8; 32],
    limits: NetLimits,
    endpoint: Endpoint,
    events: mpsc::Sender<NetEvent>,
    door: Mutex<Door>,
    state: Mutex<State>,
    closed: watch::Sender<bool>,
}

/// Changes to this table that the app hears about are made while holding a reserved
/// place in the event channel, so events always arrive in the order of the changes.
struct State {
    status: PeerStatus,
    peers: BTreeMap<PeerId, Peer>,
    pending: HashMap<DeviceId, Pending>,
    /// Devices the host let in during this session, with their id and latest role.
    approved: HashMap<DeviceId, (PeerId, Role)>,
    trusted: HashMap<DeviceId, Role>,
    banned: HashSet<DeviceId>,
    /// Kicked and forgotten devices need a new click even when they were let in before.
    kicked: HashSet<DeviceId>,
    devices: Devices,
    closed: bool,
    next_ticket: u64,
    stats: Vec<PeerStat>,
}

struct Peer {
    /// Tells a reconnected peer's new entry from its old one.
    ticket: u64,
    info: PeerInfo,
    link: Arc<Link>,
    checks: Arc<JoinerChecks>,
    /// Resolves when the task of this connection has sent its last event.
    finished: oneshot::Receiver<()>,
    /// Packets (sent, lost) at the previous measurement.
    packets: (u64, u64),
}

struct Pending {
    ticket: u64,
    /// See `address_key`.
    address: IpAddr,
    name: DisplayName,
    conn: Connection,
    decision: oneshot::Sender<Decision>,
}

enum Decision {
    Admitted(Box<Admission>),
    Refused(RefuseReason),
}

/// Everything the connection's task needs once the peer is in the room.
struct Admission {
    ticket: u64,
    info: PeerInfo,
    link: Arc<Link>,
    queues: Queues,
    checks: Arc<JoinerChecks>,
    finished: oneshot::Sender<()>,
    /// The previous connection of the same device, if it was still around.
    replaces: Option<oneshot::Receiver<()>>,
}

enum Entry {
    Decided(Decision),
    Waiting {
        ticket: u64,
        decision: oneshot::Receiver<Decision>,
    },
}

impl State {
    fn ticket(&mut self) -> u64 {
        self.next_ticket = self.next_ticket.wrapping_add(1);
        self.next_ticket
    }

    /// Role for a device that needs no question, if any.
    fn known_role(&self, device: DeviceId) -> Option<Role> {
        if self.kicked.contains(&device) {
            return None;
        }
        let approved = self.approved.get(&device).map(|(_, role)| *role);
        approved
            .or_else(|| self.trusted.get(&device).copied())
            .filter(|role| *role != Role::Host)
    }

    fn links(&self, to: Target) -> Result<Vec<Arc<Link>>, NetError> {
        let all = |skip: Option<PeerId>| {
            let others = self.peers.iter().filter(|(id, _)| Some(**id) != skip);
            others.map(|(_, p)| Arc::clone(&p.link)).collect()
        };
        match to {
            Target::Host => Err(NetError::InvalidArgument("the host cannot message itself")),
            Target::Peer(id) => match self.peers.get(&id) {
                Some(peer) => Ok(vec![Arc::clone(&peer.link)]),
                None => Err(NetError::UnknownPeer),
            },
            Target::All => Ok(all(None)),
            Target::AllExcept(id) => Ok(all(Some(id))),
        }
    }
}

impl HostShared {
    // ----- sending -----

    fn push(
        &self,
        to: Target,
        push: impl Fn(&Link) -> Result<(), NetError>,
    ) -> Result<(), NetError> {
        let links = lock(&self.state).links(to)?;
        let results: Vec<_> = links.iter().map(|link| push(link)).collect();
        // One slow peer is no error for a message to everybody; it gets disconnected.
        match to {
            Target::Peer(_) => results.into_iter().collect(),
            _ => Ok(()),
        }
    }

    pub fn send_control(&self, to: Target, msg: &ControlMsg) -> Result<(), NetError> {
        if matches!(
            msg,
            ControlMsg::Roster(_)
                | ControlMsg::PeerStats(_)
                | ControlMsg::Goodbye(_)
                | ControlMsg::Status(_)
        ) {
            return Err(NetError::InvalidArgument("net sends this message itself"));
        }
        let frame = encode(FrameKind::Control, msg)?;
        self.push(to, |link| link.push_control(frame.clone()))
    }

    pub fn send_sync(&self, to: Target, msg: &SyncMsg) -> Result<(), NetError> {
        let frame = encode(FrameKind::Sync, msg)?;
        self.push(to, |link| link.push_sync(frame.clone()))
    }

    pub fn send_manifest(&self, to: Target, owner: PeerId, frame: &Bytes) -> Result<(), NetError> {
        self.push(to, |link| link.push_manifest(owner, frame.clone()))
    }

    pub fn link_to(&self, peer: PeerId) -> Result<Arc<Link>, NetError> {
        let state = lock(&self.state);
        let peer = state.peers.get(&peer).ok_or(NetError::UnknownPeer)?;
        Ok(Arc::clone(&peer.link))
    }

    // ----- the participant list -----

    fn roster(&self, state: &State) -> Vec<PeerInfo> {
        let host = PeerInfo {
            id: self.me,
            device: self.local.identity.device_id(),
            name: self.local.name.clone(),
            role: Role::Host,
            status: state.status,
        };
        std::iter::once(host)
            .chain(state.peers.values().map(|p| p.info.clone()))
            .collect()
    }

    pub fn current_roster(&self) -> Vec<PeerInfo> {
        self.roster(&lock(&self.state))
    }

    fn broadcast_roster(&self, state: &State) {
        let roster = ControlMsg::Roster(List::truncated(self.roster(state)));
        self.broadcast(state, &roster);
    }

    fn broadcast(&self, state: &State, msg: &ControlMsg) {
        match encode(FrameKind::Control, msg) {
            Ok(frame) => {
                for peer in state.peers.values() {
                    // A failure already ends that peer's connection.
                    let _ = peer.link.push_control(frame.clone());
                }
            }
            Err(error) => tracing::error!(%error, "could not encode a room update"),
        }
    }

    pub fn set_status(&self, status: PeerStatus) {
        let mut state = lock(&self.state);
        if state.status != status {
            state.status = status;
            self.broadcast_roster(&state);
        }
    }

    fn peer_status(&self, peer: PeerId, status: PeerStatus) {
        let mut state = lock(&self.state);
        if let Some(entry) = state.peers.get_mut(&peer)
            && entry.info.status != status
        {
            entry.info.status = status;
            self.broadcast_roster(&state);
        }
    }

    pub fn stats(&self) -> Vec<PeerStat> {
        lock(&self.state).stats.clone()
    }

    pub fn dropped(&self, peer: PeerId) -> u64 {
        let state = lock(&self.state);
        state.peers.get(&peer).map_or(0, |p| p.checks.dropped())
    }

    fn measure(&self) {
        let mut state = lock(&self.state);
        let mut stats = Vec::with_capacity(state.peers.len());
        for (id, peer) in &mut state.peers {
            let path = peer.link.conn.stats().path;
            let sent = path.sent_packets.saturating_sub(peer.packets.0);
            let lost = path.lost_packets.saturating_sub(peer.packets.1);
            peer.packets = (path.sent_packets, path.lost_packets);
            let permille = lost.saturating_mul(1_000).checked_div(sent).unwrap_or(0);
            stats.push(PeerStat {
                id: *id,
                rtt_ms: u32::try_from(path.rtt.as_millis()).unwrap_or(u32::MAX),
                loss_permille: u16::try_from(permille.min(1_000)).unwrap_or(1_000),
            });
        }
        state.stats.clone_from(&stats);
        if !stats.is_empty() {
            self.broadcast(&state, &ControlMsg::PeerStats(List::truncated(stats)));
        }
    }

    // ----- decisions of the host -----

    pub fn approve(&self, device: DeviceId, role: Role) -> Result<PeerId, NetError> {
        check_role(role)?;
        let mut state = lock(&self.state);
        let request = state
            .pending
            .remove(&device)
            .ok_or(NetError::UnknownDevice)?;
        let name = request.name.clone();
        match self.admit(&mut state, device, name, role, &request.conn) {
            Ok(admission) => {
                let id = admission.info.id;
                // If the task is gone, the receiver is too, and dropping the admission
                // would leave a ghost in the table. Take it out again.
                if let Err(Decision::Admitted(a)) =
                    request.decision.send(Decision::Admitted(admission))
                {
                    state.peers.remove(&a.info.id);
                    self.broadcast_roster(&state);
                    return Err(NetError::UnknownDevice);
                }
                Ok(id)
            }
            Err(e) => {
                // Keep the request: the host can make room and click again.
                state.pending.insert(device, request);
                Err(e)
            }
        }
    }

    pub fn deny(&self, device: DeviceId) -> Result<(), NetError> {
        let mut state = lock(&self.state);
        let request = state
            .pending
            .remove(&device)
            .ok_or(NetError::UnknownDevice)?;
        state.devices.denied(device, Instant::now());
        drop(state);
        let _ = request
            .decision
            .send(Decision::Refused(RefuseReason::DeniedByHost));
        Ok(())
    }

    pub fn set_role(&self, peer: PeerId, role: Role) -> Result<(), NetError> {
        check_role(role)?;
        let mut state = lock(&self.state);
        let entry = state.peers.get_mut(&peer).ok_or(NetError::UnknownPeer)?;
        entry.info.role = role;
        entry.checks.set_role(role);
        let device = entry.info.device;
        state.approved.insert(device, (peer, role));
        self.broadcast_roster(&state);
        Ok(())
    }

    pub fn remove(&self, peer: PeerId, why: GoodbyeReason) -> Result<(), NetError> {
        if !matches!(why, GoodbyeReason::Kicked | GoodbyeReason::Banned) {
            return Err(NetError::InvalidArgument("only kick or ban"));
        }
        let mut state = lock(&self.state);
        self.throw_out(&mut state, peer, why)?;
        self.broadcast_roster(&state);
        Ok(())
    }

    fn throw_out(
        &self,
        state: &mut State,
        peer: PeerId,
        why: GoodbyeReason,
    ) -> Result<(), NetError> {
        let entry = state.peers.remove(&peer).ok_or(NetError::UnknownPeer)?;
        let device = entry.info.device;
        state.approved.remove(&device);
        state.kicked.insert(device);
        if why == GoodbyeReason::Banned {
            state.banned.insert(device);
        }
        entry.link.stop(Some(why));
        Ok(())
    }

    pub fn set_trusted(&self, trusted: HashMap<DeviceId, Role>) {
        lock(&self.state).trusted = trusted;
    }

    /// The device keeps its place if it is here, but has to ask when it comes back.
    pub fn forget_device(&self, device: DeviceId) {
        let mut state = lock(&self.state);
        state.trusted.remove(&device);
        if state.approved.contains_key(&device) {
            state.kicked.insert(device);
        }
    }

    /// Replaces the ban list. Banned devices in the room or at the door are sent away.
    pub fn set_banned(&self, banned: HashSet<DeviceId>) {
        let mut state = lock(&self.state);
        state.banned = banned;
        let present = state.peers.iter();
        let banned_peers: Vec<PeerId> = present
            .filter(|(_, p)| state.banned.contains(&p.info.device))
            .map(|(id, _)| *id)
            .collect();
        for peer in &banned_peers {
            let _ = self.throw_out(&mut state, *peer, GoodbyeReason::Banned);
        }
        if !banned_peers.is_empty() {
            self.broadcast_roster(&state);
        }
        let waiting: Vec<DeviceId> = state.pending.keys().copied().collect();
        for device in waiting {
            if state.banned.contains(&device)
                && let Some(request) = state.pending.remove(&device)
            {
                let _ = request
                    .decision
                    .send(Decision::Refused(RefuseReason::Banned));
            }
        }
    }

    /// Puts a device into the room. The new peer's first message is the roster.
    fn admit(
        &self,
        state: &mut State,
        device: DeviceId,
        name: DisplayName,
        role: Role,
        conn: &Connection,
    ) -> Result<Box<Admission>, NetError> {
        let id = match state.approved.get(&device) {
            Some((id, _)) => *id,
            None => random::peer_id()?,
        };
        let old = state.peers.remove(&id);
        // The host itself takes one place.
        if state.peers.len().saturating_add(1) >= self.limits.max_peers {
            return Err(NetError::RoomFull);
        }
        let replaces = old.map(|old| {
            // "Left" rather than an error, so that two programs with the same device key
            // do not keep throwing each other out by reconnecting.
            old.link.stop(Some(GoodbyeReason::Left));
            old.finished
        });
        let ticket = state.ticket();
        let info = PeerInfo {
            id,
            device,
            name,
            role,
            status: PeerStatus::default(),
        };
        let (link, queues) = Link::new(conn.clone(), &self.limits);
        let device_limits = state.devices.limits(device, Instant::now());
        let checks = Arc::new(JoinerChecks::new(id, role, device_limits));
        let (finished, finished_rx) = oneshot::channel();
        state.kicked.remove(&device);
        state.devices.welcome(device);
        state.approved.insert(device, (id, role));
        state.peers.insert(
            id,
            Peer {
                ticket,
                info: info.clone(),
                link: Arc::clone(&link),
                checks: Arc::clone(&checks),
                finished: finished_rx,
                packets: (0, 0),
            },
        );
        self.broadcast_roster(state);
        Ok(Box::new(Admission {
            ticket,
            info,
            link,
            queues,
            checks,
            finished,
            replaces,
        }))
    }

    // ----- closing -----

    /// Tells everybody that the room is over. Does not wait.
    pub fn shut_down(&self) {
        let mut state = lock(&self.state);
        state.closed = true;
        for peer in state.peers.values() {
            peer.link.stop(Some(GoodbyeReason::RoomClosed));
        }
        for (_, request) in state.pending.drain() {
            let _ = request
                .decision
                .send(Decision::Refused(RefuseReason::DeniedByHost));
        }
        self.closed.send_replace(true);
    }

    pub async fn close(&self) {
        self.shut_down();
        let _ = timeout(CLOSE_TIMEOUT, self.endpoint.wait_idle()).await;
        self.endpoint.close(0u32.into(), b"");
    }

    async fn wait_closed(&self) {
        // Cannot fail: the sender lives in `self`.
        let _ = self.closed.subscribe().wait_for(|closed| *closed).await;
    }

    // ----- one connection, from first packet to goodbye -----

    async fn serve(self: Arc<Self>, incoming: Incoming, place: Place) {
        let addr = incoming.remote_address();
        let start = tokio::time::Instant::now();
        let deadline = start + self.limits.handshake_timeout;
        let first_message = deadline.min(start + self.limits.first_message_timeout);
        let connected = timeout_at(first_message, async {
            let conn = incoming.await.ok()?;
            let (send, recv) = conn.accept_bi().await.ok()?;
            Some((conn, send, FrameReader::new(recv)))
        });
        // Unfinished connections close themselves when dropped.
        let (conn, mut send, mut recv) = match connected.await {
            Ok(Some(connected)) => connected,
            Ok(None) => return,
            Err(_) => return self.count_failure(addr, true),
        };
        let proof = async {
            let hello = timeout_at(first_message, recv.expect(FrameKind::Handshake))
                .await
                .map_err(|_| NetError::Timeout)??;
            self.prove(&conn, &mut send, &mut recv, hello).await
        };
        let proof = timeout_at(deadline, proof);
        let refusal = match proof.await {
            Ok(Ok(peer)) => {
                lock(&self.door).succeeded(addr.ip());
                drop(place);
                return self.enter(conn, send, recv, peer, addr).await;
            }
            Ok(Err(NetError::Refused(reason))) => reason,
            Ok(Err(NetError::HostNotProven | NetError::Protocol(_))) => {
                self.count_failure(addr, false);
                tracing::info!(%addr, "failed attempt to join");
                // Never wait for the app here; a flood of failures may lose some events.
                let _ = self.events.try_send(NetEvent::AuthFailed { addr });
                RefuseReason::Auth
            }
            Ok(Err(NetError::Timeout)) | Err(_) => {
                self.count_failure(addr, true);
                RefuseReason::Timeout
            }
            Ok(Err(_)) => return,
        };
        refuse(&conn, send, refusal).await;
    }

    /// A silent connection only holds a place, so the host hears about it differently
    /// than about a wrong code.
    fn count_failure(&self, addr: SocketAddr, silent: bool) {
        let now = Instant::now();
        let mut door = lock(&self.door);
        let locked = door.failed(addr.ip(), now);
        if locked && silent {
            let notice = door.crowded(addr, now).notice;
            drop(door);
            self.tell_crowded(notice);
        }
    }

    fn tell_crowded(&self, notice: Option<SocketAddr>) {
        if let Some(addr) = notice {
            tracing::warn!(%addr, "too many connections without a proof");
            let _ = self.events.try_send(NetEvent::DoorCrowded { addr });
        }
    }

    async fn prove(
        &self,
        conn: &Connection,
        send: &mut SendStream,
        recv: &mut FrameReader,
        hello: HandshakeMsg,
    ) -> Result<VerifiedPeer, NetError> {
        let binding = transport::channel_binding(conn, Side::Host, self.certificate)?;
        let mut machine =
            handshake::Host::new(&self.code, binding, self.local.clone(), self.room_id);
        let mut msg = hello;
        loop {
            match machine.on_message(msg)? {
                Step::Reply(reply) => {
                    write(send, encode(FrameKind::Handshake, &reply)?).await?;
                }
                Step::Done { reply, peer, .. } => {
                    if let Some(reply) = reply {
                        write(send, encode(FrameKind::Handshake, &reply)?).await?;
                    }
                    return Ok(peer);
                }
            }
            msg = recv.expect(FrameKind::Handshake).await?;
        }
    }

    /// The code is proven. Decide, or ask the user, whether this device may come in.
    async fn enter(
        self: Arc<Self>,
        conn: Connection,
        mut send: SendStream,
        recv: FrameReader,
        peer: VerifiedPeer,
        addr: SocketAddr,
    ) {
        let device = peer.device;
        let Ok(place) = self.events.reserve().await else {
            return;
        };
        let entry = self.first_decision(&conn, peer, addr, place);
        let decision = match entry {
            Entry::Decided(decision) => decision,
            Entry::Waiting {
                ticket,
                mut decision,
            } => {
                let Ok(frame) = encode(FrameKind::Handshake, &HandshakeMsg::Pending) else {
                    return;
                };
                let _ = timeout(REFUSE_TIMEOUT, write(&mut send, frame)).await;
                let answer = tokio::select! {
                    biased;
                    answer = &mut decision => answer.ok(),
                    () = sleep(self.limits.approval_timeout) => {
                        self.withdraw(device, ticket, &mut decision).await
                    }
                    _ = conn.closed() => self.withdraw(device, ticket, &mut decision).await,
                };
                // No answer: too late, or replaced by a newer request of this device.
                answer.unwrap_or(Decision::Refused(RefuseReason::Timeout))
            }
        };
        match decision {
            Decision::Admitted(admission) => self.stay(conn, send, recv, *admission).await,
            Decision::Refused(reason) => refuse(&conn, send, reason).await,
        }
    }

    fn first_decision(
        &self,
        conn: &Connection,
        peer: VerifiedPeer,
        addr: SocketAddr,
        place: mpsc::Permit<'_, NetEvent>,
    ) -> Entry {
        let VerifiedPeer { device, name } = peer;
        let refused = |reason| Entry::Decided(Decision::Refused(reason));
        let mut state = lock(&self.state);
        if state.closed {
            return refused(RefuseReason::DeniedByHost);
        }
        if state.banned.contains(&device) {
            return refused(RefuseReason::Banned);
        }
        let now = Instant::now();
        if state.devices.waits_after_flood(device, now) {
            return refused(RefuseReason::LockedOut);
        }
        if let Some(role) = state.known_role(device) {
            // An open question about this device is answered by letting it in.
            state.pending.remove(&device);
            return match self.admit(&mut state, device, name, role, conn) {
                Ok(admission) => Entry::Decided(Decision::Admitted(admission)),
                Err(_) => refused(RefuseReason::RoomFull),
            };
        }
        if state.devices.waits_after_deny(device, now) {
            return refused(RefuseReason::DeniedByHost);
        }
        let room_full = state.peers.len().saturating_add(1) >= self.limits.max_peers;
        // An older request of this device makes room for the new one.
        let address = address_key(addr.ip());
        let others = || state.pending.iter().filter(|(d, _)| **d != device);
        let same_address = others().filter(|(_, p)| p.address == address).count();
        let queue_full = others().count() >= self.limits.max_pending
            || same_address >= self.limits.max_pending_per_address;
        if room_full || queue_full {
            return refused(RefuseReason::RoomFull);
        }
        let ticket = state.ticket();
        let (tx, decision) = oneshot::channel();
        let request = Pending {
            ticket,
            address,
            name: name.clone(),
            conn: conn.clone(),
            decision: tx,
        };
        // Dropping an older request of the same device tells its task to give up.
        state.pending.insert(device, request);
        place.send(NetEvent::JoinRequest { device, name, addr });
        Entry::Waiting { ticket, decision }
    }

    /// Takes back a join request. Returns the host's answer if it came at the last moment.
    async fn withdraw(
        &self,
        device: DeviceId,
        ticket: u64,
        decision: &mut oneshot::Receiver<Decision>,
    ) -> Option<Decision> {
        let place = self.events.reserve().await.ok();
        let mut state = lock(&self.state);
        if state.pending.get(&device).map(|p| p.ticket) == Some(ticket) {
            state.pending.remove(&device);
            if let Some(place) = place {
                place.send(NetEvent::JoinRequestGone { device });
            }
            return None;
        }
        drop(state);
        decision.try_recv().ok()
    }

    /// The peer is in the room: serve it until the connection ends.
    async fn stay(
        self: Arc<Self>,
        conn: Connection,
        mut send: SendStream,
        recv: FrameReader,
        admission: Admission,
    ) {
        let Admission {
            ticket,
            info,
            link,
            queues,
            checks,
            finished,
            replaces,
        } = admission;
        if let Some(old) = replaces {
            // Resolves (with an error) as soon as the old task is done.
            let _ = old.await;
        }
        let id = info.id;
        let approved = HandshakeMsg::Approved {
            your_id: id,
            role: info.role,
            room_name: self.room_name.clone(),
        };
        if let Ok(frame) = encode(FrameKind::Handshake, &approved) {
            // If this fails the connection is gone, and `run` returns at once.
            let _ = timeout(APPROVED_TIMEOUT, write(&mut send, frame)).await;
        }
        transport::open_up(&conn, Side::Host, &self.limits);
        let joined = NetEvent::PeerJoined { info: info.clone() };
        let _ = self.events.send(joined).await;
        let rules = Arc::new(HostRules {
            device: info.device,
            checks,
            room: Arc::downgrade(&self),
        });
        let streams = Streams {
            control: (send, recv),
            sync: None,
        };
        let reason = link::run(link, queues, streams, rules, self.events.clone()).await;

        let place = self.events.reserve().await.ok();
        let mut state = lock(&self.state);
        if state.peers.get(&id).map(|p| p.ticket) == Some(ticket) {
            state.peers.remove(&id);
            self.broadcast_roster(&state);
        }
        if let Some(place) = place {
            place.send(NetEvent::PeerLeft { peer: id, reason });
        }
        drop(state);
        let _ = finished.send(());
    }
}

fn check_role(role: Role) -> Result<(), NetError> {
    if role == Role::Host {
        return Err(NetError::InvalidArgument("a room has exactly one host"));
    }
    Ok(())
}

async fn refuse(conn: &Connection, mut send: SendStream, reason: RefuseReason) {
    let _ = timeout(REFUSE_TIMEOUT, async {
        let frame = encode(FrameKind::Handshake, &HandshakeMsg::Refused(reason))?;
        write(&mut send, frame).await?;
        let _ = send.finish();
        let _ = send.stopped().await;
        Ok::<(), NetError>(())
    })
    .await;
    conn.close(transport::refuse_code(reason), b"");
}

/// One of the few places for connections that have not proven the room code.
struct Place {
    shared: Arc<HostShared>,
    ip: IpAddr,
}

impl Drop for Place {
    fn drop(&mut self) {
        lock(&self.shared.door).leave(self.ip);
    }
}

async fn accept_loop(shared: Arc<HostShared>) {
    loop {
        let incoming = tokio::select! {
            incoming = shared.endpoint.accept() => incoming,
            () = shared.wait_closed() => None,
        };
        let Some(incoming) = incoming else { return };
        // Make the caller prove that it really has this address (one extra round trip).
        // Otherwise faked packets could use up the few places for newcomers.
        if !incoming.remote_address_validated() && incoming.may_retry() {
            let _ = incoming.retry();
            continue;
        }
        let addr = incoming.remote_address();
        let answer = lock(&shared.door).knock(addr, Instant::now());
        match answer {
            Ok(()) => {
                let place = Place {
                    shared: Arc::clone(&shared),
                    ip: addr.ip(),
                };
                tokio::spawn(Arc::clone(&shared).serve(incoming, place));
            }
            Err(turned_away) => {
                incoming.refuse();
                shared.tell_crowded(turned_away.notice);
            }
        }
    }
}

async fn stats_loop(shared: Arc<HostShared>) {
    let mut ticks = tokio::time::interval(shared.limits.stats_interval);
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            _ = ticks.tick() => shared.measure(),
            () = shared.wait_closed() => return,
        }
    }
}

struct HostRules {
    device: DeviceId,
    checks: Arc<JoinerChecks>,
    /// Weak, because the room's table (indirectly) owns this connection.
    room: Weak<HostShared>,
}

impl HostRules {
    /// Whoever is thrown out for flooding has to wait before coming back.
    fn note_flood<T>(&self, verdict: Verdict<T>) -> Verdict<T> {
        if matches!(verdict, Verdict::Disconnect(GoodbyeReason::RateLimited))
            && let Some(room) = self.room.upgrade()
        {
            lock(&room.state)
                .devices
                .flooded(self.device, Instant::now());
        }
        verdict
    }
}

impl Rules for HostRules {
    fn peer(&self) -> PeerId {
        self.checks.peer()
    }

    fn control(&self, msg: ControlMsg) -> Verdict<ControlMsg> {
        let verdict = self.note_flood(self.checks.control(msg, Instant::now()));
        if let Verdict::Pass(ControlMsg::Status(status)) = &verdict
            && let Some(room) = self.room.upgrade()
        {
            room.peer_status(self.checks.peer(), *status);
        }
        verdict
    }

    fn sync(&self, msg: SyncMsg) -> Verdict<SyncMsg> {
        self.note_flood(self.checks.sync(msg, Instant::now()))
    }

    fn manifest(&self, owner: PeerId) -> Verdict<PeerId> {
        self.note_flood(self.checks.manifest(owner, Instant::now()))
    }

    fn bulk(&self) -> Verdict<()> {
        self.note_flood(self.checks.bulk(Instant::now()))
    }

    fn goodbye(&self, claimed: GoodbyeReason) -> GoodbyeReason {
        joiner_goodbye(claimed)
    }
}
