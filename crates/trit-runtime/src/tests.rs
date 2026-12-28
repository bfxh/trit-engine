//! Unit tests for `lib.rs`.

use super::*;
use trit_latency::{Stage, TraceError};
use trit_view_adapter::{HashBackend, InputKind, PointerSample, SceneFrame, ViewError};
use trit_world::{Aabb, Capsule};

fn graph() -> FrameGraph {
    let mut frames = FrameGraph::new();
    let universe = frames
        .add_root("Universe", FrameKind::Universe)
        .expect("root");
    let sol = frames
        .add_child(
            universe,
            "Sol",
            FrameKind::StarSystem,
            FrameTransform::from_translation(Vec3Mm::ZERO),
        )
        .expect("sol");
    let terra = frames
        .add_child(
            sol,
            "Terra",
            FrameKind::Planet,
            FrameTransform::from_translation(Vec3Mm::new(149_597_870_700_000, 0, 0)),
        )
        .expect("terra");
    frames
        .add_child(
            terra,
            "Terra.Landing",
            FrameKind::LandingZone,
            FrameTransform::from_translation(Vec3Mm::new(0, 6_371_000_000, 0)),
        )
        .expect("landing");
    frames
}

fn camera_pos(frames: &FrameGraph) -> WorldPos {
    let landing = frames
        .iter()
        .find(|frame| frame.name() == "Terra.Landing")
        .expect("landing");
    WorldPos::new(landing.id(), Vec3Mm::new(10_000, 0, 0))
}

fn instances() -> Vec<InstanceSpec> {
    Vec::new()
}

#[test]
fn owned_instances_carry_exact_shapes_for_bodies_and_statics() {
    let frames = graph();
    let camera = camera_pos(&frames);
    let mut world = World::new(1_000);
    let body = world.spawn_capsule_filtered(
        1,
        [0, 16_000, 0],
        Capsule::new(4_000, 12_000),
        [0, 0, 0],
        1,
        1,
        u16::MAX,
    );
    world.add_static_asset(1, Aabb::new([-20_000, -500, -500], [20_000, 500, 500]), 9);
    world.add_static_capsule_asset(1, [0, 30_000, 0], Capsule::new(1_500, 2_500), 10);
    let runtime = Runtime::new(frames, camera, 0.022, 89.0).with_world(world);

    let specs = runtime.owned_instances(0);
    let body_spec = specs.iter().find(|spec| spec.id == body).expect("body");
    assert_eq!(
        body_spec.shape,
        Some(ShapeSpec::Capsule {
            radius_mm: 4_000,
            half_height_mm: 12_000,
        })
    );
    let wall = specs
        .iter()
        .find(|spec| {
            spec.shape
                == Some(ShapeSpec::Box {
                    half_mm: [20_000, 500, 500],
                })
        })
        .expect("static box");
    assert_eq!(wall.asset, 9);
    let capsule = specs
        .iter()
        .find(|spec| {
            spec.shape
                == Some(ShapeSpec::Capsule {
                    radius_mm: 1_500,
                    half_height_mm: 2_500,
                })
        })
        .expect("static capsule");
    assert_eq!(capsule.asset, 10);
}

#[test]
fn owned_instances_carry_a_sphere_rotation_and_its_previous_sample() {
    let frames = graph();
    let camera = camera_pos(&frames);
    let mut world = World::new(1_000);
    let body = world.spawn_capsule_filtered(
        1,
        [0, 16_000, 0],
        Capsule::new(4_000, 0),
        [0; 3],
        1,
        1,
        u16::MAX,
    );
    assert!(world.set_body_spin(1, body, [0, 0, 5_000]));
    world.tick(100_000_000);
    let expected = world.zone(1).unwrap().body(body).unwrap();
    let orientation = expected.orientation_q30;
    let previous = expected.prev_orientation_q30;

    let runtime = Runtime::new(frames, camera, 0.022, 89.0).with_world(world);
    let specs = runtime.owned_instances(0);
    let spec = specs.iter().find(|spec| spec.id == body).expect("sphere");

    assert_eq!(spec.rotation_q30, Some(orientation));
    assert_eq!(spec.prev_rotation_q30, Some(previous));
    assert_ne!(orientation, previous, "the tick must produce a new sample");
}

