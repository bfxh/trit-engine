use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use trit_kernel::ZoneId;
use trit_store::{
    apply_zone_gc, plan_zone_gc, CasSnapshotStore, JournalGcPlan, JournalOptions, JournalStore,
    Lsn, SegmentJournal, SnapshotStore, StoreError, SyncPolicy, ZoneGcPolicy,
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
            "trit-zone-gc-{}-{label}-{stamp}",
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
fn zone_gc_never_collects_journal_without_a_snapshot() {
    let temp = TempDir::new("no-snapshot");
    let zone = ZoneId::new(42);
    let journal_options = JournalOptions {
        segment_bytes: 160,
        max_record_bytes: 1024,
    };
    let mut journal =
        SegmentJournal::open(&temp.path, zone, journal_options).expect("open journal");
    let payload = vec![b'C'; 80];
    for _ in 0..3 {
        journal
            .append_batch(&[payload.as_slice()], SyncPolicy::Data)
            .expect("append");
    }
    let mut cas = CasSnapshotStore::with_options(&temp.path, 4096, 16).expect("open cas");

    let plan = plan_zone_gc(&cas, &journal, zone, ZoneGcPolicy::default()).expect("plan");
    assert!(plan.snapshots.manifests.is_empty());
    assert_eq!(plan.snapshots.retained_durable_lsn, Lsn::ZERO);
    assert!(plan.journal.is_none());
    assert!(plan.is_empty());

    let before = segment_files(&temp.path, zone).len();
    apply_zone_gc(&mut cas, &mut journal, zone, &plan).expect("no-op apply");
    assert_eq!(segment_files(&temp.path, zone).len(), before);
}

#[test]
fn zone_gc_plan_is_dry_run_and_keeps_the_latest_snapshot() {
    let temp = TempDir::new("joint");
    let zone = ZoneId::new(41);
    let journal_options = JournalOptions {
        segment_bytes: 160,
        max_record_bytes: 1024,
    };
    let mut journal =
        SegmentJournal::open(&temp.path, zone, journal_options).expect("open journal");
    let mut cas = CasSnapshotStore::with_options(&temp.path, 4096, 16).expect("open cas");

    let payload = vec![b'A'; 80];
    for _ in 0..3 {
        journal
            .append_batch(&[payload.as_slice()], SyncPolicy::Data)
            .expect("append");
    }
    let durable_first = journal.latest_lsn();
    assert_eq!(durable_first, Lsn::new(3));
    let first_meta = journal
        .snapshot_meta(durable_first)
        .expect("first snapshot meta");
    cas.put_with_meta(zone, vec![b'A'; 64], first_meta)
        .expect("put first snapshot");

    let payload = vec![b'B'; 80];
    for _ in 0..3 {
        journal
            .append_batch(&[payload.as_slice()], SyncPolicy::Data)
            .expect("append");
    }
    let durable_second = journal.latest_lsn();
    assert_eq!(durable_second, Lsn::new(6));
    let second_meta = journal
        .snapshot_meta(durable_second)
        .expect("second snapshot meta");
    let second_id = cas
        .put_with_meta(zone, vec![b'B'; 64], second_meta.clone())
        .expect("put second snapshot");

    let segments_before = segment_files(&temp.path, zone);
    assert_eq!(segments_before.len(), 6);
    let snapshots_before = cas.list(zone).expect("list snapshots");
    assert_eq!(snapshots_before.len(), 2);

    let policy = ZoneGcPolicy {
        retain_snapshots: 1,
        collect_journal: true,
    };
    let plan = plan_zone_gc(&cas, &journal, zone, policy).expect("plan zone GC");
    assert_eq!(plan.snapshots.manifests, vec![snapshots_before[0]]);
    assert_eq!(plan.snapshots.retained_durable_lsn, durable_second);
    assert!(!plan.snapshots.chunks.is_empty());
    let journal_plan = plan.journal.as_ref().expect("journal plan");
    assert_eq!(journal_plan.segments.len(), 5);
    assert_eq!(segment_files(&temp.path, zone).len(), 6);
    assert_eq!(cas.list(zone).expect("list after plan"), snapshots_before);

    // A hand-crafted plan containing the current segment must be rejected.
    let bad = JournalGcPlan {
        segments: vec![second_meta.segments.last().expect("current span").first_lsn],
        bytes: 0,
    };
    assert!(matches!(
        journal.apply_gc_plan(&bad, durable_second),
        Err(StoreError::InvalidGcPlan(_))
    ));

    let report = apply_zone_gc(&mut cas, &mut journal, zone, &plan).expect("apply zone GC");
    assert_eq!(report.snapshots.manifests_removed, 1);
    assert_eq!(
        report
            .journal
            .as_ref()
            .expect("journal report")
            .segments_removed,
        5
    );
    assert_eq!(segment_files(&temp.path, zone).len(), 1);
    assert!(!cas
        .list(zone)
        .expect("list after GC")
        .contains(&plan.snapshots.manifests[0]));
    assert_eq!(
        cas.get(second_id).expect("survivor").as_ref(),
        vec![b'B'; 64].as_slice()
    );
    assert_eq!(journal.latest_lsn(), durable_second);
    assert_eq!(
        journal
            .replay(Lsn::ZERO)
            .expect("replay retained suffix")
            .len(),
        1
    );
}
