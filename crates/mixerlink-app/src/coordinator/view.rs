//! Turns the state into what a front end shows.

use super::Coordinator;
use super::room::Live;
use crate::api::{
    AppSnapshot, BridgeState, BridgeView, KeyboardView, PeerView, PendingView, ScanView, SyncView,
};
use mixerlink_fl_bridge::LinkState;
use mixerlink_proto::control::Role;

impl Coordinator {
    pub(super) fn view(&mut self) -> AppSnapshot {
        let activity = self.feed.activity();
        let live = self.live();
        AppSnapshot {
            demo: false,
            phase: self.phase(),
            room: live.map(|l| l.view.clone()),
            me: live.map(|l| l.me),
            my_device: Some(self.identity.device_id()),
            my_role: live.map(Live::my_role),
            peers: live.map(|l| self.people(l)).unwrap_or_default(),
            pending: live.map(|l| self.waiting(l)).unwrap_or_default(),
            discovered: self
                .discovered
                .iter()
                .filter(|r| live.is_none_or(|l| l.view.id != r.id))
                .cloned()
                .collect(),
            bridge: self.bridge_view(),
            keyboard: KeyboardView {
                found: self.notes.found.clone(),
                state: self.notes.state,
            },
            sync: self.sync_view(live),
            activity,
            scan: ScanView {
                running: self.setup.scanning(),
                manifest: self.setup.manifest.clone(),
                finished_unix_ms: self.setup.finished_unix_ms,
            },
            compat: self.setup.compat.clone(),
            aliases: self.aliases.clone(),
            offers: live.map(|l| l.files.view(l.me)).unwrap_or_default(),
            backups: self.setup.backups.clone(),
            health: self.health(),
            trusted: self.trusted_views(),
            banned: self.banned.values().cloned().collect(),
            config: self.config.clone(),
            notices: self.feed.notices(),
        }
    }

    fn waiting(&self, live: &Live) -> Vec<PendingView> {
        let mut list = live.pending.clone();
        for guest in &mut list {
            guest.name_in_use = self.name_in_use(live, guest.device, &guest.name);
        }
        list
    }

    fn people(&self, live: &Live) -> Vec<PeerView> {
        let stats = live.net.as_ref().map(|net| net.stats()).unwrap_or_default();
        live.roster
            .iter()
            .map(|peer| {
                let stat = stats.iter().find(|s| s.id == peer.id);
                PeerView {
                    id: peer.id,
                    device: peer.device,
                    name: peer.name.clone(),
                    role: peer.role,
                    is_me: peer.id == live.me,
                    color: live.colors.get(&peer.id).copied().unwrap_or(0),
                    status: peer.status,
                    rtt_ms: stat.map(|s| s.rtt_ms),
                    loss_permille: stat.map(|s| s.loss_permille),
                    trusted: peer.role != Role::Host && self.trusted.contains_key(&peer.device),
                }
            })
            .collect()
    }

    fn bridge_view(&self) -> BridgeView {
        let counters = self.bridge.counters();
        BridgeView {
            state: match self.fl.link {
                None | Some(LinkState::PortsMissing) => BridgeState::PortsMissing,
                Some(LinkState::PortsBusy) => BridgeState::PortsBusy,
                Some(LinkState::WaitingForScript) => BridgeState::WaitingForScript,
                Some(LinkState::Connected) => BridgeState::Connected,
            },
            capabilities: self.fl.capabilities.clone(),
            last_ping_ms: counters
                .last_rtt
                .filter(|_| self.fl.connected())
                .map(|t| t.as_secs_f32() * 1_000.0),
            frames_in: counters.frames_received,
            frames_out: counters.frames_sent,
            frames_bad: counters.bad_frames,
        }
    }

    fn sync_view(&self, live: Option<&Live>) -> SyncView {
        let sync = live.map(|l| &l.sync);
        SyncView {
            paused: self.paused,
            dry_run: self.dry_run,
            locks: self.locks.iter().copied().collect(),
            pending_snapshot: sync.and_then(|s| s.question),
            undo_depth: sync.map_or(0, |s| s.engine.undo_depth()),
            ops_in: sync.map_or(0, |s| s.ops_in),
            ops_out: sync.map_or(0, |s| s.ops_out),
            last_activity_ms: sync.and_then(|s| s.last_edit_ms),
        }
    }
}
