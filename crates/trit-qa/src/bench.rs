//! Deterministic, repeatable benchmark workloads for the quality baseline.
//!
//! Six workloads cover the public data-format and runtime hot paths:
//!
//! | Workload | Base iterations | What one iteration does |
//! | --- | --- | --- |
//! | `scene_roundtrip` | 8 | `Scene::to_text` + `Scene::from_text` on 2000 entities (4 components each) |
//! | `anim_sample` | 10 000 | `AnimationClip::evaluate` on 64 tracks (16 entities x 4 properties, 8 keys each) |
//! | `runtime_step` | 5 000 | one `SceneRuntime::step` with a query/transform system, a resource/event system and a timer |
//! | `runtime_checkpoint` | 100 | `checkpoint` + `try_to_text` + `SceneRuntimeCheckpoint::from_text` |
//! | `cook_manifest_roundtrip` | 1 000 | `CookManifest::to_text` + `CookManifest::from_text` on 100 entries |
//! | `asset_json_import` | 1 000 | the built-in `json` importer on a nested sample document |
//! | `netcode_delta` | 200 | delta + encode + decode + apply over 1000 replicated entities with 1% changed |
//! | `reliable_udp_loss` | 100 | 24 reliable messages over a simulated 25%-loss / 20 ms-latency virtual link |
//!
//! Setup work (building scenes, clips, runtimes, manifests) happens before the
//! timer starts. Every workload checks its own result once before timing and
//! mixes its outputs into a checksum passed through [`std::hint::black_box`],
//! so the optimizer cannot drop the measured work.
//!
//! [`run_benchmarks`] scales iteration counts and budgets independently:
//! `iteration_scale` multiplies every base iteration count (rounded, at least
//! `1`), `budget_scale` multiplies every base budget in milliseconds. The
//! smoke tests use a small iteration scale to stay fast; the example and the
//! quality script use scale `1.0`.
//!
//! Budgets are deliberately wide (at least an order of magnitude above a
//! release build on a developer machine). They are **catastrophic regression
//! guards** — an accidental O(n^2) parse, a dropped cache or an accidental
//! per-step allocation storm trips them — not micro-benchmark thresholds; see
//! `docs/QUALITY.md`.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::hint::black_box;
use std::time::{Duration, Instant};

use std::collections::VecDeque;
use trit_anim::{
    AnimationClip, Interpolation, Keyframe, KeyframeValue, Marker, Track, TrackProperty,
    TrackTarget,
};
use trit_assets::builtin_registry;

use trit_cook::{
    AssetGuid, ContentHash, CookEntry, CookManifest, CookedArtifact, ImportInput, ImporterId,
};
use trit_netcode::{
    compute_delta, decode_encoded, encode_delta, encode_full, DecodedSnapshot, ReliableConfig,
    ReliableConnection, ReplicationSnapshot,
};
use trit_scene::{ComponentValue, EntityId, Scene, Transform};
use trit_scene_runtime::{
    SceneQuery, SceneRuntime, SceneRuntimeCheckpoint, Stage, SystemContext, SystemError, Timer,
};

/// Fixed step used by the runtime workloads (60 Hz in nanoseconds).
const BENCH_FIXED_DT_NS: u64 = 16_000_000;

/// Number of entities in the `scene_roundtrip` workload.
pub const SCENE_ROUNDTRIP_ENTITIES: usize = 2_000;

/// Number of entities animated by the `anim_sample` clip (4 tracks each).
pub const ANIM_SAMPLE_ENTITIES: usize = 16;

/// Number of entries in the `cook_manifest_roundtrip` manifest.
pub const COOK_MANIFEST_ENTRIES: usize = 100;

/// Entities in the `netcode_delta` replication snapshot.
pub const NETCODE_DELTA_ENTITIES: usize = 1_000;

/// Messages sent per `reliable_udp_loss` simulation iteration.
pub const RELIABLE_LOSS_MESSAGES: usize = 24;

/// Sample document fed to the built-in `json` importer by `asset_json_import`.
const JSON_SAMPLE: &str = concat!(
    "{\"name\":\"bench \\u4e16\\u754c\",\"version\":1,\"enabled\":true,",
    "\"scale\":-4.5,\"tags\":[\"alpha\",\"beta\",\"gamma\"],",
    "\"nested\":{\"nothing\":null,\"items\":[{\"id\":1,\"pos\":[10,20,30]},",
    "{\"id\":2,\"pos\":[40,50,60]}],\"label\":\"caf\\u00e9\"}}"
);

