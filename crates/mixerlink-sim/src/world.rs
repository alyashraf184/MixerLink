//! What all simulated people share: a clock and the list of every edit that was sent.

use crate::lock;
use crate::probe::Probes;
use mixerlink_proto::PeerId;
use mixerlink_proto::daw::{ParamKey, ParamValue};
use mixerlink_proto::hlc::Hlc;
use mixerlink_proto::sync_msg::SyncOp;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// An edit's stamp and value. The highest `(clock, sender)` must win everywhere.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Stamped {
    pub hlc: Hlc,
    pub origin: PeerId,
    pub value: ParamValue,
}

impl Stamped {
    pub fn of(op: &SyncOp) -> Self {
        Self {
            hlc: op.hlc,
            origin: op.id.origin,
            value: op.value.clone(),
        }
    }

    pub fn beats(&self, other: &Self) -> bool {
        (self.hlc, self.origin) > (other.hlc, other.origin)
    }
}

pub(crate) type Values = BTreeMap<ParamKey, Stamped>;

#[derive(Debug)]
pub(crate) struct World {
    started: Instant,
    started_ms: u64,
    /// For each control the newest edit that anybody ever sent. Written down at the moment
    /// of sending, so an edit that gets lost on the way is noticed at the end.
    winners: Mutex<Values>,
    pub probes: Arc<Probes>,
}

impl World {
    pub fn new() -> Arc<Self> {
        let since = SystemTime::now().duration_since(UNIX_EPOCH);
        let ms = since.map_or(0, |d| d.as_millis());
        Arc::new(Self {
            started: Instant::now(),
            started_ms: u64::try_from(ms).unwrap_or(0),
            winners: Mutex::default(),
            probes: Arc::default(),
        })
    }

    /// The time on a PC whose clock is wrong by `skew_ms`.
    pub fn now_ms(&self, skew_ms: i64) -> u64 {
        let passed = u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX);
        self.started_ms
            .saturating_add(passed)
            .saturating_add_signed(skew_ms)
    }

    pub fn sent(&self, ops: &[SyncOp]) {
        let mut winners = lock(&self.winners);
        for op in ops {
            let new = Stamped::of(op);
            if winners.get(&op.key).is_none_or(|old| new.beats(old)) {
                winners.insert(op.key, new);
            }
        }
    }

    pub fn winners(&self) -> Values {
        lock(&self.winners).clone()
    }
}

/// Looks again and again until `ready` says yes or the time is up.
pub(crate) async fn eventually(limit: Duration, mut ready: impl FnMut() -> bool) -> bool {
    let give_up = Instant::now() + limit;
    loop {
        if ready() {
            return true;
        }
        if Instant::now() >= give_up {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(3)).await;
    }
}
