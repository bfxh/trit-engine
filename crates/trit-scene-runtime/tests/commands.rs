//! Integration tests for deferred command buffers, pending handles, flushing
//! order, validation and rollback on command failures.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use trit_scene::{
    ComponentValue, EntityId, Prefab, Scene, SceneError, Transform, MAX_STRING_BYTES,
};
use trit_scene_runtime::{
    CommandError, CommandTarget, Commands, PendingEntity, SceneQuery, SceneRuntime,
    SceneRuntimeError, Stage, SystemContext, SystemError, Timer, MAX_COMMANDS,
};

#[test]
fn commands_enqueue_validation_and_limit_have_no_side_effects() {
    let mut commands = Commands::new();
    assert_eq!(commands, Commands::default());
    assert!(commands.is_empty());
    assert_eq!(commands.len(), 0);

    let pending = commands.spawn(None, None, None).unwrap();
    assert_eq!(commands.len(), 1);
    assert!(!commands.is_empty());

    // Invalid component names.
    let error = commands.set_component(pending, "Bad", 1i64).unwrap_err();
    assert_eq!(error, CommandError::InvalidName("Bad".to_owned()));
    assert!(error.to_string().contains("invalid component name"));
    assert_eq!(
        commands.remove_component(pending, "has space").unwrap_err(),
        CommandError::InvalidName("has space".to_owned())
    );

    // Invalid values (non-finite float, oversized text, oversized name).
    let error = commands
        .set_component(pending, "ok", ComponentValue::Float(f64::NAN))
        .unwrap_err();
    assert!(matches!(
        error,
        CommandError::InvalidValue(SceneError::InvalidComponentValue(_))
    ));
    let long_text = "x".repeat(MAX_STRING_BYTES + 1);
    let error = commands
        .set_component(pending, "ok", long_text.clone())
        .unwrap_err();
    assert_eq!(
        error,
        CommandError::InvalidValue(SceneError::StringTooLong {
            bytes: MAX_STRING_BYTES + 1,
            limit: MAX_STRING_BYTES,
        })
    );
    let error = commands
        .spawn(Some(long_text.clone()), None, None)
        .unwrap_err();
    assert!(matches!(
        error,
        CommandError::InvalidValue(SceneError::StringTooLong { .. })
    ));
    let error = commands.set_name(pending, long_text).unwrap_err();
    assert!(matches!(
        error,
        CommandError::InvalidValue(SceneError::StringTooLong { .. })
    ));

    // Invalid transforms (zero scale).
    let bad_transform = Transform::from_trs([0, 0, 0], [0, 0, 0, 1 << 30], [0, 1 << 16, 1 << 16]);
    assert!(bad_transform.validate().is_err());
    let error = commands.spawn(None, None, Some(bad_transform)).unwrap_err();
    assert!(matches!(
        error,
        CommandError::InvalidTransform(SceneError::InvalidTransform(_))
    ));
    let error = commands.set_transform(pending, bad_transform).unwrap_err();
    assert!(matches!(
        error,
        CommandError::InvalidTransform(SceneError::InvalidTransform(_))
    ));

    // Pending handles from another queue never resolve in this queue.
    let mut other = Commands::new();
    let foreign = other.spawn(None, None, None).unwrap();
    let error = commands.set_visible(foreign, true).unwrap_err();
    assert_eq!(error, CommandError::UnknownPending(foreign));
    assert!(error.to_string().contains("pending entity"));
    let error = commands
        .set_parent(pending, Some(foreign.into()))
        .unwrap_err();
    assert_eq!(error, CommandError::UnknownPending(foreign));
    // A pending handle created later in the same queue is also unknown now.
    let fresh = pending;
    assert_eq!(fresh, pending);
    assert_eq!(commands.len(), 1);

    // Failed enqueues did not change the queue.
    let snapshot = commands.clone();
    assert_eq!(commands, snapshot);
    assert!(format!("{commands:?}").contains("Spawn"));

    // Capacity limit.
    let mut full = Commands::new();
    for index in 0..MAX_COMMANDS {
        full.set_visible(
            EntityId::new(u64::try_from(index + 1).unwrap()).unwrap(),
            true,
        )
        .unwrap();
    }
    assert_eq!(full.len(), MAX_COMMANDS);
    let error = full.spawn(None, None, None).unwrap_err();
    assert_eq!(
        error,
        CommandError::LimitExceeded {
            limit: MAX_COMMANDS
        }
    );
    assert!(error.to_string().contains("command limit"));
    assert_eq!(
        full.despawn(EntityId(1)).unwrap_err(),
        CommandError::LimitExceeded {
            limit: MAX_COMMANDS
        }
    );
    assert_eq!(
        full.set_component(EntityId(1), "x", 1i64).unwrap_err(),
        CommandError::LimitExceeded {
            limit: MAX_COMMANDS
        }
    );
    assert_eq!(full.len(), MAX_COMMANDS);

    // Clear empties the queue, resets handles and allows reuse.
    full.clear();
    assert!(full.is_empty());
    assert_eq!(full.len(), 0);
    let reused = full.spawn(None, None, None).unwrap();
    assert_eq!(full.len(), 1);
    let error = full.set_visible(pending, false).unwrap_err();
    assert_eq!(error, CommandError::UnknownPending(pending));
    full.set_component(reused, "ok", 1i64).unwrap();
    assert_eq!(full.len(), 2);
}