/// Static description of one benchmark workload.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WorkloadSpec {
    /// Stable workload name used in `bench name=<name>` output.
    pub name: &'static str,
    /// Iterations performed at iteration scale `1.0`.
    pub base_iters: u64,
    /// Wall-clock budget in milliseconds at budget scale `1.0`.
    pub base_budget_ms: f64,
}

/// All workloads in execution order.
///
/// The names are part of the benchmark output contract and are checked by
/// `tests/bench_smoke.rs`; keep them stable.
pub const WORKLOADS: [WorkloadSpec; 8] = [
    WorkloadSpec {
        name: "scene_roundtrip",
        base_iters: 8,
        base_budget_ms: 10_000.0,
    },
    WorkloadSpec {
        name: "anim_sample",
        base_iters: 10_000,
        base_budget_ms: 10_000.0,
    },
    WorkloadSpec {
        name: "runtime_step",
        base_iters: 5_000,
        base_budget_ms: 10_000.0,
    },
    WorkloadSpec {
        name: "runtime_checkpoint",
        base_iters: 100,
        base_budget_ms: 10_000.0,
    },
    WorkloadSpec {
        name: "cook_manifest_roundtrip",
        base_iters: 1_000,
        base_budget_ms: 15_000.0,
    },
    WorkloadSpec {
        name: "asset_json_import",
        base_iters: 1_000,
        base_budget_ms: 5_000.0,
    },
    WorkloadSpec {
        name: "netcode_delta",
        base_iters: 200,
        base_budget_ms: 10_000.0,
    },
    WorkloadSpec {
        name: "reliable_udp_loss",
        base_iters: 100,
        base_budget_ms: 10_000.0,
    },
];

/// Result of one workload: measured elapsed time and the evaluated budget.
#[derive(Clone, Debug, PartialEq)]
pub struct BenchReport {
    /// Stable workload name (from [`WORKLOADS`]).
    pub name: &'static str,
    /// Iterations actually performed (scaled, at least `1`).
    pub iters: u64,
    /// Measured wall-clock time of the timed loop.
    pub elapsed: Duration,
    /// Wall-clock budget after applying the budget scale, in milliseconds.
    pub budget_ms: f64,
}

impl BenchReport {
    /// Measured elapsed time in milliseconds (`elapsed.as_secs_f64() * 1000`).
    #[must_use]
    pub fn elapsed_ms(&self) -> f64 {
        self.elapsed.as_secs_f64() * 1000.0
    }

    /// Measured nanoseconds per iteration (`0.0` when `iters == 0`).
    #[must_use]
    pub fn ns_per_op(&self) -> f64 {
        if self.iters == 0 {
            0.0
        } else {
            self.elapsed.as_nanos() as f64 / self.iters as f64
        }
    }

    /// Whether the measured time is within the budget (`elapsed_ms <= budget_ms`).
    #[must_use]
    pub fn within_budget(&self) -> bool {
        self.elapsed_ms() <= self.budget_ms
    }

    /// Formats the deterministic key=value line:
    ///
    /// ```text
    /// bench name=<name> iters=<n> elapsed_ms=<ms> ns_per_op=<..> budget_ms=<..> within_budget=<true|false>
    /// ```
    #[must_use]
    pub fn to_line(&self) -> String {
        let mut line = String::new();
        let _ = write!(
            line,
            "bench name={} iters={} elapsed_ms={:.3} ns_per_op={:.1} budget_ms={:.1} within_budget={}",
            self.name,
            self.iters,
            self.elapsed_ms(),
            self.ns_per_op(),
            self.budget_ms,
            self.within_budget()
        );
        line
    }
}

/// Runs every workload in [`WORKLOADS`] order.
///
/// `iteration_scale` multiplies each base iteration count (rounded to nearest,
/// at least `1`); `budget_scale` multiplies each base budget in milliseconds.
/// Non-finite or non-positive scales fall back to `1.0`.
///
/// This is a plain function so tests can run a fast smoke pass with a small
/// iteration scale and a large budget scale; `examples/quality_bench.rs` and
/// `scripts/quality.ps1` call it with `1.0` / `1.0`.
#[must_use]
pub fn run_benchmarks(iteration_scale: f64, budget_scale: f64) -> Vec<BenchReport> {
    let iteration_scale = sanitize_scale(iteration_scale);
    let budget_scale = sanitize_scale(budget_scale);
    let mut reports = Vec::with_capacity(WORKLOADS.len());
    for spec in WORKLOADS {
        let iters = scaled_iters(spec.base_iters, iteration_scale);
        let elapsed = measure_workload(spec.name, iters);
        reports.push(BenchReport {
            name: spec.name,
            iters,
            elapsed,
            budget_ms: spec.base_budget_ms * budget_scale,
        });
    }
    reports
}

