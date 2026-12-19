use trit_anim::{
    quaternion_is_unit, AnimationClip, ClipPose, Interpolation, Keyframe, KeyframeValue, LoopMode,
    Track, TrackProperty, TrackTarget,
};
use trit_scene::{EntityId, Q16_ONE, Q30_ONE};

const S45: i32 = 759_250_125;

fn id(raw: u64) -> EntityId {
    EntityId::new(raw).unwrap()
}

fn target(property: TrackProperty) -> TrackTarget {
    TrackTarget::new(id(1), property)
}

fn build_clip(duration_ns: u64, track: Track) -> AnimationClip {
    AnimationClip::new("test", duration_ns, vec![track], Vec::new()).unwrap()
}

fn key(time_ns: u64, value: KeyframeValue) -> Keyframe {
    Keyframe::new(time_ns, value, Interpolation::Linear)
}

fn sample_vec3(clip: &AnimationClip, time_ns: u64) -> [i64; 3] {
    clip.evaluate(time_ns)
        .unwrap()
        .get(id(1), &TrackProperty::Translation)
        .unwrap()
        .as_vec3i()
        .unwrap()
}

fn rz90() -> [i32; 4] {
    [0, 0, S45, S45]
}

fn rotation_pose(clip: &AnimationClip, time_ns: u64) -> [i32; 4] {
    clip.evaluate(time_ns)
        .unwrap()
        .get(id(1), &TrackProperty::Rotation)
        .unwrap()
        .as_quat_q30()
        .unwrap()
}

#[test]
fn single_key_track_is_constant() {
    let clip = build_clip(
        1_000,
        Track::new(
            target(TrackProperty::Translation),
            vec![key(500, KeyframeValue::Vec3i([7, -8, 9]))],
        ),
    );
    for time in [0, 1, 499, 500, 501, 1_000, 50_000, u64::MAX] {
        assert_eq!(sample_vec3(&clip, time), [7, -8, 9], "time {time}");
    }
    let rotation_clip = build_clip(
        1_000,
        Track::new(
            target(TrackProperty::Rotation),
            vec![key(400, KeyframeValue::QuatQ30(rz90()))],
        ),
    );
    for time in [0, 400, 1_000] {
        assert_eq!(rotation_pose(&rotation_clip, time), rz90());
    }
}

#[test]
fn step_interpolation_holds_left_value() {
    let clip = build_clip(
        1_000,
        Track::new(
            target(TrackProperty::Translation),
            vec![
                Keyframe::new(0, KeyframeValue::Vec3i([1, 0, 0]), Interpolation::Step),
                Keyframe::new(100, KeyframeValue::Vec3i([2, 0, 0]), Interpolation::Step),
                Keyframe::new(200, KeyframeValue::Vec3i([3, 0, 0]), Interpolation::Step),
            ],
        ),
    );
    assert_eq!(sample_vec3(&clip, 0), [1, 0, 0]);
    assert_eq!(sample_vec3(&clip, 1), [1, 0, 0]);
    assert_eq!(sample_vec3(&clip, 99), [1, 0, 0]);
    assert_eq!(sample_vec3(&clip, 100), [2, 0, 0]);
    assert_eq!(sample_vec3(&clip, 150), [2, 0, 0]);
    assert_eq!(sample_vec3(&clip, 199), [2, 0, 0]);
    assert_eq!(sample_vec3(&clip, 200), [3, 0, 0]);
    assert_eq!(sample_vec3(&clip, 1_000), [3, 0, 0]);
    // `Interpolation::apply` itself defines Step as 0 below 1 and 1 at 1.
    assert_eq!(Interpolation::Step.apply(0.0), 0.0);
    assert_eq!(Interpolation::Step.apply(0.999), 0.0);
    assert_eq!(Interpolation::Step.apply(1.0), 1.0);
}

