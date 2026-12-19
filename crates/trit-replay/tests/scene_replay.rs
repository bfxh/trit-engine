//! Generic scene replay: atomic command application, recording, playback,
//! digests, binary roundtrips, strict corruption rejection and atomic files.

mod common;

use std::collections::BTreeMap;
use std::fs;

use common::TempDir;
use trit_replay::{
    apply_scene_command, digest_scene, SceneReplay, SceneReplayCommand, SceneReplayDivergence,
    SceneReplayEffect, SceneReplayEffectCounts, SceneReplayError, SceneReplayRecorder, WorldDigest,
    MAX_COMMANDS_PER_FRAME, MAX_DT_NS, MAX_FRAMES, MAX_FRAME_COMMAND_BYTES,
    MAX_INITIAL_WORLD_BYTES, MAX_SCENE_REPLAY_BYTES, MAX_SIGNAL_BYTES,
};
use trit_scene::{
    ComponentValue, EntityId, Prefab, Scene, SceneError, SceneEvent, SceneLimits, Transform,
    COMPONENT_NAME, COMPONENT_TRANSFORM, COMPONENT_VISIBLE, MAX_COLLECTION_LEN, MAX_STRING_BYTES,
    MAX_TEXT_BYTES, MAX_VALUE_DEPTH,
};

const DT: u64 = 1_000_000;

fn snapshot(scene: &Scene) -> (String, Vec<SceneEvent>, u64, u64) {
    (
        scene.to_text(),
        scene.events(),
        scene.next_id(),
        scene.dropped_events(),
    )
}

fn assert_scene_unchanged(scene: &Scene, before: &(String, Vec<SceneEvent>, u64, u64)) {
    assert_eq!(scene.to_text(), before.0, "scene text changed");
    assert_eq!(scene.events(), before.1, "scene events changed");
    assert_eq!(scene.next_id(), before.2, "next_id changed");
    assert_eq!(scene.dropped_events(), before.3, "dropped_events changed");
}

fn text(value: &str) -> ComponentValue {
    ComponentValue::Text(value.to_owned())
}

fn moved(x: i64) -> Transform {
    Transform::from_translation([x, 0, 0])
}

fn fnv64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

#[test]
fn apply_spawn_and_mutations_succeed_with_effects_and_events() {
    let mut scene = Scene::new();
    let effect = apply_scene_command(
        &mut scene,
        &SceneReplayCommand::Spawn {
            parent: None,
            name: Some("root".to_owned()),
            transform: Some(moved(10)),
        },
    )
    .unwrap();
    assert_eq!(effect, SceneReplayEffect::Spawned(EntityId(1)));
    assert_eq!(scene.name(EntityId(1)), Some("root"));
    assert_eq!(
        scene.transform(EntityId(1)).unwrap().translation_mm,
        [10, 0, 0]
    );

    let effect = apply_scene_command(
        &mut scene,
        &SceneReplayCommand::Spawn {
            parent: Some(EntityId(1)),
            name: None,
            transform: None,
        },
    )
    .unwrap();
    assert_eq!(effect, SceneReplayEffect::Spawned(EntityId(2)));
    assert_eq!(scene.parent(EntityId(2)), Some(EntityId(1)));

    assert_eq!(
        apply_scene_command(
            &mut scene,
            &SceneReplayCommand::SetName {
                entity: EntityId(2),
                name: "child".to_owned(),
            },
        )
        .unwrap(),
        SceneReplayEffect::ComponentSet {
            entity: EntityId(2),
            component: COMPONENT_NAME.to_owned(),
        }
    );
    assert_eq!(scene.name(EntityId(2)), Some("child"));

    assert_eq!(
        apply_scene_command(
            &mut scene,
            &SceneReplayCommand::SetTransform {
                entity: EntityId(2),
                transform: moved(42),
            },
        )
        .unwrap(),
        SceneReplayEffect::ComponentSet {
            entity: EntityId(2),
            component: COMPONENT_TRANSFORM.to_owned(),
        }
    );
    assert_eq!(
        scene.transform(EntityId(2)).unwrap().translation_mm,
        [42, 0, 0]
    );

    assert_eq!(
        apply_scene_command(
            &mut scene,
            &SceneReplayCommand::SetVisible {
                entity: EntityId(2),
                visible: false,
            },
        )
        .unwrap(),
        SceneReplayEffect::ComponentSet {
            entity: EntityId(2),
            component: COMPONENT_VISIBLE.to_owned(),
        }
    );
    assert!(!scene.visible(EntityId(2)).unwrap());

    assert_eq!(
        apply_scene_command(
            &mut scene,
            &SceneReplayCommand::SetComponent {
                entity: EntityId(2),
                name: "counter".to_owned(),
                value: ComponentValue::Int(7),
            },
        )
        .unwrap(),
        SceneReplayEffect::ComponentSet {
            entity: EntityId(2),
            component: "counter".to_owned(),
        }
    );
    assert_eq!(
        scene.get_component(EntityId(2), "counter").unwrap(),
        Some(&ComponentValue::Int(7))
    );

    assert_eq!(
        apply_scene_command(
            &mut scene,
            &SceneReplayCommand::SetParent {
                entity: EntityId(2),
                parent: None,
            },
        )
        .unwrap(),
        SceneReplayEffect::Reparented {
            entity: EntityId(2),
            old_parent: Some(EntityId(1)),
            new_parent: None,
        }
    );
    assert_eq!(scene.parent(EntityId(2)), None);
    assert_eq!(
        apply_scene_command(
            &mut scene,
            &SceneReplayCommand::SetParent {
                entity: EntityId(2),
                parent: Some(EntityId(1)),
            },
        )
        .unwrap(),
        SceneReplayEffect::Reparented {
            entity: EntityId(2),
            old_parent: None,
            new_parent: Some(EntityId(1)),
        }
    );
    assert_eq!(scene.parent(EntityId(2)), Some(EntityId(1)));

    let before_remove_events = scene.queued_event_count();
    assert_eq!(
        apply_scene_command(
            &mut scene,
            &SceneReplayCommand::RemoveComponent {
                entity: EntityId(2),
                name: "counter".to_owned(),
            },
        )
        .unwrap(),
        SceneReplayEffect::ComponentRemoved {
            entity: EntityId(2),
            component: "counter".to_owned(),
        }
    );
    assert_eq!(scene.queued_event_count(), before_remove_events + 1);
    assert_eq!(
        apply_scene_command(
            &mut scene,
            &SceneReplayCommand::RemoveComponent {
                entity: EntityId(2),
                name: "counter".to_owned(),
            },
        )
        .unwrap(),
        SceneReplayEffect::Applied,
        "removing an absent component is a successful no-op"
    );
    assert_eq!(scene.queued_event_count(), before_remove_events + 1);

    let before_signal = snapshot(&scene);
    let signal = "hello 世界\n\t✓".to_owned();
    assert_eq!(
        apply_scene_command(&mut scene, &SceneReplayCommand::Signal(signal)).unwrap(),
        SceneReplayEffect::Signal
    );
    assert_scene_unchanged(&scene, &before_signal);

    assert_eq!(
        apply_scene_command(
            &mut scene,
            &SceneReplayCommand::Despawn {
                entity: EntityId(2),
            },
        )
        .unwrap(),
        SceneReplayEffect::Despawned(EntityId(2))
    );
    assert!(!scene.contains(EntityId(2)));
    assert!(scene.contains(EntityId(1)));

    let events = scene.events();
    assert!(events.contains(&SceneEvent::Spawned {
        entity: EntityId(1)
    }));
    assert!(events.contains(&SceneEvent::Spawned {
        entity: EntityId(2)
    }));
    assert!(events.contains(&SceneEvent::Despawned {
        entity: EntityId(2)
    }));
    assert!(events.contains(&SceneEvent::Reparented {
        entity: EntityId(2),
        old_parent: Some(EntityId(1)),
        new_parent: None,
    }));
}

#[test]
fn apply_missing_entity_failures_are_atomic() {
    let mut scene = Scene::new();
    let existing = scene.try_spawn().unwrap();
    let missing = EntityId(99);
    let commands = [
        SceneReplayCommand::Despawn { entity: missing },
        SceneReplayCommand::SetParent {
            entity: missing,
            parent: None,
        },
        SceneReplayCommand::SetParent {
            entity: existing,
            parent: Some(missing),
        },
        SceneReplayCommand::SetTransform {
            entity: missing,
            transform: moved(1),
        },
        SceneReplayCommand::SetName {
            entity: missing,
            name: "x".to_owned(),
        },
        SceneReplayCommand::SetVisible {
            entity: missing,
            visible: false,
        },
        SceneReplayCommand::SetComponent {
            entity: missing,
            name: "counter".to_owned(),
            value: ComponentValue::Int(1),
        },
        SceneReplayCommand::RemoveComponent {
            entity: missing,
            name: "counter".to_owned(),
        },
        SceneReplayCommand::Spawn {
            parent: Some(missing),
            name: Some("n".to_owned()),
            transform: Some(moved(1)),
        },
    ];
    for command in &commands {
        let before = snapshot(&scene);
        let error = apply_scene_command(&mut scene, command).expect_err("command must fail");
        let expected_missing = match command {
            SceneReplayCommand::SetParent {
                parent: Some(parent),
                ..
            } => *parent,
            _ => missing,
        };
        assert!(
            matches!(
                error,
                SceneReplayError::Scene(SceneError::EntityNotFound(id)) if id == expected_missing
            ),
            "unexpected error for {command:?}: {error}"
        );
        assert_scene_unchanged(&scene, &before);
    }
    assert_eq!(scene.len(), 1);
    assert_eq!(scene.next_id(), 2);
}

