//! Integration tests for the generic scene command bridge: validation, atomic application,
//! rollback, limits, prefabs and the bounded command queue.

use std::collections::BTreeMap;
use std::error::Error;

use trit_mod::{
    apply_scene_commands, validate_command, validate_command_with_limits, SceneBridgeEffect,
    SceneBridgeError, SceneBridgeLimits, SceneCommandQueue, SceneModCommand, SceneQueueError,
    MAX_PENDING_SCENE_COMMANDS, MAX_SCENE_COMMANDS_PER_BATCH, MAX_SCENE_NAME_BYTES,
    MAX_SCENE_SIGNAL_BYTES,
};
use trit_scene::{
    ComponentValue, EntityId, Prefab, PrefabEntity, Scene, SceneError, SceneLimits, Transform,
    Q16_ONE, Q30_ONE,
};

fn id(raw: u64) -> EntityId {
    EntityId::new(raw).expect("non-zero entity id")
}

fn translation(x: i64, y: i64, z: i64) -> Transform {
    Transform::from_translation([x, y, z])
}

fn prefab_of(scene: &Scene, root: EntityId, name: &str) -> Prefab {
    Prefab::capture(scene, root, name).expect("capture prefab")
}

#[test]
fn full_batch_applies_every_command_and_reports_effects_in_order() {
    let mut scene = Scene::new();
    let host_root = scene.spawn_named("host-root").expect("host root");
    let mut components = BTreeMap::new();
    components.insert("hp".to_owned(), ComponentValue::Int(10));
    components.insert("tag".to_owned(), ComponentValue::Text("x".to_owned()));
    // Built-in fields override same-named components in the map.
    components.insert(
        "name".to_owned(),
        ComponentValue::Text("ignored".to_owned()),
    );

    let commands = vec![
        SceneModCommand::Spawn {
            name: Some("spawned".to_owned()),
            parent: Some(host_root),
            transform: Some(translation(1, 2, 3)),
            components,
        },
        SceneModCommand::SetComponent {
            entity: id(2),
            name: "score".to_owned(),
            value: ComponentValue::Int(42),
        },
        SceneModCommand::SetTransform {
            entity: id(2),
            transform: translation(7, 8, 9),
        },
        SceneModCommand::SetName {
            entity: id(2),
            name: "renamed".to_owned(),
        },
        SceneModCommand::SetVisible {
            entity: id(2),
            visible: false,
        },
        SceneModCommand::RemoveComponent {
            entity: id(2),
            name: "tag".to_owned(),
        },
        SceneModCommand::SetParent {
            entity: id(2),
            parent: None,
        },
        SceneModCommand::Signal("first".to_owned()),
        SceneModCommand::Spawn {
            name: None,
            parent: Some(id(2)),
            transform: None,
            components: BTreeMap::new(),
        },
        SceneModCommand::Signal("second".to_owned()),
        SceneModCommand::Despawn { entity: id(3) },
    ];
    let report = apply_scene_commands(&mut scene, &commands, SceneBridgeLimits::default())
        .expect("batch succeeds");

    assert_eq!(report.effects.len(), commands.len());
    assert_eq!(report.effects[0], SceneBridgeEffect::Spawned(id(2)));
    assert_eq!(report.effects[1], SceneBridgeEffect::Applied);
    assert_eq!(report.effects[5], SceneBridgeEffect::Applied);
    assert_eq!(
        report.effects[7],
        SceneBridgeEffect::Signal("first".to_owned())
    );
    assert_eq!(report.effects[8], SceneBridgeEffect::Spawned(id(3)));
    assert_eq!(report.effects[10], SceneBridgeEffect::Despawned(id(3)));
    assert_eq!(report.spawned, 2);
    assert_eq!(
        report.signals,
        vec!["first".to_owned(), "second".to_owned()]
    );

    // `id(2)` was detached, then the second spawn became its child, then id(3) was despawned.
    assert!(!scene.contains(id(3)));
    let entity = scene.entity(id(2)).expect("spawned entity");
    assert_eq!(entity.name(), Some("renamed"));
    assert_eq!(entity.component("hp"), Some(&ComponentValue::Int(10)));
    assert_eq!(entity.component("score"), Some(&ComponentValue::Int(42)));
    assert_eq!(entity.component("tag"), None);
    assert_eq!(scene.visible(id(2)), Ok(false));
    assert_eq!(scene.parent(id(2)), None);
    assert_eq!(scene.transform(id(2)), Ok(translation(7, 8, 9)));
    assert_eq!(scene.parent(host_root), None);

    // A second entity still exists: the despawned one was id(3), so check the batch shape.
    assert!(scene.contains(id(2)));
}

