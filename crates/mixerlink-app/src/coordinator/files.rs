//! File offers and transfers.
//!
//! An offer is only an announcement. Bytes move after the receiving user accepted, always
//! from the owner through the host. Every guest talks to the host only, so the host checks
//! who may ask for what.

use super::room::Live;
use super::{Coordinator, Done, Limiter, crashed};
use crate::api::{OfferView, TransferState};
use crate::transfer::{self, Destination, Pull, Pulled, TransferError};
use mixerlink_assets::{AssetError, AssetLimits, Offered};
use mixerlink_crypto::random;
use mixerlink_net::{BulkStream, Target};
use mixerlink_proto::bulk::BulkRefusal;
use mixerlink_proto::compat::Severity;
use mixerlink_proto::control::{ControlMsg, FileOffer, Note, OfferKind};
use mixerlink_proto::limits::MAX_PEERS;
use mixerlink_proto::{DeviceId, OfferId, PeerId, Text};
use mixerlink_store::AuditKind;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::sync::oneshot;
use tokio::time::Instant;

/// Offers one person may have in the list.
pub(super) const MAX_OFFERS_PER_PEER: usize = 50;
/// Offers in the whole list, because people come and go.
const MAX_OFFERS: usize = 400;
/// Own downloads at the same time; more wait in line.
const MAX_PULLS: usize = 3;
/// Transfers we send or pass on at the same time, for one person and altogether.
const MAX_SENDS_PER_PEER: usize = 3;
const MAX_SENDS: usize = 12;
const MIB: u64 = 1024 * 1024;
/// Downloads one device may start per minute: everything one person offers, twice.
const MAX_STARTS: usize = 2 * MAX_OFFERS_PER_PEER;
const STARTS_WINDOW: Duration = Duration::from_secs(60);
/// Downloads of the same file by the same device within this time share a line in the log.
const REPEAT_WINDOW: Duration = Duration::from_secs(600);
/// Devices and downloads remembered for these two limits.
const MAX_REMEMBERED: usize = 1_024;

/// A running transfer. Dropping it cancels the transfer.
struct Running {
    job: u64,
    progress: Arc<AtomicU64>,
    _cancel: oneshot::Sender<()>,
}

struct Entry {
    offer: FileOffer,
    /// The owner still offers it.
    live: bool,
    /// Everything except a running transfer, see [`Entry::shown`].
    state: TransferState,
    requested: bool,
    /// Our own file.
    source: Option<Arc<Offered>>,
    pull: Option<Running>,
    /// The user accepted: where the file goes. Kept until the file is complete or the user
    /// cancels, so an interrupted transfer can go on by itself.
    accepted: Option<Destination>,
}

impl Entry {
    fn new(offer: FileOffer, source: Option<Arc<Offered>>) -> Self {
        Self {
            offer,
            live: true,
            state: TransferState::Offered,
            requested: false,
            source,
            pull: None,
            accepted: None,
        }
    }

    fn name(&self) -> String {
        self.offer.path.file_name().to_owned()
    }

    fn waits_in_line(&self) -> bool {
        self.live
            && self.pull.is_none()
            && self.accepted.is_some()
            && self.state == TransferState::Offered
    }

    /// The owner took it back or went away.
    fn withdraw(&mut self) {
        self.live = false;
        self.pull = None;
        if !matches!(self.state, TransferState::Finished { .. }) {
            self.state = TransferState::Withdrawn;
        }
    }
}

/// A file on its way to somebody else: our own, or one we pass on.
struct Sending {
    offer: OfferId,
    to: PeerId,
    device: DeviceId,
    ours: bool,
    running: Running,
}

/// Downloads that already have a line in the security log.
struct Repeated {
    name: String,
    since: Instant,
    more: u32,
}

impl Repeated {
    fn text(&self) -> Option<String> {
        (self.more > 0).then(|| format!("{} ({} more times)", self.name, self.more))
    }
}

#[derive(Default)]
pub(super) struct Files {
    entries: Vec<Entry>,
    sending: Vec<Sending>,
    /// Kept by device, so that reconnecting does not start the count again.
    starts: HashMap<DeviceId, Limiter>,
    repeated: HashMap<(OfferId, DeviceId), Repeated>,
}

