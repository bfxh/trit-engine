//! Integration tests for per-step component/entity change detection.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use trit_scene::{ComponentValue, EntityId, Scene, Transform};
use trit_scene_runtime::{
    ComponentChange, ComponentChangeKind, SceneChanges, SceneRuntime, Stage, SystemContext,
    SystemError, MAX_CHANGE_RECORDS,
};

fn change(entity: EntityId, component: &str, kind: ComponentChangeKind) -> ComponentChange {
    ComponentChange {
        entity,
        component: component.to_owned(),
        kind,
    }
}

#[test]
fn changes_track_spawned_despawned_added_modified_removed_and_reparented() {
    let mut scene = Scene::new();
    let a = scene.spawn_named("a").unwrap();
    let b = scene.spawn_named("b").unwrap();
    let c = scene.spawn_named("c").unwrap();
    scene
        .set_component(a, "keep", ComponentValue::Int(1))
        .unwrap();
    scene
        .set_component(a, "mod", ComponentValue::Int(1))
        .unwrap();
    scene
        .set_component(a, "remove", ComponentValue::Bool(true))
        .unwrap();
    scene
        .set_transform(a, Transform::from_translation([1, 0, 0]))
        .unwrap();
    scene.set_visible(a, true).unwrap();
    let _ = scene.drain_events().count();

    let mut runtime = SceneRuntime::new(scene, 10).unwrap();
    runtime
        .schedule_mut()
        .add_system(
            Stage::Update,
            "mutate",
            Box::new(
                move |ctx: &mut SystemContext<'_>| -> Result<(), SystemError> {
                    let first = ctx.scene.spawn_named("new1")?;
                    let second = ctx.scene.spawn_named("new2")?;
                    assert_eq!(first, EntityId(4));
                    assert_eq!(second, EntityId(5));
                    assert!(ctx.scene.despawn(c));
                    ctx.scene.set_component(a, "mod", ComponentValue::Int(2))?;
                    let _ = ctx.scene.remove_component(a, "remove")?;
                    ctx.scene
                        .set_component(a, "added", ComponentValue::Text("x".to_owned()))?;
                    ctx.scene.set_name(a, "a2")?;
                    ctx.scene.set_visible(a, false)?;
                    ctx.scene
                        .set_transform(a, Transform::from_translation([2, 0, 0]))?;
                    ctx.scene.set_parent(b, Some(a))?;
                    Ok(())
                },
            ),
        )
        .unwrap();

    let report = runtime.step().unwrap();
    assert_eq!(report.scene_events, 12);
    let changes = runtime.changes().clone();
    assert_eq!(changes.tick, 1);
    assert_eq!(changes.spawned, vec![EntityId(4), EntityId(5)]);
    assert_eq!(changes.despawned, vec![c]);
    assert_eq!(changes.reparented, vec![b]);
    assert_eq!(
        changes.components,
        vec![
            change(a, "added", ComponentChangeKind::Added),
            change(a, "mod", ComponentChangeKind::Modified),
            change(a, "name", ComponentChangeKind::Modified),
            change(a, "remove", ComponentChangeKind::Removed),
            change(a, "transform", ComponentChangeKind::Modified),
            change(a, "visible", ComponentChangeKind::Modified),
        ]
    );
    assert_eq!(changes.dropped_changes, 0);
    assert!(!changes.is_empty());
    assert!(!changes.is_truncated());
    assert!(!changes.truncated());
    assert!(changes.changed(a, "mod"));
    assert!(!changes.changed(a, "keep"));
    assert!(changes.changed(a, "remove"));
    assert!(!changes.changed(b, "name"));
    assert_eq!(
        changes.component_change(a, "remove"),
        Some(&change(a, "remove", ComponentChangeKind::Removed))
    );
    assert_eq!(changes.component_change(a, "keep"), None);
    assert_eq!(changes.changes_for(a).len(), 6);
    assert!(changes.changes_for(b).is_empty());
    assert_eq!(
        changes
            .changes_for(a)
            .iter()
            .map(|entry| entry.component.as_str())
            .collect::<Vec<_>>(),
        vec!["added", "mod", "name", "remove", "transform", "visible"]
    );
    assert!(changes.was_spawned(EntityId(4)));
    assert!(!changes.was_spawned(a));
    assert!(changes.was_despawned(c));
    assert!(!changes.was_despawned(a));
    assert!(changes.was_reparented(b));
    assert!(!changes.was_reparented(a));
    assert_eq!(changes, runtime.changes().clone());
    assert!(format!("{changes:?}").contains("Modified"));
}