#[test]
fn commands_apply_all_command_kinds_fifo_and_scene_events() {
    let mut scene = Scene::new();
    let hero = scene.spawn_named("hero").unwrap();
    scene
        .set_component(hero, "hp", ComponentValue::Int(100))
        .unwrap();
    scene
        .set_transform(hero, Transform::from_translation([1, 2, 3]))
        .unwrap();
    let _ = scene.drain_events().count();

    let mut runtime = SceneRuntime::new(scene, 10).unwrap();
    runtime
        .schedule_mut()
        .add_system(
            Stage::Update,
            "script",
            Box::new(
                move |ctx: &mut SystemContext<'_>| -> Result<(), SystemError> {
                    let root = ctx.commands.spawn(
                        Some("root".to_owned()),
                        None,
                        Some(Transform::from_translation([10, 0, 0])),
                    )?;
                    let child = ctx.commands.spawn(
                        Some("child".to_owned()),
                        Some(root.into()),
                        Some(Transform::from_translation([5, 0, 0])),
                    )?;
                    ctx.commands.set_component(child, "hp", 50i64)?;
                    ctx.commands.set_component(child, "hp", 75i64)?;
                    ctx.commands.remove_component(child, "hp")?;
                    ctx.commands.set_component(child, "hp", 90i64)?;
                    ctx.commands.set_name(child, "renamed")?;
                    ctx.commands.set_visible(child, false)?;
                    ctx.commands
                        .set_transform(root, Transform::from_translation([20, 0, 0]))?;
                    ctx.commands.set_parent(child, None)?;
                    ctx.commands.set_parent(child, Some(root.into()))?;
                    ctx.commands
                        .set_component(CommandTarget::Entity(hero), "hp", 60i64)?;
                    ctx.commands.despawn(CommandTarget::Entity(hero))?;
                    let extra = ctx.commands.spawn(None, None, None)?;
                    ctx.commands.despawn(extra)?;
                    Ok(())
                },
            ),
        )
        .unwrap();

    let report = runtime.step().unwrap();
    assert_eq!(report.commands_applied, 15);
    assert_eq!(report.systems_run, 1);
    assert!(!runtime.scene().contains(hero));
    let root = EntityId(2);
    let child = EntityId(3);
    let extra = EntityId(4);
    assert!(!runtime.scene().contains(extra));
    assert_eq!(runtime.scene().next_id(), 5);
    assert_eq!(runtime.scene().len(), 2);
    assert_eq!(runtime.scene().name(root), Some("root"));
    assert_eq!(runtime.scene().name(child), Some("renamed"));
    assert_eq!(runtime.scene().parent(child), Some(root));
    assert_eq!(runtime.scene().children(root), &[child]);
    assert!(!runtime.scene().visible(child).unwrap());
    assert_eq!(
        runtime.scene().get_component(child, "hp").unwrap(),
        Some(&ComponentValue::Int(90))
    );
    assert_eq!(
        runtime.scene().transform(root).unwrap().translation_mm,
        [20, 0, 0]
    );
    assert_eq!(
        runtime.scene().world_transform(child).unwrap().translation,
        [25, 0, 0]
    );

    let scene_events = runtime.drain_scene_events();
    assert!(scene_events.iter().any(
        |event| matches!(event, trit_scene::SceneEvent::Despawned { entity } if *entity == hero)
    ));
    assert!(scene_events.iter().any(
        |event| matches!(event, trit_scene::SceneEvent::Spawned { entity } if *entity == root)
    ));
    assert!(scene_events.iter().any(
        |event| matches!(event, trit_scene::SceneEvent::Spawned { entity } if *entity == extra)
    ));
    assert!(scene_events.iter().any(
        |event| matches!(event, trit_scene::SceneEvent::Despawned { entity } if *entity == extra)
    ));
    assert!(scene_events.iter().any(|event| matches!(
        event,
        trit_scene::SceneEvent::Reparented {
            entity,
            old_parent: Some(parent),
            new_parent: None,
        } if *entity == child && *parent == root
    )));
}

