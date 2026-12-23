//! Messages on the live-sync stream.

use crate::codec::Validate;
use crate::daw::{JamEvent, ParamKey, ParamValue};
use crate::hlc::Hlc;
use crate::limits::MAX_OPS_PER_BATCH;
use crate::{List, PeerId, ProtoError};
use serde::{Deserialize, Serialize};

/// Unique id of one edit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct OpId {
    pub origin: PeerId,
    /// Starts at 1 and only ever grows for one origin in one session.
    pub seq: u64,
}

/// One edit to one control.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SyncOp {
    pub id: OpId,
    pub hlc: Hlc,
    pub key: ParamKey,
    pub value: ParamValue,
    /// Fingerprint of what sits at that position (channel type and plugin). The
    /// FL script refuses the edit when its own fingerprint differs, so a knob
    /// move can never land on a different plugin. `0` = nothing to check.
    pub guard: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum SyncMsg {
    Ops(List<SyncOp, MAX_OPS_PER_BATCH>),
    /// Asks the host for the complete state (late join or reconnect).
    SnapshotRequest,
    /// `total` ops follow in `SnapshotChunk`s, then `SnapshotEnd`.
    SnapshotBegin {
        total: u32,
    },
    SnapshotChunk(List<SyncOp, MAX_OPS_PER_BATCH>),
    SnapshotEnd,
    /// `origin` is overwritten by the host with the real sender.
    Jam {
        origin: PeerId,
        event: JamEvent,
    },
}

fn check_ops(ops: &[SyncOp]) -> Result<(), ProtoError> {
    for op in ops {
        op.key.check()?;
        if op.id.seq == 0 {
            return Err(ProtoError::BadValue);
        }
        // Peers must send clean values; clamping happens at the sender.
        if op.key.sanitize(op.value.clone())? != op.value {
            return Err(ProtoError::BadValue);
        }
    }
    Ok(())
}

impl Validate for SyncMsg {
    fn validate(&self) -> Result<(), ProtoError> {
        match self {
            Self::Ops(ops) | Self::SnapshotChunk(ops) => check_ops(ops),
            Self::Jam { event, .. } => event.check(),
            Self::SnapshotRequest | Self::SnapshotBegin { .. } | Self::SnapshotEnd => Ok(()),
        }
    }
}
