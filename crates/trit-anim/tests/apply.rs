use trit_anim::{
    apply_pose, AnimError, AnimationClip, ApplyReport, ClipPose, Interpolation, Keyframe,
    KeyframeValue, LoopMode, Track, TrackProperty, TrackTarget,
};
use trit_scene::{
    ComponentValue, EntityId, Scene, SceneError, SceneEvent, SceneLimits, Transform, Q16_ONE,
    Q30_ONE,
};

const S45: i32 = 759_250_125;

fn id(raw: u64) -> EntityId {
    EntityId::new(raw).unwrap()
}

fn target(entity: EntityId, property: TrackProperty) -> TrackTarget {
    TrackTarget::new(entity, property)
}

fn key(time_ns: u64, value: KeyframeValue) -> Keyframe {
    Keyframe::new(time_ns, value, Interpolation::Linear)
}

fn component(name: &str) -> TrackProperty {
    TrackProperty::Component(name.to_owned())
}

fn rz90() -> [i32; 4] {
    [0, 0, S45, S45]
}

fn drain(scene: &mut Scene) {
    let _ = scene.drain_events().count();
}

#[test]
fn apply_translation_only_preserves_rotation_and_scale() {
    let mut scene = Scene::new();
    let a = scene.spawn();
    let b = scene.spawn();
    let untouched = scene.spawn();
    let rotation = rz90();
    let scale = [2 * Q16_ONE, 3 * Q16_ONE, 4 * Q16_ONE];
    scene
        .set_transform(a, Transform::from_trs([10, 20, 30], rotation, scale))
        .unwrap();
    scene
        .set_transform(b, Transform::from_translation([1, 2, 3]))
        .unwrap();
    let other_transform = Transform::from_trs(
        [-1, -2, -3],
        [0, 0, 0, Q30_ONE],
        [Q16_ONE, 2 * Q16_ONE, Q16_ONE],
    );
    scene.set_transform(untouched, other_transform).unwrap();
    scene
        .set_component(a, "tag", ComponentValue::Int(5))
        .unwrap();
    drain(&mut scene);

    let clip = AnimationClip::new(
        "move",
        100,
        vec![Track::new(
            target(a, TrackProperty::Translation),
            vec![
                key(0, KeyframeValue::Vec3i([0, 0, 0])),
                key(100, KeyframeValue::Vec3i([100, 0, 0])),
            ],
        )],
        Vec::new(),
    )
    .unwrap();
    let report = clip.apply_sample(&mut scene, 50, LoopMode::Once).unwrap();
    assert_eq!(
        report,
        ApplyReport {
            applied_tracks: 1,
            applied_entities: 1,
            missing_entities: Vec::new(),
        }
    );
    let moved = scene.transform(a).unwrap();
    assert_eq!(moved.translation_mm, [50, 0, 0]);
    assert_eq!(moved.rotation_q30, rotation);
    assert_eq!(moved.scale_q16, scale);
    assert_eq!(
        scene.transform(b).unwrap(),
        Transform::from_translation([1, 2, 3])
    );
    assert_eq!(scene.transform(untouched).unwrap(), other_transform);
    assert_eq!(
        scene.get_component(a, "tag").unwrap(),
        Some(&ComponentValue::Int(5))
    );
    // Exactly one transform write for entity a.
    assert_eq!(
        scene.events(),
        vec![SceneEvent::ComponentSet {
            entity: a,
            component: "transform".to_owned(),
        }]
    );
}