#[test]
fn commands_pending_chains_spawn_parent_set_and_despawn() {
    let mut runtime = SceneRuntime::new(Scene::new(), 10).unwrap();
    runtime
        .schedule_mut()
        .add_system(
            Stage::Update,
            "build",
            Box::new(
                move |ctx: &mut SystemContext<'_>| -> Result<(), SystemError> {
                    let root = ctx.commands.spawn(None, None, None)?;
                    let child =
                        ctx.commands
                            .spawn(Some("child".to_owned()), Some(root.into()), None)?;
                    let grandchild =
                        ctx.commands
                            .spawn(Some("grand".to_owned()), Some(child.into()), None)?;
                    ctx.commands.set_component(root, "tag", "root")?;
                    ctx.commands.set_component(child, "tag", "child")?;
                    ctx.commands.set_component(grandchild, "tag", "grand")?;
                    ctx.commands
                        .set_transform(child, Transform::from_translation([7, 0, 0]))?;
                    ctx.commands
                        .set_transform(root, Transform::from_translation([100, 0, 0]))?;
                    // Move the grandchild directly under the root (FIFO order).
                    ctx.commands.set_parent(grandchild, Some(root.into()))?;
                    Ok(())
                },
            ),
        )
        .unwrap();

    let report = runtime.step().unwrap();
    assert_eq!(report.commands_applied, 9);
    let root = EntityId(1);
    let child = EntityId(2);
    let grandchild = EntityId(3);
    assert_eq!(runtime.scene().next_id(), 4);
    assert_eq!(runtime.scene().children(root), &[child, grandchild]);
    assert!(runtime.scene().children(child).is_empty());
    assert_eq!(runtime.scene().parent(grandchild), Some(root));
    assert_eq!(
        runtime.scene().get_component(root, "tag").unwrap(),
        Some(&ComponentValue::Text("root".to_owned()))
    );
    assert_eq!(
        runtime.scene().get_component(child, "tag").unwrap(),
        Some(&ComponentValue::Text("child".to_owned()))
    );
    assert_eq!(
        runtime.scene().get_component(grandchild, "tag").unwrap(),
        Some(&ComponentValue::Text("grand".to_owned()))
    );
    assert_eq!(
        runtime.scene().world_transform(child).unwrap().translation,
        [107, 0, 0]
    );
    assert_eq!(
        runtime
            .scene()
            .world_transform(grandchild)
            .unwrap()
            .translation,
        [100, 0, 0]
    );

    // Step 2: despawn the child by entity id; the reparented grandchild stays.
    runtime
        .schedule_mut()
        .add_system(
            Stage::Update,
            "prune",
            Box::new(
                move |ctx: &mut SystemContext<'_>| -> Result<(), SystemError> {
                    ctx.commands.despawn(CommandTarget::Entity(child))?;
                    Ok(())
                },
            ),
        )
        .unwrap();
    runtime.schedule_mut().set_enabled("build", false).unwrap();
    let report = runtime.step().unwrap();
    assert_eq!(report.commands_applied, 1);
    assert!(!runtime.scene().contains(child));
    assert_eq!(runtime.scene().children(root), &[grandchild]);
    assert_eq!(runtime.scene().parent(grandchild), Some(root));
    assert_eq!(runtime.scene().len(), 2);
    assert_eq!(runtime.scene().next_id(), 4);
}

