//! Deterministic fuzz and property tests for the golden baseline.
//!
//! No external RNG is used: every test seeds [`trit_replay::DeterministicRng`]
//! (SplitMix64) with a fixed constant, so failures reproduce on every machine.
//! Iteration counts are bounded so the whole suite stays well under a few
//! seconds in debug builds.
//!
//! Coverage:
//!
//! 1. Text parser robustness: 240 deterministic mutations (bit flips, byte
//!    deletes, truncations, splices, control/BOM/emoji insertions, long
//!    garbage headers, duplicated slices) per text family (10 families =
//!    2400 inputs). A parser may return `Ok` or `Err` but must not panic; if it
//!    returns `Ok`, the canonical output must reparse to itself.
//! 2. Random scene generator: `to_text`/`from_text` round trip, `diff`/`apply`
//!    identity, self-diff no-op, and `SceneIndex` agreeing with linear scans.
//! 3. Random animation clips: clean clips validate and round-trip losslessly;
//!    deliberately corrupted clips are rejected.
//! 4. Random cook manifests and bundles: canonical text round trip and bundle
//!    closure equality.
//! 5. Random runtimes: checkpoint text round trip and atomic restore.
//! 6. Error input fuzz for the replay decoder, the runtime save container and
//!    extreme unicode/number text.

mod common;

use std::collections::{BTreeMap, BTreeSet};

use common::{TempDir, TEXT_FIXTURES};
use trit_anim::{
    AnimationClip, Interpolation, Keyframe, KeyframeValue, Marker, Track, TrackProperty,
    TrackTarget,
};
use trit_assets::ProjectConfig;
use trit_cook::{
    AssetGuid, ContentHash, CookBundle, CookEntry, CookManifest, CookedArtifact, ImporterId,
};
use trit_qa::migration::{migrate_binary, FormatFamily, MigrationError};
use trit_replay::{DeterministicRng, SceneRuntimeReplay};
use trit_save::{SceneRuntimeSaveError, SceneRuntimeSaveLibrary};
use trit_scene::{
    apply_patch, diff_scenes, ComponentRegistry, ComponentValue, EntityId, Prefab, PrefabLibrary,
    Scene, SceneDiff, SceneIndex, Transform,
};
use trit_scene_runtime::{
    EventFilter, SceneRuntime, SceneRuntimeCheckpoint, Stage, SystemContext, SystemError, Timer,
};

/// Small convenience wrapper around [`DeterministicRng`] (SplitMix64) with
/// bounded helper methods. Every test constructs it with a fixed seed.
struct FuzzRng {
    inner: DeterministicRng,
}

#[allow(dead_code)]
impl FuzzRng {
    fn new(seed: u64) -> Self {
        Self {
            inner: DeterministicRng::from_seed(seed),
        }
    }

    fn next_u64(&mut self) -> u64 {
        self.inner.next_u64()
    }

    fn bool(&mut self) -> bool {
        self.inner.next_bool()
    }

    /// Uniform-enough value in `0..upper`; returns `0` when `upper <= 1`.
    fn below(&mut self, upper: usize) -> usize {
        if upper <= 1 {
            0
        } else {
            self.inner
                .next_below(upper as u64)
                .expect("upper is greater than one") as usize
        }
    }

    fn range_i64(&mut self, lo: i64, hi: i64) -> i64 {
        debug_assert!(lo <= hi);
        let span = (hi as i128 - lo as i128 + 1) as u128;
        let offset = u128::from(self.inner.next_u64()) % span;
        (lo as i128 + offset as i128) as i64
    }
}

// ---------------------------------------------------------------------------
// 1. Text parser robustness under deterministic mutations
// ---------------------------------------------------------------------------

/// Parses `text` with the family's strict public parser and emits canonical
/// text, or `Err(())` for any rejection. Never panics on arbitrary input.
fn parse_canonical(family: FormatFamily, text: &str) -> Result<String, ()> {
    match family {
        FormatFamily::Scene => Scene::from_text(text)
            .map(|value| value.to_text())
            .map_err(|_| ()),
        FormatFamily::Prefab => Prefab::from_text(text)
            .map(|value| value.to_text())
            .map_err(|_| ()),
        FormatFamily::PrefabLibrary => PrefabLibrary::from_text(text)
            .map(|value| value.to_text())
            .map_err(|_| ()),
        FormatFamily::ComponentSchema => ComponentRegistry::from_text(text)
            .map(|value| value.to_text())
            .map_err(|_| ()),
        FormatFamily::SceneDiff => SceneDiff::from_text(text)
            .map(|value| value.to_text())
            .map_err(|_| ()),
        FormatFamily::AnimClip => AnimationClip::from_text(text)
            .map(|value| value.to_text())
            .map_err(|_| ()),
        FormatFamily::CookProject => ProjectConfig::from_text(text)
            .map(|value| value.to_text())
            .map_err(|_| ()),
        FormatFamily::CookManifest => CookManifest::from_text(text)
            .map(|value| value.to_text())
            .map_err(|_| ()),
        FormatFamily::CookBundle => CookBundle::from_text(text)
            .map(|value| value.to_text())
            .map_err(|_| ()),
        FormatFamily::RuntimeCheckpoint => SceneRuntimeCheckpoint::from_text(text)
            .map(|value| value.to_text())
            .map_err(|_| ()),
        FormatFamily::SceneRuntimeSave | FormatFamily::SceneReplayRuntime => Err(()),
    }
}

const HOSTILE_BYTES: [&[u8]; 7] = [
    b"\0",
    b"\r",
    b"\n\n",
    b"\t",
    b"\x7f",
    "\u{feff}".as_bytes(),
    "🦀".as_bytes(),
];

