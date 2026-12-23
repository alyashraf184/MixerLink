//! Encrypted rooms over QUIC.
//!
//! [`host`] opens a room, [`join`] enters one. Both return a [`Room`] handle for sending
//! and a channel of [`NetEvent`]s. The wire format is in `docs/PROTOCOL.md`.
//!
//! How one connection is handled:
//!
//! * `host`/`joiner`: prove the room code, then wait for the host's decision.
//! * `link`: the tasks that move messages of one admitted connection.
//! * `rules`: decides for every received message: pass, drop or disconnect.
//!
//! Every queue is bounded. When a peer reads too slowly and its queue fills up, that
//! peer is disconnected instead of slowing down everybody else; it can join again and
//! ask for a fresh snapshot, so nothing is silently lost.

mod addrs;
mod bulk;
mod config;
mod devices;
pub mod discovery;
mod error;
mod event;
mod frame;
mod host;
mod joiner;
mod link;
mod rate;
mod room;
mod rules;
mod transport;

pub use addrs::local_addrs;
pub use bulk::BulkStream;
pub use config::{HostConfig, JoinConfig, KnownHost, NetLimits, Rate};
pub use error::NetError;
pub use event::{NetEvent, Target};
pub use host::host;
pub use joiner::join;
pub use room::Room;

use std::sync::{Mutex, MutexGuard, PoisonError};

/// Locks a mutex. A panic elsewhere does not make our simple tables unusable.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
