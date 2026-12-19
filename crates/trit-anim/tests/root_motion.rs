use trit_anim::{
    apply_root_motion, extract_root_motion, sample_root_motion, sample_root_motion_between,
    AnimError, AnimationClip, Interpolation, Keyframe, KeyframeValue, LoopMode, Marker,
    RootMotionAccumulator, RootMotionConfig, RootMotionSample, Track, TrackProperty, TrackTarget,
};
use trit_scene::{EntityId, Scene, SceneError, SceneLimits, Transform, Q16_ONE, Q30_ONE};

const S45: i32 = 759_250_125;
const Q90_Z: [i32; 4] = [0, 0, S45, S45];
const Q180_Z: [i32; 4] = [0, 0, Q30_ONE, 0];
const Q_IDENTITY: [i32; 4] = [0, 0, 0, Q30_ONE];

fn id(raw: u64) -> EntityId {
    EntityId::new(raw).unwrap()
}

fn target(entity: u64, property: TrackProperty) -> TrackTarget {
    TrackTarget::new(id(entity), property)
}

fn translation_track(entity: u64, keys: Vec<(u64, [i64; 3])>) -> Track {
    Track::new(
        target(entity, TrackProperty::Translation),
        keys.into_iter()
            .map(|(time, value)| {
                Keyframe::new(time, KeyframeValue::Vec3i(value), Interpolation::Linear)
            })
            .collect(),
    )
}

fn rotation_track(entity: u64, keys: Vec<(u64, [i32; 4])>) -> Track {
    Track::new(
        target(entity, TrackProperty::Rotation),
        keys.into_iter()
            .map(|(time, value)| {
                Keyframe::new(time, KeyframeValue::QuatQ30(value), Interpolation::Step)
            })
            .collect(),
    )
}

fn scale_track(entity: u64, scale: [i32; 3]) -> Track {
    Track::new(
        target(entity, TrackProperty::Scale),
        vec![Keyframe::new(
            0,
            KeyframeValue::ScaleQ16(scale),
            Interpolation::Step,
        )],
    )
}

fn component_track(entity: u64, name: &str, value: i64) -> Track {
    Track::new(
        track_target(entity, TrackProperty::Component(name.to_owned())),
        vec![Keyframe::new(
            0,
            KeyframeValue::Int(value),
            Interpolation::Step,
        )],
    )
}

fn track_target(entity: u64, property: TrackProperty) -> TrackTarget {
    TrackTarget::new(id(entity), property)
}

fn full_clip() -> AnimationClip {
    AnimationClip::new(
        "run",
        1_000,
        vec![
            translation_track(1, vec![(0, [0, 0, 0]), (1_000, [400, 0, 0])]),
            rotation_track(1, vec![(0, Q_IDENTITY), (1_000, Q90_Z)]),
            scale_track(1, [2, 3, 4]),
            component_track(1, "health", 5),
            translation_track(2, vec![(0, [7, 8, 9])]),
        ],
        vec![Marker::new(500, "mid")],
    )
    .unwrap()
}

fn linear_translation_clip(name: &str, duration_ns: u64, end: [i64; 3]) -> AnimationClip {
    AnimationClip::new(
        name,
        duration_ns,
        vec![translation_track(
            1,
            vec![(0, [0, 0, 0]), (duration_ns, end)],
        )],
        Vec::new(),
    )
    .unwrap()
}

