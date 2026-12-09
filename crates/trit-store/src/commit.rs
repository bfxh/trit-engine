//! Async commit coordinator for the hot journal.
//!
//! There are two background threads:
//! - writer: owns the `SegmentJournal`, writes with `Buffered`, assigns LSNs,
//!   and never performs `sync_data`;
//! - syncer: owns a sync handle to the current segment, coalesces dirty
//!   windows, and advances `durable_lsn`.
//!
//! Producers wait only for LSN assignment. `durable_lsn` may lag
//! `written_lsn`; `flush()` is the explicit barrier.
//!
//! This is deliberately not a general transaction manager. It provides
//! group-commit and backpressure, not MVCC, rollback, or multi-writer.

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use trit_kernel::ZoneId;

use crate::journal::JournalSyncHandle;
use crate::snapshot::SnapshotMeta;
use crate::{
    AppendResult, JournalGcPlan, JournalGcReport, JournalOptions, JournalStore, JournalUsage, Lsn,
    SegmentJournal, StoreError, SyncPolicy,
};

#[derive(Clone, Copy, Debug)]
pub struct CommitOptions {
    /// Flush after this many records since the last durable point.
    pub max_batch_records: usize,
    /// Flush after this much wall time since the last durable point.
    pub max_delay: Duration,
    /// Bounded ingress queue. Producers block when the writer is behind.
    pub queue_capacity: usize,
    /// Maximum payload bytes accepted in one append command.
    pub max_batch_bytes: usize,
    /// Test hook: fail the N-th `sync_data` call. `None` disables injection.
    pub fail_sync_at: Option<u64>,
}

impl Default for CommitOptions {
    fn default() -> Self {
        Self {
            max_batch_records: 4096,
            max_delay: Duration::from_millis(8),
            queue_capacity: 1024,
            max_batch_bytes: 8 * 1024 * 1024,
            fail_sync_at: None,
        }
    }
}

