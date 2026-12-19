//! End-to-end tests for `SceneModHost`: real mod packages with scene-dialect scripts drive a
//! real `trit_scene::Scene` through the atomic scene bridge.

mod common;

use common::{script_manifest, write_mod, TempDir};
use trit_kernel::Tick;
use trit_mod::{
    apply_scene_commands, ApiVersion, Budgets, DiagCode, HostConfig, ModId, SceneBridgeEffect,
    SceneBridgeLimits, SceneModCommand, SceneModEvent, SceneModHost,
};
use trit_scene::{ComponentValue, EntityId, Scene, SceneEvent, SceneLimits, Transform};

fn config() -> HostConfig {
    HostConfig::new(ApiVersion::new(1, 0, 0))
}

fn id(text: &str) -> ModId {
    ModId::parse(text).unwrap()
}

fn entity(raw: u64) -> EntityId {
    EntityId::new(raw).expect("non-zero entity id")
}

const SCENE_SCRIPT: &str = r#"
fn on_load {
    emit spawn(name = "mod-root", parent = 0, x = 10, y = 20, z = 30)
    emit signal(text = "loaded")
}
fn on_tick {
    if tick == 1 {
        emit set_component(entity = 2, name = "hp", value = 100)
        emit set_component_vec3(entity = 2, name = "dir", value = [1, -2, 3])
        emit set_component(entity = 2, name = "label", value = "hero")
        emit set_component(entity = 2, name = "active", value = true)
        emit set_component(entity = 2, name = "temp", value = 5)
        emit set_transform(entity = 2, x = 100, y = 0, z = 0)
        emit set_name(entity = 2, name = "renamed")
        emit set_visible(entity = 2, visible = false)
    }
    if tick == 2 {
        emit remove_component(entity = 2, name = "temp")
        emit set_parent(entity = 2, parent = 1)
        emit signal(text = "tick2")
    }
    if tick == 3 {
        emit despawn(entity = 2)
        emit signal(text = "gone")
    }
}
"#;

