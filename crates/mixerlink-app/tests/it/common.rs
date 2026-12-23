use mixerlink_app::api::{AppCommand, AppSnapshot, Backend, Phase, TransferState};
use mixerlink_app::{Config, Engine, EngineOptions};
use mixerlink_fl_bridge::Timing;
use mixerlink_fl_bridge::fake::FakeFl;
use mixerlink_proto::PeerId;
use mixerlink_proto::control::{DisplayName, Role};
use mixerlink_proto::daw::{MixerParam, ParamKey, ParamValue};
use mixerlink_scanner::ScanRoots;
use mixerlink_scanner::redact::Redactor;
use mixerlink_store::DataDirs;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tempfile::TempDir;

/// Generous: only reached when something is broken.
/// Only a broken program needs this long, even when the PC is busy with other things.
const PATIENCE: Duration = Duration::from_secs(60);
/// How long we watch for something that must *not* happen.
pub const QUIET: Duration = Duration::from_millis(400);

pub const VOLUME: ParamKey = ParamKey::Mixer {
    track: 3,
    param: MixerParam::Volume,
};
pub const PAN: ParamKey = ParamKey::Mixer {
    track: 4,
    param: MixerParam::Pan,
};

pub fn float(v: f32) -> ParamValue {
    ParamValue::Float(v)
}

/// One computer with MixerLink and FL Studio.
pub struct Pc {
    pub fl: FakeFl,
    pub dir: TempDir,
    engine: Option<Engine>,
}

impl Pc {
    pub fn new(name: &str) -> Self {
        Self::with_config(name, |_| {})
    }

