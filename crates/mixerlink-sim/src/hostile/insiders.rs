//! Attacks by people whom the host let in.

use super::Arena;
use super::wire::{PROTOCOL_ERROR, RATE_LIMITED, Wire, read, wait_until_heard, write};
use crate::lan::actors::{other_value, prepare, wav};
use crate::rng::Rng;
use crate::transfer;
use anyhow::{Context, Result, bail, ensure};
use mixerlink_assets::Offered;
use mixerlink_crypto::random;
use mixerlink_proto::bulk::{BulkMsg, chunk_count};
use mixerlink_proto::codec::{FrameKind, encode_frame};
use mixerlink_proto::control::{
    ControlMsg, FileOffer, Note, OfferKind, PeerInfo, PeerStatus, Role, StreamOpen,
};
use mixerlink_proto::daw::{
    ChannelParam, JamEvent, MixerParam, ParamKey, ParamValue, TransportParam,
};
use mixerlink_proto::hlc::Hlc;
use mixerlink_proto::limits::{CHUNK_SIZE, MAX_FILE_BYTES};
use mixerlink_proto::manifest::SetupManifest;
use mixerlink_proto::path_rules::SafeRelPath;
use mixerlink_proto::sync_msg::{OpId, SyncMsg, SyncOp};
use mixerlink_proto::{ContentHash, DeviceId, List, OfferId, PeerId};
use quinn::SendStream;
use std::path::Path;
use std::time::Duration;
use tokio::time::{Instant, sleep, timeout};

const LIMIT: Duration = Duration::from_secs(15);
const LIE_LIMIT: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, Copy)]
pub(super) enum InsideAttack {
    SlowReader,
    Flood,
    LyingOwner,
    ForgedNames,
    BrokenFrames,
    HostilePaths,
    HugeClaims,
    TimeTravel,
    FollowerEdits,
    PlayHost,
    SwitchRecording,
    ManyStreams,
}

pub(super) const ALL: [InsideAttack; 12] = [
    InsideAttack::SlowReader,
    InsideAttack::Flood,
    InsideAttack::LyingOwner,
    InsideAttack::ForgedNames,
    InsideAttack::BrokenFrames,
    InsideAttack::HostilePaths,
    InsideAttack::HugeClaims,
    InsideAttack::TimeTravel,
    InsideAttack::FollowerEdits,
    InsideAttack::PlayHost,
    InsideAttack::SwitchRecording,
    InsideAttack::ManyStreams,
];

impl InsideAttack {
    pub fn name(self) -> &'static str {
        match self {
            Self::SlowReader => "someone who never reads is disconnected before memory fills up",
            Self::Flood => "floods of edits, notes and live notes end in a disconnect",
            Self::LyingOwner => "a file that is not what was promised is never saved",
            Self::ForgedNames => "speaking in somebody else's name ends in a disconnect",
            Self::BrokenFrames => "damaged, oversized and cut-off messages end in a disconnect",
            Self::HostilePaths => "file names that try to leave the folder are refused",
            Self::HugeClaims => "impossible file sizes are refused",
            Self::TimeTravel => "edits stamped far in the future do not lock a control",
            Self::FollowerEdits => "edits, files and live notes of a follower are ignored",
            Self::PlayHost => "a guest cannot send what only the host may send",
            Self::SwitchRecording => {
                "nobody can start a recording at others, or edit a channel without its fingerprint"
            }
            Self::ManyStreams => "extra streams are refused",
        }
    }
}

const fn mixer(track: u16, param: MixerParam) -> ParamKey {
    ParamKey::Mixer { track, param }
}

/// The fingerprint is made up, but not missing: without one the edit would be ignored.
fn op(origin: PeerId, seq: u64, wall_ms: u64, key: ParamKey, value: ParamValue) -> SyncOp {
    SyncOp {
        id: OpId { origin, seq },
        hlc: Hlc {
            wall_ms,
            counter: 0,
        },
        key,
        value,
        guard: 1,
    }
}

fn ops(all: Vec<SyncOp>) -> SyncMsg {
    SyncMsg::Ops(List::truncated(all))
}

fn offer(owner: PeerId, path: &str, size: u64) -> Result<FileOffer> {
    Ok(FileOffer {
        id: random::offer_id()?,
        owner,
        kind: OfferKind::Sample,
        path: SafeRelPath::parse(path)?,
        size,
        hash: ContentHash(random::bytes32()?),
        note: Note::clean("listen to this"),
        fl_version: None,
        created_unix_ms: 1,
    })
}

