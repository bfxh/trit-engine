use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use trit_kernel::ZoneId;
use trit_store::{
    CasSnapshotStore, CommitCoordinator, CommitOptions, GcSchedulePolicy, GcScheduler,
    GcSchedulerHandle, GcTrigger, JournalOptions, Lsn, SnapshotId, ZoneGcPolicy,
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
            "trit-gc-scheduler-{}-{label}-{stamp}",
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

fn segment_files(root: &Path, zone: ZoneId) -> Vec<PathBuf> {
    let zone_root = root.join(format!("zone-{}", zone.get()));
    if !zone_root.exists() {
        return Vec::new();
    }
    let mut files: Vec<PathBuf> = fs::read_dir(zone_root)
        .expect("read zone dir")
        .map(|entry| entry.expect("zone entry").path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "seg"))
        .collect();
    files.sort();
    files
}

fn policy(apply: bool) -> GcSchedulePolicy {
    GcSchedulePolicy {
        interval: Duration::from_millis(1),
        zone: ZoneGcPolicy {
            retain_snapshots: 1,
            collect_journal: true,
        },
        max_snapshots: 2,
        max_journal_bytes: u64::MAX,
        min_reclaim_bytes: 0,
        apply,
    }
}

fn write_snapshots(
    cas: &mut CasSnapshotStore,
    coordinator: &CommitCoordinator,
    zone: ZoneId,
) -> Vec<SnapshotId> {
    let mut ids = Vec::new();
    for round in 0..3_u8 {
        let payload = [b'A' + round, b'0' + round, b'x', b'!'];
        let payload = vec![payload[0]; 80];
        for _ in 0..3 {
            coordinator.append(&payload).expect("append");
        }
        let durable = coordinator.flush().expect("flush");
        assert_eq!(durable, Lsn::new((round as u64 + 1) * 3));
        let meta = coordinator.snapshot_meta().expect("snapshot meta");
        ids.push(
            cas.put_with_meta(zone, payload, meta)
                .expect("put snapshot"),
        );
    }
    ids
}

#[test]
fn scheduler_poll_is_rate_limited_and_applies_at_snapshot_pressure() {
    let temp = TempDir::new("poll");
    let zone = ZoneId::new(71);
    let journal_options = JournalOptions {
        segment_bytes: 160,
        max_record_bytes: 1024,
    };
    let coordinator = CommitCoordinator::open(
        &temp.path,
        zone,
        journal_options,
        CommitOptions {
            max_batch_records: 64,
            max_delay: Duration::from_millis(5),
            queue_capacity: 64,
            max_batch_bytes: 1024 * 1024,
            fail_sync_at: None,
        },
    )
    .expect("open coordinator");
    let mut cas = CasSnapshotStore::with_options(&temp.path, 4096, 16).expect("open cas");
    let ids = write_snapshots(&mut cas, &coordinator, zone);
    assert_eq!(ids.len(), 3);
    assert_eq!(segment_files(&temp.path, zone).len(), 9);
    assert_eq!(coordinator.journal_usage().expect("usage").segments, 9);

    let mut scheduler = GcScheduler::new(policy(true)).expect("scheduler");
    let now = Instant::now();
    let first = scheduler
        .poll(&mut cas, &coordinator, zone, now)
        .expect("poll")
        .expect("snapshot pressure");
    assert_eq!(first.trigger, GcTrigger::SnapshotCount);
    assert_eq!(first.snapshots_before, 3);
    assert_eq!(first.journal_before.segments, 9);
    assert_eq!(first.plan.snapshots.manifests.len(), 2);
    assert_eq!(
        first.plan.journal.as_ref().expect("journal").segments.len(),
        8
    );
    let applied = first.applied.expect("applied");
    assert_eq!(applied.snapshots.manifests_removed, 2);
    assert_eq!(
        applied
            .journal
            .as_ref()
            .expect("journal report")
            .segments_removed,
        8
    );

    assert_eq!(cas.list(zone).expect("list"), vec![ids[2]]);
    assert_eq!(segment_files(&temp.path, zone).len(), 1);
    assert_eq!(coordinator.journal_usage().expect("usage").segments, 1);

    let throttled = scheduler
        .poll(&mut cas, &coordinator, zone, now)
        .expect("poll");
    assert!(throttled.is_none());
    let no_pressure = scheduler
        .poll(&mut cas, &coordinator, zone, now + Duration::from_millis(2))
        .expect("poll");
    assert!(no_pressure.is_none());
    assert_eq!(scheduler.metrics().applied, 1);
    assert_eq!(scheduler.metrics().skipped, 2);

    let appended = coordinator.append(b"still-alive").expect("append after GC");
    assert_eq!(appended.last, Lsn::new(10));
    coordinator.flush().expect("flush after GC");
    assert_eq!(coordinator.journal_usage().expect("usage").segments, 2);
}