#[test]
fn apply_all_three_transform_tracks_merge_into_single_transform() {
    let mut scene = Scene::new();
    let entity = scene.spawn();
    scene
        .set_transform(entity, Transform::from_translation([1, 2, 3]))
        .unwrap();
    drain(&mut scene);

    let scale = [2 * Q16_ONE, 2 * Q16_ONE, 2 * Q16_ONE];
    let clip = AnimationClip::new(
        "all",
        100,
        vec![
            Track::new(
                target(entity, TrackProperty::Translation),
                vec![key(0, KeyframeValue::Vec3i([7, 8, 9]))],
            ),
            Track::new(
                target(entity, TrackProperty::Rotation),
                vec![key(0, KeyframeValue::QuatQ30(rz90()))],
            ),
            Track::new(
                target(entity, TrackProperty::Scale),
                vec![key(0, KeyframeValue::ScaleQ16(scale))],
            ),
        ],
        Vec::new(),
    )
    .unwrap();
    let report = clip.apply_sample(&mut scene, 0, LoopMode::Once).unwrap();
    assert_eq!(report.applied_tracks, 3);
    assert_eq!(report.applied_entities, 1);
    assert_eq!(
        scene.transform(entity).unwrap(),
        Transform::from_trs([7, 8, 9], rz90(), scale)
    );
    // All three typed tracks are applied through a single transform write.
    assert_eq!(
        scene.events(),
        vec![SceneEvent::ComponentSet {
            entity,
            component: "transform".to_owned(),
        }]
    );

    // Sampling later in time uses interpolated values for every component.
    let clip = AnimationClip::new(
        "all",
        100,
        vec![
            Track::new(
                target(entity, TrackProperty::Translation),
                vec![
                    key(0, KeyframeValue::Vec3i([0, 0, 0])),
                    key(100, KeyframeValue::Vec3i([100, 0, 0])),
                ],
            ),
            Track::new(
                target(entity, TrackProperty::Scale),
                vec![
                    key(0, KeyframeValue::ScaleQ16([Q16_ONE, Q16_ONE, Q16_ONE])),
                    key(
                        100,
                        KeyframeValue::ScaleQ16([3 * Q16_ONE, 3 * Q16_ONE, 3 * Q16_ONE]),
                    ),
                ],
            ),
        ],
        Vec::new(),
    )
    .unwrap();
    clip.apply_sample(&mut scene, 50, LoopMode::Once).unwrap();
    let transform = scene.transform(entity).unwrap();
    assert_eq!(transform.translation_mm, [50, 0, 0]);
    assert_eq!(transform.rotation_q30, rz90()); // still preserved from before
    assert_eq!(transform.scale_q16, [2 * Q16_ONE; 3]);
}

#[test]
fn apply_without_existing_transform_preserves_identity_defaults() {
    let mut scene = Scene::new();
    let rotated = scene.spawn();
    let moved = scene.spawn();
    drain(&mut scene);
    let clip = AnimationClip::new(
        "defaults",
        10,
        vec![
            Track::new(
                target(rotated, TrackProperty::Rotation),
                vec![key(0, KeyframeValue::QuatQ30(rz90()))],
            ),
            Track::new(
                target(moved, TrackProperty::Translation),
                vec![key(0, KeyframeValue::Vec3i([4, 5, 6]))],
            ),
        ],
        Vec::new(),
    )
    .unwrap();
    let report = clip.apply_sample(&mut scene, 0, LoopMode::Once).unwrap();
    assert_eq!(report.applied_tracks, 2);
    assert_eq!(report.applied_entities, 2);
    assert_eq!(
        scene.transform(rotated).unwrap(),
        Transform::from_trs([0, 0, 0], rz90(), [Q16_ONE; 3])
    );
    assert_eq!(
        scene.transform(moved).unwrap(),
        Transform::from_trs([4, 5, 6], [0, 0, 0, Q30_ONE], [Q16_ONE; 3])
    );
    // Typed path never emits anything but a transform component write.
    assert_eq!(scene.events().len(), 2);
}

