//! Golden compatibility baseline.
//!
//! Every public data format has one canonical fixture in `tests/fixtures/`.
//! These tests freeze that baseline:
//!
//! - the fixture bytes parse with the owning crate's public API and re-emit
//!   byte-identical canonical output;
//! - rebuilding the fixture through the real constructors in `tests/common`
//!   reproduces the same bytes (the fixture is not hand-written);
//! - [`trit_qa::migration::detect_format`] and the migration entry points
//!   accept every fixture at version 1 with `migrated == false`;
//! - cross-crate consumers (`trit-editor`, `trit-assets`, `trit-save`,
//!   `trit-replay`, `trit-scene-runtime`) load the golden samples unchanged.
//!
//! Regenerate the fixtures **only** for an intentional canonical format change
//! (which also means bumping the format version and adding a migration arm):
//!
//! ```text
//! TRIT_QA_BLESS=1 cargo test -p trit-qa --test golden -- --ignored bless_golden_fixtures
//! ```

mod common;

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use common::{
    TempDir, ANIM_CLIP_V1, COOK_BUNDLE_V1, COOK_MANIFEST_V1, COOK_PROJECT_V1, GOLDEN_FIXED_DT_NS,
    GOLDEN_SAVE_LABEL, GOLDEN_SAVE_SLOT, GUID_A, GUID_B, GUID_C, PREFAB_LIB_V1, PREFAB_V1,
    RUNTIME_CHECKPOINT_V1, RUNTIME_CHECKPOINT_V2, RUNTIME_REPLAY_V1, RUNTIME_SAVE_V1,
    RUNTIME_SAVE_V2, SCENE_DIFF_V1, SCENE_V1, SCHEMA_V1,
};
use trit_anim::{AnimationClip, TrackProperty};
use trit_assets::{builtin_registry, ProjectConfig};
use trit_cook::{AssetGuid, CookBundle, CookManifest, ImportInput};
use trit_editor::{merge_scenes, MergePreference, SceneDocument, SceneEditCommand, SceneWorkspace};
use trit_qa::migration::{
    current_version, detect, detect_format, max_bytes, migrate_binary, migrate_text,
    supported_families, FormatEncoding, FormatFamily, FormatVersion,
};
use trit_replay::SceneRuntimeReplay;
use trit_save::{SceneRuntimeSaveError, SceneRuntimeSaveLibrary};
use trit_scene::{
    apply_patch, ComponentRegistry, ComponentValue, EntityId, Prefab, PrefabLibrary, Scene,
    SceneDiff, Transform,
};
use trit_scene_runtime::{SceneRuntime, SceneRuntimeCheckpoint};

/// Checks detection and the current-version identity migration for a canonical
/// text fixture.
fn assert_canonical_text(fixture: &str, family: FormatFamily) {
    assert!(
        fixture.ends_with('\n'),
        "{family}: text fixtures must end with a newline"
    );
    assert!(
        !fixture.contains('\r'),
        "{family}: text fixtures must be LF-only"
    );
    let version = current_version(family);
    assert_eq!(
        detect_format(fixture.as_bytes()),
        Some(FormatVersion { family, version }),
        "{family}: detection"
    );
    let detected = detect(fixture.as_bytes()).expect("fixture must be detected");
    assert_eq!(detected.encoding, family.encoding());
    assert_eq!(
        migrate_text(fixture).expect("fixture must migrate"),
        trit_qa::migration::MigratedText {
            family,
            from_version: version,
            to_version: version,
            text: fixture.to_owned(),
            migrated: false,
        }
    );
}

/// Checks detection and the current-version identity migration for a
/// binary/container fixture.
fn assert_canonical_binary(fixture: &[u8], family: FormatFamily) {
    let version = current_version(family);
    assert_eq!(
        detect_format(fixture),
        Some(FormatVersion { family, version }),
        "{family}: detection"
    );
    assert_eq!(
        migrate_binary(fixture).expect("fixture must migrate"),
        trit_qa::migration::MigratedBinary {
            family,
            from_version: version,
            to_version: version,
            migrated: false,
            bytes: fixture.to_vec(),
        }
    );
}

