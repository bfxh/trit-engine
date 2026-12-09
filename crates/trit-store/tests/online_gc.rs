use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use trit_kernel::ZoneId;
use trit_store::{
    apply_online_zone_gc, plan_online_zone_gc, CasSnapshotStore, CommitCoordinator, CommitOptions,
    JournalGcPlan, JournalOptions, JournalReader, Lsn, SnapshotStore, StoreError, ZoneGcPolicy,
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
            "trit-online-gc-{}-{label}-{stamp}",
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

#[test]
fn online_zone_gc_keeps_writer_alive_and_rejects_current_segment() {
    let temp = TempDir::new("coordinator");
    let zone = ZoneId::new(61);
    let journal_options = JournalOptions {
        segment_bytes: 160,
        max_record_bytes: 1024,
    };
    let commit_options = CommitOptions {
        max_batch_records: 64,
        max_delay: Duration::from_millis(5),
        queue_capacity: 64,
        max_batch_bytes: 1024 * 1024,
        fail_sync_at: None,
    };
    let coordinator = CommitCoordinator::open(&temp.path, zone, journal_options, commit_options)
        .expect("open coordinator");
    let mut cas = CasSnapshotStore::with_options(&temp.path, 4096, 16).expect("open cas");
    let payload = vec![b'A'; 80];

    for _ in 0..3 {
        coordinator.append(payload.as_slice()).expect("append");
    }
    assert_eq!(coordinator.flush().expect("flush"), Lsn::new(3));
    let first_meta = coordinator.snapshot_meta().expect("first meta");
    cas.put_with_meta(zone, vec![b'A'; 64], first_meta)
        .expect("put first snapshot");

    let payload = vec![b'B'; 80];
    for _ in 0..6 {
        coordinator.append(payload.as_slice()).expect("append");
    }
    assert_eq!(coordinator.flush().expect("flush"), Lsn::new(9));
    let second_meta = coordinator.snapshot_meta().expect("second meta");
    let second_id = cas
        .put_with_meta(zone, vec![b'B'; 64], second_meta.clone())
        .expect("put second snapshot");

    let policy = ZoneGcPolicy {
        retain_snapshots: 1,
        collect_journal: true,
    };
    let plan = plan_online_zone_gc(&cas, &coordinator, zone, policy).expect("plan online GC");
    assert_eq!(plan.snapshots.manifests.len(), 1);
    assert_eq!(plan.snapshots.retained_durable_lsn, Lsn::new(9));
    assert_eq!(
        plan.journal.as_ref().expect("journal plan").segments.len(),
        8
    );
    assert_eq!(segment_files(&temp.path, zone).len(), 9);
    assert_eq!(cas.list(zone).expect("list after plan").len(), 2);

    let current_first = second_meta
        .segments
        .last()
        .expect("current segment span")
        .first_lsn;
    let bad = JournalGcPlan {
        segments: vec![current_first],
        bytes: 0,
    };
    assert!(matches!(
        coordinator.gc_apply_plan(bad, Lsn::new(9)),
        Err(StoreError::InvalidGcPlan(_))
    ));

    let report = apply_online_zone_gc(&mut cas, &coordinator, zone, &plan).expect("apply");
    assert_eq!(report.snapshots.manifests_removed, 1);
    assert_eq!(
        report
            .journal
            .as_ref()
            .expect("journal report")
            .segments_removed,
        8
    );
    assert_eq!(segment_files(&temp.path, zone).len(), 1);
    assert_eq!(cas.list(zone).expect("list after apply"), vec![second_id]);
    assert_eq!(
        cas.get(second_id).expect("survivor").as_ref(),
        vec![b'B'; 64].as_slice()
    );

    // The writer is still alive and can append after GC.
    let next = coordinator.append(b"after-gc").expect("append after GC");
    assert_eq!(next.last, Lsn::new(10));
    assert_eq!(coordinator.flush().expect("flush after GC"), Lsn::new(10));
    drop(coordinator);

    let reader = JournalReader::open(&temp.path, zone, journal_options).expect("reader");
    assert_eq!(reader.latest_lsn().expect("latest"), Lsn::new(10));
    assert_eq!(reader.replay(Lsn::ZERO).expect("replay retained").len(), 2);
}
