//! Shared helpers for the `trit-qa` integration tests.
//!
//! - [`TempDir`]: unique directory under [`std::env::temp_dir`] that removes
//!   itself on drop. Nothing in the tests hard-codes a drive letter; the
//!   quality script points `TMP`/`TEMP` at the fast disk instead.
//! - `golden_*` builders: deterministic construction of every golden
//!   compatibility fixture through the real public APIs. `tests/golden.rs`
//!   checks that the checked-in fixture files equal these builders' canonical
//!   output, and regenerates the files when run with `TRIT_QA_BLESS=1`.

#![allow(dead_code)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use trit_anim::{
    AnimationClip, Interpolation, Keyframe, KeyframeValue, Marker, Track, TrackProperty,
    TrackTarget,
};
use trit_assets::{ProjectAsset, ProjectConfig};
use trit_cook::{
    AssetGuid, ContentHash, CookBundle, CookEntry, CookManifest, CookedArtifact, ImporterId,
};
use trit_qa::migration::FormatFamily;
use trit_replay::{SceneRuntimeReplay, SceneRuntimeReplayRecorder};
use trit_save::SceneRuntimeSaveLibrary;
use trit_scene::{
    diff_scenes, ComponentRegistry, ComponentSchema, ComponentValue, EntityId, Prefab,
    PrefabLibrary, Scene, SceneDiff, Transform, Q30_ONE,
};
use trit_scene_runtime::{
    EventFilter, SceneQuery, SceneRuntime, SceneRuntimeCheckpoint, Stage, SystemContext,
    SystemError, Timer,
};

/// Fixed step of the golden runtime (16 ms, exactly representable in integers).
pub const GOLDEN_FIXED_DT_NS: u64 = 16_000_000;

/// Slot used by the golden runtime save container.
pub const GOLDEN_SAVE_SLOT: &str = "slot_1";

/// Label stored in the golden runtime save container.
pub const GOLDEN_SAVE_LABEL: &str = "golden 存档 ✨";

/// Asset GUID `0x11..` used by the golden cook fixtures.
pub const GUID_A: AssetGuid = AssetGuid::from_bytes([0x11; 16]);
/// Asset GUID `0x22..` used by the golden cook fixtures.
pub const GUID_B: AssetGuid = AssetGuid::from_bytes([0x22; 16]);
/// Asset GUID `0x33..` used by the golden cook fixtures.
pub const GUID_C: AssetGuid = AssetGuid::from_bytes([0x33; 16]);

/// Frozen scene fixture (`trit-scene 1`).
pub const SCENE_V1: &str = include_str!("../fixtures/scene_v1.scene");
/// Frozen prefab fixture (`trit-prefab 1`).
pub const PREFAB_V1: &str = include_str!("../fixtures/prefab_v1.prefab");
/// Frozen prefab library fixture (`trit-prefab-lib 1`).
pub const PREFAB_LIB_V1: &str = include_str!("../fixtures/prefab_lib_v1.prefablib");
/// Frozen component schema fixture (`trit-component-schema 1`).
pub const SCHEMA_V1: &str = include_str!("../fixtures/schema_v1.schema");
/// Frozen scene diff fixture (`trit-scene-diff 1`).
pub const SCENE_DIFF_V1: &str = include_str!("../fixtures/scene_diff_v1.diff");
/// Frozen animation clip fixture (`trit-anim-clip 1`).
pub const ANIM_CLIP_V1: &str = include_str!("../fixtures/anim_clip_v1.anim");
/// Frozen cook project fixture (`trit-cook-project 1`).
pub const COOK_PROJECT_V1: &str = include_str!("../fixtures/cook_project_v1.project");
/// Frozen cook manifest fixture (`trit-cook-manifest 1`).
pub const COOK_MANIFEST_V1: &str = include_str!("../fixtures/cook_manifest_v1.manifest");
/// Frozen cook bundle fixture (`trit-cook-bundle 1`).
pub const COOK_BUNDLE_V1: &str = include_str!("../fixtures/cook_bundle_v1.bundle");
/// Frozen runtime checkpoint fixture (`trit-scene-runtime-checkpoint 1`).
pub const RUNTIME_CHECKPOINT_V1: &str =
    include_str!("../fixtures/runtime_checkpoint_v1.checkpoint");