impl Files {
    fn find(&mut self, id: OfferId) -> Option<&mut Entry> {
        self.entries.iter_mut().find(|e| e.offer.id == id)
    }

    /// Makes room for one more offer of `owner` by dropping one that is over.
    fn has_room_for(&mut self, owner: PeerId) -> bool {
        let theirs = |e: &Entry| e.offer.owner == owner;
        let too_many = self.entries.iter().filter(|e| theirs(e)).count() >= MAX_OFFERS_PER_PEER;
        if !too_many && self.entries.len() < MAX_OFFERS {
            return true;
        }
        let over = self
            .entries
            .iter()
            .position(|e| (theirs(e) || !too_many) && !e.live && e.pull.is_none());
        if let Some(over) = over {
            self.entries.remove(over);
        }
        over.is_some()
    }

    /// Whether this device may start another download now. `max` per minute.
    fn may_start(&mut self, device: DeviceId, max: usize) -> bool {
        if self.starts.len() >= MAX_REMEMBERED {
            self.starts.retain(|_, starts| !starts.is_quiet());
        }
        self.starts
            .entry(device)
            .or_insert_with(|| Limiter::new(max, STARTS_WINDOW))
            .allow()
    }

    /// Counts a finished download. Returns the lines for the security log.
    fn count_download(
        &mut self,
        id: OfferId,
        device: DeviceId,
        name: &str,
        now: Instant,
    ) -> Vec<String> {
        if let Some(known) = self.repeated.get_mut(&(id, device))
            && now.saturating_duration_since(known.since) < REPEAT_WINDOW
        {
            known.more = known.more.saturating_add(1);
            return Vec::new();
        }
        let mut lines = Vec::new();
        if self.repeated.len() >= MAX_REMEMBERED {
            lines.extend(self.repeated.drain().filter_map(|(_, r)| r.text()));
        }
        let first = Repeated {
            name: name.to_owned(),
            since: now,
            more: 0,
        };
        let before = self.repeated.insert((id, device), first);
        lines.extend(before.and_then(|r| r.text()));
        lines.push(name.to_owned());
        lines
    }

    fn stop_sending(&mut self, matches: impl Fn(&Sending) -> bool) {
        self.sending.retain(|s| !matches(s));
    }

    fn running(&self) -> bool {
        !self.sending.is_empty() || self.entries.iter().any(|e| e.pull.is_some())
    }

    pub fn view(&self, me: PeerId) -> Vec<OfferView> {
        self.entries
            .iter()
            .map(|entry| {
                let total = entry.offer.size;
                let sent = self
                    .sending
                    .iter()
                    .filter(|s| s.ours && s.offer == entry.offer.id)
                    .map(|s| &s.running)
                    .chain(&entry.pull)
                    .map(|r| r.progress.load(Ordering::Relaxed).min(total))
                    .max();
                let waiting = entry.waits_in_line().then_some(0);
                let state = match sent.or(waiting) {
                    Some(done) => TransferState::Active { done, total },
                    None => entry.state.clone(),
                };
                OfferView {
                    offer: entry.offer.clone(),
                    mine: entry.offer.owner == me,
                    state,
                    requested_by_host: entry.requested,
                }
            })
            .collect()
    }
}

impl Coordinator {
    fn files(&mut self) -> Option<&mut Files> {
        self.live_mut().map(|live| &mut live.files)
    }

    pub(super) fn transfers_running(&self) -> bool {
        self.live().is_some_and(|live| live.files.running())
    }

    // ----- offering -----

    /// Whether we may offer files now. Tells the user if not.
    fn may_offer(&mut self) -> bool {
        let problem = match self.live() {
            Some(live) if live.net.is_none() => Some("Wait until the connection is back."),
            Some(live) if !live.my_role().may_offer_files() => {
                Some("Your role does not allow offering files. Ask the host for the Co-op role.")
            }
            Some(_) => None,
            None => Some("Join or open a room first."),
        };
        if let Some(problem) = problem {
            self.notice(Severity::Warning, problem);
        }
        problem.is_none()
    }

    pub(super) fn offer_checkpoint(&mut self, path: PathBuf, note: &str) {
        if self.may_offer() {
            self.prepare(vec![path], OfferKind::Checkpoint, Note::clean(note));
        }
    }

