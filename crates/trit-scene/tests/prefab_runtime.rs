use std::collections::BTreeMap;
use trit_scene::{
    ComponentValue, EntityId, NestedPrefabDef, NestedPrefabRef, Prefab, PrefabComponentOverride,
    PrefabEntity, PrefabInstanceRegistry, PrefabLibrary, PrefabOverrideKey, Scene, SceneError,
    SceneEvent, SceneLimits, Transform, MAX_NESTED_PREFAB_REFS, MAX_PREFAB_INSTANCES,
    MAX_PREFAB_NESTING_DEPTH, MAX_PREFAB_OVERRIDES_PER_REF, PREFAB_LIBRARY_HEADER,
    PREFAB_LIBRARY_HEADER_V2,
};

fn text(value: &str) -> ComponentValue {
    ComponentValue::Text(value.to_owned())
}

fn comps(pairs: &[(&str, ComponentValue)]) -> BTreeMap<String, ComponentValue> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_owned(), value.clone()))
        .collect()
}

fn transform_value(transform: Transform) -> ComponentValue {
    transform.to_component_value().unwrap()
}

fn singleton(name: &str) -> Prefab {
    Prefab {
        name: name.to_owned(),
        entities: vec![PrefabEntity {
            parent: None,
            components: comps(&[("name", text(name))]),
        }],
    }
}

/// Flat prefab:
/// ```text
/// 0 wheel root   name "wheel", spin 1, transform T(0,0,5)
/// 1 rim          parent 0, name "rim", meta 7
/// ```
fn wheel_prefab() -> Prefab {
    Prefab {
        name: "wheel".to_owned(),
        entities: vec![
            PrefabEntity {
                parent: None,
                components: comps(&[
                    ("name", text("wheel")),
                    ("spin", ComponentValue::Int(1)),
                    (
                        "transform",
                        transform_value(Transform::from_translation([0, 0, 5])),
                    ),
                ]),
            },
            PrefabEntity {
                parent: Some(0),
                components: comps(&[("name", text("rim")), ("meta", ComponentValue::Int(7))]),
            },
        ],
    }
}

/// Base prefab for the nested "car" definition:
/// ```text
/// 0 car root     name "car", hp 100, transform T(10,0,0)
/// 1 mount        parent 0, name "mount"
/// 2 spare        parent 0, name "spare"
/// ```
fn car_base() -> Prefab {
    Prefab {
        name: "car".to_owned(),
        entities: vec![
            PrefabEntity {
                parent: None,
                components: comps(&[
                    ("name", text("car")),
                    ("hp", ComponentValue::Int(100)),
                    (
                        "transform",
                        transform_value(Transform::from_translation([10, 0, 0])),
                    ),
                ]),
            },
            PrefabEntity {
                parent: Some(0),
                components: comps(&[("name", text("mount"))]),
            },
            PrefabEntity {
                parent: Some(0),
                components: comps(&[("name", text("spare"))]),
            },
        ],
    }
}

/// References of the nested "car": one wheel with a root override and two
/// component overrides under "mount", plus one plain wheel under the root.
fn car_refs() -> Vec<NestedPrefabRef> {
    vec![
        NestedPrefabRef::new(1, "wheel")
            .with_root_override(Transform::from_translation([0, 1, 2]))
            .with_override(0, "spin", ComponentValue::Int(9))
            .with_override(1, "meta", ComponentValue::Int(42)),
        NestedPrefabRef::new(0, "wheel"),
    ]
}

fn car_library() -> PrefabLibrary {
    let mut library = PrefabLibrary::new();
    library.add(wheel_prefab()).unwrap();
    library
        .define_nested("car", car_base(), car_refs())
        .unwrap();
    library
}

fn assert_bad_library(source: &str) {
    assert!(
        PrefabLibrary::from_text(source).is_err(),
        "expected library parse failure for {source:?}"
    );
}

#[test]
fn nested_definitions_stay_unflattened_expand_recursively_and_instantiate() {
    let mut library = car_library();
    // The nested entry stores the definition, not the flattened wheel copies.
    assert_eq!(library.len(), 2);
    assert_eq!(library.names(), vec!["car", "wheel"]);
    assert!(library.get("car").is_none());
    assert_eq!(library.get("wheel"), Some(&wheel_prefab()));
    let def = library.nested("car").unwrap();
    assert_eq!(def.name(), "car");
    assert_eq!(def.base().len(), 3);
    assert_eq!(def.instances().len(), 2);
    assert_eq!(def.instances()[0].overrides_len(), 2);
    assert_eq!(library.iter().count(), 1);
    assert_eq!(library.nested_iter().count(), 1);
    assert!(library.contains("car"));
    assert!(library.nested("wheel").is_none());

    let expanded = library.expand("car").unwrap();
    assert_eq!(expanded.name(), "car");
    assert_eq!(expanded.len(), 7);
    let parents: Vec<Option<u32>> = (0..7u32)
        .map(|local| expanded.entity(local).unwrap().parent())
        .collect();
    assert_eq!(
        parents,
        vec![None, Some(0), Some(0), Some(1), Some(3), Some(0), Some(5)]
    );
    let names: Vec<Option<&str>> = (0..7u32)
        .map(|local| {
            expanded
                .entity(local)
                .and_then(|entity| entity.component("name"))
                .and_then(ComponentValue::as_str)
        })
        .collect();
    assert_eq!(
        names,
        vec![
            Some("car"),
            Some("mount"),
            Some("spare"),
            Some("wheel"),
            Some("rim"),
            Some("wheel"),
            Some("rim")
        ]
    );
    // Root override and component overrides of the first reference.
    let nested_root = expanded.entity(3).unwrap();
    assert_eq!(
        nested_root.component("transform"),
        Some(&transform_value(Transform::from_translation([0, 1, 2])))
    );
    assert_eq!(nested_root.component("spin"), Some(&ComponentValue::Int(9)));
    assert_eq!(
        expanded.entity(4).unwrap().component("meta"),
        Some(&ComponentValue::Int(42))
    );
    // Second reference is untouched by the first reference's overrides.
    let second_root = expanded.entity(5).unwrap();
    assert_eq!(
        second_root.component("transform"),
        Some(&transform_value(Transform::from_translation([0, 0, 5])))
    );
    assert_eq!(second_root.component("spin"), Some(&ComponentValue::Int(1)));
    assert_eq!(
        expanded.entity(6).unwrap().component("meta"),
        Some(&ComponentValue::Int(7))
    );
    // Root base entities keep their components.
    assert_eq!(
        expanded.root().component("hp"),
        Some(&ComponentValue::Int(100))
    );

    // Multi-level nesting: fleet -> car -> wheel.
    library
        .define_nested(
            "fleet",
            singleton("fleet"),
            vec![NestedPrefabRef::new(0, "car")],
        )
        .unwrap();
    let fleet = library.expand("fleet").unwrap();
    assert_eq!(fleet.len(), 8);
    let fleet_parents: Vec<Option<u32>> = (0..8u32)
        .map(|local| fleet.entity(local).unwrap().parent())
        .collect();
    assert_eq!(
        fleet_parents,
        vec![
            None,
            Some(0),
            Some(1),
            Some(1),
            Some(2),
            Some(4),
            Some(1),
            Some(6)
        ]
    );
    assert_eq!(
        library
            .expand("fleet")
            .unwrap()
            .entity(5)
            .unwrap()
            .component("meta"),
        Some(&ComponentValue::Int(42))
    );

    // Instantiation resolves nested definitions and matches instantiating the
    // expanded prefab directly (mapping, scene text and events).
    let mut via_library = Scene::new();
    let anchor = via_library.spawn_named("anchor").unwrap();
    via_library.drain_events().for_each(drop);
    let nested_instance = library
        .instantiate("car", &mut via_library, Some(anchor), None)
        .unwrap();
    assert_eq!(nested_instance.len(), 7);
    assert_eq!(
        nested_instance.map.keys().copied().collect::<Vec<_>>(),
        (0..7u32).collect::<Vec<_>>()
    );
    assert_eq!(via_library.parent(nested_instance.root), Some(anchor));
    assert_eq!(
        via_library
            .world_transform(nested_instance.map[&4])
            .unwrap()
            .translation,
        [10, 1, 2]
    );
    assert_eq!(
        via_library
            .world_transform(nested_instance.map[&6])
            .unwrap()
            .translation,
        [10, 0, 5]
    );
    let mut direct_scene = Scene::new();
    let direct_anchor = direct_scene.spawn_named("anchor").unwrap();
    direct_scene.drain_events().for_each(drop);
    let direct_instance = library
        .expand("car")
        .unwrap()
        .instantiate_at(&mut direct_scene, Some(direct_anchor), None)
        .unwrap();
    assert_eq!(nested_instance, direct_instance);
    assert_eq!(via_library.to_text(), direct_scene.to_text());
    assert_eq!(via_library.events(), direct_scene.events());

    // References are resolved fresh: updating the referenced wheel prefab is
    // observed by the next expansion without touching the "car" definition.
    let mut updated_wheel = wheel_prefab();
    updated_wheel.entities[0]
        .components
        .insert("spin".to_owned(), ComponentValue::Int(2));
    library.replace(updated_wheel).unwrap();
    let expanded_after = library.expand("car").unwrap();
    assert_eq!(
        expanded_after.entity(3).unwrap().component("spin"),
        Some(&ComponentValue::Int(9)),
        "definition-level override still wins over the updated wheel"
    );
    assert_eq!(
        expanded_after.entity(5).unwrap().component("spin"),
        Some(&ComponentValue::Int(2)),
        "plain reference sees the updated wheel"
    );
    assert_eq!(library.nested("car").unwrap().instances().len(), 2);
}