#[test]
fn scheduler_plan_only_does_not_delete() {
    let temp = TempDir::new("dry-run");
    let zone = ZoneId::new(73);
    let journal_options = JournalOptions {
        segment_bytes: 160,
        max_record_bytes: 1024,
    };
    let coordinator = CommitCoordinator::open(
        &temp.path,
        zone,
        journal_options,
        CommitOptions {
            max_batch_records: 64,
            max_delay: Duration::from_millis(5),
            queue_capacity: 64,
            max_batch_bytes: 1024 * 1024,
            fail_sync_at: None,
        },
    )
    .expect("open coordinator");
    let mut cas = CasSnapshotStore::with_options(&temp.path, 4096, 16).expect("open cas");
    write_snapshots(&mut cas, &coordinator, zone);

    let mut scheduler = GcScheduler::new(policy(false)).expect("scheduler");
    let report = scheduler
        .poll(&mut cas, &coordinator, zone, Instant::now())
        .expect("poll")
        .expect("snapshot pressure");
    assert!(report.applied.is_none());
    assert_eq!(report.plan.snapshots.manifests.len(), 2);
    assert_eq!(
        report
            .plan
            .journal
            .as_ref()
            .expect("journal")
            .segments
            .len(),
        8
    );
    assert_eq!(segment_files(&temp.path, zone).len(), 9);
    assert_eq!(cas.list(zone).expect("list").len(), 3);
    assert_eq!(scheduler.metrics().planned, 1);
    assert_eq!(scheduler.metrics().applied, 0);
}

#[test]
fn background_scheduler_reclaims_without_stopping_the_writer() {
    let temp = TempDir::new("thread");
    let zone = ZoneId::new(72);
    let journal_options = JournalOptions {
        segment_bytes: 160,
        max_record_bytes: 1024,
    };
    let coordinator = Arc::new(
        CommitCoordinator::open(
            &temp.path,
            zone,
            journal_options,
            CommitOptions {
                max_batch_records: 64,
                max_delay: Duration::from_millis(5),
                queue_capacity: 64,
                max_batch_bytes: 1024 * 1024,
                fail_sync_at: None,
            },
        )
        .expect("open coordinator"),
    );
    let cas = Arc::new(Mutex::new(
        CasSnapshotStore::with_options(&temp.path, 4096, 16).expect("open cas"),
    ));
    {
        let mut guard = cas.lock().expect("cas lock");
        write_snapshots(&mut guard, &coordinator, zone);
    }

    let scheduler = GcSchedulerHandle::spawn(
        Arc::clone(&cas),
        Arc::clone(&coordinator),
        zone,
        policy(true),
    )
    .expect("spawn scheduler");

    // CI runs several cargo builds at once; under that load the scheduler thread
    // can be starved for seconds even though the GC itself takes milliseconds.
    let deadline = Instant::now() + Duration::from_secs(15);
    while scheduler.metrics().applied == 0 && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(scheduler.metrics().applied, 1, "scheduler did not run");
    assert_eq!(scheduler.metrics().errors, 0);
    assert!(scheduler.last_error().is_none());
    let report = scheduler.last_report().expect("last report");
    assert_eq!(report.trigger, GcTrigger::SnapshotCount);
    assert_eq!(
        report
            .applied
            .as_ref()
            .expect("applied report")
            .journal
            .as_ref()
            .expect("journal report")
            .segments_removed,
        8
    );
    scheduler.stop();

    assert_eq!(
        cas.lock()
            .expect("cas lock")
            .list(zone)
            .expect("list")
            .len(),
        1
    );
    assert_eq!(segment_files(&temp.path, zone).len(), 1);
    let appended = coordinator.append(b"after-thread-gc").expect("append");
    assert_eq!(appended.last, Lsn::new(10));
    coordinator.flush().expect("flush");
}
