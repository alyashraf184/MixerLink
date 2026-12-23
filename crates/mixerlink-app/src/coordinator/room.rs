//! Opening, joining, leaving and reconnecting, and what a host decides about people.

use super::files::Files;
use super::live::Sync;
use super::{Coordinator, Done, Limiter};
use crate::api::{ActivityKind, BannedView, DiscoveredRoom, PendingView, Phase, RoomView};
use crate::disk::log_failure;
use crate::wording;
use mixerlink_crypto::random;
use mixerlink_net::discovery::{Browser, DiscoveryEvent};
use mixerlink_net::{
    HostConfig, JoinConfig, KnownHost, NetError, NetEvent, NetLimits, Room, Target, local_addrs,
};
use mixerlink_proto::compat::Severity;
use mixerlink_proto::control::{
    ControlMsg, DisplayName, GoodbyeReason, PeerInfo, PeerStatus, RefuseReason, Role, RoomName,
};
use mixerlink_proto::invite::{Invite, RoomCode};
use mixerlink_proto::limits::PROTOCOL_VERSION;
use mixerlink_proto::{DeviceId, List, PeerId, RoomId};
use mixerlink_store::{AuditKind, RoomHistoryEntry, TrustedDevice};
use std::collections::{HashMap, HashSet, VecDeque};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::Instant;

const MAX_DISCOVERED: usize = 64;
/// How long a joiner tries to come back after a lost connection.
const RETRY_FOR: Duration = Duration::from_secs(120);
const RETRY_FIRST: Duration = Duration::from_secs(1);
const RETRY_MAX: Duration = Duration::from_secs(8);
const PALETTE: u8 = 8;
/// A request that crossed the host's Deny on its way is answered with the same Deny.
const DENY_COUNTS_FOR: Duration = Duration::from_secs(3);
const CROWDED_NOTICE_EVERY: Duration = Duration::from_secs(300);
const MAX_LEFT: usize = 16;

#[derive(Debug, Clone)]
pub(super) struct Entrance {
    pub addrs: Vec<SocketAddr>,
    pub code: RoomCode,
    /// Set after the first time inside: everybody in the room knows the code, so coming
    /// back by itself is only safe to the very same host.
    pub expect: Option<KnownHost>,
}

pub(super) enum Stage {
    Idle,
    Opening,
    Connecting(Entrance),
    /// The room code was right; the host has to click Approve.
    Waiting(Entrance, Room),
    InRoom(Box<Live>),
}

/// Trying to come back into a room.
#[derive(Debug)]
pub(super) struct Retry {
    give_up_at: Instant,
    /// `None` while an attempt is running.
    next_at: Option<Instant>,
    delay: Duration,
    /// Connected again, but not let in yet.
    arriving: Option<Room>,
}

/// Everything about the room we are in.
pub(super) struct Live {
    /// `None` while the connection is lost.
    pub net: Option<Room>,
    pub me: PeerId,
    pub host: PeerId,
    pub view: RoomView,
    /// How to get back in. `None` for the host.
    entrance: Option<Entrance>,
    pub retry: Option<Retry>,
    started_unix_ms: u64,
    pub roster: Vec<PeerInfo>,
    pub colors: HashMap<PeerId, u8>,
    pub pending: Vec<PendingView>,
    wrong_codes: Limiter,
    crowded: Limiter,
    /// Who was turned down a moment ago.
    denied: Vec<(DeviceId, Instant)>,
    /// People who left, newest last, so that a ban still hits somebody who quickly runs away.
    left: VecDeque<PeerInfo>,
    sent_status: Option<PeerStatus>,
    pub sync: Sync,
    pub setups: super::setup::Setups,
    pub files: Files,
}

impl Live {
    pub fn is_host(&self) -> bool {
        self.me == self.host
    }

    pub fn my_role(&self) -> Role {
        if self.is_host() {
            return Role::Host;
        }
        self.peer(self.me).map_or(Role::Inspector, |p| p.role)
    }

    pub fn peer(&self, id: PeerId) -> Option<&PeerInfo> {
        self.roster.iter().find(|p| p.id == id)
    }

    pub fn name_of(&self, id: PeerId) -> String {
        self.peer(id)
            .map_or_else(|| "Somebody".to_owned(), |p| p.name.to_string())
    }

    /// Sends to the others. Being offline is not an error: after coming back everything is
    /// exchanged again.
    pub async fn tell(&self, to: Target, msg: ControlMsg) {
        if let Some(net) = &self.net
            && let Err(error) = net.send_control(to, msg).await
        {
            tracing::debug!(%error, "a message was not sent");
        }
    }

    fn give_colors(&mut self) {
        let here: HashSet<PeerId> = self.roster.iter().map(|p| p.id).collect();
        self.colors.retain(|id, _| here.contains(id));
        for peer in &self.roster {
            if !self.colors.contains_key(&peer.id) {
                let free = (0..PALETTE).find(|c| !self.colors.values().any(|used| used == c));
                self.colors.insert(peer.id, free.unwrap_or(0));
            }
        }
    }
}

