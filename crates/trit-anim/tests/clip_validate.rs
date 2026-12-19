use trit_anim::{
    quaternion_is_unit, AnimError, AnimationClip, Interpolation, Keyframe, KeyframeValue, Marker,
    Track, TrackProperty, TrackTarget, MAX_DURATION_NS, MAX_KEYFRAMES_PER_TRACK,
    MAX_KEYFRAME_TEXT_BYTES, MAX_MARKERS, MAX_NAME_BYTES, MAX_TOTAL_KEYFRAMES, MAX_TRACKS,
};
use trit_scene::{EntityId, Q30_ONE};

fn id(raw: u64) -> EntityId {
    EntityId::new(raw).unwrap()
}

fn target(entity: u64, property: TrackProperty) -> TrackTarget {
    TrackTarget::new(id(entity), property)
}

fn key(time_ns: u64, value: KeyframeValue) -> Keyframe {
    Keyframe::new(time_ns, value, Interpolation::Linear)
}

fn clip_with(tracks: Vec<Track>) -> Result<AnimationClip, AnimError> {
    AnimationClip::new("clip", 1_000_000, tracks, Vec::new())
}

fn translation_track(entity: u64, keys: Vec<Keyframe>) -> Track {
    Track::new(target(entity, TrackProperty::Translation), keys)
}

const IDENTITY: [i32; 4] = [0, 0, 0, Q30_ONE];

#[test]
fn valid_clip_sorts_tracks_and_exposes_parts() {
    // Deliberately out of canonical order: component, scale, rotation, translation.
    let comp = Track::new(
        target(2, TrackProperty::Component("health".to_owned())),
        vec![key(0, KeyframeValue::Int(100))],
    );
    let scale = Track::new(
        target(2, TrackProperty::Scale),
        vec![key(0, KeyframeValue::ScaleQ16([65_536, 65_536, 65_536]))],
    );
    let rotation = Track::new(
        target(1, TrackProperty::Rotation),
        vec![key(0, KeyframeValue::QuatQ30(IDENTITY))],
    );
    let translation = translation_track(2, vec![key(0, KeyframeValue::Vec3i([1, 2, 3]))]);
    let markers = vec![
        Marker::new(0, "start"),
        Marker::new(500, "a"),
        Marker::new(500, "b"),
        Marker::new(1_000_000, "end"),
    ];
    let clip = AnimationClip::new(
        "walk",
        1_000_000,
        vec![comp, scale, translation, rotation],
        markers.clone(),
    )
    .unwrap();

    clip.validate().unwrap();
    assert_eq!(clip.name(), "walk");
    assert_eq!(clip.duration_ns(), 1_000_000);
    assert_eq!(clip.markers(), markers.as_slice());
    let order: Vec<(u64, TrackProperty)> = clip
        .tracks()
        .iter()
        .map(|track| (track.target.entity.get(), track.target.property.clone()))
        .collect();
    assert_eq!(
        order,
        vec![
            (1, TrackProperty::Rotation),
            (2, TrackProperty::Translation),
            (2, TrackProperty::Scale),
            (2, TrackProperty::Component("health".to_owned())),
        ]
    );
    assert_eq!(clip.entities(), vec![id(1), id(2)]);
    assert_eq!(
        clip.track(id(2), &TrackProperty::Translation)
            .unwrap()
            .keyframes,
        vec![key(0, KeyframeValue::Vec3i([1, 2, 3]))]
    );
    assert!(clip.track(id(2), &TrackProperty::Rotation).is_none());
    assert!(clip
        .track(id(2), &TrackProperty::Component("health".to_owned()))
        .is_some());
}

#[test]
fn empty_tracks_and_markers_are_allowed() {
    let empty = AnimationClip::new("empty", 1, Vec::new(), Vec::new()).unwrap();
    empty.validate().unwrap();
    assert!(empty.tracks().is_empty());
    assert!(empty.markers().is_empty());
    assert!(empty.entities().is_empty());
    assert!(empty.evaluate(0).unwrap().is_empty());
    assert!(empty.evaluate(500).unwrap().is_empty());
    assert!(empty.track(id(1), &TrackProperty::Translation).is_none());

    // Only markers, no tracks.
    let marker_only = AnimationClip::new(
        "markers",
        10,
        Vec::new(),
        vec![Marker::new(0, "tick"), Marker::new(10, "done")],
    )
    .unwrap();
    assert!(marker_only.tracks().is_empty());
    assert_eq!(marker_only.markers().len(), 2);
}

