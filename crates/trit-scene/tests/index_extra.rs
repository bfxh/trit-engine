use trit_scene::{ComponentValue, EntityId, Scene, SceneError, SceneIndex, Transform};

fn text(value: &str) -> ComponentValue {
    ComponentValue::Text(value.to_owned())
}

/// Scene used by the extended index tests:
///
/// - 1 "root" (visible true, hp 100), children inserted as `[3, 2]`
/// - 3 "a" (visible false, hp 10, role "minion"), child 5 "ga1" (visible false, tag "leaf")
/// - 2 "b" (hp 5, role "minion"), child 4 "gb1" (tag "leaf")
/// - 6 "root" (tag "leaf", solid true) root
/// - 7 "weird" (visible Int(1), malformed) root
/// - 8 (bare) root, no components
fn fixture() -> Scene {
    let mut scene = Scene::new();
    let root_a = scene.spawn_named("root").unwrap();
    let child_b = scene.spawn_named("b").unwrap();
    let child_a = scene.spawn_named("a").unwrap();
    let grand_b = scene.spawn_named("gb1").unwrap();
    let grand_a = scene.spawn_named("ga1").unwrap();
    let root_b = scene.spawn_named("root").unwrap();
    let weird = scene.spawn_named("weird").unwrap();
    let bare = scene.spawn();
    assert_eq!(
        [root_a, child_b, child_a, grand_b, grand_a, root_b, weird, bare],
        [
            EntityId(1),
            EntityId(2),
            EntityId(3),
            EntityId(4),
            EntityId(5),
            EntityId(6),
            EntityId(7),
            EntityId(8),
        ]
    );
    // Deliberately insert child_a before child_b so children(1) = [3, 2].
    scene.set_parent(child_a, Some(root_a)).unwrap();
    scene.set_parent(child_b, Some(root_a)).unwrap();
    scene.set_parent(grand_a, Some(child_a)).unwrap();
    scene.set_parent(grand_b, Some(child_b)).unwrap();
    scene.set_visible(root_a, true).unwrap();
    scene.set_visible(child_a, false).unwrap();
    scene.set_visible(grand_a, false).unwrap();
    scene
        .set_component(root_a, "hp", ComponentValue::Int(100))
        .unwrap();
    scene
        .set_component(child_b, "hp", ComponentValue::Int(5))
        .unwrap();
    scene
        .set_component(child_b, "role", text("minion"))
        .unwrap();
    scene
        .set_component(child_a, "hp", ComponentValue::Int(10))
        .unwrap();
    scene
        .set_component(child_a, "role", text("minion"))
        .unwrap();
    scene.set_component(grand_b, "tag", text("leaf")).unwrap();
    scene.set_component(grand_a, "tag", text("leaf")).unwrap();
    scene.set_component(root_b, "tag", text("leaf")).unwrap();
    scene
        .set_component(root_b, "solid", ComponentValue::Bool(true))
        .unwrap();
    scene
        .set_component(weird, "visible", ComponentValue::Int(1))
        .unwrap();
    scene.drain_events().for_each(drop);
    scene
}

fn linear_descendants(scene: &Scene, id: EntityId) -> Vec<EntityId> {
    let mut out = Vec::new();
    for &child in scene.children(id) {
        out.push(child);
        out.extend(linear_descendants(scene, child));
    }
    out
}

fn linear_ancestors(scene: &Scene, id: EntityId) -> Vec<EntityId> {
    if !scene.contains(id) {
        return Vec::new();
    }
    let mut chain = Vec::new();
    let mut cursor = scene.parent(id);
    while let Some(parent) = cursor {
        chain.push(parent);
        cursor = scene.parent(parent);
    }
    chain.reverse();
    chain
}

fn linear_depth(scene: &Scene, id: EntityId) -> Option<usize> {
    if scene.contains(id) {
        Some(linear_ancestors(scene, id).len())
    } else {
        None
    }
}

