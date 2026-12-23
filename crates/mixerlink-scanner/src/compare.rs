//! Compares the setups of everybody in a room.
//!
//! **Which plugins are the same?** In this order: same class id, same vendor and name, same
//! name. FL Studio's own plugins are never matched with VST or CLAP plugins.
//!
//! **What is the status of a plugin?** The first rule that fits wins:
//! 1. You do not have it: `MissingLocally`.
//! 2. Somebody else does not have it: `MissingOnPeers`.
//! 3. There is no format (VST2, VST3, ...) that everybody has: `FormatMismatch`.
//! 4. Otherwise the versions are compared within each format that everybody has, and the best
//!    result counts, because that is the format you can use together. From best to worst:
//!    `ExactMatch`, `NativeVersionSkew`, `MinorVersionMismatch`, `MajorVersionMismatch`,
//!    `UnknownMetadata`.
//!
//! Somebody who has several versions of one format is judged by the newest.

use crate::names::{normalise, vendor_key};
use crate::version::{Difference, Version};
use mixerlink_proto::compat::{
    AliasRule, CompatAlert, CompatReport, CompatRow, MatchStatus, PeerCell, Severity,
};
use mixerlink_proto::manifest::{PluginEntry, PluginFormat, PluginKind, SetupManifest};
use mixerlink_proto::{PeerId, Text};
use std::collections::{BTreeMap, BTreeSet};

const MAX_ALIAS_STEPS: usize = 8;
const NAMES_IN_ALERT: usize = 5;

struct Item<'a> {
    peer: usize,
    plugin: &'a PluginEntry,
    is_native: bool,
    name: String,
    vendor: Option<String>,
}

/// Groups of items that belong together ("union-find"): each item points towards the leader of
/// its group, and the lowest item always leads.
struct Groups(Vec<usize>);

impl Groups {
    fn new(count: usize) -> Self {
        Self((0..count).collect())
    }
    fn leader(&self, mut item: usize) -> usize {
        // Leaders point to themselves, all others to a lower number, so this ends.
        while let Some(&next) = self.0.get(item) {
            if next == item {
                break;
            }
            item = next;
        }
        item
    }
    fn join(&mut self, a: usize, b: usize) {
        let (a, b) = (self.leader(a), self.leader(b));
        if let Some(slot) = self.0.get_mut(a.max(b)) {
            *slot = a.min(b);
        }
    }
    fn join_all(&mut self, items: &[usize]) {
        if let [first, rest @ ..] = items {
            for item in rest {
                self.join(*first, *item);
            }
        }
    }
}

/// `peers[0]` is the local user. Works with one peer too: then nothing can be missing.
#[must_use]
pub fn compare(peers: &[(PeerId, String, &SetupManifest)], aliases: &[AliasRule]) -> CompatReport {
    let fl_versions: Vec<Option<Version>> = peers
        .iter()
        .map(|(_, _, m)| {
            let versions = m
                .fl_installs
                .iter()
                .filter_map(|i| Version::parse(&i.version));
            versions.max()
        })
        .collect();
    let fl_versions_match = all_same(&fl_versions);
    let sample_rates: Vec<Option<u32>> = peers.iter().map(|(_, _, m)| m.sample_rate).collect();

    let items = collect_items(peers, aliases);
    let groups = match_items(&items);
    let mut rows: Vec<(bool, CompatRow)> = groups
        .iter()
        .filter_map(|group| {
            let first = group.first()?;
            Some((first.is_native, build_row(group, peers, fl_versions_match)?))
        })
        .collect();
    rows.sort_by_cached_key(|(native, row)| {
        (
            row.name.to_lowercase(),
            row.vendor.clone(),
            !*native,
            row.name.clone(),
        )
    });

    let mut report = CompatReport {
        peers: peers
            .iter()
            .map(|(id, name, _)| (*id, Text::<32>::clean(name).to_string()))
            .collect(),
        native_ready_percent: ready_percent(&rows, true),
        third_party_ready_percent: ready_percent(&rows, false),
        fl_versions_match,
        sample_rates_match: all_same(&sample_rates),
        ..CompatReport::default()
    };
    report.alerts = build_alerts(&report, peers, &fl_versions, &rows);
    report.rows = rows.into_iter().map(|(_, row)| row).collect();
    report
}

