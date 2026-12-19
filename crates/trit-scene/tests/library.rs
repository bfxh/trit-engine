use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use trit_scene::{
    ComponentValue, EntityId, Prefab, PrefabEntity, PrefabLibrary, Scene, SceneError, Transform,
    MAX_COMPONENTS_PER_ENTITY, MAX_ENTITIES, MAX_HIERARCHY_DEPTH, MAX_PREFAB_LIBRARY_ENTRIES,
    MAX_TEXT_BYTES, Q16_ONE,
};

const S45: i32 = 759_250_125;

fn comps(pairs: &[(&str, ComponentValue)]) -> BTreeMap<String, ComponentValue> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_owned(), value.clone()))
        .collect()
}

fn text(value: &str) -> ComponentValue {
    ComponentValue::Text(value.to_owned())
}

/// Minimal valid prefab with a single root entity named `name`.
fn singleton(name: &str) -> Prefab {
    Prefab {
        name: name.to_owned(),
        entities: vec![PrefabEntity {
            parent: None,
            components: comps(&[("name", text(name))]),
        }],
    }
}

/// A chain prefab with `nodes` entities (depth `nodes - 1`).
fn chain_prefab(name: &str, nodes: usize) -> Prefab {
    let entities = (0..nodes)
        .map(|index| PrefabEntity {
            parent: if index == 0 {
                None
            } else {
                Some((index - 1) as u32)
            },
            components: BTreeMap::new(),
        })
        .collect();
    Prefab {
        name: name.to_owned(),
        entities,
    }
}

/// The template used across embedding tests:
///
/// ```text
/// 0 root   transform T(10,0,0), name "root"
/// 1 arm    parent 0, name "arm", tag "arm-1"
/// 2 hand   parent 1, name "hand"
/// 3 leg    parent 0, name "leg"
/// ```
fn parent_prefab() -> Prefab {
    Prefab {
        name: "parenter".to_owned(),
        entities: vec![
            PrefabEntity {
                parent: None,
                components: comps(&[
                    ("name", text("root")),
                    (
                        "transform",
                        Transform::from_translation([10, 0, 0])
                            .to_component_value()
                            .unwrap(),
                    ),
                ]),
            },
            PrefabEntity {
                parent: Some(0),
                components: comps(&[("name", text("arm")), ("tag", text("arm-1"))]),
            },
            PrefabEntity {
                parent: Some(1),
                components: comps(&[("name", text("hand"))]),
            },
            PrefabEntity {
                parent: Some(0),
                components: comps(&[("name", text("leg"))]),
            },
        ],
    }
}

/// The child template used across embedding tests:
///
/// ```text
/// 0 turret parent none, transform T(1,2,3), visible false, name "turret"
/// 1 barrel parent 0, name "barrel", meta int:7
/// 2 muzzle parent 0, name "muzzle"
/// 3 sight  parent 1, name "sight"
/// ```
fn child_prefab() -> Prefab {
    Prefab {
        name: "turret".to_owned(),
        entities: vec![
            PrefabEntity {
                parent: None,
                components: comps(&[
                    ("name", text("turret")),
                    ("visible", ComponentValue::Bool(false)),
                    (
                        "transform",
                        Transform::from_translation([1, 2, 3])
                            .to_component_value()
                            .unwrap(),
                    ),
                ]),
            },
            PrefabEntity {
                parent: Some(0),
                components: comps(&[("name", text("barrel")), ("meta", ComponentValue::Int(7))]),
            },
            PrefabEntity {
                parent: Some(0),
                components: comps(&[("name", text("muzzle"))]),
            },
            PrefabEntity {
                parent: Some(1),
                components: comps(&[("name", text("sight"))]),
            },
        ],
    }
}

fn value_map(pairs: &[(&str, ComponentValue)]) -> ComponentValue {
    ComponentValue::Map(comps(pairs))
}

/// Human-readable name of a merged local id in `prefab`.
fn local_name(prefab: &Prefab, local: u32) -> Option<&str> {
    prefab
        .entity(local)?
        .component("name")
        .and_then(ComponentValue::as_str)
}