#[test]
fn script_commands_drive_a_real_scene_through_the_bridge() {
    let temp = TempDir::new("scene-flow");
    write_mod(
        &temp,
        "scene",
        &script_manifest("demo:scene", "1.0.0", "runtime", ""),
        SCENE_SCRIPT,
    );
    let mut host = SceneModHost::load(temp.path(), &config()).expect("load");
    let module = id("demo:scene");
    assert!(host.get(&module).unwrap().active);
    assert!(host.diagnostics().is_empty());
    assert_eq!(host.events().len(), 0);

    // on_load ran once and left two commands pending (tick 0, Hook::Load).
    let pending = host.commands().to_vec();
    assert_eq!(pending.len(), 2);
    assert_eq!(pending[0].origin.tick, Tick(0));
    assert_eq!(pending[0].origin.mod_id, module);
    assert_eq!(pending[0].origin.sequence, 0);
    match &pending[0].command {
        SceneModCommand::Spawn {
            name,
            parent,
            transform,
            components,
        } => {
            assert_eq!(name.as_deref(), Some("mod-root"));
            assert_eq!(*parent, None);
            assert_eq!(*transform, Some(Transform::from_translation([10, 20, 30])));
            assert!(components.is_empty());
        }
        other => panic!("expected Spawn, got {other:?}"),
    }
    assert_eq!(
        pending[1].command,
        SceneModCommand::Signal("loaded".to_owned())
    );

    let mut scene = Scene::new();
    let base = scene.spawn_named("host-root").expect("host root");
    scene.drain_events().for_each(drop);

    // First tick drains and applies the on_load batch first, then the tick-1 batch.
    let report = host.tick(&mut scene);
    assert_eq!(report.tick, Tick(1));
    assert_eq!(report.commands, 10);
    assert_eq!(report.reports.len(), 2);
    assert!(report.failures.is_empty());
    assert!(report.disabled.is_empty());
    assert!(host.commands().is_empty());
    assert_eq!(host.next_tick(), Tick(2));
    assert_eq!(
        report.reports[0].effects[0],
        SceneBridgeEffect::Spawned(entity(2))
    );
    assert_eq!(report.reports[0].signals, vec!["loaded".to_owned()]);

    let spawned = entity(2);
    assert!(scene.contains(spawned));
    assert_eq!(scene.name(spawned), Some("renamed"));
    assert_eq!(
        scene.get_component(spawned, "hp"),
        Ok(Some(&ComponentValue::Int(100)))
    );
    assert_eq!(
        scene.get_component(spawned, "dir"),
        Ok(Some(&ComponentValue::Vec3i([1, -2, 3])))
    );
    assert_eq!(
        scene.get_component(spawned, "label"),
        Ok(Some(&ComponentValue::Text("hero".to_owned())))
    );
    assert_eq!(
        scene.get_component(spawned, "active"),
        Ok(Some(&ComponentValue::Bool(true)))
    );
    assert_eq!(
        scene.get_component(spawned, "temp"),
        Ok(Some(&ComponentValue::Int(5)))
    );
    assert_eq!(
        scene.transform(spawned),
        Ok(Transform::from_translation([100, 0, 0]))
    );
    assert_eq!(scene.visible(spawned), Ok(false));
    assert_eq!(scene.parent(spawned), None);
    assert!(scene.children(base).is_empty());

    // Scene lifecycle events came from the real scene mutations.
    let events = scene.events();
    assert!(events.contains(&SceneEvent::Spawned { entity: spawned }));
    assert!(events.contains(&SceneEvent::ComponentSet {
        entity: spawned,
        component: "hp".to_owned(),
    }));
    assert!(events.contains(&SceneEvent::ComponentSet {
        entity: spawned,
        component: "visible".to_owned(),
    }));

    // Tick 2: remove a component, reparent under the host root, emit a signal.
    let report = host.tick(&mut scene);
    assert_eq!(report.tick, Tick(2));
    assert_eq!(report.commands, 3);
    assert!(report.failures.is_empty());
    assert_eq!(scene.get_component(spawned, "temp"), Ok(None));
    assert_eq!(scene.parent(spawned), Some(base));
    assert_eq!(scene.children(base), [spawned].as_slice());
    assert_eq!(host.signals(), vec!["loaded", "tick2"]);

    // Tick 3: despawn the mod entity and emit the final signal.
    let report = host.tick(&mut scene);
    assert_eq!(report.tick, Tick(3));
    assert_eq!(report.commands, 2);
    assert!(report.failures.is_empty());
    assert!(!scene.contains(spawned));
    assert!(scene.contains(base));
    assert_eq!(host.signals(), vec!["loaded", "tick2", "gone"]);
    assert!(scene
        .events()
        .contains(&SceneEvent::Despawned { entity: spawned }));
    assert!(host.get(&module).unwrap().active);
    assert!(host.diagnostics().is_empty());
    assert_eq!(host.events().len(), 4);
    assert!(host
        .events()
        .iter()
        .all(|event| matches!(event, SceneModEvent::Applied { .. })));
}