#[test]
fn rejects_zero_and_oversized_duration() {
    assert_eq!(
        AnimationClip::new("c", 0, Vec::new(), Vec::new()).unwrap_err(),
        AnimError::InvalidDuration {
            duration_ns: 0,
            limit_ns: MAX_DURATION_NS
        }
    );
    assert_eq!(
        AnimationClip::new("c", MAX_DURATION_NS + 1, Vec::new(), Vec::new()).unwrap_err(),
        AnimError::InvalidDuration {
            duration_ns: MAX_DURATION_NS + 1,
            limit_ns: MAX_DURATION_NS
        }
    );
    let max = AnimationClip::new("c", MAX_DURATION_NS, Vec::new(), Vec::new()).unwrap();
    assert_eq!(max.duration_ns(), MAX_DURATION_NS);
    assert_eq!(MAX_DURATION_NS, 86_400_000_000_000);
}

#[test]
fn rejects_invalid_clip_name() {
    for bad in ["", "\n", "a\u{7f}b", "tab\tname", "line\nbreak"] {
        let error = AnimationClip::new(bad, 10, Vec::new(), Vec::new()).unwrap_err();
        assert!(
            matches!(
                error,
                AnimError::InvalidName {
                    what: "clip name",
                    ..
                }
            ),
            "unexpected error for {bad:?}: {error:?}"
        );
    }
    let long = "x".repeat(MAX_NAME_BYTES + 1);
    assert!(matches!(
        AnimationClip::new(long, 10, Vec::new(), Vec::new()).unwrap_err(),
        AnimError::InvalidName {
            what: "clip name",
            ..
        }
    ));
    // Multi-byte names count bytes, not characters.
    let unicode_long = "é".repeat(MAX_NAME_BYTES / 2 + 1);
    assert!(unicode_long.chars().count() <= MAX_NAME_BYTES);
    assert!(AnimationClip::new(unicode_long, 10, Vec::new(), Vec::new()).is_err());

    // Exactly 64 bytes is accepted, including non-ASCII text.
    let exact = "x".repeat(MAX_NAME_BYTES);
    AnimationClip::new(exact, 10, Vec::new(), Vec::new()).unwrap();
    AnimationClip::new("行走 \"cycle\" \\ ✓", 10, Vec::new(), Vec::new()).unwrap();
}

#[test]
fn validates_markers_order_time_and_names() {
    let clip = |markers| AnimationClip::new("c", 100, Vec::new(), markers);

    // Same time is allowed when names ascend.
    clip(vec![
        Marker::new(10, "a"),
        Marker::new(10, "b"),
        Marker::new(10, "c"),
        Marker::new(100, "z"),
    ])
    .unwrap();
    // Ordering by (time, name): same time with descending names is rejected.
    assert!(matches!(
        clip(vec![Marker::new(10, "b"), Marker::new(10, "a")]).unwrap_err(),
        AnimError::InvalidMarker { index: 1, .. }
    ));
    // Duplicate (time, name) rejected.
    assert!(matches!(
        clip(vec![Marker::new(10, "a"), Marker::new(10, "a")]).unwrap_err(),
        AnimError::InvalidMarker { index: 1, .. }
    ));
    // Decreasing time rejected.
    assert!(matches!(
        clip(vec![Marker::new(20, "a"), Marker::new(10, "z")]).unwrap_err(),
        AnimError::InvalidMarker { index: 1, .. }
    ));
    // Time beyond duration rejected; exactly at duration accepted.
    assert!(matches!(
        clip(vec![Marker::new(101, "a")]).unwrap_err(),
        AnimError::InvalidMarker { index: 0, .. }
    ));
    clip(vec![Marker::new(100, "end")]).unwrap();
    // Bad names.
    let bad_names = [
        String::new(),
        "bad\nname".to_owned(),
        "x".repeat(MAX_NAME_BYTES + 1),
    ];
    for bad in bad_names {
        let error = clip(vec![Marker::new(0, bad)]).unwrap_err();
        assert!(matches!(
            error,
            AnimError::InvalidName {
                what: "marker name",
                ..
            }
        ));
    }
    clip(vec![Marker::new(0, "x".repeat(MAX_NAME_BYTES))]).unwrap();
}

