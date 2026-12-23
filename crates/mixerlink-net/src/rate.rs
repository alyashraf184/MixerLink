//! Token buckets, the "keeps going over the limit" detector and login lockouts.
//! All functions take the time as an argument so tests need no waiting.

use crate::config::{NetLimits, Rate};
use std::collections::HashMap;
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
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
    Snapshot,
    BulkOpen,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Charge {
    Ok,
    Drop,
    Disconnect,
}

/// A pause this long between drops ends a streak of abuse.
const CALM: Duration = Duration::from_secs(2);

/// The limits of one device, for as long as the room is open.
#[derive(Debug)]
pub(crate) struct PeerLimits {
    control: TokenBucket,
    sync_ops: TokenBucket,
    jam: TokenBucket,
    manifests: TokenBucket,
    snapshots: TokenBucket,
    bulk_opens: TokenBucket,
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
            snapshots: TokenBucket::new(limits.snapshots, now),
            bulk_opens: TokenBucket::new(limits.bulk_opens, now),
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
            Cost::Snapshot => self.snapshots.take(1, now),
            Cost::BulkOpen => self.bulk_opens.take(1, now),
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

/// A waiting time that doubles every time it is needed again.
#[derive(Debug)]
pub(crate) struct Cooldown {
    until: Option<Instant>,
    first: Duration,
    next: Duration,
    max: Duration,
}

impl Cooldown {
    pub fn new(first: Duration, max: Duration) -> Self {
        Self {
            until: None,
            first,
            next: first,
            max,
        }
    }

    pub fn is_running(&self, now: Instant) -> bool {
        self.until.is_some_and(|until| now < until)
    }

    /// Several connections or streams may misbehave at once; that counts as one time.
    pub fn start(&mut self, now: Instant) {
        if self.is_running(now) {
            return;
        }
        let quiet = self.until.map(|u| now.saturating_duration_since(u));
        if quiet.is_some_and(|quiet| quiet >= FORGET_AFTER) {
            self.next = self.first;
        }
        self.until = now.checked_add(self.next);
        self.next = self.next.saturating_mul(2).min(self.max);
    }

    pub fn reset(&mut self) {
        self.until = None;
        self.next = self.first;
    }
}

const MAX_TRACKED_ADDRESSES: usize = 1_024;
/// Failures are forgotten after this much quiet time.
const FORGET_AFTER: Duration = Duration::from_secs(60 * 60);

/// One address that knocked at the door.
#[derive(Debug)]
struct Visitor {
    addr: SocketAddr,
    attempts: TokenBucket,
    /// Connections right now that have not proven the room code.
    open: usize,
    failures: u32,
    lock: Cooldown,
    last: Instant,
}

/// Why a newcomer is turned away before we even look at it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TurnedAway {
    /// Whom to tell the host about, if it is time for that.
    pub notice: Option<SocketAddr>,
}

/// Slows down guessing of room codes, and keeps places free for honest newcomers.
#[derive(Debug)]
pub(crate) struct Door {
    limits: NetLimits,
    attempts: TokenBucket,
    open: usize,
    visitors: HashMap<IpAddr, Visitor>,
    last_notice: Option<Instant>,
}

/// One home network owns a whole IPv6 /64, so count that as one address.
pub(crate) fn address_key(ip: IpAddr) -> IpAddr {
    match ip.to_canonical() {
        IpAddr::V6(v6) => IpAddr::V6(Ipv6Addr::from_bits(v6.to_bits() & !u128::from(u64::MAX))),
        v4 => v4,
    }
}

impl Door {
    pub fn new(limits: NetLimits, now: Instant) -> Self {
        Self {
            attempts: TokenBucket::new(limits.unauthenticated, now),
            limits,
            open: 0,
            visitors: HashMap::new(),
            last_notice: None,
        }
    }

