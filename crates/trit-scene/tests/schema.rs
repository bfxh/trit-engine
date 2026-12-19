use std::collections::BTreeMap;
use trit_scene::{
    ComponentRegistry, ComponentSchema, ComponentValue, EntityId, Prefab, Scene, SceneError,
    SchemaError, Transform, ValueKind, COMPONENT_SCHEMA_HEADER, MAX_COMPONENT_SCHEMAS,
    MAX_STRING_BYTES, MAX_TEXT_BYTES, Q16_ONE,
};

fn text(value: &str) -> ComponentValue {
    ComponentValue::Text(value.to_owned())
}

fn int(value: i64) -> ComponentValue {
    ComponentValue::Int(value)
}

fn float(value: f64) -> ComponentValue {
    ComponentValue::Float(value)
}

fn vec3(x: i64, y: i64, z: i64) -> ComponentValue {
    ComponentValue::Vec3i([x, y, z])
}

fn assert_invalid_value(result: Result<(), SchemaError>, component: &str) {
    match result {
        Err(SchemaError::InvalidValue {
            entity: None,
            component: name,
            message,
        }) => {
            assert_eq!(name, component);
            assert!(!message.is_empty());
        }
        other => panic!("expected InvalidValue for {component}, got {other:?}"),
    }
}

#[test]
fn bool_int_float_and_text_kinds_check_types_and_bounds() {
    // Bool.
    let bool_schema = ComponentSchema::bool("flag").unwrap();
    assert_eq!(bool_schema.kind, ValueKind::Bool);
    assert!(bool_schema.validate(&ComponentValue::Bool(true)).is_ok());
    assert!(bool_schema.validate(&ComponentValue::Bool(false)).is_ok());
    for bad in [int(0), text("true"), ComponentValue::Null] {
        assert_invalid_value(bool_schema.validate(&bad), "flag");
    }

    // Int: inclusive bounds.
    let int_schema = ComponentSchema::int("hp", -5, 5).unwrap();
    assert_eq!(int_schema.kind, ValueKind::Int { min: -5, max: 5 });
    for good in [-5, 0, 5] {
        assert!(int_schema.validate(&int(good)).is_ok());
    }
    for bad in [-6, 6, i64::MIN, i64::MAX] {
        assert_invalid_value(int_schema.validate(&int(bad)), "hp");
    }
    for bad in [float(0.0), text("0"), ComponentValue::Null, vec3(0, 0, 0)] {
        assert_invalid_value(int_schema.validate(&bad), "hp");
    }
    // A single-value range.
    let exact = ComponentSchema::int("one", 1, 1).unwrap();
    assert!(exact.validate(&int(1)).is_ok());
    assert_invalid_value(exact.validate(&int(0)), "one");
    assert_invalid_value(exact.validate(&int(2)), "one");
    // Extremes are representable.
    let wide = ComponentSchema::int("wide", i64::MIN, i64::MAX).unwrap();
    assert!(wide.validate(&int(i64::MIN)).is_ok());
    assert!(wide.validate(&int(i64::MAX)).is_ok());

    // Float: finite bounds, values must be actual Floats.
    let float_schema = ComponentSchema::float("ratio", -1.5, 2.5).unwrap();
    assert_eq!(
        float_schema.kind,
        ValueKind::Float {
            min: -1.5,
            max: 2.5
        }
    );
    for good in [-1.5, -0.0, 0.0, 1.0, 2.5] {
        assert!(float_schema.validate(&float(good)).is_ok());
    }
    for bad in [-1.500_001, 2.500_001, f64::MAX, f64::MIN] {
        assert_invalid_value(float_schema.validate(&float(bad)), "ratio");
    }
    // Non-finite floats fail the generic value validation too.
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_invalid_value(float_schema.validate(&float(bad)), "ratio");
    }
    // Int is not accepted where Float is required.
    assert_invalid_value(float_schema.validate(&int(0)), "ratio");
    assert_invalid_value(float_schema.validate(&text("1.0")), "ratio");

    // Text: UTF-8 byte length.
    let text_schema = ComponentSchema::text("label", 3).unwrap();
    assert_eq!(text_schema.kind, ValueKind::Text { max_bytes: 3 });
    for good in ["", "abc", "é", "✓"] {
        assert!(text_schema.validate(&text(good)).is_ok());
    }
    for bad in ["abcd", "éé", "✓✓"] {
        assert_invalid_value(text_schema.validate(&text(bad)), "label");
    }
    for bad in [int(1), ComponentValue::Bool(true), ComponentValue::Null] {
        assert_invalid_value(text_schema.validate(&bad), "label");
    }
    // Zero-byte text only accepts the empty string.
    let empty_only = ComponentSchema::text("empty", 0).unwrap();
    assert!(empty_only.validate(&text("")).is_ok());
    assert_invalid_value(empty_only.validate(&text("a")), "empty");
    // The generic string-size limit still applies when max_bytes is larger.
    let huge = ComponentSchema::text("huge", MAX_STRING_BYTES * 2).unwrap();
    assert!(huge.validate(&text(&"x".repeat(MAX_STRING_BYTES))).is_ok());
    assert_invalid_value(
        huge.validate(&text(&"x".repeat(MAX_STRING_BYTES + 1))),
        "huge",
    );
}