impl CommitOptions {
    fn validate(self) -> Result<Self, StoreError> {
        if self.max_batch_records == 0 {
            return Err(StoreError::InvalidOptions("max_batch_records must be > 0"));
        }
        if self.max_delay.is_zero() {
            return Err(StoreError::InvalidOptions("max_delay must be > 0"));
        }
        if self.queue_capacity == 0 {
            return Err(StoreError::InvalidOptions("queue_capacity must be > 0"));
        }
        if self.max_batch_bytes == 0 {
            return Err(StoreError::InvalidOptions("max_batch_bytes must be > 0"));
        }
        Ok(self)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CommitMetrics {
    pub batches: u64,
    pub records: u64,
    pub bytes: u64,
    pub syncs: u64,
    pub sync_nanoseconds: u64,
    pub queued_commands: u64,
    pub completed_commands: u64,
    pub pending_commands: u64,
    pub sync_alive: bool,
}

#[derive(Default)]
struct MetricsInner {
    batches: AtomicU64,
    records: AtomicU64,
    bytes: AtomicU64,
    syncs: AtomicU64,
    sync_nanoseconds: AtomicU64,
    enqueued: AtomicU64,
    completed: AtomicU64,
}

enum Command {
    Append {
        payloads: Vec<Vec<u8>>,
        reply: mpsc::Sender<Result<AppendResult, StoreError>>,
    },
    Flush {
        reply: mpsc::Sender<Result<Lsn, StoreError>>,
    },
    SnapshotMeta {
        reply: mpsc::Sender<Result<SnapshotMeta, StoreError>>,
    },
    GcSealed {
        durable_lsn: Lsn,
        reply: mpsc::Sender<Result<JournalGcReport, StoreError>>,
    },
    GcPlanSealed {
        durable_lsn: Lsn,
        reply: mpsc::Sender<Result<JournalGcPlan, StoreError>>,
    },
    GcApplyPlan {
        plan: JournalGcPlan,
        covered_through: Lsn,
        reply: mpsc::Sender<Result<JournalGcReport, StoreError>>,
    },
    JournalUsage {
        reply: mpsc::Sender<Result<JournalUsage, StoreError>>,
    },
    Shutdown {
        reply: mpsc::Sender<Result<Lsn, StoreError>>,
    },
}

enum SyncCommand {
    Dirty,
    Flush {
        reply: mpsc::Sender<Result<Lsn, StoreError>>,
    },
    Shutdown {
        reply: mpsc::Sender<Result<Lsn, StoreError>>,
    },
}

pub struct CommitCoordinator {
    tx: Option<SyncSender<Command>>,
    writer: Option<JoinHandle<()>>,
    syncer: Option<JoinHandle<()>>,
    zone: ZoneId,
    written: Arc<AtomicU64>,
    durable: Arc<AtomicU64>,
    sync_alive: Arc<AtomicBool>,
    max_batch_bytes: usize,
    metrics: Arc<MetricsInner>,
}

impl CommitCoordinator {
    pub fn open(
        root: impl AsRef<Path>,
        zone: ZoneId,
        journal_options: JournalOptions,
        commit_options: CommitOptions,
    ) -> Result<Self, StoreError> {
        let commit_options = commit_options.validate()?;
        let root = root.as_ref().to_path_buf();
        let journal = SegmentJournal::open(&root, zone, journal_options)?;
        let sync_handle = journal.sync_handle();
        let latest = journal.latest_lsn();
        let written = Arc::new(AtomicU64::new(latest.get()));
        let durable = Arc::new(AtomicU64::new(latest.get()));
        let sync_alive = Arc::new(AtomicBool::new(true));
        let metrics = Arc::new(MetricsInner::default());

        let (sync_tx, sync_rx) = mpsc::sync_channel(64);
        let written_for_syncer = Arc::clone(&written);
        let durable_for_syncer = Arc::clone(&durable);
        let alive_for_syncer = Arc::clone(&sync_alive);
        let metrics_for_syncer = Arc::clone(&metrics);
        let syncer = thread::Builder::new()
            .name("trit-commit-sync".to_string())
            .spawn(move || {
                syncer(
                    sync_handle,
                    sync_rx,
                    commit_options,
                    written_for_syncer,
                    durable_for_syncer,
                    alive_for_syncer,
                    metrics_for_syncer,
                )
            })
            .map_err(|source| StoreError::Io {
                path: root.clone(),
                source,
            })?;

        let (tx, rx) = mpsc::sync_channel(commit_options.queue_capacity);
        let written_for_writer = Arc::clone(&written);
        let durable_for_writer = Arc::clone(&durable);
        let alive_for_writer = Arc::clone(&sync_alive);
        let metrics_for_writer = Arc::clone(&metrics);
        let writer = thread::Builder::new()
            .name("trit-commit-write".to_string())
            .spawn(move || {
                writer(
                    journal,
                    rx,
                    sync_tx,
                    written_for_writer,
                    durable_for_writer,
                    alive_for_writer,
                    metrics_for_writer,
                    commit_options,
                )
            });

        let writer = match writer {
            Ok(handle) => handle,
            Err(source) => {
                let _ = syncer.join();
                return Err(StoreError::Io { path: root, source });
            }
        };

        Ok(Self {
            tx: Some(tx),
            writer: Some(writer),
            syncer: Some(syncer),
            zone,
            written,
            durable,
            sync_alive,
            max_batch_bytes: commit_options.max_batch_bytes,
            metrics,
        })
    }

    pub fn append_batch(&self, payloads: &[&[u8]]) -> Result<AppendResult, StoreError> {
        if payloads.is_empty() {
            return Err(StoreError::EmptyBatch);
        }
        let bytes = payloads
            .iter()
            .map(|payload| payload.len())
            .fold(0_usize, usize::saturating_add);
        if bytes > self.max_batch_bytes {
            return Err(StoreError::BatchTooLarge {
                len: bytes as u64,
                max: self.max_batch_bytes as u64,
            });
        }
        let owned = payloads.iter().map(|payload| payload.to_vec()).collect();
        let (reply_tx, reply_rx) = mpsc::channel();
        self.send(Command::Append {
            payloads: owned,
            reply: reply_tx,
        })?;
        reply_rx.recv().map_err(|_| StoreError::CoordinatorClosed)?
    }

    pub fn append(&self, payload: &[u8]) -> Result<AppendResult, StoreError> {
        self.append_batch(&[payload])
    }

    /// Force a durable point and wait for it. Intended for checkpoint,
    /// graceful shutdown, and tests, not the 60 Hz hot path.
    pub fn flush(&self) -> Result<Lsn, StoreError> {
        let (reply_tx, reply_rx) = mpsc::channel();
        self.send(Command::Flush { reply: reply_tx })?;
        reply_rx.recv().map_err(|_| StoreError::CoordinatorClosed)?
    }

    pub fn zone(&self) -> ZoneId {
        self.zone
    }

    /// Highest LSN assigned to the writer. It may not be durable yet.
    pub fn written_lsn(&self) -> Lsn {
        Lsn::new(self.written.load(Ordering::Acquire))
    }

    /// Highest LSN known to have been `sync_data`-ed.
    pub fn durable_lsn(&self) -> Lsn {
        Lsn::new(self.durable.load(Ordering::Acquire))
    }

    /// Build a snapshot manifest while the writer thread still owns the
    /// exclusive zone lock. The returned manifest is pinned to the durable
    /// point observed by the writer.
    pub fn snapshot_meta(&self) -> Result<SnapshotMeta, StoreError> {
        let (reply_tx, reply_rx) = mpsc::channel();
        self.send(Command::SnapshotMeta { reply: reply_tx })?;
        reply_rx.recv().map_err(|_| StoreError::CoordinatorClosed)?
    }

    /// Delete sealed journal segments while the writer stays alive. The caller
    /// must already have a durable snapshot covering `durable_lsn`.
    pub fn gc_sealed_until(&self, durable_lsn: Lsn) -> Result<JournalGcReport, StoreError> {
        let (reply_tx, reply_rx) = mpsc::channel();
        self.send(Command::GcSealed {
            durable_lsn,
            reply: reply_tx,
        })?;
        reply_rx.recv().map_err(|_| StoreError::CoordinatorClosed)?
    }

    /// Plan journal GC while the writer still holds the exclusive zone lock.
    /// This is read-only; the returned plan can be reviewed before applying.
    pub fn gc_plan_sealed_until(&self, durable_lsn: Lsn) -> Result<JournalGcPlan, StoreError> {
        let (reply_tx, reply_rx) = mpsc::channel();
        self.send(Command::GcPlanSealed {
            durable_lsn,
            reply: reply_tx,
        })?;
        reply_rx.recv().map_err(|_| StoreError::CoordinatorClosed)?
    }

    /// Apply an exact journal GC plan while the writer stays alive. The writer
    /// re-checks sealed status and the covered durable LSN before deleting.
    pub fn gc_apply_plan(
        &self,
        plan: JournalGcPlan,
        covered_through: Lsn,
    ) -> Result<JournalGcReport, StoreError> {
        let (reply_tx, reply_rx) = mpsc::channel();
        self.send(Command::GcApplyPlan {
            plan,
            covered_through,
            reply: reply_tx,
        })?;
        reply_rx.recv().map_err(|_| StoreError::CoordinatorClosed)?
    }

    /// Current journal segment count and byte footprint, measured by the
    /// writer thread. Used by GC scheduling decisions.
    pub fn journal_usage(&self) -> Result<JournalUsage, StoreError> {
        let (reply_tx, reply_rx) = mpsc::channel();
        self.send(Command::JournalUsage { reply: reply_tx })?;
        reply_rx.recv().map_err(|_| StoreError::CoordinatorClosed)?
    }

    pub fn metrics(&self) -> CommitMetrics {
        CommitMetrics {
            batches: self.metrics.batches.load(Ordering::Relaxed),
            records: self.metrics.records.load(Ordering::Relaxed),
            bytes: self.metrics.bytes.load(Ordering::Relaxed),
            syncs: self.metrics.syncs.load(Ordering::Relaxed),
            sync_nanoseconds: self.metrics.sync_nanoseconds.load(Ordering::Relaxed),
            queued_commands: self.metrics.enqueued.load(Ordering::Relaxed),
            completed_commands: self.metrics.completed.load(Ordering::Relaxed),
            pending_commands: self
                .metrics
                .enqueued
                .load(Ordering::Relaxed)
                .saturating_sub(self.metrics.completed.load(Ordering::Relaxed)),
            sync_alive: self.sync_alive.load(Ordering::Acquire),
        }
    }

    fn send(&self, command: Command) -> Result<(), StoreError> {
        let tx = self.tx.as_ref().ok_or(StoreError::CoordinatorClosed)?;
        self.metrics.enqueued.fetch_add(1, Ordering::Relaxed);
        match tx.send(command) {
            Ok(()) => Ok(()),
            Err(_) => {
                self.metrics.enqueued.fetch_sub(1, Ordering::Relaxed);
                Err(StoreError::CoordinatorClosed)
            }
        }
    }
}

impl Drop for CommitCoordinator {
    fn drop(&mut self) {
        if let Some(tx) = self.tx.take() {
            let (reply_tx, reply_rx) = mpsc::channel();
            if tx.send(Command::Shutdown { reply: reply_tx }).is_ok() {
                let _ = reply_rx.recv_timeout(Duration::from_secs(10));
            }
        }
        if let Some(writer) = self.writer.take() {
            let _ = writer.join();
        }
        if let Some(syncer) = self.syncer.take() {
            let _ = syncer.join();
        }
    }
}

#[allow(clippy::too_many_arguments)]
// Writer thread owns the journal plus its shared counters/sync channel; a
// context struct would only move the same fields behind one more allocation.
fn writer(
    mut journal: SegmentJournal,
    rx: Receiver<Command>,
    sync_tx: SyncSender<SyncCommand>,
    written: Arc<AtomicU64>,
    durable: Arc<AtomicU64>,
    sync_alive: Arc<AtomicBool>,
    metrics: Arc<MetricsInner>,
    options: CommitOptions,
) {
    loop {
        let command = match rx.recv() {
            Ok(command) => command,
            Err(_) => break,
        };
        metrics.completed.fetch_add(1, Ordering::Relaxed);
        match command {
            Command::Append { payloads, reply } => {
                let refs: Vec<&[u8]> = payloads.iter().map(Vec::as_slice).collect();
                match journal.append_batch(&refs, SyncPolicy::Buffered) {
                    Ok(result) => {
                        metrics.batches.fetch_add(1, Ordering::Relaxed);
                        metrics
                            .records
                            .fetch_add(payloads.len() as u64, Ordering::Relaxed);
                        metrics.bytes.fetch_add(
                            payloads.iter().map(|payload| payload.len() as u64).sum(),
                            Ordering::Relaxed,
                        );
                        written.store(result.last.get(), Ordering::Release);
                        if !sync_alive.load(Ordering::Acquire) {
                            let _ = reply.send(Err(StoreError::CoordinatorClosed));
                            break;
                        }

                        let pending = written
                            .load(Ordering::Acquire)
                            .saturating_sub(durable.load(Ordering::Acquire));
                        if pending >= options.max_batch_records as u64 {
                            match sync_tx.try_send(SyncCommand::Dirty) {
                                Ok(()) | Err(TrySendError::Full(_)) => {}
                                Err(TrySendError::Disconnected(_)) => {
                                    let _ = reply.send(Err(StoreError::CoordinatorClosed));
                                    break;
                                }
                            }
                        }
                        let _ = reply.send(Ok(result));
                    }
                    Err(error) => {
                        let _ = reply.send(Err(error));
                        break;
                    }
                }
            }
            Command::Flush { reply } => match flush_syncer(&sync_tx) {
                Ok(lsn) => {
                    let _ = reply.send(Ok(lsn));
                }
                Err(error) => {
                    let _ = reply.send(Err(error));
                    break;
                }
            },
            Command::SnapshotMeta { reply } => {
                let durable_lsn = Lsn::new(durable.load(Ordering::Acquire));
                let result = journal.snapshot_meta(durable_lsn);
                let _ = reply.send(result);
            }
            Command::GcSealed { durable_lsn, reply } => {
                let result = journal.gc_sealed_until(durable_lsn);
                let _ = reply.send(result);
            }
            Command::GcPlanSealed { durable_lsn, reply } => {
                let result = journal.gc_plan_until(durable_lsn);
                let _ = reply.send(result);
            }
            Command::GcApplyPlan {
                plan,
                covered_through,
                reply,
            } => {
                let result = journal.apply_gc_plan(&plan, covered_through);
                let _ = reply.send(result);
            }
            Command::JournalUsage { reply } => {
                let result = journal.usage();
                let _ = reply.send(result);
            }
            Command::Shutdown { reply } => {
                let result = shutdown_syncer(&sync_tx);
                let _ = reply.send(result);
                break;
            }
        }
    }
}

fn syncer(
    handle: JournalSyncHandle,
    rx: Receiver<SyncCommand>,
    options: CommitOptions,
    written: Arc<AtomicU64>,
    durable: Arc<AtomicU64>,
    sync_alive: Arc<AtomicBool>,
    metrics: Arc<MetricsInner>,
) {
    let mut deadline = Instant::now() + options.max_delay;
    let mut sync_calls = 0u64;

    loop {
        let timeout = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(timeout) {
            Ok(SyncCommand::Dirty) => {
                if sync_once_metered(
                    &handle,
                    &written,
                    &durable,
                    &metrics,
                    &mut sync_calls,
                    options.fail_sync_at,
                )
                .is_err()
                {
                    break;
                }
                deadline = Instant::now() + options.max_delay;
            }
            Ok(SyncCommand::Flush { reply }) => match sync_once_metered(
                &handle,
                &written,
                &durable,
                &metrics,
                &mut sync_calls,
                options.fail_sync_at,
            ) {
                Ok(lsn) => {
                    deadline = Instant::now() + options.max_delay;
                    let _ = reply.send(Ok(lsn));
                }
                Err(error) => {
                    let _ = reply.send(Err(error));
                    break;
                }
            },
            Ok(SyncCommand::Shutdown { reply }) => {
                let result = sync_once_metered(
                    &handle,
                    &written,
                    &durable,
                    &metrics,
                    &mut sync_calls,
                    options.fail_sync_at,
                );
                let _ = reply.send(result);
                break;
            }
            Err(RecvTimeoutError::Timeout) => {
                if written.load(Ordering::Acquire) > durable.load(Ordering::Acquire)
                    && sync_once_metered(
                        &handle,
                        &written,
                        &durable,
                        &metrics,
                        &mut sync_calls,
                        options.fail_sync_at,
                    )
                    .is_err()
                {
                    break;
                }
                deadline = Instant::now() + options.max_delay;
            }
            Err(RecvTimeoutError::Disconnected) => {
                if written.load(Ordering::Acquire) > durable.load(Ordering::Acquire) {
                    let _ = sync_once_metered(
                        &handle,
                        &written,
                        &durable,
                        &metrics,
                        &mut sync_calls,
                        options.fail_sync_at,
                    );
                }
                break;
            }
        }
    }

    sync_alive.store(false, Ordering::Release);
}

fn flush_syncer(sync_tx: &SyncSender<SyncCommand>) -> Result<Lsn, StoreError> {
    let (reply_tx, reply_rx) = mpsc::channel();
    sync_tx
        .send(SyncCommand::Flush { reply: reply_tx })
        .map_err(|_| StoreError::CoordinatorClosed)?;
    reply_rx.recv().map_err(|_| StoreError::CoordinatorClosed)?
}

fn shutdown_syncer(sync_tx: &SyncSender<SyncCommand>) -> Result<Lsn, StoreError> {
    let (reply_tx, reply_rx) = mpsc::channel();
    sync_tx
        .send(SyncCommand::Shutdown { reply: reply_tx })
        .map_err(|_| StoreError::CoordinatorClosed)?;
    reply_rx.recv().map_err(|_| StoreError::CoordinatorClosed)?
}

fn sync_once_metered(
    handle: &JournalSyncHandle,
    written: &AtomicU64,
    durable: &AtomicU64,
    metrics: &MetricsInner,
    sync_calls: &mut u64,
    fail_sync_at: Option<u64>,
) -> Result<Lsn, StoreError> {
    *sync_calls = u64::saturating_add(*sync_calls, 1);
    let started = Instant::now();
    metrics.syncs.fetch_add(1, Ordering::Relaxed);
    let result = if fail_sync_at.is_some_and(|limit| *sync_calls >= limit) {
        Err(StoreError::SyncInjected)
    } else {
        sync_once(handle, written, durable)
    };
    metrics.sync_nanoseconds.fetch_add(
        started.elapsed().as_nanos().min(u128::from(u64::MAX)) as u64,
        Ordering::Relaxed,
    );
    result
}

fn sync_once(
    handle: &JournalSyncHandle,
    written: &AtomicU64,
    durable: &AtomicU64,
) -> Result<Lsn, StoreError> {
    // Capture the target BEFORE fsync. Writes that land during the sync are
    // not claimed as durable; the next window picks them up.
    let target = Lsn::new(written.load(Ordering::Acquire));
    handle.sync_data()?;
    durable.store(target.get(), Ordering::Release);
    Ok(target)
}
