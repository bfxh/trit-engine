//! Integration tests for the fixed-step accumulator and `advance`.

use std::cell::RefCell;
use std::rc::Rc;

use trit_scene::Scene;
use trit_scene_runtime::{
    AdvanceError, AdvanceReport, Events, Order, SceneRuntime, SceneRuntimeError, ScheduleError,
    SimTime, Stage, SystemContext, SystemError,
};

#[test]
fn sixty_and_hundred_twenty_hz_frames_accumulate_with_remainders() {
    const FIXED: u64 = 1_000_000;

    let mut sixty = SceneRuntime::new(Scene::new(), FIXED).unwrap();
    for _ in 0..60 {
        let report = sixty.advance(16_666_667, 20).unwrap();
        assert_eq!(report.dropped_steps, 0);
        assert!(report.steps_run > 0);
        assert!(report.accumulator_ns < FIXED);
    }
    assert_eq!(sixty.tick_count(), 1_000);
    assert_eq!(sixty.accumulator_ns(), 20);
    assert_eq!(sixty.time().elapsed_ns, 1_000 * FIXED);
    assert_eq!(sixty.dropped_steps(), 0);

    let mut hundred_twenty = SceneRuntime::new(Scene::new(), FIXED).unwrap();
    for _ in 0..120 {
        let report = hundred_twenty.advance(8_333_333, 16).unwrap();
        assert_eq!(report.dropped_steps, 0);
        assert!(report.steps_run > 0);
        assert!(report.accumulator_ns < FIXED);
    }
    assert_eq!(hundred_twenty.tick_count(), 999);
    assert_eq!(hundred_twenty.accumulator_ns(), 999_960);
    assert_eq!(hundred_twenty.dropped_steps(), 0);

    // One more 120 Hz frame crosses into the next fixed step.
    let report = hundred_twenty.advance(8_333_333, 16).unwrap();
    assert_eq!(report.steps_run, 9);
    assert_eq!(report.dropped_steps, 0);
    assert_eq!(report.accumulator_ns, 333_293);
    assert_eq!(report.last.map(|step| step.tick), Some(1_008));
    assert_eq!(hundred_twenty.tick_count(), 1_008);
    assert_eq!(hundred_twenty.accumulator_ns(), 333_293);
}

#[test]
fn sub_step_frames_accumulate_across_many_calls() {
    let mut runtime = SceneRuntime::new(Scene::new(), 100).unwrap();
    for _ in 0..9 {
        let report = runtime.advance(10, 4).unwrap();
        assert_eq!(report.steps_run, 0);
        assert_eq!(report.dropped_steps, 0);
        assert_eq!(report.last, None);
    }
    assert_eq!(runtime.accumulator_ns(), 90);
    assert_eq!(runtime.tick_count(), 0);
    let report = runtime.advance(10, 4).unwrap();
    assert_eq!(report.steps_run, 1);
    assert_eq!(report.dropped_steps, 0);
    assert_eq!(report.accumulator_ns, 0);
    assert_eq!(report.last.unwrap().tick, 1);
    assert_eq!(runtime.accumulator_ns(), 0);
    assert_eq!(runtime.tick_count(), 1);
}

#[test]
fn one_frame_can_run_multiple_steps_and_keep_remainder() {
    let mut runtime = SceneRuntime::new(Scene::new(), 100).unwrap();
    let report = runtime.advance(350, 10).unwrap();
    assert_eq!(report.steps_run, 3);
    assert_eq!(report.dropped_steps, 0);
    assert_eq!(report.accumulator_ns, 50);
    let last = report.last.unwrap();
    assert_eq!(last.tick, 3);
    assert_eq!(last.elapsed_ns, 300);
    assert_eq!(last.systems_run, 0);
    assert_eq!(last.events_emitted, 0);
    assert_eq!(last.scene_events, 0);
    assert_eq!(runtime.tick_count(), 3);
    assert_eq!(runtime.accumulator_ns(), 50);
    assert_eq!(runtime.dropped_steps(), 0);
    assert_eq!(runtime.last_report(), Some(last));

    let report = runtime.advance(50, 10).unwrap();
    assert_eq!(report.steps_run, 1);
    assert_eq!(report.dropped_steps, 0);
    assert_eq!(report.accumulator_ns, 0);
    assert_eq!(report.last.unwrap().tick, 4);
    assert_eq!(runtime.time().elapsed_ns, 400);
}

