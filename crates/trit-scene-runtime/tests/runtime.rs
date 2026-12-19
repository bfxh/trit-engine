//! Integration tests for fixed-step execution, atomic rollback and clock rules.

use std::cell::RefCell;
use std::rc::Rc;

use trit_scene::{ComponentValue, EntityId, Scene, SceneEvent, Transform};
use trit_scene_runtime::{
    Events, Order, SceneRuntime, SceneRuntimeError, ScheduleError, SimTime, Stage, StepReport,
    System, SystemContext, SystemError, MAX_FIXED_DT_NS,
};

fn raw(id: EntityId) -> i64 {
    i64::try_from(id.get()).unwrap()
}

fn noop_system() -> Box<dyn System> {
    Box::new(|_ctx: &mut SystemContext<'_>| -> Result<(), SystemError> { Ok(()) })
}

#[test]
fn step_runs_systems_with_pre_step_clock_then_advances_time() {
    const DT: u64 = 20_000_000;
    type Observation = (u64, u64, u64, u64, u64);
    let seen: Rc<RefCell<Vec<Observation>>> = Rc::new(RefCell::new(Vec::new()));
    let seen_clone = Rc::clone(&seen);
    let mut runtime = SceneRuntime::new(Scene::new(), DT).unwrap();
    assert_eq!(
        runtime.time(),
        SimTime {
            tick: 0,
            elapsed_ns: 0,
            delta_ns: DT,
            fixed_dt_ns: DT,
        }
    );
    assert_eq!(runtime.fixed_dt_ns(), DT);
    assert_eq!(runtime.tick_count(), 0);
    assert_eq!(runtime.last_report(), None);
    assert_eq!(runtime.accumulator_ns(), 0);
    assert_eq!(runtime.dropped_steps(), 0);

    runtime
        .schedule_mut()
        .add_system(
            Stage::Update,
            "observe",
            Box::new(
                move |ctx: &mut SystemContext<'_>| -> Result<(), SystemError> {
                    seen_clone.borrow_mut().push((
                        ctx.time.tick,
                        ctx.time.elapsed_ns,
                        ctx.time.delta_ns,
                        ctx.time.fixed_dt_ns,
                        ctx.step_tick(),
                    ));
                    Ok(())
                },
            ),
        )
        .unwrap();

    for step in 0..3u64 {
        let report = runtime.step().unwrap();
        assert_eq!(
            report,
            StepReport {
                tick: step + 1,
                elapsed_ns: (step + 1) * DT,
                systems_run: 1,
                events_emitted: 0,
                scene_events: 0,
                commands_applied: 0,
                parallel_groups: 0,
            }
        );
        assert_eq!(runtime.last_report(), Some(report));
        assert_eq!(runtime.tick_count(), step + 1);
        assert_eq!(
            runtime.time(),
            SimTime {
                tick: step + 1,
                elapsed_ns: (step + 1) * DT,
                delta_ns: DT,
                fixed_dt_ns: DT,
            }
        );
    }
    assert_eq!(
        *seen.borrow(),
        vec![
            (0, 0, DT, DT, 0),
            (1, DT, DT, DT, 1),
            (2, 2 * DT, DT, DT, 2),
        ]
    );
}

#[test]
fn system_state_persists_across_steps() {
    let counts = Rc::new(RefCell::new(Vec::new()));
    let recorded = Rc::clone(&counts);
    let mut local_counter = 0u32;
    let mut runtime = SceneRuntime::new(Scene::new(), 5).unwrap();
    runtime
        .schedule_mut()
        .add_system(
            Stage::First,
            "stateful",
            Box::new(
                move |_ctx: &mut SystemContext<'_>| -> Result<(), SystemError> {
                    local_counter += 1;
                    recorded.borrow_mut().push(local_counter);
                    Ok(())
                },
            ),
        )
        .unwrap();
    runtime.step().unwrap();
    runtime.step().unwrap();
    runtime.step().unwrap();
    assert_eq!(*counts.borrow(), vec![1, 2, 3]);
}