#[test]
fn embed_appends_child_under_parent_preserving_hierarchy_components_and_order() {
    let parent = parent_prefab();
    let child = child_prefab();
    let parent_before = parent.to_text();
    let child_before = child.to_text();

    let (merged, map) = parent.embed_with_map(&child, 1, None).unwrap();
    assert_eq!(merged.name(), "parenter");
    assert_eq!(merged.len(), 8);
    assert_eq!(
        map,
        BTreeMap::from([(0, 4), (1, 5), (2, 6), (3, 7)]),
        "child local ids are renumbered contiguously after the parent"
    );

    // Existing parent entities keep their local ids and components.
    for local in 0..4u32 {
        assert_eq!(merged.entity(local), parent.entity(local));
    }
    // Appended child entities keep component maps, with shifted parents.
    let expected_parents = [Some(1), Some(4), Some(4), Some(5)];
    for child_local in 0..4u32 {
        let merged_local = map[&child_local];
        assert_eq!(merged_local, 4 + child_local);
        let merged_entity = merged.entity(merged_local).unwrap();
        let child_entity = child.entity(child_local).unwrap();
        assert_eq!(
            merged_entity.parent(),
            expected_parents[child_local as usize]
        );
        assert_eq!(merged_entity.components(), child_entity.components());
    }
    assert_eq!(local_name(&merged, 4), Some("turret"));
    assert_eq!(local_name(&merged, 5), Some("barrel"));
    assert_eq!(local_name(&merged, 6), Some("muzzle"));
    assert_eq!(local_name(&merged, 7), Some("sight"));
    assert_eq!(
        merged.entity(5).unwrap().component("meta"),
        Some(&ComponentValue::Int(7))
    );
    // Sequence spelling is accepted after renumbering.
    assert!(Prefab::from_text(&merged.to_text()).is_ok());

    // `embed` equals `embed_with_map().0` and its alias `compose`.
    assert_eq!(parent.embed(&child, 1, None).unwrap(), merged);
    assert_eq!(parent.compose(&child, 1, None).unwrap(), merged);

    // Instantiating the merged prefab exposes a consistent PrefabInstance map.
    let mut scene = Scene::new();
    let anchor = scene.spawn_named("anchor").unwrap();
    scene.drain_events().for_each(drop);
    let instance = merged
        .instantiate_at(&mut scene, Some(anchor), None)
        .unwrap();
    assert_eq!(instance.len(), 8);
    assert_eq!(
        instance.map.keys().copied().collect::<Vec<_>>(),
        (0..8u32).collect::<Vec<_>>()
    );
    assert_eq!(scene.parent(instance.root), Some(anchor));
    // Existing arm child "hand" keeps its position; the embedded root is appended.
    assert_eq!(
        scene.children(instance.map[&1]),
        &[instance.map[&2], instance.map[&4]]
    );
    assert_eq!(instance.map[&4], instance.map[&map[&0]]);
    assert_eq!(
        scene.children(instance.map[&4]),
        &[instance.map[&5], instance.map[&6]]
    );
    assert_eq!(scene.children(instance.map[&5]), &[instance.map[&7]]);
    for child_local in 0..4u32 {
        let merged_local = map[&child_local];
        let new_id = instance.map[&merged_local];
        assert_eq!(
            scene.entity(new_id).unwrap().components(),
            child.entity(child_local).unwrap().components()
        );
    }
    // World transform: root T(10) -> arm (identity) -> turret T(1,2,3) = [11,2,3].
    assert_eq!(
        scene.world_transform(instance.map[&4]).unwrap().translation,
        [11, 2, 3]
    );
    assert_eq!(
        scene.world_transform(instance.map[&7]).unwrap().translation,
        [11, 2, 3]
    );

    // Inputs are untouched (value semantics).
    assert_eq!(parent.to_text(), parent_before);
    assert_eq!(child.to_text(), child_before);
}

#[test]
fn embed_override_replaces_or_inserts_child_root_transform() {
    let parent = parent_prefab();
    let child = child_prefab();
    let override_t = Transform::from_translation([9, 8, 7]).with_rotation_q30([0, 0, S45, S45]);
    let merged = parent.embed(&child, 1, Some(override_t)).unwrap();
    assert_eq!(merged.entity(4).unwrap().parent(), Some(1));
    assert_eq!(
        merged.root().component("transform"),
        parent.root().component("transform"),
        "parent root transform is untouched"
    );
    assert_eq!(
        merged.entity(4).unwrap().component("transform"),
        Some(&override_t.to_component_value().unwrap())
    );
    // Other child components survive the override.
    assert_eq!(
        merged.entity(4).unwrap().component("name"),
        Some(&text("turret"))
    );
    assert_eq!(
        merged.entity(4).unwrap().component("visible"),
        Some(&ComponentValue::Bool(false))
    );
    assert_eq!(merged.len(), 8);

    // A child root without a transform component gains one when overridden.
    let mut plain_child = child_prefab();
    plain_child.entities[0]
        .components
        .remove("transform")
        .unwrap();
    let plain_merged = parent.embed(&plain_child, 0, Some(override_t)).unwrap();
    assert_eq!(
        plain_merged.entity(4).unwrap().component("transform"),
        Some(&override_t.to_component_value().unwrap())
    );
    // Under the root, the embedded tree sits at depth 1; child height is 2.
    assert_eq!(plain_merged.entity(4).unwrap().parent(), Some(0));
    assert_eq!(plain_merged.entity(5).unwrap().parent(), Some(4));

    // Invalid override transform is rejected before constructing anything.
    let bad_override = Transform::identity().with_scale_q16([0, Q16_ONE, Q16_ONE]);
    let before = parent.to_text();
    assert!(matches!(
        parent.embed(&child, 1, Some(bad_override)),
        Err(SceneError::InvalidTransform(_))
    ));
    assert_eq!(parent.to_text(), before);

    // The merged prefab instantiates with the overridden root transform.
    let mut scene = Scene::new();
    let inst = plain_merged.instantiate(&mut scene).unwrap();
    let world = scene.world_transform(inst.map[&4]).unwrap();
    // The parent prefab root translates by [10, 0, 0]; the overridden child
    // root adds [9, 8, 7].
    assert_eq!(world.translation, [19, 8, 7]);
    assert_eq!(
        world.linear,
        [[0, -(1 << 30), 0], [1 << 30, 0, 0], [0, 0, 1 << 30]]
    );
}

