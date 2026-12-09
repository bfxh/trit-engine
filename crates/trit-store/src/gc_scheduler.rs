//! Background GC scheduling for one zone.
//!
//! The scheduler is deliberately small: it decides *when* to run the existing
//! online zone GC, and it never invents a second journal writer. A foreground
//! `GcScheduler::poll` is available for callers that already own a maintenance
//! thread; `GcSchedulerHandle::spawn` is the convenient background wrapper.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use trit_kernel::ZoneId;

use crate::{
    apply_online_zone_gc, plan_online_zone_gc, CasSnapshotStore, CommitCoordinator, JournalUsage,
    StoreError, ZoneGcPlan, ZoneGcPolicy, ZoneGcReport,
};

/// When the background scheduler should act. Thresholds are tripwires, not
/// target sizes: GC still keeps `zone.retain_snapshots` snapshots.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GcSchedulePolicy {
    pub interval: Duration,
    pub zone: ZoneGcPolicy,
    /// Trigger when the zone has more snapshots than this.
    pub max_snapshots: usize,
    /// Trigger when the journal footprint exceeds this many bytes.
    pub max_journal_bytes: u64,
    /// Do not apply a plan that would reclaim less than this.
    pub min_reclaim_bytes: u64,
    /// `false` means plan-only; useful for observing trigger behavior.
    pub apply: bool,
}

impl Default for GcSchedulePolicy {
    fn default() -> Self {
        Self {
            interval: Duration::from_secs(30),
            zone: ZoneGcPolicy::default(),
            max_snapshots: 8,
            max_journal_bytes: 256 * 1024 * 1024,
            min_reclaim_bytes: 0,
            apply: true,
        }
    }
}