#[test]
fn prefab_instantiation_reports_entities_and_applies_override_and_parent() {
    let mut source = Scene::new();
    let root = source.spawn_named("prefab-root").expect("root");
    let child = source.spawn_named("prefab-child").expect("child");
    source.set_parent(child, Some(root)).expect("parent");
    source
        .set_component(child, "kind", ComponentValue::Text("child".to_owned()))
        .expect("component");
    source
        .set_transform(root, translation(5, 5, 5))
        .expect("transform");
    let prefab = prefab_of(&source, root, "door");

    let mut host = Scene::new();
    let anchor = host.spawn_named("anchor").expect("anchor");
    let override_transform = translation(100, 200, 300);
    let report = apply_scene_commands(
        &mut host,
        &[SceneModCommand::InstantiatePrefab {
            prefab,
            parent: Some(anchor),
            root_override: Some(override_transform),
        }],
        SceneBridgeLimits::default(),
    )
    .expect("instantiate");

    let SceneBridgeEffect::Instantiated {
        root: new_root,
        entities,
    } = &report.effects[0]
    else {
        panic!("expected Instantiated effect, got {:?}", report.effects[0]);
    };
    assert_eq!(entities.len(), 2);
    assert_eq!(entities[0], *new_root);
    assert_eq!(report.spawned, 2);
    assert!(report.signals.is_empty());
    assert_eq!(host.parent(*new_root), Some(anchor));
    assert_eq!(host.children(anchor), [*new_root].as_slice());
    assert_eq!(host.transform(*new_root), Ok(override_transform));
    assert_eq!(host.name(entities[1]), Some("prefab-child"));
    assert_eq!(host.parent(entities[1]), Some(*new_root));
    assert_eq!(
        host.get_component(entities[1], "kind"),
        Ok(Some(&ComponentValue::Text("child".to_owned())))
    );
    let mut expected = Scene::new();
    let anchor = expected.spawn_named("anchor").unwrap();
    let r = expected.spawn_named("prefab-root").unwrap();
    let c = expected.spawn_named("prefab-child").unwrap();
    expected.set_parent(r, Some(anchor)).unwrap();
    expected.set_parent(c, Some(r)).unwrap();
    expected.set_transform(r, override_transform).unwrap();
    expected
        .set_component(c, "kind", ComponentValue::Text("child".to_owned()))
        .unwrap();
    assert_eq!(host.to_text(), expected.to_text());
    // Ignore event queue ordering by comparing the canonical entity trees.
    host.drain_events().for_each(drop);
    expected.drain_events().for_each(drop);
    assert_eq!(host, expected);
}

