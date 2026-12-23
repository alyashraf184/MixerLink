//! Who does what while the room is busy: editors, the late guest, trouble makers, and the
//! person with the stopwatch.

use super::Lan;
use super::steps::FileResult;
use crate::node::{self, Node, get};
use crate::rng::Rng;
use crate::world::eventually;
use anyhow::{Context, Result, bail};
use mixerlink_assets::Offered;
use mixerlink_crypto::random;
use mixerlink_proto::control::{Note, OfferKind, Role};
use mixerlink_proto::daw::{
    ChannelParam, Label, MixerParam, ParamKey, ParamValue, PatternParam, TransportParam,
};
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::watch;
use tokio::time::{Instant, sleep, sleep_until};

/// The editors use mixer tracks 0 to 6; the last two are reserved for the stopwatch.
const EDITED_TRACKS: u64 = 7;
const MEASURED_TRACKS: [u16; 2] = [7, 8];
const MEASURE_LIMIT: Duration = Duration::from_secs(5);
const RETURN_LIMIT: Duration = Duration::from_secs(60);
const FILE_LIMIT: Duration = Duration::from_secs(90);
const FILE_BYTES: usize = 8 * 1024 * 1024 + 123;
/// Smaller, because the bad network keeps breaking the transfer.
const CHAOS_FILE_BYTES: usize = 1024 * 1024 + 123;
/// QUIC gives up on a silent connection after 10 s. Below this time left it is not tried.
const TIME_FOR_SILENCE: Duration = Duration::from_secs(14);

// Different streams of random numbers, so that no actor changes the choices of another.
const EDITORS: u64 = 100;
const PEOPLE: u64 = 200;
const TROUBLE: u64 = 201;
const STOPWATCH: u64 = 202;
const FILE: u64 = 203;

fn ms(rng: &mut Rng, low: u64, high: u64) -> Duration {
    Duration::from_millis(rng.between(low, high))
}

impl Lan {
    /// One user: sweeps, switches, names and tempo until told to stop.
    pub(super) async fn edit_at_random(&self, node: &Node, stopped: watch::Receiver<bool>) {
        let mut rng = Rng::fork(self.seed, EDITORS + node.index as u64);
        while !*stopped.borrow() {
            if rng.chance(500) {
                let (key, low, high) = fader(&mut rng);
                let (from, to) = (rng.fader(), rng.fader());
                let moves = rng.between(5, 30);
                for i in 1..=moves {
                    let at = from + (to - from) * i as f32 / moves as f32;
                    node.edit(key, ParamValue::Float(low + at * (high - low)));
                    sleep(ms(&mut rng, 2, 12)).await;
                }
            } else {
                let (key, value) = switch(&mut rng, node);
                node.edit(key, value);
            }
            sleep(ms(&mut rng, 10, 90)).await;
        }
    }

    /// The last guest comes while the others are busy. Returns how long getting in took.
    pub(super) async fn late_guest(&self, end: Instant) -> Result<Option<Duration>> {
        let whole = Duration::from_secs(self.options.seconds.max(1));
        sleep_until(end - whole.mul_f32(0.7)).await;
        let node = self.nodes.last().context("nobody is left")?;
        let started = Instant::now();
        node.join().await?;
        let online = || node.meters.online.load(Ordering::Relaxed);
        let arrived = eventually(RETURN_LIMIT, online).await;
        Ok(arrived.then(|| started.elapsed()))
    }

    /// A file goes from the first guest over the host to the last guest. With two people it
    /// comes from the host itself.
    pub(super) async fn exchange_file(&self) -> Result<FileResult> {
        let owner = self.nodes.get(usize::from(self.options.peers > 2));
        let (owner, receiver) = owner.zip(self.nodes.last()).context("nobody is there")?;
        let len = if self.options.chaos {
            CHAOS_FILE_BYTES
        } else {
            FILE_BYTES
        };
        let content = wav(len, &mut Rng::fork(self.seed, FILE));
        let source = self.folder.path().join("Kick for blob.wav");
        let file = prepare(&source, content.clone()).await?;
        let id = random::offer_id()?;
        let owner_id = self
            .peer_id(owner)
            .context("the owner is not in the room")?;
        let offer = file.to_offer(id, owner_id, Note::clean("try this"), None, 1);
        owner.share(offer, file).await?;

        let inbox = self.folder.path().join("inbox");
        tokio::fs::create_dir_all(&inbox).await?;
        let started = Instant::now();
        let got = node::download(receiver, id, inbox.clone(), FILE_LIMIT).await;
        Ok(FileResult {
            content,
            inbox,
            got,
            time: started.elapsed(),
        })
    }

    /// The host knows everybody's id, also of people whose line is cut at the moment.
    pub(super) fn peer_id(&self, node: &Node) -> Option<mixerlink_proto::PeerId> {
        let roster = self.nodes.first()?.room()?.roster();
        if node.index == 0 {
            return roster.iter().find(|p| p.role == Role::Host).map(|p| p.id);
        }
        roster
            .iter()
            .find(|p| p.device == node.device)
            .map(|p| p.id)
    }