    pub fn with_config(name: &str, change: impl FnOnce(&mut Config)) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let mut config = Config {
            display_name: DisplayName::clean(name),
            // Never the real Documents folder.
            asset_dir: Some(dir.path().join("received")),
            ..Config::default()
        };
        change(&mut config);
        std::fs::create_dir_all(dir.path().join("received")).unwrap();
        std::fs::create_dir_all(dir.path().join(r"FL Studio\Settings\Hardware")).unwrap();
        let dirs = DataDirs::locate(Some(&dir.path().join("data"))).unwrap();
        dirs.create().unwrap();
        config.save(&dirs.config_file).unwrap();
        let mut pc = Self {
            fl: FakeFl::default(),
            dir,
            engine: None,
        };
        pc.start();
        pc
    }

    pub fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    pub fn options(&self) -> EngineOptions {
        EngineOptions {
            data_dir: Some(self.path("data")),
            ports: self.fl.ports(),
            bridge_timing: Timing {
                hello_every: Duration::from_millis(50),
                retry_min: Duration::from_millis(20),
                ..Timing::default()
            },
            keyboard_every: Duration::from_millis(20),
            scan_roots: Some(ScanRoots {
                fl_programs: Vec::new(),
                fl_user_data: vec![self.path("FL Studio")],
                plugin_dirs: vec![self.path("plugins")],
                os: "Windows Test".into(),
                arch: "x86_64".into(),
                redactor: Redactor::default(),
            }),
            bind: Some("127.0.0.1:0".parse().unwrap()),
            mdns: false,
            log_level: None,
            ..EngineOptions::default()
        }
    }

    pub fn start(&mut self) {
        self.engine = Some(Engine::start(self.options()).unwrap());
        self.wait("FL Studio and scan", |s| {
            s.bridge.capabilities.is_some() && s.scan.manifest.is_some()
        });
    }

    /// Closes MixerLink properly.
    pub fn quit(&mut self) {
        let engine = self.engine.take().unwrap();
        assert!(engine.shutdown(), "stopping took too long");
    }

    pub fn engine(&self) -> &Engine {
        self.engine.as_ref().unwrap()
    }

    pub fn send(&self, command: AppCommand) {
        self.engine().send(command);
    }

    pub fn now(&self) -> Arc<AppSnapshot> {
        self.engine().snapshot()
    }

    /// Waits until the snapshot looks as described.
    #[track_caller]
    pub fn wait(&self, what: &str, ok: impl Fn(&AppSnapshot) -> bool) -> Arc<AppSnapshot> {
        let end = Instant::now() + PATIENCE;
        loop {
            let s = self.now();
            if ok(&s) {
                return s;
            }
            if Instant::now() > end {
                let last = &s.activity[s.activity.len().saturating_sub(8)..];
                panic!(
                    "timed out waiting for {what}\nphase {:?}\nsync {:?}\noffers {:#?}\nnotices {:#?}\nactivity {last:#?}",
                    s.phase, s.sync, s.offers, s.notices
                );
            }
            std::thread::sleep(Duration::from_millis(3));
        }
    }

    #[track_caller]
    pub fn wait_phase(&self, phase: Phase) -> Arc<AppSnapshot> {
        self.wait(&format!("{phase:?}"), |s| s.phase == phase)
    }

    /// Waits for a notice that contains `text`.
    #[track_caller]
    pub fn wait_notice(&self, text: &str) {
        self.wait(&format!("notice '{text}'"), |s| {
            s.notices.iter().any(|n| n.text.contains(text))
        });
    }

    #[track_caller]
    pub fn wait_activity(&self, text: &str) {
        self.wait(&format!("activity '{text}'"), |s| {
            s.activity
                .iter()
                .any(|a| format!("{:?}", a.kind).contains(text))
        });
    }

    #[track_caller]
    pub fn wait_value(&self, key: ParamKey, value: &ParamValue) {
        self.wait(&format!("{key:?} = {value:?}"), |_| {
            self.fl.value(&key).as_ref() == Some(value)
        });
    }

    /// Fails if FL Studio's control changes within a short time.
    #[track_caller]
    pub fn stays(&self, key: ParamKey, value: &ParamValue) {
        let end = Instant::now() + QUIET;
        while Instant::now() < end {
            assert_eq!(self.fl.value(&key).as_ref(), Some(value));
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    pub fn open_room(&self) {
        self.send(AppCommand::CreateRoom {
            name: "Friday beats".into(),
            port: None,
            default_role: Role::CoOp,
        });
        self.wait_phase(Phase::Hosting);
    }

    pub fn code(&self) -> String {
        let s = self.now();
        s.room.as_ref().unwrap().code.as_ref().unwrap().reveal()
    }

    pub fn addr(&self) -> SocketAddr {
        self.now().room.as_ref().unwrap().addrs[0]
    }

    /// Asks to join `host`, without waiting for the answer.
    /// On an overloaded PC a connection may take too long. The app then says so, and like a
    /// person we try again.
    #[track_caller]
    pub fn knock(&self, host: &Self) {
        const TOO_SLOW: &str = "Nobody answered";
        for _ in 0..3 {
            let old = self.now().notices.last().map(|n| n.id);
            self.send(AppCommand::JoinAddress {
                addr: host.addr(),
                code: host.code(),
            });
            let news = |s: &AppSnapshot| {
                let last = s.notices.last().filter(|n| Some(n.id) != old);
                last.map(|n| n.text.clone())
            };
            let s = self.wait("an answer", |s| {
                news(s).is_some() || !matches!(s.phase, Phase::Idle | Phase::Connecting)
            });
            if !news(&s).is_some_and(|text| text.contains(TOO_SLOW)) {
                return;
            }
        }
        panic!("the host did not answer three times");
    }

    /// Clicks Approve for the first waiting person.
    #[track_caller]
    pub fn approve_next(&self, role: Role, remember: bool) {
        let s = self.wait("a join request", |s| !s.pending.is_empty());
        self.send(AppCommand::Approve {
            device: s.pending[0].device,
            role,
            remember,
        });
    }

    #[track_caller]
    pub fn join(&self, host: &Self, role: Role) {
        let before = host.now().peers.len();
        self.knock(host);
        // If this fails, the message shows what the guest saw.
        self.wait_phase(Phase::WaitingForApproval);
        host.approve_next(role, false);
        self.wait_phase(Phase::Joined);
        host.wait("the new guest", |s| s.peers.len() > before);
    }

    /// Notes of people we do not know yet are ignored, and the news that somebody joined may
    /// arrive after their first note.
    #[track_caller]
    pub fn wait_people(&self, count: usize) {
        self.wait("everybody", |s| s.peers.len() == count);
    }

    pub fn id(&self) -> PeerId {
        self.now().me.unwrap()
    }

    #[track_caller]
    pub fn wait_offer(
        &self,
        name: &str,
        ok: impl Fn(&TransferState) -> bool,
    ) -> mixerlink_app::api::OfferView {
        let is =
            |o: &&mixerlink_app::api::OfferView| o.offer.path.file_name() == name && ok(&o.state);
        let s = self.wait(&format!("offer {name}"), |s| {
            s.offers.iter().any(|o| is(&o))
        });
        s.offers.iter().find(is).unwrap().clone()
    }
}
