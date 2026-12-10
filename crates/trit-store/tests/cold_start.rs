use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use trit_kernel::ZoneId;
use trit_store::{
    cold_start_zone, cold_start_zones, FileSnapshotStore, JournalOptions, JournalReader,
    JournalStore, Lsn, SegmentJournal, StoreError, SyncPolicy,
};

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("time")
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "trit-cold-start-{}-{label}-{stamp}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn options() -> JournalOptions {
    JournalOptions {
        segment_bytes: 64 * 1024,
        ..JournalOptions::default()
    }
}

fn append(journal: &mut SegmentJournal, payload: &[u8], count: usize) {
    for _ in 0..count {
        journal
            .append_batch(&[payload], SyncPolicy::Data)
            .expect("append");
    }
}

/// Snapshot at LSN 5, three more records after it: the tail must be exactly
/// those three, and the journal tail must be the last appended LSN.
#[test]
fn cold_start_uses_the_snapshot_and_replays_only_the_tail() {
    let temp = TempDir::new("with-snapshot");
    let zone = ZoneId::new(1);
    let opts = options();

    {
        let mut journal = SegmentJournal::open(&temp.path, zone, opts).expect("open");
        append(&mut journal, &[7_u8; 128], 5);
    }
    let meta = {
        let reader = JournalReader::open(&temp.path, zone, opts).expect("reader");
        reader.snapshot_meta(Lsn::new(5)).expect("snapshot meta")
    };
    {
        let mut store = FileSnapshotStore::open(&temp.path).expect("store");
        store
            .put_with_meta(zone, vec![9_u8; 4096], meta)
            .expect("put snapshot");
    }
    {
        let mut journal = SegmentJournal::open(&temp.path, zone, opts).expect("reopen");
        append(&mut journal, &[8_u8; 128], 3);
    }

    let cold = cold_start_zone(&temp.path, zone, opts).expect("cold start");
    assert_eq!(cold.durable_lsn(), Lsn::new(8));
    assert_eq!(cold.snapshot_lsn(), Some(Lsn::new(5)));
    assert_eq!(cold.resume_after(), Lsn::new(5));
    assert_eq!(cold.tail_records, 3, "only the records after the snapshot");
    assert_eq!(cold.tail_bytes, 3 * 128);
    let snapshot = cold.snapshot.as_ref().expect("snapshot must be loaded");
    assert_eq!(snapshot.payload.len(), 4096);
    assert_eq!(snapshot.payload[0], 9);
    assert_eq!(
        cold.manifest.segments.last().expect("span").last_lsn,
        Lsn::new(8)
    );
}

/// A zone that never took a snapshot is a pure journal replay from zero.
#[test]
fn cold_start_without_a_snapshot_replays_everything() {
    let temp = TempDir::new("no-snapshot");
    let zone = ZoneId::new(2);
    let opts = options();
    {
        let mut journal = SegmentJournal::open(&temp.path, zone, opts).expect("open");
        append(&mut journal, &[1_u8; 64], 4);
    }

    let cold = cold_start_zone(&temp.path, zone, opts).expect("cold start");
    assert!(cold.snapshot.is_none());
    assert_eq!(cold.snapshot_lsn(), None);
    assert_eq!(cold.resume_after(), Lsn::ZERO);
    assert_eq!(cold.tail_records, 4);
    assert_eq!(cold.tail_bytes, 4 * 64);
    assert_eq!(cold.durable_lsn(), Lsn::new(4));
}

/// A snapshot anchored past the journal tail means the journal lost committed
/// bytes. That must be an error, not a silent fallback to replay-from-zero.
#[test]
fn cold_start_rejects_a_snapshot_ahead_of_the_journal() {
    let temp = TempDir::new("ahead");
    let zone = ZoneId::new(3);
    let opts = options();
    {
        let mut journal = SegmentJournal::open(&temp.path, zone, opts).expect("open");
        append(&mut journal, &[2_u8; 64], 8);
    }
    let meta = {
        let reader = JournalReader::open(&temp.path, zone, opts).expect("reader");
        reader.snapshot_meta(Lsn::new(8)).expect("snapshot meta")
    };
    {
        let mut store = FileSnapshotStore::open(&temp.path).expect("store");
        store
            .put_with_meta(zone, vec![3_u8; 256], meta)
            .expect("put snapshot");
    }
    // Rewrite the journal with fewer records: the snapshot now points past it.
    fs::remove_dir_all(temp.path.join("zone-3")).expect("drop journal");
    {
        let mut journal = SegmentJournal::open(&temp.path, zone, opts).expect("reopen");
        append(&mut journal, &[4_u8; 64], 3);
    }

    match cold_start_zone(&temp.path, zone, opts) {
        Err(StoreError::SnapshotAheadOfJournal { snapshot, journal }) => {
            assert_eq!(snapshot, Lsn::new(8));
            assert_eq!(journal, Lsn::new(3));
        }
        other => panic!("expected SnapshotAheadOfJournal, got {other:?}"),
    }
}