    pub(super) async fn give_role(&self, node: &Node, role: Role) -> Result<()> {
        let give_up = Instant::now() + RETURN_LIMIT;
        while node.meters.role() != role || !node.meters.online.load(Ordering::Relaxed) {
            if Instant::now() >= give_up {
                bail!("{} did not become {}", node.name, role.label());
            }
            let host = self.nodes.first().and_then(Node::room);
            if let Some((host, id)) = host.zip(self.peer_id(node)) {
                // Fails while the guest is away; then it is tried again.
                let _ = host.set_role(id, role).await;
            }
            let _ = eventually(Duration::from_millis(300), || node.meters.role() == role).await;
            sleep(Duration::from_millis(5)).await;
        }
        Ok(())
    }

    /// Pauses, undo and changes of role, one after another.
    pub(super) async fn people_change_their_minds(&self, end: Instant) -> Result<()> {
        let mut rng = Rng::fork(self.seed, PEOPLE);
        loop {
            sleep(ms(&mut rng, 150, 600)).await;
            if Instant::now() >= end {
                return Ok(());
            }
            let Some(node) = rng.pick(&self.nodes) else {
                return Ok(());
            };
            let (what, time) = (rng.below(4), ms(&mut rng, 200, 700));
            if !node.meters.is_active() {
                continue;
            }
            match what {
                0 => {
                    node.pause(true).await?;
                    sleep(time).await;
                    node.pause(false).await?;
                }
                1 => {
                    node.undo().await?;
                }
                _ if node.index > 0 => {
                    let role = if what == 2 {
                        Role::Follow
                    } else {
                        Role::Inspector
                    };
                    self.give_role(node, role).await?;
                    sleep(time).await;
                    self.give_role(node, Role::CoOp).await?;
                }
                _ => {}
            }
        }
    }

    /// Breaks connections and MIDI messages (only with `--chaos`). Returns what it did.
    pub(super) async fn trouble(&self, end: Instant) -> Result<String> {
        if !self.options.chaos {
            sleep_until(end).await;
            return Ok(String::new());
        }
        let mut rng = Rng::fork(self.seed, TROUBLE);
        let (mut pauses, mut cuts, mut silent, mut midi) = (0, 0, 0, 0);
        loop {
            sleep(ms(&mut rng, 100, 500)).await;
            if Instant::now() >= end {
                break;
            }
            let guests = self.nodes.get(1..).unwrap_or_default();
            let victim = rng.index(guests.len());
            let (what, time) = (rng.below(10), ms(&mut rng, 100, 600));
            let anybody = rng.index(self.nodes.len());
            let Some((node, proxy)) = guests.get(victim).zip(self.proxies.get(victim)) else {
                break;
            };
            let online = node.meters.online.load(Ordering::Relaxed);
            match what {
                0..=2 => {
                    proxy.interrupt(time);
                    pauses += 1;
                }
                3 | 4 if online => {
                    proxy.cut();
                    node.rejoin().await?;
                    cuts += 1;
                }
                5 if online && silent == 0 && end - Instant::now() > TIME_FOR_SILENCE => {
                    // Nobody tells the program. It has to notice the silence by itself.
                    let before = get(&node.meters.joins);
                    proxy.cut();
                    silent += 1;
                    if !eventually(RETURN_LIMIT, || get(&node.meters.joins) > before).await {
                        bail!("{} never came back after a silent cut", node.name);
                    }
                }
                6.. => {
                    // At most one frame at a time: a real cable does not lose everything.
                    if let Some(node) = self.nodes.get(anybody) {
                        let skip = u32::try_from(rng.below(3)).unwrap_or(0);
                        if rng.chance(500) {
                            node.fl.drop_frames(skip, 1);
                        } else {
                            node.fl.corrupt_frames(skip, 1);
                        }
                        midi += 1;
                    }
                }
                _ => {}
            }
        }
        Ok(format!(
            "Trouble made: {pauses} short interruptions, {cuts} cut lines with a quick return, \
             {silent} cut lines that had to be noticed, {midi} broken MIDI messages."
        ))
    }

    /// Everybody is present, not paused and a co-op member again.
    pub(super) async fn back_to_normal(&self) -> Result<()> {
        for node in self.nodes.iter().skip(1) {
            self.give_role(node, Role::CoOp).await?;
        }
        self.wait_until_online(self.nodes.len()).await
    }