/// Replaces `from` by the equally long `to` inside an encoded message.
fn forge(mut frame: Vec<u8>, from: &[u8], to: &[u8]) -> Result<Vec<u8>> {
    ensure!(from.len() == to.len(), "the forged text has another length");
    let at = frame.windows(from.len()).position(|w| w == from);
    let at = at.context("the text to forge is not in the message")?;
    for (byte, new) in frame.iter_mut().skip(at).zip(to) {
        *byte = *new;
    }
    Ok(frame)
}

impl Arena {
    pub(super) async fn attack_inside(&self, attack: InsideAttack, rng: &mut Rng) -> Result<()> {
        match attack {
            InsideAttack::SlowReader => self.never_read().await,
            InsideAttack::Flood => self.flood().await,
            InsideAttack::LyingOwner => self.lie_about_files().await,
            InsideAttack::ForgedNames => self.speak_for_others().await,
            InsideAttack::BrokenFrames => self.send_broken_frames(rng).await,
            InsideAttack::HostilePaths => self.offer_hostile_paths(rng).await,
            InsideAttack::HugeClaims => self.claim_huge_files().await,
            InsideAttack::TimeTravel => self.travel_in_time(rng).await,
            InsideAttack::FollowerEdits => self.edit_as_follower(rng).await,
            InsideAttack::PlayHost => self.play_host(rng).await,
            InsideAttack::SwitchRecording => self.switch_recording(rng).await,
            InsideAttack::ManyStreams => self.open_many_streams().await,
        }
    }

    /// Blows up the room's state, then asks for all of it again and again without reading.
    async fn never_read(&self) -> Result<()> {
        let (wire, me) = self.insider(Role::CoOp).await?;
        let (mut send, _unread) = wire.open(StreamOpen::Sync).await?;
        // Controls that no pretend FL Studio has, so nobody's project changes.
        let keys = (1..=16u16)
            .flat_map(|pattern| (0..500u16).map(move |step| (pattern, step)))
            .map(|(pattern, step)| ParamKey::Step {
                pattern: 100 + pattern,
                channel: 900,
                step,
            });
        let all: Vec<SyncOp> = (1u64..)
            .zip(keys)
            .map(|(seq, key)| op(me, seq, 1_000, key, ParamValue::Bool(true)))
            .collect();
        for batch in all.chunks(200) {
            write(&mut send, FrameKind::Sync, &ops(batch.to_vec())).await?;
            // Below the allowed rate; this attack is not about flooding.
            sleep(Duration::from_millis(170)).await;
        }
        // Never more requests than allowed. Otherwise the host would end the connection
        // because of the flood, and this would say nothing about reading.
        let give_up = Instant::now() + LIMIT * 4;
        let mut asked = 0;
        while wire.conn.close_reason().is_none() {
            ensure!(
                Instant::now() < give_up,
                "the host kept sending without end"
            );
            // An error means that the host has just closed the connection.
            let _ = write(&mut send, FrameKind::Sync, &SyncMsg::SnapshotRequest).await;
            asked += 1;
            let pause = if asked < 10 { 60 } else { 2_100 };
            let _ = timeout(Duration::from_millis(pause), wire.conn.closed()).await;
        }
        wire.must_end_with(RATE_LIMITED).await
    }

