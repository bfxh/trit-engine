//! Integration tests for the generic scene streamer: real generic scene files
//! written by `Scene::to_text`, a real host `Scene`, and real `pump` calls.
//! No runtime or world source is involved.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use trit_scene::{ComponentValue, Entity, EntityId, Scene, SceneError, SceneLimits, Transform};
use trit_stream::{
    ConfigError, GenericSceneStreamer, GenericStreamError, GenericStreamReport, StreamAction,
    StreamConfig, StreamRegion, MAX_GENERIC_SCENE_BYTES,
};

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

/// Temporary directory created with `pid + atomic counter`, removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        loop {
            let path = std::env::temp_dir().join(format!(
                "trit-stream-generic-{tag}-{}-{}",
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

fn config(max_loaded: usize, loads: usize, unloads: usize) -> StreamConfig {
    StreamConfig::new(max_loaded, loads, unloads).expect("valid config")
}

fn keys(list: &[String]) -> Vec<&str> {
    list.iter().map(String::as_str).collect()
}

fn failure_keys(report: &GenericStreamReport) -> Vec<&str> {
    report.failures.iter().map(|f| f.key.as_str()).collect()
}

#[test]
fn config_validation_rejects_bad_budgets_regions_and_duplicates() {
    let dir = TempDir::new("config");
    let scene_path = dir.write_scene("a.trit", &multi_root_scene("a", 1));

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
        GenericSceneStreamer::new(raw_config, Vec::new()),
        Err(ConfigError::ZeroMaxLoaded)
    ));
    // Zero budgets are legal and disable that action.
    assert!(GenericSceneStreamer::new(config(1, 0, 0), Vec::new()).is_ok());

    let too_big = i64::MAX as u64 + 1;
    assert_eq!(
        StreamRegion::new("r", &scene_path, [0, 0, 0], too_big, u64::MAX, 0)
            .expect_err("load radius overflow"),
        ConfigError::RadiusOverflow { key: "r".into() }
    );
    assert_eq!(
        StreamRegion::new("r", &scene_path, [0, 0, 0], 100, 99, 0).expect_err("inverted"),
        ConfigError::HysteresisInverted {
            key: "r".into(),
            load_radius_mm: 100,
            unload_radius_mm: 99,
        }
    );

    // Struct literals bypass StreamRegion::new, but GenericSceneStreamer::new
    // checks every region again.
    let raw_overflow = StreamRegion {
        key: "raw-overflow".into(),
        scene: scene_path.clone(),
        center_mm: [0, 0, 0],
        load_radius_mm: too_big,
        unload_radius_mm: u64::MAX,
        priority: 0,
    };
    assert!(matches!(
        GenericSceneStreamer::new(config(1, 1, 1), vec![raw_overflow]),
        Err(ConfigError::RadiusOverflow { .. })
    ));
    let raw_inverted = StreamRegion {
        key: "raw-inverted".into(),
        scene: scene_path.clone(),
        center_mm: [0, 0, 0],
        load_radius_mm: 500,
        unload_radius_mm: 100,
        priority: 0,
    };
    assert!(matches!(
        GenericSceneStreamer::new(config(1, 1, 1), vec![raw_inverted]),
        Err(ConfigError::HysteresisInverted { .. })
    ));

    let first = region("dup", &scene_path, [0, 0, 0], 100, 200, 0);
    let second = region("dup", &scene_path, [10, 0, 0], 100, 200, 0);
    assert_eq!(
        GenericSceneStreamer::new(config(2, 1, 1), vec![first, second]).expect_err("duplicate"),
        ConfigError::DuplicateKey("dup".into())
    );
}

#[test]
fn loads_multi_root_scene_and_exposes_mapping_and_queries() {
    let dir = TempDir::new("load");
    let scene = multi_root_scene("a", 2);
    let path = dir.write_scene("a.trit", &scene);
    let mut host = Scene::new();
    let mut streamer = GenericSceneStreamer::new(
        config(2, 2, 2),
        vec![region("a", &path, [0, 0, 0], 1_000, 2_000, 0)],
    )
    .expect("streamer");

    assert_eq!(streamer.config(), config(2, 2, 2));
    assert_eq!(streamer.regions().len(), 1);
    assert_eq!(streamer.region("a").map(|r| r.key.as_str()), Some("a"));
    assert!(streamer.region("missing").is_none());
    assert_eq!(streamer.resident(), 0);
    assert!(!streamer.is_loaded("a"));
    assert!(streamer.roots("a").is_none());
    assert!(streamer.mapping("a").is_none());
    assert!(streamer.loaded_keys().is_empty());
    assert!(streamer.failed_keys().is_empty());

    // Exactly on the load radius counts as inside.
    let report = streamer.pump(&mut host, [1_000, 0, 0]);
    assert_eq!(keys(&report.loaded), ["a"]);
    assert!(report.unloaded.is_empty());
    assert!(report.external_removals.is_empty());
    assert!(report.failures.is_empty());
    assert!(report.pending_loads.is_empty());
    assert!(report.pending_unloads.is_empty());

    assert_eq!(streamer.resident(), 1);
    assert!(streamer.is_loaded("a"));
    assert_eq!(streamer.loaded_keys(), ["a"]);
    let mapping = streamer.mapping("a").expect("mapping");
    let roots = streamer.roots("a").expect("roots").to_vec();
    assert_eq!(roots, mapping.roots);
    assert_eq!(roots.len(), 2);
    assert_eq!(mapping.len(), 4);
    assert_eq!(host.len(), 4);
    for &root in &roots {
        assert!(host.contains(root));
        assert_eq!(host.parent(root), None);
    }
    for entity in scene.iter_entities() {
        let host_id = mapping.entity(entity.id()).expect("mapped");
        let host_entity = host.entity(host_id).expect("host entity");
        assert_eq!(host_entity.name(), entity.name());
        assert_eq!(host_entity.components(), entity.components());
        match entity.parent() {
            None => assert_eq!(host.parent(host_id), None),
            Some(parent) => assert_eq!(
                host.parent(host_id),
                Some(mapping.entity(parent).expect("parent mapped"))
            ),
        }
    }
    assert_eq!(
        host_names(&host),
        ["a-child-0", "a-child-1", "a-root-0", "a-root-1"]
    );

    // Idempotent while inside the load radius.
    let report = streamer.pump(&mut host, [500, 0, 0]);
    assert!(
        report.loaded.is_empty() && report.unloaded.is_empty() && report.pending_loads.is_empty()
    );
    assert_eq!(host.len(), 4);
}

