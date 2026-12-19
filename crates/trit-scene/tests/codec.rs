use std::collections::BTreeMap;
use trit_scene::{
    ComponentValue, Scene, SceneError, SceneLimits, Transform, MAX_COLLECTION_LEN,
    MAX_HIERARCHY_DEPTH, MAX_STRING_BYTES, MAX_TEXT_BYTES, MAX_VALUE_DEPTH, Q16_ONE, Q30_ONE,
};

const MINIMAL: &str = "trit-scene 1\nnext_id 2\nentity 1\nparent none\nchildren\nend\n";

fn build_rich_scene() -> (Scene, Vec<trit_scene::EntityId>) {
    let mut scene = Scene::new();
    let root = scene
        .spawn_named("root \"quoted\"\nline\\slash\t✓")
        .unwrap();
    let a = scene.spawn();
    let b = scene.spawn();
    let c = scene.spawn();
    let leaf = scene.spawn();
    let leaf2 = scene.spawn();

    // Children deliberately inserted in non-id order.
    scene.set_parent(c, Some(root)).unwrap();
    scene.set_parent(a, Some(root)).unwrap();
    scene.set_parent(leaf2, Some(c)).unwrap();
    scene.set_parent(leaf, Some(c)).unwrap();
    // Remove a root entity so ids become non-contiguous while next_id stays 7.
    assert!(scene.despawn(b));
    scene.set_parent(c, Some(root)).unwrap(); // already parent: no-op
    assert_eq!(scene.children(root), &[c, a]);
    assert_eq!(scene.children(c), &[leaf2, leaf]);

    let root_transform = Transform::from_translation([-1000, 0, 2000])
        .with_rotation_q30([0, 0, 759_250_125, 759_250_125])
        .with_scale_q16([2 * Q16_ONE, 3 * Q16_ONE, 4 * Q16_ONE]);
    let c_transform = Transform::from_translation([10, -20, 30]);
    let leaf_transform =
        Transform::from_translation([7, 8, 9]).with_scale_q16([Q16_ONE, 2 * Q16_ONE, Q16_ONE]);
    scene.set_transform(root, root_transform).unwrap();
    scene.set_transform(c, c_transform).unwrap();
    scene.set_transform(leaf, leaf_transform).unwrap();

    for (name, value) in [
        ("null", ComponentValue::Null),
        ("bool", ComponentValue::Bool(true)),
        ("int_min", ComponentValue::Int(i64::MIN)),
        ("int_zero", ComponentValue::Int(0)),
        ("int_max", ComponentValue::Int(i64::MAX)),
        ("float_zero", ComponentValue::Float(-0.0)),
        ("float", ComponentValue::Float(1.5)),
        ("float_huge", ComponentValue::Float(1e300)),
        ("float_subnormal", ComponentValue::Float(f64::from_bits(1))),
        ("vec", ComponentValue::Vec3i([i64::MIN, 0, i64::MAX])),
        ("empty_list", ComponentValue::List(Vec::new())),
        ("empty_map", ComponentValue::Map(BTreeMap::new())),
        (
            "text",
            ComponentValue::Text(
                "nested \"quotes\" and \\backslash\\\nnew line\r\ttab\u{0}\u{1}\u{7f} ünïcodé ✓ 中文"
                    .to_owned(),
            ),
        ),
    ] {
        scene.set_component(root, name, value).unwrap();
    }

    let mut inner = BTreeMap::new();
    inner.insert("b".to_owned(), ComponentValue::Bool(false));
    inner.insert(
        "a".to_owned(),
        ComponentValue::List(vec![
            ComponentValue::Null,
            ComponentValue::Text("x,y]}:{\"".to_owned()),
            ComponentValue::Map(BTreeMap::new()),
        ]),
    );
    let mut outer = BTreeMap::new();
    outer.insert("quote\"key".to_owned(), ComponentValue::Int(-1));
    outer.insert(
        "line\nkey\t".to_owned(),
        ComponentValue::Text("ü".to_owned()),
    );
    outer.insert("empty".to_owned(), ComponentValue::List(Vec::new()));
    outer.insert("nested".to_owned(), ComponentValue::Map(inner));
    outer.insert("".to_owned(), ComponentValue::Null);
    scene
        .set_component(a, "outer-map", ComponentValue::Map(outer))
        .unwrap();
    scene
        .set_component(leaf2, "vec", ComponentValue::Vec3i([0, -1, 1]))
        .unwrap();
    scene.set_visible(leaf2, false).unwrap();
    scene.drain_events().for_each(drop);
    (scene, vec![root, a, c, leaf, leaf2])
}

