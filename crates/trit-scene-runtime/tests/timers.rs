//! Integration tests for the named runtime timer collection `Timers`.

use std::cell::RefCell;
use std::rc::Rc;

use trit_scene::Scene;
use trit_scene_runtime::{
    SceneRuntime, SceneRuntimeError, Stage, SystemContext, SystemError, Timer, Timers, MAX_TIMERS,
};

#[test]
fn timers_insert_get_replace_remove_and_ordered_iteration() {
    let mut timers = Timers::new();
    assert_eq!(timers, Timers::default());
    assert!(timers.is_empty());
    assert_eq!(timers.len(), 0);
    assert_eq!(timers.get("missing"), None);
    assert!(!timers.contains("missing"));

    assert_eq!(
        timers.insert("alpha", Timer::once(10).unwrap()).unwrap(),
        None
    );
    assert_eq!(
        timers
            .insert("zeta", Timer::repeating(20).unwrap())
            .unwrap(),
        None
    );
    assert_eq!(
        timers
            .insert("mid-1", Timer::repeating(30).unwrap())
            .unwrap(),
        None
    );
    assert_eq!(timers.len(), 3);
    assert!(!timers.is_empty());
    assert!(timers.contains("alpha"));

    let names: Vec<&str> = timers.iter().map(|(name, _)| name).collect();
    assert_eq!(names, vec!["alpha", "mid-1", "zeta"]);
    let mut via_ref = Vec::new();
    for (name, timer) in &timers {
        via_ref.push((name.to_owned(), timer.duration_ns()));
    }
    assert_eq!(
        via_ref,
        vec![
            ("alpha".to_owned(), 10),
            ("mid-1".to_owned(), 30),
            ("zeta".to_owned(), 20),
        ]
    );

    let replacement = Timer::repeating(5).unwrap();
    let previous = timers.insert("alpha", replacement).unwrap();
    assert_eq!(previous, Some(Timer::once(10).unwrap()));
    assert_eq!(timers.get("alpha"), Some(&Timer::repeating(5).unwrap()));
    assert!(timers.get("alpha").unwrap().is_repeating());

    let snapshot = timers.clone();
    assert_eq!(snapshot, timers);
    assert!(format!("{timers:?}").contains("alpha"));
    assert_eq!(timers.remove("zeta"), Some(Timer::repeating(20).unwrap()));
    assert_eq!(timers.remove("zeta"), None);
    assert!(!timers.contains("zeta"));
    assert_eq!(timers.len(), 2);
    assert_ne!(snapshot, timers);

    timers.clear();
    assert!(timers.is_empty());
    assert_eq!(timers.get("alpha"), None);
}

#[test]
fn timers_reject_invalid_names_and_capacity_without_side_effects() {
    let mut timers = Timers::new();
    timers.insert("keep", Timer::repeating(7).unwrap()).unwrap();
    let long_name = "n".repeat(65);
    for bad in [
        "",
        "Upper",
        "has space",
        "slash/name",
        "dot!",
        "a\nb",
        long_name.as_str(),
    ] {
        let error = timers.insert(bad, Timer::once(1).unwrap()).unwrap_err();
        assert_eq!(error, SceneRuntimeError::InvalidTimerName(bad.to_owned()));
        assert!(error.to_string().contains("invalid timer name"));
    }
    assert_eq!(timers.len(), 1);
    assert_eq!(timers.get("keep"), Some(&Timer::repeating(7).unwrap()));

    let mut full = Timers::new();
    for index in 0..MAX_TIMERS {
        full.insert(&format!("t{index}"), Timer::once(1).unwrap())
            .unwrap();
    }
    assert_eq!(full.len(), MAX_TIMERS);
    let error = full
        .insert("one-too-many", Timer::once(1).unwrap())
        .unwrap_err();
    assert_eq!(
        error,
        SceneRuntimeError::LimitExceeded {
            what: "timers",
            limit: MAX_TIMERS,
        }
    );
    assert_eq!(full.len(), MAX_TIMERS);
    assert!(!full.contains("one-too-many"));

    // Replacing an existing timer is allowed at capacity.
    assert_eq!(
        full.insert("t0", Timer::repeating(9).unwrap()).unwrap(),
        Some(Timer::once(1).unwrap())
    );
    assert!(full.get("t0").unwrap().is_repeating());
    // Invalid names are still rejected at capacity without replacing anything.
    assert_eq!(
        full.insert("Bad", Timer::once(1).unwrap()).unwrap_err(),
        SceneRuntimeError::InvalidTimerName("Bad".to_owned())
    );
    assert_eq!(full.len(), MAX_TIMERS);
}