#[test]
fn base_host_entities_components_and_hierarchy_survive_load_and_unload() {
    let dir = TempDir::new("base-host");
    let path = dir.write_scene("a.trit", &multi_root_scene("a", 2));
    let (mut host, base_root, base_child) = base_host();
    let before = base_snapshot(&host, base_root, base_child);
    let base_len = host.len();
    let mut streamer = GenericSceneStreamer::new(
        config(1, 2, 2),
        vec![region("a", &path, [0, 0, 0], 1_000, 2_000, 0)],
    )
    .expect("streamer");

    let report = streamer.pump(&mut host, [0, 0, 0]);
    assert_eq!(keys(&report.loaded), ["a"]);
    assert_eq!(host.len(), base_len + 4);
    assert_base_intact(&host, base_root, base_child, &before);
    let loaded_roots = streamer.roots("a").expect("roots").to_vec();
    assert_eq!(loaded_roots.len(), 2);
    for &root in &loaded_roots {
        assert!(host.contains(root));
        assert_ne!(root, base_root);
        assert_ne!(root, base_child);
    }

    // One millimetre past the unload radius: only streamed roots disappear.
    let report = streamer.pump(&mut host, [2_001, 0, 0]);
    assert_eq!(keys(&report.unloaded), ["a"]);
    assert!(report.loaded.is_empty() && report.failures.is_empty());
    assert_eq!(streamer.resident(), 0);
    assert!(!streamer.is_loaded("a"));
    assert!(streamer.roots("a").is_none());
    assert!(streamer.mapping("a").is_none());
    assert_eq!(host.len(), base_len);
    assert_base_intact(&host, base_root, base_child, &before);
    for root in &loaded_roots {
        assert!(!host.contains(*root));
    }

    // Re-entering loads again with fresh mapped entities.
    let report = streamer.pump(&mut host, [0, 0, 0]);
    assert_eq!(keys(&report.loaded), ["a"]);
    assert_eq!(host.len(), base_len + 4);
    let reloaded_roots = streamer.roots("a").expect("roots");
    assert_eq!(reloaded_roots.len(), 2);
    for &root in reloaded_roots {
        assert!(!loaded_roots.contains(&root));
        assert!(host.contains(root));
    }
    assert_base_intact(&host, base_root, base_child, &before);
}

#[test]
fn hysteresis_band_keeps_resident_and_does_not_load_idle() {
    let dir = TempDir::new("hysteresis");
    let path = dir.write_scene("a.trit", &multi_root_scene("a", 1));
    let mut host = Scene::new();
    let mut streamer = GenericSceneStreamer::new(
        config(1, 4, 4),
        vec![region("a", &path, [0, 0, 0], 1_000, 2_000, 0)],
    )
    .expect("streamer");

    let report = streamer.pump(&mut host, [1_000, 0, 0]);
    assert_eq!(keys(&report.loaded), ["a"]);
    let first_roots = streamer.roots("a").expect("roots").to_vec();
    assert_eq!(host.len(), 2);

    // Outside load, inside hysteresis (including exactly on unload): stays resident.
    for observer in [[1_001, 0, 0], [1_500, 0, 0], [2_000, 0, 0]] {
        let report = streamer.pump(&mut host, observer);
        assert!(
            report.loaded.is_empty()
                && report.unloaded.is_empty()
                && report.pending_loads.is_empty()
                && report.failures.is_empty(),
            "{observer:?}"
        );
        assert_eq!(streamer.roots("a"), Some(first_roots.as_slice()));
        assert_eq!(host.len(), 2);
    }

    let report = streamer.pump(&mut host, [2_001, 0, 0]);
    assert_eq!(keys(&report.unloaded), ["a"]);
    assert_eq!(streamer.resident(), 0);
    assert_eq!(host.len(), 0);

    // Idle in the hysteresis band is not a load candidate.
    let report = streamer.pump(&mut host, [1_500, 0, 0]);
    assert!(report.loaded.is_empty() && report.pending_loads.is_empty());
    assert_eq!(host.len(), 0);

    // Sphere over all three axes: 600^2 * 3 > 1000^2, 500^2 * 3 <= 1000^2.
    let report = streamer.pump(&mut host, [600, 600, 600]);
    assert!(report.loaded.is_empty() && report.pending_loads.is_empty());
    let report = streamer.pump(&mut host, [500, 500, 500]);
    assert_eq!(keys(&report.loaded), ["a"]);
    assert_eq!(host.len(), 2);
}

#[test]
fn load_order_is_priority_then_distance_then_key() {
    let dir = TempDir::new("order");
    let regions = vec![
        region(
            "low-near",
            &dir.write_scene("low.trit", &multi_root_scene("low", 1)),
            [100, 0, 0],
            1_000,
            2_000,
            0,
        ),
        region(
            "high-far",
            &dir.write_scene("high.trit", &multi_root_scene("high", 1)),
            [900, 0, 0],
            1_000,
            2_000,
            5,
        ),
        region(
            "mid-b",
            &dir.write_scene("midb.trit", &multi_root_scene("midb", 1)),
            [500, 0, 0],
            1_000,
            2_000,
            1,
        ),
        region(
            "mid-a",
            &dir.write_scene("mida.trit", &multi_root_scene("mida", 1)),
            [500, 0, 0],
            1_000,
            2_000,
            1,
        ),
        region(
            "mid-near",
            &dir.write_scene("midn.trit", &multi_root_scene("midn", 1)),
            [200, 0, 0],
            1_000,
            2_000,
            1,
        ),
    ];
    let mut streamer = GenericSceneStreamer::new(config(5, 5, 5), regions).expect("streamer");
    let mut host = Scene::new();

    let report = streamer.pump(&mut host, [0, 0, 0]);
    assert_eq!(
        keys(&report.loaded),
        ["high-far", "mid-near", "mid-a", "mid-b", "low-near"]
    );
    assert!(
        report.unloaded.is_empty() && report.pending_loads.is_empty() && report.failures.is_empty()
    );
    assert_eq!(
        streamer.loaded_keys(),
        ["high-far", "low-near", "mid-a", "mid-b", "mid-near"]
    );
    assert_eq!(host.len(), 10);
    assert_eq!(host.roots().len(), 5);
    for key in ["high-far", "mid-near", "mid-a", "mid-b", "low-near"] {
        let roots = streamer.roots(key).expect("roots");
        assert_eq!(roots.len(), 1);
        assert!(host.contains(roots[0]));
        assert_eq!(host.parent(roots[0]), None);
    }
}

