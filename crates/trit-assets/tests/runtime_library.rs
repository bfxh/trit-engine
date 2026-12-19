mod common;

use std::fs;
use std::path::PathBuf;

use trit_assets::{AssetLibraryError, RuntimeAssetLibrary, RuntimeHotReload, ASSET_ID_LABEL};
use trit_cook::{AssetGuid, ContentHash, CookCache, CookEntry, CookManifest, CookedArtifact};

fn open_cache(label: &str) -> (common::TempDir, PathBuf, CookCache) {
    let temp = common::TempDir::new(label);
    let root = temp.join("cache");
    let cache = CookCache::open(&root).expect("open cache");
    (temp, root, cache)
}

fn corrupt(cache: &CookCache, hash: &ContentHash) {
    let path = cache.artifact_path(hash);
    fs::write(&path, b"corrupted bytes that do not match the hash").expect("corrupt artifact");
}

fn remove_artifact(cache: &CookCache, hash: &ContentHash) {
    let path = cache.artifact_path(hash);
    fs::remove_file(&path).expect("remove artifact");
}

#[test]
fn library_new_verifies_and_exposes_accessors() {
    let (_temp, root, cache) = open_cache("lib-access");
    let a = common::guid(0x0a);
    let b = common::guid(0x0b);
    let entry_a = common::make_entry(
        &cache,
        a,
        vec![b],
        &[("manifest", br#"{"a":1}"#), ("asset_id", b"10\n")],
    );
    let entry_b = common::make_entry(&cache, b, Vec::new(), &[("text", b"hello world")]);
    let manifest = common::manifest_with(vec![entry_a, entry_b]);
    let library = RuntimeAssetLibrary::new(&root, manifest.clone()).expect("verified library");

    assert_eq!(library.len(), 2);
    assert!(!library.is_empty());
    assert_eq!(library.manifest(), &manifest);
    assert_eq!(library.cache_root(), cache.root());
    assert_eq!(library.cache().root(), root.as_path());
    assert!(library.contains(a));
    assert!(library.contains(b));
    assert!(!library.contains(common::guid(0x0c)));

    let entry = library.entry(a).expect("entry a");
    assert_eq!(entry, manifest.get(a).expect("manifest entry"));
    assert_eq!(library.resolve_asset(a), Some(entry));
    assert!(library.entry(common::guid(0x0c)).is_none());
    assert!(library.resolve_asset(common::guid(0x0c)).is_none());
    assert_eq!(library.artifacts(a).map(|list| list.len()), Some(2));
    assert!(library.artifacts(common::guid(0x0c)).is_none());

    assert_eq!(
        library.artifact(a, "manifest").expect("artifact read"),
        Some(br#"{"a":1}"#.to_vec())
    );
    assert_eq!(
        library.artifact(b, "text").expect("artifact read"),
        Some(b"hello world".to_vec())
    );
    assert_eq!(library.artifact(a, "missing").expect("unknown label"), None);
    assert_eq!(
        library
            .artifact(common::guid(0x0c), "text")
            .expect("unknown guid"),
        None
    );

    assert_eq!(library.resolve_numeric_asset(10), Some(a));
    assert_eq!(library.resolve_numeric_asset(11), None);
    assert_eq!(library.numeric_ids().len(), 1);
}

#[test]
fn library_new_rejects_missing_corrupt_and_mismatched_artifacts() {
    // Missing artifact.
    let (_temp, root, cache) = open_cache("lib-missing");
    let guid = common::guid(0x21);
    let entry = common::make_entry(&cache, guid, Vec::new(), &[("text", b"payload")]);
    let hash = entry.artifacts[0].hash;
    remove_artifact(&cache, &hash);
    let manifest = common::manifest_with(vec![entry]);
    let error = RuntimeAssetLibrary::new(&root, manifest).expect_err("missing artifact");
    assert_eq!(
        error,
        AssetLibraryError::MissingArtifact {
            guid,
            label: "text".to_string(),
            hash,
        }
    );

    // Corrupt artifact.
    let (_temp, root, cache) = open_cache("lib-corrupt");
    let entry = common::make_entry(&cache, guid, Vec::new(), &[("text", b"payload")]);
    let hash = entry.artifacts[0].hash;
    corrupt(&cache, &hash);
    let manifest = common::manifest_with(vec![entry]);
    let error = RuntimeAssetLibrary::new(&root, manifest).expect_err("corrupt artifact");
    assert_eq!(
        error,
        AssetLibraryError::ArtifactCorrupt {
            guid,
            label: "text".to_string(),
            hash,
        }
    );

    // Declared length differs from the verified content length.
    let (_temp, root, cache) = open_cache("lib-size");
    let data = b"abc";
    let hash = cache.put(data).expect("put");
    let entry = CookEntry {
        guid,
        source_hash: ContentHash::of(b"source"),
        importer: common::importer_id("text"),
        importer_version: 1,
        settings_digest: ContentHash::of(b"settings"),
        cache_key: ContentHash::of(b"key"),
        dependencies: Vec::new(),
        artifacts: vec![CookedArtifact {
            label: "text".to_string(),
            hash,
            bytes: 4,
        }],
    };
    let manifest = common::manifest_with(vec![entry]);
    let error = RuntimeAssetLibrary::new(&root, manifest).expect_err("size mismatch");
    assert_eq!(
        error,
        AssetLibraryError::ArtifactSizeMismatch {
            guid,
            label: "text".to_string(),
            hash,
            expected: 4,
            actual: 3,
        }
    );

    // A constructed library still detects later cache damage on reads.
    let (_temp, root, cache) = open_cache("lib-late-damage");
    let entry = common::make_entry(&cache, guid, Vec::new(), &[("text", b"payload")]);
    let hash = entry.artifacts[0].hash;
    let manifest = common::manifest_with(vec![entry]);
    let library = RuntimeAssetLibrary::new(&root, manifest).expect("verified library");
    corrupt(&cache, &hash);
    let error = library.artifact(guid, "text").expect_err("corrupt on read");
    assert!(matches!(error, AssetLibraryError::ArtifactCorrupt { .. }));
    remove_artifact(&cache, &hash);
    let error = library.artifact(guid, "text").expect_err("missing on read");
    assert!(matches!(error, AssetLibraryError::MissingArtifact { .. }));
}

#[test]
fn library_numeric_index_validation_and_conflicts() {
    let (_temp, root, cache) = open_cache("lib-numeric");

    // Valid forms: canonical decimal with or without a single newline, and 0.
    let entries = vec![
        common::numeric_entry(&cache, common::guid(0x31), "42\n", &[]),
        common::numeric_entry(&cache, common::guid(0x32), "7", &[]),
        common::numeric_entry(&cache, common::guid(0x33), "0\n", &[]),
        common::make_entry(
            &cache,
            common::guid(0x34),
            Vec::new(),
            &[("asset_id", b"9\n"), ("asset_id2", b"not a number")],
        ),
    ];
    let library = RuntimeAssetLibrary::new(&root, common::manifest_with(entries)).expect("valid");
    assert_eq!(library.resolve_numeric_asset(42), Some(common::guid(0x31)));
    assert_eq!(library.resolve_numeric_asset(7), Some(common::guid(0x32)));
    assert_eq!(library.resolve_numeric_asset(0), Some(common::guid(0x33)));
    assert_eq!(library.resolve_numeric_asset(9), Some(common::guid(0x34)));
    assert_eq!(library.numeric_ids().len(), 4);

    for (index, bad) in [
        "",
        "\n",
        "abc",
        "-1",
        "+1",
        " 42",
        "42 ",
        "42\n\n",
        "042",
        "42\r\n",
        "42.0",
        "18446744073709551616",
        "42\t",
    ]
    .into_iter()
    .enumerate()
    {
        let guid = common::guid(0x40 + index as u8);
        let entry = common::numeric_entry(&cache, guid, bad, &[]);
        let manifest = common::manifest_with(vec![entry]);
        let error = RuntimeAssetLibrary::new(&root, manifest)
            .expect_err(&format!("asset_id {bad:?} must be rejected"));
        match error {
            AssetLibraryError::InvalidNumericId {
                guid: reported,
                label,
                message,
            } => {
                assert_eq!(reported, guid);
                assert_eq!(label, ASSET_ID_LABEL);
                assert!(!message.is_empty());
            }
            other => panic!("unexpected error for {bad:?}: {other:?}"),
        }
    }

    // Conflicting numeric ids across entries.
    let first = common::numeric_entry(&cache, common::guid(0x51), "5\n", &[]);
    let second = common::numeric_entry(&cache, common::guid(0x52), "5", &[]);
    let manifest = common::manifest_with(vec![first, second]);
    let error = RuntimeAssetLibrary::new(&root, manifest).expect_err("duplicate numeric id");
    assert_eq!(
        error,
        AssetLibraryError::DuplicateNumericId {
            id: 5,
            first: common::guid(0x51),
            second: common::guid(0x52),
        }
    );
}

#[test]
fn library_reload_reports_diffs_and_commits() {
    let (_temp, root, cache) = open_cache("lib-reload");
    let a = common::guid(0x61);
    let b = common::guid(0x62);
    let c = common::guid(0x63);

    let old = common::manifest_with(vec![
        common::numeric_entry(&cache, a, "1\n", &[("text", b"old-a")]),
        common::numeric_entry(&cache, b, "2\n", &[("text", b"old-b")]),
    ]);
    let new = common::manifest_with(vec![
        common::numeric_entry(&cache, b, "2\n", &[("text", b"new-b")]),
        common::numeric_entry(&cache, c, "3\n", &[("text", b"new-c")]),
    ]);
    let mut library = RuntimeAssetLibrary::new(&root, old.clone()).expect("library");
    assert_eq!(library.resolve_numeric_asset(1), Some(a));
    assert_eq!(
        library.artifact(a, "text").expect("read"),
        Some(b"old-a".to_vec())
    );

    let report = library.reload(new.clone()).expect("reload succeeds");
    assert_eq!(report.added, vec![c]);
    assert_eq!(report.updated, vec![b]);
    assert_eq!(report.removed, vec![a]);
    assert_eq!(report.artifacts_verified, 4);
    let expected_bytes: u64 = new
        .entries()
        .flat_map(|entry| entry.artifacts.iter())
        .map(|artifact| artifact.bytes)
        .sum();
    assert_eq!(report.total_bytes, expected_bytes);

    assert_eq!(library.manifest(), &new);
    assert_eq!(library.len(), 2);
    assert!(!library.contains(a));
    assert!(library.contains(b));
    assert!(library.contains(c));
    assert_eq!(library.resolve_numeric_asset(1), None);
    assert_eq!(library.resolve_numeric_asset(2), Some(b));
    assert_eq!(library.resolve_numeric_asset(3), Some(c));
    assert_eq!(
        library.artifact(b, "text").expect("read"),
        Some(b"new-b".to_vec())
    );

    // Reloading the identical manifest reports no diffs.
    let report = library.reload(new.clone()).expect("identical reload");
    assert!(report.added.is_empty());
    assert!(report.updated.is_empty());
    assert!(report.removed.is_empty());
    assert_eq!(report.artifacts_verified, 4);
    assert_eq!(library.manifest(), &new);

    // Changing only the cache key counts as an update.
    let mut changed_entry = new.get(c).expect("entry c").clone();
    changed_entry.cache_key = ContentHash::of(b"different-cache-key");
    let mut changed = CookManifest::new();
    for entry in new.entries() {
        if entry.guid == c {
            changed.insert(changed_entry.clone()).expect("insert");
        } else {
            changed.insert(entry.clone()).expect("insert");
        }
    }
    let report = library.reload(changed).expect("cache-key reload");
    assert_eq!(report.updated, vec![c]);
    assert!(report.added.is_empty());
    assert!(report.removed.is_empty());
}

#[test]
fn library_reload_failure_keeps_old_library_intact() {
    let (_temp, root, cache) = open_cache("lib-reload-fail");
    let a = common::guid(0x71);
    let b = common::guid(0x72);
    let old = common::manifest_with(vec![common::numeric_entry(
        &cache,
        a,
        "1\n",
        &[("text", b"old-a")],
    )]);
    let mut library = RuntimeAssetLibrary::new(&root, old.clone()).expect("library");

    // Missing artifact in the replacement manifest.
    let new_entry = common::make_entry(&cache, a, Vec::new(), &[("text", b"new-a")]);
    let new_hash = new_entry.artifacts[0].hash;
    remove_artifact(&cache, &new_hash);
    let error = library
        .reload(common::manifest_with(vec![new_entry.clone()]))
        .expect_err("missing artifact");
    assert!(matches!(error, AssetLibraryError::MissingArtifact { .. }));
    assert_eq!(library.manifest(), &old);
    assert_eq!(library.resolve_numeric_asset(1), Some(a));
    assert_eq!(
        library.artifact(a, "text").expect("read"),
        Some(b"old-a".to_vec())
    );

    // Corrupt artifact in the replacement manifest.
    let corrupt_entry = common::make_entry(&cache, a, Vec::new(), &[("text", b"corrupt-me")]);
    let corrupt_hash = corrupt_entry.artifacts[0].hash;
    corrupt(&cache, &corrupt_hash);
    let error = library
        .reload(common::manifest_with(vec![corrupt_entry]))
        .expect_err("corrupt artifact");
    assert!(matches!(error, AssetLibraryError::ArtifactCorrupt { .. }));
    assert_eq!(library.manifest(), &old);

    // Numeric id conflict in the replacement manifest.
    let conflicting = common::manifest_with(vec![
        common::numeric_entry(&cache, a, "1\n", &[("text", b"old-a")]),
        common::numeric_entry(&cache, b, "1\n", &[("text", b"b")]),
    ]);
    let error = library.reload(conflicting).expect_err("numeric conflict");
    assert!(matches!(
        error,
        AssetLibraryError::DuplicateNumericId { id: 1, .. }
    ));
    assert_eq!(library.manifest(), &old);
    assert_eq!(library.resolve_numeric_asset(1), Some(a));
    assert_eq!(library.resolve_numeric_asset(2), None);
}

#[test]
fn library_load_reads_manifest_file_and_reports_errors() {
    let temp = common::TempDir::new("lib-load");
    let cache_root = temp.join("cache");
    let cache = CookCache::open(&cache_root).expect("open cache");
    let guid = common::guid(0x81);
    let entry = common::make_entry(&cache, guid, Vec::new(), &[("text", b"loaded")]);
    let manifest = common::manifest_with(vec![entry]);
    let manifest_path = temp.join("manifest.txt");
    manifest.save(&manifest_path).expect("save manifest");

    let library = RuntimeAssetLibrary::load(&cache_root, &manifest_path).expect("load library");
    assert_eq!(library.manifest(), &manifest);
    assert_eq!(
        library.artifact(guid, "text").expect("read"),
        Some(b"loaded".to_vec())
    );

    let missing = RuntimeAssetLibrary::load(&cache_root, &temp.join("missing.txt"))
        .expect_err("missing manifest");
    assert!(matches!(missing, AssetLibraryError::Io { .. }));

    temp.write_str("bad.txt", "not a manifest\n");
    let error =
        RuntimeAssetLibrary::load(&cache_root, &temp.join("bad.txt")).expect_err("bad manifest");
    assert!(matches!(error, AssetLibraryError::InvalidManifest(_)));

    temp.write("bad-utf8.txt", b"\xFF\xFE");
    let error = RuntimeAssetLibrary::load(&cache_root, &temp.join("bad-utf8.txt"))
        .expect_err("non-utf8 manifest");
    assert!(matches!(error, AssetLibraryError::InvalidManifest(_)));

    // Valid manifest text but a missing artifact in the cache.
    let other = common::guid(0x82);
    let other_entry = common::make_entry(&cache, other, Vec::new(), &[("text", b"gone")]);
    let other_hash = other_entry.artifacts[0].hash;
    remove_artifact(&cache, &other_hash);
    let manifest = common::manifest_with(vec![other_entry]);
    manifest.save(&manifest_path).expect("save manifest");
    let error = RuntimeAssetLibrary::load(&cache_root, &manifest_path)
        .expect_err("missing artifact on load");
    assert!(matches!(error, AssetLibraryError::MissingArtifact { .. }));
}

#[test]
fn hot_reload_applies_added_updated_removed() {
    let temp = common::TempDir::new("hot-update");
    let cache_root = temp.join("cache");
    let cache = CookCache::open(&cache_root).expect("open cache");
    let manifest_path = temp.join("manifest.txt");
    let a = common::guid(0x91);
    let b = common::guid(0x92);
    let c = common::guid(0x93);

    let old = common::manifest_with(vec![
        common::make_entry(&cache, a, Vec::new(), &[("text", b"a")]),
        common::make_entry(&cache, b, Vec::new(), &[("text", b"b")]),
    ]);
    old.save(&manifest_path).expect("save old manifest");
    let mut hot = RuntimeHotReload::new(&cache_root, &manifest_path).expect("hot reload");
    assert_eq!(hot.manifest_path(), manifest_path.as_path());
    assert_eq!(hot.library().manifest(), &old);
    assert!(hot.last_error().is_none());
    assert_eq!(hot.poll().expect("unchanged poll"), None);

    let new = common::manifest_with(vec![
        common::make_entry(&cache, b, Vec::new(), &[("text", b"b2")]),
        common::make_entry(&cache, c, Vec::new(), &[("text", b"c")]),
    ]);
    new.save(&manifest_path).expect("save new manifest");
    let report = hot
        .poll()
        .expect("reload succeeds")
        .expect("changed manifest yields a report");
    assert_eq!(report.added, vec![c]);
    assert_eq!(report.updated, vec![b]);
    assert_eq!(report.removed, vec![a]);
    assert_eq!(report.artifacts_verified, 2);
    assert_eq!(report.total_bytes, 2 + 1);
    assert!(hot.last_error().is_none());
    assert_eq!(hot.library().manifest(), &new);
    assert_eq!(
        hot.library().artifact(b, "text").expect("read"),
        Some(b"b2".to_vec())
    );
    assert_eq!(hot.poll().expect("unchanged after reload"), None);

    // Rewriting identical bytes does not trigger a reload.
    new.save(&manifest_path).expect("save identical manifest");
    assert_eq!(hot.poll().expect("same fingerprint"), None);
}

#[test]
fn hot_reload_bad_manifest_is_not_retried_until_content_changes() {
    let temp = common::TempDir::new("hot-bad-manifest");
    let cache_root = temp.join("cache");
    let cache = CookCache::open(&cache_root).expect("open cache");
    let manifest_path = temp.join("manifest.txt");
    let a = common::guid(0xa1);
    let b = common::guid(0xa2);

    let old = common::manifest_with(vec![common::make_entry(
        &cache,
        a,
        Vec::new(),
        &[("text", b"a")],
    )]);
    old.save(&manifest_path).expect("save old manifest");
    let mut hot = RuntimeHotReload::new(&cache_root, &manifest_path).expect("hot reload");

    // Same bad content is reported once, then skipped while unchanged.
    temp.write_str("manifest.txt", "not a manifest\n");
    let error = hot.poll().expect_err("bad manifest");
    assert!(matches!(error, AssetLibraryError::InvalidManifest(_)));
    assert_eq!(hot.library().manifest(), &old);
    assert!(hot
        .last_error()
        .is_some_and(|text| text.contains("invalid cook manifest")));
    assert_eq!(hot.poll().expect("unchanged bad manifest"), None);
    assert!(hot.last_error().is_some(), "error stays recorded");
    assert_eq!(hot.library().manifest(), &old);

    // A different bad content is evaluated and reported again.
    temp.write_str("manifest.txt", "still not a manifest\n");
    let error = hot.poll().expect_err("different bad manifest");
    assert!(matches!(error, AssetLibraryError::InvalidManifest(_)));
    assert_eq!(hot.library().manifest(), &old);

    // Fixing the file succeeds and clears the error.
    let new = common::manifest_with(vec![
        common::make_entry(&cache, a, Vec::new(), &[("text", b"a")]),
        common::make_entry(&cache, b, Vec::new(), &[("text", b"b")]),
    ]);
    new.save(&manifest_path).expect("save fixed manifest");
    let report = hot
        .poll()
        .expect("fixed manifest succeeds")
        .expect("changed content yields a report");
    assert_eq!(report.added, vec![b]);
    assert_eq!(report.updated, Vec::<AssetGuid>::new());
    assert_eq!(report.removed, Vec::<AssetGuid>::new());
    assert!(hot.last_error().is_none());
    assert_eq!(hot.library().manifest(), &new);

    // Reverting to a previously seen bad content is a change again.
    temp.write_str("manifest.txt", "not a manifest\n");
    assert!(hot.poll().is_err());
    assert_eq!(hot.library().manifest(), &new);
}

#[test]
fn hot_reload_bad_artifact_preserves_library_and_reload_now_retries() {
    let temp = common::TempDir::new("hot-bad-artifact");
    let cache_root = temp.join("cache");
    let cache = CookCache::open(&cache_root).expect("open cache");
    let manifest_path = temp.join("manifest.txt");
    let a = common::guid(0xb1);

    let old = common::manifest_with(vec![common::make_entry(
        &cache,
        a,
        Vec::new(),
        &[("text", b"old")],
    )]);
    old.save(&manifest_path).expect("save old manifest");
    let mut hot = RuntimeHotReload::new(&cache_root, &manifest_path).expect("hot reload");

    // New manifest references an artifact that is not in the cache yet.
    let new_entry = common::make_entry(&cache, a, Vec::new(), &[("text", b"new")]);
    let new_hash = new_entry.artifacts[0].hash;
    remove_artifact(&cache, &new_hash);
    let new = common::manifest_with(vec![new_entry]);
    new.save(&manifest_path).expect("save new manifest");
    let error = hot.poll().expect_err("missing artifact");
    assert!(matches!(error, AssetLibraryError::MissingArtifact { .. }));
    assert_eq!(hot.library().manifest(), &old);
    assert_eq!(
        hot.library().artifact(a, "text").expect("old artifact"),
        Some(b"old".to_vec())
    );
    assert!(hot
        .last_error()
        .is_some_and(|text| text.contains("missing from the cache")));
    assert_eq!(hot.poll().expect("same bad manifest not retried"), None);

    // Restoring the artifact does not trigger a poll (the manifest is
    // unchanged), but reload_now forces verification.
    cache.put(b"new").expect("restore artifact");
    assert_eq!(hot.poll().expect("manifest unchanged"), None);
    let report = hot.reload_now().expect("forced reload succeeds");
    assert_eq!(report.updated, vec![a]);
    assert!(report.added.is_empty());
    assert!(report.removed.is_empty());
    assert_eq!(report.artifacts_verified, 1);
    assert!(hot.last_error().is_none());
    assert_eq!(hot.library().manifest(), &new);
    assert_eq!(
        hot.library().artifact(a, "text").expect("new artifact"),
        Some(b"new".to_vec())
    );

    // reload_now on unchanged valid content reports an empty diff.
    let report = hot.reload_now().expect("forced reload again");
    assert!(report.added.is_empty());
    assert!(report.updated.is_empty());
    assert!(report.removed.is_empty());

    // Corrupting the artifact makes reload_now fail and keeps the library.
    corrupt(&cache, &new_hash);
    let error = hot.reload_now().expect_err("corrupt artifact");
    assert!(matches!(error, AssetLibraryError::ArtifactCorrupt { .. }));
    assert_eq!(hot.library().manifest(), &new);
    assert!(hot.last_error().is_some());
}

#[test]
fn hot_reload_initial_and_missing_manifest_behavior() {
    let temp = common::TempDir::new("hot-missing");
    let cache_root = temp.join("cache");
    let cache = CookCache::open(&cache_root).expect("open cache");
    let manifest_path = temp.join("manifest.txt");
    let a = common::guid(0xc1);

    // Initial load failures.
    let error = RuntimeHotReload::new(&cache_root, &manifest_path).expect_err("missing initial");
    assert!(matches!(error, AssetLibraryError::Io { .. }));
    temp.write_str("manifest.txt", "broken\n");
    let error = RuntimeHotReload::new(&cache_root, &manifest_path).expect_err("bad initial");
    assert!(matches!(error, AssetLibraryError::InvalidManifest(_)));
    let entry = common::make_entry(&cache, a, Vec::new(), &[("text", b"value")]);
    let hash = entry.artifacts[0].hash;
    let manifest = common::manifest_with(vec![entry]);
    manifest.save(&manifest_path).expect("save manifest");
    remove_artifact(&cache, &hash);
    let error =
        RuntimeHotReload::new(&cache_root, &manifest_path).expect_err("unverifiable initial");
    assert!(matches!(error, AssetLibraryError::MissingArtifact { .. }));
    cache.put(b"value").expect("restore artifact");

    let mut hot = RuntimeHotReload::new(&cache_root, &manifest_path).expect("initial load");
    assert!(hot.last_error().is_none());

    // Deleting the manifest keeps the old library and records the error.
    fs::remove_file(&manifest_path).expect("remove manifest");
    let error = hot.poll().expect_err("missing manifest");
    assert!(matches!(error, AssetLibraryError::Io { .. }));
    assert_eq!(hot.library().manifest(), &manifest);
    assert!(hot.last_error().is_some());
    // While still unreadable, each poll reports the I/O error again.
    assert!(hot.poll().is_err());
    assert_eq!(hot.library().manifest(), &manifest);

    // Restoring a readable manifest is always evaluated (even with the same
    // bytes) and clears the error.
    manifest.save(&manifest_path).expect("restore manifest");
    let report = hot
        .poll()
        .expect("restored manifest")
        .expect("previous state was unreadable");
    assert!(report.added.is_empty());
    assert!(report.updated.is_empty());
    assert!(report.removed.is_empty());
    assert_eq!(report.artifacts_verified, 1);
    assert!(hot.last_error().is_none());
    assert_eq!(hot.library().manifest(), &manifest);
}
