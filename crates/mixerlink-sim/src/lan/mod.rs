//! `mixerlink-sim lan`: a whole room on this computer.
//!
//! 1. The host and most guests edit at random; the last guest comes late.
//! 2. Meanwhile people pause, lose and regain roles, undo, and exchange a file. With `--chaos`
//!    the network and the MIDI link misbehave too.
//! 3. Everybody stops. When the room is quiet, all copies are compared.
//! 4. Pause, undo and roles are checked once more, step by step, and all is compared again.

pub(crate) mod actors;
mod steps;

use crate::checks;
use crate::node::{Door, HostSetup, JoinerSetup, Node, get};
use crate::proxy::{Counts, Proxy, Weather};
use crate::report::Report;
use crate::rng::{Rng, fresh_seed};
use crate::world::{World, eventually};
use anyhow::{Context, Result, bail};
use mixerlink_crypto::random;
use mixerlink_net::NetLimits;
use mixerlink_proto::control::Role;
use mixerlink_proto::limits::MAX_PEERS;
use serde_json::json;
use std::net::Ipv4Addr;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tempfile::TempDir;
use tokio::sync::watch;
use tokio::time::Instant;

/// How long the room may take to become quiet.
const QUIET_LIMIT: Duration = Duration::from_secs(60);
const JOIN_LIMIT: Duration = Duration::from_secs(60);
/// PC clocks in the simulation are wrong by up to this much.
const MAX_SKEW_MS: u64 = 30 * 60 * 1_000;

#[derive(Debug, Clone, Copy)]
pub struct LanOptions {
    /// People in the room, host included: 2 to 8.
    pub peers: usize,
    pub chaos: bool,
    /// Decides who does what. `None` picks one; the report shows it.
    pub seed: Option<u64>,
    /// How long everybody edits. Starting and checking take extra time.
    pub seconds: u64,
}

/// Everything the parts of a run need.
struct Lan {
    options: LanOptions,
    seed: u64,
    world: Arc<World>,
    nodes: Vec<Node>,
    /// One per guest, in the order of the guests. Empty without chaos.
    proxies: Vec<Proxy>,
    counts: Arc<Counts>,
    folder: TempDir,
}

pub async fn run(options: LanOptions) -> Result<Report> {
    if !(2..=MAX_PEERS).contains(&options.peers) {
        bail!("a room has 2 to {MAX_PEERS} people");
    }
    let seed = options.seed.unwrap_or_else(fresh_seed);
    let kind = if options.chaos { "bad" } else { "good" };
    let mut report = Report::new(format!(
        "Pretend room on 127.0.0.1: {} people, {kind} network, seed {seed}",
        options.peers
    ));
    report.set("command", json!("lan"));
    report.set("seed", json!(seed));
    report.set("peers", json!(options.peers));
    report.set("chaos", json!(options.chaos));
    report.set("seconds", json!(options.seconds));

    let lan = Lan::open(options, seed).await?;
    // The seed is printed even if something below fails completely.
    let outcome = lan.play(&mut report).await;
    if let Err(error) = &outcome {
        report.check("the simulation ran to its end", false, format!("{error:#}"));
    }
    lan.measurements(&mut report);
    let chaos = if options.chaos { " --chaos" } else { "" };
    report.line(format!(
        "To repeat: mixerlink-sim lan --peers {}{chaos} --seed {seed} --seconds {}",
        options.peers, options.seconds
    ));
    report.line("The seed fixes who does what; the exact timing still depends on this PC.");
    lan.close().await;
    Ok(report)
}

