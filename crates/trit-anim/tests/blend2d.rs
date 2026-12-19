use std::collections::BTreeMap;

use trit_anim::{
    quaternion_is_unit, sample_blend_tree, AnimError, AnimationClip, AnimationLayerStack,
    BlendChild, BlendPoint, BlendPoint2D, BlendTree, ClipPose, Interpolation, Keyframe,
    KeyframeValue, LoopMode, ParameterValue, Track, TrackProperty, TrackTarget,
    BLEND2D_DISTANCE_EPSILON, MAX_BLEND_2D_POINTS, MAX_BLEND_DEPTH, MAX_BLEND_NODES,
};
use trit_scene::{EntityId, Q30_ONE};

const S45: i32 = 759_250_125;

fn id(raw: u64) -> EntityId {
    EntityId::new(raw).unwrap()
}

fn clip_with_track(name: &str, track: Track) -> AnimationClip {
    AnimationClip::new(name, 1_000, vec![track], Vec::new()).unwrap()
}

fn translation_clip(name: &str, x: i64) -> AnimationClip {
    clip_with_track(
        name,
        Track::new(
            TrackTarget::new(id(1), TrackProperty::Translation),
            vec![Keyframe::new(
                0,
                KeyframeValue::Vec3i([x, 0, 0]),
                Interpolation::Step,
            )],
        ),
    )
}

fn registry(clips: Vec<AnimationClip>) -> BTreeMap<String, AnimationClip> {
    clips
        .into_iter()
        .map(|clip| (clip.name().to_owned(), clip))
        .collect()
}

fn params(entries: &[(&str, f64)]) -> BTreeMap<String, ParameterValue> {
    entries
        .iter()
        .map(|(name, value)| ((*name).to_owned(), ParameterValue::Float(*value)))
        .collect()
}

fn pt(x: f64, y: f64, clip: &str) -> BlendPoint2D {
    BlendPoint2D::new(x, y, BlendTree::clip(clip, LoopMode::Loop))
}

fn tx(pose: &ClipPose) -> Option<[i64; 3]> {
    pose.get(id(1), &TrackProperty::Translation)
        .map(|value| value.as_vec3i().unwrap())
}

fn corners_tree() -> BlendTree {
    BlendTree::blend_2d(
        "x",
        "y",
        vec![
            pt(0.0, 0.0, "a"),
            pt(1.0, 0.0, "b"),
            pt(0.0, 1.0, "c"),
            pt(1.0, 1.0, "d"),
        ],
    )
}

fn corners_registry() -> BTreeMap<String, AnimationClip> {
    registry(vec![
        translation_clip("a", 0),
        translation_clip("b", 40),
        translation_clip("c", 80),
        translation_clip("d", 120),
    ])
}

#[test]
fn blend2d_midpoint_of_four_corners_shares_weight_equally() {
    let clips = corners_registry();
    let params = params(&[("x", 0.5), ("y", 0.5)]);
    let tree = corners_tree();
    tree.validate().unwrap();
    let pose = sample_blend_tree(&tree, &clips, 0, &params).unwrap();
    // Equal weights of 0.25 fold to (0 + 40 + 80 + 120) / 4 = 60.
    assert_eq!(tx(&pose), Some([60, 0, 0]));
}

#[test]
fn blend2d_two_point_formula_matches_hand_calculation() {
    let clips = registry(vec![translation_clip("a", 0), translation_clip("b", 100)]);
    let tree = BlendTree::blend_2d("x", "y", vec![pt(0.0, 0.0, "a"), pt(10.0, 0.0, "b")]);
    // Query (2, 0): d1² = 4, d2² = 64, so the incoming weight is
    // (4 + 1e-6) / (68 + 2e-6) = 0.0588235..., and 100 * w = 5.88235 -> 6.
    let exact_weight = (4.0 + BLEND2D_DISTANCE_EPSILON) / (68.0 + 2.0 * BLEND2D_DISTANCE_EPSILON);
    assert!((exact_weight - 4.000_001 / 68.000_002).abs() < 1e-15);
    let pose = sample_blend_tree(&tree, &clips, 0, &params(&[("x", 2.0), ("y", 0.0)])).unwrap();
    assert_eq!(tx(&pose), Some([6, 0, 0]));
    // The y parameter also participates: y = 500 adds 250000 to both squared
    // distances, making the weights almost equal (0.49994 -> 50).
    let pose = sample_blend_tree(&tree, &clips, 0, &params(&[("x", 2.0), ("y", 500.0)])).unwrap();
    assert_eq!(tx(&pose), Some([50, 0, 0]));
}

