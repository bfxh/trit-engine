//! Integration tests for parallel systems, parallel groups, scoped threads,
//! output merging, rollback and schedule rules.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

use trit_scene::{ComponentValue, EntityId, Scene, Transform};
use trit_scene_runtime::{
    CommandError, EventError, Order, ParallelContext, ParallelOutput, ParallelSystem, Resources,
    SceneChanges, SceneQuery, SceneRuntime, SceneRuntimeError, Schedule, ScheduleError, SimTime,
    Stage, SystemContext, SystemError, Timers, MAX_SYSTEMS,
};

struct ParallelFn<F>(F);

impl<F> ParallelSystem for ParallelFn<F>
where
    F: FnMut(&ParallelContext<'_>) -> Result<ParallelOutput, SystemError> + Send,
{
    fn run(&mut self, ctx: &ParallelContext<'_>) -> Result<ParallelOutput, SystemError> {
        (self.0)(ctx)
    }
}

struct NoopParallel;

impl ParallelSystem for NoopParallel {
    fn run(&mut self, _ctx: &ParallelContext<'_>) -> Result<ParallelOutput, SystemError> {
        Ok(ParallelOutput::new())
    }
}

fn noop_sequential() -> Box<dyn trit_scene_runtime::System> {
    Box::new(|_ctx: &mut SystemContext<'_>| -> Result<(), SystemError> { Ok(()) })
}

fn build_merge_runtime() -> SceneRuntime {
    let mut scene = Scene::new();
    let hero = scene.spawn_named("hero").unwrap();
    scene
        .set_component(hero, "hp", ComponentValue::Int(10))
        .unwrap();
    let _ = scene.drain_events().count();
    let mut runtime = SceneRuntime::new(scene, 10).unwrap();
    runtime.resources_mut().insert("speed", 5i64).unwrap();
    runtime
        .timers_mut()
        .insert("beat", trit_scene_runtime::Timer::repeating(10).unwrap())
        .unwrap();
    runtime
        .schedule_mut()
        .add_parallel_system(
            Stage::Update,
            "alpha",
            Box::new(ParallelFn(
                move |ctx: &ParallelContext<'_>| -> Result<ParallelOutput, SystemError> {
                    assert_eq!(ctx.time.tick, 0);
                    assert_eq!(ctx.step_tick(), 0);
                    let query = SceneQuery::new().with("hp")?;
                    assert_eq!(ctx.query(&query)?, vec![hero]);
                    assert_eq!(ctx.resources.get_i64("speed"), Some(5));
                    assert_eq!(ctx.timers.get("beat").unwrap().times_finished(), 1);
                    assert_eq!(ctx.timers.get("beat").unwrap().elapsed_ns(), 0);
                    assert!(ctx.changes.is_empty());
                    assert_eq!(ctx.changes.tick, 0);

                    let mut output = ParallelOutput::new();
                    output.emit("alpha.event", 1i64)?;
                    let pending = output.commands_mut().spawn(
                        Some("a.entity".to_owned()),
                        None,
                        Some(Transform::from_translation([1, 0, 0])),
                    )?;
                    output
                        .commands_mut()
                        .set_component(pending, "from", "alpha")?;
                    output.commands_mut().set_component(hero, "hp", 20i64)?;
                    Ok(output)
                },
            )),
        )
        .unwrap();
    runtime
        .schedule_mut()
        .add_parallel_system(
            Stage::Update,
            "beta",
            Box::new(ParallelFn(
                move |ctx: &ParallelContext<'_>| -> Result<ParallelOutput, SystemError> {
                    assert_eq!(ctx.time.tick, 0);
                    // Group members cannot see each other's commands.
                    assert_eq!(ctx.scene.len(), 1);
                    assert_eq!(
                        ctx.scene.get_component(hero, "hp")?,
                        Some(&ComponentValue::Int(10))
                    );
                    let mut output = ParallelOutput::new();
                    output.emit("beta.event", 2i64)?;
                    output.commands_mut().set_component(hero, "seen", true)?;
                    let _ = output
                        .commands_mut()
                        .spawn(Some("b.entity".to_owned()), None, None)?;
                    Ok(output)
                },
            )),
        )
        .unwrap();
    runtime
}

#[test]
fn parallel_systems_read_snapshot_merge_outputs_and_commands_deterministically() {
    let mut runtime = build_merge_runtime();
    let report = runtime.step().unwrap();
    assert_eq!(report.tick, 1);
    assert_eq!(report.systems_run, 2);
    assert_eq!(report.parallel_groups, 1);
    assert_eq!(report.commands_applied, 5);
    assert_eq!(report.events_emitted, 2);

    let events: Vec<(u64, &str, &ComponentValue)> = runtime
        .events()
        .iter()
        .map(|record| (record.tick, record.name.as_str(), &record.payload))
        .collect();
    assert_eq!(
        events,
        vec![
            (0, "alpha.event", &ComponentValue::Int(1)),
            (0, "beta.event", &ComponentValue::Int(2)),
        ]
    );

    let hero = EntityId(1);
    let a_entity = EntityId(2);
    let b_entity = EntityId(3);
    assert_eq!(runtime.scene().next_id(), 4);
    assert_eq!(runtime.scene().len(), 3);
    assert_eq!(
        runtime.scene().get_component(hero, "hp").unwrap(),
        Some(&ComponentValue::Int(20))
    );
    assert_eq!(
        runtime.scene().get_component(hero, "seen").unwrap(),
        Some(&ComponentValue::Bool(true))
    );
    assert_eq!(runtime.scene().name(a_entity), Some("a.entity"));
    assert_eq!(
        runtime.scene().get_component(a_entity, "from").unwrap(),
        Some(&ComponentValue::Text("alpha".to_owned()))
    );
    assert_eq!(
        runtime.scene().transform(a_entity).unwrap().translation_mm,
        [1, 0, 0]
    );
    assert_eq!(runtime.scene().name(b_entity), Some("b.entity"));

    let changes = runtime.changes();
    assert_eq!(changes.tick, 1);
    assert_eq!(changes.spawned, vec![a_entity, b_entity]);
    assert_eq!(
        changes
            .changes_for(hero)
            .iter()
            .map(|entry| (entry.component.as_str(), entry.kind))
            .collect::<Vec<_>>(),
        vec![
            ("hp", trit_scene_runtime::ComponentChangeKind::Modified),
            ("seen", trit_scene_runtime::ComponentChangeKind::Added),
        ]
    );

    // A second identical runtime produces identical state, events and reports.
    let mut other = build_merge_runtime();
    let other_report = other.step().unwrap();
    assert_eq!(other_report, report);
    assert_eq!(other.scene(), runtime.scene());
    assert_eq!(other.resources(), runtime.resources());
    assert_eq!(other.events(), runtime.events());
    assert_eq!(other.changes(), runtime.changes());
}

