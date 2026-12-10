use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use trit_kernel::ZoneId;
use trit_store::{
    cold_open_threads, cold_open_zones, zone_directory, JournalOptions, JournalReader,
    JournalStore, Lsn, MemoryJournal, MemorySnapshotStore, SegmentJournal, SnapshotStore,
    StoreError, SyncPolicy,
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
        let path =
            std::env::temp_dir().join(format!("trit-store-{}-{label}-{stamp}", std::process::id()));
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

#[test]
fn memory_journal_orders_lsn_and_replays() {
    let mut journal = MemoryJournal::new(ZoneId::new(1));
    let result = journal
        .append_batch(&[b"a".as_slice(), b"b".as_slice()], SyncPolicy::Buffered)
        .expect("append");
    assert_eq!(result.first, Lsn::new(1));
    assert_eq!(result.last, Lsn::new(2));
    assert_eq!(result.count, 2);
    assert_eq!(journal.latest_lsn(), Lsn::new(2));

    let all = journal.replay(Lsn::ZERO).expect("replay");
    assert_eq!(all.len(), 2);
    assert_eq!(all[0].lsn, Lsn::new(1));
    assert_eq!(all[1].payload, b"b");

    let after = journal.replay(Lsn::new(1)).expect("replay after");
    assert_eq!(after.len(), 1);
    assert_eq!(after[0].lsn, Lsn::new(2));

    journal.truncate_before(Lsn::new(2));
    assert_eq!(journal.len(), 1);
}

#[test]
fn memory_snapshot_store_roundtrip() {
    let zone = ZoneId::new(3);
    let mut store = MemorySnapshotStore::new();
    let id = store.put(zone, vec![1, 2, 3]).expect("put");
    assert_eq!(store.get(id).expect("get").as_slice(), [1, 2, 3]);
    assert_eq!(store.list(zone).expect("list"), vec![id]);
    assert!(store.list(ZoneId::new(4)).expect("other zone").is_empty());
    assert!(matches!(
        store.get(trit_store::SnapshotId::new(999)),
        Err(StoreError::SnapshotNotFound(_))
    ));
}

#[test]
fn segment_append_replay_and_reopen() {
    let temp = TempDir::new("reopen");
    let zone = ZoneId::new(7);
    let root = &temp.path;
    let options = JournalOptions::default();

    {
        let mut journal =
            SegmentJournal::open(root, zone, options).expect("open new segment journal");
        let result = journal
            .append_batch(&[b"one".as_slice(), b"two".as_slice()], SyncPolicy::Data)
            .expect("append");
        assert_eq!(result.first, Lsn::new(1));
        assert_eq!(result.last, Lsn::new(2));
    }

    {
        let journal = SegmentJournal::open(root, zone, options).expect("reopen");
        assert_eq!(journal.latest_lsn(), Lsn::new(2));
        let records = journal.replay(Lsn::ZERO).expect("replay");
        assert_eq!(records.len(), 2);
        assert_eq!(records[0].payload, b"one");
        assert_eq!(records[1].payload, b"two");
    }

    {
        let mut journal = SegmentJournal::open(root, zone, options).expect("reopen append");
        let result = journal
            .append(b"three", SyncPolicy::Buffered)
            .expect("append after reopen");
        assert_eq!(result.first, Lsn::new(3));
        assert_eq!(journal.latest_lsn(), Lsn::new(3));
    }
}

#[test]
fn zone_lock_rejects_second_writer_and_releases_on_drop() {
    let temp = TempDir::new("lock");
    let zone = ZoneId::new(10);
    let options = JournalOptions::default();

    let first = SegmentJournal::open(&temp.path, zone, options).expect("first writer");
    let second = SegmentJournal::open(&temp.path, zone, options);
    assert!(
        matches!(second, Err(StoreError::ZoneLocked { .. })),
        "second writer must not share the zone"
    );

    drop(first);
    let third = SegmentJournal::open(&temp.path, zone, options).expect("lock released on drop");
    assert_eq!(third.latest_lsn(), Lsn::ZERO);
}

#[test]
fn read_only_journal_shares_lock_and_replays() {
    let temp = TempDir::new("read-only");
    let zone = ZoneId::new(11);
    let options = JournalOptions::default();

    {
        let mut writer = SegmentJournal::open(&temp.path, zone, options).expect("writer");
        writer
            .append_batch(&[b"one".as_slice(), b"two".as_slice()], SyncPolicy::Data)
            .expect("append");
    }

    let reader = JournalReader::open(&temp.path, zone, options).expect("reader");
    let reader_two = JournalReader::open(&temp.path, zone, options).expect("second reader");
    assert_eq!(reader.latest_lsn().expect("latest"), Lsn::new(2));
    assert_eq!(reader.replay(Lsn::ZERO).expect("replay").len(), 2);
    assert_eq!(reader_two.replay(Lsn::ZERO).expect("replay two").len(), 2);

    assert!(
        matches!(
            SegmentJournal::open(&temp.path, zone, options),
            Err(StoreError::ZoneLocked { .. })
        ),
        "writer must not enter while readers hold shared locks"
    );

    drop(reader_two);
    drop(reader);
    let writer = SegmentJournal::open(&temp.path, zone, options).expect("writer after readers");
    assert_eq!(writer.latest_lsn(), Lsn::new(2));
}

#[test]
fn read_only_journal_is_blocked_by_writer() {
    let temp = TempDir::new("read-only-blocked");
    let zone = ZoneId::new(12);
    let options = JournalOptions::default();
    let writer = SegmentJournal::open(&temp.path, zone, options).expect("writer");
    assert!(
        matches!(
            JournalReader::open(&temp.path, zone, options),
            Err(StoreError::ZoneLocked { .. })
        ),
        "shared reader must not enter while writer holds exclusive lock"
    );
    drop(writer);
    let reader = JournalReader::open(&temp.path, zone, options).expect("reader after writer");
    assert_eq!(reader.latest_lsn().expect("latest"), Lsn::ZERO);
}

#[test]
fn read_only_latest_lsn_never_truncates_torn_tail() {
    let temp = TempDir::new("read-only-torn");
    let zone = ZoneId::new(14);
    let options = JournalOptions::default();
    {
        let mut writer = SegmentJournal::open(&temp.path, zone, options).expect("writer");
        writer.append(b"durable", SyncPolicy::Data).expect("append");
    }

    let zone_root = zone_directory(&temp.path, zone);
    let segment = fs::read_dir(&zone_root)
        .expect("read zone")
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .find(|path| path.extension().is_some_and(|ext| ext == "seg"))
        .expect("segment");
    let mut file = fs::OpenOptions::new()
        .append(true)
        .open(&segment)
        .expect("open for corrupt tail");
    file.write_all(&[0xEE; 7]).expect("write torn tail");
    drop(file);
    let length_with_tail = fs::metadata(&segment).expect("metadata").len();

    let reader = JournalReader::open(&temp.path, zone, options).expect("shared reader");
    assert!(matches!(
        reader.latest_lsn(),
        Err(StoreError::InvalidRecord { .. })
    ));
    assert_eq!(
        fs::metadata(&segment).expect("metadata after read").len(),
        length_with_tail,
        "read-only reader must not truncate the torn tail"
    );
}

#[test]
fn gc_removes_sealed_segments_covered_by_durable_lsn() {
    let temp = TempDir::new("gc");
    let zone = ZoneId::new(15);
    let options = JournalOptions {
        segment_bytes: 128,
        ..JournalOptions::default()
    };
    let payload = [0xCC_u8; 48];
    let mut writer = SegmentJournal::open(&temp.path, zone, options).expect("writer");
    for _ in 0..8 {
        writer.append(&payload, SyncPolicy::Data).expect("append");
    }
    assert_eq!(segment_count(&temp.path, zone), 8);

    let plan = writer.gc_plan_until(Lsn::new(5)).expect("plan gc");
    assert_eq!(plan.segments.len(), 5);
    assert!(plan.bytes > 0);
    assert_eq!(segment_count(&temp.path, zone), 8);

    let report = writer
        .gc_sealed_until(Lsn::new(5))
        .expect("gc sealed segments");
    assert_eq!(report.segments_removed, 5);
    assert!(report.bytes_removed > 0);
    assert_eq!(segment_count(&temp.path, zone), 3);
    assert_eq!(writer.latest_lsn(), Lsn::new(8));
    drop(writer);

    let reader = JournalReader::open(&temp.path, zone, options).expect("reader");
    let records = reader.replay(Lsn::new(5)).expect("replay retained suffix");
    assert_eq!(records.len(), 3);
    assert_eq!(records[0].lsn, Lsn::new(6));
    assert_eq!(records[2].lsn, Lsn::new(8));
}

fn segment_count(root: &std::path::Path, zone: ZoneId) -> usize {
    fs::read_dir(zone_directory(root, zone))
        .expect("zone dir")
        .filter_map(Result::ok)
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "seg"))
        .count()
}