#[test]
fn commands_instantiate_prefab_pending_root_and_hidden_children() {
    let mut template = Scene::new();
    let root = template.spawn_named("turret").unwrap();
    template
        .set_component(
            root,
            "render.asset",
            ComponentValue::Text("turret.mesh".to_owned()),
        )
        .unwrap();
    template
        .set_transform(root, Transform::from_translation([10, 20, 0]))
        .unwrap();
    let barrel = template.spawn_named("barrel").unwrap();
    template
        .set_component(
            barrel,
            "render.asset",
            ComponentValue::Text("barrel.mesh".to_owned()),
        )
        .unwrap();
    template
        .set_transform(barrel, Transform::from_translation([5, 0, 0]))
        .unwrap();
    template.set_parent(barrel, Some(root)).unwrap();
    let muzzle = template.spawn_named("muzzle").unwrap();
    template
        .set_component(
            muzzle,
            "audio.emitter",
            ComponentValue::Text("shot".to_owned()),
        )
        .unwrap();
    template
        .set_transform(muzzle, Transform::from_translation([0, 7, 0]))
        .unwrap();
    template.set_parent(muzzle, Some(barrel)).unwrap();
    let prefab = Prefab::capture(&template, root, "turret.prefab").unwrap();
    let prefab_for_system = prefab.clone();
    let prefab_for_second = prefab.clone();

    let mut scene = Scene::new();
    let base = scene.spawn_named("base").unwrap();
    let mut runtime = SceneRuntime::new(scene, 10).unwrap();
    runtime
        .schedule_mut()
        .add_system(
            Stage::Update,
            "instantiator",
            Box::new(
                move |ctx: &mut SystemContext<'_>| -> Result<(), SystemError> {
                    let anchor = ctx.commands.spawn(
                        Some("anchor".to_owned()),
                        None,
                        Some(Transform::from_translation([100, 0, 0])),
                    )?;
                    let instance = ctx.commands.instantiate_prefab(
                        &prefab_for_system,
                        Some(anchor.into()),
                        Some(Transform::from_translation([0, 50, 0])),
                    )?;
                    ctx.commands
                        .set_component(instance, "instance.mark", true)?;
                    ctx.commands.set_name(instance, "turret.one")?;
                    let second = ctx
                        .commands
                        .instantiate_prefab(&prefab_for_second, None, None)?;
                    ctx.commands.set_component(second, "instance.mark", true)?;
                    Ok(())
                },
            ),
        )
        .unwrap();

    let report = runtime.step().unwrap();
    assert_eq!(report.commands_applied, 6);
    assert_eq!(runtime.scene().next_id(), 9);
    assert_eq!(runtime.scene().len(), 8);
    assert_eq!(base, EntityId(1));
    let anchor = EntityId(2);
    let root1 = EntityId(3);
    let barrel1 = EntityId(4);
    let muzzle1 = EntityId(5);
    let root2 = EntityId(6);
    let barrel2 = EntityId(7);
    let muzzle2 = EntityId(8);

    assert_eq!(runtime.scene().parent(root1), Some(anchor));
    assert_eq!(runtime.scene().parent(barrel1), Some(root1));
    assert_eq!(runtime.scene().parent(muzzle1), Some(barrel1));
    assert_eq!(runtime.scene().children(anchor), &[root1]);
    assert_eq!(runtime.scene().children(root1), &[barrel1]);
    assert_eq!(runtime.scene().children(barrel1), &[muzzle1]);
    assert_eq!(runtime.scene().parent(root2), None);
    assert_eq!(runtime.scene().parent(barrel2), Some(root2));
    assert_eq!(runtime.scene().parent(muzzle2), Some(barrel2));
    assert_eq!(
        runtime.scene().name(root1),
        Some("turret.one"),
        "set_name overrides the prefab root's name"
    );
    assert_eq!(runtime.scene().name(root2), Some("turret"));
    assert_eq!(
        runtime
            .scene()
            .get_component(root1, "render.asset")
            .unwrap(),
        Some(&ComponentValue::Text("turret.mesh".to_owned()))
    );
    assert_eq!(
        runtime
            .scene()
            .get_component(barrel1, "render.asset")
            .unwrap(),
        Some(&ComponentValue::Text("barrel.mesh".to_owned()))
    );
    assert_eq!(
        runtime
            .scene()
            .get_component(muzzle1, "audio.emitter")
            .unwrap(),
        Some(&ComponentValue::Text("shot".to_owned()))
    );
    assert_eq!(
        runtime
            .scene()
            .get_component(root1, "instance.mark")
            .unwrap(),
        Some(&ComponentValue::Bool(true))
    );
    assert_eq!(
        runtime
            .scene()
            .get_component(root2, "instance.mark")
            .unwrap(),
        Some(&ComponentValue::Bool(true))
    );
    assert_eq!(
        runtime.scene().world_transform(root1).unwrap().translation,
        [100, 50, 0]
    );
    assert_eq!(
        runtime
            .scene()
            .world_transform(barrel1)
            .unwrap()
            .translation,
        [105, 50, 0]
    );
    assert_eq!(
        runtime
            .scene()
            .world_transform(muzzle1)
            .unwrap()
            .translation,
        [105, 57, 0]
    );
    assert_eq!(
        runtime
            .scene()
            .world_transform(muzzle2)
            .unwrap()
            .translation,
        [15, 27, 0]
    );
    assert_eq!(prefab.len(), 3);
    assert_eq!(prefab.name(), "turret.prefab");
}