#[test]
fn vec3i_kind_uses_one_unified_range_for_every_axis() {
    let bounded = ComponentSchema::vec3i("offset", Some(-2), Some(3)).unwrap();
    assert_eq!(
        bounded.kind,
        ValueKind::Vec3i {
            min: Some(-2),
            max: Some(3)
        }
    );
    assert!(bounded.validate(&vec3(-2, 0, 3)).is_ok());
    assert!(bounded.validate(&vec3(0, 0, 0)).is_ok());
    for bad in [
        vec3(-3, 0, 0),
        vec3(0, 4, 0),
        vec3(0, 0, -3),
        vec3(0, 0, 4),
        vec3(i64::MIN, 0, 0),
        vec3(0, i64::MAX, 0),
    ] {
        assert_invalid_value(bounded.validate(&bad), "offset");
    }
    assert_invalid_value(bounded.validate(&int(0)), "offset");
    assert_invalid_value(
        bounded.validate(&ComponentValue::List(vec![int(0)])),
        "offset",
    );

    // Lower bound only.
    let min_only = ComponentSchema::vec3i("nonneg", Some(0), None).unwrap();
    assert!(min_only.validate(&vec3(0, 5, i64::MAX)).is_ok());
    assert_invalid_value(min_only.validate(&vec3(0, -1, 0)), "nonneg");
    // Upper bound only.
    let max_only = ComponentSchema::vec3i("nonpos", None, Some(0)).unwrap();
    assert!(max_only.validate(&vec3(i64::MIN, -5, 0)).is_ok());
    assert_invalid_value(max_only.validate(&vec3(0, 0, 1)), "nonpos");
    // Unbounded.
    let unbounded = ComponentSchema::vec3i("free", None, None).unwrap();
    assert!(unbounded.validate(&vec3(i64::MIN, 0, i64::MAX)).is_ok());

    // Invalid bounds are rejected at construction.
    assert!(matches!(
        ComponentSchema::vec3i("bad", Some(5), Some(4)),
        Err(SchemaError::InvalidSchema { .. })
    ));
    assert!(ComponentSchema::vec3i("point", Some(1), Some(1)).is_ok());
}

#[test]
fn transform_and_any_kinds_validate_through_their_documented_rules() {
    let transform_schema = ComponentSchema::transform("transform").unwrap();
    assert_eq!(transform_schema.kind, ValueKind::Transform);
    let valid = Transform::from_translation([1, 2, 3])
        .with_rotation_q30([0, 0, 759_250_125, 759_250_125])
        .with_scale_q16([Q16_ONE, 2 * Q16_ONE, Q16_ONE])
        .to_component_value()
        .unwrap();
    assert!(transform_schema.validate(&valid).is_ok());
    assert!(transform_schema
        .validate(&Transform::identity().to_component_value().unwrap())
        .is_ok());

    // Non-maps, incomplete maps, extra keys and failing transforms are rejected.
    assert_invalid_value(transform_schema.validate(&int(7)), "transform");
    let mut missing = match valid.clone() {
        ComponentValue::Map(map) => map,
        other => panic!("expected map, got {other:?}"),
    };
    missing.remove("scale_q16");
    assert_invalid_value(
        transform_schema.validate(&ComponentValue::Map(missing)),
        "transform",
    );
    let mut extra = match valid.clone() {
        ComponentValue::Map(map) => map,
        other => panic!("expected map, got {other:?}"),
    };
    extra.insert("extra".to_owned(), ComponentValue::Null);
    assert_invalid_value(
        transform_schema.validate(&ComponentValue::Map(extra)),
        "transform",
    );
    let mut zero_scale = match valid {
        ComponentValue::Map(map) => map,
        other => panic!("expected map, got {other:?}"),
    };
    zero_scale.insert(
        "scale_q16".to_owned(),
        ComponentValue::List(vec![int(0), int(Q16_ONE.into()), int(Q16_ONE.into())]),
    );
    assert_invalid_value(
        transform_schema.validate(&ComponentValue::Map(zero_scale)),
        "transform",
    );
    let bad_rotation = Transform::identity()
        .with_rotation_q30([0, 0, 0, 0])
        .to_component_value();
    assert!(bad_rotation.is_err());

    // Any accepts every generically valid value.
    let any_schema = ComponentSchema::any("payload").unwrap();
    assert_eq!(any_schema.kind, ValueKind::Any);
    let mut map = BTreeMap::new();
    map.insert(
        "k".to_owned(),
        ComponentValue::List(vec![ComponentValue::Null]),
    );
    for good in [
        ComponentValue::Null,
        ComponentValue::Bool(true),
        int(-9),
        float(1.5),
        text("anything"),
        vec3(1, 2, 3),
        ComponentValue::List(vec![ComponentValue::Null, int(1)]),
        ComponentValue::Map(map),
    ] {
        assert!(any_schema.validate(&good).is_ok());
    }
    // Generic limits still apply: non-finite floats, long strings, deep values.
    assert_invalid_value(any_schema.validate(&float(f64::NAN)), "payload");
    assert_invalid_value(
        any_schema.validate(&text(&"x".repeat(MAX_STRING_BYTES + 1))),
        "payload",
    );
    let mut deep = ComponentValue::Null;
    for _ in 0..40 {
        deep = ComponentValue::List(vec![deep]);
    }
    assert_invalid_value(any_schema.validate(&deep), "payload");
}