#[test]
fn nested_library_text_v2_roundtrips_with_forward_refs_and_flat_stays_v1() {
    // Flat-only library stays byte-identical to version 1 text.
    let mut flat = PrefabLibrary::new();
    flat.add(wheel_prefab()).unwrap();
    let flat_text = flat.to_text();
    assert!(flat_text.starts_with("trit-prefab-lib 1\nprefab\n"));
    assert_eq!(
        PrefabLibrary::from_text(&flat_text).unwrap().to_text(),
        flat_text
    );

    let library = car_library();
    let text = library.to_text();
    assert!(text.starts_with("trit-prefab-lib 2\n"));
    assert_eq!(text, library.to_text());
    assert_eq!(text, library.try_to_text().unwrap());
    assert!(text.contains("nested\nname \"car\"\nbase\nname \"car\"\nentity 0\n"));
    assert!(text.contains("instance 1 \"wheel\" map{"));
    assert!(text.contains(
        "override 0 spin int:9\noverride 1 meta int:42\ninstance 0 \"wheel\" none\nend\n"
    ));
    assert!(text.ends_with("prefab\nname \"wheel\"\nentity 0\nparent none\ncomponent name text:\"wheel\"\ncomponent spin int:1\ncomponent transform map{\"rotation_q30\":list[int:0,int:0,int:0,int:1073741824],\"scale_q16\":list[int:65536,int:65536,int:65536],\"translation_mm\":vec3i(0,0,5)}\nend\nentity 1\nparent 0\ncomponent meta int:7\ncomponent name text:\"rim\"\nend\nend\n"));

    let restored = PrefabLibrary::from_text(&text).unwrap();
    assert_eq!(restored, library);
    assert_eq!(restored.to_text(), text);
    assert_eq!(
        restored.expand("car").unwrap(),
        library.expand("car").unwrap()
    );
    // Missing final newline is accepted and canonicalized.
    assert_eq!(
        PrefabLibrary::from_text(text.strip_suffix('\n').unwrap())
            .unwrap()
            .to_text(),
        text
    );

    // Version 2 allows forward references in name order: "aaa" references
    // "zzz" which is written after it.
    let forward = concat!(
        "trit-prefab-lib 2\n",
        "nested\n",
        "name \"aaa\"\n",
        "base\n",
        "name \"aaa\"\n",
        "entity 0\n",
        "parent none\n",
        "end\n",
        "end\n",
        "instance 0 \"zzz\" none\n",
        "end\n",
        "prefab\n",
        "name \"zzz\"\n",
        "entity 0\n",
        "parent none\n",
        "end\n",
        "end\n"
    );
    let parsed = PrefabLibrary::from_text(forward).unwrap();
    assert_eq!(parsed.names(), vec!["aaa", "zzz"]);
    assert_eq!(parsed.to_text(), forward);
    let expanded = parsed.expand("aaa").unwrap();
    assert_eq!(expanded.len(), 2);
    assert_eq!(expanded.entity(1).unwrap().parent(), Some(0));
    let mut scene = Scene::new();
    let instance = parsed.instantiate("aaa", &mut scene, None, None).unwrap();
    assert_eq!(instance.len(), 2);
    assert_eq!(scene.parent(instance.map[&1]), Some(instance.root));

    // Replacing and removing nested definitions changes the header back once
    // no nested definitions remain.
    let mut editable = car_library();
    assert!(editable.remove_nested("car").is_some());
    assert!(editable.nested("car").is_none());
    assert_eq!(editable.names(), vec!["wheel"]);
    assert!(editable.to_text().starts_with("trit-prefab-lib 1\n"));
    assert!(editable.remove_nested("car").is_none());
    editable.set_nested("car", car_base(), car_refs()).unwrap();
    assert!(editable.to_text().starts_with("trit-prefab-lib 2\n"));
    assert_eq!(editable.to_text(), car_library().to_text());

    // Constants stay exported and canonical.
    assert_eq!(PREFAB_LIBRARY_HEADER, "trit-prefab-lib 1");
    assert_eq!(PREFAB_LIBRARY_HEADER_V2, "trit-prefab-lib 2");
}

#[test]
fn nested_library_bad_v2_text_is_rejected_strictly() {
    // Version 2 requires at least one nested entry; flat-only is version 1.
    assert_bad_library("trit-prefab-lib 2\n");
    assert_bad_library("trit-prefab-lib 2\nprefab\nname \"a\"\nentity 0\nparent none\nend\nend\n");
    // Version 1 cannot contain nested blocks.
    assert_bad_library(
        "trit-prefab-lib 1\nnested\nname \"a\"\nbase\nname \"a\"\nentity 0\nparent none\nend\nend\nend\n",
    );
    // Unterminated nested block.
    assert_bad_library(
        "trit-prefab-lib 2\nnested\nname \"a\"\nbase\nname \"a\"\nentity 0\nparent none\nend\nend\n",
    );
    // Missing base line / missing name line.
    assert_bad_library("trit-prefab-lib 2\nnested\nname \"a\"\nend\n");
    assert_bad_library(
        "trit-prefab-lib 2\nnested\nbase\nname \"a\"\nentity 0\nparent none\nend\nend\nend\n",
    );
    // Base prefab name must match the definition name.
    assert_bad_library(
        "trit-prefab-lib 2\nnested\nname \"a\"\nbase\nname \"b\"\nentity 0\nparent none\nend\nend\nend\n",
    );
    // Unknown referenced prefab.
    assert_bad_library(
        "trit-prefab-lib 2\nnested\nname \"a\"\nbase\nname \"a\"\nentity 0\nparent none\nend\nend\ninstance 0 \"ghost\" none\nend\n",
    );
    // Direct and indirect cycles written in text.
    assert_bad_library(
        "trit-prefab-lib 2\nnested\nname \"a\"\nbase\nname \"a\"\nentity 0\nparent none\nend\nend\ninstance 0 \"a\" none\nend\n",
    );
    let cyclic = concat!(
        "trit-prefab-lib 2\n",
        "nested\nname \"a\"\nbase\nname \"a\"\nentity 0\nparent none\nend\nend\n",
        "instance 0 \"b\" none\nend\n",
        "nested\nname \"b\"\nbase\nname \"b\"\nentity 0\nparent none\nend\nend\n",
        "instance 0 \"a\" none\nend\n"
    );
    assert_bad_library(cyclic);
    // Override before instance.
    assert_bad_library(
        "trit-prefab-lib 2\nnested\nname \"a\"\nbase\nname \"a\"\nentity 0\nparent none\nend\nend\noverride 0 x int:1\nend\n",
    );
    // Invalid instance lines.
    let nested_with_instance = |instance_line: &str| {
        format!(
            "trit-prefab-lib 2\nnested\nname \"a\"\nbase\nname \"a\"\nentity 0\nparent none\nend\nend\n{instance_line}\nend\nprefab\nname \"z\"\nentity 0\nparent none\nend\nend\n"
        )
    };
    for line in [
        "instance 0 \"z\"",
        "instance 0 \"z\" ",
        "instance 0 \"z\" none extra",
        "instance 01 \"z\" none",
        "instance 0 \"\" none",
        "instance 0 \"bad\\nname\" none",
        "instance 0 \"z\" int:1",
        "instance 0 \"z\" map{\"a\":int:1}",
        "instance 0 z none",
        "instance 4294967296 \"z\" none",
        "instance 0 \"z\" none\"",
    ] {
        assert_bad_library(&nested_with_instance(line));
    }
    // Invalid override lines and ordering.
    for line in [
        "instance 0 \"z\" none\noverride 0 Bad int:1",
        "instance 0 \"z\" none\noverride 0 x nope",
        "instance 0 \"z\" none\noverride 01 x int:1",
        "instance 0 \"z\" none\noverride 0 x int:1\noverride 0 x int:2",
        "instance 0 \"z\" none\noverride 1 y int:1\noverride 0 x int:1",
        "instance 0 \"z\" none\noverride 5 x int:1",
        "instance 0 \"z\" none\noverride 0 x",
    ] {
        assert_bad_library(&nested_with_instance(line));
    }
    // Invalid base prefab body inside nested block.
    assert_bad_library(
        "trit-prefab-lib 2\nnested\nname \"a\"\nbase\nname \"a\"\nentity 0\nparent none\ncomponent x nope\nend\nend\nend\n",
    );
    // Duplicate and unsorted names across kinds.
    let nested_entry = |name: &str| {
        format!(
            "nested\nname \"{name}\"\nbase\nname \"{name}\"\nentity 0\nparent none\nend\nend\nend\n"
        )
    };
    let prefab_entry =
        |name: &str| format!("prefab\nname \"{name}\"\nentity 0\nparent none\nend\nend\n");
    assert_bad_library(&format!(
        "trit-prefab-lib 2\n{}{}",
        nested_entry("a"),
        prefab_entry("a")
    ));
    assert_bad_library(&format!(
        "trit-prefab-lib 2\n{}{}",
        prefab_entry("a"),
        nested_entry("a")
    ));
    assert_bad_library(&format!(
        "trit-prefab-lib 2\n{}{}",
        prefab_entry("b"),
        nested_entry("a")
    ));
    // Valid mixed ordering parses and roundtrips.
    let mixed = format!(
        "trit-prefab-lib 2\n{}{}",
        nested_entry("a"),
        prefab_entry("b")
    );
    let parsed = PrefabLibrary::from_text(&mixed).unwrap();
    assert_eq!(parsed.names(), vec!["a", "b"]);
    assert_eq!(parsed.to_text(), mixed);
    // Unknown field, trailing data, blank lines and CRLF are rejected.
    assert_bad_library(
        "trit-prefab-lib 2\nnested\nname \"a\"\nbase\nname \"a\"\nentity 0\nparent none\nend\nend\nbogus\nend\n",
    );
    assert_bad_library(&format!("trit-prefab-lib 2\n{}extra\n", nested_entry("a")));
    assert_bad_library(&format!("trit-prefab-lib 2\n{}\n", nested_entry("a")));
    assert_bad_library(&mixed.replace('\n', "\r\n"));
}

