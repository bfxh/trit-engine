use std::collections::BTreeMap;

use trit_anim::{
    quaternion_is_unit, sample_blend_tree, AnimError, AnimationClip, AnimationLayerStack,
    BlendChild, BlendPoint, BlendTree, ClipPose, Interpolation, Keyframe, KeyframeValue, LoopMode,
    ParameterValue, Track, TrackProperty, TrackTarget, MAX_LAYERS, MAX_PARAMETERS,
};
use trit_scene::{
    ComponentValue, EntityId, Scene, SceneError, SceneLimits, Transform, Q16_ONE, Q30_ONE,
};

const S45: i32 = 759_250_125;

fn id(raw: u64) -> EntityId {
    EntityId::new(raw).unwrap()
}

fn target(entity: u64, property: TrackProperty) -> TrackTarget {
    TrackTarget::new(id(entity), property)
}

fn constant(entity: u64, property: TrackProperty, value: KeyframeValue) -> Track {
    Track::new(
        target(entity, property),
        vec![Keyframe::new(0, value, Interpolation::Step)],
    )
}

fn clip(name: &str, duration_ns: u64, tracks: Vec<Track>) -> AnimationClip {
    AnimationClip::new(name, duration_ns, tracks, Vec::new()).unwrap()
}

fn translation_clip(name: &str, x: i64) -> AnimationClip {
    clip(
        name,
        1_000,
        vec![constant(
            1,
            TrackProperty::Translation,
            KeyframeValue::Vec3i([x, 0, 0]),
        )],
    )
}

fn slide_clip(name: &str, duration_ns: u64, end_x: i64) -> AnimationClip {
    clip(
        name,
        duration_ns,
        vec![Track::new(
            target(1, TrackProperty::Translation),
            vec![
                Keyframe::new(0, KeyframeValue::Vec3i([0, 0, 0]), Interpolation::Linear),
                Keyframe::new(
                    duration_ns,
                    KeyframeValue::Vec3i([end_x, 0, 0]),
                    Interpolation::Linear,
                ),
            ],
        )],
    )
}

fn clip_tree(name: &str) -> BlendTree {
    BlendTree::clip(name, LoopMode::Loop)
}

fn tx(pose: &ClipPose) -> Option<[i64; 3]> {
    pose.get(id(1), &TrackProperty::Translation)
        .map(|value| value.as_vec3i().unwrap())
}

fn component(pose: &ClipPose, name: &str) -> Option<KeyframeValue> {
    pose.get(id(1), &TrackProperty::Component(name.to_owned()))
        .cloned()
}

#[test]
fn layer_management_validation_and_registration_order() {
    let mut stack = AnimationLayerStack::new();
    assert_eq!(stack, AnimationLayerStack::default());
    assert!(stack.is_empty());
    assert_eq!(stack.len(), 0);
    assert!(stack.layers().is_empty());
    assert!(stack.layer_names().is_empty());
    assert_eq!(stack.sample().unwrap(), ClipPose::new());
    let mut scene = Scene::new();
    let entity = scene.spawn();
    let before = scene.to_text();
    assert_eq!(
        stack.apply(&mut scene).unwrap(),
        trit_anim::ApplyReport::default()
    );
    assert_eq!(scene.to_text(), before);
    assert_eq!(scene.transform(entity).unwrap(), Transform::identity());

    assert_eq!(stack.add_clip(translation_clip("a", 0)), None);
    assert_eq!(stack.add_clip(translation_clip("b", 100)), None);
    assert_eq!(stack.clip_names(), vec!["a", "b"]);
    assert!(stack.clip("a").is_some());
    assert!(stack.clip("missing").is_none());

    stack
        .add_layer("base", Q16_ONE, Q16_ONE, clip_tree("a"))
        .unwrap();
    stack
        .add_layer("overlay", Q16_ONE / 2, 2 * Q16_ONE, clip_tree("b"))
        .unwrap();
    assert_eq!(stack.len(), 2);
    assert!(!stack.is_empty());
    assert_eq!(stack.layer_names(), vec!["base", "overlay"]);
    let base = stack.layer("base").unwrap();
    assert_eq!(base.name, "base");
    assert_eq!(base.weight_q16, Q16_ONE);
    assert_eq!(base.speed_q16, Q16_ONE);
    assert_eq!(base.time_ns, 0);
    assert_eq!(base.tree, clip_tree("a"));
    assert_eq!(stack.layers()[1].name, "overlay");
    assert_eq!(stack.layers()[1].speed_q16, 2 * Q16_ONE);
    assert!(stack.layer("missing").is_none());

    // Layer name validation.
    assert!(matches!(
        stack.add_layer("", Q16_ONE, Q16_ONE, clip_tree("a")),
        Err(AnimError::InvalidName {
            what: "layer name",
            ..
        })
    ));
    let long = "l".repeat(65);
    assert!(matches!(
        stack.add_layer(&long, Q16_ONE, Q16_ONE, clip_tree("a")),
        Err(AnimError::InvalidName {
            what: "layer name",
            ..
        })
    ));
    assert!(matches!(
        stack.add_layer("bad\nlayer", Q16_ONE, Q16_ONE, clip_tree("a")),
        Err(AnimError::InvalidName {
            what: "layer name",
            ..
        })
    ));
    // Duplicate names.
    assert!(matches!(
        stack.add_layer("base", Q16_ONE, Q16_ONE, clip_tree("a")),
        Err(AnimError::InvalidLayer { name, .. }) if name == "base"
    ));
    // Negative weights and non-positive speeds.
    assert!(matches!(
        stack.add_layer("bad_weight", -1, Q16_ONE, clip_tree("a")),
        Err(AnimError::InvalidLayer { name, .. }) if name == "bad_weight"
    ));
    for bad in [0, -1, i32::MIN] {
        assert_eq!(
            stack.add_layer("bad_speed", Q16_ONE, bad, clip_tree("a")),
            Err(AnimError::InvalidSpeed(bad))
        );
    }
    // Invalid trees are rejected at add time.
    let one_child = BlendTree::blend(vec![BlendChild::new(Q16_ONE, clip_tree("a"))]);
    assert!(matches!(
        stack.add_layer("bad_tree", Q16_ONE, Q16_ONE, one_child),
        Err(AnimError::InvalidBlendTree(_))
    ));
    assert!(matches!(
        stack.add_layer("bad_clip", Q16_ONE, Q16_ONE, clip_tree("")),
        Err(AnimError::InvalidName {
            what: "clip name",
            ..
        })
    ));
    assert_eq!(stack.len(), 2);

    // Weight updates.
    assert_eq!(
        stack.set_layer_weight("missing", Q16_ONE),
        Err(AnimError::UnknownLayer("missing".to_owned()))
    );
    assert!(matches!(
        stack.set_layer_weight("base", -5),
        Err(AnimError::InvalidLayer { name, .. }) if name == "base"
    ));
    stack.set_layer_weight("base", 0).unwrap();
    assert_eq!(stack.layer("base").unwrap().weight_q16, 0);
    assert_eq!(stack.layer("overlay").unwrap().weight_q16, Q16_ONE / 2);

    // Removal keeps the remaining layers untouched and returns whether the
    // layer existed.
    assert!(!stack.remove_layer("missing"));
    assert!(stack.remove_layer("overlay"));
    assert!(!stack.remove_layer("overlay"));
    assert_eq!(stack.layer_names(), vec!["base"]);
    assert_eq!(stack.len(), 1);
}

