use crate::common::{Pc, QUIET, VOLUME, float};
use mixerlink_app::api::{AppCommand, Backend, HealthId, HealthState, Phase, ReportFormat};
use mixerlink_app::{Engine, EngineOptions, NoMidiPorts};
use mixerlink_proto::Text;
use mixerlink_proto::compat::AliasRule;
use mixerlink_proto::control::Role;
use mixerlink_store::DataDirs;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

fn health(pc: &Pc, id: HealthId) -> HealthState {
    let s = pc.now();
    s.health.iter().find(|h| h.id == id).unwrap().state
}

#[test]
fn the_script_is_installed_and_removed() {
    let pc = Pc::new("Hana");
    pc.wait("the checks", |_| {
        health(&pc, HealthId::FlScript) == HealthState::Failed
    });
    pc.send(AppCommand::InstallScript);
    pc.wait_notice("script was installed. Restart");
    pc.wait("the checks", |_| {
        health(&pc, HealthId::FlScript) == HealthState::Ok
    });
    let script = pc.path(r"FL Studio\Settings\Hardware\MixerLink\device_MixerLink.py");
    assert!(script.is_file());
    pc.send(AppCommand::UninstallScript);
    pc.wait_notice("script was removed");
    assert!(!script.exists());

    assert_eq!(health(&pc, HealthId::MidiPorts), HealthState::Ok);
    assert_eq!(health(&pc, HealthId::ScriptLink), HealthState::Ok);
    pc.fl.set_ports_exist(false);
    pc.wait("missing ports", |_| {
        health(&pc, HealthId::MidiPorts) == HealthState::Failed
    });
}

#[test]
fn setups_are_compared_with_everybody() {
    let host = Pc::with_config("Hana", |c| c.sample_rate = Some(44_100));
    let a = Pc::with_config("Ari", |c| c.sample_rate = Some(48_000));
    let b = Pc::new("Bo");
    host.wait("own report", |s| {
        s.compat.as_ref().is_some_and(|c| c.peers.len() == 1)
    });
    host.open_room();
    a.join(&host, Role::CoOp);
    b.join(&host, Role::CoOp);
    // Guests only talk to the host, and still know everybody's setup.
    for pc in [&host, &a, &b] {
        pc.wait("all setups", |s| {
            s.compat
                .as_ref()
                .is_some_and(|c| c.peers.len() == 3 && c.sample_rates_match == Some(false))
        });
    }

    let rule = AliasRule {
        from: Text::clean("Serum_x64"),
        to: Text::clean("Serum"),
    };
    a.send(AppCommand::SetAliases(vec![rule.clone()]));
    a.wait("the alias", |s| s.aliases == [rule.clone()]);
    a.send(AppCommand::SetAliases(Vec::new()));
    a.wait("no alias", |s| s.aliases.is_empty());

    let report = a.path("report.md");
    a.send(AppCommand::ExportCompat {
        path: report.clone(),
        format: ReportFormat::Markdown,
    });
    a.wait_notice("The report was saved");
    assert!(std::fs::read_to_string(report).unwrap().contains("Hana"));

    b.send(AppCommand::LeaveRoom);
    a.wait("two setups", |s| {
        s.compat.as_ref().is_some_and(|c| c.peers.len() == 2)
    });
}

#[test]
fn settings_are_checked_and_saved() {
    let mut pc = Pc::new("Hana");
    let mut config = pc.now().config.clone();
    config.port = 80;
    pc.send(AppCommand::SaveConfig(Box::new(config.clone())));
    pc.wait_notice("not saved: ");
    assert_ne!(pc.now().config.port, 80);

    config.port = 50_123;
    config.sample_rate = Some(96_000);
    config.start_in_dry_run = true;
    pc.send(AppCommand::SaveConfig(Box::new(config.clone())));
    pc.wait_notice("Settings saved.");
    pc.wait("the new setup", |s| {
        s.scan.manifest.as_ref().unwrap().sample_rate == Some(96_000)
    });
    pc.quit();
    pc.start();
    assert_eq!(pc.now().config, config);
    assert!(pc.now().sync.dry_run);
}