#[test]
fn rich_scene_roundtrip_is_byte_identical_and_preserves_everything() {
    let (scene, ids) = build_rich_scene();
    let text = scene.to_text();
    assert_eq!(text, scene.to_text(), "to_text is deterministic");
    assert_eq!(text, scene.try_to_text().unwrap());
    assert!(text.starts_with("trit-scene 1\nnext_id 7\nentity 1\n"));
    assert!(text.ends_with("end\n"));
    assert!(!text.ends_with("end\n\n"));
    assert_eq!(text.matches("entity ").count(), 5);
    assert!(text.contains("children 4 2\n"), "child order is encoded");
    assert!(text.contains("children 6 5\n"));
    // Components are sorted by name.
    let pos_name = text.find("component name ").unwrap();
    let pos_null = text.find("component null ").unwrap();
    let pos_text = text.find("component text ").unwrap();
    assert!(pos_name < pos_null && pos_null < pos_text);

    let restored = Scene::from_text(&text).unwrap();
    assert_eq!(restored.to_text(), text);
    assert_eq!(restored.next_id(), 7);
    assert_eq!(restored.len(), 5);
    assert_eq!(restored.entities(), scene.entities());
    for id in &ids {
        let original = scene.entity(*id).unwrap();
        let copy = restored.entity(*id).unwrap();
        assert_eq!(copy.parent(), original.parent());
        assert_eq!(copy.children(), original.children());
        assert_eq!(copy.components(), original.components());
        assert_eq!(
            restored.world_transform(*id).unwrap(),
            scene.world_transform(*id).unwrap()
        );
        assert_eq!(restored.visible(*id), scene.visible(*id));
        assert_eq!(restored.name(*id), scene.name(*id));
    }
    let root = ids[0];
    assert_eq!(restored.name(root), Some("root \"quoted\"\nline\\slash\t✓"));
    assert_eq!(
        restored.get_component(root, "int_min").unwrap(),
        Some(&ComponentValue::Int(i64::MIN))
    );
    assert_eq!(
        restored.get_component(root, "int_max").unwrap(),
        Some(&ComponentValue::Int(i64::MAX))
    );
    assert_eq!(
        restored.get_component(root, "float_zero").unwrap(),
        Some(&ComponentValue::Float(-0.0))
    );
    assert_eq!(
        restored.get_component(root, "float_subnormal").unwrap(),
        Some(&ComponentValue::Float(f64::from_bits(1)))
    );
    assert_eq!(
        restored.get_component(root, "text").unwrap(),
        scene.get_component(root, "text").unwrap()
    );
    assert!(!restored.visible(ids[4]).unwrap());
    assert_eq!(restored, scene, "full scene value equality after roundtrip");
    assert_eq!(restored.events(), Vec::new());
    assert_eq!(restored.queued_event_count(), 0);
    assert_eq!(restored.dropped_events(), 0);
    let mut restored = restored;
    assert_eq!(restored.spawn(), trit_scene::EntityId(7));

    // Removing the old component and adding it back changes ordering canonically.
    let mut scene2 = Scene::new();
    let id = scene2.spawn();
    scene2
        .set_component(id, "z", ComponentValue::Int(1))
        .unwrap();
    scene2
        .set_component(id, "a", ComponentValue::Int(2))
        .unwrap();
    let text2 = scene2.to_text();
    let a_pos = text2.find("component a ").unwrap();
    let z_pos = text2.find("component z ").unwrap();
    assert!(a_pos < z_pos);
    assert_eq!(Scene::from_text(&text2).unwrap().to_text(), text2);
}

