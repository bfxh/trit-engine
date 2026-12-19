//! Direct tests for the scene emit dialect of the deterministic script VM:
//! `Script::compile_scene` / `Script::execute_scene`, dialect isolation and argument traps.

use trit_kernel::Tick;
use trit_mod::{Budgets, CompileError, Hook, RuntimeError, SceneModCommand, Script, Value};
use trit_scene::{ComponentValue, EntityId, Transform};

fn budgets() -> Budgets {
    Budgets::default()
}

fn entity(raw: u64) -> EntityId {
    EntityId::new(raw).expect("non-zero id")
}

#[test]
fn scene_dialect_emits_all_scene_commands_in_order_and_keeps_variables() {
    let source = r#"
        fn on_load {
            base = 10
            emit spawn(name = "player", parent = 0, x = 1, y = -2, z = 3)
            emit set_component(entity = 1, name = "hp", value = base + 5)
            emit set_component(entity = 1, name = "alive", value = true)
            emit set_component(entity = 1, name = "title", value = "hero")
            emit set_component_vec3(entity = 1, name = "dir", value = [4, 5, -6])
            emit set_transform(entity = 1, x = 7, y = 8, z = 9)
            emit set_name(entity = 1, name = "renamed")
            emit set_visible(entity = 1, visible = false)
            emit set_parent(entity = 2, parent = 1)
            emit remove_component(entity = 1, name = "hp")
            emit signal(text = "loaded")
            emit despawn(entity = 3)
        }
        fn on_tick {
            if tick == 2 {
                emit spawn(name = "tick", parent = 1, x = tick, y = 0, z = 0)
            }
        }
    "#;
    let script = Script::compile_scene(source, &budgets()).expect("compile scene script");
    assert!(script.has_hook(Hook::Load));
    assert!(script.has_hook(Hook::Tick));
    let mut state = script.new_state();
    let commands = script
        .execute_scene(Hook::Load, &mut state, Tick(0), &budgets())
        .expect("execute scene load");
    assert_eq!(script.variable(&state, "base"), Some(&Value::Int(10)));
    let expected = vec![
        SceneModCommand::Spawn {
            name: Some("player".to_owned()),
            parent: None,
            transform: Some(Transform::from_translation([1, -2, 3])),
            components: std::collections::BTreeMap::new(),
        },
        SceneModCommand::SetComponent {
            entity: entity(1),
            name: "hp".to_owned(),
            value: ComponentValue::Int(15),
        },
        SceneModCommand::SetComponent {
            entity: entity(1),
            name: "alive".to_owned(),
            value: ComponentValue::Bool(true),
        },
        SceneModCommand::SetComponent {
            entity: entity(1),
            name: "title".to_owned(),
            value: ComponentValue::Text("hero".to_owned()),
        },
        SceneModCommand::SetComponent {
            entity: entity(1),
            name: "dir".to_owned(),
            value: ComponentValue::Vec3i([4, 5, -6]),
        },
        SceneModCommand::SetTransform {
            entity: entity(1),
            transform: Transform::from_translation([7, 8, 9]),
        },
        SceneModCommand::SetName {
            entity: entity(1),
            name: "renamed".to_owned(),
        },
        SceneModCommand::SetVisible {
            entity: entity(1),
            visible: false,
        },
        SceneModCommand::SetParent {
            entity: entity(2),
            parent: Some(entity(1)),
        },
        SceneModCommand::RemoveComponent {
            entity: entity(1),
            name: "hp".to_owned(),
        },
        SceneModCommand::Signal("loaded".to_owned()),
        SceneModCommand::Despawn { entity: entity(3) },
    ];
    assert_eq!(commands, expected);

    let tick_commands = script
        .execute_scene(Hook::Tick, &mut state, Tick(2), &budgets())
        .expect("execute scene tick");
    assert_eq!(
        tick_commands,
        vec![SceneModCommand::Spawn {
            name: Some("tick".to_owned()),
            parent: Some(entity(1)),
            transform: Some(Transform::from_translation([2, 0, 0])),
            components: std::collections::BTreeMap::new(),
        }]
    );
    let none = script
        .execute_scene(Hook::Tick, &mut state, Tick(3), &budgets())
        .expect("no commands");
    assert!(none.is_empty());
}

