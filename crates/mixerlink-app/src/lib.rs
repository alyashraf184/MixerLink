//! The engine behind the desktop window and the command line.
//!
//! ```text
//! front end --AppCommand--> coordinator (one tokio task, owns all state) --> network, FL Studio
//! front end <--AppSnapshot-- coordinator <--messages-- helper tasks (disk, scans, transfers)
//! ```
//!
//! * [`api`]: what a front end may use. [`Engine`] and [`demo`] both implement it.
//! * [`env`]: the only place that reads `MIXERLINK_*` environment variables.
//! * `coordinator`: the task that owns all state and never does slow work itself.
//! * `transfer`, `disk`, `health`, `support`: the slow work, away from the coordinator.
//!
//! # Jam (live notes)
//!
//! Notes from others are played in FL Studio when `jam_enabled` is on, and a host passes
//! them on. Own notes come straight from the MIDI keyboard named in `keyboard`, because
//! FL Studio tells its scripts nothing about other keyboards.

pub mod api;
pub mod demo;
pub mod env;

mod aliases;
mod coordinator;
mod disk;
mod engine;
mod error;
mod feed;
mod health;
mod logging;
mod network_profile;
mod published;
mod support;
mod transfer;
mod wording;

pub use aliases::{export_aliases, import_aliases};
pub use engine::{Clock, Engine, EngineOptions, NoMidiPorts};
pub use env::LogLevel;
pub use error::AppError;
pub use health::diagnose;
pub use mixerlink_store::Config;