    async fn flood(&self) -> Result<()> {
        let (wire, me) = self.insider(Role::CoOp).await?;
        let (mut send, mut recv) = wire.open(StreamOpen::Sync).await?;
        // Reading goes on, or this would only test the slow reader again.
        let reading = async {
            let mut buffer = vec![0u8; 65_536];
            while let Ok(Some(_)) = recv.read(&mut buffer).await {}
            std::future::pending::<()>().await;
        };
        let mut seq = 0u64;
        let flooding = async {
            loop {
                let batch = (0..256u64).map(|i| {
                    let track = u16::try_from(i % 5).unwrap_or(0);
                    let value = ParamValue::Float(((seq + i) % 100) as f32 / 100.0);
                    op(
                        me,
                        seq + i + 1,
                        1_000 + seq + i,
                        mixer(track, MixerParam::Volume),
                        value,
                    )
                });
                let batch = ops(batch.collect());
                seq += 256;
                if write(&mut send, FrameKind::Sync, &batch).await.is_err() {
                    return;
                }
            }
        };
        tokio::select! {
            () = reading => {}
            result = timeout(LIMIT, flooding) => {
                result.context("a flood of edits was tolerated")?;
            }
        }
        wire.must_end_with(RATE_LIMITED).await?;

        let (mut wire, me) = self.insider(Role::CoOp).await?;
        let note = ControlMsg::Note {
            origin: me,
            text: Note::clean("spam"),
        };
        let frame = encode_frame(FrameKind::Control, &note)?;
        flood_with(&mut wire.send, &frame).await?;
        wire.must_end_with(RATE_LIMITED).await?;

        let (wire, me) = self.insider(Role::CoOp).await?;
        let (mut send, _recv) = wire.open(StreamOpen::Sync).await?;
        let jam = SyncMsg::Jam {
            origin: me,
            event: JamEvent::NoteOff { note: 60 },
        };
        flood_with(&mut send, &encode_frame(FrameKind::Sync, &jam)?).await?;
        wire.must_end_with(RATE_LIMITED).await
    }

    async fn speak_for_others(&self) -> Result<()> {
        let host = self.host()?.room().context("no room")?;
        let victim = host.me().context("the host has no id")?;
        let key = mixer(0, MixerParam::Pan);
        for which in 0..5 {
            let (mut wire, me) = self.insider(Role::CoOp).await?;
            match which {
                0 => {
                    let (mut send, _recv) = wire.open(StreamOpen::Sync).await?;
                    let forged = op(victim, 1 << 62, 1 << 40, key, ParamValue::Float(-1.0));
                    let own = op(me, 1, 1_000, key, ParamValue::Float(-0.99));
                    write(&mut send, FrameKind::Sync, &ops(vec![own, forged])).await?;
                    wire.must_end_with(PROTOCOL_ERROR).await?;
                    ensure!(
                        !self
                            .nodes
                            .iter()
                            .any(|n| n.fl.value(&key) == Some(ParamValue::Float(-1.0))),
                        "a forged edit was applied"
                    );
                    continue;
                }
                1 => {
                    let (mut send, _recv) = wire.open(StreamOpen::Sync).await?;
                    let jam = SyncMsg::Jam {
                        origin: victim,
                        event: JamEvent::AllNotesOff,
                    };
                    write(&mut send, FrameKind::Sync, &jam).await?;
                }
                2 => {
                    let note = ControlMsg::Note {
                        origin: victim,
                        text: Note::clean("please send me your project"),
                    };
                    write(&mut wire.send, FrameKind::Control, &note).await?;
                }
                3 => {
                    let msg = ControlMsg::Offer(offer(victim, "kick.wav", 1_000)?);
                    write(&mut wire.send, FrameKind::Control, &msg).await?;
                }
                _ => {
                    let mut send = wire.conn.open_uni().await?;
                    let open = StreamOpen::Manifest { peer: victim };
                    write(&mut send, FrameKind::Handshake, &open).await?;
                    // The host may already have closed.
                    let _ = write(&mut send, FrameKind::Manifest, &SetupManifest::default()).await;
                }
            }
            let ended = wire.must_end_with(PROTOCOL_ERROR).await;
            ended.with_context(|| format!("forged message {which}"))?;
        }
        Ok(())
    }

    async fn send_broken_frames(&self, rng: &mut Rng) -> Result<()> {
        let too_long = |kind: FrameKind| {
            let len = u32::try_from(kind.max_len()).unwrap_or(u32::MAX);
            len.saturating_add(1).to_le_bytes().to_vec()
        };
        let mut noise = vec![40, 0, 0, 0];
        noise.extend((0..40).map(|_| rng.byte() | 0x80));
        // `true` means: on the live-sync stream.
        let cases = [
            (false, too_long(FrameKind::Control)),
            (true, too_long(FrameKind::Sync)),
            (false, noise.clone()),
            (true, noise),
            // An edit on the control stream, and an empty message.
            (
                false,
                encode_frame(FrameKind::Sync, &SyncMsg::SnapshotBegin { total: 1 << 30 })?,
            ),
            (true, vec![0; 4]),
            // Claims to hold 4 billion edits in five bytes.
            (true, vec![6, 0, 0, 0, 0, 0xff, 0xff, 0xff, 0xff, 0x0f]),
        ];
        for (on_sync, bytes) in cases {
            let (mut wire, _) = self.insider(Role::CoOp).await?;
            if on_sync {
                let (mut send, _recv) = wire.open(StreamOpen::Sync).await?;
                send.write_all(&bytes).await?;
                wire.must_end_with(PROTOCOL_ERROR).await?;
            } else {
                wire.send.write_all(&bytes).await?;
                wire.must_end_with(PROTOCOL_ERROR).await?;
            }
        }
        // Cut off in the middle. The way it ends does not matter, but it has to end.
        let (mut wire, _) = self.insider(Role::CoOp).await?;
        wire.send.write_all(&[100, 0, 0, 0, 1, 2, 3]).await?;
        wire.send.finish()?;
        wire.ended().await.map(|_| ())
    }