/// A room that has just been opened.
pub(crate) struct Opened {
    net: Room,
    events: mpsc::Receiver<NetEvent>,
    view: RoomView,
}

struct OpenPlan {
    bind: SocketAddr,
    name: RoomName,
    config: HostConfig,
}

/// The values that belong to a new room are made here, away from the coordinator.
async fn open(plan: OpenPlan) -> Result<Box<Opened>, String> {
    let OpenPlan { bind, name, config } = plan;
    let (id, code) = (config.room_id, config.code.clone());
    let (net, events) = mixerlink_net::host(config)
        .await
        .map_err(|e| wording::host_error(&e, bind.port()))?;
    let port = net.local_addr().port();
    let ips = if bind.ip().is_unspecified() {
        tokio::task::spawn_blocking(local_addrs)
            .await
            .unwrap_or_default()
    } else {
        vec![bind.ip()]
    };
    let addrs: Vec<SocketAddr> = ips
        .into_iter()
        .take(4)
        .map(|ip| SocketAddr::new(ip, port))
        .collect();
    let invite = Invite {
        code: code.clone(),
        addrs: List::truncated(addrs.clone()),
    };
    let view = RoomView {
        id,
        name,
        code: Some(code),
        invite: invite.encode().ok(),
        addrs,
    };
    Ok(Box::new(Opened { net, events, view }))
}

impl Coordinator {
    pub(super) fn phase(&self) -> Phase {
        match &self.stage {
            Stage::Idle => Phase::Idle,
            Stage::Opening => Phase::Opening,
            Stage::Connecting(_) => Phase::Connecting,
            Stage::Waiting(..) => Phase::WaitingForApproval,
            Stage::InRoom(live) if live.is_host() => Phase::Hosting,
            Stage::InRoom(live) if live.retry.is_some() => Phase::Reconnecting,
            Stage::InRoom(_) => Phase::Joined,
        }
    }

    pub(super) fn live(&self) -> Option<&Live> {
        match &self.stage {
            Stage::InRoom(live) => Some(live),
            _ => None,
        }
    }

    pub(super) fn live_mut(&mut self) -> Option<&mut Live> {
        match &mut self.stage {
            Stage::InRoom(live) => Some(live),
            _ => None,
        }
    }

    /// The connection of a host. Tells the user when we are not one.
    fn host_net(&mut self) -> Option<Room> {
        let net = self
            .live()
            .filter(|live| live.is_host())
            .and_then(|live| live.net.clone());
        if net.is_none() {
            self.notice(Severity::Warning, "Only the host of a room can do that.");
        }
        net
    }

    fn is_free(&mut self) -> bool {
        let free = matches!(self.stage, Stage::Idle);
        if !free {
            self.notice(Severity::Warning, "Leave the current room first.");
        }
        free
    }

    /// Only for a room the user has just chosen. Coming back by itself must never undo Pause.
    fn reset_switches(&mut self) {
        self.paused = false;
        self.dry_run |= self.config.start_in_dry_run;
    }

    fn new_attempt(&mut self) -> u64 {
        self.attempt = self.attempt.wrapping_add(1);
        self.attempt
    }

    // ----- opening -----

