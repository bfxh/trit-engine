mod common;

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use trit_assets::{
    builtin_registry, AssetLibraryError, LiveError, LiveProjectRuntime, ProjectAsset,
    ProjectConfig, RuntimeAssetLibrary,
};
use trit_cook::{
    Artifact, ChangeSet, CookCache, CookError, CookManifest, ImportInput, ImportOutput, Importer,
    ImporterRegistry,
};

struct CountingImporter {
    calls: Arc<AtomicUsize>,
}

impl Importer for CountingImporter {
    fn name(&self) -> &str {
        "counting"
    }

    fn version(&self) -> u32 {
        1
    }

    fn import(&self, input: &ImportInput<'_>) -> Result<ImportOutput, CookError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(ImportOutput {
            artifacts: vec![Artifact {
                label: "text".to_string(),
                bytes: input.source.to_vec(),
            }],
        })
    }
}

fn counting_registry(calls: &Arc<AtomicUsize>) -> ImporterRegistry {
    let mut registry = builtin_registry();
    registry
        .register(Box::new(CountingImporter {
            calls: Arc::clone(calls),
        }))
        .expect("register counting importer");
    registry
}

fn asset(guid_byte: u8, importer: &str, path: &str) -> ProjectAsset {
    ProjectAsset::new(common::guid(guid_byte), common::importer_id(importer), path)
}

fn config(assets: Vec<ProjectAsset>) -> ProjectConfig {
    ProjectConfig::new("assets", "cache/manifest.txt", "cache", assets).expect("project config")
}

fn save_config(temp: &common::TempDir, config: &ProjectConfig) -> PathBuf {
    let path = temp.join("proj/project.trit");
    config.save(&path).expect("save project");
    path
}

fn calls(counter: &Arc<AtomicUsize>) -> usize {
    counter.load(Ordering::SeqCst)
}

#[test]
fn initial_poll_cooks_everything_saves_manifest_and_builds_library() {
    let temp = common::TempDir::new("live-initial");
    let counter = Arc::new(AtomicUsize::new(0));
    let a = common::guid(0x01);
    let b = common::guid(0x02);
    let c = common::guid(0x03);
    let project_config = config(vec![
        asset(0x01, "text", "a.txt"),
        asset(0x02, "counting", "b.txt").with_dependency(a),
        asset(0x03, "text", "c.txt"),
    ]);
    let project = save_config(&temp, &project_config);
    temp.write("proj/assets/a.txt", b"alpha");
    temp.write("proj/assets/b.txt", b"beta");
    temp.write("proj/assets/c.txt", b"gamma");

    let mut runtime =
        LiveProjectRuntime::new(&project, counting_registry(&counter)).expect("runtime");
    assert_eq!(runtime.project(), &project_config);
    assert_eq!(runtime.project_path(), project.as_path());
    assert_eq!(runtime.manifest().len(), 0);
    assert!(runtime.manifest().is_empty());
    assert!(runtime.library().is_empty());
    assert_eq!(runtime.last_error(), None);
    assert_eq!(
        runtime.paths().manifest,
        temp.join("proj/cache/manifest.txt")
    );
    assert_eq!(runtime.paths().root, temp.join("proj/assets"));
    assert_eq!(runtime.paths().cache, temp.join("proj/cache"));
    assert_eq!(calls(&counter), 0);

    // First poll cooks all three assets and writes the manifest.
    let report = runtime
        .poll()
        .expect("first poll")
        .expect("changes on first poll");
    assert_eq!(report.cooked, vec![a, b, c]);
    assert!(report.reused.is_empty());
    assert_eq!(report.changed.added, vec![a, b, c]);
    assert!(report.changed.modified.is_empty());
    assert!(report.changed.removed.is_empty());
    assert_eq!(report.changed.affected, vec![a, b, c]);
    assert_eq!(report.reload.added, vec![a, b, c]);
    assert!(report.reload.updated.is_empty());
    assert!(report.reload.removed.is_empty());
    assert_eq!(report.reload.artifacts_verified, 3);
    assert_eq!(report.reload.total_bytes, 5 + 4 + 5);
    assert!(report.manifest_saved);
    assert_eq!(calls(&counter), 1, "only the counting asset ran");

    let manifest_path = temp.join("proj/cache/manifest.txt");
    assert!(manifest_path.is_file());
    let saved = CookManifest::load(&manifest_path).expect("saved manifest");
    assert_eq!(&saved, runtime.manifest());
    assert_eq!(runtime.library().manifest(), runtime.manifest());
    assert_eq!(saved.len(), 3);
    assert_eq!(
        runtime.library().artifact(a, "text").expect("artifact a"),
        Some(b"alpha".to_vec())
    );
    assert_eq!(
        runtime.library().artifact(b, "text").expect("artifact b"),
        Some(b"beta".to_vec())
    );
    assert_eq!(
        runtime.library().artifact(c, "text").expect("artifact c"),
        Some(b"gamma".to_vec())
    );
    let manifest_bytes = fs::read(&manifest_path).expect("manifest bytes");

    // Nothing changed: no changes, no importer calls, manifest untouched.
    assert_eq!(runtime.poll().expect("second poll"), None);
    assert_eq!(calls(&counter), 1);
    assert_eq!(
        fs::read(&manifest_path).expect("manifest bytes"),
        manifest_bytes
    );
    assert_eq!(runtime.last_error(), None);
}