/// Applies one deterministic random mutation to `fixture` and returns the
/// result as a lossy UTF-8 string (invalid bytes become U+FFFD, which is
/// itself interesting parser input).
fn mutate_text(rng: &mut FuzzRng, fixture: &str, donors: &[&str]) -> String {
    let mut bytes = fixture.as_bytes().to_vec();
    let header_end = fixture.find('\n').map_or(0, |index| index + 1);
    let mutated: Vec<u8> = match rng.below(8) {
        0 => {
            // Flip one bit, mostly in the body so the parser is reached.
            if !bytes.is_empty() {
                let lower = if rng.below(4) == 0 {
                    0
                } else {
                    header_end.min(bytes.len() - 1)
                };
                let position = lower + rng.below(bytes.len() - lower);
                bytes[position] ^= 1u8 << rng.below(8);
            }
            bytes
        }
        1 => {
            // Delete a short slice.
            if !bytes.is_empty() {
                let at = rng.below(bytes.len());
                let len = 1 + rng.below((bytes.len() - at).min(16));
                bytes.drain(at..(at + len).min(bytes.len()));
            }
            bytes
        }
        2 => {
            // Truncate anywhere (a byte index may split a UTF-8 code point).
            let keep = rng.below(bytes.len() + 1);
            bytes.truncate(keep);
            bytes
        }
        3 => {
            // Splice a chunk of another (or the same) fixture into the body.
            let donor = donors[rng.below(donors.len())].as_bytes();
            let start = if donor.is_empty() {
                0
            } else {
                rng.below(donor.len())
            };
            let end = (start + rng.below(64)).min(donor.len());
            let at = if bytes.is_empty() {
                0
            } else {
                rng.below(bytes.len() + 1)
            };
            bytes.splice(at..at, donor[start..end].iter().copied());
            bytes
        }
        4 => {
            // Insert control characters, a BOM, a newline pair or an emoji.
            let at = rng.below(bytes.len() + 1);
            let special = HOSTILE_BYTES[rng.below(HOSTILE_BYTES.len())];
            bytes.splice(at..at, special.iter().copied());
            bytes
        }
        5 => {
            // Prepend a long garbage "header" or a plausible future version.
            let alphabet = b"abcdefghijklmnopqrstuvwxyz0123456789 \n\t~.:-";
            let len = 64 + rng.below(1024);
            let garbage: Vec<u8> = (0..len)
                .map(|_| alphabet[rng.below(alphabet.len())])
                .collect();
            if rng.bool() {
                let mut prefixed = garbage;
                prefixed.extend_from_slice(&bytes);
                prefixed
            } else {
                let rest = &bytes[header_end.min(bytes.len())..];
                let mut replaced = format!("trit-scene {} extra\n", rng.below(1000)).into_bytes();
                replaced.extend_from_slice(rest);
                replaced
            }
        }
        6 => {
            // Duplicate a random slice (splicing).
            if !bytes.is_empty() {
                let at = rng.below(bytes.len());
                let len = 1 + rng.below((bytes.len() - at).min(48));
                let chunk = bytes[at..at + len].to_vec();
                bytes.splice(at..at, chunk);
            }
            bytes
        }
        _ => {
            // Short token-soup garbage built from parser-significant characters.
            let alphabet = b" \n\t\"\\[]{}()<>:;,.-_0123456789abcdefntruli";
            let len = rng.below(96);
            (0..len)
                .map(|_| alphabet[rng.below(alphabet.len())])
                .collect()
        }
    };
    String::from_utf8_lossy(&mutated).into_owned()
}

#[test]
fn text_parsers_survive_deterministic_mutations() {
    const MUTATIONS_PER_FAMILY: usize = 240;
    let mut rng = FuzzRng::new(0xF022_0001_5EED_0001);
    let donors: Vec<&str> = TEXT_FIXTURES.iter().map(|(_, _, text)| *text).collect();
    for (family, file, fixture) in TEXT_FIXTURES {
        let mut accepted = 0usize;
        let mut rejected = 0usize;
        for iteration in 0..MUTATIONS_PER_FAMILY {
            let mutated = mutate_text(&mut rng, fixture, &donors);
            // Inputs stay small: fixtures are at most ~2 KiB and mutations add
            // bounded prefixes/garbage, so memory stays bounded.
            assert!(
                mutated.len() <= 8 * 1024,
                "{family} ({file}) iteration {iteration}: mutation grew to {} bytes",
                mutated.len()
            );
            match parse_canonical(family, &mutated) {
                Ok(canonical) => {
                    accepted += 1;
                    // Canonical output is idempotent and reparses.
                    let reparsed = parse_canonical(family, &canonical).unwrap_or_else(|_| {
                        panic!(
                            "{family} ({file}) iteration {iteration}: canonical output must reparse\n{canonical}"
                        )
                    });
                    assert_eq!(
                        reparsed, canonical,
                        "{family} ({file}) iteration {iteration}: canonical output must be stable"
                    );
                }
                Err(()) => rejected += 1,
            }
        }
        assert_eq!(accepted + rejected, MUTATIONS_PER_FAMILY);
        // A clean fixture is only the start; most mutations must be refused.
        assert!(
            rejected > 0,
            "{family} ({file}): mutations must exercise rejection paths"
        );
        println!("{family} ({file}): accepted={accepted} rejected={rejected}");
    }
}

