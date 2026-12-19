use std::collections::{BTreeMap, HashSet};
use trit_scene::{
    AffineTransform, ComponentValue, EntityId, Scene, SceneError, SceneEvent, SceneLimits,
    Transform, Q16_ONE,
};

const S45: i32 = 759_250_125;

fn rz90() -> [i32; 4] {
    [0, 0, S45, S45]
}

struct OtherFixture {
    scene: Scene,
    ordered: Vec<EntityId>,
    root1: EntityId,
    root2: EntityId,
    child1: EntityId,
    child2: EntityId,
    grand: EntityId,
}

fn other_fixture() -> OtherFixture {
    let mut scene = Scene::new();
    let root1 = scene.spawn_named("root-one").unwrap();
    let root2 = scene.spawn_named("root-two").unwrap();
    let child1 = scene.spawn();
    let child2 = scene.spawn();
    let grand = scene.spawn();
    let dead = scene.spawn();
    assert!(scene.despawn(dead)); // ids become 1,2,3,4,5 with next_id 7
                                  // Non-id child insertion order.
    scene.set_parent(child2, Some(root1)).unwrap();
    scene.set_parent(child1, Some(root1)).unwrap();
    scene.set_parent(grand, Some(child2)).unwrap();

    scene
        .set_transform(
            root1,
            Transform::from_translation([10, 0, 0]).with_rotation_q30(rz90()),
        )
        .unwrap();
    scene
        .set_transform(root2, Transform::from_translation([7, 8, 9]))
        .unwrap();
    scene
        .set_transform(child1, Transform::from_translation([1, 2, 3]))
        .unwrap();
    scene.set_visible(child1, false).unwrap();
    scene
        .set_transform(
            grand,
            Transform::from_translation([4, 5, 6]).with_scale_q16([
                2 * Q16_ONE,
                2 * Q16_ONE,
                2 * Q16_ONE,
            ]),
        )
        .unwrap();
    scene
        .set_component(root1, "tag", ComponentValue::Text("alpha".to_owned()))
        .unwrap();
    scene
        .set_component(root2, "k", ComponentValue::Int(2))
        .unwrap();
    let mut payload = BTreeMap::new();
    payload.insert(
        "z".to_owned(),
        ComponentValue::List(vec![ComponentValue::Null]),
    );
    payload.insert(
        "a".to_owned(),
        ComponentValue::Text("quote\"\n✓".to_owned()),
    );
    scene
        .set_component(child2, "payload", ComponentValue::Map(payload))
        .unwrap();
    scene.drain_events().for_each(drop);

    OtherFixture {
        scene,
        ordered: vec![root1, root2, child1, child2, grand],
        root1,
        root2,
        child1,
        child2,
        grand,
    }
}

fn sorted_names(scene: &Scene, id: EntityId) -> Vec<String> {
    scene
        .entity(id)
        .unwrap()
        .components()
        .keys()
        .cloned()
        .collect()
}

fn expected_compose_events(
    target: &Scene,
    other: &Scene,
    mapping: &trit_scene::SceneMapping,
    external_parent: Option<EntityId>,
) -> Vec<SceneEvent> {
    let mut events = Vec::new();
    for source in other.entities() {
        let new_id = mapping.map[&source];
        events.push(SceneEvent::Spawned { entity: new_id });
        for component in sorted_names(other, source) {
            events.push(SceneEvent::ComponentSet {
                entity: new_id,
                component,
            });
        }
        let new_parent = match other.parent(source) {
            None => external_parent,
            Some(old_parent) => Some(mapping.map[&old_parent]),
        };
        if let Some(parent) = new_parent {
            assert!(target.contains(parent));
            events.push(SceneEvent::Reparented {
                entity: new_id,
                old_parent: None,
                new_parent: Some(parent),
            });
        }
    }
    events
}

