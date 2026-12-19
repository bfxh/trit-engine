use std::collections::{BTreeMap, HashSet};
use trit_scene::{
    ComponentValue, EntityId, Scene, SceneError, SceneEvent, SceneLimits, MAX_COMPONENT_NAME_BYTES,
    MAX_ENTITIES, MAX_STRING_BYTES, MAX_VALUE_DEPTH,
};

fn events(scene: &mut Scene) -> Vec<SceneEvent> {
    scene.drain_events().collect()
}

#[test]
fn entity_ids_are_nonzero_monotonic_and_displayed() {
    let mut scene = Scene::new();
    assert!(scene.is_empty());
    assert_eq!(scene.len(), 0);
    assert_eq!(scene.next_id(), 1);
    let a = scene.spawn();
    let b = scene.spawn();
    assert_eq!(a, EntityId(1));
    assert_eq!(b, EntityId(2));
    assert_eq!(a.get(), 1);
    assert_eq!(b.raw(), 2);
    assert_eq!(a.to_string(), "1");
    assert!(EntityId::new(0).is_none());
    assert_eq!(EntityId::new(7), Some(EntityId(7)));
    assert_eq!(EntityId::try_from(0), Err(()));
    assert!(a < b);
    let mut set = HashSet::new();
    set.insert(a);
    set.insert(b);
    assert_eq!(set.len(), 2);
    assert!(scene.contains(a));
    assert_eq!(scene.len(), 2);
    assert!(!scene.is_empty());
    assert_eq!(scene.entities(), vec![a, b]);
    assert_eq!(scene.entity(a).unwrap().id(), a);
    assert!(scene.entity(EntityId(99)).is_none());
    assert!(!scene.contains(EntityId(0)));
    assert_eq!(scene.roots(), vec![a, b]);
}

#[test]
fn spawn_named_and_typed_name_visible() {
    let mut scene = Scene::new();
    let hero = scene.spawn_named("héro \"quoted\"").unwrap();
    assert_eq!(scene.name(hero), Some("héro \"quoted\""));
    assert!(scene.visible(hero).unwrap());
    assert_eq!(
        events(&mut scene),
        vec![
            SceneEvent::Spawned { entity: hero },
            SceneEvent::ComponentSet {
                entity: hero,
                component: "name".to_owned()
            }
        ]
    );

    scene.set_name(hero, "renamed").unwrap();
    assert_eq!(scene.name(hero), Some("renamed"));
    scene.set_visible(hero, false).unwrap();
    assert!(!scene.visible(hero).unwrap());
    let evs = events(&mut scene);
    assert_eq!(
        evs,
        vec![
            SceneEvent::ComponentSet {
                entity: hero,
                component: "name".to_owned()
            },
            SceneEvent::ComponentSet {
                entity: hero,
                component: "visible".to_owned()
            }
        ]
    );

    // The typed helpers are ordinary components.
    assert_eq!(
        scene.get_component(hero, "name").unwrap(),
        Some(&ComponentValue::Text("renamed".to_owned()))
    );
    assert_eq!(
        scene.get_component(hero, "visible").unwrap(),
        Some(&ComponentValue::Bool(false))
    );
    assert_eq!(scene.entities_with_component("name").unwrap(), vec![hero]);

    // Missing name is None, missing visibility defaults to true.
    let plain = scene.spawn();
    assert_eq!(scene.name(plain), None);
    assert!(scene.visible(plain).unwrap());
    assert_eq!(scene.name(EntityId(999)), None);
    assert_eq!(
        scene.visible(EntityId(999)),
        Err(SceneError::EntityNotFound(EntityId(999)))
    );

    // A malformed visible component is an error for visibility.
    scene
        .set_component(plain, "visible", ComponentValue::Int(1))
        .unwrap();
    assert!(matches!(
        scene.visible(plain),
        Err(SceneError::InvalidComponentValue(_))
    ));
    scene
        .set_component(plain, "name", ComponentValue::Int(1))
        .unwrap();
    assert_eq!(scene.name(plain), None);

    // spawn_named rejects overlong names before allocating an entity.
    events(&mut scene);
    let before = scene.to_text();
    let dropped_before = scene.dropped_events();
    let too_long = "x".repeat(MAX_STRING_BYTES + 1);
    assert!(scene.spawn_named(&too_long).is_err());
    assert_eq!(scene.to_text(), before);
    assert_eq!(scene.dropped_events(), dropped_before);
    assert!(events(&mut scene).is_empty());
}