#[test]
fn systems_mutate_scene_and_changes_are_visible() {
    let mut runtime = SceneRuntime::new(Scene::new(), 100).unwrap();
    runtime
        .schedule_mut()
        .add_system(
            Stage::Update,
            "build",
            Box::new(|ctx: &mut SystemContext<'_>| -> Result<(), SystemError> {
                let root = ctx.scene.spawn_named("root")?;
                let child = ctx.scene.spawn_named("child")?;
                ctx.scene.set_component(
                    child,
                    "render.asset",
                    ComponentValue::Text("crate".to_owned()),
                )?;
                ctx.scene
                    .set_transform(root, Transform::from_translation([100, 0, 0]))?;
                ctx.scene
                    .set_transform(child, Transform::from_translation([0, 50, 0]))?;
                ctx.scene.set_parent(child, Some(root))?;
                ctx.resources.insert("root", raw(root))?;
                ctx.resources.insert("child", raw(child))?;
                ctx.scene.set_visible(child, false)?;
                Ok(())
            }),
        )
        .unwrap();
    runtime.step().unwrap();

    let root_id =
        EntityId::new(u64::try_from(runtime.resources().get_i64("root").unwrap()).unwrap())
            .unwrap();
    let child_id =
        EntityId::new(u64::try_from(runtime.resources().get_i64("child").unwrap()).unwrap())
            .unwrap();
    assert_eq!(runtime.scene().len(), 2);
    assert_eq!(runtime.scene().name(root_id), Some("root"));
    assert_eq!(runtime.scene().name(child_id), Some("child"));
    assert_eq!(runtime.scene().parent(child_id), Some(root_id));
    assert_eq!(runtime.scene().children(root_id), &[child_id]);
    assert_eq!(
        runtime
            .scene()
            .get_component(child_id, "render.asset")
            .unwrap(),
        Some(&ComponentValue::Text("crate".to_owned()))
    );
    assert!(!runtime.scene().visible(child_id).unwrap());
    assert_eq!(
        runtime.scene().transform(root_id).unwrap().translation_mm,
        [100, 0, 0]
    );
    assert_eq!(
        runtime.scene().transform(child_id).unwrap().translation_mm,
        [0, 50, 0]
    );
    assert_eq!(
        runtime
            .scene()
            .world_transform(child_id)
            .unwrap()
            .translation,
        [100, 50, 0]
    );
    assert_eq!(runtime.scene().next_id(), 3);
    assert!(runtime.scene().queued_event_count() > 0);

    // Between ticks: disable the builder, add a teardown system that despawns.
    runtime.schedule_mut().set_enabled("build", false).unwrap();
    runtime
        .schedule_mut()
        .add_system(
            Stage::Last,
            "teardown",
            Box::new(
                move |ctx: &mut SystemContext<'_>| -> Result<(), SystemError> {
                    if !ctx.scene.despawn(root_id) {
                        return Err(SystemError::new("root missing"));
                    }
                    Ok(())
                },
            ),
        )
        .unwrap();
    let report = runtime.step().unwrap();
    assert_eq!(report.systems_run, 1);
    assert!(runtime.scene().is_empty());
    assert_eq!(runtime.scene().next_id(), 3);
    let events = runtime.drain_scene_events();
    assert!(events.contains(&SceneEvent::Despawned { entity: root_id }));
    assert!(events.contains(&SceneEvent::Despawned { entity: child_id }));
}

