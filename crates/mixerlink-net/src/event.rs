use crate::BulkStream;
use mixerlink_proto::control::{
    ControlMsg, DisplayName, GoodbyeReason, PeerInfo, RefuseReason, Role, RoomName,
};
use mixerlink_proto::manifest::SetupManifest;
use mixerlink_proto::sync_msg::SyncMsg;
use mixerlink_proto::{DeviceId, OfferId, PeerId};
use std::net::SocketAddr;

/// Who a message goes to. A joiner is only connected to the host, so for a joiner
/// `Host`, `All` and `Peer(host)` all mean the host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    Host,
    Peer(PeerId),
    All,
    AllExcept(PeerId),
}

#[derive(Debug)]
pub enum NetEvent {
    // --- host side ---
    /// Somebody proved the room code and waits for `approve` or `deny`. A second request
    /// from the same device replaces the first (no `JoinRequestGone` in between).
    JoinRequest {
        device: DeviceId,
        name: DisplayName,
        addr: SocketAddr,
    },
    /// The request timed out or the other side gave up. Not sent after `approve`/`deny`.
    JoinRequestGone {
        device: DeviceId,
    },
    PeerJoined {
        info: PeerInfo,
    },
    /// Always the last event of one `PeerJoined`. When a device reconnects, `PeerLeft`
    /// for the old connection comes before the new `PeerJoined`.
    PeerLeft {
        peer: PeerId,
        reason: Option<GoodbyeReason>,
    },
    AuthFailed {
        addr: SocketAddr,
    },
    /// Newcomers are being turned away because too many knock at once, or because `addr`
    /// keeps connecting without a proof. Sent at most once per `NetLimits::door_notice_pause`.
    DoorCrowded {
        addr: SocketAddr,
    },
    // --- joiner side ---
    Joined {
        me: PeerId,
        role: Role,
        room_name: RoomName,
        host: PeerId,
    },
    /// Final: the host said no.
    Refused(RefuseReason),
    /// Final: the connection ended after `join` returned.
    Disconnected {
        reason: Option<GoodbyeReason>,
    },
    // --- both ---
    Control {
        from: PeerId,
        msg: ControlMsg,
    },
    Sync {
        from: PeerId,
        msg: SyncMsg,
    },
    Manifest {
        from: PeerId,
        owner: PeerId,
        manifest: SetupManifest,
    },
    BulkRequest {
        from: PeerId,
        offer: OfferId,
        stream: BulkStream,
    },
}