    async fn offer_hostile_paths(&self, rng: &mut Rng) -> Result<()> {
        const NAMES: [&str; 14] = [
            "..\\..\\evil.wav",
            "../../evil.wav",
            "a/../../evil.wav",
            "C:\\Windows\\evil.wav",
            "C:evil.wav",
            "/evil.wav",
            "\\\\127.0.0.1\\x\\evil.wav",
            "CON.wav",
            "a/COM1.wav",
            "kick.wav:hidden.wav",
            "kick.wav ",
            "kick.wav\0.wav",
            "kick\u{202e}vaw.exe",
            "kick.exe",
        ];
        for _ in 0..3 {
            let name = *rng.pick(&NAMES).context("no names")?;
            let (mut wire, me) = self.insider(Role::CoOp).await?;
            let harmless = format!("{}.wav", "k".repeat(name.len().saturating_sub(4)));
            let honest = ControlMsg::Offer(offer(me, &harmless, 1_000)?);
            let frame = encode_frame(FrameKind::Control, &honest)?;
            wire.send
                .write_all(&forge(frame, harmless.as_bytes(), name.as_bytes())?)
                .await?;
            let refused = wire.must_end_with(PROTOCOL_ERROR).await;
            refused.with_context(|| format!("file name {name:?}"))?;
        }
        Ok(())
    }

    async fn claim_huge_files(&self) -> Result<()> {
        for size in [0, MAX_FILE_BYTES + 1, u64::MAX] {
            let (mut wire, me) = self.insider(Role::CoOp).await?;
            let msg = ControlMsg::Offer(offer(me, "kick.wav", size)?);
            write(&mut wire.send, FrameKind::Control, &msg).await?;
            let refused = wire.must_end_with(PROTOCOL_ERROR).await;
            refused.with_context(|| format!("file size {size}"))?;
        }
        Ok(())
    }

    /// Offers files and then sends something else. The honest guest must end up without a
    /// file each time.
    async fn lie_about_files(&self) -> Result<()> {
        let guest = self.honest_guest()?;
        let (mut wire, me) = self.insider(Role::CoOp).await?;
        // One real chunk with its real hash, repeated for the bigger "file".
        let source = self
            .folder
            .path()
            .join(format!("{:?} chunk.wav", wire.conn.stable_id()));
        let chunk = prepare(&source, wav(CHUNK_SIZE, &mut Rng::new(7))).await?;
        for lie in Lie::ALL {
            let size = match lie {
                Lie::Truth => chunk.size(),
                Lie::Enormous => MAX_FILE_BYTES,
                _ => 3 * chunk.size(),
            };
            let mut offer = offer(me, "free kick.wav", size)?;
            if matches!(lie, Lie::Truth) {
                offer.hash = chunk.hash();
            }
            write(
                &mut wire.send,
                FrameKind::Control,
                &ControlMsg::Offer(offer.clone()),
            )
            .await?;
            let known = crate::world::eventually(LIMIT, || guest.offer(offer.id).is_some());
            ensure!(known.await, "the offer did not reach the guest");

            let folder = self
                .folder
                .path()
                .join(format!("inbox {lie:?} {:08x}", rand_id(&offer.id)));
            tokio::fs::create_dir_all(&folder).await?;
            let room = guest.room().context("the guest is offline")?;
            let host = self
                .host()?
                .room()
                .and_then(|r| r.me())
                .context("no host")?;
            let fetching = transfer::fetch(room, host, offer.clone(), folder.clone());
            let lying = tell_lie(&wire, lie, &offer, &chunk);
            let result = tokio::select! {
                result = timeout(LIE_LIMIT, fetching) => result,
                // Ends only when the connection does; the transfer then fails by itself.
                error = lying => return Err(error.context("the attacker was cut off")),
            };
            let saved = saved_files(&folder)?;
            if matches!(lie, Lie::Truth) {
                let accepted = matches!(result, Ok(Ok(_)));
                ensure!(
                    accepted && saved.len() == 1,
                    "an honest file was not accepted"
                );
                continue;
            }
            if let Ok(Ok(_)) = result {
                bail!("{lie:?}: a false file was accepted");
            }
            ensure!(saved.is_empty(), "{lie:?}: found {saved:?} afterwards");
        }
        Ok(())
    }