#[test]
fn layer_limits_and_zero_weight_behaviour() {
    // All layers at zero weight (or none at all) sample to an empty pose.
    let mut stack = AnimationLayerStack::new();
    stack.add_clip(translation_clip("a", 50));
    stack.add_layer("zero", 0, Q16_ONE, clip_tree("a")).unwrap();
    assert_eq!(stack.sample().unwrap(), ClipPose::new());
    // A zero-weight layer is not sampled: its broken tree does not matter.
    stack.add_clip(translation_clip("b", 100));
    stack
        .add_layer("broken_zero", 0, Q16_ONE, clip_tree("ghost"))
        .unwrap();
    assert_eq!(stack.sample().unwrap(), ClipPose::new());
    // Raising its weight surfaces the sampling error.
    stack.set_layer_weight("broken_zero", Q16_ONE).unwrap();
    assert_eq!(
        stack.sample().unwrap_err(),
        AnimError::UnknownClip("ghost".to_owned())
    );
    stack.set_layer_weight("broken_zero", 0).unwrap();
    assert_eq!(stack.sample().unwrap(), ClipPose::new());
    // Raising the valid layer's weight samples it at full strength.
    stack.set_layer_weight("zero", 3 * Q16_ONE).unwrap();
    assert_eq!(tx(&stack.sample().unwrap()), Some([50, 0, 0]));

    // Layer count limit.
    let mut stack = AnimationLayerStack::new();
    stack.add_clip(translation_clip("a", 0));
    for index in 0..MAX_LAYERS {
        stack
            .add_layer(&format!("layer{index}"), Q16_ONE, Q16_ONE, clip_tree("a"))
            .unwrap();
    }
    assert_eq!(stack.len(), MAX_LAYERS);
    assert_eq!(
        stack.add_layer("overflow", Q16_ONE, Q16_ONE, clip_tree("a")),
        Err(AnimError::LimitExceeded {
            what: "layers",
            limit: MAX_LAYERS,
            actual: MAX_LAYERS + 1,
        })
    );
}

