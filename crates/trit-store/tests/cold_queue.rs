use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use trit_kernel::ZoneId;
use trit_store::{
    ColdBatch, ColdCatalog, ColdCatalogQueue, ColdError, ColdJournalGc, ColdQueueError,
    ColdQueueOptions, ColdSnapshot, Lsn, SnapshotId,
};

#[derive(Clone, Default)]
struct Recorder {
    snapshots: Arc<Mutex<Vec<ColdSnapshot>>>,
    journal_gc: Arc<Mutex<Vec<ColdJournalGc>>>,
    batch_sizes: Arc<Mutex<Vec<usize>>>,
}

struct RecordingCatalog {
    recorder: Recorder,
    fail_first: bool,
}

impl ColdCatalog for RecordingCatalog {
    fn record_snapshot(&mut self, snapshot: &ColdSnapshot) -> Result<(), ColdError> {
        if self.fail_first {
            self.fail_first = false;
            return Err(ColdError::Db("injected catalog failure".into()));
        }
        self.recorder
            .snapshots
            .lock()
            .expect("snapshot recorder")
            .push(snapshot.clone());
        Ok(())
    }

    fn list_snapshots(&self, _zone: ZoneId, _limit: usize) -> Result<Vec<ColdSnapshot>, ColdError> {
        Ok(self
            .recorder
            .snapshots
            .lock()
            .expect("snapshot recorder")
            .clone())
    }

    fn record_journal_gc(&mut self, gc: &ColdJournalGc) -> Result<(), ColdError> {
        self.recorder
            .journal_gc
            .lock()
            .expect("gc recorder")
            .push(gc.clone());
        Ok(())
    }

    fn record_batch(&mut self, batch: &ColdBatch) -> Result<(), ColdError> {
        self.recorder
            .batch_sizes
            .lock()
            .expect("batch recorder")
            .push(batch.len());
        for snapshot in &batch.snapshots {
            self.record_snapshot(snapshot)?;
        }
        for gc in &batch.journal_gc {
            self.record_journal_gc(gc)?;
        }
        Ok(())
    }
}

fn snapshot(zone: ZoneId, id: u64, durable: u64, backend: &str) -> ColdSnapshot {
    ColdSnapshot {
        zone,
        id: SnapshotId::new(id),
        durable_lsn: Lsn::new(durable),
        created_unix_ms: 1_700_000_000_000,
        backend: backend.to_string(),
    }
}

#[test]
fn cold_queue_records_off_thread_and_flushes() {
    let zone = ZoneId::new(51);
    let recorder = Recorder::default();
    let queue = ColdCatalogQueue::spawn(
        RecordingCatalog {
            recorder: recorder.clone(),
            fail_first: false,
        },
        16,
    )
    .expect("spawn queue");

    queue
        .try_record_snapshot(snapshot(zone, 1, 10, "file-v3"))
        .expect("enqueue snapshot");
    queue
        .try_record_snapshot(snapshot(zone, 2, 20, "cas-v2"))
        .expect("enqueue snapshot");
    queue
        .try_record_journal_gc(ColdJournalGc {
            zone,
            through_lsn: Lsn::new(20),
            segments_removed: 3,
            bytes_removed: 4096,
            created_unix_ms: 1_700_000_000_001,
        })
        .expect("enqueue gc");

    assert_eq!(queue.metrics().enqueued, 3);
    queue.flush().expect("flush");

    let metrics = queue.metrics();
    assert_eq!(metrics.enqueued, 3);
    assert_eq!(metrics.written, 3);
    assert_eq!(metrics.failed, 0);
    assert_eq!(metrics.pending, 0);
    assert!(metrics.catalog_alive);

    let snapshots = recorder.snapshots.lock().expect("snapshot recorder");
    assert_eq!(snapshots.len(), 2);
    assert_eq!(snapshots[0].backend, "file-v3");
    assert_eq!(snapshots[1].backend, "cas-v2");
    assert_eq!(
        recorder.journal_gc.lock().expect("gc recorder")[0].through_lsn,
        Lsn::new(20)
    );
}

#[test]
fn cold_queue_surfaces_catalog_error_on_flush() {
    let zone = ZoneId::new(52);
    let recorder = Recorder::default();
    let queue = ColdCatalogQueue::spawn(
        RecordingCatalog {
            recorder,
            fail_first: true,
        },
        4,
    )
    .expect("spawn queue");

    queue
        .try_record_snapshot(snapshot(zone, 1, 10, "file-v3"))
        .expect("enqueue");
    assert!(matches!(
        queue.flush(),
        Err(ColdQueueError::Catalog(ColdError::Db(_)))
    ));

    let metrics = queue.metrics();
    // The failed attempt is counted, not silently treated as written.
    assert_eq!(metrics.failed, 1);
    assert_eq!(metrics.pending, 0);
    assert!(metrics.catalog_alive);
}

struct BlockingCatalog {
    entered: Sender<()>,
    release: Receiver<()>,
    blocked: bool,
}

impl ColdCatalog for BlockingCatalog {
    fn record_snapshot(&mut self, _snapshot: &ColdSnapshot) -> Result<(), ColdError> {
        if self.blocked {
            self.blocked = false;
            self.entered.send(()).expect("signal entered");
            self.release.recv().expect("release worker");
        }
        Ok(())
    }

