mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use common::{call_count, counter, guid, importer_id, record, TempDir, TestImporter};
use trit_cook::{
    cook, cook_with_options, Artifact, AssetDatabase, AssetGuid, ContentHash, CookCache, CookError,
    CookManifest, CookOptions, ImportOutput, ImportOutputViolation, ImporterRegistry,
    MAX_SOURCE_BYTES,
};

struct Env {
    dir: TempDir,
    root: PathBuf,
    cache: CookCache,
}

impl Env {
    fn new(label: &str) -> Self {
        let dir = TempDir::new(label);
        let root = dir.join("src");
        fs::create_dir_all(&root).unwrap();
        let cache = CookCache::open(dir.join("cache")).unwrap();
        Self { dir, root, cache }
    }

    fn write(&self, relative: &str, bytes: &[u8]) {
        self.dir.write(&format!("src/{relative}"), bytes);
    }
}

fn echo_registry(version: u32, calls: &Arc<std::sync::atomic::AtomicUsize>) -> ImporterRegistry {
    let mut registry = ImporterRegistry::new();
    registry
        .register(Box::new(TestImporter::echo("echo", version, calls)))
        .unwrap();
    registry
}

fn bin_files(dir: &Path) -> usize {
    let mut count = 0;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(next) = stack.pop() {
        let Ok(entries) = fs::read_dir(&next) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|ext| ext == "bin") {
                count += 1;
            }
        }
    }
    count
}

#[test]
fn first_cook_calls_importers_writes_cache_and_builds_manifest() {
    let env = Env::new("cook-first");
    env.write("a.txt", b"alpha");
    env.write("sub/b.txt", b"beta");

    let a = guid(1);
    let b = guid(2);
    let mut db = AssetDatabase::new();
    db.register(
        record(a, "a.txt", "echo")
            .with_setting("k", "v")
            .with_setting("a", "1")
            .with_label("tex"),
    )
    .unwrap();
    db.register(record(b, "sub/b.txt", "echo").with_dependencies(&[a]))
        .unwrap();

    let calls = counter();
    let registry = echo_registry(3, &calls);
    let report = cook(&env.root, &db, &registry, &env.cache, None).unwrap();

    assert_eq!(call_count(&calls), 2);
    assert_eq!(report.cooked, vec![a, b]);
    assert!(report.reused.is_empty());
    assert_eq!(report.manifest.len(), 2);

    let entry_a = report.manifest.get(a).unwrap();
    assert_eq!(entry_a.guid, a);
    assert_eq!(entry_a.source_hash, ContentHash::of(b"alpha"));
    assert_eq!(entry_a.importer, importer_id("echo"));
    assert_eq!(entry_a.importer_version, 3);
    assert!(entry_a.dependencies.is_empty());
    let labels: Vec<&str> = entry_a
        .artifacts
        .iter()
        .map(|artifact| artifact.label.as_str())
        .collect();
    assert_eq!(labels, vec!["main", "meta"]);
    let main_a = &entry_a.artifacts[0];
    let meta_a = &entry_a.artifacts[1];
    assert_eq!(main_a.bytes, 5);
    assert_eq!(main_a.hash, ContentHash::of(b"alpha"));
    assert_eq!(
        env.cache.get(&main_a.hash).unwrap(),
        Some(b"alpha".to_vec())
    );
    let expected_meta = format!("{a}|a.txt|a=1;k=v;").into_bytes();
    assert_eq!(meta_a.bytes, expected_meta.len() as u64);
    assert_eq!(meta_a.hash, ContentHash::of(&expected_meta));
    assert_eq!(env.cache.get(&meta_a.hash).unwrap(), Some(expected_meta));

    let entry_b = report.manifest.get(b).unwrap();
    assert_eq!(entry_b.dependencies, vec![a]);
    assert_eq!(entry_b.source_hash, ContentHash::of(b"beta"));
    assert_eq!(entry_b.artifacts.len(), 2);
    for artifact in entry_a.artifacts.iter().chain(entry_b.artifacts.iter()) {
        assert!(env.cache.artifact_path(&artifact.hash).is_file());
    }
    let expected_bytes: u64 = entry_a
        .artifacts
        .iter()
        .chain(entry_b.artifacts.iter())
        .map(|artifact| artifact.bytes)
        .sum();
    assert_eq!(report.artifacts_written, 4);
    assert_eq!(report.bytes_written, expected_bytes);

    let manifest_path = env.dir.join("assets.manifest");
    report.manifest.save(&manifest_path).unwrap();
    assert_eq!(CookManifest::load(&manifest_path).unwrap(), report.manifest);
}