#[test]
fn journal_reader_builds_and_validates_snapshot_manifest() {
    let temp = TempDir::new("manifest");
    let zone = ZoneId::new(13);
    let options = JournalOptions {
        segment_bytes: 128,
        ..JournalOptions::default()
    };
    let payload = [0xCD_u8; 48];
    {
        let mut writer = SegmentJournal::open(&temp.path, zone, options).expect("writer");
        for _ in 0..5 {
            writer.append(&payload, SyncPolicy::Data).expect("append");
        }
    }

    let reader = JournalReader::open(&temp.path, zone, options).expect("reader");
    let meta = reader
        .snapshot_meta(Lsn::new(5))
        .expect("build snapshot manifest");
    assert_eq!(meta.durable_lsn, Lsn::new(5));
    assert!(!meta.segments.is_empty());
    assert!(meta
        .segments
        .iter()
        .all(|span| span.last_lsn >= span.first_lsn));
    reader
        .validate_snapshot_meta(&meta)
        .expect("manifest matches disk");

    assert!(matches!(
        reader.snapshot_meta(Lsn::new(6)),
        Err(StoreError::InvalidManifest(_))
    ));
    drop(reader);

    {
        let mut writer = SegmentJournal::open(&temp.path, zone, options).expect("writer resume");
        writer
            .append(&payload, SyncPolicy::Data)
            .expect("append after manifest");
    }
    let reader = JournalReader::open(&temp.path, zone, options).expect("reader after append");
    reader
        .validate_snapshot_meta(&meta)
        .expect("manifest remains valid when the journal grows in place");
}