#[test]
fn rejects_duplicate_track_targets() {
    let keys = || vec![key(0, KeyframeValue::Vec3i([0, 0, 0]))];
    let error = clip_with(vec![
        translation_track(1, keys()),
        translation_track(1, keys()),
    ])
    .unwrap_err();
    assert!(matches!(error, AnimError::DuplicateTrack(_)));

    // Duplicate component tracks on the same entity, even with different key types.
    let first = Track::new(
        target(1, TrackProperty::Component("hp".to_owned())),
        vec![key(0, KeyframeValue::Int(1))],
    );
    let second = Track::new(
        target(1, TrackProperty::Component("hp".to_owned())),
        vec![key(0, KeyframeValue::Float(1.0))],
    );
    assert!(matches!(
        clip_with(vec![first, second]).unwrap_err(),
        AnimError::DuplicateTrack(_)
    ));

    // Same property on different entities and different properties on one
    // entity are fine.
    clip_with(vec![
        translation_track(1, keys()),
        translation_track(2, keys()),
        Track::new(
            target(1, TrackProperty::Rotation),
            vec![key(0, KeyframeValue::QuatQ30(IDENTITY))],
        ),
        Track::new(
            target(1, TrackProperty::Scale),
            vec![key(0, KeyframeValue::ScaleQ16([1, 1, 1]))],
        ),
        Track::new(
            target(1, TrackProperty::Component("hp".to_owned())),
            vec![key(0, KeyframeValue::Int(1))],
        ),
    ])
    .unwrap();
}

#[test]
fn rejects_zero_entity_and_invalid_component_tracks() {
    assert_eq!(
        clip_with(vec![Track::new(
            TrackTarget::new(EntityId(0), TrackProperty::Translation),
            vec![key(0, KeyframeValue::Vec3i([0; 3]))],
        )])
        .unwrap_err(),
        AnimError::InvalidEntity
    );
    for bad in [
        String::new(),
        "Upper".to_owned(),
        "has space".to_owned(),
        "sla/sh".to_owned(),
        "x".repeat(65),
        "é".to_owned(),
    ] {
        let track = Track::new(
            target(1, TrackProperty::Component(bad.clone())),
            vec![key(0, KeyframeValue::Int(1))],
        );
        let error = clip_with(vec![track]).unwrap_err();
        let is_expected = matches!(&error, AnimError::InvalidComponent(name) if name == &bad);
        assert!(is_expected, "unexpected error for {bad:?}: {error:?}");
    }
    // The reserved `transform` component is rejected; valid names are accepted.
    let reserved = Track::new(
        target(1, TrackProperty::Component("transform".to_owned())),
        vec![key(0, KeyframeValue::Int(1))],
    );
    assert_eq!(
        clip_with(vec![reserved]).unwrap_err(),
        AnimError::InvalidComponent("transform".to_owned())
    );
    for good in ["name", "visible", "a-b.c_1", "x", &"y".repeat(64)] {
        let track = Track::new(
            target(1, TrackProperty::Component(good.to_owned())),
            vec![key(0, KeyframeValue::Int(1))],
        );
        clip_with(vec![track]).unwrap();
    }
}

#[test]
fn rejects_empty_tracks() {
    let error = clip_with(vec![translation_track(1, Vec::new())]).unwrap_err();
    assert!(matches!(error, AnimError::EmptyTrack(_)));
}

#[test]
fn rejects_non_increasing_or_out_of_range_key_times() {
    let value = |x| KeyframeValue::Vec3i([x, 0, 0]);
    // Equal times.
    let error = clip_with(vec![translation_track(
        1,
        vec![key(10, value(0)), key(10, value(1))],
    )])
    .unwrap_err();
    assert!(matches!(error, AnimError::InvalidKeyTime { index: 1, .. }));
    // Descending times.
    let error = clip_with(vec![translation_track(
        1,
        vec![key(20, value(0)), key(10, value(1))],
    )])
    .unwrap_err();
    assert!(matches!(error, AnimError::InvalidKeyTime { index: 1, .. }));
    // Key after duration.
    let error = clip_with(vec![translation_track(
        1,
        vec![key(0, value(0)), key(1_000_001, value(1))],
    )])
    .unwrap_err();
    assert!(matches!(error, AnimError::InvalidKeyTime { index: 1, .. }));
    // Keys at 0 and exactly at duration are accepted.
    clip_with(vec![translation_track(
        1,
        vec![key(0, value(0)), key(1_000_000, value(1))],
    )])
    .unwrap();
    // Single key anywhere in range is a valid constant track.
    clip_with(vec![translation_track(1, vec![key(500, value(7))])]).unwrap();
}

