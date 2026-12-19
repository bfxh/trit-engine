use std::collections::BTreeMap;
use trit_scene::{
    ComponentValue, EntityId, Scene, SceneIndex, SceneLimits, Transform, COMPONENT_NAME,
    COMPONENT_TRANSFORM, COMPONENT_VISIBLE,
};

fn text(value: &str) -> ComponentValue {
    ComponentValue::Text(value.to_owned())
}

/// Builds a scene with:
///
/// - roots: 1 "hero", 2 "crate"
/// - 1 -> 3 "hero", 4 (unnamed); 3 -> 5 "blade"
/// - 2 -> 6 "crate"; 4 -> 7 (named "blade"), with 6 spawned then despawned (id 6 dead)
/// - root 8 (unnamed)
///
/// Component layout:
/// - 1: name, visible, hp, tag
/// - 2: name, solid
/// - 3: name, hp, tag
/// - 4: hp
/// - 5: name, hp, blade, tag
/// - 7: name, tag
/// - 8: visible
fn fixture() -> (Scene, Vec<EntityId>) {
    let mut scene = Scene::new();
    let hero = scene.spawn_named("hero").unwrap();
    let crate_root = scene.spawn_named("crate").unwrap();
    let hero_child = scene.spawn_named("hero").unwrap();
    let unnamed = scene.spawn();
    let blade = scene.spawn_named("blade").unwrap();
    let dead = scene.spawn_named("dead").unwrap();
    let inner_blade = scene.spawn_named("blade").unwrap();
    let bare = scene.spawn();

    scene.set_parent(hero_child, Some(hero)).unwrap();
    scene.set_parent(unnamed, Some(hero)).unwrap();
    scene.set_parent(blade, Some(hero_child)).unwrap();
    scene.set_parent(dead, Some(crate_root)).unwrap();
    scene.set_parent(inner_blade, Some(unnamed)).unwrap();
    assert!(scene.despawn(dead)); // ids now 1,2,3,4,5,7,8; next_id 9

    // Insert children in non-id order to check order preservation.
    scene.set_parent(blade, Some(hero_child)).unwrap(); // no-op
    scene.set_parent(unnamed, Some(hero)).unwrap(); // no-op
                                                    // hero children: [hero_child(3), unnamed(4)]; hero_child children: [blade(5)].

    scene.set_visible(hero, true).unwrap();
    scene
        .set_component(hero, "hp", ComponentValue::Int(10))
        .unwrap();
    scene.set_component(hero, "tag", text("alpha")).unwrap();
    scene
        .set_transform(hero_child, Transform::from_translation([1, 0, 0]))
        .unwrap();
    scene
        .set_component(hero_child, "hp", ComponentValue::Int(5))
        .unwrap();
    scene
        .set_component(hero_child, "tag", text("beta"))
        .unwrap();
    scene
        .set_component(unnamed, "hp", ComponentValue::Int(1))
        .unwrap();
    scene
        .set_component(blade, "hp", ComponentValue::Int(2))
        .unwrap();
    scene.set_component(blade, "tag", text("alpha")).unwrap();
    scene
        .set_component(blade, "blade", ComponentValue::Bool(true))
        .unwrap();
    scene
        .set_component(crate_root, "solid", ComponentValue::Bool(true))
        .unwrap();
    scene
        .set_component(inner_blade, "tag", text("alpha"))
        .unwrap();
    scene.set_visible(bare, false).unwrap();
    scene.drain_events().for_each(drop);
    (
        scene,
        vec![
            hero,
            crate_root,
            hero_child,
            unnamed,
            blade,
            inner_blade,
            bare,
        ],
    )
}