    /// Measures one edit after another, always between people who take part at that moment.
    pub(super) async fn keep_measuring(&self, stopped: watch::Receiver<bool>, missed: &Mutex<u64>) {
        let mut rng = Rng::fork(self.seed, STOPWATCH);
        // A pause, an undo or a lost line changes what may arrive, so such samples do not count.
        let interruptions = || -> u64 {
            let all = self.nodes.iter().map(|n| get(&n.meters.interruptions));
            all.sum()
        };
        let mut calm = interruptions();
        while !*stopped.borrow() {
            sleep(ms(&mut rng, 15, 45)).await;
            if interruptions() != calm {
                calm = interruptions();
                sleep(Duration::from_millis(300)).await;
                continue;
            }
            let active: Vec<&Node> = self.nodes.iter().filter(|n| n.meters.is_active()).collect();
            let Some(sender) = rng.pick(&active).copied().filter(|_| active.len() > 1) else {
                continue;
            };
            let receivers = active.iter().map(|n| n.index);
            let receivers = receivers.filter(|i| *i != sender.index).collect();
            let (key, value) = measured_edit(&mut rng, sender);
            sender.meters.user_edits.fetch_add(1, Ordering::Relaxed);
            let probes = &self.world.probes;
            let result = probes
                .measure(&sender.fl, receivers, key, value, MEASURE_LIMIT)
                .await;
            if interruptions() == calm {
                *crate::lock(missed) += result.missing.len() as u64;
                probes.keep(result.times);
            }
        }
    }
}

/// A continuous control and its range.
fn fader(rng: &mut Rng) -> (ParamKey, f32, f32) {
    let track = u16::try_from(rng.below(EDITED_TRACKS)).unwrap_or(0);
    let channel = u16::try_from(rng.below(5)).unwrap_or(0);
    let mixer = |param| ParamKey::Mixer { track, param };
    let rack = |param| ParamKey::Channel { channel, param };
    match rng.below(6) {
        0 | 1 => (mixer(MixerParam::Volume), 0.0, 1.0),
        2 => (mixer(MixerParam::Pan), -1.0, 1.0),
        3 => (rack(ChannelParam::Volume), 0.0, 1.0),
        4 => (rack(ChannelParam::Pan), -1.0, 1.0),
        _ => (ParamKey::Transport(TransportParam::Tempo), 60.0, 200.0),
    }
}

/// A control that jumps from one value to another.
fn switch(rng: &mut Rng, node: &Node) -> (ParamKey, ParamValue) {
    let track = u16::try_from(rng.below(EDITED_TRACKS)).unwrap_or(0);
    let channel = u16::try_from(rng.below(5)).unwrap_or(0);
    let name = format!("{} {}", node.name, rng.below(1_000));
    let name = ParamValue::Text(Label::clean(&name));
    let key = match rng.below(9) {
        0 => ParamKey::Mixer {
            track,
            param: MixerParam::Mute,
        },
        1 => ParamKey::Mixer {
            track,
            param: MixerParam::Solo,
        },
        2 => ParamKey::Channel {
            channel,
            param: ChannelParam::Mute,
        },
        3 => ParamKey::Transport(TransportParam::Metronome),
        4 => {
            let param = MixerParam::Name;
            return (ParamKey::Mixer { track, param }, name);
        }
        5 => {
            let param = ChannelParam::Name;
            return (ParamKey::Channel { channel, param }, name);
        }
        6 => {
            let (pattern, param) = (1, PatternParam::Name);
            return (ParamKey::Pattern { pattern, param }, name);
        }
        7 => {
            let param = ChannelParam::MixerTarget;
            let target = i32::try_from(rng.below(9)).unwrap_or(0);
            return (
                ParamKey::Channel { channel, param },
                ParamValue::Int(target),
            );
        }
        _ => ParamKey::Step {
            pattern: 1,
            channel: channel % 3,
            step: u16::try_from(rng.below(16)).unwrap_or(0),
        },
    };
    let on = node.fl.value(&key) == Some(ParamValue::Bool(true));
    (key, ParamValue::Bool(!on))
}

/// A clearly visible change of a control that nobody else touches.
fn measured_edit(rng: &mut Rng, sender: &Node) -> (ParamKey, ParamValue) {
    let track = MEASURED_TRACKS[rng.index(MEASURED_TRACKS.len())];
    let param = match rng.below(3) {
        0 => MixerParam::Volume,
        1 => MixerParam::Pan,
        _ => MixerParam::StereoSeparation,
    };
    let key = ParamKey::Mixer { track, param };
    (key, other_value(rng, sender, &key))
}

/// A position at least 0.1 away from the present one.
pub(crate) fn other_value(rng: &mut Rng, node: &Node, key: &ParamKey) -> ParamValue {
    let now = match node.fl.value(key) {
        Some(ParamValue::Float(now)) => now.clamp(0.0, 1.0),
        _ => 0.0,
    };
    let step = 0.1 + rng.fader() * 0.35;
    ParamValue::Float(if now < 0.5 { now + step } else { now - step })
}

/// A sound file as far as its first bytes tell, with noise inside.
pub(crate) fn wav(len: usize, rng: &mut Rng) -> Vec<u8> {
    let mut data = b"RIFF\0\0\0\0WAVEfmt ".to_vec();
    while data.len() < len {
        data.extend(rng.next().to_le_bytes());
    }
    data.truncate(len);
    data
}

pub(crate) async fn prepare(path: &Path, content: Vec<u8>) -> Result<Arc<Offered>> {
    tokio::fs::write(path, content).await?;
    let path = path.to_owned();
    let file =
        tokio::task::spawn_blocking(move || Offered::prepare(&path, OfferKind::Sample)).await??;
    Ok(Arc::new(file))
}