#[test]
fn scene_golden_v1() {
    assert_eq!(
        common::golden_scene().to_text(),
        SCENE_V1,
        "scene_v1.scene drifted from the builder; regenerate goldens only for an intentional format change"
    );
    assert_canonical_text(SCENE_V1, FormatFamily::Scene);

    let parsed = Scene::from_text(SCENE_V1).expect("golden scene must parse");
    assert_eq!(parsed.to_text(), SCENE_V1);
    assert_eq!(parsed.len(), 5);
    assert_eq!(parsed.next_id(), 6);
    assert_eq!(parsed.roots(), vec![EntityId(1), EntityId(5)]);
    assert_eq!(parsed.children(EntityId(1)), &[EntityId(2), EntityId(3)]);
    assert_eq!(parsed.parent(EntityId(4)), Some(EntityId(2)));

    // Unicode, escapes and every ComponentValue variant survive the round trip.
    let player = parsed.entity(EntityId(2)).expect("player entity");
    assert_eq!(player.name(), Some("player ✨ \"hero\"\nline2\ttab"));
    assert!(!parsed.visible(EntityId(2)).unwrap());
    assert_eq!(
        parsed.transform(EntityId(2)).unwrap().translation(),
        [-12, 34, 56]
    );
    let stats = parsed
        .get_component(EntityId(2), "game.stats")
        .unwrap()
        .expect("game.stats component");
    let map = stats.as_map().expect("game.stats is a map");
    assert_eq!(map.get("alive"), Some(&ComponentValue::Bool(true)));
    assert_eq!(map.get("anchor"), Some(&ComponentValue::Vec3i([1, -2, 3])));
    assert_eq!(map.get("health"), Some(&ComponentValue::Int(100)));
    assert_eq!(map.get("speed"), Some(&ComponentValue::Float(2.5)));
    assert_eq!(
        map.get("inventory"),
        Some(&ComponentValue::List(vec![
            ComponentValue::Text("sword 剑".to_owned()),
            ComponentValue::Null,
            ComponentValue::Int(-3),
            ComponentValue::Float(0.25),
        ]))
    );
    assert_eq!(
        parsed.get_component(EntityId(4), "item.affix").unwrap(),
        Some(&ComponentValue::Null)
    );

    // Editing through the parsed model stays canonical after a second round trip.
    let mut edited = parsed.clone();
    edited
        .set_component(EntityId(5), "spawn.radius_mm", ComponentValue::Int(900))
        .unwrap();
    let reparsed = Scene::from_text(&edited.to_text()).unwrap();
    assert_eq!(reparsed.to_text(), edited.to_text());
}

#[test]
fn prefab_golden_v1() {
    assert_eq!(common::golden_prefab().to_text(), PREFAB_V1);
    assert_canonical_text(PREFAB_V1, FormatFamily::Prefab);

    let prefab = Prefab::from_text(PREFAB_V1).expect("golden prefab must parse");
    assert_eq!(prefab.to_text(), PREFAB_V1);
    assert_eq!(prefab.name(), "player \"rig\" 玩家");
    assert_eq!(prefab.len(), 2);
    assert_eq!(prefab.root().parent(), None);
    assert_eq!(prefab.entities()[1].parent(), Some(0));

    let mut scene = Scene::new();
    let instance = prefab
        .instantiate(&mut scene)
        .expect("prefab must instantiate");
    assert_eq!(instance.len(), 2);
    assert_eq!(scene.len(), 2);
    let text = scene.to_text();
    assert_eq!(Scene::from_text(&text).unwrap().to_text(), text);
}

#[test]
fn prefab_library_golden_v1() {
    assert_eq!(common::golden_prefab_library().to_text(), PREFAB_LIB_V1);
    assert_canonical_text(PREFAB_LIB_V1, FormatFamily::PrefabLibrary);

    let library = PrefabLibrary::from_text(PREFAB_LIB_V1).expect("golden library must parse");
    assert_eq!(library.to_text(), PREFAB_LIB_V1);
    assert_eq!(library.names(), vec!["crate_small", "player rig 玩家"]);
    assert_eq!(library.len(), 2);
    let nested = library
        .nest("player rig 玩家", "crate_small", 0, None)
        .expect("nesting stored prefabs must work");
    assert!(nested.len() > library.get("crate_small").unwrap().len());
}

#[test]
fn component_schema_golden_v1() {
    assert_eq!(common::golden_registry().to_text(), SCHEMA_V1);
    assert_canonical_text(SCHEMA_V1, FormatFamily::ComponentSchema);

    let registry = ComponentRegistry::from_text(SCHEMA_V1).expect("golden schema must parse");
    assert_eq!(registry.to_text(), SCHEMA_V1);
    assert_eq!(registry.len(), 9);
    assert!(registry.contains("transform"));
    assert!(registry.contains("game.health"));

    // Known components of the golden scene validate; unknown ones need the flag.
    registry
        .validate_scene(&common::golden_scene(), true)
        .expect("golden scene must validate with unknown components allowed");
    assert!(registry
        .validate_scene(&common::golden_scene(), false)
        .is_err());
    let health = registry.get("game.health").expect("game.health schema");
    assert!(health.validate(&ComponentValue::Int(100)).is_ok());
    assert!(health.validate(&ComponentValue::Int(1001)).is_err());
    assert!(health.validate(&ComponentValue::Float(1.0)).is_err());
}

