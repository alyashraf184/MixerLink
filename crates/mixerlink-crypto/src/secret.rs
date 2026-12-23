use core::fmt;
use core::hint::black_box;
use mixerlink_proto::invite::{ROOM_CODE_LEN, RoomCode};
use zeroize::Zeroizing;

/// A room code that is wiped from memory when dropped.
pub struct SecretCode(Zeroizing<[u8; ROOM_CODE_LEN]>);

impl SecretCode {
    #[must_use]
    pub fn new(mut code: RoomCode) -> Self {
        let mut bytes = Zeroizing::new([0u8; ROOM_CODE_LEN]);
        for (to, from) in bytes.iter_mut().zip(code.as_bytes()) {
            *to = *from;
        }
        // `RoomCode` cannot wipe itself, so overwrite the one we were given.
        // `black_box` stops the compiler from removing this "useless" write.
        code = RoomCode::from_random([0; ROOM_CODE_LEN]);
        black_box(&code);
        Self(bytes)
    }

    pub(crate) fn as_bytes(&self) -> &[u8] {
        self.0.as_ref()
    }
}

impl fmt::Debug for SecretCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretCode(hidden)")
    }
}