#[test]
fn linear_interpolation_rounds_ties_away_from_zero() {
    let clip = build_clip(
        200,
        Track::new(
            target(TrackProperty::Translation),
            vec![
                key(0, KeyframeValue::Vec3i([0, 0, 0])),
                key(100, KeyframeValue::Vec3i([1, -1, 10])),
                key(200, KeyframeValue::Vec3i([2, -2, 10])),
            ],
        ),
    );
    // 0.5 rounds to 1, -0.5 rounds to -1, 5.0 stays 5.
    assert_eq!(sample_vec3(&clip, 50), [1, -1, 5]);
    // 0.3 rounds to 0, -0.3 rounds to 0, 3.0 stays 3.
    assert_eq!(sample_vec3(&clip, 30), [0, 0, 3]);
    // 0.25 rounds to 0, -0.25 rounds to 0, 2.5 rounds to 3.
    assert_eq!(sample_vec3(&clip, 25), [0, 0, 3]);
    // 1.5 rounds to 2 (away from zero), -1.5 rounds to -2.
    assert_eq!(sample_vec3(&clip, 150), [2, -2, 10]);
    // Exact key times return the stored values untouched.
    assert_eq!(sample_vec3(&clip, 100), [1, -1, 10]);
}

#[test]
fn easing_curves_endpoints_midpoints_and_monotonic() {
    let cases = [
        (Interpolation::Step, 0.0),
        (Interpolation::Linear, 0.5),
        (Interpolation::EaseIn, 0.25),
        (Interpolation::EaseOut, 0.75),
        (Interpolation::EaseInOut, 0.5),
        (Interpolation::SmoothStep, 0.5),
    ];
    for (curve, expected_mid) in cases {
        assert_eq!(curve.apply(0.0), 0.0, "{curve:?} at 0");
        assert_eq!(curve.apply(1.0), 1.0, "{curve:?} at 1");
        assert!(
            (curve.apply(0.5) - expected_mid).abs() < 1e-12,
            "{curve:?} at 0.5 = {}",
            curve.apply(0.5)
        );
        // Clamping outside [0, 1].
        assert_eq!(curve.apply(-2.0), 0.0);
        assert_eq!(curve.apply(2.0), 1.0);
        // Monotone non-decreasing and bounded in [0, 1].
        let mut previous = -1.0;
        for step in 0..=200 {
            let t = step as f64 / 200.0;
            let value = curve.apply(t);
            assert!((0.0..=1.0).contains(&value), "{curve:?}({t}) = {value}");
            assert!(value + 1e-15 >= previous, "{curve:?} not monotone at {t}");
            previous = value;
        }
    }
    assert_eq!(Interpolation::EaseIn.apply(0.25), 0.0625);
    assert_eq!(Interpolation::EaseOut.apply(0.25), 0.4375);
    assert!((Interpolation::EaseInOut.apply(0.25) - 0.125).abs() < 1e-12);
    assert!((Interpolation::EaseInOut.apply(0.75) - 0.875).abs() < 1e-12);
    assert!((Interpolation::SmoothStep.apply(0.25) - 0.15625).abs() < 1e-12);
    assert!((Interpolation::SmoothStep.apply(0.75) - 0.84375).abs() < 1e-12);
}

#[test]
fn easing_affects_sampled_values() {
    let build = |interpolation: Interpolation| {
        build_clip(
            1_000,
            Track::new(
                target(TrackProperty::Translation),
                vec![
                    Keyframe::new(0, KeyframeValue::Vec3i([0, 0, 0]), interpolation),
                    Keyframe::new(
                        1_000,
                        KeyframeValue::Vec3i([100, 0, 0]),
                        Interpolation::Linear,
                    ),
                ],
            ),
        )
    };
    // t = 0.25 at time 250.
    let expected = [
        (Interpolation::Step, 0),
        (Interpolation::Linear, 25),
        (Interpolation::EaseIn, 6),      // 6.25 -> 6
        (Interpolation::EaseOut, 44),    // 43.75 -> 44
        (Interpolation::EaseInOut, 13),  // 12.5 -> 13 (ties away from zero)
        (Interpolation::SmoothStep, 16), // 15.625 -> 16
    ];
    for (interpolation, x) in expected {
        let sampled = sample_vec3(&build(interpolation), 250);
        assert_eq!(sampled[0], x, "{interpolation:?}");
        assert_eq!(sampled[1..], [0, 0]);
    }
    // At t = 0.75 EaseInOut is symmetric: 1 - 2 * 0.25^2 = 0.875 -> 88.
    assert_eq!(sample_vec3(&build(Interpolation::EaseInOut), 750)[0], 88);
    // Endpoints stay exact for every curve.
    for (interpolation, _) in expected {
        let c = build(interpolation);
        assert_eq!(sample_vec3(&c, 0), [0, 0, 0]);
        assert_eq!(sample_vec3(&c, 1_000), [100, 0, 0]);
    }
}

