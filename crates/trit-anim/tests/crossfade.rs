use trit_anim::{
    quaternion_is_unit, AnimationClip, AnimationPlayer, ClipPose, Interpolation, Keyframe,
    KeyframeValue, LoopMode, PlayOptions, Track, TrackProperty, TrackTarget,
};
use trit_scene::{ComponentValue, EntityId, Scene, Q16_ONE, Q30_ONE};

const S45: i32 = 759_250_125;

fn id(raw: u64) -> EntityId {
    EntityId::new(raw).unwrap()
}

fn target(entity: u64, property: TrackProperty) -> TrackTarget {
    TrackTarget::new(id(entity), property)
}

fn clip(name: &str, duration_ns: u64, tracks: Vec<Track>) -> AnimationClip {
    AnimationClip::new(name, duration_ns, tracks, Vec::new()).unwrap()
}

fn constant_track(entity: u64, property: TrackProperty, value: KeyframeValue) -> Track {
    Track::new(
        target(entity, property),
        vec![Keyframe::new(0, value, Interpolation::Step)],
    )
}

fn constant_translation(entity: u64, x: i64) -> Track {
    constant_track(
        entity,
        TrackProperty::Translation,
        KeyframeValue::Vec3i([x, 0, 0]),
    )
}

fn constant_rotation(entity: u64, rotation: [i32; 4]) -> Track {
    constant_track(
        entity,
        TrackProperty::Rotation,
        KeyframeValue::QuatQ30(rotation),
    )
}

fn constant_scale(entity: u64, scale: [i32; 3]) -> Track {
    constant_track(entity, TrackProperty::Scale, KeyframeValue::ScaleQ16(scale))
}

fn component_track(entity: u64, name: &str, value: KeyframeValue) -> Track {
    constant_track(entity, TrackProperty::Component(name.to_owned()), value)
}

fn fade_options(fade_ns: u64) -> PlayOptions {
    PlayOptions {
        fade_ns,
        ..PlayOptions::default()
    }
}

fn tx(player: &AnimationPlayer) -> Option<[i64; 3]> {
    player
        .current_pose()
        .unwrap()
        .get(id(1), &TrackProperty::Translation)
        .map(|value| value.as_vec3i().unwrap())
}

#[test]
fn crossfade_translation_midpoint_and_weight_progression() {
    let mut player = AnimationPlayer::new();
    player.add_clip(clip("a", 1_000, vec![constant_translation(1, 0)]));
    player.add_clip(clip("b", 1_000, vec![constant_translation(1, 100)]));

    player.play("a", PlayOptions::default()).unwrap();
    player.advance(100);
    assert_eq!(tx(&player), Some([0, 0, 0]));

    player.play("b", fade_options(100)).unwrap();
    let state = player.state().unwrap();
    assert_eq!(state.clip, "b");
    assert!(state.fading);
    assert_eq!(state.fade_elapsed_ns, 0);
    assert_eq!(state.fade_duration_ns, 100);
    assert_eq!(state.position_ns, 0);
    assert_eq!(state.clip_time_ns, 0);
    assert_eq!(player.active_clip(), Some("b"));
    // Weight 0 before any advance: common tracks show the outgoing value.
    assert_eq!(tx(&player), Some([0, 0, 0]));

    let mut scene = Scene::new();
    let entity = scene.spawn();

    let report = player.advance(25);
    assert!(!report.transition_finished);
    assert!(!report.finished);
    assert!(report.fired_markers.is_empty());
    assert_eq!(tx(&player), Some([25, 0, 0]));
    assert_eq!(player.state().unwrap().fade_elapsed_ns, 25);
    assert!(player.state().unwrap().fading);

    let report = player.advance(25);
    assert!(!report.transition_finished);
    assert_eq!(tx(&player), Some([50, 0, 0]));
    assert_eq!(player.state().unwrap().fade_elapsed_ns, 50);

    let report = player.advance(25);
    assert!(!report.transition_finished);
    assert_eq!(tx(&player), Some([75, 0, 0]));
    let apply = player.apply(&mut scene).unwrap();
    assert_eq!(apply.applied_tracks, 1);
    assert_eq!(apply.applied_entities, 1);
    assert_eq!(apply.missing_entities, Vec::new());
    assert_eq!(scene.transform(entity).unwrap().translation_mm, [75, 0, 0]);

    // Fourth quarter completes the fade: the outgoing layer is released.
    let report = player.advance(25);
    assert!(report.transition_finished);
    assert!(!report.finished);
    let state = player.state().unwrap();
    assert!(!state.fading);
    assert_eq!(state.fade_elapsed_ns, 0);
    assert_eq!(state.fade_duration_ns, 0);
    assert_eq!(state.position_ns, 100);
    assert_eq!(tx(&player), Some([100, 0, 0]));
    player.apply(&mut scene).unwrap();
    assert_eq!(scene.transform(entity).unwrap().translation_mm, [100, 0, 0]);

    // The completion flag is only reported on the completing tick.
    let report = player.advance(10);
    assert!(!report.transition_finished);
    assert_eq!(tx(&player), Some([100, 0, 0]));
}