/// Current runtime checkpoint fixture (`trit-scene-runtime-checkpoint 2`).
pub const RUNTIME_CHECKPOINT_V2: &str =
    include_str!("../fixtures/runtime_checkpoint_v2.checkpoint");
/// Frozen runtime replay fixture (`TRITSCENERTREPLAY` + version `1`).
pub const RUNTIME_REPLAY_V1: &[u8] = include_bytes!("../fixtures/runtime_replay_v1.bin");
/// Frozen historical runtime save container fixture (`TRITRUNTIMESAVE 1`).
pub const RUNTIME_SAVE_V1: &[u8] = include_bytes!("../fixtures/runtime_save_v1.runtime.sav");
/// Current runtime save container fixture (`TRITRUNTIMESAVE 2`).
pub const RUNTIME_SAVE_V2: &[u8] = include_bytes!("../fixtures/runtime_save_v2.runtime.sav");

/// All frozen text fixtures as `(family, file name, canonical text)`.
pub const TEXT_FIXTURES: [(FormatFamily, &str, &str); 10] = [
    (FormatFamily::Scene, "scene_v1.scene", SCENE_V1),
    (FormatFamily::Prefab, "prefab_v1.prefab", PREFAB_V1),
    (
        FormatFamily::PrefabLibrary,
        "prefab_lib_v1.prefablib",
        PREFAB_LIB_V1,
    ),
    (FormatFamily::ComponentSchema, "schema_v1.schema", SCHEMA_V1),
    (FormatFamily::SceneDiff, "scene_diff_v1.diff", SCENE_DIFF_V1),
    (FormatFamily::AnimClip, "anim_clip_v1.anim", ANIM_CLIP_V1),
    (
        FormatFamily::CookProject,
        "cook_project_v1.project",
        COOK_PROJECT_V1,
    ),
    (
        FormatFamily::CookManifest,
        "cook_manifest_v1.manifest",
        COOK_MANIFEST_V1,
    ),
    (
        FormatFamily::CookBundle,
        "cook_bundle_v1.bundle",
        COOK_BUNDLE_V1,
    ),
    (
        FormatFamily::RuntimeCheckpoint,
        "runtime_checkpoint_v2.checkpoint",
        RUNTIME_CHECKPOINT_V2,
    ),
];

/// All frozen binary/container fixtures as `(family, file name, bytes)`.
pub const BINARY_FIXTURES: [(FormatFamily, &str, &[u8]); 2] = [
    (
        FormatFamily::SceneRuntimeSave,
        "runtime_save_v2.runtime.sav",
        RUNTIME_SAVE_V2,
    ),
    (
        FormatFamily::SceneReplayRuntime,
        "runtime_replay_v1.bin",
        RUNTIME_REPLAY_V1,
    ),
];

/// A unique temporary directory under [`std::env::temp_dir`], removed on drop.
pub struct TempDir {
    path: PathBuf,
}

impl TempDir {
    /// Creates a uniquely named directory tagged with `label`.
    pub fn new(label: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let base = std::env::temp_dir();
        for _ in 0..64 {
            let serial = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = base.join(format!("trit-qa-{label}-{}-{serial}", std::process::id()));
            match std::fs::create_dir(&path) {
                Ok(()) => return Self { path },
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!(
                    "could not create temporary directory {}: {error}",
                    path.display()
                ),
            }
        }
        panic!("could not create a unique temporary directory for {label}");
    }

