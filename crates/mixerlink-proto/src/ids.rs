use core::fmt;
use serde::{Deserialize, Serialize};

macro_rules! byte_id {
    ($(#[$doc:meta])* $name:ident, $len:expr) => {
        $(#[$doc])*
        #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        pub struct $name(pub [u8; $len]);

        impl $name {
            /// Full lowercase hex.
            #[must_use]
            pub fn to_hex(&self) -> String {
                data_encoding::HEXLOWER.encode(&self.0)
            }
            /// First eight hex characters, for logs and labels.
            #[must_use]
            pub fn short(&self) -> String {
                self.to_hex().chars().take(8).collect()
            }
            /// Parses full lowercase hex.
            #[must_use]
            pub fn from_hex(text: &str) -> Option<Self> {
                let bytes = data_encoding::HEXLOWER.decode(text.as_bytes()).ok()?;
                bytes.try_into().ok().map(Self)
            }
        }
        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, concat!(stringify!($name), "({})"), self.short())
            }
        }
        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.short())
            }
        }
    };
}

byte_id!(
    /// Random id for one participant, valid for one room session. Chosen by the host.
    PeerId,
    16
);
byte_id!(
    /// Random id of a room.
    RoomId,
    16
);
byte_id!(
    /// Random id of a file offer.
    OfferId,
    16
);
byte_id!(
    /// SHA-256 of a device's long-term public key. Used for "remember this device".
    DeviceId,
    32
);
byte_id!(
    /// BLAKE3 hash of some content.
    ContentHash,
    32
);

impl DeviceId {
    /// 20 hex characters in groups of four, for two people to compare. Eight would be too
    /// few: somebody could search for a key that shows the same number.
    #[must_use]
    pub fn code(&self) -> String {
        let hex: Vec<char> = self.to_hex().chars().take(20).collect();
        let groups: Vec<String> = hex.chunks(4).map(|group| group.iter().collect()).collect();
        groups.join("-")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_codes_are_long_enough_to_compare() {
        let mut bytes = [0xAB; 32];
        bytes[0] = 0x01;
        let code = DeviceId(bytes).code();
        assert_eq!(code, "01ab-abab-abab-abab-abab");
        bytes[9] = 0x02;
        assert_ne!(DeviceId(bytes).code(), code);
    }
}
