//! `tests` for `lib.rs`, split into its own file: same tests,
//! same module path, the production file stays readable.

use super::*;
use trit_kernel::{FrameKind, FrameTransform, Vec3Mm};

fn graph() -> (FrameGraph, FrameId, FrameId) {
    let mut graph = FrameGraph::new();
    let system = graph.add_root("system", FrameKind::StarSystem).unwrap();
    let planet = graph
        .add_child(
            system,
            "planet",
            FrameKind::Planet,
            FrameTransform::from_translation(Vec3Mm::new(100_000, 0, 0)),
        )
        .unwrap();
    (graph, system, planet)
}

fn approx(actual: [f32; 3], expected: [f32; 3]) {
    for (actual, expected) in actual.into_iter().zip(expected) {
        assert!((actual - expected).abs() < 1e-5, "{actual} != {expected}");
    }
}

fn spec(planet: FrameId, prev: bool) -> InstanceSpec {
    InstanceSpec {
        id: 42,
        asset: 7,
        position: WorldPos::new(planet, Vec3Mm::new(1_000, 2_000, 3_000)),
        prev_position: prev.then(|| WorldPos::new(planet, Vec3Mm::new(-1_000, -2_000, -3_000))),
        rotation_q30: None,
        prev_rotation_q30: None,
        shape: None,
        flags: 0b101,
    }
}

#[test]
fn camera_relative_positions_use_kernel_composition() {
    let (graph, system, planet) = graph();
    let adapter = ViewAdapter::new(graph);
    let snapshot = adapter
        .build_snapshot(
            Tick(9),
            WorldPos::new(system, Vec3Mm::new(0, 0, 0)),
            CameraPose::default(),
            &[spec(planet, false)],
        )
        .unwrap();

    assert_eq!(snapshot.tick, 9);
    assert_eq!(snapshot.frame_id.get(), system.get());
    assert_eq!(snapshot.instances.len(), 1);
    approx(snapshot.instances[0].transform_m, [101.0, 2.0, 3.0]);
    assert_eq!(snapshot.instances[0].prev_transform_m, None);
}

#[test]
fn exact_shape_slot_carries_dimensions_past_the_legacy_hint_ceiling() {
    let (graph, system, planet) = graph();
    let adapter = ViewAdapter::new(graph);
    let mut boxed = spec(planet, false);
    boxed.shape = Some(ShapeSpec::Box {
        half_mm: [20_000, 500, 500],
    });
    let mut capsule = spec(planet, false);
    capsule.id = 43;
    capsule.shape = Some(ShapeSpec::Capsule {
        radius_mm: 4_000,
        half_height_mm: 12_000,
    });

    let snapshot = adapter
        .build_snapshot(
            Tick(9),
            WorldPos::new(system, Vec3Mm::ZERO),
            CameraPose::default(),
            &[boxed, capsule],
        )
        .unwrap();

    assert_eq!(
        snapshot.instances[0].shape,
        Some(ShapeView::Box {
            half_m: [20.0, 0.5, 0.5]
        })
    );
    assert_eq!(
        snapshot.instances[1].shape,
        Some(ShapeView::Capsule {
            radius_m: 4.0,
            half_height_m: 12.0
        })
    );
}

#[test]
fn invalid_shape_is_rejected_before_a_frame_is_built() {
    let (graph, system, planet) = graph();
    let adapter = ViewAdapter::new(graph);
    let mut bad = spec(planet, false);
    bad.shape = Some(ShapeSpec::Box {
        half_mm: [1_000, 0, 1_000],
    });
    let error = adapter
        .build_snapshot(
            Tick(9),
            WorldPos::new(system, Vec3Mm::ZERO),
            CameraPose::default(),
            &[bad],
        )
        .unwrap_err();
    assert!(matches!(error, AdapterError::InvalidShape(_)));
}