    fn list_snapshots(&self, _zone: ZoneId, _limit: usize) -> Result<Vec<ColdSnapshot>, ColdError> {
        Ok(Vec::new())
    }

    fn record_journal_gc(&mut self, _gc: &ColdJournalGc) -> Result<(), ColdError> {
        Ok(())
    }
}

#[test]
fn cold_queue_returns_full_instead_of_blocking_the_caller() {
    let zone = ZoneId::new(53);
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let queue = ColdCatalogQueue::spawn(
        BlockingCatalog {
            entered: entered_tx,
            release: release_rx,
            blocked: true,
        },
        1,
    )
    .expect("spawn queue");

    queue
        .try_record_snapshot(snapshot(zone, 1, 10, "file-v3"))
        .expect("first record");
    entered_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("worker enters catalog");

    // The worker is blocked inside the first record. One more record fits the
    // channel; the third must fail immediately instead of waiting for the DB.
    queue
        .try_record_snapshot(snapshot(zone, 2, 20, "file-v3"))
        .expect("second record fits");
    assert!(matches!(
        queue.try_record_snapshot(snapshot(zone, 3, 30, "file-v3")),
        Err(ColdQueueError::Full)
    ));
    assert_eq!(queue.metrics().dropped, 1);

    release_tx.send(()).expect("release worker");
    queue.flush().expect("flush");
    assert_eq!(queue.metrics().written, 2);
}

#[test]
fn cold_queue_flushes_batch_on_max_delay() {
    let zone = ZoneId::new(55);
    let recorder = Recorder::default();
    let queue = ColdCatalogQueue::spawn_with_options(
        RecordingCatalog {
            recorder: recorder.clone(),
            fail_first: false,
        },
        ColdQueueOptions {
            capacity: 16,
            max_batch_records: 8,
            max_delay: Duration::from_millis(10),
        },
    )
    .expect("spawn timer queue");

    queue
        .try_record_snapshot(snapshot(zone, 1, 10, "cas-v2"))
        .expect("enqueue first");
    queue
        .try_record_snapshot(snapshot(zone, 2, 20, "cas-v2"))
        .expect("enqueue second");

    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(queue.metrics().written, 2);
    queue.flush().expect("flush");
    assert_eq!(
        *recorder.batch_sizes.lock().expect("batch recorder"),
        vec![2]
    );
}

#[test]
fn cold_queue_batches_records_into_one_catalog_call() {
    #[derive(Clone, Default)]
    struct BatchRecorder {
        snapshots: Arc<Mutex<Vec<ColdSnapshot>>>,
        batches: Arc<Mutex<Vec<usize>>>,
    }

    struct BatchRecordingCatalog {
        recorder: BatchRecorder,
    }

    impl ColdCatalog for BatchRecordingCatalog {
        fn record_snapshot(&mut self, snapshot: &ColdSnapshot) -> Result<(), ColdError> {
            self.recorder
                .snapshots
                .lock()
                .expect("snapshot recorder")
                .push(snapshot.clone());
            Ok(())
        }

        fn list_snapshots(
            &self,
            _zone: ZoneId,
            _limit: usize,
        ) -> Result<Vec<ColdSnapshot>, ColdError> {
            Ok(Vec::new())
        }

        fn record_journal_gc(&mut self, _gc: &ColdJournalGc) -> Result<(), ColdError> {
            Ok(())
        }

        fn record_batch(&mut self, batch: &ColdBatch) -> Result<(), ColdError> {
            self.recorder
                .batches
                .lock()
                .expect("batch recorder")
                .push(batch.len());
            self.recorder
                .snapshots
                .lock()
                .expect("snapshot recorder")
                .extend_from_slice(&batch.snapshots);
            Ok(())
        }
    }

    let zone = ZoneId::new(54);
    let recorder = BatchRecorder::default();
    let queue = ColdCatalogQueue::spawn_with_options(
        BatchRecordingCatalog {
            recorder: recorder.clone(),
        },
        ColdQueueOptions {
            capacity: 8,
            max_batch_records: 4,
            max_delay: Duration::from_secs(60),
        },
    )
    .expect("spawn batched queue");

    for id in 1..=4 {
        queue
            .try_record_snapshot(snapshot(zone, id, id * 10, "cas-v2"))
            .expect("enqueue");
    }
    queue.flush().expect("flush");

    let metrics = queue.metrics();
    assert_eq!(metrics.enqueued, 4);
    assert_eq!(metrics.written, 4);
    assert_eq!(metrics.failed, 0);
    assert_eq!(*recorder.batches.lock().expect("batch recorder"), vec![4]);
    assert_eq!(
        recorder.snapshots.lock().expect("snapshot recorder").len(),
        4
    );
}

#[test]
fn cold_queue_rejects_zero_capacity() {
    let recorder = Recorder::default();
    assert!(matches!(
        ColdCatalogQueue::spawn(
            RecordingCatalog {
                recorder,
                fail_first: false,
            },
            0
        ),
        Err(ColdQueueError::InvalidOptions(_))
    ));
}