fn linear_matching(scene: &Scene, any: &[&str], all: &[&str]) -> Vec<EntityId> {
    scene
        .iter_entities()
        .filter(|entity| {
            let any_ok = any.is_empty() || any.iter().any(|name| entity.has_component(name));
            let all_ok = all.iter().all(|name| entity.has_component(name));
            any_ok && all_ok
        })
        .map(|entity| entity.id())
        .collect()
}

#[test]
fn index_descendants_ancestors_path_subtree_and_depth_match_linear_walks() {
    let scene = fixture();
    let index = SceneIndex::build(&scene);
    assert_eq!(
        index.roots(),
        &[EntityId(1), EntityId(6), EntityId(7), EntityId(8)]
    );

    for id in scene.entities() {
        // Descendants follow stored child order in pre-order.
        let expected_descendants = linear_descendants(&scene, id);
        assert_eq!(
            index.descendants(id),
            expected_descendants,
            "descendants({id})"
        );
        let mut expected_subtree = vec![id];
        expected_subtree.extend(expected_descendants);
        assert_eq!(index.subtree(id), expected_subtree, "subtree({id})");
        assert_eq!(index.ancestors(id), linear_ancestors(&scene, id));
        assert_eq!(index.depth(id), linear_depth(&scene, id));
        let mut expected_path = linear_ancestors(&scene, id);
        expected_path.push(id);
        assert_eq!(index.entity_path(id), expected_path);
    }
    // Concrete shapes: child order is [3, 2], not ascending ids.
    assert_eq!(index.children(EntityId(1)), &[EntityId(3), EntityId(2)]);
    assert_eq!(
        index.descendants(EntityId(1)),
        vec![EntityId(3), EntityId(5), EntityId(2), EntityId(4)]
    );
    assert_eq!(
        index.subtree(EntityId(1)),
        vec![
            EntityId(1),
            EntityId(3),
            EntityId(5),
            EntityId(2),
            EntityId(4)
        ]
    );
    assert_eq!(index.subtree(EntityId(2)), vec![EntityId(2), EntityId(4)]);
    assert_eq!(index.descendants(EntityId(4)), Vec::<EntityId>::new());
    assert_eq!(index.ancestors(EntityId(5)), vec![EntityId(1), EntityId(3)]);
    assert_eq!(
        index.entity_path(EntityId(5)),
        vec![EntityId(1), EntityId(3), EntityId(5)]
    );
    assert_eq!(index.ancestors(EntityId(1)), Vec::<EntityId>::new());
    assert_eq!(index.entity_path(EntityId(6)), vec![EntityId(6)]);
    assert_eq!(index.depth(EntityId(1)), Some(0));
    assert_eq!(index.depth(EntityId(2)), Some(1));
    assert_eq!(index.depth(EntityId(4)), Some(2));
    assert_eq!(index.depth(EntityId(5)), Some(2));
    assert_eq!(index.depth(EntityId(6)), Some(0));
    // Unknown entities: empty/None everywhere, no panics.
    let missing = EntityId(99);
    assert_eq!(index.descendants(missing), Vec::<EntityId>::new());
    assert_eq!(index.subtree(missing), Vec::<EntityId>::new());
    assert_eq!(index.ancestors(missing), Vec::<EntityId>::new());
    assert_eq!(index.entity_path(missing), Vec::<EntityId>::new());
    assert_eq!(index.depth(missing), None);
    // The same queries repeated are deterministic.
    assert_eq!(
        index.descendants(EntityId(1)),
        index.descendants(EntityId(1))
    );
    assert_eq!(index.subtree(EntityId(1)), index.subtree(EntityId(1)));
}