#[test]
fn float_track_interpolation_is_finite_and_canonical() {
    let make = |from: f64, to: f64| {
        build_clip(
            1_000,
            Track::new(
                target(TrackProperty::Component("speed".to_owned())),
                vec![
                    key(0, KeyframeValue::Float(from)),
                    key(1_000, KeyframeValue::Float(to)),
                ],
            ),
        )
    };
    let value_at = |c: &AnimationClip, time: u64| {
        c.evaluate(time)
            .unwrap()
            .get(id(1), &TrackProperty::Component("speed".to_owned()))
            .unwrap()
            .as_f64()
            .unwrap()
    };
    let c = make(0.0, 1.0);
    assert_eq!(value_at(&c, 0), 0.0);
    assert_eq!(value_at(&c, 500), 0.5);
    assert_eq!(value_at(&c, 250), 0.25);
    assert_eq!(value_at(&c, 1_000), 1.0);

    // -0.0 and +0.0 are equal values; interpolation canonicalizes zero to +0.0.
    let c = make(-1.0, 1.0);
    let mid = value_at(&c, 500);
    assert_eq!(mid, 0.0);
    assert_eq!(mid.to_bits(), 0.0f64.to_bits());
    let negative_zero = build_clip(
        100,
        Track::new(
            target(TrackProperty::Component("z".to_owned())),
            vec![key(0, KeyframeValue::Float(-0.0))],
        ),
    );
    assert_eq!(
        negative_zero
            .evaluate(0)
            .unwrap()
            .get(id(1), &TrackProperty::Component("z".to_owned())),
        Some(&KeyframeValue::Float(0.0))
    );

    // Extreme finite endpoints never overflow.
    let c = make(f64::MIN, f64::MAX);
    for time in [0, 1, 250, 500, 750, 999, 1_000] {
        let value = value_at(&c, time);
        assert!(value.is_finite(), "time {time}: {value}");
    }
    assert_eq!(value_at(&c, 500), 0.0);
    let c = make(1.0e308, 1.5e308);
    assert_eq!(value_at(&c, 500), 1.25e308);
    let c = make(f64::MIN_POSITIVE, 5.0e-324);
    for time in [0, 333, 500, 666, 1_000] {
        assert!(value_at(&c, time).is_finite());
    }
}