#[test]
fn embed_supports_multi_level_nesting_including_grandchildren() {
    let top = Prefab {
        name: "top".to_owned(),
        entities: vec![
            PrefabEntity {
                parent: None,
                components: comps(&[("name", text("top"))]),
            },
            PrefabEntity {
                parent: Some(0),
                components: comps(&[("name", text("pod"))]),
            },
            PrefabEntity {
                parent: Some(0),
                components: comps(&[("name", text("other"))]),
            },
        ],
    };
    let mid = Prefab {
        name: "mid".to_owned(),
        entities: vec![
            PrefabEntity {
                parent: None,
                components: comps(&[
                    ("name", text("mid")),
                    (
                        "transform",
                        Transform::from_translation([0, 0, 2])
                            .to_component_value()
                            .unwrap(),
                    ),
                ]),
            },
            PrefabEntity {
                parent: Some(0),
                components: comps(&[("name", text("socket"))]),
            },
        ],
    };
    let leaf = Prefab {
        name: "leaf".to_owned(),
        entities: vec![
            PrefabEntity {
                parent: None,
                components: comps(&[
                    ("name", text("leaf")),
                    (
                        "transform",
                        Transform::from_translation([1, 0, 0])
                            .to_component_value()
                            .unwrap(),
                    ),
                ]),
            },
            PrefabEntity {
                parent: Some(0),
                components: comps(&[
                    ("name", text("bud")),
                    (
                        "transform",
                        Transform::from_translation([0, 2, 0])
                            .to_component_value()
                            .unwrap(),
                    ),
                ]),
            },
        ],
    };

    // Level 1: mid + leaf under mid's socket (local 1).
    let (mid_leaf, map_leaf) = mid.embed_with_map(&leaf, 1, None).unwrap();
    assert_eq!(map_leaf, BTreeMap::from([(0, 2), (1, 3)]));
    assert_eq!(local_name(&mid_leaf, 2), Some("leaf"));
    assert_eq!(mid_leaf.entity(2).unwrap().parent(), Some(1));
    assert_eq!(mid_leaf.entity(3).unwrap().parent(), Some(2));

    // Level 2: top + (mid + leaf) under top's pod (local 1), with an override
    // on the nested mid root.
    let mid_override = Transform::from_translation([0, 0, 3]);
    let (full, map_mid) = top
        .embed_with_map(&mid_leaf, 1, Some(mid_override))
        .unwrap();
    assert_eq!(full.name(), "top");
    assert_eq!(full.len(), 7);
    assert_eq!(map_mid, BTreeMap::from([(0, 3), (1, 4), (2, 5), (3, 6)]));
    let names: Vec<Option<&str>> = (0..7u32).map(|local| local_name(&full, local)).collect();
    assert_eq!(
        names,
        vec![
            Some("top"),
            Some("pod"),
            Some("other"),
            Some("mid"),
            Some("socket"),
            Some("leaf"),
            Some("bud")
        ]
    );
    let parents: Vec<Option<u32>> = (0..7u32)
        .map(|local| full.entity(local).unwrap().parent())
        .collect();
    assert_eq!(
        parents,
        vec![None, Some(0), Some(0), Some(1), Some(3), Some(4), Some(5)]
    );
    assert_eq!(
        full.entity(3).unwrap().component("transform"),
        Some(&mid_override.to_component_value().unwrap())
    );

    // Level 3: embed another leaf under a node that already came from the
    // previous embedding (local 5, the first leaf root) -> great-grandchild.
    let full2 = full.embed(&leaf, 5, None).unwrap();
    assert_eq!(full2.len(), 9);
    assert_eq!(full2.entity(7).unwrap().parent(), Some(5));
    assert_eq!(full2.entity(8).unwrap().parent(), Some(7));
    assert_eq!(local_name(&full2, 7), Some("leaf"));
    assert_eq!(local_name(&full2, 8), Some("bud"));

    // Instantiate and verify composed world transforms through all levels.
    let mut scene = Scene::new();
    let inst = full.instantiate(&mut scene).unwrap();
    // top (0) -> pod (0) -> mid override (0,0,3) -> socket (0) -> leaf (1,0,0).
    assert_eq!(
        scene.world_transform(inst.map[&5]).unwrap().translation,
        [1, 0, 3]
    );
    // bud is (0,2,0) under leaf.
    assert_eq!(
        scene.world_transform(inst.map[&6]).unwrap().translation,
        [1, 2, 3]
    );
    // Instantiating full2 grows another leaf/bud under the first leaf.
    let mut scene2 = Scene::new();
    let inst2 = full2.instantiate(&mut scene2).unwrap();
    assert_eq!(
        scene2.world_transform(inst2.map[&8]).unwrap().translation,
        [2, 2, 3]
    );
    // Text roundtrip keeps the multi-level structure.
    let parsed = Prefab::from_text(&full2.to_text()).unwrap();
    assert_eq!(parsed, full2);
}