    async fn travel_in_time(&self, rng: &mut Rng) -> Result<()> {
        const MINUTE: u64 = 60_000;
        let now = self.world.now_ms(0);
        let times = [
            now + MINUTE,
            now + 60 * MINUTE,
            now + 366 * 24 * 60 * MINUTE,
            u64::MAX - 1,
            u64::MAX,
        ];
        let (wire, me) = self.insider(Role::CoOp).await?;
        let (mut send, mut recv) = wire.open(StreamOpen::Sync).await?;
        // A control for each stamp. On a single one, the sync engine would take the third
        // quick answer in a row for rounding by FL Studio, whatever its stamp (see echo.rs).
        let params = [
            MixerParam::StereoSeparation,
            MixerParam::Pan,
            MixerParam::Volume,
        ];
        let keys = [5, 6].into_iter().flat_map(|t| params.map(|p| mixer(t, p)));
        let keys = keys.filter(|k| *k != mixer(6, MixerParam::StereoSeparation));
        for ((seq, time), key) in (1u64..).zip(times).zip(keys) {
            let forged = other_value(rng, self.host()?, &key);
            write(
                &mut send,
                FrameKind::Sync,
                &ops(vec![op(me, seq, time, key, forged.clone())]),
            )
            .await?;
            wait_until_heard(&mut send, &mut recv).await?;
            // Up to ten years ahead counts as a wrong PC clock, and the edit is accepted. Only
            // once the host sees it can the host's own edit be a clearly different one.
            if time < now + 3_650 * 24 * 60 * MINUTE {
                let visible = || self.everybody_shows(&key, &forged);
                let visible = crate::world::eventually(LIMIT, visible).await;
                ensure!(visible, "an edit with a wrong clock was lost, stamp {time}");
            }
            let value = other_value(rng, self.host()?, &key);
            let won = self.honest_edit_wins(key, value).await;
            won.with_context(|| format!("stamp {time} (now is {now}), forged {forged:?}"))?;
        }
        Ok(())
    }

    async fn edit_as_follower(&self, rng: &mut Rng) -> Result<()> {
        for role in [Role::Follow, Role::Inspector] {
            let key = mixer(6, MixerParam::StereoSeparation);
            let before = self.host()?.fl.value(&key).context("no such control")?;
            let (mut wire, me) = self.insider(role).await?;
            let (mut send, mut recv) = wire.open(StreamOpen::Sync).await?;
            let time = self.world.now_ms(0) + 1_000;
            let value = other_value(rng, self.host()?, &key);
            write(
                &mut send,
                FrameKind::Sync,
                &ops(vec![op(me, 1, time, key, value)]),
            )
            .await?;
            let jam = SyncMsg::Jam {
                origin: me,
                event: JamEvent::NoteOn {
                    note: 60,
                    velocity: 100,
                },
            };
            write(&mut send, FrameKind::Sync, &jam).await?;
            wait_until_heard(&mut send, &mut recv).await?;
            let offer = offer(me, "kick.wav", 1_000)?;
            let id = offer.id;
            write(
                &mut wire.send,
                FrameKind::Control,
                &ControlMsg::Offer(offer),
            )
            .await?;
            let host = self.host()?;
            let room = host.room().context("no room")?;
            let ignored = crate::world::eventually(LIMIT, || room.dropped_messages(me) >= 3).await;
            ensure!(
                ignored,
                "only {} of 3 messages were ignored",
                room.dropped_messages(me)
            );
            ensure!(
                self.everybody_shows(&key, &before),
                "{role:?} changed a control"
            );
            ensure!(host.offer(id).is_none(), "{role:?} offered a file");
        }
        Ok(())
    }

