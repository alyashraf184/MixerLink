use thiserror::Error;

/// Every way a piece of outside data can be rejected.
///
/// The messages never contain the rejected data itself, so they are safe to log.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ProtoError {
    #[error("message of {actual} bytes is larger than the {max} byte limit")]
    TooLarge { actual: usize, max: usize },
    #[error("message ended before it was complete")]
    Truncated,
    #[error("message has unexpected extra bytes")]
    TrailingBytes,
    #[error("message could not be decoded")]
    Malformed,
    #[error("message could not be encoded")]
    Encode,
    #[error("text contains characters that are not allowed or is too long")]
    BadText,
    #[error("value does not fit the control it is meant for")]
    BadValue,
    #[error("index is outside the range FL Studio supports")]
    BadIndex,
    #[error("checksum does not match")]
    BadChecksum,
    #[error("not a MixerLink message")]
    NotOurs,
    #[error("unsupported protocol version {0}")]
    BadVersion(u16),
    #[error("invite code is not valid")]
    BadInvite,
    #[error("file name or path is not allowed: {0}")]
    BadPath(&'static str),
}