#[test]
fn frame_id_increments_and_interpolates_at_half_alpha() {
    let (graph, system, planet) = graph();
    let mut adapter = ViewAdapter::new(graph);
    let snapshot = adapter
        .build_snapshot(
            Tick(1),
            WorldPos::new(system, Vec3Mm::new(0, 0, 0)),
            CameraPose::default(),
            &[spec(planet, true)],
        )
        .unwrap();

    let frame = adapter
        .build_frame(
            snapshot.clone(),
            0.5,
            [0.0, 0.0, 0.0, 1.0],
            vec![UiItem {
                id: 7,
                rect: [10.0, 20.0, 30.0, 40.0],
            }],
        )
        .unwrap();
    assert_eq!(frame.frame_id, 0);
    approx(
        interpolate(&frame.snapshot.instances[0], frame.alpha),
        [100.0, 0.0, 0.0],
    );

    let next = adapter
        .build_frame(snapshot, 0.5, [0.0, 0.0, 0.0, 1.0], vec![])
        .unwrap();
    assert_eq!(next.frame_id, 1);
}

#[test]
fn golden_backend_is_deterministic_and_returns_hits() {
    let (graph, system, planet) = graph();
    let mut adapter = ViewAdapter::new(graph);
    let snapshot = adapter
        .build_snapshot(
            Tick(3),
            WorldPos::new(system, Vec3Mm::new(0, 0, 0)),
            CameraPose::default(),
            &[spec(planet, true)],
        )
        .unwrap();
    let frame = adapter
        .build_frame(
            snapshot,
            0.25,
            [0.1, 0.2, 0.3, 1.0],
            vec![UiItem {
                id: 11,
                rect: [1.0, 2.0, 3.0, 4.0],
            }],
        )
        .unwrap();

    let mut backend = HashBackend::default();
    let first = adapter.submit(&mut backend, &frame).unwrap();
    let second = adapter.submit(&mut backend, &frame).unwrap();
    assert_eq!(first, second);
    assert_eq!(first.frame_id, 0);
    assert_eq!(first.width, 640);
    assert_eq!(first.hits.len(), 1);
    assert_eq!(first.hits[0].id, 11);
}

#[test]
fn adapter_drains_routed_input_once() {
    let (graph, _, _) = graph();
    let adapter = ViewAdapter::new(graph);
    let mut backend = HashBackend::with_inputs(vec![InputEvent {
        frame_id: 5,
        kind: InputKind::Pointer,
        hit: Some(9),
        text: Some("down".to_owned()),
    }]);

    let first = adapter.drain_input(&mut backend);
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].frame_id, 5);
    assert_eq!(first[0].hit, Some(9));
    assert!(adapter.drain_input(&mut backend).is_empty());
}

#[test]
fn camera_pose_reaches_the_snapshot() {
    let (graph, system, planet) = graph();
    let adapter = ViewAdapter::new(graph);
    let pose = CameraPose::new(37.5, -12.0);
    let snapshot = adapter
        .build_snapshot(
            Tick(1),
            WorldPos::new(system, Vec3Mm::new(0, 0, 0)),
            pose,
            &[spec(planet, false)],
        )
        .unwrap();

    assert_eq!(snapshot.camera.yaw_deg, 37.5);
    assert_eq!(snapshot.camera.pitch_deg, -12.0);
    assert_eq!(snapshot.camera.fov_y_deg, 60.0);
}

#[test]
fn invalid_pose_is_rejected() {
    let (graph, system, _) = graph();
    let adapter = ViewAdapter::new(graph);
    let pose = CameraPose {
        fov_y_deg: 0.0,
        ..CameraPose::DEFAULT
    };
    let error = adapter
        .build_snapshot(Tick(1), WorldPos::new(system, Vec3Mm::ZERO), pose, &[])
        .unwrap_err();
    assert!(matches!(error, AdapterError::InvalidPose(_)));
}

#[test]
fn late_latch_replaces_rotation_without_touching_instances() {
    let (graph, system, planet) = graph();
    let mut adapter = ViewAdapter::new(graph);
    let snapshot = adapter
        .build_snapshot(
            Tick(1),
            WorldPos::new(system, Vec3Mm::ZERO),
            CameraPose::DEFAULT,
            &[spec(planet, true)],
        )
        .unwrap();
    let mut frame = adapter
        .build_frame(snapshot, 0.5, [0.0; 4], vec![])
        .unwrap();
    let before = frame.snapshot.instances[0];

    let changed =
        ViewAdapter::latch_camera_rotation(&mut frame, CameraPose::new(90.0, 5.0)).unwrap();

    assert!(changed);
    assert_eq!(frame.snapshot.camera.yaw_deg, 90.0);
    assert_eq!(frame.snapshot.camera.pitch_deg, 5.0);
    assert_eq!(frame.snapshot.instances[0], before);
    assert!(frame.validate().is_ok());

    let again = ViewAdapter::latch_camera_rotation(&mut frame, CameraPose::new(90.0, 5.0)).unwrap();
    assert!(!again);
}