    /// The directory path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Joins a relative path onto the directory.
    pub fn join(&self, relative: impl AsRef<Path>) -> PathBuf {
        self.path.join(relative)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// Golden scene: hierarchy of depth 3, unicode and escaped names, every
/// `ComponentValue` variant (`Null`, `Bool`, `Int`, `Float`, `Text`, `Vec3i`,
/// `List`, `Map`) and built-in `name`/`transform`/`visible` components.
///
/// Entity ids: 1 `world root` (root), 2 `player` (child of 1), 3 `crate`
/// (child of 1), 4 `weapon` (child of 2), 5 `spawn-point` (second root).
pub fn golden_scene() -> Scene {
    let mut scene = Scene::new();

    let root = scene.spawn();
    scene.set_name(root, "世界 root").unwrap();
    scene
        .set_transform(
            root,
            Transform::from_trs(
                [1000, -250, 3000],
                [0, 0, 0, Q30_ONE],
                [65_536, 65_536, 65_536],
            ),
        )
        .unwrap();
    scene.set_visible(root, true).unwrap();

    let player = scene.spawn();
    scene.set_parent(player, Some(root)).unwrap();
    scene
        .set_name(player, "player ✨ \"hero\"\nline2\ttab")
        .unwrap();
    scene
        .set_transform(
            player,
            Transform::from_trs([-12, 34, 56], [0, 0, 0, Q30_ONE], [131_072, 65_536, 65_536]),
        )
        .unwrap();
    scene.set_visible(player, false).unwrap();
    let mut stats = BTreeMap::new();
    stats.insert("alive".to_owned(), ComponentValue::Bool(true));
    stats.insert("anchor".to_owned(), ComponentValue::Vec3i([1, -2, 3]));
    stats.insert("health".to_owned(), ComponentValue::Int(100));
    stats.insert(
        "inventory".to_owned(),
        ComponentValue::List(vec![
            ComponentValue::Text("sword 剑".to_owned()),
            ComponentValue::Null,
            ComponentValue::Int(-3),
            ComponentValue::Float(0.25),
        ]),
    );
    stats.insert("speed".to_owned(), ComponentValue::Float(2.5));
    scene
        .set_component(player, "game.stats", ComponentValue::Map(stats))
        .unwrap();
    scene
        .set_component(player, "camera.follow", ComponentValue::Bool(true))
        .unwrap();

    let crate_entity = scene.spawn();
    scene.set_parent(crate_entity, Some(root)).unwrap();
    scene.set_name(crate_entity, "补给箱 crate").unwrap();
    scene
        .set_transform(crate_entity, Transform::from_translation([-400, 0, 125]))
        .unwrap();
    scene.set_visible(crate_entity, true).unwrap();
    scene
        .set_component(crate_entity, "physics.mass_kg", ComponentValue::Float(12.5))
        .unwrap();
    scene
        .set_component(
            crate_entity,
            "loot.table",
            ComponentValue::List(vec![
                ComponentValue::Text("coin".to_owned()),
                ComponentValue::Int(7),
            ]),
        )
        .unwrap();

    let weapon = scene.spawn();
    scene.set_parent(weapon, Some(player)).unwrap();
    scene.set_name(weapon, "剑/weapon").unwrap();
    scene
        .set_component(weapon, "item.damage", ComponentValue::Int(42))
        .unwrap();
    scene
        .set_component(weapon, "item.affix", ComponentValue::Null)
        .unwrap();

    let marker = scene.spawn();
    scene.set_name(marker, "spawn-point").unwrap();
    scene
        .set_component(marker, "spawn.radius_mm", ComponentValue::Int(750))
        .unwrap();
    scene
        .set_component(
            marker,
            "tags",
            ComponentValue::List(vec![ComponentValue::Text("start".to_owned())]),
        )
        .unwrap();

    scene
}

/// Golden prefab: the `player` subtree (`player` + `weapon`) captured from the
/// golden scene, with an escaped unicode prefab name.
pub fn golden_prefab() -> Prefab {
    let scene = golden_scene();
    Prefab::capture(&scene, EntityId(2), "player \"rig\" 玩家").unwrap()
}

/// Golden prefab library with two entries (`crate_small`, `player rig 玩家`).
pub fn golden_prefab_library() -> PrefabLibrary {
    let scene = golden_scene();
    let mut library = PrefabLibrary::new();
    library
        .add(Prefab::capture(&scene, EntityId(3), "crate_small").unwrap())
        .unwrap();
    library
        .add(Prefab::capture(&scene, EntityId(2), "player rig 玩家").unwrap())
        .unwrap();
    library
}

/// Golden component registry: the three built-ins plus every schema kind with
/// bounds, defaults and required flags.
pub fn golden_registry() -> ComponentRegistry {
    let mut registry = ComponentRegistry::with_builtins();
    registry
        .register(
            ComponentSchema::bool("camera.enabled")
                .unwrap()
                .with_default(ComponentValue::Bool(false))
                .unwrap(),
        )
        .unwrap();
    registry
        .register(
            ComponentSchema::int("game.health", 0, 1000)
                .unwrap()
                .with_default(ComponentValue::Int(100))
                .unwrap()
                .required(true),
        )
        .unwrap();
    registry
        .register(
            ComponentSchema::float("motion.friction", 0.0, 1.0)
                .unwrap()
                .with_default(ComponentValue::float(0.5).unwrap())
                .unwrap(),
        )
        .unwrap();
    registry
        .register(
            ComponentSchema::text("label.title", 64)
                .unwrap()
                .with_default(ComponentValue::Text("标题".to_owned()))
                .unwrap(),
        )
        .unwrap();
    registry
        .register(ComponentSchema::vec3i("bounds.size", Some(-1000), Some(1000)).unwrap())
        .unwrap();
    registry
        .register(ComponentSchema::any("custom.any").unwrap())
        .unwrap();
    registry
}

/// Target scene of the golden diff: derived from [`golden_scene`] by renaming
/// the root, adding/removing components, despawning the crate, spawning a
/// beacon (new `next_id`) and reordering the root's children.
pub fn golden_diff_target() -> Scene {
    let mut target = golden_scene();
    target.set_name(EntityId(1), "世界 root v2").unwrap();
    target
        .set_component(EntityId(2), "player.level", ComponentValue::Int(9))
        .unwrap();
    target
        .remove_component(EntityId(2), "camera.follow")
        .unwrap();
    target.despawn(EntityId(3));
    let beacon = target.spawn();
    assert_eq!(beacon, EntityId(6));
    target.set_name(beacon, "beacon").unwrap();
    target
        .set_transform(beacon, Transform::from_translation([0, 500, 0]))
        .unwrap();
    target
        .set_component(beacon, "light.radius_mm", ComponentValue::Int(1200))
        .unwrap();
    target.set_parent(EntityId(4), Some(EntityId(1))).unwrap();
    // Move `player` after `weapon` so the diff records a SetChildren op too.
    target.set_parent(EntityId(2), None).unwrap();
    target.set_parent(EntityId(2), Some(EntityId(1))).unwrap();
    target
}

/// Golden diff from [`golden_scene`] to [`golden_diff_target`].
pub fn golden_diff() -> SceneDiff {
    diff_scenes(&golden_scene(), &golden_diff_target())
}

/// Golden animation clip: transform tracks, component tracks of every allowed
/// keyframe value type, multiple interpolations, escaped names and markers.
pub fn golden_clip() -> AnimationClip {
    let duration_ns: u64 = 2_000_000_000;
    let hero = EntityId(2);
    let weapon = EntityId(4);
    let tracks = vec![
        Track::new(
            TrackTarget::new(hero, TrackProperty::Translation),
            vec![
                Keyframe::new(
                    0,
                    KeyframeValue::Vec3i([0, 0, 0]),
                    Interpolation::SmoothStep,
                ),
                Keyframe::new(
                    1_000_000_000,
                    KeyframeValue::Vec3i([1500, 0, 0]),
                    Interpolation::EaseInOut,
                ),
                Keyframe::new(
                    duration_ns,
                    KeyframeValue::Vec3i([1500, 800, -250]),
                    Interpolation::Linear,
                ),
            ],
        ),
        Track::new(
            TrackTarget::new(hero, TrackProperty::Rotation),
            vec![
                Keyframe::new(
                    0,
                    KeyframeValue::QuatQ30([0, 0, 0, Q30_ONE]),
                    Interpolation::Linear,
                ),
                Keyframe::new(
                    duration_ns,
                    KeyframeValue::QuatQ30([0, 0, 759_250_125, 759_250_125]),
                    Interpolation::Linear,
                ),
            ],
        ),
        Track::new(
            TrackTarget::new(hero, TrackProperty::Scale),
            vec![
                Keyframe::new(
                    0,
                    KeyframeValue::ScaleQ16([65_536, 65_536, 65_536]),
                    Interpolation::EaseOut,
                ),
                Keyframe::new(
                    duration_ns,
                    KeyframeValue::ScaleQ16([131_072, 131_072, 131_072]),
                    Interpolation::Linear,
                ),
            ],
        ),
        Track::new(
            TrackTarget::new(hero, TrackProperty::Component("game.health".to_owned())),
            vec![
                Keyframe::new(0, KeyframeValue::Int(100), Interpolation::Step),
                Keyframe::new(1_500_000_000, KeyframeValue::Int(40), Interpolation::Linear),
                Keyframe::new(duration_ns, KeyframeValue::Int(100), Interpolation::Linear),
            ],
        ),
        Track::new(
            TrackTarget::new(weapon, TrackProperty::Translation),
            vec![
                Keyframe::new(0, KeyframeValue::Vec3i([10, 20, 30]), Interpolation::Linear),
                Keyframe::new(
                    duration_ns,
                    KeyframeValue::Vec3i([-10, 60, 30]),
                    Interpolation::EaseIn,
                ),
            ],
        ),
        Track::new(
            TrackTarget::new(weapon, TrackProperty::Component("item.damage".to_owned())),
            vec![
                Keyframe::new(0, KeyframeValue::Int(42), Interpolation::Linear),
                Keyframe::new(duration_ns, KeyframeValue::Int(99), Interpolation::Linear),
            ],
        ),
        Track::new(
            TrackTarget::new(weapon, TrackProperty::Component("item.enabled".to_owned())),
            vec![
                Keyframe::new(0, KeyframeValue::Bool(false), Interpolation::Step),
                Keyframe::new(
                    duration_ns / 2,
                    KeyframeValue::Bool(true),
                    Interpolation::Linear,
                ),
            ],
        ),
        Track::new(
            TrackTarget::new(weapon, TrackProperty::Component("label.title".to_owned())),
            vec![
                Keyframe::new(
                    0,
                    KeyframeValue::Text("剑 \"alpha\"".to_owned()),
                    Interpolation::Step,
                ),
                Keyframe::new(
                    duration_ns,
                    KeyframeValue::Text("剑 \"omega\"".to_owned()),
                    Interpolation::Linear,
                ),
            ],
        ),
    ];
    let markers = vec![
        Marker::new(0, "start \"起\""),
        Marker::new(1_000_000_000, "mid"),
        Marker::new(duration_ns, "end"),
    ];
    AnimationClip::new("hero_attack \"v1\"", duration_ns, tracks, markers).unwrap()
}

/// Golden cook manifest: three assets (`GUID_A` text, `GUID_B` json depending
/// on A, `GUID_C` level depending on A and B) with deterministic hashes.
pub fn golden_manifest() -> CookManifest {
    let mut manifest = CookManifest::new();
    let text_importer = ImporterId::new("text").unwrap();
    let json_importer = ImporterId::new("json").unwrap();
    let level_importer = ImporterId::new("level").unwrap();
    let hello = "hello 世界\n";
    manifest
        .insert(CookEntry {
            guid: GUID_A,
            source_hash: ContentHash::of(hello.as_bytes()),
            importer: text_importer,
            importer_version: 1,
            settings_digest: ContentHash::of(b"text:{}"),
            cache_key: ContentHash::of(b"cache:text:hello"),
            dependencies: Vec::new(),
            artifacts: vec![CookedArtifact {
                label: "text".to_owned(),
                hash: ContentHash::of(hello.as_bytes()),
                bytes: hello.len() as u64,
            }],
        })
        .unwrap();
    manifest
        .insert(CookEntry {
            guid: GUID_B,
            source_hash: ContentHash::of(b"{\"id\":7}"),
            importer: json_importer,
            importer_version: 1,
            settings_digest: ContentHash::of(b"json:{}"),
            cache_key: ContentHash::of(b"cache:json:7"),
            dependencies: vec![GUID_A],
            artifacts: vec![
                CookedArtifact {
                    label: "json".to_owned(),
                    hash: ContentHash::of(b"{\"id\":7}"),
                    bytes: 8,
                },
                CookedArtifact {
                    label: "meta".to_owned(),
                    hash: ContentHash::of(b"meta:7"),
                    bytes: 6,
                },
            ],
        })
        .unwrap();
    manifest
        .insert(CookEntry {
            guid: GUID_C,
            source_hash: ContentHash::of(b"trit-scene 1\n"),
            importer: level_importer,
            importer_version: 2,
            settings_digest: ContentHash::of(b"level:format=scene"),
            cache_key: ContentHash::of(b"cache:level:arena"),
            dependencies: vec![GUID_A, GUID_B],
            artifacts: vec![CookedArtifact {
                label: "level".to_owned(),
                hash: ContentHash::of(b"level:arena"),
                bytes: 2048,
            }],
        })
        .unwrap();
    manifest
}

/// Golden cook bundle: the dependency closure of `GUID_C` from
/// [`golden_manifest`] (all three assets, four distinct blobs).
pub fn golden_bundle() -> CookBundle {
    golden_manifest().bundle(&[GUID_C]).unwrap()
}

/// Golden cook project: unsorted assets, settings, dependencies and labels
/// that canonical text must sort.
pub fn golden_project() -> ProjectConfig {
    let text = ImporterId::new("text").unwrap();
    let json = ImporterId::new("json").unwrap();
    let level = ImporterId::new("level").unwrap();
    let assets = vec![
        ProjectAsset::new(GUID_C, level, "levels/arena.scene")
            .with_setting("format", "scene")
            .with_dependency(GUID_A)
            .with_dependency(GUID_B)
            .with_label("level"),
        ProjectAsset::new(GUID_A, text, "text/hello.txt")
            .with_setting("charset", "utf-8")
            .with_label("ui"),
        ProjectAsset::new(GUID_B, json, "data/items.json")
            .with_setting("pretty", "true")
            .with_dependency(GUID_A)
            .with_label("data"),
    ];
    ProjectConfig::new("assets", "build/manifest.txt", "build/cache", assets).unwrap()
}

/// Golden runtime: two entities (a `mover` and a `spinner`), three resources
/// (int, text, list), a repeating timer, two event subscriptions and two
/// systems, stepped five times at [`GOLDEN_FIXED_DT_NS`].
///
/// Everything is integer/text based and deterministic across platforms, so the
/// checkpoint, save and replay fixtures built from it are byte-stable.
pub fn golden_runtime() -> SceneRuntime {
    let mut scene = Scene::new();
    let runner = scene.spawn();
    scene.set_name(runner, "runner").unwrap();
    scene
        .set_transform(runner, Transform::from_translation([0, 0, 0]))
        .unwrap();
    scene.set_visible(runner, true).unwrap();
    scene
        .set_component(runner, "mover", ComponentValue::Vec3i([10, 0, -5]))
        .unwrap();

    let spinner = scene.spawn();
    scene.set_name(spinner, "spinner 旋转").unwrap();
    scene
        .set_transform(spinner, Transform::from_translation([250, 75, -40]))
        .unwrap();
    scene
        .set_component(spinner, "spin", ComponentValue::Int(3))
        .unwrap();

    let mut runtime = SceneRuntime::new(scene, GOLDEN_FIXED_DT_NS).unwrap();
    runtime
        .resources_mut()
        .insert("score", ComponentValue::Int(7))
        .unwrap();
    runtime
        .resources_mut()
        .insert("label", ComponentValue::Text("关卡 1".to_owned()))
        .unwrap();
    runtime
        .resources_mut()
        .insert(
            "flags",
            ComponentValue::List(vec![ComponentValue::Bool(true), ComponentValue::Null]),
        )
        .unwrap();
    runtime
        .timers_mut()
        .insert("pulse", Timer::repeating(50_000_000).unwrap())
        .unwrap();
    runtime.events_mut().subscribe(EventFilter::All).unwrap();
    runtime
        .events_mut()
        .subscribe(EventFilter::name("run.step").unwrap())
        .unwrap();

    let mover_query = SceneQuery::new().with("mover").unwrap();
    runtime
        .schedule_mut()
        .add_system(
            Stage::Update,
            "move",
            Box::new(
                move |ctx: &mut SystemContext<'_>| -> Result<(), SystemError> {
                    let tick = ctx.time.tick as i64;
                    let ids = ctx.query(&mover_query)?;
                    for id in ids {
                        let velocity = match ctx.scene.get_component(id, "mover")? {
                            Some(ComponentValue::Vec3i(value)) => *value,
                            _ => continue,
                        };
                        let transform = ctx.scene.transform(id)?;
                        let translation = transform.translation();
                        let next = [
                            translation[0] + velocity[0] * (tick + 1),
                            translation[1] + velocity[1],
                            translation[2] + velocity[2],
                        ];
                        ctx.scene
                            .set_transform(id, transform.with_translation(next))?;
                    }
                    Ok(())
                },
            ),
        )
        .unwrap();

    let spinner_query = SceneQuery::new().with("spin").unwrap();
    runtime
        .schedule_mut()
        .add_system(
            Stage::PostUpdate,
            "spin_and_emit",
            Box::new(
                move |ctx: &mut SystemContext<'_>| -> Result<(), SystemError> {
                    let tick = ctx.time.tick;
                    let ids = ctx.query(&spinner_query)?;
                    for id in ids {
                        let spin = match ctx.scene.get_component(id, "spin")? {
                            Some(ComponentValue::Int(value)) => *value,
                            _ => continue,
                        };
                        let transform = ctx.scene.transform(id)?;
                        let translation = transform.translation();
                        ctx.scene.set_transform(
                            id,
                            transform.with_translation([
                                translation[0],
                                translation[1],
                                translation[2] + spin,
                            ]),
                        )?;
                        ctx.scene
                            .set_component(id, "spin", ComponentValue::Int(spin + 1))?;
                    }
                    let score = ctx.resources.get_i64("score").unwrap_or(0);
                    ctx.resources
                        .insert("score", ComponentValue::Int(score + 1))?;
                    if tick % 2 == 1 {
                        ctx.emit("run.step", ComponentValue::Int(tick as i64))?;
                    }
                    Ok(())
                },
            ),
        )
        .unwrap();

