//! What the host remembers about devices for as long as the room is open. Leaving and
//! coming back must not wipe a device's record.

use crate::config::NetLimits;
use crate::rate::{Cooldown, PeerLimits};
use mixerlink_proto::DeviceId;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Instant;

const MAX_DEVICES: usize = 256;

#[derive(Debug)]
struct Device {
    /// Shared with the connection, if the device is in the room.
    limits: Arc<Mutex<PeerLimits>>,
    /// Waiting time after it was thrown out for flooding.
    flood: Cooldown,
    /// Waiting time after the host said no.
    denied: Cooldown,
    last_used: Instant,
}

#[derive(Debug)]
pub(crate) struct Devices {
    known: HashMap<DeviceId, Device>,
    config: NetLimits,
}

impl Devices {
    pub fn new(config: NetLimits) -> Self {
        Self {
            known: HashMap::new(),
            config,
        }
    }

    fn entry(&mut self, device: DeviceId, now: Instant) -> &mut Device {
        if self.known.len() >= MAX_DEVICES && !self.known.contains_key(&device) {
            self.drop_least_important(now);
        }
        let config = &self.config;
        let entry = self.known.entry(device).or_insert_with(|| Device {
            limits: Arc::new(Mutex::new(PeerLimits::new(config, now))),
            flood: Cooldown::new(config.flood_wait_first, config.wait_max),
            denied: Cooldown::new(config.deny_wait_first, config.wait_max),
            last_used: now,
        });
        entry.last_used = now;
        entry
    }

    fn drop_least_important(&mut self, now: Instant) {
        let least = self.known.iter().min_by_key(|(_, d)| {
            let in_room = Arc::strong_count(&d.limits) > 1;
            let waiting = d.flood.is_running(now) || d.denied.is_running(now);
            (in_room, waiting, d.last_used)
        });
        if let Some(device) = least.map(|(device, _)| *device) {
            self.known.remove(&device);
        }
    }

    /// The device's limits, as used up as it left them.
    pub fn limits(&mut self, device: DeviceId, now: Instant) -> Arc<Mutex<PeerLimits>> {
        Arc::clone(&self.entry(device, now).limits)
    }

    pub fn flooded(&mut self, device: DeviceId, now: Instant) {
        self.entry(device, now).flood.start(now);
    }

    pub fn denied(&mut self, device: DeviceId, now: Instant) {
        self.entry(device, now).denied.start(now);
    }

    /// The host changed its mind.
    pub fn welcome(&mut self, device: DeviceId) {
        if let Some(entry) = self.known.get_mut(&device) {
            entry.denied.reset();
        }
    }

    pub fn waits_after_flood(&self, device: DeviceId, now: Instant) -> bool {
        let entry = self.known.get(&device);
        entry.is_some_and(|d| d.flood.is_running(now))
    }

    pub fn waits_after_deny(&self, device: DeviceId, now: Instant) -> bool {
        let entry = self.known.get(&device);
        entry.is_some_and(|d| d.denied.is_running(now))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lock;
    use crate::rate::{Charge, Cost};
    use std::time::Duration;

    fn id(n: u32) -> DeviceId {
        let mut bytes = [0; 32];
        bytes[..4].copy_from_slice(&n.to_le_bytes());
        DeviceId(bytes)
    }

    #[test]
    fn limits_survive_leaving() {
        let now = Instant::now();
        let mut d = Devices::new(NetLimits::default());
        let first = d.limits(id(1), now);
        assert_eq!(lock(&first).charge(Cost::SyncOps(4_000), now), Charge::Ok);
        drop(first);
        let again = d.limits(id(1), now);
        assert_eq!(lock(&again).charge(Cost::SyncOps(1), now), Charge::Drop);
        let other = d.limits(id(2), now);
        assert_eq!(lock(&other).charge(Cost::SyncOps(1), now), Charge::Ok);
    }

    #[test]
    fn table_stays_small_and_keeps_what_matters() {
        let now = Instant::now();
        let mut d = Devices::new(NetLimits::default());
        let _in_room = d.limits(id(0), now);
        d.flooded(id(1), now);
        for n in 2..2_000 {
            d.limits(id(n), now + Duration::from_millis(1));
        }
        assert_eq!(d.known.len(), MAX_DEVICES);
        assert!(d.known.contains_key(&id(0)));
        assert!(d.waits_after_flood(id(1), now));
    }
}
