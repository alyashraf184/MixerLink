//! Time that never runs backwards, a timer list, and the sending budget.

use mixerlink_proto::daw::ParamKey;
use std::collections::{BTreeMap, BTreeSet};

/// Turns PC time, which may jump backwards, into time that only moves forward.
/// Without this a clock correction of one hour would freeze every timer for an hour.
#[derive(Debug, Default)]
pub(crate) struct SteadyTime {
    last_pc: Option<u64>,
    offset: u64,
}

impl SteadyTime {
    pub fn advance(&mut self, pc_now: u64) -> u64 {
        if let Some(last) = self.last_pc {
            self.offset = self.offset.saturating_add(last.saturating_sub(pc_now));
        }
        self.last_pc = Some(pc_now);
        self.now()
    }
    pub fn now(&self) -> u64 {
        self.last_pc.unwrap_or(0).saturating_add(self.offset)
    }
    pub fn to_pc(&self, steady: u64) -> u64 {
        steady.saturating_sub(self.offset)
    }
}

/// At most one alarm per control.
#[derive(Debug, Default)]
pub(crate) struct Timers {
    by_time: BTreeSet<(u64, ParamKey)>,
    by_key: BTreeMap<ParamKey, u64>,
}

impl Timers {
    pub fn set(&mut self, key: ParamKey, at: u64) {
        if let Some(old) = self.by_key.insert(key, at) {
            self.by_time.remove(&(old, key));
        }
        self.by_time.insert((at, key));
    }
    pub fn cancel(&mut self, key: &ParamKey) {
        if let Some(at) = self.by_key.remove(key) {
            self.by_time.remove(&(at, *key));
        }
    }
    pub fn pop_due(&mut self, now: u64) -> Option<ParamKey> {
        let (at, key) = *self.by_time.first()?;
        if at > now {
            return None;
        }
        self.cancel(&key);
        Some(key)
    }
    pub fn next(&self) -> Option<u64> {
        self.by_time.first().map(|(at, _)| *at)
    }
    pub fn len(&self) -> usize {
        self.by_key.len()
    }
    pub fn keys(&self) -> impl Iterator<Item = &ParamKey> {
        self.by_key.keys()
    }
    pub fn clear(&mut self) {
        self.by_time.clear();
        self.by_key.clear();
    }
}

/// The host drops ops beyond 1 500/s (burst 4 000), and a dropped op would leave the room
/// out of step. Staying below that means nothing is lost, only delayed, when a user changes
/// thousands of controls at once.
#[derive(Debug)]
pub(crate) struct Budget {
    /// Thousandths of an op.
    tokens: u64,
    updated: u64,
}

const TOKENS_PER_OP: u64 = 1_000;
const TOKENS_PER_MS: u64 = 1_300;
const BURST_OPS: u64 = 3_000;
/// After running dry, wait for this many ops instead of waking up for each one.
const REFILL_OPS: u64 = 64;

impl Default for Budget {
    fn default() -> Self {
        Self {
            tokens: BURST_OPS * TOKENS_PER_OP,
            updated: 0,
        }
    }
}

impl Budget {
    pub fn refill(&mut self, now: u64) {
        let gained = now
            .saturating_sub(self.updated)
            .saturating_mul(TOKENS_PER_MS);
        self.tokens = self
            .tokens
            .saturating_add(gained)
            .min(BURST_OPS * TOKENS_PER_OP);
        self.updated = now;
    }
    pub fn available(&self) -> bool {
        self.tokens >= TOKENS_PER_OP
    }
    pub fn take(&mut self) {
        self.tokens = self.tokens.saturating_sub(TOKENS_PER_OP);
    }
    /// When sending makes sense again with `waiting` ops queued.
    pub fn ready_at(&self, waiting: usize) -> u64 {
        if self.available() {
            return self.updated;
        }
        let want = REFILL_OPS.min(waiting as u64).max(1) * TOKENS_PER_OP;
        self.updated
            .saturating_add(want.saturating_sub(self.tokens).div_ceil(TOKENS_PER_MS))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steady_time_survives_a_backward_jump() {
        let mut t = SteadyTime::default();
        assert_eq!(t.advance(10_000), 10_000);
        assert_eq!(t.advance(4_000), 10_000);
        assert_eq!(t.advance(4_100), 10_100);
        assert_eq!(t.to_pc(10_200), 4_200);
    }

    #[test]
    fn budget_runs_dry_and_refills() {
        let mut b = Budget::default();
        b.refill(0);
        for _ in 0..BURST_OPS {
            assert!(b.available());
            b.take();
        }
        assert!(!b.available());
        let at = b.ready_at(1_000);
        b.refill(at);
        assert!(b.available());
        assert!((40..60).contains(&at));
    }
}
