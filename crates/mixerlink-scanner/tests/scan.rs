#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! Scans a made-up PC inside a temporary folder.
#![cfg(windows)]
mod common;

use common::FakePe;
use mixerlink_proto::codec::Validate;
use mixerlink_proto::manifest::{PluginEntry, PluginFormat, PluginKind};
use mixerlink_scanner::redact::Redactor;
use mixerlink_scanner::{ScanOptions, ScanResult, ScanRoots, scan};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

fn write(path: PathBuf, data: impl AsRef<[u8]>) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, data).unwrap();
}

fn fake_fl(folder: &Path, version: [u16; 4]) {
    let fl = FakePe {
        version: Some(version),
        ..FakePe::default()
    };
    write(folder.join("FL64.exe"), fl.build());
    let native = folder.join(r"Plugins\Fruity");
    let plain = FakePe::default().build();
    write(native.join(r"Generators\3x Osc\3x Osc_x64.dll"), &plain);
    let own = FakePe::plugin([2, 1, 40, 4394], "Image-Line").build();
    write(
        native.join(r"Effects\Fruity Limiter\Fruity Limiter_x64.dll"),
        own,
    );
    std::fs::create_dir_all(native.join(r"Effects\Leftover")).unwrap();
}

fn options(root: &Path, redactor: Redactor) -> ScanOptions {
    ScanOptions {
        extra_dirs: Vec::new(),
        fl_user_data: None,
        roots: ScanRoots {
            fl_programs: vec![
                root.join(r"IL\FL Studio 21\FL64.exe"),
                root.join(r"IL\My FL\FL64.exe"),
                root.join(r"IL\My FL\..\My FL\FL64.exe"),
                root.join(r"IL\missing\FL64.exe"),
            ],
            fl_user_data: vec![root.join("missing"), root.join("FL data")],
            plugin_dirs: vec![root.join("VST"), root.join(r"VST\Sub"), root.join("nope")],
            os: "Windows 11 (26100)".into(),
            arch: "x86_64".into(),
            redactor,
        },
    }
}

fn run(options: &ScanOptions) -> ScanResult {
    scan(options, &AtomicBool::new(false))
}

fn find<'a>(result: &'a ScanResult, name: &str) -> &'a PluginEntry {
    let found: Vec<_> = result
        .manifest
        .plugins
        .iter()
        .filter(|p| p.name.as_str() == name)
        .collect();
    assert_eq!(found.len(), 1, "{name}: {:#?}", result.manifest.plugins);
    found[0]
}