#[test]
fn second_cook_reuses_everything_and_keys_are_stable() {
    let env = Env::new("cook-reuse");
    env.write("a", b"A");
    env.write("b", b"B");
    let a = guid(1);
    let b = guid(2);
    let mut db = AssetDatabase::new();
    db.register(record(a, "a", "echo")).unwrap();
    db.register(record(b, "b", "echo").with_dependencies(&[a]))
        .unwrap();

    let calls = counter();
    let registry = echo_registry(1, &calls);
    let first = cook(&env.root, &db, &registry, &env.cache, None).unwrap();
    assert_eq!(first.cooked, vec![a, b]);
    assert_eq!(call_count(&calls), 2);

    let second = cook(&env.root, &db, &registry, &env.cache, Some(&first.manifest)).unwrap();
    assert!(second.cooked.is_empty());
    assert_eq!(second.reused, vec![a, b]);
    assert_eq!(call_count(&calls), 2);
    assert_eq!(second.artifacts_written, 0);
    assert_eq!(second.bytes_written, 0);
    assert_eq!(second.manifest, first.manifest);
    assert_eq!(second.manifest.to_text(), first.manifest.to_text());

    // A separate cache and registry with the same inputs derive identical keys.
    let other_cache = CookCache::open(env.dir.join("cache2")).unwrap();
    let other_calls = counter();
    let other_registry = echo_registry(1, &other_calls);
    let fresh = cook(&env.root, &db, &other_registry, &other_cache, None).unwrap();
    assert_eq!(fresh.cooked, vec![a, b]);
    assert_eq!(fresh.manifest, first.manifest);
    assert_eq!(call_count(&other_calls), 2);
}

#[test]
fn source_change_recooks_only_the_affected_subgraph() {
    let env = Env::new("cook-source");
    for (name, body) in [
        ("a", &b"A0"[..]),
        ("b", &b"B0"[..]),
        ("c", &b"C0"[..]),
        ("d", &b"D0"[..]),
    ] {
        env.write(name, body);
    }
    let a = guid(1);
    let b = guid(2);
    let c = guid(3);
    let d = guid(4);
    let mut db = AssetDatabase::new();
    db.register(record(a, "a", "echo")).unwrap();
    db.register(record(b, "b", "echo").with_dependencies(&[a]))
        .unwrap();
    db.register(record(c, "c", "echo").with_dependencies(&[b]))
        .unwrap();
    db.register(record(d, "d", "echo")).unwrap();

    let calls = counter();
    let registry = echo_registry(1, &calls);
    let first = cook(&env.root, &db, &registry, &env.cache, None).unwrap();
    assert_eq!(first.cooked, vec![a, b, c, d]);
    assert_eq!(call_count(&calls), 4);
    let previous = first.manifest.clone();

    env.write("a", b"A1-changed");
    let second = cook(&env.root, &db, &registry, &env.cache, Some(&previous)).unwrap();
    assert_eq!(second.cooked, vec![a, b, c]);
    assert_eq!(second.reused, vec![d]);
    assert_eq!(call_count(&calls), 7);

    let new_a = second.manifest.get(a).unwrap();
    let old_a = previous.get(a).unwrap();
    assert_eq!(new_a.source_hash, ContentHash::of(b"A1-changed"));
    assert_ne!(new_a.cache_key, old_a.cache_key);
    assert_ne!(
        second.manifest.get(b).unwrap().cache_key,
        previous.get(b).unwrap().cache_key
    );
    assert_ne!(
        second.manifest.get(c).unwrap().cache_key,
        previous.get(c).unwrap().cache_key
    );
    assert_eq!(
        second.manifest.get(b).unwrap().source_hash,
        previous.get(b).unwrap().source_hash
    );
    assert_eq!(second.manifest.get(d).unwrap(), previous.get(d).unwrap());
    assert_eq!(
        env.cache.get(&new_a.artifacts[0].hash).unwrap(),
        Some(b"A1-changed".to_vec())
    );
}

