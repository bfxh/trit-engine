#![cfg(feature = "sqlite")]

use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use trit_kernel::ZoneId;
use trit_store::{
    ColdBatch, ColdCatalog, ColdCatalogQueue, ColdError, ColdJournalGc, ColdSnapshot, Lsn,
    SnapshotId, SqliteColdCatalog,
};

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("time")
            .as_nanos();
        let path =
            std::env::temp_dir().join(format!("trit-cold-{}-{label}-{stamp}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[test]
fn sqlite_cold_catalog_records_snapshots_and_gc_and_reopens() {
    let temp = TempDir::new("catalog");
    let database = temp.path.join("catalog.sqlite");
    let zone = ZoneId::new(77);
    let mut catalog = SqliteColdCatalog::open(&database).expect("open catalog");

    catalog
        .record_snapshot(&ColdSnapshot {
            zone,
            id: SnapshotId::new(1),
            durable_lsn: Lsn::new(40),
            created_unix_ms: 1_000,
            backend: "file-v3".into(),
        })
        .expect("record first");
    catalog
        .record_snapshot(&ColdSnapshot {
            zone,
            id: SnapshotId::new(2),
            durable_lsn: Lsn::new(80),
            created_unix_ms: 2_000,
            backend: "cas-v2".into(),
        })
        .expect("record second");

    let listed = catalog.list_snapshots(zone, 10).expect("list");
    assert_eq!(listed.len(), 2);
    assert_eq!(listed[0].durable_lsn, Lsn::new(80));
    assert_eq!(listed[0].backend, "cas-v2");
    assert_eq!(listed[1].durable_lsn, Lsn::new(40));
    assert_eq!(catalog.snapshot_count().expect("count"), 2);

    catalog
        .record_journal_gc(&ColdJournalGc {
            zone,
            through_lsn: Lsn::new(80),
            segments_removed: 3,
            bytes_removed: 4096,
            created_unix_ms: 3_000,
        })
        .expect("record gc");
    assert_eq!(catalog.journal_gc_count().expect("gc count"), 1);
    drop(catalog);

    let catalog = SqliteColdCatalog::open(&database).expect("reopen");
    assert_eq!(catalog.snapshot_count().expect("count after reopen"), 2);
    assert_eq!(catalog.journal_gc_count().expect("gc after reopen"), 1);
}

#[test]
fn cold_queue_writes_sqlite_records_off_thread() {
    let temp = TempDir::new("queue");
    let database = temp.path.join("catalog.sqlite");
    let zone = ZoneId::new(79);
    let queue =
        ColdCatalogQueue::spawn(SqliteColdCatalog::open(&database).expect("open catalog"), 8)
            .expect("spawn queue");

    queue
        .try_record_snapshot(ColdSnapshot {
            zone,
            id: SnapshotId::new(1),
            durable_lsn: Lsn::new(100),
            created_unix_ms: 1_000,
            backend: "cas-v2".into(),
        })
        .expect("enqueue snapshot");
    queue.flush().expect("flush");
    drop(queue);

    let catalog = SqliteColdCatalog::open(&database).expect("reopen");
    assert_eq!(catalog.snapshot_count().expect("count"), 1);
    let snapshots = catalog.list_snapshots(zone, 1).expect("list");
    assert_eq!(snapshots[0].durable_lsn, Lsn::new(100));
}

#[test]
fn sqlite_cold_catalog_records_batch_and_reopens() {
    let temp = TempDir::new("batch");
    let database = temp.path.join("catalog.sqlite");
    let zone = ZoneId::new(81);
    let mut catalog = SqliteColdCatalog::open(&database).expect("open catalog");

    catalog
        .record_batch(&ColdBatch {
            snapshots: vec![
                ColdSnapshot {
                    zone,
                    id: SnapshotId::new(1),
                    durable_lsn: Lsn::new(100),
                    created_unix_ms: 1_000,
                    backend: "file-v3".into(),
                },
                ColdSnapshot {
                    zone,
                    id: SnapshotId::new(2),
                    durable_lsn: Lsn::new(200),
                    created_unix_ms: 2_000,
                    backend: "cas-v2".into(),
                },
            ],
            journal_gc: vec![ColdJournalGc {
                zone,
                through_lsn: Lsn::new(200),
                segments_removed: 2,
                bytes_removed: 8192,
                created_unix_ms: 3_000,
            }],
        })
        .expect("record batch");
    assert_eq!(catalog.snapshot_count().expect("count"), 2);
    assert_eq!(catalog.journal_gc_count().expect("gc count"), 1);
    drop(catalog);

    let catalog = SqliteColdCatalog::open(&database).expect("reopen");
    assert_eq!(catalog.snapshot_count().expect("count after reopen"), 2);
    assert_eq!(catalog.journal_gc_count().expect("gc after reopen"), 1);
}

#[test]
fn sqlite_cold_catalog_rejects_batch_before_any_write() {
    let temp = TempDir::new("batch-invalid");
    let zone = ZoneId::new(82);
    let mut catalog =
        SqliteColdCatalog::open(temp.path.join("catalog.sqlite")).expect("open catalog");

    let error = catalog
        .record_batch(&ColdBatch {
            snapshots: vec![
                ColdSnapshot {
                    zone,
                    id: SnapshotId::new(1),
                    durable_lsn: Lsn::new(10),
                    created_unix_ms: 1_000,
                    backend: "file-v3".into(),
                },
                ColdSnapshot {
                    zone,
                    id: SnapshotId::new(2),
                    durable_lsn: Lsn::new(20),
                    created_unix_ms: 2_000,
                    backend: String::new(),
                },
            ],
            journal_gc: vec![],
        })
        .expect_err("invalid batch must fail");
    assert!(matches!(error, ColdError::Invalid(_)));
    assert_eq!(catalog.snapshot_count().expect("count"), 0);
}

#[test]
fn sqlite_cold_catalog_rejects_empty_backend() {
    let temp = TempDir::new("invalid");
    let mut catalog =
        SqliteColdCatalog::open(temp.path.join("catalog.sqlite")).expect("open catalog");
    let error = catalog
        .record_snapshot(&ColdSnapshot {
            zone: ZoneId::new(78),
            id: SnapshotId::new(1),
            durable_lsn: Lsn::new(1),
            created_unix_ms: 1,
            backend: String::new(),
        })
        .expect_err("empty backend must fail");
    assert!(matches!(error, ColdError::Invalid(_)));
}