#[test]
fn load_budget_one_defers_candidates_best_first_across_pumps() {
    let dir = TempDir::new("load-budget");
    let regions = vec![
        region(
            "a",
            &dir.write_scene("a.trit", &multi_root_scene("a", 1)),
            [100, 0, 0],
            1_000,
            2_000,
            0,
        ),
        region(
            "b",
            &dir.write_scene("b.trit", &multi_root_scene("b", 1)),
            [200, 0, 0],
            1_000,
            2_000,
            0,
        ),
        region(
            "c",
            &dir.write_scene("c.trit", &multi_root_scene("c", 1)),
            [300, 0, 0],
            1_000,
            2_000,
            0,
        ),
    ];
    let mut streamer = GenericSceneStreamer::new(config(3, 1, 3), regions).expect("streamer");
    let mut host = Scene::new();

    let report = streamer.pump(&mut host, [0, 0, 0]);
    assert_eq!(keys(&report.loaded), ["a"]);
    assert_eq!(keys(&report.pending_loads), ["b", "c"]);
    assert_eq!(streamer.resident(), 1);
    assert_eq!(host.len(), 2);

    let report = streamer.pump(&mut host, [0, 0, 0]);
    assert_eq!(keys(&report.loaded), ["b"]);
    assert_eq!(keys(&report.pending_loads), ["c"]);
    assert_eq!(streamer.loaded_keys(), ["a", "b"]);
    assert_eq!(host.len(), 4);

    let report = streamer.pump(&mut host, [0, 0, 0]);
    assert_eq!(keys(&report.loaded), ["c"]);
    assert!(report.pending_loads.is_empty());
    assert_eq!(streamer.resident(), 3);
    assert_eq!(host.len(), 6);

    let report = streamer.pump(&mut host, [0, 0, 0]);
    assert!(
        report.loaded.is_empty() && report.pending_loads.is_empty() && report.failures.is_empty()
    );
}

#[test]
fn unload_budget_one_clears_worst_first_across_pumps() {
    let dir = TempDir::new("unload-budget");
    let regions = vec![
        region(
            "a",
            &dir.write_scene("a.trit", &multi_root_scene("a", 1)),
            [100, 0, 0],
            500,
            1_000,
            0,
        ),
        region(
            "b",
            &dir.write_scene("b.trit", &multi_root_scene("b", 1)),
            [200, 0, 0],
            500,
            1_000,
            0,
        ),
        region(
            "c",
            &dir.write_scene("c.trit", &multi_root_scene("c", 1)),
            [300, 0, 0],
            500,
            1_000,
            0,
        ),
    ];
    let mut streamer = GenericSceneStreamer::new(config(3, 3, 1), regions).expect("streamer");
    let mut host = Scene::new();

    let report = streamer.pump(&mut host, [0, 0, 0]);
    assert_eq!(keys(&report.loaded), ["a", "b", "c"]);
    assert_eq!(streamer.resident(), 3);
    assert_eq!(host.len(), 6);

    // At x=2000 distances are a=1900, b=1800, c=1700, all beyond unload; the
    // worst rank (farthest first) is unloaded first.
    let report = streamer.pump(&mut host, [2_000, 0, 0]);
    assert_eq!(keys(&report.unloaded), ["a"]);
    assert_eq!(keys(&report.pending_unloads), ["b", "c"]);
    assert_eq!(streamer.resident(), 2);
    assert_eq!(streamer.loaded_keys(), ["b", "c"]);
    assert_eq!(host.len(), 4);

    let report = streamer.pump(&mut host, [2_000, 0, 0]);
    assert_eq!(keys(&report.unloaded), ["b"]);
    assert_eq!(keys(&report.pending_unloads), ["c"]);
    assert_eq!(streamer.resident(), 1);
    assert_eq!(host.len(), 2);

    let report = streamer.pump(&mut host, [2_000, 0, 0]);
    assert_eq!(keys(&report.unloaded), ["c"]);
    assert!(report.pending_unloads.is_empty());
    assert_eq!(streamer.resident(), 0);
    assert_eq!(host.len(), 0);

    let report = streamer.pump(&mut host, [2_000, 0, 0]);
    assert!(
        report.loaded.is_empty() && report.unloaded.is_empty() && report.pending_unloads.is_empty()
    );
}