#[test]
fn vec3i_extreme_values_do_not_overflow() {
    let clip = build_clip(
        1_000,
        Track::new(
            target(TrackProperty::Translation),
            vec![
                key(0, KeyframeValue::Vec3i([i64::MIN, i64::MAX, i64::MIN])),
                key(1_000, KeyframeValue::Vec3i([i64::MAX, i64::MIN, 0])),
            ],
        ),
    );
    assert_eq!(sample_vec3(&clip, 0), [i64::MIN, i64::MAX, i64::MIN]);
    assert_eq!(sample_vec3(&clip, 1_000), [i64::MAX, i64::MIN, 0]);
    let mut previous = sample_vec3(&clip, 0);
    for time in (7..=1_000).step_by(7) {
        let value = sample_vec3(&clip, time);
        // Axis 0 rises, axis 1 falls, axis 2 rises towards 0; never overflow.
        assert!(value[0] >= previous[0], "axis 0 at {time}");
        assert!(value[1] <= previous[1], "axis 1 at {time}");
        assert!(value[2] >= previous[2], "axis 2 at {time}");
        assert!(value[2] <= 0);
        previous = value;
    }
    let mid = sample_vec3(&clip, 500);
    assert_eq!(mid[0], 0);
    assert_eq!(mid[1], 0);
    assert_eq!(mid[2], -(1i64 << 62));
    // Near the extremes interior samples lie strictly inside the endpoint
    // range (no wrap-around) and never leave it.
    for time in [1, 499, 501, 999] {
        let value = sample_vec3(&clip, time);
        assert!(value[0] > i64::MIN && value[0] < i64::MAX, "x at {time}");
        assert!(value[1] > i64::MIN && value[1] < i64::MAX, "y at {time}");
        assert!(value[2] > i64::MIN && value[2] <= 0, "z at {time}");
    }
    // Same extreme values under every easing curve stay clamped.
    for interpolation in [
        Interpolation::Linear,
        Interpolation::EaseIn,
        Interpolation::EaseOut,
        Interpolation::EaseInOut,
        Interpolation::SmoothStep,
    ] {
        let c = build_clip(
            100,
            Track::new(
                target(TrackProperty::Translation),
                vec![
                    Keyframe::new(
                        0,
                        KeyframeValue::Vec3i([i64::MIN, i64::MAX, 0]),
                        interpolation,
                    ),
                    Keyframe::new(
                        100,
                        KeyframeValue::Vec3i([i64::MAX, i64::MIN, 1]),
                        Interpolation::Linear,
                    ),
                ],
            ),
        );
        for time in [1, 10, 25, 50, 75, 99] {
            let value = sample_vec3(&c, time);
            assert!(value[0] > i64::MIN && value[0] < i64::MAX, "x at {time}");
            assert!(value[1] > i64::MIN && value[1] < i64::MAX, "y at {time}");
            assert!((0..=1).contains(&value[2]), "z at {time}");
        }
    }
}

#[test]
fn scale_q16_interpolation_stays_positive() {
    let clip = build_clip(
        100,
        Track::new(
            target(TrackProperty::Scale),
            vec![
                key(0, KeyframeValue::ScaleQ16([Q16_ONE, 1, 100])),
                key(100, KeyframeValue::ScaleQ16([3 * Q16_ONE, 2, 101])),
            ],
        ),
    );
    let scale_at = |time: u64| {
        clip.evaluate(time)
            .unwrap()
            .get(id(1), &TrackProperty::Scale)
            .unwrap()
            .as_scale_q16()
            .unwrap()
    };
    assert_eq!(scale_at(0), [Q16_ONE, 1, 100]);
    assert_eq!(scale_at(100), [3 * Q16_ONE, 2, 101]);
    // Halfway: 2.0x, 1.5 -> 2 (ties away from zero), 100.5 -> 101.
    assert_eq!(scale_at(50), [2 * Q16_ONE, 2, 101]);
    // Every intermediate value keeps each axis strictly positive and inside
    // the endpoint range.
    for time in 0..=100 {
        let scale = scale_at(time);
        for (axis, &value) in scale.iter().enumerate() {
            assert!(value >= 1, "axis {axis} at {time} is {value}");
        }
        assert!(scale[0] >= Q16_ONE && scale[0] <= 3 * Q16_ONE);
        assert!(scale[1] >= 1 && scale[1] <= 2);
        assert!(scale[2] >= 100 && scale[2] <= 101);
    }
    // Easing curves keep scale positive as well.
    let eased = build_clip(
        100,
        Track::new(
            target(TrackProperty::Scale),
            vec![
                Keyframe::new(0, KeyframeValue::ScaleQ16([1, 1, 1]), Interpolation::EaseIn),
                key(100, KeyframeValue::ScaleQ16([10, 10, 10])),
            ],
        ),
    );
    for time in [1, 25, 50, 75, 99] {
        let scale = eased
            .evaluate(time)
            .unwrap()
            .get(id(1), &TrackProperty::Scale)
            .unwrap()
            .as_scale_q16()
            .unwrap();
        assert!(scale.iter().all(|&axis| axis >= 1), "{scale:?}");
    }
}

fn assert_quat_near(actual: [i32; 4], expected: [f64; 4], tolerance: i32, context: &str) {
    let one = f64::from(Q30_ONE);
    for axis in 0..4 {
        let target = expected[axis] * one;
        let difference = (f64::from(actual[axis]) - target).abs();
        assert!(
            difference <= f64::from(tolerance),
            "{context}: component {axis} = {} expected {target:.2} (diff {difference:.2}) in {actual:?}",
            actual[axis]
        );
    }
    assert!(
        quaternion_is_unit(actual),
        "{context}: {actual:?} is not unit"
    );
}

