//! Wire types shared by every MixerLink crate.
//!
//! Everything that crosses a trust boundary (network peer, FL Studio script,
//! file on disk) is described here, together with its limits. The rule for the
//! whole code base is: *decode with the helpers in [`codec`] or [`sysex`], never
//! with raw serde calls*, because the helpers enforce the limits.
//!
//! This crate performs no I/O.

pub mod bridge;
pub mod bulk;
pub mod codec;
pub mod compat;
pub mod control;
pub mod daw;
pub mod hlc;
pub mod ids;
pub mod invite;
pub mod limits;
pub mod manifest;
pub mod path_rules;
pub mod sync_msg;
pub mod sysex;
pub mod text;

mod error;

pub use error::ProtoError;
pub use ids::{ContentHash, DeviceId, OfferId, PeerId, RoomId};
pub use text::{List, Text};
