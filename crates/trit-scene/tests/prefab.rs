use std::collections::BTreeMap;
use trit_scene::{
    ComponentValue, EntityId, Prefab, PrefabInstance, Scene, SceneError, SceneEvent, SceneLimits,
    Transform, MAX_HIERARCHY_DEPTH, MAX_TEXT_BYTES, Q16_ONE,
};

const S45: i32 = 759_250_125;

fn rz90() -> [i32; 4] {
    [0, 0, S45, S45]
}

fn components_with(extra: &[(&str, ComponentValue)]) -> BTreeMap<String, ComponentValue> {
    extra
        .iter()
        .map(|(name, value)| ((*name).to_owned(), value.clone()))
        .collect()
}

struct Fixture {
    source: Scene,
    original_ids: Vec<EntityId>,
    prefab: Prefab,
}

fn fixture() -> Fixture {
    let mut source = Scene::new();
    let anchor = source.spawn_named("source-anchor").unwrap();
    let root = source.spawn_named("turret \"root\"").unwrap();
    let child_a = source.spawn_named("a").unwrap();
    let child_b = source.spawn_named("b").unwrap();
    let grandchild = source.spawn_named("gc ✓").unwrap();
    let outside = source.spawn_named("outside").unwrap();
    source.set_parent(root, Some(anchor)).unwrap();
    // Insert child_b before child_a; preorder capture is root, child_b, grandchild, child_a.
    source.set_parent(child_b, Some(root)).unwrap();
    source.set_parent(child_a, Some(root)).unwrap();
    source.set_parent(grandchild, Some(child_b)).unwrap();

    source
        .set_transform(
            root,
            Transform::from_translation([10, 0, 0])
                .with_rotation_q30(rz90())
                .with_scale_q16([2 * Q16_ONE, Q16_ONE, Q16_ONE]),
        )
        .unwrap();
    source
        .set_transform(child_b, Transform::from_translation([1, 2, 3]))
        .unwrap();
    source
        .set_transform(
            grandchild,
            Transform::from_translation([4, 5, 6]).with_scale_q16([Q16_ONE, 2 * Q16_ONE, Q16_ONE]),
        )
        .unwrap();
    source
        .set_component(
            root,
            "tag",
            ComponentValue::Map(components_with(&[
                (
                    "quote\"key",
                    ComponentValue::Text("line\nbreak ✓".to_owned()),
                ),
                ("n", ComponentValue::Int(-7)),
            ])),
        )
        .unwrap();
    source
        .set_component(child_b, "visible", ComponentValue::Bool(false))
        .unwrap();
    source
        .set_component(
            grandchild,
            "meta",
            ComponentValue::List(vec![ComponentValue::Null, ComponentValue::Float(-0.0)]),
        )
        .unwrap();
    source
        .set_component(outside, "outside-only", ComponentValue::Bool(true))
        .unwrap();
    source.drain_events().for_each(drop);

    let prefab = Prefab::capture(&source, root, "Turret \"Mk II\" ✓").unwrap();
    Fixture {
        source,
        original_ids: vec![root, child_b, grandchild, child_a],
        prefab,
    }
}