#[test]
fn extract_removes_root_translation_and_rotation_and_keeps_everything_else() {
    let original = full_clip();
    let config = RootMotionConfig::new(id(1));
    assert!(config.extract_translation);
    assert!(config.extract_rotation);
    assert!(!config.keep_in_place);
    let extracted = extract_root_motion(&original, &config).unwrap();
    extracted.validate().unwrap();

    assert_eq!(extracted.name(), "run");
    assert_eq!(extracted.duration_ns(), 1_000);
    assert_eq!(extracted.markers(), original.markers());
    assert_eq!(extracted.entities(), vec![id(1), id(2)]);
    assert!(extracted
        .track(id(1), &TrackProperty::Translation)
        .is_none());
    assert!(extracted.track(id(1), &TrackProperty::Rotation).is_none());
    // Scale, component and other-entity tracks are preserved verbatim.
    assert_eq!(
        extracted.track(id(1), &TrackProperty::Scale),
        original.track(id(1), &TrackProperty::Scale)
    );
    let component = TrackProperty::Component("health".to_owned());
    assert_eq!(
        extracted.track(id(1), &component),
        original.track(id(1), &component)
    );
    assert_eq!(
        extracted.track(id(2), &TrackProperty::Translation),
        original.track(id(2), &TrackProperty::Translation)
    );

    // Applying the extracted clip no longer overwrites the root translation or
    // rotation, while scale, components and other entities are still applied.
    let mut scene = Scene::new();
    assert_eq!(scene.spawn(), id(1));
    assert_eq!(scene.spawn(), id(2));
    scene
        .set_transform(
            id(1),
            Transform::from_trs([10, 0, 0], Q_IDENTITY, [Q16_ONE, Q16_ONE, Q16_ONE]),
        )
        .unwrap();
    extracted
        .apply_sample(&mut scene, 500, LoopMode::Once)
        .unwrap();
    let root = scene.transform(id(1)).unwrap();
    assert_eq!(root.translation_mm, [10, 0, 0]);
    assert_eq!(root.rotation_q30, Q_IDENTITY);
    assert_eq!(root.scale_q16, [2, 3, 4]);
    assert_eq!(
        scene
            .get_component(id(1), "health")
            .unwrap()
            .and_then(|value| value.as_i64()),
        Some(5)
    );
    assert_eq!(scene.transform(id(2)).unwrap().translation_mm, [7, 8, 9]);
}

#[test]
fn extract_keep_in_place_and_component_flags() {
    let original = full_clip();

    let kept = extract_root_motion(
        &original,
        &RootMotionConfig::new(id(1)).with_keep_in_place(true),
    )
    .unwrap();
    assert_eq!(kept, original);

    let translation_only = extract_root_motion(
        &original,
        &RootMotionConfig::new(id(1))
            .with_extract_translation(true)
            .with_extract_rotation(false),
    )
    .unwrap();
    assert!(translation_only
        .track(id(1), &TrackProperty::Translation)
        .is_none());
    assert_eq!(
        translation_only.track(id(1), &TrackProperty::Rotation),
        original.track(id(1), &TrackProperty::Rotation)
    );

    let rotation_only = extract_root_motion(
        &original,
        &RootMotionConfig::new(id(1))
            .with_extract_translation(false)
            .with_extract_rotation(true),
    )
    .unwrap();
    assert_eq!(
        rotation_only.track(id(1), &TrackProperty::Translation),
        original.track(id(1), &TrackProperty::Translation)
    );
    assert!(rotation_only
        .track(id(1), &TrackProperty::Rotation)
        .is_none());

    let neither = extract_root_motion(
        &original,
        &RootMotionConfig::new(id(1))
            .with_extract_translation(false)
            .with_extract_rotation(false),
    )
    .unwrap();
    assert_eq!(neither, original);
}