#[test]
fn owned_instances_include_oriented_cloth_patches() {
    let frames = graph();
    let camera = camera_pos(&frames);
    let mut world = World::new(1_000);
    world.add_static(1, Aabb::new([-500, -500, -500], [500, -100, 500]));
    let mut runtime = Runtime::new(frames, camera, 0.022, 89.0).with_world(world);
    let scene_id = runtime.active_scene().expect("active scene");
    assert!(runtime.attach_cloth(scene_id));
    let spec = ClothSpec {
        res: 3,
        side_mm: 200,
        height_mm: 500,
        iterations: 2,
        dt_ns: 3_333_333,
        gravity_mm_s2: 9_810,
        pin_row: true,
    };
    trit_cloth::spawn_cloth(
        runtime.cloth_scene_mut(scene_id).expect("cloth scene"),
        &spec,
    )
    .expect("spawn cloth");
    let mut backend = HashBackend::default();
    runtime
        .advance_owned_dt(&mut backend, 10_000_000)
        .expect("first fixed step builds cloth sims");

    let specs = runtime.owned_instances(42);
    let patches: Vec<_> = specs
        .iter()
        .filter(|instance| instance.id & (1u64 << 62) != 0)
        .collect();
    assert_eq!(patches.len(), 8, "a res=3 grid has 8 surface triangles");
    for patch in &patches {
        assert_eq!(patch.asset, 42);
        assert!(patch.id & (1u64 << 63) == 0, "patch ids are not statics");
        assert!(matches!(
            patch.shape,
            Some(ShapeSpec::Box { half_mm })
                if half_mm[0] > 0 && half_mm[1] == 1 && half_mm[2] > 0
        ));
        assert!(
            patch.rotation_q30.is_some(),
            "cloth patch carries an orientation"
        );
    }
    assert_eq!(
        runtime.cloth_render_instances(scene_id, 42).len(),
        patches.len()
    );
    assert!(
        !specs
            .iter()
            .any(|instance| { instance.id & (1u64 << 63) == 0 && instance.id & (1u64 << 62) == 0 }),
        "derived cloth proxies stay out of the rendered body list"
    );
}

fn key_event(frame_id: u64, text: &str) -> trit_view_adapter::InputEvent {
    trit_view_adapter::InputEvent {
        frame_id,
        kind: InputKind::Key,
        hit: None,
        text: Some(text.to_string()),
    }
}

#[test]
fn rendering_off_keeps_the_ticks_and_never_submits() {
    let frames = graph();
    let camera = camera_pos(&frames);
    let mut runtime = Runtime::new(frames, camera, 0.022, 89.0).with_fixed_step_ns(10_000_000);
    let mut backend = HashBackend::default();
    let clear = [0.0, 0.0, 0.0, 1.0];

    for _ in 0..10 {
        let out = runtime
            .frame_with_dt(&mut backend, &[], clear, 10_000_000, |_, _| {})
            .expect("frame")
            .expect("rendered");
        assert_eq!(out.steps, 1);
    }
    assert_eq!(backend.submits(), 10);
    assert_eq!(runtime.tick_count(), 10);

    // Rendering off: ticks keep coming, nothing reaches the backend.
    assert!(runtime.set_render_enabled(false));
    assert!(!runtime.set_render_enabled(false), "already off");
    for _ in 0..10 {
        let out = runtime
            .frame_with_dt(&mut backend, &[], clear, 10_000_000, |_, _| {})
            .expect("frame");
        assert!(out.is_none(), "a skipped frame has no output");
    }
    assert_eq!(backend.submits(), 10);
    assert_eq!(runtime.tick_count(), 20, "logic kept running");
    assert_eq!(runtime.skipped_frames(), 10);
    assert_eq!(runtime.rendered_frames(), 10);
    assert_eq!(runtime.dropped_steps(), 0);

    // Back on: the next frame draws again, and skipped frames are not in the
    // latency report.
    assert!(runtime.set_render_enabled(true));
    runtime
        .frame_with_dt(&mut backend, &[], clear, 10_000_000, |_, _| {})
        .expect("frame")
        .expect("rendered");
    assert_eq!(backend.submits(), 11);
    assert_eq!(runtime.tick_count(), 21);
    assert_eq!(runtime.report().frames, 11);
}