#[test]
fn quat_slerp_identity_to_ninety_degrees_midpoint_is_45() {
    let clip = build_clip(
        1_000,
        Track::new(
            target(TrackProperty::Rotation),
            vec![
                key(0, KeyframeValue::QuatQ30([0, 0, 0, Q30_ONE])),
                key(1_000, KeyframeValue::QuatQ30(rz90())),
            ],
        ),
    );
    // Exact key times return the stored quaternions untouched.
    assert_eq!(rotation_pose(&clip, 0), [0, 0, 0, Q30_ONE]);
    assert_eq!(rotation_pose(&clip, 1_000), rz90());

    for (time, fraction) in [(250, 0.25), (500, 0.5), (750, 0.75)] {
        let half_angle = fraction * std::f64::consts::FRAC_PI_4; // 90 deg * fraction / 2
        let expected = [0.0, 0.0, half_angle.sin(), half_angle.cos()];
        assert_quat_near(
            rotation_pose(&clip, time),
            expected,
            2,
            &format!("time {time}"),
        );
    }
    // Midpoint explicitly: 45 degrees about z.
    let mid = rotation_pose(&clip, 500);
    assert_eq!(mid[0], 0);
    assert_eq!(mid[1], 0);
    assert!((mid[2] - 410_903_207).abs() <= 2);
    assert!((mid[3] - 992_008_094).abs() <= 2);
    // Sampling is deterministic.
    assert_eq!(rotation_pose(&clip, 500), mid);
}

#[test]
fn quat_slerp_shortest_arc_and_180_degrees() {
    // q and -q describe the same rotation; the midpoint stays at q.
    let opposite = build_clip(
        100,
        Track::new(
            target(TrackProperty::Rotation),
            vec![
                key(0, KeyframeValue::QuatQ30([0, 0, 0, Q30_ONE])),
                key(100, KeyframeValue::QuatQ30([0, 0, 0, -Q30_ONE])),
            ],
        ),
    );
    assert_eq!(rotation_pose(&opposite, 50), [0, 0, 0, Q30_ONE]);
    assert_eq!(rotation_pose(&opposite, 1), [0, 0, 0, Q30_ONE]);
    assert_eq!(rotation_pose(&opposite, 99), [0, 0, 0, Q30_ONE]);

    let negated_rz = build_clip(
        100,
        Track::new(
            target(TrackProperty::Rotation),
            vec![
                key(0, KeyframeValue::QuatQ30(rz90())),
                key(100, KeyframeValue::QuatQ30([0, 0, -S45, -S45])),
            ],
        ),
    );
    assert_eq!(rotation_pose(&negated_rz, 50), rz90());

    // 180 degrees about x from identity: halfway is 90 degrees about x.
    let half_turn = build_clip(
        1_000,
        Track::new(
            target(TrackProperty::Rotation),
            vec![
                key(0, KeyframeValue::QuatQ30([0, 0, 0, Q30_ONE])),
                key(1_000, KeyframeValue::QuatQ30([Q30_ONE, 0, 0, 0])),
            ],
        ),
    );
    let expected = [
        std::f64::consts::FRAC_1_SQRT_2,
        0.0,
        0.0,
        std::f64::consts::FRAC_1_SQRT_2,
    ];
    assert_quat_near(rotation_pose(&half_turn, 500), expected, 2, "180 midpoint");
    let midpoint = rotation_pose(&half_turn, 500);
    assert_eq!(midpoint, rotation_pose(&half_turn, 500));

    // +90 to -90 about z: orthogonal quaternions, halfway is the identity.
    let symmetric = build_clip(
        1_000,
        Track::new(
            target(TrackProperty::Rotation),
            vec![
                key(0, KeyframeValue::QuatQ30(rz90())),
                key(1_000, KeyframeValue::QuatQ30([0, 0, -S45, S45])),
            ],
        ),
    );
    assert_quat_near(
        rotation_pose(&symmetric, 500),
        [0.0, 0.0, 0.0, 1.0],
        2,
        "+90 to -90 midpoint",
    );

    // Shortest arc: +90 to -90 going through the negative z half is identical
    // in length; identity -> -90 must rotate towards negative z, not the long
    // way around through +90/+180.
    let negative = build_clip(
        1_000,
        Track::new(
            target(TrackProperty::Rotation),
            vec![
                key(0, KeyframeValue::QuatQ30([0, 0, 0, Q30_ONE])),
                key(1_000, KeyframeValue::QuatQ30([0, 0, -S45, S45])),
            ],
        ),
    );
    let quarter = rotation_pose(&negative, 500);
    assert!(quarter[2] < 0, "expected negative z, got {quarter:?}");
    let half_angle = -std::f64::consts::FRAC_PI_8;
    assert_quat_near(
        quarter,
        [0.0, 0.0, half_angle.sin(), half_angle.cos()],
        2,
        "identity to -90 halfway",
    );
}