#[test]
fn schema_constructors_defaults_required_flag_and_definition_validation() {
    // Constructor helpers mirror the ValueKind constructors.
    assert_eq!(ValueKind::bool(), ValueKind::Bool);
    assert_eq!(ValueKind::int(0, 1), ValueKind::Int { min: 0, max: 1 });
    assert_eq!(
        ValueKind::float(0.0, 1.0),
        ValueKind::Float { min: 0.0, max: 1.0 }
    );
    assert_eq!(ValueKind::text(8), ValueKind::Text { max_bytes: 8 });
    assert_eq!(
        ValueKind::vec3i(Some(-1), None),
        ValueKind::Vec3i {
            min: Some(-1),
            max: None
        }
    );
    assert_eq!(ValueKind::transform(), ValueKind::Transform);
    assert_eq!(ValueKind::any(), ValueKind::Any);

    let schema = ComponentSchema::new("health", ValueKind::int(0, 100)).unwrap();
    assert_eq!(schema.name, "health");
    assert_eq!(schema.default, None);
    assert_eq!(schema.default_value(), None);
    assert!(!schema.required);
    assert_eq!(ComponentSchema::int("health", 0, 100).unwrap(), schema);
    assert_eq!(
        ComponentSchema::bool("on").unwrap(),
        ComponentSchema::new("on", ValueKind::bool()).unwrap()
    );
    assert_eq!(
        ComponentSchema::float("f", -0.5, 0.5).unwrap(),
        ComponentSchema::new("f", ValueKind::float(-0.5, 0.5)).unwrap()
    );
    assert_eq!(
        ComponentSchema::text("t", 12).unwrap(),
        ComponentSchema::new("t", ValueKind::text(12)).unwrap()
    );
    assert_eq!(
        ComponentSchema::vec3i("v", Some(0), None).unwrap(),
        ComponentSchema::new("v", ValueKind::vec3i(Some(0), None)).unwrap()
    );
    assert_eq!(
        ComponentSchema::transform("transform").unwrap(),
        ComponentSchema::new("transform", ValueKind::transform()).unwrap()
    );
    assert_eq!(
        ComponentSchema::any("x").unwrap(),
        ComponentSchema::new("x", ValueKind::any()).unwrap()
    );

    // Defaults are validated against the schema that owns them.
    let with_default = schema.clone().with_default(100i64).unwrap();
    assert_eq!(with_default.default_value(), Some(&int(100)));
    assert!(with_default.clone().required(true).required);
    assert!(!with_default.required(false).required);
    assert!(matches!(
        schema.clone().with_default(101i64),
        Err(SchemaError::InvalidValue {
            entity: None,
            ref component,
            ..
        }) if component == "health"
    ));
    assert!(matches!(
        schema.clone().with_default("full"),
        Err(SchemaError::InvalidValue { .. })
    ));
    assert!(ComponentSchema::bool("on")
        .unwrap()
        .with_default(true)
        .is_ok());
    assert!(ComponentSchema::float("f", 0.0, 1.0)
        .unwrap()
        .with_default(0.5)
        .is_ok());
    assert!(ComponentSchema::float("f", 0.0, 1.0)
        .unwrap()
        .with_default(1.5)
        .is_err());
    assert!(ComponentSchema::transform("transform")
        .unwrap()
        .with_default(Transform::identity().to_component_value().unwrap())
        .is_ok());
    assert!(ComponentSchema::text("label", 4)
        .unwrap()
        .with_default("abcd")
        .is_ok());
    assert!(ComponentSchema::text("label", 4)
        .unwrap()
        .with_default("abcde")
        .is_err());

    // Bad names and bad bounds are rejected with clear variants.
    for bad_name in ["", "Upper", "has space", "slash/name"] {
        assert!(matches!(
            ComponentSchema::any(bad_name),
            Err(SchemaError::InvalidName(ref name)) if name == bad_name
        ));
    }
    assert!(matches!(
        ComponentSchema::int("x", 5, 4),
        Err(SchemaError::InvalidSchema { ref name, .. }) if name == "x"
    ));
    assert!(matches!(
        ComponentSchema::float("x", f64::NAN, 1.0),
        Err(SchemaError::InvalidSchema { .. })
    ));
    assert!(matches!(
        ComponentSchema::float("x", 0.0, f64::INFINITY),
        Err(SchemaError::InvalidSchema { .. })
    ));
    assert!(matches!(
        ComponentSchema::float("x", 2.0, 1.0),
        Err(SchemaError::InvalidSchema { .. })
    ));

    // Public fields can be set directly; validate_definition re-checks them.
    let literal = ComponentSchema {
        name: "lit".to_owned(),
        kind: ValueKind::int(0, 10),
        default: Some(int(5)),
        required: true,
    };
    assert!(literal.validate_definition().is_ok());
    let bad_default = ComponentSchema {
        default: Some(int(11)),
        ..literal.clone()
    };
    assert!(matches!(
        bad_default.validate_definition(),
        Err(SchemaError::InvalidValue { ref component, .. }) if component == "lit"
    ));
    let bad_bounds = ComponentSchema {
        kind: ValueKind::int(10, 0),
        default: None,
        ..literal.clone()
    };
    assert!(matches!(
        bad_bounds.validate_definition(),
        Err(SchemaError::InvalidSchema { .. })
    ));
    let bad_name = ComponentSchema {
        name: "BAD".to_owned(),
        default: None,
        ..literal.clone()
    };
    assert!(matches!(
        bad_name.validate_definition(),
        Err(SchemaError::InvalidName(_))
    ));
    // A hand-built schema with invalid bounds also refuses to validate values.
    assert!(matches!(
        bad_bounds.validate(&int(5)),
        Err(SchemaError::InvalidSchema { .. })
    ));
    // Descriptions mention the kind.
    assert!(literal.kind.describe().contains("Int"));
    assert!(ValueKind::Bool.describe().contains("Bool"));
    assert!(ValueKind::Transform.describe().contains("Transform"));
    assert!(ValueKind::vec3i(Some(0), Some(2))
        .describe()
        .contains("Vec3i"));
    assert_eq!(ValueKind::int(0, 1).name(), "int");
    for kind in [
        ValueKind::bool(),
        ValueKind::int(0, 1),
        ValueKind::float(0.0, 1.0),
        ValueKind::text(1),
        ValueKind::vec3i(None, None),
        ValueKind::transform(),
        ValueKind::any(),
    ] {
        assert!(!kind.describe().is_empty());
    }
}