#[test]
fn max_steps_spiral_guard_drops_excess_whole_steps() {
    let mut runtime = SceneRuntime::new(Scene::new(), 100).unwrap();
    let report = runtime.advance(550, 3).unwrap();
    assert_eq!(report.steps_run, 3);
    assert_eq!(report.dropped_steps, 2);
    assert_eq!(report.accumulator_ns, 50);
    assert_eq!(report.last.unwrap().tick, 3);
    assert_eq!(runtime.tick_count(), 3);
    assert_eq!(runtime.accumulator_ns(), 50);
    assert_eq!(runtime.dropped_steps(), 2);

    // The sub-step remainder survives the guard and completes the next step.
    let report = runtime.advance(50, 3).unwrap();
    assert_eq!(report.steps_run, 1);
    assert_eq!(report.dropped_steps, 0);
    assert_eq!(report.accumulator_ns, 0);
    assert_eq!(report.last.unwrap().tick, 4);
    assert_eq!(runtime.dropped_steps(), 2);

    let report = runtime.advance(1_000, 1).unwrap();
    assert_eq!(report.steps_run, 1);
    assert_eq!(report.dropped_steps, 9);
    assert_eq!(report.accumulator_ns, 0);
    assert_eq!(report.last.unwrap().tick, 5);
    assert_eq!(runtime.tick_count(), 5);
    assert_eq!(runtime.dropped_steps(), 11);
}