fn sanitize_scale(scale: f64) -> f64 {
    if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    }
}

fn scaled_iters(base: u64, scale: f64) -> u64 {
    let scaled = (base as f64 * scale).round();
    if !scaled.is_finite() || scaled < 1.0 {
        1
    } else if scaled >= u64::MAX as f64 {
        u64::MAX
    } else {
        scaled as u64
    }
}

fn measure_workload(name: &'static str, iters: u64) -> Duration {
    match name {
        "scene_roundtrip" => bench_scene_roundtrip(iters),
        "anim_sample" => bench_anim_sample(iters),
        "runtime_step" => bench_runtime_step(iters),
        "runtime_checkpoint" => bench_runtime_checkpoint(iters),
        "cook_manifest_roundtrip" => bench_cook_manifest_roundtrip(iters),
        "asset_json_import" => bench_asset_json_import(iters),
        "netcode_delta" => bench_netcode_delta(iters),
        "reliable_udp_loss" => bench_reliable_udp_loss(iters),
        other => panic!("unknown benchmark workload: {other}"),
    }
}

/// Builds a deterministic scene with `entity_count` entities, each carrying
/// `name`, `transform`, `visible` and `mover` (4 components), arranged in a
/// shallow 3-ary hierarchy so depth stays logarithmic.
fn build_bench_scene(entity_count: usize) -> Scene {
    let mut scene = Scene::new();
    let mut ids = Vec::with_capacity(entity_count);
    for index in 0..entity_count {
        let id = scene.spawn();
        ids.push(id);
        scene
            .set_name(id, &format!("entity_{index:04}"))
            .expect("valid bench entity name");
        scene
            .set_transform(
                id,
                Transform::from_translation([
                    index as i64 * 100,
                    (index % 16) as i64 * 50,
                    -(index as i64),
                ]),
            )
            .expect("valid bench transform");
        scene
            .set_visible(id, index % 5 != 0)
            .expect("valid bench visibility");
        scene
            .set_component(
                id,
                "mover",
                ComponentValue::Vec3i([(index % 7) as i64 - 3, 0, -1]),
            )
            .expect("valid bench component");
        if index > 0 {
            let parent = ids[(index - 1) / 3];
            scene
                .set_parent(id, Some(parent))
                .expect("valid bench hierarchy");
        }
    }
    scene
}

fn bench_scene_roundtrip(iters: u64) -> Duration {
    let scene = build_bench_scene(SCENE_ROUNDTRIP_ENTITIES);
    let baseline = scene.to_text();
    let parsed = Scene::from_text(&baseline).expect("benchmark scene must parse");
    assert_eq!(parsed.len(), scene.len());
    assert_eq!(parsed.to_text(), baseline);

    let start = Instant::now();
    let mut checksum = 0usize;
    for _ in 0..iters {
        let text = scene.to_text();
        let parsed = Scene::from_text(&text).expect("benchmark scene text must parse");
        checksum ^= text.len() ^ parsed.len();
    }
    let elapsed = start.elapsed();
    black_box(checksum);
    elapsed
}

