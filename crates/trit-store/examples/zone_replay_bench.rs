//! Multi-zone journal + replay benchmark.
//!
//! Run:
//!   cargo run -p trit-store --release --example zone_replay_bench
//!
//! Environment:
//!   TRIT_BENCH_ZONES          number of zones (default 8)
//!   TRIT_BENCH_TOTAL_RECORDS  total records across zones (default 1_000_000)
//!   TRIT_BENCH_BATCH          append batch size per call (default 1000)
//!   TRIT_BENCH_PAYLOAD        payload bytes per record (default 128)
//!   TRIT_BENCH_SEGMENT_MIB    segment size per zone (default 64)
//!   TRIT_BENCH_REPLAY_THREADS reader threads (default min(zones, cores))
//!
//! The default run is 8 zones x 125_000 records = 1_000_000 records. Each zone
//! has an independent `CommitCoordinator` and writer thread. After all writers
//! flush and drop, each zone is replayed through its own shared `JournalReader`.

use std::env;
use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use trit_kernel::ZoneId;
use trit_store::{
    CommitCoordinator, CommitMetrics, CommitOptions, JournalOptions, JournalReader, Lsn, StoreError,
};

#[derive(Clone, Copy)]
struct BenchConfig {
    zones: usize,
    total_records: usize,
    per_zone: usize,
    batch_size: usize,
    payload_len: usize,
    journal_options: JournalOptions,
    commit_options: CommitOptions,
}

struct WriteResult {
    zone: ZoneId,
    append_elapsed: Duration,
    flush_elapsed: Duration,
    batch_latencies: Vec<Duration>,
    durable: Lsn,
    metrics: CommitMetrics,
}

struct ReplayResult {
    zone: ZoneId,
    replay_elapsed: Duration,
    visit_elapsed: Duration,
    records: usize,
    first_lsn: Lsn,
    last_lsn: Lsn,
}

fn main() -> Result<(), Box<dyn Error>> {
    let zones = env_usize("TRIT_BENCH_ZONES", 8);
    let total_records = env_usize("TRIT_BENCH_TOTAL_RECORDS", 1_000_000);
    let batch_size = env_usize("TRIT_BENCH_BATCH", 1000);
    let payload_len = env_usize("TRIT_BENCH_PAYLOAD", 128);
    let segment_mib = env_usize("TRIT_BENCH_SEGMENT_MIB", 64);

    assert!(zones > 0, "TRIT_BENCH_ZONES must be > 0");
    assert!(
        total_records.is_multiple_of(zones),
        "TRIT_BENCH_TOTAL_RECORDS must be divisible by TRIT_BENCH_ZONES"
    );
    let per_zone = total_records / zones;
    assert!(per_zone > 0, "records per zone must be > 0");
    assert!(
        per_zone.is_multiple_of(batch_size),
        "records per zone must be divisible by TRIT_BENCH_BATCH"
    );
    assert!(
        payload_len > 0 && payload_len <= 4096,
        "TRIT_BENCH_PAYLOAD must be 1..=4096"
    );

    let config = BenchConfig {
        zones,
        total_records,
        per_zone,
        batch_size,
        payload_len,
        journal_options: JournalOptions {
            segment_bytes: (segment_mib * 1024 * 1024) as u64,
            max_record_bytes: 4096,
        },
        commit_options: CommitOptions::default(),
    };

    let root = temp_root("zone-replay-bench");
    fs::create_dir_all(&root)?;

    println!(
        "zone replay bench: zones={} total_records={} per_zone={} batch={} payload={} B segment={} MiB",
        config.zones,
        config.total_records,
        config.per_zone,
        config.batch_size,
        config.payload_len,
        segment_mib
    );

    let write_start = Instant::now();
    let mut writers = Vec::with_capacity(config.zones);
    for index in 0..config.zones {
        let root = root.clone();
        let zone = ZoneId::new(1000 + index as u64);
        writers.push(thread::spawn(move || write_zone(&root, zone, config)));
    }

    let mut write_results = Vec::with_capacity(config.zones);
    for writer in writers {
        write_results.push(writer.join().expect("zone writer panicked")?);
    }
    let write_wall = write_start.elapsed();

    let write_records: usize = write_results
        .iter()
        .map(|result| result.metrics.records as usize)
        .sum();
    assert_eq!(write_records, config.total_records);

    let mut all_batch_latencies: Vec<Duration> = write_results
        .iter()
        .flat_map(|result| result.batch_latencies.iter().copied())
        .collect();
    all_batch_latencies.sort_unstable();

    print_write_summary(&config, write_wall, &write_results, &all_batch_latencies);

    // Replay thread count: one per zone is not free once zones outnumber cores
    // (see docs/MULTI-ZONE-BENCH.md §4.2), so the default is min(zones, cores).
    let threads = match env_usize("TRIT_BENCH_REPLAY_THREADS", 0) {
        0 => config
            .zones
            .min(thread::available_parallelism().map_or(1, |n| n.get())),
        asked => asked.min(config.zones).max(1),
    };
    println!(
        "replay phase: zones={} threads={} (0 = min(zones, cores))",
        config.zones, threads
    );

    let replay_start = Instant::now();
    let next_zone = Arc::new(Mutex::new(0_usize));
    let mut readers = Vec::with_capacity(threads);
    for _ in 0..threads {
        let root = root.clone();
        let next_zone = Arc::clone(&next_zone);
        readers.push(thread::spawn(
            move || -> Result<Vec<ReplayResult>, StoreError> {
                let mut done = Vec::new();
                loop {
                    let index = {
                        let mut cursor = next_zone.lock().expect("replay queue poisoned");
                        if *cursor >= config.zones {
                            break;
                        }
                        let index = *cursor;
                        *cursor += 1;
                        index
                    };
                    done.push(replay_zone(
                        &root,
                        ZoneId::new(1000 + index as u64),
                        config,
                    )?);
                }
                Ok(done)
            },
        ));
    }

    let mut replay_results = Vec::with_capacity(config.zones);
    for reader in readers {
        replay_results.extend(reader.join().expect("zone reader panicked")?);
    }
    replay_results.sort_by_key(|result| result.zone);
    let replay_wall = replay_start.elapsed();

    let replay_records: usize = replay_results.iter().map(|result| result.records).sum();
    assert_eq!(replay_records, config.total_records);

    print_replay_summary(&config, replay_wall, &replay_results);

    fs::remove_dir_all(&root)?;
    Ok(())
}