#[test]
fn zero_frame_dt_and_invalid_inputs() {
    let mut runtime = SceneRuntime::new(Scene::new(), 100).unwrap();
    let report = runtime.advance(0, 4).unwrap();
    assert_eq!(
        report,
        AdvanceReport {
            steps_run: 0,
            dropped_steps: 0,
            last: None,
            accumulator_ns: 0,
        }
    );
    assert_eq!(runtime.tick_count(), 0);
    assert_eq!(runtime.last_report(), None);

    runtime.advance(150, 4).unwrap();
    let last = runtime.last_report();
    let report = runtime.advance(0, 4).unwrap();
    assert_eq!(report.steps_run, 0);
    assert_eq!(report.dropped_steps, 0);
    assert_eq!(report.last, None);
    assert_eq!(report.accumulator_ns, 50);
    assert_eq!(runtime.accumulator_ns(), 50);
    assert_eq!(runtime.tick_count(), 1);
    assert_eq!(runtime.last_report(), last);

    let error = runtime.advance(1_000, 0).unwrap_err();
    assert_eq!(error.steps_run, 0);
    assert_eq!(error.dropped_steps, 0);
    assert_eq!(error.accumulator_ns, 50);
    assert_eq!(error.error, SceneRuntimeError::InvalidMaxSteps);
    assert_eq!(runtime.accumulator_ns(), 50);
    assert_eq!(runtime.tick_count(), 1);
    assert_eq!(runtime.time().tick, 1);

    // An invalid schedule is rejected before the accumulator is touched.
    runtime
        .schedule_mut()
        .add_system_with_order(
            Stage::Update,
            "bad",
            Order::new().after("ghost"),
            Box::new(|_ctx: &mut SystemContext<'_>| -> Result<(), SystemError> { Ok(()) }),
        )
        .unwrap();
    let error = runtime.advance(500, 2).unwrap_err();
    assert!(matches!(
        error.error,
        SceneRuntimeError::Schedule(ScheduleError::UnknownSystem(_))
    ));
    assert_eq!(error.steps_run, 0);
    assert_eq!(error.dropped_steps, 0);
    assert_eq!(error.accumulator_ns, 50);
    assert_eq!(runtime.accumulator_ns(), 50);
    assert_eq!(runtime.tick_count(), 1);
}

#[test]
fn advance_failure_keeps_completed_steps_and_rolls_back_failed_one() {
    let fail_at = Rc::new(RefCell::new(Some(1u64)));
    let fail_flag = Rc::clone(&fail_at);
    let mut runtime =
        SceneRuntime::with_events(Scene::new(), 100, Events::new(16).unwrap()).unwrap();
    runtime.resources_mut().insert("runs", 0i64).unwrap();
    let calls = Rc::new(RefCell::new(Vec::<u64>::new()));
    let call_log = Rc::clone(&calls);
    runtime
        .schedule_mut()
        .add_system(
            Stage::Update,
            "worker",
            Box::new(
                move |ctx: &mut SystemContext<'_>| -> Result<(), SystemError> {
                    let tick = ctx.time.tick;
                    call_log.borrow_mut().push(tick);
                    let runs = ctx.resources.get_i64("runs").unwrap_or(0);
                    ctx.resources.insert("runs", runs + 1)?;
                    ctx.emit("worked", i64::try_from(tick).unwrap())?;
                    let _ = ctx.scene.spawn();
                    if *fail_flag.borrow() == Some(tick) {
                        return Err(SystemError::new(format!("worker failed at {tick}")));
                    }
                    Ok(())
                },
            ),
        )
        .unwrap();

    let error = runtime.advance(350, 5).unwrap_err();
    assert_eq!(error.steps_run, 1);
    assert_eq!(error.dropped_steps, 0);
    assert_eq!(error.accumulator_ns, 50);
    match &error.error {
        SceneRuntimeError::SystemFailed {
            stage,
            system,
            error,
        } => {
            assert_eq!(*stage, Stage::Update);
            assert_eq!(system, "worker");
            assert_eq!(error.message(), "worker failed at 1");
        }
        other => panic!("unexpected error: {other:?}"),
    }
    assert!(error.to_string().contains("1 completed step"));
    // Tick 2 was planned but abandoned, not dropped.
    assert_eq!(*calls.borrow(), vec![0, 1]);
    assert_eq!(runtime.tick_count(), 1);
    assert_eq!(runtime.time().elapsed_ns, 100);
    assert_eq!(runtime.resources().get_i64("runs"), Some(1));
    assert_eq!(runtime.events().len(), 1);
    assert_eq!(runtime.events().iter().next().unwrap().tick, 0);
    assert_eq!(runtime.scene().len(), 1);
    assert_eq!(runtime.scene().next_id(), 2);
    assert_eq!(runtime.last_report().map(|report| report.tick), Some(1));
    assert_eq!(runtime.accumulator_ns(), 50);
    assert_eq!(runtime.accumulator_ns(), error.accumulator_ns);
    assert_eq!(runtime.dropped_steps(), 0);

    // Clear the failure condition; the next call resumes from tick 1.
    *fail_at.borrow_mut() = None;
    let report = runtime.advance(50, 5).unwrap();
    assert_eq!(report.steps_run, 1);
    assert_eq!(report.dropped_steps, 0);
    assert_eq!(report.accumulator_ns, 0);
    assert_eq!(report.last.unwrap().tick, 2);
    assert_eq!(runtime.resources().get_i64("runs"), Some(2));
    assert_eq!(runtime.events().len(), 2);
    assert_eq!(runtime.scene().len(), 2);
}

#[test]
fn advance_failure_reports_spiral_guard_drops() {
    let mut runtime = SceneRuntime::new(Scene::new(), 100).unwrap();
    runtime
        .schedule_mut()
        .add_system(
            Stage::First,
            "ok",
            Box::new(|ctx: &mut SystemContext<'_>| -> Result<(), SystemError> {
                if ctx.time.tick == 1 {
                    return Err(SystemError::new("fail-tick-1"));
                }
                Ok(())
            }),
        )
        .unwrap();
    let error = runtime.advance(550, 2).unwrap_err();
    assert_eq!(error.steps_run, 1);
    assert_eq!(error.dropped_steps, 3);
    assert_eq!(error.accumulator_ns, 50);
    assert!(matches!(
        error.error,
        SceneRuntimeError::SystemFailed { .. }
    ));
    assert_eq!(runtime.tick_count(), 1);
    assert_eq!(runtime.time().elapsed_ns, 100);
    assert_eq!(runtime.accumulator_ns(), 50);
    assert_eq!(runtime.dropped_steps(), 3);
    assert_eq!(runtime.last_report().map(|report| report.tick), Some(1));
}