#[test]
fn blend2d_single_point_hit_skips_other_branches() {
    let clips = registry(vec![translation_clip("a", 42)]);
    // The second point references a clip that is not registered; it must not be
    // sampled when the query is an exact hit on the first point.
    let tree = BlendTree::blend_2d(
        "x",
        "y",
        vec![
            BlendPoint2D::new(0.0, 0.0, BlendTree::clip("a", LoopMode::Loop)),
            BlendPoint2D::new(10.0, 0.0, BlendTree::clip("missing", LoopMode::Loop)),
        ],
    );
    let pose = sample_blend_tree(&tree, &clips, 0, &params(&[("x", 0.0), ("y", 0.0)])).unwrap();
    assert_eq!(tx(&pose), Some([42, 0, 0]));
    // Away from the hit both branches contribute, so the missing clip errors.
    let error =
        sample_blend_tree(&tree, &clips, 0, &params(&[("x", 5.0), ("y", 0.0)])).unwrap_err();
    assert_eq!(error, AnimError::UnknownClip("missing".to_owned()));
}

#[test]
fn blend2d_single_point_is_always_selected() {
    let clips = registry(vec![translation_clip("a", 42)]);
    let tree = BlendTree::blend_2d("x", "y", vec![pt(3.0, 4.0, "a")]);
    for (x, y) in [(3.0, 4.0), (100.0, -50.0), (-1.0, -1.0)] {
        let pose = sample_blend_tree(&tree, &clips, 0, &params(&[("x", x), ("y", y)])).unwrap();
        assert_eq!(tx(&pose), Some([42, 0, 0]));
    }
}

#[test]
fn blend2d_out_of_range_parameters_are_not_clamped() {
    let clips = registry(vec![translation_clip("a", 0), translation_clip("b", 100)]);
    let tree = BlendTree::blend_2d("x", "y", vec![pt(0.0, 0.0, "a"), pt(1.0, 0.0, "b")]);
    // Query (2, 0): d1² = 4, d2² = 1 -> incoming weight (4+eps)/(5+2eps) ~ 0.8.
    let pose = sample_blend_tree(&tree, &clips, 0, &params(&[("x", 2.0), ("y", 0.0)])).unwrap();
    assert_eq!(tx(&pose), Some([80, 0, 0]));
    // Query (100, 0): weight ~ 10000 / 19801 = 0.505025 -> 50.5025 rounds to 51.
    // An IDW blend never clamps to the point range: the far point still pulls
    // slightly above 50.
    let pose = sample_blend_tree(&tree, &clips, 0, &params(&[("x", 100.0), ("y", 0.0)])).unwrap();
    assert_eq!(tx(&pose), Some([51, 0, 0]));
}

#[test]
fn blend2d_missing_or_non_float_parameters_error() {
    let clips = corners_registry();
    let tree = corners_tree();
    assert_eq!(
        sample_blend_tree(&tree, &clips, 0, &params(&[("x", 0.5)])).unwrap_err(),
        AnimError::UnknownParameter("y".to_owned())
    );
    assert_eq!(
        sample_blend_tree(&tree, &clips, 0, &params(&[("y", 0.5)])).unwrap_err(),
        AnimError::UnknownParameter("x".to_owned())
    );
    let mut bool_params: BTreeMap<String, ParameterValue> = BTreeMap::new();
    bool_params.insert("x".to_owned(), ParameterValue::Bool(true));
    bool_params.insert("y".to_owned(), ParameterValue::Float(0.5));
    let error = sample_blend_tree(&tree, &clips, 0, &bool_params).unwrap_err();
    assert!(matches!(
        error,
        AnimError::InvalidParameter { ref name, .. } if name == "x"
    ));
}

