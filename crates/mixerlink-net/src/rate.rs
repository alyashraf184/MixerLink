//! Token buckets, the "keeps going over the limit" detector and login lockouts.
//! All functions take the time as an argument so tests need no waiting.

use crate::config::{NetLimits, Rate};
use std::collections::HashMap;
use std::net::{IpAddr, Ipv6Addr};
use std::time::{Duration, Instant};

/// Holds up to `burst` tokens and refills steadily. Every message costs tokens.
#[derive(Debug)]
pub(crate) struct TokenBucket {
    tokens: f64,
    burst: f64,
    per_second: f64,
    updated: Instant,
}

impl TokenBucket {
    pub fn new(rate: Rate, now: Instant) -> Self {
        Self {
            tokens: f64::from(rate.burst),
            burst: f64::from(rate.burst),
            per_second: f64::from(rate.per_minute) / 60.0,
            updated: now,
        }
    }

    /// Takes `cost` tokens, or none at all if there are not enough.
    pub fn take(&mut self, cost: u32, now: Instant) -> bool {
        let passed = now.saturating_duration_since(self.updated).as_secs_f64();
        self.updated = self.updated.max(now);
        self.tokens = (self.tokens + passed * self.per_second).min(self.burst);
        let cost = f64::from(cost);
        if self.tokens >= cost {
            self.tokens -= cost;
            true
        } else {
            false
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Cost {
    Control,
    SyncOps(u32),
    Jam,
    Manifest,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Charge {
    Ok,
    Drop,
    Disconnect,
}

/// A pause this long between drops ends a streak of abuse.
const CALM: Duration = Duration::from_secs(2);

/// The limits of one peer.
#[derive(Debug)]
pub(crate) struct PeerLimits {
    control: TokenBucket,
    sync_ops: TokenBucket,
    jam: TokenBucket,
    manifests: TokenBucket,
    abuse_window: Duration,
    /// First and latest drop of the current streak.
    streak: Option<(Instant, Instant)>,
    dropped: u64,
}

impl PeerLimits {
    pub fn new(limits: &NetLimits, now: Instant) -> Self {
        Self {
            control: TokenBucket::new(limits.control, now),
            sync_ops: TokenBucket::new(limits.sync_ops, now),
            jam: TokenBucket::new(limits.jam, now),
            manifests: TokenBucket::new(limits.manifests, now),
            abuse_window: limits.abuse_window,
            streak: None,
            dropped: 0,
        }
    }

    pub fn charge(&mut self, cost: Cost, now: Instant) -> Charge {
        let ok = match cost {
            Cost::Control => self.control.take(1, now),
            Cost::SyncOps(n) => self.sync_ops.take(n, now),
            Cost::Jam => self.jam.take(1, now),
            Cost::Manifest => self.manifests.take(1, now),
        };
        if ok {
            return Charge::Ok;
        }
        self.count_drop();
        let first = match self.streak {
            Some((first, last)) if now.saturating_duration_since(last) < CALM => first,
            _ => now,
        };
        self.streak = Some((first, now));
        if now.saturating_duration_since(first) >= self.abuse_window {
            Charge::Disconnect
        } else {
            Charge::Drop
        }
    }

    pub fn count_drop(&mut self) {
        self.dropped = self.dropped.saturating_add(1);
    }

    pub fn dropped(&self) -> u64 {
        self.dropped
    }
}

const MAX_TRACKED_ADDRESSES: usize = 1_024;
/// Failures are forgotten after this much quiet time.
const FORGET_AFTER: Duration = Duration::from_secs(60 * 60);

#[derive(Debug)]
struct Failures {
    count: u32,
    last: Instant,
    locked_until: Option<Instant>,
    next_lock: Duration,
}

/// Slows down guessing of room codes.
#[derive(Debug)]
pub(crate) struct AuthGuard {
    attempts: TokenBucket,
    failures: HashMap<IpAddr, Failures>,
    allowed: u32,
    first_lock: Duration,
    max_lock: Duration,
}

/// One home network owns a whole IPv6 /64, so count that as one address.
fn address_key(ip: IpAddr) -> IpAddr {
    match ip.to_canonical() {
        IpAddr::V6(v6) => IpAddr::V6(Ipv6Addr::from_bits(v6.to_bits() & !u128::from(u64::MAX))),
        v4 => v4,
    }
}

impl AuthGuard {
    pub fn new(limits: &NetLimits, now: Instant) -> Self {
        Self {
            attempts: TokenBucket::new(limits.unauthenticated, now),
            failures: HashMap::new(),
            allowed: limits.failures_before_lockout,
            first_lock: limits.lockout_first,
            max_lock: limits.lockout_max,
        }
    }

    /// May this address try now? Locked addresses do not use up the shared attempts.
    pub fn admit(&mut self, ip: IpAddr, now: Instant) -> bool {
        let locked = self
            .failures
            .get(&address_key(ip))
            .and_then(|f| f.locked_until)
            .is_some_and(|until| now < until);
        !locked && self.attempts.take(1, now)
    }

    /// Counts a wrong proof. After the first lockout, every further failure locks again,
    /// twice as long.
    pub fn failed(&mut self, ip: IpAddr, now: Instant) {
        self.make_room(now);
        let first_lock = self.first_lock;
        let entry = self.failures.entry(address_key(ip)).or_insert(Failures {
            count: 0,
            last: now,
            locked_until: None,
            next_lock: first_lock,
        });
        entry.count = entry.count.saturating_add(1);
        entry.last = now;
        if entry.count >= self.allowed {
            entry.locked_until = now.checked_add(entry.next_lock);
            entry.next_lock = entry.next_lock.saturating_mul(2).min(self.max_lock);
        }
    }

    pub fn succeeded(&mut self, ip: IpAddr) {
        self.failures.remove(&address_key(ip));
    }

    fn make_room(&mut self, now: Instant) {
        self.failures
            .retain(|_, f| now.saturating_duration_since(f.last) < FORGET_AFTER);
        if self.failures.len() >= MAX_TRACKED_ADDRESSES {
            let oldest = self.failures.iter().min_by_key(|(_, f)| f.last);
            if let Some(ip) = oldest.map(|(ip, _)| *ip) {
                self.failures.remove(&ip);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECOND: Duration = Duration::from_secs(1);

    #[test]
    fn bucket_refills_but_never_above_burst() {
        let t0 = Instant::now();
        let rate = Rate {
            per_minute: 600,
            burst: 20,
        };
        let mut b = TokenBucket::new(rate, t0);
        assert!(b.take(20, t0));
        assert!(!b.take(1, t0));
        assert!(b.take(10, t0 + SECOND));
        assert!(!b.take(1, t0 + SECOND));
        assert!(!b.take(21, t0 + SECOND * 100));
        assert!(b.take(20, t0 + SECOND * 100));
    }

    #[test]
    fn ten_seconds_of_abuse_disconnects_but_short_bursts_do_not() {
        let t0 = Instant::now();
        let limits = NetLimits::default();
        let mut p = PeerLimits::new(&limits, t0);
        let flood = Cost::SyncOps(256);
        let mut result = Charge::Ok;
        // 256 ops every 50 ms is about 5 000 per second.
        for i in 0..190 {
            result = p.charge(flood, t0 + Duration::from_millis(50 * i));
            assert_ne!(result, Charge::Disconnect, "too early at step {i}");
        }
        assert_eq!(result, Charge::Drop);
        for i in 190..260 {
            result = p.charge(flood, t0 + Duration::from_millis(50 * i));
        }
        assert_eq!(result, Charge::Disconnect);
        assert!(p.dropped() > 100);

        let mut p = PeerLimits::new(&limits, t0);
        for burst in 0..20u32 {
            for _ in 0..30 {
                let now = t0 + SECOND * 4 * burst;
                assert_ne!(p.charge(flood, now), Charge::Disconnect);
            }
        }
    }

    #[test]
    fn lockout_doubles_up_to_the_maximum() {
        let t0 = Instant::now();
        let limits = NetLimits {
            unauthenticated: Rate {
                per_minute: 60_000,
                burst: 1_000,
            },
            ..NetLimits::default()
        };
        let mut g = AuthGuard::new(&limits, t0);
        let ip: IpAddr = "192.168.1.5".parse().unwrap();
        let other: IpAddr = "192.168.1.6".parse().unwrap();
        for _ in 0..4 {
            g.failed(ip, t0);
        }
        assert!(g.admit(ip, t0));
        g.failed(ip, t0);
        let mut now = t0;
        for lock in [30, 60, 120, 240, 480, 900, 900] {
            assert!(!g.admit(ip, now + Duration::from_secs(lock - 1)));
            assert!(g.admit(other, now));
            now += Duration::from_secs(lock);
            assert!(g.admit(ip, now));
            g.failed(ip, now);
        }
        g.succeeded(ip);
        assert!(g.admit(ip, now));
    }

    #[test]
    fn neighbours_in_one_ipv6_network_count_together() {
        let key = |s: &str| address_key(s.parse().unwrap());
        assert_eq!(key("fd00::1"), key("fd00::ffff:1"));
        assert_ne!(key("fd00::1"), key("fd00:0:0:1::1"));
        assert_eq!(key("::ffff:10.0.0.1"), key("10.0.0.1"));
        assert_ne!(key("10.0.0.1"), key("10.0.0.2"));
    }

    #[test]
    fn table_of_addresses_stays_small() {
        let t0 = Instant::now();
        let mut g = AuthGuard::new(&NetLimits::default(), t0);
        for i in 0..5_000u32 {
            g.failed(IpAddr::V4(i.into()), t0 + Duration::from_millis(i.into()));
        }
        assert!(g.failures.len() <= MAX_TRACKED_ADDRESSES);
    }
}