#[test]
fn crossfade_quaternion_uses_shortest_arc_slerp() {
    let mut player = AnimationPlayer::new();
    player.add_clip(clip(
        "a",
        1_000,
        vec![constant_rotation(1, [0, 0, 0, Q30_ONE])],
    ));
    player.add_clip(clip(
        "b",
        1_000,
        vec![constant_rotation(1, [0, 0, S45, S45])],
    ));
    player.play("a", PlayOptions::default()).unwrap();
    player.advance(10);
    player.play("b", fade_options(100)).unwrap();

    let quat = |player: &AnimationPlayer| {
        player
            .current_pose()
            .unwrap()
            .get(id(1), &TrackProperty::Rotation)
            .unwrap()
            .as_quat_q30()
            .unwrap()
    };
    let expected = |progress: f64| {
        let half_angle = progress * std::f64::consts::FRAC_PI_4;
        [0.0, 0.0, half_angle.sin(), half_angle.cos()]
    };
    let assert_near = |actual: [i32; 4], progress: f64, context: &str| {
        assert!(quaternion_is_unit(actual), "{context}: {actual:?}");
        let one = f64::from(Q30_ONE);
        for (axis, wanted) in expected(progress).iter().enumerate() {
            let target = wanted * one;
            let difference = (f64::from(actual[axis]) - target).abs();
            assert!(
                difference <= 2.0,
                "{context}: axis {axis} = {} expected {target:.2}",
                actual[axis]
            );
        }
    };

    // w = 0: outgoing identity.
    assert_near(quat(&player), 0.0, "weight 0");
    player.advance(50);
    assert_near(quat(&player), 0.5, "weight 0.5");
    // Midpoint is 45 degrees about z.
    let mid = quat(&player);
    assert!((mid[2] - 410_903_207).abs() <= 2);
    assert!((mid[3] - 992_008_094).abs() <= 2);
    player.advance(25);
    assert_near(quat(&player), 0.75, "weight 0.75");
    let report = player.advance(25);
    assert!(report.transition_finished);
    assert_eq!(quat(&player), [0, 0, S45, S45]);
}