    pub(super) fn offer_samples(&mut self, paths: Vec<PathBuf>) {
        if paths.len() > MAX_OFFERS_PER_PEER {
            self.notice(
                Severity::Warning,
                format!("At most {MAX_OFFERS_PER_PEER} files can be offered at once."),
            );
        } else if self.may_offer() {
            self.prepare(paths, OfferKind::Sample, Note::default());
        }
    }

    /// Hashes the files one after another on a background thread.
    fn prepare(&self, paths: Vec<PathBuf>, kind: OfferKind, note: Note) {
        let attempt = self.attempt;
        let done = self.done.clone();
        tokio::spawn(async move {
            for path in paths {
                let work = tokio::task::spawn_blocking(move || Offered::prepare(&path, kind));
                let message = match work.await {
                    Ok(result) => Done::Prepared {
                        attempt,
                        note: note.clone(),
                        result: result.map(Box::new),
                    },
                    Err(_) => crashed(),
                };
                if done.send(message).await.is_err() {
                    return;
                }
            }
        });
    }

    pub(super) async fn offer_prepared(
        &mut self,
        attempt: u64,
        note: Note,
        result: Result<Box<Offered>, AssetError>,
    ) {
        let file = match result {
            Ok(file) => file,
            Err(error) => {
                self.notice(
                    Severity::Warning,
                    format!("A file was not offered: {error}."),
                );
                return;
            }
        };
        // The room may have changed while the file was being read.
        if attempt != self.attempt || !self.may_offer() {
            return;
        }
        let Ok(id) = random::offer_id() else {
            self.notice(Severity::Problem, "The file could not be offered.");
            return;
        };
        let fl_version = self
            .setup
            .manifest
            .as_ref()
            .and_then(|m| m.fl_installs.first())
            .map(|fl| Text::clean(&fl.version.to_string()));
        let now = self.now_ms();
        let Some(live) = self.live_mut() else { return };
        let offer = file.to_offer(id, live.me, note, fl_version, now);
        if !live.files.has_room_for(live.me) {
            self.notice(
                Severity::Warning,
                format!("You already offer {MAX_OFFERS_PER_PEER} files. Withdraw one first."),
            );
            return;
        }
        let entry = Entry::new(offer.clone(), Some(Arc::new(*file)));
        let name = entry.name();
        live.files.entries.push(entry);
        let kind = offer.kind;
        live.tell(Target::All, ControlMsg::Offer(offer)).await;
        self.audit(AuditKind::FileOffered, None, &name);
        self.info(format!("You offered {name}."));
        if kind == OfferKind::Checkpoint && !self.warned_about_flp {
            self.warned_about_flp = true;
            self.notice(
                Severity::Info,
                "Good to know: an FL Studio project contains the folders of its samples, and those can include your Windows user name. Whoever downloads the project can see them.",
            );
        }
        self.changed_now();
    }

    pub(super) async fn withdraw_offer(&mut self, id: OfferId) {
        let Some(live) = self.live_mut() else { return };
        let me = live.me;
        let Some(entry) = live.files.find(id).filter(|e| e.offer.owner == me) else {
            return;
        };
        entry.withdraw();
        entry.source = None;
        let name = entry.name();
        live.files.stop_sending(|s| s.offer == id);
        live.tell(Target::All, ControlMsg::OfferWithdrawn(id)).await;
        self.info(format!("You withdrew {name}."));
        self.changed_now();
    }

    /// After coming back: the host dropped our offers when the connection broke.
    pub(super) async fn offer_again(&mut self) {
        let Some(live) = self.live_mut() else { return };
        let me = live.me;
        let mut mine = Vec::new();
        for entry in &mut live.files.entries {
            if entry.offer.owner != me {
                // The host announces again whatever still exists.
                entry.withdraw();
            } else if entry.live {
                mine.push(entry.offer.clone());
            }
        }
        if live.my_role().may_offer_files() {
            for offer in mine {
                live.tell(Target::Host, ControlMsg::Offer(offer)).await;
            }
        }
    }

