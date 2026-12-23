//! A queue of control changes where a newer value replaces an older one that still waits.

use mixerlink_proto::bridge::Change;
use mixerlink_proto::daw::ParamKey;
use std::collections::{HashMap, VecDeque};

#[derive(Debug)]
pub(crate) struct ChangeQueue {
    order: VecDeque<ParamKey>,
    waiting: HashMap<ParamKey, Change>,
    limit: usize,
}

#[derive(Debug, PartialEq)]
pub(crate) enum Pushed {
    Queued,
    Replaced,
    /// The queue is full; the change is handed back.
    Full(Change),
}

impl ChangeQueue {
    pub(crate) fn new(limit: usize) -> Self {
        Self {
            order: VecDeque::new(),
            waiting: HashMap::new(),
            limit,
        }
    }

    pub(crate) fn push(&mut self, change: Change) -> Pushed {
        if let Some(old) = self.waiting.get_mut(&change.key) {
            *old = change;
            return Pushed::Replaced;
        }
        if self.order.len() >= self.limit {
            return Pushed::Full(change);
        }
        self.order.push_back(change.key);
        self.waiting.insert(change.key, change);
        Pushed::Queued
    }

    /// Up to `n` changes, oldest key first.
    pub(crate) fn pop_batch(&mut self, n: usize) -> Vec<Change> {
        let n = n.min(self.order.len());
        self.order
            .drain(..n)
            .filter_map(|key| self.waiting.remove(&key))
            .collect()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.order.is_empty()
    }

    pub(crate) fn clear(&mut self) {
        self.order.clear();
        self.waiting.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mixerlink_proto::daw::{MixerParam, ParamValue};

    fn volume(track: u16, v: f32) -> Change {
        Change {
            key: ParamKey::Mixer {
                track,
                param: MixerParam::Volume,
            },
            guard: 0,
            value: ParamValue::Float(v),
        }
    }

    #[test]
    fn newest_value_wins_and_order_is_kept() {
        let mut q = ChangeQueue::new(2);
        assert_eq!(q.push(volume(1, 0.1)), Pushed::Queued);
        assert_eq!(q.push(volume(2, 0.2)), Pushed::Queued);
        assert_eq!(q.push(volume(1, 0.9)), Pushed::Replaced);
        assert_eq!(q.push(volume(3, 0.3)), Pushed::Full(volume(3, 0.3)));
        assert_eq!(q.pop_batch(10), [volume(1, 0.9), volume(2, 0.2)]);
        assert!(q.is_empty());
    }
}