/// Builds a clip with 4 tracks per entity (translation, rotation, scale and a
/// float component track), 8 keyframes on translation and fewer on the rest.
fn build_bench_clip(entity_count: usize) -> AnimationClip {
    let duration_ns: u64 = 1_000_000_000;
    let mut tracks = Vec::with_capacity(entity_count * 4);
    for index in 0..entity_count {
        let entity = EntityId(index as u64 + 1);
        let translation_keys = (0..8u64)
            .map(|key| {
                let time_ns = key * (duration_ns / 7);
                Keyframe::new(
                    time_ns,
                    KeyframeValue::Vec3i([
                        index as i64 * 10 + key as i64,
                        key as i64 * 3,
                        -(key as i64),
                    ]),
                    match key % 4 {
                        0 => Interpolation::Linear,
                        1 => Interpolation::EaseOut,
                        _ => Interpolation::SmoothStep,
                    },
                )
            })
            .collect();
        tracks.push(Track::new(
            TrackTarget::new(entity, TrackProperty::Translation),
            translation_keys,
        ));
        tracks.push(Track::new(
            TrackTarget::new(entity, TrackProperty::Rotation),
            vec![
                Keyframe::new(
                    0,
                    KeyframeValue::QuatQ30([0, 0, 0, 1 << 30]),
                    Interpolation::Linear,
                ),
                Keyframe::new(
                    duration_ns / 2,
                    KeyframeValue::QuatQ30([0, 0, 759_250_125, 759_250_125]),
                    Interpolation::SmoothStep,
                ),
                Keyframe::new(
                    duration_ns,
                    KeyframeValue::QuatQ30([0, 0, 0, 1 << 30]),
                    Interpolation::Linear,
                ),
            ],
        ));
        tracks.push(Track::new(
            TrackTarget::new(entity, TrackProperty::Scale),
            vec![
                Keyframe::new(
                    0,
                    KeyframeValue::ScaleQ16([1 << 16, 1 << 16, 1 << 16]),
                    Interpolation::Linear,
                ),
                Keyframe::new(
                    duration_ns,
                    KeyframeValue::ScaleQ16([1 << 17, 1 << 16, 1 << 16]),
                    Interpolation::Linear,
                ),
            ],
        ));
        tracks.push(Track::new(
            TrackTarget::new(entity, TrackProperty::Component("speed".to_owned())),
            vec![
                Keyframe::new(0, KeyframeValue::Float(0.0), Interpolation::EaseIn),
                Keyframe::new(
                    duration_ns / 2,
                    KeyframeValue::Float(2.5),
                    Interpolation::EaseInOut,
                ),
                Keyframe::new(
                    duration_ns,
                    KeyframeValue::Float(5.0),
                    Interpolation::Linear,
                ),
            ],
        ));
    }
    AnimationClip::new(
        "bench_clip",
        duration_ns,
        tracks,
        vec![Marker::new(0, "start"), Marker::new(duration_ns, "end")],
    )
    .expect("benchmark clip must validate")
}

fn bench_anim_sample(iters: u64) -> Duration {
    let clip = build_bench_clip(ANIM_SAMPLE_ENTITIES);
    assert_eq!(clip.tracks().len(), ANIM_SAMPLE_ENTITIES * 4);
    let duration_ns = clip.duration_ns();
    let probe = clip.evaluate(0).expect("benchmark clip must evaluate");
    assert_eq!(probe.len(), ANIM_SAMPLE_ENTITIES * 4);

    let start = Instant::now();
    let mut checksum = 0usize;
    for index in 0..iters {
        let time_ns = (index * 7_919) % (duration_ns + 1);
        let pose = clip
            .evaluate(time_ns)
            .expect("benchmark clip sample must evaluate");
        checksum ^= pose.len();
    }
    let elapsed = start.elapsed();
    black_box(checksum);
    elapsed
}

