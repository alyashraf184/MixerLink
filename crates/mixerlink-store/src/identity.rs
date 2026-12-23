//! The file holding this device's secret key.
//!
//! Layout: 8 byte marker, BLAKE3 of the key, key (PKCS#8). The hash only detects damage.

use crate::{StoreError, fsutil};
use std::fmt::Display;
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use zeroize::Zeroizing;

const MARKER: &[u8; 8] = b"MLKEY001";
const HEADER: usize = MARKER.len() + blake3::OUT_LEN;
/// An Ed25519 key needs under 100 bytes.
pub const MAX_KEY_BYTES: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdentityOutcome {
    Loaded,
    Created,
}

/// Secret bytes that are wiped from memory when dropped.
pub type SecretBytes = Zeroizing<Vec<u8>>;

#[derive(Debug, Clone)]
pub struct IdentityFile {
    path: PathBuf,
}

impl IdentityFile {
    #[must_use]
    pub fn new(path: &Path) -> Self {
        Self {
            path: path.to_path_buf(),
        }
    }

    /// Reads the key, or stores the one made by `generate` if there is no file yet.
    ///
    /// A damaged file is an error and stays untouched: a new key would make this computer a
    /// stranger to everyone who trusts it, so the user has to decide that.
    pub fn load_or_create<E: Display>(
        &self,
        generate: impl FnOnce() -> Result<SecretBytes, E>,
    ) -> Result<(SecretBytes, IdentityOutcome), StoreError> {
        if let Some(key) = self.load()? {
            return Ok((key, IdentityOutcome::Loaded));
        }
        let key = generate().map_err(|e| StoreError::IdentityNotCreated(e.to_string()))?;
        if key.is_empty() || key.len() > MAX_KEY_BYTES {
            return Err(StoreError::IdentityNotCreated("bad key size".into()));
        }
        // Reserving everything first avoids copies that would not be wiped.
        let mut data = Zeroizing::new(Vec::with_capacity(HEADER + key.len()));
        data.extend_from_slice(MARKER);
        data.extend_from_slice(blake3::hash(&key).as_bytes());
        data.extend_from_slice(&key);
        match fsutil::write_new(&self.path, &data) {
            Ok(()) => Ok((key, IdentityOutcome::Created)),
            // Another MixerLink was faster; its key counts.
            Err(e) if e.kind() == ErrorKind::AlreadyExists => match self.load()? {
                Some(key) => Ok((key, IdentityOutcome::Loaded)),
                None => Err(StoreError::io("save the device key")(e)),
            },
            Err(e) => Err(StoreError::io("save the device key")(e)),
        }
    }

    fn load(&self) -> Result<Option<SecretBytes>, StoreError> {
        let fail = StoreError::io("read the device key");
        let file = match std::fs::File::open(&self.path) {
            Ok(file) => file,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(fail(e)),
        };
        let max = HEADER + MAX_KEY_BYTES;
        let mut data = Zeroizing::new(Vec::with_capacity(max + 64));
        file.take(max as u64 + 1)
            .read_to_end(&mut data)
            .map_err(fail)?;
        if data.len() > max {
            return Err(StoreError::IdentityDamaged("too large"));
        }
        let rest = data
            .strip_prefix(MARKER.as_slice())
            .ok_or(StoreError::IdentityDamaged("not a MixerLink key"))?;
        let (hash, key) = rest
            .split_first_chunk::<{ blake3::OUT_LEN }>()
            .ok_or(StoreError::IdentityDamaged("incomplete"))?;
        if key.is_empty() || blake3::hash(key) != *hash {
            return Err(StoreError::IdentityDamaged("wrong checksum"));
        }
        Ok(Some(Zeroizing::new(key.to_vec())))
    }
}