#[test]
fn nested_library_validation_rejects_unknown_refs_cycles_depth_overrides_and_limits() {
    let mut library = PrefabLibrary::new();
    library.add(singleton("base")).unwrap();
    library.add(wheel_prefab()).unwrap();

    // Unknown reference.
    let err = library
        .define_nested(
            "lost",
            singleton("lost"),
            vec![NestedPrefabRef::new(0, "missing")],
        )
        .unwrap_err();
    assert!(matches!(err, SceneError::InvalidPrefab(_)));
    let message = err.to_string();
    assert!(message.contains("missing"));
    assert!(message.contains("not in the library"));
    assert!(!library.contains("lost"));

    // Direct self reference is rejected by local validation.
    let err = library
        .define_nested(
            "selfy",
            singleton("selfy"),
            vec![NestedPrefabRef::new(0, "selfy")],
        )
        .unwrap_err();
    assert!(matches!(err, SceneError::InvalidPrefab(_)));
    assert!(err.to_string().contains("cannot reference itself"));

    // Indirect cycle: a -> base, b -> a, then replacing a with a -> b fails
    // atomically.
    library
        .define_nested("a", singleton("a"), vec![NestedPrefabRef::new(0, "base")])
        .unwrap();
    library
        .define_nested("b", singleton("b"), vec![NestedPrefabRef::new(0, "a")])
        .unwrap();
    let before = library.to_text();
    let err = library
        .set_nested("a", singleton("a"), vec![NestedPrefabRef::new(0, "b")])
        .unwrap_err();
    assert!(matches!(err, SceneError::InvalidPrefab(_)));
    assert!(err.to_string().contains("cycle"));
    assert_eq!(library.to_text(), before);
    assert_eq!(library.nested("a").unwrap().instances()[0].prefab, "base");
    assert_eq!(library.expand("b").unwrap().len(), 3);

    // Duplicate names across kinds are rejected without mutation.
    assert!(matches!(
        library.define_nested("base", singleton("base"), Vec::new()),
        Err(SceneError::InvalidPrefab(_))
    ));
    assert_eq!(library.to_text(), before);
    assert!(matches!(
        library.add(singleton("a")),
        Err(SceneError::InvalidPrefab(_))
    ));

    // parent_local outside the base prefab.
    assert!(matches!(
        NestedPrefabDef::new(
            "bad-parent",
            singleton("bad-parent"),
            vec![NestedPrefabRef::new(1, "base")]
        ),
        Err(SceneError::InvalidPrefab(_))
    ));
    // base.name mismatching the definition name via literal construction.
    let mismatched = NestedPrefabDef {
        name: "wanted".to_owned(),
        base: singleton("actual"),
        instances: Vec::new(),
    };
    assert!(matches!(
        library.add_nested_def(mismatched),
        Err(SceneError::InvalidPrefab(_))
    ));
    // Override local id outside the referenced prefab's expanded space.
    let err = library
        .define_nested(
            "oob",
            singleton("oob"),
            vec![NestedPrefabRef::new(0, "wheel").with_override(2, "x", ComponentValue::Int(1))],
        )
        .unwrap_err();
    assert!(matches!(err, SceneError::InvalidPrefab(_)));
    assert!(err.to_string().contains("override local id 2"));
    assert!(!library.contains("oob"));
    // Overrides built through the helper are sorted and canonical.
    let sorted_ref = NestedPrefabRef::new(0, "wheel")
        .with_override(1, "z", ComponentValue::Int(2))
        .with_override(1, "a", ComponentValue::Int(1))
        .with_override(0, "m", ComponentValue::Int(0))
        .with_override(1, "z", ComponentValue::Int(3));
    let keys: Vec<(u32, &str)> = sorted_ref
        .overrides
        .iter()
        .map(|entry| (entry.local, entry.component.as_str()))
        .collect();
    assert_eq!(keys, vec![(0, "m"), (1, "a"), (1, "z")]);
    assert_eq!(sorted_ref.overrides[2].value, ComponentValue::Int(3));

    // Unsorted / duplicate overrides in a literal are rejected.
    let unsorted = NestedPrefabRef {
        parent_local: 0,
        prefab: "wheel".to_owned(),
        root_local_override: None,
        overrides: vec![
            PrefabComponentOverride::new(1, "meta", ComponentValue::Int(1)),
            PrefabComponentOverride::new(0, "spin", ComponentValue::Int(2)),
        ],
    };
    assert!(matches!(
        NestedPrefabDef::new("unsorted", singleton("unsorted"), vec![unsorted]),
        Err(SceneError::InvalidPrefab(_))
    ));
    // Invalid component name and value in an override.
    assert!(matches!(
        NestedPrefabDef::new(
            "bad-name",
            singleton("bad-name"),
            vec![NestedPrefabRef::new(0, "wheel").with_override(0, "Bad", ComponentValue::Null)]
        ),
        Err(SceneError::InvalidComponentName(_))
    ));
    assert!(matches!(
        NestedPrefabDef::new(
            "bad-value",
            singleton("bad-value"),
            vec![NestedPrefabRef::new(0, "wheel").with_override(
                0,
                "x",
                ComponentValue::Float(f64::NAN)
            )]
        ),
        Err(SceneError::InvalidComponentValue(_))
    ));
    // Invalid root override transform (non-positive scale).
    let bad_transform = Transform::identity().with_scale_q16([0, 1, 1]);
    assert!(matches!(
        NestedPrefabDef::new(
            "bad-transform",
            singleton("bad-transform"),
            vec![NestedPrefabRef::new(0, "wheel").with_root_override(bad_transform)]
        ),
        Err(SceneError::InvalidTransform(_))
    ));
    // Invalid referenced prefab name.
    assert!(matches!(
        NestedPrefabDef::new(
            "bad-ref-name",
            singleton("bad-ref-name"),
            vec![NestedPrefabRef::new(0, "bad\nname")]
        ),
        Err(SceneError::InvalidPrefabName(_))
    ));

    // Too many references in one definition.
    let too_many_refs: Vec<NestedPrefabRef> = (0..=MAX_NESTED_PREFAB_REFS)
        .map(|_| NestedPrefabRef::new(0, "base"))
        .collect();
    assert_eq!(
        NestedPrefabDef::new("many", singleton("many"), too_many_refs).unwrap_err(),
        SceneError::LimitExceeded {
            what: "nested prefab refs",
            limit: MAX_NESTED_PREFAB_REFS
        }
    );
    // Too many overrides on one reference.
    let mut heavy_ref = NestedPrefabRef::new(0, "base");
    for index in 0..=MAX_PREFAB_OVERRIDES_PER_REF {
        heavy_ref =
            heavy_ref.with_override(0, &format!("c{index}"), ComponentValue::Int(index as i64));
    }
    assert_eq!(
        NestedPrefabDef::new("heavy", singleton("heavy"), vec![heavy_ref]).unwrap_err(),
        SceneError::LimitExceeded {
            what: "prefab overrides",
            limit: MAX_PREFAB_OVERRIDES_PER_REF
        }
    );

    // Nesting depth: a chain of MAX_PREFAB_NESTING_DEPTH nested definitions
    // succeeds; one more level fails without changing the library.
    let mut depth_library = PrefabLibrary::new();
    depth_library.add(singleton("d0")).unwrap();
    for level in 1..=MAX_PREFAB_NESTING_DEPTH {
        let name = format!("d{level}");
        depth_library
            .define_nested(
                &name,
                singleton(&name),
                vec![NestedPrefabRef::new(0, format!("d{}", level - 1))],
            )
            .unwrap();
    }
    let deepest = format!("d{MAX_PREFAB_NESTING_DEPTH}");
    assert_eq!(
        depth_library.expand(&deepest).unwrap().len(),
        MAX_PREFAB_NESTING_DEPTH + 1
    );
    let overflow = format!("d{}", MAX_PREFAB_NESTING_DEPTH + 1);
    let before_depth = depth_library.len();
    assert_eq!(
        depth_library
            .define_nested(
                &overflow,
                singleton(&overflow),
                vec![NestedPrefabRef::new(0, deepest)]
            )
            .unwrap_err(),
        SceneError::LimitExceeded {
            what: "prefab nesting depth",
            limit: MAX_PREFAB_NESTING_DEPTH
        }
    );
    assert_eq!(depth_library.len(), before_depth);
    assert!(!depth_library.contains(&overflow));

    // Expanded hierarchy depth still follows the prefab hierarchy limit.
    let deep_base = Prefab {
        name: "deep-base".to_owned(),
        entities: (0..=64)
            .map(|index| PrefabEntity {
                parent: if index == 0 {
                    None
                } else {
                    Some(index as u32 - 1)
                },
                components: BTreeMap::new(),
            })
            .collect(),
    };
    assert_eq!(deep_base.len(), 65);
    let mut hierarchy_library = PrefabLibrary::new();
    hierarchy_library.add(deep_base).unwrap();
    let err = hierarchy_library
        .define_nested(
            "deep-nested",
            singleton("deep-nested"),
            vec![NestedPrefabRef::new(0, "deep-base")],
        )
        .unwrap_err();
    assert_eq!(
        err,
        SceneError::HierarchyDepthExceeded {
            limit: trit_scene::MAX_HIERARCHY_DEPTH
        }
    );
    assert!(!hierarchy_library.contains("deep-nested"));

    // Failed validations never mutated the original library.
    assert_eq!(library.to_text(), before);
}