#[test]
fn modifying_one_source_recooks_only_it_and_its_dependents() {
    let temp = common::TempDir::new("live-incremental");
    let counter = Arc::new(AtomicUsize::new(0));
    let a = common::guid(0x11);
    let b = common::guid(0x12);
    let c = common::guid(0x13);
    let project_config = config(vec![
        asset(0x11, "counting", "a.txt"),
        asset(0x12, "counting", "b.txt").with_dependency(a),
        asset(0x13, "counting", "c.txt"),
    ]);
    let project = save_config(&temp, &project_config);
    temp.write("proj/assets/a.txt", b"alpha");
    temp.write("proj/assets/b.txt", b"beta");
    temp.write("proj/assets/c.txt", b"gamma");
    let mut runtime =
        LiveProjectRuntime::new(&project, counting_registry(&counter)).expect("runtime");

    let first = runtime.poll().expect("poll").expect("initial changes");
    assert_eq!(first.cooked, vec![a, b, c]);
    assert_eq!(calls(&counter), 3);
    let manifest_path = temp.join("proj/cache/manifest.txt");
    let initial_bytes = fs::read(&manifest_path).expect("manifest");

    // Modify a.txt: only a and its dependent b are re-cooked; c is reused.
    temp.write("proj/assets/a.txt", b"alpha2");
    let report = runtime.poll().expect("poll").expect("changes after a");
    assert_eq!(report.changed.modified, vec![a]);
    assert!(report.changed.added.is_empty());
    assert!(report.changed.removed.is_empty());
    assert_eq!(report.changed.affected, vec![a, b]);
    assert_eq!(report.cooked, vec![a, b]);
    assert_eq!(report.reused, vec![c]);
    assert_eq!(report.reload.updated, vec![a, b]);
    assert!(report.reload.added.is_empty());
    assert!(report.reload.removed.is_empty());
    assert_eq!(report.reload.artifacts_verified, 3);
    assert_eq!(report.reload.total_bytes, 6 + 4 + 5);
    assert!(report.manifest_saved);
    assert_eq!(calls(&counter), 5);
    assert_eq!(
        runtime.library().artifact(a, "text").expect("artifact a"),
        Some(b"alpha2".to_vec())
    );
    assert_eq!(
        runtime.library().artifact(b, "text").expect("artifact b"),
        Some(b"beta".to_vec())
    );
    assert_eq!(
        runtime.library().artifact(c, "text").expect("artifact c"),
        Some(b"gamma".to_vec())
    );
    let updated_bytes = fs::read(&manifest_path).expect("manifest");
    assert_ne!(updated_bytes, initial_bytes);
    assert_eq!(
        CookManifest::load(&manifest_path).expect("saved manifest"),
        *runtime.manifest()
    );
    assert_eq!(runtime.library().manifest(), runtime.manifest());

    // Modify c.txt only: only c re-cooks, a and b are reused.
    temp.write("proj/assets/c.txt", b"gamma2");
    let report = runtime.poll().expect("poll").expect("changes after c");
    assert_eq!(report.changed.modified, vec![c]);
    assert_eq!(report.changed.affected, vec![c]);
    assert_eq!(report.cooked, vec![c]);
    assert_eq!(report.reused, vec![a, b]);
    assert_eq!(report.reload.updated, vec![c]);
    assert_eq!(report.reload.artifacts_verified, 3);
    assert_eq!(report.reload.total_bytes, 6 + 4 + 6);
    assert_eq!(calls(&counter), 6);
    assert_eq!(
        runtime.library().artifact(c, "text").expect("artifact c"),
        Some(b"gamma2".to_vec())
    );
    assert_eq!(runtime.poll().expect("poll"), None);
    assert_eq!(calls(&counter), 6);
}