#[test]
fn single_layer_full_weight_equals_tree_sample() {
    let a = slide_clip("a", 100, 100);
    let b = slide_clip("b", 100, 200);
    let tree = BlendTree::blend_1d(
        "speed",
        vec![
            BlendPoint::new(0.0, clip_tree("a")),
            BlendPoint::new(1.0, clip_tree("b")),
        ],
    );
    let registry: BTreeMap<String, AnimationClip> =
        [("a".to_owned(), a.clone()), ("b".to_owned(), b.clone())]
            .into_iter()
            .collect();
    let mut parameters = BTreeMap::new();
    parameters.insert("speed".to_owned(), ParameterValue::Float(0.5));

    for weight in [Q16_ONE, 3 * Q16_ONE, 1] {
        let mut stack = AnimationLayerStack::new();
        stack.add_clip(a.clone());
        stack.add_clip(b.clone());
        stack
            .add_layer("only", weight, Q16_ONE, tree.clone())
            .unwrap();
        stack.set_float("speed", 0.5).unwrap();
        // At time 0.
        let expected = sample_blend_tree(&tree, &registry, 0, &parameters).unwrap();
        assert_eq!(stack.sample().unwrap(), expected);
        // After advancing: leaves sample at the layer clock (Loop mapped).
        for step in [25_u64, 20, 90] {
            stack.advance(step);
            let time_ns = stack.layer("only").unwrap().time_ns;
            let expected = sample_blend_tree(&tree, &registry, time_ns, &parameters).unwrap();
            let actual = stack.sample().unwrap();
            assert_eq!(actual, expected, "weight {weight} time {time_ns}");
        }
    }

    // Concrete value check: at layer time 25, a is at 25 and b at 50, blended
    // halfway -> 37.5 -> 38.
    let mut stack = AnimationLayerStack::new();
    stack.add_clip(slide_clip("a", 100, 100));
    stack.add_clip(slide_clip("b", 100, 200));
    stack.add_layer("only", Q16_ONE, Q16_ONE, tree).unwrap();
    stack.set_float("speed", 0.5).unwrap();
    stack.advance(25);
    assert_eq!(tx(&stack.sample().unwrap()), Some([38, 0, 0]));
}

#[test]
fn multi_layer_mix_by_type_and_normalized_weights() {
    let rich = |name: &str,
                translation: [i64; 3],
                rotation: [i32; 4],
                scale: [i32; 3],
                int_v: i64,
                float_v: f64,
                bool_v: bool,
                text_v: &str,
                switch_v: KeyframeValue,
                only: Option<(&str, KeyframeValue)>| {
        let mut tracks = vec![
            constant(
                1,
                TrackProperty::Translation,
                KeyframeValue::Vec3i(translation),
            ),
            constant(1, TrackProperty::Rotation, KeyframeValue::QuatQ30(rotation)),
            constant(1, TrackProperty::Scale, KeyframeValue::ScaleQ16(scale)),
            constant(
                1,
                TrackProperty::Component("int_v".to_owned()),
                KeyframeValue::Int(int_v),
            ),
            constant(
                1,
                TrackProperty::Component("float_v".to_owned()),
                KeyframeValue::Float(float_v),
            ),
            constant(
                1,
                TrackProperty::Component("bool_v".to_owned()),
                KeyframeValue::Bool(bool_v),
            ),
            constant(
                1,
                TrackProperty::Component("text_v".to_owned()),
                KeyframeValue::Text(text_v.to_owned()),
            ),
            constant(1, TrackProperty::Component("switch_v".to_owned()), switch_v),
        ];
        if let Some((component, value)) = only {
            tracks.push(constant(
                1,
                TrackProperty::Component(component.to_owned()),
                value,
            ));
        }
        clip(name, 1_000, tracks)
    };
    let mut stack = AnimationLayerStack::new();
    stack.add_clip(rich(
        "a",
        [0, 0, 0],
        [0, 0, 0, Q30_ONE],
        [Q16_ONE, 2 * Q16_ONE, 3 * Q16_ONE],
        0,
        0.0,
        false,
        "old",
        KeyframeValue::Float(1.0),
        Some(("only_a", KeyframeValue::Int(5))),
    ));
    stack.add_clip(rich(
        "b",
        [10, 20, 30],
        [0, 0, S45, S45],
        [3 * Q16_ONE, 4 * Q16_ONE, 5 * Q16_ONE],
        10,
        1.0,
        true,
        "new",
        KeyframeValue::Text("now text".to_owned()),
        Some(("only_b", KeyframeValue::Int(7))),
    ));
    stack
        .add_layer("a", Q16_ONE, Q16_ONE, clip_tree("a"))
        .unwrap();
    stack
        .add_layer("b", 3 * Q16_ONE, Q16_ONE, clip_tree("b"))
        .unwrap();

    let assert_quat_near = |actual: [i32; 4], progress: f64, context: &str| {
        assert!(quaternion_is_unit(actual), "{context}: {actual:?}");
        let one = f64::from(Q30_ONE);
        let half_angle = progress * std::f64::consts::FRAC_PI_4;
        let expected = [0.0, 0.0, half_angle.sin(), half_angle.cos()];
        for (axis, wanted) in expected.iter().enumerate() {
            let target = wanted * one;
            let difference = (f64::from(actual[axis]) - target).abs();
            assert!(
                difference <= 2.0,
                "{context}: axis {axis} = {} expected {target:.2}",
                actual[axis]
            );
        }
    };

    // Weights 1:3 are normalized to incoming weight 0.75 (not clamped).
    let pose = stack.sample().unwrap();
    assert_eq!(tx(&pose), Some([8, 15, 23]));
    assert_quat_near(
        pose.get(id(1), &TrackProperty::Rotation)
            .unwrap()
            .as_quat_q30()
            .unwrap(),
        0.75,
        "layer weight 0.75",
    );
    assert_eq!(
        pose.get(id(1), &TrackProperty::Scale)
            .unwrap()
            .as_scale_q16(),
        Some([163_840, 229_376, 294_912])
    );
    assert_eq!(component(&pose, "int_v"), Some(KeyframeValue::Int(8)));
    assert_eq!(
        component(&pose, "float_v"),
        Some(KeyframeValue::Float(0.75))
    );
    assert_eq!(component(&pose, "bool_v"), Some(KeyframeValue::Bool(true)));
    assert_eq!(
        component(&pose, "text_v"),
        Some(KeyframeValue::Text("new".to_owned()))
    );
    assert_eq!(
        component(&pose, "switch_v"),
        Some(KeyframeValue::Text("now text".to_owned()))
    );
    assert_eq!(component(&pose, "only_a"), Some(KeyframeValue::Int(5)));
    assert_eq!(component(&pose, "only_b"), Some(KeyframeValue::Int(7)));

    // Equal weights: incoming weight 0.5.
    stack.set_layer_weight("b", Q16_ONE).unwrap();
    let pose = stack.sample().unwrap();
    assert_eq!(tx(&pose), Some([5, 10, 15]));
    assert_eq!(component(&pose, "int_v"), Some(KeyframeValue::Int(5)));
    assert_eq!(component(&pose, "float_v"), Some(KeyframeValue::Float(0.5)));
    assert_eq!(component(&pose, "bool_v"), Some(KeyframeValue::Bool(true)));
    assert_eq!(
        component(&pose, "text_v"),
        Some(KeyframeValue::Text("new".to_owned()))
    );
    assert_eq!(
        component(&pose, "switch_v"),
        Some(KeyframeValue::Text("now text".to_owned()))
    );

    // Weight 0 removes the layer completely, including its one-sided tracks.
    stack.set_layer_weight("b", 0).unwrap();
    let pose = stack.sample().unwrap();
    assert_eq!(tx(&pose), Some([0, 0, 0]));
    assert_eq!(component(&pose, "int_v"), Some(KeyframeValue::Int(0)));
    assert_eq!(component(&pose, "float_v"), Some(KeyframeValue::Float(0.0)));
    assert_eq!(component(&pose, "bool_v"), Some(KeyframeValue::Bool(false)));
    assert_eq!(
        component(&pose, "text_v"),
        Some(KeyframeValue::Text("old".to_owned()))
    );
    assert_eq!(
        component(&pose, "switch_v"),
        Some(KeyframeValue::Float(1.0))
    );
    assert_eq!(component(&pose, "only_a"), Some(KeyframeValue::Int(5)));
    assert_eq!(component(&pose, "only_b"), None);

    // All layers zero: empty pose.
    stack.set_layer_weight("a", 0).unwrap();
    assert_eq!(stack.sample().unwrap(), ClipPose::new());
}

