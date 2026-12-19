use std::fs;
use std::path::PathBuf;
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc,
};
use trit_runtime::ResourceCache;
use trit_world::{LevelPack, PackError};

static NEXT: AtomicU64 = AtomicU64::new(0);
struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        loop {
            let path = std::env::temp_dir().join(format!(
                "trit-resources-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match fs::create_dir(&path) {
                Ok(()) => return Self(path),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => panic!("{e}"),
            }
        }
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn cached_assets_share_bytes_and_reload_does_not_mutate_existing_handles() {
    let temp = Temp::new();
    let mut pack = LevelPack::new("cache");
    let id = pack.add_asset("blob", "blob.bin").unwrap();
    fs::write(temp.0.join("blob.bin"), [1, 2, 3]).unwrap();
    let mut cache = ResourceCache::new(pack.meta(), &temp.0, 16).unwrap();
    assert!(cache.is_empty());
    let first = cache.load(id).unwrap();
    assert!(Arc::ptr_eq(&first, &cache.load(id).unwrap()));
    assert_eq!(cache.byte_count(), 3);
    assert_eq!(cache.get(id), Some(&[1, 2, 3][..]));
    fs::write(temp.0.join("blob.bin"), [4, 5]).unwrap();
    assert!(Arc::ptr_eq(&first, &cache.load(id).unwrap()));
    let second = cache.reload(id).unwrap();
    assert_eq!(&*first, &[1, 2, 3]);
    assert_eq!(&*second, &[4, 5]);
    assert_eq!(cache.byte_count(), 2);
    assert_eq!(cache.len(), 1);
    assert!(cache.unload(id));
    assert!(!cache.unload(id));
    assert!(cache.is_empty());
    assert_eq!(cache.byte_count(), 0);
    assert_eq!(&*second, &[4, 5]);
    let third = cache.load(id).unwrap();
    assert!(!Arc::ptr_eq(&second, &third));
    cache.clear();
    assert!(cache.get(id).is_none());
    assert_eq!(&*third, &[4, 5]);
}

#[test]
fn failed_reload_keeps_good_data_and_failed_load_creates_no_entry() {
    let temp = Temp::new();
    let mut pack = LevelPack::new("cache");
    let id = pack.add_asset("blob", "blob.bin").unwrap();
    let absent = pack.add_asset("absent", "absent.bin").unwrap();
    fs::write(temp.0.join("blob.bin"), [1]).unwrap();
    let mut cache = ResourceCache::new(pack.meta(), &temp.0, 1).unwrap();
    let good = cache.load(id).unwrap();
    fs::write(temp.0.join("blob.bin"), [1, 2]).unwrap();
    assert!(matches!(
        cache.reload(id),
        Err(PackError::AssetTooLarge { .. })
    ));
    assert!(Arc::ptr_eq(&good, &cache.load(id).unwrap()));
    fs::remove_file(temp.0.join("blob.bin")).unwrap();
    assert!(matches!(cache.reload(id), Err(PackError::Io(_))));
    assert!(matches!(cache.load(absent), Err(PackError::Io(_))));
    assert!(matches!(cache.load(999), Err(PackError::UnknownAsset(999))));
    assert_eq!(cache.len(), 1);
    assert_eq!(cache.get(id), Some(&[1][..]));
}

#[test]
fn empty_assets_obey_zero_limit_and_invalid_roots_are_rejected() {
    let temp = Temp::new();
    let mut pack = LevelPack::new("cache");
    let id = pack.add_asset("empty", "empty.bin").unwrap();
    fs::write(temp.0.join("empty.bin"), []).unwrap();
    let mut cache = ResourceCache::new(pack.meta(), &temp.0, 0).unwrap();
    assert!(cache.load(id).unwrap().is_empty());
    assert_eq!(cache.len(), 1);
    assert_eq!(cache.byte_count(), 0);
    assert!(ResourceCache::new(pack.meta(), temp.0.join("empty.bin"), 0).is_err());
    assert!(ResourceCache::new(pack.meta(), temp.0.join("missing"), 0).is_err());
}
