use crate::discovery::Advertiser;
use crate::frame::encode;
use crate::host::HostShared;
use crate::joiner::JoinerShared;
use crate::link::Link;
use crate::{BulkStream, KnownHost, NetError, Target, lock};
use core::fmt;
use mixerlink_proto::codec::FrameKind;
use mixerlink_proto::control::{ControlMsg, GoodbyeReason, PeerInfo, PeerStat, PeerStatus, Role};
use mixerlink_proto::manifest::SetupManifest;
use mixerlink_proto::sync_msg::SyncMsg;
use mixerlink_proto::{DeviceId, OfferId, PeerId, RoomId};
use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

/// Handle to an open room. Cheap to clone. When the last clone is dropped the room is
/// left (or closed, for the host), but [`Room::close`] does it more politely.
///
/// Sending never waits for a slow peer: messages go into that peer's queue, and a peer
/// whose queue is full is disconnected with `GoodbyeReason::RateLimited`.
#[derive(Clone)]
pub struct Room {
    inner: Arc<Inner>,
}

struct Inner {
    side: Side,
    advertiser: Mutex<Option<Advertiser>>,
}

enum Side {
    Host(Arc<HostShared>),
    Joiner(Arc<JoinerShared>),
}

impl Drop for Inner {
    fn drop(&mut self) {
        match &self.side {
            Side::Host(room) => room.shut_down(),
            Side::Joiner(room) => room.shut_down(),
        }
    }
}

impl fmt::Debug for Room {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Room({})", self.room_id())
    }
}

impl Room {
    pub(crate) fn host(shared: Arc<HostShared>, advertiser: Option<Advertiser>) -> Self {
        Self::new(Side::Host(shared), advertiser)
    }

    pub(crate) fn joiner(shared: Arc<JoinerShared>) -> Self {
        Self::new(Side::Joiner(shared), None)
    }

    fn new(side: Side, advertiser: Option<Advertiser>) -> Self {
        Self {
            inner: Arc::new(Inner {
                side,
                advertiser: Mutex::new(advertiser),
            }),
        }
    }

    fn as_host(&self) -> Result<&HostShared, NetError> {
        match &self.inner.side {
            Side::Host(room) => Ok(room),
            Side::Joiner(_) => Err(NetError::HostOnly),
        }
    }

    /// Our id. `None` for a joiner that has not been let in yet.
    #[must_use]
    pub fn me(&self) -> Option<PeerId> {
        match &self.inner.side {
            Side::Host(room) => Some(room.me),
            Side::Joiner(room) => room.me(),
        }
    }

    #[must_use]
    pub fn room_id(&self) -> RoomId {
        match &self.inner.side {
            Side::Host(room) => room.room_id,
            Side::Joiner(room) => room.host.room,
        }
    }

    #[must_use]
    pub fn local_addr(&self) -> SocketAddr {
        match &self.inner.side {
            Side::Host(room) => room.local_addr,
            Side::Joiner(room) => room.local_addr,
        }
    }

    /// For a joiner: the host that proved itself. Pass it as [`crate::JoinConfig::expect`]
    /// when coming back. `None` on the host itself.
    #[must_use]
    pub fn known_host(&self) -> Option<KnownHost> {
        match &self.inner.side {
            Side::Host(_) => None,
            Side::Joiner(room) => Some(room.host),
        }
    }

    /// Everybody in the room, host included. Empty for a joiner before `Joined`.
    #[must_use]
    pub fn roster(&self) -> Vec<PeerInfo> {
        match &self.inner.side {
            Side::Host(room) => room.current_roster(),
            Side::Joiner(room) => room.roster(),
        }
    }

    /// Connection quality, refreshed every two seconds.
    #[must_use]
    pub fn stats(&self) -> Vec<PeerStat> {
        match &self.inner.side {
            Side::Host(room) => room.stats(),
            Side::Joiner(room) => room.stats(),
        }
    }

    /// Fails on the host for messages that `net` sends itself (roster, stats, goodbye);
    /// see [`Room::set_status`] for the status.
    pub async fn send_control(&self, to: Target, msg: ControlMsg) -> Result<(), NetError> {
        match &self.inner.side {
            Side::Host(room) => room.send_control(to, &msg),
            Side::Joiner(room) => {
                if matches!(msg, ControlMsg::Goodbye(_)) {
                    return Err(NetError::InvalidArgument("use close to leave"));
                }
                let frame = encode(FrameKind::Control, &msg)?;
                to_host(room, to, |link| link.push_control(frame))
            }
        }
    }