#[test]
fn scene_diff_golden_v1() {
    assert_eq!(common::golden_diff().to_text(), SCENE_DIFF_V1);
    assert_canonical_text(SCENE_DIFF_V1, FormatFamily::SceneDiff);

    let diff = SceneDiff::from_text(SCENE_DIFF_V1).expect("golden diff must parse");
    assert_eq!(diff.to_text(), SCENE_DIFF_V1);
    assert_eq!(diff.base_text(), SCENE_V1);
    let summary = diff.summary();
    assert_eq!(summary.despawned, 1);
    assert_eq!(summary.spawned, 1);
    assert_eq!(summary.components_added, 4);
    assert_eq!(summary.components_modified, 1);
    assert_eq!(summary.components_removed, 1);
    assert_eq!(summary.reparented, 1);
    assert_eq!(summary.reordered, 1);
    assert!(summary.next_id_changed);

    let mut scene = Scene::from_text(SCENE_V1).expect("golden base scene");
    apply_patch(&mut scene, &diff).expect("golden diff must apply to the golden base");
    assert_eq!(scene.to_text(), common::golden_diff_target().to_text());
    // A diff only applies to its exact base; the patched scene is a new base.
    assert!(apply_patch(&mut scene, &diff).is_err());
}

#[test]
fn anim_clip_golden_v1() {
    assert_eq!(common::golden_clip().to_text(), ANIM_CLIP_V1);
    assert_canonical_text(ANIM_CLIP_V1, FormatFamily::AnimClip);

    let clip = AnimationClip::from_text(ANIM_CLIP_V1).expect("golden clip must parse");
    assert_eq!(clip.to_text(), ANIM_CLIP_V1);
    clip.validate().expect("golden clip must validate");
    assert_eq!(clip.name(), "hero_attack \"v1\"");
    assert_eq!(clip.duration_ns(), 2_000_000_000);
    assert_eq!(clip.tracks().len(), 8);
    assert_eq!(clip.markers().len(), 3);
    assert_eq!(clip.entities(), vec![EntityId(2), EntityId(4)]);

    let start = clip.evaluate(0).expect("evaluate at 0");
    assert_eq!(
        start.get(EntityId(2), &TrackProperty::Translation),
        Some(&trit_anim::KeyframeValue::Vec3i([0, 0, 0]))
    );
    let end = clip.evaluate(clip.duration_ns()).expect("evaluate at end");
    assert_eq!(
        end.get(EntityId(2), &TrackProperty::Translation),
        Some(&trit_anim::KeyframeValue::Vec3i([1500, 800, -250]))
    );
    assert_eq!(end.len(), 8);
}

#[test]
fn cook_project_golden_v1() {
    let built = common::golden_project()
        .try_to_text()
        .expect("golden project must validate");
    assert_eq!(built, COOK_PROJECT_V1);
    assert_canonical_text(COOK_PROJECT_V1, FormatFamily::CookProject);

    let config = ProjectConfig::from_text(COOK_PROJECT_V1).expect("golden project must parse");
    assert_eq!(config.try_to_text().unwrap(), COOK_PROJECT_V1);
    assert_eq!(config.assets.len(), 3);
    // Canonical order is ascending GUID, dependencies sorted and deduplicated.
    assert_eq!(
        config
            .assets
            .iter()
            .map(|asset| asset.guid)
            .collect::<Vec<_>>(),
        vec![GUID_A, GUID_B, GUID_C]
    );
    let database = config
        .to_database()
        .expect("golden project must build a database");
    assert_eq!(database.len(), 3);
    assert_eq!(
        database
            .topological_order()
            .expect("project dependencies are acyclic"),
        vec![GUID_A, GUID_B, GUID_C]
    );
}

#[test]
fn cook_manifest_golden_v1() {
    let built = common::golden_manifest()
        .try_to_text()
        .expect("golden manifest must serialize");
    assert_eq!(built, COOK_MANIFEST_V1);
    assert_canonical_text(COOK_MANIFEST_V1, FormatFamily::CookManifest);

    let manifest = CookManifest::from_text(COOK_MANIFEST_V1).expect("golden manifest must parse");
    assert_eq!(manifest.try_to_text().unwrap(), COOK_MANIFEST_V1);
    assert_eq!(manifest.len(), 3);
    assert_eq!(manifest.get(GUID_B).unwrap().dependencies, vec![GUID_A]);
    assert_eq!(
        manifest.get(GUID_C).unwrap().dependencies,
        vec![GUID_A, GUID_B]
    );
    assert_eq!(manifest.get(GUID_C).unwrap().artifacts.len(), 1);
    assert_eq!(manifest.get(GUID_B).unwrap().artifacts.len(), 2);
}

#[test]
fn cook_bundle_golden_v1() {
    let built = common::golden_bundle()
        .try_to_text()
        .expect("golden bundle must serialize");
    assert_eq!(built, COOK_BUNDLE_V1);
    assert_canonical_text(COOK_BUNDLE_V1, FormatFamily::CookBundle);

    let bundle = CookBundle::from_text(COOK_BUNDLE_V1).expect("golden bundle must parse");
    assert_eq!(bundle.try_to_text().unwrap(), COOK_BUNDLE_V1);
    assert_eq!(bundle.len(), 3);
    assert_eq!(bundle.artifacts().len(), 4);
    assert_eq!(bundle.total_bytes(), 2075);
    assert_eq!(bundle, common::golden_manifest().bundle(&[GUID_C]).unwrap());
    // A bundle of only the leaf asset stays a strict subset.
    let small = common::golden_manifest().bundle(&[GUID_A]).unwrap();
    assert_eq!(small.len(), 1);
    assert_eq!(small.total_bytes(), 13);
}

