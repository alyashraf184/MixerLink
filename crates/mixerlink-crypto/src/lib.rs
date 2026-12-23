//! Everything cryptographic in MixerLink, without any I/O.
//!
//! * [`DeviceIdentity`]: the long-term key that lets a host remember a device.
//! * [`tls`]: throw-away certificates and TLS 1.3 settings for one room session.
//! * [`handshake`]: the proof that both sides know the room code.
//! * [`random`]: codes and ids from the operating system's random generator.
//!
//! We only combine well-known building blocks (ring, rustls, spake2); no cipher or
//! hash is implemented here.

pub mod handshake;
mod identity;
pub mod random;
mod secret;
pub mod tls;

pub use identity::DeviceIdentity;
pub use secret::SecretCode;

use thiserror::Error;

/// The messages say what kind of thing failed, never the secret involved.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum CryptoError {
    #[error("the system random number generator failed")]
    Random,
    #[error("the device key is damaged")]
    BadKey,
    #[error("could not set up encryption")]
    Setup,
    #[error("the other side does not know the room code")]
    WrongCode,
    #[error("the other side could not prove its device identity")]
    BadIdentity,
    #[error("the other side uses protocol version {0}")]
    Version(u16),
    #[error("handshake message arrived out of order")]
    OutOfOrder,
}

#[cfg(test)]
mod tests {
    /// See `.cargo/config.toml` and `docs/ADR/0010`. An environment variable named
    /// `RUSTFLAGS` would silently replace the settings of that file.
    #[test]
    fn the_plain_curve_code_is_selected() {
        const { assert!(cfg!(curve25519_dalek_backend = "serial")) };
    }
}