#[test]
fn registry_instantiate_tracks_mapping_enforces_limits_and_errors_are_atomic() {
    let library = car_library();
    let mut scene = Scene::new();
    let anchor = scene.spawn_named("anchor").unwrap();
    scene.drain_events().for_each(drop);
    let mut registry = PrefabInstanceRegistry::new();
    assert_eq!(registry, PrefabInstanceRegistry::default());
    assert!(registry.is_empty());
    assert_eq!(registry.len(), 0);
    assert!(registry.instances().is_empty());
    assert_eq!(registry.get(1), None);

    let tracked = registry
        .instantiate(&library, "car", &mut scene, Some(anchor), None)
        .unwrap();
    assert_eq!(tracked.instance_id, 1);
    assert_eq!(tracked.prefab_name, "car");
    assert_eq!(tracked.root, tracked.mapping[&0]);
    assert_eq!(tracked.len(), 7);
    assert!(!tracked.is_empty());
    assert_eq!(tracked.entity(3), Some(tracked.mapping[&3]));
    assert_eq!(tracked.entity(99), None);
    assert_eq!(tracked.parent, Some(anchor));
    assert!(tracked.overrides.is_empty());
    assert!(tracked.root_transform_override.is_none());
    assert_eq!(registry.len(), 1);
    assert!(registry.contains(1));
    assert_eq!(registry.instance_ids(), vec![1]);
    assert_eq!(registry.get(1), Some(&tracked));
    assert_eq!(registry.instances(), vec![&tracked]);
    assert_eq!(registry.overrides(1), Some(&BTreeMap::new()));
    assert_eq!(registry.baseline(1).unwrap().len(), 7);
    assert_eq!(registry.baseline(99), None);

    // Scene hierarchy and mapping agree.
    assert_eq!(scene.parent(tracked.root), Some(anchor));
    assert_eq!(
        scene.children(tracked.mapping[&0]),
        &[
            tracked.mapping[&1],
            tracked.mapping[&2],
            tracked.mapping[&5]
        ]
    );
    assert_eq!(scene.children(tracked.mapping[&1]), &[tracked.mapping[&3]]);
    assert_eq!(scene.children(tracked.mapping[&3]), &[tracked.mapping[&4]]);
    assert_eq!(scene.children(tracked.mapping[&5]), &[tracked.mapping[&6]]);

    // Second instance at the scene root is independent and gets the next id.
    let second = registry
        .instantiate(&library, "car", &mut scene, None, None)
        .unwrap();
    assert_eq!(second.instance_id, 2);
    assert_eq!(scene.parent(second.root), None);
    assert!(second
        .mapping
        .values()
        .all(|id| !tracked.mapping.values().any(|other| other == id)));

    // Failed instantiation is atomic and consumes no id.
    let before_text = scene.to_text();
    let before_events = scene.events();
    let before_next = scene.next_id();
    let before_registry = registry.clone();
    let err = registry
        .instantiate(&library, "ghost", &mut scene, None, None)
        .unwrap_err();
    assert!(matches!(err, SceneError::InvalidPrefab(_)));
    let message = err.to_string();
    assert!(message.contains("ghost"));
    assert!(message.contains("not in the library"));
    assert_eq!(
        registry
            .instantiate(&library, "car", &mut scene, Some(EntityId(999)), None)
            .unwrap_err(),
        SceneError::EntityNotFound(EntityId(999))
    );
    let bad_override = Transform::identity().with_scale_q16([0, 1, 1]);
    assert!(matches!(
        registry
            .instantiate(&library, "car", &mut scene, None, Some(bad_override))
            .unwrap_err(),
        SceneError::InvalidTransform(_)
    ));
    assert_eq!(scene.to_text(), before_text);
    assert_eq!(scene.events(), before_events);
    assert_eq!(scene.next_id(), before_next);
    assert_eq!(registry, before_registry);
    // The next successful instance continues at id 3.
    let third = registry
        .instantiate(&library, "car", &mut scene, None, None)
        .unwrap();
    assert_eq!(third.instance_id, 3);

    // Instance count limit.
    let mut small_library = PrefabLibrary::new();
    small_library.add(singleton("dot")).unwrap();
    let mut limit_scene = Scene::new();
    let mut limit_registry = PrefabInstanceRegistry::new();
    for index in 0..MAX_PREFAB_INSTANCES {
        let instance = limit_registry
            .instantiate(&small_library, "dot", &mut limit_scene, None, None)
            .unwrap();
        assert_eq!(instance.instance_id, index as u64 + 1);
    }
    assert_eq!(limit_registry.len(), MAX_PREFAB_INSTANCES);
    let scene_before = limit_scene.to_text();
    let registry_before = limit_registry.clone();
    assert_eq!(
        limit_registry
            .instantiate(&small_library, "dot", &mut limit_scene, None, None)
            .unwrap_err(),
        SceneError::LimitExceeded {
            what: "prefab instances",
            limit: MAX_PREFAB_INSTANCES
        }
    );
    assert_eq!(limit_scene.to_text(), scene_before);
    assert_eq!(limit_registry, registry_before);
}