#[test]
fn damaged_files_are_reported_and_kept() {
    let mut pc = Pc::new("Hana");
    pc.quit();
    let dirs = DataDirs::locate(Some(&pc.path("data"))).unwrap();
    std::fs::write(&dirs.config_file, "port = \"many\"").unwrap();
    std::fs::write(&dirs.identity, b"not a key").unwrap();
    std::fs::write(&dirs.database, b"not a database").unwrap();
    pc.start();
    pc.wait_notice("settings could not be used");
    pc.wait_notice("device key");
    pc.wait_notice("database was damaged");
    assert_eq!(std::fs::read(&dirs.identity).unwrap(), b"not a key");
    // It still works, with the temporary key.
    pc.open_room();
}

#[test]
fn the_support_log_keeps_secrets() {
    let (host, guest) = (Pc::new("Moonbeam"), Pc::new("Stardust"));
    let logs = DataDirs::locate(Some(&host.path("data"))).unwrap().logs;
    std::fs::create_dir_all(&logs).unwrap();
    host.open_room();
    guest.join(&host, Role::CoOp);
    let code = host.code();
    let invite = host.now().room.as_ref().unwrap().invite.clone().unwrap();
    let user = std::env::var("USERNAME").unwrap();
    std::fs::write(
        logs.join("mixerlink.2026-01-01.log"),
        format!(
            "{code}\n{invite}\n{}\nC:\\Users\\{user}\\Music\n",
            host.addr()
        ),
    )
    .unwrap();
    let path = host.path("support.json");
    host.send(AppCommand::ExportSupportLog { path: path.clone() });
    host.wait_notice("The support log was saved");
    let text = std::fs::read_to_string(path).unwrap();
    for secret in [
        &code,
        &invite,
        &host.addr().to_string(),
        "Moonbeam",
        "Stardust",
        "Friday beats",
        &format!("\\{user}"),
    ] {
        assert!(!text.contains(secret), "{secret} is in {text}");
    }
    let json: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(json["state"]["phase"], "Hosting");
    assert_eq!(json["state"]["people"], 2);
    assert!(json["fl_studio_link"]["frames_received"].as_u64().unwrap() > 0);
}

#[test]
fn ping_measures_the_link() {
    let pc = Pc::new("Hana");
    pc.send(AppCommand::PingBridge);
    pc.wait_activity("FL Studio answered after");
    pc.wait("the time", |s| s.bridge.last_ping_ms.is_some());
    pc.fl.set_script_running(false);
    pc.send(AppCommand::PingBridge);
    pc.wait_notice("FL Studio did not answer");
}

/// A program that does nothing must not keep the processor busy.
#[test]
fn nothing_is_published_while_nothing_happens() {
    let dir = tempfile::tempdir().unwrap();
    let pc = Pc::new("Unused");
    let engine = Engine::start(EngineOptions {
        data_dir: Some(dir.path().to_path_buf()),
        ports: Arc::new(NoMidiPorts),
        ..pc.options()
    })
    .unwrap();
    let count = Arc::new(AtomicU32::new(0));
    let counter = Arc::clone(&count);
    engine.on_change(Box::new(move || {
        counter.fetch_add(1, Ordering::Relaxed);
    }));
    let end = Instant::now() + Duration::from_secs(20);
    loop {
        let before = count.load(Ordering::Relaxed);
        std::thread::sleep(QUIET);
        if engine.snapshot().scan.manifest.is_some() && count.load(Ordering::Relaxed) == before {
            break;
        }
        assert!(Instant::now() < end, "it never became quiet");
    }
    let before = count.load(Ordering::Relaxed);
    std::thread::sleep(Duration::from_secs(3));
    assert_eq!(count.load(Ordering::Relaxed), before);
    engine.send(AppCommand::Shutdown);
    let end = Instant::now() + Duration::from_secs(10);
    // The database is free as soon as the engine has stopped.
    while Engine::start(EngineOptions {
        data_dir: Some(dir.path().to_path_buf()),
        ports: Arc::new(NoMidiPorts),
        ..pc.options()
    })
    .is_err()
    {
        assert!(Instant::now() < end, "Shutdown did not stop the engine");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn quick_edits_are_thinned_out_and_the_last_one_counts() {
    let (host, guest) = (Pc::new("Hana"), Pc::new("Gus"));
    host.open_room();
    guest.join(&host, Role::CoOp);
    for step in 0..=100_u8 {
        host.fl.user_edit(VOLUME, float(f32::from(step) / 100.0));
        std::thread::sleep(Duration::from_millis(2));
    }
    guest.wait_value(VOLUME, &float(1.0));
    assert!(guest.now().sync.ops_in < 60);
    assert_eq!(guest.now().phase, Phase::Joined);
}