#[test]
fn resources_and_events_are_shared_and_scene_events_stay_separate() {
    let mut runtime =
        SceneRuntime::with_events(Scene::new(), 1_000, Events::new(8).unwrap()).unwrap();
    runtime.resources_mut().insert("total", 0i64).unwrap();
    runtime
        .schedule_mut()
        .add_system(
            Stage::Update,
            "producer",
            Box::new(|ctx: &mut SystemContext<'_>| -> Result<(), SystemError> {
                let total = ctx.resources.get_i64("total").unwrap_or(0);
                ctx.resources.insert("total", total + 10)?;
                ctx.emit("produced", total + 10)?;
                let _ = ctx.scene.spawn();
                Ok(())
            }),
        )
        .unwrap();
    runtime
        .schedule_mut()
        .add_system_with_order(
            Stage::Update,
            "consumer",
            Order::new().after("producer"),
            Box::new(|ctx: &mut SystemContext<'_>| -> Result<(), SystemError> {
                let total = ctx.resources.get_i64("total").unwrap_or(0);
                ctx.resources.insert("observed", total)?;
                ctx.events.emit(ctx.time.tick, "consumed", total * 2)?;
                Ok(())
            }),
        )
        .unwrap();

    let report = runtime.step().unwrap();
    assert_eq!(report.events_emitted, 2);
    assert_eq!(report.scene_events, 1);
    assert_eq!(runtime.resources().get_i64("total"), Some(10));
    assert_eq!(runtime.resources().get_i64("observed"), Some(10));
    assert_eq!(runtime.events().len(), 2);
    let records: Vec<(u64, &str, &ComponentValue)> = runtime
        .events()
        .iter()
        .map(|record| (record.tick, record.name.as_str(), &record.payload))
        .collect();
    assert_eq!(
        records,
        vec![
            (0, "produced", &ComponentValue::Int(10)),
            (0, "consumed", &ComponentValue::Int(20)),
        ]
    );
    assert_eq!(runtime.scene().queued_event_count(), 1);
    assert_eq!(
        runtime.scene().events(),
        vec![SceneEvent::Spawned {
            entity: EntityId(1)
        }]
    );

    let drained = runtime.events_mut().drain();
    assert_eq!(drained.len(), 2);
    assert!(runtime.events().is_empty());
    let scene_drained = runtime.drain_scene_events();
    assert_eq!(
        scene_drained,
        vec![SceneEvent::Spawned {
            entity: EntityId(1)
        }]
    );
    assert_eq!(runtime.scene().queued_event_count(), 0);

    let report = runtime.step().unwrap();
    assert_eq!(report.tick, 2);
    assert_eq!(report.events_emitted, 2);
    assert_eq!(report.scene_events, 1);
    assert_eq!(runtime.resources().get_i64("total"), Some(20));
    assert_eq!(runtime.resources().get_i64("observed"), Some(20));
    let ticks: Vec<u64> = runtime.events().iter().map(|record| record.tick).collect();
    assert_eq!(ticks, vec![1, 1]);
    let names: Vec<&str> = runtime
        .events()
        .iter()
        .map(|record| record.name.as_str())
        .collect();
    assert_eq!(names, vec!["produced", "consumed"]);
}