#[test]
fn registry_set_and_clear_overrides_update_scene_and_restore_baseline() {
    let library = car_library();
    let mut scene = Scene::new();
    let mut registry = PrefabInstanceRegistry::new();
    let root_override = Transform::from_translation([50, 0, 0]);
    let tracked = registry
        .instantiate(&library, "car", &mut scene, None, Some(root_override))
        .unwrap();
    let id = tracked.instance_id;
    let root = tracked.root;
    let rim = tracked.mapping[&4];
    let spare = tracked.mapping[&2];
    assert_eq!(scene.transform(root).unwrap(), root_override);
    assert_eq!(scene.name(rim), Some("rim"));
    assert_eq!(
        scene.get_component(rim, "meta").unwrap(),
        Some(&ComponentValue::Int(42))
    );

    // Override an existing component on a nested entity.
    registry
        .set_override(id, 4, "meta", ComponentValue::Int(100), &mut scene)
        .unwrap();
    assert_eq!(
        scene.get_component(rim, "meta").unwrap(),
        Some(&ComponentValue::Int(100))
    );
    // Add an extra component not present in the prefab.
    registry
        .set_override(id, 2, "extra", text("hello"), &mut scene)
        .unwrap();
    assert_eq!(
        scene.get_component(spare, "extra").unwrap(),
        Some(&text("hello"))
    );
    // Override the root transform (wins over the instantiate-time override).
    let new_transform = Transform::from_translation([1, 2, 3]);
    registry
        .set_override(
            id,
            0,
            "transform",
            transform_value(new_transform),
            &mut scene,
        )
        .unwrap();
    assert_eq!(scene.transform(root).unwrap(), new_transform);
    let overrides = registry.overrides(id).unwrap();
    assert_eq!(overrides.len(), 3);
    assert_eq!(
        overrides.get(&PrefabOverrideKey::new(4, "meta")),
        Some(&ComponentValue::Int(100))
    );
    assert_eq!(
        overrides.get(&PrefabOverrideKey::new(2, "extra")),
        Some(&text("hello"))
    );
    assert_eq!(
        overrides.get(&PrefabOverrideKey::new(0, "transform")),
        Some(&transform_value(new_transform))
    );
    assert_eq!(registry.overrides(99), None);

    // Failed set_override calls are atomic: no scene change, no recorded
    // override, no event.
    let before_text = scene.to_text();
    let before_overrides = overrides.clone();
    let before_events = scene.events();
    assert_eq!(
        registry.set_override(99, 0, "x", ComponentValue::Null, &mut scene),
        Err(SceneError::UnknownInstance(99))
    );
    assert!(matches!(
        registry.set_override(id, 99, "x", ComponentValue::Null, &mut scene),
        Err(SceneError::InvalidPrefab(_))
    ));
    assert!(matches!(
        registry.set_override(id, 0, "Bad", ComponentValue::Null, &mut scene),
        Err(SceneError::InvalidComponentName(_))
    ));
    assert!(matches!(
        registry.set_override(id, 0, "x", ComponentValue::Float(f64::NAN), &mut scene),
        Err(SceneError::InvalidComponentValue(_))
    ));
    assert_eq!(scene.to_text(), before_text);
    assert_eq!(scene.events(), before_events);
    assert_eq!(registry.overrides(id).unwrap(), &before_overrides);

    // Clearing an extra-component override removes it from the scene.
    assert!(registry.clear_override(id, 2, "extra", &mut scene).unwrap());
    assert!(scene.get_component(spare, "extra").unwrap().is_none());
    assert!(!registry
        .overrides(id)
        .unwrap()
        .contains_key(&PrefabOverrideKey::new(2, "extra")));
    // Clearing again reports false and leaves the scene untouched.
    let before_text = scene.to_text();
    assert!(!registry.clear_override(id, 2, "extra", &mut scene).unwrap());
    assert_eq!(scene.to_text(), before_text);

    // Clearing an existing-component override restores the baseline value
    // (42 comes from the nested reference override baked into the expansion).
    assert!(registry.clear_override(id, 4, "meta", &mut scene).unwrap());
    assert_eq!(
        scene.get_component(rim, "meta").unwrap(),
        Some(&ComponentValue::Int(42))
    );
    // Clearing the root transform override restores the baseline, which is
    // the instantiate-time root override.
    assert!(registry
        .clear_override(id, 0, "transform", &mut scene)
        .unwrap());
    assert_eq!(scene.transform(root).unwrap(), root_override);
    assert!(registry.overrides(id).unwrap().is_empty());

    // clear_override error cases.
    assert_eq!(
        registry.clear_override(99, 0, "x", &mut scene),
        Err(SceneError::UnknownInstance(99))
    );
    assert!(matches!(
        registry.clear_override(id, 99, "x", &mut scene),
        Err(SceneError::InvalidPrefab(_))
    ));
    assert!(matches!(
        registry.clear_override(id, 0, "Bad", &mut scene),
        Err(SceneError::InvalidComponentName(_))
    ));
    // Entity removed from the scene externally: writing the override fails
    // with EntityNotFound and records nothing.
    assert!(scene.despawn(rim));
    let overrides_before = registry.overrides(id).unwrap().clone();
    assert_eq!(
        registry
            .set_override(id, 4, "meta", ComponentValue::Int(5), &mut scene)
            .unwrap_err(),
        SceneError::EntityNotFound(rim)
    );
    assert_eq!(registry.overrides(id).unwrap(), &overrides_before);
}

#[test]
fn registry_remove_instance_only_stops_tracking() {
    let mut library = PrefabLibrary::new();
    library.add(wheel_prefab()).unwrap();
    let mut scene = Scene::new();
    let mut registry = PrefabInstanceRegistry::new();
    let tracked = registry
        .instantiate(&library, "wheel", &mut scene, None, None)
        .unwrap();
    registry
        .set_override(
            tracked.instance_id,
            0,
            "spin",
            ComponentValue::Int(5),
            &mut scene,
        )
        .unwrap();
    assert_eq!(
        scene.get_component(tracked.root, "spin").unwrap(),
        Some(&ComponentValue::Int(5))
    );
    let entities_before = scene.entities();
    let text_before = scene.to_text();

    let removed = registry.remove_instance(tracked.instance_id).unwrap();
    assert_eq!(removed.instance_id, tracked.instance_id);
    assert!(registry.is_empty());
    assert!(!registry.contains(tracked.instance_id));
    assert!(registry.get(tracked.instance_id).is_none());
    assert!(registry.overrides(tracked.instance_id).is_none());
    assert!(registry.baseline(tracked.instance_id).is_none());
    assert_eq!(
        registry.instances(),
        Vec::<&trit_scene::TrackedPrefabInstance>::new()
    );
    assert_eq!(scene.entities(), entities_before);
    assert_eq!(scene.to_text(), text_before);
    assert!(scene.contains(tracked.root));
    assert!(registry.remove_instance(tracked.instance_id).is_none());
    // Retired instance ids are never reused.
    let next = registry
        .instantiate(&library, "wheel", &mut scene, None, None)
        .unwrap();
    assert_eq!(next.instance_id, 2);
    // Removing an instance is also safe when the library no longer has the
    // prefab.
    assert!(registry.remove_instance(next.instance_id).is_some());
    assert!(registry.is_empty());
}

/// Flat "statue" prefab with a root and one child; `updated` changes
/// components, transform, adds `armor` and removes `legacy`.
fn statue_prefab(updated: bool) -> Prefab {
    if updated {
        Prefab {
            name: "statue".to_owned(),
            entities: vec![
                PrefabEntity {
                    parent: None,
                    components: comps(&[
                        ("name", text("statue")),
                        (
                            "transform",
                            transform_value(Transform::from_translation([5, 0, 0])),
                        ),
                        ("hp", ComponentValue::Int(20)),
                        ("armor", ComponentValue::Bool(true)),
                    ]),
                },
                PrefabEntity {
                    parent: Some(0),
                    components: comps(&[
                        ("name", text("plinth-2")),
                        ("height", ComponentValue::Int(4)),
                    ]),
                },
            ],
        }
    } else {
        Prefab {
            name: "statue".to_owned(),
            entities: vec![
                PrefabEntity {
                    parent: None,
                    components: comps(&[
                        ("name", text("statue")),
                        (
                            "transform",
                            transform_value(Transform::from_translation([1, 0, 0])),
                        ),
                        ("hp", ComponentValue::Int(10)),
                        ("legacy", ComponentValue::Bool(true)),
                    ]),
                },
                PrefabEntity {
                    parent: Some(0),
                    components: comps(&[
                        ("name", text("plinth")),
                        ("height", ComponentValue::Int(3)),
                    ]),
                },
            ],
        }
    }
}