#[test]
fn a_logic_only_frame_still_latches_the_pointer() {
    let frames = graph();
    let camera = camera_pos(&frames);
    let mut runtime = Runtime::new(frames, camera, 0.2, 89.0).with_rendering(false);
    let mut backend = HashBackend::default().with_pointer(PointerSample::new(1, 50.0, 0.0));

    let outcome = runtime
        .advance_with_dt(&mut backend, 10_000_000, |_, _| {})
        .expect("advance");
    assert!(
        (outcome.pose.yaw_deg - 10.0).abs() < 1e-4,
        "{:?}",
        outcome.pose
    );
    assert_eq!(outcome.frame_id, 0);
    assert_eq!(outcome.tick, Tick(0));
    assert_eq!(runtime.drive().pose().yaw_deg, outcome.pose.yaw_deg);
}

#[test]
fn input_events_reach_the_first_step_and_are_drained_once() {
    let frames = graph();
    let camera = camera_pos(&frames);
    let mut runtime = Runtime::new(frames, camera, 0.022, 89.0).with_fixed_step_ns(10_000_000);
    let mut backend = HashBackend::with_inputs(vec![key_event(0, "Space"), key_event(0, "W")]);
    let mut per_step: Vec<usize> = Vec::new();

    let outcome = runtime
        .run_frame_with_dt(
            &mut backend,
            &[],
            [0.0, 0.0, 0.0, 1.0],
            20_000_000,
            |_, step| {
                per_step.push(step.events.len());
            },
        )
        .expect("frame");
    // Two steps in the frame, but the key press belongs to the first only.
    assert_eq!(outcome.steps, 2);
    assert_eq!(per_step, vec![2, 0]);

    // Drained: the next frame sees nothing, even though it runs a step.
    runtime
        .run_frame_with_dt(
            &mut backend,
            &[],
            [0.0, 0.0, 0.0, 1.0],
            10_000_000,
            |_, step| {
                per_step.push(step.events.len());
            },
        )
        .expect("frame");
    assert_eq!(per_step, vec![2, 0, 0]);
    assert!(backend.drain_input().is_empty());
}

#[test]
fn variable_step_delivers_the_frame_events() {
    let frames = graph();
    let camera = camera_pos(&frames);
    let mut runtime = Runtime::new(frames, camera, 0.022, 89.0);
    let mut backend = HashBackend::with_inputs(vec![key_event(3, "E")]);
    let mut seen: Vec<(u64, Option<String>)> = Vec::new();

    runtime
        .run_frame_with_dt(
            &mut backend,
            &[],
            [0.0, 0.0, 0.0, 1.0],
            7_000_000,
            |_, step| {
                for event in step.events {
                    seen.push((event.frame_id, event.text.clone()));
                }
            },
        )
        .expect("frame");
    assert_eq!(seen, vec![(3, Some("E".to_string()))]);
}

#[test]
fn fixed_step_runs_one_step_per_step_interval() {
    let frames = graph();
    let camera = camera_pos(&frames);
    let mut runtime = Runtime::new(frames, camera, 0.022, 89.0).with_fixed_step_ns(10_000_000);
    let mut backend = HashBackend::default();
    let mut seen = Vec::new();

    for _ in 0..5 {
        let outcome = runtime
            .run_frame_with_dt(
                &mut backend,
                &[],
                [0.0, 0.0, 0.0, 1.0],
                10_000_000,
                |_, step| {
                    seen.push((step.tick, step.dt_ns));
                },
            )
            .expect("frame");
        assert_eq!(outcome.steps, 1);
        assert!(outcome.alpha < 1e-6);
    }
    assert_eq!(seen.len(), 5);
    assert_eq!(seen[4], (Tick(4), 10_000_000));
    assert_eq!(runtime.tick_count(), 5);
}

