//! Cold-open cost: what it takes to open a zone and prove what is on disk.
//!
//! The replay benchmarks answer "how fast can I read the journal". This one
//! answers "how fast can I trust it": `open` + `latest_lsn` + `snapshot_meta` +
//! `validate_snapshot_meta`, i.e. everything a cold start does before it applies
//! a single record.
//!
//! Run:
//!   cargo run -p trit-store --release --example cold_open_bench
//!
//! Environment:
//!   TRIT_COLD_ZONES        number of zones (default 8)
//!   TRIT_COLD_RECORDS      records per zone (default 125_000)
//!   TRIT_COLD_PAYLOAD      payload bytes per record (default 128)
//!   TRIT_COLD_SEGMENT_MIB  segment size per zone (default 64)
//!   TRIT_COLD_THREADS      cold-open workers (default 0 = min(zones, cores))

use std::env;
use std::error::Error;
use std::fs;
use std::process;
use std::time::{Duration, Instant};

use trit_kernel::ZoneId;
use trit_store::{
    cold_open_threads, cold_open_zones, JournalOptions, JournalReader, JournalStore, Lsn,
    SegmentJournal, SnapshotMeta, SyncPolicy,
};

fn env_usize(name: &str, default: usize) -> usize {
    env::var(name)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

fn percentile(sorted: &[Duration], fraction: f64) -> Duration {
    let index = ((sorted.len() as f64 - 1.0) * fraction).round() as usize;
    sorted[index.min(sorted.len() - 1)]
}

fn main() -> Result<(), Box<dyn Error>> {
    let zones = env_usize("TRIT_COLD_ZONES", 8);
    let per_zone = env_usize("TRIT_COLD_RECORDS", 125_000);
    let payload_len = env_usize("TRIT_COLD_PAYLOAD", 128);
    let segment_mib = env_usize("TRIT_COLD_SEGMENT_MIB", 64);
    let legacy = env::var("TRIT_COLD_PATH").is_ok_and(|value| value == "legacy");
    assert!(zones > 0 && per_zone > 0 && payload_len > 0);

    let options = JournalOptions {
        segment_bytes: (segment_mib as u64) * 1024 * 1024,
        ..JournalOptions::default()
    };
    let root = env::temp_dir().join(format!("trit-cold-open-{}", process::id()));
    let _ = fs::remove_dir_all(&root);

    let build_start = Instant::now();
    for zone_index in 0..zones {
        let zone = ZoneId::new(zone_index as u64 + 1);
        let mut journal = SegmentJournal::open(&root, zone, options)?;
        let payloads: Vec<Vec<u8>> = (0..per_zone)
            .map(|i| vec![(i % 251) as u8; payload_len])
            .collect();
        let refs: Vec<&[u8]> = payloads.iter().map(|p| p.as_slice()).collect();
        journal.append_batch(&refs, SyncPolicy::Data)?;
    }
    let build = build_start.elapsed();

    let zone_ids: Vec<ZoneId> = (0..zones)
        .map(|index| ZoneId::new(index as u64 + 1))
        .collect();
    let threads = env_usize("TRIT_COLD_THREADS", 0);
    let workers = cold_open_threads(zones, threads);
    let mut latencies: Vec<Duration> = Vec::with_capacity(zones);
    let mut spans = 0_usize;
    let open_start = Instant::now();
    if legacy {
        // One zone at a time, three walks each: what a cold start cost before
        // `cold_manifest`, and what a purely per-zone caller still pays.
        for zone in &zone_ids {
            let zone_start = Instant::now();
            let reader = JournalReader::open(&root, *zone, options)?;
            let latest = reader.latest_lsn()?;
            let meta = reader.snapshot_meta(latest)?;
            reader.validate_snapshot_meta(&meta)?;
            latencies.push(zone_start.elapsed());
            check_manifest(meta, *zone, per_zone, &mut spans);
        }
    } else {
        // Pooled: `min(zones, cores)` workers over one queue. Per-zone latency is
        // not observable from here, so the wall clock is the number that matters.
        for opened in cold_open_zones(&root, &zone_ids, options, threads)? {
            check_manifest(opened.meta, opened.zone, per_zone, &mut spans);
        }
    }
    let wall = open_start.elapsed();

    latencies.sort_unstable();
    let bytes = (zones * per_zone * payload_len) as f64;
    println!(
        "cold open ({}): zones={zones} threads={workers} records/zone={per_zone} payload={payload_len} B spans={spans} build={:.1} ms",
        if legacy {
            "legacy: latest+meta+validate"
        } else {
            "cold_manifest pooled"
        },
        build.as_secs_f64() * 1e3
    );
    if !latencies.is_empty() {
        let sum: f64 = latencies.iter().map(|d| d.as_secs_f64()).sum();
        println!(
            "  per-zone p50={:.3} ms max={:.3} ms sum={:.1} ms",
            percentile(&latencies, 0.50).as_secs_f64() * 1e3,
            latencies.last().expect("latencies").as_secs_f64() * 1e3,
            sum * 1e3
        );
    }
    println!(
        "  wall={:.1} ms mean/zone={:.3} ms payload throughput={:.0} B/s over {:.1} MiB",
        wall.as_secs_f64() * 1e3,
        wall.as_secs_f64() * 1e3 / zones as f64,
        bytes / wall.as_secs_f64(),
        bytes / (1024.0 * 1024.0)
    );

    fs::remove_dir_all(&root).ok();
    Ok(())
}
fn check_manifest(meta: SnapshotMeta, zone: ZoneId, per_zone: usize, spans: &mut usize) {
    let latest = meta.durable_lsn;
    assert_eq!(latest, Lsn::new(per_zone as u64), "zone {zone} latest");
    let last_span = meta.segments.last().expect("at least one segment span");
    assert_eq!(last_span.last_lsn, latest, "zone {zone} span tail");
    *spans += meta.segments.len();
}
