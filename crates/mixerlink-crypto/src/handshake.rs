//! The room-code handshake, as two state machines without any I/O.
//!
//! ```text
//! joiner: Hello ──▶ host: HelloReply ──▶ joiner: Confirm ──▶ host: ConfirmReply
//!        ──▶ joiner: Identity ──▶ host: Identity
//! ```
//!
//! Feed every received message to `on_message` and send what comes back. Any error is
//! final: the machine then refuses all further input, so a connection gets exactly one
//! guess and no step can be skipped or repeated. See `docs/PROTOCOL.md`.
//!
//! Secrets are wiped where we own the memory. The `spake2` and `ring` crates keep short
//! lived copies of their own that we cannot reach.

use crate::identity::{device_id_of, sha256, verify};
use crate::random::bytes32;
use crate::{CryptoError, DeviceIdentity, SecretCode};
use core::fmt;
use core::mem;
use mixerlink_proto::control::{DisplayName, HandshakeMsg};
use mixerlink_proto::limits::PROTOCOL_VERSION;
use mixerlink_proto::{DeviceId, List, RoomId};
use ring::{hkdf, hmac};
use spake2::{Ed25519Group, Identity, Password, Spake2};
use std::sync::Arc;
use zeroize::{Zeroize, Zeroizing};

/// Label for the TLS exporter; use an empty context and 32 bytes.
pub const EXPORTER_LABEL: &[u8] = b"EXPORTER-mixerlink-v1";

const LABEL_TRANSCRIPT: &[u8] = b"mixerlink/1 handshake";
const LABEL_CONFIRM_JOINER: &[u8] = b"mixerlink/1 confirm joiner";
const LABEL_CONFIRM_HOST: &[u8] = b"mixerlink/1 confirm host";
const LABEL_IDENTITY_JOINER: &[u8] = b"mixerlink/1 identity joiner";
const LABEL_IDENTITY_HOST: &[u8] = b"mixerlink/1 identity host";
const PAKE_ID_JOINER: &[u8] = b"mixerlink/1 joiner";
const PAKE_ID_HOST: &[u8] = b"mixerlink/1 host";

/// Ties the handshake to one TLS session. With somebody in the middle there are two
/// sessions, so the two ends would hold different values and the proof fails.
#[derive(Clone)]
pub struct ChannelBinding {
    pub exporter: [u8; 32],
    pub joiner_cert: [u8; 32],
    pub host_cert: [u8; 32],
}

impl Drop for ChannelBinding {
    fn drop(&mut self) {
        self.exporter.zeroize();
    }
}

impl fmt::Debug for ChannelBinding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ChannelBinding(hidden)")
    }
}

/// The other side, after it proved the room code and its device key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedPeer {
    pub device: DeviceId,
    pub name: DisplayName,
}

/// What to do after a message was accepted.
#[derive(Debug)]
pub enum Step {
    /// Send this and wait for the next message.
    Reply(HandshakeMsg),
    /// The proof is complete. `reply` must still be sent if there is one.
    Done {
        reply: Option<HandshakeMsg>,
        peer: VerifiedPeer,
        room: RoomId,
    },
}

/// Who we are, told to the other side only after it proved the room code.
#[derive(Debug, Clone)]
pub struct LocalIdentity {
    pub identity: Arc<DeviceIdentity>,
    pub name: DisplayName,
}

impl LocalIdentity {
    fn message(&self, label: &[u8], transcript: &[u8; 32]) -> Result<HandshakeMsg, CryptoError> {
        let signature = self.identity.sign(&signed_bytes(label, transcript));
        Ok(HandshakeMsg::Identity {
            public_key: self.identity.public_key(),
            signature: List::new(signature).map_err(|_| CryptoError::Setup)?,
            name: self.name.clone(),
        })
    }
}

fn signed_bytes(label: &[u8], transcript: &[u8; 32]) -> Vec<u8> {
    [label, transcript.as_slice()].concat()
}

fn check_identity(
    label: &[u8],
    transcript: &[u8; 32],
    public_key: &[u8; 32],
    signature: &[u8],
    name: DisplayName,
) -> Result<VerifiedPeer, CryptoError> {
    if name.is_empty() || !verify(public_key, &signed_bytes(label, transcript), signature) {
        return Err(CryptoError::BadIdentity);
    }
    Ok(VerifiedPeer {
        device: device_id_of(public_key),
        name,
    })
}

/// Everything both sides said, in a form that cannot be read two ways.
struct Transcript<'a> {
    binding: &'a ChannelBinding,
    room: RoomId,
    joiner_nonce: &'a [u8; 32],
    host_nonce: &'a [u8; 32],
    pake_joiner: &'a [u8],
    pake_host: &'a [u8],
}