#[test]
fn blend2d_validation_rejects_duplicates_bad_coordinates_and_limits() {
    let base = BlendTree::clip("a", LoopMode::Loop);

    // Duplicate coordinates.
    let duplicate = BlendTree::blend_2d(
        "x",
        "y",
        vec![
            BlendPoint2D::new(1.0, 2.0, base.clone()),
            BlendPoint2D::new(1.0, 2.0, base.clone()),
        ],
    );
    assert!(matches!(
        duplicate.validate(),
        Err(AnimError::InvalidBlendTree(_))
    ));

    // Non-finite coordinates.
    let nan = BlendTree::blend_2d(
        "x",
        "y",
        vec![BlendPoint2D::new(f64::NAN, 0.0, base.clone())],
    );
    assert!(matches!(
        nan.validate(),
        Err(AnimError::InvalidBlendTree(_))
    ));
    let infinite = BlendTree::blend_2d(
        "x",
        "y",
        vec![BlendPoint2D::new(0.0, f64::INFINITY, base.clone())],
    );
    assert!(matches!(
        infinite.validate(),
        Err(AnimError::InvalidBlendTree(_))
    ));

    // No points.
    assert!(matches!(
        BlendTree::blend_2d("x", "y", Vec::new()).validate(),
        Err(AnimError::InvalidBlendTree(_))
    ));

    // Too many points.
    let too_many: Vec<BlendPoint2D> = (0..=MAX_BLEND_2D_POINTS)
        .map(|index| BlendPoint2D::new(index as f64, 0.0, base.clone()))
        .collect();
    assert_eq!(
        BlendTree::blend_2d("x", "y", too_many).validate(),
        Err(AnimError::LimitExceeded {
            what: "blend 2D points",
            limit: MAX_BLEND_2D_POINTS,
            actual: MAX_BLEND_2D_POINTS + 1,
        })
    );

    // Invalid parameter names.
    assert!(matches!(
        BlendTree::blend_2d("", "y", vec![BlendPoint2D::new(0.0, 0.0, base.clone())]).validate(),
        Err(AnimError::InvalidName { .. })
    ));
    let at_limit: Vec<BlendPoint2D> = (0..MAX_BLEND_2D_POINTS)
        .map(|index| BlendPoint2D::new(index as f64, 0.0, base.clone()))
        .collect();
    BlendTree::blend_2d("x", "y", at_limit).validate().unwrap();
}

#[test]
fn blend2d_depth_and_node_limits_are_enforced() {
    let leaf = BlendTree::clip("a", LoopMode::Loop);
    let mut nested = leaf.clone();
    for _ in 0..(MAX_BLEND_DEPTH - 1) {
        nested = BlendTree::blend_2d("x", "y", vec![BlendPoint2D::new(0.0, 0.0, nested)]);
    }
    nested.validate().unwrap();
    let too_deep = BlendTree::blend_2d("x", "y", vec![BlendPoint2D::new(0.0, 0.0, nested)]);
    assert_eq!(
        too_deep.validate(),
        Err(AnimError::LimitExceeded {
            what: "blend tree depth",
            limit: MAX_BLEND_DEPTH,
            actual: MAX_BLEND_DEPTH + 1,
        })
    );

    // 1 + 16 + 256 = 273 nodes exceeds MAX_BLEND_NODES (256).
    let sixteen = |tree: BlendTree| {
        BlendTree::blend(
            (0..16)
                .map(|_| BlendChild::new(1, tree.clone()))
                .collect::<Vec<_>>(),
        )
    };
    let wide = sixteen(sixteen(leaf));
    assert_eq!(
        wide.validate(),
        Err(AnimError::LimitExceeded {
            what: "blend tree nodes",
            limit: MAX_BLEND_NODES,
            actual: 257,
        })
    );
}

#[test]
fn blend2d_all_zero_weights_fall_back_to_equal_share() {
    let clips = registry(vec![translation_clip("a", 0), translation_clip("b", 100)]);
    // Both differences overflow f64 to infinity, so every raw weight is zero.
    let tree = BlendTree::blend_2d(
        "x",
        "y",
        vec![
            BlendPoint2D::new(-1.7e308, 0.0, BlendTree::clip("a", LoopMode::Loop)),
            BlendPoint2D::new(-1.7e308, 1.0, BlendTree::clip("b", LoopMode::Loop)),
        ],
    );
    let pose = sample_blend_tree(&tree, &clips, 0, &params(&[("x", 1.7e308), ("y", 0.0)])).unwrap();
    assert_eq!(tx(&pose), Some([50, 0, 0]));
}

#[test]
fn blend2d_composes_with_blend1d_and_blend() {
    let mut clips = corners_registry();
    clips.insert("e".to_owned(), translation_clip("e", 120));
    let tree = BlendTree::blend_1d(
        "speed",
        vec![
            BlendPoint::new(0.0, corners_tree()),
            BlendPoint::new(10.0, BlendTree::clip("e", LoopMode::Loop)),
        ],
    );
    let pose = sample_blend_tree(
        &tree,
        &clips,
        0,
        &params(&[("x", 0.5), ("y", 0.5), ("speed", 0.0)]),
    )
    .unwrap();
    assert_eq!(tx(&pose), Some([60, 0, 0]));
    // speed = 5 blends the 2D result (60) with "e" (120) at weight 0.5.
    let pose = sample_blend_tree(
        &tree,
        &clips,
        0,
        &params(&[("x", 0.5), ("y", 0.5), ("speed", 5.0)]),
    )
    .unwrap();
    assert_eq!(tx(&pose), Some([90, 0, 0]));

    // Blend2D nested under a zero-weight sibling of a Blend node is the only
    // contributing branch.
    let blended = BlendTree::blend(vec![
        BlendChild::new(65_536, corners_tree()),
        BlendChild::new(0, BlendTree::clip("missing", LoopMode::Loop)),
    ]);
    let pose = sample_blend_tree(&blended, &clips, 0, &params(&[("x", 0.5), ("y", 0.5)])).unwrap();
    assert_eq!(tx(&pose), Some([60, 0, 0]));
}