#[test]
fn parallel_systems_run_concurrently_on_scoped_threads() {
    let (tx_a, rx_a) = mpsc::channel::<()>();
    let (tx_b, rx_b) = mpsc::channel::<()>();
    let thread_ids: Arc<Mutex<Vec<std::thread::ThreadId>>> = Arc::new(Mutex::new(Vec::new()));
    let main_thread = std::thread::current().id();
    let ids_a = Arc::clone(&thread_ids);
    let ids_b = Arc::clone(&thread_ids);
    let rx_b = Mutex::new(rx_b);
    let rx_a = Mutex::new(rx_a);

    let mut runtime = SceneRuntime::new(Scene::new(), 10).unwrap();
    runtime
        .schedule_mut()
        .add_parallel_system(
            Stage::Update,
            "a",
            Box::new(ParallelFn(
                move |_ctx: &ParallelContext<'_>| -> Result<ParallelOutput, SystemError> {
                    ids_a.lock().unwrap().push(std::thread::current().id());
                    tx_a.send(())
                        .map_err(|_| SystemError::new("a could not signal"))?;
                    rx_b.lock()
                        .unwrap()
                        .recv_timeout(Duration::from_secs(5))
                        .map_err(|_| SystemError::new("a waited forever for b: not concurrent"))?;
                    let mut output = ParallelOutput::new();
                    output.emit("a.done", 1i64)?;
                    Ok(output)
                },
            )),
        )
        .unwrap();
    runtime
        .schedule_mut()
        .add_parallel_system(
            Stage::Update,
            "b",
            Box::new(ParallelFn(
                move |_ctx: &ParallelContext<'_>| -> Result<ParallelOutput, SystemError> {
                    ids_b.lock().unwrap().push(std::thread::current().id());
                    tx_b.send(())
                        .map_err(|_| SystemError::new("b could not signal"))?;
                    rx_a.lock()
                        .unwrap()
                        .recv_timeout(Duration::from_secs(5))
                        .map_err(|_| SystemError::new("b waited forever for a: not concurrent"))?;
                    let mut output = ParallelOutput::new();
                    output.emit("b.done", 2i64)?;
                    Ok(output)
                },
            )),
        )
        .unwrap();

    // Three rounds: both systems must reach the rendezvous in every round, so
    // the handshake only succeeds if they really run at the same time.
    for _ in 0..3 {
        let report = runtime.step().unwrap();
        assert_eq!(report.systems_run, 2);
        assert_eq!(report.parallel_groups, 1);
        assert_eq!(report.events_emitted, 2);
    }
    let ids = thread_ids.lock().unwrap();
    assert_eq!(ids.len(), 6);
    assert!(ids.iter().all(|&id| id != main_thread));
    let names: Vec<&str> = runtime
        .events()
        .iter()
        .map(|record| record.name.as_str())
        .collect();
    assert_eq!(
        names,
        vec!["a.done", "b.done", "a.done", "b.done", "a.done", "b.done"]
    );
}

#[test]
fn parallel_group_is_a_barrier_between_sequential_systems() {
    let log: Arc<Mutex<Vec<&'static str>>> = Arc::new(Mutex::new(Vec::new()));
    let pre_log = Arc::clone(&log);
    let post_log = Arc::clone(&log);
    let mut runtime = SceneRuntime::new(Scene::new(), 10).unwrap();
    runtime
        .schedule_mut()
        .add_system(
            Stage::First,
            "pre",
            Box::new(
                move |ctx: &mut SystemContext<'_>| -> Result<(), SystemError> {
                    pre_log.lock().unwrap().push("pre");
                    let direct = ctx.scene.spawn_named("pre.direct")?;
                    assert_eq!(direct, EntityId(1));
                    let _pending = ctx.commands.spawn(Some("pre.cmd".to_owned()), None, None)?;
                    ctx.resources.insert("pre", 1i64)?;
                    ctx.emit("pre.event", 1i64)?;
                    Ok(())
                },
            ),
        )
        .unwrap();
    runtime
        .schedule_mut()
        .add_parallel_system(
            Stage::Update,
            "p1",
            Box::new(ParallelFn(
                move |ctx: &ParallelContext<'_>| -> Result<ParallelOutput, SystemError> {
                    assert_eq!(ctx.scene.len(), 2);
                    assert_eq!(ctx.scene.name(EntityId(1)), Some("pre.direct"));
                    assert_eq!(ctx.scene.name(EntityId(2)), Some("pre.cmd"));
                    assert_eq!(ctx.resources.get_i64("pre"), Some(1));
                    let mut output = ParallelOutput::new();
                    output.emit("p1.event", 1i64)?;
                    let _ =
                        output
                            .commands_mut()
                            .spawn(Some("p1.entity".to_owned()), None, None)?;
                    // Still the same snapshot: its own command is not applied.
                    assert_eq!(ctx.scene.len(), 2);
                    Ok(output)
                },
            )),
        )
        .unwrap();
    runtime
        .schedule_mut()
        .add_parallel_system(
            Stage::Update,
            "p2",
            Box::new(ParallelFn(
                move |ctx: &ParallelContext<'_>| -> Result<ParallelOutput, SystemError> {
                    // Neither p1's command nor p1's event is visible here.
                    assert_eq!(ctx.scene.len(), 2);
                    assert_eq!(ctx.scene.name(EntityId(3)), None);
                    let mut output = ParallelOutput::new();
                    output.emit("p2.event", 2i64)?;
                    let _ =
                        output
                            .commands_mut()
                            .spawn(Some("p2.entity".to_owned()), None, None)?;
                    Ok(output)
                },
            )),
        )
        .unwrap();
    runtime
        .schedule_mut()
        .add_system(
            Stage::Last,
            "post",
            Box::new(
                move |ctx: &mut SystemContext<'_>| -> Result<(), SystemError> {
                    post_log.lock().unwrap().push("post");
                    // Both parallel command queues were flushed in plan order.
                    assert_eq!(ctx.scene.len(), 4);
                    assert_eq!(ctx.scene.name(EntityId(1)), Some("pre.direct"));
                    assert_eq!(ctx.scene.name(EntityId(2)), Some("pre.cmd"));
                    assert_eq!(ctx.scene.name(EntityId(3)), Some("p1.entity"));
                    assert_eq!(ctx.scene.name(EntityId(4)), Some("p2.entity"));
                    let names: Vec<&str> = ctx
                        .events
                        .iter()
                        .map(|record| record.name.as_str())
                        .collect();
                    assert_eq!(names, vec!["pre.event", "p1.event", "p2.event"]);
                    ctx.commands.set_component(EntityId(3), "post", true)?;
                    ctx.emit("post.event", 4i64)?;
                    Ok(())
                },
            ),
        )
        .unwrap();

    let report = runtime.step().unwrap();
    assert_eq!(*log.lock().unwrap(), vec!["pre", "post"]);
    assert_eq!(report.systems_run, 4);
    assert_eq!(report.parallel_groups, 1);
    assert_eq!(report.commands_applied, 4);
    assert_eq!(report.events_emitted, 4);
    assert_eq!(runtime.scene().next_id(), 5);
    assert_eq!(
        runtime.scene().get_component(EntityId(3), "post").unwrap(),
        Some(&ComponentValue::Bool(true))
    );
    let names: Vec<&str> = runtime
        .events()
        .iter()
        .map(|record| record.name.as_str())
        .collect();
    assert_eq!(
        names,
        vec!["pre.event", "p1.event", "p2.event", "post.event"]
    );
    assert!(runtime.events().iter().all(|record| record.tick == 0));
    assert_eq!(
        runtime.changes().spawned,
        vec![EntityId(1), EntityId(2), EntityId(3), EntityId(4)]
    );
}