#[test]
fn runtime_checkpoint_golden_v1() {
    assert_eq!(common::golden_checkpoint_text(), RUNTIME_CHECKPOINT_V1);
    assert_eq!(
        detect_format(RUNTIME_CHECKPOINT_V1.as_bytes()),
        Some(FormatVersion {
            family: FormatFamily::RuntimeCheckpoint,
            version: 1,
        })
    );

    // The frozen v1 baseline stays parseable and re-emits byte-identical v1.
    let checkpoint =
        SceneRuntimeCheckpoint::from_text(RUNTIME_CHECKPOINT_V1).expect("golden checkpoint");
    assert_eq!(checkpoint.format_version(), 1);
    assert_eq!(checkpoint.try_to_text().unwrap(), RUNTIME_CHECKPOINT_V1);
    assert_eq!(checkpoint.time().tick, 5);
    assert_eq!(checkpoint.time().elapsed_ns, 80_000_000);
    assert_eq!(checkpoint.fixed_dt_ns(), GOLDEN_FIXED_DT_NS);
    assert_eq!(checkpoint.resources().len(), 3);
    assert_eq!(checkpoint.timers().len(), 1);
    assert_eq!(checkpoint.events().len(), 2);
    assert_eq!(checkpoint.events().subscriptions_len(), 2);
    assert_eq!(
        checkpoint.scene_text(),
        checkpoint.scene_text().trim_start()
    );
    assert!(checkpoint.scene_text().starts_with("trit-scene 1\n"));

    // The checkpoint restores into a fresh runtime with the same fixed step and
    // re-captures to the identical canonical text.
    let mut restored = SceneRuntime::new(Scene::new(), GOLDEN_FIXED_DT_NS).unwrap();
    restored
        .restore_checkpoint(&checkpoint)
        .expect("golden checkpoint must restore");
    assert_eq!(
        restored.checkpoint().unwrap().to_text(),
        RUNTIME_CHECKPOINT_V1
    );

    // Migration upgrades the v1 baseline to the canonical v2 fixture.
    assert_eq!(
        migrate_text(RUNTIME_CHECKPOINT_V1).expect("v1 checkpoint migrates"),
        trit_qa::migration::MigratedText {
            family: FormatFamily::RuntimeCheckpoint,
            from_version: 1,
            to_version: 2,
            text: RUNTIME_CHECKPOINT_V2.to_owned(),
            migrated: true,
        }
    );
    assert_eq!(common::golden_checkpoint_v2_text(), RUNTIME_CHECKPOINT_V2);

    // A runtime with a different fixed step refuses the checkpoint atomically.
    let mut other = SceneRuntime::new(Scene::new(), 16_000_001).unwrap();
    assert!(other.restore_checkpoint(&checkpoint).is_err());
    assert_eq!(other.tick_count(), 0);
}

#[test]
fn runtime_checkpoint_golden_v2() {
    assert_eq!(common::golden_checkpoint_v2_text(), RUNTIME_CHECKPOINT_V2);
    assert_canonical_text(RUNTIME_CHECKPOINT_V2, FormatFamily::RuntimeCheckpoint);

    let checkpoint =
        SceneRuntimeCheckpoint::from_text(RUNTIME_CHECKPOINT_V2).expect("golden v2 checkpoint");
    assert_eq!(checkpoint.format_version(), 2);
    assert_eq!(checkpoint.try_to_text().unwrap(), RUNTIME_CHECKPOINT_V2);
    assert_eq!(checkpoint.to_text_v2(), RUNTIME_CHECKPOINT_V2);
    assert_eq!(checkpoint.time().tick, 5);
    assert_eq!(checkpoint.time().elapsed_ns, 80_000_000);
    assert_eq!(checkpoint.fixed_dt_ns(), GOLDEN_FIXED_DT_NS);
    assert_eq!(checkpoint.resources().len(), 3);
    assert_eq!(checkpoint.timers().len(), 1);
    assert_eq!(checkpoint.events().len(), 2);
    assert_eq!(checkpoint.events().subscriptions_len(), 2);
    assert_eq!(
        checkpoint.scene_text(),
        checkpoint.scene_text().trim_start()
    );

    // Restoring and re-capturing in canonical v2 text is byte-identical.
    let mut restored = SceneRuntime::new(Scene::new(), GOLDEN_FIXED_DT_NS).unwrap();
    restored
        .restore_checkpoint(&checkpoint)
        .expect("golden v2 checkpoint must restore");
    assert_eq!(
        restored.checkpoint().unwrap().try_to_text_v2().unwrap(),
        RUNTIME_CHECKPOINT_V2
    );
}

