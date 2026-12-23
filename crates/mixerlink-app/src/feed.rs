//! What the user reads: the activity list and the notices. Both have a maximum length.

use crate::api::{ActivityItem, ActivityKind, MAX_ACTIVITY, Notice};
use mixerlink_proto::PeerId;
use mixerlink_proto::compat::Severity;
use std::collections::VecDeque;
use std::sync::Arc;

pub(crate) const MAX_NOTICES: usize = 20;

#[derive(Debug, Default)]
pub(crate) struct Feed {
    activity: VecDeque<ActivityItem>,
    /// The copy handed out in snapshots; `None` after a change.
    shared: Option<Arc<Vec<ActivityItem>>>,
    notices: VecDeque<Notice>,
    last_id: u64,
}

impl Feed {
    pub fn log(&mut self, at_unix_ms: u64, peer: Option<PeerId>, kind: ActivityKind) {
        if self.activity.len() >= MAX_ACTIVITY {
            self.activity.pop_front();
        }
        self.activity.push_back(ActivityItem {
            at_unix_ms,
            peer,
            kind,
        });
        self.shared = None;
    }

    /// Shows a message. The same text is not shown twice; it moves to the end instead.
    pub fn notice(&mut self, severity: Severity, text: String) {
        self.notices.retain(|n| n.text != text);
        if self.notices.len() >= MAX_NOTICES {
            self.notices.pop_front();
        }
        self.last_id = self.last_id.saturating_add(1);
        self.notices.push_back(Notice {
            id: self.last_id,
            severity,
            text,
        });
    }

    pub fn dismiss(&mut self, id: u64) {
        self.notices.retain(|n| n.id != id);
    }

    pub fn notices(&self) -> Vec<Notice> {
        self.notices.iter().cloned().collect()
    }

    pub fn activity(&mut self) -> Arc<Vec<ActivityItem>> {
        let items = &self.activity;
        Arc::clone(
            self.shared
                .get_or_insert_with(|| Arc::new(items.iter().cloned().collect())),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_lists_stay_short() {
        let mut feed = Feed::default();
        for n in 0..2_000u64 {
            feed.log(n, None, ActivityKind::Info(n.to_string()));
            feed.notice(Severity::Info, n.to_string());
        }
        let activity = feed.activity();
        assert_eq!(activity.len(), MAX_ACTIVITY);
        assert_eq!(activity.last().unwrap().at_unix_ms, 1_999);
        assert_eq!(feed.notices().len(), MAX_NOTICES);
    }

    #[test]
    fn a_repeated_notice_appears_once() {
        let mut feed = Feed::default();
        for text in ["a", "b", "a"] {
            feed.notice(Severity::Info, text.into());
        }
        let texts: Vec<_> = feed.notices().into_iter().map(|n| n.text).collect();
        assert_eq!(texts, ["b", "a"]);
        feed.dismiss(3);
        assert_eq!(feed.notices().len(), 1);
    }
}