#[test]
fn apply_component_tracks_all_types() {
    let mut scene = Scene::new();
    let entity = scene.spawn();
    drain(&mut scene);
    let clip = AnimationClip::new(
        "components",
        100,
        vec![
            Track::new(
                target(entity, component("speed")),
                vec![
                    key(0, KeyframeValue::Float(1.5)),
                    key(100, KeyframeValue::Float(2.5)),
                ],
            ),
            Track::new(
                target(entity, component("score")),
                vec![
                    key(0, KeyframeValue::Int(10)),
                    key(100, KeyframeValue::Int(20)),
                ],
            ),
            Track::new(
                target(entity, component("dir")),
                vec![
                    key(0, KeyframeValue::Vec3i([1, 2, 3])),
                    key(100, KeyframeValue::Vec3i([10, 20, 30])),
                ],
            ),
            Track::new(
                target(entity, component("active")),
                vec![
                    key(0, KeyframeValue::Bool(false)),
                    key(100, KeyframeValue::Bool(true)),
                ],
            ),
            Track::new(
                target(entity, component("label")),
                vec![
                    key(0, KeyframeValue::Text("idle".to_owned())),
                    key(100, KeyframeValue::Text("run".to_owned())),
                ],
            ),
            Track::new(
                target(entity, component("visible")),
                vec![
                    key(0, KeyframeValue::Bool(true)),
                    key(100, KeyframeValue::Bool(false)),
                ],
            ),
            Track::new(
                target(entity, component("name")),
                vec![key(0, KeyframeValue::Text("hero".to_owned()))],
            ),
        ],
        Vec::new(),
    )
    .unwrap();
    let report = clip.apply_sample(&mut scene, 50, LoopMode::Once).unwrap();
    assert_eq!(report.applied_tracks, 7);
    assert_eq!(report.applied_entities, 1);
    assert_eq!(
        scene.get_component(entity, "speed").unwrap(),
        Some(&ComponentValue::Float(2.0))
    );
    assert_eq!(
        scene.get_component(entity, "score").unwrap(),
        Some(&ComponentValue::Int(15))
    );
    assert_eq!(
        scene.get_component(entity, "dir").unwrap(),
        Some(&ComponentValue::Vec3i([6, 11, 17]))
    );
    // Bool and Text hold the left value until the next key time.
    assert_eq!(
        scene.get_component(entity, "active").unwrap(),
        Some(&ComponentValue::Bool(false))
    );
    assert_eq!(
        scene.get_component(entity, "label").unwrap(),
        Some(&ComponentValue::Text("idle".to_owned()))
    );
    assert!(scene.visible(entity).unwrap());
    assert_eq!(scene.name(entity), Some("hero"));
    assert!(scene.get_component(entity, "transform").unwrap().is_none());
    assert_eq!(scene.events().len(), 7);

    drain(&mut scene);
    clip.apply_sample(&mut scene, 100, LoopMode::Once).unwrap();
    assert_eq!(
        scene.get_component(entity, "active").unwrap(),
        Some(&ComponentValue::Bool(true))
    );
    assert_eq!(
        scene.get_component(entity, "label").unwrap(),
        Some(&ComponentValue::Text("run".to_owned()))
    );
    assert!(!scene.visible(entity).unwrap());
    // One ComponentSet per component track, in canonical property order.
    let names: Vec<String> = scene
        .events()
        .into_iter()
        .map(|event| match event {
            SceneEvent::ComponentSet { component, .. } => component,
            other => panic!("unexpected event {other:?}"),
        })
        .collect();
    assert_eq!(
        names,
        vec!["active", "dir", "label", "name", "score", "speed", "visible"]
    );
}

#[test]
fn missing_entities_are_skipped_and_reported_sorted() {
    let mut scene = Scene::new();
    let one = scene.spawn();
    let two = scene.spawn();
    let three = scene.spawn();
    // Despawn entity 2 so only 1 and 3 remain.
    assert!(scene.despawn(two));
    let missing_two = two;
    let missing_four = id(4);
    drain(&mut scene);

    let clip = AnimationClip::new(
        "sparse",
        100,
        vec![
            Track::new(
                target(missing_four, TrackProperty::Translation),
                vec![key(0, KeyframeValue::Vec3i([1, 1, 1]))],
            ),
            Track::new(
                target(missing_four, TrackProperty::Rotation),
                vec![key(0, KeyframeValue::QuatQ30(rz90()))],
            ),
            Track::new(
                target(missing_two, TrackProperty::Translation),
                vec![key(0, KeyframeValue::Vec3i([2, 2, 2]))],
            ),
            Track::new(
                target(one, TrackProperty::Translation),
                vec![key(0, KeyframeValue::Vec3i([10, 0, 0]))],
            ),
            Track::new(
                target(three, component("hp")),
                vec![key(0, KeyframeValue::Int(7))],
            ),
        ],
        Vec::new(),
    )
    .unwrap();
    let report = clip.apply_sample(&mut scene, 0, LoopMode::Once).unwrap();
    assert_eq!(report.applied_tracks, 2);
    assert_eq!(report.applied_entities, 2);
    assert_eq!(report.missing_entities, vec![missing_two, missing_four]);
    assert_eq!(scene.transform(one).unwrap().translation_mm, [10, 0, 0]);
    assert_eq!(
        scene.get_component(three, "hp").unwrap(),
        Some(&ComponentValue::Int(7))
    );
    assert_eq!(scene.entities(), vec![one, three]);
    assert_eq!(scene.events().len(), 2);
}