#[test]
fn rejects_value_type_mismatches_with_property() {
    let cases: Vec<(TrackProperty, KeyframeValue)> = vec![
        (TrackProperty::Translation, KeyframeValue::Float(1.0)),
        (TrackProperty::Translation, KeyframeValue::Int(1)),
        (
            TrackProperty::Translation,
            KeyframeValue::ScaleQ16([1, 1, 1]),
        ),
        (TrackProperty::Translation, KeyframeValue::QuatQ30(IDENTITY)),
        (TrackProperty::Rotation, KeyframeValue::Vec3i([0, 0, 0])),
        (TrackProperty::Rotation, KeyframeValue::ScaleQ16([1, 1, 1])),
        (TrackProperty::Rotation, KeyframeValue::Float(0.0)),
        (TrackProperty::Scale, KeyframeValue::Vec3i([1, 1, 1])),
        (TrackProperty::Scale, KeyframeValue::Int(65_536)),
        (TrackProperty::Scale, KeyframeValue::QuatQ30(IDENTITY)),
        (
            TrackProperty::Component("x".to_owned()),
            KeyframeValue::QuatQ30(IDENTITY),
        ),
        (
            TrackProperty::Component("x".to_owned()),
            KeyframeValue::ScaleQ16([1, 1, 1]),
        ),
    ];
    for (property, value) in cases {
        let track = Track::new(target(1, property.clone()), vec![key(0, value)]);
        let error = clip_with(vec![track]).unwrap_err();
        assert!(
            matches!(error, AnimError::InvalidValue { index: 0, .. }),
            "property {property:?}: unexpected error {error:?}"
        );
    }
    // Component tracks accept every supported generic value type.
    for (index, value) in [
        KeyframeValue::Vec3i([1, 2, 3]),
        KeyframeValue::Float(1.5),
        KeyframeValue::Int(-7),
        KeyframeValue::Bool(true),
        KeyframeValue::Text("hi".to_owned()),
    ]
    .into_iter()
    .enumerate()
    {
        let track = Track::new(
            target(1, TrackProperty::Component(format!("c{index}"))),
            vec![key(0, value)],
        );
        clip_with(vec![track]).unwrap();
    }
}

#[test]
fn rejects_non_unit_quaternions_and_accepts_tolerance() {
    for bad in [
        [0, 0, 0, 0],
        [Q30_ONE / 2, 0, 0, 0],
        [Q30_ONE, 0, 0, Q30_ONE],
        [i32::MAX, 0, 0, 0],
        [0, 0, 0, Q30_ONE + 100_000],
    ] {
        let track = Track::new(
            target(1, TrackProperty::Rotation),
            vec![key(0, KeyframeValue::QuatQ30(bad))],
        );
        let error = clip_with(vec![track]).unwrap_err();
        assert!(
            matches!(error, AnimError::InvalidValue { index: 0, .. }),
            "quat {bad:?}: unexpected error {error:?}"
        );
        assert!(!quaternion_is_unit(bad));
    }
    // Slightly off-unit quaternions inside the scene tolerance are accepted.
    let near = [0, 0, 0, Q30_ONE + 1_000];
    assert!(quaternion_is_unit(near));
    let track = Track::new(
        target(1, TrackProperty::Rotation),
        vec![key(0, KeyframeValue::QuatQ30(near))],
    );
    clip_with(vec![track]).unwrap();
    // Right-angle axis quaternions are inside tolerance.
    let half = [759_250_125, 0, 0, 759_250_125];
    assert!(quaternion_is_unit(half));
    clip_with(vec![Track::new(
        target(1, TrackProperty::Rotation),
        vec![key(0, KeyframeValue::QuatQ30(half))],
    )])
    .unwrap();
}

#[test]
fn rejects_non_positive_scale_and_accepts_positive_scale() {
    for bad in [
        [0, 65_536, 65_536],
        [65_536, -1, 65_536],
        [65_536, 65_536, 0],
        [-65_536, -65_536, -65_536],
        [i32::MIN, 1, 1],
    ] {
        let track = Track::new(
            target(1, TrackProperty::Scale),
            vec![key(0, KeyframeValue::ScaleQ16(bad))],
        );
        assert!(matches!(
            clip_with(vec![track]).unwrap_err(),
            AnimError::InvalidValue { index: 0, .. }
        ));
    }
    clip_with(vec![Track::new(
        target(1, TrackProperty::Scale),
        vec![key(0, KeyframeValue::ScaleQ16([1, 65_536, i32::MAX]))],
    )])
    .unwrap();
}

#[test]
fn rejects_non_finite_float_and_oversized_text() {
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let track = Track::new(
            target(1, TrackProperty::Component("f".to_owned())),
            vec![key(0, KeyframeValue::Float(bad))],
        );
        assert!(matches!(
            clip_with(vec![track]).unwrap_err(),
            AnimError::InvalidValue { index: 0, .. }
        ));
    }
    let max_text = "a".repeat(MAX_KEYFRAME_TEXT_BYTES);
    let too_long = "a".repeat(MAX_KEYFRAME_TEXT_BYTES + 1);
    let make = |text: String| {
        Track::new(
            target(1, TrackProperty::Component("label".to_owned())),
            vec![key(0, KeyframeValue::Text(text))],
        )
    };
    clip_with(vec![make(max_text)]).unwrap();
    assert!(matches!(
        clip_with(vec![make(too_long)]).unwrap_err(),
        AnimError::InvalidValue { index: 0, .. }
    ));
}