#[test]
fn changes_detect_direct_and_command_mutations() {
    let mut scene = Scene::new();
    let e1 = scene.spawn_named("e1").unwrap();
    let e2 = scene.spawn_named("e2").unwrap();
    scene
        .set_component(e1, "direct", ComponentValue::Int(0))
        .unwrap();
    scene
        .set_component(e1, "commanded", ComponentValue::Int(0))
        .unwrap();
    let _ = scene.drain_events().count();

    let mut runtime = SceneRuntime::new(scene, 10).unwrap();
    runtime
        .schedule_mut()
        .add_system(
            Stage::First,
            "direct-system",
            Box::new(
                move |ctx: &mut SystemContext<'_>| -> Result<(), SystemError> {
                    ctx.scene
                        .set_component(e1, "direct", ComponentValue::Int(1))?;
                    let _ = ctx.scene.spawn_named("direct.spawn")?;
                    Ok(())
                },
            ),
        )
        .unwrap();
    runtime
        .schedule_mut()
        .add_system(
            Stage::Update,
            "command-system",
            Box::new(
                move |ctx: &mut SystemContext<'_>| -> Result<(), SystemError> {
                    ctx.commands.set_component(e1, "commanded", 5i64)?;
                    ctx.commands
                        .set_transform(e2, Transform::from_translation([9, 0, 0]))?;
                    ctx.commands.set_parent(e2, Some(e1.into()))?;
                    let pending = ctx
                        .commands
                        .spawn(Some("cmd.spawn".to_owned()), None, None)?;
                    ctx.commands.set_component(pending, "x", 1i64)?;
                    Ok(())
                },
            ),
        )
        .unwrap();

    let report = runtime.step().unwrap();
    assert_eq!(report.commands_applied, 5);
    let changes = runtime.changes();
    assert_eq!(changes.tick, 1);
    assert_eq!(changes.spawned, vec![EntityId(3), EntityId(4)]);
    assert!(changes.despawned.is_empty());
    assert_eq!(changes.reparented, vec![e2]);
    assert_eq!(
        changes.components,
        vec![
            change(e1, "commanded", ComponentChangeKind::Modified),
            change(e1, "direct", ComponentChangeKind::Modified),
            change(e2, "transform", ComponentChangeKind::Added),
        ]
    );
    assert_eq!(changes.dropped_changes, 0);
}

#[test]
fn changes_no_op_step_is_empty_and_tick_advances() {
    let mut scene = Scene::new();
    let e1 = scene.spawn_named("e1").unwrap();
    scene
        .set_component(e1, "same", ComponentValue::Int(7))
        .unwrap();
    let _ = scene.drain_events().count();
    let mut runtime = SceneRuntime::new(scene, 10).unwrap();
    runtime
        .schedule_mut()
        .add_system(
            Stage::Update,
            "rewrite-same",
            Box::new(
                move |ctx: &mut SystemContext<'_>| -> Result<(), SystemError> {
                    ctx.scene
                        .set_component(e1, "same", ComponentValue::Int(7))?;
                    Ok(())
                },
            ),
        )
        .unwrap();

    let report = runtime.step().unwrap();
    assert_eq!(report.scene_events, 1);
    let changes = runtime.changes();
    assert!(changes.is_empty());
    assert!(!changes.is_truncated());
    assert_eq!(changes.tick, 1);
    assert_eq!(changes, &SceneChanges::empty(1));

    runtime
        .schedule_mut()
        .set_enabled("rewrite-same", false)
        .unwrap();
    runtime.step().unwrap();
    assert!(runtime.changes().is_empty());
    assert_eq!(runtime.changes().tick, 2);
}