fn write_zone(root: &Path, zone: ZoneId, config: BenchConfig) -> Result<WriteResult, StoreError> {
    let coordinator =
        CommitCoordinator::open(root, zone, config.journal_options, config.commit_options)?;
    let payload = vec![(zone.get() & 0xff) as u8; config.payload_len];
    let refs: Vec<&[u8]> = std::iter::repeat_n(payload.as_slice(), config.batch_size).collect();
    let calls = config.per_zone / config.batch_size;

    let append_start = Instant::now();
    let mut batch_latencies = Vec::with_capacity(calls);
    for _ in 0..calls {
        let start = Instant::now();
        coordinator.append_batch(&refs)?;
        batch_latencies.push(start.elapsed());
    }
    let append_elapsed = append_start.elapsed();

    let flush_start = Instant::now();
    let durable = coordinator.flush()?;
    let flush_elapsed = flush_start.elapsed();
    let metrics = coordinator.metrics();

    assert_eq!(
        metrics.records, config.per_zone as u64,
        "zone {:?} did not append the expected record count",
        zone
    );
    assert_eq!(
        durable,
        Lsn::new(config.per_zone as u64),
        "zone {:?} durable LSN mismatch",
        zone
    );
    assert_eq!(
        coordinator.written_lsn(),
        Lsn::new(config.per_zone as u64),
        "zone {:?} written LSN mismatch",
        zone
    );

    drop(coordinator);
    Ok(WriteResult {
        zone,
        append_elapsed,
        flush_elapsed,
        batch_latencies,
        durable,
        metrics,
    })
}

fn replay_zone(root: &Path, zone: ZoneId, config: BenchConfig) -> Result<ReplayResult, StoreError> {
    let reader = JournalReader::open(root, zone, config.journal_options)?;
    let replay_start = Instant::now();
    let records = reader.replay(Lsn::ZERO)?;
    let replay_elapsed = replay_start.elapsed();

    // Same walk without owning a Vec per record: the buffer is reused.
    let visit_start = Instant::now();
    let mut visited = 0_usize;
    let mut last_visited = Lsn::ZERO;
    reader.replay_visit(Lsn::ZERO, |replayed| {
        assert_eq!(replayed.zone, zone, "visit handed a foreign zone");
        visited += 1;
        last_visited = replayed.lsn;
        Ok(())
    })?;
    let visit_elapsed = visit_start.elapsed();
    assert_eq!(visited, config.per_zone, "zone {:?} visit count", zone);
    assert_eq!(last_visited, Lsn::new(config.per_zone as u64));

    assert_eq!(
        records.len(),
        config.per_zone,
        "zone {:?} replay count mismatch",
        zone
    );
    assert!(
        records.iter().all(|record| record.zone == zone),
        "zone {:?} replay contains another zone's record",
        zone
    );
    let first_lsn = records
        .first()
        .map(|record| record.lsn)
        .unwrap_or(Lsn::ZERO);
    let last_lsn = records.last().map(|record| record.lsn).unwrap_or(Lsn::ZERO);
    assert_eq!(first_lsn, Lsn::new(1), "zone {:?} first LSN", zone);
    assert_eq!(
        last_lsn,
        Lsn::new(config.per_zone as u64),
        "zone {:?} last LSN",
        zone
    );

    Ok(ReplayResult {
        zone,
        replay_elapsed,
        visit_elapsed,
        records: records.len(),
        first_lsn,
        last_lsn,
    })
}

