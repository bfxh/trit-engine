//! Zone-level GC orchestration: CAS snapshots and journal segments are planned
//! and applied as one unit.
//!
//! The order matters. Snapshot GC keeps the newest `retain_snapshots` manifests
//! and exposes the durable LSN of the newest survivor. Journal GC may then
//! delete only sealed segments fully covered by that survivor. Applying the
//! plan does the same check again, so a stale plan cannot delete the current
//! segment or a segment above its retained snapshot.

use trit_kernel::ZoneId;

use crate::{
    CasSnapshotStore, CommitCoordinator, GcPlan, GcReport, JournalGcPlan, JournalGcReport,
    JournalStore, Lsn, SegmentJournal, StoreError,
};

/// Policy for one zone. `retain_snapshots` is a hard floor: at least one
/// recoverable snapshot must survive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ZoneGcPolicy {
    pub retain_snapshots: usize,
    pub collect_journal: bool,
}

impl Default for ZoneGcPolicy {
    fn default() -> Self {
        Self {
            retain_snapshots: 4,
            collect_journal: true,
        }
    }
}

impl ZoneGcPolicy {
    pub(crate) fn validate(self) -> Result<Self, StoreError> {
        if self.retain_snapshots == 0 {
            return Err(StoreError::InvalidOptions(
                "zone GC must retain at least one snapshot",
            ));
        }
        Ok(self)
    }
}

/// A dry-run decision covering both layers. Nothing is deleted until
/// [`apply_zone_gc`] is called.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ZoneGcPlan {
    pub snapshots: GcPlan,
    pub journal: Option<JournalGcPlan>,
}

impl ZoneGcPlan {
    pub fn bytes_removed(&self) -> u64 {
        self.snapshots
            .bytes_removed
            .saturating_add(self.journal.as_ref().map_or(0, |plan| plan.bytes))
    }

    pub fn is_empty(&self) -> bool {
        self.snapshots.manifests.is_empty()
            && self.snapshots.chunks.is_empty()
            && self
                .journal
                .as_ref()
                .is_none_or(|plan| plan.segments.is_empty())
    }
}

/// What was actually removed by [`apply_zone_gc`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ZoneGcReport {
    pub snapshots: GcReport,
    pub journal: Option<JournalGcReport>,
}

impl ZoneGcReport {
    pub fn bytes_removed(&self) -> u64 {
        self.snapshots.bytes_removed.saturating_add(
            self.journal
                .as_ref()
                .map_or(0, |report| report.bytes_removed),
        )
    }
}

/// Plan snapshot GC first, then journal GC pinned to the newest surviving
/// snapshot. This function is read-only.
pub fn plan_zone_gc(
    cas: &CasSnapshotStore,
    journal: &SegmentJournal,
    zone: ZoneId,
    policy: ZoneGcPolicy,
) -> Result<ZoneGcPlan, StoreError> {
    let policy = policy.validate()?;
    if journal.zone() != zone {
        return Err(StoreError::ZoneMismatch {
            expected: zone,
            actual: journal.zone(),
        });
    }

    let snapshots = cas.gc_plan_zone(zone, policy.retain_snapshots)?;
    let journal = if policy.collect_journal && snapshots.retained_durable_lsn != Lsn::ZERO {
        Some(journal.gc_plan_until(snapshots.retained_durable_lsn)?)
    } else {
        None
    };
    Ok(ZoneGcPlan { snapshots, journal })
}

/// Online variant of [`plan_zone_gc`]: the journal plan is produced by the
/// writer thread while it still owns the zone lock.
pub fn plan_online_zone_gc(
    cas: &CasSnapshotStore,
    coordinator: &CommitCoordinator,
    zone: ZoneId,
    policy: ZoneGcPolicy,
) -> Result<ZoneGcPlan, StoreError> {
    let policy = policy.validate()?;
    if coordinator.zone() != zone {
        return Err(StoreError::ZoneMismatch {
            expected: zone,
            actual: coordinator.zone(),
        });
    }

    let snapshots = cas.gc_plan_zone(zone, policy.retain_snapshots)?;
    let journal = if policy.collect_journal && snapshots.retained_durable_lsn != Lsn::ZERO {
        Some(coordinator.gc_plan_sealed_until(snapshots.retained_durable_lsn)?)
    } else {
        None
    };
    Ok(ZoneGcPlan { snapshots, journal })
}

/// Online variant of [`apply_zone_gc`]: the journal plan is executed by the
/// writer thread, so the coordinator can keep appending before and after GC.
/// This is not a cross-backend transaction: snapshot files are removed first,
/// and a failure after that can leave a partially applied plan.
pub fn apply_online_zone_gc(
    cas: &mut CasSnapshotStore,
    coordinator: &CommitCoordinator,
    zone: ZoneId,
    plan: &ZoneGcPlan,
) -> Result<ZoneGcReport, StoreError> {
    if coordinator.zone() != zone {
        return Err(StoreError::ZoneMismatch {
            expected: zone,
            actual: coordinator.zone(),
        });
    }
    let snapshots = cas.apply_zone_plan(zone, &plan.snapshots)?;
    let journal = match &plan.journal {
        Some(journal_plan) => Some(
            coordinator.gc_apply_plan(journal_plan.clone(), plan.snapshots.retained_durable_lsn)?,
        ),
        None => None,
    };
    Ok(ZoneGcReport { snapshots, journal })
}

/// Apply a plan from [`plan_zone_gc`]. Snapshot manifests/chunks are removed
/// first; journal segments are removed only after their plan is re-validated
/// against the retained durable LSN.
pub fn apply_zone_gc(
    cas: &mut CasSnapshotStore,
    journal: &mut SegmentJournal,
    zone: ZoneId,
    plan: &ZoneGcPlan,
) -> Result<ZoneGcReport, StoreError> {
    if journal.zone() != zone {
        return Err(StoreError::ZoneMismatch {
            expected: zone,
            actual: journal.zone(),
        });
    }
    let snapshots = cas.apply_zone_plan(zone, &plan.snapshots)?;
    let journal = match &plan.journal {
        Some(journal_plan) => {
            Some(journal.apply_gc_plan(journal_plan, plan.snapshots.retained_durable_lsn)?)
        }
        None => None,
    };
    Ok(ZoneGcReport { snapshots, journal })
}
