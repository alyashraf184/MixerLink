#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use mixerlink_proto::compat::{AliasRule, CompatReport, MatchStatus, Severity};
use mixerlink_proto::manifest::{FlInstall, PluginEntry, PluginFormat, PluginKind, SetupManifest};
use mixerlink_proto::{List, PeerId, Text};
use mixerlink_scanner::{compare, to_json, to_markdown};
use proptest::prelude::*;

use PluginFormat::{Clap, Native, Vst2, Vst3};

fn plugin(name: &str, vendor: &str, version: &str, format: PluginFormat) -> PluginEntry {
    let optional = |t: &str| (!t.is_empty()).then(|| t.to_owned());
    PluginEntry {
        name: Text::clean(name),
        vendor: optional(vendor).map(|t| Text::clean(&t)),
        version: optional(version).map(|t| Text::clean(&t)),
        format,
        kind: PluginKind::Unknown,
        class_id: None,
        is_64_bit: Some(true),
        location: None,
    }
}

fn with_class(mut p: PluginEntry, id: &str) -> PluginEntry {
    p.class_id = Some(Text::clean(id));
    p
}

fn setup(fl: &str, plugins: Vec<PluginEntry>) -> SetupManifest {
    let install = FlInstall {
        product: Text::clean("FL Studio"),
        version: Text::clean(fl),
    };
    SetupManifest {
        fl_installs: List::truncated(vec![install]),
        sample_rate: Some(44_100),
        midi_ports_ready: true,
        plugins: List::truncated(plugins),
        ..SetupManifest::default()
    }
}

fn report(setups: &[SetupManifest], aliases: &[AliasRule]) -> CompatReport {
    let names = ["Me", "Alex", "Sam", "Kim"];
    let peers: Vec<_> = setups
        .iter()
        .zip(names)
        .zip(0u8..)
        .map(|((m, name), i)| (PeerId([i; 16]), name.to_owned(), m))
        .collect();
    compare(&peers, aliases)
}

/// Compares one list of plugins per person; everybody has the same FL Studio.
fn statuses(plugins: &[Vec<PluginEntry>]) -> Vec<(String, MatchStatus)> {
    let setups: Vec<_> = plugins.iter().map(|p| setup("24.1", p.clone())).collect();
    let rows = report(&setups, &[]).rows;
    rows.into_iter().map(|r| (r.name, r.status)).collect()
}

fn status(plugins: &[Vec<PluginEntry>]) -> MatchStatus {
    let all = statuses(plugins);
    assert_eq!(all.len(), 1, "{all:?}");
    all[0].1
}

#[test]
fn each_status_and_its_precedence() {
    let p = |version, format| plugin("Serum", "Xfer", version, format);
    let cases = [
        (
            vec![vec![p("1.3", Vst3)], vec![p("1.3.0", Vst3)]],
            MatchStatus::ExactMatch,
        ),
        (
            vec![vec![p("1.36.1", Vst3)], vec![p("1.36.8", Vst3)]],
            MatchStatus::MinorVersionMismatch,
        ),
        (
            vec![vec![p("1.3", Vst3)], vec![p("2.0", Vst3)]],
            MatchStatus::MajorVersionMismatch,
        ),
        (
            vec![vec![p("1.3", Vst2)], vec![p("1.3", Vst3)]],
            MatchStatus::FormatMismatch,
        ),
        (
            vec![vec![p("1.3", Vst3)], vec![]],
            MatchStatus::MissingOnPeers,
        ),
        (
            vec![vec![], vec![p("1.3", Vst3)]],
            MatchStatus::MissingLocally,
        ),
        (
            vec![vec![p("1.3", Vst3)], vec![p("", Vst3)]],
            MatchStatus::UnknownMetadata,
        ),
        // Missing for me beats missing for others.
        (
            vec![vec![], vec![p("1", Vst3)], vec![]],
            MatchStatus::MissingLocally,
        ),
        // Missing for one person beats a version difference between the others.
        (
            vec![vec![p("1", Vst3)], vec![p("2", Vst3)], vec![]],
            MatchStatus::MissingOnPeers,
        ),
        // One shared format is enough.
        (
            vec![vec![p("1.3", Vst2), p("1.3", Vst3)], vec![p("1.3", Vst3)]],
            MatchStatus::ExactMatch,
        ),
        // The best shared format counts.
        (
            vec![
                vec![p("1", Vst2), p("2", Vst3)],
                vec![p("3", Vst2), p("2", Vst3)],
            ],
            MatchStatus::ExactMatch,
        ),
        // Pairs share a format, but there is none for all three.
        (
            vec![
                vec![p("1", Vst2), p("1", Vst3)],
                vec![p("1", Vst3), p("1", Clap)],
                vec![p("1", Clap)],
            ],
            MatchStatus::FormatMismatch,
        ),
        // Two builds of one format: the newest counts.
        (
            vec![vec![p("1.0", Vst2), p("1.3", Vst2)], vec![p("1.3", Vst2)]],
            MatchStatus::ExactMatch,
        ),
        // Only one person: nothing to complain about.
        (vec![vec![p("1.3", Vst3)]], MatchStatus::ExactMatch),
    ];
    for (setups, expected) in cases {
        assert_eq!(status(&setups), expected, "{setups:#?}");
    }
}