#[test]
fn settings_change_recooks_asset_and_downstream_and_reverts_cleanly() {
    let env = Env::new("cook-settings");
    env.write("x", b"X");
    env.write("y", b"Y");
    env.write("z", b"Z");
    let x = guid(1);
    let y = guid(2);
    let z = guid(3);
    let mut db = AssetDatabase::new();
    db.register(record(x, "x", "echo").with_setting("k", "1"))
        .unwrap();
    db.register(record(y, "y", "echo").with_dependencies(&[x]))
        .unwrap();
    db.register(record(z, "z", "echo")).unwrap();

    let calls = counter();
    let registry = echo_registry(1, &calls);
    let first = cook(&env.root, &db, &registry, &env.cache, None).unwrap();
    let previous = first.manifest.clone();

    db.update(record(x, "x", "echo").with_setting("k", "2"))
        .unwrap();
    let second = cook(&env.root, &db, &registry, &env.cache, Some(&previous)).unwrap();
    assert_eq!(second.cooked, vec![x, y]);
    assert_eq!(second.reused, vec![z]);
    assert_eq!(call_count(&calls), 5);

    let old_x = previous.get(x).unwrap();
    let new_x = second.manifest.get(x).unwrap();
    assert_ne!(new_x.settings_digest, old_x.settings_digest);
    assert_ne!(new_x.cache_key, old_x.cache_key);
    let old_y = previous.get(y).unwrap();
    let new_y = second.manifest.get(y).unwrap();
    assert_eq!(new_y.settings_digest, old_y.settings_digest);
    assert_eq!(new_y.source_hash, old_y.source_hash);
    assert_ne!(new_y.cache_key, old_y.cache_key);
    assert_eq!(second.manifest.get(z).unwrap(), previous.get(z).unwrap());

    // Reverting the setting restores the exact original manifest.
    db.update(record(x, "x", "echo").with_setting("k", "1"))
        .unwrap();
    let third = cook(
        &env.root,
        &db,
        &registry,
        &env.cache,
        Some(&second.manifest),
    )
    .unwrap();
    assert_eq!(third.cooked, vec![x, y]);
    assert_eq!(third.reused, vec![z]);
    assert_eq!(third.manifest, first.manifest);
    assert_eq!(call_count(&calls), 7);
}

#[test]
fn path_change_and_importer_version_change_trigger_recooks() {
    let env = Env::new("cook-path-version");
    env.write("x.txt", b"payload");
    let x = guid(1);
    let mut db = AssetDatabase::new();
    db.register(record(x, "x.txt", "echo").with_setting("s", "1"))
        .unwrap();
    let calls = counter();
    let registry = echo_registry(1, &calls);
    let first = cook(&env.root, &db, &registry, &env.cache, None).unwrap();
    let previous = first.manifest.clone();
    assert_eq!(call_count(&calls), 1);

    // Renaming the path with identical content still changes the cache key.
    env.write("moved.txt", b"payload");
    db.update(record(x, "moved.txt", "echo").with_setting("s", "1"))
        .unwrap();
    let second = cook(&env.root, &db, &registry, &env.cache, Some(&previous)).unwrap();
    assert_eq!(second.cooked, vec![x]);
    assert!(second.reused.is_empty());
    assert_eq!(call_count(&calls), 2);
    let old_x = previous.get(x).unwrap();
    let new_x = second.manifest.get(x).unwrap();
    assert_eq!(new_x.source_hash, old_x.source_hash);
    assert_ne!(new_x.cache_key, old_x.cache_key);
    assert_eq!(new_x.artifacts[0].label, "main");
    assert_eq!(new_x.artifacts[0].hash, old_x.artifacts[0].hash);
    assert_ne!(new_x.artifacts[1].hash, old_x.artifacts[1].hash);
    let expected_meta = format!("{x}|moved.txt|s=1;").into_bytes();
    assert_eq!(
        env.cache.get(&new_x.artifacts[1].hash).unwrap(),
        Some(expected_meta.clone())
    );
    // Both artifacts were put (main was already cached, meta is new).
    assert_eq!(second.artifacts_written, 2);
    assert_eq!(second.bytes_written, 7 + expected_meta.len() as u64);

    // Bumping the importer version re-cooks.
    let registry_v2 = echo_registry(2, &calls);
    let third = cook(
        &env.root,
        &db,
        &registry_v2,
        &env.cache,
        Some(&second.manifest),
    )
    .unwrap();
    assert_eq!(third.cooked, vec![x]);
    assert_eq!(call_count(&calls), 3);
    let versioned = third.manifest.get(x).unwrap();
    assert_eq!(versioned.importer_version, 2);
    assert_ne!(versioned.cache_key, new_x.cache_key);

    // Repeating with the same version reuses.
    let fourth = cook(
        &env.root,
        &db,
        &registry_v2,
        &env.cache,
        Some(&third.manifest),
    )
    .unwrap();
    assert!(fourth.cooked.is_empty());
    assert_eq!(fourth.reused, vec![x]);
    assert_eq!(call_count(&calls), 3);
}