#[test]
fn timers_tick_all_ticks_in_name_order_and_reports_completions() {
    let mut timers = Timers::new();
    timers
        .insert("b.main", Timer::repeating(100).unwrap())
        .unwrap();
    timers.insert("a.once", Timer::once(50).unwrap()).unwrap();
    timers
        .insert("c.fast", Timer::repeating(30).unwrap())
        .unwrap();
    let mut paused = Timer::repeating(10).unwrap();
    paused.pause();
    timers.insert("d.paused", paused).unwrap();
    let mut done = Timer::once(10).unwrap();
    assert_eq!(done.tick(10), 1);
    timers.insert("e.done", done).unwrap();

    assert_eq!(
        timers.tick_all(0),
        vec![
            ("a.once".to_owned(), 0),
            ("b.main".to_owned(), 0),
            ("c.fast".to_owned(), 0),
            ("d.paused".to_owned(), 0),
            ("e.done".to_owned(), 0),
        ]
    );
    assert_eq!(timers.get("b.main").unwrap().elapsed_ns(), 0);

    let completed = timers.tick_all(60);
    assert_eq!(
        completed,
        vec![
            ("a.once".to_owned(), 1),
            ("b.main".to_owned(), 0),
            ("c.fast".to_owned(), 2),
            ("d.paused".to_owned(), 0),
            ("e.done".to_owned(), 0),
        ]
    );
    assert!(timers.get("a.once").unwrap().is_finished());
    assert_eq!(timers.get("a.once").unwrap().elapsed_ns(), 50);
    assert_eq!(timers.get("b.main").unwrap().elapsed_ns(), 60);
    assert_eq!(timers.get("b.main").unwrap().times_finished(), 0);
    assert_eq!(timers.get("c.fast").unwrap().elapsed_ns(), 0);
    assert_eq!(timers.get("c.fast").unwrap().times_finished(), 2);
    assert_eq!(timers.get("d.paused").unwrap().elapsed_ns(), 0);
    assert_eq!(timers.get("d.paused").unwrap().total_elapsed_ns(), 0);
    assert_eq!(timers.get("e.done").unwrap().times_finished(), 1);

    let completed = timers.tick_all(60);
    assert_eq!(
        completed,
        vec![
            ("a.once".to_owned(), 0),
            ("b.main".to_owned(), 1),
            ("c.fast".to_owned(), 2),
            ("d.paused".to_owned(), 0),
            ("e.done".to_owned(), 0),
        ]
    );
    assert_eq!(timers.get("b.main").unwrap().elapsed_ns(), 20);
    assert_eq!(timers.get("c.fast").unwrap().times_finished(), 4);
    assert_eq!(timers.get("d.paused").unwrap().elapsed_ns(), 0);
}

#[test]
fn runtime_auto_ticks_timers_before_systems_run() {
    const DT: u64 = 20_000_000;
    type Observation = (u64, u64, u64);
    let seen: Rc<RefCell<Vec<Observation>>> = Rc::new(RefCell::new(Vec::new()));
    let seen_clone = Rc::clone(&seen);

    let mut runtime = SceneRuntime::new(Scene::new(), DT).unwrap();
    runtime
        .timers_mut()
        .insert("repeat", Timer::repeating(50_000_000).unwrap())
        .unwrap();
    runtime
        .timers_mut()
        .insert("once", Timer::once(20_000_000).unwrap())
        .unwrap();
    let mut paused = Timer::repeating(10_000_000).unwrap();
    paused.pause();
    runtime.timers_mut().insert("paused", paused).unwrap();

    runtime
        .schedule_mut()
        .add_system(
            Stage::Update,
            "observe-timers",
            Box::new(
                move |ctx: &mut SystemContext<'_>| -> Result<(), SystemError> {
                    let repeat = ctx.timers.get("repeat").unwrap();
                    let once = ctx.timers.get("once").unwrap();
                    let paused = ctx.timers.get("paused").unwrap();
                    seen_clone.borrow_mut().push((
                        repeat.elapsed_ns(),
                        once.elapsed_ns(),
                        paused.elapsed_ns(),
                    ));
                    assert_eq!(once.total_elapsed_ns(), 20_000_000);
                    Ok(())
                },
            ),
        )
        .unwrap();

    for _ in 0..3 {
        runtime.step().unwrap();
    }
    assert_eq!(
        *seen.borrow(),
        vec![
            (20_000_000, 20_000_000, 0),
            (40_000_000, 20_000_000, 0),
            (10_000_000, 20_000_000, 0)
        ]
    );
    assert_eq!(runtime.timers().get("repeat").unwrap().times_finished(), 1);
    assert!(runtime.timers().get("once").unwrap().is_finished());
    assert_eq!(runtime.timers().get("paused").unwrap().elapsed_ns(), 0);
}

