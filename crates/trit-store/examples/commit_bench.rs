//! CommitCoordinator producer-latency benchmark.
//!
//! Run:
//!   cargo run -p trit-store --release --example commit_bench
//!
//! This measures append -> LSN-assignment latency, not fsync latency. The
//! final `flush()` and post-flush replay are measured separately.

use std::env;
use std::error::Error;
use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use trit_kernel::ZoneId;
use trit_store::{
    CommitCoordinator, CommitOptions, JournalOptions, JournalStore, Lsn, SegmentJournal,
};

fn main() -> Result<(), Box<dyn Error>> {
    let records = env::var("TRIT_BENCH_RECORDS")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(20_000);
    let payload_len = env::var("TRIT_BENCH_PAYLOAD")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(128);

    let configs = [
        (
            "tight / single",
            CommitOptions {
                max_batch_records: 1024,
                max_delay: Duration::from_millis(2),
                queue_capacity: 1024,
                ..CommitOptions::default()
            },
            1,
        ),
        ("default / single", CommitOptions::default(), 1),
        ("default / batch=1000", CommitOptions::default(), 1000),
        (
            "tick / batch=1000",
            CommitOptions {
                max_batch_records: 8192,
                max_delay: Duration::from_millis(16),
                queue_capacity: 1024,
                ..CommitOptions::default()
            },
            1000,
        ),
    ];

    for (label, options, batch_size) in configs {
        run_config(label, options, records, payload_len, batch_size)?;
    }
    Ok(())
}

fn run_config(
    label: &str,
    commit_options: CommitOptions,
    records: usize,
    payload_len: usize,
    batch_size: usize,
) -> Result<(), Box<dyn Error>> {
    assert!(
        batch_size > 0 && records.is_multiple_of(batch_size),
        "records must be divisible by batch_size"
    );
    let root = temp_root("commit-bench");
    fs::create_dir_all(&root)?;
    let zone = ZoneId::new(1);
    let journal_options = JournalOptions {
        segment_bytes: 64 * 1024 * 1024,
        max_record_bytes: 4096,
    };
    let payload = vec![0x5A_u8; payload_len];
    let refs: Vec<&[u8]> = std::iter::repeat_n(payload.as_slice(), batch_size).collect();
    let calls = records / batch_size;

    let coordinator = CommitCoordinator::open(&root, zone, journal_options, commit_options)?;
    let mut latencies = Vec::with_capacity(calls);
    let total_start = Instant::now();
    for _ in 0..calls {
        let start = Instant::now();
        coordinator.append_batch(&refs)?;
        latencies.push(start.elapsed());
    }
    let total = total_start.elapsed();
    latencies.sort_unstable();

    let flush_start = Instant::now();
    let durable = coordinator.flush()?;
    let flush_elapsed = flush_start.elapsed();

    let seconds = total.as_secs_f64();
    let mib = (records as f64 * payload_len as f64) / (1024.0 * 1024.0);
    println!(
        "commit / {label}: records={records} batch={batch_size} payload={payload_len} B total={:.3} ms throughput={:.1} rec/s {:.1} MiB/s",
        seconds * 1e3,
        records as f64 / seconds,
        mib / seconds
    );
    println!(
        "  calls={calls} p50={} p99={} p999={} max={}",
        micros(percentile(&latencies, 0.50)),
        micros(percentile(&latencies, 0.99)),
        micros(percentile(&latencies, 0.999)),
        micros(*latencies.last().expect("samples are non-empty")),
    );
    println!(
        "  flush: durable={durable} written={} wall={:.3} ms",
        coordinator.written_lsn(),
        flush_elapsed.as_secs_f64() * 1e3
    );

    drop(coordinator);
    let journal = SegmentJournal::open(&root, zone, journal_options)?;
    let replayed = journal.replay(Lsn::ZERO)?;
    println!("  replay_after_flush: records={}", replayed.len());
    assert_eq!(replayed.len(), records);

    fs::remove_dir_all(&root)?;
    Ok(())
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