impl Lan {
    async fn open(options: LanOptions, seed: u64) -> Result<Self> {
        let world = World::new();
        let mut rng = Rng::fork(seed, 0);
        let mut skew = || {
            let ms = rng.between(0, 2 * MAX_SKEW_MS);
            i64::try_from(ms).unwrap_or(0) - i64::try_from(MAX_SKEW_MS).unwrap_or(0)
        };
        let door = Door::default();
        let code = random::room_code()?;
        let setup = HostSetup {
            code: code.clone(),
            door: Arc::clone(&door),
            limits: NetLimits::default(),
        };
        let host = Node::host(&world, setup, skew()).await?;
        let host_addr = host.room().context("no room")?.local_addr();
        let counts = Arc::new(Counts::default());
        let mut proxies = Vec::new();
        let mut nodes = vec![host];
        for index in 1..options.peers {
            let target = if options.chaos {
                let own_seed = Rng::fork(seed, 1_000 + index as u64).next();
                let seen_as = Ipv4Addr::new(127, 0, 1, u8::try_from(index)?);
                let counts = Arc::clone(&counts);
                let proxy =
                    Proxy::start(host_addr, seen_as, Weather::BAD, own_seed, counts).await?;
                let addr = proxy.addr();
                proxies.push(proxy);
                addr
            } else {
                host_addr
            };
            let setup = JoinerSetup {
                target,
                code: code.clone(),
            };
            let node = Node::joiner(&world, index, setup, skew()).await?;
            crate::lock(&door).insert(node.device, Role::CoOp);
            nodes.push(node);
        }
        Ok(Self {
            options,
            seed,
            world,
            nodes,
            proxies,
            counts,
            folder: tempfile::tempdir()?,
        })
    }

    async fn play(&self, report: &mut Report) -> Result<()> {
        // With two people the only guest is the late one.
        let early = self.options.peers - 1;
        for node in self.nodes.iter().take(early).skip(1) {
            node.join().await?;
        }
        self.wait_until_online(early).await?;

        let started = Instant::now();
        let end = started + Duration::from_secs(self.options.seconds.max(1));
        let (stop, stopped) = watch::channel(false);
        let missed = Mutex::new(0u64);
        let (file, late, chaos) = {
            let editors = self
                .nodes
                .iter()
                .map(|n| self.edit_at_random(n, stopped.clone()));
            let everything = async {
                let timed = async {
                    let late = self.late_guest(end).await;
                    let file = self.exchange_file().await;
                    (late, file)
                };
                let people = self.people_change_their_minds(end);
                let trouble = self.trouble(end);
                let ((late, file), people, trouble, ()) =
                    tokio::join!(timed, people, trouble, tokio::time::sleep_until(end));
                people?;
                let trouble = trouble?;
                self.back_to_normal().await?;
                // Fails only if all editors are gone already.
                let _ = stop.send(true);
                Ok::<_, anyhow::Error>((file, late?, trouble))
            };
            let (result, _, ()) = tokio::join!(
                everything,
                crate::join_all(editors),
                self.keep_measuring(stopped.clone(), &missed)
            );
            result?
        };
        let edited_for = started.elapsed();
        self.throughput(report, edited_for);

        let detail = match late {
            Some(time) => format!("in the room and up to date after {} ms", time.as_millis()),
            None => "it could not get in".to_owned(),
        };
        report.check(
            "a late guest joins while the others are editing",
            late.is_some(),
            detail,
        );
        steps::file_check(report, file)?;
        let missed = *crate::lock(&missed);
        if !self.options.chaos {
            let detail = format!("{missed} of the measured edits did not arrive within 5 s");
            report.check("every measured edit arrived", missed == 0, detail);
        }
        report.set("measured_edits_missed", json!(missed));

        // In a room that never calms down, nothing else can be checked in a useful way.
        if !self.settle(report, "after editing").await? {
            return Ok(());
        }
        checks::engines_agree(report, "after editing", &self.world, &self.nodes).await?;
        if self.options.chaos {
            report.line(chaos);
            if !self.repair_lost_reports(report).await? {
                return Ok(());
            }
        }
        checks::studios_agree(report, "after editing", &self.world, &self.nodes);

        self.step_by_step(report).await?;
        if !self.settle(report, "at the end").await? {
            return Ok(());
        }
        checks::engines_agree(report, "at the end", &self.world, &self.nodes).await?;
        checks::studios_agree(report, "at the end", &self.world, &self.nodes);
        checks::no_echoes(report, &self.nodes);
        Ok(())
    }

    async fn wait_until_online(&self, count: usize) -> Result<()> {
        let nodes = || self.nodes.iter().take(count);
        let online = || nodes().all(|n| n.meters.online.load(Ordering::Relaxed));
        if eventually(JOIN_LIMIT, online).await {
            return Ok(());
        }
        let missing: Vec<&str> = nodes()
            .filter(|n| !n.meters.online.load(Ordering::Relaxed))
            .map(|n| n.name.as_str())
            .collect();
        bail!("could not get into the room: {}", missing.join(", "))
    }

