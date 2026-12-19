//! Integration tests for the background scene loader: real scene files written
//! by `World::save_scene`, a real `Runtime`, and real worker threads from
//! `trit-jobs`. Asynchronous waits use a deadline with `yield_now` plus 1 ms
//! sleeps only to yield while background work runs; no assertion depends on a
//! fixed sleep duration.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use trit_kernel::prelude::*;
use trit_runtime::{Runtime, SceneError, SceneId};
use trit_stream::{
    AsyncLoadConfigError, AsyncLoadError, AsyncLoadFailure, AsyncSceneConfig, AsyncSceneLoader,
    SceneLoadId, SceneLoadResult, MAX_ASYNC_IN_FLIGHT, MAX_ASYNC_SCENE_BYTES, MAX_ASYNC_WORKERS,
};
use trit_world::{Aabb, World};

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

/// Temporary directory created with `pid + atomic counter`, removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        loop {
            let path = std::env::temp_dir().join(format!(
                "trit-stream-async-{tag}-{}-{}",
                std::process::id(),
                NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
            ));
            match fs::create_dir(&path) {
                Ok(()) => return Self(path),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("create temp dir: {error}"),
            }
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    fn write(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.path(name);
        fs::write(&path, bytes).expect("write temp file");
        path
    }

    fn save_scene(&self, name: &str, bodies: usize) -> PathBuf {
        let path = self.path(name);
        world_with(bodies).save_scene(&path).expect("save scene");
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

fn cube(center: [i64; 3], half: i64) -> Aabb {
    Aabb::new(
        [center[0] - half, center[1] - half, center[2] - half],
        [center[0] + half, center[1] + half, center[2] + half],
    )
}

fn world_with(bodies: usize) -> World {
    let mut world = World::new(2_000);
    for i in 0..bodies {
        world.spawn(1, cube([i as i64 * 400, 0, 0], 100), [0, 0, 0], 1);
    }
    world
}

fn runtime() -> Runtime {
    let mut frames = FrameGraph::new();
    let root = frames
        .add_root("Universe", FrameKind::Universe)
        .expect("root");
    let world = frames
        .add_child(
            root,
            "World",
            FrameKind::Planet,
            FrameTransform::from_translation(Vec3Mm::ZERO),
        )
        .expect("world");
    Runtime::new(frames, WorldPos::new(world, Vec3Mm::ZERO), 0.022, 89.0)
}

/// Returns a valid scene text of exactly `target_len` bytes: a real scene
/// followed by one `#` comment line.
fn padded_scene(bodies: usize, target_len: usize) -> Vec<u8> {
    let mut bytes = world_with(bodies).to_scene_text().into_bytes();
    let remaining = target_len
        .checked_sub(bytes.len())
        .expect("target length must exceed the base scene");
    assert!(remaining >= 2, "padding needs room for a comment line");
    bytes.push(b'#');
    bytes.extend(std::iter::repeat_n(b'x', remaining - 2));
    bytes.push(b'\n');
    assert_eq!(bytes.len(), target_len);
    bytes
}

/// Polls without blocking until `done` holds, `yield_now` + 1 ms sleep between
/// attempts and a hard deadline that panics with context.
fn poll_until(
    loader: &mut AsyncSceneLoader,
    runtime: &mut Runtime,
    max_attach: usize,
    what: &str,
    mut done: impl FnMut(&AsyncSceneLoader) -> bool,
) -> Vec<SceneLoadResult> {
    let start = Instant::now();
    let mut results = Vec::new();
    loop {
        let report = loader.poll(runtime, max_attach);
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
            "timed out after {:?} waiting for {what}: pending={}, ready={}, results={}",
            start.elapsed(),
            loader.pending_count(),
            loader.ready_count(),
            results.len()
        );
        thread::yield_now();
        thread::sleep(Duration::from_millis(1));
    }
}

fn poll_until_idle(
    loader: &mut AsyncSceneLoader,
    runtime: &mut Runtime,
    max_attach: usize,
) -> Vec<SceneLoadResult> {
    assert!(
        max_attach > 0,
        "poll_until_idle needs a nonzero attach budget"
    );
    poll_until(
        loader,
        runtime,
        max_attach,
        "all loads to finish",
        |loader| loader.pending_count() == 0,
    )
}

fn wait_until_ready(
    loader: &mut AsyncSceneLoader,
    runtime: &mut Runtime,
    expected_ready: usize,
) -> Vec<SceneLoadResult> {
    poll_until(
        loader,
        runtime,
        0,
        &format!("{expected_ready} ready scene worlds"),
        |loader| loader.ready_count() == expected_ready,
    )
}