#[test]
fn empty_scene_roundtrip() {
    let scene = Scene::new();
    let text = scene.to_text();
    assert_eq!(text, "trit-scene 1\nnext_id 1\n");
    let mut restored = Scene::from_text(&text).unwrap();
    assert_eq!(restored.to_text(), text);
    assert!(restored.is_empty());
    assert_eq!(restored.next_id(), 1);
    assert_eq!(restored.spawn(), trit_scene::EntityId(1));
}

#[test]
fn minimal_valid_text_parses_and_is_canonicalized() {
    let scene = Scene::from_text(MINIMAL).unwrap();
    assert_eq!(scene.to_text(), MINIMAL);
    assert_eq!(scene.len(), 1);
    assert_eq!(scene.entities(), vec![trit_scene::EntityId(1)]);
    assert!(scene.children(trit_scene::EntityId(1)).is_empty());
    // A missing final newline is accepted; canonical output adds it.
    let without_newline = MINIMAL.strip_suffix('\n').unwrap();
    assert_eq!(
        Scene::from_text(without_newline).unwrap().to_text(),
        MINIMAL
    );
}

fn assert_bad(text: &str) {
    let result = Scene::from_text(text);
    assert!(result.is_err(), "expected parse failure for {text:?}");
}

#[test]
fn bad_headers_counts_and_entity_records_are_rejected() {
    assert_bad("");
    assert_bad("\n");
    assert_bad("trit-scene 2\nnext_id 1\n");
    assert_bad("trit-scene 1");
    assert_bad("trit-scene 1\n");
    assert_bad("trit-scene 1\nnext_id\n");
    assert_bad("trit-scene 1\nnext_id 0\n");
    assert_bad("trit-scene 1\nnext_id +1\n");
    assert_bad("trit-scene 1\nnext_id 01\n");
    assert_bad("trit-scene 1\nnext_id 1 extra\n");
    assert_bad("trit-scene 1\nnext_id 1\n\n");
    assert_bad("trit-scene 1\nnext_id 1\ngarbage\n");
    assert_bad("trit-scene 1\r\nnext_id 1\r\n");

    // next_id must be strictly greater than every used entity id.
    assert_bad("trit-scene 1\nnext_id 1\nentity 1\nparent none\nchildren\nend\n");
    assert_bad("trit-scene 1\nnext_id 2\nentity 2\nparent none\nchildren\nend\n");
    assert_bad("trit-scene 1\nnext_id 2\nentity 1\nparent none\nchildren\nend\nentity 1\nparent none\nchildren\nend\n");
    assert_bad("trit-scene 1\nnext_id 2\nentity 0\nparent none\nchildren\nend\n");
    assert_bad("trit-scene 1\nnext_id 2\nentity +1\nparent none\nchildren\nend\n");
    assert_bad("trit-scene 1\nnext_id 2\nentity 01\nparent none\nchildren\nend\n");
    assert_bad("trit-scene 1\nnext_id 2\nentity 1 extra\nparent none\nchildren\nend\n");
    assert_bad("trit-scene 1\nnext_id 2\nentity 1\nparent none\nchildren\n");
    assert_bad("trit-scene 1\nnext_id 2\nentity 1\nparent none\nchildren\nend\ntrailing\n");
    assert_bad("trit-scene 1\nnext_id 2\nentity 1\nparent none\nchildren\nend\n\n");
    assert_bad("trit-scene 1\nnext_id 2\nentity 1\nparent none\nchildren\nend \n");
    assert_bad("trit-scene 1\nnext_id 2\nentity 1\nparent None\nchildren\nend\n");
    assert_bad("trit-scene 1\nnext_id 2\nentity 1\nparent 1 extra\nchildren\nend\n");
    assert_bad("trit-scene 1\nnext_id 2\nentity 1\nparent none\nchild\nend\n");
    assert_bad("trit-scene 1\nnext_id 2\nentity 1\nparent none\nchildren  2\nend\n");
    assert_bad("trit-scene 1\nnext_id 2\nentity 1\nparent none\nchildren \nend\n");
    assert_bad("trit-scene 1\nnext_id 3\nentity 1\nparent none\nchildren 2\nfoo bar\nend\nentity 2\nparent 1\nchildren\nend\n");
    // A missing final newline is accepted (see minimal_valid_text_parses...);
    // an unterminated block or trailing data is not.
    assert_bad("trit-scene 1\nnext_id 2\nentity 1\nparent none\nend\n");
}