#[test]
fn every_scene_prefix_and_appended_garbage_is_rejected() {
    let scene = common::SCENE_V1;
    assert!(parse_canonical(FormatFamily::Scene, scene).is_ok());
    // Every prefix is either rejected or is a complete document that only
    // lacks the optional final newline (for example a prefix ending after the
    // `next_id` line, or after a complete entity block). In no case may a
    // prefix canonicalize into a different document.
    let mut accepted = Vec::new();
    for end in 0..scene.len() {
        if !scene.is_char_boundary(end) {
            continue;
        }
        let prefix = &scene[..end];
        if let Ok(canonical) = parse_canonical(FormatFamily::Scene, prefix) {
            assert!(
                canonical == prefix || canonical == format!("{prefix}\n"),
                "prefix of {end} bytes must not canonicalize to a different document"
            );
            assert_eq!(
                parse_canonical(FormatFamily::Scene, &canonical).unwrap(),
                canonical
            );
            accepted.push(end);
        }
    }
    // Only the boundaries after the `next_id` line and after complete entity
    // blocks (each optionally including its final newline) may parse.
    assert!(
        accepted.len() <= 12,
        "unexpectedly many scene prefixes parsed: {accepted:?}"
    );
    assert!(
        accepted.contains(&22),
        "empty scene without final newline parses"
    );
    assert!(
        accepted.contains(&(scene.len() - 1)),
        "full scene without final newline parses"
    );
    assert_eq!(
        parse_canonical(FormatFamily::Scene, &scene[..22]).unwrap(),
        format!("{}\n", &scene[..22])
    );
    // Truncation in the middle of an entity record is always rejected.
    let middle_of_entity = scene.find("component name text:\"世界 root\"").unwrap() + 10;
    assert!(parse_canonical(FormatFamily::Scene, &scene[..middle_of_entity]).is_err());
    // Trailing garbage after a complete document is rejected.
    let appended = format!("{scene}garbage\n");
    assert!(parse_canonical(FormatFamily::Scene, &appended).is_err());
    let double_newline = format!("{scene}\n");
    assert!(parse_canonical(FormatFamily::Scene, &double_newline).is_err());
}

// ---------------------------------------------------------------------------
// 2. Random scenes: round trip, diff/apply identity, SceneIndex consistency
// ---------------------------------------------------------------------------

fn random_text(rng: &mut FuzzRng) -> String {
    const FRAGMENTS: [&str; 14] = [
        "a",
        "Z9",
        " ",
        "世界",
        "✨",
        "\"q\"",
        "back\\slash",
        "\n",
        "\t",
        "é",
        "🦀",
        "line",
        "-",
        "_",
    ];
    let count = 1 + rng.below(4);
    let mut out = String::new();
    for _ in 0..count {
        out.push_str(FRAGMENTS[rng.below(FRAGMENTS.len())]);
    }
    out
}

fn random_float(rng: &mut FuzzRng) -> f64 {
    match rng.below(6) {
        0 => 0.0,
        1 => 0.25,
        2 => -0.125,
        3 => 1.0e9,
        4 => 1.0e-9,
        _ => rng.range_i64(-100_000, 100_000) as f64 / 16.0,
    }
}

fn random_int(rng: &mut FuzzRng) -> i64 {
    match rng.below(6) {
        0 => i64::MIN,
        1 => i64::MAX,
        2 => 0,
        3 => -1,
        _ => rng.range_i64(-1_000_000, 1_000_000),
    }
}

fn random_component_value(rng: &mut FuzzRng, depth: u32) -> ComponentValue {
    let kinds = if depth >= 2 { 6 } else { 8 };
    match rng.below(kinds) {
        0 => ComponentValue::Null,
        1 => ComponentValue::Bool(rng.bool()),
        2 => ComponentValue::Int(random_int(rng)),
        3 => ComponentValue::Float(random_float(rng)),
        4 => ComponentValue::Text(random_text(rng)),
        5 => ComponentValue::Vec3i([random_int(rng), random_int(rng), random_int(rng)]),
        6 => ComponentValue::List(
            (0..rng.below(4))
                .map(|_| random_component_value(rng, depth + 1))
                .collect(),
        ),
        _ => {
            let mut map = BTreeMap::new();
            for index in 0..rng.below(4) {
                map.insert(format!("k{index}"), random_component_value(rng, depth + 1));
            }
            ComponentValue::Map(map)
        }
    }
}

fn random_scene(rng: &mut FuzzRng) -> Scene {
    let mut scene = Scene::new();
    let count = 1 + rng.below(10);
    let names = [
        "a",
        "b",
        "hero ✨",
        "补给箱",
        "name \"quoted\"",
        "tab\tname",
    ];
    let mut ids = Vec::with_capacity(count);
    for index in 0..count {
        let id = scene.spawn();
        ids.push(id);
        if rng.bool() {
            scene
                .set_name(id, names[rng.below(names.len())])
                .expect("valid random name");
        }
        if rng.bool() {
            scene
                .set_transform(
                    id,
                    Transform::from_translation([
                        random_int(rng) / 2,
                        random_int(rng) / 2,
                        random_int(rng) / 2,
                    ]),
                )
                .expect("valid random transform");
        }
        if rng.bool() {
            scene
                .set_visible(id, rng.bool())
                .expect("valid random visibility");
        }
        for _ in 0..rng.below(4) {
            let name = format!("fuzz.c{}", rng.below(4));
            let value = random_component_value(rng, 0);
            scene
                .set_component(id, &name, value)
                .expect("random value is valid");
        }
        if index > 0 && rng.bool() {
            // Parents are always earlier entities, so cycles are impossible;
            // the depth of a random recursive tree with <= 10 nodes is tiny.
            let parent = ids[rng.below(index)];
            scene
                .set_parent(id, Some(parent))
                .expect("ancestor-only parent is valid");
        }
    }
    scene
}

