//! Reproducible microbenchmark for the M1.5 journal.
//!
//! Run:
//!   cargo run -p trit-store --release --example journal_bench
//!
//! Environment:
//!   TRIT_BENCH_RECORDS  records in the single-append run (default 20_000)
//!   TRIT_BENCH_PAYLOAD  payload bytes (default 128)

use std::env;
use std::error::Error;
use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use trit_kernel::ZoneId;
use trit_store::{JournalOptions, JournalStore, Lsn, MemoryJournal, SegmentJournal, SyncPolicy};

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

    let root = temp_root("journal-bench");
    fs::create_dir_all(&root)?;

    let zone = ZoneId::new(1);
    let options = JournalOptions {
        segment_bytes: 64 * 1024 * 1024,
        max_record_bytes: 4096,
    };
    let payload = vec![0xA5_u8; payload_len];

    let mut journal = SegmentJournal::open(&root, zone, options)?;
    let mut latencies = Vec::with_capacity(records);
    let total_start = Instant::now();
    for _ in 0..records {
        let start = Instant::now();
        journal.append(&payload, SyncPolicy::Buffered)?;
        latencies.push(start.elapsed());
    }
    let total = total_start.elapsed();

    latencies.sort_unstable();
    print_run(
        "segment / single append / buffered",
        records,
        payload_len,
        total,
        &latencies,
    );

    let replay_start = Instant::now();
    let replayed = journal.replay(Lsn::ZERO)?;
    let replay_elapsed = replay_start.elapsed();
    println!(
        "segment / replay: records={} total={:.3} ms throughput={:.1} rec/s",
        replayed.len(),
        replay_elapsed.as_secs_f64() * 1e3,
        replayed.len() as f64 / replay_elapsed.as_secs_f64()
    );

    for (group_size, group_batches) in [(1, 256), (64, 256), (1024, 32)] {
        let group_refs: Vec<&[u8]> = std::iter::repeat_n(payload.as_slice(), group_size).collect();
        let mut group_latencies = Vec::with_capacity(group_batches);
        let group_start = Instant::now();
        for _ in 0..group_batches {
            let start = Instant::now();
            journal.append_batch(&group_refs, SyncPolicy::Data)?;
            group_latencies.push(start.elapsed());
        }
        let group_total = group_start.elapsed();
        group_latencies.sort_unstable();
        print_run(
            &format!("segment / group append / fsync / group={group_size}"),
            group_size * group_batches,
            payload_len,
            group_total,
            &group_latencies,
        );
    }

    let mut memory = MemoryJournal::new(zone);
    let mut memory_latencies = Vec::with_capacity(records);
    let memory_start = Instant::now();
    for _ in 0..records {
        let start = Instant::now();
        memory.append(&payload, SyncPolicy::Buffered)?;
        memory_latencies.push(start.elapsed());
    }
    let memory_total = memory_start.elapsed();
    memory_latencies.sort_unstable();
    print_run(
        "memory / single append / buffered",
        records,
        payload_len,
        memory_total,
        &memory_latencies,
    );

    fs::remove_dir_all(&root)?;
    Ok(())
}

fn print_run(
    label: &str,
    records: usize,
    payload_len: usize,
    total: Duration,
    samples: &[Duration],
) {
    let seconds = total.as_secs_f64();
    let mib = (records as f64 * payload_len as f64) / (1024.0 * 1024.0);
    println!(
        "{label}: records={records} payload={payload_len} B total={:.3} ms throughput={:.1} rec/s {:.1} MiB/s",
        seconds * 1e3,
        records as f64 / seconds,
        mib / seconds
    );
    println!(
        "  p50={} p99={} p999={} max={}",
        micros(percentile(samples, 0.50)),
        micros(percentile(samples, 0.99)),
        micros(percentile(samples, 0.999)),
        micros(*samples.last().expect("samples are non-empty")),
    );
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