fn print_write_summary(
    config: &BenchConfig,
    wall: Duration,
    results: &[WriteResult],
    all_batch_latencies: &[Duration],
) {
    let bytes = config.total_records as f64 * config.payload_len as f64;
    println!(
        "write phase: records={} wall={:.3} ms aggregate={:.1} rec/s {:.1} MiB/s",
        config.total_records,
        wall.as_secs_f64() * 1e3,
        config.total_records as f64 / wall.as_secs_f64(),
        bytes / (1024.0 * 1024.0) / wall.as_secs_f64()
    );
    println!(
        "  batch latency: calls={} p50={} p99={} p999={} max={}",
        all_batch_latencies.len(),
        micros(percentile(all_batch_latencies, 0.50)),
        micros(percentile(all_batch_latencies, 0.99)),
        micros(percentile(all_batch_latencies, 0.999)),
        micros(*all_batch_latencies.last().expect("latencies")),
    );
    for result in results {
        println!(
            "  zone {}: records={} append_wall={:.3} ms flush={:.3} ms durable={} syncs={}",
            result.zone.get(),
            result.metrics.records,
            result.append_elapsed.as_secs_f64() * 1e3,
            result.flush_elapsed.as_secs_f64() * 1e3,
            result.durable,
            result.metrics.syncs
        );
    }
}

fn print_replay_summary(config: &BenchConfig, wall: Duration, results: &[ReplayResult]) {
    let bytes = config.total_records as f64 * config.payload_len as f64;
    println!(
        "replay phase: records={} wall={:.3} ms aggregate={:.1} rec/s {:.1} MiB/s",
        config.total_records,
        wall.as_secs_f64() * 1e3,
        config.total_records as f64 / wall.as_secs_f64(),
        bytes / (1024.0 * 1024.0) / wall.as_secs_f64()
    );
    let mut latencies: Vec<Duration> = results.iter().map(|result| result.replay_elapsed).collect();
    latencies.sort_unstable();
    println!(
        "  per-zone replay: p50={:.3} ms max={:.3} ms",
        percentile(&latencies, 0.50).as_secs_f64() * 1e3,
        latencies.last().expect("replay latencies").as_secs_f64() * 1e3,
    );
    let mut visits: Vec<Duration> = results.iter().map(|result| result.visit_elapsed).collect();
    visits.sort_unstable();
    let visit_sum: f64 = visits.iter().map(|d| d.as_secs_f64()).sum();
    println!(
        "  visitor replay (one reused buffer, no per-record alloc): per-zone p50={:.3} ms max={:.3} ms, aggregate={:.1} rec/s",
        percentile(&visits, 0.50).as_secs_f64() * 1e3,
        visits.last().expect("visit latencies").as_secs_f64() * 1e3,
        config.total_records as f64 / visit_sum
    );
    for result in results {
        println!(
            "  zone {}: records={} lsn={}..={} replay={:.3} ms visit={:.3} ms",
            result.zone.get(),
            result.records,
            result.first_lsn,
            result.last_lsn,
            result.replay_elapsed.as_secs_f64() * 1e3,
            result.visit_elapsed.as_secs_f64() * 1e3
        );
    }
}

fn env_usize(key: &str, default: usize) -> usize {
    env::var(key)
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(default)
}

fn percentile(sorted: &[Duration], p: f64) -> Duration {
    let index = (((sorted.len() - 1) as f64) * p).round() as usize;
    sorted[index]
}

fn micros(duration: Duration) -> String {
    format!("{:.2} us", duration.as_secs_f64() * 1e6)
}

fn temp_root(label: &str) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("time")
        .as_nanos();
    env::temp_dir().join(format!("trit-store-{}-{label}-{stamp}", std::process::id()))
}
