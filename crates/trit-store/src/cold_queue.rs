//! Bounded cold-catalog ingestion queue.
//!
//! The tick path only calls [`ColdCatalogQueue::try_record_snapshot`] or
//! [`ColdCatalogQueue::try_record_journal_gc`], which never touch the database
//! and never block: a full queue returns [`ColdQueueError::Full`]. A single
//! worker thread owns the catalog. [`ColdCatalogQueue::spawn_with_options`]
//! accumulates records into [`crate::ColdBatch`] and flushes on record-count,
//! time, or explicit barrier. [`ColdCatalogQueue::flush`] is the explicit
//! barrier that surfaces database errors.

use std::error::Error;
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::{ColdBatch, ColdCatalog, ColdError, ColdJournalGc, ColdSnapshot};

#[derive(Debug)]
pub enum ColdQueueError {
    Closed,
    Full,
    Catalog(ColdError),
    InvalidOptions(&'static str),
    Thread(String),
}

impl fmt::Display for ColdQueueError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Closed => write!(f, "cold catalog queue is closed"),
            Self::Full => write!(f, "cold catalog queue is full"),
            Self::Catalog(error) => write!(f, "{error}"),
            Self::InvalidOptions(reason) => write!(f, "invalid cold queue options: {reason}"),
            Self::Thread(reason) => write!(f, "cold catalog worker failed: {reason}"),
        }
    }
}

impl Error for ColdQueueError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Catalog(error) => Some(error),
            _ => None,
        }
    }
}