#[test]
fn late_latch_rejects_non_finite_rotation() {
    let (graph, system, planet) = graph();
    let mut adapter = ViewAdapter::new(graph);
    let snapshot = adapter
        .build_snapshot(
            Tick(1),
            WorldPos::new(system, Vec3Mm::ZERO),
            CameraPose::DEFAULT,
            &[spec(planet, false)],
        )
        .unwrap();
    let mut frame = adapter
        .build_frame(snapshot, 0.0, [0.0; 4], vec![])
        .unwrap();

    let error = ViewAdapter::latch_camera_rotation(
        &mut frame,
        CameraPose {
            yaw_deg: f32::NAN,
            ..CameraPose::DEFAULT
        },
    )
    .unwrap_err();
    assert!(matches!(error, AdapterError::InvalidPose(_)));
    assert_eq!(frame.snapshot.camera.yaw_deg, 0.0);
}

#[test]
fn camera_drive_applies_sensitivity_and_clamps_pitch() {
    let mut drive = CameraDrive::new(0.1, 80.0);
    assert!(drive.apply(PointerSample::new(1, 100.0, 0.0)));
    assert!((drive.yaw_deg() - 10.0).abs() < 1e-4);
    assert_eq!(drive.pitch_deg(), 0.0);

    // dy is screen-down positive, so looking up means a negative delta.
    assert!(drive.apply(PointerSample::new(2, 0.0, -2000.0)));
    assert_eq!(drive.pitch_deg(), 80.0);

    assert!(drive.apply(PointerSample::new(3, 0.0, 4000.0)));
    assert_eq!(drive.pitch_deg(), -80.0);
}

#[test]
fn camera_drive_ignores_replayed_and_invalid_samples() {
    let mut drive = CameraDrive::new(0.1, 80.0);
    assert!(drive.apply(PointerSample::new(10, 10.0, 0.0)));
    assert!(!drive.apply(PointerSample::new(10, 10.0, 0.0)));
    assert!(!drive.apply(PointerSample::new(9, 10.0, 0.0)));
    assert!(!drive.apply(PointerSample::new(11, f32::NAN, 0.0)));
    assert!((drive.yaw_deg() - 1.0).abs() < 1e-4);
}

#[test]
fn camera_drive_smoothing_closes_half_the_gap_per_reference_frame() {
    let frame_ns = (1e9 / SMOOTHING_REFERENCE_HZ as f64) as u64;
    let mut drive = CameraDrive::new(1.0, 80.0).with_smoothing(0.5);
    assert!(drive.apply(PointerSample::new(1, 10.0, 0.0)));
    assert!(
        (drive.yaw_deg() - 5.0).abs() < 0.02,
        "first sample should land halfway, got {}",
        drive.yaw_deg()
    );
    assert!((drive.yaw_target_deg() - 10.0).abs() < 1e-4);

    assert!(drive.apply(PointerSample::new(1 + frame_ns, 0.0, 0.0)));
    assert!(
        (drive.yaw_deg() - 7.5).abs() < 0.05,
        "one frame later should be at 7.5, got {}",
        drive.yaw_deg()
    );

    // alpha = 1 is the identity: no lag, same as before smoothing existed.
    let mut plain = CameraDrive::new(1.0, 80.0).with_smoothing(1.0);
    assert!(plain.apply(PointerSample::new(1, 10.0, 0.0)));
    assert!((plain.yaw_deg() - 10.0).abs() < 1e-4);
}