#[test]
fn zero_load_and_unload_budgets_disable_that_action() {
    let dir = TempDir::new("zero-budget");
    let scene_a = dir.write_scene("a.trit", &multi_root_scene("a", 1));
    let scene_b = dir.write_scene("b.trit", &multi_root_scene("b", 1));

    // max_loads_per_pump == 0: nothing loads, candidates remain pending.
    let regions = vec![
        region("a", &scene_a, [100, 0, 0], 1_000, 2_000, 1),
        region("b", &scene_b, [200, 0, 0], 1_000, 2_000, 0),
    ];
    let mut streamer = GenericSceneStreamer::new(config(2, 0, 2), regions).expect("streamer");
    let mut host = Scene::new();
    for _ in 0..3 {
        let report = streamer.pump(&mut host, [0, 0, 0]);
        assert!(
            report.loaded.is_empty() && report.unloaded.is_empty() && report.failures.is_empty()
        );
        assert_eq!(keys(&report.pending_loads), ["a", "b"]);
        assert_eq!(streamer.resident(), 0);
        assert_eq!(host.len(), 0);
    }

    // max_unloads_per_pump == 0: residents beyond the unload radius stay, pending.
    let regions = vec![region("a", &scene_a, [0, 0, 0], 1_000, 2_000, 0)];
    let mut streamer = GenericSceneStreamer::new(config(1, 2, 0), regions).expect("streamer");
    let mut host = Scene::new();
    let report = streamer.pump(&mut host, [0, 0, 0]);
    assert_eq!(keys(&report.loaded), ["a"]);
    let roots = streamer.roots("a").expect("roots").to_vec();
    for _ in 0..3 {
        let report = streamer.pump(&mut host, [10_000, 0, 0]);
        assert!(report.loaded.is_empty() && report.unloaded.is_empty());
        assert_eq!(keys(&report.pending_unloads), ["a"]);
        assert_eq!(streamer.roots("a"), Some(roots.as_slice()));
        assert_eq!(host.len(), 2);
    }
    // Back inside the unload radius: no longer an unload candidate.
    let report = streamer.pump(&mut host, [1_500, 0, 0]);
    assert!(report.unloaded.is_empty() && report.pending_unloads.is_empty());
    assert_eq!(streamer.roots("a"), Some(roots.as_slice()));

    // With max_unloads_per_pump == 0 a better newcomer cannot trigger a capacity
    // eviction either: the slot is never freed in this pump.
    let better = dir.write_scene("better.trit", &multi_root_scene("better", 1));
    let regions = vec![
        region("old", &scene_a, [0, 0, 0], 500, 5_000, 0),
        region("new", &better, [1_000, 0, 0], 500, 5_000, 5),
    ];
    let mut streamer = GenericSceneStreamer::new(config(1, 4, 0), regions).expect("streamer");
    let mut host = Scene::new();
    let report = streamer.pump(&mut host, [0, 0, 0]);
    assert_eq!(keys(&report.loaded), ["old"]);
    let old_roots = streamer.roots("old").expect("roots").to_vec();
    let report = streamer.pump(&mut host, [1_000, 0, 0]);
    assert!(report.loaded.is_empty() && report.unloaded.is_empty());
    assert_eq!(keys(&report.pending_unloads), ["old"]);
    assert_eq!(keys(&report.pending_loads), ["new"]);
    assert_eq!(streamer.roots("old"), Some(old_roots.as_slice()));
    assert!(!streamer.is_loaded("new"));
    assert_eq!(host.len(), 2);
}

#[test]
fn capacity_evicts_worst_and_best_newcomer_takes_the_slot_in_the_same_pump() {
    let dir = TempDir::new("capacity");
    let (mut host, base_root, base_child) = base_host();
    let before = base_snapshot(&host, base_root, base_child);
    let base_len = host.len();
    let regions = vec![
        region(
            "a",
            &dir.write_scene("a.trit", &multi_root_scene("a", 1)),
            [0, 0, 0],
            500,
            5_000,
            0,
        ),
        region(
            "b",
            &dir.write_scene("b.trit", &multi_root_scene("b", 1)),
            [1_400, 0, 0],
            500,
            5_000,
            5,
        ),
        region(
            "c",
            &dir.write_scene("c.trit", &multi_root_scene("c", 1)),
            [1_000, 0, 0],
            500,
            5_000,
            -1,
        ),
    ];
    let mut streamer = GenericSceneStreamer::new(config(1, 4, 4), regions).expect("streamer");

    // Only "a" is in range at the origin.
    let report = streamer.pump(&mut host, [0, 0, 0]);
    assert_eq!(keys(&report.loaded), ["a"]);
    assert!(report.pending_loads.is_empty());
    let old_roots = streamer.roots("a").expect("roots").to_vec();
    assert_eq!(host.len(), base_len + 2);

    // Move to x=1000: "a" is still a wanted resident (hysteresis band); "b"
    // (priority 5) and "c" (priority -1) enter their load radii. "b" takes the
    // only slot, "a" is evicted before the load, "c" stays pending.
    let report = streamer.pump(&mut host, [1_000, 0, 0]);
    assert_eq!(keys(&report.unloaded), ["a"]);
    assert_eq!(keys(&report.loaded), ["b"]);
    assert_eq!(keys(&report.pending_loads), ["c"]);
    assert!(report.failures.is_empty());
    assert_eq!(streamer.resident(), 1);
    assert_eq!(streamer.loaded_keys(), ["b"]);
    assert_eq!(host.len(), base_len + 2);
    assert_base_intact(&host, base_root, base_child, &before);
    for root in &old_roots {
        assert!(!host.contains(*root));
    }
    let b_roots = streamer.roots("b").expect("roots").to_vec();
    for &root in &b_roots {
        assert!(host.contains(root));
    }
    assert_eq!(
        host_names(&host),
        ["b-child-0", "b-root-0", "host-child", "host-root"]
    );

    // A step outside "c"'s radius: nothing changes.
    let report = streamer.pump(&mut host, [1_000, 600, 0]);
    assert!(
        report.loaded.is_empty() && report.unloaded.is_empty() && report.pending_loads.is_empty()
    );
    assert_eq!(streamer.roots("b"), Some(b_roots.as_slice()));
}

