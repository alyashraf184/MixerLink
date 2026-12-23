//! Handshake and room-control messages.

use crate::codec::Validate;
use crate::limits::{MAX_DISPLAY_NAME, MAX_FILE_BYTES, MAX_NOTE, MAX_PEERS, MAX_ROOM_NAME};
use crate::path_rules::SafeRelPath;
use crate::{ContentHash, DeviceId, List, OfferId, PeerId, ProtoError, RoomId, Text};
use serde::{Deserialize, Serialize};

pub type DisplayName = Text<MAX_DISPLAY_NAME>;
pub type RoomName = Text<MAX_ROOM_NAME>;
pub type Note = Text<MAX_NOTE>;

/// What a participant may do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Role {
    /// Runs the room. Exactly one per room; can never be assigned.
    Host,
    /// Sends and receives edits.
    CoOp,
    /// Receives edits only.
    Follow,
    /// Sees setups and activity; nothing is written to their FL Studio.
    Inspector,
}

impl Role {
    #[must_use]
    pub const fn may_send_edits(self) -> bool {
        matches!(self, Self::Host | Self::CoOp)
    }
    #[must_use]
    pub const fn receives_edits(self) -> bool {
        !matches!(self, Self::Inspector)
    }
    #[must_use]
    pub const fn may_offer_files(self) -> bool {
        matches!(self, Self::Host | Self::CoOp)
    }
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Host => "Host",
            Self::CoOp => "Co-op",
            Self::Follow => "Follow",
            Self::Inspector => "Inspector",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RefuseReason {
    Version,
    /// Wrong room code. Deliberately says nothing else.
    Auth,
    /// Too many failed attempts; try again later.
    LockedOut,
    RoomFull,
    Banned,
    DeniedByHost,
    Timeout,
}

/// Messages on the control stream until the host has admitted the peer.
/// See `docs/PROTOCOL.md` for the order and the cryptography.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum HandshakeMsg {
    Hello {
        version: u16,
        nonce: [u8; 32],
        pake: List<u8, 64>,
    },
    HelloReply {
        version: u16,
        room: RoomId,
        nonce: [u8; 32],
        pake: List<u8, 64>,
    },
    /// Proof that the joiner knows the room code. Always sent first.
    Confirm {
        mac: [u8; 32],
    },
    /// Proof that the host knows it too.
    ConfirmReply {
        mac: [u8; 32],
    },
    /// Long-term device key, proven by a signature over the transcript.
    Identity {
        public_key: [u8; 32],
        signature: List<u8, 64>,
        name: DisplayName,
    },
    Pending,
    Approved {
        your_id: PeerId,
        role: Role,
        room_name: RoomName,
    },
    Refused(RefuseReason),
}

impl Validate for HandshakeMsg {
    fn validate(&self) -> Result<(), ProtoError> {
        match self {
            Self::Identity {
                name, signature, ..
            } if name.is_empty() || signature.len() != 64 => Err(ProtoError::BadValue),
            Self::Approved {
                role: Role::Host, ..
            } => Err(ProtoError::BadValue),
            _ => Ok(()),
        }
    }
}

/// Things a peer reports about itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PeerStatus {
    pub paused: bool,
    pub dry_run: bool,
    pub bridge_connected: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerInfo {
    pub id: PeerId,
    pub device: DeviceId,
    pub name: DisplayName,
    pub role: Role,
    pub status: PeerStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerStat {
    pub id: PeerId,
    /// Round trip between this peer and the host.
    pub rtt_ms: u32,
    pub loss_permille: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum OfferKind {
    Checkpoint,
    Sample,
}

/// Announces a file that others may ask for. Nothing is sent until they do.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileOffer {
    pub id: OfferId,
    /// Overwritten by the host with the real sender.
    pub owner: PeerId,
    pub kind: OfferKind,
    pub path: SafeRelPath,
    pub size: u64,
    pub hash: ContentHash,
    pub note: Note,
    pub fl_version: Option<Text<32>>,
    pub created_unix_ms: u64,
}

impl FileOffer {
    pub fn check(&self) -> Result<(), ProtoError> {
        if self.size == 0 || self.size > MAX_FILE_BYTES {
            return Err(ProtoError::BadValue);
        }
        let type_ok = match self.kind {
            OfferKind::Checkpoint => self.path.is_project(),
            OfferKind::Sample => self.path.is_sample(),
        };
        if type_ok {
            Ok(())
        } else {
            Err(ProtoError::BadPath("file type does not match the offer"))
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum GoodbyeReason {
    Left,
    RoomClosed,
    Kicked,
    Banned,
    RateLimited,
    ProtocolError,
}

/// Messages on the control stream after admission.
///
/// Direction: `Roster`, `PeerStats` and `PleasePull` come from the host only; the
/// host drops them when a joiner sends them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ControlMsg {
    /// Complete participant list, sent on every change. Host is included.
    Roster(List<PeerInfo, MAX_PEERS>),
    PeerStats(List<PeerStat, MAX_PEERS>),
    Status(PeerStatus),
    Offer(FileOffer),
    OfferWithdrawn(OfferId),
    OfferDeclined(OfferId),
    /// The host asks everybody to pull this checkpoint. Still needs local consent.
    PleasePull(OfferId),
    /// Human reminder for the activity feed. The host stamps `origin`.
    Note {
        origin: PeerId,
        text: Note,
    },
    Goodbye(GoodbyeReason),
}

impl Validate for ControlMsg {
    fn validate(&self) -> Result<(), ProtoError> {
        match self {
            Self::Offer(offer) => offer.check(),
            Self::Roster(peers) => {
                let hosts = peers.iter().filter(|p| p.role == Role::Host).count();
                if hosts == 1 {
                    Ok(())
                } else {
                    Err(ProtoError::BadValue)
                }
            }
            _ => Ok(()),
        }
    }
}

/// First frame on every stream opened after admission.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum StreamOpen {
    /// The single live-sync stream (opened by the joiner, two-way).
    Sync,
    /// One-way; one manifest frame of `peer` follows.
    Manifest { peer: PeerId },
    /// Two-way; the opener wants the bytes of this offer. See [`crate::bulk`].
    Bulk { offer: OfferId },
}

impl Validate for StreamOpen {
    fn validate(&self) -> Result<(), ProtoError> {
        Ok(())
    }
}