#[test]
fn atomic_batch_restores_scene_text_ids_events_and_next_id_on_failure() {
    let mut scene = Scene::with_event_capacity(4);
    let a = scene.spawn_named("a").expect("a");
    let b = scene.spawn_named("b").expect("b");
    scene.set_parent(b, Some(a)).expect("parent");
    scene
        .set_component(b, "v", ComponentValue::Int(1))
        .expect("v");
    // Fill the event queue so dropped_events is non-zero before the failing batch.
    for index in 0..6 {
        scene
            .set_component(b, "v", ComponentValue::Int(index + 2))
            .expect("v");
    }
    let before = scene.clone();
    let before_text = scene.to_text();
    assert!(scene.dropped_events() > 0);

    let commands = vec![
        SceneModCommand::Spawn {
            name: Some("temporary".to_owned()),
            parent: Some(b),
            transform: Some(translation(1, 0, 0)),
            components: BTreeMap::new(),
        },
        SceneModCommand::SetComponent {
            entity: a,
            name: "changed".to_owned(),
            value: ComponentValue::Int(99),
        },
        SceneModCommand::SetParent {
            entity: a,
            parent: Some(b),
        },
    ];
    let error = apply_scene_commands(&mut scene, &commands, SceneBridgeLimits::default())
        .expect_err("cycle must fail the batch");
    assert_eq!(
        error,
        SceneBridgeError::Scene(SceneError::Cycle(a)),
        "cycle error propagates unchanged"
    );
    assert_eq!(scene, before, "every scene field is restored");
    assert_eq!(scene.to_text(), before_text);
    assert_eq!(scene.next_id(), before.next_id());
    assert_eq!(scene.events(), before.events());
    assert_eq!(scene.dropped_events(), before.dropped_events());
    assert!(!scene.contains(id(before.next_id())));
    // A valid batch still works afterwards and allocates the id that was rolled back.
    let report = apply_scene_commands(
        &mut scene,
        &[SceneModCommand::Spawn {
            name: Some("ok".to_owned()),
            parent: None,
            transform: None,
            components: BTreeMap::new(),
        }],
        SceneBridgeLimits::default(),
    )
    .expect("valid spawn");
    assert_eq!(report.effects, vec![SceneBridgeEffect::Spawned(id(3))]);
}

#[test]
fn missing_entities_and_bad_arguments_fail_without_side_effects() {
    let mut scene = Scene::new();
    let a = scene.spawn_named("a").expect("a");
    let before = scene.clone();

    let failures = vec![
        (
            SceneModCommand::Despawn { entity: id(99) },
            SceneBridgeError::Scene(SceneError::EntityNotFound(id(99))),
        ),
        (
            SceneModCommand::SetComponent {
                entity: id(99),
                name: "x".to_owned(),
                value: ComponentValue::Int(1),
            },
            SceneBridgeError::Scene(SceneError::EntityNotFound(id(99))),
        ),
        (
            SceneModCommand::RemoveComponent {
                entity: id(99),
                name: "x".to_owned(),
            },
            SceneBridgeError::Scene(SceneError::EntityNotFound(id(99))),
        ),
        (
            SceneModCommand::SetName {
                entity: id(99),
                name: "n".to_owned(),
            },
            SceneBridgeError::Scene(SceneError::EntityNotFound(id(99))),
        ),
        (
            SceneModCommand::SetVisible {
                entity: id(99),
                visible: true,
            },
            SceneBridgeError::Scene(SceneError::EntityNotFound(id(99))),
        ),
        (
            SceneModCommand::SetTransform {
                entity: id(99),
                transform: Transform::identity(),
            },
            SceneBridgeError::Scene(SceneError::EntityNotFound(id(99))),
        ),
        (
            SceneModCommand::SetParent {
                entity: a,
                parent: Some(id(99)),
            },
            SceneBridgeError::Scene(SceneError::EntityNotFound(id(99))),
        ),
        (
            SceneModCommand::SetComponent {
                entity: a,
                name: "BadName".to_owned(),
                value: ComponentValue::Int(1),
            },
            SceneBridgeError::Scene(SceneError::InvalidComponentName("BadName".to_owned())),
        ),
        (
            SceneModCommand::SetComponent {
                entity: a,
                name: "f".to_owned(),
                value: ComponentValue::Float(f64::NAN),
            },
            SceneBridgeError::Scene(SceneError::InvalidComponentValue(
                "float must be finite".to_owned(),
            )),
        ),
        (
            SceneModCommand::SetTransform {
                entity: a,
                transform: Transform::from_trs(
                    [0, 0, 0],
                    [0, 0, 0, Q30_ONE],
                    [0, Q16_ONE, Q16_ONE],
                ),
            },
            SceneBridgeError::Scene(SceneError::InvalidTransform(
                "scale axis 0 must be positive, got 0".to_owned(),
            )),
        ),
    ];
    for (command, expected) in failures {
        let error = apply_scene_commands(
            &mut scene,
            &[
                SceneModCommand::Spawn {
                    name: None,
                    parent: None,
                    transform: None,
                    components: BTreeMap::new(),
                },
                command,
            ],
            SceneBridgeLimits::default(),
        )
        .expect_err("command must fail");
        assert_eq!(error, expected);
        assert_eq!(scene, before, "failed batch restored the scene");
    }

    // Removing an absent component is a successful no-op with a `ComponentRemoved`-free result.
    let report = apply_scene_commands(
        &mut scene,
        &[SceneModCommand::RemoveComponent {
            entity: a,
            name: "absent".to_owned(),
        }],
        SceneBridgeLimits::default(),
    )
    .expect("remove absent component");
    assert_eq!(report.effects, vec![SceneBridgeEffect::Applied]);
    assert_eq!(scene, before);
}