#[test]
fn random_scene_roundtrip_diff_and_index_invariants() {
    let mut rng = FuzzRng::new(0x5EED_0002_5CE7_E000);
    for iteration in 0..60 {
        let scene = random_scene(&mut rng);
        let text = scene.to_text();
        let parsed = Scene::from_text(&text)
            .unwrap_or_else(|error| panic!("iteration {iteration}: {error}\n{text}"));
        assert_eq!(
            parsed.to_text(),
            text,
            "iteration {iteration}: canonical round trip"
        );
        assert_eq!(parsed.len(), scene.len());
        assert_eq!(parsed.next_id(), scene.next_id());
        assert_eq!(parsed.roots(), scene.roots());

        // diff/apply identity against an independently random scene.
        let other = random_scene(&mut rng);
        let diff = diff_scenes(&scene, &other);
        let mut applied = scene.clone();
        apply_patch(&mut applied, &diff)
            .unwrap_or_else(|error| panic!("iteration {iteration}: {error}"));
        assert_eq!(
            applied.to_text(),
            other.to_text(),
            "iteration {iteration}: apply(diff)"
        );
        let diff_text = diff.to_text();
        let parsed_diff = SceneDiff::from_text(&diff_text)
            .unwrap_or_else(|error| panic!("iteration {iteration}: {error}\n{diff_text}"));
        assert_eq!(parsed_diff.to_text(), diff_text);
        let mut applied_again = scene.clone();
        apply_patch(&mut applied_again, &parsed_diff).expect("parsed diff applies to base");
        assert_eq!(applied_again.to_text(), other.to_text());

        // A self diff is empty and applies as a no-op.
        let self_diff = diff_scenes(&scene, &scene);
        assert!(
            self_diff.is_empty(),
            "iteration {iteration}: self diff must be empty"
        );
        let mut unchanged = scene.clone();
        apply_patch(&mut unchanged, &self_diff).expect("empty diff applies");
        assert_eq!(unchanged.to_text(), text);
        // Diff against a fresh namespace scene is not empty (unless empty).
        let empty = Scene::new();
        let cleared = diff_scenes(&scene, &empty);
        let mut cleared_scene = scene.clone();
        apply_patch(&mut cleared_scene, &cleared).expect("diff to empty scene applies");
        assert_eq!(cleared_scene.to_text(), empty.to_text());

        // SceneIndex must agree with a linear scan for every lookup.
        let index = SceneIndex::build(&scene);
        let ids: Vec<EntityId> = scene.iter_entities().map(|entity| entity.id()).collect();
        assert_eq!(index.entities(), ids.as_slice(), "iteration {iteration}");
        assert_eq!(index.len(), scene.len());
        assert_eq!(index.is_empty(), scene.is_empty());
        assert_eq!(index.roots(), scene.roots().as_slice());
        for entity in scene.iter_entities() {
            let id = entity.id();
            assert!(index.contains(id));
            assert_eq!(index.parent(id), scene.parent(id));
            assert_eq!(index.children(id), scene.children(id));
            for name in [
                "name",
                "visible",
                "transform",
                "fuzz.c0",
                "fuzz.c1",
                "absent",
            ] {
                assert_eq!(
                    index.has_component(id, name),
                    entity.has_component(name),
                    "iteration {iteration}: has_component({id}, {name})"
                );
            }
        }
        assert!(!index.contains(EntityId(9999)));
        assert_eq!(index.parent(EntityId(9999)), None);
        assert_eq!(index.children(EntityId(9999)), &[] as &[EntityId]);
        for name in [
            "name",
            "visible",
            "transform",
            "fuzz.c0",
            "fuzz.c1",
            "fuzz.c2",
            "fuzz.c3",
            "never.used",
        ] {
            let mut linear: Vec<EntityId> = scene
                .iter_entities()
                .filter(|entity| entity.has_component(name))
                .map(|entity| entity.id())
                .collect();
            linear.sort_unstable();
            assert_eq!(
                index.entities_with_component(name),
                linear.as_slice(),
                "iteration {iteration}: entities_with_component({name})"
            );
        }
        for pair in [
            ["name", "visible"],
            ["fuzz.c0", "fuzz.c1"],
            ["transform", "name"],
            ["fuzz.c2", "never.used"],
        ] {
            let mut all: Vec<EntityId> = scene
                .iter_entities()
                .filter(|entity| pair.iter().all(|name| entity.has_component(name)))
                .map(|entity| entity.id())
                .collect();
            all.sort_unstable();
            assert_eq!(
                index.entities_with_all(&pair),
                all,
                "iteration {iteration}: {pair:?}"
            );
            let mut any: Vec<EntityId> = scene
                .iter_entities()
                .filter(|entity| pair.iter().any(|name| entity.has_component(name)))
                .map(|entity| entity.id())
                .collect();
            any.sort_unstable();
            assert_eq!(
                index.entities_with_any(&pair),
                any,
                "iteration {iteration}: {pair:?}"
            );
        }
        let mut names: Vec<String> = scene
            .iter_entities()
            .filter_map(|entity| entity.name().map(str::to_owned))
            .collect();
        names.sort();
        names.dedup();
        for name in names {
            let mut linear: Vec<EntityId> = scene
                .iter_entities()
                .filter(|entity| entity.name() == Some(name.as_str()))
                .map(|entity| entity.id())
                .collect();
            linear.sort_unstable();
            assert_eq!(
                index.entities_named(&name),
                linear.as_slice(),
                "iteration {iteration}: entities_named({name:?})"
            );
        }
        assert_eq!(index.entities_named("not-a-name"), &[] as &[EntityId]);
        let mut counts: BTreeMap<String, usize> = BTreeMap::new();
        for entity in scene.iter_entities() {
            for name in entity.components().keys() {
                *counts.entry(name.clone()).or_insert(0) += 1;
            }
        }
        assert_eq!(
            index.component_counts(),
            &counts,
            "iteration {iteration}: counts"
        );
    }
}

// ---------------------------------------------------------------------------
// 3. Random animation clips: clean round trip, corrupted rejected
// ---------------------------------------------------------------------------

fn random_quat(rng: &mut FuzzRng) -> [i32; 4] {
    match rng.below(5) {
        0 => [0, 0, 0, 1 << 30],
        1 => [759_250_125, 0, 0, 759_250_125],
        2 => [0, 0, -759_250_125, 759_250_125],
        3 => [536_870_912, 536_870_912, 536_870_912, 536_870_912],
        _ => [-536_870_912, 536_870_912, 536_870_912, 536_870_912],
    }
}

fn random_component_keyframe(kind: usize, rng: &mut FuzzRng) -> KeyframeValue {
    match kind {
        0 => KeyframeValue::Vec3i([
            rng.range_i64(-1000, 1000),
            rng.range_i64(-1000, 1000),
            rng.range_i64(-1000, 1000),
        ]),
        1 => KeyframeValue::Int(random_int(rng)),
        2 => KeyframeValue::Bool(rng.bool()),
        3 => KeyframeValue::Float(random_float(rng)),
        _ => KeyframeValue::Text(random_text(rng)),
    }
}