#[test]
fn failed_spawn_restores_partial_name_transform_and_parent_mutations() {
    let mut scene = Scene::with_limits(SceneLimits {
        max_hierarchy_depth: 2,
        ..SceneLimits::default()
    });
    let root = scene.try_spawn().unwrap();
    let child = scene.try_spawn().unwrap();
    scene.set_parent(child, Some(root)).unwrap();
    let grandchild = scene.try_spawn().unwrap();
    scene.set_parent(grandchild, Some(child)).unwrap();
    let before = snapshot(&scene);

    // The new entity would be spawned, named and moved before reparenting fails
    // at the hierarchy depth limit; the rollback must restore ids and events too.
    let error = apply_scene_command(
        &mut scene,
        &SceneReplayCommand::Spawn {
            parent: Some(grandchild),
            name: Some("blocked".to_owned()),
            transform: Some(moved(5)),
        },
    )
    .expect_err("hierarchy depth limit");
    assert!(
        matches!(
            error,
            SceneReplayError::Scene(SceneError::HierarchyDepthExceeded { limit: 2 })
        ),
        "{error}"
    );
    assert_scene_unchanged(&scene, &before);
    assert_eq!(scene.len(), 3);
    assert_eq!(scene.next_id(), 4);

    // Too-long names and invalid transforms also fail without consuming an id.
    let too_long = "a".repeat(MAX_STRING_BYTES + 1);
    for command in [
        SceneReplayCommand::Spawn {
            parent: None,
            name: Some(too_long),
            transform: None,
        },
        SceneReplayCommand::Spawn {
            parent: None,
            name: Some("ok".to_owned()),
            transform: Some(Transform::from_trs(
                [0; 3],
                [0, 0, 0, 1 << 30],
                [0, 1 << 16, 1 << 16],
            )),
        },
    ] {
        let error = apply_scene_command(&mut scene, &command).expect_err("invalid spawn");
        assert!(matches!(error, SceneReplayError::Scene(_)), "{error}");
        assert_scene_unchanged(&scene, &before);
    }
}

#[test]
fn set_parent_cycle_and_self_parent_fail_atomically() {
    let mut scene = Scene::new();
    let root = scene.try_spawn().unwrap();
    let child = scene.try_spawn().unwrap();
    scene.set_parent(child, Some(root)).unwrap();
    let grandchild = scene.try_spawn().unwrap();
    scene.set_parent(grandchild, Some(child)).unwrap();
    let before = snapshot(&scene);

    let error = apply_scene_command(
        &mut scene,
        &SceneReplayCommand::SetParent {
            entity: root,
            parent: Some(grandchild),
        },
    )
    .expect_err("cycle");
    assert!(
        matches!(error, SceneReplayError::Scene(SceneError::Cycle(id)) if id == root),
        "{error}"
    );
    assert_scene_unchanged(&scene, &before);

    let error = apply_scene_command(
        &mut scene,
        &SceneReplayCommand::SetParent {
            entity: root,
            parent: Some(root),
        },
    )
    .expect_err("self parent");
    assert!(
        matches!(error, SceneReplayError::Scene(SceneError::SelfParent(id)) if id == root),
        "{error}"
    );
    assert_scene_unchanged(&scene, &before);
}

#[test]
fn signal_limit_and_effect_count_accumulation() {
    let mut scene = Scene::new();
    scene.try_spawn().unwrap();
    let before = snapshot(&scene);
    let digest_before = digest_scene(&scene);

    let max_signal = "s".repeat(MAX_SIGNAL_BYTES);
    let effect = apply_scene_command(&mut scene, &SceneReplayCommand::Signal(max_signal)).unwrap();
    assert_eq!(effect, SceneReplayEffect::Signal);
    assert_eq!(digest_scene(&scene), digest_before);
    assert_scene_unchanged(&scene, &before);

    let too_long = "s".repeat(MAX_SIGNAL_BYTES + 1);
    let error = apply_scene_command(&mut scene, &SceneReplayCommand::Signal(too_long))
        .expect_err("signal too long");
    match error {
        SceneReplayError::LimitExceeded { what, value, max } => {
            assert_eq!(what, "signal bytes");
            assert_eq!(value, (MAX_SIGNAL_BYTES + 1) as u64);
            assert_eq!(max, MAX_SIGNAL_BYTES as u64);
        }
        other => panic!("expected signal limit, got {other:?}"),
    }
    assert_scene_unchanged(&scene, &before);

    let mut counts = SceneReplayEffectCounts::default();
    let effects = [
        SceneReplayEffect::Spawned(EntityId(1)),
        SceneReplayEffect::Spawned(EntityId(2)),
        SceneReplayEffect::Instantiated {
            root: EntityId(3),
            entities: vec![EntityId(3), EntityId(4)],
        },
        SceneReplayEffect::Despawned(EntityId(2)),
        SceneReplayEffect::Reparented {
            entity: EntityId(1),
            old_parent: None,
            new_parent: Some(EntityId(3)),
        },
        SceneReplayEffect::ComponentSet {
            entity: EntityId(1),
            component: "counter".to_owned(),
        },
        SceneReplayEffect::ComponentRemoved {
            entity: EntityId(1),
            component: "counter".to_owned(),
        },
        SceneReplayEffect::Applied,
        SceneReplayEffect::Signal,
        SceneReplayEffect::Signal,
    ];
    for effect in &effects {
        counts.record(effect);
    }
    assert_eq!(
        counts,
        SceneReplayEffectCounts {
            spawned: 2,
            despawned: 1,
            components_set: 1,
            components_removed: 1,
            prefabs: 1,
            signals: 2,
        }
    );
}

#[test]
fn set_component_and_transform_failures_are_atomic() {
    let mut scene = Scene::new();
    let entity = scene.try_spawn().unwrap();
    scene.set_component(entity, "keep", text("value")).unwrap();
    let before = snapshot(&scene);

    let invalid_name = apply_scene_command(
        &mut scene,
        &SceneReplayCommand::SetComponent {
            entity,
            name: "Bad Name".to_owned(),
            value: ComponentValue::Int(1),
        },
    )
    .expect_err("invalid name");
    assert!(
        matches!(invalid_name, SceneReplayError::Scene(SceneError::InvalidComponentName(ref name)) if name == "Bad Name"),
        "{invalid_name}"
    );
    assert_scene_unchanged(&scene, &before);

    let non_finite = apply_scene_command(
        &mut scene,
        &SceneReplayCommand::SetComponent {
            entity,
            name: "bad".to_owned(),
            value: ComponentValue::Float(f64::NAN),
        },
    )
    .expect_err("non-finite float");
    assert!(
        matches!(
            non_finite,
            SceneReplayError::Scene(SceneError::InvalidComponentValue(_))
        ),
        "{non_finite}"
    );
    assert_scene_unchanged(&scene, &before);

    let too_long = apply_scene_command(
        &mut scene,
        &SceneReplayCommand::SetComponent {
            entity,
            name: "big".to_owned(),
            value: text(&"x".repeat(MAX_STRING_BYTES + 1)),
        },
    )
    .expect_err("too-long string");
    assert!(
        matches!(
            too_long,
            SceneReplayError::Scene(SceneError::StringTooLong { .. })
        ),
        "{too_long}"
    );
    assert_scene_unchanged(&scene, &before);

    let long_name = apply_scene_command(
        &mut scene,
        &SceneReplayCommand::SetName {
            entity,
            name: "n".repeat(MAX_STRING_BYTES + 1),
        },
    )
    .expect_err("too-long name");
    assert!(
        matches!(
            long_name,
            SceneReplayError::Scene(SceneError::StringTooLong { .. })
        ),
        "{long_name}"
    );
    assert_scene_unchanged(&scene, &before);

    let bad_scale = Transform::from_trs([0; 3], [0, 0, 0, 1 << 30], [0, 1 << 16, 1 << 16]);
    let bad_transform = apply_scene_command(
        &mut scene,
        &SceneReplayCommand::SetTransform {
            entity,
            transform: bad_scale,
        },
    )
    .expect_err("zero scale");
    assert!(
        matches!(
            bad_transform,
            SceneReplayError::Scene(SceneError::InvalidTransform(_))
        ),
        "{bad_transform}"
    );
    assert_scene_unchanged(&scene, &before);

    assert_eq!(
        scene.get_component(entity, "keep").unwrap(),
        Some(&text("value"))
    );
}

#[test]
fn prefab_instantiation_succeeds_and_failures_are_atomic() {
    let mut template = Scene::new();
    apply_scene_command(
        &mut template,
        &SceneReplayCommand::Spawn {
            parent: None,
            name: Some("tpl-root".to_owned()),
            transform: Some(moved(1)),
        },
    )
    .unwrap();
    apply_scene_command(
        &mut template,
        &SceneReplayCommand::Spawn {
            parent: Some(EntityId(1)),
            name: Some("tpl-child".to_owned()),
            transform: None,
        },
    )
    .unwrap();
    let prefab = Prefab::capture(&template, EntityId(1), "unit").unwrap();
    assert_eq!(prefab.len(), 2);

    let mut scene = Scene::new();
    let parent = scene.try_spawn().unwrap();
    let effect = apply_scene_command(
        &mut scene,
        &SceneReplayCommand::InstantiatePrefab {
            prefab: prefab.clone(),
            parent: Some(parent),
            root_local_override: Some(moved(99)),
        },
    )
    .unwrap();
    let (root, entities) = match effect {
        SceneReplayEffect::Instantiated { root, entities } => (root, entities),
        other => panic!("expected Instantiated, got {other:?}"),
    };
    assert_eq!(root, EntityId(2));
    assert_eq!(entities, vec![EntityId(2), EntityId(3)]);
    assert_eq!(scene.parent(root), Some(parent));
    assert_eq!(scene.transform(root).unwrap().translation_mm, [99, 0, 0]);
    assert_eq!(scene.name(root), Some("tpl-root"));
    let child = EntityId(3);
    assert_eq!(scene.parent(child), Some(root));
    assert_eq!(scene.name(child), Some("tpl-child"));

    let before = snapshot(&scene);

    let missing_parent = apply_scene_command(
        &mut scene,
        &SceneReplayCommand::InstantiatePrefab {
            prefab: prefab.clone(),
            parent: Some(EntityId(99)),
            root_local_override: None,
        },
    )
    .expect_err("missing parent");
    assert!(
        matches!(
            missing_parent,
            SceneReplayError::Scene(SceneError::EntityNotFound(EntityId(99)))
        ),
        "{missing_parent}"
    );
    assert_scene_unchanged(&scene, &before);

    let bad_override = apply_scene_command(
        &mut scene,
        &SceneReplayCommand::InstantiatePrefab {
            prefab: prefab.clone(),
            parent: None,
            root_local_override: Some(Transform::from_trs(
                [0; 3],
                [0, 0, 0, 1 << 30],
                [-1, 1 << 16, 1 << 16],
            )),
        },
    )
    .expect_err("invalid override");
    assert!(
        matches!(
            bad_override,
            SceneReplayError::Scene(SceneError::InvalidTransform(_))
        ),
        "{bad_override}"
    );
    assert_scene_unchanged(&scene, &before);

    let empty_prefab = Prefab {
        name: "broken".to_owned(),
        entities: Vec::new(),
    };
    let bad_prefab = apply_scene_command(
        &mut scene,
        &SceneReplayCommand::InstantiatePrefab {
            prefab: empty_prefab,
            parent: None,
            root_local_override: None,
        },
    )
    .expect_err("empty prefab");
    assert!(
        matches!(
            bad_prefab,
            SceneReplayError::Scene(SceneError::InvalidPrefab(_))
        ),
        "{bad_prefab}"
    );
    assert_scene_unchanged(&scene, &before);
    assert_eq!(scene.next_id(), 4);
}

