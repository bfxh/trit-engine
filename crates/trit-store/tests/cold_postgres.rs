#![cfg(feature = "postgres")]

//! PostgreSQL cold catalog against a live server.
//!
//! These tests cannot run on a temp file: they need a server. They are
//! `#[ignore]`d so a plain `cargo test` reports them as ignored instead of
//! silently green, and they fail loudly if the URL is wrong. To run them:
//!
//! ```text
//! TRIT_PG_URL="host=127.0.0.1 user=trit dbname=trit_test" \
//!     cargo test -p trit-store --features postgres --test cold_postgres -- --ignored
//! ```
//!
//! The tests own the `snapshots` / `journal_gc` tables in that database. Every
//! test writes to its own zone id derived from the process id, so parallel tests
//! and repeated runs never collide and nothing has to be truncated.

use std::time::{SystemTime, UNIX_EPOCH};

use trit_kernel::ZoneId;
use trit_store::{
    ColdBatch, ColdCatalog, ColdError, ColdJournalGc, ColdSnapshot, Lsn, PostgresColdCatalog,
    SnapshotId,
};

fn catalog(label: &str) -> PostgresColdCatalog {
    let url = std::env::var("TRIT_PG_URL").unwrap_or_else(|_| {
        panic!("{label}: TRIT_PG_URL is not set, cannot run against a real server")
    });
    PostgresColdCatalog::connect(&url)
        .unwrap_or_else(|error| panic!("{label}: connect to PostgreSQL failed: {error}"))
}

fn zone(slot: u64) -> ZoneId {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("time")
        .as_nanos() as u64;
    ZoneId::new(((std::process::id() as u64) << 32) ^ (stamp & 0xffff_0000) ^ slot)
}

fn snapshot(zone: ZoneId, id: u64, durable_lsn: u64) -> ColdSnapshot {
    ColdSnapshot {
        zone,
        id: SnapshotId::new(id),
        durable_lsn: Lsn::new(durable_lsn),
        created_unix_ms: 1_700_000_000_000,
        backend: "cas-v2".into(),
    }
}

fn journal_gc(zone: ZoneId, through_lsn: u64) -> ColdJournalGc {
    ColdJournalGc {
        zone,
        through_lsn: Lsn::new(through_lsn),
        segments_removed: 2,
        bytes_removed: 4096,
        created_unix_ms: 1_700_000_000_000,
    }
}

#[test]
#[ignore = "needs a live PostgreSQL (set TRIT_PG_URL)"]
fn postgres_cold_catalog_orders_and_overwrites() {
    let mut catalog = catalog("orders_and_overwrites");
    let zone = zone(1);

    catalog
        .record_snapshot(&snapshot(zone, 1, 10))
        .expect("snap 1");
    catalog
        .record_snapshot(&snapshot(zone, 2, 20))
        .expect("snap 2");
    catalog
        .record_journal_gc(&journal_gc(zone, 15))
        .expect("journal gc");

    let rows = catalog.list_snapshots(zone, 10).expect("list");
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].id, SnapshotId::new(2));
    assert_eq!(rows[0].durable_lsn, Lsn::new(20));
    assert_eq!(rows[1].id, SnapshotId::new(1));
    assert_eq!(catalog.journal_gc_count_for(zone).expect("gc count"), 1);

    // Same primary key, newer lsn: the upsert must replace, not duplicate.
    catalog
        .record_snapshot(&snapshot(zone, 1, 33))
        .expect("snap 1 again");
    let rows = catalog.list_snapshots(zone, 10).expect("list again");
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].id, SnapshotId::new(1));
    assert_eq!(rows[0].durable_lsn, Lsn::new(33));

    let limited = catalog.list_snapshots(zone, 1).expect("limit");
    assert_eq!(limited.len(), 1);
    assert_eq!(limited[0].durable_lsn, Lsn::new(33));
}

#[test]
#[ignore = "needs a live PostgreSQL (set TRIT_PG_URL)"]
fn postgres_cold_catalog_batch_is_transactional() {
    let mut catalog = catalog("batch_is_transactional");
    let zone = zone(2);

    let mut invalid = ColdBatch::new();
    invalid.push_snapshot(snapshot(zone, 1, 10));
    let mut broken = snapshot(zone, 2, 20);
    broken.backend.clear();
    invalid.push_snapshot(broken);
    invalid.push_journal_gc(journal_gc(zone, 15));

    let error = catalog.record_batch(&invalid).expect_err("must reject");
    assert!(matches!(error, ColdError::Invalid(_)));
    assert!(
        catalog.list_snapshots(zone, 10).expect("list").is_empty(),
        "a rejected batch must not leave snapshots behind"
    );
    assert_eq!(catalog.journal_gc_count_for(zone).expect("gc"), 0);

    let mut good = ColdBatch::new();
    good.push_snapshot(snapshot(zone, 1, 100));
    good.push_snapshot(snapshot(zone, 2, 200));
    good.push_journal_gc(journal_gc(zone, 180));
    catalog.record_batch(&good).expect("record batch");

    assert_eq!(catalog.list_snapshots(zone, 10).expect("list").len(), 2);
    assert_eq!(catalog.journal_gc_count_for(zone).expect("gc"), 1);
}

#[test]
#[ignore = "needs a live PostgreSQL (set TRIT_PG_URL)"]
fn postgres_cold_catalog_rejects_empty_backend() {
    let mut catalog = catalog("rejects_empty_backend");
    let zone = zone(3);

    let mut invalid = snapshot(zone, 1, 10);
    invalid.backend.clear();
    let error = catalog
        .record_snapshot(&invalid)
        .expect_err("must reject empty backend");
    assert!(matches!(error, ColdError::Invalid(_)));
    assert!(catalog.list_snapshots(zone, 10).expect("list").is_empty());
}

#[test]
#[ignore = "needs a live PostgreSQL (set TRIT_PG_URL)"]
fn postgres_cold_catalog_rejects_ids_above_bigint() {
    let mut catalog = catalog("rejects_ids_above_bigint");
    let zone = zone(4);

    let error = catalog
        .record_snapshot(&snapshot(zone, u64::MAX, 1))
        .expect_err("u64::MAX does not fit in BIGINT");
    assert!(matches!(error, ColdError::Invalid(_)));
    assert!(catalog.list_snapshots(zone, 10).expect("list").is_empty());
}

#[test]
#[ignore = "needs a live PostgreSQL (set TRIT_PG_URL)"]
fn postgres_cold_catalog_survives_reconnect() {
    let zone = zone(5);
    {
        let mut catalog = catalog("survives_reconnect");
        catalog
            .record_snapshot(&snapshot(zone, 7, 70))
            .expect("snap 7");
    }
    let catalog = catalog("survives_reconnect reopen");
    let rows = catalog
        .list_snapshots(zone, 10)
        .expect("list after reconnect");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].id, SnapshotId::new(7));
    assert_eq!(rows[0].backend, "cas-v2");
}
