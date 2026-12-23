use crate::CryptoError;
use core::fmt;
use mixerlink_proto::DeviceId;
use ring::digest;
use ring::rand::SystemRandom;
use ring::signature::{ED25519, Ed25519KeyPair, KeyPair, UnparsedPublicKey};
use zeroize::Zeroizing;

/// This computer's long-term Ed25519 key. Hosts use it to recognise a device they
/// trusted before; it never replaces the room code.
pub struct DeviceIdentity {
    key: Ed25519KeyPair,
    public: [u8; 32],
}

impl DeviceIdentity {
    /// Makes a new key. The second value is the PKCS#8 file content to store; it is
    /// the secret, and is wiped from memory when dropped.
    pub fn generate() -> Result<(Self, Zeroizing<Vec<u8>>), CryptoError> {
        let document = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new())
            .map_err(|_| CryptoError::Random)?;
        let bytes = Zeroizing::new(document.as_ref().to_vec());
        Ok((Self::from_pkcs8(&bytes)?, bytes))
    }

    pub fn from_pkcs8(bytes: &[u8]) -> Result<Self, CryptoError> {
        // Also checks that the stored public half belongs to the private half.
        let key = Ed25519KeyPair::from_pkcs8(bytes).map_err(|_| CryptoError::BadKey)?;
        let public = key
            .public_key()
            .as_ref()
            .try_into()
            .map_err(|_| CryptoError::BadKey)?;
        Ok(Self { key, public })
    }

    /// SHA-256 of the public key.
    #[must_use]
    pub fn device_id(&self) -> DeviceId {
        device_id_of(&self.public)
    }

    pub(crate) fn public_key(&self) -> [u8; 32] {
        self.public
    }

    pub(crate) fn sign(&self, message: &[u8]) -> Vec<u8> {
        self.key.sign(message).as_ref().to_vec()
    }
}

impl fmt::Debug for DeviceIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "DeviceIdentity({})", self.device_id())
    }
}

pub(crate) fn sha256(data: &[u8]) -> [u8; 32] {
    let mut out = [0u8; 32];
    for (to, from) in out
        .iter_mut()
        .zip(digest::digest(&digest::SHA256, data).as_ref())
    {
        *to = *from;
    }
    out
}

pub(crate) fn device_id_of(public_key: &[u8; 32]) -> DeviceId {
    DeviceId(sha256(public_key))
}

pub(crate) fn verify(public_key: &[u8; 32], message: &[u8], signature: &[u8]) -> bool {
    UnparsedPublicKey::new(&ED25519, public_key)
        .verify(message, signature)
        .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stored_key_gives_the_same_device() {
        let (a, bytes) = DeviceIdentity::generate().unwrap();
        let b = DeviceIdentity::from_pkcs8(&bytes).unwrap();
        assert_eq!(a.device_id(), b.device_id());
        let sig = a.sign(b"hello");
        assert!(verify(&b.public_key(), b"hello", &sig));
        assert!(!verify(&b.public_key(), b"hellO", &sig));
    }

    #[test]
    fn damaged_key_is_refused() {
        let (_, bytes) = DeviceIdentity::generate().unwrap();
        assert!(DeviceIdentity::from_pkcs8(&bytes[..bytes.len() - 1]).is_err());
        assert!(DeviceIdentity::from_pkcs8(b"").is_err());
        let mut flipped = bytes.to_vec();
        flipped[20] ^= 1;
        assert!(DeviceIdentity::from_pkcs8(&flipped).is_err());
    }
}