#[test]
fn registry_refresh_updates_components_transforms_and_preserves_overrides_and_ids() {
    let mut library = PrefabLibrary::new();
    library.add(statue_prefab(false)).unwrap();
    let mut scene = Scene::new();
    let mut registry = PrefabInstanceRegistry::new();
    let tracked = registry
        .instantiate(&library, "statue", &mut scene, None, None)
        .unwrap();
    let id = tracked.instance_id;
    let root = tracked.root;
    let child = tracked.mapping[&1];
    registry
        .set_override(id, 1, "height", ComponentValue::Int(99), &mut scene)
        .unwrap();
    scene.drain_events().for_each(drop);

    library.replace(statue_prefab(true)).unwrap();
    let overrides_before = registry.overrides(id).unwrap().clone();
    let before_text = scene.to_text();
    let report = registry.refresh_instance(&library, id, &mut scene).unwrap();
    assert_ne!(scene.to_text(), before_text);
    assert_eq!(report.instances, vec![id]);
    assert_eq!(report.added, Vec::<EntityId>::new());
    assert_eq!(report.removed, Vec::<EntityId>::new());
    assert_eq!(report.updated, vec![root, child]);
    assert!(!report.is_empty());
    assert_eq!(report.total_changes(), 2);

    let now = registry.get(id).unwrap();
    assert_eq!(now.mapping, tracked.mapping);
    assert_eq!(now.root, root);
    assert_eq!(now.parent, None);
    assert_eq!(now.overrides, overrides_before);
    assert_eq!(now.root_transform_override, None);
    // Uncovered components come from the updated definition.
    assert_eq!(
        scene.transform(root).unwrap(),
        Transform::from_translation([5, 0, 0])
    );
    assert_eq!(
        scene.get_component(root, "hp").unwrap(),
        Some(&ComponentValue::Int(20))
    );
    assert_eq!(
        scene.get_component(root, "armor").unwrap(),
        Some(&ComponentValue::Bool(true))
    );
    assert_eq!(scene.get_component(root, "legacy").unwrap(), None);
    // Covered components keep the override.
    assert_eq!(
        scene.get_component(child, "height").unwrap(),
        Some(&ComponentValue::Int(99))
    );
    assert_eq!(scene.name(child), Some("plinth-2"));
    // Events reflect component add/remove/modify.
    let events: Vec<SceneEvent> = scene.drain_events().collect();
    assert!(events.contains(&SceneEvent::ComponentRemoved {
        entity: root,
        component: "legacy".to_owned()
    }));
    assert!(events.contains(&SceneEvent::ComponentSet {
        entity: root,
        component: "armor".to_owned()
    }));
    assert!(events.contains(&SceneEvent::ComponentSet {
        entity: root,
        component: "hp".to_owned()
    }));
    assert!(events.contains(&SceneEvent::ComponentSet {
        entity: child,
        component: "name".to_owned()
    }));
    assert!(!events.iter().any(|event| matches!(
        event,
        SceneEvent::Spawned { .. } | SceneEvent::Despawned { .. }
    )));
    // Refreshing again without a library change reports no entity changes.
    let second = registry.refresh_instance(&library, id, &mut scene).unwrap();
    assert!(second.is_empty());
    assert_eq!(second.total_changes(), 0);
    assert_eq!(second.instances, vec![id]);
    assert_eq!(registry.get(id).unwrap().mapping, tracked.mapping);
    // Unknown instance id.
    assert_eq!(
        registry.refresh_instance(&library, 99, &mut scene),
        Err(SceneError::UnknownInstance(99))
    );
}

fn chain_prefab(version: u32) -> Prefab {
    let mut entities = vec![
        PrefabEntity {
            parent: None,
            components: comps(&[
                ("name", text("chain")),
                (
                    "transform",
                    transform_value(Transform::from_translation([100, 0, 0])),
                ),
            ]),
        },
        PrefabEntity {
            parent: Some(0),
            components: comps(&[
                ("name", text("a")),
                (
                    "transform",
                    transform_value(Transform::from_translation([1, 0, 0])),
                ),
            ]),
        },
        PrefabEntity {
            parent: Some(0),
            components: comps(&[
                ("name", text("b")),
                (
                    "transform",
                    transform_value(Transform::from_translation([0, 2, 0])),
                ),
            ]),
        },
    ];
    if version >= 2 {
        entities.push(PrefabEntity {
            parent: Some(0),
            components: comps(&[
                ("name", text("c")),
                (
                    "transform",
                    transform_value(Transform::from_translation([0, 0, 3])),
                ),
            ]),
        });
    }
    Prefab {
        name: "chain".to_owned(),
        entities,
    }
}

#[test]
fn registry_refresh_handles_added_and_removed_children_and_prunes_overrides() {
    let mut library = PrefabLibrary::new();
    library.add(chain_prefab(1)).unwrap();
    let mut scene = Scene::new();
    let mut registry = PrefabInstanceRegistry::new();
    let tracked = registry
        .instantiate(&library, "chain", &mut scene, None, None)
        .unwrap();
    let id = tracked.instance_id;
    let root = tracked.root;
    let a = tracked.mapping[&1];
    let b = tracked.mapping[&2];
    assert_eq!(scene.children(root), &[a, b]);
    registry
        .set_override(id, 2, "tag", ComponentValue::Int(5), &mut scene)
        .unwrap();
    scene.drain_events().for_each(drop);

    // Version 2 appends a new child at the end: existing locals keep ids.
    library.replace(chain_prefab(2)).unwrap();
    let report = registry.refresh_instance(&library, id, &mut scene).unwrap();
    let now = registry.get(id).unwrap();
    assert_eq!(now.mapping.len(), 4);
    assert_eq!(now.mapping[&0], root);
    assert_eq!(now.mapping[&1], a);
    assert_eq!(now.mapping[&2], b);
    let c = now.mapping[&3];
    assert_eq!(report.added, vec![c]);
    assert_eq!(report.removed, Vec::<EntityId>::new());
    assert_eq!(report.updated, vec![root]);
    assert_eq!(scene.children(root), &[a, b, c]);
    assert_eq!(scene.parent(c), Some(root));
    assert_eq!(scene.name(c), Some("c"));
    assert_eq!(scene.world_transform(c).unwrap().translation, [100, 0, 3]);
    assert_eq!(
        scene.get_component(b, "tag").unwrap(),
        Some(&ComponentValue::Int(5))
    );
    // The new entity was spawned with its components.
    let events: Vec<SceneEvent> = scene.drain_events().collect();
    assert!(events.contains(&SceneEvent::Spawned { entity: c }));
    assert!(events.contains(&SceneEvent::ComponentSet {
        entity: c,
        component: "name".to_owned()
    }));
    assert!(events.contains(&SceneEvent::Reparented {
        entity: c,
        old_parent: None,
        new_parent: Some(root)
    }));

    // Override the new child, then remove it in version 3: its entity is
    // despawned, kept ids stay stable, and its override is pruned.
    registry
        .set_override(id, 3, "mark", ComponentValue::Int(9), &mut scene)
        .unwrap();
    scene.drain_events().for_each(drop);
    library.replace(chain_prefab(1)).unwrap();
    let report = registry.refresh_instance(&library, id, &mut scene).unwrap();
    let now = registry.get(id).unwrap();
    assert_eq!(now.mapping.len(), 3);
    assert_eq!(now.mapping[&0], root);
    assert_eq!(now.mapping[&1], a);
    assert_eq!(now.mapping[&2], b);
    assert_eq!(report.added, Vec::<EntityId>::new());
    assert_eq!(report.removed, vec![c]);
    assert_eq!(report.updated, vec![root]);
    assert!(!scene.contains(c));
    assert_eq!(scene.children(root), &[a, b]);
    assert_eq!(scene.len(), 3);
    assert_eq!(
        scene.get_component(b, "tag").unwrap(),
        Some(&ComponentValue::Int(5))
    );
    assert_eq!(
        now.overrides.keys().cloned().collect::<Vec<_>>(),
        vec![PrefabOverrideKey::new(2, "tag")]
    );
    let events: Vec<SceneEvent> = scene.drain_events().collect();
    assert!(events.contains(&SceneEvent::Despawned { entity: c }));
    assert!(events.contains(&SceneEvent::Reparented {
        entity: a,
        old_parent: Some(root),
        new_parent: None
    }));
    assert!(events.contains(&SceneEvent::Reparented {
        entity: a,
        old_parent: None,
        new_parent: Some(root)
    }));
}