#[test]
fn digest_scene_tracks_canonical_text_and_ignores_event_queue() {
    let mut scene = Scene::new();
    apply_scene_command(
        &mut scene,
        &SceneReplayCommand::Spawn {
            parent: None,
            name: Some("d".to_owned()),
            transform: Some(moved(3)),
        },
    )
    .unwrap();
    let digest = digest_scene(&scene);
    let reloaded = Scene::from_text(&scene.to_text()).unwrap();
    assert_eq!(digest_scene(&reloaded), digest);
    assert_eq!(digest_scene(&scene), digest);

    // Draining events changes neither the text nor the digest.
    scene.drain_events().for_each(drop);
    assert_eq!(digest_scene(&scene), digest);

    apply_scene_command(
        &mut scene,
        &SceneReplayCommand::SetName {
            entity: EntityId(1),
            name: "changed".to_owned(),
        },
    )
    .unwrap();
    assert_ne!(digest_scene(&scene), digest);
}

fn seeded_scene() -> Scene {
    let mut scene = Scene::new();
    let root = scene.try_spawn().unwrap();
    scene
        .set_component(root, "counter", ComponentValue::Int(0))
        .unwrap();
    scene.drain_events().for_each(drop);
    scene
}

fn template_prefab() -> Prefab {
    let mut template = Scene::new();
    apply_scene_command(
        &mut template,
        &SceneReplayCommand::Spawn {
            parent: None,
            name: Some("tpl-root".to_owned()),
            transform: Some(moved(1)),
        },
    )
    .unwrap();
    apply_scene_command(
        &mut template,
        &SceneReplayCommand::Spawn {
            parent: Some(EntityId(1)),
            name: Some("tpl-child".to_owned()),
            transform: None,
        },
    )
    .unwrap();
    Prefab::capture(&template, EntityId(1), "unit").unwrap()
}

fn demo_replay() -> (SceneReplay, Vec<WorldDigest>) {
    let mut scene = seeded_scene();
    let prefab = template_prefab();
    let mut recorder = SceneReplayRecorder::new(&scene, DT).unwrap();
    let mut digests = Vec::new();
    let mut stats = BTreeMap::new();
    stats.insert("hp".to_owned(), ComponentValue::Int(100));
    stats.insert(
        "tags".to_owned(),
        ComponentValue::List(vec![text("a"), ComponentValue::Float(1.5)]),
    );

    digests.push(
        recorder
            .step(
                &mut scene,
                &[
                    SceneReplayCommand::Spawn {
                        parent: Some(EntityId(1)),
                        name: Some("hero".to_owned()),
                        transform: Some(moved(10)),
                    },
                    SceneReplayCommand::SetComponent {
                        entity: EntityId(2),
                        name: "stats".to_owned(),
                        value: ComponentValue::Map(stats),
                    },
                    SceneReplayCommand::Signal("frame 0 ✓\n".to_owned()),
                ],
            )
            .unwrap(),
    );
    digests.push(
        recorder
            .step(
                &mut scene,
                &[
                    SceneReplayCommand::SetName {
                        entity: EntityId(2),
                        name: "hero2".to_owned(),
                    },
                    SceneReplayCommand::SetTransform {
                        entity: EntityId(2),
                        transform: moved(20),
                    },
                    SceneReplayCommand::SetVisible {
                        entity: EntityId(2),
                        visible: false,
                    },
                    SceneReplayCommand::SetParent {
                        entity: EntityId(2),
                        parent: None,
                    },
                ],
            )
            .unwrap(),
    );
    digests.push(
        recorder
            .step(
                &mut scene,
                &[
                    SceneReplayCommand::InstantiatePrefab {
                        prefab,
                        parent: Some(EntityId(1)),
                        root_local_override: Some(moved(50)),
                    },
                    SceneReplayCommand::SetComponent {
                        entity: EntityId(2),
                        name: "counter".to_owned(),
                        value: ComponentValue::Int(1),
                    },
                    SceneReplayCommand::Signal("frame 2".to_owned()),
                ],
            )
            .unwrap(),
    );
    digests.push(
        recorder
            .step(
                &mut scene,
                &[
                    SceneReplayCommand::RemoveComponent {
                        entity: EntityId(2),
                        name: "stats".to_owned(),
                    },
                    SceneReplayCommand::SetParent {
                        entity: EntityId(2),
                        parent: Some(EntityId(1)),
                    },
                    SceneReplayCommand::Despawn {
                        entity: EntityId(4),
                    },
                ],
            )
            .unwrap(),
    );
    digests.push(
        recorder
            .step(
                &mut scene,
                &[
                    SceneReplayCommand::Despawn {
                        entity: EntityId(2),
                    },
                    SceneReplayCommand::Signal("done".to_owned()),
                ],
            )
            .unwrap(),
    );
    (recorder.finish(), digests)
}

#[test]
fn record_and_play_multi_frame_scene_commands_clean() {
    let initial = seeded_scene();
    let (replay, digests) = demo_replay();
    assert_eq!(replay.dt_ns(), DT);
    assert_eq!(replay.len(), 5);
    assert!(!replay.is_empty());
    assert_eq!(replay.initial_text(), initial.to_text());
    assert_eq!(replay.initial_digest(), digest_scene(&initial));
    assert_eq!(replay.frames().len(), 5);
    for (index, frame) in replay.frames().iter().enumerate() {
        assert_eq!(frame.frame(), index as u64);
        assert_eq!(frame.digest(), digests[index]);
    }
    assert_eq!(replay.frames()[0].commands().len(), 3);
    assert_eq!(
        replay.frames()[0].commands()[2],
        SceneReplayCommand::Signal("frame 0 ✓\n".to_owned())
    );
    assert_eq!(replay.frames()[2].commands().len(), 3);

    let report = replay.play().unwrap();
    assert!(report.is_clean(), "{:?}", report.divergence);
    assert_eq!(report.divergence, None);
    assert_eq!(report.frames_played, 5);
    assert_eq!(report.final_digest, *digests.last().unwrap());
    assert_eq!(report.final_digest, replay.frames()[4].digest());
    assert_eq!(
        report.effects,
        SceneReplayEffectCounts {
            spawned: 1,
            despawned: 2,
            components_set: 5,
            components_removed: 1,
            prefabs: 1,
            signals: 3,
        }
    );
    let clean = report.into_result().expect("clean report converts to Ok");
    assert_eq!(clean.final_digest, *digests.last().unwrap());
}

#[test]
fn repeated_play_same_replay_and_play_with_are_clean() {
    let (replay, _) = demo_replay();
    let first = replay.play().unwrap();
    let second = replay.play().unwrap();
    assert!(first.is_clean());
    assert_eq!(first, second, "playing &self twice gives the same report");

    let mut calls = Vec::new();
    let mut dts = Vec::new();
    let with_hook = replay
        .play_with(|scene, dt| {
            calls.push(calls.len());
            dts.push(dt);
            // Observing without mutating must not affect the digest.
            assert!(!scene.is_empty());
        })
        .unwrap();
    assert_eq!(calls.len(), 5);
    assert_eq!(calls, vec![0, 1, 2, 3, 4]);
    assert_eq!(dts, vec![DT; 5]);
    assert!(with_hook.is_clean());
    assert_eq!(with_hook.final_digest, first.final_digest);
    assert_eq!(with_hook.effects, first.effects);

    let bytes = replay.to_bytes();
    let decoded = SceneReplay::from_bytes(&bytes).unwrap();
    let decoded_report = decoded.play().unwrap();
    assert!(decoded_report.is_clean());
    assert_eq!(decoded_report.final_digest, first.final_digest);
}

#[test]
fn step_failure_restores_scene_events_and_does_not_advance_frames() {
    let mut scene = seeded_scene();
    let mut recorder = SceneReplayRecorder::new(&scene, DT).unwrap();
    recorder
        .step(&mut scene, &[SceneReplayCommand::Signal("ok".to_owned())])
        .unwrap();
    let before = snapshot(&scene);
    let before_digest = digest_scene(&scene);

    let mut advance_calls = 0usize;
    let error = recorder
        .step_with(
            &mut scene,
            &[
                SceneReplayCommand::SetName {
                    entity: EntityId(1),
                    name: "changed".to_owned(),
                },
                SceneReplayCommand::SetComponent {
                    entity: EntityId(1),
                    name: "counter".to_owned(),
                    value: ComponentValue::Int(5),
                },
                SceneReplayCommand::Signal("never".to_owned()),
                SceneReplayCommand::Despawn {
                    entity: EntityId(99),
                },
            ],
            |_, _| advance_calls += 1,
        )
        .expect_err("missing entity fails the batch");
    assert!(
        matches!(
            error,
            SceneReplayError::Scene(SceneError::EntityNotFound(EntityId(99)))
        ),
        "{error}"
    );
    assert_eq!(
        advance_calls, 0,
        "advance must not run after a failed command"
    );
    assert_scene_unchanged(&scene, &before);
    assert_eq!(digest_scene(&scene), before_digest);

    // The failed batch recorded nothing and did not advance the frame index.
    let digest1 = recorder
        .step(&mut scene, &[SceneReplayCommand::Signal("next".to_owned())])
        .unwrap();
    let replay = recorder.finish();
    assert_eq!(replay.len(), 2);
    assert_eq!(replay.frames()[0].frame(), 0);
    assert_eq!(replay.frames()[1].frame(), 1);
    assert_eq!(replay.frames()[1].digest(), digest1);
    assert_eq!(
        replay.frames()[1].commands(),
        &[SceneReplayCommand::Signal("next".to_owned())]
    );
    let report = replay.play().unwrap();
    assert!(report.is_clean());
    assert_eq!(report.frames_played, 2);
    assert_eq!(report.effects.signals, 2);
}

