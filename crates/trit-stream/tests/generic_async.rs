//! Integration tests for the generic background scene loader: real scene files
//! written by `Scene::to_text`, a real host `Scene`, and real worker threads
//! from `trit-jobs`. Asynchronous waits use a deadline with `yield_now` plus
//! 1 ms sleeps only to yield while background work runs; no assertion depends
//! on a fixed sleep duration.

use std::fs;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use trit_scene::{
    ComponentValue, Entity, EntityId, Scene, SceneError, SceneLimits, SceneMapping, Transform,
};
use trit_stream::{
    AsyncLoadConfigError, AsyncLoadError, AsyncSceneConfig, GenericAsyncLoadFailure,
    GenericAsyncSceneLoader, GenericSceneLoadResult, SceneLoadId, MAX_ASYNC_IN_FLIGHT,
    MAX_ASYNC_SCENE_BYTES, MAX_ASYNC_WORKERS,
};

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

/// Temporary directory created with `pid + atomic counter`, removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        loop {
            let path = std::env::temp_dir().join(format!(
                "trit-stream-generic-async-{tag}-{}-{}",
                std::process::id(),
                NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
            ));
            match fs::create_dir(&path) {
                Ok(()) => return Self(path),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("create temp dir: {error}"),
            }
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    fn write_scene(&self, name: &str, scene: &Scene) -> PathBuf {
        let path = self.path(name);
        fs::write(&path, scene.to_text()).expect("write scene file");
        path
    }

    fn write_bytes(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.path(name);
        fs::write(&path, bytes).expect("write file");
        path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Upper bound for asynchronous waits; exceeding it fails with context.
const WAIT_LIMIT: Duration = Duration::from_secs(5);

/// A scene with `roots` trees; each root has one named child, transform and tag.
fn multi_root_scene(tag: &str, roots: usize) -> Scene {
    let mut scene = Scene::new();
    for r in 0..roots {
        let root = scene
            .spawn_named(&format!("{tag}-root-{r}"))
            .expect("spawn root");
        let child = scene
            .spawn_named(&format!("{tag}-child-{r}"))
            .expect("spawn child");
        scene.set_parent(child, Some(root)).expect("parent child");
        scene
            .set_transform(root, Transform::from_translation([r as i64 * 10, 0, 0]))
            .expect("root transform");
        scene
            .set_component(child, "tag", ComponentValue::Text(tag.to_owned()))
            .expect("child tag");
    }
    scene
}

/// A host with a pre-existing hierarchy, transform and component.
fn base_host() -> (Scene, EntityId, EntityId) {
    let mut host = Scene::new();
    let root = host.spawn_named("host-root").expect("host root");
    let child = host.spawn_named("host-child").expect("host child");
    host.set_parent(child, Some(root)).expect("host parent");
    host.set_transform(root, Transform::from_translation([7, 8, 9]))
        .expect("host transform");
    host.set_component(child, "marker", ComponentValue::Int(42))
        .expect("host marker");
    (host, root, child)
}

fn base_snapshot(host: &Scene, root: EntityId, child: EntityId) -> (Entity, Entity) {
    (
        host.entity(root).expect("host root").clone(),
        host.entity(child).expect("host child").clone(),
    )
}

fn assert_base_intact(host: &Scene, root: EntityId, child: EntityId, before: &(Entity, Entity)) {
    assert_eq!(host.entity(root), Some(&before.0));
    assert_eq!(host.entity(child), Some(&before.1));
    assert_eq!(host.parent(root), None);
    assert_eq!(host.parent(child), Some(root));
    assert_eq!(host.children(root), [child].as_slice());
}

fn host_names(host: &Scene) -> Vec<String> {
    let mut names: Vec<String> = host
        .iter_entities()
        .filter_map(|entity| entity.name().map(str::to_owned))
        .collect();
    names.sort();
    names
}

/// Polls without blocking until `done` holds, `yield_now` + 1 ms sleep between
/// attempts and a hard deadline that panics with context.
fn poll_until(
    loader: &mut GenericAsyncSceneLoader,
    host: &mut Scene,
    max_attach: usize,
    what: &str,
    mut done: impl FnMut(&GenericAsyncSceneLoader) -> bool,
) -> Vec<GenericSceneLoadResult> {
    let start = Instant::now();
    let mut results = Vec::new();
    loop {
        let report = loader.poll(host, max_attach);
        assert_eq!(
            report.pending,
            loader.pending_count(),
            "report.pending must equal pending_count after poll"
        );
        results.extend(report.completed);
        if done(loader) {
            return results;
        }
        assert!(
            start.elapsed() < WAIT_LIMIT,
            "timed out after {:?} waiting for {what}: pending={}, in_flight={}, ready={}, results={}",
            start.elapsed(),
            loader.pending_count(),
            loader.in_flight(),
            loader.ready_count(),
            results.len()
        );
        thread::yield_now();
        thread::sleep(Duration::from_millis(1));
    }
}

fn poll_until_idle(
    loader: &mut GenericAsyncSceneLoader,
    host: &mut Scene,
    max_attach: usize,
) -> Vec<GenericSceneLoadResult> {
    assert!(
        max_attach > 0,
        "poll_until_idle needs a nonzero attach budget"
    );
    poll_until(loader, host, max_attach, "all loads to finish", |loader| {
        loader.pending_count() == 0
    })
}

fn wait_until_ready(
    loader: &mut GenericAsyncSceneLoader,
    host: &mut Scene,
    expected_ready: usize,
) -> Vec<GenericSceneLoadResult> {
    poll_until(
        loader,
        host,
        0,
        &format!("{expected_ready} ready scenes"),
        |loader| loader.ready_count() == expected_ready,
    )
}

fn assert_ids_once(results: &[GenericSceneLoadResult], expected_sorted: &[u64]) {
    let mut ids: Vec<u64> = results.iter().map(|result| result.id.get()).collect();
    assert_eq!(
        ids.len(),
        expected_sorted.len(),
        "unexpected result count: ids={ids:?}, expected={expected_sorted:?}"
    );
    ids.sort_unstable();
    assert_eq!(
        ids, expected_sorted,
        "every request must be reported exactly once"
    );
}

fn result_by_id(results: &[GenericSceneLoadResult], id: u64) -> &GenericSceneLoadResult {
    let mut found = results.iter().filter(|result| result.id.get() == id);
    let first = found
        .next()
        .unwrap_or_else(|| panic!("missing result for scene load id {id}"));
    assert!(
        found.next().is_none(),
        "duplicate result for scene load id {id}"
    );
    first
}

fn attached_mapping(result: &GenericSceneLoadResult) -> SceneMapping {
    match &result.outcome {
        Ok(mapping) => mapping.clone(),
        Err(error) => panic!("expected scene {} to attach, got error: {error}", result.id),
    }
}

#[test]
fn config_validation_and_accessors_reuse_async_config_types() {
    let default = AsyncSceneConfig::default();
    assert_eq!(default.workers, 2);
    assert_eq!(default.max_in_flight, 8);
    assert_eq!(default.max_scene_bytes, 16 * 1024 * 1024);
    assert_eq!(MAX_ASYNC_WORKERS, 256);
    assert_eq!(MAX_ASYNC_IN_FLIGHT, 1024);
    assert_eq!(MAX_ASYNC_SCENE_BYTES, 256 * 1024 * 1024);

    let raw = |workers, max_in_flight, max_scene_bytes| AsyncSceneConfig {
        workers,
        max_in_flight,
        max_scene_bytes,
    };
    assert!(matches!(
        GenericAsyncSceneLoader::new(raw(0, 1, 1)),
        Err(AsyncLoadConfigError::ZeroWorkers)
    ));
    assert!(matches!(
        GenericAsyncSceneLoader::new(raw(MAX_ASYNC_WORKERS + 1, 1, 1)),
        Err(AsyncLoadConfigError::TooManyWorkers { max }) if max == MAX_ASYNC_WORKERS
    ));
    assert!(matches!(
        GenericAsyncSceneLoader::new(raw(1, 0, 1)),
        Err(AsyncLoadConfigError::ZeroMaxInFlight)
    ));
    assert!(matches!(
        GenericAsyncSceneLoader::new(raw(1, MAX_ASYNC_IN_FLIGHT + 1, 1)),
        Err(AsyncLoadConfigError::MaxInFlightTooLarge { limit, max })
            if limit == MAX_ASYNC_IN_FLIGHT + 1 && max == MAX_ASYNC_IN_FLIGHT
    ));
    assert!(matches!(
        GenericAsyncSceneLoader::new(raw(1, 1, 0)),
        Err(AsyncLoadConfigError::ZeroMaxSceneBytes)
    ));
    assert!(matches!(
        GenericAsyncSceneLoader::new(raw(1, 1, MAX_ASYNC_SCENE_BYTES + 1)),
        Err(AsyncLoadConfigError::MaxSceneBytesTooLarge { limit, max })
            if limit == MAX_ASYNC_SCENE_BYTES + 1 && max == MAX_ASYNC_SCENE_BYTES
    ));

    let config = AsyncSceneConfig {
        workers: 2,
        max_in_flight: 4,
        max_scene_bytes: 2048,
    };
    let loader = GenericAsyncSceneLoader::new(config).expect("valid loader");
    assert_eq!(loader.config(), config);
    assert_eq!(loader.worker_count(), 2);
    assert_eq!(loader.pending_count(), 0);
    assert_eq!(loader.in_flight(), 0);
    assert_eq!(loader.ready_count(), 0);
}

#[test]
fn success_attaches_multi_root_scenes_on_poll_without_touching_base_host() {
    let dir = TempDir::new("success");
    let scene_a = multi_root_scene("a", 2);
    let scene_b = multi_root_scene("b", 1);
    let path_a = dir.write_scene("a.trit", &scene_a);
    let path_b = dir.write_scene("b.trit", &scene_b);
    let (mut host, base_root, base_child) = base_host();
    let before = base_snapshot(&host, base_root, base_child);
    let base_len = host.len();

    let mut loader = GenericAsyncSceneLoader::new(AsyncSceneConfig {
        workers: 2,
        max_in_flight: 4,
        max_scene_bytes: 1 << 20,
    })
    .expect("loader");
    let first = loader.request(&path_a).expect("request a");
    let second = loader.request(path_b.clone()).expect("request b");
    assert_eq!(first, SceneLoadId(1));
    assert_eq!(second, SceneLoadId(2));
    assert_eq!(loader.pending_count(), 2);
    assert_eq!(loader.in_flight(), 2);
    assert_eq!(host.len(), base_len);

    // Let workers finish with max_attach = 0: scenes are harvested, not attached.
    let early = wait_until_ready(&mut loader, &mut host, 2);
    assert!(early.is_empty());
    assert_eq!(loader.pending_count(), 2);
    assert_eq!(loader.in_flight(), 0);
    assert_eq!(loader.ready_count(), 2);
    assert_eq!(host.len(), base_len);
    assert_base_intact(&host, base_root, base_child, &before);

    let results = poll_until_idle(&mut loader, &mut host, 4);
    assert_ids_once(&results, &[1, 2]);
    assert_eq!(results[0].path, path_a);
    assert_eq!(results[1].path, path_b);
    let mapping_a = attached_mapping(&results[0]);
    let mapping_b = attached_mapping(&results[1]);
    assert_eq!(mapping_a.len(), 4);
    assert_eq!(mapping_a.roots.len(), 2);
    assert_eq!(mapping_b.len(), 2);
    assert_eq!(mapping_b.roots.len(), 1);
    for (mapping, source) in [(&mapping_a, &scene_a), (&mapping_b, &scene_b)] {
        for entity in source.iter_entities() {
            let host_id = mapping.entity(entity.id()).expect("mapped");
            let host_entity = host.entity(host_id).expect("host entity");
            assert_eq!(host_entity.name(), entity.name());
            assert_eq!(host_entity.components(), entity.components());
            assert_eq!(host.parent(host_id).is_some(), entity.parent().is_some());
        }
        for &root in &mapping.roots {
            assert!(host.contains(root));
            assert_eq!(host.parent(root), None);
        }
    }
    assert_eq!(host.len(), base_len + 6);
    assert_base_intact(&host, base_root, base_child, &before);
    assert_eq!(
        host_names(&host),
        [
            "a-child-0",
            "a-child-1",
            "a-root-0",
            "a-root-1",
            "b-child-0",
            "b-root-0",
            "host-child",
            "host-root"
        ]
    );
    assert_eq!(loader.pending_count(), 0);
    assert_eq!(loader.in_flight(), 0);
    assert_eq!(loader.ready_count(), 0);

    let report = loader.poll(&mut host, 8);
    assert!(report.completed.is_empty());
    assert_eq!(report.pending, 0);
    assert_eq!(host.len(), base_len + 6);
}

#[test]
fn max_attach_buffers_ready_scenes_and_attaches_in_submission_order() {
    let dir = TempDir::new("max-attach");
    let scenes: Vec<PathBuf> = (1..=3)
        .map(|n| {
            dir.write_scene(
                &format!("s{n}.trit"),
                &multi_root_scene(&format!("s{n}"), 1),
            )
        })
        .collect();
    let mut host = Scene::new();
    let mut loader = GenericAsyncSceneLoader::new(AsyncSceneConfig {
        workers: 2,
        max_in_flight: 4,
        max_scene_bytes: 1 << 20,
    })
    .expect("loader");
    for path in &scenes {
        loader.request(path.clone()).expect("request");
    }
    assert_eq!(loader.pending_count(), 3);

    let early = wait_until_ready(&mut loader, &mut host, 3);
    assert!(early.is_empty());
    assert_eq!(loader.pending_count(), 3);
    assert_eq!(loader.ready_count(), 3);
    assert_eq!(loader.in_flight(), 0);
    assert_eq!(host.len(), 0);

    let mut all = Vec::new();
    for (step, expected_remaining) in [2usize, 1, 0].into_iter().enumerate() {
        let mut report = loader.poll(&mut host, 1);
        assert_eq!(report.pending, expected_remaining);
        assert_eq!(report.pending, loader.pending_count());
        assert_eq!(
            report.completed.len(),
            1,
            "one ready scene attaches per poll"
        );
        let expected_id = step as u64 + 1;
        assert_eq!(report.completed[0].id, SceneLoadId(expected_id));
        assert_eq!(report.completed[0].path, scenes[step]);
        let mapping = attached_mapping(&report.completed[0]);
        assert_eq!(mapping.roots.len(), 1);
        assert!(host.contains(mapping.roots[0]));
        let expected_name = format!("s{expected_id}-root-0");
        assert_eq!(host.name(mapping.roots[0]), Some(expected_name.as_str()));
        all.append(&mut report.completed);
    }
    assert_ids_once(&all, &[1, 2, 3]);
    assert_eq!(host.len(), 6);
    assert_eq!(loader.pending_count(), 0);
    assert_eq!(loader.ready_count(), 0);
    let report = loader.poll(&mut host, 1);
    assert!(report.completed.is_empty());
    assert_eq!(report.pending, 0);
    assert_eq!(host.len(), 6);
}

#[test]
fn failures_are_typed_isolated_and_never_touch_the_host() {
    const LIMIT: u64 = 4096;
    let dir = TempDir::new("failures");
    let missing = dir.path("missing.trit");
    let folder = dir.path("folder.trit");
    fs::create_dir(&folder).expect("create directory");
    let invalid = dir.write_bytes("invalid.trit", &[0xff, 0xfe, 0xfd]);
    let empty = dir.write_bytes("empty.trit", b"");
    let bad_text = "not a scene file\n";
    let bad = dir.write_bytes("bad.trit", bad_text.as_bytes());
    let big = dir.write_bytes("big.trit", &vec![b'#'; (LIMIT + 1) as usize]);
    let good_one = dir.write_scene("good1.trit", &multi_root_scene("good1", 2));
    let good_two = dir.write_scene("good2.trit", &multi_root_scene("good2", 1));

    let (mut host, base_root, base_child) = base_host();
    let before = base_snapshot(&host, base_root, base_child);
    let base_len = host.len();
    let mut loader = GenericAsyncSceneLoader::new(AsyncSceneConfig {
        workers: 2,
        max_in_flight: 8,
        max_scene_bytes: LIMIT,
    })
    .expect("loader");

    let paths = [
        &missing, &folder, &invalid, &empty, &bad, &big, &good_one, &good_two,
    ];
    for (index, path) in paths.iter().enumerate() {
        let id = loader
            .request((*path).clone())
            .expect("I/O and parse failures are reported asynchronously");
        assert_eq!(id.get(), index as u64 + 1);
    }
    assert_eq!(loader.pending_count(), 8);
    assert_eq!(
        loader.request(&good_one),
        Err(AsyncLoadError::QueueFull { limit: 8 })
    );
    assert_eq!(host.len(), base_len);

    // Wait until every failure is reported and both good scenes are buffered.
    let early = poll_until(
        &mut loader,
        &mut host,
        0,
        "failures reported and both good scenes ready",
        |loader| loader.ready_count() == 2 && loader.pending_count() == 2,
    );
    assert_ids_once(&early, &[1, 2, 3, 4, 5, 6]);
    assert_eq!(host.len(), base_len);
    assert_base_intact(&host, base_root, base_child, &before);

    let r1 = result_by_id(&early, 1);
    assert_eq!(r1.path, missing);
    match &r1.outcome {
        Err(GenericAsyncLoadFailure::Io(message)) => {
            assert!(
                message.contains("missing.trit"),
                "message names the path: {message}"
            );
        }
        other => panic!("missing file: expected Io, got {other:?}"),
    }

    let r2 = result_by_id(&early, 2);
    assert_eq!(r2.path, folder);
    match &r2.outcome {
        Err(GenericAsyncLoadFailure::Io(message)) => {
            assert!(
                message.to_lowercase().contains("directory"),
                "message explains the directory: {message}"
            );
        }
        other => panic!("directory: expected Io, got {other:?}"),
    }

    let r3 = result_by_id(&early, 3);
    assert_eq!(r3.path, invalid);
    match &r3.outcome {
        Err(GenericAsyncLoadFailure::InvalidUtf8 {
            valid_up_to,
            error_len,
        }) => {
            assert_eq!(*valid_up_to, 0);
            assert_eq!(*error_len, Some(1));
        }
        other => panic!("invalid utf8: expected InvalidUtf8, got {other:?}"),
    }

    let r4 = result_by_id(&early, 4);
    assert_eq!(r4.path, empty);
    match &r4.outcome {
        Err(GenericAsyncLoadFailure::Scene(SceneError::Parse { line, .. })) => {
            assert_eq!(*line, 1);
        }
        other => panic!("empty file: expected Scene parse error, got {other:?}"),
    }

    let r5 = result_by_id(&early, 5);
    assert_eq!(r5.path, bad);
    let direct_bad = Scene::from_text(bad_text).expect_err("bad scene text fails");
    match (&r5.outcome, &direct_bad) {
        (
            Err(GenericAsyncLoadFailure::Scene(SceneError::Parse { line, message })),
            SceneError::Parse {
                line: expected_line,
                message: expected_message,
            },
        ) => {
            assert_eq!(line, expected_line);
            assert_eq!(message, expected_message);
        }
        other => panic!("bad scene: expected preserved Scene parse error, got {other:?}"),
    }

    let r6 = result_by_id(&early, 6);
    assert_eq!(r6.path, big);
    match &r6.outcome {
        Err(GenericAsyncLoadFailure::TooLarge { bytes, limit }) => {
            assert_eq!(*bytes, LIMIT + 1);
            assert_eq!(*limit, LIMIT);
        }
        other => panic!("big file: expected TooLarge, got {other:?}"),
    }

    // Failures consumed neither the attach budget nor the good requests: the
    // two buffered scenes attach one per poll in ascending id order.
    let report = loader.poll(&mut host, 1);
    assert_eq!(report.pending, 1);
    assert_eq!(report.pending, loader.pending_count());
    assert_eq!(report.completed.len(), 1);
    assert_eq!(report.completed[0].id, SceneLoadId(7));
    assert_eq!(report.completed[0].path, good_one);
    let mapping_one = attached_mapping(&report.completed[0]);
    assert_eq!(mapping_one.len(), 4);
    assert_eq!(mapping_one.roots.len(), 2);

    let report = loader.poll(&mut host, 1);
    assert_eq!(report.pending, 0);
    assert_eq!(report.completed.len(), 1);
    assert_eq!(report.completed[0].id, SceneLoadId(8));
    assert_eq!(report.completed[0].path, good_two);
    let mapping_two = attached_mapping(&report.completed[0]);
    assert_eq!(mapping_two.len(), 2);
    assert_eq!(mapping_two.roots.len(), 1);

    assert_eq!(host.len(), base_len + 6);
    assert_base_intact(&host, base_root, base_child, &before);
    assert_eq!(loader.pending_count(), 0);
    assert_eq!(loader.ready_count(), 0);

    // The loader stays usable after failures, with ids continuing upward.
    let good_three = dir.write_scene("good3.trit", &multi_root_scene("good3", 1));
    let next = loader.request(&good_three).expect("request after failures");
    assert_eq!(next.get(), 9);
    let results = poll_until_idle(&mut loader, &mut host, 4);
    assert_ids_once(&results, &[9]);
    let mapping_three = attached_mapping(&results[0]);
    assert_eq!(mapping_three.roots.len(), 1);
    assert!(host.contains(mapping_three.roots[0]));
    assert_eq!(host.len(), base_len + 8);
    assert!(!loader.cancel(next));
    assert_eq!(loader.pending_count(), 0);
}

#[test]
fn cancel_pending_and_ready_requests_reports_cancelled_once_and_frees_slots() {
    let dir = TempDir::new("cancel");
    let scene_a = dir.write_scene("a.trit", &multi_root_scene("a", 1));
    let scene_b = dir.write_scene("b.trit", &multi_root_scene("b", 1));
    let scene_c = dir.write_scene("c.trit", &multi_root_scene("c", 1));

    let (mut host, base_root, base_child) = base_host();
    let before = base_snapshot(&host, base_root, base_child);
    let base_len = host.len();
    let mut loader = GenericAsyncSceneLoader::new(AsyncSceneConfig {
        workers: 1,
        max_in_flight: 3,
        max_scene_bytes: 1 << 20,
    })
    .expect("loader");

    // Case 1: cancel a pending request before its result is reported.
    let a = loader.request(&scene_a).expect("a");
    let b = loader.request(&scene_b).expect("b");
    assert_eq!((a.get(), b.get()), (1, 2));
    assert_eq!(loader.pending_count(), 2);
    assert!(loader.cancel(a), "pending request is cancelable");
    assert_eq!(
        loader.pending_count(),
        1,
        "cancel releases its in-flight slot"
    );
    assert!(!loader.cancel(a), "cancelling twice returns false");
    let c = loader.request(&scene_c).expect("c after cancel");
    assert_eq!(c.get(), 3);
    assert_eq!(loader.pending_count(), 2);

    // Harvest both remaining requests with max_attach = 0: the cancellation
    // notice for "a" is delivered while "b" and "c" become ready.
    let early = poll_until(
        &mut loader,
        &mut host,
        0,
        "b and c ready and a cancelled",
        |loader| loader.ready_count() == 2 && loader.pending_count() == 2,
    );
    assert_ids_once(&early, &[1]);
    assert_eq!(early[0].path, scene_a);
    assert!(matches!(
        &early[0].outcome,
        Err(GenericAsyncLoadFailure::Cancelled)
    ));
    assert_eq!(host.len(), base_len);

    // Case 2: a finished scene buffered ready for a later attach is cancelable;
    // its parsed scene is discarded and never attached.
    assert!(loader.cancel(c), "buffered ready scene is cancelable");
    assert_eq!(loader.pending_count(), 1);
    assert_eq!(loader.ready_count(), 1);
    assert!(!loader.cancel(c));

    let results = poll_until_idle(&mut loader, &mut host, 4);
    assert_ids_once(&results, &[2, 3]);
    let rb = result_by_id(&results, 2);
    assert_eq!(rb.path, scene_b);
    let mapping_b = attached_mapping(rb);
    assert_eq!(mapping_b.roots.len(), 1);
    assert!(host.contains(mapping_b.roots[0]));
    assert_eq!(host.name(mapping_b.roots[0]), Some("b-root-0"));
    let rc = result_by_id(&results, 3);
    assert_eq!(rc.path, scene_c);
    assert!(matches!(
        &rc.outcome,
        Err(GenericAsyncLoadFailure::Cancelled)
    ));
    assert_eq!(host.len(), base_len + 2);
    assert_base_intact(&host, base_root, base_child, &before);
    assert!(host_names(&host).iter().all(|name| !name.starts_with("c-")));
    assert!(!loader.cancel(b), "reported completion cannot be cancelled");
    assert!(!loader.cancel(c));
    assert!(!loader.cancel(SceneLoadId(999)));
    let report = loader.poll(&mut host, 4);
    assert!(report.completed.is_empty());
    assert_eq!(report.pending, 0);
    assert_eq!(host.len(), base_len + 2);
}

#[test]
fn queue_full_rejects_without_consuming_ids_and_slots_recover_after_poll_or_cancel() {
    let dir = TempDir::new("queue-full");
    let scenes: Vec<PathBuf> = (1..=5)
        .map(|n| {
            dir.write_scene(
                &format!("s{n}.trit"),
                &multi_root_scene(&format!("s{n}"), 1),
            )
        })
        .collect();
    let mut host = Scene::new();
    let mut loader = GenericAsyncSceneLoader::new(AsyncSceneConfig {
        workers: 2,
        max_in_flight: 2,
        max_scene_bytes: 1 << 20,
    })
    .expect("loader");

    let one = loader.request(&scenes[0]).expect("first");
    let two = loader.request(&scenes[1]).expect("second");
    assert_eq!((one.get(), two.get()), (1, 2));
    assert_eq!(loader.pending_count(), 2);
    // In-flight and completed-but-unpolled requests both count towards the limit.
    assert_eq!(
        loader.request(&scenes[2]),
        Err(AsyncLoadError::QueueFull { limit: 2 })
    );
    assert_eq!(loader.pending_count(), 2);

    let results = poll_until_idle(&mut loader, &mut host, 2);
    assert_ids_once(&results, &[1, 2]);
    assert_eq!(host.len(), 4);
    assert_eq!(loader.pending_count(), 0);

    let three = loader.request(&scenes[2]).expect("third");
    let four = loader.request(&scenes[3]).expect("fourth");
    assert_eq!((three.get(), four.get()), (3, 4));
    assert_eq!(
        loader.request(&scenes[4]),
        Err(AsyncLoadError::QueueFull { limit: 2 })
    );

    // Cancelling frees a slot immediately, before any poll reports it.
    assert!(loader.cancel(three));
    assert_eq!(loader.pending_count(), 1);
    let five = loader.request(&scenes[4]).expect("slot freed by cancel");
    assert_eq!(five.get(), 5);
    assert_eq!(loader.pending_count(), 2);
    assert_eq!(
        loader.request(&scenes[0]),
        Err(AsyncLoadError::QueueFull { limit: 2 })
    );

    let results = poll_until_idle(&mut loader, &mut host, 2);
    assert_ids_once(&results, &[3, 4, 5]);
    let r3 = result_by_id(&results, 3);
    assert_eq!(r3.path, scenes[2]);
    assert!(matches!(
        &r3.outcome,
        Err(GenericAsyncLoadFailure::Cancelled)
    ));
    let r4 = result_by_id(&results, 4);
    assert_eq!(r4.path, scenes[3]);
    attached_mapping(r4);
    let r5 = result_by_id(&results, 5);
    assert_eq!(r5.path, scenes[4]);
    attached_mapping(r5);
    assert_eq!(host.len(), 8, "four attached scenes, cancelled one absent");
    assert_eq!(loader.pending_count(), 0);
}

#[test]
fn parallel_requests_all_complete_in_submission_order_deterministically() {
    let dir = TempDir::new("parallel");
    let scenes: Vec<PathBuf> = (1..=8)
        .map(|n| {
            dir.write_scene(
                &format!("p{n}.trit"),
                &multi_root_scene(&format!("p{n}"), 1),
            )
        })
        .collect();
    let mut host = Scene::new();
    let mut loader = GenericAsyncSceneLoader::new(AsyncSceneConfig {
        workers: 4,
        max_in_flight: 8,
        max_scene_bytes: 1 << 20,
    })
    .expect("loader");
    assert_eq!(loader.worker_count(), 4);
    for path in &scenes {
        loader.request(path.clone()).expect("request");
    }
    assert_eq!(loader.pending_count(), 8);
    assert_eq!(loader.in_flight(), 8);

    // All eight jobs finish out of order on four workers; harvest without
    // attaching first so the attach order is fully determined.
    let early = wait_until_ready(&mut loader, &mut host, 8);
    assert!(early.is_empty());
    assert_eq!(loader.pending_count(), 8);
    assert_eq!(loader.in_flight(), 0);
    assert_eq!(loader.ready_count(), 8);
    assert_eq!(host.len(), 0);

    // Attach in batches of three from the ready set: ascending id order.
    let batches: [(Vec<u64>, usize); 3] = [(vec![1, 2, 3], 5), (vec![4, 5, 6], 2), (vec![7, 8], 0)];
    let mut all = Vec::new();
    for (expected_ids, expected_remaining) in batches {
        let mut report = loader.poll(&mut host, 3);
        assert_eq!(report.pending, expected_remaining);
        assert_eq!(report.pending, loader.pending_count());
        let ids: Vec<u64> = report.completed.iter().map(|r| r.id.get()).collect();
        assert_eq!(ids, expected_ids, "ready scenes attach in submission order");
        all.append(&mut report.completed);
    }
    assert_ids_once(&all, &[1, 2, 3, 4, 5, 6, 7, 8]);
    assert_eq!(host.len(), 16);
    for (index, result) in all.iter().enumerate() {
        let mapping = attached_mapping(result);
        let expected = format!("p{}-root-0", index + 1);
        assert_eq!(host.name(mapping.roots[0]), Some(expected.as_str()));
    }
    assert_eq!(loader.pending_count(), 0);
    assert_eq!(loader.ready_count(), 0);

    let report = loader.poll(&mut host, 3);
    assert!(report.completed.is_empty());
    assert_eq!(report.pending, 0);
}

#[test]
fn drop_joins_workers_discards_buffered_scenes_and_leaves_host_untouched() {
    let dir = TempDir::new("drop");
    let paths: Vec<PathBuf> = (1..=4)
        .map(|n| {
            dir.write_scene(
                &format!("d{n}.trit"),
                &multi_root_scene(&format!("d{n}"), 1),
            )
        })
        .collect();
    let (mut host, base_root, base_child) = base_host();
    let before = base_snapshot(&host, base_root, base_child);
    let base_len = host.len();

    let mut loader = GenericAsyncSceneLoader::new(AsyncSceneConfig {
        workers: 2,
        max_in_flight: 4,
        max_scene_bytes: 1 << 20,
    })
    .expect("loader");
    for path in &paths {
        loader.request(path).expect("request");
    }
    // Buffer at least one parsed scene before dropping.
    poll_until(
        &mut loader,
        &mut host,
        0,
        "at least one ready scene",
        |loader| loader.ready_count() >= 1,
    );

    let start = Instant::now();
    drop(loader);
    assert!(
        start.elapsed() < WAIT_LIMIT,
        "drop must join workers promptly, took {:?}",
        start.elapsed()
    );
    assert_eq!(host.len(), base_len);
    assert_base_intact(&host, base_root, base_child, &before);
}

#[test]
fn compose_failure_is_isolated_reported_and_consumes_no_attach_budget() {
    let dir = TempDir::new("compose-fail");
    let big_path = dir.write_scene("big.trit", &multi_root_scene("big", 2));
    let small_path = dir.write_scene("small.trit", &multi_root_scene("small", 1));
    let limits = SceneLimits {
        max_entities: 3,
        ..SceneLimits::default()
    };
    let mut host = Scene::with_limits(limits);
    let base = host.spawn_named("host-root").expect("base");
    let mut loader = GenericAsyncSceneLoader::new(AsyncSceneConfig {
        workers: 2,
        max_in_flight: 4,
        max_scene_bytes: 1 << 20,
    })
    .expect("loader");
    let big = loader.request(&big_path).expect("big");
    let small = loader.request(&small_path).expect("small");
    assert_eq!((big.get(), small.get()), (1, 2));

    let early = wait_until_ready(&mut loader, &mut host, 2);
    assert!(early.is_empty());
    assert_eq!(loader.ready_count(), 2);
    assert_eq!(host.len(), 1);

    // max_attach = 1: id 1 fails to compose (host cap 3, needs 5), consumes no
    // attach budget, and id 2 attaches in the same poll.
    let report = loader.poll(&mut host, 1);
    assert_eq!(report.pending, 0);
    assert_eq!(report.completed.len(), 2);
    assert_eq!(report.completed[0].id, SceneLoadId(1));
    assert_eq!(report.completed[0].path, big_path);
    match &report.completed[0].outcome {
        Err(GenericAsyncLoadFailure::Compose(SceneError::LimitExceeded { what, limit })) => {
            assert_eq!(*what, "entities");
            assert_eq!(*limit, 3);
        }
        other => panic!("big: expected Compose error, got {other:?}"),
    }
    assert_eq!(report.completed[1].id, SceneLoadId(2));
    assert_eq!(report.completed[1].path, small_path);
    let mapping = attached_mapping(&report.completed[1]);
    assert_eq!(mapping.roots.len(), 1);
    assert!(host.contains(base));
    assert_eq!(host.len(), 3);
    assert_eq!(host.name(mapping.roots[0]), Some("small-root-0"));
    assert!(host_names(&host)
        .iter()
        .all(|name| !name.starts_with("big")));
    assert_eq!(loader.pending_count(), 0);

    let report = loader.poll(&mut host, 4);
    assert!(report.completed.is_empty());
    assert_eq!(report.pending, 0);
    assert_eq!(host.len(), 3);
}

#[test]
fn scene_size_limit_accepts_exact_limit_and_rejects_one_byte_over() {
    let dir = TempDir::new("size-limit");
    let scene = multi_root_scene("s", 2);
    let path = dir.write_scene("s.trit", &scene);
    let len = fs::metadata(&path).expect("metadata").len();
    assert!(len > 0);

    let mut host_exact = Scene::new();
    let mut exact_loader = GenericAsyncSceneLoader::new(AsyncSceneConfig {
        workers: 1,
        max_in_flight: 2,
        max_scene_bytes: len,
    })
    .expect("loader");
    let exact_id = exact_loader.request(&path).expect("request exact");
    assert_eq!(exact_id.get(), 1);
    let results = poll_until_idle(&mut exact_loader, &mut host_exact, 2);
    assert_ids_once(&results, &[1]);
    let mapping = attached_mapping(&results[0]);
    assert_eq!(mapping.roots.len(), 2);
    assert_eq!(host_exact.len(), 4);

    let mut host_over = Scene::new();
    let mut over_loader = GenericAsyncSceneLoader::new(AsyncSceneConfig {
        workers: 1,
        max_in_flight: 2,
        max_scene_bytes: len - 1,
    })
    .expect("loader");
    let over_id = over_loader.request(&path).expect("request over");
    assert_eq!(over_id.get(), 1);
    let results = poll_until_idle(&mut over_loader, &mut host_over, 2);
    assert_ids_once(&results, &[1]);
    match &results[0].outcome {
        Err(GenericAsyncLoadFailure::TooLarge { bytes, limit }) => {
            assert_eq!(*bytes, len);
            assert_eq!(*limit, len - 1);
        }
        other => panic!("over: expected TooLarge, got {other:?}"),
    }
    assert_eq!(host_over.len(), 0);
}