/// Builds a runtime with `entity_count` movers, a transform-updating system, a
/// score/event system and one repeating timer.
fn build_bench_runtime(entity_count: usize) -> SceneRuntime {
    let mut scene = Scene::new();
    for index in 0..entity_count {
        let id = scene.spawn();
        scene
            .set_name(id, &format!("mover_{index:02}"))
            .expect("valid mover name");
        scene
            .set_transform(id, Transform::from_translation([index as i64 * 100, 0, 0]))
            .expect("valid mover transform");
        scene
            .set_component(
                id,
                "mover",
                ComponentValue::Vec3i([(index % 7) as i64 - 3, 0, 1]),
            )
            .expect("valid mover velocity");
    }
    let mut runtime =
        SceneRuntime::new(scene, BENCH_FIXED_DT_NS).expect("valid benchmark fixed step");
    runtime
        .resources_mut()
        .insert("score", ComponentValue::Int(0))
        .expect("valid bench resource");
    runtime
        .timers_mut()
        .insert(
            "pulse",
            Timer::repeating(50_000_000).expect("valid bench timer"),
        )
        .expect("valid bench timer name");

    let query = SceneQuery::new()
        .with("mover")
        .expect("valid benchmark component name");
    runtime
        .schedule_mut()
        .add_system(
            Stage::Update,
            "move",
            Box::new(
                move |ctx: &mut SystemContext<'_>| -> Result<(), SystemError> {
                    let ids = ctx.query(&query)?;
                    for id in ids {
                        let velocity = match ctx.scene.get_component(id, "mover")? {
                            Some(ComponentValue::Vec3i(value)) => *value,
                            _ => continue,
                        };
                        let transform = ctx.scene.transform(id)?;
                        let translation = transform.translation();
                        let next = [
                            translation[0].wrapping_add(velocity[0]),
                            translation[1].wrapping_add(velocity[1]),
                            translation[2].wrapping_add(velocity[2]),
                        ];
                        ctx.scene
                            .set_transform(id, transform.with_translation(next))?;
                    }
                    Ok(())
                },
            ),
        )
        .expect("register move system");
    runtime
        .schedule_mut()
        .add_system(
            Stage::PostUpdate,
            "score",
            Box::new(
                move |ctx: &mut SystemContext<'_>| -> Result<(), SystemError> {
                    let tick = ctx.time.tick;
                    let score = ctx.resources.get_i64("score").unwrap_or(0);
                    ctx.resources
                        .insert("score", ComponentValue::Int(score.wrapping_add(1)))?;
                    if tick.is_multiple_of(30) {
                        ctx.emit("bench.tick", ComponentValue::Int(tick as i64))?;
                    }
                    Ok(())
                },
            ),
        )
        .expect("register score system");
    runtime
}

fn bench_runtime_step(iters: u64) -> Duration {
    let mut runtime = build_bench_runtime(32);
    let start = Instant::now();
    let mut checksum = 0u64;
    for _ in 0..iters {
        let report = runtime.step().expect("benchmark runtime step must succeed");
        checksum ^= report.tick;
    }
    let elapsed = start.elapsed();
    black_box(checksum);
    assert_eq!(runtime.tick_count(), iters);
    elapsed
}

fn bench_runtime_checkpoint(iters: u64) -> Duration {
    let mut runtime = build_bench_runtime(32);
    for _ in 0..3 {
        runtime.step().expect("benchmark warm-up step must succeed");
    }
    let probe = runtime.checkpoint().expect("benchmark checkpoint");
    let probe_text = probe.try_to_text().expect("benchmark checkpoint text");
    let probe_parsed =
        SceneRuntimeCheckpoint::from_text(&probe_text).expect("benchmark checkpoint must parse");
    assert_eq!(probe_parsed.time(), probe.time());

    let start = Instant::now();
    let mut checksum = 0usize;
    for _ in 0..iters {
        let checkpoint = runtime.checkpoint().expect("benchmark checkpoint");
        let text = checkpoint
            .try_to_text()
            .expect("benchmark checkpoint must serialize");
        let parsed =
            SceneRuntimeCheckpoint::from_text(&text).expect("benchmark checkpoint text must parse");
        checksum ^= text.len() ^ parsed.scene_text().len();
    }
    let elapsed = start.elapsed();
    black_box(checksum);
    elapsed
}

fn bench_guid(index: u64) -> AssetGuid {
    let mut bytes = [0u8; 16];
    bytes[..8].copy_from_slice(&index.to_be_bytes());
    bytes[15] = 0x5a;
    AssetGuid::from_bytes(bytes)
}

/// Builds a canonical manifest with `entry_count` entries; entry `i` depends on
/// entry `i - 1` and declares two artifacts.
fn build_bench_manifest(entry_count: usize) -> CookManifest {
    let mut manifest = CookManifest::new();
    let importer = ImporterId::new("json").expect("valid importer id");
    for index in 0..entry_count {
        let guid = bench_guid(index as u64 + 1);
        let dependencies = if index == 0 {
            Vec::new()
        } else {
            vec![bench_guid(index as u64)]
        };
        let source_hash = ContentHash::of(format!("source-{index}").as_bytes());
        let settings_digest = ContentHash::of(format!("settings-{index}").as_bytes());
        let cache_key = ContentHash::of(format!("cache-{index}").as_bytes());
        let artifacts = vec![
            CookedArtifact {
                label: "json".to_owned(),
                hash: ContentHash::of(format!("json-{index}").as_bytes()),
                bytes: 64 + index as u64,
            },
            CookedArtifact {
                label: "meta".to_owned(),
                hash: ContentHash::of(format!("meta-{index}").as_bytes()),
                bytes: 16,
            },
        ];
        manifest
            .insert(CookEntry {
                guid,
                source_hash,
                importer: importer.clone(),
                importer_version: 1,
                settings_digest,
                cache_key,
                dependencies,
                artifacts,
            })
            .expect("valid benchmark manifest entry");
    }
    manifest
}

