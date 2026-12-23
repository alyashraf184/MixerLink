//! What each side accepts from the other after admission.

use crate::link::Verdict;
use crate::lock;
use crate::rate::{Charge, Cost, PeerLimits};
use mixerlink_proto::control::{ControlMsg, GoodbyeReason, PeerInfo, Role};
use mixerlink_proto::sync_msg::{SyncMsg, SyncOp};
use mixerlink_proto::{List, PeerId};
use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Instant;

const SPOOFED: GoodbyeReason = GoodbyeReason::ProtocolError;

/// The host's checks for one joiner.
#[derive(Debug)]
pub(crate) struct JoinerChecks {
    peer: PeerId,
    state: Mutex<JoinerState>,
    /// Belongs to the device, so that coming back does not refill it.
    limits: Arc<Mutex<PeerLimits>>,
}

#[derive(Debug)]
struct JoinerState {
    role: Role,
    /// Highest edit number seen on this connection. A restarted app begins at 1 again,
    /// so this must not outlive the connection.
    last_seq: u64,
}

impl JoinerChecks {
    pub fn new(peer: PeerId, role: Role, limits: Arc<Mutex<PeerLimits>>) -> Self {
        Self {
            peer,
            state: Mutex::new(JoinerState { role, last_seq: 0 }),
            limits,
        }
    }

    /// Pays for a message. `None` means it may be looked at.
    fn charge<T>(&self, cost: Cost, now: Instant) -> Option<Verdict<T>> {
        match lock(&self.limits).charge(cost, now) {
            Charge::Ok => None,
            Charge::Drop => Some(Verdict::Drop),
            Charge::Disconnect => Some(Verdict::Disconnect(GoodbyeReason::RateLimited)),
        }
    }

    fn not_allowed<T>(&self) -> Verdict<T> {
        lock(&self.limits).count_drop();
        Verdict::Drop
    }

    pub fn peer(&self) -> PeerId {
        self.peer
    }

    pub fn set_role(&self, role: Role) {
        lock(&self.state).role = role;
    }

    pub fn dropped(&self) -> u64 {
        lock(&self.limits).dropped()
    }

    pub fn control(&self, msg: ControlMsg, now: Instant) -> Verdict<ControlMsg> {
        if let Some(verdict) = self.charge(Cost::Control, now) {
            return verdict;
        }
        let may_offer = lock(&self.state).role.may_offer_files();
        match &msg {
            ControlMsg::Roster(_) | ControlMsg::PeerStats(_) | ControlMsg::PleasePull(_) => {
                self.not_allowed()
            }
            ControlMsg::Offer(offer) if offer.owner != self.peer => Verdict::Disconnect(SPOOFED),
            ControlMsg::Offer(_) if !may_offer => self.not_allowed(),
            ControlMsg::Note { origin, .. } if *origin != self.peer => Verdict::Disconnect(SPOOFED),
            ControlMsg::Status(_)
            | ControlMsg::Offer(_)
            | ControlMsg::OfferWithdrawn(_)
            | ControlMsg::OfferDeclined(_)
            | ControlMsg::Note { .. }
            | ControlMsg::Goodbye(_) => Verdict::Pass(msg),
        }
    }

    pub fn sync(&self, msg: SyncMsg, now: Instant) -> Verdict<SyncMsg> {
        let cost = match &msg {
            // An empty batch still costs us work.
            SyncMsg::Ops(ops) | SyncMsg::SnapshotChunk(ops) => {
                Cost::SyncOps(u32::try_from(ops.len()).unwrap_or(u32::MAX).max(1))
            }
            SyncMsg::Jam { .. } => Cost::Jam,
            SyncMsg::SnapshotRequest => Cost::Snapshot,
            SyncMsg::SnapshotBegin { .. } | SyncMsg::SnapshotEnd => Cost::Control,
        };
        if let Some(verdict) = self.charge(cost, now) {
            return verdict;
        }
        let mut s = lock(&self.state);
        match msg {
            SyncMsg::Ops(ops) => {
                if ops.iter().any(|op| op.id.origin != self.peer) {
                    return Verdict::Disconnect(SPOOFED);
                }
                if !s.role.may_send_edits() {
                    return self.not_allowed();
                }
                let fresh = only_growing(ops.into_vec(), &mut s.last_seq);
                if fresh.is_empty() {
                    return self.not_allowed();
                }
                Verdict::Pass(SyncMsg::Ops(List::truncated(fresh)))
            }
            SyncMsg::Jam { origin, .. } if origin != self.peer => Verdict::Disconnect(SPOOFED),
            SyncMsg::Jam { .. } if !s.role.may_send_edits() => self.not_allowed(),
            SyncMsg::Jam { .. } | SyncMsg::SnapshotRequest => Verdict::Pass(msg),
            SyncMsg::SnapshotBegin { .. } | SyncMsg::SnapshotChunk(_) | SyncMsg::SnapshotEnd => {
                self.not_allowed()
            }
        }
    }