#[test]
fn a_long_frame_runs_the_steps_it_owes_and_keeps_the_remainder() {
    let frames = graph();
    let camera = camera_pos(&frames);
    let mut runtime = Runtime::new(frames, camera, 0.022, 89.0).with_fixed_step_ns(10_000_000);
    let mut backend = HashBackend::default();
    let mut dts = Vec::new();

    let outcome = runtime
        .run_frame_with_dt(
            &mut backend,
            &[],
            [0.0, 0.0, 0.0, 1.0],
            25_000_000,
            |_, step| {
                dts.push(step.dt_ns);
            },
        )
        .expect("25 ms frame");
    assert_eq!(outcome.steps, 2);
    assert!((outcome.alpha - 0.5).abs() < 1e-6);
    assert_eq!(dts, vec![10_000_000, 10_000_000]);

    // 5 ms more completes the third step, and nothing is left over.
    let outcome = runtime
        .run_frame_with_dt(
            &mut backend,
            &[],
            [0.0, 0.0, 0.0, 1.0],
            5_000_000,
            |_, _| {},
        )
        .expect("5 ms frame");
    assert_eq!(outcome.steps, 1);
    assert!(outcome.alpha < 1e-6);
    assert_eq!(runtime.tick_count(), 3);
}

#[test]
fn a_stall_is_capped_and_the_backlog_is_dropped() {
    let frames = graph();
    let camera = camera_pos(&frames);
    let mut runtime = Runtime::new(frames, camera, 0.022, 89.0)
        .with_fixed_step_ns(10_000_000)
        .with_max_steps(4);
    let mut backend = HashBackend::default();

    // One second of stall at a 10 ms step owes 100 steps; four run, 96 drop.
    let outcome = runtime
        .run_frame_with_dt(
            &mut backend,
            &[],
            [0.0, 0.0, 0.0, 1.0],
            1_000_000_000,
            |_, _| {},
        )
        .expect("stalled frame");
    assert_eq!(outcome.steps, 4);
    assert_eq!(runtime.dropped_steps(), 96);
    assert!(outcome.alpha < 1e-6);
    assert_eq!(runtime.tick_count(), 4);
}

#[test]
fn variable_step_passes_the_frame_delta() {
    let frames = graph();
    let camera = camera_pos(&frames);
    let mut runtime = Runtime::new(frames, camera, 0.022, 89.0);
    let mut backend = HashBackend::default();
    let mut seen = Vec::new();

    let outcome = runtime
        .run_frame_with_dt(
            &mut backend,
            &[],
            [0.0, 0.0, 0.0, 1.0],
            7_000_000,
            |_, step| {
                seen.push((step.tick, step.dt_ns));
            },
        )
        .expect("frame");
    assert_eq!(outcome.steps, 1);
    assert_eq!(outcome.alpha, 0.0);
    assert_eq!(seen[0], (Tick(0), 7_000_000));
    assert_eq!(runtime.step_ns(), None);
}

#[test]
fn a_few_microseconds_of_device_skew_does_not_reject_the_frame() {
    let frames = graph();
    let camera = camera_pos(&frames);
    let mut runtime = Runtime::new(frames, camera, 0.022, 89.0);
    let mut backend = HashBackend::default();

    // Device clock runs 30 us ahead of the loop axis.
    let stamp = runtime.host_ns_now() + 30_000;
    backend = backend.with_pointer(PointerSample::new(stamp, 1.0, 0.0));
    let outcome = runtime
        .run_frame(&mut backend, &instances(), [0.0, 0.0, 0.0, 1.0])
        .expect("skew inside the tolerance is clamped, not rejected");
    outcome.trace.validate().expect("valid trace");
    assert!(outcome.trace.latch_age() < 1_000_000);

    // A real desync is still an error.
    let stamp = runtime.host_ns_now() + 10_000_000;
    backend = backend.with_pointer(PointerSample::new(stamp, 1.0, 0.0));
    let error = runtime
        .run_frame(&mut backend, &instances(), [0.0, 0.0, 0.0, 1.0])
        .unwrap_err();
    assert!(matches!(
        error,
        RuntimeError::Trace(TraceError::SampleAfterSubmit { .. })
    ));
}