#[test]
fn recorder_validates_dt_command_count_frame_bytes_and_signal_bytes() {
    let scene = Scene::new();
    assert!(matches!(
        SceneReplayRecorder::new(&scene, 0),
        Err(SceneReplayError::ZeroDt)
    ));
    match SceneReplayRecorder::new(&scene, MAX_DT_NS + 1) {
        Err(SceneReplayError::LimitExceeded { what, value, max }) => {
            assert_eq!(what, "dt_ns");
            assert_eq!(value, MAX_DT_NS + 1);
            assert_eq!(max, MAX_DT_NS);
        }
        other => panic!("expected dt limit, got {other:?}"),
    }
    let max_dt_recorder = SceneReplayRecorder::new(&scene, MAX_DT_NS).unwrap();
    assert_eq!(max_dt_recorder.finish().dt_ns(), MAX_DT_NS);

    let mut scene = Scene::new();
    scene.try_spawn().unwrap();
    let mut recorder = SceneReplayRecorder::new(&scene, DT).unwrap();
    let before = snapshot(&scene);

    let too_many = vec![SceneReplayCommand::Signal(String::new()); MAX_COMMANDS_PER_FRAME + 1];
    match recorder.step(&mut scene, &too_many) {
        Err(SceneReplayError::LimitExceeded { what, value, max }) => {
            assert_eq!(what, "commands per frame");
            assert_eq!(value, (MAX_COMMANDS_PER_FRAME + 1) as u64);
            assert_eq!(max, MAX_COMMANDS_PER_FRAME as u64);
        }
        other => panic!("expected command-count limit, got {other:?}"),
    }
    assert_scene_unchanged(&scene, &before);

    let big_signals = vec![SceneReplayCommand::Signal("x".repeat(MAX_SIGNAL_BYTES)); 64];
    match recorder.step(&mut scene, &big_signals) {
        Err(SceneReplayError::LimitExceeded { what, value, max }) => {
            assert_eq!(what, "frame bytes");
            assert_eq!(value, (64 * (1 + 4 + MAX_SIGNAL_BYTES)) as u64);
            assert_eq!(max, MAX_FRAME_COMMAND_BYTES as u64);
        }
        other => panic!("expected frame-bytes limit, got {other:?}"),
    }
    assert_scene_unchanged(&scene, &before);

    let oversized_signal = [SceneReplayCommand::Signal("x".repeat(MAX_SIGNAL_BYTES + 1))];
    match recorder.step(&mut scene, &oversized_signal) {
        Err(SceneReplayError::LimitExceeded { what, value, max }) => {
            assert_eq!(what, "signal bytes");
            assert_eq!(value, (MAX_SIGNAL_BYTES + 1) as u64);
            assert_eq!(max, MAX_SIGNAL_BYTES as u64);
        }
        other => panic!("expected signal-bytes limit, got {other:?}"),
    }
    assert_scene_unchanged(&scene, &before);

    // None of the rejected steps consumed a frame; the next valid step is frame 0.
    let digest = recorder.step(&mut scene, &[]).unwrap();
    let replay = recorder.finish();
    assert_eq!(replay.len(), 1);
    assert_eq!(replay.frames()[0].frame(), 0);
    assert_eq!(replay.frames()[0].digest(), digest);
    assert!(replay.frames()[0].commands().is_empty());
    let report = replay.play().unwrap();
    assert!(report.is_clean());
    assert_eq!(report.final_digest, digest);
}

fn increment_counter(scene: &mut Scene, dt_ns: u64) {
    assert!(dt_ns > 0);
    let current = scene
        .get_component(EntityId(1), "counter")
        .unwrap()
        .and_then(ComponentValue::as_i64)
        .unwrap();
    scene
        .set_component(EntityId(1), "counter", ComponentValue::Int(current + 1))
        .unwrap();
}

#[test]
fn step_with_advance_is_replayed_clean_and_detects_different_hooks() {
    let mut scene = seeded_scene();
    let mut recorder = SceneReplayRecorder::new(&scene, DT).unwrap();
    let d0 = recorder
        .step_with(
            &mut scene,
            &[SceneReplayCommand::Spawn {
                parent: None,
                name: Some("a".to_owned()),
                transform: None,
            }],
            increment_counter,
        )
        .unwrap();
    let d1 = recorder
        .step_with(
            &mut scene,
            &[SceneReplayCommand::SetName {
                entity: EntityId(2),
                name: "b".to_owned(),
            }],
            increment_counter,
        )
        .unwrap();
    assert_eq!(
        scene.get_component(EntityId(1), "counter").unwrap(),
        Some(&ComponentValue::Int(2))
    );
    let replay = recorder.finish();
    assert_eq!(replay.frames()[0].digest(), d0);
    assert_eq!(replay.frames()[1].digest(), d1);

    let clean = replay.play_with(increment_counter).unwrap();
    assert!(clean.is_clean(), "{:?}", clean.divergence);
    assert_eq!(clean.frames_played, 2);
    assert_eq!(clean.final_digest, d1);
    assert_eq!(clean.effects.spawned, 1);
    assert_eq!(clean.effects.components_set, 1);

    // `play` has no advance hook: frame 0's digest differs because the external
    // counter system never ran.
    let plain = replay.play().unwrap();
    assert!(!plain.is_clean());
    let divergence = plain.divergence.clone().expect("divergence");
    assert_eq!(divergence.frame, 0);
    assert_eq!(divergence.expected, d0);
    assert_eq!(divergence.command_error, None);
    assert_ne!(divergence.expected, divergence.actual);
    assert_eq!(plain.frames_played, 0);
    assert_eq!(plain.final_digest, divergence.actual);
    assert_eq!(
        plain.effects,
        SceneReplayEffectCounts {
            spawned: 1,
            ..SceneReplayEffectCounts::default()
        }
    );
    let mut expected_scene = Scene::from_text(replay.initial_text()).unwrap();
    for command in replay.frames()[0].commands() {
        apply_scene_command(&mut expected_scene, command).unwrap();
    }
    assert_eq!(divergence.actual, digest_scene(&expected_scene));

    // A different advance (counter + 2) diverges at the first frame as well.
    let different = replay
        .play_with(|scene, dt| {
            assert_eq!(dt, DT);
            let current = scene
                .get_component(EntityId(1), "counter")
                .unwrap()
                .and_then(ComponentValue::as_i64)
                .unwrap();
            scene
                .set_component(EntityId(1), "counter", ComponentValue::Int(current + 2))
                .unwrap();
        })
        .unwrap();
    assert!(!different.is_clean());
    let divergence = different.divergence.expect("divergence");
    assert_eq!(divergence.frame, 0);
    assert_eq!(divergence.expected, d0);
    assert_eq!(divergence.command_error, None);
    assert_ne!(divergence.actual, d0);
    assert_eq!(different.frames_played, 0);
    assert_eq!(different.final_digest, divergence.actual);
}

#[test]
fn play_with_injection_diverges_stops_and_reports_correct_fields() {
    let mut scene = seeded_scene();
    let mut recorder = SceneReplayRecorder::new(&scene, DT).unwrap();
    recorder
        .step(
            &mut scene,
            &[SceneReplayCommand::Spawn {
                parent: None,
                name: Some("a".to_owned()),
                transform: None,
            }],
        )
        .unwrap();
    let d1 = recorder
        .step(
            &mut scene,
            &[SceneReplayCommand::SetName {
                entity: EntityId(2),
                name: "b".to_owned(),
            }],
        )
        .unwrap();
    let d2 = recorder
        .step(
            &mut scene,
            &[SceneReplayCommand::SetVisible {
                entity: EntityId(2),
                visible: false,
            }],
        )
        .unwrap();
    let replay = recorder.finish();

    let mut calls = 0usize;
    let mut injected = None;
    let report = replay
        .play_with(|scene, dt| {
            assert_eq!(dt, DT);
            calls += 1;
            if calls == 2 {
                scene.try_spawn().unwrap();
                injected = Some(digest_scene(scene));
            }
        })
        .unwrap();
    assert_eq!(calls, 2, "playback stops right after the diverged frame");
    let injected = injected.expect("injected on the second frame");
    let divergence = report.divergence.clone().expect("divergence");
    assert_eq!(
        divergence,
        SceneReplayDivergence {
            frame: 1,
            expected: d1,
            actual: injected,
            command_error: None,
        }
    );
    assert_eq!(report.frames_played, 1);
    assert_eq!(report.final_digest, injected);
    // Frame 0's Spawn and frame 1's SetName applied before the injection.
    assert_eq!(
        report.effects,
        SceneReplayEffectCounts {
            spawned: 1,
            components_set: 1,
            ..SceneReplayEffectCounts::default()
        }
    );
    match report.into_result() {
        Err(SceneReplayError::Diverged(diverged)) => assert_eq!(diverged.frame, 1),
        other => panic!("expected Diverged, got {other:?}"),
    }
    // The replay is unmodified and still plays clean without the hook.
    let clean = replay.play().unwrap();
    assert!(clean.is_clean());
    assert_eq!(clean.frames_played, 3);
    assert_eq!(clean.final_digest, d2);
}

fn push_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn push_u64(out: &mut Vec<u8>, value: u64) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn wrap_scene_payload(payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(27 + payload.len());
    out.extend_from_slice(b"TRITSCENEREPLAY");
    out.extend_from_slice(&1u32.to_le_bytes());
    out.extend_from_slice(&fnv64(payload).to_le_bytes());
    out.extend_from_slice(payload);
    out
}