#[test]
fn smoothing_is_time_correct_at_any_sample_rate() {
    // The same 0.25 px/ms sweep, reported at 1 kHz and at 250 Hz, must reach
    // the same pose: alpha is per reference frame, the filter converts by dt.
    let mut fast = CameraDrive::new(1.0, 89.0).with_smoothing(0.5);
    let mut slow = CameraDrive::new(1.0, 89.0).with_smoothing(0.5);
    for i in 1..=200 {
        fast.apply(PointerSample::new(i * 1_000_000, 0.25, 0.0));
    }
    for i in 1..=50 {
        slow.apply(PointerSample::new(i * 4_000_000, 1.0, 0.0));
    }
    assert!(
        (fast.yaw_deg() - slow.yaw_deg()).abs() < 0.5,
        "{} vs {}",
        fast.yaw_deg(),
        slow.yaw_deg()
    );
    // 50 deg of target, one time constant (12.1 ms) of lag at 0.25 deg/ms.
    assert!((fast.yaw_target_deg() - 50.0).abs() < 1e-3);
    assert!((fast.yaw_target_deg() - fast.yaw_deg() - 3.0).abs() < 0.6);
}

#[test]
fn camera_drive_smoothing_costs_the_documented_tracking_lag() {
    // §5.13: the runtime steps by dt, so it pays tau = 12.0 ms at a=0.5,
    // not the 8.3 ms of a filter that steps once per frame.
    let mut drive = CameraDrive::new(0.022, 89.0).with_smoothing(0.5);
    for i in 1..=500 {
        drive.apply(PointerSample::new(i * 1_000_000, 1.0, 0.0));
    }
    let lag_ms = (drive.yaw_target_deg() - drive.yaw_deg()) / 0.022;
    assert!((lag_ms - 12.0).abs() < 1.0, "runtime lag {lag_ms} ms");

    // And the runtime must agree with the continuous-time model that priced
    // it (the per-frame recursion is the cheaper abstract one).
    let model_ms =
        crate::camera_feel::tracking_lag_continuous_ms(crate::camera_feel::Filter::Ema {
            alpha: 0.5,
        });
    assert!(
        (lag_ms - model_ms).abs() < 1.0,
        "runtime {lag_ms} ms vs model {model_ms} ms"
    );
}

#[test]
fn camera_drive_wraps_yaw() {
    let mut drive = CameraDrive::new(1.0, 80.0);
    assert!(drive.apply(PointerSample::new(1, 200.0, 0.0)));
    assert!((drive.yaw_deg() + 160.0).abs() < 1e-3);
    assert!(drive.apply(PointerSample::new(2, 200.0, 0.0)));
    assert!(drive.yaw_deg() < 180.0 && drive.yaw_deg() >= -180.0);
    assert!((drive.yaw_deg() - 40.0).abs() < 1e-3);
}

#[test]
fn poll_camera_reads_the_backend_sample() {
    let (graph, _, _) = graph();
    let adapter = ViewAdapter::new(graph);
    let backend = HashBackend::default().with_pointer(PointerSample::new(7, 50.0, -25.0));
    let mut drive = CameraDrive::new(0.2, 80.0);

    let poll = adapter.poll_camera(&backend, &mut drive);
    assert!((poll.pose.yaw_deg - 10.0).abs() < 1e-4);
    assert!((poll.pose.pitch_deg - 5.0).abs() < 1e-4);
    // The consumed sample is handed back so the frame can mark its timestamp.
    assert_eq!(poll.sample.map(|s| s.sample_ns), Some(7));

    // Polling again before the device produces a new sample must not move it.
    let again = adapter.poll_camera(&backend, &mut drive);
    assert_eq!(poll.pose, again.pose);
    assert_eq!(again.sample, None);
}

#[test]
fn invalid_alpha_is_rejected() {
    let (graph, system, planet) = graph();
    let mut adapter = ViewAdapter::new(graph);
    let snapshot = adapter
        .build_snapshot(
            Tick(1),
            WorldPos::new(system, Vec3Mm::new(0, 0, 0)),
            CameraPose::default(),
            &[spec(planet, false)],
        )
        .unwrap();

    for alpha in [1.5, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let error = adapter
            .build_frame(snapshot.clone(), alpha, [0.0; 4], vec![])
            .unwrap_err();
        assert!(matches!(
            error,
            AdapterError::View(ViewError::InvalidAlpha(_))
        ));
    }
}