    /// Tells somebody new what is on offer.
    pub(super) async fn send_offers_to(&mut self, peer: PeerId) {
        let Some(live) = self.live() else { return };
        for entry in live.files.entries.iter().filter(|e| e.live) {
            let to = Target::Peer(peer);
            live.tell(to, ControlMsg::Offer(entry.offer.clone())).await;
            if entry.requested {
                live.tell(to, ControlMsg::PleasePull(entry.offer.id)).await;
            }
        }
    }

    pub(super) async fn ask_everyone_to_pull(&mut self, id: OfferId) {
        if !self.live().is_some_and(Live::is_host) {
            self.notice(Severity::Warning, "Only the host of a room can do that.");
            return;
        }
        let Some(live) = self.live_mut() else { return };
        let Some(entry) = live.files.find(id).filter(|e| e.live) else {
            return;
        };
        entry.requested = true;
        let name = entry.name();
        live.tell(Target::All, ControlMsg::PleasePull(id)).await;
        self.info(format!("You asked everyone to download {name}."));
        self.changed_now();
    }

    // ----- messages about offers -----

    pub(super) async fn offer_arrived(&mut self, from: PeerId, mut offer: FileOffer) {
        let Some(live) = self.live_mut() else { return };
        if live.is_host() {
            // Whoever sends it is the owner, whatever the message says.
            offer.owner = from;
        }
        let (id, owner) = (offer.id, offer.owner);
        if live.peer(owner).is_none() {
            tracing::warn!("ignored an offer of somebody who is not in the room");
            return;
        }
        let mut news = true;
        if let Some(known) = live.files.find(id) {
            // Only the very same file may come back under a known number, because the user
            // may already have agreed to it.
            if known.offer != offer {
                tracing::warn!("ignored an offer that reuses the number of another one");
                return;
            }
            news = !known.live;
            known.live = true;
            if known.state == TransferState::Withdrawn {
                known.state = TransferState::Offered;
            }
        } else if live.files.has_room_for(owner) {
            live.files.entries.push(Entry::new(offer.clone(), None));
        } else {
            tracing::warn!("ignored an offer: there are too many");
            return;
        }
        let text = format!("{} offers {}.", live.name_of(owner), offer.path.file_name());
        if live.is_host() {
            live.tell(Target::AllExcept(from), ControlMsg::Offer(offer))
                .await;
        }
        if news {
            self.info(text);
        }
        self.start_pulls();
        self.changed_now();
    }

    pub(super) async fn offer_withdrawn(&mut self, from: PeerId, id: OfferId) {
        let Some(live) = self.live_mut() else { return };
        let is_host = live.is_host();
        let Some(entry) = live.files.find(id).filter(|e| e.live) else {
            return;
        };
        if is_host && entry.offer.owner != from {
            tracing::warn!("ignored a withdrawal by somebody who is not the owner");
            return;
        }
        entry.withdraw();
        let (owner, name) = (entry.offer.owner, entry.name());
        live.files.stop_sending(|s| s.offer == id);
        let text = format!("{} withdrew {name}.", live.name_of(owner));
        if is_host {
            live.tell(Target::AllExcept(from), ControlMsg::OfferWithdrawn(id))
                .await;
        }
        self.info(text);
        self.start_pulls();
        self.changed_now();
    }

    pub(super) async fn offer_declined(&mut self, from: PeerId, id: OfferId) {
        let Some(live) = self.live_mut() else { return };
        let (me, is_host) = (live.me, live.is_host());
        let Some(entry) = live.files.find(id).filter(|e| e.live) else {
            return;
        };
        let (owner, name) = (entry.offer.owner, entry.name());
        if owner == me {
            let who = if is_host {
                live.name_of(from)
            } else {
                "Somebody".to_owned()
            };
            self.info(format!("{who} declined {name}."));
        } else if is_host && owner != from {
            live.tell(Target::Peer(owner), ControlMsg::OfferDeclined(id))
                .await;
        }
    }

    /// The host would like everybody to have this file. Still needs the user's click.
    pub(super) fn pull_requested(&mut self, id: OfferId) {
        let Some(entry) = self.files().and_then(|files| files.find(id)) else {
            return;
        };
        entry.requested = true;
        let name = entry.name();
        self.info(format!("The host asks everyone to download {name}."));
        self.changed_now();
    }