#[test]
fn compose_at_roots_maps_hierarchy_components_transforms_and_events() {
    let other_fx = other_fixture();
    let other = &other_fx.scene;
    let other_before = other.to_text();
    let other_events_before = other.queued_event_count();

    let mut target = Scene::new();
    let anchor = target.spawn_named("anchor").unwrap();
    let existing = target.spawn_named("existing").unwrap();
    target.set_parent(existing, Some(anchor)).unwrap();
    target
        .set_transform(anchor, Transform::from_translation([999, 0, 0]))
        .unwrap();
    target.drain_events().for_each(drop);
    let anchor_world_before = target.world_transform(anchor).unwrap();
    let existing_world_before = target.world_transform(existing).unwrap();
    let next_before = target.next_id();

    let mapping = target.compose(other, None).unwrap();
    assert_eq!(mapping.len(), 5);
    assert!(!mapping.is_empty());
    assert_eq!(mapping.map.len(), 5);
    assert_eq!(
        mapping.entity(other_fx.root1),
        Some(mapping.map[&other_fx.root1])
    );
    assert_eq!(mapping.entity(EntityId(999)), None);
    assert_eq!(mapping.map.get(&EntityId(999)), None);

    // Mapping is assigned in ascending source id order.
    assert_eq!(
        mapping.map.get(&other_fx.root1).copied(),
        Some(EntityId(next_before))
    );
    assert_eq!(
        mapping.map.get(&other_fx.root2).copied(),
        Some(EntityId(next_before + 1))
    );
    assert_eq!(
        mapping.map.get(&other_fx.child1).copied(),
        Some(EntityId(next_before + 2))
    );
    assert_eq!(
        mapping.map.get(&other_fx.child2).copied(),
        Some(EntityId(next_before + 3))
    );
    assert_eq!(
        mapping.map.get(&other_fx.grand).copied(),
        Some(EntityId(next_before + 4))
    );
    assert_eq!(
        mapping.roots,
        vec![EntityId(next_before), EntityId(next_before + 1)]
    );
    let new_root1 = mapping.map[&other_fx.root1];
    let new_root2 = mapping.map[&other_fx.root2];
    let new_child1 = mapping.map[&other_fx.child1];
    let new_child2 = mapping.map[&other_fx.child2];
    let new_grand = mapping.map[&other_fx.grand];

    // Fresh ids, all distinct from existing ones.
    let all_new: HashSet<EntityId> = mapping.map.values().copied().collect();
    assert_eq!(all_new.len(), 5);
    assert!(all_new.iter().all(|id| *id > EntityId(2)));
    assert_eq!(target.len(), 7);
    assert_eq!(target.next_id(), next_before + 5);

    // Hierarchy and child order preserved.
    assert_eq!(target.parent(new_root1), None);
    assert_eq!(target.parent(new_root2), None);
    assert_eq!(target.children(new_root1), &[new_child2, new_child1]);
    assert_eq!(target.parent(new_child1), Some(new_root1));
    assert_eq!(target.parent(new_child2), Some(new_root1));
    assert_eq!(target.children(new_child2), &[new_grand]);
    assert_eq!(target.parent(new_grand), Some(new_child2));
    assert_eq!(target.children(new_root2), &[] as &[EntityId]);
    assert_eq!(target.children(anchor), &[existing]);

    // Components and transforms preserved; standalone roots are unaffected by anchor's transform.
    for source in &other_fx.ordered {
        let copy = mapping.map[source];
        assert_eq!(
            target.entity(copy).unwrap().components(),
            other.entity(*source).unwrap().components()
        );
        assert_eq!(
            target.world_transform(copy).unwrap(),
            other.world_transform(*source).unwrap()
        );
    }
    // Check a hand-computed transform: grandchild under rotated root1.
    let grand_world = target.world_transform(new_grand).unwrap();
    assert_eq!(
        grand_world.linear,
        [
            [0, -2 * (1i64 << 30), 0],
            [2 * (1i64 << 30), 0, 0],
            [0, 0, 2 * (1i64 << 30)]
        ]
    );
    assert_eq!(grand_world.translation, [5, 4, 6]);

    // Existing entities untouched.
    assert_eq!(target.world_transform(anchor).unwrap(), anchor_world_before);
    assert_eq!(
        target.world_transform(existing).unwrap(),
        existing_world_before
    );
    assert_eq!(target.name(anchor), Some("anchor"));

    // Events deterministic.
    let expected = expected_compose_events(&target, other, &mapping, None);
    assert_eq!(target.drain_events().collect::<Vec<_>>(), expected);
    assert_eq!(
        expected
            .iter()
            .filter(|e| matches!(e, SceneEvent::Spawned { .. }))
            .count(),
        5
    );

    // Source scene is unchanged, including its events and next_id.
    assert_eq!(other.to_text(), other_before);
    assert_eq!(other.next_id(), 7);
    assert_eq!(other.queued_event_count(), other_events_before);
    assert_eq!(other.events(), Vec::new());

    // Both scenes stay independently usable.
    target
        .set_component(new_child2, "payload", ComponentValue::Int(1))
        .unwrap();
    target.detach(new_child1).unwrap();
    let target_new = target.spawn();
    assert_eq!(target_new, EntityId(next_before + 5));
    let other_new = {
        let mut clone = other.clone();
        clone.drain_events().for_each(drop);
        clone.spawn()
    };
    assert_eq!(other_new, EntityId(7));
    assert_eq!(other.to_text(), other_before);
    assert!(other
        .get_component(other_fx.child2, "payload")
        .unwrap()
        .unwrap()
        .as_map()
        .is_some());
    assert_eq!(other.parent(other_fx.child1), Some(other_fx.root1));
    assert_eq!(target.parent(new_root1), None);
    assert_eq!(target.parent(new_root2), None);
}