#[test]
fn capacity_tie_breaks_by_key_and_a_closer_newcomer_can_evict() {
    let dir = TempDir::new("ties");
    let regions = vec![
        region(
            "a",
            &dir.write_scene("a.trit", &multi_root_scene("a", 1)),
            [0, 0, 0],
            550,
            5_000,
            0,
        ),
        region(
            "b",
            &dir.write_scene("b.trit", &multi_root_scene("b", 1)),
            [1_000, 0, 0],
            500,
            5_000,
            0,
        ),
    ];
    let mut streamer = GenericSceneStreamer::new(config(1, 2, 2), regions).expect("streamer");
    let mut host = Scene::new();

    let report = streamer.pump(&mut host, [0, 0, 0]);
    assert_eq!(keys(&report.loaded), ["a"]);
    let a_roots = streamer.roots("a").expect("roots").to_vec();

    // At x=500 both are 500 away: equal priority and distance, so key "a" < "b"
    // keeps "a" and leaves "b" pending.
    let report = streamer.pump(&mut host, [500, 0, 0]);
    assert!(report.loaded.is_empty() && report.unloaded.is_empty());
    assert_eq!(keys(&report.pending_loads), ["b"]);
    assert_eq!(streamer.roots("a"), Some(a_roots.as_slice()));

    // At x=600 "b" (400 away) strictly outranks "a" (600 away, in hysteresis).
    let report = streamer.pump(&mut host, [600, 0, 0]);
    assert_eq!(keys(&report.unloaded), ["a"]);
    assert_eq!(keys(&report.loaded), ["b"]);
    assert!(
        report.pending_loads.is_empty(),
        "a is outside its load radius"
    );
    assert_eq!(streamer.resident(), 1);
    assert_eq!(host.len(), 2);
    for root in &a_roots {
        assert!(!host.contains(*root));
    }
    let b_roots = streamer.roots("b").expect("roots");
    assert_eq!(b_roots.len(), 1);
    assert!(host.contains(b_roots[0]));
    assert!(!a_roots.contains(&b_roots[0]));
}

#[test]
fn external_removal_cleans_remaining_roots_skips_reload_and_recovers_next_pump() {
    let dir = TempDir::new("external");
    let (mut host, base_root, base_child) = base_host();
    let before = base_snapshot(&host, base_root, base_child);
    let base_len = host.len();
    let scenes = vec![
        region(
            "a",
            &dir.write_scene("a.trit", &multi_root_scene("a", 3)),
            [0, 0, 0],
            1_000,
            2_000,
            0,
        ),
        region(
            "b",
            &dir.write_scene("b.trit", &multi_root_scene("b", 1)),
            [0, 0, 0],
            1_000,
            2_000,
            0,
        ),
    ];
    let mut streamer = GenericSceneStreamer::new(config(2, 2, 2), scenes).expect("streamer");

    let report = streamer.pump(&mut host, [0, 0, 0]);
    assert_eq!(keys(&report.loaded), ["a", "b"]);
    assert_eq!(host.len(), base_len + 6 + 2);
    let a_roots = streamer.roots("a").expect("roots").to_vec();
    let b_roots = streamer.roots("b").expect("roots").to_vec();
    assert_eq!(a_roots.len(), 3);
    assert_eq!(b_roots.len(), 1);

    // The caller removes one of "a"'s roots behind the streamer's back.
    assert!(host.despawn(a_roots[0]));
    assert!(!host.contains(a_roots[0]));
    assert!(host.contains(a_roots[1]));
    assert!(host.contains(a_roots[2]));

    // Next pump detects it, drops "a"'s mapping, cleans up its remaining roots,
    // reports the untouched mapping "b" as still loaded, and does not reload "a"
    // in this pump.
    let report = streamer.pump(&mut host, [0, 0, 0]);
    assert_eq!(keys(&report.external_removals), ["a"]);
    assert!(report.loaded.is_empty() && report.unloaded.is_empty() && report.failures.is_empty());
    assert_eq!(keys(&report.pending_loads), ["a"]);
    assert!(!streamer.is_loaded("a"));
    assert!(streamer.roots("a").is_none());
    assert!(streamer.mapping("a").is_none());
    assert!(streamer.is_loaded("b"));
    assert_eq!(streamer.roots("b"), Some(b_roots.as_slice()));
    assert_eq!(streamer.resident(), 1);
    for root in &a_roots[1..] {
        assert!(!host.contains(*root), "remaining roots are cleaned up");
    }
    for &root in &b_roots {
        assert!(host.contains(root));
    }
    assert_eq!(host.len(), base_len + 2);
    assert_base_intact(&host, base_root, base_child, &before);

    // The following pump reloads "a" with a fresh mapping while "b" stays.
    let report = streamer.pump(&mut host, [0, 0, 0]);
    assert_eq!(keys(&report.loaded), ["a"]);
    assert!(report.external_removals.is_empty());
    assert_eq!(streamer.resident(), 2);
    assert_eq!(host.len(), base_len + 6 + 2);
    let new_a_roots = streamer.roots("a").expect("roots").to_vec();
    assert_eq!(new_a_roots.len(), 3);
    for &root in &new_a_roots {
        assert!(host.contains(root));
        assert!(!a_roots.contains(&root), "fresh entity ids on reload");
    }
    assert_eq!(streamer.roots("b"), Some(b_roots.as_slice()));
    assert_base_intact(&host, base_root, base_child, &before);
}

