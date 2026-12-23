//! Random values from the operating system (through ring).

use crate::CryptoError;
use mixerlink_proto::invite::{ROOM_CODE_LEN, RoomCode};
use mixerlink_proto::{OfferId, PeerId, RoomId};
use ring::rand::{SecureRandom, SystemRandom};
use zeroize::Zeroizing;

fn fill<const N: usize>() -> Result<[u8; N], CryptoError> {
    let mut out = [0u8; N];
    SystemRandom::new()
        .fill(&mut out)
        .map_err(|_| CryptoError::Random)?;
    Ok(out)
}

/// A new room code with 60 random bits.
pub fn room_code() -> Result<RoomCode, CryptoError> {
    let bytes = Zeroizing::new(fill::<ROOM_CODE_LEN>()?);
    Ok(RoomCode::from_random(*bytes))
}

pub fn peer_id() -> Result<PeerId, CryptoError> {
    fill().map(PeerId)
}

pub fn room_id() -> Result<RoomId, CryptoError> {
    fill().map(RoomId)
}

pub fn offer_id() -> Result<OfferId, CryptoError> {
    fill().map(OfferId)
}

pub fn bytes32() -> Result<[u8; 32], CryptoError> {
    fill()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_differ() {
        assert_ne!(peer_id().unwrap(), peer_id().unwrap());
        assert_ne!(room_code().unwrap(), room_code().unwrap());
        assert_ne!(bytes32().unwrap(), [0; 32]);
    }
}