#[test]
fn importer_name_change_triggers_and_missing_importer_is_reported() {
    let env = Env::new("cook-importer");
    env.write("x", b"data");
    let x = guid(1);
    let mut db = AssetDatabase::new();
    db.register(record(x, "x", "echo")).unwrap();

    let echo_calls = counter();
    let alt_calls = counter();
    let mut registry = ImporterRegistry::new();
    registry
        .register(Box::new(TestImporter::echo("echo", 1, &echo_calls)))
        .unwrap();
    registry
        .register(Box::new(TestImporter::echo("alt", 1, &alt_calls)))
        .unwrap();

    let first = cook(&env.root, &db, &registry, &env.cache, None).unwrap();
    assert_eq!(first.cooked, vec![x]);
    assert_eq!(call_count(&echo_calls), 1);

    db.update(record(x, "x", "alt")).unwrap();
    let second = cook(&env.root, &db, &registry, &env.cache, Some(&first.manifest)).unwrap();
    assert_eq!(second.cooked, vec![x]);
    assert_eq!(call_count(&alt_calls), 1);
    assert_eq!(call_count(&echo_calls), 1);
    let alt_entry = second.manifest.get(x).unwrap();
    assert_eq!(alt_entry.importer, importer_id("alt"));
    assert_ne!(
        alt_entry.cache_key,
        first.manifest.get(x).unwrap().cache_key
    );

    db.update(record(x, "x", "ghost")).unwrap();
    let expected = CookError::MissingImporter {
        asset: x,
        importer: importer_id("ghost"),
    };
    assert_eq!(
        cook(
            &env.root,
            &db,
            &registry,
            &env.cache,
            Some(&second.manifest)
        ),
        Err(expected.clone())
    );
    assert_eq!(
        cook(&env.root, &db, &registry, &env.cache, None),
        Err(expected)
    );

    // Removing an importer invalidates reuse even when the cache is intact.
    db.update(record(x, "x", "alt")).unwrap();
    assert!(registry.remove("alt"));
    assert_eq!(
        cook(
            &env.root,
            &db,
            &registry,
            &env.cache,
            Some(&second.manifest)
        ),
        Err(CookError::MissingImporter {
            asset: x,
            importer: importer_id("alt"),
        })
    );
}

#[test]
fn dependency_cache_key_changes_propagate_to_dependents() {
    let env = Env::new("cook-depkey");
    env.write("a", b"A");
    env.write("b", b"B");
    let a = guid(1);
    let b = guid(2);
    let mut db = AssetDatabase::new();
    db.register(record(a, "a", "echo")).unwrap();
    db.register(record(b, "b", "echo").with_dependencies(&[a]))
        .unwrap();

    let echo_calls = counter();
    let alt_calls = counter();
    let mut registry = ImporterRegistry::new();
    registry
        .register(Box::new(TestImporter::echo("echo", 1, &echo_calls)))
        .unwrap();
    registry
        .register(Box::new(TestImporter::echo("alt", 1, &alt_calls)))
        .unwrap();

    let first = cook(&env.root, &db, &registry, &env.cache, None).unwrap();
    let previous = first.manifest.clone();
    assert_eq!(call_count(&echo_calls), 2);

    // Only a's importer changes; b's own inputs stay identical.
    db.update(record(a, "a", "alt")).unwrap();
    let second = cook(&env.root, &db, &registry, &env.cache, Some(&previous)).unwrap();
    assert_eq!(second.cooked, vec![a, b]);
    assert_eq!(call_count(&alt_calls), 1);
    assert_eq!(call_count(&echo_calls), 3);
    let old_a = previous.get(a).unwrap();
    let new_a = second.manifest.get(a).unwrap();
    assert_ne!(new_a.cache_key, old_a.cache_key);
    let old_b = previous.get(b).unwrap();
    let new_b = second.manifest.get(b).unwrap();
    assert_eq!(new_b.source_hash, old_b.source_hash);
    assert_eq!(new_b.dependencies, old_b.dependencies);
    assert_eq!(new_b.importer, old_b.importer);
    assert_ne!(new_b.cache_key, old_b.cache_key);
    assert_eq!(new_b.artifacts, old_b.artifacts);

    let third = cook(
        &env.root,
        &db,
        &registry,
        &env.cache,
        Some(&second.manifest),
    )
    .unwrap();
    assert!(third.cooked.is_empty());
    assert_eq!(third.reused, vec![a, b]);
}