#[test]
fn failed_system_rolls_back_scene_resources_events_time_and_skips_rest() {
    let mut scene = Scene::new();
    let hero = scene.spawn_named("hero").unwrap();
    scene
        .set_component(hero, "hp", ComponentValue::Int(100))
        .unwrap();
    scene
        .set_transform(hero, Transform::from_translation([1, 2, 3]))
        .unwrap();
    let mut runtime = SceneRuntime::new(scene, 10).unwrap();
    runtime.resources_mut().insert("gold", 5i64).unwrap();
    runtime.events_mut().emit(9, "pre", 1i64).unwrap();

    let before_scene = runtime.scene().clone();
    let before_resources = runtime.resources().clone();
    let before_events = runtime.events().clone();
    let before_time = runtime.time();
    let before_scene_events = runtime.scene().queued_event_count();

    let calls: Rc<RefCell<Vec<&'static str>>> = Rc::new(RefCell::new(Vec::new()));
    let mutator_state = Rc::new(RefCell::new(0u32));

    let mutator_calls = Rc::clone(&calls);
    let mutator_state_clone = Rc::clone(&mutator_state);
    runtime
        .schedule_mut()
        .add_system(
            Stage::First,
            "mutator",
            Box::new(
                move |ctx: &mut SystemContext<'_>| -> Result<(), SystemError> {
                    *mutator_state_clone.borrow_mut() += 1;
                    mutator_calls.borrow_mut().push("mutator");
                    let extra = ctx.scene.spawn_named("extra")?;
                    if !ctx.scene.despawn(hero) {
                        return Err(SystemError::new("hero missing"));
                    }
                    let spawned = ctx.scene.spawn_named("temp")?;
                    ctx.scene
                        .set_component(spawned, "hp", ComponentValue::Int(1))?;
                    ctx.scene
                        .set_transform(spawned, Transform::from_translation([9, 9, 9]))?;
                    ctx.scene.set_parent(spawned, Some(extra))?;
                    ctx.resources.insert("gold", 999i64)?;
                    ctx.resources.insert("new-resource", 1i64)?;
                    ctx.emit("mutation", 42i64)?;
                    ctx.scene.spawn_named("scene-event")?;
                    Ok(())
                },
            ),
        )
        .unwrap();

    let failing_calls = Rc::clone(&calls);
    runtime
        .schedule_mut()
        .add_system(
            Stage::Update,
            "failing",
            Box::new(
                move |ctx: &mut SystemContext<'_>| -> Result<(), SystemError> {
                    failing_calls.borrow_mut().push("failing");
                    // Partial mutations from the failing system are rolled back too.
                    ctx.resources.insert("gold", 777i64)?;
                    ctx.emit("doomed", 1i64)?;
                    let _ = ctx.scene.spawn();
                    Err(SystemError::new("boom"))
                },
            ),
        )
        .unwrap();

    let never_calls = Rc::clone(&calls);
    runtime
        .schedule_mut()
        .add_system(
            Stage::Last,
            "never",
            Box::new(
                move |_ctx: &mut SystemContext<'_>| -> Result<(), SystemError> {
                    never_calls.borrow_mut().push("never");
                    Ok(())
                },
            ),
        )
        .unwrap();

    let error = runtime.step().unwrap_err();
    match &error {
        SceneRuntimeError::SystemFailed {
            stage,
            system,
            error,
        } => {
            assert_eq!(*stage, Stage::Update);
            assert_eq!(system, "failing");
            assert_eq!(error.message(), "boom");
            assert_eq!(error, &SystemError::new("boom"));
        }
        other => panic!("unexpected error: {other:?}"),
    }
    let message = error.to_string();
    assert!(message.contains("Update"));
    assert!(message.contains("failing"));
    assert!(message.contains("boom"));

    assert_eq!(*calls.borrow(), vec!["mutator", "failing"]);
    assert_eq!(*mutator_state.borrow(), 1);
    assert_eq!(runtime.scene(), &before_scene);
    assert_eq!(runtime.resources(), &before_resources);
    assert_eq!(runtime.events(), &before_events);
    assert_eq!(runtime.time(), before_time);
    assert_eq!(runtime.last_report(), None);
    assert_eq!(runtime.scene().queued_event_count(), before_scene_events);
    assert_eq!(runtime.scene().next_id(), before_scene.next_id());

    // Next tick continues normally once the failing system is disabled.
    runtime
        .schedule_mut()
        .set_enabled("failing", false)
        .unwrap();
    let report = runtime.step().unwrap();
    assert_eq!(report.tick, 1);
    assert_eq!(report.elapsed_ns, 10);
    assert_eq!(report.systems_run, 2);
    assert_eq!(report.events_emitted, 1);
    assert_eq!(
        *calls.borrow(),
        vec!["mutator", "failing", "mutator", "never"]
    );
    assert_eq!(*mutator_state.borrow(), 2);
    assert_eq!(runtime.resources().get_i64("gold"), Some(999));
    assert_eq!(runtime.resources().get_i64("new-resource"), Some(1));
    assert_eq!(runtime.events().len(), 2);
    assert_eq!(runtime.events().emitted_total(), 2);
    assert!(!runtime.scene().contains(hero));
    assert_eq!(runtime.scene().len(), 3);
    assert_eq!(runtime.scene().next_id(), 5);
    let extra = EntityId(2);
    let temp = EntityId(3);
    let scene_event_entity = EntityId(4);
    assert_eq!(runtime.scene().name(extra), Some("extra"));
    assert_eq!(runtime.scene().name(temp), Some("temp"));
    assert_eq!(
        runtime.scene().name(scene_event_entity),
        Some("scene-event")
    );
    assert_eq!(runtime.scene().parent(temp), Some(extra));
    assert_eq!(
        runtime.scene().get_component(temp, "hp").unwrap(),
        Some(&ComponentValue::Int(1))
    );
    assert_eq!(
        runtime.scene().transform(temp).unwrap().translation_mm,
        [9, 9, 9]
    );
    let scene_events = runtime.scene().events();
    assert!(scene_events
        .iter()
        .any(|event| matches!(event, SceneEvent::Despawned { entity } if *entity == hero)));
    assert!(scene_events
        .iter()
        .any(|event| matches!(event, SceneEvent::Reparented { .. })));

    // A later failure keeps the most recent successful report and time.
    runtime.schedule_mut().set_enabled("failing", true).unwrap();
    let snapshot_scene = runtime.scene().clone();
    let snapshot_resources = runtime.resources().clone();
    let snapshot_events = runtime.events().clone();
    let second = runtime.step().unwrap_err();
    assert!(matches!(second, SceneRuntimeError::SystemFailed { .. }));
    assert_eq!(runtime.last_report(), Some(report));
    assert_eq!(runtime.time().tick, 1);
    assert_eq!(runtime.time().elapsed_ns, 10);
    assert_eq!(runtime.scene(), &snapshot_scene);
    assert_eq!(runtime.resources(), &snapshot_resources);
    assert_eq!(runtime.events(), &snapshot_events);
}