/// `None` when there is nobody to compare with, or when the known values agree but one is missing.
fn all_same<T: PartialEq>(values: &[Option<T>]) -> Option<bool> {
    if values.len() < 2 {
        return None;
    }
    let mut known = values.iter().flatten();
    let first = known.next()?;
    if known.any(|v| v != first) {
        Some(false)
    } else {
        values.iter().all(Option::is_some).then_some(true)
    }
}

/// Rounded down, so 100 really means everything.
fn ready_percent(rows: &[(bool, CompatRow)], native: bool) -> u8 {
    let relevant = || rows.iter().filter(|(n, _)| *n == native);
    let total = relevant().count();
    let ready = relevant().filter(|(_, r)| !r.status.is_missing()).count();
    ready
        .saturating_mul(100)
        .checked_div(total)
        .and_then(|percent| u8::try_from(percent).ok())
        .unwrap_or(100)
}

fn collect_items<'a>(
    peers: &[(PeerId, String, &'a SetupManifest)],
    aliases: &[AliasRule],
) -> Vec<Item<'a>> {
    let aliases: BTreeMap<String, String> = aliases
        .iter()
        .map(|rule| (normalise(&rule.from), normalise(&rule.to)))
        .collect();
    let resolve = |mut name: String| {
        // Rules can form a chain or even a circle, hence the limit.
        for _ in 0..MAX_ALIAS_STEPS {
            match aliases.get(&name) {
                Some(next) if *next != name => name.clone_from(next),
                _ => break,
            }
        }
        name
    };
    let mut items = Vec::new();
    for (peer, (_, _, manifest)) in peers.iter().enumerate() {
        let start = items.len();
        items.extend(manifest.plugins.iter().map(|plugin| Item {
            peer,
            plugin,
            is_native: plugin.format == PluginFormat::Native,
            name: resolve(normalise(&plugin.name)),
            vendor: plugin.vendor.as_deref().and_then(vendor_key),
        }));
        // The order of a remote list must not influence the result.
        if let Some(own) = items.get_mut(start..) {
            own.sort_by(|a, b| {
                let key = |i: &Item<'a>| (i.plugin.format, &i.plugin.name, &i.plugin.version);
                key(a)
                    .cmp(&key(b))
                    .then_with(|| a.plugin.vendor.cmp(&b.plugin.vendor))
                    .then_with(|| a.plugin.class_id.cmp(&b.plugin.class_id))
            });
        }
    }
    items
}

/// Sorts the items into groups, one group per plugin.
fn match_items<'i, 'a>(items: &'i [Item<'a>]) -> Vec<Vec<&'i Item<'a>>> {
    let mut groups = Groups::new(items.len());

    let mut by_class: BTreeMap<_, Vec<usize>> = BTreeMap::new();
    let mut by_vendor: BTreeMap<_, Vec<usize>> = BTreeMap::new();
    let mut by_name: BTreeMap<_, Vec<usize>> = BTreeMap::new();
    for (index, item) in items.iter().enumerate() {
        if let Some(id) = &item.plugin.class_id {
            let key = (item.is_native, id.to_ascii_lowercase());
            by_class.entry(key).or_default().push(index);
        }
        if let Some(vendor) = &item.vendor {
            let key = (item.is_native, vendor.as_str(), item.name.as_str());
            by_vendor.entry(key).or_default().push(index);
        }
        let key = (item.is_native, item.name.as_str());
        by_name.entry(key).or_default().push(index);
    }
    for same in by_class.values().chain(by_vendor.values()) {
        groups.join_all(same);
    }
    for same_name in by_name.values() {
        join_by_name(&mut groups, items, same_name);
    }

    let mut result: BTreeMap<usize, Vec<&Item<'_>>> = BTreeMap::new();
    for (index, item) in items.iter().enumerate() {
        result.entry(groups.leader(index)).or_default().push(item);
    }
    result.into_values().collect()
}