#[test]
fn coalescing_keeps_every_delta_and_the_newest_timestamp() {
    let first = PointerSample::new(1_000, 1.5, -0.5);
    let folded = coalesce_pointer(None, first);
    assert_eq!(folded, first);

    let second = PointerSample::new(1_500, 2.0, 1.0);
    let folded = coalesce_pointer(Some(folded), second);
    assert_eq!(folded.sample_ns, 1_500);
    assert_eq!((folded.dx_px, folded.dy_px), (3.5, 0.5));

    // Out-of-order delivery still keeps the later timestamp, so `apply` does
    // not mistake the folded sample for a replay.
    let folded = coalesce_pointer(Some(folded), PointerSample::new(1_200, 1.0, 0.0));
    assert_eq!(folded.sample_ns, 1_500);
    assert_eq!((folded.dx_px, folded.dy_px), (4.5, 0.5));
}

#[test]
fn the_game_tick_moves_the_camera_the_frame_renders_from() {
    let frames = graph();
    let camera = camera_pos(&frames);
    let mut runtime = Runtime::new(frames, camera, 0.022, 89.0);
    let mut backend = HashBackend::default();

    let outcome = runtime
        .run_frame_with(
            &mut backend,
            &instances(),
            [0.0, 0.0, 0.0, 1.0],
            |camera, _step| {
                camera.local_mm = Vec3Mm::new(11_000, 0, 0);
            },
        )
        .expect("frame");
    // The tick runs before the snapshot, so this frame already renders from
    // the moved camera rather than the previous frame's.
    assert_eq!(runtime.camera().local_mm, Vec3Mm::new(11_000, 0, 0));
    assert!(outcome.trace.stage(Stage::Sim) > 0);
}

#[test]
fn a_frame_produces_a_valid_trace_and_advances_the_tick() {
    let frames = graph();
    let camera = camera_pos(&frames);
    let mut runtime = Runtime::new(frames, camera, 0.022, 89.0);
    let mut backend = HashBackend::default();

    let first = runtime
        .run_frame(&mut backend, &instances(), [0.0, 0.0, 0.0, 1.0])
        .expect("frame");
    assert_eq!(first.trace.frame_id(), 0);
    assert_eq!(first.output.frame_id, 0);
    first.trace.validate().expect("valid trace");

    let second = runtime
        .run_frame(&mut backend, &instances(), [0.0, 0.0, 0.0, 1.0])
        .expect("frame");
    assert_eq!(second.trace.frame_id(), 1);
    assert_eq!(runtime.traces().len(), 2);
}

#[test]
fn the_loop_marks_input_with_the_sample_timestamp_not_the_poll_time() {
    let frames = graph();
    let camera = camera_pos(&frames);
    let mut runtime = Runtime::new(frames, camera, 0.022, 89.0);
    // A sample stamped 5 ms in the past must show up as input age, not zero.
    let now = runtime.clock_host_ns_for_test();
    let sample = PointerSample::new(now.saturating_sub(5_000_000), 10.0, 0.0);
    let mut backend = HashBackend::default().with_pointer(sample);

    let outcome = runtime
        .run_frame(&mut backend, &instances(), [0.0, 0.0, 0.0, 1.0])
        .expect("frame");
    assert_eq!(outcome.sample.map(|s| s.sample_ns), Some(sample.sample_ns));
    assert_eq!(outcome.trace.at(Marker::Input), sample.sample_ns);
    // The pose latched is the one this sample produced.
    assert!((outcome.pose.yaw_deg - 10.0 * 0.022).abs() < 1e-4);
}