#[test]
fn failed_step_restores_event_dropped_counter() {
    let mut runtime = SceneRuntime::with_events(Scene::new(), 5, Events::new(2).unwrap()).unwrap();
    runtime.events_mut().emit(0, "a", 1i64).unwrap();
    runtime.events_mut().emit(0, "b", 2i64).unwrap();
    assert_eq!(runtime.events().dropped_events(), 0);
    let before = runtime.events().clone();

    runtime
        .schedule_mut()
        .add_system(
            Stage::Update,
            "flood",
            Box::new(|ctx: &mut SystemContext<'_>| -> Result<(), SystemError> {
                for index in 0..5i64 {
                    ctx.emit("flood", index)?;
                }
                Err(SystemError::new("stop"))
            }),
        )
        .unwrap();
    let error = runtime.step().unwrap_err();
    assert!(matches!(error, SceneRuntimeError::SystemFailed { .. }));
    assert_eq!(runtime.events(), &before);
    assert_eq!(runtime.events().dropped_events(), 0);
    assert_eq!(runtime.events().len(), 2);
    assert_eq!(runtime.events().emitted_total(), 2);
    assert_eq!(runtime.time().tick, 0);
    assert_eq!(runtime.time().elapsed_ns, 0);
}

#[test]
fn time_overflow_is_reported_before_any_system_runs() {
    let mut runtime = SceneRuntime::new(Scene::new(), 10).unwrap();
    let ran = Rc::new(RefCell::new(0u32));
    let ran_clone = Rc::clone(&ran);
    runtime
        .schedule_mut()
        .add_system(
            Stage::Update,
            "count",
            Box::new(
                move |ctx: &mut SystemContext<'_>| -> Result<(), SystemError> {
                    if ctx.resources.get("should-not-change").is_some() {
                        return Err(SystemError::new("unexpected resource"));
                    }
                    *ran_clone.borrow_mut() += 1;
                    ctx.resources.insert("ran", 1i64)?;
                    ctx.emit("ran", 1i64)?;
                    let _ = ctx.scene.spawn();
                    Ok(())
                },
            ),
        )
        .unwrap();

    runtime
        .set_time(SimTime {
            tick: u64::MAX,
            elapsed_ns: 0,
            delta_ns: 10,
            fixed_dt_ns: 10,
        })
        .unwrap();
    let scene_before = runtime.scene().clone();
    let resources_before = runtime.resources().clone();
    let events_before = runtime.events().clone();
    let error = runtime.step().unwrap_err();
    assert_eq!(
        error,
        SceneRuntimeError::TimeOverflow {
            tick: u64::MAX,
            elapsed_ns: 0,
            delta_ns: 10,
        }
    );
    assert_eq!(*ran.borrow(), 0);
    assert_eq!(runtime.scene(), &scene_before);
    assert_eq!(runtime.resources(), &resources_before);
    assert_eq!(runtime.events(), &events_before);
    assert_eq!(
        runtime.time(),
        SimTime {
            tick: u64::MAX,
            elapsed_ns: 0,
            delta_ns: 10,
            fixed_dt_ns: 10,
        }
    );
    assert_eq!(runtime.last_report(), None);

    // Elapsed overflow with a valid tick.
    runtime
        .set_time(SimTime {
            tick: 0,
            elapsed_ns: u64::MAX - 5,
            delta_ns: 10,
            fixed_dt_ns: 10,
        })
        .unwrap();
    let error = runtime.step().unwrap_err();
    assert_eq!(
        error,
        SceneRuntimeError::TimeOverflow {
            tick: 0,
            elapsed_ns: u64::MAX - 5,
            delta_ns: 10,
        }
    );
    assert_eq!(*ran.borrow(), 0);
    assert_eq!(runtime.time().tick, 0);
    assert_eq!(runtime.time().elapsed_ns, u64::MAX - 5);

    // Boundary: elapsed + delta == u64::MAX succeeds.
    runtime
        .set_time(SimTime {
            tick: 7,
            elapsed_ns: u64::MAX - 10,
            delta_ns: 10,
            fixed_dt_ns: 10,
        })
        .unwrap();
    let report = runtime.step().unwrap();
    assert_eq!(report.tick, 8);
    assert_eq!(report.elapsed_ns, u64::MAX);
    assert_eq!(*ran.borrow(), 1);
    assert_eq!(runtime.resources().get_i64("ran"), Some(1));
    assert_eq!(runtime.events().len(), 1);
    assert_eq!(runtime.scene().len(), 1);
}