#[test]
fn extract_and_sample_without_root_tracks_are_not_errors() {
    let original = AnimationClip::new(
        "no_root",
        500,
        vec![
            scale_track(1, [2, 2, 2]),
            translation_track(2, vec![(0, [1, 2, 3]), (500, [9, 9, 9])]),
        ],
        vec![Marker::new(100, "ping")],
    )
    .unwrap();
    let config = RootMotionConfig::new(id(1));
    let extracted = extract_root_motion(&original, &config).unwrap();
    assert_eq!(extracted, original);
    for time in [0, 250, 500, 1_000] {
        for loop_mode in [LoopMode::Once, LoopMode::Loop, LoopMode::PingPong] {
            let sample = sample_root_motion(&original, &config, time, loop_mode).unwrap();
            assert!(sample.is_identity());
            assert_eq!(sample, RootMotionSample::identity());
        }
    }

    let empty = AnimationClip::new("empty", 10, Vec::new(), Vec::new()).unwrap();
    assert_eq!(extract_root_motion(&empty, &config).unwrap(), empty);
    assert!(sample_root_motion(&empty, &config, 5, LoopMode::Loop)
        .unwrap()
        .is_identity());

    // A clip where the root has only a scale track also yields identity motion.
    let scale_only = AnimationClip::new(
        "scale_only",
        10,
        vec![scale_track(1, [1, 1, 1])],
        Vec::new(),
    )
    .unwrap();
    assert_eq!(
        extract_root_motion(&scale_only, &config).unwrap(),
        scale_only
    );
    assert!(sample_root_motion(&scale_only, &config, 10, LoopMode::Once)
        .unwrap()
        .is_identity());
}

#[test]
fn sample_root_motion_exact_translation_values() {
    let clip = linear_translation_clip("slide", 1_000, [1_000, 500, -200]);
    let config = RootMotionConfig::new(id(1));
    let at = |time| sample_root_motion(&clip, &config, time, LoopMode::Once).unwrap();
    assert_eq!(at(0).translation_delta_mm, [0, 0, 0]);
    assert_eq!(at(250).translation_delta_mm, [250, 125, -50]);
    assert_eq!(at(600).translation_delta_mm, [600, 300, -120]);
    assert_eq!(at(1_000).translation_delta_mm, [1_000, 500, -200]);
    // Once clamps beyond the duration.
    assert_eq!(at(5_000).translation_delta_mm, [1_000, 500, -200]);
    // With translation extraction disabled the sample stays identity.
    let no_translation = RootMotionConfig::new(id(1)).with_extract_translation(false);
    assert!(
        sample_root_motion(&clip, &no_translation, 500, LoopMode::Once)
            .unwrap()
            .is_identity()
    );
}

#[test]
fn sample_root_motion_translation_saturates_at_i64_bounds() {
    let extremes = AnimationClip::new(
        "extremes",
        10,
        vec![translation_track(
            1,
            vec![(0, [i64::MIN, i64::MAX, 7]), (10, [i64::MAX, i64::MIN, 7])],
        )],
        Vec::new(),
    )
    .unwrap();
    let config = RootMotionConfig::new(id(1));
    let sample = sample_root_motion(&extremes, &config, 10, LoopMode::Once).unwrap();
    assert_eq!(sample.translation_delta_mm, [i64::MAX, i64::MIN, 0]);
}

#[test]
fn sample_root_motion_loop_and_pingpong_use_map_time() {
    let clip = linear_translation_clip("loop_slide", 1_000, [1_000, 0, 0]);
    let config = RootMotionConfig::new(id(1));
    let sample = |time, mode| {
        sample_root_motion(&clip, &config, time, mode)
            .unwrap()
            .translation_delta_mm
    };
    assert_eq!(sample(1_000, LoopMode::Loop), [0, 0, 0]);
    assert_eq!(sample(1_250, LoopMode::Loop), [250, 0, 0]);
    assert_eq!(sample(2_750, LoopMode::Loop), [750, 0, 0]);
    assert_eq!(sample(1_000, LoopMode::PingPong), [1_000, 0, 0]);
    assert_eq!(sample(1_250, LoopMode::PingPong), [750, 0, 0]);
    assert_eq!(sample(1_750, LoopMode::PingPong), [250, 0, 0]);
    assert_eq!(sample(2_000, LoopMode::PingPong), [0, 0, 0]);

    // Between two raw times both endpoints are mapped first.
    let between = |from, to, mode| {
        sample_root_motion_between(&clip, &config, from, to, mode)
            .unwrap()
            .translation_delta_mm
    };
    assert_eq!(between(900, 1_200, LoopMode::Loop), [-700, 0, 0]);
    assert_eq!(between(900, 1_200, LoopMode::Once), [100, 0, 0]);
    // PingPong maps 1200 -> 800 and 1400 -> 600, so the delta is -200.
    assert_eq!(between(1_200, 1_400, LoopMode::PingPong), [-200, 0, 0]);
    // from == to is always identity.
    assert_eq!(between(700, 700, LoopMode::Loop), [0, 0, 0]);
}

