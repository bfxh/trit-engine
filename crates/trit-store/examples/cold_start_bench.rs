//! Cold start, end to end: journal manifest + newest snapshot + tail replay.
//!
//! `cold_open_bench` measures only the journal proof, `snapshot_bench` only the
//! snapshot round trip. This one measures what a zone actually does before it can
//! apply its first record: prove the journal, load the newest snapshot, replay
//! the records after it — via `cold_start_zones`, the same entry the engine uses.
//!
//! Run:
//!   cargo run -p trit-store --release --example cold_start_bench
//!
//! Environment:
//!   TRIT_START_ZONES       zones (default 8)
//!   TRIT_START_HEAD        records before the snapshot, per zone (default 25_000)
//!   TRIT_START_TAIL        records after the snapshot, per zone (default 25_000)
//!   TRIT_START_PAYLOAD     record payload bytes (default 128)
//!   TRIT_START_SNAPSHOT_MIB snapshot payload MiB, per zone (default 16)
//!   TRIT_START_THREADS     cold-start workers (default 0 = min(zones, cores))

use std::env;
use std::error::Error;
use std::fs;
use std::process;
use std::time::Instant;

use trit_kernel::ZoneId;
use trit_store::{
    cold_open_threads, cold_start_zones, FileSnapshotStore, JournalOptions, JournalReader,
    JournalStore, Lsn, SegmentJournal, SyncPolicy,
};

fn env_usize(name: &str, default: usize) -> usize {
    env::var(name)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

fn main() -> Result<(), Box<dyn Error>> {
    let zones = env_usize("TRIT_START_ZONES", 8);
    let head = env_usize("TRIT_START_HEAD", 25_000);
    let tail = env_usize("TRIT_START_TAIL", 25_000);
    let payload_len = env_usize("TRIT_START_PAYLOAD", 128);
    let snapshot_mib = env_usize("TRIT_START_SNAPSHOT_MIB", 16);
    let threads = env_usize("TRIT_START_THREADS", 0);
    assert!(zones > 0 && head > 0 && payload_len > 0 && snapshot_mib > 0);

    let options = JournalOptions::default();
    let root = env::temp_dir().join(format!("trit-cold-start-{}", process::id()));
    let _ = fs::remove_dir_all(&root);
    let workers = cold_open_threads(zones, threads);

    let build_start = Instant::now();
    for index in 0..zones {
        let zone = ZoneId::new(index as u64 + 1);
        let mut journal = SegmentJournal::open(&root, zone, options)?;
        let payload = vec![(index % 251) as u8; payload_len];
        let refs = vec![payload.as_slice(); head];
        // One batch per 1000 records keeps the build out of the measurement's way.
        for chunk in refs.chunks(1000) {
            journal.append_batch(chunk, SyncPolicy::Data)?;
        }
        drop(journal);

        let reader = JournalReader::open(&root, zone, options)?;
        let meta = reader.snapshot_meta(Lsn::new(head as u64))?;
        drop(reader);

        let mut store = FileSnapshotStore::open(&root)?;
        store.put_with_meta(zone, vec![0xA5; snapshot_mib * 1024 * 1024], meta)?;
        drop(store);

        let mut journal = SegmentJournal::open(&root, zone, options)?;
        let tail_refs = vec![payload.as_slice(); tail];
        for chunk in tail_refs.chunks(1000) {
            journal.append_batch(chunk, SyncPolicy::Data)?;
        }
    }
    let build = build_start.elapsed();

    let zone_ids: Vec<ZoneId> = (0..zones)
        .map(|index| ZoneId::new(index as u64 + 1))
        .collect();
    let start = Instant::now();
    let opened = cold_start_zones(&root, &zone_ids, options, threads)?;
    let wall = start.elapsed();

    let mut manifest_ms = 0.0_f64;
    let mut snapshot_ms = 0.0_f64;
    let mut tail_ms = 0.0_f64;
    let mut tail_records = 0_u64;
    let mut snapshot_bytes = 0_u64;
    for cold in &opened {
        assert_eq!(cold.durable_lsn(), Lsn::new((head + tail) as u64));
        assert_eq!(cold.snapshot_lsn(), Some(Lsn::new(head as u64)));
        assert_eq!(cold.tail_records, tail as u64);
        manifest_ms += cold.manifest_elapsed.as_secs_f64() * 1e3;
        snapshot_ms += cold.snapshot_elapsed.as_secs_f64() * 1e3;
        tail_ms += cold.tail_elapsed.as_secs_f64() * 1e3;
        tail_records += cold.tail_records;
        snapshot_bytes += cold
            .snapshot
            .as_ref()
            .map_or(0, |snapshot| snapshot.payload.len() as u64);
    }

    println!(
        "cold start: zones={zones} threads={workers} head={head} tail={tail} payload={payload_len} B snapshot={snapshot_mib} MiB/zone build={:.1} ms",
        build.as_secs_f64() * 1e3
    );
    println!(
        "  wall={:.1} ms mean/zone={:.3} ms; phases mean/zone: manifest={:.3} ms snapshot={:.3} ms tail={:.3} ms",
        wall.as_secs_f64() * 1e3,
        wall.as_secs_f64() * 1e3 / zones as f64,
        manifest_ms / zones as f64,
        snapshot_ms / zones as f64,
        tail_ms / zones as f64
    );
    println!(
        "  snapshot read={:.0} MiB/s over {:.0} MiB; tail={tail_records} records ({:.0} MiB)",
        snapshot_bytes as f64 / (1024.0 * 1024.0) / snapshot_ms.max(1e-9) * 1e3,
        snapshot_bytes as f64 / (1024.0 * 1024.0),
        tail_records as f64 * payload_len as f64 / (1024.0 * 1024.0)
    );

    fs::remove_dir_all(&root).ok();
    Ok(())
}