#[test]
fn registry_register_duplicate_limit_remove_and_builtins() {
    let mut registry = ComponentRegistry::new();
    assert_eq!(registry, ComponentRegistry::default());
    assert!(registry.is_empty());
    assert_eq!(registry.len(), 0);
    assert!(registry.iter().next().is_none());
    for (name, schema) in [
        ("zeta", ComponentSchema::any("zeta").unwrap()),
        ("alpha", ComponentSchema::text("alpha", 10).unwrap()),
        ("mid", ComponentSchema::bool("mid").unwrap()),
    ] {
        registry.register(schema).unwrap();
        let _ = name;
    }
    assert_eq!(registry.len(), 3);
    assert_eq!(registry.names(), vec!["alpha", "mid", "zeta"]);
    let iterated: Vec<&str> = registry.iter().map(|(name, _)| name).collect();
    assert_eq!(iterated, vec!["alpha", "mid", "zeta"]);
    assert!(registry.contains("mid"));
    assert!(registry.get("mid").is_some());
    assert!(registry.get("missing").is_none());

    // Duplicate names are rejected.
    let before = registry.to_text();
    assert_eq!(
        registry.register(ComponentSchema::int("mid", 0, 1).unwrap()),
        Err(SchemaError::Duplicate("mid".to_owned()))
    );
    // Invalid definitions are rejected without changing the registry.
    let bad_default = ComponentSchema {
        name: "bad".to_owned(),
        kind: ValueKind::int(0, 1),
        default: Some(int(9)),
        required: false,
    };
    assert!(matches!(
        registry.register(bad_default),
        Err(SchemaError::InvalidValue { .. })
    ));
    let bad_name = ComponentSchema {
        name: "Bad".to_owned(),
        kind: ValueKind::any(),
        default: None,
        required: false,
    };
    assert!(matches!(
        registry.register(bad_name),
        Err(SchemaError::InvalidName(_))
    ));
    assert_eq!(registry.to_text(), before);

    // remove returns the old schema.
    let removed = registry.remove("mid").unwrap();
    assert_eq!(removed, ComponentSchema::bool("mid").unwrap());
    assert_eq!(registry.remove("mid"), None);
    assert_eq!(registry.names(), vec!["alpha", "zeta"]);

    // Built-ins: name (Text 4096), visible (Bool), transform (Transform).
    let builtins = ComponentRegistry::with_builtins();
    assert_eq!(builtins.len(), 3);
    assert_eq!(builtins.names(), vec!["name", "transform", "visible"]);
    assert_eq!(
        builtins.get("name").unwrap().kind,
        ValueKind::Text {
            max_bytes: MAX_STRING_BYTES
        }
    );
    assert_eq!(MAX_STRING_BYTES, 4096);
    assert_eq!(builtins.get("visible").unwrap().kind, ValueKind::Bool);
    assert_eq!(
        builtins.get("transform").unwrap().kind,
        ValueKind::Transform
    );
    for name in ["name", "visible", "transform"] {
        let schema = builtins.get(name).unwrap();
        assert_eq!(schema.name, name);
        assert_eq!(schema.default, None);
        assert!(!schema.required);
    }
    assert!(builtins
        .validate_value("name", &text(&"n".repeat(MAX_STRING_BYTES)))
        .is_ok());
    assert!(builtins
        .validate_value("name", &text(&"n".repeat(MAX_STRING_BYTES + 1)))
        .is_err());
    assert!(builtins.validate_value("name", &int(1)).is_err());
    assert!(builtins
        .validate_value("visible", &ComponentValue::Bool(true))
        .is_ok());
    assert!(builtins.validate_value("visible", &int(1)).is_err());
    assert!(builtins
        .validate_value(
            "transform",
            &Transform::from_translation([1, 2, 3])
                .to_component_value()
                .unwrap()
        )
        .is_ok());
    assert!(builtins.validate_value("transform", &int(1)).is_err());

    // Capacity: the registry holds exactly MAX_COMPONENT_SCHEMAS schemas.
    let mut full = ComponentRegistry::new();
    for index in 0..MAX_COMPONENT_SCHEMAS {
        full.register(ComponentSchema::any(&format!("s{index:03}")).unwrap())
            .unwrap();
    }
    assert_eq!(full.len(), MAX_COMPONENT_SCHEMAS);
    assert_eq!(
        full.register(ComponentSchema::any("overflow").unwrap()),
        Err(SchemaError::LimitExceeded {
            what: "component schemas",
            limit: MAX_COMPONENT_SCHEMAS
        })
    );
    assert!(!full.contains("overflow"));
    full.remove("s000").unwrap();
    full.register(ComponentSchema::any("overflow").unwrap())
        .unwrap();
    assert_eq!(full.len(), MAX_COMPONENT_SCHEMAS);
}

