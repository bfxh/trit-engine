//! Snapshot write/load cost: the other half of a cold start.
//!
//! `cold_open_bench` covers the journal. This one covers `FileSnapshotStore`:
//! `put_with_meta` (temp file + `sync_data` + rename) and `get_with_meta`
//! (header, manifest, payload, CRC).
//!
//! Run:
//!   cargo run -p trit-store --release --example snapshot_bench
//!
//! Environment:
//!   TRIT_SNAP_ZONES    number of zones (default 8)
//!   TRIT_SNAP_MIB      snapshot payload per zone, MiB (default 16)
//!   TRIT_SNAP_RECORDS  journal records per zone, so the manifest is real (default 1_000)

use std::env;
use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::process;
use std::time::{Duration, Instant};

use trit_kernel::ZoneId;
use trit_store::{
    FileSnapshotStore, JournalOptions, JournalReader, JournalStore, Lsn, SegmentJournal,
    SnapshotId, SnapshotMeta, SnapshotStore, SyncPolicy,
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

/// A real manifest: append records, then ask the journal what it now holds.
fn manifest_for(root: &Path, zone: ZoneId, records: usize) -> Result<SnapshotMeta, Box<dyn Error>> {
    let options = JournalOptions::default();
    {
        let mut journal = SegmentJournal::open(root, zone, options)?;
        let payload = vec![0x5A_u8; 64];
        let refs: Vec<&[u8]> = std::iter::repeat_n(payload.as_slice(), records).collect();
        journal.append_batch(&refs, SyncPolicy::Data)?;
    }
    let reader = JournalReader::open(root, zone, options)?;
    Ok(reader.cold_manifest()?)
}

/// Same discovery rule as `FileSnapshotStore`: one `zone-N/{id}.snap` under the root.
fn snapshot_path(root: &Path, id: SnapshotId) -> Result<PathBuf, Box<dyn Error>> {
    for entry in fs::read_dir(root)? {
        let path = entry?.path().join(format!("{:020}.snap", id.get()));
        if path.exists() {
            return Ok(path);
        }
    }
    Err(format!("snapshot {id:?} not found under {}", root.display()).into())
}

fn main() -> Result<(), Box<dyn Error>> {
    let zones = env_usize("TRIT_SNAP_ZONES", 8);
    let mib = env_usize("TRIT_SNAP_MIB", 16);
    let records = env_usize("TRIT_SNAP_RECORDS", 1_000);
    assert!(zones > 0 && mib > 0 && records > 0);

    let base = env::temp_dir().join(format!("trit-snap-bench-{}", process::id()));
    let _ = fs::remove_dir_all(&base);
    let journal_root = base.join("journal");
    let snapshot_root = base.join("snapshots");
    fs::create_dir_all(&journal_root)?;
    fs::create_dir_all(&snapshot_root)?;

    let payload_len = mib * 1024 * 1024;
    let payload: Vec<u8> = (0..payload_len).map(|i| (i % 251) as u8).collect();

    // put: temp file, header+manifest+payload, sync_data, rename
    let mut store = FileSnapshotStore::open(&snapshot_root)?;
    let mut put_latencies = Vec::with_capacity(zones);
    let mut ids = Vec::with_capacity(zones);
    let put_start = Instant::now();
    for index in 0..zones {
        let zone = ZoneId::new(index as u64 + 1);
        let meta = manifest_for(&journal_root, zone, records)?;
        let begin = Instant::now();
        let id = store.put_with_meta(zone, payload.clone(), meta)?;
        put_latencies.push(begin.elapsed());
        ids.push((zone, id));
    }
    let put_wall = put_start.elapsed();

    // get: header, manifest, payload, CRC over both
    let mut get_latencies = Vec::with_capacity(zones);
    let get_start = Instant::now();
    for (zone, id) in &ids {
        let begin = Instant::now();
        let snapshot = store.get_with_meta(*id)?;
        get_latencies.push(begin.elapsed());
        assert_eq!(snapshot.payload.len(), payload_len);
        assert_eq!(snapshot.payload[0], payload[0]);
        assert_eq!(snapshot.payload[payload_len - 1], payload[payload_len - 1]);
        assert!(snapshot.meta.durable_lsn > Lsn::ZERO);
        assert!(snapshot
            .meta
            .segments
            .iter()
            .all(|s| s.first_lsn <= s.last_lsn));
        assert!(
            store.list(*zone)?.contains(id),
            "zone {:?} does not list its snapshot",
            zone
        );
    }
    let get_wall = get_start.elapsed();

    // Attribution: `fs::read` is the same bytes without header parsing or CRC.
    let mut raw_latencies = Vec::with_capacity(zones);
    let raw_start = Instant::now();
    for (_, id) in &ids {
        let path = snapshot_path(store.snapshot_root(), *id)?;
        let begin = Instant::now();
        let bytes = fs::read(&path)?;
        raw_latencies.push(begin.elapsed());
        assert!(
            bytes.len() > payload_len,
            "snapshot file is smaller than its payload"
        );
    }
    let raw_wall = raw_start.elapsed();

    put_latencies.sort_unstable();
    get_latencies.sort_unstable();
    let mib_total = (zones * mib) as f64;
    println!(
        "snapshot bench: zones={zones} payload={mib} MiB/zone total={mib_total:.0} MiB manifest_records={records}"
    );
    println!(
        "  put:  wall={:.1} ms  {:.2} MiB/s  p50={:.2} ms (temp + sync_data + rename)",
        put_wall.as_secs_f64() * 1e3,
        mib_total / put_wall.as_secs_f64(),
        percentile(&put_latencies, 0.50).as_secs_f64() * 1e3
    );
    println!(
        "  get:  wall={:.1} ms  {:.2} MiB/s  p50={:.2} ms (header + manifest + payload + CRC)",
        get_wall.as_secs_f64() * 1e3,
        mib_total / get_wall.as_secs_f64(),
        percentile(&get_latencies, 0.50).as_secs_f64() * 1e3
    );
    println!(
        "  raw:  wall={:.1} ms  {:.2} MiB/s  p50={:.2} ms (fs::read only; get - raw = CRC + header/manifest)",
        raw_wall.as_secs_f64() * 1e3,
        mib_total / raw_wall.as_secs_f64(),
        percentile(&raw_latencies, 0.50).as_secs_f64() * 1e3
    );
    println!(
        "  per-zone put/get p50: {:.2} / {:.2} ms for {mib} MiB",
        percentile(&put_latencies, 0.50).as_secs_f64() * 1e3,
        percentile(&get_latencies, 0.50).as_secs_f64() * 1e3
    );

    fs::remove_dir_all(&base).ok();
    Ok(())
}