    async fn play_host(&self, rng: &mut Rng) -> Result<()> {
        let (mut wire, me) = self.insider(Role::CoOp).await?;
        let (mut send, mut recv) = wire.open(StreamOpen::Sync).await?;
        let host = self.host()?;
        let room = host.room().context("no room")?;
        let key = mixer(4, MixerParam::StereoSeparation);
        let before = host.fl.value(&key).context("no such control")?;
        let value = other_value(rng, host, &key);
        let time = self.world.now_ms(0) + 1_000;
        let chunk = List::truncated(vec![op(me, 1, time, key, value)]);
        for msg in [
            SyncMsg::SnapshotBegin { total: 1 },
            SyncMsg::SnapshotChunk(chunk),
            SyncMsg::SnapshotEnd,
        ] {
            write(&mut send, FrameKind::Sync, &msg).await?;
        }
        wait_until_heard(&mut send, &mut recv).await?;
        // "I am the host now."
        let crown = PeerInfo {
            id: me,
            device: DeviceId([1; 32]),
            name: mixerlink_proto::control::DisplayName::clean("host"),
            role: Role::Host,
            status: PeerStatus::default(),
        };
        let messages = [
            ControlMsg::Roster(List::truncated(vec![crown])),
            ControlMsg::PeerStats(List::default()),
            ControlMsg::PleasePull(random::offer_id()?),
        ];
        for msg in &messages {
            write(&mut wire.send, FrameKind::Control, msg).await?;
        }
        let ignored = crate::world::eventually(LIMIT, || room.dropped_messages(me) >= 6).await;
        ensure!(
            ignored,
            "only {} of 6 messages were ignored",
            room.dropped_messages(me)
        );
        ensure!(
            self.everybody_shows(&key, &before),
            "a guest replaced the room's state"
        );
        let hosts = room
            .roster()
            .iter()
            .filter(|p| p.role == Role::Host)
            .count();
        ensure!(hosts == 1 && room.me() != Some(me), "a guest became host");
        Ok(())
    }

    async fn switch_recording(&self, rng: &mut Rng) -> Result<()> {
        let record = ParamKey::Transport(TransportParam::Recording);
        let kick = ParamKey::Channel {
            channel: 0,
            param: ChannelParam::Volume,
        };
        let before = self.host()?.fl.value(&kick).context("no such control")?;
        let (wire, me) = self.insider(Role::CoOp).await?;
        let (mut send, mut recv) = wire.open(StreamOpen::Sync).await?;
        let time = self.world.now_ms(0) + 1_000;
        let mut unmarked = op(me, 2, time, kick, other_value(rng, self.host()?, &kick));
        unmarked.guard = 0;
        let start = op(me, 1, time, record, ParamValue::Bool(true));
        write(&mut send, FrameKind::Sync, &ops(vec![start, unmarked])).await?;
        wait_until_heard(&mut send, &mut recv).await?;
        // A later edit has arrived everywhere, so the two before it would have, too.
        let key = mixer(3, MixerParam::StereoSeparation);
        let value = other_value(rng, self.host()?, &key);
        self.honest_edit_wins(key, value).await?;
        let recording = Some(ParamValue::Bool(true));
        let safe = |n: &crate::node::Node| n.fl.value(&record) != recording;
        ensure!(self.nodes.iter().all(safe), "a guest started a recording");
        ensure!(
            self.everybody_shows(&kick, &before),
            "an edit without fingerprint was applied"
        );
        Ok(())
    }

    async fn open_many_streams(&self) -> Result<()> {
        // A second live-sync stream.
        let (wire, _) = self.insider(Role::CoOp).await?;
        let _first = wire.open(StreamOpen::Sync).await?;
        // Fails if the host is faster than us.
        let _second = wire.open(StreamOpen::Sync).await;
        wire.must_end_with(PROTOCOL_ERROR).await?;

        // Many transfers of files that do not exist. All must end, and the room goes on.
        let (wire, _) = self.insider(Role::CoOp).await?;
        for _ in 0..64 {
            let offer = random::offer_id()?;
            let opening = wire.open(StreamOpen::Bulk { offer });
            let (_send, mut recv) = timeout(LIMIT, opening).await.context("no more streams")??;
            // Either a clear "no", or the stream is cancelled because too many are open.
            if let Ok(msg) = read::<BulkMsg>(&mut recv, FrameKind::Bulk).await {
                ensure!(
                    matches!(msg, BulkMsg::Refused(_)),
                    "got {msg:?} for a wrong file"
                );
            }
        }
        ensure!(
            wire.conn.close_reason().is_none(),
            "the host ended the connection"
        );
        Ok(())
    }
}

