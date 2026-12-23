//! The real link task talks to the real FL Studio script, which runs in FL Studio's own
//! Python with a pretend FL Studio around it (`fl_bridge/tests/ml_stdio_host.py`).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stdout
)]

use mixerlink_fl_bridge::{
    Bridge, BridgeError, BridgeEvent, FrameSink, MidiPorts, OnFrame, PortList,
};
use mixerlink_proto::bridge::{Change, feature};
use mixerlink_proto::daw::*;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc::Receiver;
use tokio::time::timeout;

const PYTHON: &str = r"C:\Program Files\Image-Line\FL Studio 2024\Shared\Python\python.exe";

struct Host {
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
    on_frame: Option<OnFrame>,
}

impl Host {
    /// Sends one command and returns what `show` answered.
    fn command(&mut self, line: &str) -> Option<f32> {
        writeln!(self.input, "{line}").unwrap();
        self.input.flush().unwrap();
        let mut answer = None;
        loop {
            let mut reply = String::new();
            assert_ne!(self.output.read_line(&mut reply).unwrap(), 0, "script died");
            let reply = reply.trim_end();
            if reply == "." {
                return answer;
            } else if let Some(value) = reply.strip_prefix("= ") {
                answer = Some(value.parse().unwrap());
            } else if let Some(hex) = reply.strip_prefix("frame ") {
                let bytes: Vec<u8> = (0..hex.len())
                    .step_by(2)
                    .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
                    .collect();
                if let Some(on_frame) = &mut self.on_frame {
                    on_frame(&bytes);
                }
            } else {
                panic!("unexpected reply {reply}");
            }
        }
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[derive(Clone)]
struct PythonFl(Arc<Mutex<Host>>);

impl MidiPorts for PythonFl {
    fn list(&self) -> Result<PortList, BridgeError> {
        Ok(PortList::default())
    }
    fn open(&self, on_frame: OnFrame) -> Result<Box<dyn FrameSink>, BridgeError> {
        self.0.lock().unwrap().on_frame = Some(on_frame);
        Ok(Box::new(self.clone()))
    }
}

impl FrameSink for PythonFl {
    fn send(&mut self, frame: &[u8]) -> Result<(), BridgeError> {
        let hex: String = frame.iter().map(|b| format!("{b:02x}")).collect();
        self.0.lock().unwrap().command(&format!("sysex {hex}"));
        Ok(())
    }
}

async fn wait<T>(
    events: &mut Receiver<BridgeEvent>,
    mut pick: impl FnMut(BridgeEvent) -> Option<T>,
) -> T {
    timeout(Duration::from_secs(20), async {
        loop {
            if let Some(found) = pick(events.recv().await.expect("link ended")) {
                return found;
            }
        }
    })
    .await
    .expect("event did not arrive")
}

fn volume(track: u16) -> ParamKey {
    ParamKey::Mixer {
        track,
        param: MixerParam::Volume,
    }
}

#[tokio::test]
async fn real_script_handshake_set_and_changed() {
    if !Path::new(PYTHON).exists() {
        println!("skipped: FL Studio 2024's Python is not installed on this computer");
        return;
    }
    let script = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fl_bridge/tests/ml_stdio_host.py"
    );
    let mut child = Command::new(PYTHON)
        .arg(script)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let fl = PythonFl(Arc::new(Mutex::new(Host {
        input: child.stdin.take().unwrap(),
        output: BufReader::new(child.stdout.take().unwrap()),
        child,
        on_frame: None,
    })));
    let running = Arc::new(AtomicBool::new(true));
    let idle = std::thread::spawn({
        let (fl, running) = (fl.clone(), running.clone());
        move || {
            while running.load(Ordering::Relaxed) {
                fl.0.lock().unwrap().command("idle");
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    });

    let (bridge, mut events) = Bridge::start(Arc::new(fl.clone()), "test");
    let caps = wait(&mut events, |e| match e {
        BridgeEvent::Capabilities(c) => Some(c),
        _ => None,
    })
    .await;
    assert_eq!(caps.script_version.as_str(), env!("CARGO_PKG_VERSION"));
    assert_ne!(caps.features & feature::MIXER, 0);
    let state = wait(&mut events, |e| match e {
        BridgeEvent::Baseline(c) => Some(c),
        _ => None,
    })
    .await;
    let tempo = ParamKey::Transport(TransportParam::Tempo);
    assert!(
        state
            .iter()
            .any(|c| c.key == tempo && c.value == ParamValue::Float(130.0))
    );

    // The user moves a fader.
    fl.0.lock().unwrap().command("volume 3 0.25");
    let changed = wait(&mut events, |e| match e {
        BridgeEvent::Changed(c) => Some(c),
        _ => None,
    })
    .await;
    let expected = Change {
        key: volume(3),
        guard: 0,
        value: ParamValue::Float(0.25),
    };
    assert_eq!(changed, [expected]);

    // Somebody else moves another one. The script applies it and does not echo it.
    let remote = Change {
        key: volume(4),
        guard: 0,
        value: ParamValue::Float(0.5),
    };
    bridge.set(vec![remote]).await;
    timeout(Duration::from_secs(10), async {
        while fl.0.lock().unwrap().command("show 4") != Some(0.5) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(events.try_recv().is_err());
    assert!(bridge.ping().await.is_some());
    let c = bridge.counters();
    assert_eq!((c.bad_frames, c.lost_messages, c.connects), (0, 0, 1));

    bridge.stop().await;
    running.store(false, Ordering::Relaxed);
    idle.join().unwrap();
}