    pub fn manifest(&self, owner: PeerId, now: Instant) -> Verdict<PeerId> {
        if owner != self.peer {
            return Verdict::Disconnect(SPOOFED);
        }
        let verdict = self.charge(Cost::Manifest, now);
        verdict.unwrap_or(Verdict::Pass(owner))
    }

    pub fn bulk(&self, now: Instant) -> Verdict<()> {
        let verdict = self.charge(Cost::BulkOpen, now);
        verdict.unwrap_or(Verdict::Pass(()))
    }
}

/// Keeps edits whose number is higher than all before; repeats are ignored.
fn only_growing(ops: Vec<SyncOp>, last_seq: &mut u64) -> Vec<SyncOp> {
    ops.into_iter()
        .filter(|op| {
            let grows = op.id.seq > *last_seq;
            if grows {
                *last_seq = op.id.seq;
            }
            grows
        })
        .collect()
}

/// A joiner may say it left or complain about us, but not that it was kicked.
pub(crate) fn joiner_goodbye(claimed: GoodbyeReason) -> GoodbyeReason {
    match claimed {
        GoodbyeReason::RateLimited | GoodbyeReason::ProtocolError => claimed,
        _ => GoodbyeReason::Left,
    }
}

/// More edits than any real project has controls; bounds what `sync` must buffer.
const MAX_SNAPSHOT_OPS: u32 = 500_000;

/// The joiner's checks for the host. The host is trusted to forward honestly, but its
/// messages must make sense.
#[derive(Debug)]
pub(crate) struct HostChecks {
    me: PeerId,
    host: PeerId,
    /// Ops still missing from a running snapshot.
    snapshot_left: Mutex<Option<u32>>,
}

impl HostChecks {
    pub fn new(me: PeerId, host: PeerId) -> Self {
        Self {
            me,
            host,
            snapshot_left: Mutex::new(None),
        }
    }

    pub fn host(&self) -> PeerId {
        self.host
    }

    pub fn control(&self, msg: ControlMsg) -> Verdict<ControlMsg> {
        match &msg {
            ControlMsg::Roster(peers) if !roster_is_sound(peers, self.me, self.host) => {
                Verdict::Disconnect(GoodbyeReason::ProtocolError)
            }
            // Status travels inside the roster, and nobody else speaks for us.
            ControlMsg::Status(_) => Verdict::Drop,
            ControlMsg::Offer(offer) if offer.owner == self.me => Verdict::Drop,
            ControlMsg::Note { origin, .. } if *origin == self.me => Verdict::Drop,
            _ => Verdict::Pass(msg),
        }
    }

    pub fn sync(&self, msg: SyncMsg) -> Verdict<SyncMsg> {
        let mut left = lock(&self.snapshot_left);
        let sound = match &msg {
            SyncMsg::Ops(ops) => {
                if ops.iter().any(|op| op.id.origin == self.me) {
                    // Our own edits do not come back to us.
                    let others = ops.iter().filter(|op| op.id.origin != self.me);
                    let others: Vec<SyncOp> = others.cloned().collect();
                    if others.is_empty() {
                        return Verdict::Drop;
                    }
                    return Verdict::Pass(SyncMsg::Ops(List::truncated(others)));
                }
                true
            }
            SyncMsg::Jam { origin, .. } if *origin == self.me => return Verdict::Drop,
            SyncMsg::Jam { .. } => true,
            SyncMsg::SnapshotRequest => false,
            SyncMsg::SnapshotBegin { total } => {
                *left = Some(*total);
                *total <= MAX_SNAPSHOT_OPS
            }
            SyncMsg::SnapshotChunk(ops) => {
                let count = u32::try_from(ops.len()).unwrap_or(u32::MAX);
                *left = left.and_then(|n| n.checked_sub(count));
                left.is_some()
            }
            SyncMsg::SnapshotEnd => left.take() == Some(0),
        };
        if sound {
            Verdict::Pass(msg)
        } else {
            Verdict::Disconnect(GoodbyeReason::ProtocolError)
        }
    }

