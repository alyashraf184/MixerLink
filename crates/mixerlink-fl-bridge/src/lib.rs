//! Talks to the FL Studio script over two virtual MIDI ports.
//!
//! ```text
//! app  <->  Bridge (one tokio task, `link`)  <->  MidiPorts (`ports`)  <->  FL Studio script
//! ```
//!
//! * [`ports`]: the real MIDI ports, behind a trait so tests can swap them out.
//! * [`link`](Bridge): greets the script, keeps the link alive, thins out traffic.
//! * [`installer`]: puts the script files into FL Studio's user data folder.
//! * [`fake`]: an in-memory FL Studio for tests, the simulator and the demo.

pub mod fake;
pub mod installer;
pub mod ports;

mod coalesce;
mod collector;
mod link;
mod wire;

pub use link::{Bridge, BridgeEvent, Counters, LinkState, Timing, groups_to_bits};
pub use ports::{BridgeError, FROM_FL, FrameSink, MidiPorts, MidirPorts, OnFrame, PortList, TO_FL};