#[test]
fn bad_files_fail_once_without_spinning_and_recover_on_retry_or_leaving_radius() {
    let dir = TempDir::new("failures");
    let missing = dir.path("missing.trit");
    let bad = dir.write_bytes("bad.trit", b"not a scene file\n");
    let good_b = dir.write_scene("b.trit", &multi_root_scene("b", 1));
    let good_d = dir.write_scene("d.trit", &multi_root_scene("d", 1));

    let regions = vec![
        region("a-missing", &missing, [0, 0, 0], 1_000, 2_000, 40),
        region("b-good", &good_b, [0, 0, 0], 1_000, 2_000, 30),
        region("c-bad", &bad, [0, 0, 0], 1_000, 2_000, 20),
        region("d-good", &good_d, [0, 0, 0], 1_000, 2_000, 10),
    ];
    let mut streamer = GenericSceneStreamer::new(config(3, 10, 10), regions).expect("streamer");
    let mut host = Scene::new();

    let report = streamer.pump(&mut host, [0, 0, 0]);
    assert_eq!(keys(&report.loaded), ["b-good", "d-good"]);
    assert_eq!(failure_keys(&report), ["a-missing", "c-bad"]);
    assert!(report
        .failures
        .iter()
        .all(|f| f.action == StreamAction::Load));
    assert!(matches!(
        &report.failures[0].error,
        GenericStreamError::Io(error) if error.kind() == io::ErrorKind::NotFound
    ));
    assert!(matches!(
        &report.failures[1].error,
        GenericStreamError::Scene(SceneError::Parse { line: 1, .. })
    ));
    assert!(report.pending_loads.is_empty());
    assert_eq!(
        streamer.resident(),
        2,
        "failures take neither capacity nor mapping"
    );
    assert!(!streamer.is_loaded("a-missing") && !streamer.is_loaded("c-bad"));
    assert_eq!(host.len(), 4);
    assert_eq!(streamer.failed_keys(), ["a-missing", "c-bad"]);

    // Same observer: failed regions are not retried, so no per-frame spin.
    for _ in 0..3 {
        let report = streamer.pump(&mut host, [0, 0, 0]);
        assert!(
            report.loaded.is_empty() && report.unloaded.is_empty() && report.failures.is_empty()
        );
        assert!(
            report.pending_loads.is_empty(),
            "failed regions are not pending"
        );
        assert_eq!(streamer.resident(), 2);
        assert_eq!(host.len(), 4);
    }

    // Repairing the file does not help while the region is still failed.
    fs::write(&bad, multi_root_scene("c", 1).to_text()).expect("repair scene");
    let report = streamer.pump(&mut host, [0, 0, 0]);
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
    let report = streamer.pump(&mut host, [0, 0, 0]);
    assert_eq!(keys(&report.loaded), ["c-bad"]);
    assert!(report.failures.is_empty());
    assert_eq!(streamer.resident(), 3);
    assert_eq!(host.len(), 6);
    assert_eq!(streamer.failed_keys(), ["a-missing"]);
    assert_eq!(
        host_names(&host),
        [
            "b-child-0",
            "b-root-0",
            "c-child-0",
            "c-root-0",
            "d-child-0",
            "d-root-0"
        ]
    );

    // Leaving the load radius re-arms the still-broken region without attempting it.
    let report = streamer.pump(&mut host, [5_000, 0, 0]);
    assert_eq!(keys(&report.unloaded), ["d-good", "c-bad", "b-good"]);
    assert!(
        report.failures.is_empty(),
        "out of range, nothing is attempted"
    );
    assert_eq!(streamer.resident(), 0);
    assert_eq!(host.len(), 0);
    assert!(
        streamer.failed_keys().is_empty(),
        "a-missing left its load radius"
    );

    // Coming back attempts a-missing once more, next to the good scenes.
    let report = streamer.pump(&mut host, [0, 0, 0]);
    assert_eq!(keys(&report.loaded), ["b-good", "c-bad", "d-good"]);
    assert_eq!(failure_keys(&report), ["a-missing"]);
    assert!(report.pending_loads.is_empty());
    assert_eq!(streamer.resident(), 3);
    assert_eq!(streamer.failed_keys(), ["a-missing"]);
}

#[test]
fn oversized_directory_missing_and_empty_files_are_typed_errors() {
    let dir = TempDir::new("io-errors");
    let missing = dir.path("missing.trit");
    let folder = dir.path("folder.trit");
    fs::create_dir(&folder).expect("create directory");
    // A sparse file bigger than the limit: metadata rejects it before any read.
    let huge = dir.path("huge.trit");
    {
        let file = fs::File::create(&huge).expect("create huge");
        file.set_len(MAX_GENERIC_SCENE_BYTES + 1)
            .expect("set length");
    }
    let empty = dir.write_bytes("empty.trit", b"");
    let bad = dir.write_bytes("bad.trit", b"not a scene file\n");
    let good = dir.write_scene("good.trit", &multi_root_scene("good", 1));

    let regions = vec![
        region("huge", &huge, [0, 0, 0], 1_000, 2_000, 50),
        region("missing", &missing, [0, 0, 0], 1_000, 2_000, 40),
        region("folder", &folder, [0, 0, 0], 1_000, 2_000, 30),
        region("empty", &empty, [0, 0, 0], 1_000, 2_000, 25),
        region("bad", &bad, [0, 0, 0], 1_000, 2_000, 20),
        region("good", &good, [0, 0, 0], 1_000, 2_000, 10),
    ];
    let mut streamer = GenericSceneStreamer::new(config(4, 10, 10), regions).expect("streamer");
    let mut host = Scene::new();

    let report = streamer.pump(&mut host, [0, 0, 0]);
    assert_eq!(keys(&report.loaded), ["good"]);
    assert_eq!(
        failure_keys(&report),
        ["huge", "missing", "folder", "empty", "bad"]
    );
    assert!(report
        .failures
        .iter()
        .all(|f| f.action == StreamAction::Load && std::error::Error::source(f).is_some()));
    assert!(matches!(
        &report.failures[0].error,
        GenericStreamError::TooLarge { bytes, limit }
            if *bytes == MAX_GENERIC_SCENE_BYTES + 1 && *limit == MAX_GENERIC_SCENE_BYTES
    ));
    assert!(std::error::Error::source(&report.failures[0].error).is_none());
    assert!(matches!(
        &report.failures[1].error,
        GenericStreamError::Io(error) if error.kind() == io::ErrorKind::NotFound
    ));
    match &report.failures[2].error {
        GenericStreamError::Io(error) => {
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
            assert!(error.to_string().to_lowercase().contains("directory"));
        }
        other => panic!("folder: expected Io, got {other:?}"),
    }
    assert!(matches!(
        &report.failures[3].error,
        GenericStreamError::Scene(SceneError::Parse { line: 1, message })
            if message.contains("header")
    ));
    assert!(matches!(
        &report.failures[4].error,
        GenericStreamError::Scene(SceneError::Parse { line: 1, .. })
    ));
    assert!(std::error::Error::source(&report.failures[4].error).is_some());
    let display = format!("{}", report.failures[0]);
    assert!(display.contains("load `huge`"));
    assert!(display.contains("exceeds the limit"));

    assert_eq!(streamer.resident(), 1);
    assert_eq!(host.len(), 2);
    assert_eq!(
        streamer.failed_keys(),
        ["bad", "empty", "folder", "huge", "missing"]
    );

    // Bad files do not spin on the next pump.
    let report = streamer.pump(&mut host, [0, 0, 0]);
    assert!(report.loaded.is_empty() && report.failures.is_empty());
    assert_eq!(host.len(), 2);
}