#[test]
fn ctx_changes_is_previous_successful_step_and_tick_zero_initially() {
    let mut scene = Scene::new();
    let e1 = scene.spawn_named("e1").unwrap();
    let seen: Rc<RefCell<Vec<SceneChanges>>> = Rc::new(RefCell::new(Vec::new()));
    let seen_recorder = Rc::clone(&seen);
    let fail = Rc::new(Cell::new(false));
    let fail_flag = Rc::clone(&fail);
    let mut runtime = SceneRuntime::new(scene, 10).unwrap();
    runtime
        .schedule_mut()
        .add_system(
            Stage::Update,
            "recorder",
            Box::new(
                move |ctx: &mut SystemContext<'_>| -> Result<(), SystemError> {
                    seen_recorder.borrow_mut().push(ctx.changes.clone());
                    match ctx.time.tick {
                        0 => {
                            let _ = ctx.scene.spawn_named("first")?;
                        }
                        1 => {
                            ctx.scene
                                .set_component(e1, "step1", ComponentValue::Bool(true))?;
                        }
                        2 => {
                            ctx.scene
                                .set_component(e1, "doomed", ComponentValue::Bool(true))?;
                            if fail_flag.get() {
                                return Err(SystemError::new("tick 2 failed"));
                            }
                            let _ = ctx.scene.spawn_named("doomed.spawn")?;
                        }
                        _ => {
                            let _ = ctx.scene.spawn_named("third")?;
                        }
                    }
                    Ok(())
                },
            ),
        )
        .unwrap();

    runtime.step().unwrap(); // step 0
    runtime.step().unwrap(); // step 1
    fail.set(true);
    assert!(runtime.step().is_err()); // step 2 fails
    fail.set(false);
    runtime.step().unwrap(); // step 3

    let seen = seen.borrow();
    assert_eq!(seen.len(), 4);
    assert_eq!(seen[0], SceneChanges::empty(0));
    assert!(seen[0].is_empty());

    assert_eq!(seen[1].tick, 1);
    assert_eq!(seen[1].spawned, vec![EntityId(2)]);
    assert!(seen[1].components.is_empty());

    assert_eq!(seen[2].tick, 2);
    assert_eq!(seen[2].spawned, Vec::<EntityId>::new());
    assert_eq!(
        seen[2].components,
        vec![change(e1, "step1", ComponentChangeKind::Added)]
    );

    // The failed step did not advance changes: step 3 still sees step 1's report.
    assert_eq!(seen[3], seen[2]);
    assert_eq!(seen[3].tick, 2);

    // Step 0 (tick 0) succeeded; the retry after the failed tick-2 step runs at
    // tick 2 again with the failure flag cleared.
    let latest = runtime.changes();
    assert_eq!(latest.tick, 3);
    assert_eq!(latest.spawned, vec![EntityId(3)]);
    assert_eq!(
        latest.components,
        vec![change(e1, "doomed", ComponentChangeKind::Added)]
    );
    assert_eq!(runtime.time().tick, 3);
}

#[test]
fn take_changes_returns_report_and_resets_to_current_tick() {
    let seen: Rc<RefCell<Vec<SceneChanges>>> = Rc::new(RefCell::new(Vec::new()));
    let seen_recorder = Rc::clone(&seen);
    let mut runtime = SceneRuntime::new(Scene::new(), 10).unwrap();
    runtime
        .schedule_mut()
        .add_system(
            Stage::Update,
            "spawner",
            Box::new(
                move |ctx: &mut SystemContext<'_>| -> Result<(), SystemError> {
                    seen_recorder.borrow_mut().push(ctx.changes.clone());
                    if ctx.time.tick < 2 {
                        let _ = ctx.scene.spawn_named("spawned")?;
                    }
                    Ok(())
                },
            ),
        )
        .unwrap();

    assert_eq!(runtime.changes(), &SceneChanges::empty(0));
    runtime.step().unwrap();
    assert_eq!(runtime.changes().tick, 1);
    assert_eq!(runtime.changes().spawned, vec![EntityId(1)]);
    let taken = runtime.take_changes();
    assert_eq!(taken.tick, 1);
    assert_eq!(taken.spawned, vec![EntityId(1)]);
    assert_eq!(runtime.changes(), &SceneChanges::empty(1));
    assert!(runtime.changes().is_empty());
    assert_eq!(runtime.changes().tick, runtime.time().tick);

    runtime.step().unwrap();
    let seen = seen.borrow();
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[0], SceneChanges::empty(0));
    // Systems saw the empty reset report for step 1.
    assert!(seen[1].is_empty());
    assert_eq!(seen[1].tick, 1);
    drop(seen);

    assert_eq!(runtime.changes().tick, 2);
    assert_eq!(runtime.changes().spawned, vec![EntityId(2)]);
    let taken_second = runtime.take_changes();
    assert_eq!(taken_second.tick, 2);
    assert_eq!(taken_second.spawned, vec![EntityId(2)]);
    assert_eq!(runtime.changes(), &SceneChanges::empty(2));

    // Taking again without a step returns an empty report at the current tick.
    let empty = runtime.take_changes();
    assert!(empty.is_empty());
    assert_eq!(empty.tick, 2);
}