#[test]
fn registry_validate_value_and_validate_scene_policies_without_side_effects() {
    let mut registry = ComponentRegistry::with_builtins();
    registry
        .register(
            ComponentSchema::int("hp", 0, 100)
                .unwrap()
                .with_default(100i64)
                .unwrap()
                .required(true),
        )
        .unwrap();
    registry
        .register(ComponentSchema::any("tag").unwrap())
        .unwrap();

    // validate_value: known schema, mismatch names the component, unknown
    // names are Unregistered with no entity.
    assert!(registry.validate_value("hp", &int(100)).is_ok());
    match registry.validate_value("hp", &int(101)) {
        Err(SchemaError::InvalidValue {
            entity: None,
            component,
            message,
        }) => {
            assert_eq!(component, "hp");
            assert!(message.contains("101"));
            assert!(message.contains("0..=100"));
        }
        other => panic!("unexpected result {other:?}"),
    }
    assert_eq!(
        registry.validate_value("mystery", &int(1)),
        Err(SchemaError::Unregistered {
            component: "mystery".to_owned(),
            entity: None
        })
    );

    // Build a scene with valid built-ins, a custom component and an unknown one.
    let mut scene = Scene::new();
    let hero = scene.spawn_named("hero").unwrap();
    scene.set_visible(hero, true).unwrap();
    scene
        .set_transform(hero, Transform::from_translation([1, 2, 3]))
        .unwrap();
    scene.set_component(hero, "hp", int(10)).unwrap();
    scene
        .set_component(hero, "mystery", text("unregistered"))
        .unwrap();
    let foe = scene.spawn_named("foe").unwrap();
    scene.set_component(foe, "hp", int(200)).unwrap();
    scene.drain_events().for_each(drop);

    let before_text = scene.to_text();
    let before_next = scene.next_id();
    let before_events = scene.queued_event_count();
    let before_dropped = scene.dropped_events();

    // allow_unknown = false: the bad known value wins over the unknown one for
    // the entity order (hero has the unknown component but is visited first:
    // its components are ordered, so "hp" passes and "mystery" fails first).
    match registry.validate_scene(&scene, false) {
        Err(SchemaError::Unregistered { component, entity }) => {
            assert_eq!(component, "mystery");
            assert_eq!(entity, Some(hero));
            let rendered = SchemaError::Unregistered { component, entity }.to_string();
            assert!(rendered.contains("mystery"));
            assert!(rendered.contains(&hero.to_string()));
        }
        other => panic!("expected Unregistered, got {other:?}"),
    }
    // allow_unknown = true: the unknown component is skipped but the bad hp on
    // `foe` is still reported with entity and component name.
    match registry.validate_scene(&scene, true) {
        Err(error @ SchemaError::InvalidValue { .. }) => {
            let rendered = error.to_string();
            assert!(rendered.contains("hp"));
            assert!(rendered.contains(&foe.to_string()));
            assert!(rendered.contains("200"));
            assert!(matches!(
                error,
                SchemaError::InvalidValue {
                    entity: Some(entity),
                    ref component,
                    ..
                } if entity == foe && component == "hp"
            ));
        }
        other => panic!("expected InvalidValue, got {other:?}"),
    }
    // Validation never mutates the scene.
    assert_eq!(scene.to_text(), before_text);
    assert_eq!(scene.next_id(), before_next);
    assert_eq!(scene.queued_event_count(), before_events);
    assert_eq!(scene.dropped_events(), before_dropped);

    // Fix the bad value: only the unknown component remains.
    scene.set_component(foe, "hp", int(55)).unwrap();
    scene.drain_events().for_each(drop);
    assert!(matches!(
        registry.validate_scene(&scene, false),
        Err(SchemaError::Unregistered {
            entity: Some(entity),
            ..
        }) if entity == hero
    ));
    assert!(registry.validate_scene(&scene, true).is_ok());
    // Removing the unknown component makes the strict policy pass.
    scene.remove_component(hero, "mystery").unwrap();
    scene.drain_events().for_each(drop);
    let snapshot = scene.to_text();
    assert!(registry.validate_scene(&scene, false).is_ok());
    assert_eq!(scene.to_text(), snapshot);
    assert_eq!(scene.queued_event_count(), 0);

    // A non-text `name` or non-map `transform` fails built-in validation with
    // the entity and component named.
    scene.set_component(foe, "name", int(1)).unwrap();
    match registry.validate_scene(&scene, true) {
        Err(SchemaError::InvalidValue {
            entity: Some(entity),
            component,
            ..
        }) => {
            assert_eq!(entity, foe);
            assert_eq!(component, "name");
        }
        other => panic!("expected InvalidValue, got {other:?}"),
    }
    // Empty scenes validate under both policies.
    assert!(registry.validate_scene(&Scene::new(), false).is_ok());
    assert!(registry.validate_scene(&Scene::new(), true).is_ok());
    // Empty registry with allow_unknown=false rejects any component.
    let empty_registry = ComponentRegistry::new();
    assert!(empty_registry.validate_scene(&Scene::new(), false).is_ok());
    assert!(matches!(
        empty_registry.validate_scene(&scene, false),
        Err(SchemaError::Unregistered {
            entity: Some(_),
            ..
        })
    ));
    assert!(empty_registry.validate_scene(&scene, true).is_ok());
    assert_eq!(scene.iter_entities().count(), 2);
}