#[test]
fn parallel_context_exposes_previous_changes_ticked_timers_and_query() {
    let mut runtime = SceneRuntime::new(Scene::new(), 10).unwrap();
    runtime
        .timers_mut()
        .insert("beat", trit_scene_runtime::Timer::repeating(10).unwrap())
        .unwrap();
    runtime
        .schedule_mut()
        .add_system(
            Stage::First,
            "bootstrap",
            Box::new(
                move |ctx: &mut SystemContext<'_>| -> Result<(), SystemError> {
                    if ctx.time.tick == 0 {
                        let marked = ctx.scene.spawn_named("marked")?;
                        ctx.scene
                            .set_component(marked, "tag", ComponentValue::Int(1))?;
                    }
                    Ok(())
                },
            ),
        )
        .unwrap();
    runtime
        .schedule_mut()
        .add_parallel_system(
            Stage::Update,
            "reader",
            Box::new(ParallelFn(
                move |ctx: &ParallelContext<'_>| -> Result<ParallelOutput, SystemError> {
                    let tick = ctx.time.tick;
                    let query = SceneQuery::new().with("tag")?;
                    let mut output = ParallelOutput::new();
                    if tick == 0 {
                        // bootstrap ran earlier in this step, so its entity is
                        // visible, but ctx.changes still describes step -1.
                        assert!(ctx.changes.is_empty());
                        assert_eq!(ctx.changes.tick, 0);
                        assert_eq!(ctx.query(&query)?, vec![EntityId(1)]);
                        assert_eq!(ctx.timers.get("beat").unwrap().times_finished(), 1);
                    } else {
                        assert_eq!(tick, 1);
                        assert_eq!(ctx.changes.tick, 1);
                        assert!(ctx.changes.was_spawned(EntityId(1)));
                        assert_eq!(ctx.changes.spawned, vec![EntityId(1)]);
                        assert_eq!(ctx.query(&query)?, vec![EntityId(1)]);
                        assert_eq!(ctx.timers.get("beat").unwrap().times_finished(), 2);
                        assert_eq!(ctx.timers.get("beat").unwrap().elapsed_ns(), 0);
                    }
                    output.emit("reader.event", i64::try_from(tick).unwrap())?;
                    Ok(output)
                },
            )),
        )
        .unwrap();

    let report0 = runtime.step().unwrap();
    let report1 = runtime.step().unwrap();
    assert_eq!(report0.systems_run, 2);
    assert_eq!(report0.parallel_groups, 1);
    assert_eq!(report1.systems_run, 2);
    assert_eq!(report1.parallel_groups, 1);
    assert_eq!(runtime.timers().get("beat").unwrap().times_finished(), 2);
    let events: Vec<(u64, &str)> = runtime
        .events()
        .iter()
        .map(|record| (record.tick, record.name.as_str()))
        .collect();
    assert_eq!(events, vec![(0, "reader.event"), (1, "reader.event")]);
    assert_eq!(runtime.changes().tick, 2);
    assert!(runtime.changes().is_empty());
}