#[test]
fn embed_rejects_bad_parent_names_depth_count_and_components_atomically() {
    let parent = parent_prefab();
    let child = child_prefab();
    let parent_before = parent.to_text();
    let child_before = child.to_text();

    // Parent local id must exist.
    assert!(matches!(
        parent.embed(&child, 4, None),
        Err(SceneError::InvalidPrefab(_))
    ));
    assert!(matches!(
        parent.embed(&child, 99, None),
        Err(SceneError::InvalidPrefab(_))
    ));

    // Names are validated on both sides.
    let mut bad_child = child.clone();
    bad_child.name = String::new();
    assert!(matches!(
        parent.embed(&bad_child, 1, None),
        Err(SceneError::InvalidPrefabName(_))
    ));
    let mut bad_child = child.clone();
    bad_child.name = "bad\nname".to_owned();
    assert!(matches!(
        parent.embed(&bad_child, 1, None),
        Err(SceneError::InvalidPrefabName(_))
    ));
    let mut bad_parent = parent.clone();
    bad_parent.name = "x".repeat(65);
    assert!(matches!(
        bad_parent.embed(&child, 1, None),
        Err(SceneError::InvalidPrefabName(_))
    ));

    // Hierarchy depth: attaching a chain child under root reaches depth
    // 1 + child_height. 64 entities (63 edges) fit exactly; 65 do not.
    let root_only = singleton("root-only");
    let fits = chain_prefab("chain63", MAX_HIERARCHY_DEPTH);
    let merged = root_only.embed(&fits, 0, None).unwrap();
    assert_eq!(merged.len(), MAX_HIERARCHY_DEPTH + 1);
    assert_eq!(merged.entity(1).unwrap().parent(), Some(0));
    let too_deep = chain_prefab("chain64", MAX_HIERARCHY_DEPTH + 1);
    assert_eq!(
        root_only.embed(&too_deep, 0, None),
        Err(SceneError::HierarchyDepthExceeded {
            limit: MAX_HIERARCHY_DEPTH
        })
    );
    // Attaching the deep child under an even deeper parent fails earlier.
    let deep_parent = chain_prefab("deep-parent", 3);
    let shallow_child = chain_prefab("chain62", MAX_HIERARCHY_DEPTH - 1);
    assert_eq!(
        deep_parent.embed(&shallow_child, 2, None),
        Err(SceneError::HierarchyDepthExceeded {
            limit: MAX_HIERARCHY_DEPTH
        })
    );

    // Entity count limit.
    let mut star = Vec::with_capacity(MAX_ENTITIES);
    star.push(PrefabEntity {
        parent: None,
        components: BTreeMap::new(),
    });
    for _ in 1..MAX_ENTITIES {
        star.push(PrefabEntity {
            parent: Some(0),
            components: BTreeMap::new(),
        });
    }
    let huge_child = Prefab {
        name: "huge".to_owned(),
        entities: star,
    };
    assert_eq!(
        root_only.embed(&huge_child, 0, None),
        Err(SceneError::LimitExceeded {
            what: "prefab entities",
            limit: MAX_ENTITIES
        })
    );

    // Component limit: an override may not push the child root past 64.
    let mut full_root = BTreeMap::new();
    for index in 0..MAX_COMPONENTS_PER_ENTITY {
        full_root.insert(format!("c{index}"), ComponentValue::Int(index as i64));
    }
    let loaded_child = Prefab {
        name: "loaded".to_owned(),
        entities: vec![PrefabEntity {
            parent: None,
            components: full_root,
        }],
    };
    let ok = root_only.embed(&loaded_child, 0, None).unwrap();
    assert_eq!(ok.entity(1).unwrap().components().len(), 64);
    assert_eq!(
        root_only.embed(
            &loaded_child,
            0,
            Some(Transform::from_translation([1, 1, 1]))
        ),
        Err(SceneError::LimitExceeded {
            what: "components",
            limit: MAX_COMPONENTS_PER_ENTITY
        })
    );
    // Replacing an existing transform component does not increase the count.
    let mut with_transform = loaded_child.clone();
    with_transform.entities[0].components.remove("c0");
    with_transform.entities[0].components.insert(
        "transform".to_owned(),
        Transform::identity().to_component_value().unwrap(),
    );
    assert!(root_only
        .embed(
            &with_transform,
            0,
            Some(Transform::from_translation([2, 2, 2]))
        )
        .is_ok());

    // Failed calls never modify the inputs.
    assert_eq!(parent.to_text(), parent_before);
    assert_eq!(child.to_text(), child_before);
}

#[test]
fn library_add_replace_remove_get_and_sorted_iteration() {
    let mut library = PrefabLibrary::new();
    assert_eq!(library, PrefabLibrary::default());
    assert!(library.is_empty());
    assert_eq!(library.len(), 0);
    assert!(library.names().is_empty());
    assert!(library.iter().next().is_none());
    assert!(library.get("alpha").is_none());
    assert!(!library.contains("alpha"));

    for name in ["zeta", "alpha", "mu"] {
        library.add(singleton(name)).unwrap();
    }
    assert_eq!(library.len(), 3);
    assert!(!library.is_empty());
    assert_eq!(library.names(), vec!["alpha", "mu", "zeta"]);
    let ordered: Vec<(&str, &str)> = library
        .iter()
        .map(|(name, prefab)| (name, prefab.name()))
        .collect();
    assert_eq!(
        ordered,
        vec![("alpha", "alpha"), ("mu", "mu"), ("zeta", "zeta")]
    );
    assert!(library.contains("mu"));
    assert_eq!(library.get("mu"), Some(&singleton("mu")));
    assert_eq!(library.remove("mu"), Some(singleton("mu")));
    assert_eq!(library.remove("mu"), None);
    assert_eq!(library.names(), vec!["alpha", "zeta"]);

    // add rejects duplicates without changing the stored prefab.
    let replacement = Prefab {
        name: "alpha".to_owned(),
        entities: vec![
            PrefabEntity {
                parent: None,
                components: comps(&[("name", text("alpha"))]),
            },
            PrefabEntity {
                parent: Some(0),
                components: comps(&[("name", text("child"))]),
            },
        ],
    };
    let before = library.to_text();
    assert!(matches!(
        library.add(replacement.clone()),
        Err(SceneError::InvalidPrefab(_))
    ));
    assert_eq!(library.to_text(), before);
    assert_eq!(library.get("alpha"), Some(&singleton("alpha")));

    // replace swaps an existing entry and returns the old one.
    let old = library.replace(replacement.clone()).unwrap();
    assert_eq!(old, Some(singleton("alpha")));
    assert_eq!(library.get("alpha"), Some(&replacement));
    assert_eq!(library.len(), 2);
    // Replacing a new name inserts it and returns None.
    assert_eq!(library.replace(singleton("beta")).unwrap(), None);
    assert_eq!(library.names(), vec!["alpha", "beta", "zeta"]);

    // Invalid prefabs are rejected by add and replace.
    let broken = Prefab {
        name: "broken".to_owned(),
        entities: Vec::new(),
    };
    let before = library.to_text();
    assert!(matches!(
        library.add(broken.clone()),
        Err(SceneError::InvalidPrefab(_))
    ));
    assert!(matches!(
        library.replace(broken.clone()),
        Err(SceneError::InvalidPrefab(_))
    ));
    let bad_name = Prefab {
        name: "bad\nname".to_owned(),
        entities: vec![PrefabEntity {
            parent: None,
            components: BTreeMap::new(),
        }],
    };
    assert!(matches!(
        library.add(bad_name.clone()),
        Err(SceneError::InvalidPrefabName(_))
    ));
    assert_eq!(library.to_text(), before);
}