#[test]
fn capture_keeps_subtree_components_and_preorder_only() {
    let fx = fixture();
    let prefab = &fx.prefab;
    assert_eq!(prefab.name, "Turret \"Mk II\" ✓");
    assert_eq!(prefab.entities.len(), 4);
    assert_eq!(prefab.name(), "Turret \"Mk II\" ✓");
    assert_eq!(prefab.len(), 4);
    assert!(!prefab.is_empty());
    assert_eq!(prefab.entities().len(), 4);
    assert_eq!(prefab.root().parent(), None);
    assert!(prefab.root().component("tag").is_some());
    assert_eq!(
        prefab.root().component("transform"),
        fx.source
            .get_component(fx.original_ids[0], "transform")
            .unwrap()
    );

    // Local ids are preorder; external parent and outside sibling are excluded.
    let parents: Vec<Option<u32>> = prefab.entities().iter().map(|e| e.parent()).collect();
    assert_eq!(parents, vec![None, Some(0), Some(1), Some(0)]);
    assert_eq!(
        prefab.root().component("name"),
        Some(&ComponentValue::Text("turret \"root\"".to_owned()))
    );
    assert_eq!(
        prefab.entity(1).unwrap().component("visible"),
        Some(&ComponentValue::Bool(false))
    );
    assert!(prefab.entity(3).unwrap().component("tag").is_none());
    assert!(prefab.entity(99).is_none());
    for local in 0..4u32 {
        let expected = fx
            .source
            .entity(fx.original_ids[local as usize])
            .unwrap()
            .components();
        assert_eq!(prefab.entity(local).unwrap().components(), expected);
    }

    // Capture failures.
    let mut scene = Scene::new();
    let id = scene.spawn();
    assert_eq!(
        Prefab::capture(&scene, EntityId(999), "x"),
        Err(SceneError::EntityNotFound(EntityId(999)))
    );
    let long_name = "x".repeat(65);
    for bad_name in ["", long_name.as_str(), "bad\nname", "bad\tname"] {
        assert!(matches!(
            Prefab::capture(&scene, id, bad_name),
            Err(SceneError::InvalidPrefabName(_))
        ));
    }
    assert_eq!(scene.len(), 1);
    assert_eq!(scene.queued_event_count(), 1);
    // A non-root capture drops the external parent.
    let child_prefab = Prefab::capture(&fx.source, fx.original_ids[1], "sub").unwrap();
    assert_eq!(child_prefab.len(), 2);
    assert_eq!(child_prefab.root().parent(), None);
    assert_eq!(child_prefab.entities()[1].parent(), Some(0));
}

#[test]
fn prefab_text_roundtrip_is_byte_identical_and_strict() {
    let fx = fixture();
    let prefab = &fx.prefab;
    let text = prefab.to_text();
    assert_eq!(text, prefab.to_text());
    assert_eq!(text, prefab.try_to_text().unwrap());
    assert!(text.starts_with("trit-prefab 1\nname \"Turret \\\"Mk II\\\" ✓\"\nentity 0\n"));
    assert_eq!(text.matches("entity ").count(), 4);
    let restored = Prefab::from_text(&text).unwrap();
    assert_eq!(restored, *prefab);
    assert_eq!(restored.to_text(), text);
    // Instantiation from the parsed prefab behaves identically.
    let mut scene_a = Scene::new();
    let mut scene_b = Scene::new();
    scene_a.drain_events().for_each(drop);
    scene_b.drain_events().for_each(drop);
    let a = prefab.instantiate(&mut scene_a).unwrap();
    let b = restored.instantiate(&mut scene_b).unwrap();
    for local in 0..4u32 {
        assert_eq!(
            scene_a.world_transform(a.map[&local]).unwrap(),
            scene_b.world_transform(b.map[&local]).unwrap()
        );
        assert_eq!(
            scene_a.entity(a.map[&local]).unwrap().components(),
            scene_b.entity(b.map[&local]).unwrap().components()
        );
    }

    // Minimal prefab, with or without final newline.
    let minimal = "trit-prefab 1\nname \"x\"\nentity 0\nparent none\nend\n";
    let parsed = Prefab::from_text(minimal).unwrap();
    assert_eq!(parsed.to_text(), minimal);
    assert_eq!(parsed.len(), 1);
    assert_eq!(
        Prefab::from_text(minimal.trim_end_matches('\n'))
            .unwrap()
            .to_text(),
        minimal
    );
    // Non-canonical but valid escapes canonicalize.
    let escaped = "trit-prefab 1\nname \"\\u{41}\\u{1F600}\"\nentity 0\nparent none\ncomponent a text:\"\\u{42}\"\nend\n";
    let parsed = Prefab::from_text(escaped).unwrap();
    assert_eq!(parsed.name(), "A😀");
    assert_eq!(
        parsed.to_text(),
        "trit-prefab 1\nname \"A😀\"\nentity 0\nparent none\ncomponent a text:\"B\"\nend\n"
    );
    // Escaped control characters decode to a control-containing name, which
    // prefab name validation then rejects.
    assert_bad_prefab("trit-prefab 1\nname \"A\\n\"\nentity 0\nparent none\nend\n");
}

