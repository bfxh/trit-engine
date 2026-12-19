mod common;

use std::collections::BTreeSet;
use std::fs;

use common::TempDir;
use trit_cook::{ContentHash, CookCache, GcReport};

fn shard_dir(cache: &CookCache, hash: &ContentHash) -> std::path::PathBuf {
    let hex = hash.to_hex();
    cache.root().join("artifacts").join(&hex[..2])
}

#[test]
fn put_get_layout_contains_and_open() {
    let dir = TempDir::new("cache-basic");
    let root = dir.join("cache");
    let cache = CookCache::new(&root);
    assert_eq!(cache.root(), root.as_path());

    let hash = cache.put(b"hello").unwrap();
    assert_eq!(hash, ContentHash::of(b"hello"));
    let hex = hash.to_hex();
    let expected_path = root
        .join("artifacts")
        .join(&hex[..2])
        .join(format!("{hex}.bin"));
    assert_eq!(cache.artifact_path(&hash), expected_path);
    assert!(expected_path.is_file());
    assert!(cache.contains(&hash));
    assert_eq!(cache.get(&hash).unwrap(), Some(b"hello".to_vec()));

    // Empty artifacts are valid content.
    let empty = cache.put(b"").unwrap();
    assert_eq!(empty, ContentHash::of(b""));
    assert_eq!(cache.get(&empty).unwrap(), Some(Vec::new()));
    assert!(cache.contains(&empty));

    let absent = ContentHash::of(b"never stored");
    assert!(!cache.contains(&absent));
    assert_eq!(cache.get(&absent).unwrap(), None);
    assert!(!cache.remove(&absent).unwrap());

    // `open` creates the artifacts directory eagerly.
    let fresh = dir.join("fresh");
    let opened = CookCache::open(&fresh).unwrap();
    assert_eq!(opened.root(), fresh.as_path());
    assert!(fresh.join("artifacts").is_dir());
    assert_eq!(opened.get(&absent).unwrap(), None);
}

#[test]
fn put_reuses_valid_content_and_heals_corruption() {
    let dir = TempDir::new("cache-heal");
    let cache = CookCache::open(dir.join("cache")).unwrap();
    let hash = cache.put(b"content-one").unwrap();
    let path = cache.artifact_path(&hash);

    // Second put of identical content reuses the verified file.
    assert_eq!(cache.put(b"content-one").unwrap(), hash);
    assert_eq!(cache.get(&hash).unwrap(), Some(b"content-one".to_vec()));

    // Corrupt the stored bytes (same length, different content).
    fs::write(&path, b"content-two").unwrap();
    assert_eq!(
        cache.get(&hash),
        Err(trit_cook::CookError::CorruptArtifact { hash })
    );

    // Put verifies, sees the mismatch, and atomically overwrites the file.
    assert_eq!(cache.put(b"content-one").unwrap(), hash);
    assert_eq!(cache.get(&hash).unwrap(), Some(b"content-one".to_vec()));
    let entries: Vec<_> = fs::read_dir(shard_dir(&cache, &hash))
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(
        entries.len(),
        1,
        "no temporary files may remain: {entries:?}"
    );
}

#[test]
fn get_detects_truncation_and_remove_deletes_only_target() {
    let dir = TempDir::new("cache-corrupt");
    let cache = CookCache::open(dir.join("cache")).unwrap();
    let hash = cache.put(b"abcdef").unwrap();
    let other = cache.put(b"other").unwrap();
    let path = cache.artifact_path(&hash);

    fs::write(&path, b"abcdeX").unwrap();
    assert_eq!(
        cache.get(&hash),
        Err(trit_cook::CookError::CorruptArtifact { hash })
    );

    fs::write(&path, b"abc").unwrap();
    assert_eq!(
        cache.get(&hash),
        Err(trit_cook::CookError::CorruptArtifact { hash })
    );
    // contains is only an existence check and stays true for corrupt files.
    assert!(cache.contains(&hash));

    assert!(cache.remove(&hash).unwrap());
    assert!(!cache.remove(&hash).unwrap());
    assert_eq!(cache.get(&hash).unwrap(), None);
    assert!(!cache.contains(&hash));

    // Removing one artifact leaves others untouched.
    assert_eq!(cache.get(&other).unwrap(), Some(b"other".to_vec()));
}