#[test]
fn parallel_failure_rolls_back_and_reports_first_error_in_plan_order() {
    let mut scene = Scene::new();
    let hero = scene.spawn_named("hero").unwrap();
    scene
        .set_component(hero, "hp", ComponentValue::Int(100))
        .unwrap();
    let _ = scene.drain_events().count();
    let mut runtime = SceneRuntime::new(scene, 10).unwrap();
    runtime.resources_mut().insert("gold", 5i64).unwrap();
    runtime
        .timers_mut()
        .insert("beat", trit_scene_runtime::Timer::repeating(10).unwrap())
        .unwrap();

    let ran = Arc::new(AtomicUsize::new(0));
    let fail_mid = Arc::new(AtomicBool::new(true));
    let fail_late = Arc::new(AtomicBool::new(true));

    runtime
        .schedule_mut()
        .add_system(
            Stage::First,
            "pre",
            Box::new(
                move |ctx: &mut SystemContext<'_>| -> Result<(), SystemError> {
                    ctx.scene
                        .set_component(hero, "hp", ComponentValue::Int(1))?;
                    ctx.resources.insert("gold", 999i64)?;
                    let _ = ctx
                        .timers
                        .insert("extra", trit_scene_runtime::Timer::once(5).unwrap())
                        .map_err(SystemError::from)?;
                    ctx.emit("pre.event", 0i64)?;
                    Ok(())
                },
            ),
        )
        .unwrap();
    // Registered in reverse plan order: late, mid, early. Constraints force
    // the plan order early -> mid -> late.
    let ran_late = Arc::clone(&ran);
    let fail_late_flag = Arc::clone(&fail_late);
    runtime
        .schedule_mut()
        .add_parallel_system_with_order(
            Stage::Update,
            "late",
            Order::new().after("mid"),
            Box::new(ParallelFn(
                move |_ctx: &ParallelContext<'_>| -> Result<ParallelOutput, SystemError> {
                    ran_late.fetch_add(1, Ordering::SeqCst);
                    let mut output = ParallelOutput::new();
                    output.emit("late.event", 3i64)?;
                    let _ =
                        output
                            .commands_mut()
                            .spawn(Some("late.entity".to_owned()), None, None)?;
                    if fail_late_flag.load(Ordering::SeqCst) {
                        return Err(SystemError::new("late failed"));
                    }
                    Ok(output)
                },
            )),
        )
        .unwrap();
    let ran_mid = Arc::clone(&ran);
    let fail_mid_flag = Arc::clone(&fail_mid);
    runtime
        .schedule_mut()
        .add_parallel_system_with_order(
            Stage::Update,
            "mid",
            Order::new().after("early"),
            Box::new(ParallelFn(
                move |_ctx: &ParallelContext<'_>| -> Result<ParallelOutput, SystemError> {
                    ran_mid.fetch_add(1, Ordering::SeqCst);
                    let mut output = ParallelOutput::new();
                    output.emit("mid.event", 2i64)?;
                    let _ =
                        output
                            .commands_mut()
                            .spawn(Some("mid.entity".to_owned()), None, None)?;
                    if fail_mid_flag.load(Ordering::SeqCst) {
                        return Err(SystemError::new("mid failed"));
                    }
                    Ok(output)
                },
            )),
        )
        .unwrap();
    let ran_early = Arc::clone(&ran);
    runtime
        .schedule_mut()
        .add_parallel_system(
            Stage::Update,
            "early",
            Box::new(ParallelFn(
                move |_ctx: &ParallelContext<'_>| -> Result<ParallelOutput, SystemError> {
                    ran_early.fetch_add(1, Ordering::SeqCst);
                    let mut output = ParallelOutput::new();
                    output.emit("early.event", 1i64)?;
                    let _ =
                        output
                            .commands_mut()
                            .spawn(Some("early.entity".to_owned()), None, None)?;
                    Ok(output)
                },
            )),
        )
        .unwrap();
    assert_eq!(
        runtime.schedule().ordered_systems().unwrap(),
        vec![
            (Stage::First, "pre".to_owned()),
            (Stage::Update, "early".to_owned()),
            (Stage::Update, "mid".to_owned()),
            (Stage::Update, "late".to_owned()),
        ]
    );

    let scene_before = runtime.scene().clone();
    let resources_before = runtime.resources().clone();
    let events_before = runtime.events().clone();
    let timers_before = runtime.timers().clone();
    let time_before = runtime.time();

    let error = runtime.step().unwrap_err();
    match &error {
        SceneRuntimeError::SystemFailed {
            stage,
            system,
            error,
        } => {
            assert_eq!(*stage, Stage::Update);
            assert_eq!(system, "mid", "first error in plan order is reported");
            assert_eq!(error.message(), "mid failed");
        }
        other => panic!("unexpected error: {other:?}"),
    }
    // Every thread in the group ran to completion, including late and early.
    assert_eq!(ran.load(Ordering::SeqCst), 3);
    assert_eq!(runtime.scene(), &scene_before);
    assert_eq!(runtime.resources(), &resources_before);
    assert_eq!(runtime.events(), &events_before);
    assert_eq!(runtime.timers(), &timers_before);
    assert_eq!(runtime.time(), time_before);
    assert_eq!(runtime.last_report(), None);
    assert!(runtime.changes().is_empty());
    assert_eq!(runtime.changes().tick, 0);
    assert!(!runtime.timers().contains("extra"));
    assert_eq!(runtime.timers().get("beat").unwrap().times_finished(), 0);
    assert_eq!(runtime.scene().len(), 1);

    // Clear both failures: the next step succeeds and merges outputs in plan
    // order even though registration order was reversed.
    fail_mid.store(false, Ordering::SeqCst);
    fail_late.store(false, Ordering::SeqCst);
    let report = runtime.step().unwrap();
    assert_eq!(ran.load(Ordering::SeqCst), 6);
    assert_eq!(report.tick, 1);
    assert_eq!(report.systems_run, 4);
    assert_eq!(report.parallel_groups, 1);
    assert_eq!(report.commands_applied, 3);
    assert_eq!(report.events_emitted, 4);
    assert_eq!(runtime.scene().next_id(), 5);
    assert_eq!(runtime.scene().name(EntityId(2)), Some("early.entity"));
    assert_eq!(runtime.scene().name(EntityId(3)), Some("mid.entity"));
    assert_eq!(runtime.scene().name(EntityId(4)), Some("late.entity"));
    let names: Vec<&str> = runtime
        .events()
        .iter()
        .map(|record| record.name.as_str())
        .collect();
    assert_eq!(
        names,
        vec!["pre.event", "early.event", "mid.event", "late.event"]
    );
    assert!(runtime.events().iter().all(|record| record.tick == 0));
    assert_eq!(
        runtime.scene().get_component(hero, "hp").unwrap(),
        Some(&ComponentValue::Int(1))
    );
    assert_eq!(runtime.resources().get_i64("gold"), Some(999));
    assert_eq!(runtime.timers().get("beat").unwrap().times_finished(), 1);
    assert!(runtime.timers().contains("extra"));
    assert_eq!(
        runtime.changes().spawned,
        vec![EntityId(2), EntityId(3), EntityId(4)]
    );
}