#[test]
fn layer_speed_time_accumulation_and_loop_mapping() {
    // Each layer has its own clock driven by its own speed.
    let mut stack = AnimationLayerStack::new();
    stack.add_clip(slide_clip("slide", 100, 100));
    stack
        .add_layer(
            "once",
            Q16_ONE,
            Q16_ONE,
            BlendTree::clip("slide", LoopMode::Once),
        )
        .unwrap();
    stack
        .add_layer(
            "looping",
            Q16_ONE,
            2 * Q16_ONE,
            BlendTree::clip("slide", LoopMode::Loop),
        )
        .unwrap();
    stack
        .add_layer(
            "ping",
            Q16_ONE,
            Q16_ONE / 2,
            BlendTree::clip("slide", LoopMode::PingPong),
        )
        .unwrap();
    stack.advance(30);
    assert_eq!(stack.layer("once").unwrap().time_ns, 30);
    assert_eq!(stack.layer("looping").unwrap().time_ns, 60);
    // 30 * 0.5 = 15.
    assert_eq!(stack.layer("ping").unwrap().time_ns, 15);
    stack.advance(10);
    assert_eq!(stack.layer("once").unwrap().time_ns, 40);
    assert_eq!(stack.layer("looping").unwrap().time_ns, 80);
    assert_eq!(stack.layer("ping").unwrap().time_ns, 20);

    // Single-layer stacks: the sampled pose follows the leaf loop mode.
    let single = |mode: LoopMode, speed: i32| {
        let mut stack = AnimationLayerStack::new();
        stack.add_clip(slide_clip("slide", 100, 100));
        stack
            .add_layer("only", Q16_ONE, speed, BlendTree::clip("slide", mode))
            .unwrap();
        stack
    };
    // Once clamps at the end.
    let mut once = single(LoopMode::Once, Q16_ONE);
    once.advance(150);
    assert_eq!(once.layer("only").unwrap().time_ns, 150);
    assert_eq!(tx(&once.sample().unwrap()), Some([100, 0, 0]));
    once.advance(50);
    assert_eq!(once.layer("only").unwrap().time_ns, 200);
    assert_eq!(tx(&once.sample().unwrap()), Some([100, 0, 0]));

    // Loop wraps at the duration boundary.
    let mut looping = single(LoopMode::Loop, Q16_ONE);
    looping.advance(150);
    assert_eq!(tx(&looping.sample().unwrap()), Some([50, 0, 0]));
    looping.advance(30);
    assert_eq!(tx(&looping.sample().unwrap()), Some([80, 0, 0]));
    looping.advance(30);
    assert_eq!(looping.layer("only").unwrap().time_ns, 210);
    assert_eq!(tx(&looping.sample().unwrap()), Some([10, 0, 0]));

    // PingPong reflects at the duration.
    let mut ping = single(LoopMode::PingPong, Q16_ONE);
    ping.advance(150);
    assert_eq!(tx(&ping.sample().unwrap()), Some([50, 0, 0]));
    ping.advance(60);
    assert_eq!(ping.layer("only").unwrap().time_ns, 210);
    assert_eq!(tx(&ping.sample().unwrap()), Some([10, 0, 0]));
    ping.advance(40);
    assert_eq!(ping.layer("only").unwrap().time_ns, 250);
    assert_eq!(tx(&ping.sample().unwrap()), Some([50, 0, 0]));
}