#[test]
fn index_visibility_groups_default_true_false_and_malformed_values() {
    let scene = fixture();
    let index = SceneIndex::build(&scene);
    assert_eq!(
        index.visible_entities(),
        &[
            EntityId(1),
            EntityId(2),
            EntityId(4),
            EntityId(6),
            EntityId(8)
        ]
    );
    assert_eq!(index.hidden_entities(), &[EntityId(3), EntityId(5)]);
    assert_eq!(index.visibility(EntityId(1)), Some(true));
    assert_eq!(index.visibility(EntityId(2)), Some(true));
    assert_eq!(index.visibility(EntityId(3)), Some(false));
    assert_eq!(index.visibility(EntityId(5)), Some(false));
    assert_eq!(index.visibility(EntityId(6)), Some(true));
    assert_eq!(index.visibility(EntityId(8)), Some(true));
    // Malformed non-bool visible: neither visible nor hidden, visibility None.
    assert_eq!(index.visibility(EntityId(7)), None);
    assert!(!index.visible_entities().contains(&EntityId(7)));
    assert!(!index.hidden_entities().contains(&EntityId(7)));
    assert_eq!(index.visibility(EntityId(99)), None);
    assert!(index
        .visible_entities()
        .windows(2)
        .all(|pair| pair[0] < pair[1]));
    assert!(index
        .hidden_entities()
        .windows(2)
        .all(|pair| pair[0] < pair[1]));

    // Matches linear resolution via Scene::visible where it succeeds.
    let expected_visible: Vec<EntityId> = scene
        .entities()
        .into_iter()
        .filter(|id| scene.visible(*id).ok() == Some(true))
        .collect();
    let expected_hidden: Vec<EntityId> = scene
        .entities()
        .into_iter()
        .filter(|id| scene.visible(*id).ok() == Some(false))
        .collect();
    assert_eq!(index.visible_entities(), expected_visible.as_slice());
    assert_eq!(index.hidden_entities(), expected_hidden.as_slice());
    // Entity 7 itself has a malformed visible component.
    assert!(matches!(
        scene.visible(EntityId(7)),
        Err(SceneError::InvalidComponentValue(_))
    ));

    // A clean scene without malformed values partitions every entity.
    let mut clean = scene.clone();
    clean.remove_component(EntityId(7), "visible").unwrap();
    let clean_index = SceneIndex::build(&clean);
    assert_eq!(clean_index.visible_entities().len(), 6);
    assert_eq!(clean_index.hidden_entities().len(), 2);
    assert_eq!(
        clean_index.visible_entities().len() + clean_index.hidden_entities().len(),
        clean_index.len()
    );
}

#[test]
fn index_try_build_validates_visible_transform_and_values() {
    let scene = fixture();
    // build never fails on malformed typed components.
    let index = SceneIndex::build(&scene);
    assert_eq!(index.len(), 8);
    // try_build rejects the malformed visible value with entity context.
    let error = SceneIndex::try_build(&scene).unwrap_err();
    assert!(matches!(error, SceneError::InvalidComponentValue(_)));
    let message = error.to_string();
    assert!(message.contains("entity 7"), "{message}");
    assert!(message.contains("visible"), "{message}");

    // Fix the visible value and add a valid transform: try_build succeeds and
    // equals build.
    let mut clean = scene.clone();
    clean.remove_component(EntityId(7), "visible").unwrap();
    clean
        .set_transform(EntityId(2), Transform::from_translation([1, 2, 3]))
        .unwrap();
    let built = SceneIndex::build(&clean);
    assert_eq!(SceneIndex::try_build(&clean).unwrap(), built);
    assert_eq!(SceneIndex::from_scene(&clean), built);
    assert_eq!(built.entities_with_component("transform"), &[EntityId(2)]);

    // Malformed transform is rejected by try_build even though build indexes
    // it by component name only.
    let mut bad_transform = clean.clone();
    bad_transform
        .set_component(EntityId(2), "transform", ComponentValue::Int(7))
        .unwrap();
    assert!(SceneIndex::build(&bad_transform).has_component(EntityId(2), "transform"));
    let error = SceneIndex::try_build(&bad_transform).unwrap_err();
    assert!(matches!(error, SceneError::InvalidTransform(_)));
    assert!(error.to_string().contains("transform"));

    // The first failing entity in ascending id order is reported: fixing the
    // transform but leaving a malformed visible on a higher id reports visible.
    let mut both_bad = bad_transform.clone();
    both_bad
        .set_component(
            EntityId(7),
            "visible",
            ComponentValue::Text("yes".to_owned()),
        )
        .unwrap();
    assert!(matches!(
        SceneIndex::try_build(&both_bad),
        Err(SceneError::InvalidTransform(_))
    ));
    both_bad
        .set_component(
            EntityId(2),
            "transform",
            Transform::identity().to_component_value().unwrap(),
        )
        .unwrap();
    let error = SceneIndex::try_build(&both_bad).unwrap_err();
    assert!(matches!(error, SceneError::InvalidComponentValue(_)));
    assert!(error.to_string().contains("entity 7"));
}

