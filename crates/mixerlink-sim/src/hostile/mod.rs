//! `mixerlink-sim hostile`: attackers against a live room.
//!
//! A host and two guests work normally all the time, and every one of their measured edits
//! has to arrive. Meanwhile strangers attack the door, and people who were let in misbehave
//! inside. The target is always the room this program opened itself, on `127.0.0.1`. There
//! is no option for another address.

mod door;
mod insiders;
mod wire;

use crate::checks;
use crate::lan::actors::other_value;
use crate::node::{Door, HostSetup, JoinerSetup, Node};
use crate::probe::Latency;
use crate::report::Report;
use crate::rng::{Rng, fresh_seed};
use crate::world::{World, eventually};
use crate::{join_all, lock, memory};
use anyhow::{Context, Result, bail};
use mixerlink_crypto::{DeviceIdentity, random};
use mixerlink_net::NetLimits;
use mixerlink_proto::control::Role;
use mixerlink_proto::daw::{MixerParam, ParamKey, ParamValue};
use mixerlink_proto::invite::RoomCode;
use serde_json::json;
use std::collections::BTreeMap;
use std::net::Ipv4Addr;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tempfile::TempDir;
use wire::{Answer, Wire};

const HONEST: usize = 3;
/// Attackers inside the room at the same time. The room has 8 places.
const INSIDERS_AT_ONCE: usize = 4;
/// Shorter than the real 10 s, 30 s and 10 s, only so that a run does not take minutes.
const HANDSHAKE_TIME: Duration = Duration::from_secs(2);
const LOCKOUT: Duration = Duration::from_secs(2);
const ABUSE_WINDOW: Duration = Duration::from_secs(2);
/// The real 16 MiB take minutes to fill at the speed that the host allows.
const SLOW_QUEUE_BYTES: usize = 1024 * 1024;
const ENTER_LIMIT: Duration = Duration::from_secs(30);
const PROBE_LIMIT: Duration = Duration::from_secs(5);
const QUIET_LIMIT: Duration = Duration::from_secs(60);
/// Several times what all queues and buffers together may take.
const MAX_GROWTH_KIB: u64 = 300 * 1024;

#[derive(Debug, Clone, Copy)]
pub struct HostileOptions {
    /// New rounds start until this time is over. Every attack runs at least once.
    pub seconds: u64,
}

/// The room under attack and what the attackers know about it.
struct Arena {
    world: Arc<World>,
    nodes: Vec<Node>,
    door: Door,
    code: RoomCode,
    port: u16,
    folder: TempDir,
    next_address: AtomicU32,
}

/// Results of one attack over all rounds.
#[derive(Default)]
struct Tally {
    held: u64,
    failed: Vec<String>,
}

pub async fn run(options: HostileOptions) -> Result<Report> {
    let seed = fresh_seed();
    let mut report = Report::new(format!("Attack on a room on 127.0.0.1, seed {seed}"));
    report.set("command", json!("hostile"));
    report.set("seed", json!(seed));
    report.set("seconds", json!(options.seconds));
    report.line(format!(
        "For this test the host's waiting times are shorter than in the app: {} s to log in, \
         {} s first lockout, {} s until a flood ends in a disconnect. The queue for a slow \
         reader holds {} MiB instead of 16. All other limits are real.",
        HANDSHAKE_TIME.as_secs(),
        LOCKOUT.as_secs(),
        ABUSE_WINDOW.as_secs(),
        SLOW_QUEUE_BYTES / 1024 / 1024
    ));
    let mut arena = Arena::open().await?;
    let outcome = async {
        arena.under_attack(&mut report, options, seed).await?;
        arena.afterwards(&mut report).await
    };
    let outcome = outcome.await;
    if let Err(error) = outcome {
        report.check("the test ran to its end", false, format!("{error:#}"));
    }
    arena.close().await;
    Ok(report)
}

impl Arena {
    async fn open() -> Result<Self> {
        let world = World::new();
        let (door, code) = (Door::default(), random::room_code()?);
        let setup = HostSetup {
            code: code.clone(),
            door: Arc::clone(&door),
            limits: NetLimits {
                handshake_timeout: HANDSHAKE_TIME,
                lockout_first: LOCKOUT,
                abuse_window: ABUSE_WINDOW,
                sync_queue_bytes: SLOW_QUEUE_BYTES,
                ..NetLimits::default()
            },
        };
        let host = Node::host(&world, setup, 0).await?;
        let port = host.room().context("no room")?.local_addr().port();
        let mut arena = Self {
            world,
            nodes: vec![host],
            door,
            code,
            port,
            folder: tempfile::tempdir()?,
            // 127.1.0.1 and following: always this computer.
            next_address: AtomicU32::new(u32::from(Ipv4Addr::new(127, 1, 0, 1))),
        };
        while arena.nodes.len() < HONEST {
            arena.let_in_a_guest().await?;
        }
        Ok(arena)
    }