    pub(super) fn create_room(&mut self, name: &str, port: Option<u16>, default_role: Role) {
        if !self.is_free() {
            return;
        }
        let (Ok(code), Ok(room_id)) = (random::room_code(), random::room_id()) else {
            self.notice(
                Severity::Problem,
                "Windows did not provide random numbers for a room code, so no room was opened.",
            );
            return;
        };
        if default_role != Role::Host && default_role != self.config.default_role {
            self.config.default_role = default_role;
            self.store_config();
        }
        let mut room_name = RoomName::clean(name);
        if room_name.is_empty() {
            room_name = RoomName::clean("Untitled room");
        }
        let port = port
            .or(self.options.bind.map(|b| b.port()))
            .or(self.options.port)
            .unwrap_or(self.config.port);
        let ip = self
            .options
            .bind
            .map_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED), |b| b.ip());
        let bind = SocketAddr::new(ip, port);
        let plan = OpenPlan {
            bind,
            name: room_name.clone(),
            config: HostConfig {
                bind,
                room_name,
                room_id,
                code,
                identity: self.identity.clone(),
                display_name: self.config.display_name.clone(),
                trusted: self.trusted_roles(),
                banned: self.banned_ids(),
                advertise: self.config.mdns_enabled && self.options.mdns,
                limits: NetLimits::default(),
            },
        };
        self.reset_switches();
        let attempt = self.new_attempt();
        self.stage = Stage::Opening;
        self.changed_now();
        let previous = self.closing.take();
        let done = self.done.clone();
        tokio::spawn(async move {
            // The previous room may still hold the port.
            if let Some(previous) = previous {
                let _ = previous.await;
            }
            let result = open(plan).await;
            let _ = done.send(Done::Opened { attempt, result }).await;
        });
    }

    pub(super) async fn room_opened(&mut self, attempt: u64, result: Result<Box<Opened>, String>) {
        let current = attempt == self.attempt && matches!(self.stage, Stage::Opening);
        match result {
            Ok(opened) if current => {
                let Opened { net, events, view } = *opened;
                let Some(me) = net.me() else { return };
                self.net_events = Some(events);
                self.audit(AuditKind::RoomOpened, None, &view.name);
                self.enter(net, me, me, view, None).await;
                self.info("Room opened. Share the code to let people in.");
            }
            Ok(opened) => self.close_in_background(opened.net),
            Err(text) if current => {
                self.stage = Stage::Idle;
                self.notice(Severity::Problem, text);
            }
            Err(_) => {}
        }
    }

    // ----- joining -----

    pub(super) fn join_invite(&mut self, text: &str) {
        match Invite::decode(text.trim()) {
            Ok(invite) => self.join(Entrance {
                addrs: invite.addrs.into_vec(),
                code: invite.code,
                expect: None,
            }),
            Err(_) => self.notice(
                Severity::Warning,
                "That is not a complete invite. Copy the whole text; it starts with MXLK1-.",
            ),
        }
    }

    pub(super) fn join_address(&mut self, addrs: Vec<SocketAddr>, code: &str) {
        match RoomCode::parse(code) {
            Ok(code) => self.join(Entrance {
                addrs,
                code,
                expect: None,
            }),
            Err(_) => self.notice(
                Severity::Warning,
                "That is not a complete room code. It has 12 letters and digits, like K7QF-9M2X-TR4B.",
            ),
        }
    }

    pub(super) fn join_discovered(&mut self, room: RoomId, code: &str) {
        match self.discovered.iter().find(|r| r.id == room) {
            None => self.notice(Severity::Warning, "That room is no longer available."),
            Some(found) if !found.compatible => {
                self.notice(Severity::Warning, wording::refused(RefuseReason::Version))
            }
            Some(found) => {
                let addrs = found.addrs.clone();
                self.join_address(addrs, code);
            }
        }
    }

    fn join(&mut self, entrance: Entrance) {
        if !self.is_free() {
            return;
        }
        self.reset_switches();
        self.connect(&entrance);
        self.stage = Stage::Connecting(entrance);
        self.changed_now();
    }

    fn connect(&mut self, entrance: &Entrance) {
        let attempt = self.new_attempt();
        let config = JoinConfig {
            addrs: entrance.addrs.clone(),
            code: entrance.code.clone(),
            identity: self.identity.clone(),
            display_name: self.config.display_name.clone(),
            expect: entrance.expect,
            limits: NetLimits::default(),
        };
        let done = self.done.clone();
        tokio::spawn(async move {
            let result = mixerlink_net::join(config).await;
            let _ = done.send(Done::Connected { attempt, result }).await;
        });
    }

    /// The host accepted the room code, or the attempt failed.
    pub(super) fn connected(
        &mut self,
        attempt: u64,
        result: Result<(Room, mpsc::Receiver<NetEvent>), NetError>,
    ) {
        if attempt != self.attempt {
            if let Ok((net, _)) = result {
                self.close_in_background(net);
            }
            return;
        }
        if let Some(retry) = self.live_mut().and_then(|live| live.retry.as_mut()) {
            match result {
                Ok((net, events)) => {
                    retry.arriving = Some(net);
                    self.net_events = Some(events);
                }
                Err(error) => self.retry_failed(&error),
            }
            return;
        }
        match (std::mem::replace(&mut self.stage, Stage::Idle), result) {
            (Stage::Connecting(entrance), Ok((net, events))) => {
                self.net_events = Some(events);
                self.stage = Stage::Waiting(entrance, net);
                self.changed_now();
            }
            (Stage::Connecting(_), Err(error)) => {
                self.notice(Severity::Warning, wording::join_error(&error));
            }
            (other, _) => self.stage = other,
        }
    }

    async fn let_in(&mut self, me: PeerId, host: PeerId, name: RoomName) {
        let arriving = self
            .live_mut()
            .and_then(|live| live.retry.as_mut())
            .and_then(|retry| retry.arriving.take());
        if let Some(net) = arriving {
            if let Some(live) = self.live_mut()
                && live.me == me
            {
                live.net = Some(net);
                live.retry = None;
                live.host = host;
                live.sent_status = None;
                self.info("Connected again.");
                self.changed_now();
                self.catch_up().await;
                return;
            }
            // The host no longer knows who we were, so this is a fresh start.
            let entrance = self.live().and_then(|live| live.entrance.clone());
            // These events belong to the new connection, not to the room that ends here.
            let events = self.net_events.take();
            self.end_room().await;
            self.net_events = events;
            if let Some(entrance) = entrance {
                self.enter_as_guest(net, me, host, name, entrance).await;
            }
            return;
        }
        match std::mem::replace(&mut self.stage, Stage::Idle) {
            Stage::Waiting(entrance, net) => {
                self.enter_as_guest(net, me, host, name, entrance).await;
            }
            other => self.stage = other,
        }
    }

    async fn enter_as_guest(
        &mut self,
        net: Room,
        me: PeerId,
        host: PeerId,
        name: RoomName,
        mut entrance: Entrance,
    ) {
        entrance.expect = net.known_host();
        let view = RoomView {
            id: net.room_id(),
            name,
            code: None,
            invite: None,
            addrs: entrance.addrs.clone(),
        };
        self.enter(net, me, host, view, Some(entrance)).await;
        self.info("You joined the room.");
        self.catch_up().await;
    }

    /// The common part for host and guest.
    async fn enter(
        &mut self,
        net: Room,
        me: PeerId,
        host: PeerId,
        view: RoomView,
        entrance: Option<Entrance>,
    ) {
        let now = self.now_ms();
        let live = Live {
            me,
            host,
            view,
            entrance,
            retry: None,
            started_unix_ms: now,
            roster: Vec::new(),
            colors: HashMap::new(),
            pending: Vec::new(),
            wrong_codes: Limiter::new(1, Duration::from_secs(10)),
            crowded: Limiter::new(1, CROWDED_NOTICE_EVERY),
            denied: Vec::new(),
            left: VecDeque::new(),
            sent_status: None,
            sync: self.new_sync(me, me == host),
            setups: super::setup::Setups::default(),
            files: Files::default(),
            net: Some(net),
        };
        self.stage = Stage::InRoom(Box::new(live));
        self.record_history(None);
        self.roster_changed().await;
        self.changed_now();
        tracing::info!(host = me == host, "entered a room");
    }

    fn record_history(&self, ended: Option<u64>) {
        let Some(live) = self.live() else { return };
        let entry = RoomHistoryEntry {
            room: live.view.id,
            name: live.view.name.clone(),
            hosted: live.is_host(),
            host_addr: live
                .entrance
                .as_ref()
                .and_then(|e| e.addrs.first().copied()),
            started_unix_ms: live.started_unix_ms,
            ended_unix_ms: ended,
        };
        self.disk.side_note(move |shelf| {
            log_failure("room history", shelf.store.record_room(&entry));
            None
        });
    }

    // ----- leaving -----

    pub(super) async fn leave_room(&mut self) {
        let text = match self.phase() {
            Phase::Idle => return,
            Phase::Hosting => "Room closed.",
            Phase::Joined | Phase::Reconnecting => "You left the room.",
            Phase::Opening | Phase::Connecting | Phase::WaitingForApproval => "Cancelled.",
        };
        self.end_room().await;
        self.info(text);
    }

    /// Back to `Idle` from any stage. Unfinished transfers stop, live notes end.
    pub(super) async fn end_room(&mut self) {
        self.new_attempt();
        self.net_events = None;
        if self.live().is_some() {
            self.audit_repeated_downloads();
            let now = self.now_ms();
            self.record_history(Some(now));
            if self.live().is_some_and(Live::is_host) {
                self.audit(AuditKind::RoomClosed, None, "");
            }
            self.silence().await;
        }
        let net = match std::mem::replace(&mut self.stage, Stage::Idle) {
            Stage::Waiting(_, net) => Some(net),
            Stage::InRoom(live) => {
                let arriving = live.retry.and_then(|r| r.arriving);
                live.net.or(arriving)
            }
            Stage::Idle | Stage::Opening | Stage::Connecting(_) => None,
        };
        if let Some(net) = net {
            self.close_in_background(net);
        }
        self.compare_setups();
        self.changed_now();
    }

    fn close_in_background(&mut self, net: Room) {
        let previous = self.closing.take();
        self.closing = Some(tokio::spawn(async move {
            net.close().await;
            if let Some(previous) = previous {
                let _ = previous.await;
            }
        }));
    }

    // ----- lost connection -----

    async fn disconnected(&mut self, reason: Option<GoodbyeReason>) {
        self.net_events = None;
        let retrying = self.live().is_some_and(|live| live.retry.is_some());
        if self.live().is_none() || reason.is_some() {
            if matches!(self.stage, Stage::Idle) {
                return;
            }
            self.end_room().await;
            self.notice(Severity::Warning, wording::ended(reason));
            return;
        }
        if retrying {
            self.retry_failed(&NetError::Closed);
            return;
        }
        self.silence().await;
        let now = Instant::now();
        if let Some(live) = self.live_mut() {
            live.net = None;
            live.retry = Some(Retry {
                give_up_at: now + RETRY_FOR,
                next_at: Some(now + RETRY_FIRST),
                delay: RETRY_FIRST,
                arriving: None,
            });
        }
        // Edits made from now on wait until the room's state has arrived again.
        self.apply_pause();
        self.warn("The connection to the host was lost. Trying to come back.");
        self.changed_now();
    }

    fn retry_failed(&mut self, error: &NetError) {
        let final_answer = match error {
            NetError::HostNotProven | NetError::DifferentHost => true,
            NetError::Refused(reason) => matches!(
                reason,
                RefuseReason::Auth
                    | RefuseReason::Banned
                    | RefuseReason::DeniedByHost
                    | RefuseReason::Version
            ),
            _ => false,
        };
        if final_answer {
            let severity = if *error == NetError::DifferentHost {
                Severity::Problem
            } else {
                Severity::Warning
            };
            self.give_up(severity, &wording::join_error(error));
            return;
        }
        if let Some(retry) = self.live_mut().and_then(|live| live.retry.as_mut()) {
            retry.arriving = None;
            retry.delay = (retry.delay * 2).min(RETRY_MAX);
            retry.next_at = Some(Instant::now() + retry.delay);
        }
    }

    /// Ends a room that cannot be reached any more.
    fn give_up(&mut self, severity: Severity, why: &str) {
        self.new_attempt();
        self.net_events = None;
        self.audit_repeated_downloads();
        let now = self.now_ms();
        self.record_history(Some(now));
        if let Stage::InRoom(live) = std::mem::replace(&mut self.stage, Stage::Idle)
            && let Some(net) = live.retry.and_then(|r| r.arriving)
        {
            self.close_in_background(net);
        }
        self.compare_setups();
        self.notice(
            severity,
            format!("MixerLink could not get back into the room. {why}"),
        );
    }

    pub(super) fn room_timers(&self) -> Vec<Option<Instant>> {
        let Some(live) = self.live() else {
            return Vec::new();
        };
        let retry = live.retry.as_ref();
        vec![
            retry.map(|r| r.give_up_at),
            retry.and_then(|r| r.next_at),
            live.net.as_ref().and(live.sync.ask_again_at()),
            live.net.as_ref().and(live.setups.send_at),
            self.engine_wake(),
        ]
    }

    pub(super) async fn run_room_timers(&mut self, now: Instant) {
        let Some(live) = self.live_mut() else { return };
        if let Some(retry) = &mut live.retry {
            if now >= retry.give_up_at {
                self.give_up(
                    Severity::Warning,
                    "The host did not answer for two minutes.",
                );
            } else if retry.next_at.is_some_and(|at| now >= at) {
                retry.next_at = None;
                if let Some(entrance) = live.entrance.clone() {
                    self.connect(&entrance);
                }
            }
            return;
        }
        if live.sync.ask_again_at().is_some_and(|at| now >= at) {
            self.request_snapshot().await;
        }
        self.share_setup().await;
    }

    // ----- network events -----

    pub(super) async fn net_event(&mut self, event: Option<NetEvent>) {
        let Some(event) = event else {
            // The connection ended without a last word.
            self.disconnected(None).await;
            return;
        };
        match event {
            NetEvent::JoinRequest { device, name, addr } => {
                self.join_request(device, name, addr).await;
            }
            NetEvent::JoinRequestGone { device } => {
                if let Some(live) = self.live_mut() {
                    live.pending.retain(|p| p.device != device);
                }
                self.changed_now();
            }
            NetEvent::PeerJoined { info } => self.peer_joined(info).await,
            NetEvent::PeerLeft { peer, reason } => self.peer_left(peer, reason).await,
            NetEvent::AuthFailed { .. } => self.wrong_code(),
            NetEvent::DoorCrowded { addr } => self.door_crowded(addr),
            NetEvent::Joined {
                me,
                room_name,
                host,
                ..
            } => self.let_in(me, host, room_name).await,
            NetEvent::Refused(reason) => {
                if self.live().is_some() {
                    self.retry_failed(&NetError::Refused(reason));
                } else {
                    self.end_room().await;
                    self.notice(Severity::Warning, wording::refused(reason));
                }
            }
            NetEvent::Disconnected { reason } => self.disconnected(reason).await,
            NetEvent::Control { from, msg } => self.control(from, msg).await,
            NetEvent::Sync { from, msg } => self.sync_message(from, msg).await,
            NetEvent::Manifest {
                from,
                owner,
                manifest,
            } => self.setup_arrived(from, owner, manifest).await,
            NetEvent::BulkRequest {
                from,
                offer,
                stream,
            } => self.file_requested(from, offer, stream),
        }
    }

    async fn control(&mut self, from: PeerId, msg: ControlMsg) {
        match msg {
            ControlMsg::Roster(_) | ControlMsg::Status(_) => self.roster_changed().await,
            ControlMsg::PeerStats(_) => self.changed(),
            ControlMsg::Offer(offer) => self.offer_arrived(from, offer).await,
            ControlMsg::OfferWithdrawn(id) => self.offer_withdrawn(from, id).await,
            ControlMsg::OfferDeclined(id) => self.offer_declined(from, id).await,
            ControlMsg::PleasePull(id) => self.pull_requested(id),
            ControlMsg::Note { origin, text } => self.note_arrived(from, origin, text).await,
            // Handled by the network part, which reports the end of the connection.
            ControlMsg::Goodbye(_) => {}
        }
    }

    /// Takes over the current list of people and what follows from it.
    pub(super) async fn roster_changed(&mut self) {
        let Some(live) = self.live_mut() else { return };
        let Some(net) = &live.net else { return };
        let roster = net.roster();
        let who = |list: &[PeerInfo]| -> Vec<(PeerId, DisplayName)> {
            list.iter().map(|p| (p.id, p.name.clone())).collect()
        };
        let new_people = who(&roster) != who(&live.roster);
        let role_before = live.peer(live.me).map(|p| p.role);
        live.roster = roster;
        live.give_colors();
        // Whoever left or may no longer play cannot end their notes themselves.
        let stuck_notes = live
            .sync
            .playing
            .iter()
            .any(|id| live.peer(*id).is_none_or(|p| !p.role.may_send_edits()));
        let role = live.my_role();
        if new_people {
            self.compare_setups();
        }
        if stuck_notes {
            self.silence().await;
        }
        if role_before != Some(role) {
            self.my_role_changed(role_before, role).await;
        }
        self.changed();
    }

    // ----- people (host) -----

    /// Whether another device already uses this name: in the room, waiting, or remembered.
    /// Anybody can choose any name, so this may be somebody pretending to be a friend.
    pub(super) fn name_in_use(&self, live: &Live, device: DeviceId, name: &str) -> bool {
        let plain = |name: &str| name.trim().to_lowercase();
        let wanted = plain(name);
        let here = live.roster.iter().map(|p| (p.device, &p.name));
        let waiting = live.pending.iter().map(|p| (p.device, &p.name));
        let known = self.trusted.values().map(|d| (d.device, &d.name));
        here.chain(waiting)
            .chain(known)
            .any(|(other, name)| other != device && plain(name) == wanted)
    }

    async fn join_request(&mut self, device: DeviceId, name: DisplayName, addr: SocketAddr) {
        let trusted = self.trusted.contains_key(&device);
        let Some(live) = self.live_mut() else { return };
        live.denied.retain(|(_, at)| at.elapsed() < DENY_COUNTS_FOR);
        if live.denied.iter().any(|(who, _)| *who == device) {
            // Asked again before the host's answer had arrived.
            if let Some(net) = live.net.clone() {
                let _ = net.deny(device).await;
            }
            return;
        }
        live.pending.retain(|p| p.device != device);
        live.pending.push(PendingView {
            device,
            name: name.clone(),
            addr,
            trusted,
            // Filled in by the view, because it changes with the people around.
            name_in_use: false,
        });
        let copied = self
            .live()
            .is_some_and(|live| self.name_in_use(live, device, &name));
        if copied {
            self.warn(format!(
                "{name} wants to join, but somebody else already has this name. Compare the device number before you approve."
            ));
        } else {
            self.info(format!("{name} wants to join."));
        }
        self.changed_now();
    }

    fn door_crowded(&mut self, addr: SocketAddr) {
        if self.live_mut().is_some_and(|live| live.crowded.allow()) {
            self.notice(
                Severity::Warning,
                format!(
                    "Somebody at {} keeps knocking, so some newcomers are turned away for a moment. If a friend cannot get in, let them try again in a minute. If it does not stop, open a new room: it gets a new code.",
                    addr.ip()
                ),
            );
        }
    }

    fn wrong_code(&mut self) {
        let first = self.live_mut().is_some_and(|live| live.wrong_codes.allow());
        if first {
            self.audit(AuditKind::WrongRoomCode, None, "");
            self.warn("Somebody tried to join with a wrong room code.");
        }
    }

    async fn peer_joined(&mut self, info: PeerInfo) {
        let Some(live) = self.live_mut() else { return };
        live.pending.retain(|p| p.device != info.device);
        live.sync.peer_arrived(info.id);
        self.roster_changed().await;
        if let Some(known) = self.trusted.get_mut(&info.device) {
            let now = (self.options.clock)();
            known.name = info.name.clone();
            known.last_seen_unix_ms = now;
            let (device, name) = (info.device, info.name.clone());
            self.disk.side_note(move |shelf| {
                log_failure("device", shelf.store.mark_seen(device, &name, now));
                None
            });
        }
        self.send_setups_to(info.id).await;
        self.send_offers_to(info.id).await;
        let text = format!("{} joined as {}.", info.name, info.role.label());
        self.info(text);
        self.changed_now();
        self.hint(&format!("MixerLink: {} joined", info.name)).await;
    }

    async fn peer_left(&mut self, peer: PeerId, reason: Option<GoodbyeReason>) {
        let Some(live) = self.live_mut() else { return };
        let name = live.name_of(peer);
        let info = live.peer(peer).cloned();
        let was_here = info.is_some();
        live.left.extend(info);
        if live.left.len() > MAX_LEFT {
            live.left.pop_front();
        }
        live.sync.peer_gone(peer, reason);
        self.owner_left(peer).await;
        self.roster_changed().await;
        // Somebody who was turned away at the door was never announced.
        if was_here {
            self.info(format!("{name} {}.", wording::went_away(reason)));
            self.changed_now();
            self.hint(&format!("MixerLink: {name} left")).await;
        }
    }

    pub(super) async fn approve(&mut self, device: DeviceId, role: Role, remember: bool) {
        let Some(net) = self.host_net() else { return };
        let waiting = self
            .live()
            .and_then(|live| live.pending.iter().find(|p| p.device == device))
            .map(|p| p.name.clone());
        match net.approve(device, role).await {
            Ok(_) => {
                if let Some(live) = self.live_mut() {
                    live.pending.retain(|p| p.device != device);
                }
                self.audit(AuditKind::JoinApproved, Some(device), role.label());
                if remember {
                    self.trust(device, waiting.unwrap_or_default(), role);
                }
            }
            Err(NetError::UnknownDevice) => {
                if let Some(live) = self.live_mut() {
                    live.pending.retain(|p| p.device != device);
                }
                self.notice(Severity::Info, "They are no longer waiting.");
            }
            Err(NetError::RoomFull) => self.notice(
                Severity::Warning,
                "The room is full. Remove somebody first, then approve again.",
            ),
            Err(error) => self.notice(Severity::Warning, format!("That did not work: {error}.")),
        }
        self.changed_now();
    }

    pub(super) async fn deny(&mut self, device: DeviceId) {
        let Some(net) = self.host_net() else { return };
        // An error means that they stopped waiting, which is just as good.
        let _ = net.deny(device).await;
        if let Some(live) = self.live_mut() {
            live.pending.retain(|p| p.device != device);
            live.denied.push((device, Instant::now()));
        }
        self.audit(AuditKind::JoinDenied, Some(device), "");
        self.info("You turned down a join request.");
        self.changed_now();
    }

    pub(super) async fn set_role(&mut self, peer: PeerId, role: Role) {
        let Some(net) = self.host_net() else { return };
        if let Err(error) = net.set_role(peer, role).await {
            self.notice(
                Severity::Warning,
                format!("The role was not changed: {error}."),
            );
            return;
        }
        self.roster_changed().await;
        let Some(info) = self.live().and_then(|live| live.peer(peer)).cloned() else {
            return;
        };
        self.audit(AuditKind::RoleChanged, Some(info.device), role.label());
        if self.trusted.contains_key(&info.device) {
            self.trust(info.device, info.name.clone(), role);
        }
        self.info(format!("{} is now {}.", info.name, role.label()));
        self.changed_now();
    }

    pub(super) async fn remove_peer(&mut self, peer: PeerId, ban: bool) {
        let Some(net) = self.host_net() else { return };
        let info = self.live().and_then(|live| {
            let gone = live.left.iter().rev().filter(|_| ban);
            live.roster
                .iter()
                .chain(gone)
                .find(|p| p.id == peer)
                .cloned()
        });
        let Some(info) = info else {
            self.notice(Severity::Info, "They have already left the room.");
            return;
        };
        let ban = ban && Some(peer) != net.me();
        if ban {
            // Stored first, so the ban counts even if the program ends right now.
            let (device, name) = (info.device, info.name.clone());
            let now = self.now_ms();
            self.banned.insert(
                device,
                BannedView {
                    device,
                    name: name.to_string(),
                    banned_unix_ms: now,
                },
            );
            self.trusted.remove(&device);
            self.disk.save(
                "The ban only counts until you close MixerLink, because it could not be saved",
                move |shelf| shelf.store.ban_device(device, &name, now),
            );
            let _ = net.set_trusted(self.trusted_roles());
            // Also removes them, whether they are in the room or waiting at the door.
            let _ = net.set_banned(self.banned_ids());
            if let Some(live) = self.live_mut() {
                live.pending.retain(|p| p.device != device);
            }
            self.audit(AuditKind::Banned, Some(device), "");
        } else {
            match net.remove(peer, GoodbyeReason::Kicked).await {
                Ok(()) => self.audit(AuditKind::Kicked, Some(info.device), ""),
                Err(error) => {
                    self.notice(Severity::Warning, format!("That did not work: {error}."));
                }
            }
        }
        self.changed_now();
    }

    // ----- remembered devices -----

    pub(super) fn trusted_roles(&self) -> HashMap<DeviceId, Role> {
        self.trusted.values().map(|d| (d.device, d.role)).collect()
    }

    fn trust(&mut self, device: DeviceId, name: DisplayName, role: Role) {
        let now = self.now_ms();
        let known = self.trusted.get(&device);
        if known.is_none() {
            self.audit(AuditKind::DeviceTrusted, Some(device), role.label());
        }
        let first_seen_unix_ms = known.map_or(now, |d| d.first_seen_unix_ms);
        self.trusted.insert(
            device,
            TrustedDevice {
                device,
                name: name.clone(),
                role,
                first_seen_unix_ms,
                last_seen_unix_ms: now,
            },
        );
        self.disk
            .save("The device could not be remembered", move |shelf| {
                shelf.store.trust_device(device, &name, role, now)
            });
        self.trust_changed();
    }

    pub(super) fn forget_device(&mut self, device: DeviceId) {
        if self.trusted.remove(&device).is_none() {
            return;
        }
        self.disk.save(
            "The device is only forgotten until you close MixerLink, because that could not be saved",
            move |shelf| shelf.store.forget_device(device).map(drop),
        );
        self.audit(AuditKind::DeviceForgotten, Some(device), "");
        if let Some(net) = self.hosted() {
            let _ = net.forget_device(device);
        }
        self.trust_changed();
    }

    pub(super) fn unban_device(&mut self, device: DeviceId) {
        let Some(gone) = self.banned.remove(&device) else {
            return;
        };
        self.disk
            .save("The ban could not be removed for good", move |shelf| {
                shelf.store.unban_device(device).map(drop)
            });
        self.audit(AuditKind::Unbanned, Some(device), "");
        if let Some(net) = self.hosted() {
            let _ = net.set_banned(self.banned_ids());
        }
        self.info(format!("{} may ask to join again.", gone.name));
        self.changed_now();
    }

    fn banned_ids(&self) -> HashSet<DeviceId> {
        self.banned.keys().copied().collect()
    }

    /// The connection of the room we host, if any.
    fn hosted(&self) -> Option<&Room> {
        let live = self.live().filter(|live| live.is_host())?;
        live.net.as_ref()
    }

    fn trust_changed(&mut self) {
        let roles = self.trusted_roles();
        if let Some(net) = self.hosted() {
            let _ = net.set_trusted(roles);
        }
        self.changed_now();
    }

    // ----- status -----

    /// Shows the others whether we are paused, in dry-run, or without FL Studio.
    pub(super) async fn share_status(&mut self) {
        let status = PeerStatus {
            paused: self.paused,
            dry_run: self.dry_run,
            bridge_connected: self.fl.connected(),
        };
        let Some(live) = self.live_mut() else { return };
        if live.sent_status == Some(status) {
            return;
        }
        let Some(net) = &live.net else { return };
        live.sent_status = Some(status);
        if let Err(error) = net.set_status(status).await {
            tracing::debug!(%error, "the status was not sent");
        }
        self.roster_changed().await;
    }

    // ----- notes -----

    pub(super) async fn send_note(&mut self, text: mixerlink_proto::control::Note) {
        let connected = self.live().filter(|live| live.net.is_some());
        let Some(live) = connected else {
            self.notice(Severity::Warning, "You are not connected to a room.");
            return;
        };
        if text.is_empty() {
            return;
        }
        let me = live.me;
        let msg = ControlMsg::Note {
            origin: me,
            text: text.clone(),
        };
        live.tell(Target::All, msg).await;
        self.log(Some(me), ActivityKind::Note(text.to_string()));
    }

    async fn note_arrived(
        &mut self,
        from: PeerId,
        origin: PeerId,
        text: mixerlink_proto::control::Note,
    ) {
        let Some(live) = self.live() else { return };
        // On the host the sender is certain; a guest relies on the host's word.
        let origin = if live.is_host() { from } else { origin };
        if live.is_host() {
            let msg = ControlMsg::Note {
                origin,
                text: text.clone(),
            };
            live.tell(Target::AllExcept(from), msg).await;
        }
        self.log(Some(origin), ActivityKind::Note(text.to_string()));
    }

    // ----- discovery -----

    pub(super) fn follow_discovery_setting(&mut self) {
        let wanted = self.config.mdns_enabled && self.options.mdns;
        if wanted == self.browser.is_some() {
            return;
        }
        self.browser = None;
        self.found_events = None;
        self.discovered.clear();
        if wanted {
            match Browser::start() {
                Ok((browser, events)) => {
                    self.browser = Some(browser);
                    self.found_events = Some(events);
                }
                Err(error) => {
                    tracing::warn!(%error, "no room discovery");
                    self.warn(
                        "Rooms on this network cannot be listed. Join with an invite instead.",
                    );
                }
            }
        }
        self.changed();
    }

    pub(super) fn discovery(&mut self, event: Option<DiscoveryEvent>) {
        match event {
            None => self.found_events = None,
            Some(DiscoveryEvent::Lost { room }) => self.discovered.retain(|r| r.id != room),
            Some(DiscoveryEvent::Found {
                room,
                name,
                addrs,
                version,
            }) => {
                self.discovered.retain(|r| r.id != room);
                if self.discovered.len() < MAX_DISCOVERED {
                    self.discovered.push(DiscoveredRoom {
                        id: room,
                        name,
                        addrs,
                        compatible: version == PROTOCOL_VERSION,
                    });
                }
            }
        }
        self.changed();
    }
}