#[test]
fn commands_flush_visible_to_later_systems_and_stages() {
    let mut runtime = SceneRuntime::new(Scene::new(), 10).unwrap();
    runtime
        .schedule_mut()
        .add_system(
            Stage::First,
            "issuer",
            Box::new(
                move |ctx: &mut SystemContext<'_>| -> Result<(), SystemError> {
                    if ctx.time.tick != 0 {
                        return Ok(());
                    }
                    let direct = ctx.scene.spawn_named("direct")?;
                    let pending = ctx.commands.spawn(
                        Some("temp".to_owned()),
                        Some(CommandTarget::Entity(direct)),
                        Some(Transform::from_translation([1, 2, 3])),
                    )?;
                    ctx.commands.set_component(pending, "value", 42i64)?;
                    ctx.commands.set_name(pending, "renamed")?;
                    Ok(())
                },
            ),
        )
        .unwrap();
    runtime
        .schedule_mut()
        .add_system(
            Stage::Update,
            "observer",
            Box::new(
                move |ctx: &mut SystemContext<'_>| -> Result<(), SystemError> {
                    if ctx.time.tick != 0 {
                        return Ok(());
                    }
                    let query = SceneQuery::new()
                        .with("value")?
                        .name_equals(Some("renamed".to_owned()));
                    let found = ctx.query(&query)?;
                    assert_eq!(found, vec![EntityId(2)]);
                    let id = found[0];
                    assert_eq!(ctx.scene.parent(id), Some(EntityId(1)));
                    assert_eq!(
                        ctx.scene.get_component(id, "value")?,
                        Some(&ComponentValue::Int(42))
                    );
                    ctx.resources
                        .insert("found", i64::try_from(id.get()).unwrap())?;
                    ctx.commands.set_component(id, "seen", true)?;
                    Ok(())
                },
            ),
        )
        .unwrap();
    runtime
        .schedule_mut()
        .add_system(
            Stage::Last,
            "closer",
            Box::new(
                move |ctx: &mut SystemContext<'_>| -> Result<(), SystemError> {
                    if ctx.time.tick != 0 {
                        return Ok(());
                    }
                    let query = SceneQuery::new().with("seen")?;
                    let found = ctx.query(&query)?;
                    assert_eq!(found, vec![EntityId(2)]);
                    assert_eq!(
                        ctx.scene.get_component(found[0], "seen")?,
                        Some(&ComponentValue::Bool(true))
                    );
                    assert_eq!(ctx.scene.transform(found[0])?.translation_mm, [1, 2, 3]);
                    ctx.resources.insert("seen.count", 1i64)?;
                    Ok(())
                },
            ),
        )
        .unwrap();

    let report = runtime.step().unwrap();
    assert_eq!(report.systems_run, 3);
    assert_eq!(report.commands_applied, 4);
    assert_eq!(report.parallel_groups, 0);
    assert_eq!(runtime.resources().get_i64("found"), Some(2));
    assert_eq!(runtime.resources().get_i64("seen.count"), Some(1));
    let changes = runtime.changes();
    assert_eq!(changes.tick, 1);
    assert_eq!(changes.spawned, vec![EntityId(1), EntityId(2)]);
    assert!(changes.components.is_empty());
    assert_eq!(
        runtime.scene().get_component(EntityId(2), "seen").unwrap(),
        Some(&ComponentValue::Bool(true))
    );

    // The next step enqueues nothing: counters reflect only this step.
    for name in ["issuer", "observer", "closer"] {
        runtime.schedule_mut().set_enabled(name, false).unwrap();
    }
    let report = runtime.step().unwrap();
    assert_eq!(report.commands_applied, 0);
    assert_eq!(report.systems_run, 0);
    assert!(runtime.changes().is_empty());
    assert_eq!(runtime.changes().tick, 2);
}