fn two_entity_blocks(
    one_parent: &str,
    one_children: &str,
    two_parent: &str,
    two_children: &str,
) -> String {
    format!(
        "trit-scene 1\nnext_id 3\nentity 1\nparent {one_parent}\nchildren{one_children}\nend\nentity 2\nparent {two_parent}\nchildren{two_children}\nend\n"
    )
}

#[test]
fn bad_hierarchy_is_rejected() {
    // Missing parent / child.
    assert_bad(&two_entity_blocks("none", " 2", "9", ""));
    assert_bad(&two_entity_blocks("none", " 9", "1", ""));
    // Mismatches between parent and children.
    assert_bad(&two_entity_blocks("none", " 2", "none", ""));
    assert_bad(&two_entity_blocks("none", "", "1", ""));
    // Self references.
    assert_bad("trit-scene 1\nnext_id 2\nentity 1\nparent 1\nchildren 1\nend\n");
    assert_bad("trit-scene 1\nnext_id 2\nentity 1\nparent none\nchildren 1\nend\n");
    // Duplicate child in one list and across lists.
    assert_bad(&two_entity_blocks("none", " 2 2", "1", ""));
    assert_bad(&two_entity_blocks("none", " 2 2", "1", ""));
    // Cycle 1 <-> 2.
    assert_bad(&two_entity_blocks("2", " 2", "1", " 1"));
    // Three-node cycle.
    assert_bad(
        "trit-scene 1\nnext_id 4\nentity 1\nparent 3\nchildren 2\nend\nentity 2\nparent 1\nchildren 3\nend\nentity 3\nparent 2\nchildren 1\nend\n",
    );
    // Valid two-node chain still parses.
    let ok = two_entity_blocks("none", " 2", "1", "");
    assert_eq!(Scene::from_text(&ok).unwrap().to_text(), ok);
}