fn assert_bad_prefab(text: &str) {
    assert!(
        Prefab::from_text(text).is_err(),
        "expected prefab parse failure for {text:?}"
    );
}

#[test]
fn bad_prefab_text_is_rejected() {
    let ok = "trit-prefab 1\nname \"x\"\nentity 0\nparent none\nend\n";
    assert!(Prefab::from_text(ok).is_ok());
    assert_bad_prefab("");
    assert_bad_prefab("trit-scene 1\nname \"x\"\nentity 0\nparent none\nend\n");
    assert_bad_prefab("trit-prefab 2\nname \"x\"\nentity 0\nparent none\nend\n");
    assert_bad_prefab("trit-prefab 1\n");
    assert_bad_prefab("trit-prefab 1\nname x\nentity 0\nparent none\nend\n");
    assert_bad_prefab("trit-prefab 1\nname \"\"\nentity 0\nparent none\nend\n");
    assert_bad_prefab(&format!(
        "trit-prefab 1\nname \"{}\"\nentity 0\nparent none\nend\n",
        "n".repeat(65)
    ));
    assert_bad_prefab("trit-prefab 1\nname \"bad\\q\"\nentity 0\nparent none\nend\n");
    assert_bad_prefab("trit-prefab 1\nname \"x\"\n");
    // No entities.
    assert_bad_prefab("trit-prefab 1\nname \"x\"\n");
    // Entity order / local ids.
    assert_bad_prefab("trit-prefab 1\nname \"x\"\nentity 1\nparent none\nend\n");
    assert_bad_prefab("trit-prefab 1\nname \"x\"\nentity 00\nparent none\nend\n");
    assert_bad_prefab(
        "trit-prefab 1\nname \"x\"\nentity 0\nparent none\nend\nentity 2\nparent 0\nend\n",
    );
    assert_bad_prefab(
        "trit-prefab 1\nname \"x\"\nentity 0\nparent none\nend\nentity 0\nparent none\nend\n",
    );
    assert_bad_prefab("trit-prefab 1\nname \"x\"\nentity 0\nparent 1\nend\n");
    // Parent rules.
    assert_bad_prefab(
        "trit-prefab 1\nname \"x\"\nentity 0\nparent none\nend\nentity 1\nparent none\nend\n",
    );
    assert_bad_prefab(
        "trit-prefab 1\nname \"x\"\nentity 0\nparent none\nend\nentity 1\nparent 1\nend\n",
    );
    assert_bad_prefab("trit-prefab 1\nname \"x\"\nentity 0\nparent none\nend\nentity 1\nparent 2\nend\nentity 2\nparent 0\nend\n");
    assert_bad_prefab(
        "trit-prefab 1\nname \"x\"\nentity 0\nparent none\nend\nentity 1\nparent -1\nend\n",
    );
    assert_bad_prefab(
        "trit-prefab 1\nname \"x\"\nentity 0\nparent none\nend\nentity 1\nparent 01\nend\n",
    );
    // Structure and unknown fields.
    assert_bad_prefab("trit-prefab 1\nname \"x\"\nentity 0\nparent none\nchildren\nend\n");
    assert_bad_prefab("trit-prefab 1\nname \"x\"\nentity 0\nparent none\nfoo bar\nend\n");
    assert_bad_prefab("trit-prefab 1\nname \"x\"\nentity 0\nparent none\n");
    assert_bad_prefab("trit-prefab 1\nname \"x\"\nentity 0\nparent none\nend\ntrailing\n");
    assert_bad_prefab("trit-prefab 1\nname \"x\"\nentity 0\nparent none\nend\n\n");
    assert_bad_prefab("trit-prefab 1\r\nname \"x\"\r\nentity 0\r\nparent none\r\nend\r\n");
    // Components: duplicates, invalid names, invalid values, bad escapes, non-finite.
    for line in [
        "component a",
        "component  int:1",
        "component Upper int:1",
        "component a nope",
        "component a int:01",
        "component a int:+1",
        "component a int:9223372036854775808",
        "component a float:NaN",
        "component a float:inf",
        "component a float:-inf",
        "component a float:1e999",
        "component a text:\"unterminated",
        "component a text:\"\\x\"",
        "component a text:\"\\u{D800}\"",
        "component a text:\"\\u{110000}\"",
        "component a list[int:1,]",
        "component a map{\"k\":int:1,\"k\":int:2}",
        "component a null extra",
    ] {
        let text = format!("trit-prefab 1\nname \"x\"\nentity 0\nparent none\n{line}\nend\n");
        assert_bad_prefab(&text);
    }
    let dup = "trit-prefab 1\nname \"x\"\nentity 0\nparent none\ncomponent a int:1\ncomponent a int:2\nend\n";
    assert_bad_prefab(dup);

    // Depth limit: 65 entities (64 edges) pass, 66 entities fail.
    let chain = |nodes: usize| {
        let mut text = String::from("trit-prefab 1\nname \"chain\"\n");
        for index in 0..nodes {
            let parent = if index == 0 {
                "none".to_owned()
            } else {
                (index - 1).to_string()
            };
            text.push_str(&format!("entity {index}\nparent {parent}\nend\n"));
        }
        text
    };
    let ok_chain = chain(MAX_HIERARCHY_DEPTH + 1);
    let parsed = Prefab::from_text(&ok_chain).unwrap();
    assert_eq!(parsed.len(), MAX_HIERARCHY_DEPTH + 1);
    assert_eq!(parsed.to_text(), ok_chain);
    assert_bad_prefab(&chain(MAX_HIERARCHY_DEPTH + 2));

    // Oversized text is rejected before parsing.
    let huge = "x".repeat(MAX_TEXT_BYTES + 1);
    assert!(matches!(
        Prefab::from_text(&huge),
        Err(SceneError::TextTooLarge { .. })
    ));
}