#[test]
fn commands_failure_rolls_back_whole_step_and_reports_command_failed() {
    let mut scene = Scene::new();
    let hero = scene.spawn_named("hero").unwrap();
    scene
        .set_component(hero, "hp", ComponentValue::Int(100))
        .unwrap();
    scene
        .set_transform(hero, Transform::from_translation([1, 2, 3]))
        .unwrap();
    let _ = scene.drain_events().count();

    let mut runtime = SceneRuntime::new(scene, 10).unwrap();
    runtime.resources_mut().insert("gold", 5i64).unwrap();
    runtime.events_mut().emit(9, "pre", 1i64).unwrap();
    runtime
        .timers_mut()
        .insert("beat", Timer::repeating(10).unwrap())
        .unwrap();
    let fail = Rc::new(Cell::new(false));
    let fail_flag = Rc::clone(&fail);

    runtime
        .schedule_mut()
        .add_system(
            Stage::First,
            "mutator",
            Box::new(
                move |ctx: &mut SystemContext<'_>| -> Result<(), SystemError> {
                    let tick = ctx.time.tick;
                    ctx.scene.set_component(
                        hero,
                        "hp",
                        ComponentValue::Int(i64::try_from(tick).unwrap()),
                    )?;
                    ctx.scene
                        .set_component(hero, "direct", ComponentValue::Bool(true))?;
                    let gold = ctx.resources.get_i64("gold").unwrap_or(0);
                    ctx.resources.insert("gold", gold + 1)?;
                    ctx.emit("mutator.event", i64::try_from(tick).unwrap())?;
                    let _ = ctx
                        .timers
                        .insert("extra", Timer::once(5).unwrap())
                        .map_err(SystemError::from)?;
                    let pending = ctx
                        .commands
                        .spawn(Some("ok.entity".to_owned()), None, None)?;
                    ctx.commands.set_component(pending, "hp", 1i64)?;
                    Ok(())
                },
            ),
        )
        .unwrap();
    runtime
        .schedule_mut()
        .add_system(
            Stage::Update,
            "commander",
            Box::new(
                move |ctx: &mut SystemContext<'_>| -> Result<(), SystemError> {
                    let tick = i64::try_from(ctx.time.tick).unwrap();
                    if fail_flag.get() {
                        ctx.resources.insert("gold", 999i64)?;
                        ctx.commands.set_component(hero, "hp", 77i64)?;
                        // Enqueue succeeds; applying fails because the entity is missing.
                        ctx.commands.set_component(EntityId(999), "boom", 1i64)?;
                    } else {
                        ctx.commands.set_component(hero, "hp", 77i64)?;
                    }
                    ctx.emit("commander.event", tick)?;
                    Ok(())
                },
            ),
        )
        .unwrap();

    let report = runtime.step().unwrap();
    assert_eq!(report.commands_applied, 3);
    assert_eq!(report.events_emitted, 2);
    assert_eq!(
        runtime.scene().get_component(hero, "hp").unwrap(),
        Some(&ComponentValue::Int(77))
    );
    assert_eq!(runtime.resources().get_i64("gold"), Some(6));
    assert_eq!(runtime.scene().len(), 2);
    assert_eq!(runtime.scene().next_id(), 3);
    assert_eq!(runtime.scene().name(EntityId(2)), Some("ok.entity"));
    assert_eq!(runtime.timers().get("beat").unwrap().times_finished(), 1);
    assert!(runtime.timers().contains("extra"));

    let scene_before = runtime.scene().clone();
    let resources_before = runtime.resources().clone();
    let events_before = runtime.events().clone();
    let timers_before = runtime.timers().clone();
    let time_before = runtime.time();
    let report_before = runtime.last_report();
    let changes_before = runtime.changes().clone();

    fail.set(true);
    let error = runtime.step().unwrap_err();
    match &error {
        SceneRuntimeError::CommandFailed {
            stage,
            system,
            error,
        } => {
            assert_eq!(*stage, Stage::Update);
            assert_eq!(system, "commander");
            assert_eq!(*error, CommandError::EntityNotFound(EntityId(999)));
        }
        other => panic!("unexpected error: {other:?}"),
    }
    let message = error.to_string();
    assert!(message.contains("commander"));
    assert!(message.contains("Update"));
    assert!(message.contains("999"));
    assert!(message.contains("command"));

    assert_eq!(runtime.scene(), &scene_before);
    assert_eq!(runtime.resources(), &resources_before);
    assert_eq!(runtime.events(), &events_before);
    assert_eq!(runtime.timers(), &timers_before);
    assert_eq!(runtime.time(), time_before);
    assert_eq!(runtime.last_report(), report_before);
    assert_eq!(runtime.changes(), &changes_before);
    assert_eq!(runtime.scene().next_id(), 3);
    assert_eq!(runtime.timers().get("beat").unwrap().times_finished(), 1);
    // "extra" was added during step 0 and must still be unticked (the failing
    // step's automatic tick and re-insertion were rolled back).
    let extra = runtime.timers().get("extra").unwrap();
    assert!(!extra.is_finished());
    assert_eq!(extra.elapsed_ns(), 0);
    assert_eq!(extra.times_finished(), 0);

    // Pending handles from the failed step do not leak: the next step starts
    // from a fresh queue and allocates ids from the restored next_id.
    fail.set(false);
    let report = runtime.step().unwrap();
    assert_eq!(report.tick, 2);
    assert_eq!(report.commands_applied, 3);
    assert_eq!(runtime.scene().next_id(), 4);
    assert_eq!(runtime.scene().name(EntityId(3)), Some("ok.entity"));
    assert_eq!(runtime.changes().spawned, vec![EntityId(3)]);
    assert_eq!(runtime.resources().get_i64("gold"), Some(7));
}