#[test]
fn empty_file_fails_while_empty_scene_document_loads_with_no_roots() {
    let dir = TempDir::new("empty-scene");
    let empty_file = dir.write_bytes("empty-file.trit", b"");
    let empty_document = dir.write_scene("empty-doc.trit", &Scene::new());

    let regions = vec![
        region("empty-file", &empty_file, [0, 0, 0], 1_000, 2_000, 20),
        region("empty-doc", &empty_document, [0, 0, 0], 1_000, 2_000, 10),
    ];
    let mut streamer = GenericSceneStreamer::new(config(2, 2, 2), regions).expect("streamer");
    let mut host = Scene::new();

    let report = streamer.pump(&mut host, [0, 0, 0]);
    assert_eq!(keys(&report.loaded), ["empty-doc"]);
    assert_eq!(failure_keys(&report), ["empty-file"]);
    assert!(matches!(
        &report.failures[0].error,
        GenericStreamError::Scene(SceneError::Parse { line: 1, .. })
    ));
    assert!(streamer.is_loaded("empty-doc"));
    assert_eq!(streamer.roots("empty-doc"), Some([].as_slice()));
    assert!(streamer.mapping("empty-doc").expect("mapping").is_empty());
    assert_eq!(streamer.resident(), 1);
    assert_eq!(host.len(), 0, "empty scene document adds no entities");

    // The empty document still unloads cleanly when leaving the unload radius.
    let report = streamer.pump(&mut host, [3_000, 0, 0]);
    assert_eq!(keys(&report.unloaded), ["empty-doc"]);
    assert_eq!(streamer.resident(), 0);
    assert_eq!(host.len(), 0);
    // Leaving the load radius re-arms the failed empty file.
    assert!(streamer.failed_keys().is_empty());

    // Repair the empty file and come back: both regions load.
    fs::write(&empty_file, multi_root_scene("repaired", 1).to_text()).expect("repair");
    let report = streamer.pump(&mut host, [0, 0, 0]);
    assert_eq!(keys(&report.loaded), ["empty-file", "empty-doc"]);
    assert!(report.failures.is_empty());
    assert_eq!(streamer.resident(), 2);
    assert_eq!(host.len(), 2);
    let repaired_roots = streamer.roots("empty-file").expect("roots");
    assert_eq!(repaired_roots.len(), 1);
    assert!(host.contains(repaired_roots[0]));
    assert_eq!(streamer.roots("empty-doc"), Some([].as_slice()));
}

#[test]
fn compose_failure_is_isolated_and_consumes_no_budget_or_capacity() {
    let dir = TempDir::new("compose-fail");
    let big_path = dir.write_scene("big.trit", &multi_root_scene("big", 2));
    let small_path = dir.write_scene("small.trit", &multi_root_scene("small", 1));

    // Host cap 3: base 1 + small 2 = 3 fits; base 1 + big 4 = 5 does not.
    let limits = SceneLimits {
        max_entities: 3,
        ..SceneLimits::default()
    };
    let mut host = Scene::with_limits(limits);
    let base = host.spawn_named("host-root").expect("base");
    let mut streamer = GenericSceneStreamer::new(
        config(2, 10, 10),
        vec![
            region("big", &big_path, [0, 0, 0], 1_000, 2_000, 10),
            region("small", &small_path, [0, 0, 0], 1_000, 2_000, 0),
        ],
    )
    .expect("streamer");

    let report = streamer.pump(&mut host, [0, 0, 0]);
    assert_eq!(keys(&report.loaded), ["small"]);
    assert_eq!(report.failures.len(), 1);
    assert_eq!(report.failures[0].key, "big");
    assert_eq!(report.failures[0].action, StreamAction::Load);
    assert!(matches!(
        report.failures[0].error,
        GenericStreamError::Scene(SceneError::LimitExceeded {
            what: "entities",
            limit: 3
        })
    ));
    assert_eq!(streamer.failed_keys(), ["big"]);
    assert_eq!(streamer.resident(), 1);
    assert_eq!(host.len(), 3);
    assert!(host.contains(base));
    assert!(host_names(&host)
        .iter()
        .all(|name| !name.starts_with("big")));

    // Failed compose is not retried while in range; the loaded region is stable.
    let report = streamer.pump(&mut host, [0, 0, 0]);
    assert!(report.loaded.is_empty() && report.unloaded.is_empty() && report.failures.is_empty());
    assert_eq!(host.len(), 3);

    // Leaving the load radius re-arms the failed region as idle.
    let report = streamer.pump(&mut host, [5_000, 0, 0]);
    assert_eq!(keys(&report.unloaded), ["small"]);
    assert!(report.failures.is_empty());
    assert!(streamer.failed_keys().is_empty());
    assert_eq!(host.len(), 1);

    // Coming back attempts the failed region again; it still fails without
    // touching the host, while the fitting region loads normally.
    let report = streamer.pump(&mut host, [0, 0, 0]);
    assert_eq!(keys(&report.loaded), ["small"]);
    assert_eq!(failure_keys(&report), ["big"]);
    assert!(matches!(
        report.failures[0].error,
        GenericStreamError::Scene(SceneError::LimitExceeded {
            what: "entities",
            limit: 3
        })
    ));
    assert_eq!(host.len(), 3);
    assert_eq!(
        host_names(&host),
        ["host-root", "small-child-0", "small-root-0"]
    );
}