fn expected_events(
    prefab: &Prefab,
    instance: &PrefabInstance,
    scene: &Scene,
    root_external_parent: Option<EntityId>,
) -> Vec<SceneEvent> {
    let mut expected = Vec::new();
    for local in 0..prefab.len() as u32 {
        let entity = instance.map[&local];
        expected.push(SceneEvent::Spawned { entity });
        for name in prefab.entity(local).unwrap().components().keys() {
            expected.push(SceneEvent::ComponentSet {
                entity,
                component: name.clone(),
            });
        }
        let parent = if local == 0 {
            root_external_parent
        } else {
            Some(instance.map[&prefab.entity(local).unwrap().parent().unwrap()])
        };
        if let Some(parent) = parent {
            assert!(scene.contains(parent));
            expected.push(SceneEvent::Reparented {
                entity,
                old_parent: None,
                new_parent: Some(parent),
            });
        }
    }
    expected
}

#[test]
fn instantiate_allocates_fresh_ids_attaches_events_and_preserves_world_transforms() {
    let fx = fixture();
    let prefab = &fx.prefab;
    let original_world: Vec<_> = fx
        .original_ids
        .iter()
        .map(|id| fx.source.world_transform(*id).unwrap())
        .collect();

    let mut target = Scene::new();
    let anchor = target.spawn_named("anchor").unwrap();
    let existing = target.spawn_named("existing").unwrap();
    target.set_parent(existing, Some(anchor)).unwrap();
    target.drain_events().for_each(drop);
    let next_before = target.next_id();

    let first = prefab
        .instantiate_at(&mut target, Some(anchor), None)
        .unwrap();
    assert_eq!(first.len(), 4);
    assert!(!first.is_empty());
    assert_eq!(first.root, first.map[&0]);
    assert_eq!(first.entity(0), Some(first.root));
    assert_eq!(first.entity(99), None);
    assert_eq!(
        first.map.keys().copied().collect::<Vec<_>>(),
        vec![0, 1, 2, 3]
    );
    let first_ids: Vec<EntityId> = (0..4).map(|local| first.map[&local]).collect();
    assert_eq!(
        first_ids,
        (next_before..next_before + 4)
            .map(EntityId)
            .collect::<Vec<_>>()
    );
    assert_eq!(target.parent(first.root), Some(anchor));
    assert_eq!(target.children(anchor), &[existing, first.root]);
    assert_eq!(target.children(first.map[&1]), &[first.map[&2]]);
    assert_eq!(target.children(first.map[&3]), &[] as &[EntityId]);
    for (local, original_world) in original_world.iter().enumerate() {
        let new_id = first.map[&(local as u32)];
        assert_eq!(&target.world_transform(new_id).unwrap(), original_world);
        assert_eq!(
            target.entity(new_id).unwrap().components(),
            prefab.entity(local as u32).unwrap().components()
        );
    }
    let expected = expected_events(prefab, &first, &target, Some(anchor));
    let actual: Vec<_> = target.drain_events().collect();
    assert_eq!(actual, expected);
    assert_eq!(target.next_id(), next_before + 4);

    // Second instance at scene root: fresh ids, no sharing, same relative transforms.
    let second = prefab.instantiate(&mut target).unwrap();
    assert_eq!(second.root, second.map[&0]);
    assert_eq!(target.parent(second.root), None);
    assert!(target.roots().contains(&second.root));
    let mut all_ids = first.map.values().copied().collect::<Vec<_>>();
    all_ids.extend(second.map.values().copied());
    all_ids.extend([anchor, existing]);
    let unique: std::collections::HashSet<_> = all_ids.iter().copied().collect();
    assert_eq!(
        unique.len(),
        all_ids.len(),
        "every instance gets disjoint ids"
    );
    assert!(second.root.get() > first.map.values().max().unwrap().get());
    for local in 0..4u32 {
        assert_eq!(
            target.world_transform(second.map[&local]).unwrap(),
            original_world[local as usize]
        );
    }
    let expected_second = expected_events(prefab, &second, &target, None);
    assert_eq!(target.drain_events().collect::<Vec<_>>(), expected_second);

    // Mutating the first instance does not affect the second instance or prefab.
    target
        .set_component(first.map[&0], "tag", ComponentValue::Int(123))
        .unwrap();
    target.remove_component(first.map[&1], "visible").unwrap();
    target
        .set_transform(first.map[&2], Transform::from_translation([999, 0, 0]))
        .unwrap();
    assert_eq!(
        target.get_component(second.map[&0], "tag").unwrap(),
        prefab.root().component("tag")
    );
    assert!(!target.visible(second.map[&1]).unwrap());
    assert_eq!(
        target.world_transform(second.map[&2]).unwrap(),
        original_world[2]
    );
    for local in 0..4u32 {
        assert_eq!(
            target.entity(second.map[&local]).unwrap().components(),
            prefab.entity(local).unwrap().components()
        );
    }
    // A third instance still sees the untouched template.
    let third = prefab.instantiate(&mut target).unwrap();
    assert_ne!(third.root, first.root);
    assert_ne!(third.root, second.root);
    assert_eq!(
        target.get_component(third.map[&0], "tag").unwrap(),
        prefab.root().component("tag")
    );
    assert_eq!(
        target.world_transform(third.map[&2]).unwrap(),
        original_world[2]
    );
}