#[test]
fn advance_reports_time_overflow_without_running_steps() {
    let mut runtime = SceneRuntime::new(Scene::new(), 100).unwrap();
    runtime
        .set_time(SimTime {
            tick: u64::MAX,
            elapsed_ns: 0,
            delta_ns: 100,
            fixed_dt_ns: 100,
        })
        .unwrap();
    let ran = Rc::new(RefCell::new(0u32));
    let ran_clone = Rc::clone(&ran);
    runtime
        .schedule_mut()
        .add_system(
            Stage::Update,
            "count",
            Box::new(
                move |_ctx: &mut SystemContext<'_>| -> Result<(), SystemError> {
                    *ran_clone.borrow_mut() += 1;
                    Ok(())
                },
            ),
        )
        .unwrap();

    let error = runtime.advance(550, 2).unwrap_err();
    assert_eq!(*ran.borrow(), 0);
    assert_eq!(error.steps_run, 0);
    assert_eq!(error.dropped_steps, 3);
    assert_eq!(error.accumulator_ns, 50);
    assert_eq!(
        error.error,
        SceneRuntimeError::TimeOverflow {
            tick: u64::MAX,
            elapsed_ns: 0,
            delta_ns: 100,
        }
    );
    assert_eq!(runtime.time().tick, u64::MAX);
    assert_eq!(runtime.time().elapsed_ns, 0);
    assert_eq!(runtime.tick_count(), u64::MAX);
    assert_eq!(runtime.accumulator_ns(), 50);
    assert_eq!(runtime.dropped_steps(), 3);
    assert_eq!(runtime.last_report(), None);
}

#[test]
fn reset_accumulator_and_accessors() {
    let mut runtime = SceneRuntime::new(Scene::new(), 100).unwrap();
    let report = runtime.advance(150, 5).unwrap();
    assert_eq!(report.steps_run, 1);
    assert_eq!(report.accumulator_ns, 50);
    assert_eq!(runtime.accumulator_ns(), 50);
    assert_eq!(runtime.tick_count(), 1);

    let report = runtime.advance(1_055, 2).unwrap();
    assert_eq!(report.steps_run, 2);
    assert_eq!(report.dropped_steps, 9);
    assert_eq!(report.accumulator_ns, 5);
    assert_eq!(report.last.unwrap().tick, 3);
    assert_eq!(runtime.accumulator_ns(), 5);
    assert_eq!(runtime.dropped_steps(), 9);
    assert_eq!(runtime.tick_count(), 3);

    let before_reset = runtime.last_report();
    runtime.reset_accumulator();
    assert_eq!(runtime.accumulator_ns(), 0);
    assert_eq!(runtime.tick_count(), 3);
    assert_eq!(runtime.dropped_steps(), 9);
    assert_eq!(runtime.last_report(), before_reset);
    assert_eq!(runtime.time().elapsed_ns, 300);

    let report = runtime.advance(100, 1).unwrap();
    assert_eq!(report.steps_run, 1);
    assert_eq!(report.dropped_steps, 0);
    assert_eq!(report.accumulator_ns, 0);
    assert_eq!(runtime.tick_count(), 4);
    assert_eq!(runtime.fixed_dt_ns(), 100);
    assert_eq!(runtime.dropped_steps(), 9);
}

#[test]
fn advance_error_converts_into_runtime_error() {
    let error = AdvanceError {
        steps_run: 2,
        dropped_steps: 1,
        accumulator_ns: 7,
        error: SceneRuntimeError::InvalidMaxSteps,
    };
    assert_eq!(
        SceneRuntimeError::from(error.clone()),
        SceneRuntimeError::InvalidMaxSteps
    );
    assert!(error.to_string().contains("2 completed step"));
    assert_eq!(error.steps_run, 2);
}