    /// Host: the offers of somebody who left are over.
    pub(super) async fn owner_left(&mut self, owner: PeerId) {
        let Some(live) = self.live_mut() else { return };
        live.files.stop_sending(|s| s.to == owner);
        let mut gone = Vec::new();
        for entry in &mut live.files.entries {
            if entry.live && entry.offer.owner == owner {
                entry.withdraw();
                gone.push(entry.offer.id);
            }
        }
        live.files.stop_sending(|s| gone.contains(&s.offer));
        for id in gone {
            live.tell(Target::AllExcept(owner), ControlMsg::OfferWithdrawn(id))
                .await;
        }
        self.start_pulls();
    }

    // ----- receiving -----

    pub(super) fn accept_offer(&mut self, id: OfferId, folder: Option<PathBuf>) {
        let destination = folder.or_else(|| self.config.asset_dir.clone());
        let Some(live) = self.live_mut() else { return };
        let destination = destination.map_or_else(
            || Destination::ForRoom(live.view.name.to_string()),
            Destination::Folder,
        );
        let me = live.me;
        let Some(entry) = live.files.find(id) else {
            return;
        };
        let can_start = matches!(
            entry.state,
            TransferState::Offered | TransferState::Declined | TransferState::Failed(_)
        );
        if entry.offer.owner == me || !can_start || !entry.live || entry.pull.is_some() {
            return;
        }
        entry.state = TransferState::Offered;
        entry.accepted = Some(destination);
        self.start_pulls();
        self.changed_now();
    }

    pub(super) async fn decline_offer(&mut self, id: OfferId) {
        let Some(live) = self.live_mut() else { return };
        let me = live.me;
        let Some(entry) = live.files.find(id) else {
            return;
        };
        if entry.offer.owner == me || entry.state != TransferState::Offered {
            return;
        }
        entry.pull = None;
        entry.accepted = None;
        entry.state = TransferState::Declined;
        let owner = entry.offer.owner;
        // The host tells the owner directly; a guest tells the host.
        let to = if live.is_host() {
            Target::Peer(owner)
        } else {
            Target::Host
        };
        live.tell(to, ControlMsg::OfferDeclined(id)).await;
        self.start_pulls();
        self.changed_now();
    }

    /// Stops receiving, or stops sending our own file. What has arrived is kept for later.
    pub(super) fn cancel_transfer(&mut self, id: OfferId) {
        let Some(files) = self.files() else { return };
        files.stop_sending(|s| s.ours && s.offer == id);
        if let Some(entry) = files.find(id) {
            entry.pull = None;
            entry.accepted = None;
        }
        self.start_pulls();
        self.changed_now();
    }

    /// Starts accepted downloads as long as there are free places.
    fn start_pulls(&mut self) {
        let limits = AssetLimits {
            max_file_bytes: u64::from(self.config.max_file_mib) * MIB,
            quota_bytes: u64::from(self.config.asset_quota_mib) * MIB,
            ..AssetLimits::default()
        };
        let backups = self.backup_store.clone();
        let done = self.done.clone();
        let mut next_job = self.next_job;
        let Some(live) = self.live_mut() else { return };
        let Some(room) = live.net.clone() else { return };
        let (is_host, host) = (live.is_host(), live.host);
        let running = |files: &Files| files.entries.iter().filter(|e| e.pull.is_some()).count();
        while running(&live.files) < MAX_PULLS {
            let waiting = live.files.entries.iter_mut().find(|e| e.waits_in_line());
            let Some(entry) = waiting else { break };
            let Some(destination) = entry.accepted.clone() else {
                break;
            };
            next_job += 1;
            let job = next_job;
            let progress = Arc::new(AtomicU64::new(0));
            let (cancel, cancelled) = oneshot::channel();
            let pull = Pull {
                room: room.clone(),
                from: if is_host { entry.offer.owner } else { host },
                offer: entry.offer.clone(),
                destination,
                limits,
                backups: backups.clone(),
                progress: Arc::clone(&progress),
            };
            entry.pull = Some(Running {
                job,
                progress,
                _cancel: cancel,
            });
            let done = done.clone();
            tokio::spawn(async move {
                let result = transfer::pull(pull, cancelled).await;
                let _ = done.send(Done::Pulled { job, result }).await;
            });
        }
        self.next_job = next_job;
    }

