#![cfg(feature = "duckdb")]

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use trit_kernel::ZoneId;
use trit_store::{
    ColdBatch, ColdCatalog, ColdError, ColdJournalGc, ColdSnapshot, DuckdbColdCatalog, Lsn,
    SnapshotId,
};

fn snapshot(zone: u64, id: u64, durable_lsn: u64) -> ColdSnapshot {
    ColdSnapshot {
        zone: ZoneId::new(zone),
        id: SnapshotId::new(id),
        durable_lsn: Lsn::new(durable_lsn),
        created_unix_ms: 1_700_000_000_000,
        backend: "cas-v2".into(),
    }
}

fn journal_gc(zone: u64, through_lsn: u64) -> ColdJournalGc {
    ColdJournalGc {
        zone: ZoneId::new(zone),
        through_lsn: Lsn::new(through_lsn),
        segments_removed: 2,
        bytes_removed: 4096,
        created_unix_ms: 1_700_000_000_000,
    }
}

fn temp_db(label: &str) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("time")
        .as_nanos();
    std::env::temp_dir().join(format!(
        "trit-store-duckdb-{}-{label}-{stamp}.duckdb",
        std::process::id()
    ))
}

fn cleanup(path: &Path) {
    let _ = fs::remove_file(path);
    let _ = fs::remove_file(path.with_extension("wal"));
}

#[test]
fn duckdb_cold_catalog_records_snapshots_and_gc_and_reopens() {
    let path = temp_db("reopen");
    {
        let mut catalog = DuckdbColdCatalog::open(&path).expect("open");
        catalog
            .record_snapshot(&snapshot(81, 1, 10))
            .expect("snapshot 1");
        catalog
            .record_snapshot(&snapshot(81, 2, 20))
            .expect("snapshot 2");
        catalog
            .record_snapshot(&snapshot(82, 1, 30))
            .expect("another zone");
        catalog
            .record_journal_gc(&journal_gc(81, 25))
            .expect("journal gc");

        let rows = catalog
            .list_snapshots(ZoneId::new(81), 10)
            .expect("list zone 81");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].id, SnapshotId::new(2));
        assert_eq!(rows[0].durable_lsn, Lsn::new(20));
        assert_eq!(rows[1].id, SnapshotId::new(1));
        assert_eq!(catalog.snapshot_count().expect("snapshot count"), 3);
        assert_eq!(catalog.journal_gc_count().expect("gc count"), 1);
    }

    let catalog = DuckdbColdCatalog::open(&path).expect("reopen");
    assert_eq!(catalog.snapshot_count().expect("reopen snapshot count"), 3);
    assert_eq!(catalog.journal_gc_count().expect("reopen gc count"), 1);
    let rows = catalog
        .list_snapshots(ZoneId::new(81), 10)
        .expect("reopen list");
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].id, SnapshotId::new(2));

    drop(catalog);
    cleanup(&path);
}

#[test]
fn duckdb_cold_catalog_records_batch_and_reopens() {
    let path = temp_db("batch");
    let mut batch = ColdBatch::new();
    batch.push_snapshot(snapshot(79, 1, 100));
    batch.push_snapshot(snapshot(79, 2, 200));
    batch.push_journal_gc(journal_gc(79, 180));

    {
        let mut catalog = DuckdbColdCatalog::open(&path).expect("open");
        catalog.record_batch(&batch).expect("record batch");
        assert_eq!(catalog.snapshot_count().expect("snapshots"), 2);
        assert_eq!(catalog.journal_gc_count().expect("gc"), 1);
    }

    let catalog = DuckdbColdCatalog::open(&path).expect("reopen");
    let rows = catalog.list_snapshots(ZoneId::new(79), 10).expect("list");
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].id, SnapshotId::new(2));
    drop(catalog);
    cleanup(&path);
}

#[test]
fn duckdb_cold_catalog_rejects_batch_before_any_write() {
    let path = temp_db("invalid-batch");
    let mut batch = ColdBatch::new();
    batch.push_snapshot(snapshot(78, 1, 10));
    let mut invalid = snapshot(78, 2, 20);
    invalid.backend.clear();
    batch.push_snapshot(invalid);

    let mut catalog = DuckdbColdCatalog::open(&path).expect("open");
    let error = catalog.record_batch(&batch).expect_err("must reject");
    assert!(matches!(error, ColdError::Invalid(_)));
    assert_eq!(catalog.snapshot_count().expect("count"), 0);
    assert_eq!(catalog.journal_gc_count().expect("gc count"), 0);

    drop(catalog);
    cleanup(&path);
}

#[test]
fn duckdb_cold_catalog_rejects_empty_backend() {
    let path = temp_db("empty-backend");
    let mut catalog = DuckdbColdCatalog::open(&path).expect("open");
    let mut invalid = snapshot(77, 1, 10);
    invalid.backend.clear();
    let error = catalog
        .record_snapshot(&invalid)
        .expect_err("must reject empty backend");
    assert!(matches!(error, ColdError::Invalid(_)));
    assert_eq!(catalog.snapshot_count().expect("count"), 0);
    drop(catalog);
    cleanup(&path);
}

#[test]
fn duckdb_cold_catalog_queue_records_off_thread() {
    let path = temp_db("queue");
    let queue =
        trit_store::ColdCatalogQueue::spawn(DuckdbColdCatalog::open(&path).expect("open"), 16)
            .expect("queue");
    queue
        .try_record_snapshot(snapshot(76, 1, 10))
        .expect("enqueue snapshot");
    queue
        .try_record_journal_gc(journal_gc(76, 10))
        .expect("enqueue gc");
    queue.flush().expect("flush");
    drop(queue);

    let catalog = DuckdbColdCatalog::open(&path).expect("reopen");
    assert_eq!(catalog.snapshot_count().expect("count"), 1);
    assert_eq!(catalog.journal_gc_count().expect("gc count"), 1);
    drop(catalog);
    cleanup(&path);
}
