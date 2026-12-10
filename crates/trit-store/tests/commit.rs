use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use trit_kernel::ZoneId;
use trit_store::{
    CommitCoordinator, CommitOptions, JournalOptions, JournalReader, JournalStore, Lsn,
    SegmentJournal, StoreError,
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
            "trit-commit-{}-{label}-{stamp}",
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

fn commit_options(max_batch_records: usize, max_delay: Duration) -> CommitOptions {
    CommitOptions {
        max_batch_records,
        max_delay,
        queue_capacity: 128,
        max_batch_bytes: 8 * 1024 * 1024,
        fail_sync_at: None,
    }
}

#[test]
fn coordinator_flush_and_reopen() {
    let temp = TempDir::new("flush-reopen");
    let zone = ZoneId::new(20);
    let journal_options = JournalOptions::default();
    let options = commit_options(64, Duration::from_millis(5));

    {
        let coordinator =
            CommitCoordinator::open(&temp.path, zone, journal_options, options).expect("open");
        let first = coordinator
            .append_batch(&[b"one".as_slice(), b"two".as_slice()])
            .expect("append");
        assert_eq!(first.first, Lsn::new(1));
        assert_eq!(first.last, Lsn::new(2));
        let second = coordinator.append(b"three").expect("append");
        assert_eq!(second.first, Lsn::new(3));
        assert_eq!(coordinator.written_lsn(), Lsn::new(3));

        let durable = coordinator.flush().expect("flush");
        assert_eq!(durable, Lsn::new(3));
        assert_eq!(coordinator.durable_lsn(), Lsn::new(3));
    }

    let journal = SegmentJournal::open(&temp.path, zone, journal_options).expect("reopen");
    assert_eq!(journal.latest_lsn(), Lsn::new(3));
    let records = journal.replay(Lsn::ZERO).expect("replay");
    assert_eq!(records.len(), 3);
    assert_eq!(records[2].payload, b"three");
}

#[test]
fn coordinator_rejects_batch_over_byte_budget() {
    let temp = TempDir::new("byte-budget");
    let zone = ZoneId::new(34);
    let options = CommitOptions {
        max_batch_bytes: 4,
        ..commit_options(64, Duration::from_millis(5))
    };
    let coordinator = CommitCoordinator::open(&temp.path, zone, JournalOptions::default(), options)
        .expect("open");
    assert!(matches!(
        coordinator.append(b"12345"),
        Err(StoreError::BatchTooLarge { len: 5, max: 4 })
    ));
    assert_eq!(
        coordinator.append(b"1234").expect("within budget").last,
        Lsn::new(1)
    );
}

#[test]
fn coordinator_builds_snapshot_meta_while_writer_is_alive() {
    let temp = TempDir::new("online-snapshot");
    let zone = ZoneId::new(31);
    let journal_options = JournalOptions::default();
    let coordinator = CommitCoordinator::open(
        &temp.path,
        zone,
        journal_options,
        commit_options(64, Duration::from_millis(5)),
    )
    .expect("open");

    coordinator
        .append_batch(&[b"a".as_slice(), b"b".as_slice()])
        .expect("append");
    let durable = coordinator.flush().expect("flush");
    assert_eq!(durable, Lsn::new(2));

    let meta = coordinator.snapshot_meta().expect("online snapshot meta");
    assert_eq!(meta.durable_lsn, durable);
    assert_eq!(meta.segments.len(), 1);
    assert_eq!(meta.segments[0].first_lsn, Lsn::new(1));
    assert_eq!(meta.segments[0].last_lsn, Lsn::new(2));
    meta.validate().expect("valid manifest");

    // The writer still holds the exclusive lock, so an external reader cannot
    // open concurrently. The online path above is the supported way to get a
    // manifest while writes continue.
    assert!(matches!(
        JournalReader::open(&temp.path, zone, journal_options),
        Err(StoreError::ZoneLocked { .. })
    ));

    drop(coordinator);
    let reader = JournalReader::open(&temp.path, zone, journal_options).expect("reader");
    reader
        .validate_snapshot_meta(&meta)
        .expect("manifest validates after writer exits");
}

#[test]
fn coordinator_reports_metrics_and_injected_sync_failure() {
    let temp = TempDir::new("metrics-fault");
    let zone = ZoneId::new(32);
    let journal_options = JournalOptions::default();
    let options = CommitOptions {
        fail_sync_at: Some(1),
        ..commit_options(64, Duration::from_millis(5))
    };
    let coordinator =
        CommitCoordinator::open(&temp.path, zone, journal_options, options).expect("open");

    coordinator
        .append_batch(&[b"one".as_slice(), b"two".as_slice()])
        .expect("append");
    let metrics_after_append = coordinator.metrics();
    assert_eq!(metrics_after_append.batches, 1);
    assert_eq!(metrics_after_append.records, 2);
    assert_eq!(metrics_after_append.bytes, 6);

    let result = coordinator.flush();
    assert!(result.is_err(), "injected sync must fail the flush");
    assert!(coordinator.metrics().syncs >= 1);

    // The sync thread notices the injected failure asynchronously: right after
    // lush returns it may still be winding down, so wait for it instead of
    // asserting on a snapshot of a moving target (this was a real CI flake).
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while coordinator.metrics().sync_alive {
        assert!(
            std::time::Instant::now() < deadline,
            "sync thread should exit after an injected failure"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
    let metrics = coordinator.metrics();
    assert!(
        metrics.completed_commands >= 1,
        "writer should have consumed the append"
    );
}

#[test]
fn coordinator_collects_sealed_segments_while_writer_is_alive() {
    let temp = TempDir::new("online-gc");
    let zone = ZoneId::new(33);
    let journal_options = JournalOptions {
        segment_bytes: 128,
        ..JournalOptions::default()
    };
    let coordinator = CommitCoordinator::open(
        &temp.path,
        zone,
        journal_options,
        commit_options(64, Duration::from_millis(5)),
    )
    .expect("open");

    let payload = [0xAB_u8; 48];
    for _ in 0..6 {
        coordinator.append(&payload).expect("append");
    }
    let durable = coordinator.flush().expect("flush");
    let meta = coordinator.snapshot_meta().expect("snapshot meta");
    assert_eq!(meta.durable_lsn, durable);
    let report = coordinator
        .gc_sealed_until(durable)
        .expect("online journal gc");
    assert!(report.segments_removed >= 4);
    assert!(report.bytes_removed > 0);

    let next = coordinator.append(&payload).expect("append after gc");
    assert_eq!(next.first, Lsn::new(7));
    assert_eq!(coordinator.flush().expect("flush after gc"), Lsn::new(7));
    drop(coordinator);

    let journal = SegmentJournal::open(&temp.path, zone, journal_options).expect("reopen");
    assert_eq!(journal.latest_lsn(), Lsn::new(7));
    assert_eq!(journal.replay(durable).expect("replay suffix").len(), 1);
}

#[test]
fn coordinator_drop_flushes_queued_work() {
    let temp = TempDir::new("drop-flush");
    let zone = ZoneId::new(21);
    let journal_options = JournalOptions::default();

    {
        let coordinator = CommitCoordinator::open(
            &temp.path,
            zone,
            journal_options,
            commit_options(64, Duration::from_millis(2)),
        )
        .expect("open");
        for index in 0..5_u8 {
            coordinator.append(&[index]).expect("append");
        }
    }

    let journal = SegmentJournal::open(&temp.path, zone, journal_options).expect("reopen");
    assert_eq!(journal.latest_lsn(), Lsn::new(5));
    assert_eq!(journal.replay(Lsn::ZERO).expect("replay").len(), 5);
}

#[test]
fn coordinator_timer_advances_durable_lsn() {
    let temp = TempDir::new("timer");
    let zone = ZoneId::new(22);
    let journal_options = JournalOptions::default();
    let options = commit_options(1000, Duration::from_millis(2));

    let coordinator =
        CommitCoordinator::open(&temp.path, zone, journal_options, options).expect("open");
    let result = coordinator
        .append_batch(&[b"a".as_slice(), b"b".as_slice(), b"c".as_slice()])
        .expect("append");
    assert_eq!(result.last, Lsn::new(3));

    let deadline = Instant::now() + Duration::from_millis(500);
    while coordinator.durable_lsn() < Lsn::new(3) {
        assert!(
            Instant::now() < deadline,
            "timer flush did not advance durable_lsn"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(coordinator.durable_lsn(), Lsn::new(3));
}

#[test]
fn coordinator_handles_many_batches() {
    let temp = TempDir::new("many");
    let zone = ZoneId::new(23);
    let journal_options = JournalOptions::default();
    let coordinator = CommitCoordinator::open(
        &temp.path,
        zone,
        journal_options,
        commit_options(8, Duration::from_millis(1)),
    )
    .expect("open");

    for index in 0..100_u32 {
        coordinator.append(&[index as u8]).expect("append");
    }
    assert_eq!(coordinator.flush().expect("flush"), Lsn::new(100));
    assert_eq!(coordinator.durable_lsn(), Lsn::new(100));
}

#[test]
fn coordinator_rolls_segments_and_flushes() {
    let temp = TempDir::new("roll");
    let zone = ZoneId::new(25);
    let payload = [0x5A_u8; 16];
    // 32 B segment header + two 48 B records per segment.
    let journal_options = JournalOptions {
        segment_bytes: 32 + 2 * 48,
        max_record_bytes: 64,
    };
    let coordinator = CommitCoordinator::open(
        &temp.path,
        zone,
        journal_options,
        commit_options(1000, Duration::from_millis(5)),
    )
    .expect("open");

    let mut last = Lsn::ZERO;
    for _ in 0..8 {
        last = coordinator.append(&payload).expect("append").last;
    }
    assert_eq!(coordinator.flush().expect("flush"), last);

    let zone_root = trit_store::zone_directory(&temp.path, zone);
    let segments = fs::read_dir(&zone_root)
        .expect("read zone dir")
        .filter_map(Result::ok)
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "seg"))
        .count();
    assert_eq!(
        segments, 4,
        "8 records at 2 per segment must roll 4 segments"
    );

    drop(coordinator);
    let journal = SegmentJournal::open(&temp.path, zone, journal_options).expect("reopen");
    assert_eq!(journal.latest_lsn(), last);
    assert_eq!(journal.replay(Lsn::ZERO).expect("replay").len(), 8);
}

#[test]
fn coordinator_rejects_empty_batch() {
    let temp = TempDir::new("empty");
    let coordinator = CommitCoordinator::open(
        &temp.path,
        ZoneId::new(24),
        JournalOptions::default(),
        CommitOptions::default(),
    )
    .expect("open");
    assert!(matches!(
        coordinator.append_batch(&[]),
        Err(StoreError::EmptyBatch)
    ));
}

#[test]
fn coordinator_holds_zone_lock_until_drop() {
    let temp = TempDir::new("coordinator-lock");
    let zone = ZoneId::new(26);
    let journal_options = JournalOptions::default();
    {
        let coordinator =
            CommitCoordinator::open(&temp.path, zone, journal_options, CommitOptions::default())
                .expect("open");
        assert!(matches!(
            SegmentJournal::open(&temp.path, zone, journal_options),
            Err(StoreError::ZoneLocked { .. })
        ));
        drop(coordinator);
    }
    let journal = SegmentJournal::open(&temp.path, zone, journal_options).expect("lock released");
    assert_eq!(journal.latest_lsn(), Lsn::ZERO);
}