#[test]
fn components_set_get_remove_and_entity_order() {
    let mut scene = Scene::new();
    let a = scene.spawn();
    let b = scene.spawn();
    let c = scene.spawn();
    events(&mut scene);

    assert_eq!(
        scene.set_component(a, "tag", ComponentValue::Text("alpha".into())),
        Ok(None)
    );
    assert_eq!(
        scene.set_component(a, "score", ComponentValue::Int(10)),
        Ok(None)
    );
    assert_eq!(
        scene.set_component(c, "tag", ComponentValue::Text("gamma".into())),
        Ok(None)
    );
    assert_eq!(
        scene.set_component(b, "tag", ComponentValue::Text("beta".into())),
        Ok(None)
    );
    assert_eq!(
        scene.set_component(b, "tag", ComponentValue::Text("beta2".into())),
        Ok(Some(ComponentValue::Text("beta".into())))
    );
    assert_eq!(
        scene.get_component(a, "tag").unwrap(),
        Some(&ComponentValue::Text("alpha".into()))
    );
    assert_eq!(scene.get_component(a, "missing").unwrap(), None);
    assert_eq!(
        scene.entities_with_component("tag").unwrap(),
        vec![a, b, c],
        "entities_with_component must be ascending"
    );

    // Entity component map is sorted by name.
    let keys: Vec<&String> = scene.entity(a).unwrap().components().keys().collect();
    assert_eq!(keys, vec!["score", "tag"]);
    assert!(scene.entity(a).unwrap().has_component("tag"));
    assert_eq!(
        scene.entity(a).unwrap().component("score"),
        Some(&ComponentValue::Int(10))
    );

    let drained = events(&mut scene);
    assert_eq!(drained.len(), 5);
    assert_eq!(
        drained[4],
        SceneEvent::ComponentSet {
            entity: b,
            component: "tag".to_owned()
        }
    );
    assert_eq!(
        drained[0],
        SceneEvent::ComponentSet {
            entity: a,
            component: "tag".to_owned()
        }
    );

    assert_eq!(
        scene.remove_component(a, "tag"),
        Ok(Some(ComponentValue::Text("alpha".into())))
    );
    assert_eq!(scene.remove_component(a, "tag"), Ok(None));
    assert_eq!(scene.entities_with_component("tag").unwrap(), vec![b, c]);
    assert_eq!(
        events(&mut scene),
        vec![SceneEvent::ComponentRemoved {
            entity: a,
            component: "tag".to_owned()
        }]
    );
    assert!(scene.entity(a).unwrap().component("tag").is_none());

    // Missing entities are explicit errors and never implicitly created.
    let missing = EntityId(42);
    assert_eq!(
        scene.set_component(missing, "x", ComponentValue::Null),
        Err(SceneError::EntityNotFound(missing))
    );
    assert_eq!(
        scene.get_component(missing, "x"),
        Err(SceneError::EntityNotFound(missing))
    );
    assert_eq!(
        scene.remove_component(missing, "x"),
        Err(SceneError::EntityNotFound(missing))
    );
    assert_eq!(
        scene.set_name(missing, "ghost"),
        Err(SceneError::EntityNotFound(missing))
    );
    assert_eq!(
        scene.set_visible(missing, true),
        Err(SceneError::EntityNotFound(missing))
    );
    assert_eq!(scene.len(), 3);
    assert!(events(&mut scene).is_empty());
}

