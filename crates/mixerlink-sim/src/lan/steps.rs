//! Things that must work exactly, checked one after another in a quiet room.

use super::Lan;
use super::actors::other_value;
use crate::node::{Node, get};
use crate::report::Report;
use crate::rng::Rng;
use crate::world::eventually;
use anyhow::{Context, Result};
use mixerlink_proto::control::Role;
use mixerlink_proto::daw::{MixerParam, ParamKey, ParamValue};
use serde_json::json;
use std::path::PathBuf;
use std::time::Duration;

const STEP_LIMIT: Duration = Duration::from_secs(15);
const STEPS: u64 = 300;

pub(super) struct FileResult {
    pub content: Vec<u8>,
    pub inbox: PathBuf,
    /// Where the file was saved, and the number of attempts.
    pub got: Result<(PathBuf, u32)>,
    pub time: Duration,
}

pub(super) fn file_check(report: &mut Report, result: Result<FileResult>) -> Result<()> {
    let name = "a file went from one person to another and is identical";
    let file = result?;
    let (path, attempts) = match file.got {
        Ok(got) => got,
        Err(error) => {
            report.check(name, false, format!("{error:#}"));
            return Ok(());
        }
    };
    // Both sides in the same spelling, or `\\?\C:\` would differ from `C:\`.
    let inside = path.canonicalize()?.starts_with(file.inbox.canonicalize()?);
    let same = std::fs::read(&path)? == file.content;
    let (mib, seconds) = (
        file.content.len() as f64 / 1_048_576.0,
        file.time.as_secs_f64(),
    );
    let detail = format!(
        "{mib:.1} MiB in {seconds:.2} s, {attempts} attempt(s); inside the receiving folder: \
         {inside}; same bytes: {same}"
    );
    report.check(name, inside && same, detail);
    report.set(
        "file",
        json!({"mib": mib, "seconds": seconds, "attempts": attempts}),
    );
    Ok(())
}

const fn pan(track: u16) -> ParamKey {
    ParamKey::Mixer {
        track,
        param: MixerParam::Pan,
    }
}

fn shows(node: &Node, key: &ParamKey, value: &ParamValue) -> bool {
    let shown = node.fl.value(key);
    shown.is_some_and(|shown| key.same_value(&shown, value))
}

impl Lan {
    pub(super) async fn step_by_step(&self, report: &mut Report) -> Result<()> {
        let mut rng = Rng::fork(self.seed, STEPS);
        let host = self.nodes.first().context("no host")?;
        let guest = self.nodes.get(1).context("no guest")?;
        self.pause(report, &mut rng, host, guest).await?;
        self.undo(report, &mut rng, host, guest).await?;
        self.roles(report, &mut rng, host, guest).await?;
        self.last_round(report, &mut rng).await;
        Ok(())
    }

    async fn pause(
        &self,
        report: &mut Report,
        rng: &mut Rng,
        host: &Node,
        guest: &Node,
    ) -> Result<()> {
        guest.pause(true).await?;
        // `look` is answered after the pause has taken effect.
        guest.look().await?;
        let (sent, received) = (get(&guest.meters.ops_sent), get(&guest.meters.ops_received));
        let (theirs, mine) = (pan(1), pan(2));
        let old = guest.fl.value(&theirs).context("control 1 is missing")?;
        let (new_theirs, new_mine) = (
            other_value(rng, host, &theirs),
            other_value(rng, guest, &mine),
        );
        guest.edit(mine, new_mine.clone());
        host.edit(theirs, new_theirs.clone());
        let heard = eventually(STEP_LIMIT, || get(&guest.meters.ops_received) > received).await;
        guest.look().await?;
        let kept = shows(guest, &theirs, &old) && get(&guest.meters.ops_sent) == sent;
        report.check(
            "a paused guest neither sends nor changes anything",
            heard && kept,
            "the host's edit reached the program but not its FL Studio",
        );
        guest.pause(false).await?;
        let caught_up = eventually(STEP_LIMIT, || {
            shows(guest, &theirs, &new_theirs) && shows(host, &mine, &new_mine)
        });
        let caught_up = caught_up.await;
        report.check("after the pause both sides catch up", caught_up, "");
        Ok(())
    }

