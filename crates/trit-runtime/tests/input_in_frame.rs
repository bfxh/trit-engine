//! Input as its own layer: a frame's input can come from anywhere, and the
//! renderer's device channels are not consulted when it does.
//!
//! The three claims worth testing are the ones a replay depends on: a scripted
//! source produces the same camera motion as a real device folded over the same
//! reports, events land once (not once per fixed step), and a frame that does not
//! tick cannot smuggle input across a pause.

use trit_input::{InputFrame, InputSource, QueueInput};
use trit_kernel::prelude::*;
use trit_runtime::{GameState, Runtime};
use trit_view_adapter::{HashBackend, InputEvent, InputKind, InstanceSpec};

const FRAME_NS: u64 = 1_000_000_000 / 120;
const CLEAR: [f32; 4] = [0.0, 0.0, 0.0, 1.0];
/// `Runtime::new(..., 0.022, 89.0)`: 0.022 degrees per display point.
const DEG_PER_PX: f32 = 0.022;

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

fn runtime(step_hz: f64) -> Runtime {
    let (graph, frame) = graph();
    Runtime::new(graph, WorldPos::new(frame, Vec3Mm::ZERO), DEG_PER_PX, 89.0)
        .with_fixed_step_hz(step_hz)
}

fn key(id: u64) -> InputEvent {
    InputEvent {
        frame_id: id,
        kind: InputKind::Key,
        hit: None,
        text: None,
    }
}

#[test]
fn a_thousand_hertz_script_moves_the_camera_by_the_folded_total() {
    let mut rt = runtime(120.0);
    let mut backend = HashBackend::default();
    let none: &[InstanceSpec] = &[];
    let mut queue = QueueInput::new();

    // 10 frames, 8 reports per frame, 0.5 px each — a 1 kHz device under a
    // 120 Hz loop. 80 reports total, 40 px, 0.88 degrees.
    for f in 0..10u64 {
        // Device timestamps live on the loop's own axis: stamping them into the
        // future would (correctly) fail the marker order check, because an input
        // sample cannot be newer than the frame it is submitted with.
        let t = rt.host_ns_now();
        for _ in 0..8u64 {
            queue.push_pointer(t, 0.5, 0.0);
        }
        let input = queue.poll(t);
        assert_eq!(input.pointer.expect("folded").dx_px, 4.0, "frame {f}");
        let outcome = rt
            .frame_with_input_dt(&mut backend, input, none, CLEAR, FRAME_NS, |_, _| {})
            .expect("frame")
            .expect("drawn");
        assert_eq!(outcome.steps, 1);
    }

    assert_eq!(queue.folded(), 80);
    assert!(
        (rt.drive().pose().yaw_deg - 40.0 * DEG_PER_PX).abs() < 1e-4,
        "yaw {}",
        rt.drive().pose().yaw_deg
    );
}

#[test]
fn events_land_on_the_first_step_only() {
    let mut rt = runtime(120.0);
    let mut backend = HashBackend::default();
    let none: &[InstanceSpec] = &[];
    // A 16.6 ms frame over a 120 Hz step: two steps in one frame.
    let frame_ns = 2 * (1_000_000_000 / 120);

    let mut queue = QueueInput::new();
    queue.push_event(0, key(1));
    queue.push_event(0, key(2));
    queue.push_event(0, key(3));
    let input = queue.poll(0);

    let mut per_step = Vec::new();
    let outcome = rt
        .frame_with_input_dt(&mut backend, input, none, CLEAR, frame_ns, |_, step| {
            per_step.push(step.events.len());
        })
        .expect("frame")
        .expect("drawn");
    assert_eq!(outcome.steps, 2);
    assert_eq!(per_step, vec![3, 0], "three keys, applied once");
}

#[test]
fn held_keys_reach_every_step_and_clear_on_release() {
    let mut rt = runtime(120.0);
    let mut backend = HashBackend::default();
    let none: &[InstanceSpec] = &[];
    let frame_ns = 2 * (1_000_000_000 / 120);

    let mut queue = QueueInput::new();
    queue.push_key(0, 87, true);
    let input = queue.poll(0);
    assert_eq!(input.held, vec![87]);

    let mut per_step = Vec::new();
    let outcome = rt
        .frame_with_input_dt(&mut backend, input, none, CLEAR, frame_ns, |_, step| {
            per_step.push(step.held.to_vec());
        })
        .expect("frame")
        .expect("drawn");
    assert_eq!(outcome.steps, 2, "a 16.6 ms frame over a 120 Hz step");
    assert_eq!(per_step, vec![vec![87], vec![87]], "state, not an event");

    let t = rt.host_ns_now();
    queue.push_key(t, 87, false);
    let release = queue.poll(t);
    assert!(release.held.is_empty());
    let mut seen = Vec::new();
    rt.frame_with_input_dt(&mut backend, release, none, CLEAR, FRAME_NS, |_, step| {
        seen.push(step.held.to_vec());
    })
    .expect("frame")
    .expect("drawn");
    assert_eq!(seen, vec![Vec::<u32>::new()]);
    assert!(rt.held_keys().is_empty());
}

#[test]
fn a_frame_that_does_not_tick_drops_its_input() {
    let mut rt = runtime(120.0);
    let mut backend = HashBackend::default();
    let none: &[InstanceSpec] = &[];
    rt.set_state(GameState::Paused).unwrap();

    let input = InputFrame::events(vec![key(1), key(2)]);
    assert!(rt
        .frame_with_input_dt(&mut backend, input, none, CLEAR, FRAME_NS, |_, _| {})
        .expect("paused frames are legal")
        .is_none());

    rt.set_state(GameState::Running).unwrap();
    let mut seen = 0usize;
    rt.frame_with_input_dt(
        &mut backend,
        InputFrame::none(),
        none,
        CLEAR,
        FRAME_NS,
        |_, step| seen += step.events.len(),
    )
    .expect("frame")
    .expect("drawn");
    assert_eq!(seen, 0, "paused input must not come back on resume");
    assert_eq!(rt.tick_count(), 1);
}

#[test]
fn a_frame_without_a_pointer_leaves_the_camera_alone() {
    let mut rt = runtime(120.0);
    let mut backend = HashBackend::default();
    let none: &[InstanceSpec] = &[];
    let before = rt.drive().pose();

    let input = InputFrame::events(vec![key(7)]);
    let outcome = rt
        .frame_with_input_dt(&mut backend, input, none, CLEAR, FRAME_NS, |_, _| {})
        .expect("frame")
        .expect("drawn");
    assert!(outcome.sample.is_none());
    assert!((outcome.pose.yaw_deg - before.yaw_deg).abs() < f32::EPSILON);
    assert!((outcome.pose.pitch_deg - before.pitch_deg).abs() < f32::EPSILON);
}

#[test]
fn a_source_with_nothing_queued_changes_nothing() {
    let mut rt = runtime(120.0);
    let mut backend = HashBackend::default();
    let none: &[InstanceSpec] = &[];
    let mut queue = QueueInput::new();
    let outcome = rt
        .frame_with_source(&mut backend, &mut queue, none, CLEAR, |_, _| {})
        .expect("frame")
        .expect("drawn");
    assert!(outcome.sample.is_none());
    assert_eq!(rt.tick_count(), 1);
}