/// Joins items that share a name although their vendors differ or are unknown.
///
/// Vendor texts are unreliable, so different spellings are normally the same product. But if
/// one person owns two products with this name from two vendors ("Compressor" by A and by B),
/// they really are different and stay apart. Items without a vendor then join the first one.
fn join_by_name(groups: &mut Groups, items: &[Item<'_>], same_name: &[usize]) {
    let known: Vec<(usize, &Item<'_>)> = same_name
        .iter()
        .filter_map(|index| Some((*index, items.get(*index)?)))
        .filter(|(_, item)| item.vendor.is_some())
        .collect();
    let mut leader_of_peer: BTreeMap<usize, usize> = BTreeMap::new();
    let ambiguous = known.iter().any(|(index, item)| {
        let leader = groups.leader(*index);
        *leader_of_peer.entry(item.peer).or_insert(leader) != leader
    });
    if !ambiguous {
        groups.join_all(same_name);
        return;
    }
    let first = known.iter().min_by_key(|(_, item)| &item.vendor);
    if let Some((first, _)) = first {
        for index in same_name {
            if items.get(*index).is_some_and(|i| i.vendor.is_none()) {
                groups.join(*first, *index);
            }
        }
    }
}

fn build_row(
    group: &[&Item<'_>],
    peers: &[(PeerId, String, &SetupManifest)],
    fl_versions_match: Option<bool>,
) -> Option<CompatRow> {
    // Items are ordered by peer, so the local user's spelling is preferred.
    let first = group.first()?;
    let cells: Vec<PeerCell> = peers
        .iter()
        .enumerate()
        .map(|(index, (peer, _, _))| {
            let installed: BTreeSet<(PluginFormat, Option<String>)> = group
                .iter()
                .filter(|item| item.peer == index)
                .map(|item| {
                    let version = item.plugin.version.as_ref().map(ToString::to_string);
                    (item.plugin.format, version)
                })
                .collect();
            PeerCell {
                peer: *peer,
                installed: installed.into_iter().collect(),
            }
        })
        .collect();
    let kinds = group.iter().map(|item| item.plugin.kind);
    Some(CompatRow {
        name: first.plugin.name.to_string(),
        vendor: group
            .iter()
            .find_map(|item| item.plugin.vendor.as_ref().map(ToString::to_string)),
        kind: kinds
            .into_iter()
            .find(|kind| *kind != PluginKind::Unknown)
            .unwrap_or(PluginKind::Unknown),
        status: classify(&cells, fl_versions_match),
        cells,
    })
}

fn classify(cells: &[PeerCell], fl_versions_match: Option<bool>) -> MatchStatus {
    if cells.first().is_some_and(|c| c.installed.is_empty()) {
        return MatchStatus::MissingLocally;
    }
    if cells.iter().any(|c| c.installed.is_empty()) {
        return MatchStatus::MissingOnPeers;
    }
    let formats = [
        PluginFormat::Native,
        PluginFormat::Vst3,
        PluginFormat::Vst2,
        PluginFormat::Clap,
    ];
    formats
        .into_iter()
        .filter_map(|format| {
            // Stops with `None` as soon as one person does not have this format.
            let versions: Option<Vec<Option<&str>>> =
                cells.iter().map(|c| newest(c, format)).collect();
            Some(compare_versions(&versions?, format, fl_versions_match))
        })
        .min_by_key(|status| match status {
            MatchStatus::ExactMatch => 0,
            MatchStatus::NativeVersionSkew => 1,
            MatchStatus::MinorVersionMismatch => 2,
            MatchStatus::MajorVersionMismatch => 3,
            _ => 4,
        })
        .unwrap_or(MatchStatus::FormatMismatch)
}

/// Outer `None`: does not have the format. Inner `None`: version unknown.
fn newest(cell: &PeerCell, format: PluginFormat) -> Option<Option<&str>> {
    cell.installed
        .iter()
        .filter(|(f, _)| *f == format)
        .map(|(_, version)| version.as_deref())
        .max_by_key(|version| version.and_then(Version::parse))
}

fn compare_versions(
    versions: &[Option<&str>],
    format: PluginFormat,
    fl_versions_match: Option<bool>,
) -> MatchStatus {
    let Some(known) = versions.iter().copied().collect::<Option<Vec<&str>>>() else {
        return MatchStatus::UnknownMetadata;
    };
    let Some((first, others)) = known.split_first() else {
        return MatchStatus::UnknownMetadata;
    };
    if others.iter().all(|v| v == first) {
        return MatchStatus::ExactMatch;
    }
    let parsed: Option<Vec<Version>> = known.iter().map(|v| Version::parse(v)).collect();
    let Some(parsed) = parsed else {
        return MatchStatus::UnknownMetadata;
    };
    // Comparing the oldest with the newest gives the largest difference.
    let (Some(oldest), Some(newest)) = (parsed.iter().min(), parsed.iter().max()) else {
        return MatchStatus::UnknownMetadata;
    };
    match oldest.difference(newest) {
        Difference::Same => MatchStatus::ExactMatch,
        _ if format == PluginFormat::Native && fl_versions_match != Some(true) => {
            MatchStatus::NativeVersionSkew
        }
        Difference::Minor => MatchStatus::MinorVersionMismatch,
        Difference::Major => MatchStatus::MajorVersionMismatch,
    }
}

/// `1 plugin`, `2 plugins`
fn plugins(count: usize) -> String {
    let s = if count == 1 { "" } else { "s" };
    format!("{count} plugin{s}")
}

/// `A, B and 3 more`
fn some_names(names: &[&str]) -> String {
    let shown = names.get(..NAMES_IN_ALERT).unwrap_or(names).join(", ");
    match names.len().saturating_sub(NAMES_IN_ALERT) {
        0 => shown,
        more => format!("{shown} and {more} more"),
    }
}

fn build_alerts(
    report: &CompatReport,
    peers: &[(PeerId, String, &SetupManifest)],
    fl_versions: &[Option<Version>],
    rows: &[(bool, CompatRow)],
) -> Vec<CompatAlert> {
    let mut alerts = Vec::new();
    let mut add = |severity, message: String| alerts.push(CompatAlert { severity, message });
    // "You have" but "Alex has".
    let has = |index: usize| match (index, report.peers.get(index)) {
        (0, _) => "You have".to_owned(),
        (_, Some((_, name))) if !name.is_empty() => format!("{name} has"),
        _ => "Somebody has".to_owned(),
    };
    let on_pc_of = |index: usize| match (index, report.peers.get(index)) {
        (0, _) => "on your PC".to_owned(),
        (_, Some((_, name))) if !name.is_empty() => format!("on the PC of {name}"),
        _ => "on somebody's PC".to_owned(),
    };

    for (index, (_, _, manifest)) in peers.iter().enumerate() {
        if manifest.fl_installs.is_empty() {
            let place = on_pc_of(index);
            add(
                Severity::Problem,
                format!("FL Studio was not found {place}."),
            );
        }
    }
    fl_version_alerts(peers, fl_versions, &has, &mut add);

    if report.sample_rates_match == Some(false) {
        let rates: Vec<String> = peers
            .iter()
            .enumerate()
            .filter_map(|(i, (_, _, m))| Some(format!("{} {} Hz", has(i), m.sample_rate?)))
            .collect();
        add(
            Severity::Warning,
            format!(
                "The sample rates differ: {}. Plugins can sound different, so agree on one rate.",
                rates.join(", ")
            ),
        );
    }
    for (index, (_, _, manifest)) in peers.iter().enumerate() {
        if !manifest.midi_ports_ready {
            add(
                Severity::Warning,
                format!(
                    "The MIDI ports for MixerLink are not ready {}. Live sync will not work there.",
                    on_pc_of(index)
                ),
            );
        }
    }
    missing_alerts(peers.len(), rows, &has, &mut add);

    let count = |status| rows.iter().filter(|(_, r)| r.status == status).count();
    for (status, severity, text) in [
        (
            MatchStatus::FormatMismatch,
            Severity::Warning,
            "installed in different formats, such as VST2 and VST3. FL Studio may not find them when a project is opened.",
        ),
        (
            MatchStatus::MajorVersionMismatch,
            Severity::Warning,
            "installed in very different versions. Presets and sound may not carry over.",
        ),
        (
            MatchStatus::MinorVersionMismatch,
            Severity::Info,
            "installed in slightly different versions.",
        ),
        (
            MatchStatus::UnknownMetadata,
            Severity::Info,
            "installed everywhere, but the version could not be read. Compare by hand if they matter.",
        ),
    ] {
        let count = count(status);
        if count > 0 && peers.len() > 1 {
            let verb = if count == 1 { "is" } else { "are" };
            add(severity, format!("{} {verb} {text}", plugins(count)));
        }
    }
    if peers.len() == 1 {
        add(
            Severity::Info,
            "Nobody else is here yet, so there is nothing to compare with.".to_owned(),
        );
    }
    // Most serious first; the order within one level stays as written above.
    alerts.sort_by_key(|alert| std::cmp::Reverse(alert.severity));
    alerts
}

/// Tells everybody with an older FL Studio than the newest one in the room.
fn fl_version_alerts(
    peers: &[(PeerId, String, &SetupManifest)],
    versions: &[Option<Version>],
    has: &impl Fn(usize) -> String,
    add: &mut impl FnMut(Severity, String),
) {
    let known = || {
        versions
            .iter()
            .enumerate()
            .filter_map(|(i, v)| Some((i, v.as_ref()?)))
    };
    // On a tie the first person counts, which prefers "You".
    let Some((newest_peer, newest)) = known().rev().max_by_key(|(_, v)| *v) else {
        return;
    };
    let exact = |index: usize, version: &Version| {
        let installs = peers.get(index).map(|(_, _, m)| m.fl_installs.iter());
        installs
            .into_iter()
            .flatten()
            .find(|i| Version::parse(&i.version).as_ref() == Some(version))
            .map_or_else(String::new, |i| i.version.to_string())
    };
    for (index, version) in known() {
        let severity = match version.difference(newest) {
            Difference::Same => continue,
            Difference::Minor => Severity::Warning,
            Difference::Major => Severity::Problem,
        };
        let they = if index == 0 { "You" } else { "They" };
        add(
            severity,
            format!(
                "{} FL Studio {}, but {} the newer {}. {they} may not be able to open projects saved there.",
                has(index),
                exact(index, version),
                lower_you(&has(newest_peer)),
                exact(newest_peer, newest),
            ),
        );
    }
}

/// "You have" in the middle of a sentence.
fn lower_you(text: &str) -> String {
    match text.strip_prefix("You ") {
        Some(rest) => format!("you {rest}"),
        None => text.to_owned(),
    }
}

fn missing_alerts(
    peer_count: usize,
    rows: &[(bool, CompatRow)],
    has: &impl Fn(usize) -> String,
    add: &mut impl FnMut(Severity, String),
) {
    for index in 0..peer_count {
        for (native, what) in [(false, ""), (true, " that come with FL Studio")] {
            let names: Vec<&str> = rows
                .iter()
                .filter(|(n, row)| {
                    *n == native && row.cells.get(index).is_some_and(|c| c.installed.is_empty())
                })
                .map(|(_, row)| row.name.as_str())
                .collect();
            if !names.is_empty() {
                add(
                    Severity::Warning,
                    format!(
                        "{} {} missing{what}: {}.",
                        has(index),
                        plugins(names.len()),
                        some_names(&names)
                    ),
                );
            }
        }
    }
}