#[test]
fn smoothing_changes_the_latched_pose_and_not_the_pipeline() {
    let frames = graph();
    let camera = camera_pos(&frames);
    let mut plain = Runtime::new(frames, camera, 0.022, 89.0);
    let frames = graph();
    let camera = camera_pos(&frames);
    let mut smoothed = Runtime::new(frames, camera, 0.022, 89.0).with_smoothing(0.5);

    let mut backend_a = HashBackend::default();
    let mut backend_b = HashBackend::default();
    for _ in 0..60 {
        // Same wall-clock stamp for both loops: the pipeline must not depend
        // on whether the filter is on. A tight loop can produce duplicate
        // stamps on a coarse clock; `apply` rejects those for both alike.
        let sample = PointerSample::new(plain.clock_host_ns_for_test(), 1.0, 0.0);
        backend_a = backend_a.with_pointer(sample);
        backend_b = backend_b.with_pointer(sample);
        plain
            .run_frame(&mut backend_a, &instances(), [0.0, 0.0, 0.0, 1.0])
            .expect("plain");
        smoothed
            .run_frame(&mut backend_b, &instances(), [0.0, 0.0, 0.0, 1.0])
            .expect("smoothed");
    }
    assert_eq!(plain.report().frames, smoothed.report().frames);
    // The queue stage is a property of the loop/policy, not of the filter.
    assert_eq!(plain.policy(), smoothed.policy());

    // One frame, one 10 px report: the first sample has no predecessor, so
    // the filter uses one reference frame of dt and `alpha = 0.5` means the
    // latched pose is exactly half the aim. Deterministic on any clock.
    let frames = graph();
    let camera = camera_pos(&frames);
    let mut fresh = Runtime::new(frames, camera, 0.022, 89.0).with_smoothing(0.5);
    let mut backend = HashBackend::default();
    backend = backend.with_pointer(PointerSample::new(fresh.host_ns_now(), 10.0, 0.0));
    let outcome = fresh
        .run_frame(&mut backend, &instances(), [0.0, 0.0, 0.0, 1.0])
        .expect("frame");
    assert!((fresh.drive().yaw_target_deg() - 0.22).abs() < 1e-4);
    assert!((outcome.pose.yaw_deg - 0.11).abs() < 1e-4);
}

/// Backend that keeps the last submitted frame, for tests that need to see
/// what the renderer would have received.
#[derive(Debug, Default)]
struct Recording {
    last: Option<SceneFrame>,
}

impl ViewBackend for Recording {
    fn submit(&mut self, frame: &SceneFrame) -> Result<FrameOutput, ViewError> {
        self.last = Some(frame.clone());
        Ok(FrameOutput {
            frame_id: frame.frame_id,
            width: 1,
            height: 1,
            pixels_hash: 0,
            hits: Vec::new(),
        })
    }
}

fn spec_at(position: WorldPos) -> InstanceSpec {
    InstanceSpec {
        id: 7,
        asset: 9,
        position,
        prev_position: None,
        rotation_q30: None,
        prev_rotation_q30: None,
        shape: None,
        flags: 0,
    }
}

/// Runs `frames` frames of `dt_ns` against a `step_ns` world where every step
/// walks the camera `walk_mm` along x, and returns the last outcome.
fn walk(
    step_ns: u64,
    dt_ns: u64,
    frames: usize,
    walk_mm: i64,
    tween: bool,
) -> (FrameOutcome, Option<SceneFrame>) {
    walk_with(step_ns, dt_ns, frames, walk_mm, tween, false)
}

fn walk_with(
    step_ns: u64,
    dt_ns: u64,
    frames: usize,
    walk_mm: i64,
    tween: bool,
    extrapolate: bool,
) -> (FrameOutcome, Option<SceneFrame>) {
    let graph = graph();
    let camera = camera_pos(&graph); // Terra.Landing, x = 10_000 mm
                                     // Static instance standing where the camera starts: its camera-relative
                                     // transform is then exactly minus the camera offset.
    let instance = spec_at(camera);
    let mut runtime = Runtime::new(graph, camera, 0.022, 89.0)
        .with_fixed_step_ns(step_ns)
        .with_position_interpolation(tween)
        .with_camera_extrapolation(extrapolate);
    let mut backend = Recording::default();
    let mut outcome = None;
    for _ in 0..frames {
        outcome = Some(
            runtime
                .run_frame_with_dt(
                    &mut backend,
                    std::slice::from_ref(&instance),
                    [0.0, 0.0, 0.0, 1.0],
                    dt_ns,
                    |camera, _| camera.local_mm.x += walk_mm,
                )
                .expect("frame"),
        );
    }
    (outcome.expect("at least one frame"), backend.last)
}

