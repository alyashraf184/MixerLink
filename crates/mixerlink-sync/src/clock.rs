//! Hybrid logical clock: PC time plus a counter, so that an edit made after seeing another
//! edit always gets a higher stamp, even when the PC clocks disagree or jump backwards.

use mixerlink_proto::hlc::Hlc;

/// Furthest a foreign stamp can pull our clock ahead of our own PC time.
pub const MAX_PULL_MS: u64 = 60_000;
/// The host refuses stamps further ahead than this (ten years).
pub const HOST_MAX_FUTURE_MS: u64 = 10 * 366 * 24 * 60 * 60 * 1000;
/// 2026-01-01. A host whose own clock is stuck in the past must not refuse everybody.
const EARLIEST_PLAUSIBLE_NOW_MS: u64 = 1_767_225_600_000;
/// No real clock gets here. The same constant everywhere, so everyone refuses the same ops.
const CEILING_MS: u64 = 1 << 53;

/// The smallest step up from `h`.
pub(crate) fn successor(h: Hlc) -> Hlc {
    match h.counter.checked_add(1) {
        Some(counter) => Hlc {
            wall_ms: h.wall_ms,
            counter,
        },
        None => Hlc {
            wall_ms: h.wall_ms.saturating_add(1),
            counter: 0,
        },
    }
}

pub(crate) fn is_acceptable(h: Hlc, is_host: bool, now_ms: u64) -> bool {
    let host_limit = now_ms
        .max(EARLIEST_PLAUSIBLE_NOW_MS)
        .saturating_add(HOST_MAX_FUTURE_MS);
    h.wall_ms <= CEILING_MS && (!is_host || h.wall_ms <= host_limit)
}

#[derive(Debug, Clone, Default)]
pub struct HybridClock {
    last: Hlc,
}

impl HybridClock {
    /// A stamp for a new local edit. Always higher than every earlier result.
    pub fn tick(&mut self, now_ms: u64) -> Hlc {
        let pc = Hlc {
            wall_ms: now_ms,
            counter: 0,
        };
        self.last = pc.max(successor(self.last));
        self.last
    }

    /// Like [`tick`](Self::tick), but also above `floor`, the stamp this edit replaces.
    pub fn tick_above(&mut self, now_ms: u64, floor: Option<Hlc>) -> Hlc {
        let own = self.tick(now_ms);
        floor.map_or(own, |f| own.max(successor(f)))
    }

    /// Learns from a foreign stamp, but never goes more than [`MAX_PULL_MS`] ahead.
    pub fn observe(&mut self, seen: Hlc, now_ms: u64) {
        let limit = Hlc {
            wall_ms: now_ms.saturating_add(MAX_PULL_MS),
            counter: 0,
        };
        self.last = self.last.max(seen.min(limit));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn counter_overflow_moves_to_the_next_millisecond() {
        let mut c = HybridClock::default();
        c.observe(
            Hlc {
                wall_ms: 5,
                counter: u32::MAX,
            },
            5,
        );
        assert_eq!(
            c.tick(5),
            Hlc {
                wall_ms: 6,
                counter: 0
            }
        );
    }

    #[test]
    fn far_future_stamp_pulls_the_clock_only_a_minute() {
        let mut c = HybridClock::default();
        c.observe(
            Hlc {
                wall_ms: u64::MAX,
                counter: u32::MAX,
            },
            1_000,
        );
        assert_eq!(c.tick(1_000).wall_ms, 1_000 + MAX_PULL_MS);
    }

    #[test]
    fn host_with_a_dead_battery_still_accepts_real_time() {
        let real = Hlc {
            wall_ms: 1_800_000_000_000,
            counter: 0,
        };
        assert!(is_acceptable(real, true, 0));
        let absurd = Hlc {
            wall_ms: 1 << 52,
            counter: 0,
        };
        assert!(!is_acceptable(absurd, true, 1_800_000_000_000));
        assert!(is_acceptable(absurd, false, 1_800_000_000_000));
        assert!(!is_acceptable(
            Hlc {
                wall_ms: u64::MAX,
                counter: 0
            },
            false,
            0
        ));
    }

    proptest! {
        /// Whatever arrives and however the PC clock jumps, our stamps only grow.
        #[test]
        fn stamps_only_grow(steps in prop::collection::vec(
            (any::<u64>(), prop::option::of((any::<u64>(), any::<u32>()))), 1..200)) {
            let mut c = HybridClock::default();
            let mut last = Hlc::default();
            for (now, seen) in steps {
                let now = now >> 8;
                let mut floor = None;
                if let Some((wall, counter)) = seen {
                    let h = Hlc { wall_ms: wall >> 8, counter };
                    c.observe(h, now);
                    floor = Some(h);
                }
                let own = c.tick(now);
                prop_assert!(own > last);
                last = own;
                let above = c.tick_above(now, floor);
                prop_assert!(floor.is_none_or(|f| above > f));
                prop_assert!(above > last);
                last = c.tick(now);
            }
        }
    }
}
