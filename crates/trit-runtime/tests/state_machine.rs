//! The game states, exercised through the loop entry a game actually calls.
//!
//! The point of the state machine is not the table — it is that `Paused` really
//! stops the world, `Headless` really keeps it running without a single submit,
//! and `Shutdown` really refuses to run another frame. Each of those is asserted
//! against the counters the loop already keeps (`tick_count`, `rendered_frames`,
//! `skipped_frames`), so a regression shows up as a number, not as a screenshot.

use trit_kernel::prelude::*;
use trit_runtime::{GameState, Runtime, RuntimeError};
use trit_view_adapter::{HashBackend, InstanceSpec};

const STEP_NS: u64 = 1_000_000_000 / 120;
const CLEAR: [f32; 4] = [0.10, 0.12, 0.16, 1.0];

fn graph() -> (FrameGraph, FrameId) {
    let mut frames = FrameGraph::new();
    let root = frames
        .add_root("Universe", FrameKind::Universe)
        .expect("root");
    let world = frames
        .add_child(
            root,
            "World",
            FrameKind::Planet,
            FrameTransform::from_translation(Vec3Mm::ZERO),
        )
        .expect("world");
    (frames, world)
}

fn runtime() -> Runtime {
    let (graph, frame) = graph();
    Runtime::new(graph, WorldPos::new(frame, Vec3Mm::ZERO), 0.022, 89.0).with_fixed_step_hz(120.0)
}

fn frames(rt: &mut Runtime, backend: &mut HashBackend, n: u32) -> Vec<bool> {
    let none: &[InstanceSpec] = &[];
    (0..n)
        .map(|_| {
            rt.frame_with_dt(backend, none, CLEAR, STEP_NS, |_, _| {})
                .expect("frame")
                .is_some()
        })
        .collect()
}

#[test]
fn paused_freezes_the_world_and_draws_nothing() {
    let mut rt = runtime();
    let mut backend = HashBackend::default();
    assert_eq!(rt.state(), GameState::Running);

    assert!(frames(&mut rt, &mut backend, 10).iter().all(|drawn| *drawn));
    assert_eq!(rt.tick_count(), 10);
    assert_eq!(rt.rendered_frames(), 10);

    assert_eq!(rt.set_state(GameState::Paused).unwrap(), GameState::Paused);
    assert!(frames(&mut rt, &mut backend, 30)
        .iter()
        .all(|drawn| !*drawn));
    assert_eq!(rt.tick_count(), 10, "paused frames must not tick");
    assert_eq!(rt.rendered_frames(), 10, "paused frames must not submit");
    assert_eq!(rt.skipped_frames(), 30);

    assert_eq!(
        rt.set_state(GameState::Running).unwrap(),
        GameState::Running
    );
    assert!(frames(&mut rt, &mut backend, 5).iter().all(|drawn| *drawn));
    assert_eq!(rt.tick_count(), 15);
    assert_eq!(rt.rendered_frames(), 15);
}

#[test]
fn headless_keeps_the_world_moving_without_pixels() {
    let mut rt = runtime();
    let mut backend = HashBackend::default();
    assert_eq!(
        rt.set_state(GameState::Headless).unwrap(),
        GameState::Headless
    );
    assert!(
        !rt.render_enabled(),
        "entering headless moves the render bit"
    );

    assert!(frames(&mut rt, &mut backend, 60)
        .iter()
        .all(|drawn| !*drawn));
    assert_eq!(rt.tick_count(), 60);
    assert_eq!(rt.rendered_frames(), 0);
    assert_eq!(rt.skipped_frames(), 60);

    assert_eq!(
        rt.set_state(GameState::Running).unwrap(),
        GameState::Running
    );
    frames(&mut rt, &mut backend, 5);
    assert_eq!(rt.tick_count(), 65);
    assert_eq!(rt.rendered_frames(), 5);
}

#[test]
fn shutdown_refuses_the_next_frame_and_cannot_be_undone() {
    let mut rt = runtime();
    let mut backend = HashBackend::default();
    rt.set_state(GameState::Shutdown).unwrap();
    let none: &[InstanceSpec] = &[];
    let err = rt
        .frame_with_dt(&mut backend, none, CLEAR, STEP_NS, |_, _| {})
        .expect_err("shutdown must refuse frames");
    assert!(
        matches!(err, RuntimeError::State(GameState::Shutdown)),
        "{err}"
    );
    assert_eq!(
        rt.set_state(GameState::Running).unwrap_err().from,
        GameState::Shutdown
    );
    assert_eq!(rt.state(), GameState::Shutdown);
}

#[test]
fn boot_is_idle_until_the_first_scene_exists() {
    let mut rt = runtime().with_state(GameState::Boot);
    assert_eq!(rt.state(), GameState::Boot);
    let mut backend = HashBackend::default();
    assert!(frames(&mut rt, &mut backend, 5).iter().all(|drawn| !*drawn));
    assert_eq!(rt.tick_count(), 0);
    assert_eq!(rt.rendered_frames(), 0);
    // Boot may not jump straight into a paused menu.
    assert!(rt.set_state(GameState::Paused).is_err());
    rt.set_state(GameState::Running).unwrap();
    assert!(frames(&mut rt, &mut backend, 3).iter().all(|drawn| *drawn));
    assert_eq!(rt.tick_count(), 3);
}

#[test]
fn a_direct_render_call_is_refused_while_paused() {
    // `run_frame_with` is the raw render path: it must not be able to tick behind
    // the state machine's back.
    let mut rt = runtime();
    let mut backend = HashBackend::default();
    rt.set_state(GameState::Paused).unwrap();
    let none: &[InstanceSpec] = &[];
    let err = rt
        .run_frame_with_dt(&mut backend, none, CLEAR, STEP_NS, |_, _| {})
        .expect_err("paused must refuse the raw path too");
    assert!(
        matches!(err, RuntimeError::State(GameState::Paused)),
        "{err}"
    );
    assert_eq!(rt.tick_count(), 0);
}
