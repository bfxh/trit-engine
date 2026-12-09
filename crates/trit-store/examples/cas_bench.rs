//! CAS snapshot put/get and GC-plan benchmark.
//!
//! Run with:
//! `cargo run --release -p trit-store --example cas_bench`

use std::fs;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use trit_kernel::ZoneId;
use trit_store::{CasSnapshotStore, SnapshotMeta};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let root = std::env::temp_dir().join(format!("trit-cas-bench-{}-{stamp}", std::process::id()));
    fs::create_dir_all(&root)?;

    let zone = ZoneId::new(100);
    let payload_bytes = 4 * 1024 * 1024;
    let snapshots = 8;
    let mut store = CasSnapshotStore::with_options(&root, 1024 * 1024 * 1024, 64 * 1024)?;
    let base: Vec<u8> = (0..payload_bytes)
        .map(|index| (index % 251) as u8)
        .collect();
    let mut ids = Vec::new();

    let put_started = Instant::now();
    for generation in 0..snapshots {
        let mut payload = base.clone();
        payload[0] = generation as u8;
        let meta = SnapshotMeta::default();
        ids.push(store.put_with_meta(zone, payload, meta)?);
    }
    let put_elapsed = put_started.elapsed();

    let get_started = Instant::now();
    let mut checksum = 0_u64;
    for id in &ids {
        let snapshot = store.get_with_meta(*id)?;
        checksum = checksum.saturating_add(snapshot.payload.len() as u64);
    }
    let get_elapsed = get_started.elapsed();

    let plan_started = Instant::now();
    let plan = store.gc_plan_zone(zone, 2)?;
    let plan_elapsed = plan_started.elapsed();

    let apply_started = Instant::now();
    let report = store.apply_zone_plan(zone, &plan)?;
    let apply_elapsed = apply_started.elapsed();

    println!("cas_bench root={}", root.display());
    println!("payload_bytes={payload_bytes} snapshots={snapshots}");
    println!(
        "put_total_ms={:.3} put_per_snapshot_ms={:.3}",
        put_elapsed.as_secs_f64() * 1000.0,
        put_elapsed.as_secs_f64() * 1000.0 / snapshots as f64
    );
    println!(
        "get_total_ms={:.3} get_per_snapshot_ms={:.3} checksum={checksum}",
        get_elapsed.as_secs_f64() * 1000.0,
        get_elapsed.as_secs_f64() * 1000.0 / snapshots as f64
    );
    println!(
        "gc_plan_ms={:.3} planned_manifests={} planned_chunks={} planned_bytes={}",
        plan_elapsed.as_secs_f64() * 1000.0,
        plan.manifests.len(),
        plan.chunks.len(),
        plan.bytes_removed
    );
    println!(
        "gc_apply_ms={:.3} removed_manifests={} removed_chunks={} removed_bytes={}",
        apply_elapsed.as_secs_f64() * 1000.0,
        report.manifests_removed,
        report.chunks_removed,
        report.bytes_removed
    );

    drop(store);
    let _ = fs::remove_dir_all(root);
    Ok(())
}