#[test]
fn delayed_commands_are_queued_and_applied_on_later_ticks() {
    let temp = TempDir::new("delayed");
    write_mod(
        &temp,
        "late",
        &script_manifest("demo:late", "1.0.0", "runtime", ""),
        r#"
        fn on_tick {
            if tick == 3 {
                emit spawn(name = "late", parent = 0, x = tick, y = 0, z = 0)
                emit signal(text = "arrived")
            }
        }
        "#,
    );
    let mut host = SceneModHost::load(temp.path(), &config()).expect("load");
    let mut scene = Scene::new();
    let base = scene.spawn_named("base").unwrap();
    scene.drain_events().for_each(drop);
    let scene_before = scene.clone();

    let first = host.tick(&mut scene);
    assert_eq!(first.tick, Tick(1));
    assert_eq!(first.commands, 0);
    assert!(first.reports.is_empty());
    assert_eq!(scene, scene_before);
    let second = host.tick(&mut scene);
    assert_eq!(second.tick, Tick(2));
    assert_eq!(second.commands, 0);
    assert_eq!(scene, scene_before);
    assert!(host.commands().is_empty());

    let third = host.tick(&mut scene);
    assert_eq!(third.tick, Tick(3));
    assert_eq!(third.commands, 2);
    assert_eq!(third.reports.len(), 1);
    assert_eq!(third.reports[0].spawned, 1);
    assert_eq!(third.reports[0].signals, vec!["arrived".to_owned()]);
    let late = entity(2);
    assert_eq!(scene.name(late), Some("late"));
    assert_eq!(scene.parent(late), None);
    assert!(scene.contains(base));
    assert_eq!(
        scene.transform(late),
        Ok(Transform::from_translation([3, 0, 0]))
    );
    assert_eq!(host.signals(), vec!["arrived"]);

    // Nothing is emitted on later ticks.
    let fourth = host.tick(&mut scene);
    assert_eq!(fourth.tick, Tick(4));
    assert_eq!(fourth.commands, 0);
}

#[test]
fn drain_commands_lets_the_caller_apply_manually_through_the_bridge() {
    let temp = TempDir::new("drain");
    write_mod(
        &temp,
        "load",
        &script_manifest("demo:load", "1.0.0", "runtime", ""),
        r#"
        fn on_load {
            emit spawn(name = "manual", parent = 0, x = 1, y = 2, z = 3)
            emit signal(text = "manual-signal")
        }
        fn on_tick {
            emit signal(text = "tick")
        }
        "#,
    );
    let mut host = SceneModHost::load(temp.path(), &config()).expect("load");
    let drained = host.drain_commands();
    assert_eq!(drained.len(), 2);
    assert!(host.commands().is_empty());

    let mut scene = Scene::new();
    let commands: Vec<SceneModCommand> = drained.into_iter().map(|q| q.command).collect();
    let report = apply_scene_commands(&mut scene, &commands, SceneBridgeLimits::default())
        .expect("manual apply");
    assert_eq!(report.spawned, 1);
    assert_eq!(report.signals, vec!["manual-signal".to_owned()]);
    assert_eq!(scene.name(entity(1)), Some("manual"));
    assert!(
        host.events().is_empty(),
        "manual apply is not recorded by the host"
    );

    // The on_load commands were drained, so the first tick only runs on_tick.
    let report = host.tick(&mut scene);
    assert_eq!(report.commands, 1);
    assert_eq!(report.reports[0].signals, vec!["tick".to_owned()]);
    assert_eq!(scene.len(), 1);
    assert_eq!(host.signals(), vec!["tick"]);
}

#[test]
fn variables_and_tick_builtin_persist_across_ticks() {
    let temp = TempDir::new("vars");
    write_mod(
        &temp,
        "counter",
        &script_manifest("demo:counter", "1.0.0", "runtime", ""),
        r#"
        fn on_load {
            count = 0
        }
        fn on_tick {
            count = count + 1
            if count == 3 {
                emit spawn(name = "third", parent = 0, x = tick, y = 0, z = 0)
            }
        }
        "#,
    );
    let module = id("demo:counter");
    let mut host = SceneModHost::load(temp.path(), &config()).expect("load");
    let mut scene = Scene::new();
    for expected in 1..=2 {
        let report = host.tick(&mut scene);
        assert_eq!(report.commands, 0);
        assert_eq!(
            host.variable(&module, "count"),
            Some(&trit_mod::Value::Int(expected))
        );
    }
    assert!(scene.is_empty());
    let report = host.tick(&mut scene);
    assert_eq!(report.commands, 1);
    assert_eq!(
        host.variable(&module, "count"),
        Some(&trit_mod::Value::Int(3))
    );
    assert_eq!(scene.name(entity(1)), Some("third"));
    assert_eq!(
        scene.transform(entity(1)),
        Ok(Transform::from_translation([3, 0, 0]))
    );
}