    pub fn manifest(&self, owner: PeerId) -> Verdict<PeerId> {
        if owner == self.me {
            Verdict::Drop
        } else {
            Verdict::Pass(owner)
        }
    }
}

/// We are in it, the host is the host, and nobody appears twice.
pub(crate) fn roster_is_sound(peers: &[PeerInfo], me: PeerId, host: PeerId) -> bool {
    let ids: HashSet<PeerId> = peers.iter().map(|p| p.id).collect();
    let role_of = |id| peers.iter().find(|p| p.id == id).map(|p| p.role);
    me != host
        && ids.len() == peers.len()
        && role_of(host) == Some(Role::Host)
        && role_of(me).is_some_and(|r| r != Role::Host)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::NetLimits;
    use mixerlink_proto::control::{DisplayName, Note, PeerStatus};
    use mixerlink_proto::daw::{ParamKey, ParamValue, TransportParam};
    use mixerlink_proto::hlc::Hlc;
    use mixerlink_proto::sync_msg::OpId;
    use mixerlink_proto::{DeviceId, OfferId};

    const ME: PeerId = PeerId([1; 16]);
    const HOST: PeerId = PeerId([2; 16]);
    const OTHER: PeerId = PeerId([3; 16]);

    fn op(origin: PeerId, seq: u64) -> SyncOp {
        SyncOp {
            id: OpId { origin, seq },
            hlc: Hlc::default(),
            key: ParamKey::Transport(TransportParam::Playing),
            value: ParamValue::Bool(true),
            guard: 0,
        }
    }

    fn ops(list: &[(PeerId, u64)]) -> List<SyncOp, 256> {
        List::new(list.iter().map(|(p, s)| op(*p, *s)).collect()).unwrap()
    }

    fn seqs(verdict: Verdict<SyncMsg>) -> Vec<u64> {
        match verdict {
            Verdict::Pass(SyncMsg::Ops(ops)) => ops.iter().map(|o| o.id.seq).collect(),
            other => panic!("expected ops, got {other:?}"),
        }
    }

    fn checks(role: Role) -> (JoinerChecks, Instant) {
        let now = Instant::now();
        let limits = PeerLimits::new(&NetLimits::default(), now);
        let limits = Arc::new(Mutex::new(limits));
        (JoinerChecks::new(ME, role, limits), now)
    }

    #[test]
    fn repeated_edits_are_ignored() {
        let (c, now) = checks(Role::CoOp);
        let first = SyncMsg::Ops(ops(&[(ME, 1), (ME, 2), (ME, 2), (ME, 5)]));
        assert_eq!(seqs(c.sync(first.clone(), now)), [1, 2, 5]);
        assert_eq!(c.sync(first, now), Verdict::Drop);
        let more = SyncMsg::Ops(ops(&[(ME, 4), (ME, 6)]));
        assert_eq!(seqs(c.sync(more, now)), [6]);
    }

    #[test]
    fn roles_decide_about_edits_and_offers() {
        let (c, now) = checks(Role::Follow);
        let edit = || SyncMsg::Ops(ops(&[(ME, 1)]));
        assert_eq!(c.sync(edit(), now), Verdict::Drop);
        assert_eq!(c.dropped(), 1);
        assert!(matches!(
            c.sync(SyncMsg::SnapshotRequest, now),
            Verdict::Pass(_)
        ));
        c.set_role(Role::CoOp);
        // The refused edit did not use up its number.
        assert_eq!(seqs(c.sync(edit(), now)), [1]);
    }

    #[test]
    fn speaking_for_somebody_else_disconnects() {
        let (c, now) = checks(Role::CoOp);
        let spoofed = Verdict::Disconnect(GoodbyeReason::ProtocolError);
        let edit = SyncMsg::Ops(ops(&[(ME, 1), (OTHER, 2)]));
        assert_eq!(c.sync(edit, now), spoofed);
        let note = ControlMsg::Note {
            origin: OTHER,
            text: Note::clean("hi"),
        };
        assert_eq!(
            c.control(note, now),
            Verdict::Disconnect(GoodbyeReason::ProtocolError)
        );
        assert_eq!(
            c.manifest(OTHER, now),
            Verdict::Disconnect(GoodbyeReason::ProtocolError)
        );
        assert_eq!(c.manifest(ME, now), Verdict::Pass(ME));
    }

    #[test]
    fn host_only_messages_from_a_joiner_are_dropped() {
        let (c, now) = checks(Role::CoOp);
        for msg in [
            ControlMsg::Roster(List::default()),
            ControlMsg::PeerStats(List::default()),
            ControlMsg::PleasePull(OfferId([0; 16])),
        ] {
            assert_eq!(c.control(msg, now), Verdict::Drop);
        }
        for msg in [
            SyncMsg::SnapshotBegin { total: 1 },
            SyncMsg::SnapshotChunk(ops(&[(ME, 1)])),
            SyncMsg::SnapshotEnd,
        ] {
            assert_eq!(c.sync(msg, now), Verdict::Drop);
        }
    }

    #[test]
    fn manifests_are_limited_to_six() {
        let (c, now) = checks(Role::Inspector);
        for _ in 0..6 {
            assert_eq!(c.manifest(ME, now), Verdict::Pass(ME));
        }
        assert_eq!(c.manifest(ME, now), Verdict::Drop);
    }

    #[test]
    fn expensive_requests_have_their_own_limits() {
        let (c, now) = checks(Role::Follow);
        let count = |passes: &dyn Fn() -> bool| (0..1_000).filter(|_| passes()).count();
        let snapshot = || c.sync(SyncMsg::SnapshotRequest, now) != Verdict::Drop;
        assert_eq!(count(&snapshot), 10);
        assert_eq!(count(&|| c.bulk(now) != Verdict::Drop), 200);
    }

    #[test]
    fn snapshots_must_be_complete_and_in_order() {
        let bad = || Verdict::Disconnect(GoodbyeReason::ProtocolError);
        let chunk = || SyncMsg::SnapshotChunk(ops(&[(OTHER, 1), (ME, 2)]));
        let begin = |total| SyncMsg::SnapshotBegin { total };

        let c = HostChecks::new(ME, HOST);
        assert_eq!(c.sync(begin(2)), Verdict::Pass(begin(2)));
        assert_eq!(c.sync(chunk()), Verdict::Pass(chunk()));
        assert_eq!(
            c.sync(SyncMsg::SnapshotEnd),
            Verdict::Pass(SyncMsg::SnapshotEnd)
        );
        assert_eq!(c.sync(chunk()), bad());

        let c = HostChecks::new(ME, HOST);
        assert_eq!(c.sync(SyncMsg::SnapshotEnd), bad());
        assert_eq!(c.sync(begin(u32::MAX)), bad());
        assert_eq!(c.sync(SyncMsg::SnapshotRequest), bad());

        let c = HostChecks::new(ME, HOST);
        c.sync(begin(1));
        assert_eq!(c.sync(chunk()), bad());
    }

    #[test]
    fn our_own_edits_do_not_come_back() {
        let c = HostChecks::new(ME, HOST);
        let mixed = SyncMsg::Ops(ops(&[(ME, 9), (OTHER, 4)]));
        assert_eq!(seqs(c.sync(mixed)), [4]);
        assert_eq!(c.sync(SyncMsg::Ops(ops(&[(ME, 9)]))), Verdict::Drop);
    }

    #[test]
    fn strange_rosters_are_refused() {
        let info = |id, role| PeerInfo {
            id,
            device: DeviceId([0; 32]),
            name: DisplayName::clean("x"),
            role,
            status: PeerStatus::default(),
        };
        let host = info(HOST, Role::Host);
        let me = info(ME, Role::CoOp);
        let ok = |list: &[PeerInfo]| roster_is_sound(list, ME, HOST);
        assert!(ok(&[host.clone(), me.clone()]));
        assert!(!ok(std::slice::from_ref(&host)));
        assert!(!ok(&[host.clone(), me.clone(), me.clone()]));
        assert!(!ok(&[info(OTHER, Role::Host), me.clone()]));
        assert!(!ok(&[host, info(ME, Role::Host)]));
    }
}