#[test]
fn self_parent_cycle_and_hierarchy_depth_are_rejected_atomically() {
    let mut scene = Scene::with_limits(SceneLimits {
        max_hierarchy_depth: 2,
        ..SceneLimits::default()
    });
    let root = scene.spawn_named("root").expect("root");
    let child = scene.spawn_named("child").expect("child");
    let grandchild = scene.spawn_named("grandchild").expect("grandchild");
    let leaf = scene.spawn_named("leaf").expect("leaf");
    scene.set_parent(child, Some(root)).expect("parent");
    scene.set_parent(grandchild, Some(child)).expect("parent");
    let before = scene.clone();

    let self_parent = apply_scene_commands(
        &mut scene,
        &[SceneModCommand::SetParent {
            entity: root,
            parent: Some(root),
        }],
        SceneBridgeLimits::default(),
    )
    .unwrap_err();
    assert_eq!(
        self_parent,
        SceneBridgeError::Scene(SceneError::SelfParent(root))
    );
    let cycle = apply_scene_commands(
        &mut scene,
        &[SceneModCommand::SetParent {
            entity: root,
            parent: Some(grandchild),
        }],
        SceneBridgeLimits::default(),
    )
    .unwrap_err();
    assert_eq!(cycle, SceneBridgeError::Scene(SceneError::Cycle(root)));
    assert_eq!(
        validate_command(
            &SceneModCommand::SetParent {
                entity: root,
                parent: Some(grandchild),
            },
            Some(&scene)
        ),
        Err(SceneBridgeError::Scene(SceneError::Cycle(root)))
    );

    // grandchild is at depth 2; attaching leaf under it would need depth 3.
    let deep = apply_scene_commands(
        &mut scene,
        &[
            SceneModCommand::SetComponent {
                entity: leaf,
                name: "mark".to_owned(),
                value: ComponentValue::Int(1),
            },
            SceneModCommand::SetParent {
                entity: leaf,
                parent: Some(grandchild),
            },
        ],
        SceneBridgeLimits::default(),
    )
    .unwrap_err();
    assert_eq!(
        deep,
        SceneBridgeError::Scene(SceneError::HierarchyDepthExceeded { limit: 2 })
    );
    assert_eq!(scene, before);
    assert!(scene.entity(leaf).unwrap().component("mark").is_none());

    // Attaching leaf under child stays within the limit of 2 and succeeds.
    let ok = apply_scene_commands(
        &mut scene,
        &[SceneModCommand::SetParent {
            entity: leaf,
            parent: Some(child),
        }],
        SceneBridgeLimits::default(),
    )
    .expect("depth 2 fits");
    assert_eq!(ok.effects, vec![SceneBridgeEffect::Applied]);
    assert_eq!(scene.parent(leaf), Some(child));
}

