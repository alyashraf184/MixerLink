//! The comparisons at the end of a run: does everybody hold the same, and nothing got lost?

use crate::node::{Node, get};
use crate::report::Report;
use crate::world::{Values, World};
use anyhow::Result;
use mixerlink_fl_bridge::fake::FakeProject;
use mixerlink_proto::daw::{ParamKey, ParamValue};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

/// Longer than the echo window plus the engine's own second look at a value.
const CALM: Duration = Duration::from_millis(1_300);
const LOOK_EVERY: Duration = Duration::from_millis(50);
/// Differences shown in a report; the rest is only counted.
const MAX_SHOWN: usize = 6;

/// Waits until nobody sends, writes or plans anything for a while. Returns how long the room
/// took to calm down, or `None` when it did not within `limit`.
pub(crate) async fn quiet(nodes: &[Node], limit: Duration) -> Result<Option<Duration>> {
    let started = Instant::now();
    let mut calm_since = Instant::now();
    let mut last = None;
    while started.elapsed() < limit {
        let mut busy = false;
        for node in nodes {
            busy |= node.look().await?.busy || !node.meters.online.load(Ordering::Relaxed);
        }
        let activity: Vec<u64> = nodes.iter().map(|n| n.meters.activity()).collect();
        if busy || last.as_ref() != Some(&activity) {
            calm_since = Instant::now();
            last = Some(activity);
        } else if calm_since.elapsed() >= CALM {
            return Ok(Some(calm_since.duration_since(started)));
        }
        tokio::time::sleep(LOOK_EVERY).await;
    }
    Ok(None)
}

/// Collects differences without letting a report grow without end.
#[derive(Default)]
struct Differences {
    shown: Vec<String>,
    count: usize,
}

impl Differences {
    fn add(&mut self, text: impl FnOnce() -> String) {
        self.count += 1;
        if self.shown.len() < MAX_SHOWN {
            self.shown.push(text());
        }
    }

    fn report(self, report: &mut Report, name: &str, good: String) {
        if self.count == 0 {
            report.check(name, true, good);
        } else {
            let detail = format!(
                "{} differences, e.g.\n{}",
                self.count,
                self.shown.join("\n")
            );
            report.check(name, false, detail);
        }
    }
}

/// Every sync engine must hold exactly the newest edit that anybody ever sent, for every
/// control. This finds lost edits as well as disagreement.
pub(crate) async fn engines_agree(
    report: &mut Report,
    when: &str,
    world: &World,
    nodes: &[Node],
) -> Result<()> {
    let winners = world.winners();
    let mut all = Vec::new();
    for node in nodes {
        all.push((node.name.as_str(), node.look().await?.values));
    }
    let good = format!("{} controls were edited", winners.len());
    engine_differences(&winners, &all).report(
        report,
        &format!("{when}: everybody holds the newest edit of every control, none was lost"),
        good,
    );
    Ok(())
}

fn engine_differences(winners: &Values, all: &[(&str, Values)]) -> Differences {
    let mut found = Differences::default();
    for (name, values) in all {
        let keys: BTreeSet<&ParamKey> = winners.keys().chain(values.keys()).collect();
        for key in keys {
            let (want, have) = (winners.get(key), values.get(key));
            if want != have {
                found.add(|| format!("{name}: {} is {have:?}, expected {want:?}", key.label()));
            }
        }
    }
    found
}

/// Every pretend FL Studio must show the room's value, or the original one if nobody edited.
pub(crate) fn studios_agree(report: &mut Report, when: &str, world: &World, nodes: &[Node]) {
    let mut want = FakeProject::default().values;
    want.extend(world.winners().into_iter().map(|(key, w)| (key, w.value)));
    let all: Vec<_> = nodes
        .iter()
        .map(|n| (n.name.as_str(), n.fl.project().values))
        .collect();
    let good = format!("{} controls in {} FL Studios", want.len(), nodes.len());
    studio_differences(&want, &all).report(
        report,
        &format!("{when}: every FL Studio shows the same values"),
        good,
    );
}

fn studio_differences(
    want: &BTreeMap<ParamKey, ParamValue>,
    all: &[(&str, BTreeMap<ParamKey, ParamValue>)],
) -> Differences {
    let mut found = Differences::default();
    for (name, values) in all {
        for (key, want) in want {
            let have = values.get(key);
            if !have.is_some_and(|have| key.same_value(have, want)) {
                found.add(|| format!("{name}: {} shows {have:?}, expected {want:?}", key.label()));
            }
        }
    }
    found
}

/// For rooms with attackers, whose allowed edits are not written down: everybody holds the
/// same, whatever it is.
pub(crate) async fn honest_agree(report: &mut Report, nodes: &[Node]) -> Result<()> {
    let Some((host, others)) = nodes.split_first() else {
        return Ok(());
    };
    let expected = host.look().await?.values;
    let mut engines = Vec::new();
    for node in others {
        engines.push((node.name.as_str(), node.look().await?.values));
    }
    engine_differences(&expected, &engines).report(
        report,
        "all honest people hold the same values",
        format!("{} controls", expected.len()),
    );
    let shown = host.fl.project().values;
    let others: Vec<_> = others
        .iter()
        .map(|n| (n.name.as_str(), n.fl.project().values))
        .collect();
    studio_differences(&shown, &others).report(
        report,
        "all honest FL Studios show the same values",
        format!("{} controls", shown.len()),
    );
    Ok(())
}

/// Nobody may send more edits than their user made (plus undone ones). If echoes were taken
/// for edits, this number would be higher.
pub(crate) fn no_echoes(report: &mut Report, nodes: &[Node]) {
    let mut found = Differences::default();
    let (mut sent, mut edits) = (0, 0);
    for node in nodes {
        let made = get(&node.meters.user_edits);
        let undone = get(&node.meters.undone);
        let own = get(&node.meters.ops_sent);
        (sent, edits) = (sent + own, edits + made + undone);
        if own > made + undone {
            found.add(|| {
                format!("{} sent {own} edits, but its user made {made} and undo explains at most {undone}", node.name)
            });
        }
    }
    let good =
        format!("{sent} edits sent, at most {edits} explained by users (sweeps are thinned out)");
    found.report(report, "no echo was sent as a new edit", good);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world::Stamped;
    use mixerlink_proto::PeerId;
    use mixerlink_proto::hlc::Hlc;

    fn values(level: f32) -> Values {
        let stamped = Stamped {
            hlc: Hlc {
                wall_ms: 5,
                counter: 0,
            },
            origin: PeerId([1; 16]),
            value: ParamValue::Float(level),
        };
        BTreeMap::from([(ParamKey::SelectedPattern, stamped)])
    }

    #[test]
    fn a_wrong_missing_or_extra_value_is_noticed() {
        let right = values(0.5);
        let same = [("a", right.clone())];
        assert_eq!(engine_differences(&right, &same).count, 0);
        let wrong = [("a", values(0.6)), ("b", Values::new())];
        assert_eq!(engine_differences(&right, &wrong).count, 2);
        assert_eq!(engine_differences(&Values::new(), &same).count, 1);

        let want = FakeProject::default().values;
        let mut have = want.clone();
        assert_eq!(studio_differences(&want, &[("a", have.clone())]).count, 0);
        have.pop_first();
        assert_eq!(studio_differences(&want, &[("a", have)]).count, 1);
    }
}