#[test]
fn camera_position_follows_the_render_alpha() {
    // 50 ms frames against a 100 ms step: frame 1 runs no step (alpha 0.5),
    // frame 2 runs one (alpha 0.0), frame 3 sits at alpha 0.5 between the two
    // step positions.
    let (outcome, frame) = walk(100_000_000, 50_000_000, 3, 12_000, true);
    assert!((outcome.alpha - 0.5).abs() < 1e-6);
    assert_eq!(outcome.steps, 0);
    assert_eq!(outcome.render_camera.local_mm.x, 16_000);
    // The instance did not move: what the renderer sees is exactly the
    // interpolated camera offset, so the world does not slide under it.
    let frame = frame.expect("frame");
    let relative = frame.snapshot.instances[0].transform_m[0];
    assert!((relative + 6.0).abs() < 1e-6, "relative {relative}");
}

#[test]
fn extrapolated_camera_runs_ahead_of_the_last_step() {
    // Same three frames as above: alpha 0.5 between 10 m and 22 m.
    // Interpolation shows 16 m (one step behind); extrapolation shows
    // 22 m + 0.5 * 12 m = 28 m, which is where the camera will be when the
    // display actually reaches this frame.
    let (outcome, frame) = walk_with(100_000_000, 50_000_000, 3, 12_000, true, true);
    assert!((outcome.alpha - 0.5).abs() < 1e-6);
    assert_eq!(outcome.render_camera.local_mm.x, 28_000);
    // Instances stay camera-relative: the same static cube now sits 12 mm
    // further away than it does with interpolation (18 m vs 6 m? no: 16 -> 6,
    // 28 -> -6), because the origin moved forward.
    let relative = frame.expect("frame").snapshot.instances[0].transform_m[0];
    assert!((relative + 18.0).abs() < 1e-6, "relative {relative}");
}

#[test]
fn extrapolation_is_ignored_without_interpolation() {
    // No previous step, nothing to extrapolate along: the stepped camera wins.
    let (outcome, _) = walk_with(100_000_000, 50_000_000, 3, 12_000, false, true);
    assert_eq!(outcome.render_camera.local_mm.x, 22_000);
}

#[test]
fn extrapolation_refuses_to_cross_a_frame_change() {
    let frame_a = FrameId::new(1);
    let frame_b = FrameId::new(2);
    let prev = WorldPos::new(frame_a, Vec3Mm::new(1_000, 0, 0));
    let now = WorldPos::new(frame_b, Vec3Mm::new(2_000, 0, 0));
    assert_eq!(extrapolate_world_pos(prev, now, 0.5), now);
    // And the ordinary guards.
    let prev = WorldPos::new(frame_a, Vec3Mm::new(1_000, 0, 0));
    let now = WorldPos::new(frame_a, Vec3Mm::new(2_000, 0, 0));
    assert_eq!(extrapolate_world_pos(prev, now, 0.0), now);
    assert_eq!(extrapolate_world_pos(prev, now, 1.0), now);
    assert_eq!(extrapolate_world_pos(prev, now, f32::NAN), now);
    assert_eq!(
        extrapolate_world_pos(prev, now, 0.25).local_mm.x,
        2_250,
        "one quarter of the last step ahead"
    );
}

#[test]
fn stepped_camera_is_the_reference_without_interpolation() {
    let (outcome, frame) = walk(100_000_000, 50_000_000, 3, 12_000, false);
    assert_eq!(outcome.render_camera.local_mm.x, 22_000);
    let relative = frame.expect("frame").snapshot.instances[0].transform_m[0];
    assert!((relative + 12.0).abs() < 1e-6, "relative {relative}");
}

#[test]
fn multi_step_frame_interpolates_from_the_step_before_the_last() {
    // 100 ms frame, 50 ms step: two steps, alpha 0. The other end of the
    // interpolation is the position after the first step, not the frame start.
    let (outcome, _) = walk(50_000_000, 100_000_000, 1, 1_000, true);
    assert_eq!(outcome.steps, 2);
    assert!(outcome.alpha < 1e-6);
    assert_eq!(outcome.render_camera.local_mm.x, 11_000);
}