#[test]
fn spawn_respects_entity_component_and_id_limits_without_panicking() {
    let mut scene = Scene::with_limits(SceneLimits {
        max_entities: 1,
        max_components_per_entity: 2,
        ..SceneLimits::default()
    });
    let existing = scene.spawn_named("only").expect("only entity");
    let before = scene.clone();

    let full = apply_scene_commands(
        &mut scene,
        &[SceneModCommand::Spawn {
            name: Some("two".to_owned()),
            parent: None,
            transform: None,
            components: BTreeMap::new(),
        }],
        SceneBridgeLimits::default(),
    )
    .unwrap_err();
    assert_eq!(
        full,
        SceneBridgeError::Scene(SceneError::LimitExceeded {
            what: "entities",
            limit: 1,
        })
    );
    assert_eq!(scene, before, "try_spawn failure left the scene untouched");

    // Component limit: existing has `name`; adding two more exceeds max_components_per_entity 2.
    let mut components = BTreeMap::new();
    components.insert("a".to_owned(), ComponentValue::Int(1));
    components.insert("b".to_owned(), ComponentValue::Int(2));
    let too_many = apply_scene_commands(
        &mut scene,
        &[SceneModCommand::SetComponent {
            entity: existing,
            name: "a".to_owned(),
            value: ComponentValue::Int(1),
        }],
        SceneBridgeLimits::default(),
    )
    .expect("first extra component fits");
    assert_eq!(too_many.effects, vec![SceneBridgeEffect::Applied]);
    let second = apply_scene_commands(
        &mut scene,
        &[SceneModCommand::SetComponent {
            entity: existing,
            name: "b".to_owned(),
            value: ComponentValue::Int(2),
        }],
        SceneBridgeLimits::default(),
    )
    .unwrap_err();
    assert_eq!(
        second,
        SceneBridgeError::Scene(SceneError::LimitExceeded {
            what: "components",
            limit: 2,
        })
    );

    // Spawn with too many components is rejected by validation before allocation when the
    // scene limit is lower than the number of components requested.
    let mut small_host = Scene::with_limits(SceneLimits {
        max_components_per_entity: 1,
        ..SceneLimits::default()
    });
    let mut spawn_components = BTreeMap::new();
    spawn_components.insert("name".to_owned(), ComponentValue::Text("n".to_owned()));
    spawn_components.insert("a".to_owned(), ComponentValue::Int(1));
    let before_small = small_host.clone();
    let err = apply_scene_commands(
        &mut small_host,
        &[SceneModCommand::Spawn {
            name: Some("n".to_owned()),
            parent: None,
            transform: None,
            components: spawn_components,
        }],
        SceneBridgeLimits::default(),
    )
    .unwrap_err();
    assert_eq!(
        err,
        SceneBridgeError::Scene(SceneError::LimitExceeded {
            what: "components",
            limit: 1,
        })
    );
    assert_eq!(small_host, before_small);

    // A spawn with exactly one component fits and reports one new entity.
    let mut other = Scene::new();
    let report = apply_scene_commands(
        &mut other,
        &[SceneModCommand::Spawn {
            name: Some("n".to_owned()),
            parent: None,
            transform: None,
            components: {
                let mut map = BTreeMap::new();
                map.insert("a".to_owned(), ComponentValue::Int(1));
                map
            },
        }],
        SceneBridgeLimits::default(),
    )
    .expect("small spawn fits");
    assert_eq!(report.spawned, 1);
    assert_eq!(other.len(), 1);
}