#[test]
fn layer_speed_rounding_zero_weight_advance_and_saturation() {
    // 0.5x speed: 3 ns * 0.5 = 1.5 -> 2 (ties away from zero).
    let mut stack = AnimationLayerStack::new();
    stack.add_clip(slide_clip("slide", 1_000_000, 100));
    stack
        .add_layer("half", Q16_ONE, Q16_ONE / 2, clip_tree("slide"))
        .unwrap();
    stack.advance(3);
    assert_eq!(stack.layer("half").unwrap().time_ns, 2);
    stack.advance(3);
    assert_eq!(stack.layer("half").unwrap().time_ns, 4);
    // 1/65536x: 32767 ns -> 0.49998 -> 0; 32768 ns -> 0.5 -> 1.
    let mut stack = AnimationLayerStack::new();
    stack.add_clip(slide_clip("slide", 1_000_000, 100));
    stack
        .add_layer("tiny", Q16_ONE, 1, clip_tree("slide"))
        .unwrap();
    stack.advance(32_767);
    assert_eq!(stack.layer("tiny").unwrap().time_ns, 0);
    stack.advance(32_768);
    assert_eq!(stack.layer("tiny").unwrap().time_ns, 1);

    // Zero-weight layers still advance, so raising their weight resumes from
    // the elapsed time.
    let mut stack = AnimationLayerStack::new();
    stack.add_clip(slide_clip("slide", 100, 100));
    stack
        .add_layer(
            "muted",
            0,
            2 * Q16_ONE,
            BlendTree::clip("slide", LoopMode::Loop),
        )
        .unwrap();
    stack.advance(10);
    assert_eq!(stack.layer("muted").unwrap().time_ns, 20);
    assert_eq!(stack.sample().unwrap(), ClipPose::new());
    stack.set_layer_weight("muted", Q16_ONE).unwrap();
    assert_eq!(tx(&stack.sample().unwrap()), Some([20, 0, 0]));

    // Saturation: huge steps clamp the layer clock at u64::MAX and sampling
    // stays well-defined.
    let mut stack = AnimationLayerStack::new();
    stack.add_clip(slide_clip("slide", 100, 100));
    stack
        .add_layer(
            "fast",
            Q16_ONE,
            i32::MAX,
            BlendTree::clip("slide", LoopMode::Loop),
        )
        .unwrap();
    stack.advance(u64::MAX);
    assert_eq!(stack.layer("fast").unwrap().time_ns, u64::MAX);
    stack.advance(1);
    assert_eq!(stack.layer("fast").unwrap().time_ns, u64::MAX);
    assert!(stack.sample().is_ok());
}