#[test]
fn changes_rollback_keeps_previous_report_on_system_and_command_failure() {
    let mut scene = Scene::new();
    let e1 = scene.spawn_named("e1").unwrap();
    scene
        .set_component(e1, "tick", ComponentValue::Int(-1))
        .unwrap();
    let _ = scene.drain_events().count();
    let mode = Rc::new(Cell::new(0u8));
    let mode_flag = Rc::clone(&mode);
    let mut runtime = SceneRuntime::new(scene, 10).unwrap();
    runtime
        .schedule_mut()
        .add_system(
            Stage::Update,
            "mutator",
            Box::new(
                move |ctx: &mut SystemContext<'_>| -> Result<(), SystemError> {
                    let tick = i64::try_from(ctx.time.tick).unwrap();
                    ctx.scene
                        .set_component(e1, "tick", ComponentValue::Int(tick))?;
                    let id = ctx.scene.spawn_named("worker")?;
                    ctx.scene
                        .set_component(id, "tick", ComponentValue::Int(tick))?;
                    match mode_flag.get() {
                        1 => Err(SystemError::new("system failure")),
                        2 => {
                            ctx.commands.set_component(EntityId(999), "bad", 1i64)?;
                            Ok(())
                        }
                        _ => Ok(()),
                    }
                },
            ),
        )
        .unwrap();

    let report0 = runtime.step().unwrap();
    assert_eq!(report0.commands_applied, 0);
    let first_changes = runtime.changes().clone();
    assert_eq!(first_changes.tick, 1);
    assert_eq!(first_changes.spawned, vec![EntityId(2)]);
    assert_eq!(
        first_changes.components,
        vec![change(e1, "tick", ComponentChangeKind::Modified)]
    );
    let scene_after_step0 = runtime.scene().clone();
    let time_after_step0 = runtime.time();

    mode.set(1);
    let error = runtime.step().unwrap_err();
    assert!(matches!(
        error,
        trit_scene_runtime::SceneRuntimeError::SystemFailed { .. }
    ));
    assert_eq!(runtime.changes(), &first_changes);
    assert_eq!(runtime.last_report(), Some(report0));
    assert_eq!(runtime.scene(), &scene_after_step0);
    assert_eq!(runtime.time(), time_after_step0);

    mode.set(2);
    let error = runtime.step().unwrap_err();
    assert!(matches!(
        error,
        trit_scene_runtime::SceneRuntimeError::CommandFailed { .. }
    ));
    assert_eq!(runtime.changes(), &first_changes);
    assert_eq!(runtime.last_report(), Some(report0));
    assert_eq!(runtime.scene(), &scene_after_step0);
    assert_eq!(runtime.time(), time_after_step0);

    mode.set(0);
    runtime.step().unwrap();
    let next_changes = runtime.changes();
    assert_ne!(next_changes, &first_changes);
    assert_eq!(next_changes.tick, 2);
    // Step 0 already spawned EntityId(2); the failed steps were rolled back,
    // so this step spawns EntityId(3).
    assert_eq!(next_changes.spawned, vec![EntityId(3)]);
    assert_eq!(
        next_changes.components,
        vec![change(e1, "tick", ComponentChangeKind::Modified)]
    );
}