impl From<ColdError> for ColdQueueError {
    fn from(error: ColdError) -> Self {
        Self::Catalog(error)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ColdQueueOptions {
    pub capacity: usize,
    pub max_batch_records: usize,
    pub max_delay: Duration,
}

impl ColdQueueOptions {
    pub fn new(capacity: usize, max_batch_records: usize, max_delay: Duration) -> Self {
        Self {
            capacity,
            max_batch_records,
            max_delay,
        }
    }

    fn validate(self) -> Result<Self, ColdQueueError> {
        if self.capacity == 0 {
            return Err(ColdQueueError::InvalidOptions(
                "catalog queue capacity must be > 0",
            ));
        }
        if self.max_batch_records == 0 {
            return Err(ColdQueueError::InvalidOptions(
                "catalog queue batch size must be > 0",
            ));
        }
        Ok(self)
    }
}

impl Default for ColdQueueOptions {
    fn default() -> Self {
        Self {
            capacity: 256,
            max_batch_records: 64,
            max_delay: Duration::from_millis(8),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ColdQueueMetrics {
    /// Records accepted into the queue.
    pub enqueued: u64,
    /// Records successfully written to the catalog.
    pub written: u64,
    /// Records rejected by the catalog.
    pub failed: u64,
    /// Records rejected because the bounded queue was full.
    pub dropped: u64,
    pub pending: u64,
    pub catalog_alive: bool,
}

#[derive(Default)]
struct QueueMetricsInner {
    enqueued: AtomicU64,
    written: AtomicU64,
    failed: AtomicU64,
    dropped: AtomicU64,
}

enum ColdCommand {
    Snapshot(ColdSnapshot),
    JournalGc(ColdJournalGc),
    Flush {
        reply: mpsc::Sender<Result<(), ColdQueueError>>,
    },
    Shutdown {
        reply: mpsc::Sender<Result<(), ColdQueueError>>,
    },
}

pub struct ColdCatalogQueue {
    tx: Option<SyncSender<ColdCommand>>,
    worker: Option<JoinHandle<()>>,
    metrics: Arc<QueueMetricsInner>,
    catalog_alive: Arc<AtomicBool>,
}

impl ColdCatalogQueue {
    pub fn spawn<C>(catalog: C, capacity: usize) -> Result<Self, ColdQueueError>
    where
        C: ColdCatalog + Send + 'static,
    {
        Self::spawn_with_options(
            catalog,
            ColdQueueOptions {
                capacity,
                max_batch_records: 1,
                max_delay: Duration::ZERO,
            },
        )
    }

    /// Spawn with an explicit batching policy. Records are accumulated until
    /// `max_batch_records`, `max_delay`, or an explicit `flush`/shutdown.
    pub fn spawn_with_options<C>(
        catalog: C,
        options: ColdQueueOptions,
    ) -> Result<Self, ColdQueueError>
    where
        C: ColdCatalog + Send + 'static,
    {
        let options = options.validate()?;
        let (tx, rx) = mpsc::sync_channel(options.capacity);
        let metrics = Arc::new(QueueMetricsInner::default());
        let catalog_alive = Arc::new(AtomicBool::new(true));
        let metrics_for_worker = Arc::clone(&metrics);
        let alive_for_worker = Arc::clone(&catalog_alive);
        let worker = thread::Builder::new()
            .name("trit-cold-catalog".to_string())
            .spawn(move || worker(catalog, rx, metrics_for_worker, alive_for_worker, options))
            .map_err(|error| ColdQueueError::Thread(error.to_string()))?;
        Ok(Self {
            tx: Some(tx),
            worker: Some(worker),
            metrics,
            catalog_alive,
        })
    }

    /// Non-blocking enqueue. Returns `Full` rather than stalling a frame.
    pub fn try_record_snapshot(&self, snapshot: ColdSnapshot) -> Result<(), ColdQueueError> {
        self.try_send(ColdCommand::Snapshot(snapshot))
    }

    /// Non-blocking enqueue. Returns `Full` rather than stalling a frame.
    pub fn try_record_journal_gc(&self, gc: ColdJournalGc) -> Result<(), ColdQueueError> {
        self.try_send(ColdCommand::JournalGc(gc))
    }

    /// Wait until every previously enqueued record has been attempted. Returns
    /// the first catalog error since the last successful flush.
    pub fn flush(&self) -> Result<(), ColdQueueError> {
        let (reply_tx, reply_rx) = mpsc::channel();
        self.send_blocking(ColdCommand::Flush { reply: reply_tx })?;
        reply_rx.recv().map_err(|_| ColdQueueError::Closed)?
    }

    pub fn metrics(&self) -> ColdQueueMetrics {
        let enqueued = self.metrics.enqueued.load(Ordering::Relaxed);
        let written = self.metrics.written.load(Ordering::Relaxed);
        let failed = self.metrics.failed.load(Ordering::Relaxed);
        ColdQueueMetrics {
            enqueued,
            written,
            failed,
            dropped: self.metrics.dropped.load(Ordering::Relaxed),
            pending: enqueued.saturating_sub(written).saturating_sub(failed),
            catalog_alive: self.catalog_alive.load(Ordering::Acquire),
        }
    }

    fn try_send(&self, command: ColdCommand) -> Result<(), ColdQueueError> {
        let tx = self.tx.as_ref().ok_or(ColdQueueError::Closed)?;
        match tx.try_send(command) {
            Ok(()) => {
                self.metrics.enqueued.fetch_add(1, Ordering::Relaxed);
                Ok(())
            }
            Err(TrySendError::Full(_)) => {
                self.metrics.dropped.fetch_add(1, Ordering::Relaxed);
                Err(ColdQueueError::Full)
            }
            Err(TrySendError::Disconnected(_)) => Err(ColdQueueError::Closed),
        }
    }

    fn send_blocking(&self, command: ColdCommand) -> Result<(), ColdQueueError> {
        let tx = self.tx.as_ref().ok_or(ColdQueueError::Closed)?;
        tx.send(command).map_err(|_| ColdQueueError::Closed)
    }
}

impl Drop for ColdCatalogQueue {
    fn drop(&mut self) {
        if let Some(tx) = self.tx.take() {
            let (reply_tx, reply_rx) = mpsc::channel();
            // Never block a shutdown path on a full queue. If shutdown cannot
            // fit, dropping the sender lets the worker drain and then exit.
            if tx
                .try_send(ColdCommand::Shutdown { reply: reply_tx })
                .is_ok()
            {
                let _ = reply_rx.recv_timeout(Duration::from_secs(10));
            }
            drop(tx);
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn worker<C>(
    mut catalog: C,
    rx: Receiver<ColdCommand>,
    metrics: Arc<QueueMetricsInner>,
    alive: Arc<AtomicBool>,
    options: ColdQueueOptions,
) where
    C: ColdCatalog,
{
    let mut first_error: Option<ColdError> = None;
    let mut batch = ColdBatch::new();

    loop {
        let command = if options.max_batch_records > 1 && !options.max_delay.is_zero() {
            match rx.recv_timeout(options.max_delay) {
                Ok(command) => command,
                Err(RecvTimeoutError::Timeout) => {
                    flush_batch(&mut catalog, &mut batch, &metrics, &mut first_error);
                    continue;
                }
                Err(RecvTimeoutError::Disconnected) => {
                    flush_batch(&mut catalog, &mut batch, &metrics, &mut first_error);
                    break;
                }
            }
        } else {
            match rx.recv() {
                Ok(command) => command,
                Err(_) => {
                    flush_batch(&mut catalog, &mut batch, &metrics, &mut first_error);
                    break;
                }
            }
        };

        match command {
            ColdCommand::Snapshot(snapshot) => {
                batch.push_snapshot(snapshot);
                if batch.len() >= options.max_batch_records {
                    flush_batch(&mut catalog, &mut batch, &metrics, &mut first_error);
                }
            }
            ColdCommand::JournalGc(gc) => {
                batch.push_journal_gc(gc);
                if batch.len() >= options.max_batch_records {
                    flush_batch(&mut catalog, &mut batch, &metrics, &mut first_error);
                }
            }
            ColdCommand::Flush { reply } => {
                flush_batch(&mut catalog, &mut batch, &metrics, &mut first_error);
                let result = match first_error.take() {
                    Some(error) => Err(ColdQueueError::Catalog(error)),
                    None => Ok(()),
                };
                let _ = reply.send(result);
            }
            ColdCommand::Shutdown { reply } => {
                flush_batch(&mut catalog, &mut batch, &metrics, &mut first_error);
                let result = match first_error.take() {
                    Some(error) => Err(ColdQueueError::Catalog(error)),
                    None => Ok(()),
                };
                let _ = reply.send(result);
                break;
            }
        }
    }
    alive.store(false, Ordering::Release);
}

fn flush_batch<C>(
    catalog: &mut C,
    batch: &mut ColdBatch,
    metrics: &QueueMetricsInner,
    first_error: &mut Option<ColdError>,
) where
    C: ColdCatalog,
{
    if batch.is_empty() {
        return;
    }

    let records = batch.len() as u64;
    match catalog.record_batch(batch) {
        Ok(()) => {
            metrics.written.fetch_add(records, Ordering::Relaxed);
        }
        Err(error) => {
            metrics.failed.fetch_add(records, Ordering::Relaxed);
            if first_error.is_none() {
                *first_error = Some(error);
            }
        }
    }
    batch.clear();
}
