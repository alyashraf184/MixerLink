//! Tells our own writes, reported back by FL Studio, apart from a person's edits.
//!
//! Reports come in the order FL Studio made the changes, but late, sometimes merged, and
//! sometimes rounded. For each write we remember the value for `window` ms:
//!
//! * A report equal to a remembered write is an echo and uses up that write and older ones.
//! * A report *close* to a write that has not been answered yet is FL Studio rounding.
//!   Each write excuses only one such report, so a person's slow sweep still gets through.
//! * Any other value is a person's edit and goes through at once. If it is the first
//!   report after a write it could also be very coarse rounding (a 4-step knob). Two
//!   computers with different steps would then correct each other forever, so the third
//!   such answer in a row is swallowed.
//!
//! After the window the engine checks whether FL Studio's last report matches what it should
//! show ("settling"). If not, or if a write was never reported back (the user may have
//! flipped a switch back before the script looked), the value is written once more. That is
//! a local write only, so it can never cause network traffic loops.

use mixerlink_proto::daw::{ParamKey, ParamValue};
use std::collections::VecDeque;

const MAX_REMEMBERED: usize = 32;
const MAX_ANSWERS: u8 = 3;
/// How many `epsilon`s away still counts as rounding: 1 % for faders, 0.1 BPM for tempo.
const ROUNDING_EPSILONS: f32 = 20.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Verdict {
    /// Nothing new.
    Same,
    /// Our own write coming back.
    Echo,
    /// As `Echo`; FL Studio rounded the newest write, so it now shows the reported value.
    Rounded,
    /// A person changed it.
    Edit,
}

#[derive(Debug)]
struct Written {
    value: ParamValue,
    at: u64,
    /// Already excused one report.
    answered: bool,
}

#[derive(Debug, Default)]
pub(crate) struct EchoFilter {
    written: VecDeque<Written>,
    reported: Option<ParamValue>,
    wrote_since_report: bool,
    answers: u8,
    /// What FL Studio showed before the outstanding writes; restored when it refuses them.
    before: Option<ParamValue>,
    /// The settling write was already tried.
    pub rewritten: bool,
}

pub(crate) fn is_close(key: &ParamKey, a: &ParamValue, b: &ParamValue) -> bool {
    match (a, b) {
        (ParamValue::Float(x), ParamValue::Float(y)) => {
            (x - y).abs() <= key.epsilon() * ROUNDING_EPSILONS
        }
        _ => a == b,
    }
}

impl EchoFilter {
    fn forget_old(&mut self, now: u64, window: u64) {
        while self
            .written
            .front()
            .is_some_and(|w| now.saturating_sub(w.at) > window)
        {
            self.written.pop_front();
        }
    }

    pub fn on_write(
        &mut self,
        value: ParamValue,
        shown: Option<&ParamValue>,
        now: u64,
        window: u64,
    ) {
        self.forget_old(now, window);
        if self.written.is_empty() {
            self.before = shown.cloned();
        }
        if self.written.len() >= MAX_REMEMBERED {
            self.written.pop_front();
        }
        self.written.push_back(Written {
            value,
            at: now,
            answered: false,
        });
        self.wrote_since_report = true;
    }

    pub fn classify(
        &mut self,
        key: &ParamKey,
        value: &ParamValue,
        shown: Option<&ParamValue>,
        now: u64,
        window: u64,
    ) -> Verdict {
        self.forget_old(now, window);
        let repeated = !self.wrote_since_report && self.reported.as_ref() == Some(value);
        self.reported = Some(value.clone());
        self.before = Some(value.clone());
        self.wrote_since_report = false;
        if repeated {
            return Verdict::Same;
        }
        if let Some(i) = self
            .written
            .iter()
            .position(|w| key.same_value(&w.value, value))
        {
            self.written.drain(..=i);
            self.answers = 0;
            return Verdict::Echo;
        }
        if shown.is_some_and(|s| key.same_value(s, value)) {
            return Verdict::Same;
        }
        if let Some(i) = self
            .written
            .iter()
            .position(|w| !w.answered && is_close(key, &w.value, value))
        {
            self.written.drain(..=i);
            self.answers = 0;
            let newest = self.written.is_empty() && shown.is_some_and(|s| is_close(key, s, value));
            return if newest {
                Verdict::Rounded
            } else {
                Verdict::Echo
            };
        }
        match self.written.iter_mut().find(|w| !w.answered) {
            Some(w) => {
                w.answered = true;
                self.answers = self.answers.saturating_add(1);
                if self.answers >= MAX_ANSWERS {
                    return Verdict::Echo;
                }
            }
            None => self.answers = 0,
        }
        self.rewritten = false;
        Verdict::Edit
    }