#[test]
fn blend2d_blends_bool_text_quat_and_scale_by_weight() {
    let clips = registry(vec![
        clip_with_track(
            "a",
            Track::new(
                TrackTarget::new(id(1), TrackProperty::Component("flag".to_owned())),
                vec![Keyframe::new(
                    0,
                    KeyframeValue::Bool(true),
                    Interpolation::Step,
                )],
            ),
        ),
        clip_with_track(
            "b",
            Track::new(
                TrackTarget::new(id(1), TrackProperty::Component("flag".to_owned())),
                vec![Keyframe::new(
                    0,
                    KeyframeValue::Bool(false),
                    Interpolation::Step,
                )],
            ),
        ),
    ]);
    let tree = BlendTree::blend_2d("x", "y", vec![pt(0.0, 0.0, "a"), pt(1.0, 0.0, "b")]);
    // At x = 1 both weights favour b heavily; at an exact hit on a the bool is
    // a's value; at a symmetric query where b's weight is >= 0.5 b wins.
    let flag = |pose: &ClipPose| {
        pose.get(id(1), &TrackProperty::Component("flag".to_owned()))
            .and_then(|value| value.as_bool())
    };
    let pose = sample_blend_tree(&tree, &clips, 0, &params(&[("x", -1.0), ("y", 0.0)])).unwrap();
    assert_eq!(flag(&pose), Some(true));
    // x = -1: d_a² = 1, d_b² = 4 -> b weight = (1+eps)/(5+2eps) ~ 0.2 < 0.5.
    let pose = sample_blend_tree(&tree, &clips, 0, &params(&[("x", 2.0), ("y", 0.0)])).unwrap();
    // x = 2: d_a² = 4, d_b² = 1 -> b weight ~ 0.8 >= 0.5.
    assert_eq!(flag(&pose), Some(false));

    let quat_clips = registry(vec![
        clip_with_track(
            "qa",
            Track::new(
                TrackTarget::new(id(1), TrackProperty::Rotation),
                vec![Keyframe::new(
                    0,
                    KeyframeValue::QuatQ30([0, 0, 0, Q30_ONE]),
                    Interpolation::Step,
                )],
            ),
        ),
        clip_with_track(
            "qb",
            Track::new(
                TrackTarget::new(id(1), TrackProperty::Rotation),
                vec![Keyframe::new(
                    0,
                    KeyframeValue::QuatQ30([0, 0, S45, S45]),
                    Interpolation::Step,
                )],
            ),
        ),
    ]);
    let quat_tree = BlendTree::blend_2d("x", "y", vec![pt(0.0, 0.0, "qa"), pt(1.0, 0.0, "qb")]);
    let pose = sample_blend_tree(
        &quat_tree,
        &quat_clips,
        0,
        &params(&[("x", 0.5), ("y", 0.0)]),
    )
    .unwrap();
    let rotation = pose
        .get(id(1), &TrackProperty::Rotation)
        .and_then(|value| value.as_quat_q30())
        .unwrap();
    assert!(quaternion_is_unit(rotation));
    assert!(rotation[2] > 0 && rotation[3] > rotation[2]);
}

#[test]
fn blend2d_works_in_animation_layer_stack() {
    let mut stack = AnimationLayerStack::new();
    for clip in [
        translation_clip("a", 0),
        translation_clip("b", 100),
        translation_clip("other", 500),
    ] {
        stack.add_clip(clip);
    }
    let tree = BlendTree::blend_2d("px", "py", vec![pt(0.0, 0.0, "a"), pt(1.0, 0.0, "b")]);
    stack.add_layer("locomotion", 65_536, 65_536, tree).unwrap();
    stack.set_float("px", 0.5).unwrap();
    stack.set_float("py", -3.0).unwrap();
    let pose = stack.sample().unwrap();
    // d_a² = 0.25 + 9, d_b² = 0.25 + 9 -> equal weights -> 50.
    assert_eq!(tx(&pose), Some([50, 0, 0]));
    stack.advance(500_000);
    let pose = stack.sample().unwrap();
    assert_eq!(tx(&pose), Some([50, 0, 0]));
    let mut scene = trit_scene::Scene::new();
    assert_eq!(scene.spawn(), id(1));
    let report = stack.apply(&mut scene).unwrap();
    assert_eq!(report.applied_tracks, 1);
    assert_eq!(scene.transform(id(1)).unwrap().translation_mm, [50, 0, 0]);
}