#[test]
fn index_entities_without_component_and_matching_filters_match_linear_scans() {
    let scene = fixture();
    let index = SceneIndex::build(&scene);
    let all: Vec<EntityId> = scene.entities();

    for name in [
        "name", "visible", "hp", "tag", "role", "solid", "missing", "Bad Name",
    ] {
        let expected: Vec<EntityId> = scene
            .iter_entities()
            .filter(|entity| !entity.has_component(name))
            .map(|entity| entity.id())
            .collect();
        let actual = index.entities_without_component(name);
        assert_eq!(actual, expected, "without({name})");
        assert!(actual.windows(2).all(|pair| pair[0] < pair[1]));
    }
    assert_eq!(
        index.entities_without_component("hp"),
        vec![
            EntityId(4),
            EntityId(5),
            EntityId(6),
            EntityId(7),
            EntityId(8)
        ]
    );
    assert_eq!(index.entities_without_component("name"), vec![EntityId(8)]);
    assert_eq!(
        index.entities_without_component("tag"),
        vec![
            EntityId(1),
            EntityId(2),
            EntityId(3),
            EntityId(7),
            EntityId(8)
        ]
    );
    // Unknown and invalid component names match nobody, so everything is
    // returned.
    assert_eq!(index.entities_without_component("missing"), all);
    assert_eq!(index.entities_without_component("Bad Name"), all);

    let cases: Vec<(Vec<&str>, Vec<&str>)> = vec![
        (vec![], vec![]),
        (vec!["hp"], vec![]),
        (vec![], vec!["hp"]),
        (vec!["hp"], vec!["role"]),
        (vec!["tag", "solid"], vec!["name"]),
        (vec!["tag"], vec!["hp"]),
        (vec!["hp", "tag"], vec![]),
        (vec!["missing"], vec![]),
        (vec!["hp", "missing"], vec!["role"]),
        (vec!["tag"], vec!["solid"]),
        (vec!["role"], vec!["hp", "role"]),
        (vec!["Bad Name"], vec![]),
        (vec![], vec!["Bad Name"]),
        (vec!["hp", "hp"], vec!["role", "role"]),
    ];
    for (any, all_names) in &cases {
        let expected = linear_matching(&scene, any, all_names);
        let actual = index.entities_with_component_matching(any, all_names);
        assert_eq!(actual, expected, "matching({any:?}, {all_names:?})");
        assert!(actual.windows(2).all(|pair| pair[0] < pair[1]));
    }
    assert_eq!(index.entities_with_component_matching(&[], &[]), all);
    assert_eq!(
        index.entities_with_component_matching(&["hp"], &["role"]),
        vec![EntityId(2), EntityId(3)]
    );
    assert_eq!(
        index.entities_with_component_matching(&["tag", "solid"], &["name"]),
        vec![EntityId(4), EntityId(5), EntityId(6)]
    );
    assert_eq!(
        index.entities_with_component_matching(&["tag"], &["solid"]),
        vec![EntityId(6)]
    );
    assert!(index
        .entities_with_component_matching(&["tag"], &["hp"])
        .is_empty());
    // Combined filter agrees with intersecting existing any/all helpers.
    let pair_any = index.entities_with_any(&["tag", "solid"]);
    let pair_all = index.entities_with_all(&["name"]);
    let intersection: Vec<EntityId> = pair_any
        .into_iter()
        .filter(|id| pair_all.contains(id))
        .collect();
    assert_eq!(
        index.entities_with_component_matching(&["tag", "solid"], &["name"]),
        intersection
    );
}