#[test]
fn index_matches_linear_scans_for_components_names_hierarchy_and_counts() {
    let (scene, _ids) = fixture();
    let index = SceneIndex::build(&scene);
    assert_eq!(index, SceneIndex::from_scene(&scene));
    assert_eq!(index.len(), scene.len());
    assert_eq!(index.len(), 7);
    assert!(!index.is_empty());
    assert_eq!(index.entities(), scene.entities().as_slice());
    for id in scene.entities() {
        assert!(index.contains(id));
    }
    assert!(!index.contains(EntityId(6)));
    assert!(!index.contains(EntityId(999)));

    // Per-component lookups agree with the scene's own linear scan.
    for name in [
        "name",
        "visible",
        "transform",
        "hp",
        "tag",
        "blade",
        "solid",
        "missing",
    ] {
        let expected = scene.entities_with_component(name).unwrap();
        assert_eq!(index.entities_with_component(name), expected.as_slice());
        assert_eq!(
            index.entities_with_component(name).is_empty(),
            expected.is_empty()
        );
    }
    // Lists are strictly ascending (and therefore deterministic).
    assert!(index
        .entities_with_component("name")
        .windows(2)
        .all(|pair| pair[0] < pair[1]));
    assert!(index
        .entities_with_component("tag")
        .windows(2)
        .all(|pair| pair[0] < pair[1]));

    // roots / parent / children mirror the scene.
    assert_eq!(index.roots(), scene.roots().as_slice());
    assert_eq!(index.roots(), &[EntityId(1), EntityId(2), EntityId(8)]);
    for id in scene.entities() {
        assert_eq!(index.parent(id), scene.parent(id));
        assert_eq!(index.children(id), scene.children(id));
    }
    assert_eq!(index.children(EntityId(1)), &[EntityId(3), EntityId(4)]);
    assert_eq!(index.children(EntityId(2)), &[] as &[EntityId]);
    assert_eq!(index.children(EntityId(5)), &[] as &[EntityId]);
    assert_eq!(index.children(EntityId(999)), &[] as &[EntityId]);
    assert_eq!(index.parent(EntityId(6)), None);
    assert_eq!(index.parent(EntityId(3)), Some(EntityId(1)));
    assert_eq!(index.parent(EntityId(5)), Some(EntityId(3)));
    assert_eq!(index.parent(EntityId(8)), None);

    // Named lookups: names are matched by text; multiple entities may share one.
    assert_eq!(index.entities_named("hero"), &[EntityId(1), EntityId(3)]);
    assert_eq!(index.entities_named("blade"), &[EntityId(5), EntityId(7)]);
    assert_eq!(index.entities_named("crate"), &[EntityId(2)]);
    assert_eq!(index.entities_named("missing"), &[] as &[EntityId]);
    assert_eq!(index.entities_named("HERO"), &[] as &[EntityId]);
    for name in ["hero", "blade", "crate", "dead", "missing"] {
        let expected: Vec<EntityId> = scene
            .iter_entities()
            .filter(|entity| entity.name() == Some(name))
            .map(|entity| entity.id())
            .collect();
        assert_eq!(index.entities_named(name), expected.as_slice());
    }

    // has_component agrees with the entity's component map.
    for id in scene.entities() {
        for name in ["hp", "tag", "blade", "solid", "missing", "Bad Name"] {
            let expected = scene
                .entity(id)
                .is_some_and(|entity| entity.has_component(name));
            assert_eq!(index.has_component(id, name), expected);
        }
    }
    assert!(index.has_component(EntityId(1), "hp"));
    assert!(!index.has_component(EntityId(2), "hp"));
    assert!(!index.has_component(EntityId(6), "name"));
    assert!(!index.has_component(EntityId(999), "hp"));

    // component_counts lists every component name in order with exact counts.
    let counts = index.component_counts();
    let names: Vec<&str> = counts.keys().map(String::as_str).collect();
    let mut sorted = names.clone();
    sorted.sort_unstable();
    assert_eq!(names, sorted);
    assert_eq!(counts.get("name"), Some(&5));
    assert_eq!(counts.get("hp"), Some(&4));
    assert_eq!(counts.get("tag"), Some(&4));
    assert_eq!(counts.get("visible"), Some(&2));
    assert_eq!(counts.get("transform"), Some(&1));
    assert_eq!(counts.get("blade"), Some(&1));
    assert_eq!(counts.get("solid"), Some(&1));
    assert_eq!(counts.get("missing"), None);
    let expected_counts: BTreeMap<String, usize> = {
        let mut map = BTreeMap::new();
        for entity in scene.iter_entities() {
            for name in entity.components().keys() {
                *map.entry(name.clone()).or_insert(0) += 1;
            }
        }
        map
    };
    assert_eq!(counts, &expected_counts);
    // Counts are consistent with the per-component lists.
    for (name, count) in counts {
        assert_eq!(*count, index.entities_with_component(name).len());
    }
    // A scene without a `transform` component still indexes zero transforms.
    assert_eq!(index.entities_with_component("transform"), &[EntityId(3)]);
    assert!(scene
        .entity(EntityId(3))
        .unwrap()
        .has_component(COMPONENT_TRANSFORM));
    assert!(scene
        .entity(EntityId(1))
        .unwrap()
        .has_component(COMPONENT_NAME));
    assert!(scene
        .entity(EntityId(1))
        .unwrap()
        .has_component(COMPONENT_VISIBLE));
}