#[test]
fn command_failure_during_play_reports_divergence_frame_and_error() {
    let initial_scene = Scene::new();
    let initial_text = initial_scene.to_text();
    let initial_digest = digest_scene(&initial_scene);
    let mut after_spawn = Scene::new();
    apply_scene_command(
        &mut after_spawn,
        &SceneReplayCommand::Spawn {
            parent: None,
            name: Some("x".to_owned()),
            transform: None,
        },
    )
    .unwrap();
    let frame0_digest = digest_scene(&after_spawn);
    let frame1_expected = WorldDigest::from_bytes([0xaa; 16]);

    let mut payload = Vec::new();
    push_u64(&mut payload, DT);
    push_u32(&mut payload, initial_text.len() as u32);
    payload.extend_from_slice(initial_text.as_bytes());
    payload.extend_from_slice(&initial_digest.as_bytes());
    push_u32(&mut payload, 2);

    // Frame 0: Spawn { parent: None, name: Some("x"), transform: None }.
    push_u64(&mut payload, 0);
    payload.extend_from_slice(&frame0_digest.as_bytes());
    push_u32(&mut payload, 1);
    payload.extend_from_slice(&[1, 0, 1, 1, 0, 0, 0, b'x', 0]);

    // Frame 1: Despawn { entity: EntityId(99) } against an entity id that does not exist.
    push_u64(&mut payload, 1);
    payload.extend_from_slice(&frame1_expected.as_bytes());
    push_u32(&mut payload, 1);
    payload.push(2);
    push_u64(&mut payload, 99);

    let replay = SceneReplay::from_bytes(&wrap_scene_payload(&payload)).unwrap();
    assert_eq!(replay.len(), 2);
    let report = replay.play().unwrap();
    assert!(!report.is_clean());
    let divergence = report.divergence.clone().expect("divergence");
    assert_eq!(divergence.frame, 1);
    assert_eq!(divergence.expected, frame1_expected);
    assert_eq!(divergence.actual, frame0_digest);
    assert_eq!(report.frames_played, 1);
    assert_eq!(report.final_digest, frame0_digest);
    assert_eq!(
        report.effects,
        SceneReplayEffectCounts {
            spawned: 1,
            ..SceneReplayEffectCounts::default()
        }
    );
    let command_error = divergence.command_error.expect("command_error");
    assert!(command_error.contains("99"), "{command_error}");
    let message = report.clone().into_result().unwrap_err().to_string();
    assert!(message.contains("frame 1"), "{message}");
    assert!(message.contains("99"), "{message}");
    match report.into_result() {
        Err(SceneReplayError::Diverged(diverged)) => {
            assert_eq!(diverged.frame, 1);
            assert!(diverged.command_error.is_some());
        }
        other => panic!("expected Diverged, got {other:?}"),
    }
}

#[test]
fn empty_replay_is_clean_roundtrips_and_never_calls_advance() {
    let scene = seeded_scene();
    let recorder = SceneReplayRecorder::new(&scene, DT).unwrap();
    let replay = recorder.finish();
    assert!(replay.is_empty());
    assert_eq!(replay.len(), 0);
    assert_eq!(replay.dt_ns(), DT);
    assert_eq!(replay.initial_digest(), digest_scene(&scene));
    assert_eq!(replay.initial_text(), scene.to_text());

    let mut calls = 0usize;
    let report = replay
        .play_with(|_, _| calls += 1)
        .expect("empty replay plays");
    assert_eq!(calls, 0);
    assert!(report.is_clean());
    assert_eq!(report.divergence, None);
    assert_eq!(report.frames_played, 0);
    assert_eq!(report.final_digest, replay.initial_digest());
    assert_eq!(report.effects, SceneReplayEffectCounts::default());
    assert!(report.into_result().is_ok());

    let bytes = replay.to_bytes();
    let decoded = SceneReplay::from_bytes(&bytes).unwrap();
    assert_eq!(decoded, replay);
    assert_eq!(decoded.to_bytes(), bytes);
    let report = decoded.play().unwrap();
    assert!(report.is_clean());
    assert_eq!(report.final_digest, decoded.initial_digest());
}

fn rich_transform() -> Transform {
    Transform::from_trs(
        [i64::MIN, i64::MAX, -7],
        [0, 0, 0, 1 << 30],
        [1, 1 << 16, 1 << 20],
    )
}

fn rich_data_value() -> ComponentValue {
    let mut inner = BTreeMap::new();
    inner.insert("line".to_owned(), text("line1\nline2\t\"\\✓🎉"));
    inner.insert(
        "nested".to_owned(),
        ComponentValue::List(vec![
            ComponentValue::Null,
            ComponentValue::Bool(true),
            ComponentValue::Bool(false),
            ComponentValue::Int(i64::MIN),
            ComponentValue::Int(i64::MAX),
            ComponentValue::Float(1.5),
            ComponentValue::Float(-2.25),
            ComponentValue::Float(f64::MAX),
            text("é"),
        ]),
    );
    inner.insert(
        "vec".to_owned(),
        ComponentValue::Vec3i([i64::MIN, 0, i64::MAX]),
    );
    let mut data = BTreeMap::new();
    data.insert("empty".to_owned(), text(""));
    data.insert("inner".to_owned(), ComponentValue::Map(inner));
    data.insert("neg".to_owned(), ComponentValue::Int(-1));
    ComponentValue::Map(data)
}

/// A replay that exercises every scene command variant with Unicode, newlines,
/// extreme integers, finite floats, nested lists/maps and a prefab.
fn rich_replay() -> SceneReplay {
    let mut scene = seeded_scene();
    let mut recorder = SceneReplayRecorder::new(&scene, DT).unwrap();
    recorder
        .step(
            &mut scene,
            &[
                SceneReplayCommand::Spawn {
                    parent: None,
                    name: Some("实体\n🎉\"".to_owned()),
                    transform: Some(rich_transform()),
                },
                SceneReplayCommand::SetName {
                    entity: EntityId(2),
                    name: "name\n\t世界".to_owned(),
                },
                SceneReplayCommand::SetTransform {
                    entity: EntityId(2),
                    transform: moved(-123_456_789),
                },
                SceneReplayCommand::SetVisible {
                    entity: EntityId(2),
                    visible: false,
                },
                SceneReplayCommand::SetComponent {
                    entity: EntityId(2),
                    name: "data".to_owned(),
                    value: rich_data_value(),
                },
                SceneReplayCommand::Signal("信号\n\t\r\"\\✓🎉".to_owned()),
            ],
        )
        .unwrap();
    recorder
        .step(
            &mut scene,
            &[
                SceneReplayCommand::RemoveComponent {
                    entity: EntityId(2),
                    name: "data".to_owned(),
                },
                SceneReplayCommand::SetParent {
                    entity: EntityId(2),
                    parent: Some(EntityId(1)),
                },
                SceneReplayCommand::InstantiatePrefab {
                    prefab: template_prefab(),
                    parent: Some(EntityId(1)),
                    root_local_override: Some(rich_transform()),
                },
                SceneReplayCommand::Signal(String::new()),
            ],
        )
        .unwrap();
    recorder
        .step(
            &mut scene,
            &[
                SceneReplayCommand::SetParent {
                    entity: EntityId(2),
                    parent: None,
                },
                SceneReplayCommand::Despawn {
                    entity: EntityId(4),
                },
                SceneReplayCommand::Spawn {
                    parent: Some(EntityId(1)),
                    name: None,
                    transform: None,
                },
                SceneReplayCommand::Despawn {
                    entity: EntityId(2),
                },
                SceneReplayCommand::Signal("end".to_owned()),
            ],
        )
        .unwrap();
    recorder.finish()
}

#[test]
fn bytes_roundtrip_all_command_variants_and_extreme_values() {
    let replay = rich_replay();
    let bytes = replay.to_bytes();
    assert_eq!(&bytes[..15], b"TRITSCENEREPLAY");
    assert_eq!(&bytes[15..19], &1u32.to_le_bytes());
    let stored = u64::from_le_bytes(bytes[19..27].try_into().unwrap());
    assert_eq!(stored, fnv64(&bytes[27..]));

    let decoded = SceneReplay::from_bytes(&bytes).unwrap();
    assert_eq!(decoded, replay);
    assert_eq!(decoded.to_bytes(), bytes, "encoding is byte-stable");
    assert_eq!(decoded.len(), 3);
    assert_eq!(decoded.dt_ns(), DT);
    assert_eq!(decoded.initial_text(), replay.initial_text());
    assert_eq!(decoded.initial_digest(), replay.initial_digest());

    let mut seen = [false; 10];
    for frame in decoded.frames() {
        for command in frame.commands() {
            match command {
                SceneReplayCommand::Spawn { .. } => seen[0] = true,
                SceneReplayCommand::Despawn { .. } => seen[1] = true,
                SceneReplayCommand::SetParent { .. } => seen[2] = true,
                SceneReplayCommand::SetTransform { .. } => seen[3] = true,
                SceneReplayCommand::SetName { .. } => seen[4] = true,
                SceneReplayCommand::SetVisible { .. } => seen[5] = true,
                SceneReplayCommand::SetComponent { .. } => seen[6] = true,
                SceneReplayCommand::RemoveComponent { .. } => seen[7] = true,
                SceneReplayCommand::InstantiatePrefab { .. } => seen[8] = true,
                SceneReplayCommand::Signal(_) => seen[9] = true,
            }
        }
    }
    assert!(
        seen.iter().all(|&hit| hit),
        "missing command variant: {seen:?}"
    );

    // Extreme values, Unicode, newlines, floats and nested values survive.
    assert_eq!(
        decoded.frames()[0].commands()[0],
        SceneReplayCommand::Spawn {
            parent: None,
            name: Some("实体\n🎉\"".to_owned()),
            transform: Some(rich_transform()),
        }
    );
    assert_eq!(
        decoded.frames()[0].commands()[4],
        SceneReplayCommand::SetComponent {
            entity: EntityId(2),
            name: "data".to_owned(),
            value: rich_data_value(),
        }
    );
    assert_eq!(
        decoded.frames()[0].commands()[5],
        SceneReplayCommand::Signal("信号\n\t\r\"\\✓🎉".to_owned())
    );
    assert_eq!(
        decoded.frames()[1].commands()[2],
        SceneReplayCommand::InstantiatePrefab {
            prefab: template_prefab(),
            parent: Some(EntityId(1)),
            root_local_override: Some(rich_transform()),
        }
    );

    let report = decoded.play().unwrap();
    assert!(report.is_clean(), "{:?}", report.divergence);
    assert_eq!(report.frames_played, 3);
    assert_eq!(report.final_digest, decoded.frames()[2].digest());
}

#[test]
fn bytes_encoding_is_deterministic_and_canonical() {
    let replay = rich_replay();
    let bytes = replay.to_bytes();
    assert_eq!(replay.to_bytes(), bytes);
    assert_eq!(replay.clone().to_bytes(), bytes);

    let decoded = SceneReplay::from_bytes(&bytes).unwrap();
    assert_eq!(decoded.to_bytes(), bytes);

    // Re-recording the same command sequence from the same initial scene gives
    // byte-identical output.
    let again = rich_replay();
    assert_eq!(again, replay);
    assert_eq!(again.to_bytes(), bytes);
}

fn valid_scene_head_parts() -> (String, WorldDigest) {
    let scene = Scene::new();
    (scene.to_text(), digest_scene(&scene))
}

fn scene_head(dt: u64, text: &str, digest: WorldDigest, frame_count: u32) -> Vec<u8> {
    let mut payload = Vec::new();
    push_u64(&mut payload, dt);
    push_u32(&mut payload, text.len() as u32);
    payload.extend_from_slice(text.as_bytes());
    payload.extend_from_slice(&digest.as_bytes());
    push_u32(&mut payload, frame_count);
    payload
}