    pub async fn send_sync(&self, to: Target, msg: SyncMsg) -> Result<(), NetError> {
        match &self.inner.side {
            Side::Host(room) => room.send_sync(to, &msg),
            Side::Joiner(room) => {
                let frame = encode(FrameKind::Sync, &msg)?;
                to_host(room, to, |link| link.push_sync(frame))
            }
        }
    }

    /// `owner` is whose setup this is; a joiner can only send its own.
    pub async fn send_manifest(
        &self,
        to: Target,
        owner: PeerId,
        manifest: Arc<SetupManifest>,
    ) -> Result<(), NetError> {
        let frame = encode(FrameKind::Manifest, manifest.as_ref())?;
        match &self.inner.side {
            Side::Host(room) => room.send_manifest(to, owner, &frame),
            Side::Joiner(room) => to_host(room, to, |link| link.push_manifest(owner, frame)),
        }
    }

    /// Asks `to` for the bytes of an offer. A joiner can only ask the host, who relays.
    pub async fn open_bulk(&self, to: PeerId, offer: OfferId) -> Result<BulkStream, NetError> {
        let link = match &self.inner.side {
            Side::Host(room) => room.link_to(to)?,
            Side::Joiner(room) => {
                let link = room.link()?;
                if room.host_id() != Some(to) {
                    return Err(NetError::UnknownPeer);
                }
                Arc::clone(link)
            }
        };
        link.open_bulk(offer).await
    }

    /// Shows everybody what we are doing. Works on both sides.
    pub async fn set_status(&self, status: PeerStatus) -> Result<(), NetError> {
        match &self.inner.side {
            Side::Host(room) => {
                room.set_status(status);
                Ok(())
            }
            Side::Joiner(_) => {
                self.send_control(Target::Host, ControlMsg::Status(status))
                    .await
            }
        }
    }

    // ----- host only -----

    /// Lets a waiting device in. Its `PeerJoined` event follows.
    pub async fn approve(&self, device: DeviceId, role: Role) -> Result<PeerId, NetError> {
        self.as_host()?.approve(device, role)
    }

    pub async fn deny(&self, device: DeviceId) -> Result<(), NetError> {
        self.as_host()?.deny(device)
    }

    pub async fn set_role(&self, peer: PeerId, role: Role) -> Result<(), NetError> {
        self.as_host()?.set_role(peer, role)
    }

    /// `why` is `Kicked` (may ask again, even if trusted) or `Banned` (refused for the
    /// rest of the session; store it to make it permanent).
    pub async fn remove(&self, peer: PeerId, why: GoodbyeReason) -> Result<(), NetError> {
        self.as_host()?.remove(peer, why)
    }

    /// Replaces the list of devices that need no approval.
    pub fn set_trusted(&self, trusted: HashMap<DeviceId, Role>) -> Result<(), NetError> {
        self.as_host()?.set_trusted(trusted);
        Ok(())
    }

    /// Takes back every earlier approval of this device: it must ask next time. It is not
    /// removed if it is in the room.
    pub fn forget_device(&self, device: DeviceId) -> Result<(), NetError> {
        self.as_host()?.forget_device(device);
        Ok(())
    }

    /// Replaces the ban list and removes banned devices that are in the room.
    pub fn set_banned(&self, banned: HashSet<DeviceId>) -> Result<(), NetError> {
        self.as_host()?.set_banned(banned);
        Ok(())
    }

    /// Messages of this peer that were dropped (rate limit, role or direction).
    #[must_use]
    pub fn dropped_messages(&self, peer: PeerId) -> u64 {
        self.as_host().map_or(0, |room| room.dropped(peer))
    }

    /// Says goodbye and closes. Takes at most about two seconds.
    pub async fn close(&self) {
        // Dropping it withdraws the announcement.
        drop(lock(&self.inner.advertiser).take());
        match &self.inner.side {
            Side::Host(room) => room.close().await,
            Side::Joiner(room) => room.close().await,
        }
    }
}

/// A joiner's message can only go to the host.
fn to_host(
    room: &JoinerShared,
    to: Target,
    push: impl FnOnce(&Link) -> Result<(), NetError>,
) -> Result<(), NetError> {
    let link = room.link()?;
    match to {
        Target::Host | Target::All => push(link),
        Target::Peer(id) if room.host_id() == Some(id) => push(link),
        Target::AllExcept(id) if room.host_id() != Some(id) => push(link),
        Target::AllExcept(_) => Ok(()),
        Target::Peer(_) => Err(NetError::UnknownPeer),
    }
}