#[test]
fn registry_text_roundtrip_is_canonical_sorted_and_covers_every_kind() {
    let empty = ComponentRegistry::new();
    assert_eq!(empty.to_text(), "trit-component-schema 1\n");
    assert_eq!(empty.try_to_text().unwrap(), "trit-component-schema 1\n");
    assert_eq!(
        ComponentRegistry::from_text("trit-component-schema 1\n").unwrap(),
        empty
    );
    assert_eq!(
        ComponentRegistry::from_text("trit-component-schema 1").unwrap(),
        empty
    );

    // Exact canonical bytes for one schema.
    let single = ComponentRegistry::from_text(
        "trit-component-schema 1\ncomponent health\nkind int 0 100\ndefault int:100\nrequired true\nend\n",
    )
    .unwrap();
    assert_eq!(
        single.to_text(),
        "trit-component-schema 1\ncomponent health\nkind int 0 100\ndefault int:100\nrequired true\nend\n"
    );
    assert_eq!(
        single.get("health").unwrap().default_value(),
        Some(&int(100))
    );
    assert!(single.get("health").unwrap().required);

    // A registry covering every kind, with insertion order different from the
    // sorted order and defaults that exercise escaping and containers.
    let mut full = ComponentRegistry::new();
    full.register(ComponentSchema::bool("z-bool").unwrap())
        .unwrap();
    full.register(
        ComponentSchema::int("a-int", -5, 5)
            .unwrap()
            .with_default(-5i64)
            .unwrap()
            .required(true),
    )
    .unwrap();
    full.register(
        ComponentSchema::float("b-float", -1.5, 2.25)
            .unwrap()
            .with_default(2.25)
            .unwrap(),
    )
    .unwrap();
    full.register(
        ComponentSchema::text("c-text", 8)
            .unwrap()
            .with_default("héllo")
            .unwrap(),
    )
    .unwrap();
    full.register(
        ComponentSchema::vec3i("d-vec", Some(-7), Some(9))
            .unwrap()
            .with_default(vec3(-7, 0, 9))
            .unwrap(),
    )
    .unwrap();
    full.register(ComponentSchema::vec3i("e-vec", Some(0), None).unwrap())
        .unwrap();
    full.register(ComponentSchema::vec3i("f-vec", None, Some(0)).unwrap())
        .unwrap();
    full.register(ComponentSchema::vec3i("g-vec", None, None).unwrap())
        .unwrap();
    full.register(
        ComponentSchema::transform("h-transform")
            .unwrap()
            .with_default(
                Transform::from_translation([1, -2, 3])
                    .to_component_value()
                    .unwrap(),
            )
            .unwrap(),
    )
    .unwrap();
    let mut payload = BTreeMap::new();
    payload.insert(
        "a".to_owned(),
        ComponentValue::List(vec![ComponentValue::Null]),
    );
    payload.insert("text".to_owned(), text("line\nbreak ✓ \"q\""));
    full.register(
        ComponentSchema::any("i-any")
            .unwrap()
            .with_default(ComponentValue::Map(payload))
            .unwrap()
            .required(true),
    )
    .unwrap();
    let text = full.to_text();
    assert_eq!(text, full.to_text());
    assert_eq!(text, full.try_to_text().unwrap());
    assert!(text.starts_with(COMPONENT_SCHEMA_HEADER));
    assert!(text.starts_with("trit-component-schema 1\n"));
    assert_eq!(full.names(), {
        let mut names = full.names();
        names.sort_unstable();
        names
    });
    let mut positions = Vec::new();
    for name in full.names() {
        let needle = format!("component {name}\n");
        positions.push(text.find(&needle).unwrap());
    }
    let mut sorted_positions = positions.clone();
    sorted_positions.sort_unstable();
    assert_eq!(positions, sorted_positions);
    assert!(text.contains("component a-int\nkind int -5 5\ndefault int:-5\nrequired true\nend\n"));
    assert!(text.contains(
        "component b-float\nkind float -1.5 2.25\ndefault float:2.25\nrequired false\nend\n"
    ));
    assert!(text.contains(
        "component d-vec\nkind vec3i -7 9\ndefault vec3i(-7,0,9)\nrequired false\nend\n"
    ));
    assert!(text.contains("component e-vec\nkind vec3i 0 none\n"));
    assert!(text.contains("component f-vec\nkind vec3i none 0\n"));
    assert!(text.contains("component g-vec\nkind vec3i none none\n"));
    assert!(text.contains("component z-bool\nkind bool\ndefault none\nrequired false\nend\n"));

    let restored = ComponentRegistry::from_text(&text).unwrap();
    assert_eq!(restored, full);
    assert_eq!(restored.to_text(), text);
    for (name, schema) in full.iter() {
        assert_eq!(restored.get(name), Some(schema));
    }
    // Missing final newline is accepted and canonicalized.
    assert_eq!(
        ComponentRegistry::from_text(text.strip_suffix('\n').unwrap())
            .unwrap()
            .to_text(),
        text
    );
    // Escaped spellings canonicalize.
    let escaped = "trit-component-schema 1\ncomponent a\nkind text 4\ndefault text:\"\\u{41}\"\nrequired false\nend\n";
    assert_eq!(
        ComponentRegistry::from_text(escaped).unwrap().to_text(),
        "trit-component-schema 1\ncomponent a\nkind text 4\ndefault text:\"A\"\nrequired false\nend\n"
    );
    // Built-ins roundtrip too.
    let builtins = ComponentRegistry::with_builtins();
    assert_eq!(
        ComponentRegistry::from_text(&builtins.to_text()).unwrap(),
        builtins
    );
    // Registering a duplicate built-in fails as documented.
    assert_eq!(
        builtins_register_duplicate(),
        Err(SchemaError::Duplicate("transform".to_owned()))
    );
}