impl Transcript<'_> {
    fn hash(&self) -> Result<[u8; 32], CryptoError> {
        let mut all = Zeroizing::new(Vec::with_capacity(512));
        for part in [
            LABEL_TRANSCRIPT,
            &PROTOCOL_VERSION.to_le_bytes(),
            &self.binding.exporter,
            &self.binding.joiner_cert,
            &self.binding.host_cert,
            &self.room.0,
            self.joiner_nonce,
            self.host_nonce,
            self.pake_joiner,
            self.pake_host,
        ] {
            let len = u32::try_from(part.len()).map_err(|_| CryptoError::Setup)?;
            all.extend_from_slice(&len.to_le_bytes());
            all.extend_from_slice(part);
        }
        Ok(sha256(&all))
    }
}

/// The two confirmation keys. Different per direction, so an echoed MAC never fits.
struct ConfirmKeys {
    joiner: hmac::Key,
    host: hmac::Key,
    transcript: [u8; 32],
}

impl ConfirmKeys {
    fn derive(shared: &Zeroizing<Vec<u8>>, transcript: [u8; 32]) -> Result<Self, CryptoError> {
        let prk = hkdf::Salt::new(hkdf::HKDF_SHA256, &transcript).extract(shared);
        let key = |label: &[u8]| -> Result<hmac::Key, CryptoError> {
            let info = [label];
            let okm = prk
                .expand(&info, hkdf::HKDF_SHA256)
                .map_err(|_| CryptoError::Setup)?;
            let mut bytes = Zeroizing::new([0u8; 32]);
            okm.fill(bytes.as_mut()).map_err(|_| CryptoError::Setup)?;
            Ok(hmac::Key::new(hmac::HMAC_SHA256, bytes.as_ref()))
        };
        Ok(Self {
            joiner: key(LABEL_CONFIRM_JOINER)?,
            host: key(LABEL_CONFIRM_HOST)?,
            transcript,
        })
    }

    fn mac(&self, key: &hmac::Key) -> Result<[u8; 32], CryptoError> {
        hmac::sign(key, &self.transcript)
            .as_ref()
            .try_into()
            .map_err(|_| CryptoError::Setup)
    }

    /// `ring::hmac::verify` compares in constant time.
    fn check(&self, key: &hmac::Key, mac: &[u8; 32]) -> Result<(), CryptoError> {
        hmac::verify(key, &self.transcript, mac).map_err(|_| CryptoError::WrongCode)
    }
}

type Pake = Spake2<Ed25519Group>;

fn finish_pake(pake: Pake, message: &[u8]) -> Result<Zeroizing<Vec<u8>>, CryptoError> {
    pake.finish(message)
        .map(Zeroizing::new)
        .map_err(|_| CryptoError::WrongCode)
}

fn password(code: &SecretCode) -> Password {
    Password::new(code.as_bytes())
}

fn check_version(version: u16) -> Result<(), CryptoError> {
    if version == PROTOCOL_VERSION {
        Ok(())
    } else {
        Err(CryptoError::Version(version))
    }
}

enum JoinerState {
    AwaitHello {
        pake: Box<Pake>,
        message: List<u8, 64>,
        nonce: [u8; 32],
        binding: ChannelBinding,
    },
    AwaitConfirm {
        keys: Box<ConfirmKeys>,
        room: RoomId,
    },
    AwaitIdentity {
        transcript: [u8; 32],
        room: RoomId,
    },
    Finished,
}

/// The side that connects. It proves the code first.
pub struct Joiner {
    state: JoinerState,
    local: LocalIdentity,
}

impl Joiner {
    /// Returns the machine and the `Hello` to send.
    pub fn start(
        code: &SecretCode,
        binding: ChannelBinding,
        local: LocalIdentity,
    ) -> Result<(Self, HandshakeMsg), CryptoError> {
        let nonce = bytes32()?;
        let (pake, message) = Pake::start_a(
            &password(code),
            &Identity::new(PAKE_ID_JOINER),
            &Identity::new(PAKE_ID_HOST),
        );
        let message = List::new(message).map_err(|_| CryptoError::Setup)?;
        let hello = HandshakeMsg::Hello {
            version: PROTOCOL_VERSION,
            nonce,
            pake: message.clone(),
        };
        let state = JoinerState::AwaitHello {
            pake: Box::new(pake),
            message,
            nonce,
            binding,
        };
        Ok((Self { state, local }, hello))
    }