    pub(super) fn pulled(&mut self, job: u64, result: Result<Pulled, TransferError>) {
        let mine = |e: &&mut Entry| e.pull.as_ref().is_some_and(|p| p.job == job);
        let entry = self
            .files()
            .and_then(|files| files.entries.iter_mut().find(mine));
        let Some(entry) = entry else {
            // Cancelled or withdrawn in the meantime. If the file was complete by then, it
            // is on the disk and the user should know.
            if let Ok(pulled) = result {
                self.received(&pulled);
            }
            return;
        };
        entry.pull = None;
        let name = entry.name();
        match result {
            Ok(pulled) => {
                entry.accepted = None;
                entry.state = TransferState::Finished {
                    path: pulled.path.clone(),
                };
                self.received(&pulled);
            }
            Err(error) => {
                let interrupted = matches!(
                    error,
                    TransferError::ConnectionLost | TransferError::StoppedByOther
                );
                if !interrupted {
                    entry.accepted = None;
                }
                entry.state = TransferState::Failed(error.to_string());
                if matches!(error, TransferError::File(_)) {
                    self.audit(AuditKind::FileRejected, None, &name);
                }
                // A lost connection has its own message and goes on by itself.
                if error != TransferError::ConnectionLost {
                    self.notice(
                        Severity::Warning,
                        format!("{name} did not arrive: {error}."),
                    );
                }
            }
        }
        self.start_pulls();
        self.changed_now();
    }

    fn received(&mut self, pulled: &Pulled) {
        let name = pulled
            .path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        self.audit(AuditKind::FileReceived, None, &name);
        self.info(format!("{name} arrived and passed its integrity check."));
        if let Some(backup) = &pulled.backup {
            self.audit(AuditKind::BackupCreated, None, &backup.original_name);
            self.info(format!(
                "You already had a file called {}. It was left in place and also copied to the backups.",
                backup.original_name
            ));
            self.load_backups();
        }
        self.notice(
            Severity::Info,
            format!("{name} was saved. MixerLink never opens files by itself."),
        );
    }

    // ----- sending -----

    /// Somebody asks for the bytes of an offer.
    pub(super) fn file_requested(&mut self, from: PeerId, id: OfferId, stream: BulkStream) {
        let done = self.done.clone();
        self.next_job += 1;
        let job = self.next_job;
        let Some(live) = self.live_mut() else { return };
        let Some(room) = live.net.clone() else { return };
        let me = live.me;
        // A guest only ever hears from the host. The host serves people who are in the room.
        let device = live.peer(from).map(|p| p.device);
        // The host asks on behalf of everybody else in the room.
        let max_starts = if live.is_host() {
            MAX_STARTS
        } else {
            MAX_STARTS * MAX_PEERS
        };
        let files = &mut live.files;
        let theirs = files.sending.iter().filter(|s| s.to == from).count();
        let busy = files.sending.len() >= MAX_SENDS
            || theirs >= MAX_SENDS_PER_PEER
            || !device.is_some_and(|device| files.may_start(device, max_starts));
        let entry = files
            .entries
            .iter()
            .find(|e| e.offer.id == id && e.live && e.offer.owner != from);
        let (Some(entry), Some(device)) = (entry, device) else {
            tokio::spawn(transfer::refuse(stream, BulkRefusal::Unavailable));
            return;
        };
        if busy {
            tokio::spawn(transfer::refuse(stream, BulkRefusal::Busy));
            return;
        }
        let progress = Arc::new(AtomicU64::new(0));
        let (cancel, cancelled) = oneshot::channel();
        let owner = entry.offer.owner;
        let ours = owner == me;
        if let Some(file) = entry.source.clone().filter(|_| ours) {
            let progress = Arc::clone(&progress);
            tokio::spawn(async move {
                let result = transfer::serve(stream, file, progress, cancelled).await;
                let _ = done.send(Done::Sent { job, result }).await;
            });
        } else if live.is_host() && !ours {
            tokio::spawn(async move {
                let result = transfer::relay(room, owner, id, stream, cancelled).await;
                let _ = done.send(Done::Sent { job, result }).await;
            });
        } else {
            tokio::spawn(transfer::refuse(stream, BulkRefusal::Unavailable));
            return;
        }
        live.files.sending.push(Sending {
            offer: id,
            to: from,
            device,
            ours,
            running: Running {
                job,
                progress,
                _cancel: cancel,
            },
        });
        self.changed();
    }