#[test]
fn library_enforces_capacity_and_allows_replacing_at_capacity() {
    let mut library = PrefabLibrary::new();
    for index in 0..MAX_PREFAB_LIBRARY_ENTRIES {
        library.add(singleton(&format!("p{index:04}"))).unwrap();
    }
    assert_eq!(library.len(), MAX_PREFAB_LIBRARY_ENTRIES);
    assert_eq!(
        library.add(singleton("overflow")),
        Err(SceneError::LimitExceeded {
            what: "prefab library entries",
            limit: MAX_PREFAB_LIBRARY_ENTRIES
        })
    );
    assert_eq!(
        library.replace(singleton("overflow")).unwrap_err(),
        SceneError::LimitExceeded {
            what: "prefab library entries",
            limit: MAX_PREFAB_LIBRARY_ENTRIES
        }
    );
    assert_eq!(library.len(), MAX_PREFAB_LIBRARY_ENTRIES);
    assert!(!library.contains("overflow"));
    // Replacing an existing entry at capacity succeeds.
    let old = library.replace(singleton("p0000")).unwrap();
    assert_eq!(old, Some(singleton("p0000")));
    // Removing frees exactly one slot.
    assert!(library.remove("p0000").is_some());
    library.add(singleton("overflow")).unwrap();
    assert!(library.contains("overflow"));
    assert_eq!(library.len(), MAX_PREFAB_LIBRARY_ENTRIES);
}

#[test]
fn library_nest_build_nested_embed_into_and_add_nested() {
    let parent = parent_prefab();
    let child = child_prefab();
    let mut library = PrefabLibrary::new();
    library.add(parent.clone()).unwrap();
    library.add(child.clone()).unwrap();
    let before = library.to_text();

    let override_t = Transform::from_translation([4, 4, 4]);
    let nested = library
        .nest("parenter", "turret", 1, Some(override_t))
        .unwrap();
    assert_eq!(nested, parent.embed(&child, 1, Some(override_t)).unwrap());
    assert_eq!(nested.name(), "parenter");
    assert_eq!(nested.len(), 8);
    assert_eq!(
        library
            .build_nested("parenter", "turret", 1, Some(override_t))
            .unwrap(),
        nested
    );
    assert_eq!(library.to_text(), before, "nest/build_nested do not mutate");

    // Unknown names are clear errors and mutate nothing.
    for (base, kid) in [("missing", "turret"), ("parenter", "missing")] {
        let error = library.nest(base, kid, 1, None).unwrap_err();
        assert!(matches!(error, SceneError::InvalidPrefab(_)));
        let message = error.to_string();
        assert!(message.contains("missing"));
        assert!(message.contains("not in the library"));
    }
    // Invalid parent local propagates from Prefab::embed without mutation.
    assert!(matches!(
        library.nest("parenter", "turret", 99, None),
        Err(SceneError::InvalidPrefab(_))
    ));
    assert_eq!(library.to_text(), before);

    // embed_into replaces the library entry with its nested form.
    let first = library
        .embed_into("parenter", "turret", 1, Some(override_t))
        .unwrap();
    assert_eq!(first, nested);
    assert_eq!(library.get("parenter"), Some(&nested));
    assert_eq!(library.names(), vec!["parenter", "turret"]);
    assert_eq!(library.get("turret"), Some(&child), "child entry unchanged");

    // Second level: embed the child under the barrel of the embedded copy
    // (local 5), growing the stored prefab again (grandchild).
    let second = library.embed_into("parenter", "turret", 5, None).unwrap();
    assert_eq!(second.len(), 12);
    assert_eq!(second.entity(8).unwrap().parent(), Some(5));
    assert_eq!(second.entity(11).unwrap().parent(), Some(9));
    assert_eq!(library.get("parenter"), Some(&second));

    // Failed embed_into is atomic.
    let before = library.to_text();
    assert!(matches!(
        library.embed_into("parenter", "missing", 0, None),
        Err(SceneError::InvalidPrefab(_))
    ));
    assert!(matches!(
        library.embed_into("missing", "turret", 0, None),
        Err(SceneError::InvalidPrefab(_))
    ));
    assert!(matches!(
        library.embed_into("parenter", "turret", 999, None),
        Err(SceneError::InvalidPrefab(_))
    ));
    assert_eq!(library.to_text(), before);

    // add_nested stores a combined prefab under a new name.
    let combined = library
        .add_nested("combined", "parenter", "turret", 0, None)
        .unwrap();
    assert_eq!(combined.name(), "combined");
    assert_eq!(combined.len(), 12 + 4);
    assert_eq!(library.get("combined"), Some(&combined));
    assert_eq!(library.names(), vec!["combined", "parenter", "turret"]);
    let before = library.to_text();
    assert!(matches!(
        library.add_nested("combined", "parenter", "turret", 0, None),
        Err(SceneError::InvalidPrefab(_))
    ));
    assert!(matches!(
        library.add_nested("bad\nname", "parenter", "turret", 0, None),
        Err(SceneError::InvalidPrefabName(_))
    ));
    assert_eq!(library.to_text(), before);

    // Embedding a prefab into itself duplicates it under the chosen parent.
    let mut solo_library = PrefabLibrary::new();
    solo_library
        .add(Prefab {
            name: "solo".to_owned(),
            entities: vec![
                PrefabEntity {
                    parent: None,
                    components: comps(&[("name", text("solo-root"))]),
                },
                PrefabEntity {
                    parent: Some(0),
                    components: comps(&[("name", text("solo-child"))]),
                },
            ],
        })
        .unwrap();
    let doubled = solo_library.embed_into("solo", "solo", 0, None).unwrap();
    assert_eq!(doubled.len(), 4);
    assert_eq!(doubled.entity(2).unwrap().parent(), Some(0));
    assert_eq!(doubled.entity(3).unwrap().parent(), Some(2));
    let mut scene = Scene::new();
    let inst = solo_library
        .instantiate("solo", &mut scene, None, None)
        .unwrap();
    assert_eq!(scene.children(inst.map[&0]), &[inst.map[&1], inst.map[&2]]);
}