#[test]
fn quat_slerp_normalizes_near_unit_inputs() {
    // Input within the validation tolerance is normalized before slerp.
    let clip = build_clip(
        1_000,
        Track::new(
            target(TrackProperty::Rotation),
            vec![
                key(0, KeyframeValue::QuatQ30([0, 0, 0, Q30_ONE + 1_000])),
                key(1_000, KeyframeValue::QuatQ30(rz90())),
            ],
        ),
    );
    let half_angle = std::f64::consts::FRAC_PI_8;
    for time in [1, 250, 500, 750, 999] {
        let sampled = rotation_pose(&clip, time);
        assert!(quaternion_is_unit(sampled), "time {time}: {sampled:?}");
    }
    assert_quat_near(
        rotation_pose(&clip, 500),
        [0.0, 0.0, half_angle.sin(), half_angle.cos()],
        2,
        "near-unit input midpoint",
    );
}

#[test]
fn loop_mode_map_time_boundaries() {
    let duration = 1_000;
    // Once clamps.
    assert_eq!(LoopMode::Once.map_time(0, duration), 0);
    assert_eq!(LoopMode::Once.map_time(999, duration), 999);
    assert_eq!(LoopMode::Once.map_time(1_000, duration), 1_000);
    assert_eq!(LoopMode::Once.map_time(1_001, duration), 1_000);
    assert_eq!(LoopMode::Once.map_time(u64::MAX, duration), 1_000);
    // Loop wraps; the duration boundary maps to 0.
    assert_eq!(LoopMode::Loop.map_time(0, duration), 0);
    assert_eq!(LoopMode::Loop.map_time(999, duration), 999);
    assert_eq!(LoopMode::Loop.map_time(1_000, duration), 0);
    assert_eq!(LoopMode::Loop.map_time(1_001, duration), 1);
    assert_eq!(LoopMode::Loop.map_time(2_500, duration), 500);
    assert_eq!(LoopMode::Loop.map_time(u64::MAX, duration), 615);
    // PingPong triangle wave with period 2000.
    let cases = [
        (0, 0),
        (500, 500),
        (999, 999),
        (1_000, 1_000),
        (1_001, 999),
        (1_500, 500),
        (1_999, 1),
        (2_000, 0),
        (2_001, 1),
        (2_500, 500),
        (3_000, 1_000),
        (3_500, 500),
        (4_000, 0),
    ];
    for (time, expected) in cases {
        assert_eq!(
            LoopMode::PingPong.map_time(time, duration),
            expected,
            "pingpong at {time}"
        );
    }
    // A zero duration defensively maps to zero for every mode.
    for mode in [LoopMode::Once, LoopMode::Loop, LoopMode::PingPong] {
        assert_eq!(mode.map_time(123, 0), 0);
    }
    // Large duration does not overflow the PingPong period.
    let huge = trit_anim::MAX_DURATION_NS;
    assert_eq!(LoopMode::PingPong.map_time(huge, huge), huge);
    assert_eq!(LoopMode::PingPong.map_time(3 * huge, huge), huge);
    assert_eq!(LoopMode::PingPong.map_time(2 * huge, huge), 0);
    assert_eq!(LoopMode::Loop.map_time(3 * huge, huge), 0);
}