fn build_mixed_runtime(reverse: bool) -> SceneRuntime {
    let mut runtime = SceneRuntime::new(Scene::new(), 10).unwrap();
    runtime.resources_mut().insert("acc", 0i64).unwrap();
    let register_par_a = |runtime: &mut SceneRuntime| {
        runtime
            .schedule_mut()
            .add_parallel_system_with_order(
                Stage::Update,
                "par.a",
                Order::new().before("seq.mid"),
                Box::new(ParallelFn(
                    move |ctx: &ParallelContext<'_>| -> Result<ParallelOutput, SystemError> {
                        let tick = i64::try_from(ctx.time.tick).unwrap();
                        assert_eq!(ctx.resources.get_i64("acc"), Some(tick));
                        let mut output = ParallelOutput::new();
                        output.emit("par.a", tick)?;
                        let pending =
                            output
                                .commands_mut()
                                .spawn(Some(format!("a{tick}")), None, None)?;
                        output.commands_mut().set_component(pending, "by", "a")?;
                        Ok(output)
                    },
                )),
            )
            .unwrap();
    };
    let register_seq_mid = |runtime: &mut SceneRuntime| {
        runtime
            .schedule_mut()
            .add_system_with_order(
                Stage::Update,
                "seq.mid",
                Order::new().after("par.a").before("par.b"),
                Box::new(|ctx: &mut SystemContext<'_>| -> Result<(), SystemError> {
                    let tick = i64::try_from(ctx.time.tick).unwrap();
                    // par.a's command was flushed before this sequential system.
                    let query = SceneQuery::new()
                        .with("by")?
                        .name_equals(Some(format!("a{tick}")));
                    assert_eq!(ctx.query(&query)?.len(), 1);
                    let acc = ctx.resources.get_i64("acc").unwrap_or(0);
                    ctx.resources.insert("acc", acc + 1)?;
                    let mid = ctx.scene.spawn_named(&format!("mid{tick}"))?;
                    ctx.scene
                        .set_component(mid, "by", ComponentValue::Text("mid".to_owned()))?;
                    ctx.emit("seq.mid", tick)?;
                    Ok(())
                }),
            )
            .unwrap();
    };
    let register_par_b = |runtime: &mut SceneRuntime| {
        runtime
            .schedule_mut()
            .add_parallel_system_with_order(
                Stage::Update,
                "par.b",
                Order::new().after("seq.mid"),
                Box::new(ParallelFn(
                    move |ctx: &ParallelContext<'_>| -> Result<ParallelOutput, SystemError> {
                        let tick = i64::try_from(ctx.time.tick).unwrap();
                        // seq.mid's resource edit is in this group's snapshot.
                        assert_eq!(ctx.resources.get_i64("acc"), Some(tick + 1));
                        let mut output = ParallelOutput::new();
                        output.emit("par.b", tick)?;
                        let pending =
                            output
                                .commands_mut()
                                .spawn(Some(format!("b{tick}")), None, None)?;
                        output.commands_mut().set_component(pending, "by", "b")?;
                        Ok(output)
                    },
                )),
            )
            .unwrap();
    };
    if reverse {
        register_par_b(&mut runtime);
        register_seq_mid(&mut runtime);
        register_par_a(&mut runtime);
    } else {
        register_seq_mid(&mut runtime);
        register_par_b(&mut runtime);
        register_par_a(&mut runtime);
    }
    runtime
}

#[test]
fn mixed_parallel_and_sequential_order_is_independent_of_registration_order() {
    let mut forward = build_mixed_runtime(false);
    let mut reverse = build_mixed_runtime(true);
    let expected = vec![
        (Stage::Update, "par.a".to_owned()),
        (Stage::Update, "seq.mid".to_owned()),
        (Stage::Update, "par.b".to_owned()),
    ];
    assert_eq!(forward.schedule().ordered_systems().unwrap(), expected);
    assert_eq!(reverse.schedule().ordered_systems().unwrap(), expected);
    forward.validate().unwrap();
    reverse.validate().unwrap();

    for round in 0..3u64 {
        let left = forward.step().unwrap();
        let right = reverse.step().unwrap();
        assert_eq!(left, right);
        assert_eq!(left.tick, round + 1);
        assert_eq!(left.systems_run, 3);
        assert_eq!(left.parallel_groups, 2);
        assert_eq!(left.commands_applied, 4);
        assert_eq!(left.events_emitted, 3);
        assert_eq!(forward.scene(), reverse.scene());
        assert_eq!(forward.resources(), reverse.resources());
        assert_eq!(forward.events(), reverse.events());
        assert_eq!(forward.changes(), reverse.changes());
    }
    assert_eq!(forward.resources().get_i64("acc"), Some(3));
    assert_eq!(forward.scene().len(), 9);
    assert_eq!(forward.scene().name(EntityId(1)), Some("a0"));
    assert_eq!(forward.scene().name(EntityId(2)), Some("mid0"));
    assert_eq!(forward.scene().name(EntityId(3)), Some("b0"));
    assert_eq!(forward.scene().name(EntityId(4)), Some("a1"));
    let names: Vec<&str> = forward
        .events()
        .iter()
        .map(|record| record.name.as_str())
        .collect();
    assert_eq!(
        names,
        vec!["par.a", "seq.mid", "par.b", "par.a", "seq.mid", "par.b", "par.a", "seq.mid", "par.b"]
    );
    let ticks: Vec<u64> = forward.events().iter().map(|record| record.tick).collect();
    assert_eq!(ticks, vec![0, 0, 0, 1, 1, 1, 2, 2, 2]);
}

#[test]
fn closures_implement_parallel_system() {
    let mut runtime = SceneRuntime::new(Scene::new(), 10).unwrap();
    runtime
        .schedule_mut()
        .add_parallel_system(
            Stage::Update,
            "closure",
            Box::new(
                |ctx: &ParallelContext<'_>| -> Result<ParallelOutput, SystemError> {
                    let mut output = ParallelOutput::new();
                    output.emit("closure.event", i64::try_from(ctx.step_tick()).unwrap())?;
                    Ok(output)
                },
            ),
        )
        .unwrap();
    let report = runtime.step().unwrap();
    assert_eq!(report.systems_run, 1);
    assert_eq!(report.parallel_groups, 1);
    assert_eq!(report.events_emitted, 1);
    assert_eq!(runtime.events().len(), 1);
    assert_eq!(
        runtime.events().iter().next().unwrap().name,
        "closure.event"
    );
}