#[test]
fn component_name_rules_and_value_validation() {
    let mut scene = Scene::new();
    let id = scene.spawn();
    events(&mut scene);

    let max_valid_name = "x".repeat(MAX_COMPONENT_NAME_BYTES);
    for valid in ["a", "a_b-c.d", "0", max_valid_name.as_str()] {
        scene
            .set_component(id, valid, ComponentValue::Null)
            .unwrap();
        assert!(scene.get_component(id, valid).unwrap().is_some());
    }
    let too_long = "x".repeat(MAX_COMPONENT_NAME_BYTES + 1);
    for invalid in [
        "",
        "Upper",
        "has space",
        "slash/name",
        "unicodé",
        too_long.as_str(),
    ] {
        let before = scene.to_text();
        let ev_before = scene.queued_event_count();
        assert!(
            matches!(
                scene.set_component(id, invalid, ComponentValue::Null),
                Err(SceneError::InvalidComponentName(_))
            ),
            "expected invalid name for {invalid:?}"
        );
        assert!(matches!(
            scene.get_component(id, invalid),
            Err(SceneError::InvalidComponentName(_))
        ));
        assert!(matches!(
            scene.remove_component(id, invalid),
            Err(SceneError::InvalidComponentName(_))
        ));
        assert!(matches!(
            scene.entities_with_component(invalid),
            Err(SceneError::InvalidComponentName(_))
        ));
        assert_eq!(scene.to_text(), before);
        assert_eq!(scene.queued_event_count(), ev_before);
    }

    // Non-finite floats are rejected programmatically and when encoded.
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert!(ComponentValue::Float(bad).validate().is_err());
        assert!(ComponentValue::float(bad).is_err());
        let before = scene.to_text();
        assert!(matches!(
            scene.set_component(id, "num", ComponentValue::Float(bad)),
            Err(SceneError::InvalidComponentValue(_))
        ));
        assert_eq!(scene.to_text(), before);
    }
    assert!(ComponentValue::float(-0.0).is_ok());
    scene
        .set_component(id, "num", ComponentValue::Float(-0.0))
        .unwrap();
    assert_eq!(
        scene.get_component(id, "num").unwrap(),
        Some(&ComponentValue::Float(0.0))
    );

    // Size, depth and node limits.
    let long = "s".repeat(MAX_STRING_BYTES + 1);
    assert!(matches!(
        ComponentValue::Text(long.clone()).validate(),
        Err(SceneError::StringTooLong { .. })
    ));
    let mut deep = ComponentValue::Null;
    for _ in 0..=MAX_VALUE_DEPTH + 1 {
        deep = ComponentValue::List(vec![deep]);
    }
    assert!(matches!(
        deep.validate(),
        Err(SceneError::ValueTooDeep { .. })
    ));
    let mut allowed = ComponentValue::Null;
    for _ in 0..MAX_VALUE_DEPTH {
        allowed = ComponentValue::List(vec![allowed]);
    }
    assert!(allowed.validate().is_ok());
    let list = ComponentValue::List(vec![ComponentValue::Null; 1025]);
    assert!(matches!(
        list.validate(),
        Err(SceneError::ValueTooLong { .. })
    ));
    let mut map = BTreeMap::new();
    map.insert(long, ComponentValue::Null);
    assert!(matches!(
        ComponentValue::Map(map).validate(),
        Err(SceneError::StringTooLong { .. })
    ));
    assert!(events(&mut scene)
        .iter()
        .all(|event| matches!(event, SceneEvent::ComponentSet { .. })));

    // Value equality and ordering canonicalise signed zero and keep types apart.
    assert_eq!(ComponentValue::Float(-0.0), ComponentValue::Float(0.0));
    assert_eq!(
        ComponentValue::Float(-0.0).cmp(&ComponentValue::Float(0.0)),
        std::cmp::Ordering::Equal
    );
    assert_ne!(ComponentValue::Int(1), ComponentValue::Float(1.0));
    assert_ne!(ComponentValue::Null, ComponentValue::Bool(false));
    let mut list = vec![
        ComponentValue::Text("b".into()),
        ComponentValue::Int(2),
        ComponentValue::Null,
    ];
    list.sort();
    assert_eq!(
        list,
        vec![
            ComponentValue::Null,
            ComponentValue::Int(2),
            ComponentValue::Text("b".into())
        ]
    );
}