#[test]
fn deleted_or_corrupted_artifacts_trigger_recook_and_are_repaired() {
    let env = Env::new("cook-repair");
    env.write("a", b"A");
    env.write("b", b"B");
    env.write("c", b"C");
    let a = guid(1);
    let b = guid(2);
    let c = guid(3);
    let mut db = AssetDatabase::new();
    db.register(record(a, "a", "echo")).unwrap();
    db.register(record(b, "b", "echo").with_dependencies(&[a]))
        .unwrap();
    db.register(record(c, "c", "echo").with_dependencies(&[b]))
        .unwrap();
    let calls = counter();
    let registry = echo_registry(1, &calls);
    let first = cook(&env.root, &db, &registry, &env.cache, None).unwrap();
    let previous = first.manifest.clone();
    assert_eq!(call_count(&calls), 3);

    // Delete one artifact of b.
    let entry_b = previous.get(b).unwrap().clone();
    let deleted = entry_b.artifacts[0].clone();
    assert_eq!(deleted.label, "main");
    assert!(env.cache.remove(&deleted.hash).unwrap());
    assert_eq!(env.cache.get(&deleted.hash).unwrap(), None);

    let second = cook(&env.root, &db, &registry, &env.cache, Some(&previous)).unwrap();
    assert_eq!(second.cooked, vec![b]);
    assert_eq!(second.reused, vec![a, c]);
    assert_eq!(call_count(&calls), 4);
    assert_eq!(env.cache.get(&deleted.hash).unwrap(), Some(b"B".to_vec()));
    assert_eq!(second.artifacts_written, 2);
    let entry_b_bytes: u64 = entry_b.artifacts.iter().map(|item| item.bytes).sum();
    assert_eq!(second.bytes_written, entry_b_bytes);
    assert_eq!(second.manifest, first.manifest);

    // Corrupt c's main artifact with same-length garbage.
    let entry_c = second.manifest.get(c).unwrap().clone();
    let corrupted = entry_c.artifacts[0].clone();
    assert_eq!(corrupted.label, "main");
    fs::write(
        env.cache.artifact_path(&corrupted.hash),
        vec![b'!'; corrupted.bytes as usize],
    )
    .unwrap();
    assert_eq!(
        env.cache.get(&corrupted.hash),
        Err(CookError::CorruptArtifact {
            hash: corrupted.hash
        })
    );

    let third = cook(
        &env.root,
        &db,
        &registry,
        &env.cache,
        Some(&second.manifest),
    )
    .unwrap();
    assert_eq!(third.cooked, vec![c]);
    assert_eq!(third.reused, vec![a, b]);
    assert_eq!(call_count(&calls), 5);
    assert_eq!(third.artifacts_written, 2);
    assert_eq!(env.cache.get(&corrupted.hash).unwrap(), Some(b"C".to_vec()));
    assert_eq!(third.manifest, first.manifest);

    // A wrong-length corrupt file is also detected and repaired.
    fs::write(
        env.cache.artifact_path(&corrupted.hash),
        b"way too long corrupt payload",
    )
    .unwrap();
    assert!(matches!(
        env.cache.get(&corrupted.hash),
        Err(CookError::CorruptArtifact { .. })
    ));
    let fourth = cook(&env.root, &db, &registry, &env.cache, Some(&third.manifest)).unwrap();
    assert_eq!(fourth.cooked, vec![c]);
    assert_eq!(fourth.reused, vec![a, b]);
    assert_eq!(call_count(&calls), 6);
    assert_eq!(env.cache.get(&corrupted.hash).unwrap(), Some(b"C".to_vec()));
}