    pub fn on_message(&mut self, msg: HandshakeMsg) -> Result<Step, CryptoError> {
        // Taking the state out means every early return below leaves `Finished` behind.
        match (mem::replace(&mut self.state, JoinerState::Finished), msg) {
            (
                JoinerState::AwaitHello {
                    pake,
                    message,
                    nonce,
                    binding,
                },
                HandshakeMsg::HelloReply {
                    version,
                    room,
                    nonce: host_nonce,
                    pake: host_message,
                },
            ) => {
                check_version(version)?;
                let shared = finish_pake(*pake, &host_message)?;
                let transcript = Transcript {
                    binding: &binding,
                    room,
                    joiner_nonce: &nonce,
                    host_nonce: &host_nonce,
                    pake_joiner: &message,
                    pake_host: &host_message,
                }
                .hash()?;
                let keys = ConfirmKeys::derive(&shared, transcript)?;
                let mac = keys.mac(&keys.joiner)?;
                self.state = JoinerState::AwaitConfirm {
                    keys: Box::new(keys),
                    room,
                };
                Ok(Step::Reply(HandshakeMsg::Confirm { mac }))
            }
            (JoinerState::AwaitConfirm { keys, room }, HandshakeMsg::ConfirmReply { mac }) => {
                keys.check(&keys.host, &mac)?;
                let transcript = keys.transcript;
                let reply = self.local.message(LABEL_IDENTITY_JOINER, &transcript)?;
                self.state = JoinerState::AwaitIdentity { transcript, room };
                Ok(Step::Reply(reply))
            }
            (
                JoinerState::AwaitIdentity { transcript, room },
                HandshakeMsg::Identity {
                    public_key,
                    signature,
                    name,
                },
            ) => {
                let peer = check_identity(
                    LABEL_IDENTITY_HOST,
                    &transcript,
                    &public_key,
                    &signature,
                    name,
                )?;
                Ok(Step::Done {
                    reply: None,
                    peer,
                    room,
                })
            }
            _ => Err(CryptoError::OutOfOrder),
        }
    }
}

impl fmt::Debug for Joiner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self.state {
            JoinerState::AwaitHello { .. } => "Joiner(waiting for hello)",
            JoinerState::AwaitConfirm { .. } => "Joiner(waiting for proof)",
            JoinerState::AwaitIdentity { .. } => "Joiner(waiting for identity)",
            JoinerState::Finished => "Joiner(finished)",
        })
    }
}

enum HostState {
    AwaitHello {
        pake: Box<Pake>,
        message: List<u8, 64>,
        binding: ChannelBinding,
    },
    AwaitConfirm(Box<ConfirmKeys>),
    AwaitIdentity {
        transcript: [u8; 32],
    },
    Finished,
}

/// The side that runs the room. It answers with its own proof only after the joiner's
/// proof was right, so a stranger learns nothing from a failed try.
pub struct Host {
    state: HostState,
    local: LocalIdentity,
    room: RoomId,
}

impl Host {
    #[must_use]
    pub fn new(
        code: &SecretCode,
        binding: ChannelBinding,
        local: LocalIdentity,
        room: RoomId,
    ) -> Self {
        let (pake, message) = Pake::start_b(
            &password(code),
            &Identity::new(PAKE_ID_JOINER),
            &Identity::new(PAKE_ID_HOST),
        );
        Self {
            state: HostState::AwaitHello {
                pake: Box::new(pake),
                message: List::truncated(message),
                binding,
            },
            local,
            room,
        }
    }

    pub fn on_message(&mut self, msg: HandshakeMsg) -> Result<Step, CryptoError> {
        match (mem::replace(&mut self.state, HostState::Finished), msg) {
            (
                HostState::AwaitHello {
                    pake,
                    message,
                    binding,
                },
                HandshakeMsg::Hello {
                    version,
                    nonce,
                    pake: joiner_message,
                },
            ) => {
                check_version(version)?;
                let shared = finish_pake(*pake, &joiner_message)?;
                let host_nonce = bytes32()?;
                let transcript = Transcript {
                    binding: &binding,
                    room: self.room,
                    joiner_nonce: &nonce,
                    host_nonce: &host_nonce,
                    pake_joiner: &joiner_message,
                    pake_host: &message,
                }
                .hash()?;
                self.state =
                    HostState::AwaitConfirm(Box::new(ConfirmKeys::derive(&shared, transcript)?));
                Ok(Step::Reply(HandshakeMsg::HelloReply {
                    version: PROTOCOL_VERSION,
                    room: self.room,
                    nonce: host_nonce,
                    pake: message,
                }))
            }
            (HostState::AwaitConfirm(keys), HandshakeMsg::Confirm { mac }) => {
                keys.check(&keys.joiner, &mac)?;
                let mac = keys.mac(&keys.host)?;
                self.state = HostState::AwaitIdentity {
                    transcript: keys.transcript,
                };
                Ok(Step::Reply(HandshakeMsg::ConfirmReply { mac }))
            }
            (
                HostState::AwaitIdentity { transcript },
                HandshakeMsg::Identity {
                    public_key,
                    signature,
                    name,
                },
            ) => {
                let peer = check_identity(
                    LABEL_IDENTITY_JOINER,
                    &transcript,
                    &public_key,
                    &signature,
                    name,
                )?;
                let reply = self.local.message(LABEL_IDENTITY_HOST, &transcript)?;
                Ok(Step::Done {
                    reply: Some(reply),
                    peer,
                    room: self.room,
                })
            }
            _ => Err(CryptoError::OutOfOrder),
        }
    }
}

impl fmt::Debug for Host {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self.state {
            HostState::AwaitHello { .. } => "Host(waiting for hello)",
            HostState::AwaitConfirm(_) => "Host(waiting for proof)",
            HostState::AwaitIdentity { .. } => "Host(waiting for identity)",
            HostState::Finished => "Host(finished)",
        })
    }
}

#[cfg(test)]
mod tests;