#[test]
fn journal_manifest_rejects_rewritten_segment_prefix() {
    let temp = TempDir::new("prefix-crc");
    let zone = ZoneId::new(14);
    let options = JournalOptions::default();
    {
        let mut writer = SegmentJournal::open(&temp.path, zone, options).expect("writer");
        writer
            .append(b"stable-prefix", SyncPolicy::Data)
            .expect("append");
    }

    let reader = JournalReader::open(&temp.path, zone, options).expect("reader");
    let meta = reader
        .snapshot_meta(Lsn::new(1))
        .expect("build snapshot manifest");
    reader
        .validate_snapshot_meta(&meta)
        .expect("manifest matches disk");
    drop(reader);

    let zone_root = temp.path.join(format!("zone-{}", zone.get()));
    let segment = std::fs::read_dir(&zone_root)
        .expect("zone dir")
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .find(|path| path.extension().is_some_and(|ext| ext == "seg"))
        .expect("segment file");
    let mut bytes = std::fs::read(&segment).expect("read segment");
    let last = bytes.len() - 1;
    bytes[last] ^= 0xFF;
    std::fs::write(&segment, &bytes).expect("rewrite segment prefix");

    let reader = JournalReader::open(&temp.path, zone, options).expect("reader after rewrite");
    // A flipped payload byte is caught by the record CRC while the segment is
    // scanned; either way the manifest no longer describes what is on disk.
    assert!(matches!(
        reader.validate_snapshot_meta(&meta),
        Err(StoreError::InvalidManifest(_)) | Err(StoreError::CrcMismatch { .. })
    ));
}

#[test]
fn journal_manifest_rejects_a_wrong_prefix_crc() {
    let temp = TempDir::new("prefix-crc-field");
    let zone = ZoneId::new(15);
    let options = JournalOptions {
        segment_bytes: 256,
        ..JournalOptions::default()
    };
    {
        let mut writer = SegmentJournal::open(&temp.path, zone, options).expect("writer");
        writer
            .append_batch(&[b"stable-prefix".as_slice()], SyncPolicy::Data)
            .expect("append");
    }

    let reader = JournalReader::open(&temp.path, zone, options).expect("reader");
    let mut meta = reader.cold_manifest().expect("cold manifest");
    meta.segments[0].prefix_crc32 ^= 1;
    assert!(matches!(
        reader.validate_snapshot_meta(&meta),
        Err(StoreError::InvalidManifest(_))
    ));
}