#[test]
fn index_multi_component_queries_match_linear_filters() {
    let (scene, _ids) = fixture();
    let index = SceneIndex::build(&scene);

    let linear_all = |names: &[&str]| -> Vec<EntityId> {
        scene
            .iter_entities()
            .filter(|entity| names.iter().all(|name| entity.has_component(name)))
            .map(|entity| entity.id())
            .collect()
    };
    let linear_any = |names: &[&str]| -> Vec<EntityId> {
        scene
            .iter_entities()
            .filter(|entity| names.iter().any(|name| entity.has_component(name)))
            .map(|entity| entity.id())
            .collect()
    };

    let all_cases: Vec<Vec<&str>> = vec![
        vec![],
        vec!["hp"],
        vec!["name", "hp"],
        vec!["hp", "tag"],
        vec!["name", "hp", "tag"],
        vec!["name", "hp", "tag", "blade"],
        vec!["hp", "solid"],
        vec!["hp", "missing"],
        vec!["missing"],
        vec!["hp", "hp"],
        vec!["name", "name", "tag"],
    ];
    for names in &all_cases {
        let result = index.entities_with_all(names);
        assert_eq!(result, linear_all(names), "all({names:?})");
        if names.is_empty() {
            assert_eq!(result, scene.entities());
        }
        assert!(result.windows(2).all(|pair| pair[0] < pair[1]));
    }
    assert_eq!(index.entities_with_all(&[]), scene.entities());
    assert_eq!(
        index.entities_with_all(&["tag", "hp"]),
        vec![EntityId(1), EntityId(3), EntityId(5)]
    );
    assert_eq!(
        index.entities_with_all(&["name", "hp", "tag", "blade"]),
        vec![EntityId(5)]
    );
    assert!(index.entities_with_all(&["hp", "missing"]).is_empty());

    let any_cases: Vec<Vec<&str>> = vec![
        vec![],
        vec!["hp"],
        vec!["blade", "solid"],
        vec!["solid", "blade"],
        vec!["tag", "visible"],
        vec!["name", "hp"],
        vec!["missing"],
        vec!["missing", "solid"],
        vec!["hp", "hp"],
        vec!["blade", "tag", "solid"],
    ];
    for names in &any_cases {
        let result = index.entities_with_any(names);
        assert_eq!(result, linear_any(names), "any({names:?})");
        if names.is_empty() {
            assert!(result.is_empty());
        }
        assert!(result.windows(2).all(|pair| pair[0] < pair[1]));
    }
    assert_eq!(
        index.entities_with_any(&["blade", "solid"]),
        vec![EntityId(2), EntityId(5)]
    );
    assert_eq!(
        index.entities_with_any(&["solid", "blade"]),
        vec![EntityId(2), EntityId(5)]
    );
    assert_eq!(
        index.entities_with_any(&["tag", "visible"]),
        vec![
            EntityId(1),
            EntityId(3),
            EntityId(5),
            EntityId(7),
            EntityId(8)
        ]
    );
    // "all" is the intersection of "any" results for the same names.
    let pair = ["hp", "tag"];
    let intersection: Vec<EntityId> = index
        .entities_with_any(&[pair[0]])
        .into_iter()
        .filter(|id| index.entities_with_any(&[pair[1]]).contains(id))
        .collect();
    assert_eq!(index.entities_with_all(&pair), intersection);
}