fn random_transform_keyframe(property: &TrackProperty, rng: &mut FuzzRng) -> KeyframeValue {
    match property {
        TrackProperty::Translation => KeyframeValue::Vec3i([
            rng.range_i64(-10_000, 10_000),
            rng.range_i64(-10_000, 10_000),
            rng.range_i64(-10_000, 10_000),
        ]),
        TrackProperty::Rotation => KeyframeValue::QuatQ30(random_quat(rng)),
        TrackProperty::Scale => KeyframeValue::ScaleQ16([
            1 + rng.below(200_000) as i32,
            1 + rng.below(200_000) as i32,
            1 + rng.below(200_000) as i32,
        ]),
        TrackProperty::Component(_) => {
            unreachable!("component tracks use random_component_keyframe")
        }
    }
}

fn random_interpolation(rng: &mut FuzzRng) -> Interpolation {
    match rng.below(6) {
        0 => Interpolation::Step,
        1 => Interpolation::Linear,
        2 => Interpolation::EaseIn,
        3 => Interpolation::EaseOut,
        4 => Interpolation::EaseInOut,
        _ => Interpolation::SmoothStep,
    }
}

fn random_clip_parts(rng: &mut FuzzRng) -> (String, u64, Vec<Track>, Vec<Marker>) {
    let duration_ns = 1 + rng.next_u64() % 5_000_000_000;
    let name = match rng.below(5) {
        0 => "clip".to_owned(),
        1 => "动画 \"clip\"".to_owned(),
        2 => "clip 🦀 \"quoted\" \\ slash".to_owned(),
        _ => format!("clip_{}", rng.below(100)),
    };
    let mut tracks = Vec::new();
    let mut used_targets: BTreeSet<(u64, String)> = BTreeSet::new();
    for _ in 0..rng.below(7) {
        let entity = EntityId(1 + rng.below(4) as u64);
        let property = match rng.below(6) {
            0 => TrackProperty::Translation,
            1 => TrackProperty::Rotation,
            2 => TrackProperty::Scale,
            3 => TrackProperty::Component("game.health".to_owned()),
            4 => TrackProperty::Component("speed".to_owned()),
            _ => TrackProperty::Component("label.title".to_owned()),
        };
        if !used_targets.insert((entity.0, property.token())) {
            // A target may appear only once; skip duplicate draws.
            continue;
        }
        // Distinct random key times inside 0..=duration, ascending. A
        // component track picks one keyframe value type for all its keys
        // (mixing types within a track is invalid by design).
        let component_kind = rng.below(5);
        let wanted = if matches!(property, TrackProperty::Rotation) {
            1 + rng.below(3)
        } else {
            1 + rng.below(5)
        };
        let mut times = BTreeSet::new();
        for _ in 0..wanted {
            times.insert(rng.next_u64() % (duration_ns + 1));
        }
        let keyframes = times
            .into_iter()
            .map(|time_ns| {
                let value = match &property {
                    TrackProperty::Component(_) => random_component_keyframe(component_kind, rng),
                    _ => random_transform_keyframe(&property, rng),
                };
                Keyframe::new(time_ns, value, random_interpolation(rng))
            })
            .collect();
        tracks.push(Track::new(TrackTarget::new(entity, property), keyframes));
    }
    let marker_names = ["start", "mid \"点\"", "end 終", "标记"];
    let mut markers_set = BTreeSet::new();
    for _ in 0..rng.below(4) {
        markers_set.insert((
            rng.next_u64() % (duration_ns + 1),
            marker_names[rng.below(marker_names.len())].to_owned(),
        ));
    }
    let markers = markers_set
        .into_iter()
        .map(|(time_ns, name)| Marker::new(time_ns, name))
        .collect();
    (name, duration_ns, tracks, markers)
}

#[test]
fn random_animation_clips_validate_and_roundtrip() {
    let mut rng = FuzzRng::new(0xA11A_0003_C11F_0000);
    let mut valid = 0usize;
    let mut invalid = 0usize;
    for iteration in 0..120 {
        let (name, duration_ns, mut tracks, markers) = random_clip_parts(&mut rng);
        let corrupt = rng.below(4) == 0;
        let mut duration_ns = duration_ns;
        if corrupt {
            // Deliberately break one clip invariant; construction must fail.
            if let Some(track) = tracks.first_mut() {
                let bad = match &track.target.property {
                    TrackProperty::Translation => KeyframeValue::Int(7),
                    TrackProperty::Rotation => KeyframeValue::QuatQ30([0, 0, 0, 1]),
                    TrackProperty::Scale => KeyframeValue::ScaleQ16([0, 65_536, 65_536]),
                    TrackProperty::Component(_) => KeyframeValue::QuatQ30([0, 0, 0, 1 << 30]),
                };
                track.keyframes[0].value = bad;
            } else {
                duration_ns = 0;
            }
        }
        match AnimationClip::new(name.clone(), duration_ns, tracks, markers) {
            Ok(clip) => {
                assert!(
                    !corrupt,
                    "iteration {iteration}: corrupted clip {name:?} was accepted"
                );
                clip.validate().expect("constructed clip validates");
                let text = clip.to_text();
                let parsed = AnimationClip::from_text(&text)
                    .unwrap_or_else(|error| panic!("iteration {iteration}: {error}\n{text}"));
                assert_eq!(parsed, clip, "iteration {iteration}: parsed clip equality");
                assert_eq!(
                    parsed.to_text(),
                    text,
                    "iteration {iteration}: canonical text"
                );
                let sample_time = rng.next_u64() % (clip.duration_ns() + 1);
                let pose = clip.evaluate(sample_time).expect("clip evaluates");
                assert_eq!(pose.len(), clip.tracks().len());
                valid += 1;
            }
            Err(error) => {
                assert!(
                    corrupt,
                    "iteration {iteration}: clean random clip {name:?} (duration {duration_ns}) was rejected: {error}"
                );
                invalid += 1;
            }
        }
    }
    assert!(valid >= 40, "expected many clean clips, got {valid}");
    assert!(
        invalid >= 10,
        "expected many corrupted clips, got {invalid}"
    );
}