#[test]
fn sample_root_motion_rotation_delta_is_shortest_arc_relative_to_zero() {
    let forward = AnimationClip::new(
        "forward",
        100,
        vec![rotation_track(1, vec![(0, Q90_Z), (100, Q180_Z)])],
        Vec::new(),
    )
    .unwrap();
    let config = RootMotionConfig::new(id(1));
    assert!(sample_root_motion(&forward, &config, 0, LoopMode::Once)
        .unwrap()
        .is_identity());
    let end = sample_root_motion(&forward, &config, 100, LoopMode::Once).unwrap();
    // q(100) * q(0)^-1 = 180Z * (-90Z) = 90Z.
    assert_eq!(end.rotation_delta_q30, Q90_Z);
    assert_eq!(end.translation_delta_mm, [0, 0, 0]);

    let reverse = AnimationClip::new(
        "reverse",
        100,
        vec![rotation_track(1, vec![(0, Q90_Z), (100, Q_IDENTITY)])],
        Vec::new(),
    )
    .unwrap();
    let back = sample_root_motion(&reverse, &config, 100, LoopMode::Once).unwrap();
    // identity * q(0)^-1 = conj(90Z) = -90Z (w stays positive under canonical sign).
    assert_eq!(back.rotation_delta_q30, [0, 0, -S45, S45]);

    // 180-degree rotations canonicalize the sign: both representations of the
    // same rotation produce the same delta.
    for target in [[Q30_ONE, 0, 0, 0], [-Q30_ONE, 0, 0, 0]] {
        let half_turn = AnimationClip::new(
            "half",
            10,
            vec![rotation_track(1, vec![(0, Q_IDENTITY), (10, target)])],
            Vec::new(),
        )
        .unwrap();
        let sample = sample_root_motion(&half_turn, &config, 10, LoopMode::Once).unwrap();
        assert_eq!(sample.rotation_delta_q30, [Q30_ONE, 0, 0, 0]);
    }

    // Rotation extraction can be disabled independently.
    let rotation_off = RootMotionConfig::new(id(1)).with_extract_rotation(false);
    assert!(
        sample_root_motion(&forward, &rotation_off, 100, LoopMode::Once)
            .unwrap()
            .is_identity()
    );
}

#[test]
fn root_motion_accumulator_telescopes_across_loop_wrap() {
    let clip = linear_translation_clip("walk", 1_000, [1_000, 0, 0]);
    let config = RootMotionConfig::new(id(1));
    let mut accumulator = RootMotionAccumulator::new();
    assert!(accumulator.sample().is_identity());
    let steps = [(0u64, 300u64), (300, 600), (600, 1_000), (1_000, 1_300)];
    let mut expected_total = [0i64; 3];
    for (from, to) in steps {
        let delta = sample_root_motion_between(&clip, &config, from, to, LoopMode::Loop).unwrap();
        accumulator.accumulate(&delta).unwrap();
        for (slot, &step) in expected_total.iter_mut().zip(&delta.translation_delta_mm) {
            *slot += step;
        }
        assert_eq!(accumulator.translation_mm(), expected_total);
    }
    // 300 + 300 - 600 + 300 = 300, identical to sampling at raw 1300 in Loop.
    assert_eq!(accumulator.translation_mm(), [300, 0, 0]);
    assert_eq!(
        accumulator.sample().translation_delta_mm,
        sample_root_motion(&clip, &config, 1_300, LoopMode::Loop)
            .unwrap()
            .translation_delta_mm
    );
    assert_eq!(accumulator.rotation_q30(), Q_IDENTITY);
    accumulator.reset();
    assert!(accumulator.sample().is_identity());
}