#[test]
fn finds_every_kind_of_plugin() {
    let temp = tempfile::tempdir().unwrap();
    // The real path, because the database is matched by path.
    let root = PathBuf::from(
        temp.path()
            .canonicalize()
            .unwrap()
            .to_string_lossy()
            .replace(r"\\?\", ""),
    );
    fake_fl(&root.join(r"IL\FL Studio 21"), [21, 2, 3, 4004]);
    fake_fl(&root.join(r"IL\My FL"), [24, 1, 2, 4394]);
    let vst = root.join("VST");
    let plugin = FakePe::plugin([1, 36, 8, 0], "Vendor Inc").build();
    write(vst.join("Known_x64.dll"), &plugin);
    write(vst.join(r"Sub\Plain Synth (x64).dll"), &plugin);
    write(vst.join("helper.dll"), FakePe::default().build());
    write(vst.join("notes.dll"), "just text");
    write(vst.join("Single.vst3"), &plugin);
    write(vst.join("Broken.vst3"), "just text");
    write(vst.join("Thing.clap"), &plugin);
    let bundle = vst.join("Bundle.vst3");
    write(bundle.join(r"Contents\x86_64-win\Bundle.vst3"), &plugin);
    // Must not be listed as a plugin of its own.
    write(bundle.join(r"Contents\x86_64-win\inner.dll"), &plugin);
    write(
        bundle.join(r"Contents\Resources\moduleinfo.json"),
        include_bytes!("../../../tests/fixtures/moduleinfo_relaxed.json"),
    );
    std::fs::create_dir_all(vst.join(r"MacOnly.vst3\Contents\MacOS")).unwrap();
    let nfo = format!(
        "ps_file_name_0=Known Synth\nps_file_vendorname_0=Known Vendor\n\
         ps_file_filename_0={}\nps_file_guid_0={{AAAAAAAA-0000-0000-0000-000000000001}}\n",
        vst.join("Known_x64.dll")
            .display()
            .to_string()
            .to_uppercase()
    );
    write(
        root.join(r"FL data\Presets\Plugin database\Installed\Generators\VST\Known.nfo"),
        nfo,
    );

    let mut options = options(&root, Redactor::default());
    options.extra_dirs = vec![PathBuf::from(r"\\evil\share"), root.join("gone")];
    let result = run(&options);
    let m = &result.manifest;
    assert!(m.validate().is_ok() && !result.cancelled);

    let installs: Vec<_> = m
        .fl_installs
        .iter()
        .map(|i| (&*i.product, &*i.version))
        .collect();
    assert_eq!(
        installs,
        [
            ("FL Studio 2024", "24.1.2.4394"),
            ("FL Studio 21", "21.2.3.4004")
        ]
    );
    let osc = find(&result, "3x Osc");
    assert_eq!(
        (osc.format, osc.kind),
        (PluginFormat::Native, PluginKind::Generator)
    );
    assert_eq!(osc.version.as_deref(), Some("24.1.2.4394"));
    assert_eq!(
        find(&result, "Fruity Limiter").version.as_deref(),
        Some("2.1.40.4394")
    );

    let known = find(&result, "Known Synth");
    assert_eq!(
        (known.format, known.kind),
        (PluginFormat::Vst2, PluginKind::Generator)
    );
    assert_eq!(known.vendor.as_deref(), Some("Known Vendor"));
    assert_eq!(known.version.as_deref(), Some("1.36.8.0"));
    assert_eq!(
        known.class_id.as_deref(),
        Some("AAAAAAAA000000000000000000000001")
    );
    assert_eq!(known.is_64_bit, Some(true));

    assert_eq!(
        find(&result, "Plain Synth").vendor.as_deref(),
        Some("Vendor Inc")
    );
    assert_eq!(find(&result, "Single").format, PluginFormat::Vst3);
    assert_eq!(find(&result, "Thing").format, PluginFormat::Clap);
    let synth = find(&result, "Test, Synth // not a comment ,]");
    assert_eq!(synth.version.as_deref(), Some("1.4.2"));
    assert!(
        synth
            .location
            .as_deref()
            .unwrap()
            .ends_with(r"\Bundle.vst3")
    );
    find(&result, "Test Effect");
    assert_eq!(m.plugins.len(), 8, "{:#?}", m.plugins);

    let warnings = result.warnings.join("\n");
    for expected in [
        "not on this PC",
        "Folder not found",
        "Broken.vst3",
        "MacOnly.vst3",
    ] {
        assert!(warnings.contains(expected), "{expected} not in {warnings}");
    }
    // Same PC, same answer.
    assert_eq!(run(&options), result);
}

#[test]
fn the_user_name_is_nowhere_in_the_result() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("Zorblax");
    fake_fl(&root.join(r"IL\My FL"), [24, 1, 2, 4394]);
    let vst = root.join("VST");
    let mut plugin = FakePe::plugin([1, 0, 0, 1], "zorblax productions");
    plugin.strings.push(("ProductName", "ZORBLAX".into()));
    let plugin = plugin.build();
    write(vst.join(r"zorblax's stuff\Zorblax Synth_x64.dll"), &plugin);
    write(vst.join("STUDIO-PC bass.dll"), &plugin);
    write(vst.join("by_zorblax.vst3"), &plugin);
    write(vst.join("zorblax broken.clap"), "text");
    write(vst.join(r"B.vst3\Contents\x86_64-win\B.vst3"), &plugin);
    write(
        vst.join(r"B.vst3\Contents\moduleinfo.json"),
        r#"{"Classes":[{"Category":"Audio Module Class","Name":"Verb by Zorblax","Vendor":"ZORBLAX","Version":"1 zorblax"}]}"#,
    );
    let redactor = Redactor::default()
        .with_user_name("Zorblax")
        .with_computer_name("studio-pc");
    let mut options = options(&root, redactor);
    options.extra_dirs = vec![root.join("missing zorblax folder")];
    let result = run(&options);
    assert_eq!(result.manifest.plugins.len(), 6);
    assert_eq!(result.warnings.len(), 2, "{:?}", result.warnings);
    let everything = format!("{result:?}").to_lowercase();
    assert!(!everything.contains("zorblax"), "{everything}");
    assert!(!everything.contains("studio-pc"), "{everything}");
}

#[test]
fn an_empty_pc_and_a_cancelled_scan_are_fine() {
    let temp = tempfile::tempdir().unwrap();
    let result = run(&options(temp.path(), Redactor::default()));
    assert!(result.manifest.plugins.is_empty());
    assert_eq!(result.warnings, ["FL Studio was not found on this PC."]);

    fake_fl(&temp.path().join(r"IL\My FL"), [24, 1, 2, 4394]);
    let options = options(temp.path(), Redactor::default());
    let stopped = scan(&options, &AtomicBool::new(true));
    assert!(stopped.cancelled && stopped.manifest.plugins.is_empty());
}