    for _ in 0..5 {
        runtime.step().expect("golden runtime step must succeed");
    }
    runtime
}

/// Canonical checkpoint text of [`golden_runtime`].
pub fn golden_checkpoint_text() -> String {
    golden_runtime()
        .checkpoint()
        .unwrap()
        .try_to_text()
        .unwrap()
}

/// Golden runtime replay: [`golden_runtime`] recorded for four more steps.
pub fn golden_replay() -> SceneRuntimeReplay {
    let mut runtime = golden_runtime();
    let mut recorder = SceneRuntimeReplayRecorder::new(&runtime).unwrap();
    for _ in 0..4 {
        recorder.step(&mut runtime).unwrap();
    }
    recorder.finish()
}

/// Encoded bytes of [`golden_replay`].
pub fn golden_replay_bytes() -> Vec<u8> {
    golden_replay().to_bytes().unwrap()
}

/// Canonical version 2 checkpoint text of [`golden_runtime`].
pub fn golden_checkpoint_v2_text() -> String {
    SceneRuntimeCheckpoint::from_text(&golden_checkpoint_text())
        .unwrap()
        .try_to_text_v2()
        .unwrap()
}

/// `.runtime.sav` container for [`golden_runtime`]'s canonical version 2
/// checkpoint in slot `slot_1`, generation 1, with label
/// [`GOLDEN_SAVE_LABEL`].
pub fn golden_runtime_save_bytes() -> Vec<u8> {
    let checkpoint = SceneRuntimeCheckpoint::from_text(&golden_checkpoint_v2_text()).unwrap();
    let directory = TempDir::new("golden-save-build");
    let library = SceneRuntimeSaveLibrary::new(directory.path(), 2).unwrap();
    let receipt = library
        .save_checkpoint(GOLDEN_SAVE_SLOT, GOLDEN_SAVE_LABEL, &checkpoint)
        .unwrap();
    assert_eq!(receipt.generation, 1);
    std::fs::read(&receipt.path).unwrap()
}