fn bench_cook_manifest_roundtrip(iters: u64) -> Duration {
    let manifest = build_bench_manifest(COOK_MANIFEST_ENTRIES);
    let baseline = manifest.to_text();
    let parsed = CookManifest::from_text(&baseline).expect("benchmark manifest must parse");
    assert_eq!(parsed.len(), manifest.len());
    assert_eq!(parsed.to_text(), baseline);

    let start = Instant::now();
    let mut checksum = 0usize;
    for _ in 0..iters {
        let text = manifest.to_text();
        let parsed = CookManifest::from_text(&text).expect("benchmark manifest text must parse");
        checksum ^= text.len() ^ parsed.len();
    }
    let elapsed = start.elapsed();
    black_box(checksum);
    elapsed
}

fn bench_asset_json_import(iters: u64) -> Duration {
    let registry = builtin_registry();
    let importer = registry.get("json").expect("builtin json importer");
    let settings = BTreeMap::new();
    let input = ImportInput {
        guid: bench_guid(0xffff),
        path: "bench/sample.json",
        settings: &settings,
        source: JSON_SAMPLE.as_bytes(),
    };
    let probe = importer
        .import(&input)
        .expect("json importer must accept the benchmark sample");
    assert_eq!(probe.artifacts.len(), 1);
    assert_eq!(probe.artifacts[0].label, "json");

    let start = Instant::now();
    let mut checksum = 0usize;
    for _ in 0..iters {
        let output = importer
            .import(&input)
            .expect("json importer must accept the benchmark sample");
        checksum ^= output
            .artifacts
            .first()
            .map_or(0, |artifact| artifact.bytes.len());
    }
    let elapsed = start.elapsed();
    black_box(checksum);
    elapsed
}

fn build_netcode_snapshots() -> (ReplicationSnapshot, ReplicationSnapshot) {
    let mut base = ReplicationSnapshot::new(100);
    for index in 0..NETCODE_DELTA_ENTITIES {
        let entity = EntityId::new(index as u64 + 1).expect("non-zero entity id");
        let mut components = BTreeMap::new();
        components.insert(
            "transform".to_owned(),
            Transform::from_translation([index as i64 * 100, (index % 16) as i64 * 25, 0])
                .to_component_value()
                .expect("valid transform component"),
        );
        components.insert(
            "velocity".to_owned(),
            ComponentValue::Vec3i([(index % 7) as i64 - 3, 0, 0]),
        );
        base.insert(entity, components).expect("insert base entity");
    }
    let mut target = ReplicationSnapshot::new(101);
    for index in 0..NETCODE_DELTA_ENTITIES {
        let entity = EntityId::new(index as u64 + 1).expect("non-zero entity id");
        let mut components = base.get(entity).expect("base entity").clone();
        if index % 100 == 0 {
            components.insert(
                "transform".to_owned(),
                Transform::from_translation([index as i64 * 100 + 1, (index % 16) as i64 * 25, 0])
                    .to_component_value()
                    .expect("valid transform component"),
            );
            components.insert(
                "velocity".to_owned(),
                ComponentValue::Vec3i([(index % 7) as i64 - 2, 1, 0]),
            );
        }
        target
            .insert(entity, components)
            .expect("insert target entity");
    }
    let removed = EntityId::new(NETCODE_DELTA_ENTITIES as u64).expect("removed id");
    target.remove(removed);
    let added = EntityId::new(NETCODE_DELTA_ENTITIES as u64 + 1).expect("added id");
    let mut added_components = BTreeMap::new();
    added_components.insert(
        "transform".to_owned(),
        Transform::from_translation([42, 0, 0])
            .to_component_value()
            .expect("valid transform component"),
    );
    target
        .insert(added, added_components)
        .expect("insert added entity");
    (base, target)
}