#[test]
fn segment_rolls_and_replays_across_segments() {
    let temp = TempDir::new("roll");
    let zone = ZoneId::new(8);
    let options = JournalOptions {
        segment_bytes: 128,
        ..JournalOptions::default()
    };
    let payload = [0xAB_u8; 48];

    let mut journal = SegmentJournal::open(&temp.path, zone, options).expect("open");
    for _ in 0..5 {
        journal
            .append(&payload, SyncPolicy::Buffered)
            .expect("append");
    }

    let zone_root = zone_directory(&temp.path, zone);
    let segment_count = fs::read_dir(zone_root)
        .expect("read zone dir")
        .filter(|entry| {
            entry
                .as_ref()
                .ok()
                .and_then(|entry| entry.path().extension().map(|ext| ext == "seg"))
                .unwrap_or(false)
        })
        .count();
    assert!(
        segment_count >= 5,
        "expected rolled segments, got {segment_count}"
    );
    assert_eq!(journal.latest_lsn(), Lsn::new(5));

    let records = journal.replay(Lsn::ZERO).expect("replay");
    assert_eq!(records.len(), 5);
    assert_eq!(records[0].lsn, Lsn::new(1));
    assert_eq!(records[4].lsn, Lsn::new(5));
    assert!(records.iter().all(|record| record.payload == payload));
}

#[test]
fn torn_tail_is_truncated_on_open() {
    let temp = TempDir::new("torn");
    let zone = ZoneId::new(9);
    let options = JournalOptions::default();
    let path;

    {
        let mut journal = SegmentJournal::open(&temp.path, zone, options).expect("open");
        journal
            .append_batch(&[b"a".as_slice(), b"b".as_slice()], SyncPolicy::Data)
            .expect("append");
        path = journal.current_segment_path().to_path_buf();
    }

    let before = fs::metadata(&path).expect("metadata before").len();
    {
        use std::io::Write;
        let mut file = fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .expect("open for torn write");
        file.write_all(&[0xDE, 0xAD, 0xBE, 0xEF, 0, 0, 0, 0])
            .expect("write torn tail");
    }

    let journal = SegmentJournal::open(&temp.path, zone, options).expect("recover");
    assert_eq!(journal.latest_lsn(), Lsn::new(2));
    assert_eq!(journal.replay(Lsn::ZERO).expect("replay").len(), 2);

    let after = fs::metadata(&path).expect("metadata after").len();
    assert!(after < before + 8, "torn tail should be truncated");
    assert!(after >= before, "valid records should remain");
}

#[test]
fn crc_mismatch_is_a_hard_error() {
    let temp = TempDir::new("crc");
    let zone = ZoneId::new(10);
    let options = JournalOptions::default();
    let path;

    {
        let mut journal = SegmentJournal::open(&temp.path, zone, options).expect("open");
        journal
            .append(&[1_u8, 2, 3, 4, 5, 6, 7, 8], SyncPolicy::Data)
            .expect("append");
        path = journal.current_segment_path().to_path_buf();
    }

    let mut bytes = fs::read(&path).expect("read segment");
    // 32-byte segment header + 32-byte record header = first payload byte.
    bytes[64] ^= 0xFF;
    fs::write(&path, bytes).expect("write corrupt segment");

    let error = SegmentJournal::open(&temp.path, zone, options).expect_err("CRC must fail");
    assert!(matches!(error, StoreError::CrcMismatch { .. }));
}

#[test]
fn sealed_segment_torn_tail_is_error() {
    let temp = TempDir::new("sealed-torn");
    let zone = ZoneId::new(12);
    let options = JournalOptions {
        segment_bytes: 128,
        ..JournalOptions::default()
    };
    let payload = [0x11_u8; 48];

    {
        let mut journal = SegmentJournal::open(&temp.path, zone, options).expect("open");
        for _ in 0..3 {
            journal
                .append(&payload, SyncPolicy::Buffered)
                .expect("append");
        }
    }

    let zone_root = zone_directory(&temp.path, zone);
    let mut segments: Vec<PathBuf> = fs::read_dir(zone_root)
        .expect("read zone dir")
        .map(|entry| entry.expect("dir entry").path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "seg"))
        .collect();
    segments.sort();
    assert!(
        segments.len() >= 3,
        "expected at least three sealed segments"
    );

    {
        use std::io::Write;
        let mut file = fs::OpenOptions::new()
            .append(true)
            .open(&segments[0])
            .expect("open first segment");
        file.write_all(&[0xDE, 0xAD, 0xBE, 0xEF, 0, 0, 0, 0])
            .expect("write torn tail");
    }

    let journal = SegmentJournal::open(&temp.path, zone, options).expect("open last segment");
    let error = journal
        .replay(Lsn::ZERO)
        .expect_err("sealed torn tail must fail");
    assert!(matches!(error, StoreError::InvalidRecord { .. }));
}