#[test]
fn library_instantiate_forwards_with_parent_override_and_atomic_errors() {
    let mut library = PrefabLibrary::new();
    let parent = parent_prefab();
    library.add(parent.clone()).unwrap();
    let override_t = Transform::from_translation([100, 200, 300]);

    let build_target = || {
        let mut scene = Scene::new();
        scene.spawn_named("anchor").unwrap();
        scene.drain_events().for_each(drop);
        scene
    };

    let mut via_library = build_target();
    let anchor = via_library.entities()[0];
    let via_instance = library
        .instantiate("parenter", &mut via_library, Some(anchor), Some(override_t))
        .unwrap();

    let mut direct = build_target();
    let direct_instance = parent
        .instantiate_at(&mut direct, Some(anchor), Some(override_t))
        .unwrap();
    assert_eq!(via_instance, direct_instance);
    assert_eq!(via_library.to_text(), direct.to_text());
    assert_eq!(via_library.events(), direct.events());
    // The override replaces the prefab root's [10, 0, 0] transform, so the
    // root and its identity-transformed "arm" child sit at [100, 200, 300].
    assert_eq!(
        via_library
            .world_transform(via_instance.map[&1])
            .unwrap()
            .translation,
        [100, 200, 300]
    );

    // Unknown name: clear error, scene untouched (text, next id and events).
    let before = via_library.to_text();
    let events_before = via_library.queued_event_count();
    let next_before = via_library.next_id();
    let error = library
        .instantiate("ghost", &mut via_library, Some(anchor), None)
        .unwrap_err();
    assert!(matches!(error, SceneError::InvalidPrefab(_)));
    let message = error.to_string();
    assert!(message.contains("ghost"));
    assert!(message.contains("not in the library"));
    assert_eq!(via_library.to_text(), before);
    assert_eq!(via_library.queued_event_count(), events_before);
    assert_eq!(via_library.next_id(), next_before);

    // Forwarded errors are atomic too.
    assert_eq!(
        library.instantiate("parenter", &mut via_library, Some(EntityId(999)), None),
        Err(SceneError::EntityNotFound(EntityId(999)))
    );
    let bad_override = Transform::identity().with_scale_q16([Q16_ONE, 0, Q16_ONE]);
    assert!(matches!(
        library.instantiate(
            "parenter",
            &mut via_library,
            Some(anchor),
            Some(bad_override)
        ),
        Err(SceneError::InvalidTransform(_))
    ));
    assert_eq!(via_library.to_text(), before);
    assert_eq!(via_library.queued_event_count(), events_before);
}