fn builtins_register_duplicate() -> Result<(), SchemaError> {
    let mut registry = ComponentRegistry::with_builtins();
    registry.register(
        ComponentSchema::transform("transform")
            .unwrap()
            .with_default(
                Transform::from_translation([1, 2, 3])
                    .to_component_value()
                    .unwrap(),
            )
            .unwrap(),
    )
}

#[test]
fn registry_bad_text_is_rejected_strictly() {
    fn assert_bad(text: &str) {
        assert!(
            ComponentRegistry::from_text(text).is_err(),
            "expected registry parse failure for {text:?}"
        );
    }
    let good =
        "trit-component-schema 1\ncomponent a\nkind int 0 10\ndefault none\nrequired false\nend\n";
    let parsed = ComponentRegistry::from_text(good).unwrap();
    assert_eq!(parsed.to_text(), good);

    // Headers and empty content.
    assert_bad("");
    assert_bad("\n");
    assert_bad("trit-component-schema 2\n");
    assert_bad("trit-prefab-lib 1\n");
    assert_bad("trit-component-schema 1\n\n");
    assert_bad("trit-component-schema 1\ngarbage\n");

    // Missing or malformed block lines.
    assert_bad("trit-component-schema 1\ncomponent a\nkind bool\ndefault none\nrequired false\n");
    assert_bad("trit-component-schema 1\ncomponent a\nkind bool\ndefault none\nend\n");
    assert_bad("trit-component-schema 1\ncomponent a\nkind bool\ndefault none\nrequired false\nextra\nend\n");
    assert_bad("trit-component-schema 1\ncomponent a\ndefault none\nrequired false\nend\n");
    assert_bad("trit-component-schema 1\ncomponent a\nkind bool\nrequired false\nend\n");
    assert_bad(
        "trit-component-schema 1\ncomponent a\nkind bool\ndefault none\nrequired maybe\nend\n",
    );
    assert_bad("trit-component-schema 1\ncomponent a\nkind bool\ndefault none\nrequired true\n");
    assert_bad(
        "trit-component-schema 1\ncomponent a\nkind bool\ndefault none\nrequired false\nend\nend\n",
    );

    // Names: invalid, duplicate, unsorted.
    assert_bad(
        "trit-component-schema 1\ncomponent Bad\nkind bool\ndefault none\nrequired false\nend\n",
    );
    assert_bad(
        "trit-component-schema 1\ncomponent \nkind bool\ndefault none\nrequired false\nend\n",
    );
    assert_bad("trit-component-schema 1\ncomponent a\nkind bool\ndefault none\nrequired false\nend\ncomponent a\nkind bool\ndefault none\nrequired false\nend\n");
    assert_bad("trit-component-schema 1\ncomponent b\nkind bool\ndefault none\nrequired false\nend\ncomponent a\nkind bool\ndefault none\nrequired false\nend\n");

    // Kinds: unknown, wrong arity, non-canonical numbers, bad bounds.
    for kind in [
        "unknown",
        "bool extra",
        "int 0",
        "int 0 1 2",
        "int 01 5",
        "int 5 1",
        "int -0 5",
        "float 1 2 extra",
        "float 1.0 2.0",
        "float NaN 1",
        "float 0 inf",
        "float -inf 0",
        "float 2 1",
        "text",
        "text 01",
        "text -1",
        "vec3i none",
        "vec3i none none none",
        "vec3i 5 1",
        "vec3i 01 none",
        "transform extra",
        "any extra",
        "",
    ] {
        let text = format!(
            "trit-component-schema 1\ncomponent a\nkind {kind}\ndefault none\nrequired false\nend\n"
        );
        assert_bad(&text);
    }
    // Canonical spellings that are valid.
    for kind in [
        "bool",
        "int -9223372036854775808 9223372036854775807",
        "float -1.5 2",
        "float 0 1",
        "text 0",
        "text 4096",
        "vec3i -5 none",
        "vec3i none 5",
        "vec3i none none",
        "transform",
        "any",
    ] {
        let text = format!(
            "trit-component-schema 1\ncomponent a\nkind {kind}\ndefault none\nrequired false\nend\n"
        );
        let registry = ComponentRegistry::from_text(&text).unwrap();
        assert_eq!(registry.to_text(), text, "kind {kind:?}");
    }

    // Defaults: malformed, mismatched with the kind, or invalid values.
    for line in [
        "default",
        "default ",
        "default nope",
        "default none extra",
        "default int:100",
        "default float:1",
        "default text:\"hi\"",
        "default float:NaN",
        "default int:9223372036854775808",
        "default list[int:1,]",
    ] {
        let text = format!(
            "trit-component-schema 1\ncomponent a\nkind int 0 10\n{line}\nrequired false\nend\n"
        );
        assert_bad(&text);
    }
    let ok_default = "trit-component-schema 1\ncomponent a\nkind int 0 10\ndefault int:10\nrequired false\nend\n";
    assert_eq!(
        ComponentRegistry::from_text(ok_default).unwrap().to_text(),
        ok_default
    );

    // Trailing data, blank lines, raw carriage returns.
    assert_bad(&format!("{good}\n"));
    assert_bad(&format!("{good}trailing\n"));
    assert_bad(&good.replace('\n', "\r\n"));

    // Schema count limit (limit + 1 blocks).
    let block = |index: usize, default: &str| {
        format!("component s{index:04}\nkind int 0 10\ndefault {default}\nrequired false\nend\n")
    };
    let mut exact = String::from("trit-component-schema 1\n");
    for index in 0..MAX_COMPONENT_SCHEMAS {
        exact.push_str(&block(index, "none"));
    }
    let parsed = ComponentRegistry::from_text(&exact).unwrap();
    assert_eq!(parsed.len(), MAX_COMPONENT_SCHEMAS);
    assert_eq!(parsed.to_text(), exact);
    let mut too_many = exact.clone();
    too_many.push_str(&block(MAX_COMPONENT_SCHEMAS, "none"));
    assert!(matches!(
        ComponentRegistry::from_text(&too_many),
        Err(SchemaError::Parse { .. })
    ));

    // Oversized documents are rejected before parsing.
    let huge = "x".repeat(MAX_TEXT_BYTES + 1);
    assert!(matches!(
        ComponentRegistry::from_text(&huge),
        Err(SchemaError::TextTooLarge { bytes, limit })
            if bytes == MAX_TEXT_BYTES + 1 && limit == MAX_TEXT_BYTES
    ));
}