#[test]
fn layer_parameters_and_sample_errors() {
    let mut stack = AnimationLayerStack::new();
    stack.add_clip(translation_clip("a", 0));
    stack.add_clip(translation_clip("b", 100));
    let tree = BlendTree::blend_1d(
        "speed",
        vec![
            BlendPoint::new(0.0, clip_tree("a")),
            BlendPoint::new(1.0, clip_tree("b")),
        ],
    );
    stack.add_layer("only", Q16_ONE, Q16_ONE, tree).unwrap();

    // Missing parameter is a sample error, not an add error.
    assert_eq!(
        stack.sample().unwrap_err(),
        AnimError::UnknownParameter("speed".to_owned())
    );
    // Wrong type is a sample error.
    stack.set_bool("speed", true).unwrap();
    assert!(matches!(
        stack.sample(),
        Err(AnimError::InvalidParameter { name, .. }) if name == "speed"
    ));
    // Type changes are rejected by the setter.
    assert!(matches!(
        stack.set_float("speed", 0.5),
        Err(AnimError::InvalidParameter { name, .. }) if name == "speed"
    ));
    assert_eq!(stack.parameter("speed"), Some(ParameterValue::Bool(true)));

    // Parameter validation and helpers.
    let mut stack = AnimationLayerStack::new();
    stack.set_float("speed", 0.5).unwrap();
    stack.set_bool("flag", true).unwrap();
    stack
        .set_parameter("other", ParameterValue::Float(2.0))
        .unwrap();
    assert_eq!(stack.parameter("speed"), Some(ParameterValue::Float(0.5)));
    assert_eq!(stack.parameter("flag"), Some(ParameterValue::Bool(true)));
    assert_eq!(stack.parameter("missing"), None);
    let names: Vec<&str> = stack.parameters().keys().map(String::as_str).collect();
    assert_eq!(names, vec!["flag", "other", "speed"]);
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert!(matches!(
            stack.set_float("bad", bad),
            Err(AnimError::InvalidParameter { name, .. }) if name == "bad"
        ));
    }
    assert_eq!(stack.parameter("bad"), None);
    assert!(matches!(
        stack.set_bool("", true),
        Err(AnimError::InvalidName {
            what: "parameter name",
            ..
        })
    ));
    assert!(matches!(
        stack.set_float("bad\u{0002}name", 1.0),
        Err(AnimError::InvalidName {
            what: "parameter name",
            ..
        })
    ));

    // Parameter limit.
    let mut limited = AnimationLayerStack::new();
    for index in 0..MAX_PARAMETERS {
        limited.set_bool(&format!("p{index}"), true).unwrap();
    }
    assert_eq!(
        limited.set_bool("overflow", true),
        Err(AnimError::LimitExceeded {
            what: "parameters",
            limit: MAX_PARAMETERS,
            actual: MAX_PARAMETERS + 1,
        })
    );
    // Existing names can still be updated at the limit.
    limited.set_bool("p0", false).unwrap();
    assert_eq!(limited.parameter("p0"), Some(ParameterValue::Bool(false)));

    // Unknown clip at sample time; removing and re-adding the clip recovers.
    let mut stack = AnimationLayerStack::new();
    stack.add_clip(translation_clip("a", 0));
    stack.add_clip(translation_clip("b", 100));
    let tree = BlendTree::blend_1d(
        "speed",
        vec![
            BlendPoint::new(0.0, clip_tree("a")),
            BlendPoint::new(1.0, clip_tree("b")),
        ],
    );
    stack.add_layer("only", Q16_ONE, Q16_ONE, tree).unwrap();
    stack.set_float("speed", 0.75).unwrap();
    assert_eq!(tx(&stack.sample().unwrap()), Some([75, 0, 0]));
    let removed = stack.remove_clip("b").unwrap();
    assert_eq!(stack.remove_clip("b"), None);
    assert_eq!(
        stack.sample().unwrap_err(),
        AnimError::UnknownClip("b".to_owned())
    );
    assert_eq!(stack.add_clip(removed.clone()), None);
    assert_eq!(tx(&stack.sample().unwrap()), Some([75, 0, 0]));
    // Replacing a clip returns the previous definition.
    let replacement = translation_clip("b", 200);
    assert_eq!(stack.add_clip(replacement.clone()), Some(removed));
    assert_eq!(stack.clip("b"), Some(&replacement));
    // 0.25 * 0 + 0.75 * 200 = 150.
    assert_eq!(tx(&stack.sample().unwrap()), Some([150, 0, 0]));
}