#[test]
fn index_is_an_immutable_snapshot_after_later_scene_mutations() {
    let (mut scene, ids) = fixture();
    let index = SceneIndex::build(&scene);
    let snapshot_entities = index.entities().to_vec();
    let snapshot_hp = index.entities_with_component("hp").to_vec();
    let snapshot_names = index.entities_with_component("name").to_vec();
    let snapshot_named = index.entities_named("hero").to_vec();
    let snapshot_roots = index.roots().to_vec();
    let snapshot_children = index.children(ids[0]).to_vec();
    let snapshot_counts = index.component_counts().clone();
    let snapshot_index = index.clone();

    // Mutate the scene heavily: spawn, rename, add/remove components,
    // reparent, despawn.
    let fresh = scene.spawn_named("hero").unwrap();
    scene.set_name(ids[0], "renamed").unwrap();
    scene
        .set_component(ids[0], "hp", ComponentValue::Int(999))
        .unwrap();
    scene.remove_component(ids[4], "hp").unwrap();
    scene.set_parent(ids[6], Some(ids[1])).unwrap();
    scene.set_component(ids[1], "tag", text("new")).unwrap();
    assert!(scene.despawn(ids[2])); // removes hero_child(3) and blade(5)

    // Old index is completely unchanged.
    assert_eq!(index, snapshot_index);
    assert_eq!(index.entities(), snapshot_entities.as_slice());
    assert_eq!(index.entities_with_component("hp"), snapshot_hp.as_slice());
    assert_eq!(
        index.entities_with_component("name"),
        snapshot_names.as_slice()
    );
    assert_eq!(index.entities_named("hero"), snapshot_named.as_slice());
    assert_eq!(index.entities_named("renamed"), &[] as &[EntityId]);
    assert_eq!(index.roots(), snapshot_roots.as_slice());
    assert_eq!(index.children(ids[0]), snapshot_children.as_slice());
    assert_eq!(index.children(ids[2]).len(), 1);
    assert_eq!(index.component_counts(), &snapshot_counts);
    assert_eq!(index.parent(ids[2]), Some(ids[0]));
    assert!(!index.contains(fresh));
    assert!(index.has_component(ids[4], "hp"));

    // A rebuilt index reflects the new state.
    let rebuilt = SceneIndex::build(&scene);
    assert_ne!(rebuilt, index);
    assert!(rebuilt.contains(fresh));
    assert!(!rebuilt.contains(ids[2]));
    assert!(!rebuilt.contains(ids[4]));
    assert_eq!(rebuilt.entities_named("renamed"), &[ids[0]]);
    assert_eq!(rebuilt.entities_named("hero"), &[fresh]);
    assert_eq!(rebuilt.children(ids[0]), &[ids[3]]);
    assert_eq!(rebuilt.parent(ids[6]), Some(ids[1]));
    assert_eq!(rebuilt.children(ids[1]), &[ids[6]]);
    assert_eq!(rebuilt.entities_with_component("hp"), &[ids[0], ids[3]]);
    assert_eq!(
        rebuilt.entities_with_component("tag"),
        &[ids[0], ids[1], ids[5]]
    );
    assert_eq!(rebuilt.roots(), &[ids[0], ids[1], fresh]);
}