#[test]
fn crossfade_scale_blends_and_stays_positive() {
    let mut player = AnimationPlayer::new();
    player.add_clip(clip(
        "a",
        1_000,
        vec![constant_scale(1, [Q16_ONE, 2 * Q16_ONE, 3 * Q16_ONE])],
    ));
    player.add_clip(clip(
        "b",
        1_000,
        vec![constant_scale(1, [3 * Q16_ONE, 4 * Q16_ONE, 5 * Q16_ONE])],
    ));
    player.play("a", PlayOptions::default()).unwrap();
    player.play("b", fade_options(100)).unwrap();
    let scale = |player: &AnimationPlayer| {
        player
            .current_pose()
            .unwrap()
            .get(id(1), &TrackProperty::Scale)
            .unwrap()
            .as_scale_q16()
            .unwrap()
    };
    assert_eq!(scale(&player), [Q16_ONE, 2 * Q16_ONE, 3 * Q16_ONE]);
    player.advance(50);
    assert_eq!(scale(&player), [2 * Q16_ONE, 3 * Q16_ONE, 4 * Q16_ONE]);
    player.advance(25);
    // Quarter weights: 2.5x, 3.5x, 4.5x in Q16.
    assert_eq!(scale(&player), [163_840, 229_376, 294_912]);
    let report = player.advance(25);
    assert!(report.transition_finished);
    assert_eq!(scale(&player), [3 * Q16_ONE, 4 * Q16_ONE, 5 * Q16_ONE]);

    // Tiny scales still round to at least 1 on every axis.
    let mut tiny = AnimationPlayer::new();
    tiny.add_clip(clip("a", 100, vec![constant_scale(1, [1, 2, 1])]));
    tiny.add_clip(clip("b", 100, vec![constant_scale(1, [2, 1, 3])]));
    tiny.play("a", PlayOptions::default()).unwrap();
    tiny.play("b", fade_options(100)).unwrap();
    for step in 0..=10 {
        if step > 0 {
            tiny.advance(10);
        }
        let pose = tiny.current_pose().unwrap();
        let value = pose
            .get(id(1), &TrackProperty::Scale)
            .unwrap()
            .as_scale_q16()
            .unwrap();
        assert!(
            value.iter().all(|&axis| axis >= 1),
            "step {step}: {value:?}"
        );
    }
}

#[test]
fn crossfade_component_values_blend_by_type() {
    let mut player = AnimationPlayer::new();
    player.add_clip(clip(
        "a",
        1_000,
        vec![
            component_track(1, "int_v", KeyframeValue::Int(0)),
            component_track(1, "float_v", KeyframeValue::Float(0.0)),
            component_track(1, "bool_v", KeyframeValue::Bool(false)),
            component_track(1, "text_v", KeyframeValue::Text("old".to_owned())),
            component_track(1, "vec_v", KeyframeValue::Vec3i([0, 0, 0])),
            component_track(1, "switch_v", KeyframeValue::Float(1.0)),
        ],
    ));
    player.add_clip(clip(
        "b",
        1_000,
        vec![
            component_track(1, "int_v", KeyframeValue::Int(10)),
            component_track(1, "float_v", KeyframeValue::Float(1.0)),
            component_track(1, "bool_v", KeyframeValue::Bool(true)),
            component_track(1, "text_v", KeyframeValue::Text("new".to_owned())),
            component_track(1, "vec_v", KeyframeValue::Vec3i([10, 20, 30])),
            component_track(1, "switch_v", KeyframeValue::Text("now text".to_owned())),
        ],
    ));
    player.play("a", PlayOptions::default()).unwrap();
    player.play("b", fade_options(100)).unwrap();
    let value = |player: &AnimationPlayer, name: &str| {
        player
            .current_pose()
            .unwrap()
            .get(id(1), &TrackProperty::Component(name.to_owned()))
            .unwrap()
            .clone()
    };

    // w = 0.49: numeric values blend, booleans/texts/type switches stay old.
    player.advance(49);
    assert_eq!(value(&player, "int_v"), KeyframeValue::Int(5)); // 4.9 -> 5
    assert_eq!(value(&player, "float_v"), KeyframeValue::Float(0.49));
    assert_eq!(value(&player, "bool_v"), KeyframeValue::Bool(false));
    assert_eq!(
        value(&player, "text_v"),
        KeyframeValue::Text("old".to_owned())
    );
    assert_eq!(value(&player, "vec_v"), KeyframeValue::Vec3i([5, 10, 15]));
    assert_eq!(value(&player, "switch_v"), KeyframeValue::Float(1.0));

    // w = 0.5: booleans, texts and mismatched component types switch over.
    player.advance(1);
    assert_eq!(value(&player, "int_v"), KeyframeValue::Int(5));
    assert_eq!(value(&player, "float_v"), KeyframeValue::Float(0.5));
    assert_eq!(value(&player, "bool_v"), KeyframeValue::Bool(true));
    assert_eq!(
        value(&player, "text_v"),
        KeyframeValue::Text("new".to_owned())
    );
    assert_eq!(value(&player, "vec_v"), KeyframeValue::Vec3i([5, 10, 15]));
    assert_eq!(
        value(&player, "switch_v"),
        KeyframeValue::Text("now text".to_owned())
    );

    // w = 0.75: 7.5 -> 8 (ties away from zero), 0.75 float, Vec3i blends.
    player.advance(25);
    assert_eq!(value(&player, "int_v"), KeyframeValue::Int(8));
    assert_eq!(value(&player, "float_v"), KeyframeValue::Float(0.75));
    assert_eq!(value(&player, "vec_v"), KeyframeValue::Vec3i([8, 15, 23])); // 7.5->8, 15, 22.5->23
    assert_eq!(value(&player, "bool_v"), KeyframeValue::Bool(true));
    assert_eq!(
        value(&player, "text_v"),
        KeyframeValue::Text("new".to_owned())
    );
    // Applying writes the blended generic components with matching types.
    let mut scene = Scene::new();
    let entity = scene.spawn();
    player.apply(&mut scene).unwrap();
    assert_eq!(
        scene.get_component(entity, "int_v").unwrap(),
        Some(&ComponentValue::Int(8))
    );
    assert_eq!(
        scene.get_component(entity, "float_v").unwrap(),
        Some(&ComponentValue::Float(0.75))
    );
    assert_eq!(
        scene.get_component(entity, "switch_v").unwrap(),
        Some(&ComponentValue::Text("now text".to_owned()))
    );
}