#[test]
fn runtime_replay_golden_v1() {
    assert_eq!(common::golden_replay_bytes(), RUNTIME_REPLAY_V1);
    assert_canonical_binary(RUNTIME_REPLAY_V1, FormatFamily::SceneReplayRuntime);
    let detected = detect(RUNTIME_REPLAY_V1).expect("replay must be detected");
    assert_eq!(detected.family, FormatFamily::SceneReplayRuntime);
    assert_eq!(detected.version, 1);
    assert_eq!(detected.encoding, FormatEncoding::Binary);

    let replay =
        SceneRuntimeReplay::from_bytes(RUNTIME_REPLAY_V1).expect("golden replay must decode");
    assert_eq!(replay.len(), 4);
    assert_eq!(replay.fixed_dt_ns(), GOLDEN_FIXED_DT_NS);
    assert_eq!(replay.initial_checkpoint_text(), RUNTIME_CHECKPOINT_V1);
    assert_eq!(replay.to_bytes().unwrap(), RUNTIME_REPLAY_V1);

    // Playing into a runtime with the same fixed step, systems and state is
    // deterministic and clean.
    let mut destination = common::golden_runtime();
    let report = replay
        .play(&mut destination)
        .expect("golden replay must play");
    assert!(report.is_clean());
    assert_eq!(destination.tick_count(), 9);
}

#[test]
fn runtime_save_golden_v1() {
    assert!(
        RUNTIME_SAVE_V1.starts_with(b"TRITRUNTIMESAVE 1\n"),
        "v1 save fixture must open with the versioned magic line"
    );
    assert_eq!(
        detect_format(RUNTIME_SAVE_V1),
        Some(FormatVersion {
            family: FormatFamily::SceneRuntimeSave,
            version: 1,
        })
    );
    let detected = detect(RUNTIME_SAVE_V1).expect("save container must be detected");
    assert_eq!(detected.family, FormatFamily::SceneRuntimeSave);
    assert_eq!(detected.version, 1);
    assert_eq!(detected.encoding, FormatEncoding::Text);

    // The frozen v1 container migrates (as text and as binary) to the canonical
    // v2 fixture: payload upgraded to v2 checkpoint text, digests recomputed.
    let text = std::str::from_utf8(RUNTIME_SAVE_V1).expect("save container is UTF-8 text");
    let migrated = migrate_text(text).expect("golden save container must migrate as text");
    assert_eq!(
        migrated,
        trit_qa::migration::MigratedText {
            family: FormatFamily::SceneRuntimeSave,
            from_version: 1,
            to_version: 2,
            text: std::str::from_utf8(RUNTIME_SAVE_V2).unwrap().to_owned(),
            migrated: true,
        }
    );
    assert_eq!(
        migrate_binary(RUNTIME_SAVE_V1).expect("golden save container must migrate as binary"),
        trit_qa::migration::MigratedBinary {
            family: FormatFamily::SceneRuntimeSave,
            from_version: 1,
            to_version: 2,
            migrated: true,
            bytes: RUNTIME_SAVE_V2.to_vec(),
        }
    );

    // The save library loads the fixture from the exact slot layout.
    let directory = TempDir::new("golden-save-load");
    let slot_dir = directory.join(GOLDEN_SAVE_SLOT);
    fs::create_dir_all(&slot_dir).unwrap();
    fs::write(
        slot_dir.join("0000000000000001.runtime.sav"),
        RUNTIME_SAVE_V1,
    )
    .unwrap();
    let library = SceneRuntimeSaveLibrary::new(directory.path(), 2).unwrap();

    let loaded = library
        .load_generation(GOLDEN_SAVE_SLOT, 1)
        .expect("golden save must load by generation");
    assert_eq!(loaded.generation, 1);
    assert_eq!(loaded.meta.label, GOLDEN_SAVE_LABEL);
    assert_eq!(loaded.meta.tick, 5);
    assert_eq!(loaded.meta.entities, 2);
    assert_eq!(loaded.meta.resources, 3);
    assert_eq!(loaded.meta.events, 2);
    assert_eq!(loaded.meta.timers, 1);
    assert_eq!(
        loaded.checkpoint.to_text(),
        RUNTIME_CHECKPOINT_V1,
        "the saved payload is the golden checkpoint"
    );

    let mut target = SceneRuntime::new(Scene::new(), GOLDEN_FIXED_DT_NS).unwrap();
    let receipt = library
        .load_into(GOLDEN_SAVE_SLOT, &mut target)
        .expect("golden save must restore into a matching runtime");
    assert_eq!(receipt.generation, 1);
    assert_eq!(receipt.meta.label, GOLDEN_SAVE_LABEL);
    assert!(!receipt.recovered_from_corrupt);
    assert_eq!(
        target.checkpoint().unwrap().to_text(),
        RUNTIME_CHECKPOINT_V1
    );

    // A tampered copy is rejected by the library (digest mismatch, never silent).
    let bad_slot = directory.join("slot_bad");
    fs::create_dir_all(&bad_slot).unwrap();
    let mut tampered = RUNTIME_SAVE_V1.to_vec();
    let payload_at = tampered
        .windows(b"payload\ntrit-scene-runtime-checkpoint 1".len())
        .position(|window| window == b"payload\ntrit-scene-runtime-checkpoint 1")
        .expect("payload marker present")
        + b"payload\n".len();
    tampered[payload_at] ^= 0x01;
    fs::write(bad_slot.join("0000000000000001.runtime.sav"), &tampered).unwrap();
    let error = library
        .load_generation("slot_bad", 1)
        .expect_err("tampered save must be rejected");
    assert!(
        matches!(error, SceneRuntimeSaveError::Corrupt { generation: 1, .. }),
        "unexpected error: {error:?}"
    );
    assert!(matches!(
        library.load("slot_bad"),
        Err(SceneRuntimeSaveError::NotFound { .. })
    ));
}