// ---------------------------------------------------------------------------
// 4. Random cook manifests and bundles
// ---------------------------------------------------------------------------

fn random_manifest(rng: &mut FuzzRng) -> (CookManifest, Vec<AssetGuid>) {
    const IMPORTERS: [&str; 4] = ["text", "json", "level", "material-manifest"];
    const LABELS: [&str; 5] = ["alpha", "beta", "gamma", "json", "meta"];
    let mut manifest = CookManifest::new();
    let mut guids: Vec<AssetGuid> = Vec::new();
    for index in 0..rng.below(9) {
        let mut guid_bytes = [0u8; 16];
        for chunk in guid_bytes.chunks_mut(8) {
            chunk.copy_from_slice(&rng.next_u64().to_be_bytes()[..chunk.len()]);
        }
        let guid = AssetGuid::from_bytes(guid_bytes);
        if manifest.contains_key(guid) {
            continue;
        }
        let importer = ImporterId::new(IMPORTERS[rng.below(IMPORTERS.len())]).unwrap();
        let mut dependencies: Vec<AssetGuid> =
            guids.iter().copied().filter(|_| rng.bool()).collect();
        dependencies.sort_unstable();
        dependencies.dedup();
        let wanted_artifacts = rng.below(4);
        let mut labels: Vec<&str> = Vec::new();
        while labels.len() < wanted_artifacts {
            let label = LABELS[rng.below(LABELS.len())];
            if !labels.contains(&label) {
                labels.push(label);
            }
        }
        labels.sort_unstable();
        let artifacts = labels
            .iter()
            .map(|label| CookedArtifact {
                label: (*label).to_owned(),
                hash: ContentHash::of(format!("{index}:{label}:{}", rng.next_u64()).as_bytes()),
                bytes: rng.below(2_000_000) as u64,
            })
            .collect();
        let entry = CookEntry {
            guid,
            source_hash: ContentHash::of(&rng.next_u64().to_be_bytes()),
            importer,
            importer_version: 1 + rng.below(4) as u32,
            settings_digest: ContentHash::of(&rng.next_u64().to_be_bytes()),
            cache_key: ContentHash::of(&rng.next_u64().to_be_bytes()),
            dependencies,
            artifacts,
        };
        manifest.insert(entry).expect("random entry is canonical");
        guids.push(guid);
    }
    (manifest, guids)
}

#[test]
fn random_cook_manifests_and_bundles_roundtrip() {
    let mut rng = FuzzRng::new(0xC00C_0004_B0DE_0000);
    let mut non_empty_manifests = 0usize;
    let mut non_empty_bundles = 0usize;
    for iteration in 0..60 {
        let (manifest, guids) = random_manifest(&mut rng);
        let text = manifest.to_text();
        let parsed = CookManifest::from_text(&text)
            .unwrap_or_else(|error| panic!("iteration {iteration}: {error}\n{text}"));
        assert_eq!(
            parsed.to_text(),
            text,
            "iteration {iteration}: canonical manifest text"
        );
        assert_eq!(
            parsed, manifest,
            "iteration {iteration}: parsed manifest equality"
        );
        assert_eq!(parsed.len(), manifest.len());
        if !manifest.is_empty() {
            non_empty_manifests += 1;
            let root_count = 1 + rng.below(3);
            let mut roots: Vec<AssetGuid> = (0..root_count)
                .map(|_| guids[rng.below(guids.len())])
                .collect();
            roots.sort_unstable();
            roots.dedup();
            let bundle = manifest
                .bundle(&roots)
                .unwrap_or_else(|error| panic!("iteration {iteration}: {error}"));
            let bundle_text = bundle.to_text();
            let parsed_bundle = CookBundle::from_text(&bundle_text)
                .unwrap_or_else(|error| panic!("iteration {iteration}: {error}\n{bundle_text}"));
            assert_eq!(parsed_bundle.to_text(), bundle_text);
            assert_eq!(parsed_bundle, bundle);
            assert_eq!(parsed_bundle.len(), bundle.len());
            assert_eq!(parsed_bundle.total_bytes(), bundle.total_bytes());
            // Every root must be reachable in the bundle.
            for root in &roots {
                assert!(
                    parsed_bundle
                        .entries()
                        .iter()
                        .any(|entry| entry.guid == *root),
                    "iteration {iteration}: root {root} missing from bundle"
                );
            }
            if !bundle.is_empty() {
                non_empty_bundles += 1;
            }
        }
    }
    assert!(non_empty_manifests >= 30, "got {non_empty_manifests}");
    assert!(non_empty_bundles >= 20, "got {non_empty_bundles}");
}

// ---------------------------------------------------------------------------
// 5. Random runtime checkpoints
// ---------------------------------------------------------------------------

