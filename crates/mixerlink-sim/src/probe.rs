//! Measures how long an edit takes from one pretend FL Studio to another.
//!
//! The clock starts right before the user's edit at A. It stops in the call that writes the
//! value into B's FL Studio, so nothing is added by looking only now and then.

use crate::lock;
use mixerlink_fl_bridge::fake::FakeFl;
use mixerlink_fl_bridge::{BridgeError, FrameSink, MidiPorts, OnFrame, PortList};
use mixerlink_proto::daw::{ParamKey, ParamValue};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::Notify;

/// The ports of a pretend FL Studio, with a look at the measured controls after each frame.
pub(crate) struct ProbedPorts {
    pub fl: FakeFl,
    pub inner: Arc<dyn MidiPorts>,
    pub probes: Arc<Probes>,
    pub index: usize,
}

struct ProbedSink {
    inner: Box<dyn FrameSink>,
    fl: FakeFl,
    probes: Arc<Probes>,
    index: usize,
}

impl MidiPorts for ProbedPorts {
    fn list(&self) -> Result<PortList, BridgeError> {
        self.inner.list()
    }

    fn open(&self, on_frame: OnFrame) -> Result<Box<dyn FrameSink>, BridgeError> {
        Ok(Box::new(ProbedSink {
            inner: self.inner.open(on_frame)?,
            fl: self.fl.clone(),
            probes: Arc::clone(&self.probes),
            index: self.index,
        }))
    }
}

impl FrameSink for ProbedSink {
    fn send(&mut self, frame: &[u8]) -> Result<(), BridgeError> {
        let result = self.inner.send(frame);
        self.probes.look(self.index, &self.fl);
        result
    }
}

#[derive(Debug)]
struct Running {
    key: ParamKey,
    value: ParamValue,
    started: Instant,
    waiting: Vec<usize>,
    times: Vec<Duration>,
}

/// What came out of one measurement.
#[derive(Debug, Default)]
pub(crate) struct Measured {
    pub times: Vec<Duration>,
    /// Who did not get the value in time.
    pub missing: Vec<usize>,
}

/// At most one measurement runs at a time.
#[derive(Debug, Default)]
pub(crate) struct Probes {
    running: Mutex<Option<Running>>,
    times: Mutex<Vec<Duration>>,
    changed: Notify,
}

impl Probes {
    fn look(&self, index: usize, fl: &FakeFl) {
        let mut running = lock(&self.running);
        let Some(probe) = running.as_mut().filter(|p| p.waiting.contains(&index)) else {
            return;
        };
        let shown = fl.value(&probe.key);
        if shown.is_some_and(|shown| probe.key.same_value(&shown, &probe.value)) {
            probe.waiting.retain(|i| *i != index);
            probe.times.push(probe.started.elapsed());
            self.changed.notify_one();
        }
    }

    /// Lets the user at `sender` make one edit and waits for it at all `receivers`.
    pub async fn measure(
        &self,
        sender: &FakeFl,
        receivers: Vec<usize>,
        key: ParamKey,
        value: ParamValue,
        limit: Duration,
    ) -> Measured {
        *lock(&self.running) = Some(Running {
            key,
            value: value.clone(),
            started: Instant::now(),
            waiting: receivers,
            times: Vec::new(),
        });
        sender.user_edit(key, value);
        let everybody = async {
            loop {
                let changed = self.changed.notified();
                if lock(&self.running)
                    .as_ref()
                    .is_none_or(|p| p.waiting.is_empty())
                {
                    return;
                }
                changed.await;
            }
        };
        let _ = tokio::time::timeout(limit, everybody).await;
        let done = lock(&self.running).take();
        done.map_or_else(Measured::default, |p| Measured {
            times: p.times,
            missing: p.waiting,
        })
    }

    /// Adds a measurement to the statistics.
    pub fn keep(&self, times: Vec<Duration>) {
        lock(&self.times).extend(times);
    }

    /// The statistics so far; starts new ones.
    pub fn take(&self) -> Latency {
        Latency::of(std::mem::take(&mut *lock(&self.times)))
    }

    pub fn latency(&self) -> Latency {
        Latency::of(lock(&self.times).clone())
    }
}

/// Percentiles: p95 means that 95 of 100 edits were at least this fast.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Latency {
    pub count: usize,
    pub p50: Duration,
    pub p95: Duration,
    pub p99: Duration,
    pub max: Duration,
}

impl Latency {
    fn of(mut times: Vec<Duration>) -> Self {
        times.sort_unstable();
        let at = |percent: usize| {
            let rank = times.len().saturating_mul(percent).div_ceil(100);
            times
                .get(rank.saturating_sub(1))
                .copied()
                .unwrap_or_default()
        };
        Self {
            count: times.len(),
            p50: at(50),
            p95: at(95),
            p99: at(99),
            max: at(100),
        }
    }

    pub fn to_json(self) -> Value {
        json!({
            "samples": self.count,
            "p50": millis(self.p50),
            "p95": millis(self.p95),
            "p99": millis(self.p99),
            "max": millis(self.max),
        })
    }
}

impl std::fmt::Display for Latency {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "half within {:.1} ms (p50), 95% within {:.1} ms (p95), 99% within {:.1} ms (p99), \
             slowest {:.1} ms ({} measurements)",
            millis(self.p50),
            millis(self.p95),
            millis(self.p99),
            millis(self.max),
            self.count
        )
    }
}

/// Milliseconds with two decimals.
fn millis(time: Duration) -> f64 {
    (time.as_secs_f64() * 100_000.0).round() / 100.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentiles_of_one_to_a_hundred() {
        let times = (1..=100).rev().map(Duration::from_millis).collect();
        let l = Latency::of(times);
        let ms = |n| Duration::from_millis(n);
        assert_eq!(
            (l.p50, l.p95, l.p99, l.max),
            (ms(50), ms(95), ms(99), ms(100))
        );
        assert_eq!(Latency::of(Vec::new()).count, 0);
    }
}