#[test]
fn runtime_save_golden_v2() {
    assert_eq!(common::golden_runtime_save_bytes(), RUNTIME_SAVE_V2);
    assert!(
        RUNTIME_SAVE_V2.starts_with(b"TRITRUNTIMESAVE 2\n"),
        "v2 save fixture must open with the versioned magic line"
    );
    assert_canonical_binary(RUNTIME_SAVE_V2, FormatFamily::SceneRuntimeSave);
    let detected = detect(RUNTIME_SAVE_V2).expect("save container must be detected");
    assert_eq!(detected.family, FormatFamily::SceneRuntimeSave);
    assert_eq!(detected.version, 2);
    assert_eq!(detected.encoding, FormatEncoding::Text);

    let text = std::str::from_utf8(RUNTIME_SAVE_V2).expect("save container is UTF-8 text");
    let migrated_text = migrate_text(text).expect("v2 save container migrates as text");
    assert_eq!(
        migrated_text,
        trit_qa::migration::MigratedText {
            family: FormatFamily::SceneRuntimeSave,
            from_version: 2,
            to_version: 2,
            text: text.to_owned(),
            migrated: false,
        }
    );
    let migrated_binary = migrate_binary(RUNTIME_SAVE_V2).expect("v2 save container migrates");
    assert_eq!(
        migrated_binary,
        trit_qa::migration::MigratedBinary {
            family: FormatFamily::SceneRuntimeSave,
            from_version: 2,
            to_version: 2,
            migrated: false,
            bytes: RUNTIME_SAVE_V2.to_vec(),
        }
    );

    // The save library loads the v2 fixture byte-identically and restores it.
    let directory = TempDir::new("golden-save-v2-load");
    let slot_dir = directory.join(GOLDEN_SAVE_SLOT);
    fs::create_dir_all(&slot_dir).unwrap();
    fs::write(
        slot_dir.join("0000000000000001.runtime.sav"),
        RUNTIME_SAVE_V2,
    )
    .unwrap();
    let library = SceneRuntimeSaveLibrary::new(directory.path(), 2).unwrap();
    let loaded = library
        .load_generation(GOLDEN_SAVE_SLOT, 1)
        .expect("golden v2 save must load by generation");
    assert_eq!(loaded.generation, 1);
    assert_eq!(loaded.meta.label, GOLDEN_SAVE_LABEL);
    assert_eq!(loaded.meta.tick, 5);
    assert_eq!(loaded.meta.entities, 2);
    assert_eq!(loaded.meta.resources, 3);
    assert_eq!(loaded.meta.events, 2);
    assert_eq!(loaded.meta.timers, 1);
    assert_eq!(
        loaded.checkpoint.to_text(),
        RUNTIME_CHECKPOINT_V2,
        "the saved v2 payload is the golden v2 checkpoint"
    );

    let mut target = SceneRuntime::new(Scene::new(), GOLDEN_FIXED_DT_NS).unwrap();
    let receipt = library
        .load_into(GOLDEN_SAVE_SLOT, &mut target)
        .expect("golden v2 save must restore into a matching runtime");
    assert_eq!(receipt.generation, 1);
    assert_eq!(receipt.meta.label, GOLDEN_SAVE_LABEL);
    assert!(!receipt.recovered_from_corrupt);
    assert_eq!(
        target.checkpoint().unwrap().try_to_text_v2().unwrap(),
        RUNTIME_CHECKPOINT_V2
    );
}