fn bench_netcode_delta(iters: u64) -> Duration {
    let (base, target) = build_netcode_snapshots();
    let full_bytes = encode_full(&target).expect("encode full snapshot");
    let prepared = compute_delta(&base, &target).expect("compute delta");
    let delta_bytes = encode_delta(&prepared).expect("encode delta");
    assert!(
        delta_bytes.len() < full_bytes.len(),
        "delta must be smaller than full"
    );
    match decode_encoded(&delta_bytes).expect("decode delta") {
        DecodedSnapshot::Delta(delta) => {
            assert_eq!(delta.apply(&base).expect("apply delta"), target);
        }
        other => panic!("expected delta, got {other:?}"),
    }

    let start = Instant::now();
    let mut checksum = 0usize;
    for _ in 0..iters {
        let delta = compute_delta(&base, &target).expect("compute delta");
        let bytes = encode_delta(&delta).expect("encode delta");
        match decode_encoded(&bytes).expect("decode delta") {
            DecodedSnapshot::Delta(decoded) => {
                let applied = decoded.apply(&base).expect("apply delta");
                assert_eq!(applied, target);
                checksum ^= bytes.len() ^ applied.len();
            }
            other => panic!("expected delta, got {other:?}"),
        }
    }
    let elapsed = start.elapsed();
    black_box(checksum ^ full_bytes.len());
    elapsed
}

/// Simulates one 24-message reliable transfer in virtual time over a link
/// that drops every fourth datagram in both directions and adds 20 ms
/// one-way latency. Returns a checksum mixing delivered bytes and
/// retransmissions.
fn simulate_reliable_loss_once() -> usize {
    let config = ReliableConfig::default();
    let mut sender = ReliableConnection::new(config, 7, 0).expect("sender");
    let mut receiver = ReliableConnection::new(config, 7, 0).expect("receiver");
    let messages: Vec<Vec<u8>> = (0..RELIABLE_LOSS_MESSAGES)
        .map(|index| vec![(index as u8).wrapping_mul(17).wrapping_add(3); 200])
        .collect();
    for message in &messages {
        sender.send(message).expect("queue message");
    }
    const LATENCY_NS: u64 = 20_000_000;
    let mut queue: VecDeque<(u64, bool, Vec<u8>)> = VecDeque::new();
    let mut delivered: Vec<Vec<u8>> = Vec::new();
    let mut now = 0u64;
    let mut sent = 0u64;
    let mut steps = 0usize;
    while delivered.len() < messages.len() {
        steps += 1;
        assert!(steps < 100_000, "virtual link did not converge");
        let mut produced = false;
        for datagram in sender.poll_transmit(now).expect("sender poll") {
            produced = true;
            sent += 1;
            if sent % 4 != 1 {
                queue.push_back((now + LATENCY_NS, true, datagram));
            }
        }
        for datagram in receiver.poll_transmit(now).expect("receiver poll") {
            produced = true;
            sent += 1;
            if sent % 4 != 1 {
                queue.push_back((now + LATENCY_NS, false, datagram));
            }
        }
        if let Some(next) = queue.iter().map(|entry| entry.0).min() {
            if next > now {
                now = next;
            }
        }
        let mut due_now = false;
        let mut remaining = VecDeque::new();
        while let Some((due, to_receiver, datagram)) = queue.pop_front() {
            if due <= now {
                due_now = true;
                if to_receiver {
                    if let Ok(messages) = receiver.on_datagram(&datagram, now) {
                        delivered.extend(messages);
                    }
                } else {
                    let _ = sender.on_datagram(&datagram, now);
                }
            } else {
                remaining.push_back((due, to_receiver, datagram));
            }
        }
        queue = remaining;
        if !produced && !due_now {
            // Nothing is in flight; advance virtual time in small steps so
            // retransmission timers fire.
            now += 10_000_000;
        }
    }
    assert_eq!(delivered, messages);
    let retransmits = sender.stats().retransmits + receiver.stats().retransmits;
    assert!(
        retransmits > 0,
        "the lossy link must trigger retransmissions"
    );
    let byte_sum: usize = delivered.iter().map(Vec::len).sum();
    byte_sum ^ (retransmits as usize) << 8 ^ steps
}

fn bench_reliable_udp_loss(iters: u64) -> Duration {
    let _ = simulate_reliable_loss_once();
    let start = Instant::now();
    let mut checksum = 0usize;
    for _ in 0..iters {
        checksum ^= simulate_reliable_loss_once();
    }
    let elapsed = start.elapsed();
    black_box(checksum);
    elapsed
}