#[test]
fn new_and_set_time_validate_clock_inputs() {
    assert_eq!(
        SceneRuntime::new(Scene::new(), 0).unwrap_err(),
        SceneRuntimeError::InvalidFixedStep {
            fixed_dt_ns: 0,
            max_ns: MAX_FIXED_DT_NS,
        }
    );
    let too_large = MAX_FIXED_DT_NS + 1;
    assert_eq!(
        SceneRuntime::new(Scene::new(), too_large).unwrap_err(),
        SceneRuntimeError::InvalidFixedStep {
            fixed_dt_ns: too_large,
            max_ns: MAX_FIXED_DT_NS,
        }
    );
    let mut runtime = SceneRuntime::new(Scene::new(), MAX_FIXED_DT_NS).unwrap();
    assert_eq!(runtime.fixed_dt_ns(), MAX_FIXED_DT_NS);
    let smallest = SceneRuntime::new(Scene::new(), 1).unwrap();
    assert_eq!(smallest.fixed_dt_ns(), 1);

    let error = runtime
        .set_time(SimTime {
            tick: 0,
            elapsed_ns: 0,
            delta_ns: 0,
            fixed_dt_ns: 0,
        })
        .unwrap_err();
    assert_eq!(
        error,
        SceneRuntimeError::InvalidFixedStep {
            fixed_dt_ns: 0,
            max_ns: MAX_FIXED_DT_NS,
        }
    );

    let mismatch = runtime
        .set_time(SimTime {
            tick: 3,
            elapsed_ns: 30,
            delta_ns: 5,
            fixed_dt_ns: 10,
        })
        .unwrap_err();
    match &mismatch {
        SceneRuntimeError::InvalidTime(message) => {
            assert!(message.contains("delta_ns"));
            assert!(message.contains("fixed_dt_ns"));
            assert!(message.contains('5'));
            assert!(message.contains("10"));
        }
        other => panic!("unexpected error: {other:?}"),
    }
    assert_eq!(
        runtime.time(),
        SimTime {
            tick: 0,
            elapsed_ns: 0,
            delta_ns: MAX_FIXED_DT_NS,
            fixed_dt_ns: MAX_FIXED_DT_NS,
        }
    );

    runtime
        .set_time(SimTime {
            tick: 10,
            elapsed_ns: 100,
            delta_ns: 10,
            fixed_dt_ns: 10,
        })
        .unwrap();
    assert_eq!(runtime.tick_count(), 10);
    assert_eq!(runtime.fixed_dt_ns(), 10);
    let report = runtime.step().unwrap();
    assert_eq!(report.tick, 11);
    assert_eq!(report.elapsed_ns, 110);
    assert_eq!(report.systems_run, 0);

    let error = runtime
        .set_time(SimTime {
            tick: 0,
            elapsed_ns: 0,
            delta_ns: too_large,
            fixed_dt_ns: too_large,
        })
        .unwrap_err();
    assert_eq!(
        error,
        SceneRuntimeError::InvalidFixedStep {
            fixed_dt_ns: too_large,
            max_ns: MAX_FIXED_DT_NS,
        }
    );
}