#[test]
fn command_budget_trap_disables_only_the_offending_mod_at_load() {
    let temp = TempDir::new("cmd-budget");
    write_mod(
        &temp,
        "bad",
        &script_manifest("aa:bad", "1.0.0", "runtime", ""),
        r#"
        fn on_load {
            emit signal(text = "1")
            emit signal(text = "2")
            emit signal(text = "3")
        }
        "#,
    );
    write_mod(
        &temp,
        "good",
        &script_manifest("zz:good", "1.0.0", "runtime", ""),
        r#"
        fn on_load { emit signal(text = "ok") }
        "#,
    );
    let cfg = config().with_budgets(Budgets {
        max_commands_per_hook: 2,
        ..Budgets::default()
    });
    let mut host = SceneModHost::load(temp.path(), &cfg).expect("load");
    let bad = id("aa:bad");
    let good = id("zz:good");
    assert!(!host.get(&bad).unwrap().active);
    assert!(host.get(&good).unwrap().active);
    assert_eq!(host.diagnostics().len(), 1);
    assert_eq!(host.diagnostics()[0].mod_id, Some(bad.clone()));
    assert_eq!(host.diagnostics()[0].code, DiagCode::CommandBudget);
    // Trapped hook commands are dropped; only the good mod's signal remains queued.
    assert_eq!(host.commands().len(), 1);
    assert_eq!(
        host.commands()[0].command,
        SceneModCommand::Signal("ok".to_owned())
    );

    let mut scene = Scene::new();
    let report = host.tick(&mut scene);
    assert_eq!(report.disabled.len(), 0);
    assert_eq!(host.signals(), vec!["ok"]);
    assert!(matches!(
        host.events().last(),
        Some(SceneModEvent::Applied { report, .. }) if report.signals == ["ok"]
    ));
}

#[test]
fn instruction_budget_trap_disables_runtime_mod_and_others_continue() {
    let temp = TempDir::new("instr-budget");
    write_mod(
        &temp,
        "spin",
        &script_manifest("aa:spin", "1.0.0", "runtime", ""),
        r#"
        fn on_tick {
            while true { x = 1 }
        }
        "#,
    );
    write_mod(
        &temp,
        "good",
        &script_manifest("zz:good", "1.0.0", "runtime", ""),
        r#"
        fn on_tick {
            if tick == 1 {
                emit set_component(entity = 1, name = "touched", value = true)
            }
        }
        "#,
    );
    let cfg = config().with_budgets(Budgets {
        max_instructions_per_hook: 40,
        ..Budgets::default()
    });
    let mut host = SceneModHost::load(temp.path(), &cfg).expect("load");
    let spin = id("aa:spin");
    let good = id("zz:good");
    let mut scene = Scene::new();
    let base = scene.spawn_named("base").unwrap();

    let report = host.tick(&mut scene);
    assert_eq!(report.tick, Tick(1));
    assert_eq!(report.commands, 1);
    assert_eq!(report.disabled, vec![spin.clone()]);
    assert!(!host.get(&spin).unwrap().active);
    assert!(host.get(&good).unwrap().active);
    assert_eq!(host.diagnostics().len(), 1);
    assert_eq!(host.diagnostics()[0].code, DiagCode::InstructionBudget);
    assert_eq!(
        scene.get_component(base, "touched"),
        Ok(Some(&ComponentValue::Bool(true)))
    );

    // The disabled mod never runs again; the good mod keeps its variable state.
    let report = host.tick(&mut scene);
    assert_eq!(report.commands, 0);
    assert!(report.disabled.is_empty());
    assert_eq!(host.diagnostics().len(), 1);
}