#[test]
fn registry_refresh_nested_prefab_and_definition_updates_keep_runtime_overrides() {
    let mut library = car_library();
    let mut scene = Scene::new();
    let mut registry = PrefabInstanceRegistry::new();
    let tracked = registry
        .instantiate(&library, "car", &mut scene, None, None)
        .unwrap();
    let id = tracked.instance_id;
    let rim_override = tracked.mapping[&4];
    let wheel_overridden = tracked.mapping[&3];
    let wheel_plain = tracked.mapping[&5];
    let rim_plain = tracked.mapping[&6];
    // Runtime overrides on nested entities: one overrides a definition-level
    // reference override (meta 42 -> 123), one adds a component.
    registry
        .set_override(id, 4, "meta", ComponentValue::Int(123), &mut scene)
        .unwrap();
    registry
        .set_override(id, 3, "note", text("keep"), &mut scene)
        .unwrap();
    scene.drain_events().for_each(drop);

    // Update the referenced flat "wheel": spin 1 -> 2, transform, meta 7 -> 8.
    let mut new_wheel = wheel_prefab();
    new_wheel.entities[0]
        .components
        .insert("spin".to_owned(), ComponentValue::Int(2));
    new_wheel.entities[0].components.insert(
        "transform".to_owned(),
        transform_value(Transform::from_translation([0, 0, 6])),
    );
    new_wheel.entities[1]
        .components
        .insert("meta".to_owned(), ComponentValue::Int(8));
    library.replace(new_wheel).unwrap();

    let report = registry.refresh_instance(&library, id, &mut scene).unwrap();
    let now = registry.get(id).unwrap();
    assert_eq!(now.mapping, tracked.mapping, "nested entity ids are stable");
    assert_eq!(report.added, Vec::<EntityId>::new());
    assert_eq!(report.removed, Vec::<EntityId>::new());
    assert_eq!(report.updated, vec![wheel_plain, rim_plain]);
    // Definition-level reference overrides still apply to the first wheel.
    assert_eq!(
        scene.get_component(wheel_overridden, "spin").unwrap(),
        Some(&ComponentValue::Int(9))
    );
    assert_eq!(
        scene.transform(wheel_overridden).unwrap(),
        Transform::from_translation([0, 1, 2])
    );
    // Runtime override wins over the definition-level reference override.
    assert_eq!(
        scene.get_component(rim_override, "meta").unwrap(),
        Some(&ComponentValue::Int(123))
    );
    assert_eq!(
        scene.get_component(wheel_overridden, "note").unwrap(),
        Some(&text("keep"))
    );
    // Plain reference sees the updated wheel definition.
    assert_eq!(
        scene.get_component(wheel_plain, "spin").unwrap(),
        Some(&ComponentValue::Int(2))
    );
    assert_eq!(
        scene.transform(wheel_plain).unwrap(),
        Transform::from_translation([0, 0, 6])
    );
    assert_eq!(
        scene.get_component(rim_plain, "meta").unwrap(),
        Some(&ComponentValue::Int(8))
    );
    assert_eq!(registry.overrides(id).unwrap().len(), 2);

    // Update the nested definition itself: add a third reference under the
    // "spare" base entity (local 2). Existing locals stay stable.
    library.add(singleton("seat")).unwrap();
    let mut refs = car_refs();
    refs.push(NestedPrefabRef::new(2, "seat"));
    library.set_nested("car", car_base(), refs).unwrap();
    let report = registry.refresh_instance(&library, id, &mut scene).unwrap();
    let now = registry.get(id).unwrap();
    assert_eq!(now.mapping.len(), 8);
    for local in 0..7u32 {
        assert_eq!(now.mapping[&local], tracked.mapping[&local]);
    }
    let seat = now.mapping[&7];
    assert_eq!(report.added, vec![seat]);
    assert_eq!(report.removed, Vec::<EntityId>::new());
    assert_eq!(report.updated, vec![tracked.mapping[&2]]);
    assert_eq!(scene.parent(seat), Some(tracked.mapping[&2]));
    assert_eq!(scene.name(seat), Some("seat"));
    // Runtime overrides survived the definition update as well.
    assert_eq!(
        scene.get_component(rim_override, "meta").unwrap(),
        Some(&ComponentValue::Int(123))
    );
    assert_eq!(
        scene.get_component(wheel_overridden, "note").unwrap(),
        Some(&text("keep"))
    );
    assert_eq!(scene.children(tracked.mapping[&2]), &[seat] as &[EntityId]);
}

#[test]
fn registry_refresh_preserves_external_parent_and_rebuilds_after_root_despawn() {
    let mut library = car_library();
    let mut scene = Scene::new();
    let anchor = scene.spawn_named("anchor").unwrap();
    let sibling = scene.spawn_named("sibling").unwrap();
    scene.set_parent(sibling, Some(anchor)).unwrap();
    scene.drain_events().for_each(drop);
    let mut registry = PrefabInstanceRegistry::new();
    let tracked = registry
        .instantiate(&library, "car", &mut scene, Some(anchor), None)
        .unwrap();
    assert_eq!(scene.children(anchor), &[sibling, tracked.root]);
    let other = scene.spawn_named("other").unwrap();
    scene.set_parent(tracked.root, Some(other)).unwrap();
    scene.drain_events().for_each(drop);

    // Library update; the root was reparented externally and must stay under
    // `other` after the refresh.
    let mut new_wheel = wheel_prefab();
    new_wheel.entities[1]
        .components
        .insert("meta".to_owned(), ComponentValue::Int(8));
    library.replace(new_wheel).unwrap();
    let report = registry
        .refresh_instance(&library, tracked.instance_id, &mut scene)
        .unwrap();
    assert_eq!(report.added, Vec::<EntityId>::new());
    assert_eq!(report.removed, Vec::<EntityId>::new());
    assert_eq!(report.updated, vec![tracked.mapping[&6]]);
    assert_eq!(scene.parent(tracked.root), Some(other));
    assert_eq!(scene.children(other), &[tracked.root]);
    assert_eq!(scene.children(anchor), &[sibling]);
    assert_eq!(
        registry.get(tracked.instance_id).unwrap().parent,
        Some(other)
    );
    assert_eq!(
        scene.get_component(tracked.mapping[&6], "meta").unwrap(),
        Some(&ComponentValue::Int(8))
    );

    // Despawning the whole instance externally and refreshing rebuilds it
    // under the remembered external parent with fresh ids.
    assert!(scene.despawn(tracked.root));
    let report = registry
        .refresh_instance(&library, tracked.instance_id, &mut scene)
        .unwrap();
    let now = registry.get(tracked.instance_id).unwrap();
    assert_eq!(report.added.len(), 7);
    assert!(report.removed.is_empty());
    assert_eq!(report.updated, Vec::<EntityId>::new());
    assert_eq!(now.mapping.len(), 7);
    assert!(now.root != tracked.root);
    assert_eq!(scene.parent(now.root), Some(other));
    for id in now.mapping.values() {
        assert!(report.added.contains(id));
        assert!(scene.contains(*id));
    }
    assert_eq!(scene.children(now.mapping[&1]), &[now.mapping[&3]]);
    assert_eq!(
        scene.world_transform(now.mapping[&4]).unwrap().translation,
        [10, 1, 2]
    );

    // If the remembered parent disappears too, refresh fails atomically.
    assert!(scene.despawn(other));
    let scene_before = scene.clone();
    let registry_before = registry.clone();
    assert_eq!(
        registry.refresh_instance(&library, tracked.instance_id, &mut scene),
        Err(SceneError::EntityNotFound(other))
    );
    assert_eq!(scene, scene_before);
    assert_eq!(scene.to_text(), scene_before.to_text());
    assert_eq!(scene.events(), scene_before.events());
    assert_eq!(registry, registry_before);
}

