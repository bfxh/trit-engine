use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use trit_kernel::ZoneId;
use trit_store::{
    FileSnapshotStore, Lsn, MemorySnapshotStore, SegmentSpan, SnapshotId, SnapshotMeta,
    SnapshotStore, StoreError,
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
            "trit-snapshot-{}-{label}-{stamp}",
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

#[test]
fn file_snapshot_roundtrip_and_reopen() {
    let temp = TempDir::new("roundtrip");
    let zone_a = ZoneId::new(1);
    let zone_b = ZoneId::new(2);

    let mut store = FileSnapshotStore::open(&temp.path).expect("open");
    let a = store.put(zone_a, b"alpha".to_vec()).expect("put a");
    let b = store.put(zone_b, b"beta".to_vec()).expect("put b");
    assert_eq!(a, SnapshotId::new(1));
    assert_eq!(b, SnapshotId::new(2));
    assert_eq!(store.get(a).expect("get a").as_ref(), b"alpha");
    assert_eq!(store.get(b).expect("get b").as_ref(), b"beta");
    assert_eq!(store.list(zone_a).expect("list a"), vec![a]);
    assert_eq!(store.list(zone_b).expect("list b"), vec![b]);
    assert!(store.list(ZoneId::new(3)).expect("empty").is_empty());

    drop(store);
    let store = FileSnapshotStore::open(&temp.path).expect("reopen");
    assert_eq!(store.get(a).expect("get after reopen").as_ref(), b"alpha");
    assert_eq!(store.list(zone_a).expect("list after reopen"), vec![a]);
}

#[test]
fn file_snapshot_manifest_rejects_durable_lsn_in_a_gap() {
    let temp = TempDir::new("manifest-gap");
    let zone = ZoneId::new(7);
    let meta = SnapshotMeta::new(
        Lsn::new(3),
        vec![SegmentSpan {
            first_lsn: Lsn::new(5),
            last_lsn: Lsn::new(7),
            file_len: 176,
            prefix_crc32: 0xAAAA_AAAA,
            prefix_crc_valid: true,
        }],
    );
    assert!(matches!(
        meta.validate(),
        Err(StoreError::InvalidManifest(_))
    ));

    let mut store = FileSnapshotStore::open(&temp.path).expect("open");
    assert!(matches!(
        store.put_with_meta(zone, b"gap".to_vec(), meta),
        Err(StoreError::InvalidManifest(_))
    ));
}

#[test]
fn file_snapshot_manifest_roundtrip() {
    let temp = TempDir::new("manifest");
    let zone = ZoneId::new(6);
    let meta = SnapshotMeta::new(
        Lsn::new(7),
        vec![
            SegmentSpan {
                first_lsn: Lsn::new(1),
                last_lsn: Lsn::new(4),
                file_len: 224,
                prefix_crc32: 0x0102_0304,
                prefix_crc_valid: true,
            },
            SegmentSpan {
                first_lsn: Lsn::new(5),
                last_lsn: Lsn::new(7),
                file_len: 176,
                prefix_crc32: 0x0506_0708,
                prefix_crc_valid: true,
            },
        ],
    );
    let mut store = FileSnapshotStore::open(&temp.path).expect("open");
    let id = store
        .put_with_meta(zone, b"world-at-7".to_vec(), meta.clone())
        .expect("put with meta");

    let snapshot = store.get_with_meta(id).expect("get with meta");
    assert_eq!(snapshot.meta, meta);
    assert_eq!(snapshot.payload.as_ref(), b"world-at-7");
    assert_eq!(snapshot.meta.durable_lsn, Lsn::new(7));
    assert_eq!(snapshot.meta.segments.len(), 2);
}

#[test]
fn file_snapshot_rejects_payload_corruption() {
    let temp = TempDir::new("corrupt");
    let zone = ZoneId::new(4);
    let mut store = FileSnapshotStore::open(&temp.path).expect("open");
    let id = store.put(zone, b"do-not-corrupt".to_vec()).expect("put");

    let path = store
        .snapshot_root()
        .join(format!("zone-{}", zone.get()))
        .join(format!("{:020}.snap", id.get()));
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
        .expect("open snapshot");
    file.seek(SeekFrom::Start(32)).expect("seek payload");
    let mut byte = [0_u8; 1];
    file.read_exact(&mut byte).expect("read byte");
    byte[0] ^= 0xFF;
    file.seek(SeekFrom::Start(32)).expect("seek back");
    file.write_all(&byte).expect("flip byte");
    file.sync_data().expect("sync");
    drop(file);

    assert!(matches!(
        store.get(id),
        Err(StoreError::InvalidSnapshot { .. })
    ));
}

#[test]
fn file_snapshot_rejects_oversize_payload() {
    let temp = TempDir::new("limit");
    let mut store = FileSnapshotStore::with_limit(&temp.path, 3).expect("open");
    assert!(matches!(
        store.put(ZoneId::new(5), b"four".to_vec()),
        Err(StoreError::SnapshotTooLarge { .. })
    ));
}
#[test]
fn memory_store_hands_out_the_same_allocation_on_every_get() {
    let mut store = MemorySnapshotStore::new();
    let id = store.put(ZoneId::new(1), vec![7u8; 1 << 20]).expect("put");
    let first = store.get(id).expect("get");
    let second = store.get(id).expect("get");
    // Zero-copy handoff: a get must return the store's own buffer, not a fresh
    // copy per call (that copy measured 57-65 ms per 16 MiB, see §4.7).
    assert!(std::sync::Arc::ptr_eq(&first, &second));
    assert_eq!(first.len(), 1 << 20);
}