#[test]
fn external_mutations_between_ticks_take_effect() {
    let log: Rc<RefCell<Vec<&'static str>>> = Rc::new(RefCell::new(Vec::new()));
    let mut runtime = SceneRuntime::new(Scene::new(), 100).unwrap();
    let first_log = Rc::clone(&log);
    runtime
        .schedule_mut()
        .add_system(
            Stage::Update,
            "first",
            Box::new(
                move |ctx: &mut SystemContext<'_>| -> Result<(), SystemError> {
                    first_log.borrow_mut().push("first");
                    assert_eq!(ctx.resources.get_i64("limit"), Some(7));
                    assert!(ctx.scene.contains(EntityId(1)));
                    Ok(())
                },
            ),
        )
        .unwrap();
    runtime.scene_mut().spawn_named("external").unwrap();
    runtime.resources_mut().insert("limit", 7i64).unwrap();
    runtime.step().unwrap();
    assert_eq!(*log.borrow(), vec!["first"]);

    // Add a new system and an invalid schedule between ticks.
    let second_log = Rc::clone(&log);
    runtime
        .schedule_mut()
        .add_system_with_order(
            Stage::Update,
            "second",
            Order::new().after("first"),
            Box::new(
                move |_ctx: &mut SystemContext<'_>| -> Result<(), SystemError> {
                    second_log.borrow_mut().push("second");
                    Ok(())
                },
            ),
        )
        .unwrap();
    runtime
        .schedule_mut()
        .add_system_with_order(
            Stage::Last,
            "broken",
            Order::new().after("missing"),
            noop_system(),
        )
        .unwrap();

    let scene_before = runtime.scene().clone();
    let resources_before = runtime.resources().clone();
    let events_before = runtime.events().clone();
    let time_before = runtime.time();
    let error = runtime.step().unwrap_err();
    match &error {
        SceneRuntimeError::Schedule(ScheduleError::UnknownSystem(name)) => {
            assert_eq!(name, "missing");
        }
        other => panic!("unexpected error: {other:?}"),
    }
    assert_eq!(runtime.scene(), &scene_before);
    assert_eq!(runtime.resources(), &resources_before);
    assert_eq!(runtime.events(), &events_before);
    assert_eq!(runtime.time(), time_before);
    assert_eq!(runtime.last_report().map(|report| report.tick), Some(1));
    assert_eq!(*log.borrow(), vec!["first"]);
    assert!(matches!(
        runtime.validate(),
        Err(SceneRuntimeError::Schedule(_))
    ));

    // Remove the broken system, disable "first": only the newly added system runs.
    runtime.schedule_mut().remove_system("broken").unwrap();
    runtime.schedule_mut().set_enabled("first", false).unwrap();
    runtime.validate().unwrap();
    let report = runtime.step().unwrap();
    assert_eq!(report.tick, 2);
    assert_eq!(report.systems_run, 1);
    assert_eq!(*log.borrow(), vec!["first", "second"]);

    // External scene and resource edits are visible to the next tick.
    let _ = runtime.scene_mut().spawn();
    assert_eq!(runtime.scene().len(), 2);
    runtime.resources_mut().remove("limit");
    assert!(!runtime.resources().contains("limit"));
    let report = runtime.step().unwrap();
    assert_eq!(report.tick, 3);
    assert_eq!(report.systems_run, 1);
}

#[test]
fn step_report_counts_emitted_and_evicted_events() {
    let mut runtime = SceneRuntime::with_events(Scene::new(), 10, Events::new(2).unwrap()).unwrap();
    runtime
        .schedule_mut()
        .add_system(
            Stage::Update,
            "flood",
            Box::new(|ctx: &mut SystemContext<'_>| -> Result<(), SystemError> {
                for index in 0..5i64 {
                    ctx.emit("flood", index)?;
                }
                Ok(())
            }),
        )
        .unwrap();
    let report = runtime.step().unwrap();
    assert_eq!(report.events_emitted, 5);
    assert_eq!(runtime.events().len(), 2);
    assert_eq!(runtime.events().dropped_events(), 3);
    assert_eq!(runtime.events().emitted_total(), 5);
    assert_eq!(runtime.events().capacity(), 2);
    let remaining: Vec<i64> = runtime
        .events()
        .iter()
        .map(|record| record.payload.as_i64().unwrap())
        .collect();
    assert_eq!(remaining, vec![3, 4]);
    assert_eq!(runtime.last_report(), Some(report));
}