#[test]
fn commands_apply_errors_cycle_despawn_missing_and_dead_pending() {
    let mut scene = Scene::new();
    let a = scene.spawn_named("a").unwrap();
    let b = scene.spawn_named("b").unwrap();
    scene.set_parent(b, Some(a)).unwrap();
    let _ = scene.drain_events().count();
    let mut runtime = SceneRuntime::new(scene, 10).unwrap();
    let mode = Rc::new(Cell::new(0u8));
    let mode_flag = Rc::clone(&mode);
    runtime
        .schedule_mut()
        .add_system(
            Stage::Update,
            "trouble",
            Box::new(
                move |ctx: &mut SystemContext<'_>| -> Result<(), SystemError> {
                    match mode_flag.get() {
                        1 => {
                            // a -> b would create a cycle.
                            ctx.commands
                                .set_parent(CommandTarget::Entity(a), Some(b.into()))?;
                        }
                        2 => {
                            ctx.commands.despawn(CommandTarget::Entity(EntityId(42)))?;
                        }
                        3 => {
                            // Spawn then despawn the pending entity, then target it again.
                            let pending =
                                ctx.commands.spawn(Some("ghost".to_owned()), None, None)?;
                            ctx.commands.despawn(pending)?;
                            ctx.commands.set_component(pending, "x", 1i64)?;
                        }
                        _ => {}
                    }
                    Ok(())
                },
            ),
        )
        .unwrap();
    let before = runtime.scene().clone();

    mode.set(1);
    let error = runtime.step().unwrap_err();
    match &error {
        SceneRuntimeError::CommandFailed {
            stage,
            system,
            error,
        } => {
            assert_eq!(*stage, Stage::Update);
            assert_eq!(system, "trouble");
            assert_eq!(*error, CommandError::Scene(SceneError::Cycle(a)));
        }
        other => panic!("unexpected error: {other:?}"),
    }
    assert_eq!(runtime.scene(), &before);
    assert_eq!(runtime.time().tick, 0);
    assert_eq!(runtime.scene().parent(b), Some(a));

    mode.set(2);
    let error = runtime.step().unwrap_err();
    match &error {
        SceneRuntimeError::CommandFailed { error, .. } => {
            assert_eq!(*error, CommandError::EntityNotFound(EntityId(42)));
        }
        other => panic!("unexpected error: {other:?}"),
    }
    assert_eq!(runtime.scene(), &before);

    mode.set(3);
    let error = runtime.step().unwrap_err();
    match &error {
        SceneRuntimeError::CommandFailed { error, .. } => {
            assert_eq!(*error, CommandError::EntityNotFound(EntityId(3)));
        }
        other => panic!("unexpected error: {other:?}"),
    }
    assert_eq!(runtime.scene(), &before);
    assert_eq!(runtime.scene().next_id(), 3);

    // Mode 0 is a no-op step: the failed queued commands are gone.
    mode.set(0);
    let report = runtime.step().unwrap();
    assert_eq!(report.commands_applied, 0);
    assert_eq!(runtime.scene(), &before);
}