#[test]
fn parallel_output_validates_events_and_exposes_parts() {
    fn assert_send<T: Send>() {}
    assert_send::<ParallelOutput>();
    assert_send::<trit_scene_runtime::Commands>();
    assert_send::<trit_scene_runtime::PendingEntity>();

    let mut output = ParallelOutput::new();
    assert_eq!(output, ParallelOutput::default());
    assert!(output.commands().is_empty());
    assert!(output.events().is_empty());
    assert!(format!("{output:?}").contains("ParallelOutput"));

    output.emit("ok.event", 1i64).unwrap();
    assert_eq!(
        output.emit("Bad", 1i64).unwrap_err(),
        EventError::InvalidName("Bad".to_owned())
    );
    assert!(matches!(
        output.emit("ok.event", f64::NAN).unwrap_err(),
        EventError::InvalidValue(_)
    ));
    assert_eq!(output.events().len(), 1);
    assert!(output.commands().is_empty());

    let pending = output.commands_mut().spawn(None, None, None).unwrap();
    output
        .commands_mut()
        .set_component(pending, "x", 1i64)
        .unwrap();
    assert_eq!(output.commands().len(), 2);
    let clone = output.clone();
    assert_eq!(clone, output);
    assert_ne!(clone, ParallelOutput::new());

    let (commands, events) = output.into_parts();
    assert_eq!(commands.len(), 2);
    assert_eq!(
        events,
        vec![("ok.event".to_owned(), ComponentValue::Int(1))]
    );
}

#[test]
fn parallel_disabled_systems_are_skipped_and_groups_split() {
    let pa = Arc::new(AtomicUsize::new(0));
    let pc = Arc::new(AtomicUsize::new(0));
    let pd = Arc::new(AtomicUsize::new(0));
    let sb = Rc::new(Cell::new(0u32));
    let pa_counter = Arc::clone(&pa);
    let pc_counter = Arc::clone(&pc);
    let pd_counter = Arc::clone(&pd);
    let sb_counter = Rc::clone(&sb);

    let mut runtime = SceneRuntime::new(Scene::new(), 10).unwrap();
    runtime
        .schedule_mut()
        .add_parallel_system(
            Stage::Update,
            "a",
            Box::new(ParallelFn(
                move |_ctx: &ParallelContext<'_>| -> Result<ParallelOutput, SystemError> {
                    pa_counter.fetch_add(1, Ordering::SeqCst);
                    Ok(ParallelOutput::new())
                },
            )),
        )
        .unwrap();
    runtime
        .schedule_mut()
        .add_system(
            Stage::Update,
            "b",
            Box::new(
                move |_ctx: &mut SystemContext<'_>| -> Result<(), SystemError> {
                    sb_counter.set(sb_counter.get() + 1);
                    Ok(())
                },
            ),
        )
        .unwrap();
    runtime
        .schedule_mut()
        .add_parallel_system(
            Stage::Update,
            "c",
            Box::new(ParallelFn(
                move |_ctx: &ParallelContext<'_>| -> Result<ParallelOutput, SystemError> {
                    pc_counter.fetch_add(1, Ordering::SeqCst);
                    Ok(ParallelOutput::new())
                },
            )),
        )
        .unwrap();
    runtime
        .schedule_mut()
        .add_parallel_system(
            Stage::Update,
            "d",
            Box::new(ParallelFn(
                move |_ctx: &ParallelContext<'_>| -> Result<ParallelOutput, SystemError> {
                    pd_counter.fetch_add(1, Ordering::SeqCst);
                    Ok(ParallelOutput::new())
                },
            )),
        )
        .unwrap();

    assert_eq!(
        runtime.schedule().system_names(Stage::Update),
        vec!["a", "b", "c", "d"]
    );
    assert_eq!(runtime.schedule().len(), 4);
    assert_eq!(runtime.schedule().enabled("c"), Some(true));

    let report = runtime.step().unwrap();
    assert_eq!(report.systems_run, 4);
    assert_eq!(report.parallel_groups, 2);
    assert_eq!(pa.load(Ordering::SeqCst), 1);
    assert_eq!(sb.get(), 1);
    assert_eq!(pc.load(Ordering::SeqCst), 1);
    assert_eq!(pd.load(Ordering::SeqCst), 1);

    // Disabling the sequential system merges a, c and d into one parallel group.
    runtime.schedule_mut().set_enabled("b", false).unwrap();
    assert_eq!(runtime.schedule().enabled("b"), Some(false));
    let report = runtime.step().unwrap();
    assert_eq!(report.systems_run, 3);
    assert_eq!(report.parallel_groups, 1);
    assert_eq!(pa.load(Ordering::SeqCst), 2);
    assert_eq!(sb.get(), 1);
    assert_eq!(pc.load(Ordering::SeqCst), 2);
    assert_eq!(pd.load(Ordering::SeqCst), 2);

    // All parallel systems disabled: only b runs, no parallel group.
    for name in ["a", "c", "d"] {
        runtime.schedule_mut().set_enabled(name, false).unwrap();
    }
    runtime.schedule_mut().set_enabled("b", true).unwrap();
    let report = runtime.step().unwrap();
    assert_eq!(report.systems_run, 1);
    assert_eq!(report.parallel_groups, 0);
    assert_eq!(pa.load(Ordering::SeqCst), 2);
    assert_eq!(sb.get(), 2);
    assert_eq!(pc.load(Ordering::SeqCst), 2);
    assert_eq!(pd.load(Ordering::SeqCst), 2);

    assert_eq!(
        runtime
            .schedule_mut()
            .set_enabled("missing", true)
            .unwrap_err(),
        ScheduleError::UnknownSystem("missing".to_owned())
    );
}