#[test]
fn index_ignores_invalid_component_values_and_non_text_names() {
    let mut scene = Scene::new();
    let bad_visible = scene.spawn_named("weird").unwrap();
    let bad_transform = scene.spawn();
    let bad_name = scene.spawn();
    // Values that typed accessors reject still index by component name.
    scene
        .set_component(bad_visible, "visible", ComponentValue::Int(1))
        .unwrap();
    assert!(scene.visible(bad_visible).is_err());
    scene
        .set_component(bad_transform, "transform", ComponentValue::Int(7))
        .unwrap();
    assert!(scene.transform(bad_transform).is_err());
    scene
        .set_component(bad_name, "name", ComponentValue::Int(42))
        .unwrap();
    // The old "name" of `bad_name` was replaced by an Int, then a fresh
    // textual name component with the same key is impossible; use another.
    scene
        .set_component(bad_name, "data", ComponentValue::Map(BTreeMap::new()))
        .unwrap();
    // A malformed transform on another entity does not stop indexing either.

    let index = SceneIndex::build(&scene);
    assert_eq!(index.len(), 3);
    assert_eq!(
        index.entities_with_component("visible"),
        &[bad_visible] as &[EntityId]
    );
    assert_eq!(
        index.entities_with_component("transform"),
        &[bad_transform] as &[EntityId]
    );
    // "name" is indexed by component name even when its value is not Text.
    assert_eq!(
        index.entities_with_component("name"),
        &[bad_visible, bad_name] as &[EntityId]
    );
    // Non-text "name" is not indexed for named lookups.
    assert_eq!(index.entities_named("weird"), &[bad_visible] as &[EntityId]);
    assert!(index.entities_named("42").is_empty());
    assert_eq!(
        index.entities_with_component("data"),
        &[bad_name] as &[EntityId]
    );
    assert_eq!(index.roots(), scene.entities().as_slice());
}

#[test]
fn index_handles_empty_and_large_scenes_with_deterministic_order() {
    // Empty scene and Default agree.
    let empty_scene = Scene::new();
    let empty_index = SceneIndex::build(&empty_scene);
    assert_eq!(empty_index, SceneIndex::default());
    assert_eq!(empty_index, SceneIndex::from_scene(&empty_scene));
    assert!(empty_index.is_empty());
    assert_eq!(empty_index.len(), 0);
    assert_eq!(empty_index.entities(), &[] as &[EntityId]);
    assert_eq!(empty_index.roots(), &[] as &[EntityId]);
    assert!(empty_index.entities_with_component("name").is_empty());
    assert!(empty_index.entities_with_all(&["name"]).is_empty());
    assert!(empty_index.entities_with_any(&["name"]).is_empty());
    assert!(empty_index.entities_with_all(&[]).is_empty());
    assert!(empty_index.entities_named("x").is_empty());
    assert_eq!(empty_index.children(EntityId(1)), &[] as &[EntityId]);
    assert_eq!(empty_index.parent(EntityId(1)), None);
    assert!(!empty_index.contains(EntityId(1)));
    assert!(!empty_index.has_component(EntityId(1), "name"));
    assert!(empty_index.component_counts().is_empty());

    // Larger scene (2000 entities) with deterministic, ascending results.
    let mut scene = Scene::new();
    let mut expected_a = Vec::new();
    let mut expected_named = Vec::new();
    let mut parents = Vec::new();
    for index in 0..2000usize {
        let id = scene.spawn();
        if index % 5 == 0 {
            scene
                .set_component(id, "a", ComponentValue::Int(index as i64))
                .unwrap();
        }
        if index % 3 == 0 {
            scene
                .set_component(id, "b", ComponentValue::Bool(true))
                .unwrap();
        }
        if index % 7 == 0 {
            scene.set_name(id, "seven").unwrap();
        }
        if index % 11 == 0 {
            scene.set_component(id, "c", text("x")).unwrap();
        }
        if index > 0 && index % 10 != 0 {
            // Attach to an earlier root-like entity to build shallow trees.
            let parent = EntityId(((index / 10) * 10 + 1) as u64);
            scene.set_parent(id, Some(parent)).unwrap();
            parents.push((id, parent));
        }
        if index % 5 == 0 {
            expected_a.push(id);
        }
        if index % 7 == 0 {
            expected_named.push(id);
        }
    }
    let index = SceneIndex::build(&scene);
    assert_eq!(index.len(), 2000);
    assert_eq!(index.entities_with_component("a"), expected_a.as_slice());
    assert_eq!(index.entities_named("seven"), expected_named.as_slice());
    assert_eq!(index.entities_with_component("a").len(), 400);
    assert_eq!(index.entities_named("seven").len(), 286);
    assert_eq!(index.component_counts().get("a"), Some(&400));
    assert_eq!(index.component_counts().get("b"), Some(&667));
    assert_eq!(index.component_counts().get("c"), Some(&182));
    assert_eq!(index.component_counts().get("name"), Some(&286));
    let all_ab = index.entities_with_all(&["a", "b", "c"]);
    let expected_all_ab: Vec<EntityId> = scene
        .iter_entities()
        .filter(|entity| {
            entity.has_component("a") && entity.has_component("b") && entity.has_component("c")
        })
        .map(|entity| entity.id())
        .collect();
    assert_eq!(all_ab, expected_all_ab);
    assert!(all_ab.windows(2).all(|pair| pair[0] < pair[1]));
    let any = index.entities_with_any(&["a", "name", "c"]);
    let expected_any: Vec<EntityId> = scene
        .iter_entities()
        .filter(|entity| {
            entity.has_component("a") || entity.has_component("name") || entity.has_component("c")
        })
        .map(|entity| entity.id())
        .collect();
    assert_eq!(any, expected_any);
    assert!(any.windows(2).all(|pair| pair[0] < pair[1]));
    for (child, parent) in &parents {
        assert_eq!(index.parent(*child), Some(*parent));
        assert!(index.children(*parent).contains(child));
    }
    let roots = index.roots();
    assert_eq!(roots.len(), 200);
    assert_eq!(roots[0], EntityId(1));
    assert!(roots.contains(&EntityId(11)));
    assert_eq!(roots, scene.roots().as_slice());
    // Indexing does not change the scene.
    assert_eq!(scene.len(), 2000);
    assert_eq!(scene.queued_event_count(), 1024);
}