fn frame_head(payload: &mut Vec<u8>, index: u64, digest: WorldDigest, command_count: u32) {
    push_u64(payload, index);
    payload.extend_from_slice(&digest.as_bytes());
    push_u32(payload, command_count);
}

#[test]
fn bytes_reject_bad_magic_version_header_and_checksum() {
    let bytes = rich_replay().to_bytes();

    for position in [0usize, 7, 14] {
        let mut bad = bytes.clone();
        bad[position] ^= 0xff;
        assert!(
            matches!(
                SceneReplay::from_bytes(&bad),
                Err(SceneReplayError::BadMagic)
            ),
            "magic corruption at {position}"
        );
    }

    for version in [0u32, 2, u32::MAX] {
        let mut bad = bytes.clone();
        bad[15..19].copy_from_slice(&version.to_le_bytes());
        match SceneReplay::from_bytes(&bad) {
            Err(SceneReplayError::UnsupportedVersion(found)) => assert_eq!(found, version),
            other => panic!("expected UnsupportedVersion({version}), got {other:?}"),
        }
    }

    for cut in [0usize, 1, 14, 15, 18, 19, 26] {
        assert!(
            matches!(
                SceneReplay::from_bytes(&bytes[..cut]),
                Err(SceneReplayError::Truncated)
            ),
            "header cut at {cut}"
        );
    }

    // Truncating a valid file breaks the checksum first.
    match SceneReplay::from_bytes(&bytes[..bytes.len() - 1]) {
        Err(SceneReplayError::ChecksumMismatch { expected, actual }) => {
            let stored = u64::from_le_bytes(bytes[19..27].try_into().unwrap());
            assert_eq!(expected, stored);
            assert_eq!(actual, fnv64(&bytes[27..bytes.len() - 1]));
            assert_ne!(expected, actual);
        }
        other => panic!("expected ChecksumMismatch, got {other:?}"),
    }

    // Flipping a payload byte names stored and computed checksums.
    let mut bad = bytes.clone();
    *bad.last_mut().unwrap() ^= 0x01;
    let expected = u64::from_le_bytes(bad[19..27].try_into().unwrap());
    let actual = fnv64(&bad[27..]);
    match SceneReplay::from_bytes(&bad) {
        Err(SceneReplayError::ChecksumMismatch {
            expected: e,
            actual: a,
        }) => {
            assert_eq!(e, expected);
            assert_eq!(a, actual);
            assert_ne!(e, a);
        }
        other => panic!("expected ChecksumMismatch, got {other:?}"),
    }
}

#[test]
fn bytes_reject_truncated_payloads_and_trailing_bytes() {
    let bytes = rich_replay().to_bytes();
    let payload = &bytes[27..];

    for cut in [
        0usize,
        4,
        8,
        12,
        8 + 4 + 5,
        payload.len() / 2,
        payload.len() - 1,
    ] {
        let truncated = wrap_scene_payload(&payload[..cut]);
        assert!(
            matches!(
                SceneReplay::from_bytes(&truncated),
                Err(SceneReplayError::Truncated)
            ),
            "payload cut at {cut}: {:?}",
            SceneReplay::from_bytes(&truncated)
        );
    }

    for extra in [1usize, 2, 7] {
        let mut padded = payload.to_vec();
        padded.extend(std::iter::repeat_n(0u8, extra));
        match SceneReplay::from_bytes(&wrap_scene_payload(&padded)) {
            Err(SceneReplayError::TrailingBytes { extra: got }) => assert_eq!(got, extra),
            other => panic!("expected TrailingBytes({extra}), got {other:?}"),
        }
    }
}

#[test]
fn bytes_reject_semantic_scene_corruption() {
    let (text, digest) = valid_scene_head_parts();
    let frame_digest = WorldDigest::from_bytes([0x5a; 16]);

    // Unknown command tag.
    let mut payload = scene_head(DT, &text, digest, 1);
    frame_head(&mut payload, 0, frame_digest, 1);
    payload.push(0xee);
    match SceneReplay::from_bytes(&wrap_scene_payload(&payload)) {
        Err(SceneReplayError::UnknownCommandTag(tag)) => assert_eq!(tag, 0xee),
        other => panic!("expected UnknownCommandTag, got {other:?}"),
    }

    // Invalid UTF-8 in the initial scene text.
    let mut payload = Vec::new();
    push_u64(&mut payload, DT);
    push_u32(&mut payload, 3);
    payload.extend_from_slice(&[0x74, 0xff, 0x0a]);
    payload.extend_from_slice(&[0u8; 16]);
    push_u32(&mut payload, 0);
    assert!(matches!(
        SceneReplay::from_bytes(&wrap_scene_payload(&payload)),
        Err(SceneReplayError::InvalidUtf8)
    ));

    // Invalid UTF-8 in a signal payload (tag 10).
    let mut payload = scene_head(DT, &text, digest, 1);
    frame_head(&mut payload, 0, frame_digest, 1);
    payload.push(10);
    push_u32(&mut payload, 2);
    payload.extend_from_slice(&[0xff, 0xfe]);
    assert!(matches!(
        SceneReplay::from_bytes(&wrap_scene_payload(&payload)),
        Err(SceneReplayError::InvalidUtf8)
    ));

    // dt = 0 and dt above the maximum.
    assert!(matches!(
        SceneReplay::from_bytes(&wrap_scene_payload(&scene_head(0, &text, digest, 0))),
        Err(SceneReplayError::ZeroDt)
    ));
    match SceneReplay::from_bytes(&wrap_scene_payload(&scene_head(
        MAX_DT_NS + 1,
        &text,
        digest,
        0,
    ))) {
        Err(SceneReplayError::LimitExceeded { what, value, max }) => {
            assert_eq!(what, "dt_ns");
            assert_eq!(value, MAX_DT_NS + 1);
            assert_eq!(max, MAX_DT_NS);
        }
        other => panic!("expected dt limit, got {other:?}"),
    }

    // Duplicate frame index.
    let mut payload = scene_head(DT, &text, digest, 2);
    frame_head(&mut payload, 0, frame_digest, 0);
    frame_head(&mut payload, 0, frame_digest, 0);
    match SceneReplay::from_bytes(&wrap_scene_payload(&payload)) {
        Err(SceneReplayError::DuplicateFrame(frame)) => assert_eq!(frame, 0),
        other => panic!("expected DuplicateFrame, got {other:?}"),
    }

    // Skipped first frame index and a gap between frames.
    let mut payload = scene_head(DT, &text, digest, 1);
    frame_head(&mut payload, 1, frame_digest, 0);
    match SceneReplay::from_bytes(&wrap_scene_payload(&payload)) {
        Err(SceneReplayError::FrameGap { expected, found }) => {
            assert_eq!(expected, 0);
            assert_eq!(found, 1);
        }
        other => panic!("expected FrameGap, got {other:?}"),
    }
    let mut payload = scene_head(DT, &text, digest, 2);
    frame_head(&mut payload, 0, frame_digest, 0);
    frame_head(&mut payload, 2, frame_digest, 0);
    match SceneReplay::from_bytes(&wrap_scene_payload(&payload)) {
        Err(SceneReplayError::FrameGap { expected, found }) => {
            assert_eq!(expected, 1);
            assert_eq!(found, 2);
        }
        other => panic!("expected FrameGap, got {other:?}"),
    }

    // Stored initial digest does not match the initial text.
    let mut wrong_bytes = digest.as_bytes();
    wrong_bytes[0] ^= 0x01;
    let wrong = WorldDigest::from_bytes(wrong_bytes);
    match SceneReplay::from_bytes(&wrap_scene_payload(&scene_head(DT, &text, wrong, 0))) {
        Err(SceneReplayError::InitialDigestMismatch { expected, actual }) => {
            assert_eq!(expected, wrong);
            assert_eq!(actual, digest);
        }
        other => panic!("expected InitialDigestMismatch, got {other:?}"),
    }

    // Initial text that is not a scene at all fails parsing.
    let garbage = "trit-scene 1\nnot a scene\n";
    assert!(matches!(
        SceneReplay::from_bytes(&wrap_scene_payload(&scene_head(
            DT,
            garbage,
            WorldDigest::from_bytes([0; 16]),
            0
        ))),
        Err(SceneReplayError::Scene(_))
    ));
}

#[test]
fn bytes_reject_prefab_float_and_value_tag_corruption() {
    let (text, digest) = valid_scene_head_parts();
    let frame_digest = WorldDigest::from_bytes([0x11; 16]);

    let frame_with_command = |command: &[u8]| -> Vec<u8> {
        let mut payload = scene_head(DT, &text, digest, 1);
        frame_head(&mut payload, 0, frame_digest, 1);
        payload.extend_from_slice(command);
        wrap_scene_payload(&payload)
    };

    // Non-finite float bits in a SetComponent value.
    let mut set_float = vec![7];
    push_u64(&mut set_float, 1);
    push_u32(&mut set_float, 1);
    set_float.push(b'f');
    set_float.push(4);
    set_float.extend_from_slice(&f64::NAN.to_bits().to_le_bytes());
    match SceneReplay::from_bytes(&frame_with_command(&set_float)) {
        Err(SceneReplayError::Scene(SceneError::InvalidComponentValue(_))) => {}
        other => panic!("expected non-finite float rejection, got {other:?}"),
    }
    for float in [f64::INFINITY, f64::NEG_INFINITY] {
        let mut command = vec![7];
        push_u64(&mut command, 1);
        push_u32(&mut command, 1);
        command.push(b'f');
        command.push(4);
        command.extend_from_slice(&float.to_bits().to_le_bytes());
        assert!(matches!(
            SceneReplay::from_bytes(&frame_with_command(&command)),
            Err(SceneReplayError::Scene(SceneError::InvalidComponentValue(
                _
            )))
        ));
    }

    // Bad prefab text fails Prefab::from_text validation.
    let bad_prefab = "trit-prefab 1\nname \"broken\"\n";
    let mut command = vec![9, 0, 0];
    push_u32(&mut command, bad_prefab.len() as u32);
    command.extend_from_slice(bad_prefab.as_bytes());
    assert!(matches!(
        SceneReplay::from_bytes(&frame_with_command(&command)),
        Err(SceneReplayError::Scene(_))
    ));

    // Unknown component value tag.
    let mut command = vec![7];
    push_u64(&mut command, 1);
    push_u32(&mut command, 1);
    command.push(b'x');
    command.push(0xee);
    match SceneReplay::from_bytes(&frame_with_command(&command)) {
        Err(SceneReplayError::UnknownValueTag(tag)) => assert_eq!(tag, 0xee),
        other => panic!("expected UnknownValueTag, got {other:?}"),
    }

    // Invalid bool byte in SetVisible.
    let mut command = vec![6];
    push_u64(&mut command, 1);
    command.push(2);
    match SceneReplay::from_bytes(&frame_with_command(&command)) {
        Err(SceneReplayError::InvalidBool(2)) => {}
        other => panic!("expected InvalidBool(2), got {other:?}"),
    }

    // Invalid presence byte for an optional parent in Spawn.
    let command = [1u8, 2];
    match SceneReplay::from_bytes(&frame_with_command(&command)) {
        Err(SceneReplayError::InvalidOptionTag(2)) => {}
        other => panic!("expected InvalidOptionTag(2), got {other:?}"),
    }

    // Duplicate map keys in a component value.
    let mut command = vec![7];
    push_u64(&mut command, 1);
    push_u32(&mut command, 1);
    command.push(b'm');
    command.push(8); // Map
    push_u32(&mut command, 2);
    push_u32(&mut command, 1);
    command.push(b'a');
    command.push(0); // Null
    push_u32(&mut command, 1);
    command.push(b'a');
    command.push(0); // Null
    assert!(matches!(
        SceneReplay::from_bytes(&frame_with_command(&command)),
        Err(SceneReplayError::Scene(SceneError::InvalidComponentValue(
            _
        )))
    ));
}