#[test]
fn batch_signal_and_name_limits_are_enforced_before_mutation() {
    let mut scene = Scene::new();
    let before = scene.clone();
    let limits = SceneBridgeLimits {
        max_commands_per_batch: 2,
        max_signal_bytes: 4,
        max_name_bytes: 3,
    };

    let too_many = vec![
        SceneModCommand::Signal("a".to_owned()),
        SceneModCommand::Signal("b".to_owned()),
        SceneModCommand::Signal("c".to_owned()),
    ];
    let err = apply_scene_commands(&mut scene, &too_many, &limits).unwrap_err();
    assert_eq!(
        err,
        SceneBridgeError::TooManyCommands { count: 3, limit: 2 }
    );
    assert_eq!(scene, before);

    let err = apply_scene_commands(
        &mut scene,
        &[
            SceneModCommand::Spawn {
                name: Some("ok".to_owned()),
                parent: None,
                transform: None,
                components: BTreeMap::new(),
            },
            SceneModCommand::Signal("12345".to_owned()),
        ],
        &limits,
    )
    .unwrap_err();
    assert_eq!(err, SceneBridgeError::SignalTooLong { bytes: 5, limit: 4 });
    assert_eq!(scene, before, "signal failure rolled back the spawn");

    let err = apply_scene_commands(
        &mut scene,
        &[SceneModCommand::Spawn {
            name: Some("long".to_owned()),
            parent: None,
            transform: None,
            components: BTreeMap::new(),
        }],
        &limits,
    )
    .unwrap_err();
    assert_eq!(err, SceneBridgeError::NameTooLong { bytes: 4, limit: 3 });
    assert_eq!(scene, before);

    let err = validate_command_with_limits(
        &SceneModCommand::SetName {
            entity: id(1),
            name: "long".to_owned(),
        },
        None,
        &limits,
    )
    .unwrap_err();
    assert_eq!(err, SceneBridgeError::NameTooLong { bytes: 4, limit: 3 });

    // Signal exactly at the limit succeeds and does not touch the scene.
    let report = apply_scene_commands(
        &mut scene,
        &[SceneModCommand::Signal("1234".to_owned())],
        &limits,
    )
    .expect("signal at limit");
    assert_eq!(report.signals, vec!["1234".to_owned()]);
    assert_eq!(
        report.effects,
        vec![SceneBridgeEffect::Signal("1234".to_owned())]
    );
    assert_eq!(scene, before);

    // Default constants are coherent with the default limits.
    let defaults = SceneBridgeLimits::default();
    assert_eq!(
        defaults.max_commands_per_batch,
        MAX_SCENE_COMMANDS_PER_BATCH
    );
    assert_eq!(defaults.max_signal_bytes, MAX_SCENE_SIGNAL_BYTES);
    assert_eq!(defaults.max_name_bytes, MAX_SCENE_NAME_BYTES);
    assert_eq!(MAX_SCENE_SIGNAL_BYTES, 1_024);
}