#[test]
fn rejects_empty_batch() {
    let mut journal = MemoryJournal::new(ZoneId::new(11));
    assert!(matches!(
        journal.append_batch(&[], SyncPolicy::Buffered),
        Err(StoreError::EmptyBatch)
    ));
}

#[test]
fn replay_visit_matches_replay_and_reuses_one_buffer() {
    let temp = TempDir::new("visit");
    let zone = ZoneId::new(3);
    let root = &temp.path;
    let options = JournalOptions::default();
    let payloads: Vec<Vec<u8>> = (0..50).map(|i| vec![i as u8; 16 + i * 4]).collect();
    let refs: Vec<&[u8]> = payloads.iter().map(|p| p.as_slice()).collect();
    {
        let mut journal = SegmentJournal::open(root, zone, options).expect("open");
        journal
            .append_batch(&refs, SyncPolicy::Data)
            .expect("append");
    }
    let reader = JournalReader::open(root, zone, options).expect("reader");
    let owned = reader.replay(Lsn::ZERO).expect("replay");

    let mut seen = Vec::new();
    let mut addresses = Vec::new();
    let count = reader
        .replay_visit(Lsn::ZERO, |replayed| {
            assert_eq!(replayed.zone, zone);
            seen.push((replayed.lsn, replayed.payload.to_vec()));
            addresses.push(replayed.payload.as_ptr());
            Ok(())
        })
        .expect("replay_visit");

    assert_eq!(count, 50);
    assert_eq!(seen.len(), owned.len());
    for (i, record) in owned.iter().enumerate() {
        assert_eq!(seen[i].0, record.lsn, "lsn {i}");
        assert_eq!(seen[i].1, record.payload, "payload {i}");
    }
    // The point of the API: one buffer, reused, so addresses must repeat.
    assert!(
        addresses.windows(2).any(|pair| pair[0] == pair[1]),
        "the payload buffer was never reused"
    );
}

#[test]
fn replay_visit_applies_the_after_filter() {
    let temp = TempDir::new("visit-after");
    let zone = ZoneId::new(4);
    let root = &temp.path;
    let options = JournalOptions::default();
    let payloads: Vec<Vec<u8>> = (0..10).map(|i| vec![i as u8; 8]).collect();
    let refs: Vec<&[u8]> = payloads.iter().map(|p| p.as_slice()).collect();
    {
        let mut journal = SegmentJournal::open(root, zone, options).expect("open");
        journal
            .append_batch(&refs, SyncPolicy::Data)
            .expect("append");
    }
    let reader = JournalReader::open(root, zone, options).expect("reader");

    let mut seen = Vec::new();
    let count = reader
        .replay_visit(Lsn::new(7), |replayed| {
            seen.push(replayed.lsn);
            Ok(())
        })
        .expect("replay_visit");
    assert_eq!(count, 3);
    assert_eq!(seen, vec![Lsn::new(8), Lsn::new(9), Lsn::new(10)]);
}

#[test]
fn replay_visit_stops_when_the_visitor_fails() {
    let temp = TempDir::new("visit-err");
    let zone = ZoneId::new(5);
    let root = &temp.path;
    let options = JournalOptions::default();
    let payloads: Vec<Vec<u8>> = (0..25).map(|_| vec![1_u8; 8]).collect();
    let refs: Vec<&[u8]> = payloads.iter().map(|p| p.as_slice()).collect();
    {
        let mut journal = SegmentJournal::open(root, zone, options).expect("open");
        journal
            .append_batch(&refs, SyncPolicy::Data)
            .expect("append");
    }
    let reader = JournalReader::open(root, zone, options).expect("reader");

    let mut seen = 0_usize;
    let error = reader
        .replay_visit(Lsn::ZERO, |_| {
            seen += 1;
            if seen == 10 {
                return Err(StoreError::InvalidManifest("visitor said stop"));
            }
            Ok(())
        })
        .expect_err("visitor error must propagate");
    assert!(matches!(
        error,
        StoreError::InvalidManifest("visitor said stop")
    ));
    assert_eq!(seen, 10, "the walk must stop where the visitor failed");
}

fn small_segments() -> JournalOptions {
    JournalOptions {
        segment_bytes: 256,
        ..JournalOptions::default()
    }
}