#[test]
fn native_plugins_follow_fl_studio() {
    let native = |v| vec![plugin("Sytrus", "Image-Line", v, Native)];
    let skew = report(
        &[setup("24.1", native("2.1")), setup("21.2", native("2.0"))],
        &[],
    );
    assert_eq!(skew.rows[0].status, MatchStatus::NativeVersionSkew);
    assert_eq!(skew.native_ready_percent, 100);
    // Same FL Studio, so FL Studio cannot be the reason.
    let same = report(
        &[setup("24.1", native("2.1")), setup("24.1", native("2.0"))],
        &[],
    );
    assert_eq!(same.rows[0].status, MatchStatus::MinorVersionMismatch);
    // The VST version of a native plugin is a different thing.
    let vst = vec![plugin("Sytrus", "Image-Line", "2.1", Vst2)];
    assert_eq!(statuses(&[native("2.1"), vst]).len(), 2);
}

#[test]
fn matching_by_class_id_vendor_and_name() {
    let id = "0123456789ABCDEF0123456789ABCDEF";
    // Different names, same class id.
    let renamed = [
        vec![with_class(plugin("OldName", "A", "1", Vst3), id)],
        vec![with_class(
            plugin("NewName", "B", "1", Vst3),
            &id.to_lowercase(),
        )],
    ];
    assert_eq!(status(&renamed), MatchStatus::ExactMatch);
    // Same product, vendor spelled differently or missing.
    let spelled = [
        vec![
            plugin("Serum_x64", "XFER / help", "1", Vst3),
            plugin("Serum", "", "1", Vst2),
        ],
        vec![plugin("SERUM (x64)", "Xfer Records", "1", Vst3)],
        vec![plugin("Serum", "Somebody", "1", Vst3)],
    ];
    assert_eq!(status(&spelled), MatchStatus::ExactMatch);
    // One person owns two plugins with the same name from two vendors.
    let two = [
        vec![
            plugin("Compressor", "Aaa", "1", Vst3),
            plugin("Compressor", "Bbb", "1", Vst3),
        ],
        vec![plugin("Compressor", "Bbb", "1", Vst3)],
    ];
    let expected = [MatchStatus::MissingOnPeers, MatchStatus::ExactMatch];
    let found: Vec<_> = statuses(&two).into_iter().map(|(_, s)| s).collect();
    assert_eq!(found, expected);
}

#[test]
fn alias_rules_join_plugins_and_survive_circles() {
    let rule = |from, to| AliasRule {
        from: Text::clean(from),
        to: Text::clean(to),
    };
    let setups = [
        setup("24.1", vec![plugin("ProQ3", "", "3", Vst3)]),
        setup(
            "24.1",
            vec![plugin("FabFilter Pro-Q 3 (x64)", "FabFilter", "3", Vst3)],
        ),
    ];
    let chain = [rule("proq3", "PQ3"), rule("PQ3", "FabFilter Pro-Q 3")];
    let joined = report(&setups, &chain);
    assert_eq!(joined.rows.len(), 1);
    assert_eq!(joined.rows[0].name, "ProQ3");
    assert_eq!(joined.rows[0].vendor.as_deref(), Some("FabFilter"));
    let circle = [rule("ProQ3", "PQ3"), rule("PQ3", "ProQ3"), rule("a", "a")];
    assert_eq!(report(&setups, &circle).rows.len(), 2);
}