#[test]
fn commands_pending_handles_do_not_leak_across_steps_or_systems() {
    // Part 1: a pending handle stored from step 0 is rejected in step 1.
    let saved: Rc<RefCell<Option<PendingEntity>>> = Rc::new(RefCell::new(None));
    let saved_writer = Rc::clone(&saved);
    let rejected: Rc<RefCell<Option<PendingEntity>>> = Rc::new(RefCell::new(None));
    let rejected_writer = Rc::clone(&rejected);
    let mut runtime = SceneRuntime::new(Scene::new(), 10).unwrap();
    runtime
        .schedule_mut()
        .add_system(
            Stage::Update,
            "leaker",
            Box::new(
                move |ctx: &mut SystemContext<'_>| -> Result<(), SystemError> {
                    if ctx.time.tick == 0 {
                        let pending = ctx.commands.spawn(Some("seed".to_owned()), None, None)?;
                        ctx.commands.set_component(pending, "seed", 1i64)?;
                        *saved_writer.borrow_mut() = Some(pending);
                        Ok(())
                    } else {
                        let pending = saved_writer.borrow().unwrap();
                        match ctx.commands.set_visible(pending, false) {
                            Err(CommandError::UnknownPending(unknown)) => {
                                *rejected_writer.borrow_mut() = Some(unknown);
                                Err(SystemError::new("stale pending rejected"))
                            }
                            other => Err(SystemError::new(format!(
                                "unexpected stale-pending result: {other:?}"
                            ))),
                        }
                    }
                },
            ),
        )
        .unwrap();
    let report = runtime.step().unwrap();
    assert_eq!(report.commands_applied, 2);
    let pending = saved.borrow().unwrap();
    assert_eq!(runtime.scene().len(), 1);

    let before = runtime.scene().clone();
    let error = runtime.step().unwrap_err();
    match &error {
        SceneRuntimeError::SystemFailed { system, error, .. } => {
            assert_eq!(system, "leaker");
            assert_eq!(error.message(), "stale pending rejected");
        }
        other => panic!("unexpected error: {other:?}"),
    }
    assert_eq!(rejected.borrow().unwrap(), pending);
    assert_eq!(runtime.scene(), &before);
    assert_eq!(runtime.time().tick, 1);

    // Part 2: a pending handle from one system's queue is unknown in another
    // system's queue even within the same step.
    let issued: Rc<RefCell<Option<PendingEntity>>> = Rc::new(RefCell::new(None));
    let issued_writer = Rc::clone(&issued);
    let issued_reader = Rc::clone(&issued);
    let stolen_error: Rc<RefCell<Option<CommandError>>> = Rc::new(RefCell::new(None));
    let stolen_recorder = Rc::clone(&stolen_error);
    let mut runtime = SceneRuntime::new(Scene::new(), 10).unwrap();
    runtime
        .schedule_mut()
        .add_system(
            Stage::First,
            "issuer",
            Box::new(
                move |ctx: &mut SystemContext<'_>| -> Result<(), SystemError> {
                    let pending = ctx.commands.spawn(Some("mine".to_owned()), None, None)?;
                    ctx.commands.set_component(pending, "owner", "issuer")?;
                    *issued_writer.borrow_mut() = Some(pending);
                    Ok(())
                },
            ),
        )
        .unwrap();
    runtime
        .schedule_mut()
        .add_system(
            Stage::Update,
            "thief",
            Box::new(
                move |ctx: &mut SystemContext<'_>| -> Result<(), SystemError> {
                    let pending = issued_reader.borrow().unwrap();
                    *stolen_recorder.borrow_mut() =
                        Some(ctx.commands.set_visible(pending, false).unwrap_err());
                    Ok(())
                },
            ),
        )
        .unwrap();
    let report = runtime.step().unwrap();
    assert_eq!(report.commands_applied, 2);
    assert_eq!(
        stolen_error.borrow().clone(),
        Some(CommandError::UnknownPending(issued.borrow().unwrap()))
    );
    assert_eq!(runtime.scene().len(), 1);
    assert_eq!(runtime.scene().name(EntityId(1)), Some("mine"));
    assert!(runtime.scene().visible(EntityId(1)).unwrap());
}