#[test]
fn crossfade_one_sided_tracks_keep_their_value() {
    let mut player = AnimationPlayer::new();
    player.add_clip(clip(
        "a",
        1_000,
        vec![
            constant_translation(1, 10),
            component_track(1, "a", KeyframeValue::Int(1)),
            component_track(1, "shared", KeyframeValue::Int(0)),
        ],
    ));
    player.add_clip(clip(
        "b",
        1_000,
        vec![
            constant_rotation(1, [0, 0, S45, S45]),
            component_track(1, "b", KeyframeValue::Int(2)),
            component_track(1, "shared", KeyframeValue::Int(100)),
        ],
    ));
    player.play("a", PlayOptions::default()).unwrap();
    player.advance(20);
    player.play("b", fade_options(100)).unwrap();

    let pose = |player: &AnimationPlayer| player.current_pose().unwrap();
    let translation = |pose: &ClipPose| {
        pose.get(id(1), &TrackProperty::Translation)
            .map(|value| value.as_vec3i().unwrap())
    };
    let shared = |pose: &ClipPose| {
        pose.get(id(1), &TrackProperty::Component("shared".to_owned()))
            .unwrap()
            .as_i64()
            .unwrap()
    };
    let has = |pose: &ClipPose, name: &str| {
        pose.get(id(1), &TrackProperty::Component(name.to_owned()))
            .is_some()
    };

    // Incoming-only tracks are at full strength from the start; outgoing-only
    // tracks keep their outgoing value.
    let p = pose(&player);
    assert_eq!(translation(&p), Some([10, 0, 0]));
    assert_eq!(shared(&p), 0);
    assert!(has(&p, "a") && has(&p, "b"));
    assert_eq!(
        p.get(id(1), &TrackProperty::Rotation),
        Some(&KeyframeValue::QuatQ30([0, 0, S45, S45]))
    );
    assert_eq!(
        p.get(id(1), &TrackProperty::Component("b".to_owned())),
        Some(&KeyframeValue::Int(2))
    );

    // Mid-fade: outgoing-only translation stays at 10, shared blends to 50.
    player.advance(50);
    let p = pose(&player);
    assert_eq!(translation(&p), Some([10, 0, 0]));
    assert_eq!(shared(&p), 50);
    assert!(has(&p, "a") && has(&p, "b"));

    let mut scene = Scene::new();
    let entity = scene.spawn();
    player.apply(&mut scene).unwrap();
    assert_eq!(scene.transform(entity).unwrap().translation_mm, [10, 0, 0]);
    assert_eq!(
        scene.get_component(entity, "a").unwrap(),
        Some(&ComponentValue::Int(1))
    );
    assert_eq!(
        scene.get_component(entity, "shared").unwrap(),
        Some(&ComponentValue::Int(50))
    );

    // Just before completion outgoing-only tracks are still unattenuated.
    player.advance(49);
    let p = pose(&player);
    assert_eq!(translation(&p), Some([10, 0, 0]));
    assert_eq!(shared(&p), 99);

    // Completion releases the outgoing layer: outgoing-only tracks vanish
    // from the pose, while the scene keeps the last applied values.
    let report = player.advance(1);
    assert!(report.transition_finished);
    let p = pose(&player);
    assert_eq!(translation(&p), None);
    assert_eq!(shared(&p), 100);
    assert!(!has(&p, "a"));
    assert!(has(&p, "b"));
    assert!(p.get(id(1), &TrackProperty::Rotation).is_some());
    assert_eq!(p.len(), 3);

    player.apply(&mut scene).unwrap();
    assert_eq!(scene.transform(entity).unwrap().translation_mm, [10, 0, 0]);
    assert_eq!(
        scene.get_component(entity, "a").unwrap(),
        Some(&ComponentValue::Int(1))
    );
    assert_eq!(
        scene.get_component(entity, "shared").unwrap(),
        Some(&ComponentValue::Int(100))
    );
    assert_eq!(
        scene.get_component(entity, "b").unwrap(),
        Some(&ComponentValue::Int(2))
    );
}

