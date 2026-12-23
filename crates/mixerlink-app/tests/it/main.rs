//! Real engines talking to each other over 127.0.0.1, each with its own data folder and a
//! pretend FL Studio.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;
mod files;
mod notes;
mod room;
mod security;
mod sync;
mod system;
