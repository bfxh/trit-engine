//! Cold-catalog write throughput against a live PostgreSQL server.
//!
//! Answers one question the cold path cares about: how much does the socket
//! cost compared with the local-file catalog? With `--features postgres,sqlite`
//! the same workload also runs against SQLite on the same machine, so the two
//! numbers come from one run.
//!
//! ```text
//! TRIT_PG_URL="host=127.0.0.1 user=trit password=trit dbname=trit_test" \
//!     cargo run -p trit-store --features postgres,sqlite --release --example cold_pg_bench
//! ```
//!
//! It writes into a fresh zone id per run, so repeated runs do not collide and
//! nothing has to be cleaned up between them. Without the `postgres` feature the
//! binary only prints how to enable it, so `cargo test --workspace` (which builds
//! every example) stays green in a default checkout.

#[cfg(feature = "postgres")]
use std::time::{Instant, SystemTime, UNIX_EPOCH};

#[cfg(feature = "postgres")]
use trit_kernel::ZoneId;
#[cfg(feature = "postgres")]
use trit_store::PostgresColdCatalog;
#[cfg(feature = "postgres")]
use trit_store::{ColdBatch, ColdCatalog, ColdJournalGc, ColdSnapshot, Lsn, SnapshotId};

#[cfg(feature = "postgres")]
const ROWS: u64 = 20_000;
#[cfg(feature = "postgres")]
const BATCH: usize = 500;

#[cfg(not(feature = "postgres"))]
fn main() {
    eprintln!(
        "cold_pg_bench needs a server: set TRIT_PG_URL and pass --features postgres \
         (add ,sqlite for the same-run SQLite baseline)"
    );
}

#[cfg(feature = "postgres")]
fn main() {
    run();
}

#[cfg(feature = "postgres")]
fn snapshot(zone: ZoneId, id: u64) -> ColdSnapshot {
    ColdSnapshot {
        zone,
        id: SnapshotId::new(id),
        durable_lsn: Lsn::new(id * 10),
        created_unix_ms: 1_700_000_000_000 + id,
        backend: "cas-v2".into(),
    }
}

#[cfg(feature = "postgres")]
fn stamp() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("time")
        .as_nanos() as u64
}

#[cfg(feature = "postgres")]
fn run() {
    let url = std::env::var("TRIT_PG_URL").expect("set TRIT_PG_URL to a live PostgreSQL server");
    let mut catalog = PostgresColdCatalog::connect(&url).expect("connect");

    let zone = ZoneId::new(stamp());

    let started = Instant::now();
    for id in 0..ROWS {
        catalog
            .record_snapshot(&snapshot(zone, id))
            .expect("insert");
    }
    let per_row = started.elapsed();
    println!(
        "single-row : {ROWS} snapshots in {:.1} ms -> {:.0} rows/s ({:.3} ms/row)",
        per_row.as_secs_f64() * 1e3,
        ROWS as f64 / per_row.as_secs_f64(),
        per_row.as_secs_f64() * 1e3 / ROWS as f64
    );

    let zone = ZoneId::new(stamp() ^ 0x5a5a_5a5a);
    let started = Instant::now();
    let mut written = 0u64;
    let mut batch = ColdBatch::new();
    for id in 0..ROWS {
        batch.push_snapshot(snapshot(zone, id));
        if batch.len() >= BATCH {
            catalog.record_batch(&batch).expect("batch");
            written += batch.len() as u64;
            batch.clear();
        }
    }
    if !batch.is_empty() {
        written += batch.len() as u64;
        catalog.record_batch(&batch).expect("batch tail");
    }
    let per_batch = started.elapsed();
    println!(
        "batches/{BATCH:>4}: {written} rows in {:.1} ms -> {:.0} rows/s",
        per_batch.as_secs_f64() * 1e3,
        written as f64 / per_batch.as_secs_f64()
    );

    let mut gc = ColdBatch::new();
    for step in 0..100u64 {
        gc.push_journal_gc(ColdJournalGc {
            zone,
            through_lsn: Lsn::new(step * 1000),
            segments_removed: 2,
            bytes_removed: 4096,
            created_unix_ms: 1_700_000_000_000,
        });
    }
    let started = Instant::now();
    catalog.record_batch(&gc).expect("gc batch");
    println!(
        "gc batch   : 100 journal-GC rows in {:.1} ms",
        started.elapsed().as_secs_f64() * 1e3
    );

    let started = Instant::now();
    let rows = catalog.list_snapshots(zone, 100).expect("list");
    println!(
        "list top100: {} rows in {:.2} ms",
        rows.len(),
        started.elapsed().as_secs_f64() * 1e3
    );

    println!(
        "total rows in catalog: {} snapshots, {} journal-GC",
        catalog.snapshot_count().expect("count"),
        catalog.journal_gc_count().expect("count")
    );

    #[cfg(feature = "sqlite")]
    sqlite_baseline();
}

/// Same workload against the local-file catalog, so the socket cost has a
/// reference point on the same machine and in the same run.
#[cfg(all(feature = "postgres", feature = "sqlite"))]
fn sqlite_baseline() {
    use trit_store::SqliteColdCatalog;

    let path = std::env::temp_dir().join(format!("trit-cold-bench-{}.sqlite", std::process::id()));
    let mut catalog = SqliteColdCatalog::open(&path).expect("open sqlite");

    let zone = ZoneId::new(stamp());
    let started = Instant::now();
    for id in 0..ROWS {
        catalog
            .record_snapshot(&snapshot(zone, id))
            .expect("insert");
    }
    let per_row = started.elapsed();
    println!(
        "sqlite row : {ROWS} snapshots in {:.1} ms -> {:.0} rows/s ({:.3} ms/row)",
        per_row.as_secs_f64() * 1e3,
        ROWS as f64 / per_row.as_secs_f64(),
        per_row.as_secs_f64() * 1e3 / ROWS as f64
    );

    let zone = ZoneId::new(stamp() ^ 0xa5a5_a5a5);
    let started = Instant::now();
    let mut batch = ColdBatch::new();
    for id in 0..ROWS {
        batch.push_snapshot(snapshot(zone, id));
        if batch.len() >= BATCH {
            catalog.record_batch(&batch).expect("batch");
            batch.clear();
        }
    }
    let per_batch = started.elapsed();
    println!(
        "sqlite bat : {ROWS} rows in {:.1} ms -> {:.0} rows/s",
        per_batch.as_secs_f64() * 1e3,
        ROWS as f64 / per_batch.as_secs_f64()
    );

    let started = Instant::now();
    let rows = catalog.list_snapshots(zone, 100).expect("list");
    println!(
        "sqlite top : {} rows in {:.2} ms",
        rows.len(),
        started.elapsed().as_secs_f64() * 1e3
    );

    drop(catalog);
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(path.with_extension("sqlite-wal"));
    let _ = std::fs::remove_file(path.with_extension("sqlite-shm"));
}