#[test]
fn pending_queue_budget_traps_on_the_extra_command_and_keeps_earlier_ones() {
    let temp = TempDir::new("queue-budget");
    write_mod(
        &temp,
        "queue",
        &script_manifest("demo:queue", "1.0.0", "runtime", ""),
        r#"
        fn on_load {
            emit signal(text = "one")
            emit signal(text = "two")
        }
        fn on_tick {
            emit signal(text = "three")
        }
        "#,
    );
    let cfg = config().with_budgets(Budgets {
        max_pending_commands: 2,
        ..Budgets::default()
    });
    let mut host = SceneModHost::load(temp.path(), &cfg).expect("load");
    let module = id("demo:queue");
    assert!(host.get(&module).unwrap().active);
    assert_eq!(host.commands().len(), 2);

    let mut scene = Scene::new();
    let report = host.tick(&mut scene);
    // The tick command would push the queue to 3 > 2: it is dropped and the mod disabled,
    // while the two already-queued on_load commands still apply in this tick.
    assert_eq!(report.commands, 2);
    assert_eq!(report.disabled, vec![module.clone()]);
    assert!(!host.get(&module).unwrap().active);
    assert_eq!(host.diagnostics()[0].code, DiagCode::QueueBudget);
    assert_eq!(host.signals(), vec!["one", "two"]);

    let report = host.tick(&mut scene);
    assert_eq!(report.commands, 0);
    assert_eq!(host.signals(), vec!["one", "two"]);
}

#[test]
fn on_load_queue_overflow_disables_the_mod_before_any_command_is_stored() {
    let temp = TempDir::new("queue-load");
    write_mod(
        &temp,
        "queue",
        &script_manifest("demo:queue", "1.0.0", "runtime", ""),
        r#"
        fn on_load {
            emit signal(text = "a")
            emit signal(text = "b")
            emit signal(text = "c")
        }
        "#,
    );
    let cfg = config().with_budgets(Budgets {
        max_pending_commands: 2,
        ..Budgets::default()
    });
    let host = SceneModHost::load(temp.path(), &cfg).expect("load");
    let module = id("demo:queue");
    assert!(!host.get(&module).unwrap().active);
    assert_eq!(host.diagnostics()[0].code, DiagCode::QueueBudget);
    assert!(host.commands().is_empty());
}

#[test]
fn static_invalid_scene_command_traps_and_disables_at_load() {
    let temp = TempDir::new("static-invalid");
    write_mod(
        &temp,
        "bad",
        &script_manifest("demo:bad", "1.0.0", "runtime", ""),
        r#"
        fn on_load {
            emit set_component(entity = 1, name = "BadName", value = 1)
        }
        "#,
    );
    let host = SceneModHost::load(temp.path(), &config()).expect("load");
    let module = id("demo:bad");
    assert!(!host.get(&module).unwrap().active);
    assert_eq!(host.diagnostics().len(), 1);
    assert_eq!(host.diagnostics()[0].code, DiagCode::InvalidCommand);
    assert!(host.commands().is_empty());
    assert!(matches!(
        host.events().first(),
        Some(SceneModEvent::Disabled {
            code: DiagCode::InvalidCommand,
            ..
        })
    ));
}