#[test]
fn play_with_zero_fade_switches_immediately() {
    let mut player = AnimationPlayer::new();
    player.add_clip(clip("a", 1_000, vec![constant_translation(1, 0)]));
    player.add_clip(clip("b", 1_000, vec![constant_translation(1, 100)]));
    player.play("a", PlayOptions::default()).unwrap();
    player.advance(100);
    assert_eq!(tx(&player), Some([0, 0, 0]));

    player
        .play(
            "b",
            PlayOptions {
                fade_ns: 0,
                ..PlayOptions::default()
            },
        )
        .unwrap();
    let state = player.state().unwrap();
    assert!(!state.fading);
    assert_eq!(state.clip, "b");
    assert_eq!(state.position_ns, 0);
    assert_eq!(tx(&player), Some([100, 0, 0]));

    let report = player.advance(10);
    assert!(!report.transition_finished);
    assert_eq!(tx(&player), Some([100, 0, 0]));

    // Playing the first clip into an empty player ignores fade_ns entirely.
    let mut fresh = AnimationPlayer::new();
    fresh.add_clip(clip("a", 1_000, vec![constant_translation(1, 0)]));
    fresh.play("a", fade_options(500)).unwrap();
    let state = fresh.state().unwrap();
    assert!(!state.fading);
    assert_eq!(state.fade_duration_ns, 0);
    assert_eq!(fresh.advance(10), trit_anim::AdvanceReport::default());
}

#[test]
fn play_mid_fade_replaces_target_and_drops_older_outgoing() {
    let mut player = AnimationPlayer::new();
    player.add_clip(clip("a", 1_000, vec![constant_translation(1, 0)]));
    player.add_clip(clip("b", 1_000, vec![constant_translation(1, 100)]));
    player.add_clip(clip("c", 1_000, vec![constant_translation(1, 300)]));

    player.play("a", PlayOptions::default()).unwrap();
    player.advance(10);
    player.play("b", fade_options(100)).unwrap();
    player.advance(50);
    assert_eq!(tx(&player), Some([50, 0, 0]));
    assert_eq!(player.state().unwrap().fade_elapsed_ns, 50);

    // Re-target mid-fade: `b` (at raw position 50) becomes the outgoing layer,
    // `a` is dropped, and a fresh 100 ns fade starts at elapsed 0.
    player.play("c", fade_options(100)).unwrap();
    let state = player.state().unwrap();
    assert_eq!(state.clip, "c");
    assert_eq!(state.position_ns, 0);
    assert!(state.fading);
    assert_eq!(state.fade_elapsed_ns, 0);
    assert_eq!(state.fade_duration_ns, 100);
    // Weight 0 shows `b`'s value (100), proving `a` (0) is gone.
    assert_eq!(tx(&player), Some([100, 0, 0]));

    let report = player.advance(50);
    assert!(!report.transition_finished);
    // Halfway between b (100) and c (300).
    assert_eq!(tx(&player), Some([200, 0, 0]));
    // b kept advancing as the outgoing layer during the new fade.
    let report = player.advance(50);
    assert!(report.transition_finished);
    assert_eq!(tx(&player), Some([300, 0, 0]));
    assert!(!player.state().unwrap().fading);
    assert_eq!(player.state().unwrap().position_ns, 100);
}