#[test]
fn sample_clamps_and_maps_loop_modes() {
    let clip = build_clip(
        1_000,
        Track::new(
            target(TrackProperty::Translation),
            vec![
                key(0, KeyframeValue::Vec3i([0, 0, 0])),
                key(1_000, KeyframeValue::Vec3i([1_000, 0, 0])),
            ],
        ),
    );
    // evaluate clamps beyond the duration.
    assert_eq!(sample_vec3(&clip, 0), [0, 0, 0]);
    assert_eq!(sample_vec3(&clip, 500), [500, 0, 0]);
    assert_eq!(sample_vec3(&clip, 1_000), [1_000, 0, 0]);
    assert_eq!(sample_vec3(&clip, 5_000), [1_000, 0, 0]);
    assert_eq!(sample_vec3(&clip, u64::MAX), [1_000, 0, 0]);

    let x = |pose: ClipPose| {
        pose.get(id(1), &TrackProperty::Translation)
            .unwrap()
            .as_vec3i()
            .unwrap()[0]
    };
    assert_eq!(x(clip.sample(1_500, LoopMode::Once).unwrap()), 1_000);
    assert_eq!(x(clip.sample(1_500, LoopMode::Loop).unwrap()), 500);
    assert_eq!(x(clip.sample(2_000, LoopMode::Loop).unwrap()), 0);
    assert_eq!(x(clip.sample(1_500, LoopMode::PingPong).unwrap()), 500);
    assert_eq!(x(clip.sample(2_500, LoopMode::PingPong).unwrap()), 500);
    assert_eq!(x(clip.sample(2_000, LoopMode::PingPong).unwrap()), 0);
    assert_eq!(x(clip.sample(500, LoopMode::PingPong).unwrap()), 500);
}

#[test]
fn segment_uses_left_key_interpolation_and_ignores_last() {
    let keys = |last_interpolation: Interpolation| {
        vec![
            Keyframe::new(0, KeyframeValue::Vec3i([0, 0, 0]), Interpolation::Step),
            Keyframe::new(
                100,
                KeyframeValue::Vec3i([100, 0, 0]),
                Interpolation::Linear,
            ),
            Keyframe::new(
                200,
                KeyframeValue::Vec3i([200, 0, 0]),
                Interpolation::EaseIn,
            ),
            Keyframe::new(300, KeyframeValue::Vec3i([300, 0, 0]), last_interpolation),
        ]
    };
    let eased_last = build_clip(
        300,
        Track::new(
            target(TrackProperty::Translation),
            keys(Interpolation::EaseOut),
        ),
    );
    let step_last = build_clip(
        300,
        Track::new(
            target(TrackProperty::Translation),
            keys(Interpolation::Step),
        ),
    );
    // Segment [0, 100) uses key 0's Step interpolation.
    assert_eq!(sample_vec3(&eased_last, 99)[0], 0);
    assert_eq!(sample_vec3(&eased_last, 100)[0], 100);
    // Segment [100, 200) uses key 100's Linear interpolation.
    assert_eq!(sample_vec3(&eased_last, 150)[0], 150);
    // Segment [200, 300) uses key 200's EaseIn interpolation: 0.5^2 = 0.25.
    assert_eq!(sample_vec3(&eased_last, 250)[0], 225);
    // At 299: t = 0.99, eased = 0.9801 -> 298.01 -> 298.
    assert_eq!(sample_vec3(&eased_last, 299)[0], 298);
    assert_eq!(sample_vec3(&eased_last, 300)[0], 300);
    // The last key's interpolation never affects sampling.
    for time in 0..=300 {
        assert_eq!(
            sample_vec3(&eased_last, time),
            sample_vec3(&step_last, time)
        );
    }
}