    /// Gives a newcomer one of the places. Every success needs one [`Self::leave`].
    pub fn knock(&mut self, addr: SocketAddr, now: Instant) -> Result<(), TurnedAway> {
        let key = address_key(addr.ip());
        self.make_room(key, now);
        let limits = &self.limits;
        let visitor = self.visitors.entry(key).or_insert_with(|| Visitor {
            addr,
            attempts: TokenBucket::new(limits.unauthenticated_per_address, now),
            open: 0,
            failures: 0,
            lock: Cooldown::new(limits.lockout_first, limits.lockout_max),
            last: now,
        });
        visitor.last = now;
        if visitor.lock.is_running(now) {
            // The host already heard about this one.
            return Err(TurnedAway { notice: None });
        }
        // The address's own share comes first, so that one address cannot use up the
        // shared attempts by being refused again and again.
        if visitor.open >= limits.max_unauthenticated_per_address || !visitor.attempts.take(1, now)
        {
            return Err(self.crowded(addr, now));
        }
        if self.open >= limits.max_unauthenticated || !self.attempts.take(1, now) {
            // Not necessarily the fault of whoever knocked last.
            let busiest = self.visitors.values().max_by_key(|v| v.open);
            let busiest = busiest.filter(|v| v.open > 0).map_or(addr, |v| v.addr);
            return Err(self.crowded(busiest, now));
        }
        visitor.addr = addr;
        visitor.open = visitor.open.saturating_add(1);
        self.open = self.open.saturating_add(1);
        Ok(())
    }

    pub fn leave(&mut self, ip: IpAddr) {
        self.open = self.open.saturating_sub(1);
        if let Some(visitor) = self.visitors.get_mut(&address_key(ip)) {
            visitor.open = visitor.open.saturating_sub(1);
        }
    }

    /// Counts a wrong proof, or none within the time. After the first lockout, every
    /// further failure locks again, twice as long. True if the address is now locked.
    pub fn failed(&mut self, ip: IpAddr, now: Instant) -> bool {
        // The entry exists: it holds the place of the connection that failed.
        let Some(visitor) = self.visitors.get_mut(&address_key(ip)) else {
            return false;
        };
        visitor.failures = visitor.failures.saturating_add(1);
        visitor.last = now;
        let locks = visitor.failures >= self.limits.failures_before_lockout;
        if locks {
            visitor.lock.start(now);
        }
        locks
    }

    pub fn succeeded(&mut self, ip: IpAddr) {
        if let Some(visitor) = self.visitors.get_mut(&address_key(ip)) {
            visitor.failures = 0;
            visitor.lock.reset();
        }
    }

    pub fn crowded(&mut self, addr: SocketAddr, now: Instant) -> TurnedAway {
        let pause = self.limits.door_notice_pause;
        let quiet = self.last_notice.map(|t| now.saturating_duration_since(t));
        if quiet.is_some_and(|quiet| quiet < pause) {
            return TurnedAway { notice: None };
        }
        self.last_notice = Some(now);
        TurnedAway { notice: Some(addr) }
    }

