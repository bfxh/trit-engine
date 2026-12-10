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

use std::env;
use std::error::Error;
use std::fs;
use std::process;
use std::time::{Duration, Instant};

use trit_kernel::ZoneId;
use trit_store::{JournalOptions, JournalReader, JournalStore, Lsn, SegmentJournal, SyncPolicy};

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

    let mut latencies: Vec<Duration> = Vec::with_capacity(zones);
    let mut spans = 0_usize;
    for zone_index in 0..zones {
        let zone = ZoneId::new(zone_index as u64 + 1);
        let open_start = Instant::now();
        let reader = JournalReader::open(&root, zone, options)?;
        let meta = if legacy {
            // What a cold start had to do before `cold_manifest`: three walks.
            let latest = reader.latest_lsn()?;
            let meta = reader.snapshot_meta(latest)?;
            reader.validate_snapshot_meta(&meta)?;
            meta
        } else {
            reader.cold_manifest()?
        };
        latencies.push(open_start.elapsed());

        let latest = meta.durable_lsn;
        assert_eq!(
            latest,
            Lsn::new(per_zone as u64),
            "zone {zone_index} latest"
        );
        let last_span = meta.segments.last().expect("at least one segment span");
        assert_eq!(last_span.last_lsn, latest, "zone {zone_index} span tail");
        spans += meta.segments.len();
    }

    latencies.sort_unstable();
    let total: f64 = latencies.iter().map(|d| d.as_secs_f64()).sum();
    let bytes = (zones * per_zone * payload_len) as f64;
    println!(
        "cold open ({}): zones={zones} records/zone={per_zone} payload={payload_len} B spans={spans} build={:.1} ms",
        if legacy { "legacy: latest+meta+validate" } else { "cold_manifest" },
        build.as_secs_f64() * 1e3
    );
    println!(
        "  per-zone open+latest+meta+validate: p50={:.3} ms max={:.3} ms sum={:.1} ms",
        percentile(&latencies, 0.50).as_secs_f64() * 1e3,
        latencies.last().expect("latencies").as_secs_f64() * 1e3,
        total * 1e3
    );
    println!(
        "  payload throughput={:.0} B/s over {:.1} MiB",
        bytes / total,
        bytes / (1024.0 * 1024.0)
    );

    fs::remove_dir_all(&root).ok();
    Ok(())
}