#[test]
fn a_frame_without_a_step_keeps_moving_toward_the_last_step() {
    let graph = graph();
    let camera = camera_pos(&graph);
    let mut runtime = Runtime::new(graph, camera, 0.022, 89.0).with_fixed_step_ns(50_000_000);
    let mut backend = Recording::default();
    let mut run = |dt_ns: u64| {
        runtime
            .run_frame_with_dt(
                &mut backend,
                &[],
                [0.0, 0.0, 0.0, 1.0],
                dt_ns,
                |camera, _| camera.local_mm.x += 1_000,
            )
            .expect("frame")
    };
    let first = run(50_000_000);
    assert_eq!(first.steps, 1);
    assert_eq!(first.render_camera.local_mm.x, 10_000);
    let second = run(20_000_000);
    assert_eq!(second.steps, 0);
    assert!((second.alpha - 0.4).abs() < 1e-6);
    assert_eq!(second.render_camera.local_mm.x, 10_400);
}

#[test]
fn events_wait_for_a_step_instead_of_dropping() {
    let frames = graph();
    let camera = camera_pos(&frames);
    // 50 ms frames against a 100 ms step: the first frame runs no step.
    let mut runtime = Runtime::new(frames, camera, 0.022, 89.0).with_fixed_step_ns(100_000_000);
    let mut backend = HashBackend::with_inputs(vec![key_event(0, "Space")]);
    let mut applied: Vec<String> = Vec::new();
    let first = runtime
        .run_frame_with_dt(&mut backend, &[], [0.0; 4], 50_000_000, |_, step| {
            applied.extend(step.events.iter().filter_map(|event| event.text.clone()));
        })
        .expect("frame");
    assert_eq!(first.steps, 0);
    assert!(applied.is_empty(), "no step ran, nothing could be applied");
    assert_eq!(runtime.pending_events(), 1, "the press is queued, not lost");
    assert_eq!(runtime.dropped_events(), 0);

    let second = runtime
        .run_frame_with_dt(&mut backend, &[], [0.0; 4], 50_000_000, |_, step| {
            applied.extend(step.events.iter().filter_map(|event| event.text.clone()));
        })
        .expect("frame");
    assert_eq!(second.steps, 1);
    assert_eq!(applied, vec!["Space".to_string()]);
    assert_eq!(
        runtime.pending_events(),
        0,
        "handed over once, then cleared"
    );

    // Later steps of the same frame, and later frames, must not see it again.
    runtime
        .run_frame_with_dt(&mut backend, &[], [0.0; 4], 50_000_000, |_, step| {
            applied.extend(step.events.iter().filter_map(|event| event.text.clone()));
        })
        .expect("frame");
    assert_eq!(applied.len(), 1);
}

#[test]
fn queued_events_are_capped_and_counted() {
    let frames = graph();
    let camera = camera_pos(&frames);
    let mut runtime = Runtime::new(frames, camera, 0.022, 89.0).with_fixed_step_ns(100_000_000);
    let input: Vec<trit_view_adapter::InputEvent> = (0..MAX_PENDING_EVENTS + 10)
        .map(|_| key_event(0, "W"))
        .collect();
    let mut backend = HashBackend::with_inputs(input);
    let outcome = runtime
        .run_frame_with_dt(&mut backend, &[], [0.0; 4], 50_000_000, |_, _| {})
        .expect("frame");
    assert_eq!(outcome.steps, 0);
    assert_eq!(runtime.pending_events(), MAX_PENDING_EVENTS);
    assert_eq!(runtime.dropped_events(), 10);
}

#[test]
fn lerp_world_pos_respects_frames_and_alpha() {
    let graph = graph();
    let landing = graph
        .iter()
        .find(|frame| frame.name() == "Terra.Landing")
        .expect("landing")
        .id();
    let start = WorldPos::new(landing, Vec3Mm::new(0, 0, 0));
    let end = WorldPos::new(landing, Vec3Mm::new(1_000, -1_000, 3));
    assert_eq!(lerp_world_pos(start, end, 0.0).local_mm, start.local_mm);
    assert_eq!(lerp_world_pos(start, end, 1.0).local_mm, end.local_mm);
    assert_eq!(
        lerp_world_pos(start, end, 0.5).local_mm,
        Vec3Mm::new(500, -500, 2)
    );
    // Rebasing the origin between the two steps makes them incomparable.
    let rebased = WorldPos::new(FrameId::new(99), end.local_mm);
    assert_eq!(lerp_world_pos(start, rebased, 0.5), rebased);
    assert_eq!(lerp_world_pos(start, end, f32::NAN), end);
}