#[test]
fn rejects_mixed_value_types_within_a_track() {
    let track = Track::new(
        target(1, TrackProperty::Component("v".to_owned())),
        vec![
            key(0, KeyframeValue::Int(1)),
            key(10, KeyframeValue::Float(1.0)),
        ],
    );
    assert_eq!(
        clip_with(vec![track]).unwrap_err(),
        AnimError::MixedValueTypes {
            target: target(1, TrackProperty::Component("v".to_owned())),
            index: 1,
        }
    );
    let track = Track::new(
        target(1, TrackProperty::Component("v".to_owned())),
        vec![
            key(0, KeyframeValue::Bool(false)),
            key(10, KeyframeValue::Int(1)),
        ],
    );
    assert!(matches!(
        clip_with(vec![track]).unwrap_err(),
        AnimError::MixedValueTypes { index: 1, .. }
    ));
}

#[test]
fn enforces_track_keyframe_and_marker_count_limits() {
    // Track count limit.
    let mut tracks: Vec<Track> = (1..=MAX_TRACKS as u64)
        .map(|entity| translation_track(entity, vec![key(0, KeyframeValue::Vec3i([0; 3]))]))
        .collect();
    clip_with(tracks.clone()).unwrap();
    tracks.push(translation_track(
        MAX_TRACKS as u64 + 1,
        vec![key(0, KeyframeValue::Vec3i([0; 3]))],
    ));
    assert!(matches!(
        clip_with(tracks).unwrap_err(),
        AnimError::LimitExceeded {
            what: "tracks",
            limit: MAX_TRACKS,
            actual: 1025
        }
    ));

    // Keyframes per track limit.
    let keys_exact: Vec<Keyframe> = (0..MAX_KEYFRAMES_PER_TRACK as u64)
        .map(|i| key(i * 10, KeyframeValue::Vec3i([i as i64, 0, 0])))
        .collect();
    clip_with(vec![translation_track(1, keys_exact.clone())]).unwrap();
    let mut keys_over = keys_exact;
    keys_over.push(key(
        MAX_KEYFRAMES_PER_TRACK as u64 * 10,
        KeyframeValue::Vec3i([0; 3]),
    ));
    assert!(matches!(
        clip_with(vec![translation_track(1, keys_over)]).unwrap_err(),
        AnimError::LimitExceeded {
            what: "keyframes per track",
            limit: MAX_KEYFRAMES_PER_TRACK,
            ..
        }
    ));

    // Total keyframes limit: 16 * 4096 = 65536 is allowed, 17 tracks exceed it.
    let full_track = |entity: u64| {
        let keys = (0..MAX_KEYFRAMES_PER_TRACK as u64)
            .map(|i| key(i * 10, KeyframeValue::Vec3i([i as i64, 0, 0])))
            .collect();
        translation_track(entity, keys)
    };
    let sixteen: Vec<Track> = (1..=16).map(full_track).collect();
    assert_eq!(16 * MAX_KEYFRAMES_PER_TRACK, MAX_TOTAL_KEYFRAMES);
    clip_with(sixteen).unwrap();
    let mut seventeen: Vec<Track> = (1..=17).map(full_track).collect();
    let error = clip_with(std::mem::take(&mut seventeen)).unwrap_err();
    assert!(matches!(
        error,
        AnimError::LimitExceeded {
            what: "total keyframes",
            limit: MAX_TOTAL_KEYFRAMES,
            actual,
        } if actual > MAX_TOTAL_KEYFRAMES
    ));

    // Marker count limit.
    let markers_exact: Vec<Marker> = (0..MAX_MARKERS as u64)
        .map(|i| Marker::new(i, format!("m{i}")))
        .collect();
    AnimationClip::new("m", 1_000_000, Vec::new(), markers_exact.clone()).unwrap();
    let mut markers_over = markers_exact;
    markers_over.push(Marker::new(MAX_MARKERS as u64, "overflow"));
    assert!(matches!(
        AnimationClip::new("m", 1_000_000, Vec::new(), markers_over).unwrap_err(),
        AnimError::LimitExceeded {
            what: "markers",
            limit: MAX_MARKERS,
            ..
        }
    ));
}