#[test]
fn component_limit_and_entity_limit_are_atomic() {
    let mut scene = Scene::with_limits(SceneLimits {
        max_components_per_entity: 2,
        max_entities: 2,
        ..SceneLimits::default()
    });
    let a = scene.spawn();
    let b = scene.spawn();
    events(&mut scene);
    scene
        .set_component(a, "one", ComponentValue::Int(1))
        .unwrap();
    scene
        .set_component(a, "two", ComponentValue::Int(2))
        .unwrap();
    let before = scene.to_text();
    assert!(matches!(
        scene.set_component(a, "three", ComponentValue::Int(3)),
        Err(SceneError::LimitExceeded {
            what: "components",
            limit: 2
        })
    ));
    assert_eq!(scene.to_text(), before);
    assert!(events(&mut scene).len() == 2);
    // Overwriting an existing component at the limit is allowed.
    assert_eq!(
        scene
            .set_component(a, "one", ComponentValue::Int(10))
            .unwrap(),
        Some(ComponentValue::Int(1))
    );
    // Spawning beyond the entity limit is a fallible error via try_spawn/spawn_named.
    assert!(matches!(
        scene.try_spawn(),
        Err(SceneError::LimitExceeded {
            what: "entities",
            limit: 2
        })
    ));
    assert!(matches!(
        scene.spawn_named("n"),
        Err(SceneError::LimitExceeded {
            what: "entities",
            limit: 2
        })
    ));
    assert_eq!(scene.len(), 2);
    assert_eq!(scene.entities(), vec![a, b]);
    assert_eq!(scene.next_id(), 3);
    assert!(events(&mut scene).len() == 1);
}

#[test]
fn spawn_named_with_zero_component_limit_is_atomic() {
    let mut scene = Scene::with_limits(SceneLimits {
        max_components_per_entity: 0,
        ..SceneLimits::default()
    });
    let before = scene.to_text();
    assert!(matches!(
        scene.spawn_named("n"),
        Err(SceneError::LimitExceeded {
            what: "components",
            limit: 0
        })
    ));
    assert_eq!(scene.to_text(), before);
    assert!(events(&mut scene).is_empty());
    assert!(scene.try_spawn().is_ok());
}

#[test]
fn despawn_is_recursive_preorder_and_never_reuses_ids() {
    let mut scene = Scene::new();
    let root = scene.spawn();
    let a = scene.spawn();
    let b = scene.spawn();
    let a1 = scene.spawn();
    let a2 = scene.spawn();
    let b1 = scene.spawn();
    scene.set_parent(a, Some(root)).unwrap();
    scene.set_parent(b, Some(root)).unwrap();
    scene.set_parent(a1, Some(a)).unwrap();
    scene.set_parent(a2, Some(a)).unwrap();
    scene.set_parent(b1, Some(b)).unwrap();
    events(&mut scene);

    assert!(scene.despawn(root));
    assert!(!scene.despawn(root));
    assert_eq!(scene.len(), 0);
    assert!(scene.is_empty());
    for id in [root, a, b, a1, a2, b1] {
        assert!(!scene.contains(id));
        assert!(scene.get_component(id, "x").is_err());
        assert!(!scene.despawn(id));
    }
    assert_eq!(
        events(&mut scene),
        vec![
            SceneEvent::Despawned { entity: root },
            SceneEvent::Despawned { entity: a },
            SceneEvent::Despawned { entity: a1 },
            SceneEvent::Despawned { entity: a2 },
            SceneEvent::Despawned { entity: b },
            SceneEvent::Despawned { entity: b1 },
        ]
    );
    let next = scene.spawn();
    assert_eq!(next, EntityId(7), "ids are monotonic and never reused");
    assert!(next > b1);

    // Despawning a subtree removes it from its parent's children.
    let p = scene.spawn();
    let c1 = scene.spawn();
    let c2 = scene.spawn();
    let c3 = scene.spawn();
    scene.set_parent(c1, Some(p)).unwrap();
    scene.set_parent(c2, Some(p)).unwrap();
    scene.set_parent(c3, Some(p)).unwrap();
    assert_eq!(scene.children(p), &[c1, c2, c3]);
    events(&mut scene);
    assert!(scene.despawn(c2));
    assert_eq!(scene.children(p), &[c1, c3]);
    assert_eq!(scene.parent(c1), Some(p));
    assert_eq!(
        events(&mut scene),
        vec![SceneEvent::Despawned { entity: c2 }]
    );
}