#[test]
fn changes_compare_component_values_exactly() {
    let mut scene = Scene::new();
    let e1 = scene.spawn_named("e1").unwrap();
    scene
        .set_component(e1, "float", ComponentValue::Float(1.5))
        .unwrap();
    scene
        .set_component(e1, "zero", ComponentValue::Float(0.0))
        .unwrap();
    scene
        .set_component(e1, "text", ComponentValue::Text("same".to_owned()))
        .unwrap();
    scene
        .set_component(
            e1,
            "list",
            ComponentValue::List(vec![ComponentValue::Int(1)]),
        )
        .unwrap();
    let mut map = std::collections::BTreeMap::new();
    map.insert("k".to_owned(), ComponentValue::Int(1));
    scene
        .set_component(e1, "map", ComponentValue::Map(map.clone()))
        .unwrap();
    scene
        .set_component(e1, "type", ComponentValue::Int(1))
        .unwrap();
    let _ = scene.drain_events().count();

    let mut runtime = SceneRuntime::new(scene, 10).unwrap();
    runtime
        .schedule_mut()
        .add_system(
            Stage::Update,
            "values",
            Box::new(
                move |ctx: &mut SystemContext<'_>| -> Result<(), SystemError> {
                    // Identical values: no change recorded.
                    ctx.scene
                        .set_component(e1, "float", ComponentValue::Float(1.5))?;
                    // -0.0 equals +0.0 under ComponentValue equality: no change.
                    ctx.scene
                        .set_component(e1, "zero", ComponentValue::Float(-0.0))?;
                    ctx.scene.set_component(
                        e1,
                        "text",
                        ComponentValue::Text("changed".to_owned()),
                    )?;
                    ctx.scene.set_component(
                        e1,
                        "list",
                        ComponentValue::List(vec![ComponentValue::Int(1), ComponentValue::Int(2)]),
                    )?;
                    let mut changed_map = map.clone();
                    changed_map.insert("k".to_owned(), ComponentValue::Int(2));
                    ctx.scene
                        .set_component(e1, "map", ComponentValue::Map(changed_map))?;
                    // Type change Int(1) -> Float(1.0) counts as modified.
                    ctx.scene
                        .set_component(e1, "type", ComponentValue::Float(1.0))?;
                    ctx.scene
                        .set_component(e1, "empty.list", ComponentValue::List(Vec::new()))?;
                    Ok(())
                },
            ),
        )
        .unwrap();

    runtime.step().unwrap();
    assert_eq!(
        runtime.scene().get_component(e1, "zero").unwrap(),
        Some(&ComponentValue::Float(0.0)),
        "-0.0 compares equal to +0.0"
    );
    let changes = runtime.changes();
    assert_eq!(
        changes.components,
        vec![
            change(e1, "empty.list", ComponentChangeKind::Added),
            change(e1, "list", ComponentChangeKind::Modified),
            change(e1, "map", ComponentChangeKind::Modified),
            change(e1, "text", ComponentChangeKind::Modified),
            change(e1, "type", ComponentChangeKind::Modified),
        ]
    );
    assert!(!changes.changed(e1, "float"));
    assert!(!changes.changed(e1, "zero"));
}

#[test]
fn changes_truncation_keeps_deterministic_prefix_and_counts_dropped() {
    let mut scene = Scene::new();
    let entity_count = 1025usize;
    for _ in 0..entity_count {
        let _ = scene.spawn();
    }
    let _ = scene.drain_events().count();
    let mut runtime = SceneRuntime::new(scene, 10).unwrap();
    runtime
        .schedule_mut()
        .add_system(
            Stage::Update,
            "flood",
            Box::new(
                move |ctx: &mut SystemContext<'_>| -> Result<(), SystemError> {
                    let ids = ctx.scene.entities();
                    assert_eq!(ids.len(), entity_count);
                    for id in &ids[..1024] {
                        for index in 0..64 {
                            ctx.scene.set_component(
                                *id,
                                &format!("c{index:02}"),
                                ComponentValue::Int(i64::from(index)),
                            )?;
                        }
                    }
                    ctx.scene
                        .set_component(ids[1024], "c00", ComponentValue::Int(0))?;
                    Ok(())
                },
            ),
        )
        .unwrap();

    runtime.step().unwrap();
    let changes = runtime.changes();
    assert_eq!(changes.tick, 1);
    assert!(changes.spawned.is_empty());
    assert!(changes.despawned.is_empty());
    assert!(changes.reparented.is_empty());
    assert!(changes.is_truncated());
    assert!(changes.truncated());
    assert!(!changes.is_empty());
    assert_eq!(changes.dropped_changes, 1);
    assert_eq!(changes.components.len(), MAX_CHANGE_RECORDS);
    assert_eq!(
        changes.components[0],
        change(EntityId(1), "c00", ComponentChangeKind::Added)
    );
    assert_eq!(
        changes.components[MAX_CHANGE_RECORDS - 1],
        change(EntityId(1024), "c63", ComponentChangeKind::Added)
    );
    assert!(changes.changed(EntityId(1024), "c63"));
    assert!(!changes.changed(EntityId(1025), "c00"));
    assert_eq!(changes.changes_for(EntityId(1)).len(), 64);
    assert_eq!(changes.changes_for(EntityId(1024)).len(), 64);
    assert!(changes.changes_for(EntityId(1025)).is_empty());
    // Sorted by entity then component name.
    let mut sorted = changes.components.clone();
    sorted.sort_by(|left, right| {
        left.entity
            .cmp(&right.entity)
            .then_with(|| left.component.cmp(&right.component))
    });
    assert_eq!(sorted, changes.components);
}