#[test]
fn editor_accepts_golden_scene() {
    let scene = Scene::from_text(SCENE_V1).expect("golden scene");
    let document = SceneDocument::new(scene).expect("canonical scene is reloadable");
    assert_eq!(document.scene_text(), SCENE_V1);
    assert!(!document.is_dirty());

    // Workspace save writes the canonical fixture byte for byte; reopening is clean.
    let directory = TempDir::new("golden-editor");
    let path = directory.join("golden.scene");
    let mut workspace = SceneWorkspace::new();
    workspace
        .insert_scene(
            "main",
            SceneDocument::new(Scene::from_text(SCENE_V1).unwrap()).unwrap(),
        )
        .unwrap();
    let saved = workspace.save("main", Some(&path)).unwrap();
    assert_eq!(saved, path);
    assert_eq!(fs::read_to_string(&path).unwrap(), SCENE_V1);

    let mut reopened = SceneDocument::open(&path).expect("saved golden scene must reopen");
    assert_eq!(reopened.scene_text(), SCENE_V1);
    reopened
        .apply(SceneEditCommand::SetName {
            entity: EntityId(5),
            name: "spawn-point v2".to_owned(),
        })
        .expect("rename applies");
    assert!(reopened.is_dirty());
    assert_ne!(reopened.scene_text(), SCENE_V1);
    reopened.undo().expect("rename can be undone");
    assert_eq!(reopened.scene_text(), SCENE_V1);
    assert!(!reopened.is_dirty());

    // Three-way merge over the golden base: disjoint edits merge cleanly and
    // the merged scene stays canonical.
    let base = Scene::from_text(SCENE_V1).unwrap();
    let mut ours = base.clone();
    ours.set_component(EntityId(5), "spawn.radius_mm", ComponentValue::Int(800))
        .unwrap();
    let mut theirs = base.clone();
    theirs
        .set_transform(EntityId(4), Transform::from_translation([1, 2, 3]))
        .unwrap();
    let merged =
        merge_scenes(&base, &ours, &theirs, MergePreference::Ours).expect("disjoint edits merge");
    assert!(merged.conflicts.is_empty());
    assert_eq!(
        merged
            .scene
            .get_component(EntityId(5), "spawn.radius_mm")
            .unwrap(),
        Some(&ComponentValue::Int(800))
    );
    assert_eq!(
        merged.scene.transform(EntityId(4)).unwrap().translation(),
        [1, 2, 3]
    );
    let merged_text = merged.scene.to_text();
    assert_eq!(
        Scene::from_text(&merged_text).unwrap().to_text(),
        merged_text
    );
}

