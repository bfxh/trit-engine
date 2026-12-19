use std::collections::BTreeMap;

use trit_anim::{
    quaternion_is_unit, sample_blend_tree, AnimError, AnimationClip, BlendChild, BlendContext,
    BlendPoint, BlendTree, ClipPose, Interpolation, Keyframe, KeyframeValue, LoopMode,
    ParameterValue, Track, TrackProperty, TrackTarget, MAX_BLEND_CHILDREN, MAX_BLEND_DEPTH,
    MAX_BLEND_NODES, MAX_BLEND_POINTS,
};
use trit_scene::{EntityId, Q16_ONE, Q30_ONE};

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

fn registry(clips: Vec<AnimationClip>) -> BTreeMap<String, AnimationClip> {
    clips
        .into_iter()
        .map(|clip| (clip.name().to_owned(), clip))
        .collect()
}

fn params(entries: Vec<(&str, f64)>) -> BTreeMap<String, ParameterValue> {
    entries
        .into_iter()
        .map(|(name, value)| (name.to_owned(), ParameterValue::Float(value)))
        .collect()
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

fn tx(pose: &ClipPose) -> Option<[i64; 3]> {
    pose.get(id(1), &TrackProperty::Translation)
        .map(|value| value.as_vec3i().unwrap())
}

fn component(pose: &ClipPose, name: &str) -> Option<KeyframeValue> {
    pose.get(id(1), &TrackProperty::Component(name.to_owned()))
        .cloned()
}

fn leaves_a_and_b() -> (
    BTreeMap<String, AnimationClip>,
    BTreeMap<String, ParameterValue>,
) {
    (
        registry(vec![translation_clip("a", 0), translation_clip("b", 100)]),
        BTreeMap::new(),
    )
}

fn clip_tree(name: &str) -> BlendTree {
    BlendTree::clip(name, LoopMode::Loop)
}

#[test]
fn clip_node_samples_like_clip_with_loop_modes() {
    let slide = AnimationClip::new(
        "slide",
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
    let clips = registry(vec![slide.clone()]);
    let empty = BTreeMap::new();

    for mode in [LoopMode::Once, LoopMode::Loop, LoopMode::PingPong] {
        let tree = BlendTree::Clip {
            clip: "slide".to_owned(),
            loop_mode: mode,
        };
        assert_eq!(tree, BlendTree::clip("slide", mode));
        for time_ns in [0, 25, 99, 100, 150, 250, 1_001] {
            let sampled = sample_blend_tree(&tree, &clips, time_ns, &empty).unwrap();
            assert_eq!(
                sampled,
                slide.sample(time_ns, mode).unwrap(),
                "{mode:?} at {time_ns}"
            );
        }
    }

    // Spot-check the mapped values themselves: Loop wraps, PingPong reflects,
    // Once clamps.
    let sample_x = |time_ns: u64, mode: LoopMode| {
        let tree = BlendTree::clip("slide", mode);
        tx(&sample_blend_tree(&tree, &clips, time_ns, &empty).unwrap())
    };
    assert_eq!(sample_x(150, LoopMode::Loop), Some([50, 0, 0]));
    assert_eq!(sample_x(150, LoopMode::PingPong), Some([50, 0, 0]));
    assert_eq!(sample_x(250, LoopMode::PingPong), Some([50, 0, 0]));
    assert_eq!(sample_x(150, LoopMode::Once), Some([100, 0, 0]));
}

#[test]
fn blend_weights_normalize_and_handle_zero_sums_and_zero_children() {
    let (clips, empty) = leaves_a_and_b();

    let blended = |weights: &[i32]| {
        let tree = BlendTree::blend(
            weights
                .iter()
                .enumerate()
                .map(|(index, &weight)| {
                    let name = if index == 0 { "a" } else { "b" };
                    BlendChild::new(weight, clip_tree(name))
                })
                .collect(),
        );
        sample_blend_tree(&tree, &clips, 0, &empty)
    };

    // 1:3 -> incoming weight 0.75 -> 75.
    assert_eq!(
        tx(&blended(&[Q16_ONE, 3 * Q16_ONE]).unwrap()),
        Some([75, 0, 0])
    );
    // 3:1 -> incoming weight 0.25 -> 25.
    assert_eq!(
        tx(&blended(&[3 * Q16_ONE, Q16_ONE]).unwrap()),
        Some([25, 0, 0])
    );
    // 1:1 -> midpoint 50.
    assert_eq!(tx(&blended(&[Q16_ONE, Q16_ONE]).unwrap()), Some([50, 0, 0]));
    // Zero sum: all children share equally -> 50 here.
    assert_eq!(tx(&blended(&[0, 0]).unwrap()), Some([50, 0, 0]));
    // Zero-weight children are skipped when another child has weight > 0.
    assert_eq!(tx(&blended(&[Q16_ONE, 0]).unwrap()), Some([0, 0, 0]));
    assert_eq!(tx(&blended(&[0, 2 * Q16_ONE]).unwrap()), Some([100, 0, 0]));
    // A zero-weight child is not even sampled, so its unknown clip is not an
    // error.
    let lazy = BlendTree::blend(vec![
        BlendChild::new(0, clip_tree("ghost")),
        BlendChild::new(Q16_ONE, clip_tree("b")),
    ]);
    assert_eq!(
        tx(&sample_blend_tree(&lazy, &clips, 0, &empty).unwrap()),
        Some([100, 0, 0])
    );
    // But a contributing unknown clip is reported.
    let broken = BlendTree::blend(vec![
        BlendChild::new(Q16_ONE, clip_tree("ghost")),
        BlendChild::new(Q16_ONE, clip_tree("b")),
    ]);
    assert_eq!(
        sample_blend_tree(&broken, &clips, 0, &empty).unwrap_err(),
        AnimError::UnknownClip("ghost".to_owned())
    );
    // The incoming weight may be given as an arbitrary fractional Q16 value.
    assert_eq!(tx(&blended(&[51, 49]).unwrap()), Some([49, 0, 0]));
    assert_eq!(tx(&blended(&[50, 50]).unwrap()), Some([50, 0, 0]));
    assert_eq!(tx(&blended(&[1, 99]).unwrap()), Some([99, 0, 0]));

    // Three children: a(0) w=1, b(60) w=1, c(100) w=2.
    let three = BlendTree::blend(vec![
        BlendChild::new(Q16_ONE, clip_tree("a")),
        BlendChild::new(Q16_ONE, clip_tree("mid")),
        BlendChild::new(2 * Q16_ONE, clip_tree("c")),
    ]);
    let clips = registry(vec![
        translation_clip("a", 0),
        translation_clip("mid", 60),
        translation_clip("c", 100),
    ]);
    // Fold: blend(a, mid, 0.5) = 30; then blend(30, c, 2 / (2 + 2)) = 65.
    assert_eq!(
        tx(&sample_blend_tree(&three, &clips, 0, &empty).unwrap()),
        Some([65, 0, 0])
    );
}

#[test]
fn blend_rules_match_crossfade_types() {
    let rotation_a = [0, 0, 0, Q30_ONE];
    let rotation_b = [0, 0, S45, S45];
    let scale_a = [Q16_ONE, 2 * Q16_ONE, 3 * Q16_ONE];
    let scale_b = [3 * Q16_ONE, 4 * Q16_ONE, 5 * Q16_ONE];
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
    let clips = registry(vec![
        rich(
            "a",
            [0, 0, 0],
            rotation_a,
            scale_a,
            0,
            0.0,
            false,
            "old",
            KeyframeValue::Float(1.0),
            Some(("only_a", KeyframeValue::Int(5))),
        ),
        rich(
            "b",
            [10, 20, 30],
            rotation_b,
            scale_b,
            10,
            1.0,
            true,
            "new",
            KeyframeValue::Text("now text".to_owned()),
            Some(("only_b", KeyframeValue::Int(7))),
        ),
    ]);
    let empty = BTreeMap::new();
    let blend = |weight_a: i32, weight_b: i32| {
        let tree = BlendTree::blend(vec![
            BlendChild::new(weight_a, clip_tree("a")),
            BlendChild::new(weight_b, clip_tree("b")),
        ]);
        sample_blend_tree(&tree, &clips, 0, &empty).unwrap()
    };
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

    // Incoming weight 0.5.
    let half = blend(Q16_ONE, Q16_ONE);
    assert_eq!(tx(&half), Some([5, 10, 15]));
    assert_quat_near(
        half.get(id(1), &TrackProperty::Rotation)
            .unwrap()
            .as_quat_q30()
            .unwrap(),
        0.5,
        "weight 0.5",
    );
    assert_eq!(
        half.get(id(1), &TrackProperty::Scale)
            .unwrap()
            .as_scale_q16(),
        Some([2 * Q16_ONE, 3 * Q16_ONE, 4 * Q16_ONE])
    );
    assert_eq!(component(&half, "int_v"), Some(KeyframeValue::Int(5)));
    assert_eq!(component(&half, "float_v"), Some(KeyframeValue::Float(0.5)));
    // Bool, Text and mismatched component types switch at weight >= 0.5.
    assert_eq!(component(&half, "bool_v"), Some(KeyframeValue::Bool(true)));
    assert_eq!(
        component(&half, "text_v"),
        Some(KeyframeValue::Text("new".to_owned()))
    );
    assert_eq!(
        component(&half, "switch_v"),
        Some(KeyframeValue::Text("now text".to_owned()))
    );
    // One-sided tracks keep their value at full strength.
    assert_eq!(component(&half, "only_a"), Some(KeyframeValue::Int(5)));
    assert_eq!(component(&half, "only_b"), Some(KeyframeValue::Int(7)));

    // Incoming weight 0.25: 2.5 -> 3, 7.5 -> 8 (ties away from zero).
    let quarter = blend(3 * Q16_ONE, Q16_ONE);
    assert_eq!(tx(&quarter), Some([3, 5, 8]));
    assert_quat_near(
        quarter
            .get(id(1), &TrackProperty::Rotation)
            .unwrap()
            .as_quat_q30()
            .unwrap(),
        0.25,
        "weight 0.25",
    );
    assert_eq!(
        quarter
            .get(id(1), &TrackProperty::Scale)
            .unwrap()
            .as_scale_q16(),
        Some([98_304, 163_840, 229_376])
    );
    assert_eq!(component(&quarter, "int_v"), Some(KeyframeValue::Int(3)));
    assert_eq!(
        component(&quarter, "float_v"),
        Some(KeyframeValue::Float(0.25))
    );
    assert_eq!(
        component(&quarter, "bool_v"),
        Some(KeyframeValue::Bool(false))
    );
    assert_eq!(
        component(&quarter, "text_v"),
        Some(KeyframeValue::Text("old".to_owned()))
    );
    assert_eq!(
        component(&quarter, "switch_v"),
        Some(KeyframeValue::Float(1.0))
    );

    // Incoming weight 0.75.
    let three_quarters = blend(Q16_ONE, 3 * Q16_ONE);
    assert_eq!(tx(&three_quarters), Some([8, 15, 23]));
    assert_eq!(
        component(&three_quarters, "int_v"),
        Some(KeyframeValue::Int(8))
    );
    assert_eq!(
        component(&three_quarters, "float_v"),
        Some(KeyframeValue::Float(0.75))
    );
    assert_eq!(
        component(&three_quarters, "bool_v"),
        Some(KeyframeValue::Bool(true))
    );
    assert_eq!(
        component(&three_quarters, "switch_v"),
        Some(KeyframeValue::Text("now text".to_owned()))
    );
    assert_eq!(
        component(&three_quarters, "only_a"),
        Some(KeyframeValue::Int(5))
    );
    assert_eq!(
        component(&three_quarters, "only_b"),
        Some(KeyframeValue::Int(7))
    );
}

#[test]
fn blend1d_endpoints_interpolation_and_single_point() {
    let clips = registry(vec![
        translation_clip("idle", 0),
        translation_clip("walk", 50),
        translation_clip("run", 100),
        translation_clip("sprint", 200),
        translation_clip("other", 300),
    ]);
    let tree = BlendTree::blend_1d(
        "speed",
        vec![
            BlendPoint::new(0.0, clip_tree("idle")),
            BlendPoint::new(1.0, clip_tree("walk")),
            BlendPoint::new(2.0, clip_tree("run")),
        ],
    );
    assert_eq!(
        tree,
        BlendTree::Blend1D {
            parameter: "speed".to_owned(),
            points: vec![
                BlendPoint {
                    at: 0.0,
                    tree: clip_tree("idle")
                },
                BlendPoint {
                    at: 1.0,
                    tree: clip_tree("walk")
                },
                BlendPoint {
                    at: 2.0,
                    tree: clip_tree("run")
                },
            ],
        }
    );
    let at = |value: f64| {
        let parameters = params(vec![("speed", value)]);
        tx(&sample_blend_tree(&tree, &clips, 0, &parameters).unwrap())
    };

    // Clamped to the first/last point outside the point range.
    assert_eq!(at(-10.0), Some([0, 0, 0]));
    assert_eq!(at(-0.001), Some([0, 0, 0]));
    assert_eq!(at(0.0), Some([0, 0, 0]));
    assert_eq!(at(2.0), Some([100, 0, 0]));
    assert_eq!(at(2.001), Some([100, 0, 0]));
    assert_eq!(at(100.0), Some([100, 0, 0]));
    // Interior points select their subtree exactly.
    assert_eq!(at(1.0), Some([50, 0, 0]));
    // Linear interpolation between neighbouring points.
    assert_eq!(at(0.5), Some([25, 0, 0]));
    assert_eq!(at(1.25), Some([63, 0, 0])); // 62.5 -> 63 (ties away)
    assert_eq!(at(1.75), Some([88, 0, 0])); // 87.5 -> 88
    assert_eq!(at(1.5), Some([75, 0, 0]));

    // A single point always selects its subtree.
    let single = BlendTree::blend_1d("speed", vec![BlendPoint::new(0.7, clip_tree("sprint"))]);
    for value in [-5.0, 0.0, 0.7, 10.0] {
        let parameters = params(vec![("speed", value)]);
        assert_eq!(
            tx(&sample_blend_tree(&single, &clips, 0, &parameters).unwrap()),
            Some([200, 0, 0]),
            "single point at {value}"
        );
    }

    // Only contributing branches are sampled: an unselected branch with an
    // unknown clip does not fail, the selected one does.
    let selective = BlendTree::blend_1d(
        "speed",
        vec![
            BlendPoint::new(0.0, clip_tree("idle")),
            BlendPoint::new(1.0, clip_tree("ghost")),
        ],
    );
    let zero = params(vec![("speed", 0.0)]);
    assert_eq!(
        tx(&sample_blend_tree(&selective, &clips, 0, &zero).unwrap()),
        Some([0, 0, 0])
    );
    let one = params(vec![("speed", 1.0)]);
    assert_eq!(
        sample_blend_tree(&selective, &clips, 0, &one).unwrap_err(),
        AnimError::UnknownClip("ghost".to_owned())
    );
    let middle = params(vec![("speed", 0.5)]);
    assert_eq!(
        sample_blend_tree(&selective, &clips, 0, &middle).unwrap_err(),
        AnimError::UnknownClip("ghost".to_owned())
    );
    // The parameter is still required for a single-point node.
    let missing = BTreeMap::new();
    assert_eq!(
        sample_blend_tree(&single, &clips, 0, &missing).unwrap_err(),
        AnimError::UnknownParameter("speed".to_owned())
    );
    let other = registry(vec![translation_clip("other", 300)]);
    let single_other = BlendTree::blend_1d("speed", vec![BlendPoint::new(0.0, clip_tree("other"))]);
    assert_eq!(
        tx(&sample_blend_tree(&single_other, &other, 0, &params(vec![("speed", -1.0)])).unwrap()),
        Some([300, 0, 0])
    );
}

#[test]
fn nested_trees_and_blend1d_inside_blend() {
    let clips = registry(vec![
        translation_clip("a", 0),
        translation_clip("b", 100),
        translation_clip("c", 200),
    ]);
    let inner_1d = BlendTree::blend_1d(
        "t",
        vec![
            BlendPoint::new(0.0, clip_tree("a")),
            BlendPoint::new(10.0, clip_tree("b")),
        ],
    );
    // Blend { Blend1D(t) : c } with equal weights.
    let outer = BlendTree::blend(vec![
        BlendChild::new(Q16_ONE, inner_1d.clone()),
        BlendChild::new(Q16_ONE, clip_tree("c")),
    ]);
    // t = 5 -> inner = 50; outer midpoint with 200 -> 125.
    let parameters = params(vec![("t", 5.0)]);
    assert_eq!(
        tx(&sample_blend_tree(&outer, &clips, 0, &parameters).unwrap()),
        Some([125, 0, 0])
    );
    // t = 0 -> inner = 0 -> (0 + 200) / 2 = 100.
    let zero = params(vec![("t", 0.0)]);
    assert_eq!(
        tx(&sample_blend_tree(&outer, &clips, 0, &zero).unwrap()),
        Some([100, 0, 0])
    );
    // t = 10 -> inner = 100 -> (100 + 200) / 2 = 150.
    let ten = params(vec![("t", 10.0)]);
    assert_eq!(
        tx(&sample_blend_tree(&outer, &clips, 0, &ten).unwrap()),
        Some([150, 0, 0])
    );
    // Missing parameter for the nested 1D node is still reported.
    let missing = BTreeMap::new();
    assert_eq!(
        sample_blend_tree(&outer, &clips, 0, &missing).unwrap_err(),
        AnimError::UnknownParameter("t".to_owned())
    );

    // Three levels: Blend { Blend { a, b }, c } with weights 1:1:1.
    let inner_blend = BlendTree::blend(vec![
        BlendChild::new(Q16_ONE, clip_tree("a")),
        BlendChild::new(Q16_ONE, clip_tree("b")),
    ]);
    let nested = BlendTree::blend(vec![
        BlendChild::new(Q16_ONE, inner_blend),
        BlendChild::new(Q16_ONE, clip_tree("c")),
    ]);
    assert_eq!(
        tx(&sample_blend_tree(&nested, &clips, 0, &BTreeMap::new()).unwrap()),
        Some([125, 0, 0])
    );

    // Blend1D over a Blend point: points 0 -> Blend{a,b}, 1 -> c.
    let blend_point = BlendTree::blend(vec![
        BlendChild::new(Q16_ONE, clip_tree("a")),
        BlendChild::new(Q16_ONE, clip_tree("b")),
    ]);
    let mixed = BlendTree::blend_1d(
        "t",
        vec![
            BlendPoint::new(0.0, blend_point),
            BlendPoint::new(1.0, clip_tree("c")),
        ],
    );
    // t = 0 -> Blend{a,b} = 50.
    let zero = params(vec![("t", 0.0)]);
    assert_eq!(
        tx(&sample_blend_tree(&mixed, &clips, 0, &zero).unwrap()),
        Some([50, 0, 0])
    );
    // t = 0.5 -> blend(50, 200, 0.5) = 125.
    let half = params(vec![("t", 0.5)]);
    assert_eq!(
        tx(&sample_blend_tree(&mixed, &clips, 0, &half).unwrap()),
        Some([125, 0, 0])
    );
    // t = 1 -> c = 200.
    let one = params(vec![("t", 1.0)]);
    assert_eq!(
        tx(&sample_blend_tree(&mixed, &clips, 0, &one).unwrap()),
        Some([200, 0, 0])
    );
}

#[test]
fn sample_errors_for_unknown_clip_missing_parameter_and_type_mismatch() {
    let (clips, _) = leaves_a_and_b();
    let empty = BTreeMap::new();

    // Unknown clip leaf.
    assert_eq!(
        sample_blend_tree(&clip_tree("ghost"), &clips, 0, &empty).unwrap_err(),
        AnimError::UnknownClip("ghost".to_owned())
    );
    // Nested unknown clip inside Blend.
    let nested = BlendTree::blend(vec![
        BlendChild::new(Q16_ONE, clip_tree("a")),
        BlendChild::new(
            Q16_ONE,
            BlendTree::blend(vec![BlendChild::new(Q16_ONE, clip_tree("ghost"))]),
        ),
    ]);
    // Validation runs before sampling, so the malformed inner Blend is the
    // reported error.
    assert!(matches!(
        sample_blend_tree(&nested, &clips, 0, &empty),
        Err(AnimError::InvalidBlendTree(_))
    ));
    let nested_valid = BlendTree::blend(vec![
        BlendChild::new(Q16_ONE, clip_tree("a")),
        BlendChild::new(
            Q16_ONE,
            BlendTree::blend(vec![
                BlendChild::new(Q16_ONE, clip_tree("b")),
                BlendChild::new(Q16_ONE, clip_tree("ghost")),
            ]),
        ),
    ]);
    assert_eq!(
        sample_blend_tree(&nested_valid, &clips, 0, &empty).unwrap_err(),
        AnimError::UnknownClip("ghost".to_owned())
    );

    // Blend1D errors.
    let tree = BlendTree::blend_1d(
        "speed",
        vec![
            BlendPoint::new(0.0, clip_tree("a")),
            BlendPoint::new(1.0, clip_tree("b")),
        ],
    );
    assert_eq!(
        sample_blend_tree(&tree, &clips, 0, &empty).unwrap_err(),
        AnimError::UnknownParameter("speed".to_owned())
    );
    let mut boolean = BTreeMap::new();
    boolean.insert("speed".to_owned(), ParameterValue::Bool(true));
    assert!(matches!(
        sample_blend_tree(&tree, &clips, 0, &boolean),
        Err(AnimError::InvalidParameter { name, .. }) if name == "speed"
    ));
    // A manually constructed non-finite parameter value is also rejected.
    let mut broken = BTreeMap::new();
    broken.insert("speed".to_owned(), ParameterValue::Float(f64::NAN));
    assert!(matches!(
        sample_blend_tree(&tree, &clips, 0, &broken),
        Err(AnimError::InvalidParameter { name, .. }) if name == "speed"
    ));
    // And a valid parameter still samples fine.
    let ok = params(vec![("speed", 0.5)]);
    assert_eq!(
        tx(&sample_blend_tree(&tree, &clips, 0, &ok).unwrap()),
        Some([50, 0, 0])
    );
}

#[test]
fn tree_validation_rejects_malformed_shapes() {
    let ok_tree = BlendTree::blend(vec![
        BlendChild::new(Q16_ONE, clip_tree("a")),
        BlendChild::new(Q16_ONE, clip_tree("b")),
    ]);
    assert_eq!(ok_tree.validate(), Ok(()));
    assert_eq!(clip_tree("a").validate(), Ok(()));

    // Blend arity.
    assert!(matches!(
        BlendTree::blend(Vec::new()).validate(),
        Err(AnimError::InvalidBlendTree(_))
    ));
    assert!(matches!(
        BlendTree::blend(vec![BlendChild::new(Q16_ONE, clip_tree("a"))]).validate(),
        Err(AnimError::InvalidBlendTree(_))
    ));
    // Negative child weight.
    assert!(matches!(
        BlendTree::blend(vec![
            BlendChild::new(-1, clip_tree("a")),
            BlendChild::new(Q16_ONE, clip_tree("b")),
        ])
        .validate(),
        Err(AnimError::InvalidBlendTree(_))
    ));
    // Invalid clip names.
    assert!(matches!(
        BlendTree::clip("", LoopMode::Loop).validate(),
        Err(AnimError::InvalidName {
            what: "clip name",
            ..
        })
    ));
    assert!(matches!(
        BlendTree::clip("bad\nclip", LoopMode::Loop).validate(),
        Err(AnimError::InvalidName {
            what: "clip name",
            ..
        })
    ));
    assert!(matches!(
        BlendTree::blend(vec![
            BlendChild::new(Q16_ONE, clip_tree("a")),
            BlendChild::new(Q16_ONE, BlendTree::clip("x".repeat(65), LoopMode::Loop)),
        ])
        .validate(),
        Err(AnimError::InvalidName {
            what: "clip name",
            ..
        })
    ));

    // Blend1D points.
    assert!(matches!(
        BlendTree::blend_1d("speed", Vec::new()).validate(),
        Err(AnimError::InvalidBlendTree(_))
    ));
    let point = |at: f64| BlendPoint::new(at, clip_tree("a"));
    assert!(matches!(
        BlendTree::blend_1d("speed", vec![point(0.0), point(0.0)]).validate(),
        Err(AnimError::InvalidBlendTree(_))
    ));
    assert!(matches!(
        BlendTree::blend_1d("speed", vec![point(1.0), point(0.5)]).validate(),
        Err(AnimError::InvalidBlendTree(_))
    ));
    assert!(matches!(
        BlendTree::blend_1d("speed", vec![point(f64::NAN)]).validate(),
        Err(AnimError::InvalidBlendTree(_))
    ));
    assert!(matches!(
        BlendTree::blend_1d("speed", vec![point(f64::INFINITY)]).validate(),
        Err(AnimError::InvalidBlendTree(_))
    ));
    // Blend1D parameter names.
    assert!(matches!(
        BlendTree::blend_1d("", vec![point(0.0)]).validate(),
        Err(AnimError::InvalidName {
            what: "parameter name",
            ..
        })
    ));
    assert!(matches!(
        BlendTree::blend_1d("bad\tname", vec![point(0.0)]).validate(),
        Err(AnimError::InvalidName {
            what: "parameter name",
            ..
        })
    ));

    // sample() validates first.
    let clips = registry(vec![translation_clip("a", 0)]);
    let empty = BTreeMap::new();
    let one_child = BlendTree::blend(vec![BlendChild::new(Q16_ONE, clip_tree("a"))]);
    assert!(matches!(
        sample_blend_tree(&one_child, &clips, 0, &empty),
        Err(AnimError::InvalidBlendTree(_))
    ));
}

#[test]
fn tree_limits_for_children_points_depth_and_nodes() {
    let clips = registry(vec![translation_clip("a", 0)]);
    let empty = BTreeMap::new();
    let params_zero = params(vec![("p", 0.0)]);

    // Children limit: 16 accepted, 17 rejected.
    let children = |count: usize| {
        BlendTree::blend(
            (0..count)
                .map(|_| BlendChild::new(Q16_ONE, clip_tree("a")))
                .collect(),
        )
    };
    assert_eq!(children(MAX_BLEND_CHILDREN).validate(), Ok(()));
    assert!(sample_blend_tree(&children(MAX_BLEND_CHILDREN), &clips, 0, &empty).is_ok());
    assert_eq!(
        children(MAX_BLEND_CHILDREN + 1).validate(),
        Err(AnimError::LimitExceeded {
            what: "blend children",
            limit: MAX_BLEND_CHILDREN,
            actual: MAX_BLEND_CHILDREN + 1,
        })
    );

    // Points limit: 64 accepted, 65 rejected.
    let points = |count: usize| {
        BlendTree::blend_1d(
            "p",
            (0..count)
                .map(|index| BlendPoint::new(index as f64, clip_tree("a")))
                .collect(),
        )
    };
    assert_eq!(points(MAX_BLEND_POINTS).validate(), Ok(()));
    assert!(sample_blend_tree(&points(MAX_BLEND_POINTS), &clips, 0, &params_zero).is_ok());
    assert_eq!(
        points(MAX_BLEND_POINTS + 1).validate(),
        Err(AnimError::LimitExceeded {
            what: "blend points",
            limit: MAX_BLEND_POINTS,
            actual: MAX_BLEND_POINTS + 1,
        })
    );

    // Depth limit: wrapping a leaf in Blend nodes increases depth by one.
    let wrap = |inner: BlendTree| {
        BlendTree::blend(vec![
            BlendChild::new(Q16_ONE, inner),
            BlendChild::new(Q16_ONE, clip_tree("a")),
        ])
    };
    let mut at_limit = clip_tree("a");
    for _ in 1..MAX_BLEND_DEPTH {
        at_limit = wrap(at_limit);
    }
    assert_eq!(at_limit.validate(), Ok(()));
    assert!(sample_blend_tree(&at_limit, &clips, 0, &empty).is_ok());
    let too_deep = wrap(at_limit);
    assert_eq!(
        too_deep.validate(),
        Err(AnimError::LimitExceeded {
            what: "blend tree depth",
            limit: MAX_BLEND_DEPTH,
            actual: MAX_BLEND_DEPTH + 1,
        })
    );

    // Nodes limit: root Blend with 15 Blend1D children of 16 points each has
    // exactly 1 + 15 * 17 = 256 nodes and is accepted; 16 children give 273
    // nodes and are rejected.
    let fan = |child_count: usize| {
        BlendTree::blend(
            (0..child_count)
                .map(|_| {
                    let children_points = (0..16)
                        .map(|index| BlendPoint::new(index as f64, clip_tree("a")))
                        .collect::<Vec<_>>();
                    BlendChild::new(Q16_ONE, BlendTree::blend_1d("p", children_points))
                })
                .collect(),
        )
    };
    let exact = fan(15);
    assert_eq!(exact.validate(), Ok(()));
    assert!(sample_blend_tree(&exact, &clips, 0, &params_zero).is_ok());
    let overflow = fan(16);
    assert!(matches!(
        overflow.validate(),
        Err(AnimError::LimitExceeded {
            what: "blend tree nodes",
            limit: MAX_BLEND_NODES,
            ..
        })
    ));
    assert!(matches!(
        sample_blend_tree(&overflow, &clips, 0, &params_zero),
        Err(AnimError::LimitExceeded {
            what: "blend tree nodes",
            limit: MAX_BLEND_NODES,
            ..
        })
    ));
}

#[test]
fn one_sided_tracks_and_mismatched_types_in_trees() {
    let clip_a = clip(
        "a",
        1_000,
        vec![
            constant(
                1,
                TrackProperty::Translation,
                KeyframeValue::Vec3i([10, 0, 0]),
            ),
            constant(
                1,
                TrackProperty::Component("kind".to_owned()),
                KeyframeValue::Float(1.0),
            ),
        ],
    );
    let clip_b = clip(
        "b",
        1_000,
        vec![
            constant(
                1,
                TrackProperty::Rotation,
                KeyframeValue::QuatQ30([0, 0, S45, S45]),
            ),
            constant(
                1,
                TrackProperty::Component("kind".to_owned()),
                KeyframeValue::Text("text".to_owned()),
            ),
        ],
    );
    let clips = registry(vec![clip_a, clip_b]);
    let empty = BTreeMap::new();
    let blend = |weight_a: i32, weight_b: i32| {
        let tree = BlendTree::blend(vec![
            BlendChild::new(weight_a, clip_tree("a")),
            BlendChild::new(weight_b, clip_tree("b")),
        ]);
        sample_blend_tree(&tree, &clips, 0, &empty).unwrap()
    };

    // Incoming weight 0.49: the mismatched component keeps the outgoing type.
    let before = blend(51, 49);
    assert_eq!(tx(&before), Some([10, 0, 0]));
    assert!(before.get(id(1), &TrackProperty::Rotation).is_some());
    assert_eq!(component(&before, "kind"), Some(KeyframeValue::Float(1.0)));
    // Incoming weight 0.5: mismatched types switch at the midpoint.
    let at_half = blend(50, 50);
    assert_eq!(
        component(&at_half, "kind"),
        Some(KeyframeValue::Text("text".to_owned()))
    );
    assert_eq!(tx(&at_half), Some([10, 0, 0]));

    // Left-fold semantics for a one-sided target across three children:
    // A has T = 0 (w 1), B has no T (w 1), C has T = 100 (w 2).
    // Fold(A, B): T stays 0 (one-sided, accumulated weight 2);
    // Fold(acc, C): progress = 2 / (2 + 2) = 0.5 -> T = 50.
    let target_a = clip(
        "ta",
        1_000,
        vec![constant(
            1,
            TrackProperty::Component("t".to_owned()),
            KeyframeValue::Int(0),
        )],
    );
    let clip_b_other = clip(
        "tb",
        1_000,
        vec![constant(
            1,
            TrackProperty::Component("other".to_owned()),
            KeyframeValue::Int(1),
        )],
    );
    let target_c = clip(
        "tc",
        1_000,
        vec![constant(
            1,
            TrackProperty::Component("t".to_owned()),
            KeyframeValue::Int(100),
        )],
    );
    let clips = registry(vec![target_a, clip_b_other, target_c]);
    let tree = BlendTree::blend(vec![
        BlendChild::new(Q16_ONE, clip_tree("ta")),
        BlendChild::new(Q16_ONE, clip_tree("tb")),
        BlendChild::new(2 * Q16_ONE, clip_tree("tc")),
    ]);
    let pose = sample_blend_tree(&tree, &clips, 0, &empty).unwrap();
    assert_eq!(component(&pose, "t"), Some(KeyframeValue::Int(50)));
    assert_eq!(component(&pose, "other"), Some(KeyframeValue::Int(1)));
}

#[test]
fn sample_is_deterministic_and_context_matches_pure_helper() {
    let clips = registry(vec![translation_clip("a", 0), translation_clip("b", 100)]);
    let tree = BlendTree::blend(vec![
        BlendChild::new(Q16_ONE, clip_tree("a")),
        BlendChild::new(3 * Q16_ONE, clip_tree("b")),
    ]);
    let parameters = params(vec![("p", 1.0)]);
    let context = BlendContext {
        clips: &clips,
        parameters: &parameters,
        time_ns: 25,
    };
    let first = tree.sample(&context).unwrap();
    let second = tree.sample(&context).unwrap();
    let pure = sample_blend_tree(&tree, &clips, 25, &parameters).unwrap();
    assert_eq!(first, second);
    assert_eq!(first, pure);
    assert_eq!(tx(&first), Some([75, 0, 0]));

    // Trees are plain values: Clone/PartialEq and order sensitivity.
    let clone = tree.clone();
    assert_eq!(clone, tree);
    let reversed = BlendTree::blend(vec![
        BlendChild::new(3 * Q16_ONE, clip_tree("a")),
        BlendChild::new(Q16_ONE, clip_tree("b")),
    ]);
    assert_ne!(reversed, tree);
    assert_eq!(
        tx(&sample_blend_tree(&reversed, &clips, 25, &parameters).unwrap()),
        Some([25, 0, 0])
    );
    assert_ne!(clip_tree("a"), BlendTree::clip("a", LoopMode::Once));

    // Empty Blends are rejected by validation, not silently sampled.
    assert!(BlendTree::blend(Vec::new()).validate().is_err());
}