#[test]
fn instantiate_at_overrides_root_transform() {
    let fx = fixture();
    let prefab = &fx.prefab;
    let mut scene = Scene::new();
    let anchor = scene.spawn();
    scene
        .set_transform(anchor, Transform::from_translation([1000, 0, 0]))
        .unwrap();
    scene.drain_events().for_each(drop);

    let override_t = Transform::from_translation([100, 200, 300]).with_scale_q16([
        2 * Q16_ONE,
        2 * Q16_ONE,
        2 * Q16_ONE,
    ]);
    let instance = prefab
        .instantiate_at(&mut scene, Some(anchor), Some(override_t))
        .unwrap();
    assert_eq!(scene.transform(instance.root).unwrap(), override_t);
    // Root world = anchor (translation 1000) then override translation 100 => 1100.
    let root_world = scene.world_transform(instance.root).unwrap();
    assert_eq!(root_world.translation, [1100, 200, 300]);
    // Child local translation [1,2,3] scaled by 2 and offset by root override world.
    let child_world = scene.world_transform(instance.map[&1]).unwrap();
    assert_eq!(child_world.translation, [1102, 204, 306]);
    // Root override replaced the template's transform component and emitted ComponentSet.
    let events: Vec<_> = scene.drain_events().collect();
    assert!(events.contains(&SceneEvent::ComponentSet {
        entity: instance.root,
        component: "transform".to_owned(),
    }));
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, SceneEvent::Spawned { .. }))
            .count(),
        4
    );
    assert_eq!(
        events[0],
        SceneEvent::Spawned {
            entity: instance.root
        }
    );

    // Override works when the prefab root has no transform component at all.
    let mut plain_scene = Scene::new();
    let plain = plain_scene.spawn();
    let plain_prefab = Prefab::capture(&plain_scene, plain, "plain").unwrap();
    plain_scene.drain_events().for_each(drop);
    let mut target = Scene::new();
    let override_only = Transform::from_translation([5, 6, 7]);
    let inst = plain_prefab
        .instantiate_at(&mut target, None, Some(override_only))
        .unwrap();
    assert_eq!(target.transform(inst.root).unwrap(), override_only);
    assert!(matches!(
        target.get_component(inst.root, "transform").unwrap(),
        Some(ComponentValue::Map(_))
    ));
    let evs: Vec<_> = target.drain_events().collect();
    assert_eq!(
        evs,
        vec![
            SceneEvent::Spawned { entity: inst.root },
            SceneEvent::ComponentSet {
                entity: inst.root,
                component: "transform".to_owned()
            }
        ]
    );
}