#[test]
fn builtin_importers_accept_golden_samples() {
    let registry = builtin_registry();
    let guid = AssetGuid::from_bytes([0x44; 16]);
    let empty = BTreeMap::new();

    // The level importer auto-detects `trit-scene 1` and emits canonical scene text.
    let level = registry.get("level").expect("level importer");
    let output = level
        .import(&ImportInput {
            guid,
            path: "levels/arena.scene",
            settings: &empty,
            source: SCENE_V1.as_bytes(),
        })
        .expect("level importer accepts the golden scene");
    assert_eq!(output.artifacts.len(), 1);
    assert_eq!(output.artifacts[0].label, "level");
    assert_eq!(output.artifacts[0].bytes, SCENE_V1.as_bytes());

    // The anim-clip importer emits canonical clip text.
    let anim = registry.get("anim-clip").expect("anim-clip importer");
    let output = anim
        .import(&ImportInput {
            guid,
            path: "anims/hero_attack.anim",
            settings: &empty,
            source: ANIM_CLIP_V1.as_bytes(),
        })
        .expect("anim-clip importer accepts the golden clip");
    assert_eq!(output.artifacts.len(), 1);
    assert_eq!(output.artifacts[0].label, "clip");
    assert_eq!(output.artifacts[0].bytes, ANIM_CLIP_V1.as_bytes());

    // The text importer normalizes CRLF and lone CR to LF.
    let text = registry.get("text").expect("text importer");
    let output = text
        .import(&ImportInput {
            guid,
            path: "text/notes.txt",
            settings: &empty,
            source: b"line1\r\nline2\rline3\n",
        })
        .expect("text importer accepts CRLF input");
    assert_eq!(output.artifacts[0].label, "text");
    assert_eq!(output.artifacts[0].bytes, b"line1\nline2\nline3\n");

    // The json importer canonicalizes keys, whitespace and escapes.
    let json = registry.get("json").expect("json importer");
    let output = json
        .import(&ImportInput {
            guid,
            path: "data/items.json",
            settings: &empty,
            source: br#"{ "b": 2, "a": [true, null, "x"] }"#,
        })
        .expect("json importer accepts the sample");
    assert_eq!(output.artifacts[0].label, "json");
    assert_eq!(output.artifacts[0].bytes, br#"{"a":[true,null,"x"],"b":2}"#);

    // A future-version scene header is rejected, not silently rewritten.
    let future_scene = SCENE_V1.replacen("trit-scene 1", "trit-scene 2", 1);
    let error = level
        .import(&ImportInput {
            guid,
            path: "levels/future.scene",
            settings: &empty,
            source: future_scene.as_bytes(),
        })
        .expect_err("level importer must reject trit-scene 2");
    assert!(
        error.to_string().contains("trit-scene"),
        "unexpected error: {error}"
    );
}

#[test]
fn golden_fixture_table_covers_every_supported_family() {
    let table: Vec<(FormatFamily, Vec<u8>)> = vec![
        (FormatFamily::Scene, SCENE_V1.as_bytes().to_vec()),
        (FormatFamily::Prefab, PREFAB_V1.as_bytes().to_vec()),
        (
            FormatFamily::PrefabLibrary,
            PREFAB_LIB_V1.as_bytes().to_vec(),
        ),
        (FormatFamily::ComponentSchema, SCHEMA_V1.as_bytes().to_vec()),
        (FormatFamily::SceneDiff, SCENE_DIFF_V1.as_bytes().to_vec()),
        (FormatFamily::AnimClip, ANIM_CLIP_V1.as_bytes().to_vec()),
        (
            FormatFamily::CookProject,
            COOK_PROJECT_V1.as_bytes().to_vec(),
        ),
        (
            FormatFamily::CookManifest,
            COOK_MANIFEST_V1.as_bytes().to_vec(),
        ),
        (FormatFamily::CookBundle, COOK_BUNDLE_V1.as_bytes().to_vec()),
        (
            FormatFamily::RuntimeCheckpoint,
            RUNTIME_CHECKPOINT_V2.as_bytes().to_vec(),
        ),
        (FormatFamily::SceneRuntimeSave, RUNTIME_SAVE_V2.to_vec()),
        (FormatFamily::SceneReplayRuntime, RUNTIME_REPLAY_V1.to_vec()),
    ];

    let families = supported_families();
    assert_eq!(families.len(), 12);
    assert_eq!(families.len(), FormatFamily::ALL.len());
    assert_eq!(table.len(), families.len());
    for family in families {
        assert_eq!(
            table.iter().filter(|(f, _)| f == family).count(),
            1,
            "{family}"
        );
    }
    for (family, bytes) in &table {
        let detected = detect(bytes).unwrap_or_else(|| panic!("{family}: fixture not detected"));
        assert_eq!(detected.family, *family);
        assert_eq!(detected.version, current_version(*family));
        assert_eq!(detected.encoding, family.encoding());
        let limit = max_bytes(*family).expect("every family has a size limit");
        assert!(bytes.len() <= limit, "{family}: fixture exceeds its limit");
        if family.is_binary_entry_point() {
            assert_canonical_binary(bytes, *family);
        } else {
            let text = std::str::from_utf8(bytes).expect("text fixture is UTF-8");
            assert_canonical_text(text, *family);
        }
    }
    // Names are unique so key=value output and test tables cannot collide.
    let mut names: Vec<&str> = families.iter().map(|family| family.name()).collect();
    names.sort_unstable();
    names.dedup();
    assert_eq!(names.len(), families.len());
}

#[test]
#[ignore = "regenerates tests/fixtures; run with TRIT_QA_BLESS=1 and --ignored"]
fn bless_golden_fixtures() {
    if std::env::var("TRIT_QA_BLESS").as_deref() != Ok("1") {
        panic!(
            "refusing to overwrite golden fixtures: set TRIT_QA_BLESS=1 to confirm an intentional format change"
        );
    }
    let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures");
    fs::create_dir_all(&directory).unwrap();
    let mut files: Vec<(String, Vec<u8>)> = vec![
        (
            "scene_v1.scene".to_owned(),
            common::golden_scene().to_text().into_bytes(),
        ),
        (
            "prefab_v1.prefab".to_owned(),
            common::golden_prefab().to_text().into_bytes(),
        ),
        (
            "prefab_lib_v1.prefablib".to_owned(),
            common::golden_prefab_library().to_text().into_bytes(),
        ),
        (
            "schema_v1.schema".to_owned(),
            common::golden_registry().to_text().into_bytes(),
        ),
        (
            "scene_diff_v1.diff".to_owned(),
            common::golden_diff().to_text().into_bytes(),
        ),
        (
            "anim_clip_v1.anim".to_owned(),
            common::golden_clip().to_text().into_bytes(),
        ),
        (
            "cook_project_v1.project".to_owned(),
            common::golden_project().try_to_text().unwrap().into_bytes(),
        ),
        (
            "cook_manifest_v1.manifest".to_owned(),
            common::golden_manifest()
                .try_to_text()
                .unwrap()
                .into_bytes(),
        ),
        (
            "cook_bundle_v1.bundle".to_owned(),
            common::golden_bundle().try_to_text().unwrap().into_bytes(),
        ),
        (
            "runtime_checkpoint_v1.checkpoint".to_owned(),
            common::golden_checkpoint_text().into_bytes(),
        ),
        (
            "runtime_checkpoint_v2.checkpoint".to_owned(),
            common::golden_checkpoint_v2_text().into_bytes(),
        ),
        (
            "runtime_replay_v1.bin".to_owned(),
            common::golden_replay_bytes(),
        ),
        // `runtime_save_v1.runtime.sav` is the frozen historical v1 container
        // kept for migration compatibility; the current writer emits v2 only.
        (
            "runtime_save_v2.runtime.sav".to_owned(),
            common::golden_runtime_save_bytes(),
        ),
    ];
    files.sort_by(|left, right| left.0.cmp(&right.0));
    for (name, bytes) in &files {
        fs::write(directory.join(name), bytes).unwrap();
        println!("blessed {name}: {} bytes", bytes.len());
    }
}