#[test]
fn layer_apply_and_errors_are_atomic() {
    // A two-layer stack applied to a scene.
    let base = clip(
        "base",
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
    );
    let overlay = clip(
        "overlay",
        100,
        vec![
            Track::new(
                target(1, TrackProperty::Translation),
                vec![
                    Keyframe::new(0, KeyframeValue::Vec3i([0, 0, 0]), Interpolation::Linear),
                    Keyframe::new(100, KeyframeValue::Vec3i([0, 0, 40]), Interpolation::Linear),
                ],
            ),
            Track::new(
                target(1, TrackProperty::Component("flag".to_owned())),
                vec![Keyframe::new(
                    0,
                    KeyframeValue::Bool(false),
                    Interpolation::Step,
                )],
            ),
            Track::new(
                target(99, TrackProperty::Component("ghost".to_owned())),
                vec![Keyframe::new(0, KeyframeValue::Int(1), Interpolation::Step)],
            ),
        ],
    );
    let mut stack = AnimationLayerStack::new();
    stack.add_clip(base);
    stack.add_clip(overlay);
    stack
        .add_layer("base", Q16_ONE, Q16_ONE, clip_tree("base"))
        .unwrap();
    stack
        .add_layer("overlay", Q16_ONE, Q16_ONE, clip_tree("overlay"))
        .unwrap();
    stack.advance(50);
    // base: translation x 50; overlay: translation z 20, flag false, ghost on
    // entity 99. Halfway mix: translation [25, 0, 10], flag stays false.
    let mut scene = Scene::new();
    let entity = scene.spawn();
    let report = stack.apply(&mut scene).unwrap();
    assert_eq!(report.applied_tracks, 2);
    assert_eq!(report.applied_entities, 1);
    assert_eq!(report.missing_entities, vec![id(99)]);
    assert_eq!(scene.transform(entity).unwrap().translation_mm, [25, 0, 10]);
    assert_eq!(
        scene.get_component(entity, "flag").unwrap(),
        Some(&ComponentValue::Bool(false))
    );

    // A sampling error leaves the scene untouched.
    let mut stack = AnimationLayerStack::new();
    stack.add_clip(translation_clip("a", 5));
    let tree = BlendTree::blend_1d("missing", vec![BlendPoint::new(0.0, clip_tree("a"))]);
    stack
        .add_layer("needs_param", Q16_ONE, Q16_ONE, tree)
        .unwrap();
    let snapshot = scene.to_text();
    assert_eq!(
        stack.apply(&mut scene).unwrap_err(),
        AnimError::UnknownParameter("missing".to_owned())
    );
    assert_eq!(scene.to_text(), snapshot);

    // A scene write error restores the scene verbatim.
    let limits = SceneLimits {
        max_components_per_entity: 1,
        ..SceneLimits::default()
    };
    let mut limited = Scene::with_limits(limits);
    let first = limited.spawn();
    let second = limited.spawn();
    limited
        .set_component(second, "tag", ComponentValue::Int(1))
        .unwrap();
    let snapshot = limited.to_text();
    let mut stack = AnimationLayerStack::new();
    stack.add_clip(clip(
        "move",
        100,
        vec![constant(
            first.raw(),
            TrackProperty::Translation,
            KeyframeValue::Vec3i([5, 6, 7]),
        )],
    ));
    stack.add_clip(clip(
        "extra",
        100,
        vec![constant(
            second.raw(),
            TrackProperty::Component("extra".to_owned()),
            KeyframeValue::Int(2),
        )],
    ));
    stack
        .add_layer("a", Q16_ONE, Q16_ONE, clip_tree("move"))
        .unwrap();
    stack
        .add_layer("b", Q16_ONE, Q16_ONE, clip_tree("extra"))
        .unwrap();
    let error = stack.apply(&mut limited).unwrap_err();
    assert_eq!(
        error,
        AnimError::Scene(SceneError::LimitExceeded {
            what: "components",
            limit: 1,
        })
    );
    assert_eq!(limited.to_text(), snapshot);
    assert_eq!(limited.transform(first).unwrap(), Transform::identity());
    assert_eq!(limited.get_component(second, "extra").unwrap(), None);
}

#[test]
fn layer_order_determinism_and_remove_readd() {
    // Three layers whose bool components switch by threshold; the left-fold
    // order changes the outcome, and registration order is the fold order.
    let bool_clip = |name: &str, value: bool| {
        clip(
            name,
            1_000,
            vec![constant(
                1,
                TrackProperty::Component("on".to_owned()),
                KeyframeValue::Bool(value),
            )],
        )
    };
    let build = |order: &[(&str, bool)]| {
        let mut stack = AnimationLayerStack::new();
        stack.add_clip(bool_clip("off", false));
        stack.add_clip(bool_clip("on", true));
        for (name, value) in order {
            let clip_name = if *value { "on" } else { "off" };
            stack
                .add_layer(
                    name,
                    Q16_ONE,
                    Q16_ONE,
                    BlendTree::clip(clip_name, LoopMode::Loop),
                )
                .unwrap();
        }
        stack
    };

    // [off, on, on]: fold(off, on, 0.5) = true; fold(true, on) = true.
    let mut stack = build(&[("a", false), ("b", true), ("c", true)]);
    assert_eq!(
        component(&stack.sample().unwrap(), "on"),
        Some(KeyframeValue::Bool(true))
    );
    let first = stack.sample().unwrap();
    let second = stack.sample().unwrap();
    assert_eq!(first, second);
    assert_eq!(stack, stack.clone());

    // Removing the first layer leaves [on, on] -> true.
    assert!(stack.remove_layer("a"));
    assert_eq!(
        component(&stack.sample().unwrap(), "on"),
        Some(KeyframeValue::Bool(true))
    );
    // Removing the middle layer leaves [on] -> true.
    assert!(stack.remove_layer("b"));
    assert_eq!(
        component(&stack.sample().unwrap(), "on"),
        Some(KeyframeValue::Bool(true))
    );
    // Re-adding "a" puts it at the end: [on, off] with weights 1:1 switches
    // at weight >= 0.5, and [on, on, off] folds to off at weight 1/3.
    stack
        .add_layer("a", Q16_ONE, Q16_ONE, clip_tree("off"))
        .unwrap();
    stack
        .add_layer("b", Q16_ONE, Q16_ONE, clip_tree("on"))
        .unwrap();
    assert_eq!(stack.layer_names(), vec!["c", "a", "b"]);
    // [on(c), off(a), on(b)]: fold(on, off, 0.5) = off (switches at >= 0.5);
    // fold(off, on, 1/3) = off (1/3 < 0.5).
    assert_eq!(
        component(&stack.sample().unwrap(), "on"),
        Some(KeyframeValue::Bool(false))
    );

    // [on, off, on]: fold(on, off, 0.5) = off (switches at >= 0.5);
    // fold(off, on, 1/3) = off (1/3 < 0.5) -> false.
    let stack = build(&[("a", true), ("b", false), ("c", true)]);
    assert_eq!(stack.layer_names(), vec!["a", "b", "c"]);
    assert_eq!(
        component(&stack.sample().unwrap(), "on"),
        Some(KeyframeValue::Bool(false))
    );
    // [off, on, on]: fold(off, on, 0.5) = on; fold(on, on, 1/3) = on -> true.
    // The same three clips in a different registration order give a
    // different result, so the fold order is observable and deterministic.
    let stack = build(&[("a", false), ("b", true), ("c", true)]);
    assert_eq!(
        component(&stack.sample().unwrap(), "on"),
        Some(KeyframeValue::Bool(true))
    );
}

