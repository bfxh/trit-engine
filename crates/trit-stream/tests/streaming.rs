//! Integration tests: real scene files written by `World::save_scene`, a real
//! `Runtime`, and real `pump` calls. No physics or runtime source is modified.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use trit_kernel::prelude::*;
use trit_runtime::{Runtime, SceneError, SceneId};
use trit_stream::{
    ConfigError, SceneStreamer, StreamAction, StreamConfig, StreamError, StreamRegion, StreamReport,
};
use trit_world::{Aabb, World};

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

/// Temporary directory created with `pid + atomic counter`, removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        loop {
            let path = std::env::temp_dir().join(format!(
                "trit-stream-{tag}-{}-{}",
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

fn region(
    key: &str,
    scene: &Path,
    center_mm: [i64; 3],
    load_radius_mm: u64,
    unload_radius_mm: u64,
    priority: i32,
) -> StreamRegion {
    StreamRegion::new(
        key,
        scene,
        center_mm,
        load_radius_mm,
        unload_radius_mm,
        priority,
    )
    .expect("valid region")
}

fn keys(list: &[String]) -> Vec<&str> {
    list.iter().map(String::as_str).collect()
}

fn failure_keys(report: &StreamReport) -> Vec<&str> {
    report.failures.iter().map(|f| f.key.as_str()).collect()
}

fn config(max_loaded: usize, loads: usize, unloads: usize) -> StreamConfig {
    StreamConfig::new(max_loaded, loads, unloads).expect("valid config")
}

#[test]
fn config_validation_rejects_bad_budgets_regions_and_duplicates() {
    let dir = TempDir::new("config");
    let scene = dir.save_scene("a.trit", 1);

    assert_eq!(
        StreamConfig::new(0, 1, 1).expect_err("zero capacity"),
        ConfigError::ZeroMaxLoaded
    );
    let raw_config = StreamConfig {
        max_loaded: 0,
        max_loads_per_pump: 1,
        max_unloads_per_pump: 1,
    };
    assert!(matches!(
        SceneStreamer::new(raw_config, Vec::new()),
        Err(ConfigError::ZeroMaxLoaded)
    ));
    assert_eq!(
        StreamConfig::new(2, 0, 0).expect("zero budgets are legal"),
        StreamConfig {
            max_loaded: 2,
            max_loads_per_pump: 0,
            max_unloads_per_pump: 0,
        }
    );

    assert_eq!(
        StreamRegion::new("r", &scene, [0, 0, 0], 100, 99, 0).expect_err("inverted hysteresis"),
        ConfigError::HysteresisInverted {
            key: "r".into(),
            load_radius_mm: 100,
            unload_radius_mm: 99,
        }
    );
    let too_big = i64::MAX as u64 + 1;
    assert_eq!(
        StreamRegion::new("r", &scene, [0, 0, 0], too_big, u64::MAX, 0)
            .expect_err("load radius overflow"),
        ConfigError::RadiusOverflow { key: "r".into() }
    );
    assert_eq!(
        StreamRegion::new("r", &scene, [0, 0, 0], 100, too_big, 0)
            .expect_err("unload radius overflow"),
        ConfigError::RadiusOverflow { key: "r".into() }
    );
    assert!(StreamRegion::new("r", &scene, [0, 0, 0], 100, 100, 0).is_ok());
    assert!(StreamRegion::new("r", &scene, [0, 0, 0], i64::MAX as u64, i64::MAX as u64, 0).is_ok());

    let first = region("dup", &scene, [0, 0, 0], 100, 200, 0);
    let second = region("dup", &scene, [10, 0, 0], 100, 200, 0);
    let error =
        SceneStreamer::new(config(2, 1, 1), vec![first, second]).expect_err("duplicate key");
    assert_eq!(error, ConfigError::DuplicateKey("dup".into()));

    // A struct literal bypasses StreamRegion::new, but SceneStreamer::new checks it.
    let raw_region = StreamRegion {
        key: "raw".into(),
        scene: scene.clone(),
        center_mm: [0, 0, 0],
        load_radius_mm: 500,
        unload_radius_mm: 100,
        priority: 0,
    };
    assert!(matches!(
        SceneStreamer::new(config(1, 1, 1), vec![raw_region]),
        Err(ConfigError::HysteresisInverted { .. })
    ));
}

#[test]
fn load_radius_and_hysteresis_boundaries() {
    let dir = TempDir::new("hysteresis");
    let scene_a = dir.save_scene("a.trit", 2);
    let mut rt = runtime();
    let mut streamer = SceneStreamer::new(
        config(1, 4, 4),
        vec![region("a", &scene_a, [0, 0, 0], 1_000, 2_000, 0)],
    )
    .expect("streamer");

    // Exactly on the load radius counts as inside.
    let report = streamer.pump(&mut rt, [1_000, 0, 0]);
    assert_eq!(keys(&report.loaded), ["a"]);
    assert!(report.unloaded.is_empty());
    assert!(report.failures.is_empty());
    assert!(report.pending_loads.is_empty());
    assert_eq!(streamer.resident(), 1);
    assert!(streamer.is_loaded("a"));
    assert_eq!(streamer.loaded_keys(), ["a"]);
    let first_id = streamer.scene_id("a").expect("mapped");
    assert_eq!(rt.scene_ids(), [first_id].as_slice());
    assert_eq!(rt.scene(first_id).expect("scene").body_count(), 2);
    assert_eq!(rt.active_scene(), Some(first_id));

    // Idempotent while inside the load radius.
    let report = streamer.pump(&mut rt, [1_000, 0, 0]);
    assert!(
        report.loaded.is_empty() && report.unloaded.is_empty() && report.pending_loads.is_empty()
    );
    assert_eq!(streamer.scene_id("a"), Some(first_id));

    // Outside load, inside hysteresis (including exactly on unload): stays resident.
    for observer in [[1_001, 0, 0], [1_500, 0, 0], [2_000, 0, 0]] {
        let report = streamer.pump(&mut rt, observer);
        assert!(
            report.loaded.is_empty()
                && report.unloaded.is_empty()
                && report.pending_loads.is_empty(),
            "{observer:?}"
        );
        assert_eq!(streamer.scene_id("a"), Some(first_id));
        assert_eq!(rt.scene_count(), 1);
    }

    // One millimetre past the unload radius: unloaded, mapping dropped.
    let report = streamer.pump(&mut rt, [2_001, 0, 0]);
    assert_eq!(keys(&report.unloaded), ["a"]);
    assert!(report.loaded.is_empty() && report.pending_loads.is_empty());
    assert_eq!(streamer.resident(), 0);
    assert!(!streamer.is_loaded("a"));
    assert_eq!(streamer.scene_id("a"), None);
    assert_eq!(rt.scene_count(), 0);
    assert_eq!(rt.active_scene(), None);

    // Idle in the hysteresis band is not a load candidate.
    let report = streamer.pump(&mut rt, [1_500, 0, 0]);
    assert!(report.loaded.is_empty() && report.pending_loads.is_empty());
    assert_eq!(streamer.resident(), 0);

    // Back inside: loaded again with a fresh handle.
    let report = streamer.pump(&mut rt, [500, 0, 0]);
    assert_eq!(keys(&report.loaded), ["a"]);
    let second_id = streamer.scene_id("a").expect("mapped");
    assert_ne!(second_id, first_id, "handles are never reused");
    assert_eq!(rt.scene_count(), 1);
    assert_eq!(rt.active_scene(), Some(second_id));

    // Unload, then check the radius is a sphere over all three axes:
    // 600^2 * 3 = 1_080_000 > 1_000^2, while 500^2 * 3 = 750_000 <= 1_000^2.
    let report = streamer.pump(&mut rt, [3_000, 0, 0]);
    assert_eq!(keys(&report.unloaded), ["a"]);
    let report = streamer.pump(&mut rt, [600, 600, 600]);
    assert!(report.loaded.is_empty());
    let report = streamer.pump(&mut rt, [500, 500, 500]);
    assert_eq!(keys(&report.loaded), ["a"]);
}

#[test]
fn load_order_is_priority_then_distance_then_key() {
    let dir = TempDir::new("order");
    let regions = vec![
        region(
            "low-near",
            &dir.save_scene("low.trit", 1),
            [100, 0, 0],
            1_000,
            2_000,
            0,
        ),
        region(
            "high-far",
            &dir.save_scene("high.trit", 2),
            [900, 0, 0],
            1_000,
            2_000,
            5,
        ),
        region(
            "mid-b",
            &dir.save_scene("midb.trit", 3),
            [500, 0, 0],
            1_000,
            2_000,
            1,
        ),
        region(
            "mid-a",
            &dir.save_scene("mida.trit", 4),
            [500, 0, 0],
            1_000,
            2_000,
            1,
        ),
        region(
            "mid-near",
            &dir.save_scene("midn.trit", 5),
            [200, 0, 0],
            1_000,
            2_000,
            1,
        ),
    ];
    let mut streamer = SceneStreamer::new(config(5, 5, 5), regions).expect("streamer");
    let mut rt = runtime();

    let report = streamer.pump(&mut rt, [0, 0, 0]);
    assert_eq!(
        keys(&report.loaded),
        ["high-far", "mid-near", "mid-a", "mid-b", "low-near"]
    );
    assert!(report.unloaded.is_empty() && report.pending_loads.is_empty());
    let ids: Vec<SceneId> = rt.scene_ids().to_vec();
    assert_eq!(ids.len(), 5);
    // Attach order equals report order; body count identifies each file.
    for (id, bodies) in ids.iter().zip([2, 5, 4, 3, 1]) {
        assert_eq!(rt.scene(*id).expect("scene").body_count(), bodies);
    }
    assert_eq!(streamer.scene_id("high-far"), Some(ids[0]));
    assert_eq!(streamer.scene_id("low-near"), Some(ids[4]));
    // loaded_keys is sorted by key, independent of load order.
    assert_eq!(
        streamer.loaded_keys(),
        ["high-far", "low-near", "mid-a", "mid-b", "mid-near"]
    );
    // Pump does not choose the active scene; attaching the first scene makes it active.
    assert_eq!(rt.active_scene(), Some(ids[0]));
}

#[test]
fn capacity_keeps_best_evicts_worst_and_never_exceeds_cap() {
    let dir = TempDir::new("capacity");
    let regions = vec![
        region("a", &dir.save_scene("a.trit", 1), [0, 0, 0], 500, 5_000, 0),
        region(
            "b",
            &dir.save_scene("b.trit", 2),
            [1_400, 0, 0],
            500,
            5_000,
            5,
        ),
        region(
            "c",
            &dir.save_scene("c.trit", 3),
            [1_000, 0, 0],
            500,
            5_000,
            -1,
        ),
    ];
    let mut streamer = SceneStreamer::new(config(1, 4, 4), regions).expect("streamer");
    let mut rt = runtime();

    // Only "a" is in range at the origin.
    let report = streamer.pump(&mut rt, [0, 0, 0]);
    assert_eq!(keys(&report.loaded), ["a"]);
    assert!(report.pending_loads.is_empty());
    let id_a = streamer.scene_id("a").expect("a");

    let report = streamer.pump(&mut rt, [0, 0, 0]);
    assert!(
        report.loaded.is_empty() && report.unloaded.is_empty() && report.pending_loads.is_empty()
    );

    // Move to x=1000: "a" is still inside its unload radius (wanted resident, in its
    // hysteresis band); "b" (priority 5) and "c" (priority -1) enter their load radii.
    let report = streamer.pump(&mut rt, [1_000, 0, 0]);
    assert_eq!(
        keys(&report.unloaded),
        ["a"],
        "evicted before the load, same pump"
    );
    assert_eq!(
        keys(&report.loaded),
        ["b"],
        "higher-priority newcomer takes the slot"
    );
    assert_eq!(
        keys(&report.pending_loads),
        ["c"],
        "worse newcomer stays pending"
    );
    assert_eq!(streamer.resident(), 1);
    assert_eq!(rt.scene_count(), 1);
    assert_eq!(streamer.scene_id("a"), None);
    assert!(rt.scene(id_a).is_none());
    let id_b = streamer.scene_id("b").expect("b");
    assert_eq!(rt.scene(id_b).expect("b").body_count(), 2);
    assert_eq!(rt.active_scene(), Some(id_b));

    // A step outside "c"'s radius: nothing changes.
    let report = streamer.pump(&mut rt, [1_000, 600, 0]);
    assert!(
        report.loaded.is_empty() && report.unloaded.is_empty() && report.pending_loads.is_empty()
    );
    assert_eq!(streamer.scene_id("b"), Some(id_b));
}

#[test]
fn capacity_tie_breaks_by_key_and_a_closer_newcomer_can_evict() {
    let dir = TempDir::new("ties");
    let regions = vec![
        region("a", &dir.save_scene("a.trit", 1), [0, 0, 0], 550, 5_000, 0),
        region(
            "b",
            &dir.save_scene("b.trit", 2),
            [1_000, 0, 0],
            500,
            5_000,
            0,
        ),
    ];
    let mut streamer = SceneStreamer::new(config(1, 2, 2), regions).expect("streamer");
    let mut rt = runtime();

    // "a" loads at the origin; "b" is 1000 away, outside its load radius.
    let report = streamer.pump(&mut rt, [0, 0, 0]);
    assert_eq!(keys(&report.loaded), ["a"]);

    // At x=500 both are 500 away: equal priority and distance, so key "a" < "b" keeps "a".
    let report = streamer.pump(&mut rt, [500, 0, 0]);
    assert!(report.loaded.is_empty() && report.unloaded.is_empty());
    assert_eq!(keys(&report.pending_loads), ["b"]);
    let id_a = streamer.scene_id("a").expect("a");

    // At x=600 "b" (400 away) strictly outranks "a" (600 away, in the hysteresis band):
    // capacity evicts "a" even though distance alone would not unload it.
    let report = streamer.pump(&mut rt, [600, 0, 0]);
    assert_eq!(keys(&report.unloaded), ["a"]);
    assert_eq!(keys(&report.loaded), ["b"]);
    assert!(
        report.pending_loads.is_empty(),
        "a is outside its load radius 550"
    );
    assert_eq!(streamer.resident(), 1);
    assert_eq!(rt.scene_count(), 1);
    assert_eq!(streamer.scene_id("a"), None);
    assert!(rt.scene(id_a).is_none());
    let id_b = streamer.scene_id("b").expect("b");
    assert_eq!(rt.scene(id_b).expect("b").body_count(), 2);
}

#[test]
fn load_budget_defers_candidates_across_pumps() {
    let dir = TempDir::new("load-budget");
    let regions = vec![
        region(
            "a",
            &dir.save_scene("a.trit", 1),
            [100, 0, 0],
            1_000,
            2_000,
            0,
        ),
        region(
            "b",
            &dir.save_scene("b.trit", 2),
            [200, 0, 0],
            1_000,
            2_000,
            0,
        ),
        region(
            "c",
            &dir.save_scene("c.trit", 3),
            [300, 0, 0],
            1_000,
            2_000,
            0,
        ),
    ];
    let mut streamer = SceneStreamer::new(config(3, 1, 3), regions).expect("streamer");
    let mut rt = runtime();

    let report = streamer.pump(&mut rt, [0, 0, 0]);
    assert_eq!(keys(&report.loaded), ["a"]);
    assert_eq!(keys(&report.pending_loads), ["b", "c"]);
    assert_eq!(streamer.resident(), 1);

    let report = streamer.pump(&mut rt, [0, 0, 0]);
    assert_eq!(keys(&report.loaded), ["b"]);
    assert_eq!(keys(&report.pending_loads), ["c"]);
    assert_eq!(streamer.resident(), 2);
    assert_eq!(streamer.loaded_keys(), ["a", "b"]);

    let report = streamer.pump(&mut rt, [0, 0, 0]);
    assert_eq!(keys(&report.loaded), ["c"]);
    assert!(report.pending_loads.is_empty());
    assert_eq!(streamer.resident(), 3);
    assert_eq!(rt.scene_count(), 3);

    let report = streamer.pump(&mut rt, [0, 0, 0]);
    assert!(report.loaded.is_empty() && report.pending_loads.is_empty());
}

#[test]
fn unload_budget_clears_worst_first_across_pumps() {
    let dir = TempDir::new("unload-budget");
    let regions = vec![
        region(
            "a",
            &dir.save_scene("a.trit", 1),
            [100, 0, 0],
            500,
            1_000,
            0,
        ),
        region(
            "b",
            &dir.save_scene("b.trit", 2),
            [200, 0, 0],
            500,
            1_000,
            0,
        ),
        region(
            "c",
            &dir.save_scene("c.trit", 3),
            [300, 0, 0],
            500,
            1_000,
            0,
        ),
    ];
    let mut streamer = SceneStreamer::new(config(3, 3, 1), regions).expect("streamer");
    let mut rt = runtime();

    let report = streamer.pump(&mut rt, [0, 0, 0]);
    assert_eq!(keys(&report.loaded), ["a", "b", "c"], "closest first");
    assert_eq!(streamer.resident(), 3);

    // At x=2000 the distances are a=1900, b=1800, c=1700, all beyond the unload
    // radius; worst-first means farthest first: a, then b, then c.
    let report = streamer.pump(&mut rt, [2_000, 0, 0]);
    assert_eq!(keys(&report.unloaded), ["a"]);
    assert_eq!(keys(&report.pending_unloads), ["b", "c"]);
    assert_eq!(streamer.resident(), 2);
    assert_eq!(rt.scene_count(), 2);

    let report = streamer.pump(&mut rt, [2_000, 0, 0]);
    assert_eq!(keys(&report.unloaded), ["b"]);
    assert_eq!(keys(&report.pending_unloads), ["c"]);
    assert_eq!(streamer.resident(), 1);
    assert_eq!(rt.scene_count(), 1);

    let report = streamer.pump(&mut rt, [2_000, 0, 0]);
    assert_eq!(keys(&report.unloaded), ["c"]);
    assert!(report.pending_unloads.is_empty());
    assert_eq!(streamer.resident(), 0);
    assert_eq!(rt.scene_count(), 0);

    let report = streamer.pump(&mut rt, [2_000, 0, 0]);
    assert!(
        report.loaded.is_empty() && report.unloaded.is_empty() && report.pending_unloads.is_empty()
    );
}

#[test]
fn zero_load_and_unload_budgets_disable_that_action() {
    let dir = TempDir::new("zero-budget");
    let scene_a = dir.save_scene("a.trit", 1);
    let scene_b = dir.save_scene("b.trit", 2);

    // max_loads_per_pump == 0: nothing loads, candidates remain pending.
    let regions = vec![
        region("a", &scene_a, [100, 0, 0], 1_000, 2_000, 1),
        region("b", &scene_b, [200, 0, 0], 1_000, 2_000, 0),
    ];
    let mut streamer = SceneStreamer::new(config(2, 0, 2), regions).expect("streamer");
    let mut rt = runtime();
    for _ in 0..3 {
        let report = streamer.pump(&mut rt, [0, 0, 0]);
        assert!(
            report.loaded.is_empty() && report.unloaded.is_empty() && report.failures.is_empty()
        );
        assert_eq!(keys(&report.pending_loads), ["a", "b"]);
        assert_eq!(streamer.resident(), 0);
        assert_eq!(rt.scene_count(), 0);
    }

    // max_unloads_per_pump == 0: residents beyond the unload radius stay, pending.
    let regions = vec![region("a", &scene_a, [0, 0, 0], 1_000, 2_000, 0)];
    let mut streamer = SceneStreamer::new(config(1, 2, 0), regions).expect("streamer");
    let mut rt = runtime();
    let report = streamer.pump(&mut rt, [0, 0, 0]);
    assert_eq!(keys(&report.loaded), ["a"]);
    let id = streamer.scene_id("a").expect("a");
    for _ in 0..3 {
        let report = streamer.pump(&mut rt, [10_000, 0, 0]);
        assert!(report.loaded.is_empty() && report.unloaded.is_empty());
        assert_eq!(keys(&report.pending_unloads), ["a"]);
        assert_eq!(streamer.scene_id("a"), Some(id));
        assert_eq!(rt.scene_count(), 1);
    }
    // Back inside the unload radius: no longer an unload candidate.
    let report = streamer.pump(&mut rt, [1_500, 0, 0]);
    assert!(report.unloaded.is_empty() && report.pending_unloads.is_empty());
    assert_eq!(streamer.scene_id("a"), Some(id));
}

#[test]
fn bad_files_fail_once_without_blocking_others_or_busy_retrying() {
    let dir = TempDir::new("failures");
    let missing = dir.path("missing.trit");
    let bad = dir.path("bad.trit");
    fs::write(&bad, "not a scene file\n").expect("write bad scene");
    let good_b = dir.save_scene("b.trit", 1);
    let good_d = dir.save_scene("d.trit", 2);

    let regions = vec![
        region("a-missing", &missing, [0, 0, 0], 1_000, 2_000, 40),
        region("b-good", &good_b, [0, 0, 0], 1_000, 2_000, 30),
        region("c-bad", &bad, [0, 0, 0], 1_000, 2_000, 20),
        region("d-good", &good_d, [0, 0, 0], 1_000, 2_000, 10),
    ];
    let mut streamer = SceneStreamer::new(config(3, 10, 10), regions).expect("streamer");
    let mut rt = runtime();

    let report = streamer.pump(&mut rt, [0, 0, 0]);
    assert_eq!(keys(&report.loaded), ["b-good", "d-good"]);
    assert_eq!(failure_keys(&report), ["a-missing", "c-bad"]);
    assert!(report
        .failures
        .iter()
        .all(|f| f.action == StreamAction::Load));
    assert!(matches!(
        &report.failures[0].error,
        StreamError::Load(SceneError::Io(_))
    ));
    assert!(matches!(
        &report.failures[1].error,
        StreamError::Load(SceneError::Parse { line: 1, .. })
    ));
    assert!(report.pending_loads.is_empty());
    assert_eq!(
        streamer.resident(),
        2,
        "failures take neither capacity nor mapping"
    );
    assert!(!streamer.is_loaded("a-missing") && !streamer.is_loaded("c-bad"));
    assert_eq!(rt.scene_count(), 2);
    assert_eq!(streamer.failed_keys(), ["a-missing", "c-bad"]);

    // Same observer: failed regions are not retried, so no per-frame spin.
    for _ in 0..3 {
        let report = streamer.pump(&mut rt, [0, 0, 0]);
        assert!(
            report.loaded.is_empty() && report.unloaded.is_empty() && report.failures.is_empty()
        );
        assert!(
            report.pending_loads.is_empty(),
            "failed regions are not pending"
        );
        assert_eq!(streamer.resident(), 2);
        assert_eq!(rt.scene_count(), 2);
    }

    // Repairing the file does not help while the region is still failed.
    world_with(3).save_scene(&bad).expect("repair scene");
    let report = streamer.pump(&mut rt, [0, 0, 0]);
    assert!(report.loaded.is_empty() && report.failures.is_empty());
    assert!(!streamer.is_loaded("c-bad"));

    // Explicit retry re-arms exactly one region.
    assert!(streamer.retry("c-bad"));
    assert!(!streamer.retry("c-bad"), "no longer failed");
    assert!(
        !streamer.retry("b-good"),
        "loaded regions are not retryable"
    );
    assert!(!streamer.retry("nope"));
    assert_eq!(streamer.failed_keys(), ["a-missing"]);
    let report = streamer.pump(&mut rt, [0, 0, 0]);
    assert_eq!(keys(&report.loaded), ["c-bad"]);
    assert!(report.failures.is_empty());
    assert_eq!(streamer.resident(), 3);
    assert_eq!(rt.scene_count(), 3);
    assert_eq!(
        rt.scene(streamer.scene_id("c-bad").expect("c-bad"))
            .expect("scene")
            .body_count(),
        3
    );
    assert_eq!(streamer.failed_keys(), ["a-missing"]);

    // Leaving the load radius re-arms the still-broken region without attempting it.
    let report = streamer.pump(&mut rt, [5_000, 0, 0]);
    assert_eq!(
        keys(&report.unloaded),
        ["d-good", "c-bad", "b-good"],
        "worst-ranked (lowest priority) first"
    );
    assert!(
        report.failures.is_empty(),
        "out of range, nothing is attempted"
    );
    assert_eq!(streamer.resident(), 0);
    assert!(
        streamer.failed_keys().is_empty(),
        "a-missing left its load radius"
    );

    // Coming back attempts a-missing once more, next to the good scenes.
    let report = streamer.pump(&mut rt, [0, 0, 0]);
    assert_eq!(keys(&report.loaded), ["b-good", "c-bad", "d-good"]);
    assert_eq!(failure_keys(&report), ["a-missing"]);
    assert!(report.pending_loads.is_empty());
    assert_eq!(streamer.resident(), 3);
    assert_eq!(streamer.failed_keys(), ["a-missing"]);
}

#[test]
fn external_removal_is_detected_and_reconciled_without_touching_foreign_scenes() {
    let dir = TempDir::new("external");
    let scene_a = dir.save_scene("a.trit", 1);
    let scene_b = dir.save_scene("b.trit", 2);
    let extra = dir.save_scene("extra.trit", 5);

    let mut rt = runtime();
    let extra_id = rt.attach_scene_file(&extra).expect("external scene");
    assert_eq!(rt.active_scene(), Some(extra_id));

    let regions = vec![
        region("a", &scene_a, [0, 0, 0], 1_000, 2_000, 0),
        region("b", &scene_b, [0, 0, 0], 1_000, 2_000, 0),
    ];
    let mut streamer = SceneStreamer::new(config(2, 2, 2), regions).expect("streamer");

    let report = streamer.pump(&mut rt, [0, 0, 0]);
    assert_eq!(keys(&report.loaded), ["a", "b"]);
    assert_eq!(
        streamer.resident(),
        2,
        "foreign scene does not count towards max_loaded"
    );
    let id_a = streamer.scene_id("a").expect("a");
    let id_b = streamer.scene_id("b").expect("b");
    assert_eq!(rt.scene_ids(), [extra_id, id_a, id_b].as_slice());
    assert_eq!(rt.active_scene(), Some(extra_id));
    assert_eq!(rt.scene(extra_id).expect("extra").body_count(), 5);

    // The caller removes "a" behind the streamer's back.
    assert!(rt.remove_scene(id_a).is_some());
    assert_eq!(rt.scene_ids(), [extra_id, id_b].as_slice());

    // Next pump detects it, drops the mapping and does not reload it in the same pump.
    let report = streamer.pump(&mut rt, [0, 0, 0]);
    assert_eq!(keys(&report.external_removals), ["a"]);
    assert!(report.loaded.is_empty() && report.unloaded.is_empty() && report.failures.is_empty());
    assert!(!streamer.is_loaded("a"));
    assert!(streamer.is_loaded("b"));
    assert_eq!(streamer.scene_id("a"), None);
    assert_eq!(
        streamer.scene_id("b"),
        Some(id_b),
        "other handles stay valid"
    );
    assert_eq!(streamer.resident(), 1);
    assert_eq!(rt.scene_ids(), [extra_id, id_b].as_slice());
    assert_eq!(rt.active_scene(), Some(extra_id));

    // The pump after that loads "a" again under a fresh handle.
    let report = streamer.pump(&mut rt, [0, 0, 0]);
    assert_eq!(keys(&report.loaded), ["a"]);
    assert!(report.external_removals.is_empty());
    let new_id_a = streamer.scene_id("a").expect("a reloaded");
    assert_ne!(new_id_a, id_a);
    assert_eq!(rt.scene_ids(), [extra_id, id_b, new_id_a].as_slice());
    assert_eq!(
        rt.active_scene(),
        Some(extra_id),
        "streaming never switches the active scene"
    );
    assert_eq!(rt.scene(extra_id).expect("extra").body_count(), 5);

    // A scene attached by the caller later is neither counted nor removed.
    let late_id = rt.attach_scene(world_with(7));
    assert_eq!(
        rt.scene_ids(),
        [extra_id, id_b, new_id_a, late_id].as_slice()
    );
    let report = streamer.pump(&mut rt, [0, 0, 0]);
    assert!(
        report.loaded.is_empty()
            && report.unloaded.is_empty()
            && report.external_removals.is_empty()
    );
    assert_eq!(rt.scene_count(), 4);
    assert_eq!(rt.scene(late_id).expect("late").body_count(), 7);

    // Teardown removes only the streamer's scenes; foreign handles and active scene survive.
    let report = streamer.unload_all(&mut rt);
    assert_eq!(keys(&report.unloaded), ["a", "b"], "registration order");
    assert!(report.external_removals.is_empty() && report.failures.is_empty());
    assert_eq!(streamer.resident(), 0);
    assert_eq!(rt.scene_ids(), [extra_id, late_id].as_slice());
    assert_eq!(rt.active_scene(), Some(extra_id));
    assert_eq!(rt.scene(extra_id).expect("extra").body_count(), 5);
    assert_eq!(rt.scene(late_id).expect("late").body_count(), 7);
}

#[test]
fn unload_all_ignores_the_unload_budget_and_reports_stale_mappings() {
    let dir = TempDir::new("unload-all");
    let scene_a = dir.save_scene("a.trit", 1);
    let scene_b = dir.save_scene("b.trit", 2);
    let extra = dir.save_scene("extra.trit", 5);

    let mut rt = runtime();
    let extra_id = rt.attach_scene_file(&extra).expect("external scene");
    let regions = vec![
        region("a", &scene_a, [0, 0, 0], 1_000, 2_000, 0),
        region("b", &scene_b, [0, 0, 0], 1_000, 2_000, 0),
    ];
    // Unloads disabled for normal pumps.
    let mut streamer = SceneStreamer::new(config(2, 2, 0), regions).expect("streamer");

    let report = streamer.pump(&mut rt, [0, 0, 0]);
    assert_eq!(keys(&report.loaded), ["a", "b"]);
    assert_eq!(rt.scene_count(), 3);
    let late_id = rt.attach_scene(world_with(9));

    // Normal pump cannot unload; identical distances fall back to key descending.
    let report = streamer.pump(&mut rt, [5_000, 0, 0]);
    assert!(report.unloaded.is_empty());
    assert_eq!(keys(&report.pending_unloads), ["b", "a"]);
    assert_eq!(streamer.resident(), 2);

    // unload_all ignores max_unloads_per_pump = 0 and leaves foreign scenes alone.
    let report = streamer.unload_all(&mut rt);
    assert_eq!(keys(&report.unloaded), ["a", "b"]);
    assert!(report.external_removals.is_empty() && report.failures.is_empty());
    assert!(report.pending_loads.is_empty() && report.pending_unloads.is_empty());
    assert_eq!(streamer.resident(), 0);
    assert!(streamer.loaded_keys().is_empty());
    assert_eq!(rt.scene_ids(), [extra_id, late_id].as_slice());
    assert_eq!(rt.active_scene(), Some(extra_id));

    // Reload, remove one externally, then unload_all: stale key reported, rest removed.
    let report = streamer.pump(&mut rt, [0, 0, 0]);
    assert_eq!(keys(&report.loaded), ["a", "b"]);
    let id_a = streamer.scene_id("a").expect("a");
    assert!(rt.remove_scene(id_a).is_some());
    let report = streamer.unload_all(&mut rt);
    assert_eq!(keys(&report.external_removals), ["a"]);
    assert_eq!(keys(&report.unloaded), ["b"]);
    assert!(report.failures.is_empty());
    assert_eq!(streamer.resident(), 0);
    assert_eq!(rt.scene_ids(), [extra_id, late_id].as_slice());
    assert_eq!(rt.active_scene(), Some(extra_id));
}

#[test]
fn extreme_coordinates_saturate_and_keep_exact_max_radius_boundaries() {
    let dir = TempDir::new("extreme");
    let scene = dir.save_scene("a.trit", 1);
    let max_radius = i64::MAX as u64;

    // Saturated distance over the full i64 cube is beyond any valid radius.
    let mut streamer = SceneStreamer::new(
        config(1, 2, 2),
        vec![region("a", &scene, [i64::MIN; 3], 1_000, 2_000, 0)],
    )
    .expect("streamer");
    let mut rt = runtime();
    let report = streamer.pump(&mut rt, [i64::MAX; 3]);
    assert!(report.loaded.is_empty() && report.pending_loads.is_empty());
    assert_eq!(streamer.resident(), 0);
    let report = streamer.pump(&mut rt, [i64::MIN; 3]);
    assert_eq!(keys(&report.loaded), ["a"]);
    let report = streamer.pump(&mut rt, [i64::MAX; 3]);
    assert_eq!(keys(&report.unloaded), ["a"]);

    // radius = i64::MAX: exactly (i64::MAX)^2 is inside, one millimetre more is not.
    let mut streamer = SceneStreamer::new(
        config(1, 2, 2),
        vec![region(
            "a",
            &scene,
            [i64::MIN, 0, 0],
            max_radius,
            max_radius,
            0,
        )],
    )
    .expect("streamer");
    let mut rt = runtime();
    let report = streamer.pump(&mut rt, [i64::MAX, 0, 0]);
    assert!(
        report.loaded.is_empty(),
        "delta 2^64-1 squared saturates past radius^2"
    );
    let report = streamer.pump(&mut rt, [-1, 0, 0]);
    assert_eq!(
        keys(&report.loaded),
        ["a"],
        "delta i64::MAX is exactly on the radius"
    );
    let report = streamer.pump(&mut rt, [-2, 0, 0]);
    assert!(report.unloaded.is_empty(), "still just inside the radius");
    let report = streamer.pump(&mut rt, [0, 0, 0]);
    assert_eq!(
        keys(&report.unloaded),
        ["a"],
        "delta 2^63 is one past the radius"
    );
}