#[test]
fn restarting_same_clip_with_fade_crossfades_old_position_to_zero() {
    let slide_clip = AnimationClip::new(
        "a",
        1_000,
        vec![Track::new(
            target(1, TrackProperty::Translation),
            vec![
                Keyframe::new(0, KeyframeValue::Vec3i([0, 0, 0]), Interpolation::Linear),
                Keyframe::new(
                    1_000,
                    KeyframeValue::Vec3i([1_000, 0, 0]),
                    Interpolation::Linear,
                ),
            ],
        )],
        Vec::new(),
    )
    .unwrap();
    let mut player = AnimationPlayer::new();
    player.add_clip(slide_clip);
    player.play("a", PlayOptions::default()).unwrap();
    player.advance(400);
    assert_eq!(tx(&player), Some([400, 0, 0]));

    // restart = true (default): old layer continues from 400, new layer starts
    // at 0, fading over 100 ns.
    player.play("a", fade_options(100)).unwrap();
    assert_eq!(tx(&player), Some([400, 0, 0]));
    let state = player.state().unwrap();
    assert_eq!(state.clip, "a");
    assert_eq!(state.position_ns, 0);
    assert!(state.fading);

    // After 50 ns: old layer is at 450, new layer at 50 -> blend 250.
    let report = player.advance(50);
    assert!(!report.transition_finished);
    assert_eq!(tx(&player), Some([250, 0, 0]));
    // After 100 ns: fade completes; new layer is at 100.
    let report = player.advance(50);
    assert!(report.transition_finished);
    assert_eq!(tx(&player), Some([100, 0, 0]));
    let state = player.state().unwrap();
    assert_eq!(state.position_ns, 100);
    assert!(!state.fading);
}

#[test]
fn repeated_small_advances_match_one_large_advance() {
    let build = || {
        let mut player = AnimationPlayer::new();
        player.add_clip(clip("a", 1_000, vec![constant_translation(1, 0)]));
        player.add_clip(clip("b", 1_000, vec![constant_translation(1, 100)]));
        player.play("a", PlayOptions::default()).unwrap();
        player.play("b", fade_options(100)).unwrap();
        player
    };
    let mut stepped = build();
    let mut single = build();
    for _ in 0..5 {
        let report = stepped.advance(10);
        assert!(!report.transition_finished);
    }
    let report = single.advance(50);
    assert!(!report.transition_finished);
    assert_eq!(stepped.state(), single.state());
    assert_eq!(
        stepped.current_pose().unwrap(),
        single.current_pose().unwrap()
    );
    assert_eq!(tx(&stepped), Some([50, 0, 0]));

    // Completing the fade: five more small steps vs one large step.
    for step in 0..5 {
        let report = stepped.advance(10);
        assert_eq!(report.transition_finished, step == 4);
    }
    let report = single.advance(50);
    assert!(report.transition_finished);
    assert_eq!(stepped.state(), single.state());
    assert_eq!(
        stepped.current_pose().unwrap(),
        single.current_pose().unwrap()
    );
    assert_eq!(tx(&stepped), Some([100, 0, 0]));

    let mut scene_a = Scene::new();
    let mut scene_b = Scene::new();
    let _ = scene_a.spawn();
    let _ = scene_b.spawn();
    stepped.apply(&mut scene_a).unwrap();
    single.apply(&mut scene_b).unwrap();
    assert_eq!(scene_a.to_text(), scene_b.to_text());
}