#[test]
fn compose_with_parent_attaches_all_roots_in_order_and_composes_world() {
    let other_fx = other_fixture();
    let other = &other_fx.scene;

    let mut target = Scene::new();
    let anchor = target.spawn_named("anchor").unwrap();
    let existing = target.spawn_named("existing").unwrap();
    target.set_parent(existing, Some(anchor)).unwrap();
    target
        .set_transform(anchor, Transform::from_translation([50, 60, 70]))
        .unwrap();
    target.drain_events().for_each(drop);
    let anchor_world = target.world_transform(anchor).unwrap();

    let mapping = target.compose(other, Some(anchor)).unwrap();
    let new_root1 = mapping.map[&other_fx.root1];
    let new_root2 = mapping.map[&other_fx.root2];
    assert_eq!(mapping.roots, vec![new_root1, new_root2]);
    assert_eq!(target.parent(new_root1), Some(anchor));
    assert_eq!(target.parent(new_root2), Some(anchor));
    // Existing children stay first; attached roots are appended in ascending source id order.
    assert_eq!(target.children(anchor), &[existing, new_root1, new_root2]);
    assert_eq!(
        target.parent(mapping.map[&other_fx.child1]),
        Some(new_root1)
    );
    assert_eq!(
        target.children(new_root1),
        &[mapping.map[&other_fx.child2], mapping.map[&other_fx.child1]]
    );

    // Under a translated parent every copied world transform is shifted by the anchor.
    for source in &other_fx.ordered {
        let copy = mapping.map[source];
        let expected = anchor_world
            .compose(&other.world_transform(*source).unwrap())
            .unwrap();
        assert_eq!(target.world_transform(copy).unwrap(), expected);
    }
    assert_eq!(
        target.world_transform(new_root2).unwrap().translation,
        [57, 68, 79]
    );

    let expected = expected_compose_events(&target, other, &mapping, Some(anchor));
    assert_eq!(target.drain_events().collect::<Vec<_>>(), expected);
    // Every root got a Reparented event after its Spawned/ComponentSet events.
    assert!(expected.contains(&SceneEvent::Reparented {
        entity: new_root1,
        old_parent: None,
        new_parent: Some(anchor)
    }));
    assert!(expected.contains(&SceneEvent::Reparented {
        entity: new_root2,
        old_parent: None,
        new_parent: Some(anchor)
    }));
}

#[test]
fn repeated_compose_never_reuses_ids_and_preserves_semantics() {
    let other_fx = other_fixture();
    let other = &other_fx.scene;
    let mut target = Scene::new();
    let first = target.compose(other, None).unwrap();
    let second = target.compose(other, None).unwrap();
    let first_ids: HashSet<EntityId> = first.map.values().copied().collect();
    let second_ids: HashSet<EntityId> = second.map.values().copied().collect();
    assert!(first_ids.is_disjoint(&second_ids));
    assert_eq!(target.len(), 10);
    assert_eq!(target.next_id(), 11);
    for source in &other_fx.ordered {
        assert!(second.map[source] > first.map[source]);
        assert_eq!(
            target.world_transform(first.map[source]).unwrap(),
            other.world_transform(*source).unwrap()
        );
        assert_eq!(
            target.world_transform(second.map[source]).unwrap(),
            other.world_transform(*source).unwrap()
        );
    }
    // Mutable edits to the first copy do not leak to the second.
    target
        .remove_component(first.map[&other_fx.child2], "payload")
        .unwrap();
    assert!(target
        .get_component(second.map[&other_fx.child2], "payload")
        .unwrap()
        .is_some());
}