#[test]
fn empty_clip_and_empty_pose_apply_is_a_noop() {
    let mut scene = Scene::new();
    let entity = scene.spawn();
    scene
        .set_component(entity, "x", ComponentValue::Int(1))
        .unwrap();
    drain(&mut scene);
    let before = scene.to_text();
    let next_id = scene.next_id();

    let empty = AnimationClip::new("empty", 10, Vec::new(), Vec::new()).unwrap();
    for mode in [LoopMode::Once, LoopMode::Loop, LoopMode::PingPong] {
        let report = empty.apply_sample(&mut scene, 42, mode).unwrap();
        assert_eq!(report, ApplyReport::default());
    }
    let pose = ClipPose::new();
    assert_eq!(
        apply_pose(&mut scene, &pose).unwrap(),
        ApplyReport::default()
    );
    assert_eq!(scene.to_text(), before);
    assert!(scene.events().is_empty());
    assert_eq!(scene.next_id(), next_id);
}

#[test]
fn apply_is_atomic_on_component_limit_failure() {
    // One component slot per entity: entity 2 is already full, so its second
    // component track must fail after entity 1's transform write succeeded.
    let limits = SceneLimits {
        max_components_per_entity: 1,
        ..SceneLimits::default()
    };
    let mut scene = Scene::with_limits(limits);
    let one = scene.spawn();
    let two = scene.spawn();
    scene
        .set_component(two, "tag", ComponentValue::Int(1))
        .unwrap();
    drain(&mut scene);
    let snapshot = scene.to_text();
    let events_before = scene.events();
    let dropped_before = scene.dropped_events();
    let next_id_before = scene.next_id();

    let clip = AnimationClip::new(
        "atomic",
        100,
        vec![
            Track::new(
                target(one, TrackProperty::Translation),
                vec![key(0, KeyframeValue::Vec3i([5, 6, 7]))],
            ),
            Track::new(
                target(two, component("extra")),
                vec![key(0, KeyframeValue::Int(2))],
            ),
        ],
        Vec::new(),
    )
    .unwrap();
    let error = clip
        .apply_sample(&mut scene, 0, LoopMode::Once)
        .unwrap_err();
    assert_eq!(
        error,
        AnimError::Scene(SceneError::LimitExceeded {
            what: "components",
            limit: 1,
        })
    );
    // Complete rollback: entity 1's transform write was undone too.
    assert_eq!(scene.to_text(), snapshot);
    assert_eq!(scene.events(), events_before);
    assert_eq!(scene.dropped_events(), dropped_before);
    assert_eq!(scene.next_id(), next_id_before);
    assert_eq!(scene.transform(one).unwrap(), Transform::identity());
    assert_eq!(scene.get_component(two, "extra").unwrap(), None);
    assert_eq!(
        scene.get_component(two, "tag").unwrap(),
        Some(&ComponentValue::Int(1))
    );
    // Playback of the same clip without the failing component track works.
    let ok_clip = AnimationClip::new(
        "ok",
        100,
        vec![Track::new(
            target(one, TrackProperty::Translation),
            vec![key(0, KeyframeValue::Vec3i([5, 6, 7]))],
        )],
        Vec::new(),
    )
    .unwrap();
    ok_clip.apply_sample(&mut scene, 0, LoopMode::Once).unwrap();
    assert_eq!(scene.transform(one).unwrap().translation_mm, [5, 6, 7]);
}