#[test]
fn index_extended_queries_are_immutable_snapshots_after_scene_mutations() {
    let mut scene = fixture();
    let index = SceneIndex::build(&scene);
    let snapshot = index.clone();
    let visible_before = index.visible_entities().to_vec();
    let hidden_before = index.hidden_entities().to_vec();
    let descendants_before = index.descendants(EntityId(1));
    let subtree_before = index.subtree(EntityId(1));
    let ancestors_before = index.ancestors(EntityId(5));
    let path_before = index.entity_path(EntityId(5));
    let depth_before = index.depth(EntityId(5));
    let without_before = index.entities_without_component("hp");
    let matching_before = index.entities_with_component_matching(&["tag"], &["name"]);

    // Mutate the scene heavily.
    let fresh = scene.spawn_named("fresh").unwrap();
    scene.set_visible(EntityId(5), true).unwrap();
    scene.set_visible(EntityId(1), false).unwrap();
    scene.set_parent(EntityId(4), Some(EntityId(1))).unwrap();
    scene.remove_component(EntityId(2), "hp").unwrap();
    scene
        .set_component(fresh, "hp", ComponentValue::Int(1))
        .unwrap();
    assert!(scene.despawn(EntityId(3))); // removes 3 and 5

    // The old snapshot is completely unchanged.
    assert_eq!(index, snapshot);
    assert_eq!(index.visible_entities(), visible_before.as_slice());
    assert_eq!(index.hidden_entities(), hidden_before.as_slice());
    assert_eq!(index.descendants(EntityId(1)), descendants_before);
    assert_eq!(index.subtree(EntityId(1)), subtree_before);
    assert_eq!(index.ancestors(EntityId(5)), ancestors_before);
    assert_eq!(index.entity_path(EntityId(5)), path_before);
    assert_eq!(index.depth(EntityId(5)), depth_before);
    assert_eq!(index.entities_without_component("hp"), without_before);
    assert_eq!(
        index.entities_with_component_matching(&["tag"], &["name"]),
        matching_before
    );
    assert_eq!(index.visibility(EntityId(5)), Some(false));
    assert_eq!(index.visibility(EntityId(1)), Some(true));
    assert_eq!(index.visibility(fresh), None);
    assert_eq!(index.ancestors(fresh), Vec::<EntityId>::new());

    // A rebuilt index reflects the mutation.
    let rebuilt = SceneIndex::build(&scene);
    assert_ne!(rebuilt, index);
    assert_eq!(rebuilt.len(), 7);
    assert_eq!(
        rebuilt.descendants(EntityId(1)),
        vec![EntityId(2), EntityId(4)]
    );
    assert_eq!(rebuilt.depth(EntityId(4)), Some(1));
    assert_eq!(rebuilt.ancestors(EntityId(4)), vec![EntityId(1)]);
    assert_eq!(
        rebuilt.visible_entities(),
        &[EntityId(2), EntityId(4), EntityId(6), EntityId(8), fresh]
    );
    assert_eq!(rebuilt.hidden_entities(), &[EntityId(1)]);
    assert_eq!(
        rebuilt.entities_without_component("hp"),
        vec![
            EntityId(2),
            EntityId(4),
            EntityId(6),
            EntityId(7),
            EntityId(8)
        ]
    );
    assert_eq!(rebuilt.visibility(fresh), Some(true));
    assert_eq!(
        rebuilt.entities_with_component_matching(&["hp"], &[]),
        vec![EntityId(1), fresh]
    );
}