#[test]
fn root_motion_accumulator_composes_rotation_and_saturates_translation() {
    let mut accumulator = RootMotionAccumulator::new();
    let quarter = RootMotionSample {
        translation_delta_mm: [10, -20, 0],
        rotation_delta_q30: Q90_Z,
    };
    accumulator.accumulate(&quarter).unwrap();
    assert_eq!(accumulator.rotation_q30(), Q90_Z);
    assert_eq!(accumulator.translation_mm(), [10, -20, 0]);
    accumulator.accumulate(&quarter).unwrap();
    assert_eq!(accumulator.rotation_q30(), Q180_Z);
    assert_eq!(accumulator.translation_mm(), [20, -40, 0]);
    accumulator.accumulate(&quarter).unwrap();
    // 270 degrees around Z canonicalizes to -90 degrees: [0, 0, -S45, S45].
    assert_eq!(accumulator.rotation_q30(), [0, 0, -S45, S45]);

    // Identity deltas are no-ops, including the negated identity quaternion.
    let state_before = accumulator.clone();
    let negated_identity = RootMotionSample {
        translation_delta_mm: [0, 0, 0],
        rotation_delta_q30: [0, 0, 0, -Q30_ONE],
    };
    assert!(negated_identity.is_identity());
    accumulator.accumulate(&negated_identity).unwrap();
    assert_eq!(accumulator, state_before);

    // Saturating translation.
    accumulator.reset();
    accumulator
        .accumulate(&RootMotionSample {
            translation_delta_mm: [i64::MAX, i64::MIN, 0],
            rotation_delta_q30: Q_IDENTITY,
        })
        .unwrap();
    accumulator
        .accumulate(&RootMotionSample {
            translation_delta_mm: [10, -10, 5],
            rotation_delta_q30: Q_IDENTITY,
        })
        .unwrap();
    assert_eq!(accumulator.translation_mm(), [i64::MAX, i64::MIN, 5]);

    // Non-unit rotation deltas are rejected atomically.
    let before = accumulator.clone();
    let error = accumulator
        .accumulate(&RootMotionSample {
            translation_delta_mm: [1, 1, 1],
            rotation_delta_q30: [Q30_ONE, Q30_ONE, 0, 0],
        })
        .unwrap_err();
    assert!(matches!(error, AnimError::InvalidRootMotion(_)));
    assert_eq!(accumulator, before);
}

#[test]
fn apply_root_motion_composes_local_transform_and_preserves_scale() {
    let mut scene = Scene::new();
    assert_eq!(scene.spawn(), id(1));
    let original = Transform::from_trs([10, 0, 0], Q90_Z, [2, Q16_ONE, 3]);
    scene.set_transform(id(1), original).unwrap();

    let delta = RootMotionSample {
        translation_delta_mm: [5, -2, 1],
        rotation_delta_q30: Q90_Z,
    };
    let report = apply_root_motion(&mut scene, id(1), &delta).unwrap();
    assert_eq!(report.entity, id(1));
    assert_eq!(report.previous, original);
    assert_eq!(report.applied.translation_mm, [15, -2, 1]);
    assert_eq!(report.applied.rotation_q30, Q180_Z);
    assert_eq!(report.applied.scale_q16, [2, Q16_ONE, 3]);
    assert_eq!(scene.transform(id(1)).unwrap(), report.applied);

    // Identity delta leaves the transform untouched.
    let identity_report =
        apply_root_motion(&mut scene, id(1), &RootMotionSample::identity()).unwrap();
    assert_eq!(identity_report.previous, report.applied);
    assert_eq!(identity_report.applied, report.applied);

    // Saturating translation.
    let mut saturating_scene = Scene::new();
    assert_eq!(saturating_scene.spawn(), id(1));
    saturating_scene
        .set_transform(id(1), Transform::from_translation([10, -10, 0]))
        .unwrap();
    let saturated = apply_root_motion(
        &mut saturating_scene,
        id(1),
        &RootMotionSample {
            translation_delta_mm: [i64::MAX, i64::MIN, 0],
            rotation_delta_q30: Q_IDENTITY,
        },
    )
    .unwrap();
    assert_eq!(saturated.applied.translation_mm, [i64::MAX, i64::MIN, 0]);
}