#[test]
fn library_text_roundtrip_is_byte_identical_sorted_and_canonical() {
    // Empty library is exactly the header line.
    let empty = PrefabLibrary::new();
    assert_eq!(empty.to_text(), "trit-prefab-lib 1\n");
    assert_eq!(empty.try_to_text().unwrap(), "trit-prefab-lib 1\n");
    assert_eq!(
        PrefabLibrary::from_text("trit-prefab-lib 1\n").unwrap(),
        empty
    );
    assert_eq!(
        PrefabLibrary::from_text("trit-prefab-lib 1").unwrap(),
        empty
    );

    // Exact bytes for one minimal entry: the prefab body wrapped in
    // `prefab` ... `end`.
    let one = PrefabLibrary::from_text(
        "trit-prefab-lib 1\nprefab\nname \"alpha\"\nentity 0\nparent none\nend\nend\n",
    )
    .unwrap();
    assert_eq!(one.names(), vec!["alpha"]);
    assert_eq!(
        one.to_text(),
        "trit-prefab-lib 1\nprefab\nname \"alpha\"\nentity 0\nparent none\nend\nend\n"
    );

    // Build a library with nested prefabs, components and non-ASCII names.
    let mut library = PrefabLibrary::new();
    library.add(child_prefab()).unwrap();
    library.add(parent_prefab()).unwrap();
    let fancy = Prefab {
        name: "fancy \"quoted\" ✓".to_owned(),
        entities: vec![
            PrefabEntity {
                parent: None,
                components: comps(&[
                    ("name", text("fancy\nroot")),
                    ("visible", ComponentValue::Bool(true)),
                    (
                        "payload",
                        value_map(&[
                            ("list", ComponentValue::List(vec![ComponentValue::Null])),
                            ("text", text("line\nbreak ✓")),
                        ]),
                    ),
                    (
                        "transform",
                        Transform::from_translation([-1, 2, -3])
                            .with_rotation_q30([0, 0, S45, S45])
                            .with_scale_q16([2 * Q16_ONE, Q16_ONE, Q16_ONE])
                            .to_component_value()
                            .unwrap(),
                    ),
                ]),
            },
            PrefabEntity {
                parent: Some(0),
                components: comps(&[("name", text("fancy-child"))]),
            },
        ],
    };
    library.add(fancy.clone()).unwrap();
    library
        .add_nested("aaa-nested", "parenter", "turret", 1, None)
        .unwrap();

    let text = library.to_text();
    assert_eq!(text, library.to_text());
    assert_eq!(text, library.try_to_text().unwrap());
    assert!(text.starts_with("trit-prefab-lib 1\nprefab\n"));
    assert!(text.ends_with("end\n"));
    let expected_names = vec!["aaa-nested", "fancy \"quoted\" ✓", "parenter", "turret"];
    assert_eq!(library.names(), expected_names);
    // Entries are written in ascending name order regardless of insertion order.
    for name in &expected_names {
        let needle = format!("prefab\nname \"{}\"\n", name.replace('"', "\\\""));
        assert!(text.contains(&needle), "missing entry for {name:?}");
    }
    let positions: Vec<usize> = expected_names
        .iter()
        .map(|name| {
            let encoded = if *name == "fancy \"quoted\" ✓" {
                "prefab\nname \"fancy \\\"quoted\\\" ✓\"\n".to_owned()
            } else {
                format!("prefab\nname \"{name}\"\n")
            };
            text.find(&encoded).unwrap()
        })
        .collect();
    let mut sorted = positions.clone();
    sorted.sort_unstable();
    assert_eq!(positions, sorted);
    // Each entry body matches the prefab's own text minus its header.
    for (name, prefab) in library.iter() {
        let body = prefab.to_text();
        let body = body.strip_prefix("trit-prefab 1\n").unwrap();
        let wrapped = format!("prefab\n{body}end\n");
        assert!(
            text.contains(&wrapped),
            "entry {name:?} is not the canonical prefab body wrapped in prefab/end"
        );
    }

    // Strict parse -> equality -> byte-identical re-serialization.
    let restored = PrefabLibrary::from_text(&text).unwrap();
    assert_eq!(restored, library);
    assert_eq!(restored.to_text(), text);
    assert_eq!(restored.get("fancy \"quoted\" ✓"), Some(&fancy));
    // A missing final newline is accepted and canonicalized.
    assert_eq!(
        PrefabLibrary::from_text(text.strip_suffix('\n').unwrap())
            .unwrap()
            .to_text(),
        text
    );
    // Escape sequences canonicalize like the rest of the codec.
    let escaped = "trit-prefab-lib 1\nprefab\nname \"\\u{41}\"\nentity 0\nparent none\ncomponent a text:\"\\u{42}\"\nend\nend\n";
    let parsed = PrefabLibrary::from_text(escaped).unwrap();
    assert_eq!(
        parsed.to_text(),
        "trit-prefab-lib 1\nprefab\nname \"A\"\nentity 0\nparent none\ncomponent a text:\"B\"\nend\nend\n"
    );
    // Parsed nested prefabs instantiate identically to the source library.
    let nested = restored.get("aaa-nested").unwrap();
    assert_eq!(nested.len(), 8);
    let mut scene = Scene::new();
    let inst = restored
        .instantiate("aaa-nested", &mut scene, None, None)
        .unwrap();
    assert_eq!(scene.children(inst.map[&1]), &[inst.map[&2], inst.map[&4]]);
}

fn prefab_entry(name: &str) -> String {
    format!("prefab\nname \"{name}\"\nentity 0\nparent none\nend\nend\n")
}