#[test]
fn event_queue_overflow_drops_oldest_and_failed_ops_have_no_side_effects() {
    let mut scene = Scene::with_event_capacity(3);
    let a = scene.spawn();
    let b = scene.spawn();
    let c = scene.spawn();
    assert_eq!(scene.dropped_events(), 0);
    assert_eq!(scene.queued_event_count(), 3);
    let d = scene.spawn();
    assert_eq!(scene.dropped_events(), 1);
    assert_eq!(scene.queued_event_count(), 3);
    let queued: Vec<EntityId> = scene
        .events()
        .into_iter()
        .map(|event| match event {
            SceneEvent::Spawned { entity } => entity,
            other => panic!("unexpected event {other:?}"),
        })
        .collect();
    assert_eq!(queued, vec![b, c, d]);
    let drained: Vec<_> = scene.drain_events().collect();
    assert_eq!(drained.len(), 3);
    assert_eq!(scene.queued_event_count(), 0);
    assert_eq!(scene.dropped_events(), 1);

    // Failed operations leave no event, no mutation and no dropped counter change.
    let snapshot = scene.to_text();
    let dropped = scene.dropped_events();
    assert!(scene.set_component(a, "BAD", ComponentValue::Null).is_err());
    assert!(scene
        .set_component(EntityId(999), "ok", ComponentValue::Null)
        .is_err());
    assert!(scene.set_parent(a, Some(a)).is_err());
    assert!(scene.set_parent(a, Some(EntityId(999))).is_err());
    assert!(scene.set_parent(EntityId(999), None).is_err());
    assert!(scene
        .set_transform(
            a,
            trit_scene::Transform::identity().with_scale_q16([0, 1, 1])
        )
        .is_err());
    assert_eq!(scene.to_text(), snapshot);
    assert_eq!(scene.dropped_events(), dropped);
    assert!(events(&mut scene).is_empty());

    // Zero-capacity queue drops everything.
    let mut zero = Scene::with_event_capacity(0);
    let z = zero.spawn();
    assert_eq!(zero.queued_event_count(), 0);
    assert_eq!(zero.dropped_events(), 1);
    assert!(zero.despawn(z));
    assert_eq!(zero.dropped_events(), 2);
    let _ = zero.spawn();
    assert_eq!(zero.dropped_events(), 3);

    // Default capacity is 1024.
    let mut big = Scene::new();
    for _ in 0..1025 {
        let _ = big.spawn();
    }
    assert_eq!(big.queued_event_count(), 1024);
    assert_eq!(big.dropped_events(), 1);
    let first_kept = big.events().remove(0);
    assert_eq!(
        first_kept,
        SceneEvent::Spawned {
            entity: EntityId(2)
        }
    );
}

#[test]
fn max_entities_constant_is_sane() {
    assert_eq!(MAX_ENTITIES, 65_536);
    let mut scene = Scene::with_limits(SceneLimits {
        max_entities: 1,
        ..SceneLimits::default()
    });
    let first = scene.try_spawn().unwrap();
    assert!(scene.try_spawn().is_err());
    assert!(scene.contains(first));
}
