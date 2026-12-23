//! Checks the link to FL Studio step by step. Only asks questions and changes nothing.

use crate::Outcome;
use crate::screen::say;
use anyhow::Result;
use mixerlink_fl_bridge::{Bridge, BridgeEvent, LinkState, MidiPorts, MidirPorts};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc::Receiver;
use tokio::time::{Instant, timeout, timeout_at};

pub fn run(seconds: u64) -> Result<Outcome> {
    let limit = Duration::from_secs(seconds);
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(test(Arc::new(MidirPorts), limit))
}

async fn test(ports: Arc<dyn MidiPorts>, limit: Duration) -> Result<Outcome> {
    let (bridge, mut events) = Bridge::start(ports, env!("CARGO_PKG_VERSION"));
    let answered = watch(&mut events, Instant::now() + limit).await;
    if answered {
        match timeout(limit, bridge.ping()).await.ok().flatten() {
            Some(time) => say(&format!(
                "Round trip: {:.1} ms",
                time.as_secs_f64() * 1_000.0
            )),
            None => say("The script did not answer a ping."),
        }
    } else {
        say("FL Studio did not answer in time. `diag` shows what to check.");
    }
    let counters = bridge.counters();
    say(&format!(
        "Messages: {} sent, {} received, {} damaged",
        counters.frames_sent, counters.frames_received, counters.bad_frames
    ));
    bridge.stop().await;
    Ok(if answered {
        Outcome::Fine
    } else {
        Outcome::ProblemFound
    })
}

/// Waits until the script has reported the open project.
async fn watch(events: &mut Receiver<BridgeEvent>, end: Instant) -> bool {
    while let Ok(Some(event)) = timeout_at(end, events.recv()).await {
        match event {
            BridgeEvent::Link(state) => say(match state {
                LinkState::PortsMissing => {
                    "The ports MixerLink-ToFL and MixerLink-FromFL do not both exist."
                }
                LinkState::PortsBusy => "Another program is using the MIDI ports.",
                LinkState::WaitingForScript => "The ports are open. Waiting for the script.",
                LinkState::Connected => "The script answered.",
            }),
            BridgeEvent::Capabilities(c) => say(&format!(
                "FL Studio {}, script version {}",
                c.fl_version, c.script_version
            )),
            BridgeEvent::Baseline(state) => {
                say(&format!("The project has {} controls.", state.len()));
                return true;
            }
            _ => {}
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use mixerlink_app::NoMidiPorts;
    use mixerlink_fl_bridge::fake::FakeFl;

    #[tokio::test]
    async fn finds_out_whether_fl_studio_answers() {
        let limit = Duration::from_secs(10);
        let good = test(FakeFl::default().ports(), limit).await.unwrap();
        assert_eq!(good, Outcome::Fine);
        let short = Duration::from_millis(100);
        let bad = test(Arc::new(NoMidiPorts), short).await.unwrap();
        assert_eq!(bad, Outcome::ProblemFound);
    }
}