#[test]
fn unload_all_cleans_stale_and_owned_roots_ignores_budgets_and_allows_reload() {
    let dir = TempDir::new("unload-all");
    let scene_a = dir.write_scene("a.trit", &multi_root_scene("a", 2));
    let scene_b = dir.write_scene("b.trit", &multi_root_scene("b", 1));
    let missing = dir.path("missing.trit");
    let (mut host, base_root, base_child) = base_host();
    let before = base_snapshot(&host, base_root, base_child);
    let base_len = host.len();

    let regions = vec![
        region("bad", &missing, [0, 0, 0], 1_000, 2_000, 5),
        region("a", &scene_a, [0, 0, 0], 1_000, 2_000, 0),
        region("b", &scene_b, [0, 0, 0], 1_000, 2_000, -1),
    ];
    // Normal pumps can load but cannot unload.
    let mut streamer = GenericSceneStreamer::new(config(3, 10, 0), regions).expect("streamer");

    let report = streamer.pump(&mut host, [0, 0, 0]);
    assert_eq!(keys(&report.loaded), ["a", "b"]);
    assert_eq!(failure_keys(&report), ["bad"]);
    assert_eq!(streamer.resident(), 2);
    assert_eq!(streamer.failed_keys(), ["bad"]);
    assert_eq!(host.len(), base_len + 4 + 2);
    let a_roots = streamer.roots("a").expect("roots").to_vec();
    let b_roots = streamer.roots("b").expect("roots").to_vec();

    // Remove one root of "a" externally, then tear everything down.
    assert!(host.despawn(a_roots[0]));
    let report = streamer.unload_all(&mut host);
    assert_eq!(keys(&report.external_removals), ["a"]);
    assert_eq!(keys(&report.unloaded), ["b"]);
    assert!(report.failures.is_empty());
    assert!(report.loaded.is_empty());
    assert!(report.pending_loads.is_empty() && report.pending_unloads.is_empty());
    assert_eq!(streamer.resident(), 0);
    assert!(streamer.loaded_keys().is_empty());
    assert!(
        streamer.failed_keys() == ["bad"],
        "unload_all keeps the failed memory"
    );
    assert_eq!(host.len(), base_len);
    assert_base_intact(&host, base_root, base_child, &before);
    for root in a_roots.iter().chain(b_roots.iter()) {
        assert!(!host.contains(*root));
    }

    // An empty teardown reports nothing and still touches nothing.
    let report = streamer.unload_all(&mut host);
    assert!(report.unloaded.is_empty() && report.external_removals.is_empty());
    assert!(report.failures.is_empty());
    assert_eq!(host.len(), base_len);
    assert_eq!(streamer.failed_keys(), ["bad"]);

    // Reload (retrying the missing region fails again, consuming no slot).
    assert!(streamer.retry("bad"));
    let report = streamer.pump(&mut host, [0, 0, 0]);
    assert_eq!(keys(&report.loaded), ["a", "b"]);
    assert_eq!(failure_keys(&report), ["bad"]);
    assert_eq!(streamer.resident(), 2);
    assert_eq!(host.len(), base_len + 6);

    // Normal pumps cannot unload (budget 0): pending_unloads is worst-first.
    let report = streamer.pump(&mut host, [5_000, 0, 0]);
    assert!(report.unloaded.is_empty());
    assert_eq!(keys(&report.pending_unloads), ["b", "a"]);
    assert_eq!(streamer.resident(), 2);

    // unload_all ignores max_unloads_per_pump = 0 and removes in registration order.
    let report = streamer.unload_all(&mut host);
    assert_eq!(keys(&report.unloaded), ["a", "b"]);
    assert!(report.external_removals.is_empty() && report.failures.is_empty());
    assert_eq!(streamer.resident(), 0);
    assert_eq!(host.len(), base_len);
    assert_base_intact(&host, base_root, base_child, &before);

    // Re-entering reloads both regions cleanly.
    let report = streamer.pump(&mut host, [0, 0, 0]);
    assert_eq!(keys(&report.loaded), ["a", "b"]);
    assert_eq!(streamer.resident(), 2);
    assert_eq!(host.len(), base_len + 6);
    assert_base_intact(&host, base_root, base_child, &before);
}

#[test]
fn extreme_coordinates_saturate_and_keep_exact_max_radius_boundaries() {
    let dir = TempDir::new("extreme");
    let scene = dir.write_scene("a.trit", &multi_root_scene("a", 1));
    let max_radius = i64::MAX as u64;

    // Saturated distance over the full i64 cube is beyond any valid radius.
    let mut streamer = GenericSceneStreamer::new(
        config(1, 2, 2),
        vec![region("a", &scene, [i64::MIN; 3], 1_000, 2_000, 0)],
    )
    .expect("streamer");
    let mut host = Scene::new();
    let report = streamer.pump(&mut host, [i64::MAX; 3]);
    assert!(report.loaded.is_empty() && report.pending_loads.is_empty());
    assert_eq!(host.len(), 0);
    let report = streamer.pump(&mut host, [i64::MIN; 3]);
    assert_eq!(keys(&report.loaded), ["a"]);
    assert_eq!(host.len(), 2);
    let report = streamer.pump(&mut host, [i64::MAX; 3]);
    assert_eq!(keys(&report.unloaded), ["a"]);
    assert_eq!(host.len(), 0);

    // radius = i64::MAX: exactly (i64::MAX)^2 is inside, one millimetre more is not.
    let mut streamer = GenericSceneStreamer::new(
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
    let mut host = Scene::new();
    let report = streamer.pump(&mut host, [i64::MAX, 0, 0]);
    assert!(
        report.loaded.is_empty(),
        "delta 2^64-1 squared saturates past radius^2"
    );
    let report = streamer.pump(&mut host, [-1, 0, 0]);
    assert_eq!(
        keys(&report.loaded),
        ["a"],
        "delta i64::MAX is exactly on the radius"
    );
    assert_eq!(host.len(), 2);
    let report = streamer.pump(&mut host, [-2, 0, 0]);
    assert!(report.unloaded.is_empty(), "still just inside the radius");
    assert_eq!(host.len(), 2);
    let report = streamer.pump(&mut host, [0, 0, 0]);
    assert_eq!(
        keys(&report.unloaded),
        ["a"],
        "delta 2^63 is one past the radius"
    );
    assert_eq!(host.len(), 0);
}