#[test]
fn index_extended_queries_handle_empty_and_larger_deep_hierarchies() {
    let empty = Scene::new();
    let empty_index = SceneIndex::build(&empty);
    assert_eq!(empty_index, SceneIndex::default());
    assert_eq!(
        SceneIndex::try_build(&empty).unwrap(),
        SceneIndex::default()
    );
    assert!(empty_index.visible_entities().is_empty());
    assert!(empty_index.hidden_entities().is_empty());
    assert!(empty_index.descendants(EntityId(1)).is_empty());
    assert!(empty_index.subtree(EntityId(1)).is_empty());
    assert!(empty_index.ancestors(EntityId(1)).is_empty());
    assert!(empty_index.entity_path(EntityId(1)).is_empty());
    assert_eq!(empty_index.depth(EntityId(1)), None);
    assert_eq!(empty_index.visibility(EntityId(1)), None);
    assert!(empty_index.entities_without_component("name").is_empty());
    assert!(empty_index
        .entities_with_component_matching(&[], &[])
        .is_empty());
    assert!(empty_index
        .entities_with_component_matching(&["name"], &[])
        .is_empty());

    // Build a deeper hierarchy: root 1 -> chain of 10, each node with a leaf
    // sibling, attached in non-id order.
    let mut scene = Scene::new();
    let root = scene.spawn_named("root").unwrap();
    let mut chain = vec![root];
    let mut leaves = Vec::new();
    for depth in 1..=10usize {
        let parent = *chain.last().unwrap();
        let leaf = scene.spawn_named("leaf").unwrap();
        let next = scene.spawn_named("spine").unwrap();
        // Attach leaf first, then the spine child, both under parent.
        scene.set_parent(leaf, Some(parent)).unwrap();
        scene.set_parent(next, Some(parent)).unwrap();
        scene
            .set_component(next, "depth", ComponentValue::Int(depth as i64))
            .unwrap();
        if depth % 2 == 0 {
            scene.set_visible(next, false).unwrap();
        }
        if depth % 3 == 0 {
            scene
                .set_component(leaf, "mark", ComponentValue::Bool(true))
                .unwrap();
        }
        leaves.push((depth, leaf));
        chain.push(next);
    }
    let index = SceneIndex::build(&scene);
    assert_eq!(SceneIndex::try_build(&scene).unwrap(), index);
    assert_eq!(index.len(), 21);
    // The spine tail is at depth 10.
    let tail = *chain.last().unwrap();
    assert_eq!(index.depth(tail), Some(10));
    assert_eq!(index.ancestors(tail), chain[..chain.len() - 1].to_vec());
    assert_eq!(index.entity_path(tail), chain.clone());
    assert_eq!(index.subtree(tail), vec![tail]);
    assert_eq!(index.subtree(root).len(), 21);
    assert_eq!(index.descendants(root).len(), 20);
    assert_eq!(index.descendants(root), linear_descendants(&scene, root));
    for id in scene.entities() {
        assert_eq!(index.descendants(id), linear_descendants(&scene, id));
        assert_eq!(index.ancestors(id), linear_ancestors(&scene, id));
        assert_eq!(index.depth(id), linear_depth(&scene, id));
    }
    // Visibility partition: hidden spine nodes at even depths 2, 4, ..., 10.
    assert_eq!(index.hidden_entities().len(), 5);
    assert_eq!(index.visible_entities().len(), 16);
    assert_eq!(
        index.hidden_entities().len() + index.visible_entities().len(),
        index.len()
    );
    // Matching filter agrees with the linear scan.
    let matching = index.entities_with_component_matching(&["mark", "depth"], &["name"]);
    assert_eq!(
        matching,
        linear_matching(&scene, &["mark", "depth"], &["name"])
    );
    assert_eq!(matching.len(), 13);
    let marked = index.entities_with_component_matching(&[], &["mark"]);
    assert_eq!(
        marked,
        vec![leaves[2].1, leaves[5].1, leaves[8].1],
        "leaves at depths 3, 6 and 9 carry the mark component"
    );
    assert_eq!(index.entities_without_component("mark").len(), 18);
}