#[test]
fn index_is_independent_of_component_and_operation_insertion_order() {
    // Two scenes built with different operation orders but identical canonical
    // text produce equal indexes.
    let mut a = Scene::new();
    let root_a = a.spawn_named("root").unwrap();
    let child_a = a.spawn_named("child").unwrap();
    let root_b = a.spawn_named("root").unwrap();
    a.set_parent(child_a, Some(root_a)).unwrap();
    a.set_component(root_a, "alpha", ComponentValue::Int(1))
        .unwrap();
    a.set_component(root_a, "beta", ComponentValue::Int(2))
        .unwrap();
    a.set_component(child_a, "alpha", ComponentValue::Int(3))
        .unwrap();
    a.set_visible(root_b, false).unwrap();
    a.drain_events().for_each(drop);

    let mut b = Scene::new();
    let root_1 = b.spawn();
    let child_1 = b.spawn();
    let root_2 = b.spawn();
    b.set_visible(root_2, false).unwrap();
    b.set_component(child_1, "alpha", ComponentValue::Int(3))
        .unwrap();
    b.set_component(root_1, "beta", ComponentValue::Int(2))
        .unwrap();
    b.set_parent(child_1, Some(root_1)).unwrap();
    b.set_component(root_1, "alpha", ComponentValue::Int(1))
        .unwrap();
    b.set_name(root_1, "root").unwrap();
    b.set_name(child_1, "child").unwrap();
    b.set_name(root_2, "root").unwrap();
    b.drain_events().for_each(drop);
    assert_eq!(a.to_text(), b.to_text());
    assert_eq!(SceneIndex::build(&a), SceneIndex::build(&b));
    assert_eq!(
        SceneIndex::build(&a).entities_with_component("alpha"),
        &[root_a, child_a]
    );
    assert_eq!(
        SceneIndex::build(&a).entities_named("root"),
        &[root_a, root_b]
    );
    assert_eq!(b.entities(), vec![root_1, child_1, root_2]);

    // With custom limits the index still only reflects live state.
    let mut limited = Scene::with_limits(SceneLimits {
        max_entities: 2,
        ..SceneLimits::default()
    });
    let first = limited.spawn_named("x").unwrap();
    let second = limited.spawn_named("x").unwrap();
    assert!(limited.try_spawn().is_err());
    let index = SceneIndex::build(&limited);
    assert_eq!(index.len(), 2);
    assert_eq!(index.entities_named("x"), &[first, second]);
}