impl GcSchedulePolicy {
    fn validate(self) -> Result<Self, StoreError> {
        if self.interval.is_zero() {
            return Err(StoreError::InvalidOptions(
                "GC schedule interval must be greater than zero",
            ));
        }
        let zone = self.zone.validate()?;
        if self.max_snapshots <= zone.retain_snapshots {
            return Err(StoreError::InvalidOptions(
                "GC schedule max_snapshots must exceed retain_snapshots",
            ));
        }
        if self.max_journal_bytes == 0 {
            return Err(StoreError::InvalidOptions(
                "GC schedule max_journal_bytes must be greater than zero",
            ));
        }
        Ok(Self { zone, ..self })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GcTrigger {
    SnapshotCount,
    JournalBytes,
    Both,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GcRunReport {
    pub trigger: GcTrigger,
    pub snapshots_before: usize,
    pub journal_before: JournalUsage,
    pub plan: ZoneGcPlan,
    pub applied: Option<ZoneGcReport>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GcSchedulerMetrics {
    pub polls: u64,
    pub pressure_events: u64,
    pub planned: u64,
    pub applied: u64,
    pub skipped: u64,
    pub errors: u64,
    pub bytes_removed: u64,
}

/// Foreground scheduler. `poll` is rate-limited by `interval`; the caller owns
/// the maintenance cadence and the CAS store's `&mut` borrow.
pub struct GcScheduler {
    policy: GcSchedulePolicy,
    last_check: Option<Instant>,
    metrics: GcSchedulerMetrics,
}

impl GcScheduler {
    pub fn new(policy: GcSchedulePolicy) -> Result<Self, StoreError> {
        Ok(Self {
            policy: policy.validate()?,
            last_check: None,
            metrics: GcSchedulerMetrics::default(),
        })
    }

    pub fn policy(&self) -> GcSchedulePolicy {
        self.policy
    }

    pub fn metrics(&self) -> GcSchedulerMetrics {
        self.metrics
    }

    /// Returns `Some` only when a plan was produced. Nothing is deleted when
    /// `policy.apply == false`.
    pub fn poll(
        &mut self,
        cas: &mut CasSnapshotStore,
        coordinator: &CommitCoordinator,
        zone: ZoneId,
        now: Instant,
    ) -> Result<Option<GcRunReport>, StoreError> {
        self.metrics.polls = self.metrics.polls.saturating_add(1);
        if coordinator.zone() != zone {
            return Err(StoreError::ZoneMismatch {
                expected: zone,
                actual: coordinator.zone(),
            });
        }
        if let Some(last) = self.last_check {
            if now.saturating_duration_since(last) < self.policy.interval {
                self.metrics.skipped = self.metrics.skipped.saturating_add(1);
                return Ok(None);
            }
        }
        self.last_check = Some(now);

        let snapshots_before = cas.list(zone)?.len();
        let journal_before = coordinator.journal_usage()?;
        let over_snapshots = snapshots_before > self.policy.max_snapshots;
        let over_journal = journal_before.bytes > self.policy.max_journal_bytes;
        let trigger = match (over_snapshots, over_journal) {
            (true, true) => GcTrigger::Both,
            (true, false) => GcTrigger::SnapshotCount,
            (false, true) => GcTrigger::JournalBytes,
            (false, false) => {
                self.metrics.skipped = self.metrics.skipped.saturating_add(1);
                return Ok(None);
            }
        };
        self.metrics.pressure_events = self.metrics.pressure_events.saturating_add(1);

        let plan = plan_online_zone_gc(cas, coordinator, zone, self.policy.zone)?;
        let reclaimable = plan.bytes_removed();
        if plan.is_empty() || reclaimable < self.policy.min_reclaim_bytes {
            self.metrics.skipped = self.metrics.skipped.saturating_add(1);
            return Ok(None);
        }
        self.metrics.planned = self.metrics.planned.saturating_add(1);

        let applied = if self.policy.apply {
            let report = apply_online_zone_gc(cas, coordinator, zone, &plan)?;
            self.metrics.applied = self.metrics.applied.saturating_add(1);
            self.metrics.bytes_removed = self.metrics.bytes_removed.saturating_add(reclaimable);
            Some(report)
        } else {
            None
        };

        Ok(Some(GcRunReport {
            trigger,
            snapshots_before,
            journal_before,
            plan,
            applied,
        }))
    }
}

/// Background handle. The scheduler owns no store; it borrows the shared CAS
/// through a mutex so snapshot writes and GC cannot race each other.
pub struct GcSchedulerHandle {
    tx: Option<mpsc::Sender<()>>,
    join: Option<JoinHandle<()>>,
    metrics: Arc<Mutex<GcSchedulerMetrics>>,
    last_report: Arc<Mutex<Option<GcRunReport>>>,
    last_error: Arc<Mutex<Option<String>>>,
    running: Arc<AtomicBool>,
}

impl GcSchedulerHandle {
    pub fn spawn(
        cas: Arc<Mutex<CasSnapshotStore>>,
        coordinator: Arc<CommitCoordinator>,
        zone: ZoneId,
        policy: GcSchedulePolicy,
    ) -> Result<Self, StoreError> {
        let mut scheduler = GcScheduler::new(policy)?;
        if coordinator.zone() != zone {
            return Err(StoreError::ZoneMismatch {
                expected: zone,
                actual: coordinator.zone(),
            });
        }

        let (tx, rx) = mpsc::channel();
        let metrics = Arc::new(Mutex::new(GcSchedulerMetrics::default()));
        let last_report = Arc::new(Mutex::new(None));
        let last_error = Arc::new(Mutex::new(None));
        let running = Arc::new(AtomicBool::new(true));

        let metrics_for_thread = Arc::clone(&metrics);
        let report_for_thread = Arc::clone(&last_report);
        let error_for_thread = Arc::clone(&last_error);
        let running_for_thread = Arc::clone(&running);
        let interval = scheduler.policy.interval;

        let join = thread::Builder::new()
            .name("trit-zone-gc".to_string())
            .spawn(move || {
                loop {
                    if !running_for_thread.load(Ordering::Acquire) {
                        break;
                    }
                    {
                        let mut cas = cas.lock().unwrap_or_else(PoisonError::into_inner);
                        match scheduler.poll(&mut cas, &coordinator, zone, Instant::now()) {
                            Ok(report) => {
                                if report.is_some() {
                                    *report_for_thread
                                        .lock()
                                        .unwrap_or_else(PoisonError::into_inner) = report;
                                }
                                *error_for_thread
                                    .lock()
                                    .unwrap_or_else(PoisonError::into_inner) = None;
                                *metrics_for_thread
                                    .lock()
                                    .unwrap_or_else(PoisonError::into_inner) = scheduler.metrics();
                            }
                            Err(error) => {
                                let mut current = scheduler.metrics();
                                current.errors = current.errors.saturating_add(1);
                                *metrics_for_thread
                                    .lock()
                                    .unwrap_or_else(PoisonError::into_inner) = current;
                                *error_for_thread
                                    .lock()
                                    .unwrap_or_else(PoisonError::into_inner) =
                                    Some(error.to_string());
                            }
                        }
                    }
                    match rx.recv_timeout(interval) {
                        Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                        Err(mpsc::RecvTimeoutError::Timeout) => continue,
                    }
                }
                running_for_thread.store(false, Ordering::Release);
            })
            .map_err(StoreError::ThreadSpawn)?;

        Ok(Self {
            tx: Some(tx),
            join: Some(join),
            metrics,
            last_report,
            last_error,
            running,
        })
    }

    pub fn metrics(&self) -> GcSchedulerMetrics {
        *self.metrics.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn last_report(&self) -> Option<GcRunReport> {
        self.last_report
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub fn last_error(&self) -> Option<String> {
        self.last_error
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::Acquire)
    }

    /// Stop and join. Do not call this while holding the shared CAS lock.
    pub fn stop(mut self) {
        self.running.store(false, Ordering::Release);
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(());
        }
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

impl Drop for GcSchedulerHandle {
    fn drop(&mut self) {
        self.running.store(false, Ordering::Release);
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(());
        }
        // Detach rather than join: Drop may run while the caller still holds
        // the CAS lock. `stop()` is the deterministic path.
        self.join.take();
    }
}