#[test]
fn failed_compose_is_atomic_for_parent_capacity_depth_and_components() {
    let other_fx = other_fixture();
    let other = &other_fx.scene;
    let other_before = other.to_text();

    // Missing parent.
    let mut target = Scene::new();
    let _keep = target.spawn_named("keep").unwrap();
    target.drain_events().for_each(drop);
    let before = target.to_text();
    let next_before = target.next_id();
    assert_eq!(
        target.compose(other, Some(EntityId(999))),
        Err(SceneError::EntityNotFound(EntityId(999)))
    );
    assert_eq!(target.to_text(), before);
    assert_eq!(target.next_id(), next_before);
    assert!(target.drain_events().next().is_none());
    assert_eq!(other.to_text(), other_before);

    // Entity capacity.
    let mut small = Scene::with_limits(SceneLimits {
        max_entities: 6,
        ..SceneLimits::default()
    });
    let small_root = small.spawn();
    let small_child = small.spawn();
    small.set_parent(small_child, Some(small_root)).unwrap();
    small.drain_events().for_each(drop);
    let before = small.to_text();
    assert!(matches!(
        small.compose(other, None),
        Err(SceneError::LimitExceeded {
            what: "entities",
            limit: 6
        })
    ));
    assert_eq!(small.to_text(), before);
    assert_eq!(small.next_id(), 3);
    assert!(small.drain_events().next().is_none());

    // Depth when attaching the source roots under an existing parent.
    let mut shallow = Scene::with_limits(SceneLimits {
        max_hierarchy_depth: 2,
        ..SceneLimits::default()
    });
    let anchor = shallow.spawn();
    shallow.drain_events().for_each(drop);
    let before = shallow.to_text();
    // Source subtree height is 2; attached under anchor it would reach depth 3.
    assert_eq!(
        shallow.compose(other, Some(anchor)),
        Err(SceneError::HierarchyDepthExceeded { limit: 2 })
    );
    assert_eq!(shallow.to_text(), before);
    assert_eq!(shallow.next_id(), 2);
    assert!(shallow.drain_events().next().is_none());
    // At the scene root the same source height 2 fits.
    let mapping = shallow.compose(other, None).unwrap();
    assert_eq!(mapping.len(), 5);
    assert_eq!(shallow.next_id(), 7);
    assert_eq!(
        shallow
            .world_transform(mapping.map[&other_fx.grand])
            .unwrap()
            .translation,
        [5, 4, 6]
    );

    // Target component limit smaller than a source entity's component count.
    let mut narrow = Scene::with_limits(SceneLimits {
        max_components_per_entity: 1,
        ..SceneLimits::default()
    });
    let keep = narrow.spawn_named("keep").unwrap();
    narrow.drain_events().for_each(drop);
    let before = narrow.to_text();
    assert!(matches!(
        narrow.compose(other, Some(keep)),
        Err(SceneError::LimitExceeded {
            what: "components",
            limit: 1
        })
    ));
    assert_eq!(narrow.to_text(), before);
    assert_eq!(narrow.next_id(), 2);
    assert!(narrow.drain_events().next().is_none());
    assert_eq!(narrow.children(keep), &[] as &[EntityId]);
}

#[test]
fn composing_an_empty_scene_is_a_valid_noop() {
    let empty = Scene::new();
    let mut target = Scene::new();
    let anchor = target.spawn_named("anchor").unwrap();
    target.drain_events().for_each(drop);
    let before = target.to_text();

    let mapping = target.compose(&empty, Some(anchor)).unwrap();
    assert!(mapping.is_empty());
    assert_eq!(mapping.len(), 0);
    assert!(mapping.roots.is_empty());
    assert!(mapping.map.is_empty());
    assert_eq!(mapping.entity(EntityId(1)), None);
    assert_eq!(target.to_text(), before);
    assert_eq!(target.next_id(), 2);
    assert!(target.drain_events().next().is_none());

    let mapping = target.compose(&empty, None).unwrap();
    assert!(mapping.is_empty());
    assert_eq!(target.to_text(), before);

    // The parent must still exist when supplied.
    assert_eq!(
        target.compose(&empty, Some(EntityId(999))),
        Err(SceneError::EntityNotFound(EntityId(999)))
    );
    assert_eq!(target.to_text(), before);

    // A scene produced by composing empty stays fully usable.
    let mut clone = target.clone();
    clone.drain_events().for_each(drop);
    let new_id = clone.spawn();
    assert_eq!(new_id, EntityId(2));
    assert_eq!(
        clone.world_transform(anchor).unwrap(),
        AffineTransform::identity()
    );
}