/// The pooled entry must agree with the single-zone one and stay sorted.
#[test]
fn cold_start_zones_matches_the_single_zone_call() {
    let temp = TempDir::new("pooled");
    let opts = options();
    let zones: Vec<ZoneId> = (1..=3).map(ZoneId::new).collect();

    for zone in &zones {
        {
            let mut journal = SegmentJournal::open(&temp.path, *zone, opts).expect("open");
            append(&mut journal, &[5_u8; 96], 5);
        }
        let meta = {
            let reader = JournalReader::open(&temp.path, *zone, opts).expect("reader");
            reader.snapshot_meta(Lsn::new(5)).expect("snapshot meta")
        };
        {
            let mut store = FileSnapshotStore::open(&temp.path).expect("store");
            store
                .put_with_meta(*zone, vec![6_u8; 512], meta)
                .expect("put snapshot");
        }
        {
            let mut journal = SegmentJournal::open(&temp.path, *zone, opts).expect("reopen");
            append(&mut journal, &[7_u8; 96], 2);
        }
    }

    let opened = cold_start_zones(&temp.path, &zones, opts, 2).expect("pooled cold start");
    assert_eq!(opened.len(), zones.len());
    for (index, cold) in opened.iter().enumerate() {
        assert_eq!(cold.zone, zones[index], "results stay sorted by zone");
        let single = cold_start_zone(&temp.path, cold.zone, opts).expect("single");
        assert_eq!(cold.durable_lsn(), single.durable_lsn());
        assert_eq!(cold.snapshot_lsn(), single.snapshot_lsn());
        assert_eq!(cold.tail_records, single.tail_records);
        assert_eq!(cold.tail_records, 2);
        assert_eq!(cold.tail_bytes, 2 * 96);
        assert_eq!(cold.manifest, single.manifest);
    }
}
/// The manifest-based validator must accept and reject exactly like the disk
/// walk, and must not re-read sealed segments to do it.
#[test]
fn manifest_based_validation_matches_the_disk_walk() {
    let temp = TempDir::new("validate-against");
    let zone = ZoneId::new(4);
    let opts = JournalOptions {
        segment_bytes: 4 * 1024,
        ..options()
    };
    {
        let mut journal = SegmentJournal::open(&temp.path, zone, opts).expect("open");
        append(&mut journal, &[3_u8; 512], 40);
    }
    let reader = JournalReader::open(&temp.path, zone, opts).expect("reader");
    let snapshot = reader.snapshot_meta(Lsn::new(20)).expect("snapshot meta");
    let proven = reader.cold_manifest().expect("manifest");
    assert!(snapshot.segments.len() > 1, "want several segments");

    // Healthy journal: both paths accept. This also covers the segment that grew
    // after the snapshot, which is the only one the fast path has to read.
    reader
        .validate_snapshot_meta(&snapshot)
        .expect("disk walk accepts");
    reader
        .validate_snapshot_against(&snapshot, &proven)
        .expect("manifest-based accepts");

    // A forged prefix CRC is rejected by both.
    let mut forged_crc = snapshot.clone();
    forged_crc.segments[0].prefix_crc32 ^= 1;
    assert!(reader.validate_snapshot_meta(&forged_crc).is_err());
    assert!(matches!(
        reader.validate_snapshot_against(&forged_crc, &proven),
        Err(StoreError::InvalidManifest(_))
    ));

    // A span longer than the segment on disk is rejected by both.
    let mut forged_len = snapshot.clone();
    forged_len.segments[0].file_len += 4096;
    assert!(reader.validate_snapshot_meta(&forged_len).is_err());
    assert!(matches!(
        reader.validate_snapshot_against(&forged_len, &proven),
        Err(StoreError::InvalidManifest(_))
    ));

    // A snapshot anchored past the proven journal is the dedicated error. Both
    // manifests are individually well-formed, so this cannot be a coverage error.
    let later = reader.snapshot_meta(Lsn::new(40)).expect("later meta");
    assert!(matches!(
        reader.validate_snapshot_against(&later, &snapshot),
        Err(StoreError::SnapshotAheadOfJournal { .. })
    ));
}
