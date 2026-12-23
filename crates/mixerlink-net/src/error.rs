use mixerlink_crypto::CryptoError;
use mixerlink_proto::ProtoError;
use mixerlink_proto::control::RefuseReason;
use std::io;
use thiserror::Error;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum NetError {
    /// Usually `AddrInUse`: another program holds the port.
    #[error("could not open the network port ({0})")]
    Bind(io::ErrorKind),
    #[error("could not set up encryption")]
    Setup,
    #[error("no usable address was given")]
    NoAddress,
    #[error("nobody answered at that address")]
    Unreachable,
    #[error("the other side took too long")]
    Timeout,
    #[error("the host refused: {0:?}")]
    Refused(RefuseReason),
    /// Whoever answered does not know the room code: wrong room or an impostor.
    #[error("the other side could not prove that it knows the room code")]
    HostNotProven,
    /// It knows the code, but it is not the host (or room) in `JoinConfig::expect`.
    #[error("a different host answered")]
    DifferentHost,
    #[error("the other side broke the protocol: {0}")]
    Protocol(ProtoError),
    #[error("the connection is closed")]
    Closed,
    #[error("the other side cancelled the transfer")]
    StreamReset,
    #[error("the host has not let us in yet")]
    NotJoined,
    #[error("only the host can do this")]
    HostOnly,
    #[error("no such participant")]
    UnknownPeer,
    #[error("no such join request")]
    UnknownDevice,
    #[error("the room is full")]
    RoomFull,
    #[error("not allowed: {0}")]
    InvalidArgument(&'static str),
    #[error("the other side reads too slowly and was disconnected")]
    TooSlow,
    #[error("too many transfers at once")]
    TooManyStreams,
    #[error("room discovery is not available: {0}")]
    Discovery(String),
}

impl From<ProtoError> for NetError {
    fn from(e: ProtoError) -> Self {
        Self::Protocol(e)
    }
}

impl From<CryptoError> for NetError {
    fn from(e: CryptoError) -> Self {
        match e {
            CryptoError::WrongCode | CryptoError::BadIdentity => Self::HostNotProven,
            CryptoError::Version(_) => Self::Refused(RefuseReason::Version),
            CryptoError::OutOfOrder => Self::Protocol(ProtoError::Malformed),
            CryptoError::Random | CryptoError::BadKey | CryptoError::Setup => Self::Setup,
        }
    }
}