#[test]
fn bytes_reject_absurd_length_declarations_without_allocating() {
    let (text, digest) = valid_scene_head_parts();
    let frame_digest = WorldDigest::from_bytes([0x33; 16]);

    // Enormous initial text lengths are refused before comparing with remaining.
    for text_len in [MAX_INITIAL_WORLD_BYTES + 1, u32::MAX as usize] {
        let mut payload = Vec::new();
        push_u64(&mut payload, DT);
        push_u32(&mut payload, text_len as u32);
        match SceneReplay::from_bytes(&wrap_scene_payload(&payload)) {
            Err(SceneReplayError::LimitExceeded { what, value, max }) => {
                assert_eq!(what, "initial scene text bytes");
                assert_eq!(value, text_len as u64);
                assert_eq!(max, MAX_INITIAL_WORLD_BYTES as u64);
            }
            other => panic!("expected initial text limit, got {other:?}"),
        }
    }
    let mut payload = Vec::new();
    push_u64(&mut payload, DT);
    push_u32(&mut payload, 1_000);
    assert!(matches!(
        SceneReplay::from_bytes(&wrap_scene_payload(&payload)),
        Err(SceneReplayError::Truncated)
    ));

    // Frame count limits.
    for count in [MAX_FRAMES as u32 + 1, u32::MAX] {
        let payload = scene_head(DT, &text, digest, count);
        match SceneReplay::from_bytes(&wrap_scene_payload(&payload)) {
            Err(SceneReplayError::LimitExceeded { what, value, max }) => {
                assert_eq!(what, "frames");
                assert_eq!(value, count as u64);
                assert_eq!(max, MAX_FRAMES as u64);
            }
            other => panic!("expected frames limit, got {other:?}"),
        }
    }
    assert!(matches!(
        SceneReplay::from_bytes(&wrap_scene_payload(&scene_head(DT, &text, digest, 3))),
        Err(SceneReplayError::Truncated)
    ));

    // Command count limits within the first frame.
    for count in [MAX_COMMANDS_PER_FRAME as u32 + 1, u32::MAX] {
        let mut payload = scene_head(DT, &text, digest, 1);
        frame_head(&mut payload, 0, frame_digest, count);
        match SceneReplay::from_bytes(&wrap_scene_payload(&payload)) {
            Err(SceneReplayError::LimitExceeded { what, value, max }) => {
                assert_eq!(what, "commands per frame");
                assert_eq!(value, count as u64);
                assert_eq!(max, MAX_COMMANDS_PER_FRAME as u64);
            }
            other => panic!("expected command limit, got {other:?}"),
        }
    }
    let mut payload = scene_head(DT, &text, digest, 1);
    frame_head(&mut payload, 0, frame_digest, 5);
    payload.push(2);
    assert!(matches!(
        SceneReplay::from_bytes(&wrap_scene_payload(&payload)),
        Err(SceneReplayError::Truncated)
    ));

    // Signal length limit, checked before allocating the string.
    for len in [MAX_SIGNAL_BYTES as u32 + 1, u32::MAX] {
        let mut payload = scene_head(DT, &text, digest, 1);
        frame_head(&mut payload, 0, frame_digest, 1);
        payload.push(10);
        push_u32(&mut payload, len);
        match SceneReplay::from_bytes(&wrap_scene_payload(&payload)) {
            Err(SceneReplayError::LimitExceeded { what, value, max }) => {
                assert_eq!(what, "signal bytes");
                assert_eq!(value, len as u64);
                assert_eq!(max, MAX_SIGNAL_BYTES as u64);
            }
            other => panic!("expected signal limit, got {other:?}"),
        }
    }
    let mut payload = scene_head(DT, &text, digest, 1);
    frame_head(&mut payload, 0, frame_digest, 1);
    payload.push(10);
    push_u32(&mut payload, 100);
    assert!(matches!(
        SceneReplay::from_bytes(&wrap_scene_payload(&payload)),
        Err(SceneReplayError::Truncated)
    ));

    // Prefab text length limit.
    let mut payload = scene_head(DT, &text, digest, 1);
    frame_head(&mut payload, 0, frame_digest, 1);
    payload.extend_from_slice(&[9, 0, 0]);
    push_u32(&mut payload, MAX_TEXT_BYTES as u32 + 1);
    match SceneReplay::from_bytes(&wrap_scene_payload(&payload)) {
        Err(SceneReplayError::LimitExceeded { what, value, max }) => {
            assert_eq!(what, "prefab text bytes");
            assert_eq!(value, MAX_TEXT_BYTES as u64 + 1);
            assert_eq!(max, MAX_TEXT_BYTES as u64);
        }
        other => panic!("expected prefab text limit, got {other:?}"),
    }

    // Command name string limit (SetName tag 5).
    let mut payload = scene_head(DT, &text, digest, 1);
    frame_head(&mut payload, 0, frame_digest, 1);
    payload.push(5);
    push_u64(&mut payload, 1);
    push_u32(&mut payload, MAX_STRING_BYTES as u32 + 1);
    match SceneReplay::from_bytes(&wrap_scene_payload(&payload)) {
        Err(SceneReplayError::LimitExceeded { what, value, max }) => {
            assert_eq!(what, "name bytes");
            assert_eq!(value, MAX_STRING_BYTES as u64 + 1);
            assert_eq!(max, MAX_STRING_BYTES as u64);
        }
        other => panic!("expected name limit, got {other:?}"),
    }

    // Component value string length limit (SetComponent tag 7, value tag 5).
    let mut payload = scene_head(DT, &text, digest, 1);
    frame_head(&mut payload, 0, frame_digest, 1);
    payload.push(7);
    push_u64(&mut payload, 1);
    push_u32(&mut payload, 1);
    payload.push(b'x');
    payload.push(5);
    push_u32(&mut payload, MAX_STRING_BYTES as u32 + 1);
    match SceneReplay::from_bytes(&wrap_scene_payload(&payload)) {
        Err(SceneReplayError::LimitExceeded { what, value, max }) => {
            assert_eq!(what, "string bytes");
            assert_eq!(value, MAX_STRING_BYTES as u64 + 1);
            assert_eq!(max, MAX_STRING_BYTES as u64);
        }
        other => panic!("expected component string limit, got {other:?}"),
    }

    // Component value list entry count limit (value tag 7).
    let mut payload = scene_head(DT, &text, digest, 1);
    frame_head(&mut payload, 0, frame_digest, 1);
    payload.push(7);
    push_u64(&mut payload, 1);
    push_u32(&mut payload, 1);
    payload.push(b'x');
    payload.push(7);
    push_u32(&mut payload, MAX_COLLECTION_LEN as u32 + 1);
    match SceneReplay::from_bytes(&wrap_scene_payload(&payload)) {
        Err(SceneReplayError::LimitExceeded { what, value, max }) => {
            assert_eq!(what, "collection entries");
            assert_eq!(value, MAX_COLLECTION_LEN as u64 + 1);
            assert_eq!(max, MAX_COLLECTION_LEN as u64);
        }
        other => panic!("expected collection limit, got {other:?}"),
    }

    // Whole-file limit is checked before the magic.
    let huge = vec![0u8; MAX_SCENE_REPLAY_BYTES + 1];
    match SceneReplay::from_bytes(&huge) {
        Err(SceneReplayError::LimitExceeded { what, value, max }) => {
            assert_eq!(what, "scene replay bytes");
            assert_eq!(value, (MAX_SCENE_REPLAY_BYTES + 1) as u64);
            assert_eq!(max, MAX_SCENE_REPLAY_BYTES as u64);
        }
        other => panic!("expected scene replay bytes limit, got {other:?}"),
    }
}

fn set_component_payload(
    text: &str,
    digest: WorldDigest,
    frame_digest: WorldDigest,
    value: &[u8],
) -> Vec<u8> {
    let mut payload = scene_head(DT, text, digest, 1);
    frame_head(&mut payload, 0, frame_digest, 1);
    payload.push(7);
    push_u64(&mut payload, 1);
    push_u32(&mut payload, 1);
    payload.push(b'x');
    payload.extend_from_slice(value);
    wrap_scene_payload(&payload)
}