fn random_runtime(rng: &mut FuzzRng) -> (SceneRuntime, u64) {
    let scene = random_scene(rng);
    let fixed_dt_ns = 1 + rng.below(50_000_000) as u64;
    let mut runtime = SceneRuntime::new(scene, fixed_dt_ns).expect("valid random fixed step");
    for _ in 0..rng.below(5) {
        let name = format!("fuzz.res{}", rng.below(4));
        let value = random_component_value(rng, 0);
        runtime
            .resources_mut()
            .insert(&name, value)
            .expect("valid random resource");
    }
    if rng.bool() {
        let duration_ns = 1 + rng.next_u64() % 40_000_000;
        let timer = if rng.bool() {
            Timer::repeating(duration_ns).unwrap()
        } else {
            Timer::once(duration_ns).unwrap()
        };
        runtime.timers_mut().insert("fuzz.timer", timer).unwrap();
    }
    if rng.bool() {
        let filter = if rng.bool() {
            EventFilter::All
        } else {
            EventFilter::name("fuzz.tick").unwrap()
        };
        runtime.events_mut().subscribe(filter).unwrap();
    }
    let emit_every = 1 + rng.below(3) as u64;
    runtime
        .schedule_mut()
        .add_system(
            Stage::Update,
            "fuzz_emit",
            Box::new(
                move |ctx: &mut SystemContext<'_>| -> Result<(), SystemError> {
                    let tick = ctx.time.tick;
                    if tick.is_multiple_of(emit_every) {
                        ctx.emit("fuzz.tick", ComponentValue::Int(tick as i64))?;
                    }
                    let counter = ctx.resources.get_i64("fuzz.counter").unwrap_or(0);
                    ctx.resources
                        .insert("fuzz.counter", ComponentValue::Int(counter + 1))?;
                    Ok(())
                },
            ),
        )
        .expect("register fuzz_emit system");
    let steps = rng.below(6) as u64;
    for _ in 0..steps {
        runtime.step().expect("random runtime step must succeed");
    }
    (runtime, fixed_dt_ns)
}

#[test]
fn random_runtime_checkpoints_roundtrip_and_restore() {
    let mut rng = FuzzRng::new(0x7E57_0005_C4EC_0000);
    for iteration in 0..30 {
        let (runtime, fixed_dt_ns) = random_runtime(&mut rng);
        let checkpoint = runtime.checkpoint().expect("checkpoint");
        let text = checkpoint.try_to_text().expect("checkpoint text");
        let parsed = SceneRuntimeCheckpoint::from_text(&text)
            .unwrap_or_else(|error| panic!("iteration {iteration}: {error}\n{text}"));
        assert_eq!(
            parsed.to_text(),
            text,
            "iteration {iteration}: canonical checkpoint text"
        );
        assert_eq!(parsed.time(), checkpoint.time());
        assert_eq!(parsed.fixed_dt_ns(), fixed_dt_ns);
        assert_eq!(parsed.accumulator_ns(), checkpoint.accumulator_ns());
        assert_eq!(parsed.dropped_steps(), checkpoint.dropped_steps());
        assert_eq!(parsed.scene_text(), checkpoint.scene_text());
        assert_eq!(parsed.resources().len(), checkpoint.resources().len());
        assert_eq!(parsed.timers().len(), checkpoint.timers().len());
        assert_eq!(parsed.events().len(), checkpoint.events().len());
        assert_eq!(
            parsed.events().subscriptions_len(),
            checkpoint.events().subscriptions_len()
        );
        // The parsed checkpoint restores into a fresh runtime with the same
        // fixed step and re-captures to the identical canonical text.
        let mut restored = SceneRuntime::new(Scene::new(), fixed_dt_ns).unwrap();
        restored
            .restore_checkpoint(&parsed)
            .unwrap_or_else(|error| panic!("iteration {iteration}: {error}"));
        assert_eq!(restored.checkpoint().unwrap().to_text(), text);
        // A runtime with a different fixed step refuses the restore atomically.
        let other_dt = if fixed_dt_ns == 1 { 2 } else { fixed_dt_ns - 1 };
        let mut other = SceneRuntime::new(Scene::new(), other_dt).unwrap();
        assert!(other.restore_checkpoint(&parsed).is_err());
        assert_eq!(other.tick_count(), 0);
    }
}

// ---------------------------------------------------------------------------
// 6. Error input fuzz: replay decoder, save container, extreme text
// ---------------------------------------------------------------------------

#[test]
fn replay_decoder_survives_random_truncation_and_flips() {
    let mut rng = FuzzRng::new(0xBEEF_0006_DEAD_0000);
    let fixture = common::RUNTIME_REPLAY_V1;
    assert!(SceneRuntimeReplay::from_bytes(fixture).is_ok());
    let mut rejected = 0usize;
    for iteration in 0..300 {
        let mut bytes = fixture.to_vec();
        match rng.below(5) {
            0 => {
                // Bit flip anywhere, including header/checksum/payload.
                let at = rng.below(bytes.len());
                bytes[at] ^= 1u8 << rng.below(8);
            }
            1 => {
                // Truncate to a strictly shorter length.
                let keep = rng.below(bytes.len());
                bytes.truncate(keep);
            }
            2 => {
                // Duplicate a non-empty slice (changes the payload and length).
                let at = rng.below(bytes.len());
                let end = (at + 1 + rng.below(63)).min(bytes.len());
                let chunk = bytes[at..end].to_vec();
                bytes.splice(at..at, chunk);
            }
            3 => {
                // Append random garbage.
                let len = 1 + rng.below(80);
                for _ in 0..len {
                    bytes.push((rng.next_u64() & 0xff) as u8);
                }
            }
            _ => {
                // Replace the whole buffer with short random bytes.
                let len = 1 + rng.below(64);
                bytes = (0..len).map(|_| (rng.next_u64() & 0xff) as u8).collect();
            }
        }
        assert_ne!(
            bytes, fixture,
            "iteration {iteration}: mutation must change the bytes"
        );
        match SceneRuntimeReplay::from_bytes(&bytes) {
            Ok(replay) => {
                // Should be unreachable for any changed input; if the decoder
                // ever accepts one, it must still be canonical and re-encodable.
                let reencoded = replay.to_bytes().expect("decoded replay re-encodes");
                assert_eq!(
                    reencoded, bytes,
                    "iteration {iteration}: accepted replay must be canonical"
                );
                panic!("iteration {iteration}: mutated replay was accepted");
            }
            Err(_) => rejected += 1,
        }
    }
    assert_eq!(rejected, 300);
}