#[test]
fn apply_root_motion_errors_leave_the_scene_unchanged() {
    let mut scene = Scene::new();
    assert_eq!(scene.spawn(), id(1));
    scene
        .set_transform(id(1), Transform::from_trs([1, 2, 3], Q_IDENTITY, [1, 1, 1]))
        .unwrap();
    let snapshot = scene.to_text();
    let events = scene.events();

    // Missing entity.
    let error = apply_root_motion(
        &mut scene,
        id(99),
        &RootMotionSample {
            translation_delta_mm: [1, 0, 0],
            rotation_delta_q30: Q_IDENTITY,
        },
    )
    .unwrap_err();
    assert_eq!(error, AnimError::Scene(SceneError::EntityNotFound(id(99))));
    assert_eq!(scene.to_text(), snapshot);
    assert_eq!(scene.events(), events);

    // Invalid delta rotation.
    let error = apply_root_motion(
        &mut scene,
        id(1),
        &RootMotionSample {
            translation_delta_mm: [1, 0, 0],
            rotation_delta_q30: [Q30_ONE, 0, 0, Q30_ONE],
        },
    )
    .unwrap_err();
    assert!(matches!(error, AnimError::InvalidRootMotion(_)));
    assert_eq!(scene.to_text(), snapshot);
    assert_eq!(scene.events(), events);
}

#[test]
fn apply_root_motion_restores_scene_when_write_fails() {
    let limits = SceneLimits {
        max_components_per_entity: 1,
        ..SceneLimits::default()
    };
    let mut scene = Scene::with_limits(limits);
    assert_eq!(scene.spawn(), id(1));
    // One component fills the entity's component budget and there is no
    // transform component yet, so `set_transform` fails with LimitExceeded.
    scene
        .set_component(id(1), "tag", trit_scene::ComponentValue::Int(7))
        .unwrap();
    let snapshot = scene.to_text();
    let event_count = scene.queued_event_count();
    let events = scene.events();

    let error = apply_root_motion(
        &mut scene,
        id(1),
        &RootMotionSample {
            translation_delta_mm: [4, 5, 6],
            rotation_delta_q30: Q90_Z,
        },
    )
    .unwrap_err();
    assert_eq!(
        error,
        AnimError::Scene(SceneError::LimitExceeded {
            what: "components",
            limit: 1,
        })
    );
    assert_eq!(scene.to_text(), snapshot);
    assert_eq!(scene.queued_event_count(), event_count);
    assert_eq!(scene.events(), events);
    assert_eq!(scene.transform(id(1)).unwrap(), Transform::identity());
    assert_eq!(
        scene
            .get_component(id(1), "tag")
            .unwrap()
            .and_then(|value| value.as_i64()),
        Some(7)
    );
}

#[test]
fn root_motion_config_rejects_zero_root_entity() {
    let zero = EntityId(0);
    assert_eq!(
        extract_root_motion(&full_clip(), &RootMotionConfig::new(zero)),
        Err(AnimError::InvalidRootMotion(
            "root_entity must be non-zero".to_owned()
        ))
    );
    assert_eq!(
        sample_root_motion(
            &full_clip(),
            &RootMotionConfig::new(zero),
            0,
            LoopMode::Once
        ),
        Err(AnimError::InvalidRootMotion(
            "root_entity must be non-zero".to_owned()
        ))
    );
    assert_eq!(
        sample_root_motion_between(
            &full_clip(),
            &RootMotionConfig::new(zero),
            0,
            10,
            LoopMode::Once
        ),
        Err(AnimError::InvalidRootMotion(
            "root_entity must be non-zero".to_owned()
        ))
    );
}