#[test]
fn bridge_failure_rolls_back_offending_mod_batch_and_isolates_other_mods() {
    let temp = TempDir::new("bridge-isolation");
    write_mod(
        &temp,
        "bad",
        &script_manifest("aa:bad", "1.0.0", "runtime", ""),
        r#"
        fn on_tick {
            if tick == 1 {
                emit spawn(name = "ghost", parent = 0, x = 5, y = 6, z = 7)
                emit set_component(entity = 999, name = "x", value = 1)
            }
        }
        "#,
    );
    write_mod(
        &temp,
        "good",
        &script_manifest("zz:good", "1.0.0", "runtime", ""),
        r#"
        fn on_tick {
            if tick == 1 {
                emit set_component(entity = 1, name = "score", value = 7)
            }
        }
        "#,
    );
    let mut host = SceneModHost::load(temp.path(), &config()).expect("load");
    let bad = id("aa:bad");
    let good = id("zz:good");
    let mut scene = Scene::new();
    let base = scene.spawn_named("base").unwrap();
    scene.drain_events().for_each(drop);
    let before = scene.clone();

    let report = host.tick(&mut scene);
    assert_eq!(report.tick, Tick(1));
    assert_eq!(report.commands, 3);
    assert_eq!(report.disabled, vec![bad.clone()]);
    assert_eq!(report.failures.len(), 1);
    assert_eq!(report.failures[0].mod_id, bad);
    assert!(matches!(
        report.failures[0].error,
        trit_mod::SceneBridgeError::Scene(trit_scene::SceneError::EntityNotFound(_))
    ));
    assert_eq!(report.reports.len(), 1);
    assert_eq!(report.reports[0].effects, vec![SceneBridgeEffect::Applied]);

    // The bad mod's spawn was rolled back; only the good mod's component change is visible.
    assert!(!scene.contains(entity(2)));
    assert_eq!(scene.next_id(), before.next_id());
    assert_eq!(scene.len(), 1);
    assert_eq!(
        scene.get_component(base, "score"),
        Ok(Some(&ComponentValue::Int(7)))
    );
    assert_eq!(
        scene.events(),
        vec![SceneEvent::ComponentSet {
            entity: base,
            component: "score".to_owned(),
        }]
    );
    assert!(!host.get(&bad).unwrap().active);
    assert!(host.get(&good).unwrap().active);
    assert_eq!(host.diagnostics().len(), 1);
    assert_eq!(host.diagnostics()[0].mod_id, Some(bad.clone()));
    assert_eq!(host.diagnostics()[0].code, DiagCode::InvalidCommand);
    assert!(matches!(
        host.events().first(),
        Some(SceneModEvent::BridgeFailed { mod_id, .. }) if *mod_id == bad
    ));
    assert!(matches!(
        host.events().last(),
        Some(SceneModEvent::Applied { mod_id, report, .. })
            if *mod_id == good && report.effects == [SceneBridgeEffect::Applied]
    ));
}

#[test]
fn bridge_failure_on_on_load_rolls_back_and_disables_before_tick_commands() {
    let temp = TempDir::new("bridge-load");
    write_mod(
        &temp,
        "bad",
        &script_manifest("demo:bad", "1.0.0", "runtime", ""),
        r#"
        fn on_load {
            emit spawn(name = "ghost", parent = 0, x = 1, y = 2, z = 3)
            emit despawn(entity = 42)
        }
        fn on_tick {
            emit set_component(entity = 1, name = "late", value = 1)
        }
        "#,
    );
    let mut host = SceneModHost::load(temp.path(), &config()).expect("load");
    let module = id("demo:bad");
    assert_eq!(host.commands().len(), 2);

    let mut scene = Scene::new();
    let base = scene.spawn_named("base").unwrap();
    scene.drain_events().for_each(drop);
    let before = scene.clone();
    let report = host.tick(&mut scene);
    // The tick hook ran before the queued batch was applied and queued one more command,
    // but the failed on_load batch disabled the mod first, so that drained tick batch is
    // dropped as well.
    assert_eq!(report.commands, 3);
    assert_eq!(report.disabled, vec![module.clone()]);
    assert_eq!(report.failures.len(), 1);
    assert_eq!(report.reports.len(), 0);
    assert_eq!(
        scene, before,
        "spawn rolled back with the failed on_load batch"
    );
    assert_eq!(
        scene.get_component(base, "late"),
        Ok(None),
        "later batches of a disabled mod are dropped"
    );
    assert!(!host.get(&module).unwrap().active);
    assert_eq!(host.events().len(), 2);
    assert!(matches!(
        host.events()[0],
        SceneModEvent::BridgeFailed { .. }
    ));
    assert!(matches!(host.events()[1], SceneModEvent::Disabled { .. }));
}