#[test]
fn runtime_timers_rollback_on_system_failure() {
    let mut runtime = SceneRuntime::new(Scene::new(), 10).unwrap();
    runtime
        .timers_mut()
        .insert("beat", Timer::repeating(20).unwrap())
        .unwrap();
    runtime.step().unwrap();
    assert_eq!(runtime.timers().get("beat").unwrap().elapsed_ns(), 10);
    let before = runtime.timers().clone();

    runtime
        .schedule_mut()
        .add_system(
            Stage::Update,
            "mutate-and-fail",
            Box::new(|ctx: &mut SystemContext<'_>| -> Result<(), SystemError> {
                // The automatic tick already advanced the timer to a completion.
                assert_eq!(ctx.timers.get("beat").unwrap().times_finished(), 1);
                assert_eq!(ctx.timers.get("beat").unwrap().elapsed_ns(), 0);
                let _ = ctx
                    .timers
                    .insert("intruder", Timer::once(999).unwrap())
                    .map_err(SystemError::from)?;
                let _ = ctx
                    .timers
                    .insert("beat", Timer::once(5).unwrap())
                    .map_err(SystemError::from)?;
                let _ = ctx.timers.remove("beat");
                Err(SystemError::new("boom"))
            }),
        )
        .unwrap();
    let error = runtime.step().unwrap_err();
    assert!(matches!(error, SceneRuntimeError::SystemFailed { .. }));
    assert_eq!(runtime.timers(), &before);
    assert_eq!(runtime.timers().get("beat").unwrap().elapsed_ns(), 10);
    assert_eq!(runtime.timers().get("beat").unwrap().times_finished(), 0);
    assert!(!runtime.timers().contains("intruder"));

    // After disabling the failing system, ticks resume from the restored state.
    runtime
        .schedule_mut()
        .set_enabled("mutate-and-fail", false)
        .unwrap();
    runtime.step().unwrap();
    assert_eq!(runtime.timers().get("beat").unwrap().elapsed_ns(), 0);
    assert_eq!(runtime.timers().get("beat").unwrap().times_finished(), 1);
}

#[test]
fn runtime_timers_tick_without_systems_and_through_advance() {
    let mut runtime = SceneRuntime::new(Scene::new(), 10).unwrap();
    runtime
        .timers_mut()
        .insert("a", Timer::repeating(10).unwrap())
        .unwrap();
    runtime
        .timers_mut()
        .insert("b", Timer::once(25).unwrap())
        .unwrap();
    let report = runtime.advance(35, 5).unwrap();
    assert_eq!(report.steps_run, 3);
    assert_eq!(report.dropped_steps, 0);
    assert_eq!(report.accumulator_ns, 5);
    assert_eq!(report.last.unwrap().systems_run, 0);
    let a = runtime.timers().get("a").unwrap();
    assert_eq!(a.times_finished(), 3);
    assert_eq!(a.elapsed_ns(), 0);
    let b = runtime.timers().get("b").unwrap();
    assert!(b.is_finished());
    assert_eq!(b.times_finished(), 1);
    assert_eq!(b.total_elapsed_ns(), 30);
}

#[test]
fn runtime_timers_mutations_between_steps_take_effect() {
    let mut runtime = SceneRuntime::new(Scene::new(), 100).unwrap();
    runtime.step().unwrap();
    runtime
        .timers_mut()
        .insert("added", Timer::repeating(100).unwrap())
        .unwrap();
    runtime.step().unwrap();
    assert_eq!(runtime.timers().get("added").unwrap().times_finished(), 1);
    assert_eq!(runtime.timers().get("added").unwrap().elapsed_ns(), 0);

    assert!(runtime.timers_mut().remove("added").is_some());
    runtime.step().unwrap();
    assert!(runtime.timers().is_empty());

    runtime
        .timers_mut()
        .insert("paused", {
            let mut timer = Timer::once(100).unwrap();
            timer.pause();
            timer
        })
        .unwrap();
    runtime.step().unwrap();
    assert_eq!(
        runtime.timers().get("paused").unwrap().total_elapsed_ns(),
        0
    );
    assert!(!runtime.timers().get("paused").unwrap().is_finished());
}