fn assert_ids_once(results: &[SceneLoadResult], expected_sorted: &[u64]) {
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

fn result_by_id(results: &[SceneLoadResult], id: u64) -> &SceneLoadResult {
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

fn attached_scene(result: &SceneLoadResult) -> SceneId {
    match &result.outcome {
        Ok(id) => *id,
        Err(error) => panic!("expected scene {} to attach, got error: {error}", result.id),
    }
}

#[test]
fn config_validation_limits_and_accessors() {
    let default = AsyncSceneConfig::default();
    assert_eq!(default.workers, 2);
    assert_eq!(default.max_in_flight, 8);
    assert_eq!(default.max_scene_bytes, 16 * 1024 * 1024);
    assert_eq!(MAX_ASYNC_WORKERS, 256);
    assert_eq!(MAX_ASYNC_IN_FLIGHT, 1024);
    assert_eq!(MAX_ASYNC_SCENE_BYTES, 256 * 1024 * 1024);

    // Boundaries accepted.
    assert_eq!(
        AsyncSceneConfig::new(1, 1, 1),
        Ok(AsyncSceneConfig {
            workers: 1,
            max_in_flight: 1,
            max_scene_bytes: 1,
        })
    );
    assert_eq!(
        AsyncSceneConfig::new(
            MAX_ASYNC_WORKERS,
            MAX_ASYNC_IN_FLIGHT,
            MAX_ASYNC_SCENE_BYTES
        ),
        Ok(AsyncSceneConfig {
            workers: MAX_ASYNC_WORKERS,
            max_in_flight: MAX_ASYNC_IN_FLIGHT,
            max_scene_bytes: MAX_ASYNC_SCENE_BYTES,
        })
    );

    // Every out-of-range field has an explicit error.
    assert_eq!(
        AsyncSceneConfig::new(0, 1, 1),
        Err(AsyncLoadConfigError::ZeroWorkers)
    );
    assert_eq!(
        AsyncSceneConfig::new(MAX_ASYNC_WORKERS + 1, 1, 1),
        Err(AsyncLoadConfigError::TooManyWorkers {
            max: MAX_ASYNC_WORKERS
        })
    );
    assert_eq!(
        AsyncSceneConfig::new(1, 0, 1),
        Err(AsyncLoadConfigError::ZeroMaxInFlight)
    );
    assert_eq!(
        AsyncSceneConfig::new(1, MAX_ASYNC_IN_FLIGHT + 1, 1),
        Err(AsyncLoadConfigError::MaxInFlightTooLarge {
            limit: MAX_ASYNC_IN_FLIGHT + 1,
            max: MAX_ASYNC_IN_FLIGHT,
        })
    );
    assert_eq!(
        AsyncSceneConfig::new(1, 1, 0),
        Err(AsyncLoadConfigError::ZeroMaxSceneBytes)
    );
    assert_eq!(
        AsyncSceneConfig::new(1, 1, MAX_ASYNC_SCENE_BYTES + 1),
        Err(AsyncLoadConfigError::MaxSceneBytesTooLarge {
            limit: MAX_ASYNC_SCENE_BYTES + 1,
            max: MAX_ASYNC_SCENE_BYTES,
        })
    );

    // The loader repeats validation for struct literals; worker bounds come
    // from the job system's own errors.
    let raw = |workers, max_in_flight, max_scene_bytes| AsyncSceneConfig {
        workers,
        max_in_flight,
        max_scene_bytes,
    };
    assert!(matches!(
        AsyncSceneLoader::new(raw(0, 1, 1)),
        Err(AsyncLoadConfigError::ZeroWorkers)
    ));
    assert!(matches!(
        AsyncSceneLoader::new(raw(MAX_ASYNC_WORKERS + 1, 1, 1)),
        Err(AsyncLoadConfigError::TooManyWorkers {
            max: MAX_ASYNC_WORKERS
        })
    ));
    assert!(matches!(
        AsyncSceneLoader::new(raw(1, 0, 1)),
        Err(AsyncLoadConfigError::ZeroMaxInFlight)
    ));
    assert!(matches!(
        AsyncSceneLoader::new(raw(1, MAX_ASYNC_IN_FLIGHT + 1, 1)),
        Err(AsyncLoadConfigError::MaxInFlightTooLarge { limit, max })
            if limit == MAX_ASYNC_IN_FLIGHT + 1 && max == MAX_ASYNC_IN_FLIGHT
    ));
    assert!(matches!(
        AsyncSceneLoader::new(raw(1, 1, 0)),
        Err(AsyncLoadConfigError::ZeroMaxSceneBytes)
    ));
    assert!(matches!(
        AsyncSceneLoader::new(raw(1, 1, MAX_ASYNC_SCENE_BYTES + 1)),
        Err(AsyncLoadConfigError::MaxSceneBytesTooLarge { limit, max })
            if limit == MAX_ASYNC_SCENE_BYTES + 1 && max == MAX_ASYNC_SCENE_BYTES
    ));

    let config = AsyncSceneConfig {
        workers: 3,
        max_in_flight: 4,
        max_scene_bytes: 2048,
    };
    let loader = AsyncSceneLoader::new(config).expect("valid loader");
    assert_eq!(loader.config(), config);
    assert_eq!(loader.worker_count(), 3);
    assert_eq!(loader.pending_count(), 0);
    assert_eq!(loader.ready_count(), 0);
    // Drop joins the three workers.
}

#[test]
fn request_is_asynchronous_ids_increase_and_scenes_attach_only_on_poll() {
    let dir = TempDir::new("basic");
    let scene_a = dir.save_scene("a.trit", 2);
    let scene_b = dir.save_scene("b.trit", 3);

    let mut runtime = runtime();
    let extra = runtime.attach_scene(world_with(5));
    assert_eq!(runtime.active_scene(), Some(extra));

    let mut loader = AsyncSceneLoader::new(AsyncSceneConfig {
        workers: 2,
        max_in_flight: 4,
        max_scene_bytes: 1 << 20,
    })
    .expect("loader");

    let first = loader.request(&scene_a).expect("request a");
    let second = loader.request(scene_b.clone()).expect("request b");
    assert_eq!(first, SceneLoadId(1));
    assert_eq!(first.get(), 1);
    assert_eq!(second, SceneLoadId(2));
    assert_eq!(second.get(), 2);
    assert_eq!(format!("{first}"), "1");
    assert!(second > first);
    assert_eq!(loader.pending_count(), 2);
    // request returns before anything is attached.
    assert_eq!(runtime.scene_ids(), [extra].as_slice());
    assert_eq!(runtime.scene_count(), 1);

    // Let both workers finish while polling with max_attach = 0: no attach yet.
    let early = wait_until_ready(&mut loader, &mut runtime, 2);
    assert!(early.is_empty());
    assert_eq!(loader.ready_count(), 2);
    assert_eq!(runtime.scene_ids(), [extra].as_slice());

    let results = poll_until_idle(&mut loader, &mut runtime, 4);
    assert_ids_once(&results, &[1, 2]);
    assert_eq!(results[0].path, scene_a);
    assert_eq!(results[1].path, scene_b);
    let id_a = attached_scene(&results[0]);
    let id_b = attached_scene(&results[1]);
    assert_ne!(id_a, id_b);
    // Attached in ascending id order after the existing caller scene.
    assert_eq!(runtime.scene_ids(), [extra, id_a, id_b].as_slice());
    assert_eq!(runtime.scene(id_a).expect("a").body_count(), 2);
    assert_eq!(runtime.scene(id_b).expect("b").body_count(), 3);
    assert_eq!(runtime.scene(extra).expect("extra").body_count(), 5);
    assert_eq!(runtime.scene_count(), 3);
    // The loader never changes the caller's active scene.
    assert_eq!(runtime.active_scene(), Some(extra));
    assert_eq!(loader.pending_count(), 0);
    assert_eq!(loader.ready_count(), 0);

    // A poll with nothing outstanding reports nothing and still touches nothing.
    let report = loader.poll(&mut runtime, 8);
    assert!(report.completed.is_empty());
    assert_eq!(report.pending, 0);
    assert_eq!(runtime.scene_count(), 3);
    assert_eq!(runtime.active_scene(), Some(extra));

    // Ids keep increasing and are never reused after completion.
    let third = loader.request(&scene_a).expect("request again");
    assert_eq!(third.get(), 3);
    let results = poll_until_idle(&mut loader, &mut runtime, 1);
    assert_ids_once(&results, &[3]);
    let id_a2 = attached_scene(&results[0]);
    assert_ne!(id_a2, id_a);
    assert_eq!(runtime.scene(id_a2).expect("reloaded").body_count(), 2);
    assert_eq!(runtime.scene_ids(), [extra, id_a, id_b, id_a2].as_slice());
    assert_eq!(runtime.active_scene(), Some(extra));
    assert_eq!(loader.pending_count(), 0);
}

#[test]
fn max_attach_zero_buffers_ready_worlds_then_attaches_one_per_poll_in_id_order() {
    let dir = TempDir::new("max-attach");
    let scenes: Vec<PathBuf> = (1..=3)
        .map(|n| dir.save_scene(&format!("s{n}.trit"), n))
        .collect();

    let mut runtime = runtime();
    let mut loader = AsyncSceneLoader::new(AsyncSceneConfig {
        workers: 2,
        max_in_flight: 4,
        max_scene_bytes: 1 << 20,
    })
    .expect("loader");
    for path in &scenes {
        loader.request(path.clone()).expect("request");
    }
    assert_eq!(loader.pending_count(), 3);

    // max_attach = 0 harvests finished jobs without attaching anything.
    let early = wait_until_ready(&mut loader, &mut runtime, 3);
    assert!(
        early.is_empty(),
        "max_attach = 0 must not attach or report successes yet"
    );
    assert_eq!(
        loader.pending_count(),
        3,
        "ready worlds still count as pending"
    );
    assert_eq!(loader.ready_count(), 3);
    assert_eq!(runtime.scene_count(), 0);
    assert!(runtime.active_scene().is_none());

    let mut all = Vec::new();
    for (step, expected_remaining) in [2usize, 1, 0].into_iter().enumerate() {
        let mut report = loader.poll(&mut runtime, 1);
        assert_eq!(report.pending, expected_remaining);
        assert_eq!(report.pending, loader.pending_count());
        assert_eq!(
            report.completed.len(),
            1,
            "one ready world attaches per poll"
        );
        let expected_id = step as u64 + 1;
        assert_eq!(report.completed[0].id, SceneLoadId(expected_id));
        assert_eq!(report.completed[0].path, scenes[step]);
        all.append(&mut report.completed);
    }
    assert_ids_once(&all, &[1, 2, 3]);
    let attached: Vec<SceneId> = all.iter().map(attached_scene).collect();
    assert_eq!(runtime.scene_ids(), attached.as_slice());
    for (index, id) in attached.iter().enumerate() {
        assert_eq!(runtime.scene(*id).expect("scene").body_count(), index + 1);
    }
    // Runtime's own rule makes the first attached scene active; the loader
    // never switches active scenes itself.
    assert_eq!(runtime.active_scene(), Some(attached[0]));
    assert_eq!(loader.pending_count(), 0);
    assert_eq!(loader.ready_count(), 0);

    // Nothing is reported twice.
    let report = loader.poll(&mut runtime, 1);
    assert!(report.completed.is_empty());
    assert_eq!(report.pending, 0);
    assert_eq!(runtime.scene_count(), 3);
}

#[test]
fn queue_full_rejects_without_consuming_ids_and_slots_recover_after_poll_or_cancel() {
    let dir = TempDir::new("queue-full");
    let scenes: Vec<PathBuf> = (1..=5)
        .map(|n| dir.save_scene(&format!("s{n}.trit"), n))
        .collect();
    let mut runtime = runtime();
    let extra = runtime.attach_scene(world_with(9));
    let mut loader = AsyncSceneLoader::new(AsyncSceneConfig {
        workers: 2,
        max_in_flight: 2,
        max_scene_bytes: 1 << 20,
    })
    .expect("loader");

    let one = loader.request(&scenes[0]).expect("first");
    let two = loader.request(&scenes[1]).expect("second");
    assert_eq!((one.get(), two.get()), (1, 2));
    assert_eq!(loader.pending_count(), 2);
    // Both in-flight and completed-but-unpolled requests count towards the limit.
    assert_eq!(
        loader.request(&scenes[2]),
        Err(AsyncLoadError::QueueFull { limit: 2 })
    );
    assert_eq!(loader.pending_count(), 2);

    // Draining through poll attaches both and frees both slots; the rejected
    // request consumed no id.
    let results = poll_until_idle(&mut loader, &mut runtime, 2);
    assert_ids_once(&results, &[1, 2]);
    let id1 = attached_scene(result_by_id(&results, 1));
    let id2 = attached_scene(result_by_id(&results, 2));
    assert_eq!(runtime.scene_ids(), [extra, id1, id2].as_slice());
    assert_eq!(loader.pending_count(), 0);

    let three = loader.request(&scenes[2]).expect("first after drain");
    let four = loader.request(&scenes[3]).expect("second after drain");
    assert_eq!((three.get(), four.get()), (3, 4));
    assert_eq!(
        loader.request(&scenes[4]),
        Err(AsyncLoadError::QueueFull { limit: 2 })
    );

    // Cancelling frees a slot immediately, before any poll reports the notice.
    assert!(loader.cancel(three));
    assert_eq!(loader.pending_count(), 1, "cancel frees its in-flight slot");
    let five = loader.request(&scenes[4]).expect("slot freed by cancel");
    assert_eq!(
        five.get(),
        5,
        "rejected and cancelled requests never consume ids"
    );
    assert_eq!(loader.pending_count(), 2);
    // The unreported cancellation notice does not occupy an in-flight slot.
    assert_eq!(
        loader.request(&scenes[0]),
        Err(AsyncLoadError::QueueFull { limit: 2 })
    );

    let results = poll_until_idle(&mut loader, &mut runtime, 2);
    assert_ids_once(&results, &[3, 4, 5]);
    let r3 = result_by_id(&results, 3);
    assert_eq!(r3.path, scenes[2]);
    assert!(matches!(&r3.outcome, Err(AsyncLoadFailure::Cancelled)));
    let id4 = attached_scene(result_by_id(&results, 4));
    let id5 = attached_scene(result_by_id(&results, 5));
    assert_eq!(runtime.scene_ids(), [extra, id1, id2, id4, id5].as_slice());
    for (id, bodies) in [(id1, 1), (id2, 2), (id4, 4), (id5, 5)] {
        assert_eq!(runtime.scene(id).expect("scene").body_count(), bodies);
    }
    assert_eq!(runtime.scene(extra).expect("extra").body_count(), 9);
    assert_eq!(runtime.scene_count(), 5);
    assert_eq!(runtime.active_scene(), Some(extra));
    assert_eq!(loader.pending_count(), 0);
}

#[test]
fn parallel_requests_all_complete_and_attach_in_submission_order() {
    let dir = TempDir::new("parallel");
    let scenes: Vec<PathBuf> = (1..=8)
        .map(|n| dir.save_scene(&format!("p{n}.trit"), n))
        .collect();
    let mut runtime = runtime();
    let mut loader = AsyncSceneLoader::new(AsyncSceneConfig {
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

    // All eight jobs finish out of order on four workers; harvest without
    // attaching first so the attach order is fully determined.
    let early = wait_until_ready(&mut loader, &mut runtime, 8);
    assert!(early.is_empty());
    assert_eq!(loader.pending_count(), 8);
    assert_eq!(runtime.scene_count(), 0);

    // Attach in batches of three from the ready set: ascending id order.
    let batches: [(Vec<u64>, usize); 3] = [(vec![1, 2, 3], 5), (vec![4, 5, 6], 2), (vec![7, 8], 0)];
    let mut all = Vec::new();
    for (expected_ids, expected_remaining) in batches {
        let mut report = loader.poll(&mut runtime, 3);
        assert_eq!(report.pending, expected_remaining);
        assert_eq!(report.pending, loader.pending_count());
        let ids: Vec<u64> = report.completed.iter().map(|r| r.id.get()).collect();
        assert_eq!(ids, expected_ids, "ready worlds attach in submission order");
        all.append(&mut report.completed);
    }
    assert_ids_once(&all, &[1, 2, 3, 4, 5, 6, 7, 8]);
    let attached: Vec<SceneId> = all.iter().map(attached_scene).collect();
    assert_eq!(runtime.scene_ids(), attached.as_slice());
    for (index, id) in attached.iter().enumerate() {
        assert_eq!(runtime.scene(*id).expect("scene").body_count(), index + 1);
        assert_eq!(all[index].path, scenes[index]);
    }
    assert_eq!(runtime.active_scene(), Some(attached[0]));
    assert_eq!(loader.pending_count(), 0);
    assert_eq!(loader.ready_count(), 0);

    let report = loader.poll(&mut runtime, 3);
    assert!(report.completed.is_empty());
    assert_eq!(report.pending, 0);
}

#[test]
fn cancel_pending_request_reports_cancelled_once_frees_slot_and_never_attaches() {
    let dir = TempDir::new("cancel");
    let scene_a = dir.save_scene("a.trit", 1);
    let scene_b = dir.save_scene("b.trit", 2);
    let scene_c = dir.save_scene("c.trit", 3);

    let mut runtime = runtime();
    let extra = runtime.attach_scene(world_with(7));

    // One worker keeps later requests queued; the loader contract is the same
    // whether the job was queued, running, or already finished when cancelled.
    let mut loader = AsyncSceneLoader::new(AsyncSceneConfig {
        workers: 1,
        max_in_flight: 3,
        max_scene_bytes: 1 << 20,
    })
    .expect("loader");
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

    let results = poll_until_idle(&mut loader, &mut runtime, 4);
    assert_ids_once(&results, &[1, 2, 3]);
    let ra = result_by_id(&results, 1);
    assert_eq!(ra.path, scene_a);
    assert!(matches!(&ra.outcome, Err(AsyncLoadFailure::Cancelled)));
    let id_b = attached_scene(result_by_id(&results, 2));
    let id_c = attached_scene(result_by_id(&results, 3));
    assert_eq!(runtime.scene_ids(), [extra, id_b, id_c].as_slice());
    assert_eq!(runtime.scene(id_b).expect("b").body_count(), 2);
    assert_eq!(runtime.scene(id_c).expect("c").body_count(), 3);
    assert_eq!(
        runtime.scene_count(),
        3,
        "cancelled scene a was never attached"
    );
    assert_eq!(runtime.active_scene(), Some(extra));
    assert_eq!(loader.pending_count(), 0);

    // Reported (completed) requests can no longer be cancelled; unknown ids
    // return false too. The cancelled notice is never repeated.
    assert!(!loader.cancel(b));
    assert!(!loader.cancel(c));
    assert!(!loader.cancel(SceneLoadId(999)));
    let report = loader.poll(&mut runtime, 4);
    assert!(report.completed.is_empty());
    assert_eq!(report.pending, 0);
    assert_eq!(runtime.scene_count(), 3);
    assert_eq!(runtime.active_scene(), Some(extra));
}

#[test]
fn cancel_discards_finished_but_unpolled_and_buffered_ready_worlds() {
    let dir = TempDir::new("cancel-ready");
    let scene_keep = dir.save_scene("keep.trit", 2);
    let scene_drop = dir.save_scene("drop.trit", 4);

    let mut runtime = runtime();
    let extra = runtime.attach_scene(world_with(6));
    let mut loader = AsyncSceneLoader::new(AsyncSceneConfig::default()).expect("loader");

    // Case 1: the worker job finished and its world is buffered (harvested
    // with max_attach = 0), then cancelled before any attach.
    let buffered = loader.request(&scene_drop).expect("buffered");
    assert_eq!(buffered.get(), 1);
    let early = wait_until_ready(&mut loader, &mut runtime, 1);
    assert!(early.is_empty());
    assert_eq!(loader.ready_count(), 1);
    assert_eq!(runtime.scene_count(), 1);
    assert!(
        loader.cancel(buffered),
        "a finished world that was never attached is still pending and cancelable"
    );
    assert_eq!(loader.pending_count(), 0);
    assert_eq!(loader.ready_count(), 0);
    assert!(!loader.cancel(buffered));

    let report = loader.poll(&mut runtime, 8);
    assert_eq!(report.pending, 0);
    assert_eq!(report.completed.len(), 1);
    assert_eq!(report.completed[0].id, buffered);
    assert_eq!(report.completed[0].path, scene_drop);
    assert!(matches!(
        &report.completed[0].outcome,
        Err(AsyncLoadFailure::Cancelled)
    ));
    assert_eq!(
        runtime.scene_ids(),
        [extra].as_slice(),
        "cancelled world never attaches"
    );
    // The cancelled result is reported once and never again.
    let report = loader.poll(&mut runtime, 8);
    assert!(report.completed.is_empty());
    assert_eq!(report.pending, 0);

    // Case 2: a delivered completion cannot be cancelled.
    let keep = loader.request(&scene_keep).expect("keep");
    assert_eq!(keep.get(), 2);
    let results = poll_until_idle(&mut loader, &mut runtime, 8);
    assert_ids_once(&results, &[2]);
    let keep_id = attached_scene(&results[0]);
    assert_eq!(runtime.scene_ids(), [extra, keep_id].as_slice());
    assert_eq!(runtime.scene(keep_id).expect("keep").body_count(), 2);
    assert_eq!(runtime.scene(extra).expect("extra").body_count(), 6);
    assert_eq!(runtime.active_scene(), Some(extra));
    assert!(
        !loader.cancel(keep),
        "reported completion cannot be cancelled"
    );
    assert_eq!(loader.pending_count(), 0);
}

#[test]
fn failures_are_typed_isolated_and_leave_runtime_and_other_loads_untouched() {
    const LIMIT: u64 = 4096;
    let dir = TempDir::new("failures");
    let missing = dir.path("missing.trit");
    let folder = dir.path("folder.trit");
    fs::create_dir(&folder).expect("create directory");
    let invalid = dir.write("invalid.trit", &[0xff, 0xfe, 0xfd]);
    let empty = dir.write("empty.trit", b"");
    let bad_text = "not a scene file\n";
    let bad = dir.write("bad.trit", bad_text.as_bytes());
    // A valid scene padded past the limit: only the size gate can reject it.
    let mut big_text = world_with(1).to_scene_text();
    big_text.push('#');
    big_text.extend(std::iter::repeat_n('x', 2 * 1024 * 1024));
    big_text.push('\n');
    let big = dir.write("big.trit", big_text.as_bytes());
    assert!(big_text.len() > 2 * 1024 * 1024);
    let good_one = dir.save_scene("good1.trit", 3);
    let good_two = dir.save_scene("good2.trit", 5);

    let mut runtime = runtime();
    let extra = runtime.attach_scene(world_with(9));
    let mut loader = AsyncSceneLoader::new(AsyncSceneConfig {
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
        assert_eq!(
            id.get(),
            index as u64 + 1,
            "ids are assigned at request time"
        );
    }
    assert_eq!(loader.pending_count(), 8);
    assert_eq!(
        loader.request(&good_one),
        Err(AsyncLoadError::QueueFull { limit: 8 })
    );
    assert_eq!(
        runtime.scene_ids(),
        [extra].as_slice(),
        "request never touches the runtime"
    );

    // Wait until every failure is reported and both good worlds are buffered.
    let early = poll_until(
        &mut loader,
        &mut runtime,
        0,
        "failures reported and both good worlds ready",
        |loader| loader.ready_count() == 2 && loader.pending_count() == 2,
    );
    assert_ids_once(&early, &[1, 2, 3, 4, 5, 6]);
    assert_eq!(
        runtime.scene_ids(),
        [extra].as_slice(),
        "failures never touch the runtime"
    );
    assert_eq!(runtime.active_scene(), Some(extra));
    assert_eq!(runtime.scene(extra).expect("extra").body_count(), 9);

    // Missing file -> Io naming the path.
    let r1 = result_by_id(&early, 1);
    assert_eq!(r1.path, missing);
    match &r1.outcome {
        Err(AsyncLoadFailure::Io(message)) => {
            assert!(
                message.contains("missing.trit"),
                "message names the path: {message}"
            );
        }
        other => panic!("missing file: expected Io, got {other:?}"),
    }

    // Directory -> explicit Io, distinct from the empty-file error.
    let r2 = result_by_id(&early, 2);
    assert_eq!(r2.path, folder);
    match &r2.outcome {
        Err(AsyncLoadFailure::Io(message)) => {
            assert!(
                message.to_lowercase().contains("directory"),
                "message explains the directory: {message}"
            );
        }
        other => panic!("directory: expected Io, got {other:?}"),
    }

    // Non UTF-8 -> explicit InvalidUtf8 with the position.
    let r3 = result_by_id(&early, 3);
    assert_eq!(r3.path, invalid);
    match &r3.outcome {
        Err(AsyncLoadFailure::InvalidUtf8 {
            valid_up_to,
            error_len,
        }) => {
            assert_eq!(*valid_up_to, 0);
            assert_eq!(*error_len, Some(1));
        }
        other => panic!("invalid utf8: expected InvalidUtf8, got {other:?}"),
    }

    // Empty file -> the parser's own SceneError, preserved unchanged.
    let r4 = result_by_id(&early, 4);
    assert_eq!(r4.path, empty);
    match &r4.outcome {
        Err(AsyncLoadFailure::Scene(SceneError::Parse { line, message })) => {
            assert_eq!(*line, 1);
            assert_eq!(message, "empty scene file");
        }
        other => panic!("empty file: expected Scene parse error, got {other:?}"),
    }

    // Bad scene text -> SceneError preserved verbatim.
    let r5 = result_by_id(&early, 5);
    assert_eq!(r5.path, bad);
    let direct_bad = World::from_scene_text(bad_text).expect_err("bad scene text fails");
    match (&r5.outcome, &direct_bad) {
        (
            Err(AsyncLoadFailure::Scene(SceneError::Parse { line, message })),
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

    // Oversized valid scene -> TooLarge and nothing attached.
    let r6 = result_by_id(&early, 6);
    assert_eq!(r6.path, big);
    match &r6.outcome {
        Err(AsyncLoadFailure::TooLarge { limit }) => assert_eq!(*limit, LIMIT),
        other => panic!("big file: expected TooLarge, got {other:?}"),
    }

    // Failures consumed neither the attach budget nor the good requests: the
    // two buffered worlds attach one per poll in ascending id order.
    let report = loader.poll(&mut runtime, 1);
    assert_eq!(report.pending, 1);
    assert_eq!(report.pending, loader.pending_count());
    assert_eq!(report.completed.len(), 1);
    assert_eq!(report.completed[0].id, SceneLoadId(7));
    assert_eq!(report.completed[0].path, good_one);
    let first = attached_scene(&report.completed[0]);

    let report = loader.poll(&mut runtime, 1);
    assert_eq!(report.pending, 0);
    assert_eq!(report.completed.len(), 1);
    assert_eq!(report.completed[0].id, SceneLoadId(8));
    assert_eq!(report.completed[0].path, good_two);
    let second = attached_scene(&report.completed[0]);

    assert_eq!(runtime.scene_ids(), [extra, first, second].as_slice());
    assert_eq!(runtime.scene(first).expect("good1").body_count(), 3);
    assert_eq!(runtime.scene(second).expect("good2").body_count(), 5);
    assert_eq!(runtime.scene(extra).expect("extra").body_count(), 9);
    assert_eq!(runtime.active_scene(), Some(extra));
    assert_eq!(loader.pending_count(), 0);
    assert_eq!(loader.ready_count(), 0);

    // The loader stays usable after failures, with ids continuing upward.
    let good_three = dir.save_scene("good3.trit", 7);
    let next = loader.request(&good_three).expect("request after failures");
    assert_eq!(next.get(), 9);
    let results = poll_until_idle(&mut loader, &mut runtime, 4);
    assert_ids_once(&results, &[9]);
    let third = attached_scene(&results[0]);
    assert_eq!(runtime.scene(third).expect("good3").body_count(), 7);
    assert_eq!(
        runtime.scene_ids(),
        [extra, first, second, third].as_slice()
    );
    assert_eq!(runtime.active_scene(), Some(extra));
    assert!(!loader.cancel(next));
    assert_eq!(loader.pending_count(), 0);
}

#[test]
fn scene_size_limit_accepts_exact_limit_and_rejects_limit_plus_one_and_large_files() {
    let dir = TempDir::new("size-limit");
    let base = world_with(2).to_scene_text();
    let limit = base.len() + 24;
    let exact = dir.write("exact.trit", &padded_scene(2, limit));
    let over = dir.write("over.trit", &padded_scene(2, limit + 1));
    let huge = dir.write("huge.trit", &vec![b'#'; 1024 * 1024]);
    assert_eq!(
        fs::metadata(&exact).expect("exact metadata").len(),
        limit as u64
    );
    assert_eq!(
        fs::metadata(&over).expect("over metadata").len(),
        (limit + 1) as u64
    );
    assert!(fs::metadata(&huge).expect("huge metadata").len() > limit as u64 * 100);

    let mut runtime = runtime();
    let mut loader = AsyncSceneLoader::new(AsyncSceneConfig {
        workers: 2,
        max_in_flight: 4,
        max_scene_bytes: limit as u64,
    })
    .expect("loader");
    let a = loader.request(&exact).expect("exact");
    let b = loader.request(&over).expect("over");
    let c = loader.request(&huge).expect("huge");
    assert_eq!((a.get(), b.get(), c.get()), (1, 2, 3));

    let results = poll_until_idle(&mut loader, &mut runtime, 4);
    assert_ids_once(&results, &[1, 2, 3]);
    let r1 = result_by_id(&results, 1);
    assert_eq!(r1.path, exact);
    let scene = attached_scene(r1);
    assert_eq!(runtime.scene(scene).expect("scene").body_count(), 2);
    assert_eq!(runtime.scene_ids(), [scene].as_slice());

    for (id, path) in [(2u64, &over), (3u64, &huge)] {
        let result = result_by_id(&results, id);
        assert_eq!(&result.path, path);
        match &result.outcome {
            Err(AsyncLoadFailure::TooLarge { limit: reported }) => {
                assert_eq!(*reported, limit as u64);
            }
            other => panic!("id {id}: expected TooLarge, got {other:?}"),
        }
    }
    assert_eq!(
        runtime.scene_count(),
        1,
        "only the exact-limit scene attached"
    );
    assert_eq!(loader.pending_count(), 0);
    assert_eq!(loader.ready_count(), 0);
}

#[test]
fn poll_with_zero_attach_reports_failures_and_cancellations_but_buffers_successes() {
    let dir = TempDir::new("zero-attach-mixed");
    let good = dir.save_scene("good.trit", 2);
    let bad = dir.write("bad.trit", b"not a scene\n");

    let mut runtime = runtime();
    let extra = runtime.attach_scene(world_with(4));
    let mut loader = AsyncSceneLoader::new(AsyncSceneConfig {
        workers: 2,
        max_in_flight: 4,
        max_scene_bytes: 1 << 20,
    })
    .expect("loader");

    let g1 = loader.request(&good).expect("g1");
    let b = loader.request(&bad).expect("bad");
    let g2 = loader.request(&good).expect("g2");
    assert_eq!((g1.get(), b.get(), g2.get()), (1, 2, 3));
    assert!(loader.cancel(g2), "cancel third before poll");
    assert_eq!(loader.pending_count(), 2);

    // With max_attach = 0 the failure and cancellation notice are delivered,
    // while the successful world stays buffered.
    let early = poll_until(
        &mut loader,
        &mut runtime,
        0,
        "failure and cancellation reported while success stays buffered",
        |loader| loader.pending_count() == 1 && loader.ready_count() == 1,
    );
    assert_ids_once(&early, &[2, 3]);
    assert!(matches!(
        &result_by_id(&early, 2).outcome,
        Err(AsyncLoadFailure::Scene(SceneError::Parse { line: 1, .. }))
    ));
    let cancelled = result_by_id(&early, 3);
    assert_eq!(cancelled.path, good);
    assert!(matches!(
        &cancelled.outcome,
        Err(AsyncLoadFailure::Cancelled)
    ));
    assert_eq!(
        loader.pending_count(),
        1,
        "only the buffered success is pending"
    );
    assert_eq!(loader.ready_count(), 1);
    assert_eq!(
        runtime.scene_ids(),
        [extra].as_slice(),
        "max_attach = 0 never attaches"
    );
    assert_eq!(runtime.active_scene(), Some(extra));

    // A later attach reports the buffered success exactly once.
    let results = poll_until_idle(&mut loader, &mut runtime, 1);
    assert_ids_once(&results, &[1]);
    let ok = attached_scene(&results[0]);
    assert_eq!(runtime.scene_ids(), [extra, ok].as_slice());
    assert_eq!(runtime.scene(ok).expect("good").body_count(), 2);
    assert_eq!(runtime.scene(extra).expect("extra").body_count(), 4);
    assert_eq!(runtime.active_scene(), Some(extra));
    assert_eq!(loader.pending_count(), 0);
    assert_eq!(loader.ready_count(), 0);
}

#[test]
fn drop_with_buffered_ready_and_pending_work_is_clean() {
    let dir = TempDir::new("drop");
    let scenes: Vec<PathBuf> = (1..=6)
        .map(|n| dir.save_scene(&format!("d{n}.trit"), n * 10))
        .collect();
    let missing = dir.path("missing.trit");
    let probe = dir.path("d1.trit");

    let mut runtime = runtime();
    let extra = runtime.attach_scene(world_with(3));

    let mut loader = AsyncSceneLoader::new(AsyncSceneConfig {
        workers: 2,
        max_in_flight: 8,
        max_scene_bytes: 8 << 20,
    })
    .expect("loader");
    for path in &scenes {
        loader.request(path.clone()).expect("request");
    }
    loader.request(&missing).expect("missing file is accepted");
    let cancelled = loader.request(&scenes[0]).expect("cancel target");
    assert!(loader.cancel(cancelled));
    assert_eq!(
        loader.pending_count(),
        7,
        "six good plus one missing file remain live"
    );

    // Harvest at least one world while attaching nothing, then drop with
    // buffered worlds and possibly still-running jobs inside the loader.
    let early = poll_until(
        &mut loader,
        &mut runtime,
        0,
        "at least one buffered world",
        |loader| loader.ready_count() >= 1,
    );
    assert!(
        early.iter().all(|result| result.outcome.is_err()),
        "max_attach = 0 must not have attached anything"
    );
    assert_eq!(runtime.scene_ids(), [extra].as_slice());

    drop(loader);
    // Drop cancelled queued jobs, waited for running jobs and joined the workers.
    assert_eq!(runtime.scene_ids(), [extra].as_slice());
    assert_eq!(runtime.scene_count(), 1);
    assert_eq!(runtime.active_scene(), Some(extra));
    assert_eq!(runtime.scene(extra).expect("extra").body_count(), 3);

    // Dropping immediately after bursting requests on one worker is clean too.
    let mut loader = AsyncSceneLoader::new(AsyncSceneConfig {
        workers: 1,
        max_in_flight: 8,
        max_scene_bytes: 8 << 20,
    })
    .expect("loader");
    for path in &scenes {
        loader.request(path.clone()).expect("request");
    }
    drop(loader);
    assert_eq!(runtime.scene_ids(), [extra].as_slice());
    assert_eq!(runtime.scene_count(), 1);

    // Removing the directory works right after loader drop: no worker still
    // holds a file handle and only this test's own temp directory is removed.
    drop(dir);
    assert!(
        !probe.exists(),
        "temp directory must be removable once the loader has been dropped"
    );
}

#[test]
fn error_types_are_send_static_and_display_without_panicking() {
    use std::error::Error;

    fn assert_send_static<T: Send + 'static>() {}
    fn assert_error<T: Error + Send + 'static>() {}
    assert_send_static::<AsyncLoadError>();
    assert_send_static::<AsyncLoadConfigError>();
    assert_send_static::<AsyncLoadFailure>();
    assert_error::<AsyncLoadError>();
    assert_error::<AsyncLoadConfigError>();
    assert_error::<AsyncLoadFailure>();

    let messages = [
        AsyncLoadError::QueueFull { limit: 2 }.to_string(),
        AsyncLoadError::IdExhausted.to_string(),
        AsyncLoadError::Submit(trit_jobs::JobError::Shutdown).to_string(),
        AsyncLoadConfigError::ZeroWorkers.to_string(),
        AsyncLoadConfigError::TooManyWorkers {
            max: MAX_ASYNC_WORKERS,
        }
        .to_string(),
        AsyncLoadConfigError::ZeroMaxInFlight.to_string(),
        AsyncLoadConfigError::MaxInFlightTooLarge {
            limit: 2000,
            max: MAX_ASYNC_IN_FLIGHT,
        }
        .to_string(),
        AsyncLoadConfigError::ZeroMaxSceneBytes.to_string(),
        AsyncLoadConfigError::MaxSceneBytesTooLarge {
            limit: 1 << 40,
            max: MAX_ASYNC_SCENE_BYTES,
        }
        .to_string(),
        AsyncLoadConfigError::WorkerStartup("spawn failed".into()).to_string(),
        AsyncLoadFailure::TooLarge { limit: 4096 }.to_string(),
        AsyncLoadFailure::Io("disk unavailable".into()).to_string(),
        AsyncLoadFailure::InvalidUtf8 {
            valid_up_to: 3,
            error_len: Some(1),
        }
        .to_string(),
        AsyncLoadFailure::InvalidUtf8 {
            valid_up_to: 3,
            error_len: None,
        }
        .to_string(),
        AsyncLoadFailure::Scene(SceneError::Parse {
            line: 2,
            message: "bad record".into(),
        })
        .to_string(),
        AsyncLoadFailure::Cancelled.to_string(),
        AsyncLoadFailure::Panicked("boom".into()).to_string(),
        AsyncLoadFailure::Worker("closed".into()).to_string(),
    ];
    for message in &messages {
        assert!(!message.is_empty(), "Display must not be empty");
    }

    let scene_failure = AsyncLoadFailure::Scene(SceneError::Parse {
        line: 1,
        message: "x".into(),
    });
    assert!(scene_failure.source().is_some());
    assert!(AsyncLoadFailure::Cancelled.source().is_none());
    assert!(AsyncLoadFailure::TooLarge { limit: 1 }.source().is_none());

    let submit = AsyncLoadError::Submit(trit_jobs::JobError::Shutdown);
    assert!(submit.to_string().contains("shut down"));
    assert!(submit.source().is_some());
    assert!(AsyncLoadError::QueueFull { limit: 1 }.source().is_none());
    assert!(AsyncLoadError::IdExhausted.source().is_none());
    assert!(AsyncLoadConfigError::ZeroWorkers.source().is_none());
}