#[test]
fn bad_components_values_and_escapes_are_rejected() {
    let base_with_component = |line: &str| {
        format!("trit-scene 1\nnext_id 2\nentity 1\nparent none\nchildren\n{line}\nend\n")
    };
    for line in [
        "component a",
        "component  int:1",
        "component Bad int:1",
        "component a b c",
        "component a nope",
        "component a int:01",
        "component a int:+1",
        "component a int:-0",
        "component a int:9223372036854775808",
        "component a int:-9223372036854775809",
        "component a float:NaN",
        "component a float:nan",
        "component a float:inf",
        "component a float:-inf",
        "component a float:infinity",
        "component a float:1e999",
        "component a float: 1",
        "component a float:",
        "component a text:\"unterminated",
        "component a text:\"bad\\q\"",
        "component a text:\"bad\\x41\"",
        "component a text:\"\\u{}\"",
        "component a text:\"\\u{1234567}\"",
        "component a text:\"\\u{D800}\"",
        "component a text:\"\\u{110000}\"",
        "component a text:\"\\u{zzzz}\"",
        "component a text:\"\\u{41\"",
        "component a text:\"a\"trailing",
        "component a text:\"raw\u{1}control\"",
        "component a vec3i(1,2)",
        "component a vec3i(1,2,3,4)",
        "component a vec3i(01,2,3)",
        "component a list[int:1,]",
        "component a list[int:1 int:2]",
        "component a list[int:1",
        "component a map{\"a\":int:1,\"a\":int:2}",
        "component a map{\"a\" int:1}",
        "component a map{a:int:1}",
        "component a map{\"a\":int:1,}",
        "component a null trailing",
    ] {
        assert_bad(&base_with_component(line));
    }
    // Raw tab in a value string is a control character too.
    assert_bad(&base_with_component("component a text:\"raw\ttab\""));

    // Duplicate component names.
    assert_bad(&base_with_component("component a int:1\ncomponent a int:2"));

    // Value limits.
    let long_string = format!("component a text:\"{}\"", "s".repeat(MAX_STRING_BYTES + 1));
    assert_bad(&base_with_component(&long_string));
    let long_key = format!(
        "component a map{{\"{}\":null}}",
        "k".repeat(MAX_STRING_BYTES + 1)
    );
    assert_bad(&base_with_component(&long_key));
    let mut too_many = String::from("list[");
    for index in 0..=MAX_COLLECTION_LEN {
        if index > 0 {
            too_many.push(',');
        }
        too_many.push_str("null");
    }
    too_many.push(']');
    assert_bad(&base_with_component(&format!("component a {too_many}")));
    let mut deep = String::from("null");
    for _ in 0..=MAX_VALUE_DEPTH + 1 {
        deep = format!("list[{deep}]");
    }
    assert_bad(&base_with_component(&format!("component a {deep}")));
    let valid_max_string = format!("component a text:\"{}\"", "s".repeat(MAX_STRING_BYTES));
    assert!(Scene::from_text(&base_with_component(&valid_max_string)).is_ok());

    // 65 valid components exceed the default per-entity limit of 64.
    let mut lines = String::new();
    for index in 0..=64 {
        lines.push_str(&format!("component c{index} int:{index}\n"));
    }
    assert_bad(&format!(
        "trit-scene 1\nnext_id 2\nentity 1\nparent none\nchildren\n{lines}end\n"
    ));
    let mut lines64 = String::new();
    for index in 0..64 {
        lines64.push_str(&format!("component c{index} int:{index}\n"));
    }
    let text64 =
        format!("trit-scene 1\nnext_id 2\nentity 1\nparent none\nchildren\n{lines64}end\n");
    assert!(Scene::from_text(&text64).is_ok());
}

fn chain_text(nodes: usize) -> String {
    let mut text = format!("trit-scene 1\nnext_id {}\n", nodes + 1);
    for index in 1..=nodes {
        let parent = if index == 1 {
            "none".to_owned()
        } else {
            (index - 1).to_string()
        };
        let children = if index < nodes {
            format!(" {}", index + 1)
        } else {
            String::new()
        };
        text.push_str(&format!(
            "entity {index}\nparent {parent}\nchildren{children}\nend\n"
        ));
    }
    text
}

#[test]
fn limits_depth_size_and_custom_limits_are_enforced() {
    // Default depth is 64 edges: 65 nodes pass, 66 nodes fail.
    let ok = chain_text(MAX_HIERARCHY_DEPTH + 1);
    let scene = Scene::from_text(&ok).unwrap();
    assert_eq!(scene.len(), MAX_HIERARCHY_DEPTH + 1);
    assert_eq!(scene.to_text(), ok);
    assert_bad(&chain_text(MAX_HIERARCHY_DEPTH + 2));

    // Custom limits.
    let limits = SceneLimits {
        max_entities: 1,
        ..SceneLimits::default()
    };
    assert!(Scene::from_text_with_limits(MINIMAL, limits.clone()).is_ok());
    assert!(
        Scene::from_text_with_limits(&two_entity_blocks("none", " 2", "1", ""), limits).is_err()
    );

    let no_components = SceneLimits {
        max_components_per_entity: 0,
        ..SceneLimits::default()
    };
    let with_component =
        "trit-scene 1\nnext_id 3\nentity 1\nparent none\nchildren 2\ncomponent a int:1\nend\nentity 2\nparent 1\nchildren\nend\n";
    assert!(Scene::from_text_with_limits(with_component, no_components).is_err());
    assert!(Scene::from_text(with_component).is_ok());

    let shallow = SceneLimits {
        max_hierarchy_depth: 1,
        ..SceneLimits::default()
    };
    let two_deep = chain_text(3);
    assert!(Scene::from_text_with_limits(&two_deep, shallow).is_err());
    assert!(Scene::from_text_with_limits(
        &chain_text(2),
        SceneLimits {
            max_hierarchy_depth: 1,
            ..SceneLimits::default()
        }
    )
    .is_ok());

    // Text size cap is checked before parsing.
    let oversized = "x".repeat(MAX_TEXT_BYTES + 1);
    assert!(matches!(
        Scene::from_text(&oversized),
        Err(SceneError::TextTooLarge {
            bytes,
            limit
        }) if bytes == MAX_TEXT_BYTES + 1 && limit == MAX_TEXT_BYTES
    ));
    // Exactly at the limit (but structurally invalid) reaches the parser.
    let at_limit = "x".repeat(MAX_TEXT_BYTES);
    assert!(matches!(
        Scene::from_text(&at_limit),
        Err(SceneError::Parse { .. })
    ));
}