#[test]
fn parallel_schedule_validation_constraints_and_removal() {
    let mut schedule = Schedule::new();
    assert!(schedule.is_empty());
    schedule
        .add_system(Stage::Update, "seq", noop_sequential())
        .unwrap();
    schedule
        .add_parallel_system(Stage::Update, "par", Box::new(NoopParallel))
        .unwrap();
    assert_eq!(schedule.len(), 2);
    assert!(!schedule.is_empty());
    assert!(schedule.contains("seq"));
    assert!(schedule.contains("par"));
    assert_eq!(schedule.enabled("par"), Some(true));
    assert_eq!(
        schedule.ordered_systems().unwrap(),
        vec![
            (Stage::Update, "seq".to_owned()),
            (Stage::Update, "par".to_owned()),
        ]
    );

    // Duplicate names share one namespace across both kinds.
    let duplicate = schedule
        .add_parallel_system(Stage::Update, "seq", Box::new(NoopParallel))
        .unwrap_err();
    assert_eq!(duplicate, ScheduleError::DuplicateName("seq".to_owned()));
    let duplicate = schedule
        .add_system(Stage::Update, "par", noop_sequential())
        .unwrap_err();
    assert_eq!(duplicate, ScheduleError::DuplicateName("par".to_owned()));
    let long_name = "x".repeat(65);
    for bad in ["", "\n", "bad\tname", "nul\0name", long_name.as_str()] {
        let error = schedule
            .add_parallel_system(Stage::Update, bad, Box::new(NoopParallel))
            .unwrap_err();
        assert_eq!(error, ScheduleError::InvalidName(bad.to_owned()));
    }
    assert_eq!(schedule.len(), 2);

    // Enable state applies to parallel systems too.
    schedule.set_enabled("par", false).unwrap();
    assert_eq!(schedule.enabled("par"), Some(false));
    assert!(schedule.contains("par"));
    assert!(schedule
        .system_names(Stage::Update)
        .contains(&"par".to_owned()));

    // Wrong-kind removals fail without changing the schedule.
    assert_eq!(
        schedule.remove_system("par").err(),
        Some(ScheduleError::NotSequential("par".to_owned()))
    );
    assert_eq!(
        schedule.remove_parallel_system("seq").err(),
        Some(ScheduleError::NotParallel("seq".to_owned()))
    );
    assert_eq!(
        schedule.remove_parallel_system("missing").err(),
        Some(ScheduleError::UnknownSystem("missing".to_owned()))
    );
    assert_eq!(schedule.len(), 2);
    assert!(schedule.contains("par"));
    assert!(schedule.contains("seq"));
    let message = ScheduleError::NotSequential("par".to_owned()).to_string();
    assert!(message.contains("remove_parallel_system"));
    let message = ScheduleError::NotParallel("seq".to_owned()).to_string();
    assert!(message.contains("remove_system"));

    // Removing a parallel system returns the intact boxed system.
    let mut removed = schedule.remove_parallel_system("par").unwrap();
    assert!(!schedule.contains("par"));
    assert_eq!(schedule.len(), 1);
    let time = SimTime {
        tick: 0,
        elapsed_ns: 0,
        delta_ns: 1,
        fixed_dt_ns: 1,
    };
    let scene = Scene::new();
    let resources = Resources::new();
    let timers = Timers::new();
    let changes = SceneChanges::empty(0);
    let ctx = ParallelContext {
        time: &time,
        scene: &scene,
        resources: &resources,
        timers: &timers,
        changes: &changes,
    };
    let output = removed.run(&ctx).unwrap();
    assert!(output.commands().is_empty());
    assert!(output.events().is_empty());

    // Mixed constraints across kinds resolve in one graph.
    let mut mixed = Schedule::new();
    mixed
        .add_system(Stage::Update, "s", noop_sequential())
        .unwrap();
    mixed
        .add_parallel_system_with_order(
            Stage::Update,
            "p",
            Order::new().after("s"),
            Box::new(NoopParallel),
        )
        .unwrap();
    mixed
        .add_parallel_system_with_order(
            Stage::Update,
            "p0",
            Order::new().before("s"),
            Box::new(NoopParallel),
        )
        .unwrap();
    assert_eq!(
        mixed.system_names(Stage::Update),
        vec!["s", "p", "p0"],
        "system_names keeps registration order"
    );
    let ordered: Vec<String> = mixed
        .ordered_systems()
        .unwrap()
        .into_iter()
        .map(|(_, name)| name)
        .collect();
    assert_eq!(ordered, vec!["p0", "s", "p"]);
    assert!(format!("{mixed:?}").contains("parallel"));
    assert!(format!("{mixed:?}").contains("p0"));

    // Unknown targets, cross-stage targets and cycles are reported identically.
    let mut unknown = Schedule::new();
    unknown
        .add_parallel_system_with_order(
            Stage::Update,
            "p",
            Order::new().before("ghost"),
            Box::new(NoopParallel),
        )
        .unwrap();
    assert_eq!(
        unknown.ordered_systems(),
        Err(ScheduleError::UnknownSystem("ghost".to_owned()))
    );

    let mut cross = Schedule::new();
    cross
        .add_parallel_system(Stage::Last, "last", Box::new(NoopParallel))
        .unwrap();
    cross
        .add_system_with_order(
            Stage::Update,
            "source",
            Order::new().after("last"),
            noop_sequential(),
        )
        .unwrap();
    assert_eq!(
        cross.ordered_systems(),
        Err(ScheduleError::CrossStageOrder {
            system: "source".to_owned(),
            system_stage: Stage::Update,
            target: "last".to_owned(),
            target_stage: Stage::Last,
        })
    );

    let mut cycle = Schedule::new();
    cycle
        .add_system_with_order(
            Stage::Update,
            "a",
            Order::new().before("b"),
            noop_sequential(),
        )
        .unwrap();
    cycle
        .add_parallel_system_with_order(
            Stage::Update,
            "b",
            Order::new().before("a"),
            Box::new(NoopParallel),
        )
        .unwrap();
    match cycle.ordered_systems() {
        Err(ScheduleError::OrderCycle(names)) => {
            assert_eq!(names.len(), 2);
            assert!(names.contains(&"a".to_owned()));
            assert!(names.contains(&"b".to_owned()));
        }
        other => panic!("expected OrderCycle, got {other:?}"),
    }

    let mut self_cycle = Schedule::new();
    self_cycle
        .add_parallel_system_with_order(
            Stage::Update,
            "solo",
            Order::new().after("solo"),
            Box::new(NoopParallel),
        )
        .unwrap();
    assert_eq!(
        self_cycle.ordered_systems(),
        Err(ScheduleError::OrderCycle(vec!["solo".to_owned()]))
    );

    // The runtime rejects invalid mixed schedules before running anything.
    let mut runtime = SceneRuntime::new(Scene::new(), 10).unwrap();
    runtime
        .schedule_mut()
        .add_parallel_system_with_order(
            Stage::Update,
            "p",
            Order::new().after("missing"),
            Box::new(NoopParallel),
        )
        .unwrap();
    let error = runtime.step().unwrap_err();
    assert!(matches!(
        error,
        SceneRuntimeError::Schedule(ScheduleError::UnknownSystem(_))
    ));
    assert_eq!(runtime.time().tick, 0);
}