    fn make_room(&mut self, newcomer: IpAddr, now: Instant) {
        self.visitors
            .retain(|_, v| v.open > 0 || now.saturating_duration_since(v.last) < FORGET_AFTER);
        if self.visitors.len() >= MAX_TRACKED_ADDRESSES && !self.visitors.contains_key(&newcomer) {
            let least = self
                .visitors
                .iter()
                .filter(|(_, v)| v.open == 0)
                .min_by_key(|(_, v)| (v.lock.is_running(now), v.last));
            if let Some(ip) = least.map(|(ip, _)| *ip) {
                self.visitors.remove(&ip);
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

    fn addr(ip: &str) -> SocketAddr {
        SocketAddr::new(ip.parse().unwrap(), 5_000)
    }

    /// Knocks and hangs up again.
    fn may_try(door: &mut Door, who: SocketAddr, now: Instant) -> bool {
        let ok = door.knock(who, now).is_ok();
        if ok {
            door.leave(who.ip());
        }
        ok
    }

    #[test]
    fn lockout_doubles_up_to_the_maximum() {
        let t0 = Instant::now();
        let mut door = Door::new(NetLimits::default(), t0);
        let (bad, other) = (addr("192.168.1.5"), addr("192.168.1.6"));
        assert!(may_try(&mut door, bad, t0));
        for _ in 0..4 {
            assert!(!door.failed(bad.ip(), t0));
        }
        assert!(may_try(&mut door, bad, t0));
        assert!(door.failed(bad.ip(), t0));
        let mut now = t0;
        for lock in [30, 60, 120, 240, 480, 900, 900] {
            assert!(!may_try(
                &mut door,
                bad,
                now + Duration::from_secs(lock - 1)
            ));
            assert!(may_try(&mut door, other, now));
            now += Duration::from_secs(lock);
            assert!(may_try(&mut door, bad, now));
            door.failed(bad.ip(), now);
        }
        door.succeeded(bad.ip());
        assert!(may_try(&mut door, bad, now));
    }

    #[test]
    fn one_address_gets_three_places_and_the_host_hears_about_it_once() {
        let t0 = Instant::now();
        let mut door = Door::new(NetLimits::default(), t0);
        let (greedy, honest) = (addr("10.0.0.1"), addr("10.0.0.2"));
        for _ in 0..3 {
            door.knock(greedy, t0).unwrap();
        }
        let refused = |notice| Err(TurnedAway { notice });
        assert_eq!(door.knock(greedy, t0), refused(Some(greedy)));
        assert_eq!(door.knock(greedy, t0), refused(None));
        door.knock(honest, t0).unwrap();
        door.leave(greedy.ip());
        door.knock(greedy, t0).unwrap();
        assert_eq!(door.knock(greedy, t0 + SECOND * 30), refused(Some(greedy)));
    }

    #[test]
    fn hammering_from_one_address_leaves_attempts_for_others() {
        let t0 = Instant::now();
        let mut door = Door::new(NetLimits::default(), t0);
        let passed = (0..1_000)
            .filter(|_| may_try(&mut door, addr("10.0.0.1"), t0))
            .count();
        assert_eq!(passed, 10);
        assert!(may_try(&mut door, addr("10.0.0.2"), t0));
    }

    #[test]
    fn many_addresses_together_are_limited_too() {
        let t0 = Instant::now();
        let mut door = Door::new(NetLimits::default(), t0);
        let passed = (1..=100)
            .filter(|i| door.knock(addr(&format!("10.0.0.{i}")), t0).is_ok())
            .count();
        assert_eq!(passed, 32);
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
    fn table_of_addresses_stays_small_and_keeps_lockouts() {
        let t0 = Instant::now();
        let mut door = Door::new(NetLimits::default(), t0);
        let bad = addr("192.168.1.5");
        door.knock(bad, t0).unwrap();
        door.leave(bad.ip());
        for _ in 0..12 {
            door.failed(bad.ip(), t0);
        }
        for i in 0..5_000u32 {
            let who = SocketAddr::new(IpAddr::V4(i.into()), 1);
            let _ = may_try(&mut door, who, t0 + Duration::from_millis(i.into()));
        }
        assert!(door.visitors.len() <= MAX_TRACKED_ADDRESSES);
        assert!(!may_try(&mut door, bad, t0 + SECOND * 6));
    }

    #[test]
    fn cooldown_grows_and_is_forgotten() {
        let t0 = Instant::now();
        let mut c = Cooldown::new(SECOND * 30, SECOND * 100);
        assert!(!c.is_running(t0));
        let mut now = t0;
        for wait in [30, 60, 100, 100] {
            c.start(now);
            c.start(now);
            assert!(c.is_running(now + SECOND * (wait - 1)));
            now += SECOND * wait;
            assert!(!c.is_running(now));
        }
        now += FORGET_AFTER;
        c.start(now);
        assert!(!c.is_running(now + SECOND * 30));
    }
}