#[test]
fn importer_failures_leave_previous_manifest_and_cache_intact() {
    let env = Env::new("cook-failure");
    env.write("a", b"A");
    env.write("b", b"B");
    let a = guid(1);
    let b = guid(2);
    let mut db = AssetDatabase::new();
    db.register(record(a, "a", "echo")).unwrap();
    db.register(record(b, "b", "echo").with_dependencies(&[a]))
        .unwrap();

    let calls = counter();
    let healthy = echo_registry(1, &calls);
    let first = cook(&env.root, &db, &healthy, &env.cache, None).unwrap();
    let previous = first.manifest.clone();
    let previous_text = previous.to_text();
    let saved_path = env.dir.join("previous.manifest");
    previous.save(&saved_path).unwrap();

    // Change b only, then make its importer fail.
    env.write("b", b"B-changed");
    let fail_calls = counter();
    let mut failing = ImporterRegistry::new();
    failing
        .register(Box::new(TestImporter::new(
            "echo",
            1,
            &fail_calls,
            |_input| {
                Err(CookError::Io {
                    action: "test import",
                    path: PathBuf::from("virtual"),
                    message: "boom".to_string(),
                })
            },
        )))
        .unwrap();
    match cook(&env.root, &db, &failing, &env.cache, Some(&previous)) {
        Err(CookError::Importer {
            asset,
            importer,
            message,
        }) => {
            assert_eq!(asset, b);
            assert_eq!(importer, importer_id("echo"));
            assert!(message.contains("boom"), "message was {message:?}");
        }
        other => panic!("expected importer error, got {other:?}"),
    }
    assert_eq!(call_count(&fail_calls), 1);
    assert_eq!(previous.to_text(), previous_text);
    assert_eq!(CookManifest::load(&saved_path).unwrap(), previous);
    for artifact in &previous.get(b).unwrap().artifacts {
        let bytes = env.cache.get(&artifact.hash).unwrap().unwrap();
        assert_eq!(bytes.len() as u64, artifact.bytes);
    }

    // The healthy pipeline recovers from the untouched previous manifest.
    let recovered = cook(&env.root, &db, &healthy, &env.cache, Some(&previous)).unwrap();
    assert_eq!(recovered.cooked, vec![b]);
    assert_eq!(recovered.reused, vec![a]);
    assert_eq!(call_count(&calls), 3);
    assert_eq!(
        recovered.manifest.get(b).unwrap().source_hash,
        ContentHash::of(b"B-changed")
    );
    assert_eq!(recovered.manifest.get(a).unwrap(), previous.get(a).unwrap());
    // Invalid importer output is rejected before touching the cache.
    env.write("b", b"B-again");
    let recovered_text = recovered.manifest.to_text();
    let bad_calls = counter();
    let mut invalid_registry = ImporterRegistry::new();
    invalid_registry
        .register(Box::new(TestImporter::new(
            "echo",
            1,
            &bad_calls,
            |input| {
                Ok(ImportOutput {
                    artifacts: vec![
                        Artifact {
                            label: "dup".to_string(),
                            bytes: input.source.to_vec(),
                        },
                        Artifact {
                            label: "dup".to_string(),
                            bytes: b"other".to_vec(),
                        },
                    ],
                })
            },
        )))
        .unwrap();
    let err = cook(
        &env.root,
        &db,
        &invalid_registry,
        &env.cache,
        Some(&recovered.manifest),
    )
    .unwrap_err();
    assert_eq!(
        err,
        CookError::InvalidImporterOutput {
            asset: b,
            importer: importer_id("echo"),
            violation: ImportOutputViolation::DuplicateLabel {
                label: "dup".to_string()
            },
        }
    );
    assert_eq!(call_count(&bad_calls), 1);
    assert_eq!(recovered.manifest.to_text(), recovered_text);
    for artifact in &recovered.manifest.get(b).unwrap().artifacts {
        assert!(env.cache.get(&artifact.hash).unwrap().is_some());
    }
}

#[test]
fn removed_assets_leave_the_manifest_and_new_assets_are_added() {
    let env = Env::new("cook-remove-add");
    env.write("a", b"A");
    env.write("b", b"B");
    env.write("c", b"C");
    let a = guid(1);
    let b = guid(2);
    let c = guid(3);
    let mut db = AssetDatabase::new();
    db.register(record(a, "a", "echo")).unwrap();
    db.register(record(b, "b", "echo").with_dependencies(&[a]))
        .unwrap();
    db.register(record(c, "c", "echo")).unwrap();
    let calls = counter();
    let registry = echo_registry(1, &calls);
    let first = cook(&env.root, &db, &registry, &env.cache, None).unwrap();
    let c_artifacts = first.manifest.get(c).unwrap().artifacts.clone();

    assert!(db.remove(c).is_some());
    let second = cook(&env.root, &db, &registry, &env.cache, Some(&first.manifest)).unwrap();
    assert!(second.cooked.is_empty());
    assert_eq!(second.reused, vec![a, b]);
    assert_eq!(second.manifest.len(), 2);
    assert!(!second.manifest.contains_key(c));
    assert_eq!(call_count(&calls), 3);
    // Removed assets' cached artifacts are not deleted by the pipeline.
    for artifact in &c_artifacts {
        let bytes = env.cache.get(&artifact.hash).unwrap().unwrap();
        assert_eq!(bytes.len() as u64, artifact.bytes);
    }

    env.write("d", b"D");
    let d = guid(4);
    db.register(record(d, "d", "echo")).unwrap();
    let third = cook(
        &env.root,
        &db,
        &registry,
        &env.cache,
        Some(&second.manifest),
    )
    .unwrap();
    assert_eq!(third.cooked, vec![d]);
    assert_eq!(third.reused, vec![a, b]);
    assert_eq!(third.manifest.len(), 3);
    assert!(third.manifest.contains_key(d));
    assert_eq!(call_count(&calls), 4);
}

