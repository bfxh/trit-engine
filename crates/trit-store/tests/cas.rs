use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use trit_kernel::ZoneId;
use trit_store::{
    CasSnapshotStore, ContentHash, Lsn, SegmentSpan, SnapshotId, SnapshotMeta, SnapshotStore,
    StoreError,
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
            std::env::temp_dir().join(format!("trit-cas-{}-{label}-{stamp}", std::process::id()));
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

fn chunk_files(root: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let chunks = root.join("cas").join("chunks");
    if !chunks.exists() {
        return files;
    }
    for entry in fs::read_dir(chunks).expect("chunks") {
        let entry = entry.expect("chunk dir entry");
        if !entry.path().is_dir() {
            continue;
        }
        for file in fs::read_dir(entry.path()).expect("chunk files") {
            let file = file.expect("chunk file entry");
            if file.path().extension().is_some_and(|ext| ext == "chunk") {
                files.push(file.path());
            }
        }
    }
    files
}

#[test]
fn cas_chunks_roundtrip_and_deduplicate() {
    let temp = TempDir::new("roundtrip");
    let zone = ZoneId::new(21);
    let first: Vec<u8> = (0..100_u8).collect();
    let mut second = first.clone();
    second.extend_from_slice(b"tail-after-shared-prefix");

    let mut store = CasSnapshotStore::with_options(&temp.path, 4096, 32).expect("open");
    let first_id = store.put(zone, first.clone()).expect("put first");
    let second_id = store.put(zone, second.clone()).expect("put second");
    assert_eq!(first_id, SnapshotId::new(1));
    assert_eq!(second_id, SnapshotId::new(2));

    assert_eq!(
        store.get(first_id).expect("get first").as_slice(),
        first.as_slice()
    );
    assert_eq!(
        store.get(second_id).expect("get second").as_slice(),
        second.as_slice()
    );
    assert_eq!(store.list(zone).expect("list"), vec![first_id, second_id]);

    let chunks = chunk_files(&temp.path);
    assert!(
        chunks.len() < 9,
        "shared prefix should deduplicate chunks, got {}",
        chunks.len()
    );
    assert!(chunks.iter().all(|path| {
        let stem = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .expect("stem");
        ContentHash::from_hex(stem).is_ok()
    }));
}

#[test]
fn cas_manifest_pins_snapshot_metadata() {
    let temp = TempDir::new("manifest");
    let zone = ZoneId::new(22);
    let meta = SnapshotMeta::new(
        Lsn::new(5),
        vec![
            SegmentSpan {
                first_lsn: Lsn::new(1),
                last_lsn: Lsn::new(3),
                file_len: 160,
                prefix_crc32: 0x1111_1111,
                prefix_crc_valid: true,
            },
            SegmentSpan {
                first_lsn: Lsn::new(4),
                last_lsn: Lsn::new(5),
                file_len: 128,
                prefix_crc32: 0x2222_2222,
                prefix_crc_valid: true,
            },
        ],
    );
    let mut store = CasSnapshotStore::open(&temp.path).expect("open");
    let id = store
        .put_with_meta(zone, b"cas-world".to_vec(), meta.clone())
        .expect("put with meta");
    let snapshot = store.get_with_meta(id).expect("get");
    assert_eq!(snapshot.meta, meta);
    assert_eq!(snapshot.payload.as_ref(), b"cas-world");

    let gap = SnapshotMeta::new(
        Lsn::new(3),
        vec![SegmentSpan {
            first_lsn: Lsn::new(4),
            last_lsn: Lsn::new(5),
            file_len: 128,
            prefix_crc32: 0x3333_3333,
            prefix_crc_valid: true,
        }],
    );
    assert!(matches!(
        store.put_with_meta(zone, b"gap".to_vec(), gap),
        Err(StoreError::InvalidManifest(_))
    ));
}

#[test]
fn cas_detects_corrupt_chunk_content() {
    let temp = TempDir::new("corrupt");
    let zone = ZoneId::new(23);
    let payload = vec![0x5A_u8; 80];
    let mut store = CasSnapshotStore::with_options(&temp.path, 4096, 32).expect("open");
    let id = store.put(zone, payload).expect("put");

    let mut chunks = chunk_files(&temp.path);
    chunks.sort();
    let victim = chunks.first().expect("a chunk").clone();
    let mut bytes = fs::read(&victim).expect("read chunk");
    bytes[0] ^= 0xFF;
    fs::write(&victim, bytes).expect("corrupt chunk");

    assert!(matches!(
        store.get(id),
        Err(StoreError::InvalidSnapshot { .. })
    ));
}

#[test]
fn cas_gc_plan_is_dry_run_and_applies_exactly() {
    let temp = TempDir::new("gc-plan");
    let zone = ZoneId::new(25);
    let first = vec![b'A'; 80];
    let second = vec![b'B'; 80];
    let mut store = CasSnapshotStore::with_options(&temp.path, 4096, 16).expect("open");
    let first_id = store.put(zone, first).expect("put first");
    let second_id = store.put(zone, second.clone()).expect("put second");
    let chunks_before = chunk_files(&temp.path).len();

    let plan = store.gc_plan_zone(zone, 1).expect("plan");
    assert_eq!(plan.manifests, vec![first_id]);
    assert!(!plan.chunks.is_empty());
    assert_eq!(
        store.list(zone).expect("list after plan"),
        vec![first_id, second_id]
    );
    assert_eq!(chunk_files(&temp.path).len(), chunks_before);

    let report = store.apply_zone_plan(zone, &plan).expect("apply plan");
    assert_eq!(report.manifests_removed, 1);
    assert_eq!(report.chunks_removed, plan.chunks.len());
    assert!(matches!(
        store.get(first_id),
        Err(StoreError::SnapshotNotFound(_))
    ));
    assert_eq!(
        store.get(second_id).expect("survivor").as_slice(),
        second.as_slice()
    );
    assert_eq!(store.list(zone).expect("list after apply"), vec![second_id]);
}

#[test]
fn cas_gc_removes_old_manifest_and_unreferenced_chunks() {
    let temp = TempDir::new("gc");
    let zone = ZoneId::new(24);
    let first = vec![b'A'; 80];
    let second = vec![b'B'; 80];
    let mut store = CasSnapshotStore::with_options(&temp.path, 4096, 16).expect("open");
    let first_id = store.put(zone, first).expect("put first");
    let second_id = store.put(zone, second.clone()).expect("put second");

    let report = store.gc_zone(zone, 1).expect("gc");
    assert_eq!(report.manifests_removed, 1);
    assert!(report.chunks_removed > 0);
    assert!(matches!(
        store.get(first_id),
        Err(StoreError::SnapshotNotFound(_))
    ));
    assert_eq!(
        store.get(second_id).expect("survivor").as_slice(),
        second.as_slice()
    );
    assert_eq!(store.list(zone).expect("list"), vec![second_id]);
    assert!(chunk_files(&temp.path).len() < 5);
}