    pub(super) fn sent(&mut self, job: u64, result: &Result<(), TransferError>) {
        let Some(live) = self.live_mut() else { return };
        let sending = &mut live.files.sending;
        let Some(at) = sending.iter().position(|s| s.running.job == job) else {
            return;
        };
        let finished = sending.swap_remove(at);
        let device = finished.device;
        let name = live.files.find(finished.offer).map(|e| e.name());
        if let (Some(name), true) = (name, finished.ours) {
            match result {
                Ok(()) => {
                    let now = Instant::now();
                    let lines = live
                        .files
                        .count_download(finished.offer, device, &name, now);
                    if !lines.is_empty() {
                        self.info(format!("{name} was sent."));
                    }
                    for line in lines {
                        self.audit(AuditKind::FileSent, Some(device), &line);
                    }
                }
                Err(TransferError::File(error)) => self.notice(
                    Severity::Warning,
                    format!("{name} could not be sent: {error}. Offer it again."),
                ),
                Err(error) => self.info(format!("Sending {name} stopped: {error}.")),
            }
        }
        self.changed_now();
    }

    /// The room ends: writes down downloads that were only counted so far.
    pub(super) fn audit_repeated_downloads(&mut self) {
        let Some(files) = self.files() else { return };
        let repeated = std::mem::take(&mut files.repeated);
        for ((_, device), download) in repeated {
            if let Some(text) = download.text() {
                self.audit(AuditKind::FileSent, Some(device), &text);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mixerlink_proto::ContentHash;
    use mixerlink_proto::path_rules::SafeRelPath;

    fn offer(n: u16, owner: u8) -> FileOffer {
        let mut id = [0; 16];
        id[..2].copy_from_slice(&n.to_le_bytes());
        FileOffer {
            id: OfferId(id),
            owner: PeerId([owner; 16]),
            kind: OfferKind::Sample,
            path: SafeRelPath::parse("kick.wav").unwrap(),
            size: 1_000,
            hash: ContentHash([1; 32]),
            note: Note::default(),
            fl_version: None,
            created_unix_ms: 1,
        }
    }

    /// SA-09: also when people come and go, or are made up.
    #[test]
    fn the_list_of_offers_has_a_total_limit() {
        let mut files = Files::default();
        for n in 0..1_000 {
            let owner = u8::try_from(n / 20).unwrap();
            if files.has_room_for(PeerId([owner; 16])) {
                files.entries.push(Entry::new(offer(n, owner), None));
            }
        }
        assert_eq!(files.entries.len(), MAX_OFFERS);
        // Offers that are over make room for new ones.
        files.entries[7].withdraw();
        assert!(files.has_room_for(PeerId([99; 16])));
        assert!(files.entries.len() < MAX_OFFERS);
    }

    /// SA-01: a guest cannot start downloads without end, whatever connection it uses.
    #[test]
    fn downloads_per_device_are_limited() {
        let mut files = Files::default();
        let (ana, ben) = (DeviceId([1; 32]), DeviceId([2; 32]));
        let started = (0..1_000)
            .filter(|_| files.may_start(ana, MAX_STARTS))
            .count();
        assert_eq!(started, MAX_STARTS);
        assert!(files.may_start(ben, MAX_STARTS));
    }

    /// SA-01 and SA-14: the same download again and again is one line, then a sum.
    #[test]
    fn repeated_downloads_share_a_line() {
        let mut files = Files::default();
        let (ana, ben) = (DeviceId([1; 32]), DeviceId([2; 32]));
        let id = OfferId([1; 16]);
        let start = Instant::now();
        let first = files.count_download(id, ana, "kick.wav", start);
        assert_eq!(first, ["kick.wav"]);
        for _ in 0..500 {
            assert!(files.count_download(id, ana, "kick.wav", start).is_empty());
        }
        assert_eq!(files.count_download(id, ben, "kick.wav", start).len(), 1);
        let later = files.count_download(id, ana, "kick.wav", start + REPEAT_WINDOW);
        assert_eq!(later, ["kick.wav (500 more times)", "kick.wav"]);
    }
}