#[test]
fn runtime_save_container_survives_mutations() {
    let fixture = common::RUNTIME_SAVE_V1;
    assert!(migrate_binary(fixture).is_ok());
    let mut rng = FuzzRng::new(0x5A7E_0007_5AFE_0000);
    let max_attempts = 24;
    let mut done = 0usize;
    while done < max_attempts {
        let mut bytes = fixture.to_vec();
        match rng.below(4) {
            0 => {
                // Flip a body byte (after the magic and digest lines).
                let body_start = 17 + 17;
                let at = body_start + rng.below(bytes.len() - body_start);
                bytes[at] ^= 1u8 << rng.below(8);
            }
            1 => {
                // Flip any byte, including the header.
                let at = rng.below(bytes.len());
                bytes[at] ^= 1u8 << rng.below(8);
            }
            2 => {
                // Truncate to a strictly shorter length.
                let keep = rng.below(bytes.len());
                bytes.truncate(keep);
            }
            _ => {
                // Append garbage.
                let len = 1 + rng.below(32);
                for _ in 0..len {
                    bytes.push((rng.next_u64() & 0xff) as u8);
                }
            }
        }
        if bytes == fixture {
            continue;
        }
        let result = migrate_binary(&bytes);
        match result {
            Ok(migrated) => {
                panic!(
                    "mutation {done} was accepted ({} bytes, migrated={})",
                    migrated.bytes.len(),
                    migrated.migrated
                );
            }
            Err(error) => {
                assert!(
                    matches!(
                        error,
                        MigrationError::UnknownFormat
                            | MigrationError::Parse(_)
                            | MigrationError::UnsupportedVersion { .. }
                            | MigrationError::TooLarge
                    ),
                    "unexpected error kind: {error:?}"
                );
            }
        }
        done += 1;
    }

    // An empty library root has nothing to load: NotFound, never a silent empty state.
    let directory = TempDir::new("fuzz-empty-save");
    let library = SceneRuntimeSaveLibrary::new(directory.path(), 2).unwrap();
    assert!(matches!(
        library.load("missing"),
        Err(SceneRuntimeSaveError::NotFound { .. })
    ));
    assert!(matches!(
        library.load_generation("missing", 1),
        Err(SceneRuntimeSaveError::NotFound { .. })
    ));
    assert!(library.list().unwrap().is_empty());
}

#[test]
fn extreme_text_and_unicode_inputs_do_not_panic() {
    // Deeply nested values are rejected by the depth limit without exhausting
    // the stack (well below any realistic stack frame count).
    let depth = 200;
    let deep_value = format!("{}null{}", "list[".repeat(depth), "]".repeat(depth));
    let deep_scene = format!(
        "trit-scene 1\nnext_id 2\nentity 1\nparent none\nchildren\ncomponent deep {deep_value}\nend\n"
    );
    assert!(parse_canonical(FormatFamily::Scene, &deep_scene).is_err());

    // Extreme numeric tokens are rejected.
    for bad_number in [
        "18446744073709551616",
        "-1",
        "999999999999999999999999999999999999999",
        "1e3",
        "+1",
        "01",
    ] {
        let scene = format!("trit-scene 1\nnext_id {bad_number}\n");
        assert!(
            parse_canonical(FormatFamily::Scene, &scene).is_err(),
            "next_id {bad_number} must be rejected"
        );
    }
    let entity_zero = "trit-scene 1\nnext_id 1\nentity 0\nparent none\nchildren\nend\n";
    assert!(parse_canonical(FormatFamily::Scene, entity_zero).is_err());
    let huge_int_scene = format!(
        "trit-scene 1\nnext_id 2\nentity 1\nparent none\nchildren\ncomponent big int:{}1\nend\n",
        "9".repeat(64)
    );
    assert!(parse_canonical(FormatFamily::Scene, &huge_int_scene).is_err());
    let nan_scene =
        "trit-scene 1\nnext_id 2\nentity 1\nparent none\nchildren\ncomponent f float:NaN\nend\n";
    assert!(parse_canonical(FormatFamily::Scene, nan_scene).is_err());
    let inf_scene =
        "trit-scene 1\nnext_id 2\nentity 1\nparent none\nchildren\ncomponent f float:inf\nend\n";
    assert!(parse_canonical(FormatFamily::Scene, inf_scene).is_err());

    // Unicode-heavy and control-character inputs never panic any parser.
    let unicode_garbage = [
        "\u{feff}trit-scene 1\nnext_id 1\n",
        "🦀🦀🦀",
        "trit-scene 1\nnext_id 2\nentity 1\nparent none\nchildren\ncomponent name text:\"😀\\u{0}\\u{10ffff}\"\nend\n",
        "trit-scene 1\0\nnext_id 1\n",
        "trit-anim-clip 1\nname \"\u{7f}\"\nduration_ns 1\n",
        "trit-scene-runtime-checkpoint 1\ntime 0 0 1 1\nresources 0\ntimers 0\nevents_capacity 0\nevents_dropped 0\nevents_emitted_total 0\nevents_next_seq 0\nevents_next_subscription_id 1\nevents 0\nsubscriptions 0\nscene_bytes 0\n",
    ];
    for garbage in unicode_garbage {
        for (family, _, _) in TEXT_FIXTURES {
            if let Ok(canonical) = parse_canonical(family, garbage) {
                assert_eq!(
                    parse_canonical(family, &canonical).unwrap(),
                    canonical,
                    "{family}: accepted unicode garbage must still canonicalize idempotently"
                );
            }
        }
    }

    // Unsupported NUL / control characters inside a checkpoint and a save
    // container are rejected without panicking.
    let nul_checkpoint = "trit-scene-runtime-checkpoint 1\n\0";
    assert!(parse_canonical(FormatFamily::RuntimeCheckpoint, nul_checkpoint).is_err());
    let nul_save = b"TRITRUNTIMESAVE 1\n\0\0\0";
    assert!(matches!(
        migrate_binary(nul_save),
        Err(MigrationError::Parse(_)) | Err(MigrationError::UnknownFormat)
    ));
    // A save container with valid UTF-8 text but a truncated checkpoint
    // payload is rejected by the library cross-check.
    let truncated_payload = common::RUNTIME_SAVE_V1[..common::RUNTIME_SAVE_V1.len() / 2].to_vec();
    assert!(migrate_binary(&truncated_payload).is_err());
}
