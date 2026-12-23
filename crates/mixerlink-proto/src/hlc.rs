use serde::{Deserialize, Serialize};

/// Hybrid logical clock value: wall-clock milliseconds plus a tie-break counter.
///
/// Ordering is by `wall_ms`, then `counter`. The peer id breaks remaining ties;
/// see `mixerlink-sync`.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
pub struct Hlc {
    pub wall_ms: u64,
    pub counter: u32,
}