#[test]
fn schema_error_display_and_error_trait_are_informative() {
    fn assert_error_trait<E: std::error::Error + Send + Sync + 'static>() {}
    assert_error_trait::<SchemaError>();

    let cases = [
        (SchemaError::InvalidName("Bad".to_owned()), vec!["Bad"]),
        (
            SchemaError::InvalidSchema {
                name: "hp".to_owned(),
                message: "int min 5 exceeds max 4".to_owned(),
            },
            vec!["hp", "min", "max"],
        ),
        (
            SchemaError::Duplicate("hp".to_owned()),
            vec!["hp", "already registered"],
        ),
        (
            SchemaError::LimitExceeded {
                what: "component schemas",
                limit: 512,
            },
            vec!["component schemas", "512"],
        ),
        (
            SchemaError::Unregistered {
                component: "hp".to_owned(),
                entity: None,
            },
            vec!["hp", "not registered"],
        ),
        (
            SchemaError::Unregistered {
                component: "hp".to_owned(),
                entity: Some(EntityId(7)),
            },
            vec!["hp", "7", "entity"],
        ),
        (
            SchemaError::InvalidValue {
                entity: None,
                component: "hp".to_owned(),
                message: "int 200 is outside 0..=100".to_owned(),
            },
            vec!["hp", "200"],
        ),
        (
            SchemaError::InvalidValue {
                entity: Some(EntityId(3)),
                component: "hp".to_owned(),
                message: "int 200 is outside 0..=100".to_owned(),
            },
            vec!["hp", "3", "entity", "200"],
        ),
        (
            SchemaError::Parse {
                line: 4,
                message: "expected `end`".to_owned(),
            },
            vec!["line 4", "end"],
        ),
        (
            SchemaError::TextTooLarge {
                bytes: 20,
                limit: 16,
            },
            vec!["20", "16"],
        ),
    ];
    for (error, needles) in cases {
        let rendered = error.to_string();
        for needle in needles {
            assert!(
                rendered.contains(needle),
                "{rendered:?} should mention {needle:?}"
            );
        }
    }
    // SceneError stays independent of SchemaError; both are std errors.
    let scene_error: Box<dyn std::error::Error> = Box::new(SceneError::DiffConflict);
    assert!(!scene_error.to_string().is_empty());
    let _ = Prefab::from_text("trit-prefab 1\nname \"x\"\nentity 0\nparent none\nend\n").unwrap();
}