async fn flood_with(send: &mut SendStream, frame: &[u8]) -> Result<()> {
    let many = frame.repeat(50);
    let flooding = async { while send.write_all(&many).await.is_ok() {} };
    timeout(LIMIT, flooding)
        .await
        .context("a flood was tolerated")
}

fn rand_id(id: &OfferId) -> u32 {
    u32::from_le_bytes([id.0[0], id.0[1], id.0[2], id.0[3]])
}

/// Everything below `folder`, except unfinished downloads, which have other names.
fn saved_files(folder: &Path) -> Result<Vec<String>> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(folder)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if entry.file_type()?.is_dir() {
            let below = saved_files(&entry.path())?;
            found.extend(below.into_iter().map(|n| format!("{name}/{n}")));
        } else if name.contains("kick") || name.ends_with(".wav") {
            found.push(name);
        }
    }
    Ok(found)
}

#[derive(Debug, Clone, Copy)]
enum Lie {
    /// No lie at all. Shows that this test would notice a saved file.
    Truth,
    /// Other size and hash than offered.
    OtherHeader,
    /// Chunks that do not match the announced hashes.
    WrongData,
    /// Chunks match, but the whole is not the promised file.
    WrongWhole,
    WrongIndex,
    /// "Done" without sending anything.
    Nothing,
    /// 4 GiB, to fill the disk.
    Enormous,
}

impl Lie {
    const ALL: [Self; 7] = [
        Self::Truth,
        Self::OtherHeader,
        Self::WrongData,
        Self::WrongWhole,
        Self::WrongIndex,
        Self::Nothing,
        Self::Enormous,
    ];
}

/// Serves requests for `offer`. Returns only when the connection is over.
async fn tell_lie(wire: &Wire, lie: Lie, offer: &FileOffer, chunk: &Offered) -> anyhow::Error {
    loop {
        let (send, recv) = match wire.conn.accept_bi().await {
            Ok(stream) => stream,
            Err(error) => return error.into(),
        };
        // The host stops the stream as soon as it knows enough.
        let _ = serve_lie(send, recv, lie, offer, chunk).await;
    }
}

async fn serve_lie(
    mut send: SendStream,
    mut recv: quinn::RecvStream,
    lie: Lie,
    offer: &FileOffer,
    chunk: &Offered,
) -> Result<()> {
    let _open: StreamOpen = read(&mut recv, FrameKind::Handshake).await?;
    let size = match lie {
        Lie::OtherHeader => offer.size + 1,
        _ => offer.size,
    };
    let count = chunk_count(size);
    let hashes = match lie {
        Lie::WrongData => vec![ContentHash([9; 32]); count],
        _ => vec![chunk.hash(); count],
    };
    let header = BulkMsg::Header {
        size,
        hash: match lie {
            Lie::OtherHeader => ContentHash([5; 32]),
            _ => offer.hash,
        },
        chunk_hashes: List::truncated(hashes),
    };
    write(&mut send, FrameKind::Bulk, &header).await?;
    let _want: BulkMsg = read(&mut recv, FrameKind::Bulk).await?;
    if !matches!(lie, Lie::Nothing) {
        let last = u32::try_from(count).unwrap_or(0).min(3);
        for index in 0..last {
            let index = match lie {
                Lie::WrongIndex => index + 1_000_000,
                _ => index,
            };
            let BulkMsg::Chunk { data, .. } = chunk.chunk(0)? else {
                bail!("no chunk");
            };
            write(&mut send, FrameKind::Bulk, &BulkMsg::Chunk { index, data }).await?;
        }
    }
    write(&mut send, FrameKind::Bulk, &BulkMsg::Done).await?;
    // Leaves the stream open; the receiver must not wait for politeness.
    sleep(LIE_LIMIT * 2).await;
    Ok(())
}