    /// FL Studio's state when it connected.
    pub fn starting_at(value: ParamValue) -> Self {
        Self {
            reported: Some(value),
            ..Self::default()
        }
    }

    /// FL Studio showed its state without anybody having edited it. Echoes of writes that
    /// are still on their way remain expected.
    pub fn on_state(&mut self, value: ParamValue) {
        self.reported = Some(value.clone());
        self.before = Some(value);
        self.wrote_since_report = false;
    }

    /// The last report, if any.
    pub fn reported(&self) -> Option<&ParamValue> {
        self.reported.as_ref()
    }

    /// Nothing was reported since the last write.
    pub fn unconfirmed(&self) -> bool {
        self.wrote_since_report
    }

    /// When the newest remembered write expires, if echoes may still arrive.
    pub fn busy_until(&mut self, now: u64, window: u64) -> Option<u64> {
        self.forget_old(now, window);
        self.written
            .back()
            .map(|w| w.at.saturating_add(window).saturating_add(1))
    }

    /// FL Studio refused the oldest write. `None` = we were not waiting for one.
    pub fn on_rejected(&mut self) -> Option<Refusal> {
        let attempted = self.written.pop_front()?.value;
        Some(Refusal {
            attempted,
            last: self.written.is_empty(),
            shown: self.before.clone(),
        })
    }
}

#[derive(Debug)]
pub(crate) struct Refusal {
    pub attempted: ParamValue,
    /// No other write is outstanding, so FL Studio shows `shown`.
    pub last: bool,
    pub shown: Option<ParamValue>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use mixerlink_proto::daw::MixerParam;

    const KEY: ParamKey = ParamKey::Mixer {
        track: 1,
        param: MixerParam::Volume,
    };
    const W: u64 = 400;
    fn f(v: f32) -> ParamValue {
        ParamValue::Float(v)
    }

    #[test]
    fn delayed_echoes_of_a_sweep_are_dropped() {
        let mut e = EchoFilter::default();
        for (i, v) in [0.1, 0.2, 0.3].into_iter().enumerate() {
            e.on_write(f(v), Some(&f(0.0)), i as u64, W);
        }
        for v in [0.1, 0.2, 0.3] {
            assert_eq!(e.classify(&KEY, &f(v), Some(&f(0.3)), 50, W), Verdict::Echo);
        }
        // All writes are used up, so going back to one of those values is a real edit.
        assert_eq!(
            e.classify(&KEY, &f(0.2), Some(&f(0.3)), 60, W),
            Verdict::Edit
        );
    }

    #[test]
    fn different_value_breaks_through_inside_the_window() {
        let mut e = EchoFilter::default();
        e.on_write(f(0.5), Some(&f(0.0)), 0, W);
        assert_eq!(
            e.classify(&KEY, &f(0.9), Some(&f(0.5)), 1, W),
            Verdict::Edit
        );
        assert_eq!(
            e.classify(&KEY, &f(0.5), Some(&f(0.9)), 2, W),
            Verdict::Echo,
            "the late echo of the write is still recognised"
        );
    }

    #[test]
    fn rounding_is_excused_once_per_write() {
        let mut e = EchoFilter::default();
        e.on_write(f(0.503), Some(&f(0.0)), 0, W);
        assert_eq!(
            e.classify(&KEY, &f(0.5), Some(&f(0.503)), 1, W),
            Verdict::Rounded
        );
        assert_eq!(
            e.classify(&KEY, &f(0.506), Some(&f(0.5)), 2, W),
            Verdict::Edit
        );
    }

    #[test]
    fn endless_coarse_answers_are_cut_off() {
        let mut e = EchoFilter::default();
        let mut edits = 0;
        for t in 0..20 {
            e.on_write(f(0.33), Some(&f(0.25)), t * 1_000, W);
            if e.classify(&KEY, &f(0.25), Some(&f(0.33)), t * 1_000 + 5, W) == Verdict::Edit {
                edits += 1;
            }
        }
        assert_eq!(edits, 2);
    }

    #[test]
    fn echo_after_the_window_is_not_remembered() {
        let mut e = EchoFilter::default();
        e.on_write(f(0.5), None, 0, W);
        assert_eq!(e.busy_until(W, W), Some(W + 1));
        assert_eq!(e.busy_until(W + 1, W), None);
    }
}