#[test]
fn validate_command_checks_static_rules_and_scene_rules() {
    let valid_signal = SceneModCommand::Signal("ok".to_owned());
    assert_eq!(validate_command(&valid_signal, None), Ok(()));
    let long_signal = SceneModCommand::Signal("x".repeat(MAX_SCENE_SIGNAL_BYTES + 1));
    assert_eq!(
        validate_command(&long_signal, None),
        Err(SceneBridgeError::SignalTooLong {
            bytes: MAX_SCENE_SIGNAL_BYTES + 1,
            limit: MAX_SCENE_SIGNAL_BYTES,
        })
    );

    // Without a scene, entity references are not checked.
    let missing = SceneModCommand::Despawn { entity: id(50) };
    assert_eq!(validate_command(&missing, None), Ok(()));
    let mut scene = Scene::new();
    let present = scene.spawn_named("present").expect("present");
    assert_eq!(
        validate_command(&missing, Some(&scene)),
        Err(SceneBridgeError::Scene(SceneError::EntityNotFound(id(50))))
    );

    let cycle = SceneModCommand::SetParent {
        entity: present,
        parent: Some(present),
    };
    // Self-parenting is a static property and does not need a scene.
    assert_eq!(
        validate_command(&cycle, None),
        Err(SceneBridgeError::Scene(SceneError::SelfParent(present)))
    );
    assert_eq!(
        validate_command(&cycle, Some(&scene)),
        Err(SceneBridgeError::Scene(SceneError::SelfParent(present)))
    );

    let invalid_component = SceneModCommand::SetComponent {
        entity: present,
        name: "UPPER".to_owned(),
        value: ComponentValue::Int(1),
    };
    assert_eq!(
        validate_command(&invalid_component, None),
        Err(SceneBridgeError::Scene(SceneError::InvalidComponentName(
            "UPPER".to_owned()
        )))
    );

    // Prefab structure validation with and without a scene.
    let bad_prefab = Prefab {
        name: "bad".to_owned(),
        entities: vec![PrefabEntity {
            parent: Some(0),
            components: BTreeMap::new(),
        }],
    };
    let command = SceneModCommand::InstantiatePrefab {
        prefab: bad_prefab,
        parent: None,
        root_override: None,
    };
    match validate_command(&command, None) {
        Err(SceneBridgeError::Scene(SceneError::InvalidPrefab(message))) => {
            assert!(message.contains("root"), "{message}");
        }
        other => panic!("expected InvalidPrefab, got {other:?}"),
    }

    let empty_prefab = Prefab {
        name: "empty".to_owned(),
        entities: Vec::new(),
    };
    let command = SceneModCommand::InstantiatePrefab {
        prefab: empty_prefab,
        parent: None,
        root_override: Some(Transform::from_trs(
            [0, 0, 0],
            [0, 0, 0, Q30_ONE],
            [0, Q16_ONE, Q16_ONE],
        )),
    };
    assert!(matches!(
        validate_command(&command, None),
        Err(SceneBridgeError::Scene(SceneError::InvalidTransform(_)))
    ));

    let oversized_prefab = Prefab {
        name: "big".to_owned(),
        entities: vec![PrefabEntity {
            parent: None,
            components: BTreeMap::new(),
        }],
    };
    let command = SceneModCommand::InstantiatePrefab {
        prefab: oversized_prefab,
        parent: Some(id(99)),
        root_override: None,
    };
    assert_eq!(
        validate_command(&command, Some(&scene)),
        Err(SceneBridgeError::Scene(SceneError::EntityNotFound(id(99))))
    );
}

#[test]
fn prefab_failures_roll_back_the_whole_batch() {
    let mut source = Scene::new();
    let r = source.spawn_named("r").unwrap();
    let c = source.spawn_named("c").unwrap();
    source.set_parent(c, Some(r)).unwrap();
    let prefab = prefab_of(&source, r, "two");
    let valid_prefab_ok = {
        let mut host = Scene::new();
        let report = apply_scene_commands(
            &mut host,
            &[SceneModCommand::InstantiatePrefab {
                prefab: prefab.clone(),
                parent: None,
                root_override: None,
            }],
            SceneBridgeLimits::default(),
        )
        .unwrap();
        assert_eq!(report.spawned, 2);
        host.len()
    };
    assert_eq!(valid_prefab_ok, 2);

    let mut host = Scene::with_limits(SceneLimits {
        max_entities: 1,
        ..SceneLimits::default()
    });
    let base = host.spawn_named("base").unwrap();
    let before = host.clone();
    let error = apply_scene_commands(
        &mut host,
        &[
            SceneModCommand::SetComponent {
                entity: base,
                name: "x".to_owned(),
                value: ComponentValue::Int(1),
            },
            SceneModCommand::InstantiatePrefab {
                prefab: prefab.clone(),
                parent: None,
                root_override: None,
            },
        ],
        SceneBridgeLimits::default(),
    )
    .unwrap_err();
    assert_eq!(
        error,
        SceneBridgeError::Scene(SceneError::LimitExceeded {
            what: "entities",
            limit: 1,
        })
    );
    assert_eq!(host, before);

    // A root override that fails validation is rejected before any spawn.
    let bad_override = Transform::from_trs([0, 0, 0], [0, 0, 0, Q30_ONE], [-1, Q16_ONE, Q16_ONE]);
    let error = apply_scene_commands(
        &mut host,
        &[SceneModCommand::InstantiatePrefab {
            prefab,
            parent: None,
            root_override: Some(bad_override),
        }],
        SceneBridgeLimits::default(),
    )
    .unwrap_err();
    assert!(matches!(
        error,
        SceneBridgeError::Scene(SceneError::InvalidTransform(_))
    ));
    assert_eq!(host, before);
}