#[test]
fn outgoing_layer_keeps_looping_during_fade() {
    let looping = AnimationClip::new(
        "loop",
        100,
        vec![Track::new(
            target(1, TrackProperty::Translation),
            vec![
                Keyframe::new(0, KeyframeValue::Vec3i([0, 0, 0]), Interpolation::Linear),
                Keyframe::new(
                    100,
                    KeyframeValue::Vec3i([100, 0, 0]),
                    Interpolation::Linear,
                ),
            ],
        )],
        Vec::new(),
    )
    .unwrap();
    let mut player = AnimationPlayer::new();
    player.add_clip(looping);
    player.add_clip(clip("target", 1_000, vec![constant_translation(1, 100)]));
    player
        .play(
            "loop",
            PlayOptions {
                loop_mode: LoopMode::Loop,
                ..PlayOptions::default()
            },
        )
        .unwrap();
    player.advance(150);
    assert_eq!(tx(&player), Some([50, 0, 0])); // raw 150 -> clip time 50

    player.play("target", fade_options(100)).unwrap();
    // 25 ns later: outgoing raw 175 -> clip time 75; w = 0.25.
    // lerp(75, 100, 0.25) = 81.25 -> 81.
    player.advance(25);
    assert_eq!(tx(&player), Some([81, 0, 0]));
    // 25 ns later: outgoing raw 200 -> wrapped to clip time 0; w = 0.5.
    // lerp(0, 100, 0.5) = 50.
    let report = player.advance(25);
    assert!(!report.transition_finished);
    assert_eq!(tx(&player), Some([50, 0, 0]));
    // 50 ns later the fade completes with the incoming clip's value.
    let report = player.advance(50);
    assert!(report.transition_finished);
    assert_eq!(tx(&player), Some([100, 0, 0]));
}

#[test]
fn failed_play_during_fade_leaves_state_untouched() {
    let mut player = AnimationPlayer::new();
    player.add_clip(clip("a", 1_000, vec![constant_translation(1, 0)]));
    player.add_clip(clip("b", 1_000, vec![constant_translation(1, 100)]));
    player.play("a", PlayOptions::default()).unwrap();
    player.play("b", fade_options(100)).unwrap();
    player.advance(25);
    let before = player.state();
    assert_eq!(
        player.play("missing", fade_options(50)).unwrap_err(),
        trit_anim::AnimError::UnknownClip("missing".to_owned())
    );
    assert_eq!(
        player
            .play(
                "a",
                PlayOptions {
                    fade_ns: 50,
                    speed_q16: 0,
                    ..PlayOptions::default()
                }
            )
            .unwrap_err(),
        trit_anim::AnimError::InvalidSpeed(0)
    );
    assert_eq!(player.state(), before);
    assert_eq!(tx(&player), Some([25, 0, 0]));
    player.advance(25);
    assert_eq!(tx(&player), Some([50, 0, 0]));
}

#[test]
fn seek_during_fade_only_moves_active_layer() {
    let mut player = AnimationPlayer::new();
    player.add_clip(clip("a", 1_000, vec![constant_translation(1, 0)]));
    let incoming = AnimationClip::new(
        "b",
        1_000,
        vec![Track::new(
            target(1, TrackProperty::Translation),
            vec![
                Keyframe::new(0, KeyframeValue::Vec3i([0, 0, 0]), Interpolation::Linear),
                Keyframe::new(
                    1_000,
                    KeyframeValue::Vec3i([1_000, 0, 0]),
                    Interpolation::Linear,
                ),
            ],
        )],
        Vec::new(),
    )
    .unwrap();
    player.add_clip(incoming);
    player.play("a", PlayOptions::default()).unwrap();
    player.play("b", fade_options(100)).unwrap();
    player.seek(600).unwrap();
    let state = player.state().unwrap();
    assert_eq!(state.position_ns, 600);
    assert_eq!(state.clip_time_ns, 600);
    assert_eq!(state.fade_elapsed_ns, 0);
    assert!(state.fading);
    // w = 0 -> outgoing value 0; outgoing layer is untouched by the seek.
    assert_eq!(tx(&player), Some([0, 0, 0]));
    player.advance(100);
    assert!(!player.state().unwrap().fading);
    // Fade completed with incoming at 700.
    assert_eq!(tx(&player), Some([700, 0, 0]));
}