#[test]
fn apply_is_atomic_when_no_component_slots_exist() {
    let limits = SceneLimits {
        max_components_per_entity: 0,
        ..SceneLimits::default()
    };
    let mut scene = Scene::with_limits(limits);
    let entity = scene.spawn();
    drain(&mut scene);
    let snapshot = scene.to_text();
    let clip = AnimationClip::new(
        "blocked",
        100,
        vec![Track::new(
            target(entity, TrackProperty::Translation),
            vec![key(0, KeyframeValue::Vec3i([1, 2, 3]))],
        )],
        Vec::new(),
    )
    .unwrap();
    let error = clip
        .apply_sample(&mut scene, 0, LoopMode::Once)
        .unwrap_err();
    assert_eq!(
        error,
        AnimError::Scene(SceneError::LimitExceeded {
            what: "components",
            limit: 0,
        })
    );
    assert_eq!(scene.to_text(), snapshot);
    assert!(scene.events().is_empty());
    assert_eq!(scene.transform(entity).unwrap(), Transform::identity());
}

#[test]
fn apply_orders_entities_and_components_deterministically() {
    let mut scene = Scene::new();
    let one = scene.spawn();
    let two = scene.spawn();
    drain(&mut scene);
    let clip = AnimationClip::new(
        "order",
        10,
        vec![
            Track::new(
                target(two, TrackProperty::Translation),
                vec![key(0, KeyframeValue::Vec3i([2, 0, 0]))],
            ),
            Track::new(
                target(one, component("zeta")),
                vec![key(0, KeyframeValue::Int(26))],
            ),
            Track::new(
                target(one, TrackProperty::Translation),
                vec![key(0, KeyframeValue::Vec3i([1, 0, 0]))],
            ),
            Track::new(
                target(one, component("alpha")),
                vec![key(0, KeyframeValue::Int(1))],
            ),
        ],
        Vec::new(),
    )
    .unwrap();
    let report = clip.apply_sample(&mut scene, 0, LoopMode::Once).unwrap();
    assert_eq!(report.applied_tracks, 4);
    assert_eq!(report.applied_entities, 2);
    assert_eq!(
        scene.events(),
        vec![
            SceneEvent::ComponentSet {
                entity: one,
                component: "transform".to_owned(),
            },
            SceneEvent::ComponentSet {
                entity: one,
                component: "alpha".to_owned(),
            },
            SceneEvent::ComponentSet {
                entity: one,
                component: "zeta".to_owned(),
            },
            SceneEvent::ComponentSet {
                entity: two,
                component: "transform".to_owned(),
            },
        ]
    );
}

#[test]
fn apply_sample_maps_loop_modes() {
    let mut scene = Scene::new();
    let entity = scene.spawn();
    let clip = AnimationClip::new(
        "slide",
        100,
        vec![Track::new(
            target(entity, TrackProperty::Translation),
            vec![
                key(0, KeyframeValue::Vec3i([0, 0, 0])),
                key(100, KeyframeValue::Vec3i([100, 0, 0])),
            ],
        )],
        Vec::new(),
    )
    .unwrap();
    clip.apply_sample(&mut scene, 150, LoopMode::Loop).unwrap();
    assert_eq!(scene.transform(entity).unwrap().translation_mm, [50, 0, 0]);
    clip.apply_sample(&mut scene, 150, LoopMode::PingPong)
        .unwrap();
    assert_eq!(scene.transform(entity).unwrap().translation_mm, [50, 0, 0]);
    clip.apply_sample(&mut scene, 250, LoopMode::PingPong)
        .unwrap();
    assert_eq!(scene.transform(entity).unwrap().translation_mm, [50, 0, 0]);
    clip.apply_sample(&mut scene, 150, LoopMode::Once).unwrap();
    assert_eq!(scene.transform(entity).unwrap().translation_mm, [100, 0, 0]);
}