#[test]
fn library_bad_text_is_rejected_strictly() {
    fn assert_bad(text: &str) {
        assert!(
            PrefabLibrary::from_text(text).is_err(),
            "expected library parse failure for {text:?}"
        );
    }
    let good = "trit-prefab-lib 1\nprefab\nname \"a\"\nentity 0\nparent none\nend\nend\n";
    assert!(PrefabLibrary::from_text(good).is_ok());

    // Header and empty/missing content.
    assert_bad("");
    assert_bad("\n");
    assert_bad("trit-prefab 1\n");
    assert_bad("trit-prefab-lib 2\n");
    assert_bad("trit-scene 1\n");
    assert_bad("trit-prefab-lib 1\n\n");
    assert_bad("trit-prefab-lib 1\ngarbage\n");
    assert_bad("trit-prefab-lib 1\nend\n");
    // Missing name / body / block terminator.
    assert_bad("trit-prefab-lib 1\nprefab\n");
    assert_bad("trit-prefab-lib 1\nprefab\nend\n");
    assert_bad("trit-prefab-lib 1\nprefab\nname \"a\"\n");
    assert_bad("trit-prefab-lib 1\nprefab\nname \"a\"\nentity 0\nparent none\nend\n");
    assert_bad("trit-prefab-lib 1\nprefab\nname \"a\"\nentity 0\nparent none\nend\nentity 1\nparent 5\nend\nend\n");
    // A second entity without the prefab-block terminator is still unterminated.
    assert_bad("trit-prefab-lib 1\nprefab\nname \"a\"\nentity 0\nparent none\nend\nentity 1\nparent 0\nend\n");
    // Bad prefab bodies.
    assert_bad("trit-prefab-lib 1\nprefab\nname \"\"\nentity 0\nparent none\nend\nend\n");
    assert_bad("trit-prefab-lib 1\nprefab\nname \"a\"\nentity 0\nparent none\ncomponent a nope\nend\nend\n");
    assert_bad("trit-prefab-lib 1\nprefab\nname \"a\"\nentity 1\nparent none\nend\nend\n");
    assert_bad("trit-prefab-lib 1\nprefab\nname \"a\"\nentity 0\nparent 0\nend\nend\n");
    assert_bad("trit-prefab-lib 1\nprefab\nname \"a\"\nentity 0\nparent none\nend\nend\nextra\n");
    // Duplicate and unsorted names.
    let duplicate = format!(
        "trit-prefab-lib 1\n{}{}",
        prefab_entry("a"),
        prefab_entry("a")
    );
    assert_bad(&duplicate);
    let unsorted = format!(
        "trit-prefab-lib 1\n{}{}",
        prefab_entry("b"),
        prefab_entry("a")
    );
    assert_bad(&unsorted);
    let mut sorted = format!(
        "trit-prefab-lib 1\n{}{}",
        prefab_entry("a"),
        prefab_entry("b")
    );
    assert!(PrefabLibrary::from_text(&sorted).is_ok());
    sorted.push('\n');
    assert_bad(&sorted);
    // Raw carriage returns are rejected.
    assert_bad(
        "trit-prefab-lib 1\r\nprefab\r\nname \"a\"\r\nentity 0\r\nparent none\r\nend\r\nend\r\n",
    );

    // Too many entries (limit + 1).
    let mut many = String::from("trit-prefab-lib 1\n");
    for index in 0..=MAX_PREFAB_LIBRARY_ENTRIES {
        many.push_str(&prefab_entry(&format!("p{index:05}")));
    }
    assert!(matches!(
        PrefabLibrary::from_text(&many),
        Err(SceneError::Parse { .. })
    ));
    // Exactly at the limit parses.
    let mut exact = String::from("trit-prefab-lib 1\n");
    for index in 0..MAX_PREFAB_LIBRARY_ENTRIES {
        exact.push_str(&prefab_entry(&format!("p{index:05}")));
    }
    let parsed = PrefabLibrary::from_text(&exact).unwrap();
    assert_eq!(parsed.len(), MAX_PREFAB_LIBRARY_ENTRIES);
    assert_eq!(parsed.to_text(), exact);

    // Oversized documents are rejected before parsing.
    let huge = "x".repeat(MAX_TEXT_BYTES + 1);
    assert!(matches!(
        PrefabLibrary::from_text(&huge),
        Err(SceneError::TextTooLarge { bytes, limit })
            if bytes == MAX_TEXT_BYTES + 1 && limit == MAX_TEXT_BYTES
    ));
}

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

fn temp_library_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "trit-scene-prefab-lib-{tag}-{}-{}",
        std::process::id(),
        TEMP_COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn library_save_and_load_are_atomic_and_strict() {
    let dir = temp_library_dir("save");
    let path = dir.join("library.trit");

    let mut library = PrefabLibrary::new();
    library.add(parent_prefab()).unwrap();
    library.add(child_prefab()).unwrap();
    library
        .add_nested("nested", "parenter", "turret", 1, None)
        .unwrap();
    library.save(&path).unwrap();
    let loaded = PrefabLibrary::load(&path).unwrap();
    assert_eq!(loaded, library);
    assert_eq!(loaded.to_text(), library.to_text());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), library.to_text());
    // The temporary file was renamed away; only the library file remains.
    let names: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, vec!["library.trit".to_owned()]);

    // Overwriting an existing file replaces it atomically.
    let mut updated = loaded;
    updated.add(singleton("solo")).unwrap();
    updated.save(&path).unwrap();
    assert_eq!(PrefabLibrary::load(&path).unwrap(), updated);
    assert_ne!(updated.to_text(), library.to_text());

    // Loading corrupted text fails strictly and leaves the file alone.
    std::fs::write(&path, "trit-prefab-lib 1\nnot a prefab\n").unwrap();
    assert!(PrefabLibrary::load(&path).is_err());
    // Missing and invalid paths are reported as I/O errors.
    let missing = dir.join("missing.trit");
    assert!(matches!(
        PrefabLibrary::load(&missing),
        Err(SceneError::Io(_))
    ));
    assert!(matches!(
        updated.save(dir.join("no-such-dir").join("library.trit")),
        Err(SceneError::Io(_))
    ));
    assert!(matches!(updated.save(&dir), Err(SceneError::Io(_))));

    std::fs::remove_dir_all(&dir).unwrap();
}