#[test]
fn instantiate_failures_are_atomic_and_consume_nothing() {
    let fx = fixture();
    let prefab = &fx.prefab;

    // Missing parent.
    let mut scene = Scene::new();
    let keep = scene.spawn_named("keep").unwrap();
    scene.drain_events().for_each(drop);
    let before = scene.to_text();
    assert_eq!(
        prefab.instantiate_at(&mut scene, Some(EntityId(999)), None),
        Err(SceneError::EntityNotFound(EntityId(999)))
    );
    assert_eq!(scene.to_text(), before);
    assert_eq!(scene.next_id(), 2);
    assert!(scene.drain_events().next().is_none());

    // Invalid override transform.
    let before = scene.to_text();
    let bad_override = Transform::identity().with_scale_q16([0, Q16_ONE, Q16_ONE]);
    assert!(matches!(
        prefab.instantiate_at(&mut scene, Some(keep), Some(bad_override)),
        Err(SceneError::InvalidTransform(_))
    ));
    assert_eq!(scene.to_text(), before);
    assert_eq!(scene.next_id(), 2);
    assert!(scene.drain_events().next().is_none());

    // Entity capacity.
    let mut small = Scene::with_limits(SceneLimits {
        max_entities: 3,
        ..SceneLimits::default()
    });
    let root = small.spawn();
    let small_child = small.spawn();
    small.set_parent(small_child, Some(root)).unwrap();
    small.drain_events().for_each(drop);
    let before = small.to_text();
    assert!(matches!(
        prefab.instantiate_at(&mut small, Some(root), None),
        Err(SceneError::LimitExceeded {
            what: "entities",
            limit: 3
        })
    ));
    assert_eq!(small.to_text(), before);
    assert_eq!(small.next_id(), 3);
    assert_eq!(small.children(root), &[EntityId(2)]);
    assert!(small.drain_events().next().is_none());

    // Hierarchy depth under an existing parent.
    let mut shallow = Scene::with_limits(SceneLimits {
        max_hierarchy_depth: 2,
        ..SceneLimits::default()
    });
    let root = shallow.spawn();
    let mid = shallow.spawn();
    shallow.set_parent(mid, Some(root)).unwrap();
    shallow.drain_events().for_each(drop);
    let before = shallow.to_text();
    // Prefab height is 2 edges; attaching under mid (depth 1) needs depth 4.
    assert_eq!(
        prefab.instantiate_at(&mut shallow, Some(mid), None),
        Err(SceneError::HierarchyDepthExceeded { limit: 2 })
    );
    assert_eq!(shallow.to_text(), before);
    assert_eq!(shallow.next_id(), 3);
    assert!(shallow.drain_events().next().is_none());
    // At the scene root the prefab height 2 fits exactly.
    let rooted = prefab.instantiate(&mut shallow).unwrap();
    assert_eq!(shallow.next_id(), 7);
    assert_eq!(shallow.parent(rooted.root), None);

    // Target component limit lower than the prefab root's component count.
    let mut narrow = Scene::with_limits(SceneLimits {
        max_components_per_entity: 1,
        ..SceneLimits::default()
    });
    let keep = narrow.spawn_named("keep").unwrap();
    narrow.drain_events().for_each(drop);
    let before = narrow.to_text();
    assert!(matches!(
        prefab.instantiate_at(&mut narrow, Some(keep), None),
        Err(SceneError::LimitExceeded {
            what: "components",
            limit: 1
        })
    ));
    assert_eq!(narrow.to_text(), before);
    assert_eq!(narrow.next_id(), 2);
    assert!(narrow.drain_events().next().is_none());

    // A single-entity prefab exceeds a zero-component budget too.
    let mut zero = Scene::with_limits(SceneLimits {
        max_components_per_entity: 0,
        ..SceneLimits::default()
    });
    assert!(matches!(
        prefab.instantiate(&mut zero),
        Err(SceneError::LimitExceeded {
            what: "components",
            limit: 0
        })
    ));
    assert!(zero.is_empty());
    assert_eq!(zero.next_id(), 1);
}

#[test]
fn prefab_events_default_capacity_and_overflow_drop_oldest() {
    let fx = fixture();
    let mut scene = Scene::with_event_capacity(5);
    let inst = fx.prefab.instantiate(&mut scene).unwrap();
    // 17 events are emitted in total; only the newest five survive.
    assert_eq!(scene.queued_event_count(), 5);
    assert_eq!(scene.dropped_events(), 12);
    let queued = scene.events();
    assert_eq!(
        queued[0],
        SceneEvent::ComponentSet {
            entity: inst.map[&2],
            component: "transform".to_owned()
        }
    );
    assert_eq!(
        queued[1],
        SceneEvent::Reparented {
            entity: inst.map[&2],
            old_parent: None,
            new_parent: Some(inst.map[&1])
        }
    );
    assert_eq!(
        queued[2],
        SceneEvent::Spawned {
            entity: inst.map[&3]
        }
    );
    assert_eq!(
        queued[4],
        SceneEvent::Reparented {
            entity: inst.map[&3],
            old_parent: None,
            new_parent: Some(inst.root)
        }
    );
    assert!(scene.drain_events().next().is_some());
    assert_eq!(scene.queued_event_count(), 0);
    assert_eq!(scene.dropped_events(), 12);
}