#[test]
fn bool_and_text_tracks_hold_left_value_until_next_key() {
    let clip = AnimationClip::new(
        "flags",
        200,
        vec![
            Track::new(
                target(TrackProperty::Component("enabled".to_owned())),
                vec![
                    Keyframe::new(0, KeyframeValue::Bool(false), Interpolation::Linear),
                    Keyframe::new(100, KeyframeValue::Bool(true), Interpolation::SmoothStep),
                    Keyframe::new(200, KeyframeValue::Bool(false), Interpolation::Step),
                ],
            ),
            Track::new(
                target(TrackProperty::Component("label".to_owned())),
                vec![
                    Keyframe::new(
                        0,
                        KeyframeValue::Text("a".to_owned()),
                        Interpolation::Linear,
                    ),
                    Keyframe::new(
                        100,
                        KeyframeValue::Text("b".to_owned()),
                        Interpolation::EaseIn,
                    ),
                    Keyframe::new(
                        200,
                        KeyframeValue::Text("c".to_owned()),
                        Interpolation::Linear,
                    ),
                ],
            ),
        ],
        Vec::new(),
    )
    .unwrap();
    let flag_at = |time: u64| {
        clip.evaluate(time)
            .unwrap()
            .get(id(1), &TrackProperty::Component("enabled".to_owned()))
            .unwrap()
            .as_bool()
            .unwrap()
    };
    let text_at = |time: u64| {
        clip.evaluate(time)
            .unwrap()
            .get(id(1), &TrackProperty::Component("label".to_owned()))
            .unwrap()
            .as_str()
            .unwrap()
            .to_owned()
    };
    assert!(!flag_at(0));
    assert!(!flag_at(50));
    assert!(!flag_at(99));
    assert!(flag_at(100));
    assert!(flag_at(150));
    assert!(flag_at(199));
    assert!(!flag_at(200));
    assert_eq!(text_at(0), "a");
    assert_eq!(text_at(99), "a");
    assert_eq!(text_at(100), "b");
    assert_eq!(text_at(199), "b");
    assert_eq!(text_at(200), "c");
}

#[test]
fn int_track_interpolates_and_rounds() {
    let clip = AnimationClip::new(
        "ints",
        200,
        vec![
            Track::new(
                target(TrackProperty::Component("score".to_owned())),
                vec![
                    key(0, KeyframeValue::Int(0)),
                    key(100, KeyframeValue::Int(10)),
                    Keyframe::new(200, KeyframeValue::Int(20), Interpolation::Linear),
                ],
            ),
            Track::new(
                target(TrackProperty::Component("signed".to_owned())),
                vec![
                    key(0, KeyframeValue::Int(-5)),
                    key(100, KeyframeValue::Int(5)),
                ],
            ),
            Track::new(
                target(TrackProperty::Component("smooth".to_owned())),
                vec![
                    Keyframe::new(0, KeyframeValue::Int(0), Interpolation::SmoothStep),
                    key(100, KeyframeValue::Int(20)),
                ],
            ),
        ],
        Vec::new(),
    )
    .unwrap();
    let int_at = |time: u64, name: &str| {
        clip.evaluate(time)
            .unwrap()
            .get(id(1), &TrackProperty::Component(name.to_owned()))
            .unwrap()
            .as_i64()
            .unwrap()
    };
    assert_eq!(int_at(0, "score"), 0);
    assert_eq!(int_at(25, "score"), 3); // 2.5 -> 3
    assert_eq!(int_at(50, "score"), 5);
    assert_eq!(int_at(100, "score"), 10);
    assert_eq!(int_at(150, "score"), 15);
    assert_eq!(int_at(200, "score"), 20);
    assert_eq!(int_at(25, "signed"), -3); // -2.5 -> -3 (ties away from zero)
    assert_eq!(int_at(50, "signed"), 0);
    assert_eq!(int_at(75, "signed"), 3); // 2.5 -> 3
                                         // SmoothStep at t = 0.25 is 0.15625 -> 20 * 0.15625 = 3.125 -> 3.
    assert_eq!(int_at(25, "smooth"), 3);
    // SmoothStep at t = 0.5 is 0.5 -> 10.
    assert_eq!(int_at(50, "smooth"), 10);
    // SmoothStep at t = 0.75 is 0.84375 -> 16.875 -> 17.
    assert_eq!(int_at(75, "smooth"), 17);
}