    async fn settle(&self, report: &mut Report, when: &str) -> Result<bool> {
        let quiet = checks::quiet(&self.nodes, QUIET_LIMIT).await?;
        let detail = match quiet {
            Some(time) => format!("quiet after {} ms", time.as_millis()),
            None => format!("still busy after {} s", QUIET_LIMIT.as_secs()),
        };
        let name = format!("{when}: the room becomes quiet (nothing goes round in circles)");
        report.check(&name, quiet.is_some(), detail);
        Ok(quiet.is_some())
    }

    /// Reports of edits that were lost on the MIDI link are unknown to the bridge's user.
    /// Asking FL Studio for all its values finds them.
    async fn repair_lost_reports(&self, report: &mut Report) -> Result<bool> {
        let mut damage = 0;
        for node in &self.nodes {
            node.fl.drop_frames(0, 0);
            node.fl.corrupt_frames(0, 0);
            damage += node.look().await?.damage;
        }
        for node in &self.nodes {
            node.repair().await?;
        }
        report.line(format!(
            "The bridges noticed {damage} lost or damaged MIDI messages; all values were read again."
        ));
        self.settle(report, "after repairing the MIDI losses").await
    }

    fn throughput(&self, report: &mut Report, time: Duration) {
        let sum = |f: fn(&Node) -> u64| self.nodes.iter().map(f).sum::<u64>();
        let edits = sum(|n| get(&n.meters.user_edits));
        let sent = sum(|n| get(&n.meters.ops_sent));
        let delivered = sum(|n| get(&n.meters.ops_received));
        let writes = sum(|n| get(&n.meters.fl_writes));
        let per_second = |n: u64| (n as f64 / time.as_secs_f64().max(0.001)).round();
        report.line(format!(
            "Throughput while editing ({:.1} s): {} user edits/s, {} sent/s, {} delivered/s, \
             {} written to FL Studio/s.",
            time.as_secs_f64(),
            per_second(edits),
            per_second(sent),
            per_second(delivered),
            per_second(writes)
        ));
        report.set(
            "throughput_per_second",
            json!({
                "user_edits": per_second(edits),
                "edits_sent": per_second(sent),
                "edits_delivered": per_second(delivered),
                "fl_writes": per_second(writes),
            }),
        );
    }

    fn measurements(&self, report: &mut Report) {
        let latency = self.world.probes.latency();
        report.line(format!(
            "From an edit at A to the value in B's FL Studio: {latency}."
        ));
        report.line("Loopback only: no Wi-Fi, and FL Studio's own delay is not included.");
        report.set("latency_ms", latency.to_json());
        let sum = |f: fn(&Node) -> u64| self.nodes.iter().map(f).sum::<u64>();
        let (joins, resent) = (
            sum(|n| get(&n.meters.joins)),
            sum(|n| get(&n.meters.ops_resent)),
        );
        report.line(format!(
            "Joined {joins} times (rejoins included); {resent} edits were sent again after that."
        ));
        report.set("joins", json!(joins));
        report.set("edits_resent", json!(resent));
        if self.options.chaos {
            let c = &self.counts;
            report.line(format!(
                "Network trouble: {} packets passed, {} lost, {} repeated, {} damaged, \
                 {} overtaken, {} lost to full buffers.",
                get(&c.passed),
                get(&c.lost),
                get(&c.repeated),
                get(&c.damaged),
                get(&c.overtaken),
                get(&c.overflow)
            ));
            report.set(
                "network",
                json!({
                    "passed": get(&c.passed), "lost": get(&c.lost), "repeated": get(&c.repeated),
                    "damaged": get(&c.damaged), "overtaken": get(&c.overtaken),
                    "overflow": get(&c.overflow),
                }),
            );
        }
    }

    async fn close(self) {
        let rooms: Vec<_> = self.nodes.iter().filter_map(Node::room).collect();
        // Guests first, so that they can still say goodbye.
        for room in rooms.iter().skip(1) {
            room.close().await;
        }
        if let Some(host) = rooms.first() {
            host.close().await;
        }
    }
}