#[test]
fn bytes_reject_component_value_depth_node_and_text_limits() {
    let (text, digest) = valid_scene_head_parts();
    let frame_digest = WorldDigest::from_bytes([0x44; 16]);

    // One more nesting level than MAX_VALUE_DEPTH is refused.
    let mut deep = Vec::new();
    for _ in 0..=MAX_VALUE_DEPTH {
        deep.push(7); // List
        push_u32(&mut deep, 1);
    }
    deep.push(0); // Null leaf, ensures every wrapper has a remaining byte
    match SceneReplay::from_bytes(&set_component_payload(&text, digest, frame_digest, &deep)) {
        Err(SceneReplayError::LimitExceeded { what, value, max }) => {
            assert_eq!(what, "value depth");
            assert_eq!(value, MAX_VALUE_DEPTH as u64 + 1);
            assert_eq!(max, MAX_VALUE_DEPTH as u64);
        }
        other => panic!("expected value depth limit, got {other:?}"),
    }

    // More than MAX_VALUE_NODES nodes is refused (9 nested 1024-entry lists).
    fn nested_nodes(out: &mut Vec<u8>, levels: usize) {
        out.push(7); // List
        push_u32(out, MAX_COLLECTION_LEN as u32);
        for _ in 0..(MAX_COLLECTION_LEN - 1) {
            out.push(0); // Null
        }
        if levels > 1 {
            nested_nodes(out, levels - 1);
        } else {
            out.push(0);
        }
    }
    let mut many_nodes = Vec::new();
    nested_nodes(&mut many_nodes, 9);
    match SceneReplay::from_bytes(&set_component_payload(
        &text,
        digest,
        frame_digest,
        &many_nodes,
    )) {
        Err(SceneReplayError::LimitExceeded { what, max, .. }) => {
            assert_eq!(what, "value nodes");
            assert_eq!(max, 8192);
        }
        other => panic!("expected value nodes limit, got {other:?}"),
    }

    // More than MAX_VALUE_TEXT_BYTES total text bytes is refused: 17 strings of
    // 4096 bytes exceed the 64 KiB per-value text budget.
    let mut long_text = Vec::new();
    long_text.push(7); // List
    push_u32(&mut long_text, 17);
    let payload = "a".repeat(4096);
    for _ in 0..17 {
        long_text.push(5); // Text
        push_u32(&mut long_text, payload.len() as u32);
        long_text.extend_from_slice(payload.as_bytes());
    }
    match SceneReplay::from_bytes(&set_component_payload(
        &text,
        digest,
        frame_digest,
        &long_text,
    )) {
        Err(SceneReplayError::LimitExceeded { what, max, .. }) => {
            assert_eq!(what, "value text bytes");
            assert_eq!(max, 65_536);
        }
        other => panic!("expected value text limit, got {other:?}"),
    }
}

#[test]
fn save_load_roundtrip_overwrite_and_failures_clean_up() {
    let dir = TempDir::new("scene-save");
    let target = dir.join("run.tritscene");
    let first = rich_replay();
    let second = demo_replay().0;
    assert_ne!(first, second);

    first.save(&target).unwrap();
    assert_eq!(fs::read(&target).unwrap(), first.to_bytes());
    assert_eq!(dir.entry_names(), vec!["run.tritscene".to_owned()]);
    let loaded = SceneReplay::load(&target).unwrap();
    assert_eq!(loaded, first);
    assert!(loaded.play().unwrap().is_clean());

    second.save(&target).unwrap();
    assert_eq!(fs::read(&target).unwrap(), second.to_bytes());
    assert_eq!(dir.entry_names(), vec!["run.tritscene".to_owned()]);
    assert_eq!(SceneReplay::load(&target).unwrap(), second);

    let blocked = dir.join("blocked");
    fs::create_dir(&blocked).unwrap();
    fs::write(blocked.join("keep.txt"), b"keep me").unwrap();
    let error = first.save(&blocked).expect_err("a directory is not a file");
    assert!(matches!(error, SceneReplayError::Io(_)), "{error}");
    assert!(blocked.is_dir());
    assert_eq!(fs::read(blocked.join("keep.txt")).unwrap(), b"keep me");
    assert_eq!(
        fs::read(&target).unwrap(),
        second.to_bytes(),
        "old file survives"
    );
    assert_eq!(
        dir.entry_names(),
        vec!["blocked".to_owned(), "run.tritscene".to_owned()],
        "staging file removed"
    );

    let missing = dir.join("no-such-dir").join("run.tritscene");
    let error = first.save(&missing).expect_err("missing parent");
    assert!(matches!(error, SceneReplayError::Io(_)), "{error}");
    assert_eq!(
        dir.entry_names(),
        vec!["blocked".to_owned(), "run.tritscene".to_owned()]
    );

    assert!(matches!(
        SceneReplay::load(dir.join("absent.tritscene")),
        Err(SceneReplayError::Io(_))
    ));
    assert!(matches!(
        SceneReplay::load(&blocked),
        Err(SceneReplayError::Io(_))
    ));
    let garbage = dir.join("garbage.bin");
    fs::write(&garbage, b"definitely not a scene replay").unwrap();
    assert!(matches!(
        SceneReplay::load(&garbage),
        Err(SceneReplayError::BadMagic)
    ));
    let corrupt = dir.join("corrupt.tritscene");
    let mut corrupt_bytes = first.to_bytes();
    let last = corrupt_bytes.len() - 1;
    corrupt_bytes[last] ^= 0x10;
    fs::write(&corrupt, &corrupt_bytes).unwrap();
    assert!(matches!(
        SceneReplay::load(&corrupt),
        Err(SceneReplayError::ChecksumMismatch { .. })
    ));

    let final_path = dir.join("final.tritscene");
    first.save(&final_path).unwrap();
    assert_eq!(SceneReplay::load(&final_path).unwrap(), first);
    assert_eq!(fs::read(&final_path).unwrap(), first.to_bytes());
}

#[test]
fn load_rejects_oversized_scene_replay_file_before_reading() {
    let dir = TempDir::new("scene-oversized");
    let path = dir.join("huge.tritscene");
    let file = fs::File::create(&path).unwrap();
    file.set_len(MAX_SCENE_REPLAY_BYTES as u64 + 1).unwrap();
    drop(file);
    match SceneReplay::load(&path) {
        Err(SceneReplayError::LimitExceeded { what, value, max }) => {
            assert_eq!(what, "scene replay bytes");
            assert_eq!(value, MAX_SCENE_REPLAY_BYTES as u64 + 1);
            assert_eq!(max, MAX_SCENE_REPLAY_BYTES as u64);
        }
        other => panic!("expected scene replay bytes limit, got {other:?}"),
    }
}

#[test]
fn recorder_rejects_total_scene_replay_bytes_before_touching_scene() {
    let mut scene = seeded_scene();
    let mut recorder = SceneReplayRecorder::new(&scene, DT).unwrap();
    let before = snapshot(&scene);
    // 63 max-size signals encode to 63 * (1 + 4 + 1024) = 64,827 command bytes,
    // just under MAX_FRAME_COMMAND_BYTES; each frame is 64,855 encoded bytes.
    let commands = vec![SceneReplayCommand::Signal("x".repeat(MAX_SIGNAL_BYTES)); 63];
    let mut frames_ok = 0usize;
    let error = loop {
        match recorder.step(&mut scene, &commands) {
            Ok(_) => frames_ok += 1,
            Err(error) => break error,
        }
    };
    assert!(frames_ok > 200, "unexpectedly few frames: {frames_ok}");
    match error {
        SceneReplayError::LimitExceeded { what, value, max } => {
            assert_eq!(what, "scene replay bytes");
            assert!(value > max);
            assert_eq!(max, MAX_SCENE_REPLAY_BYTES as u64);
        }
        other => panic!("expected scene replay bytes limit, got {other:?}"),
    }
    assert_scene_unchanged(&scene, &before);
    let replay = recorder.finish();
    assert_eq!(replay.len(), frames_ok);
    assert_eq!(
        replay.frames().last().unwrap().frame(),
        frames_ok as u64 - 1
    );
}

#[test]
fn scene_replay_error_display_and_source() {
    let io_error = SceneReplayError::Io(std::io::Error::other("boom"));
    assert!(io_error.to_string().contains("boom"));
    assert!(std::error::Error::source(&io_error).is_some());

    let scene_error = SceneError::EntityNotFound(EntityId(7));
    let converted: SceneReplayError = scene_error.clone().into();
    assert!(converted.to_string().contains("entity 7"));
    assert_eq!(
        std::error::Error::source(&converted)
            .expect("scene source")
            .to_string(),
        scene_error.to_string()
    );
    let from_io: SceneReplayError =
        std::io::Error::new(std::io::ErrorKind::NotFound, "missing").into();
    assert!(matches!(from_io, SceneReplayError::Io(_)));

    assert_eq!(
        SceneReplayError::LimitExceeded {
            what: "signal bytes",
            value: 5,
            max: 4,
        }
        .to_string(),
        "signal bytes 5 exceeds limit 4"
    );
    assert_eq!(
        SceneReplayError::ZeroDt.to_string(),
        "dt_ns must be greater than zero"
    );
    assert!(SceneReplayError::BadMagic.to_string().contains("bad magic"));
    assert!(SceneReplayError::UnsupportedVersion(9)
        .to_string()
        .contains('9'));
    assert!(SceneReplayError::Truncated
        .to_string()
        .contains("truncated"));
    assert!(SceneReplayError::TrailingBytes { extra: 3 }
        .to_string()
        .contains('3'));
    assert!(SceneReplayError::UnknownCommandTag(0xee)
        .to_string()
        .contains("238"));
    assert!(SceneReplayError::UnknownValueTag(0xee)
        .to_string()
        .contains("238"));
    assert!(SceneReplayError::InvalidOptionTag(7)
        .to_string()
        .contains('7'));
    assert!(SceneReplayError::InvalidBool(2).to_string().contains('2'));
    assert!(SceneReplayError::InvalidUtf8.to_string().contains("UTF-8"));
    assert!(SceneReplayError::ChecksumMismatch {
        expected: 1,
        actual: 2,
    }
    .to_string()
    .contains("checksum mismatch"));
    assert!(SceneReplayError::DuplicateFrame(4)
        .to_string()
        .contains('4'));
    assert!(SceneReplayError::FrameGap {
        expected: 1,
        found: 3,
    }
    .to_string()
    .contains('3'));

    let divergence = SceneReplayDivergence {
        frame: 2,
        expected: WorldDigest::from_bytes([0u8; 16]),
        actual: WorldDigest::from_bytes([1u8; 16]),
        command_error: Some("nope".to_owned()),
    };
    let diverged = SceneReplayError::Diverged(divergence.clone());
    let message = diverged.to_string();
    assert!(
        message.contains("frame 2") && message.contains("nope"),
        "{message}"
    );
    assert!(std::error::Error::source(&diverged).is_none());
    let report = trit_replay::SceneReplayReport {
        frames_played: 2,
        final_digest: divergence.actual,
        divergence: Some(divergence),
        effects: SceneReplayEffectCounts::default(),
    };
    assert!(!report.is_clean());
    assert!(matches!(
        report.into_result(),
        Err(SceneReplayError::Diverged(_))
    ));
}