#[test]
fn registry_refresh_failures_roll_back_scene_events_and_registry_atomically() {
    // Case 1: the prefab vanished from the library.
    let mut library = PrefabLibrary::new();
    library.add(singleton("p")).unwrap();
    let mut scene = Scene::new();
    let mut registry = PrefabInstanceRegistry::new();
    let tracked = registry
        .instantiate(&library, "p", &mut scene, None, None)
        .unwrap();
    let mut missing = library.clone();
    missing.remove("p");
    let scene_before = scene.clone();
    let registry_before = registry.clone();
    let err = registry
        .refresh_instance(&missing, tracked.instance_id, &mut scene)
        .unwrap_err();
    assert!(matches!(err, SceneError::InvalidPrefab(_)));
    assert!(err.to_string().contains("not in the library"));
    assert_eq!(scene, scene_before);
    assert_eq!(scene.to_text(), scene_before.to_text());
    assert_eq!(scene.events(), scene_before.events());
    assert_eq!(scene.next_id(), scene_before.next_id());
    assert_eq!(registry, registry_before);

    // Case 2: entity limit exceeded by added children.
    let mut library = PrefabLibrary::new();
    library
        .add(Prefab {
            name: "grow".to_owned(),
            entities: vec![PrefabEntity {
                parent: None,
                components: comps(&[("name", text("grow"))]),
            }],
        })
        .unwrap();
    let mut scene = Scene::with_limits(SceneLimits {
        max_entities: 3,
        ..SceneLimits::default()
    });
    let mut registry = PrefabInstanceRegistry::new();
    let tracked = registry
        .instantiate(&library, "grow", &mut scene, None, None)
        .unwrap();
    scene.drain_events().for_each(drop);
    let mut grown = vec![PrefabEntity {
        parent: None,
        components: comps(&[("name", text("grow"))]),
    }];
    for index in 1..=3u32 {
        grown.push(PrefabEntity {
            parent: Some(0),
            components: comps(&[("name", text(&format!("child-{index}")))]),
        });
    }
    library
        .replace(Prefab {
            name: "grow".to_owned(),
            entities: grown,
        })
        .unwrap();
    let scene_before = scene.clone();
    let registry_before = registry.clone();
    assert_eq!(
        registry.refresh_instance(&library, tracked.instance_id, &mut scene),
        Err(SceneError::LimitExceeded {
            what: "entities",
            limit: 3
        })
    );
    assert_eq!(scene, scene_before);
    assert_eq!(scene.to_text(), scene_before.to_text());
    assert_eq!(scene.events(), scene_before.events());
    assert_eq!(scene.next_id(), scene_before.next_id());
    assert_eq!(registry, registry_before);

    // Case 3: hierarchy depth exceeded by a deeper definition.
    let mut library = PrefabLibrary::new();
    library
        .add(Prefab {
            name: "deep".to_owned(),
            entities: vec![
                PrefabEntity {
                    parent: None,
                    components: BTreeMap::new(),
                },
                PrefabEntity {
                    parent: Some(0),
                    components: BTreeMap::new(),
                },
            ],
        })
        .unwrap();
    let mut scene = Scene::with_limits(SceneLimits {
        max_hierarchy_depth: 2,
        ..SceneLimits::default()
    });
    let mut registry = PrefabInstanceRegistry::new();
    let tracked = registry
        .instantiate(&library, "deep", &mut scene, None, None)
        .unwrap();
    library
        .replace(Prefab {
            name: "deep".to_owned(),
            entities: vec![
                PrefabEntity {
                    parent: None,
                    components: BTreeMap::new(),
                },
                PrefabEntity {
                    parent: Some(0),
                    components: BTreeMap::new(),
                },
                PrefabEntity {
                    parent: Some(1),
                    components: BTreeMap::new(),
                },
                PrefabEntity {
                    parent: Some(2),
                    components: BTreeMap::new(),
                },
            ],
        })
        .unwrap();
    let scene_before = scene.clone();
    let registry_before = registry.clone();
    assert_eq!(
        registry.refresh_instance(&library, tracked.instance_id, &mut scene),
        Err(SceneError::HierarchyDepthExceeded { limit: 2 })
    );
    assert_eq!(scene, scene_before);
    assert_eq!(scene.events(), scene_before.events());
    assert_eq!(scene.next_id(), scene_before.next_id());
    assert_eq!(registry, registry_before);

    // Case 4: component limit exceeded by new definition components plus a
    // recorded override.
    let mut library = PrefabLibrary::new();
    library
        .add(Prefab {
            name: "comp".to_owned(),
            entities: vec![PrefabEntity {
                parent: None,
                components: comps(&[("name", text("comp"))]),
            }],
        })
        .unwrap();
    let mut scene = Scene::with_limits(SceneLimits {
        max_components_per_entity: 2,
        ..SceneLimits::default()
    });
    let mut registry = PrefabInstanceRegistry::new();
    let tracked = registry
        .instantiate(&library, "comp", &mut scene, None, None)
        .unwrap();
    let root = tracked.root;
    registry
        .set_override(
            tracked.instance_id,
            0,
            "hp",
            ComponentValue::Int(7),
            &mut scene,
        )
        .unwrap();
    scene.drain_events().for_each(drop);
    library
        .replace(Prefab {
            name: "comp".to_owned(),
            entities: vec![PrefabEntity {
                parent: None,
                components: comps(&[
                    ("name", text("comp")),
                    ("armor", ComponentValue::Bool(true)),
                ]),
            }],
        })
        .unwrap();
    let scene_before = scene.clone();
    let registry_before = registry.clone();
    assert_eq!(
        registry.refresh_instance(&library, tracked.instance_id, &mut scene),
        Err(SceneError::LimitExceeded {
            what: "components",
            limit: 2
        })
    );
    assert_eq!(scene, scene_before);
    assert_eq!(scene.to_text(), scene_before.to_text());
    assert_eq!(
        scene.get_component(root, "hp").unwrap(),
        Some(&ComponentValue::Int(7))
    );
    assert_eq!(scene.get_component(root, "armor").unwrap(), None);
    assert_eq!(scene.events(), scene_before.events());
    assert_eq!(scene.next_id(), scene_before.next_id());
    assert_eq!(registry, registry_before);
    assert_eq!(registry.overrides(tracked.instance_id).unwrap().len(), 1);
}

#[test]
fn registry_refresh_all_aggregates_instances_and_rolls_back_on_failure() {
    fn alpha_prefab(hp: i64) -> Prefab {
        Prefab {
            name: "alpha".to_owned(),
            entities: vec![PrefabEntity {
                parent: None,
                components: comps(&[("name", text("alpha")), ("hp", ComponentValue::Int(hp))]),
            }],
        }
    }
    fn beta_prefab(updated: bool) -> Prefab {
        let mut entities = vec![
            PrefabEntity {
                parent: None,
                components: comps(&[
                    ("name", text("beta")),
                    ("hp", ComponentValue::Int(if updated { 2 } else { 1 })),
                ]),
            },
            PrefabEntity {
                parent: Some(0),
                components: if updated {
                    comps(&[
                        ("name", text("beta-child")),
                        ("score", ComponentValue::Int(9)),
                        ("note", text("n")),
                    ])
                } else {
                    comps(&[
                        ("name", text("beta-child")),
                        ("score", ComponentValue::Int(1)),
                    ])
                },
            },
        ];
        if updated {
            entities.push(PrefabEntity {
                parent: Some(0),
                components: comps(&[("name", text("beta-extra"))]),
            });
        }
        Prefab {
            name: "beta".to_owned(),
            entities,
        }
    }

    let mut library = PrefabLibrary::new();
    library.add(alpha_prefab(1)).unwrap();
    library.add(beta_prefab(false)).unwrap();
    let mut scene = Scene::new();
    let mut registry = PrefabInstanceRegistry::new();
    let alpha = registry
        .instantiate(&library, "alpha", &mut scene, None, None)
        .unwrap();
    let beta = registry
        .instantiate(&library, "beta", &mut scene, None, None)
        .unwrap();
    assert_eq!(alpha.instance_id, 1);
    assert_eq!(beta.instance_id, 2);
    let alpha_root = alpha.root;
    let beta_root = beta.root;
    let beta_child = beta.mapping[&1];
    registry
        .set_override(2, 1, "score", ComponentValue::Int(77), &mut scene)
        .unwrap();
    scene.drain_events().for_each(drop);

    // Empty registries refresh as a valid no-op.
    let mut empty_registry = PrefabInstanceRegistry::new();
    let empty_report = empty_registry.refresh_all(&library, &mut scene).unwrap();
    assert!(empty_report.is_empty());
    assert!(empty_report.instances.is_empty());

    // Update both definitions, including a new child and a new component.
    let mut updated_alpha = alpha_prefab(2);
    updated_alpha.entities[0]
        .components
        .insert("flag".to_owned(), ComponentValue::Bool(true));
    library.replace(updated_alpha).unwrap();
    library.replace(beta_prefab(true)).unwrap();

    let report = registry.refresh_all(&library, &mut scene).unwrap();
    assert_eq!(report.instances, vec![1, 2]);
    let beta_extra = registry.get(2).unwrap().mapping[&2];
    assert_eq!(report.added, vec![beta_extra]);
    assert_eq!(report.removed, Vec::<EntityId>::new());
    assert_eq!(report.updated, vec![alpha_root, beta_root, beta_child]);
    assert_eq!(report.total_changes(), 4);
    assert!(!report.is_empty());

    // Stable ids and merged results.
    assert_eq!(registry.get(1).unwrap().mapping[&0], alpha_root);
    assert_eq!(registry.get(2).unwrap().mapping[&0], beta_root);
    assert_eq!(registry.get(2).unwrap().mapping[&1], beta_child);
    assert_eq!(
        scene.get_component(alpha_root, "hp").unwrap(),
        Some(&ComponentValue::Int(2))
    );
    assert_eq!(
        scene.get_component(alpha_root, "flag").unwrap(),
        Some(&ComponentValue::Bool(true))
    );
    assert_eq!(
        scene.get_component(beta_root, "hp").unwrap(),
        Some(&ComponentValue::Int(2))
    );
    // Runtime override on beta-child masks the definition score change while
    // the new `note` component is added from the definition.
    assert_eq!(
        scene.get_component(beta_child, "score").unwrap(),
        Some(&ComponentValue::Int(77))
    );
    assert_eq!(
        scene.get_component(beta_child, "note").unwrap(),
        Some(&text("n"))
    );
    assert_eq!(scene.children(beta_root), &[beta_child, beta_extra]);
    assert_eq!(
        registry.overrides(2).unwrap().len(),
        1,
        "beta override preserved"
    );

    // Atomic across instances: if the second instance fails, the first one's
    // refresh is rolled back too.
    let mut broken = library.clone();
    broken.replace(alpha_prefab(3)).unwrap();
    broken.remove("beta");
    let scene_before = scene.clone();
    let registry_before = registry.clone();
    let err = registry.refresh_all(&broken, &mut scene).unwrap_err();
    assert!(matches!(err, SceneError::InvalidPrefab(_)));
    assert!(err.to_string().contains("beta"));
    assert_eq!(scene, scene_before);
    assert_eq!(scene.to_text(), scene_before.to_text());
    assert_eq!(scene.events(), scene_before.events());
    assert_eq!(scene.next_id(), scene_before.next_id());
    assert_eq!(registry, registry_before);
    assert_eq!(
        scene.get_component(alpha_root, "hp").unwrap(),
        Some(&ComponentValue::Int(2)),
        "alpha was not partially refreshed"
    );
}