#[test]
fn graph_source_and_option_errors_fail_before_any_write() {
    let env = Env::new("cook-errors");
    let calls = counter();
    let registry = echo_registry(1, &calls);
    let a = guid(1);

    // Unknown dependency.
    let mut unknown = AssetDatabase::new();
    unknown
        .register(record(a, "a", "echo").with_dependencies(&[guid(9)]))
        .unwrap();
    assert_eq!(
        cook(&env.root, &unknown, &registry, &env.cache, None),
        Err(CookError::UnknownDependency {
            asset: a,
            dependency: guid(9)
        })
    );
    assert_eq!(call_count(&calls), 0);
    assert_eq!(bin_files(env.cache.root()), 0);

    // Cycle.
    let mut cyclic = AssetDatabase::new();
    cyclic
        .register(record(guid(1), "1", "echo").with_dependencies(&[guid(2)]))
        .unwrap();
    cyclic
        .register(record(guid(2), "2", "echo").with_dependencies(&[guid(1)]))
        .unwrap();
    assert_eq!(
        cook(&env.root, &cyclic, &registry, &env.cache, None),
        Err(CookError::DependencyCycle(vec![guid(1), guid(2)]))
    );
    assert_eq!(call_count(&calls), 0);

    // Missing source and missing root.
    let mut missing = AssetDatabase::new();
    missing.register(record(a, "missing.txt", "echo")).unwrap();
    assert_eq!(
        cook(&env.root, &missing, &registry, &env.cache, None),
        Err(CookError::MissingSource {
            guid: a,
            path: "missing.txt".to_string()
        })
    );
    let absent_root = env.dir.join("no-such-root");
    assert_eq!(
        cook(&absent_root, &missing, &registry, &env.cache, None),
        Err(CookError::MissingSource {
            guid: a,
            path: "missing.txt".to_string()
        })
    );
    assert_eq!(call_count(&calls), 0);

    // Directory where a file is expected.
    fs::create_dir_all(env.root.join("adir")).unwrap();
    let mut not_file = AssetDatabase::new();
    not_file.register(record(a, "adir", "echo")).unwrap();
    assert_eq!(
        cook(&env.root, &not_file, &registry, &env.cache, None),
        Err(CookError::SourceNotFile {
            guid: a,
            path: "adir".to_string()
        })
    );
    assert_eq!(call_count(&calls), 0);

    // Oversized source with an explicit limit.
    env.write("big.bin", &[7u8; 17]);
    let mut big = AssetDatabase::new();
    big.register(record(a, "big.bin", "echo")).unwrap();
    let small = CookOptions::with_max_source_bytes(&env.root, 16).unwrap();
    assert_eq!(
        cook_with_options(&small, &big, &registry, &env.cache, None),
        Err(CookError::SourceTooLarge {
            guid: a,
            path: "big.bin".to_string(),
            limit: 16
        })
    );
    assert_eq!(call_count(&calls), 0);
    assert_eq!(bin_files(env.cache.root()), 0);
    let exact = CookOptions::with_max_source_bytes(&env.root, 17).unwrap();
    let report = cook_with_options(&exact, &big, &registry, &env.cache, None).unwrap();
    assert_eq!(report.cooked, vec![a]);
    assert_eq!(call_count(&calls), 1);

    // Option validation.
    assert!(matches!(
        CookOptions::new(""),
        Err(CookError::InvalidOption { name: "root", .. })
    ));
    assert!(matches!(
        CookOptions::with_max_source_bytes(&env.root, 0),
        Err(CookError::InvalidLimit {
            name: "max_source_bytes",
            value: 0,
            ..
        })
    ));
    assert!(matches!(
        CookOptions::with_max_source_bytes(&env.root, MAX_SOURCE_BYTES + 1),
        Err(CookError::InvalidLimit { .. })
    ));
    assert!(matches!(
        cook(Path::new(""), &big, &registry, &env.cache, None),
        Err(CookError::InvalidOption { .. })
    ));
    let mut invalid = CookOptions::new(&env.root).unwrap();
    invalid.max_source_bytes = 0;
    assert!(matches!(
        cook_with_options(&invalid, &big, &registry, &env.cache, None),
        Err(CookError::InvalidLimit { .. })
    ));

    // Empty database yields an empty manifest and zero counters.
    let empty = AssetDatabase::new();
    let report = cook(&env.root, &empty, &registry, &env.cache, None).unwrap();
    assert!(report.manifest.is_empty());
    assert!(report.cooked.is_empty());
    assert!(report.reused.is_empty());
    assert_eq!(report.artifacts_written, 0);
    assert_eq!(report.bytes_written, 0);
    assert_eq!(report.manifest.to_text(), "trit-cook-manifest 1\nend\n");
}