#[test]
fn float_formatting_and_text_escapes_roundtrip_exactly() {
    let mut scene = Scene::new();
    let id = scene.spawn();
    let special = "quote\" backslash\\ nl\n cr\r tab\t nul\u{0} bell\u{7} del\u{7f} unicode✓中文😀";
    scene
        .set_component(id, "text", ComponentValue::Text(special.to_owned()))
        .unwrap();
    for (index, value) in [
        0.0f64,
        -0.0,
        1.0,
        -1.0,
        0.5,
        1.0 / 3.0,
        f64::MAX,
        f64::MIN,
        f64::MIN_POSITIVE,
        f64::from_bits(1),
        -123.456e-200,
        1e300,
    ]
    .into_iter()
    .enumerate()
    {
        scene
            .set_component(id, &format!("f{index}"), ComponentValue::Float(value))
            .unwrap();
    }
    let text = scene.to_text();
    let restored = Scene::from_text(&text).unwrap();
    assert_eq!(restored.to_text(), text);
    for index in 0..12 {
        let original = scene
            .get_component(id, &format!("f{index}"))
            .unwrap()
            .unwrap();
        let copy = restored
            .get_component(id, &format!("f{index}"))
            .unwrap()
            .unwrap();
        assert_eq!(original, copy);
        if let (ComponentValue::Float(a), ComponentValue::Float(b)) = (original, copy) {
            assert_eq!(a.to_bits(), b.to_bits(), "float bits must roundtrip");
        }
    }
    assert_eq!(restored.name(id), None);
    assert_eq!(
        restored
            .get_component(id, "text")
            .unwrap()
            .and_then(ComponentValue::as_str),
        Some(special)
    );
    // Non-canonical but valid escape spellings parse and canonicalize.
    let alt = "trit-scene 1\nnext_id 2\nentity 1\nparent none\nchildren\ncomponent a text:\"\\u{41}\\u{42}\"\nend\n";
    let alt_scene = Scene::from_text(alt).unwrap();
    assert_eq!(
        alt_scene
            .get_component(trit_scene::EntityId(1), "a")
            .unwrap(),
        Some(&ComponentValue::Text("AB".to_owned()))
    );
    assert!(alt_scene.to_text().contains("component a text:\"AB\""));
    // Numeric extremes and Q30 transform constants still fit the format.
    let mut extremes = Scene::new();
    let e = extremes.spawn();
    let t = Transform::from_translation([i64::MIN, i64::MAX, -1]).with_rotation_q30([
        0,
        0,
        Q30_ONE - 1,
        0,
    ]);
    // Q30-1 squared is within tolerance of 2^60.
    extremes.set_transform(e, t).unwrap();
    let text = extremes.to_text();
    assert_eq!(Scene::from_text(&text).unwrap().to_text(), text);
}