#[test]
fn layers_with_blend_trees_sample_and_apply_end_to_end() {
    let walk = AnimationClip::new(
        "walk",
        100,
        vec![
            Track::new(
                target(1, TrackProperty::Translation),
                vec![
                    Keyframe::new(0, KeyframeValue::Vec3i([0, 0, 0]), Interpolation::Linear),
                    Keyframe::new(
                        100,
                        KeyframeValue::Vec3i([100, 0, 0]),
                        Interpolation::Linear,
                    ),
                ],
            ),
            constant(
                1,
                TrackProperty::Component("flag".to_owned()),
                KeyframeValue::Bool(false),
            ),
        ],
        Vec::new(),
    )
    .unwrap();
    let run = AnimationClip::new(
        "run",
        100,
        vec![
            Track::new(
                target(1, TrackProperty::Translation),
                vec![
                    Keyframe::new(0, KeyframeValue::Vec3i([0, 0, 0]), Interpolation::Linear),
                    Keyframe::new(
                        100,
                        KeyframeValue::Vec3i([200, 0, 0]),
                        Interpolation::Linear,
                    ),
                ],
            ),
            constant(
                1,
                TrackProperty::Component("flag".to_owned()),
                KeyframeValue::Bool(false),
            ),
        ],
        Vec::new(),
    )
    .unwrap();
    let lean = AnimationClip::new(
        "lean",
        100,
        vec![
            Track::new(
                target(1, TrackProperty::Translation),
                vec![
                    Keyframe::new(0, KeyframeValue::Vec3i([0, 0, 0]), Interpolation::Linear),
                    Keyframe::new(100, KeyframeValue::Vec3i([0, 0, 40]), Interpolation::Linear),
                ],
            ),
            constant(
                1,
                TrackProperty::Component("flag".to_owned()),
                KeyframeValue::Bool(true),
            ),
        ],
        Vec::new(),
    )
    .unwrap();

    let base_tree = BlendTree::blend_1d(
        "speed",
        vec![
            BlendPoint::new(0.0, clip_tree("walk")),
            BlendPoint::new(1.0, clip_tree("run")),
        ],
    );
    let mut stack = AnimationLayerStack::new();
    stack.add_clip(walk);
    stack.add_clip(run);
    stack.add_clip(lean);
    stack.set_float("speed", 0.5).unwrap();
    stack
        .add_layer("locomotion", Q16_ONE, Q16_ONE, base_tree)
        .unwrap();
    stack
        .add_layer("upper", Q16_ONE, Q16_ONE, clip_tree("lean"))
        .unwrap();
    stack.advance(50);

    // Locomotion: Blend1D(0.5) of walk(50) and run(100) -> 75.
    // Upper: lean z = 20. Equal layer weights -> translation [37.5 -> 38, 0, 10]
    // and the bool component switches to the incoming `true` at weight 0.5.
    let mut scene = Scene::new();
    let entity = scene.spawn();
    let report = stack.apply(&mut scene).unwrap();
    assert_eq!(report.applied_tracks, 2);
    assert_eq!(report.applied_entities, 1);
    assert!(report.missing_entities.is_empty());
    let transform = scene.transform(entity).unwrap();
    assert_eq!(transform.translation_mm, [38, 0, 10]);
    assert_eq!(
        scene.get_component(entity, "flag").unwrap(),
        Some(&ComponentValue::Bool(true))
    );

    // Both layers loop at 100 ns: the next 50 ns wrap back to the start.
    stack.advance(50);
    assert_eq!(stack.layer("locomotion").unwrap().time_ns, 100);
    assert_eq!(stack.layer("upper").unwrap().time_ns, 100);
    stack.apply(&mut scene).unwrap();
    assert_eq!(scene.transform(entity).unwrap().translation_mm, [0, 0, 0]);

    // Setting the Blend1D parameter to its upper bound selects `run` only.
    let mut stack = AnimationLayerStack::new();
    stack.add_clip(slide_clip("walk", 100, 100));
    stack.add_clip(slide_clip("run", 100, 200));
    let tree = BlendTree::blend_1d(
        "speed",
        vec![
            BlendPoint::new(0.0, clip_tree("walk")),
            BlendPoint::new(1.0, clip_tree("run")),
        ],
    );
    stack
        .add_layer("locomotion", Q16_ONE, Q16_ONE, tree)
        .unwrap();
    stack.set_float("speed", 1.0).unwrap();
    stack.advance(50);
    assert_eq!(tx(&stack.sample().unwrap()), Some([100, 0, 0]));
}