#[test]
fn world_dialect_emit_and_world_phase_rules_apply_to_scene_hosts() {
    let temp = TempDir::new("dialect");
    write_mod(
        &temp,
        "wrong",
        &script_manifest("aa:wrong", "1.0.0", "runtime", ""),
        r#"
        fn on_load {
            emit spawn_box(zone = 1, center = [0, 0, 0], half = [1, 1, 1], velocity = [0, 0, 0], mass = 1)
        }
        "#,
    );
    write_mod(
        &temp,
        "worldphase",
        &script_manifest("zz:worldphase", "1.0.0", "world", ""),
        r#"
        fn on_load {
            emit spawn(name = "boot", parent = 0, x = 0, y = 0, z = 0)
        }
        fn on_tick {
            emit signal(text = "must-not-run")
        }
        "#,
    );
    let mut host = SceneModHost::load(temp.path(), &config()).expect("load");
    let wrong = id("aa:wrong");
    let worldphase = id("zz:worldphase");
    assert!(!host.get(&wrong).unwrap().active);
    assert_eq!(host.diagnostics()[0].code, DiagCode::ScriptCompile);
    assert!(host.get(&worldphase).unwrap().active);
    assert_eq!(host.commands().len(), 1);

    let mut scene = Scene::new();
    let report = host.tick(&mut scene);
    assert_eq!(report.commands, 1);
    assert_eq!(scene.name(entity(1)), Some("boot"));
    assert_eq!(host.signals(), Vec::<String>::new());
    let report = host.tick(&mut scene);
    assert_eq!(report.commands, 0);
    assert_eq!(host.signals(), Vec::<String>::new());
    assert!(scene.contains(entity(1)));
}

#[test]
fn scene_host_runs_deterministically_on_two_identical_runs() {
    let temp = TempDir::new("determinism");
    write_mod(
        &temp,
        "a",
        &script_manifest("aa:a", "1.0.0", "runtime", ""),
        SCENE_SCRIPT,
    );
    write_mod(
        &temp,
        "b",
        &script_manifest("zz:b", "1.0.0", "runtime", ""),
        r#"
        fn on_tick {
            if tick == 1 {
                emit spawn(name = "other", parent = 1, x = -5, y = 0, z = 9)
                emit signal(text = "b1")
            }
            if tick == 2 {
                emit set_component(entity = 3, name = "k", value = 11)
                emit set_visible(entity = 3, visible = true)
            }
        }
        "#,
    );
    let run = || {
        let mut host = SceneModHost::load(temp.path(), &config()).expect("load");
        let mut scene = Scene::new();
        let base = scene.spawn_named("base").unwrap();
        scene.drain_events().for_each(drop);
        let mut ticks = Vec::new();
        for _ in 0..4 {
            ticks.push(host.tick(&mut scene));
        }
        let _ = base;
        (
            scene,
            host.events().to_vec(),
            host.signals(),
            host.diagnostics().to_vec(),
            host.variable(&id("aa:a"), "count").cloned(),
            host.variable(&id("zz:b"), "count").cloned(),
            ticks,
        )
    };
    let first = run();
    let second = run();
    assert_eq!(first, second);
    assert!(first.0.contains(entity(1)));
    assert_eq!(first.1.len(), 6);
    assert_eq!(first.2, vec!["loaded", "b1", "tick2", "gone"]);
    assert!(first.3.is_empty());
}

#[test]
fn explicit_tick_at_and_spawn_component_helpers_use_consistent_ticks() {
    let temp = TempDir::new("tick-at");
    write_mod(
        &temp,
        "tick",
        &script_manifest("demo:tick", "1.0.0", "runtime", ""),
        r#"
        fn on_tick {
            if tick == 10 {
                emit spawn(name = "ten", parent = 0, x = 10, y = 20, z = 30)
                emit signal(text = "ten")
            }
        }
        "#,
    );
    let mut host = SceneModHost::load(temp.path(), &config()).expect("load");
    let mut scene = Scene::with_limits(SceneLimits::default());
    let report = host.tick_at(Tick(10), &mut scene);
    assert_eq!(report.tick, Tick(10));
    assert_eq!(report.commands, 2);
    assert_eq!(scene.name(entity(1)), Some("ten"));
    assert_eq!(host.next_tick(), Tick(11));
    // The next implicit tick continues after the explicit one.
    let report = host.tick(&mut scene);
    assert_eq!(report.tick, Tick(11));
    assert_eq!(host.next_tick(), Tick(12));
    assert_eq!(
        scene
            .events()
            .iter()
            .filter(|e| matches!(e, SceneEvent::Spawned { .. }))
            .count(),
        1
    );
}