#[test]
fn command_queue_rejects_newest_counts_and_drains_in_fifo_order() {
    let mut queue = SceneCommandQueue::new(2);
    assert_eq!(queue.capacity(), 2);
    assert!(queue.is_empty());
    assert_eq!(queue.rejected(), 0);
    queue
        .push(SceneModCommand::Signal("one".to_owned()))
        .unwrap();
    queue
        .push(SceneModCommand::Signal("two".to_owned()))
        .unwrap();
    let err = queue
        .push(SceneModCommand::Signal("three".to_owned()))
        .unwrap_err();
    assert_eq!(err, SceneQueueError::Full { limit: 2 });
    assert_eq!(queue.len(), 2);
    assert_eq!(queue.rejected(), 1);
    assert_eq!(
        queue.peek(),
        Some(&SceneModCommand::Signal("one".to_owned()))
    );
    let drained = queue.drain();
    assert_eq!(
        drained,
        vec![
            SceneModCommand::Signal("one".to_owned()),
            SceneModCommand::Signal("two".to_owned())
        ]
    );
    assert!(queue.is_empty());
    assert_eq!(queue.pop(), None);
    assert_eq!(queue.rejected(), 1, "drain does not reset rejected count");

    let mut zero = SceneCommandQueue::new(0);
    assert!(matches!(
        zero.push(SceneModCommand::Signal("x".to_owned())),
        Err(SceneQueueError::Full { limit: 0 })
    ));
    assert_eq!(zero.rejected(), 1);
    assert!(zero.is_empty());

    let default_queue = SceneCommandQueue::default();
    assert_eq!(default_queue.capacity(), MAX_PENDING_SCENE_COMMANDS);
    assert_eq!(
        SceneCommandQueue::with_default_capacity().capacity(),
        MAX_PENDING_SCENE_COMMANDS
    );
    let mut queue = SceneCommandQueue::new(3);
    queue.push(SceneModCommand::Signal("a".to_owned())).unwrap();
    queue.push(SceneModCommand::Signal("b".to_owned())).unwrap();
    queue.clear();
    assert!(queue.is_empty());
    assert_eq!(queue.iter().count(), 0, "iter yields stored commands only");
}

#[test]
fn error_display_and_source_chain_wrap_scene_and_limit_errors() {
    let mut scene = Scene::new();
    let err = apply_scene_commands(
        &mut scene,
        &[
            SceneModCommand::Signal("a".to_owned()),
            SceneModCommand::Signal("b".to_owned()),
        ],
        SceneBridgeLimits {
            max_commands_per_batch: 1,
            ..SceneBridgeLimits::default()
        },
    )
    .unwrap_err();
    assert_eq!(err.to_string(), "batch of 2 commands exceeds limit 1");
    assert!(err.source().is_none());

    let err = apply_scene_commands(
        &mut scene,
        &[SceneModCommand::Despawn { entity: id(7) }],
        SceneBridgeLimits::default(),
    )
    .unwrap_err();
    assert_eq!(err.to_string(), "entity 7 does not exist");
    let source = err.source().expect("scene error is the source");
    assert_eq!(source.to_string(), "entity 7 does not exist");
    assert_eq!(
        err,
        SceneBridgeError::Scene(SceneError::EntityNotFound(id(7)))
    );

    let err = apply_scene_commands(
        &mut scene,
        &[SceneModCommand::Signal("12345".to_owned())],
        SceneBridgeLimits {
            max_signal_bytes: 2,
            ..SceneBridgeLimits::default()
        },
    )
    .unwrap_err();
    assert_eq!(err.to_string(), "signal of 5 bytes exceeds limit 2");
    assert!(err.source().is_none());
}