    async fn undo(
        &self,
        report: &mut Report,
        rng: &mut Rng,
        host: &Node,
        guest: &Node,
    ) -> Result<()> {
        let key = pan(3);
        let old = guest.fl.value(&key).context("control 3 is missing")?;
        let new = other_value(rng, host, &key);
        host.edit(key, new.clone());
        let arrived = eventually(STEP_LIMIT, || {
            self.nodes.iter().all(|n| shows(n, &key, &new))
        });
        let arrived = arrived.await;
        let undone = guest.undo().await?;
        let back = eventually(STEP_LIMIT, || {
            self.nodes.iter().all(|n| shows(n, &key, &old))
        });
        let back = back.await;
        report.check(
            "undo of the host's edit brings the old value back for everybody",
            arrived && undone && back,
            format!("arrived: {arrived}, undone: {undone}, old value back: {back}"),
        );
        Ok(())
    }

    async fn roles(
        &self,
        report: &mut Report,
        rng: &mut Rng,
        host: &Node,
        guest: &Node,
    ) -> Result<()> {
        // Follow: receives, but does not send.
        self.give_role(guest, Role::Follow).await?;
        guest.look().await?;
        let sent = get(&guest.meters.ops_sent);
        let (mine, theirs) = (pan(4), pan(5));
        let room_value = host.fl.value(&mine).context("control 4 is missing")?;
        guest.edit(mine, other_value(rng, guest, &mine));
        let new = other_value(rng, host, &theirs);
        host.edit(theirs, new.clone());
        let arrived = eventually(STEP_LIMIT, || shows(guest, &theirs, &new)).await;
        guest.look().await?;
        let silent = get(&guest.meters.ops_sent) == sent && shows(host, &mine, &room_value);
        report.check(
            "a guest who follows receives edits and sends none",
            arrived && silent,
            format!("received: {arrived}, silent: {silent}"),
        );

        // Inspector: neither. The edit must not arrive until the guest is a member again.
        self.give_role(guest, Role::Inspector).await?;
        guest.look().await?;
        let (writes, before) = (get(&guest.meters.fl_writes), guest.fl.value(&theirs));
        let newer = other_value(rng, host, &theirs);
        let forwarded = get(&host.meters.ops_sent);
        host.edit(theirs, newer.clone());
        let left = eventually(STEP_LIMIT, || get(&host.meters.ops_sent) > forwarded).await;
        let others = eventually(STEP_LIMIT, || {
            let others = self.nodes.iter().filter(|n| n.index != guest.index);
            others.into_iter().all(|n| shows(n, &theirs, &newer))
        });
        let others = others.await;
        guest.look().await?;
        let unchanged = get(&guest.meters.fl_writes) == writes && guest.fl.value(&theirs) == before;
        report.check(
            "an inspector's FL Studio is not touched",
            left && others && unchanged,
            format!("edit sent: {left}, others have it: {others}, unchanged: {unchanged}"),
        );

        self.give_role(guest, Role::CoOp).await?;
        let same = eventually(STEP_LIMIT, || {
            shows(guest, &theirs, &newer) && shows(guest, &mine, &room_value)
        });
        let same = same.await;
        report.check(
            "a guest who becomes a co-op member again takes over the room's values",
            same,
            "",
        );
        Ok(())
    }

    /// Everybody moves one own control, and all of these moves must arrive at everybody.
    async fn last_round(&self, report: &mut Report, rng: &mut Rng) {
        let mut moves = Vec::new();
        for (track, node) in (0u16..).zip(&self.nodes) {
            let key = ParamKey::Mixer {
                track,
                param: MixerParam::Volume,
            };
            let value = other_value(rng, node, &key);
            node.edit(key, value.clone());
            moves.push((key, value));
        }
        let all = eventually(STEP_LIMIT, || {
            let everywhere = |(key, value): &(ParamKey, ParamValue)| {
                self.nodes.iter().all(|n| shows(n, key, value))
            };
            moves.iter().all(everywhere)
        });
        let detail = format!("{} edits to {} people", moves.len(), self.nodes.len());
        report.check(
            "one last edit of each person reaches everybody",
            all.await,
            detail,
        );
    }
}