#[test]
fn cold_manifest_matches_the_three_separate_calls() {
    let temp = TempDir::new("cold-manifest");
    let zone = ZoneId::new(9);
    let options = small_segments();
    let payloads: Vec<Vec<u8>> = (0..40).map(|i| vec![(i % 97) as u8; 64]).collect();
    {
        // A batch only rolls once, so several batches are what makes several
        // segments (see `append_batch`).
        let mut journal = SegmentJournal::open(&temp.path, zone, options).expect("open");
        for chunk in payloads.chunks(5) {
            let refs: Vec<&[u8]> = chunk.iter().map(|p| p.as_slice()).collect();
            journal
                .append_batch(&refs, SyncPolicy::Data)
                .expect("append");
        }
    }

    let reader = JournalReader::open(&temp.path, zone, options).expect("reader");
    let cold = reader.cold_manifest().expect("cold manifest");
    assert!(
        cold.segments.len() > 1,
        "the point is several segments, got {}",
        cold.segments.len()
    );

    let latest = reader.latest_lsn().expect("latest");
    let three = reader.snapshot_meta(latest).expect("meta");
    reader.validate_snapshot_meta(&three).expect("validate");

    assert_eq!(cold.durable_lsn, latest);
    assert_eq!(cold.segments, three.segments);
}

#[test]
fn manifest_crc_is_the_byte_prefix_crc_after_the_segment_grows() {
    let temp = TempDir::new("cold-grow");
    let zone = ZoneId::new(10);
    let options = small_segments();
    let payloads: Vec<Vec<u8>> = (0..10).map(|i| vec![(i % 5) as u8; 32]).collect();
    let refs: Vec<&[u8]> = payloads.iter().map(|p| p.as_slice()).collect();
    {
        let mut journal = SegmentJournal::open(&temp.path, zone, options).expect("open");
        journal
            .append_batch(&refs, SyncPolicy::Data)
            .expect("append");
    }

    let reader = JournalReader::open(&temp.path, zone, options).expect("reader");
    let before = reader.cold_manifest().expect("manifest");
    drop(reader);

    {
        let mut journal = SegmentJournal::open(&temp.path, zone, options).expect("reopen");
        journal
            .append_batch(&[b"later".as_slice()], SyncPolicy::Data)
            .expect("append later");
    }

    // The stored CRC was hashed during the scan; this run compares it against a
    // plain read of the same prefix bytes, so a wrong one-pass fold shows up here.
    let reader = JournalReader::open(&temp.path, zone, options).expect("reader");
    reader
        .validate_snapshot_meta(&before)
        .expect("growth must not invalidate the manifest prefix");
    let after = reader.cold_manifest().expect("manifest after growth");
    assert_eq!(after.durable_lsn, Lsn::new(11));
}
#[test]
fn cold_open_zones_matches_per_zone_manifests() {
    let temp = TempDir::new("cold-open-zones");
    let options = JournalOptions {
        segment_bytes: 64 * 1024,
        ..JournalOptions::default()
    };
    let zones: Vec<ZoneId> = (1..=4).map(ZoneId::new).collect();
    for zone in &zones {
        let mut journal = SegmentJournal::open(&temp.path, *zone, options).expect("open");
        for round in 0..40u8 {
            journal
                .append_batch(&[[round; 96].as_slice()], SyncPolicy::Data)
                .expect("append");
        }
    }

    let cold = cold_open_zones(&temp.path, &zones, options, 2).expect("cold open");
    assert_eq!(cold.len(), zones.len());
    for (index, opened) in cold.iter().enumerate() {
        assert_eq!(
            opened.zone, zones[index],
            "results must stay sorted by zone"
        );
        let reader = JournalReader::open(&temp.path, opened.zone, options).expect("reader");
        assert_eq!(
            opened.meta,
            reader.cold_manifest().expect("manifest"),
            "pooled cold open must equal the single-zone call"
        );
        assert_eq!(opened.meta.durable_lsn, Lsn::new(40));
    }

    // Workers are capped by the zone count, and 0 means min(zones, cores).
    assert_eq!(cold_open_threads(1, 8), 1);
    assert_eq!(cold_open_threads(8, 3), 3);
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
    assert_eq!(cold_open_threads(8, 0), 8.min(cores));
    // An empty zone list is a no-op, not a zero-worker panic.
    assert!(cold_open_zones(&temp.path, &[], options, 4)
        .expect("empty")
        .is_empty());
}
