//! Live synchronisation logic. Pure: no I/O, no clock of its own, no threads.

/// What happened to one edit, for the activity feed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditOutcome {
    /// Written to the local FL Studio (or made here).
    Applied,
    /// Skipped because of a local lock.
    Locked,
    /// Shown only, because dry-run or Inspector mode is on.
    DryRun,
    /// FL Studio refused it, e.g. a different plugin sits there.
    Refused,
}