#[test]
fn one_or_no_person_is_fine() {
    let alone = report(&[setup("24.1", vec![plugin("A", "", "1", Vst3)])], &[]);
    assert_eq!(alone.fl_versions_match, None);
    assert_eq!(alone.sample_rates_match, None);
    assert_eq!(alone.alerts.len(), 1);
    assert_eq!(alone.third_party_ready_percent, 100);
    assert!(compare(&[], &[]).rows.is_empty());
}

fn hostile_setups() -> [SetupManifest; 3] {
    let mut others = vec![
        plugin("Serum", "Xfer Records", "1.36.8", Vst3),
        plugin("Kick 2", "Sonic Academy", "2", Vst2),
        plugin(
            "Evil | <img src=x> [click](http://evil.example)",
            "a\\|`b`",
            "1",
            Vst3,
        ),
        plugin("Sytrus", "Image-Line", "2.0", Native),
    ];
    others.extend((0..7).map(|i| plugin(&format!("Extra {i}"), "", "", Clap)));
    let mut alex = setup("21.2.3.4004", others);
    alex.sample_rate = Some(48_000);
    alex.midi_ports_ready = false;
    let me = vec![
        plugin("Serum", "Xfer Records", "1.36.1", Vst3),
        plugin("Kick 2", "Sonic Academy", "2", Vst3),
        plugin("Only Mine", "", "1", Vst3),
        plugin("Sytrus", "Image-Line", "2.1", Native),
    ];
    let mut sam = setup("24.1.2.4394", me.clone());
    sam.fl_installs = List::default();
    [setup("24.1.2.4394", me), alex, sam]
}

#[test]
fn markdown_report() {
    let report = report(&hostile_setups(), &[]);
    let markdown = to_markdown(&report);
    // Every table line must have the same number of real columns.
    let columns = |line: &str| {
        line.replace("\\\\", "")
            .replace("\\|", "")
            .matches('|')
            .count()
    };
    let table: Vec<_> = markdown.lines().filter(|l| l.starts_with('|')).collect();
    assert!(table.iter().all(|l| columns(l) == 7), "{markdown}");
    assert!(!markdown.contains("<img") && !markdown.contains("](") && !markdown.contains("http:"));
    insta::assert_snapshot!(markdown);

    let json: CompatReport = serde_json::from_str(&to_json(&report).unwrap()).unwrap();
    assert_eq!(json, report);
    assert_eq!(report.sample_rates_match, Some(false));
    assert_eq!(report.fl_versions_match, Some(false));
    assert_eq!(report.alerts[0].severity, Severity::Problem);
}

fn any_plugin() -> impl Strategy<Value = PluginEntry> {
    let name = prop::sample::select(vec!["A", "a_x64", "B", "B VST3", "C", "|<b>\n"]);
    let vendor = prop::sample::select(vec!["", "V", "W corp"]);
    let version = prop::sample::select(vec!["", "1", "1.2", "2", "x"]);
    let format = prop::sample::select(vec![Native, Vst2, Vst3, Clap]);
    let class = prop::sample::select(vec!["", "11", "22"]);
    (name, vendor, version, format, class).prop_map(|(n, v, ver, f, id)| {
        let p = plugin(n, v, ver, f);
        if id.is_empty() { p } else { with_class(p, id) }
    })
}

proptest! {
    #[test]
    fn every_plugin_shows_up_and_order_does_not_matter(
        lists in prop::collection::vec(prop::collection::vec(any_plugin(), 0..10), 1..5)
    ) {
        let setups: Vec<_> = lists.iter().map(|l| setup("24", l.clone())).collect();
        let first = report(&setups, &[]);
        let reversed: Vec<_> = lists
            .iter()
            .map(|l| setup("24", l.iter().rev().cloned().collect()))
            .collect();
        prop_assert_eq!(&first, &report(&reversed, &[]));

        for (index, list) in lists.iter().enumerate() {
            let shown: std::collections::BTreeSet<_> =
                first.rows.iter().flat_map(|r| r.cells[index].installed.clone()).collect();
            let expected: std::collections::BTreeSet<_> =
                list.iter().map(|p| (p.format, p.version.as_ref().map(ToString::to_string))).collect();
            prop_assert_eq!(shown, expected);
        }
        for row in &first.rows {
            prop_assert_eq!(row.cells.len(), lists.len());
            prop_assert!(row.cells.iter().any(|c| !c.installed.is_empty()));
            let missing_here = row.cells[0].installed.is_empty();
            prop_assert_eq!(row.status == MatchStatus::MissingLocally, missing_here);
        }
        let _ = to_markdown(&first);
    }
}