#[test]
fn importer_failure_and_missing_source_keep_old_state_and_manifest_file() {
    let temp = common::TempDir::new("live-failure");
    let a = common::guid(0x21);
    let b = common::guid(0x22);
    let project = save_config(
        &temp,
        &config(vec![
            asset(0x21, "text", "a.txt"),
            asset(0x22, "json", "b.json"),
        ]),
    );
    temp.write("proj/assets/a.txt", b"hello");
    temp.write("proj/assets/b.json", br#"{"x":1}"#);
    let mut runtime = LiveProjectRuntime::new(&project, builtin_registry()).expect("runtime");
    let first = runtime.poll().expect("poll").expect("initial");
    assert_eq!(first.cooked, vec![a, b]);
    let manifest_path = temp.join("proj/cache/manifest.txt");
    let old_manifest = runtime.manifest().clone();
    let old_bytes = fs::read(&manifest_path).expect("manifest");

    // A failing built-in importer returns an error and changes nothing.
    temp.write("proj/assets/b.json", b"{");
    match runtime.poll() {
        Err(LiveError::Cook(_)) => {}
        other => panic!("expected live cook error, got {other:?}"),
    }
    assert!(runtime.last_error().is_some());
    assert_eq!(runtime.manifest(), &old_manifest);
    assert_eq!(runtime.library().manifest(), &old_manifest);
    assert_eq!(
        fs::read(&manifest_path).expect("manifest unchanged"),
        old_bytes
    );
    assert_eq!(
        runtime.library().artifact(b, "json").expect("artifact b"),
        Some(br#"{"x":1}"#.to_vec())
    );
    assert_eq!(
        runtime.library().artifact(a, "text").expect("artifact a"),
        Some(b"hello".to_vec())
    );

    // Fixing the source lets the next poll succeed and clears last_error.
    temp.write("proj/assets/b.json", br#"{"x":2}"#);
    let report = runtime.poll().expect("poll after fix").expect("changes");
    assert_eq!(report.changed.modified, vec![b]);
    assert_eq!(report.changed.affected, vec![b]);
    assert_eq!(report.cooked, vec![b]);
    assert_eq!(report.reused, vec![a]);
    assert_eq!(report.reload.updated, vec![b]);
    assert_eq!(report.reload.artifacts_verified, 2);
    assert!(report.manifest_saved);
    assert_eq!(runtime.last_error(), None);
    assert_eq!(
        runtime.library().artifact(b, "json").expect("artifact b"),
        Some(br#"{"x":2}"#.to_vec())
    );
    let fixed_manifest = runtime.manifest().clone();
    let fixed_bytes = fs::read(&manifest_path).expect("manifest");

    // A missing source fails change detection and keeps everything intact.
    fs::remove_file(temp.join("proj/assets/a.txt")).expect("remove source");
    match runtime.poll() {
        Err(LiveError::Cook(CookError::MissingSource { guid, .. })) => assert_eq!(guid, a),
        other => panic!("expected missing source error, got {other:?}"),
    }
    assert!(runtime.last_error().is_some());
    assert_eq!(runtime.manifest(), &fixed_manifest);
    assert_eq!(
        fs::read(&manifest_path).expect("manifest unchanged"),
        fixed_bytes
    );
    assert_eq!(
        runtime.library().artifact(a, "text").expect("artifact a"),
        Some(b"hello".to_vec())
    );

    // Restoring the identical file clears last_error and reports no changes.
    temp.write("proj/assets/a.txt", b"hello");
    assert_eq!(runtime.poll().expect("poll after restore"), None);
    assert_eq!(runtime.last_error(), None);
}

#[test]
fn project_file_edits_add_and_remove_assets_and_invalid_edits_keep_state() {
    let temp = common::TempDir::new("live-project-edits");
    let a = common::guid(0x31);
    let b = common::guid(0x32);
    let c = common::guid(0x33);
    let d = common::guid(0x34);
    let first_config = config(vec![
        asset(0x31, "text", "a.txt"),
        asset(0x32, "text", "b.txt"),
    ]);
    let project = save_config(&temp, &first_config);
    temp.write("proj/assets/a.txt", b"alpha");
    temp.write("proj/assets/b.txt", b"bravo");
    let mut runtime = LiveProjectRuntime::new(&project, builtin_registry()).expect("runtime");
    let initial = runtime.poll().expect("poll").expect("initial");
    assert_eq!(initial.cooked, vec![a, b]);
    let manifest_path = temp.join("proj/cache/manifest.txt");

    // Unchanged config: reload_project reports false.
    assert!(!runtime.reload_project().expect("reload unchanged"));

    // Adding an asset to the project file is picked up by poll even without
    // an explicit reload_project call.
    let second_config = config(vec![
        asset(0x31, "text", "a.txt"),
        asset(0x32, "text", "b.txt"),
        asset(0x33, "text", "c.txt"),
    ]);
    save_config(&temp, &second_config);
    temp.write("proj/assets/c.txt", b"charlie");
    let report = runtime.poll().expect("poll with c").expect("changes for c");
    assert_eq!(report.changed.added, vec![c]);
    assert!(report.changed.modified.is_empty());
    assert!(report.changed.removed.is_empty());
    assert_eq!(report.changed.affected, vec![c]);
    assert_eq!(report.cooked, vec![c]);
    assert_eq!(report.reused, vec![a, b]);
    assert_eq!(report.reload.added, vec![c]);
    assert!(report.reload.updated.is_empty());
    assert!(report.reload.removed.is_empty());
    assert_eq!(report.reload.artifacts_verified, 3);
    assert_eq!(runtime.project(), &second_config);
    assert_eq!(
        runtime.library().artifact(c, "text").expect("artifact c"),
        Some(b"charlie".to_vec())
    );
    assert_eq!(
        CookManifest::load(&manifest_path).expect("manifest").len(),
        3
    );

    // Explicit reload_project picks up an added asset d (depending on c) and
    // the removal of b; the next poll reuses a and c, cooks d and drops b.
    let third_config = config(vec![
        asset(0x31, "text", "a.txt"),
        asset(0x33, "text", "c.txt"),
        asset(0x34, "text", "d.txt").with_dependency(c),
    ]);
    save_config(&temp, &third_config);
    temp.write("proj/assets/d.txt", b"delta");
    assert!(runtime.reload_project().expect("reload changed"));
    assert_eq!(runtime.project(), &third_config);
    assert!(runtime.manifest().contains_key(b), "reload must not cook");
    assert_eq!(runtime.manifest().len(), 3);
    let report = runtime
        .poll()
        .expect("poll with d")
        .expect("changes for d/b");
    assert_eq!(report.changed.added, vec![d]);
    assert!(report.changed.modified.is_empty());
    assert_eq!(report.changed.removed, vec![b]);
    assert_eq!(report.changed.affected, vec![b, d]);
    assert_eq!(report.cooked, vec![d]);
    assert_eq!(report.reused, vec![a, c]);
    assert_eq!(report.reload.added, vec![d]);
    assert!(report.reload.updated.is_empty());
    assert_eq!(report.reload.removed, vec![b]);
    assert_eq!(report.reload.artifacts_verified, 3);
    assert!(report.manifest_saved);
    assert!(!runtime.library().contains(b));
    assert!(runtime.library().contains(a));
    assert!(runtime.library().contains(c));
    assert!(runtime.library().contains(d));
    assert_eq!(
        runtime.library().artifact(d, "text").expect("artifact d"),
        Some(b"delta".to_vec())
    );
    let saved = CookManifest::load(&manifest_path).expect("manifest");
    assert_eq!(&saved, runtime.manifest());
    assert!(!saved.contains_key(b));

    // A corrupt project file is a project error that keeps the previous
    // configuration, library and manifest file.
    let saved_manifest_bytes = fs::read(&manifest_path).expect("manifest");
    temp.write_str("proj/project.trit", "garbage\n");
    match runtime.poll() {
        Err(LiveError::Project(_)) => {}
        other => panic!("expected project error, got {other:?}"),
    }
    assert!(runtime.last_error().is_some());
    assert_eq!(runtime.project(), &third_config);
    assert_eq!(runtime.manifest(), &saved);
    assert_eq!(
        fs::read(&manifest_path).expect("manifest unchanged"),
        saved_manifest_bytes
    );
    assert!(runtime.reload_project().is_err());
    assert_eq!(runtime.project(), &third_config);

    // Restoring the same project file reports no changes and clears last_error.
    save_config(&temp, &third_config);
    assert_eq!(runtime.poll().expect("poll after restore"), None);
    assert_eq!(runtime.last_error(), None);

    // A removed project file is also a project error that keeps the state.
    fs::remove_file(&project).expect("remove project file");
    assert!(matches!(runtime.poll(), Err(LiveError::Project(_))));
    assert_eq!(runtime.project(), &third_config);
    assert!(runtime.library().contains(d));
    save_config(&temp, &third_config);
    assert_eq!(runtime.poll().expect("poll after recreate"), None);
}

#[test]
fn manifest_file_deleted_or_corrupted_is_rewritten_on_next_change() {
    let temp = common::TempDir::new("live-manifest-file");
    let a = common::guid(0x41);
    let project = save_config(&temp, &config(vec![asset(0x41, "text", "a.txt")]));
    temp.write("proj/assets/a.txt", b"v1");
    let mut runtime = LiveProjectRuntime::new(&project, builtin_registry()).expect("runtime");
    let first = runtime.poll().expect("poll").expect("initial");
    assert_eq!(first.cooked, vec![a]);
    let manifest_path = temp.join("proj/cache/manifest.txt");
    assert!(manifest_path.is_file());

    // Deleting the manifest file does not trigger a cook on its own; the
    // in-memory library stays authoritative.
    fs::remove_file(&manifest_path).expect("delete manifest");
    assert_eq!(runtime.poll().expect("poll without manifest"), None);
    assert!(!manifest_path.exists());
    assert_eq!(
        runtime.library().artifact(a, "text").expect("artifact a"),
        Some(b"v1".to_vec())
    );

    // The next successful change recreates the manifest file.
    temp.write("proj/assets/a.txt", b"v2");
    let report = runtime.poll().expect("poll changed").expect("changes");
    assert_eq!(report.cooked, vec![a]);
    assert!(report.reused.is_empty());
    assert_eq!(report.reload.updated, vec![a]);
    assert!(report.manifest_saved);
    assert!(manifest_path.is_file());
    assert_eq!(
        CookManifest::load(&manifest_path).expect("manifest"),
        *runtime.manifest()
    );
    assert_eq!(
        runtime.library().artifact(a, "text").expect("artifact a"),
        Some(b"v2".to_vec())
    );

    // Corrupting the manifest file on disk is likewise ignored until the next
    // cook overwrites it with a fresh valid manifest.
    temp.write_str("proj/cache/manifest.txt", "garbage\n");
    assert_eq!(runtime.poll().expect("poll with corrupt manifest"), None);
    assert_eq!(
        fs::read_to_string(&manifest_path).expect("corrupt file kept"),
        "garbage\n"
    );
    temp.write("proj/assets/a.txt", b"v3");
    let report = runtime
        .poll()
        .expect("poll changed again")
        .expect("changes");
    assert_eq!(report.reload.updated, vec![a]);
    assert!(report.manifest_saved);
    assert_eq!(
        CookManifest::load(&manifest_path).expect("fresh manifest"),
        *runtime.manifest()
    );
    assert_eq!(
        runtime.library().artifact(a, "text").expect("artifact a"),
        Some(b"v3".to_vec())
    );

    // Constructing a new runtime from a corrupt manifest fails.
    temp.write_str("proj/cache/manifest.txt", "garbage\n");
    match LiveProjectRuntime::new(&project, builtin_registry()) {
        Err(LiveError::Cook(CookError::InvalidManifest { .. })) => {}
        other => panic!("expected invalid manifest error, got {other:?}"),
    }

    // Constructing from a valid manifest whose cached artifact is missing
    // fails with a library error.
    runtime
        .manifest()
        .save(&manifest_path)
        .expect("save manifest");
    let entry = runtime.manifest().get(a).expect("entry a");
    let hash = entry.artifacts[0].hash;
    let cache = CookCache::new(temp.join("proj/cache"));
    assert!(cache.remove(&hash).expect("remove artifact"));
    match LiveProjectRuntime::new(&project, builtin_registry()) {
        Err(LiveError::Library(AssetLibraryError::MissingArtifact { guid, .. })) => {
            assert_eq!(guid, a);
        }
        other => panic!("expected missing artifact error, got {other:?}"),
    }

    // Missing project file and malformed project file fail construction.
    assert!(matches!(
        LiveProjectRuntime::new(temp.join("missing.trit"), builtin_registry()),
        Err(LiveError::Project(_))
    ));
    temp.write_str("proj/bad.trit", "not a project\n");
    assert!(matches!(
        LiveProjectRuntime::new(temp.join("proj/bad.trit"), builtin_registry()),
        Err(LiveError::Project(_))
    ));
    // Display and Error source chain.
    let error = LiveError::Cook(CookError::InvalidHash {
        input: "x".to_string(),
    });
    assert!(error.to_string().starts_with("cook error:"));
    assert!(std::error::Error::source(&error).is_some());
}

#[test]
fn empty_project_and_cache_root_change_behaviour() {
    let temp = common::TempDir::new("live-empty-cache");
    let project = save_config(&temp, &config(Vec::new()));
    let mut runtime = LiveProjectRuntime::new(&project, builtin_registry()).expect("runtime");
    assert!(runtime.manifest().is_empty());
    assert!(runtime.library().is_empty());
    // No assets and no manifest: nothing to do, no manifest written.
    assert_eq!(runtime.poll().expect("empty poll"), None);
    assert!(!temp.join("proj/cache/manifest.txt").exists());

    // Adding the first asset to the project file is noticed by poll.
    let a = common::guid(0x51);
    let single = config(vec![asset(0x51, "text", "a.txt")]);
    save_config(&temp, &single);
    temp.write("proj/assets/a.txt", b"alpha");
    let report = runtime.poll().expect("poll").expect("first change");
    assert_eq!(report.cooked, vec![a]);
    assert_eq!(report.changed.added, vec![a]);
    assert_eq!(report.reload.added, vec![a]);
    assert_eq!(report.reload.artifacts_verified, 1);
    assert_eq!(report.reload.total_bytes, 5);
    assert!(temp.join("proj/cache/manifest.txt").is_file());
    assert_eq!(
        runtime.library().cache_root(),
        temp.join("proj/cache").as_path()
    );

    // Pointing the project at a different cache directory makes the next poll
    // rebuild the cache and library even though no source changed.
    let moved = ProjectConfig::new(
        "assets",
        "cache/manifest.txt",
        "cache2",
        vec![asset(0x51, "text", "a.txt")],
    )
    .expect("moved config");
    save_config(&temp, &moved);
    assert!(runtime.reload_project().expect("reload moved"));
    let report = runtime.poll().expect("poll moved").expect("cache rebuild");
    assert_eq!(report.changed, ChangeSet::default());
    assert_eq!(report.cooked, vec![a]);
    assert!(report.reused.is_empty());
    assert!(report.reload.added.is_empty());
    assert!(report.reload.updated.is_empty());
    assert!(report.reload.removed.is_empty());
    assert_eq!(report.reload.artifacts_verified, 1);
    assert_eq!(report.reload.total_bytes, 5);
    assert!(report.manifest_saved);
    assert_eq!(
        runtime.library().cache_root(),
        temp.join("proj/cache2").as_path()
    );
    assert_eq!(
        runtime.library().artifact(a, "text").expect("artifact a"),
        Some(b"alpha".to_vec())
    );
    assert_eq!(
        CookManifest::load(&temp.join("proj/cache/manifest.txt"))
            .expect("manifest")
            .len(),
        1
    );
    assert_eq!(runtime.poll().expect("poll after move"), None);
}

#[test]
fn runtime_library_is_cloneable_and_matches_live_library() {
    // The live runtime's library is a normal verified RuntimeAssetLibrary.
    let temp = common::TempDir::new("live-library");
    let a = common::guid(0x61);
    let project = save_config(&temp, &config(vec![asset(0x61, "text", "a.txt")]));
    temp.write("proj/assets/a.txt", b"library content");
    let mut runtime = LiveProjectRuntime::new(&project, builtin_registry()).expect("runtime");
    runtime.poll().expect("poll").expect("initial");
    let library: &RuntimeAssetLibrary = runtime.library();
    assert_eq!(library.len(), 1);
    assert!(library.contains(a));
    assert_eq!(
        library.artifact(a, "text").expect("artifact"),
        Some(b"library content".to_vec())
    );
    // The manifest on disk reloads into an equal verified library.
    let loaded =
        RuntimeAssetLibrary::load(runtime.paths().cache.clone(), &runtime.paths().manifest)
            .expect("reload library from disk");
    assert_eq!(loaded.manifest(), library.manifest());
}