    async fn let_in_a_guest(&mut self) -> Result<()> {
        let setup = JoinerSetup {
            target: (Ipv4Addr::LOCALHOST, self.port).into(),
            code: self.code.clone(),
        };
        let guest = Node::joiner(&self.world, self.nodes.len(), setup, 0).await?;
        lock(&self.door).insert(guest.device, Role::CoOp);
        guest.join().await?;
        let online = || guest.meters.online.load(Ordering::Relaxed);
        if !eventually(ENTER_LIMIT, online).await {
            bail!("an honest guest could not get in");
        }
        self.nodes.push(guest);
        Ok(())
    }

    fn host(&self) -> Result<&Node> {
        self.nodes.first().context("no host")
    }

    fn honest_guest(&self) -> Result<&Node> {
        self.nodes.get(1).context("no guest")
    }

    /// A fresh address of this computer, so that a lockout hits one attacker only.
    fn address(&self) -> Ipv4Addr {
        Ipv4Addr::from(self.next_address.fetch_add(1, Ordering::Relaxed))
    }

    /// Someone with the right code whom the host lets in, and who then turns out to be bad.
    async fn insider(&self, role: Role) -> Result<(Wire, mixerlink_proto::PeerId)> {
        let identity = Arc::new(DeviceIdentity::generate()?.0);
        lock(&self.door).insert(identity.device_id(), role);
        let give_up = Instant::now() + ENTER_LIMIT;
        let mut last = "never tried".to_owned();
        // The host only takes a few newcomers per second, so be patient like a real person.
        while Instant::now() < give_up {
            match self.try_to_enter(self.address(), &identity).await {
                Ok(Answer::In(wire, id)) => return Ok((*wire, id)),
                Ok(Answer::Refused(why)) => last = format!("refused: {why:?}"),
                Err(error) => last = format!("{error:#}"),
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        bail!("could not get into the room for the attack: {last}")
    }

    async fn try_to_enter(&self, from: Ipv4Addr, identity: &Arc<DeviceIdentity>) -> Result<Answer> {
        let wire = Wire::connect(from, self.port).await?;
        wire.enter(&self.code, identity).await
    }

    async fn under_attack(
        &self,
        report: &mut Report,
        options: HostileOptions,
        seed: u64,
    ) -> Result<()> {
        // One round of normal work first, so that memory is compared fairly.
        let calm = self.measured_edits(&mut Rng::fork(seed, 1), 30).await;
        let calm_latency = self.world.probes.take();
        let before = memory::used_kib_async().await;
        let peak = AtomicU64::new(before.unwrap_or(0));

        let tallies = Mutex::new(BTreeMap::<String, Tally>::new());
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let attack = async {
            let end = Instant::now() + Duration::from_secs(options.seconds);
            let mut round = 0u64;
            loop {
                let rng = Rng::fork(seed, 1_000 + round);
                self.attack_round(rng, &tallies).await;
                round += 1;
                if Instant::now() >= end {
                    break;
                }
            }
            stop.store(true, Ordering::Relaxed);
            round
        };
        let honest = async {
            let mut rng = Rng::fork(seed, 2);
            let mut totals = (0u64, 0u64);
            while !stop.load(Ordering::Relaxed) {
                let (made, missed) = self.measured_edits(&mut rng, 5).await;
                totals = (totals.0 + made, totals.1 + missed);
            }
            totals
        };
        let watch = async {
            while !stop.load(Ordering::Relaxed) {
                let used = memory::used_kib_async().await.unwrap_or(0);
                peak.fetch_max(used, Ordering::Relaxed);
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        };
        let (rounds, (made, missed), ()) = tokio::join!(attack, honest, watch);

        for (name, tally) in lock(&tallies).iter() {
            let detail = if tally.failed.is_empty() {
                format!("{} time(s)", tally.held)
            } else {
                tally.failed.join("\n")
            };
            report.check(name, tally.failed.is_empty(), detail);
        }
        let (made, missed) = (made + calm.0, missed + calm.1);
        report.check(
            "honest people kept working: each of their measured edits arrived",
            missed == 0 && made > 0,
            format!("{made} edits, {missed} did not arrive within 5 s"),
        );
        let latency = self.world.probes.latency();
        self.memory_check(report, before, peak.into_inner());
        report.set("rounds", json!(rounds));
        self.numbers(report, calm_latency, latency);
        Ok(())
    }

    /// The attackers are gone. The room must be open, tidy and the same for everybody.
    async fn afterwards(&mut self, report: &mut Report) -> Result<()> {
        let room = self.host()?.room().context("the host lost its room")?;
        let honest = self.nodes.len();
        let gone = eventually(ENTER_LIMIT, || room.roster().len() == honest).await;
        report.check(
            "only the honest people are left in the room",
            gone,
            format!("{} in the list, {honest} expected", room.roster().len()),
        );
        self.let_in_a_guest().await?;
        report.check("a new honest guest can still join", true, "");
        let quiet = checks::quiet(&self.nodes, QUIET_LIMIT).await?;
        report.check("the room becomes quiet", quiet.is_some(), "");
        checks::honest_agree(report, &self.nodes).await
    }

    /// Everybody attacks once: first the door, then the inside with several people at once.
    async fn attack_round(&self, mut rng: Rng, tallies: &Mutex<BTreeMap<String, Tally>>) {
        let count = |name: &str, result: Result<()>| {
            let mut tallies = lock(tallies);
            let tally = tallies.entry(name.to_owned()).or_default();
            match result {
                Ok(()) => tally.held += 1,
                Err(error) if tally.failed.len() < 5 => tally.failed.push(format!("{error:#}")),
                Err(_) => {}
            }
        };
        for attack in door::ALL {
            count(attack.name(), self.attack_door(attack, &mut rng).await);
        }
        let waiting: Mutex<Vec<_>> = Mutex::new(insiders::ALL.into_iter().rev().collect());
        let seeds = rng.next();
        let crew = (0..INSIDERS_AT_ONCE).map(|_| async {
            loop {
                let Some(attack) = lock(&waiting).pop() else {
                    return;
                };
                let mut rng = Rng::fork(seeds, attack as u64);
                count(attack.name(), self.attack_inside(attack, &mut rng).await);
            }
        });
        join_all(crew).await;
    }

    /// Edits between honest people. Returns how many were made and how many went missing.
    async fn measured_edits(&self, rng: &mut Rng, count: u64) -> (u64, u64) {
        let mut missed = 0;
        for _ in 0..count {
            let Some(sender) = rng.pick(&self.nodes) else {
                break;
            };
            let all = self.nodes.iter().map(|n| n.index);
            let receivers = all.filter(|i| *i != sender.index).collect();
            let param = if rng.chance(500) {
                MixerParam::Volume
            } else {
                MixerParam::Pan
            };
            // The attackers never touch this track.
            let key = ParamKey::Mixer { track: 8, param };
            let value = other_value(rng, sender, &key);
            let probes = &self.world.probes;
            let result = probes
                .measure(&sender.fl, receivers, key, value, PROBE_LIMIT)
                .await;
            missed += result.missing.len() as u64;
            probes.keep(result.times);
            tokio::time::sleep(Duration::from_millis(rng.between(20, 60))).await;
        }
        (count, missed)
    }

    /// The host changes `key`, and all honest people must see it.
    async fn honest_edit_wins(&self, key: ParamKey, value: ParamValue) -> Result<()> {
        self.host()?.edit(key, value.clone());
        let arrived = eventually(PROBE_LIMIT, || self.everybody_shows(&key, &value)).await;
        if !arrived {
            let shown: Vec<_> = self.nodes.iter().map(|n| n.fl.value(&key)).collect();
            bail!(
                "afterwards an honest edit of {} to {value:?} did not arrive, they show {shown:?}",
                key.label()
            );
        }
        Ok(())
    }

    fn everybody_shows(&self, key: &ParamKey, value: &ParamValue) -> bool {
        self.nodes.iter().all(|n| {
            let shown = n.fl.value(key);
            shown.is_some_and(|shown| key.same_value(&shown, value))
        })
    }

    fn memory_check(&self, report: &mut Report, before: Option<u64>, peak: u64) {
        let Some(before) = before else {
            report.check(
                "memory stays bounded",
                false,
                "Windows did not tell the memory use",
            );
            return;
        };
        let growth = peak.saturating_sub(before);
        report.check(
            "memory stays bounded",
            growth <= MAX_GROWTH_KIB,
            format!(
                "{} MiB before, at most {} MiB during the attacks (host, guests and attackers \
                 together); allowed growth {} MiB",
                before / 1024,
                peak / 1024,
                MAX_GROWTH_KIB / 1024
            ),
        );
        report.set("memory_kib", json!({"before": before, "peak": peak}));
    }

    fn numbers(&self, report: &mut Report, calm: Latency, attacked: Latency) {
        report.line(format!("Honest edits before the attacks: {calm}."));
        report.line(format!("Honest edits during the attacks: {attacked}."));
        report.set("latency_before_ms", calm.to_json());
        report.set("latency_during_ms", attacked.to_json());
    }

    async fn close(self) {
        for node in self.nodes.iter().rev() {
            if let Some(room) = node.room() {
                room.close().await;
            }
        }
    }
}