#[test]
fn parallel_and_sequential_share_system_capacity_limit() {
    let mut schedule = Schedule::new();
    for index in 0..MAX_SYSTEMS {
        schedule
            .add_parallel_system(Stage::Update, format!("p{index}"), Box::new(NoopParallel))
            .unwrap();
    }
    assert_eq!(schedule.len(), MAX_SYSTEMS);
    assert_eq!(schedule.ordered_systems().unwrap().len(), MAX_SYSTEMS);
    assert_eq!(
        schedule
            .add_parallel_system(Stage::Update, "extra", Box::new(NoopParallel))
            .unwrap_err(),
        ScheduleError::LimitExceeded {
            what: "systems",
            limit: MAX_SYSTEMS,
        }
    );
    assert_eq!(
        schedule
            .add_system(Stage::Update, "extra-seq", noop_sequential())
            .unwrap_err(),
        ScheduleError::LimitExceeded {
            what: "systems",
            limit: MAX_SYSTEMS,
        }
    );
    assert_eq!(schedule.len(), MAX_SYSTEMS);
    assert!(!schedule.contains("extra"));
    assert!(!schedule.contains("extra-seq"));
}

#[test]
fn parallel_command_failure_rolls_back_whole_step_and_reports_command_failed() {
    let mut scene = Scene::new();
    let hero = scene.spawn_named("hero").unwrap();
    scene
        .set_component(hero, "hp", ComponentValue::Int(100))
        .unwrap();
    let _ = scene.drain_events().count();
    let mut runtime = SceneRuntime::new(scene, 10).unwrap();
    runtime.resources_mut().insert("gold", 5i64).unwrap();
    runtime
        .timers_mut()
        .insert("beat", trit_scene_runtime::Timer::repeating(10).unwrap())
        .unwrap();
    let fail_bad = Arc::new(AtomicBool::new(true));
    let fail_bad_flag = Arc::clone(&fail_bad);

    runtime
        .schedule_mut()
        .add_system(
            Stage::First,
            "pre",
            Box::new(
                move |ctx: &mut SystemContext<'_>| -> Result<(), SystemError> {
                    ctx.scene
                        .set_component(hero, "hp", ComponentValue::Int(1))?;
                    let gold = ctx.resources.get_i64("gold").unwrap_or(0);
                    ctx.resources.insert("gold", gold + 1)?;
                    ctx.emit("pre.event", 0i64)?;
                    Ok(())
                },
            ),
        )
        .unwrap();
    runtime
        .schedule_mut()
        .add_parallel_system(
            Stage::Update,
            "good",
            Box::new(ParallelFn(
                move |_ctx: &ParallelContext<'_>| -> Result<ParallelOutput, SystemError> {
                    let mut output = ParallelOutput::new();
                    output.emit("good.event", 1i64)?;
                    let pending =
                        output
                            .commands_mut()
                            .spawn(Some("good.entity".to_owned()), None, None)?;
                    output.commands_mut().set_component(pending, "ok", 1i64)?;
                    Ok(output)
                },
            )),
        )
        .unwrap();
    runtime
        .schedule_mut()
        .add_parallel_system(
            Stage::Update,
            "bad",
            Box::new(ParallelFn(
                move |_ctx: &ParallelContext<'_>| -> Result<ParallelOutput, SystemError> {
                    let mut output = ParallelOutput::new();
                    output.emit("bad.event", 2i64)?;
                    output.commands_mut().set_component(hero, "bad.ran", true)?;
                    if fail_bad_flag.load(Ordering::SeqCst) {
                        // Enqueues fine; fails when the output is flushed.
                        output
                            .commands_mut()
                            .set_component(EntityId(999), "x", 1i64)?;
                    }
                    Ok(output)
                },
            )),
        )
        .unwrap();

    let scene_before = runtime.scene().clone();
    let resources_before = runtime.resources().clone();
    let events_before = runtime.events().clone();
    let timers_before = runtime.timers().clone();
    let time_before = runtime.time();

    let error = runtime.step().unwrap_err();
    match &error {
        SceneRuntimeError::CommandFailed {
            stage,
            system,
            error,
        } => {
            assert_eq!(*stage, Stage::Update);
            assert_eq!(system, "bad");
            assert_eq!(*error, CommandError::EntityNotFound(EntityId(999)));
        }
        other => panic!("unexpected error: {other:?}"),
    }
    let message = error.to_string();
    assert!(message.contains("bad"));
    assert!(message.contains("Update"));
    assert!(message.contains("999"));
    assert!(message.contains("command"));
    assert_eq!(runtime.scene(), &scene_before);
    assert_eq!(runtime.resources(), &resources_before);
    assert_eq!(runtime.events(), &events_before);
    assert_eq!(runtime.timers(), &timers_before);
    assert_eq!(runtime.time(), time_before);
    assert_eq!(runtime.last_report(), None);
    assert!(runtime.changes().is_empty());
    assert_eq!(runtime.scene().len(), 1);
    assert_eq!(runtime.scene().next_id(), 2);

    fail_bad.store(false, Ordering::SeqCst);
    let report = runtime.step().unwrap();
    assert_eq!(report.tick, 1);
    assert_eq!(report.systems_run, 3);
    assert_eq!(report.parallel_groups, 1);
    assert_eq!(report.commands_applied, 3);
    assert_eq!(report.events_emitted, 3);
    assert_eq!(runtime.scene().next_id(), 3);
    assert_eq!(runtime.scene().name(EntityId(2)), Some("good.entity"));
    assert_eq!(
        runtime.scene().get_component(EntityId(2), "ok").unwrap(),
        Some(&ComponentValue::Int(1))
    );
    assert_eq!(
        runtime.scene().get_component(hero, "bad.ran").unwrap(),
        Some(&ComponentValue::Bool(true))
    );
    assert_eq!(
        runtime.scene().get_component(hero, "hp").unwrap(),
        Some(&ComponentValue::Int(1))
    );
    assert_eq!(runtime.resources().get_i64("gold"), Some(6));
    assert_eq!(runtime.timers().get("beat").unwrap().times_finished(), 1);
    let names: Vec<&str> = runtime
        .events()
        .iter()
        .map(|record| record.name.as_str())
        .collect();
    assert_eq!(names, vec!["pre.event", "good.event", "bad.event"]);
    assert!(runtime.events().iter().all(|record| record.tick == 0));
    assert_eq!(runtime.changes().tick, 1);
    assert_eq!(runtime.changes().spawned, vec![EntityId(2)]);
    assert!(runtime.changes().changed(hero, "bad.ran"));
    assert!(runtime.changes().changed(hero, "hp"));
}