#[test]
fn report_lists_are_sorted_while_importers_run_in_topological_order() {
    let env = Env::new("cook-order");
    env.write("1", b"one");
    env.write("2", b"two");
    env.write("5", b"five");
    let g1 = guid(1);
    let g2 = guid(2);
    let g5 = guid(5);
    let mut db = AssetDatabase::new();
    // g1 depends on g5, so the topological order is [g2, g5, g1].
    db.register(record(g1, "1", "rec").with_dependencies(&[g5]))
        .unwrap();
    db.register(record(g2, "2", "rec")).unwrap();
    db.register(record(g5, "5", "rec")).unwrap();
    assert_eq!(db.topological_order().unwrap(), vec![g2, g5, g1]);

    let calls = counter();
    let log: Arc<Mutex<Vec<AssetGuid>>> = Arc::new(Mutex::new(Vec::new()));
    let log_for_importer = Arc::clone(&log);
    let mut registry = ImporterRegistry::new();
    registry
        .register(Box::new(TestImporter::single(
            "rec",
            1,
            &calls,
            move |input| {
                log_for_importer.lock().unwrap().push(input.guid);
                input.source.to_vec()
            },
        )))
        .unwrap();
    let report = cook(&env.root, &db, &registry, &env.cache, None).unwrap();
    assert_eq!(*log.lock().unwrap(), vec![g2, g5, g1]);
    assert_eq!(report.cooked, vec![g1, g2, g5]);
    let manifest_guids: Vec<AssetGuid> = report.manifest.entries().map(|item| item.guid).collect();
    assert_eq!(manifest_guids, vec![g1, g2, g5]);

    let second = cook(
        &env.root,
        &db,
        &registry,
        &env.cache,
        Some(&report.manifest),
    )
    .unwrap();
    assert!(second.cooked.is_empty());
    assert_eq!(second.reused, vec![g1, g2, g5]);
    assert_eq!(*log.lock().unwrap(), vec![g2, g5, g1]);
}

#[test]
fn empty_sources_and_empty_importer_outputs_are_supported() {
    let env = Env::new("cook-empty");
    env.write("empty", b"");
    env.write("noart", b"x");
    let e = guid(1);
    let n = guid(2);
    let mut db = AssetDatabase::new();
    db.register(record(e, "empty", "single")).unwrap();
    db.register(record(n, "noart", "none")).unwrap();
    let single_calls = counter();
    let none_calls = counter();
    let mut registry = ImporterRegistry::new();
    registry
        .register(Box::new(TestImporter::single(
            "single",
            1,
            &single_calls,
            |input| input.source.to_vec(),
        )))
        .unwrap();
    registry
        .register(Box::new(TestImporter::new(
            "none",
            1,
            &none_calls,
            |_input| Ok(ImportOutput::default()),
        )))
        .unwrap();

    let report = cook(&env.root, &db, &registry, &env.cache, None).unwrap();
    assert_eq!(report.cooked, vec![e, n]);
    assert_eq!(report.artifacts_written, 1);
    assert_eq!(report.bytes_written, 0);
    let entry_e = report.manifest.get(e).unwrap();
    assert_eq!(entry_e.source_hash, ContentHash::of(b""));
    assert_eq!(entry_e.artifacts.len(), 1);
    assert_eq!(entry_e.artifacts[0].label, "out");
    assert_eq!(entry_e.artifacts[0].hash, ContentHash::of(b""));
    assert_eq!(entry_e.artifacts[0].bytes, 0);
    assert_eq!(
        env.cache.get(&entry_e.artifacts[0].hash).unwrap(),
        Some(Vec::new())
    );
    let entry_n = report.manifest.get(n).unwrap();
    assert!(entry_n.artifacts.is_empty());

    let text = report.manifest.to_text();
    assert_eq!(CookManifest::from_text(&text).unwrap(), report.manifest);

    let second = cook(
        &env.root,
        &db,
        &registry,
        &env.cache,
        Some(&report.manifest),
    )
    .unwrap();
    assert!(second.cooked.is_empty());
    assert_eq!(second.reused, vec![e, n]);
    assert_eq!(call_count(&single_calls), 1);
    assert_eq!(call_count(&none_calls), 1);
    assert_eq!(second.manifest, report.manifest);
}