#[test]
fn dialects_reject_each_others_emit_commands_and_mismatched_execution() {
    let world_emit_in_scene = Script::compile_scene(
        "fn on_load { emit spawn_box(zone = 1, center = [0,0,0], half = [1,1,1], velocity = [0,0,0], mass = 1) }",
        &budgets(),
    )
    .unwrap_err();
    assert!(world_emit_in_scene.message.contains("unknown emit command"));
    assert_eq!(
        world_emit_in_scene,
        CompileError {
            line: 1,
            message: "unknown emit command `spawn_box`".to_owned()
        }
    );

    let scene_emit_in_world = Script::compile(
        "fn on_load { emit spawn(name = \"x\", parent = 0, x = 0, y = 0, z = 0) }",
        &budgets(),
    )
    .unwrap_err();
    assert_eq!(scene_emit_in_world.message, "unknown emit command `spawn`");

    // Wrong field names are reported with the scene command's own spec.
    let bad_field = Script::compile_scene(
        "fn on_load { emit spawn(name = \"x\", parent = 0, x = 0, y = 0, w = 0) }",
        &budgets(),
    )
    .unwrap_err();
    assert!(bad_field.message.contains("unknown field `w`"));
    assert!(bad_field.message.contains("emit spawn"));
    let missing = Script::compile_scene(
        "fn on_load { emit set_component(entity = 1, name = \"x\") }",
        &budgets(),
    )
    .unwrap_err();
    assert!(missing.message.contains("missing field `value`"));
    let vector_where_scalar = Script::compile_scene(
        "fn on_load { emit set_component(entity = 1, name = \"x\", value = [1, 2, 3]) }",
        &budgets(),
    )
    .unwrap_err();
    assert!(vector_where_scalar.message.contains("scalar"));

    // Running a scene script as a world script (and vice versa) is rejected cleanly.
    let scene_script =
        Script::compile_scene("fn on_load { emit signal(text = \"s\") }", &budgets()).unwrap();
    let mut state = scene_script.new_state();
    assert!(matches!(
        scene_script.execute(Hook::Load, &mut state, Tick(0), &budgets()),
        Err(RuntimeError::Corrupt(_))
    ));
    let world_script =
        Script::compile("fn on_load { emit signal(text = \"w\") }", &budgets()).unwrap();
    let mut world_state = world_script.new_state();
    assert!(matches!(
        world_script.execute_scene(Hook::Load, &mut world_state, Tick(0), &budgets()),
        Err(RuntimeError::Corrupt(_))
    ));
}

#[test]
fn invalid_scene_arguments_and_limits_trap_with_invalid_argument() {
    let cases: &[(&str, &str)] = &[
        (
            "fn on_load { emit spawn(name = \"x\", parent = -1, x = 0, y = 0, z = 0) }",
            "parent",
        ),
        (
            "fn on_load { emit spawn(name = \"x\", parent = 0, x = true, y = 0, z = 0) }",
            "x",
        ),
        (
            "fn on_load { emit spawn(name = 5, parent = 0, x = 0, y = 0, z = 0) }",
            "name",
        ),
        (
            "fn on_load { emit despawn(entity = 0) }",
            "entity",
        ),
        (
            "fn on_load { emit set_component(entity = 1, name = \"Bad\", value = 1) }",
            "invalid component name",
        ),
        (
            "fn on_load { emit set_component(entity = 1, name = \"ok\", value = 1) }",
            "ok",
        ),
        (
            "fn on_load { emit set_component_vec3(entity = 1, name = \"dir\", value = [1, 2, true]) }",
            "int",
        ),
        (
            "fn on_load { emit set_visible(entity = 1, visible = 3) }",
            "visible",
        ),
        (
            "fn on_load { emit set_parent(entity = 1, parent = -2) }",
            "parent",
        ),
        (
            "fn on_load { emit signal(text = 5) }",
            "text",
        ),
    ];
    for (source, needle) in cases {
        let script = Script::compile_scene(source, &budgets())
            .unwrap_or_else(|error| panic!("source {source:?} should compile, got {error}"));
        let result = script.execute_scene(Hook::Load, &mut script.new_state(), Tick(0), &budgets());
        if needle == &"ok" {
            // Control case: a valid scene command produces no trap.
            assert!(result.is_ok(), "{source}");
            continue;
        }
        match result {
            Err(RuntimeError::InvalidArgument(message)) => {
                assert!(
                    message.contains(needle),
                    "{source}: {message} lacks {needle}"
                );
            }
            other => panic!("{source}: expected InvalidArgument, got {other:?}"),
        }
    }

    // The bridge signal limit (1024 bytes) is enforced even when the script budget allows
    // longer literals.
    let wide = Budgets {
        max_value_len: 2_048,
        ..Budgets::default()
    };
    let text = "x".repeat(1_025);
    let source = format!("fn on_load {{ emit signal(text = \"{text}\") }}");
    let script = Script::compile_scene(&source, &wide).expect("compiles under wide value budget");
    let mut state = script.new_state();
    let err = script
        .execute_scene(Hook::Load, &mut state, Tick(0), &wide)
        .unwrap_err();
    match err {
        RuntimeError::InvalidArgument(message) => {
            assert!(message.contains("signal"), "{message}");
            assert!(message.contains("1024"), "{message}");
        }
        other => panic!("expected InvalidArgument, got {other:?}"),
    }

    // The same limit applies to entity names through `spawn`.
    let long_name = "n".repeat(1_025);
    let source = format!(
        "fn on_load {{ emit spawn(name = \"{long_name}\", parent = 0, x = 0, y = 0, z = 0) }}"
    );
    let script = Script::compile_scene(&source, &wide).expect("compiles");
    let mut state = script.new_state();
    let err = script
        .execute_scene(Hook::Load, &mut state, Tick(0), &wide)
        .unwrap_err();
    assert!(matches!(err, RuntimeError::InvalidArgument(_)));

    // Command budgets apply to scene scripts exactly as to world scripts.
    let tight = Budgets {
        max_commands_per_hook: 1,
        ..Budgets::default()
    };
    let script = Script::compile_scene(
        "fn on_load { emit signal(text = \"a\") emit signal(text = \"b\") }",
        &tight,
    )
    .unwrap();
    let err = script
        .execute_scene(Hook::Load, &mut script.new_state(), Tick(0), &tight)
        .unwrap_err();
    assert_eq!(err, RuntimeError::CommandBudget { limit: 1 });
}