#[test]
fn gc_removes_only_unreferenced_exact_artifacts() {
    let dir = TempDir::new("cache-gc");
    let cache = CookCache::open(dir.join("cache")).unwrap();
    let ha = cache.put(b"alpha").unwrap();
    let hb = cache.put(b"beta").unwrap();
    let hc = cache.put(b"gamma").unwrap();
    let artifacts = cache.root().join("artifacts");
    let shard_a = shard_dir(&cache, &ha);
    let shard_b = shard_dir(&cache, &hb);

    // Files and directories GC must never touch or count.
    let unrelated = vec![
        artifacts.join("README.txt"),
        shard_a.join("notes.txt"),
        shard_a.join(format!(".trit-tmp-{}-1", std::process::id())),
        artifacts.join(format!("{}.bin", hb.to_hex())),
        shard_a.join(format!("{}.dat", ha.to_hex())),
    ];
    for path in &unrelated {
        fs::write(path, b"keep me").unwrap();
    }
    let other_prefix = if &ha.to_hex()[..2] == "00" {
        "11"
    } else {
        "00"
    };
    let mismatched = shard_a.join(format!("{other_prefix}{}.bin", "0".repeat(30)));
    fs::write(&mismatched, b"wrong shard").unwrap();
    let upper_shard = artifacts.join("ab");
    fs::create_dir_all(&upper_shard).unwrap();
    let uppercase = upper_shard.join(format!("AB{}.bin", "0".repeat(30)));
    fs::write(&uppercase, b"uppercase stem").unwrap();
    let invalid_shard = artifacts.join("zz");
    fs::create_dir_all(&invalid_shard).unwrap();
    let invalid_shard_file = invalid_shard.join("zz.bin");
    fs::write(&invalid_shard_file, b"not a hex shard").unwrap();
    let subdirectory = shard_b.join("sub");
    fs::create_dir_all(&subdirectory).unwrap();

    let mut referenced = BTreeSet::new();
    referenced.insert(ha);
    let report = cache.gc(&referenced).unwrap();
    assert_eq!(
        report,
        GcReport {
            removed: 2,
            kept: 1,
            failed: 0,
            bytes_freed: 4 + 5,
        }
    );
    assert_eq!(cache.get(&ha).unwrap(), Some(b"alpha".to_vec()));
    assert_eq!(cache.get(&hb).unwrap(), None);
    assert_eq!(cache.get(&hc).unwrap(), None);
    assert!(!cache.artifact_path(&hb).exists());
    assert!(!cache.artifact_path(&hc).exists());
    for path in &unrelated {
        assert!(
            path.is_file(),
            "unrelated file was removed: {}",
            path.display()
        );
    }
    assert!(mismatched.is_file());
    assert!(uppercase.is_file());
    assert!(invalid_shard_file.is_file());
    assert!(subdirectory.is_dir());

    let second = cache.gc(&referenced).unwrap();
    assert_eq!(
        second,
        GcReport {
            removed: 0,
            kept: 1,
            failed: 0,
            bytes_freed: 0,
        }
    );

    let missing_root = CookCache::new(dir.join("does-not-exist"));
    assert_eq!(missing_root.gc(&referenced).unwrap(), GcReport::default());

    let none_referenced = BTreeSet::new();
    let third = cache.gc(&none_referenced).unwrap();
    assert_eq!(third.removed, 1);
    assert_eq!(third.kept, 0);
    assert_eq!(third.bytes_freed, 5);
}
