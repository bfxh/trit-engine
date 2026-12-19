use trit_anim::{
    AdvanceReport, AnimError, AnimationClip, AnimationPlayer, ApplyReport, FiredMarker,
    Interpolation, Keyframe, KeyframeValue, LoopMode, Marker, PlayOptions, Track, TrackProperty,
    TrackTarget, DEFAULT_SPEED_Q16,
};
use trit_scene::{ComponentValue, EntityId, Scene, Transform, Q16_ONE};

fn id(raw: u64) -> EntityId {
    EntityId::new(raw).unwrap()
}

fn slide(
    name: &str,
    duration_ns: u64,
    from: [i64; 3],
    to: [i64; 3],
    markers: Vec<Marker>,
) -> AnimationClip {
    AnimationClip::new(
        name,
        duration_ns,
        vec![Track::new(
            TrackTarget::new(id(1), TrackProperty::Translation),
            vec![
                Keyframe::new(0, KeyframeValue::Vec3i(from), Interpolation::Linear),
                Keyframe::new(duration_ns, KeyframeValue::Vec3i(to), Interpolation::Linear),
            ],
        )],
        markers,
    )
    .unwrap()
}

fn fired_names(report: &AdvanceReport) -> Vec<&str> {
    report
        .fired_markers
        .iter()
        .map(|marker| marker.name.as_str())
        .collect()
}

fn options(loop_mode: LoopMode) -> PlayOptions {
    PlayOptions {
        loop_mode,
        ..PlayOptions::default()
    }
}

#[test]
fn defaults_and_empty_player_are_inert() {
    let defaults = PlayOptions::default();
    assert_eq!(defaults.loop_mode, LoopMode::Once);
    assert_eq!(defaults.fade_ns, 0);
    assert!(defaults.restart);
    assert_eq!(defaults.speed_q16, DEFAULT_SPEED_Q16);
    assert_eq!(DEFAULT_SPEED_Q16, Q16_ONE);

    let mut player = AnimationPlayer::new();
    assert_eq!(player, AnimationPlayer::default());
    assert_eq!(player.active_clip(), None);
    assert_eq!(player.state(), None);
    assert!(!player.is_paused());
    assert!(player.clip_names().is_empty());
    assert_eq!(player.current_pose().unwrap(), trit_anim::ClipPose::new());
    assert_eq!(player.advance(100), AdvanceReport::default());
    assert_eq!(player.advance(u64::MAX), AdvanceReport::default());

    let mut scene = Scene::new();
    let entity = scene.spawn();
    let _ = scene.drain_events().count();
    let before = scene.to_text();
    assert_eq!(player.apply(&mut scene).unwrap(), ApplyReport::default());
    assert_eq!(scene.to_text(), before);
    assert!(scene.events().is_empty());
    assert_eq!(scene.transform(entity).unwrap(), Transform::identity());
}

#[test]
fn play_rejects_unknown_clips_and_non_positive_speed() {
    let mut player = AnimationPlayer::new();
    assert_eq!(
        player.play("missing", PlayOptions::default()).unwrap_err(),
        AnimError::UnknownClip("missing".to_owned())
    );
    player.add_clip(slide("a", 1_000, [0; 3], [1_000, 0, 0], Vec::new()));
    for bad in [0, -1, i32::MIN] {
        let result = player.play(
            "a",
            PlayOptions {
                speed_q16: bad,
                ..PlayOptions::default()
            },
        );
        assert_eq!(result.unwrap_err(), AnimError::InvalidSpeed(bad));
        assert_eq!(player.active_clip(), None);
        assert_eq!(player.state(), None);
    }
    player.play("a", PlayOptions::default()).unwrap();
    assert_eq!(player.active_clip(), Some("a"));
}

#[test]
fn play_once_clamps_finishes_and_does_not_refire() {
    let mut player = AnimationPlayer::new();
    player.add_clip(slide(
        "a",
        1_000,
        [0, 0, 0],
        [1_000, 0, 0],
        vec![Marker::new(0, "start"), Marker::new(1_000, "end")],
    ));
    player.play("a", PlayOptions::default()).unwrap();
    let initial = player.state().unwrap();
    assert_eq!(initial.clip, "a");
    assert_eq!(initial.position_ns, 0);
    assert_eq!(initial.clip_time_ns, 0);
    assert_eq!(initial.loop_mode, LoopMode::Once);
    assert_eq!(initial.speed_q16, Q16_ONE);
    assert!(!initial.paused);
    assert!(!initial.fading);
    assert_eq!(initial.fade_elapsed_ns, 0);
    assert_eq!(initial.fade_duration_ns, 0);
    assert!(!initial.finished);

    // Markers at time 0 fire on the first advance, even with dt = 0.
    let report = player.advance(0);
    assert_eq!(fired_names(&report), vec!["start"]);
    assert!(!report.finished);
    assert!(!report.transition_finished);

    let report = player.advance(400);
    assert!(report.fired_markers.is_empty());
    assert!(!report.finished);
    assert_eq!(player.state().unwrap().position_ns, 400);
    assert_eq!(player.state().unwrap().clip_time_ns, 400);

    let report = player.advance(599);
    assert!(report.fired_markers.is_empty());
    assert!(!report.finished);
    assert_eq!(player.state().unwrap().position_ns, 999);

    let report = player.advance(1);
    assert_eq!(
        report.fired_markers,
        vec![FiredMarker {
            clip: "a".to_owned(),
            name: "end".to_owned(),
            time_ns: 1_000,
        }]
    );
    assert!(report.finished);
    assert!(!report.transition_finished);
    let finished = player.state().unwrap();
    assert_eq!(finished.position_ns, 1_000);
    assert_eq!(finished.clip_time_ns, 1_000);
    assert!(finished.finished);

    // Further advances stay clamped, finished and silent.
    for dt in [0, 1, 500, 10_000] {
        let report = player.advance(dt);
        assert!(report.fired_markers.is_empty());
        assert!(report.finished);
        assert!(!report.transition_finished);
        assert_eq!(player.state().unwrap().position_ns, 1_000);
    }
}

#[test]
fn play_loop_wraps_and_fires_markers_without_duplicates() {
    let mut player = AnimationPlayer::new();
    player.add_clip(slide(
        "a",
        1_000,
        [0, 0, 0],
        [1_000, 0, 0],
        vec![
            Marker::new(0, "start"),
            Marker::new(500, "mid"),
            Marker::new(1_000, "end"),
        ],
    ));
    player.play("a", options(LoopMode::Loop)).unwrap();

    let report = player.advance(100);
    assert_eq!(report.fired_markers.len(), 1);
    assert_eq!(report.fired_markers[0].name, "start");
    assert_eq!(report.fired_markers[0].time_ns, 0);
    assert_eq!(report.fired_markers[0].clip, "a");
    assert!(!report.finished);

    let report = player.advance(500);
    assert_eq!(fired_names(&report), vec!["mid"]);
    assert_eq!(report.fired_markers[0].time_ns, 500);

    let report = player.advance(200);
    assert!(report.fired_markers.is_empty());
    assert_eq!(player.state().unwrap().position_ns, 800);
    assert_eq!(player.state().unwrap().clip_time_ns, 800);

    // Crossing raw position 1000 hits both the end marker (end of cycle) and
    // the time-0 marker (start of the next cycle); ties report in clip order.
    let report = player.advance(300);
    assert_eq!(fired_names(&report), vec!["start", "end"]);
    let state = player.state().unwrap();
    assert_eq!(state.position_ns, 1_100);
    assert_eq!(state.clip_time_ns, 100);
    assert!(!state.finished);
    assert!(!report.finished);

    // Nothing is repeated on the next tick.
    let report = player.advance(100);
    assert!(report.fired_markers.is_empty());
    assert_eq!(player.state().unwrap().position_ns, 1_200);

    // The next genuine crossing fires once more.
    let report = player.advance(300);
    assert_eq!(fired_names(&report), vec!["mid"]);
    assert_eq!(player.state().unwrap().position_ns, 1_500);
    assert_eq!(player.state().unwrap().clip_time_ns, 500);
}

#[test]
fn markers_at_zero_fire_once_on_first_advance_even_with_zero_dt() {
    let mut player = AnimationPlayer::new();
    player.add_clip(slide(
        "a",
        100,
        [0; 3],
        [100, 0, 0],
        vec![
            Marker::new(0, "zero_a"),
            Marker::new(0, "zero_b"),
            Marker::new(50, "half"),
        ],
    ));
    player.play("a", PlayOptions::default()).unwrap();
    let report = player.advance(0);
    assert_eq!(fired_names(&report), vec!["zero_a", "zero_b"]);
    assert!(!report.finished);
    assert_eq!(player.state().unwrap().position_ns, 0);
    // A second zero-dt advance does not fire them again.
    assert!(player.advance(0).fired_markers.is_empty());
    let report = player.advance(49);
    assert!(report.fired_markers.is_empty());
    let report = player.advance(1);
    assert_eq!(fired_names(&report), vec!["half"]);
    let report = player.advance(10);
    assert!(report.fired_markers.is_empty());
    assert!(!report.finished);
    let report = player.advance(40);
    assert!(report.fired_markers.is_empty());
    assert!(report.finished);
}

#[test]
fn markers_at_duration_fire_in_once_mode_once() {
    let mut player = AnimationPlayer::new();
    player.add_clip(slide(
        "a",
        100,
        [0; 3],
        [100, 0, 0],
        vec![Marker::new(100, "end")],
    ));
    player.play("a", PlayOptions::default()).unwrap();
    assert!(player.advance(99).fired_markers.is_empty());
    let report = player.advance(1);
    assert_eq!(fired_names(&report), vec!["end"]);
    assert!(report.finished);
    assert!(player.advance(1).fired_markers.is_empty());
}

#[test]
fn pingpong_markers_fire_on_rising_and_falling_crossings() {
    let mut player = AnimationPlayer::new();
    player.add_clip(slide(
        "pp",
        100,
        [0; 3],
        [100, 0, 0],
        vec![
            Marker::new(0, "z"),
            Marker::new(25, "q1"),
            Marker::new(75, "q3"),
            Marker::new(100, "peak"),
        ],
    ));
    player.play("pp", options(LoopMode::PingPong)).unwrap();

    // raw 0 -> 0: time-0 marker only.
    assert_eq!(fired_names(&player.advance(0)), vec!["z"]);
    // raw 0 -> 20: nothing.
    assert!(player.advance(20).fired_markers.is_empty());
    // raw 20 -> 40: q1 rising at raw 25.
    assert_eq!(fired_names(&player.advance(20)), vec!["q1"]);
    // raw 40 -> 90: q3 rising at raw 75.
    assert_eq!(fired_names(&player.advance(50)), vec!["q3"]);
    assert_eq!(player.state().unwrap().clip_time_ns, 90);
    // raw 90 -> 110: peak at raw 100.
    let report = player.advance(20);
    assert_eq!(fired_names(&report), vec!["peak"]);
    assert_eq!(player.state().unwrap().clip_time_ns, 90);
    // raw 110 -> 160: q3 falling at raw 125 (clip time 75).
    let report = player.advance(50);
    assert_eq!(fired_names(&report), vec!["q3"]);
    assert_eq!(report.fired_markers[0].time_ns, 75);
    assert_eq!(player.state().unwrap().clip_time_ns, 40);
    // raw 160 -> 210: q1 falling at raw 175, then time-0 marker at raw 200.
    let report = player.advance(50);
    assert_eq!(fired_names(&report), vec!["q1", "z"]);
    assert_eq!(player.state().unwrap().position_ns, 210);
    assert_eq!(player.state().unwrap().clip_time_ns, 10);
    assert!(!report.finished);
    // raw 210 -> 224: nothing.
    assert!(player.advance(14).fired_markers.is_empty());
    // raw 224 -> 225: q1 rising again in the second period.
    assert_eq!(fired_names(&player.advance(1)), vec!["q1"]);
}

#[test]
fn markers_fire_at_most_once_per_advance_across_multiple_cycles() {
    let mut player = AnimationPlayer::new();
    player.add_clip(slide(
        "a",
        100,
        [0; 3],
        [100, 0, 0],
        vec![
            Marker::new(0, "a"),
            Marker::new(50, "b"),
            Marker::new(100, "c"),
        ],
    ));
    player.play("a", options(LoopMode::Loop)).unwrap();
    // One huge advance crossing several cycles reports each marker once, in
    // order of first occurrence.
    let report = player.advance(340);
    assert_eq!(fired_names(&report), vec!["a", "b", "c"]);
    let times: Vec<u64> = report.fired_markers.iter().map(|m| m.time_ns).collect();
    assert_eq!(times, vec![0, 50, 100]);
    assert_eq!(player.state().unwrap().position_ns, 340);
    // 340 -> 349 crosses nothing.
    assert!(player.advance(9).fired_markers.is_empty());
    // 349 -> 350 reaches b at raw 350 (third cycle's 50).
    assert_eq!(fired_names(&player.advance(1)), vec!["b"]);
    // 350 -> 400 reaches c and a at raw 400, in clip order.
    let report = player.advance(50);
    assert_eq!(fired_names(&report), vec!["a", "c"]);
    assert_eq!(player.state().unwrap().position_ns, 400);
    assert_eq!(player.state().unwrap().clip_time_ns, 0);
}

#[test]
fn paused_player_is_inert_until_resumed() {
    let mut player = AnimationPlayer::new();
    player.add_clip(slide(
        "a",
        1_000,
        [0; 3],
        [1_000, 0, 0],
        vec![Marker::new(0, "start"), Marker::new(100, "early")],
    ));
    player.play("a", PlayOptions::default()).unwrap();
    assert_eq!(fired_names(&player.advance(0)), vec!["start"]);
    assert_eq!(fired_names(&player.advance(100)), vec!["early"]);
    assert_eq!(player.state().unwrap().position_ns, 100);

    player.pause();
    assert!(player.is_paused());
    assert!(player.state().unwrap().paused);
    for dt in [0, 50, 5_000] {
        assert_eq!(player.advance(dt), AdvanceReport::default());
    }
    assert_eq!(player.state().unwrap().position_ns, 100);
    // Sampling and applying still return the pose at the paused position.
    let pose = player.current_pose().unwrap();
    assert_eq!(
        pose.get(id(1), &TrackProperty::Translation),
        Some(&KeyframeValue::Vec3i([100, 0, 0]))
    );

    player.resume();
    assert!(!player.is_paused());
    assert!(!player.state().unwrap().paused);
    let report = player.advance(900);
    assert!(report.fired_markers.is_empty());
    assert!(report.finished);
    assert_eq!(player.state().unwrap().position_ns, 1_000);
}

#[test]
fn seek_positions_active_layer_and_skips_passed_markers() {
    let mut player = AnimationPlayer::new();
    player.add_clip(slide(
        "a",
        1_000,
        [0; 3],
        [1_000, 0, 0],
        vec![
            Marker::new(0, "z"),
            Marker::new(100, "a"),
            Marker::new(500, "b"),
        ],
    ));
    player.play("a", PlayOptions::default()).unwrap();
    assert_eq!(fired_names(&player.advance(50)), vec!["z"]);

    player.seek(400).unwrap();
    let state = player.state().unwrap();
    assert_eq!(state.position_ns, 400);
    assert_eq!(state.clip_time_ns, 400);
    assert!(!state.finished);
    assert_eq!(
        player
            .current_pose()
            .unwrap()
            .get(id(1), &TrackProperty::Translation),
        Some(&KeyframeValue::Vec3i([400, 0, 0]))
    );
    // Only markers strictly after 400 fire.
    let report = player.advance(200);
    assert_eq!(fired_names(&report), vec!["b"]);
    assert_eq!(player.state().unwrap().position_ns, 600);

    // Seeking past the end clamps to the duration and finishes a Once clip.
    player.seek(5_000).unwrap();
    let state = player.state().unwrap();
    assert_eq!(state.position_ns, 1_000);
    assert_eq!(state.clip_time_ns, 1_000);
    assert!(state.finished);
    assert!(player.advance(10).fired_markers.is_empty());

    // Seeking back does not fire passed markers retroactively.
    player.seek(200).unwrap();
    assert!(!player.state().unwrap().finished);
    let report = player.advance(10);
    assert!(report.fired_markers.is_empty());
    assert!(!report.finished);
    assert_eq!(player.state().unwrap().position_ns, 210);

    // Loop mode: seeking to 0 treats the time-0 marker as passed; the next
    // wrap reaches it again in the following cycle.
    player.play("a", options(LoopMode::Loop)).unwrap();
    assert_eq!(fired_names(&player.advance(0)), vec!["z"]);
    player.advance(100);
    assert_eq!(player.state().unwrap().position_ns, 100);
    player.seek(0).unwrap();
    let report = player.advance(10);
    assert!(report.fired_markers.is_empty());
    assert_eq!(player.state().unwrap().position_ns, 10);
    let report = player.advance(990);
    // `a` at raw 100, `b` at raw 500 and the next cycle's `z` at raw 1000.
    assert_eq!(fired_names(&report), vec!["a", "b", "z"]);
    assert_eq!(player.state().unwrap().position_ns, 1_000);
    assert_eq!(player.state().unwrap().clip_time_ns, 0);
}

#[test]
fn seek_without_active_clip_errors() {
    let mut player = AnimationPlayer::new();
    assert_eq!(player.seek(10).unwrap_err(), AnimError::NoActiveClip);
    player.add_clip(slide("a", 100, [0; 3], [100, 0, 0], Vec::new()));
    player.play("a", PlayOptions::default()).unwrap();
    player.seek(10).unwrap();
    player.stop(0);
    assert_eq!(player.seek(10).unwrap_err(), AnimError::NoActiveClip);
}

#[test]
fn speed_q16_scales_time_and_rounds_ties_away_from_zero() {
    let mut player = AnimationPlayer::new();
    player.add_clip(slide("a", 10_000, [0; 3], [10_000, 0, 0], Vec::new()));
    let with_speed = |speed_q16: i32| PlayOptions {
        speed_q16,
        ..PlayOptions::default()
    };

    // Default 1.0x.
    player.play("a", PlayOptions::default()).unwrap();
    assert_eq!(player.advance(100).fired_markers.len(), 0);
    assert_eq!(player.state().unwrap().position_ns, 100);

    // 2.0x.
    player.play("a", with_speed(2 * Q16_ONE)).unwrap();
    player.advance(100);
    assert_eq!(player.state().unwrap().position_ns, 200);

    // 0.5x: 100 ns -> 50 ns; 3 ns -> 1.5 ns -> 2 ns (ties away from zero).
    player.play("a", with_speed(Q16_ONE / 2)).unwrap();
    player.advance(100);
    assert_eq!(player.state().unwrap().position_ns, 50);
    player.advance(3);
    assert_eq!(player.state().unwrap().position_ns, 52);

    // 1/65536x: 32767 ns -> 0.49998 -> 0; 32768 ns -> 0.5 -> 1 (ties away).
    player.play("a", with_speed(1)).unwrap();
    player.advance(32_767);
    assert_eq!(player.state().unwrap().position_ns, 0);
    player.advance(32_768);
    assert_eq!(player.state().unwrap().position_ns, 1);

    // 3.0x.
    player.play("a", with_speed(3 * Q16_ONE)).unwrap();
    player.advance(1);
    assert_eq!(player.state().unwrap().position_ns, 3);

    // Huge speed saturates and clamps a Once clip to its duration.
    player.play("a", with_speed(i32::MAX)).unwrap();
    let report = player.advance(u64::MAX);
    assert!(report.finished);
    assert_eq!(player.state().unwrap().position_ns, 10_000);
    assert_eq!(player.state().unwrap().clip_time_ns, 10_000);

    // Score used above must be a real clip; quick sanity on the stored clip.
    assert_eq!(player.clip("a").unwrap().duration_ns(), 10_000);
}

#[test]
fn restart_semantics_for_same_and_different_clips() {
    let mut player = AnimationPlayer::new();
    player.add_clip(slide(
        "a",
        1_000,
        [0; 3],
        [1_000, 0, 0],
        vec![Marker::new(0, "start"), Marker::new(500, "mid")],
    ));
    player.add_clip(slide("b", 1_000, [5; 3], [6; 3], Vec::new()));
    player.play("a", PlayOptions::default()).unwrap();
    assert_eq!(fired_names(&player.advance(0)), vec!["start"]);
    player.advance(300);
    assert_eq!(player.state().unwrap().position_ns, 300);

    // restart == false on the already active clip is a complete no-op: the
    // requested loop mode and speed are ignored too.
    player
        .play(
            "a",
            PlayOptions {
                loop_mode: LoopMode::Loop,
                fade_ns: 50,
                restart: false,
                speed_q16: 2 * Q16_ONE,
            },
        )
        .unwrap();
    let state = player.state().unwrap();
    assert_eq!(state.position_ns, 300);
    assert_eq!(state.loop_mode, LoopMode::Once);
    assert_eq!(state.speed_q16, Q16_ONE);
    assert!(!state.fading);
    player.advance(10);
    assert_eq!(player.state().unwrap().position_ns, 310);

    // restart == true restarts the active clip from zero.
    player.play("a", PlayOptions::default()).unwrap();
    assert_eq!(player.state().unwrap().position_ns, 0);
    let report = player.advance(10);
    assert_eq!(fired_names(&report), vec!["start"]);
    assert_eq!(player.state().unwrap().position_ns, 10);

    // A different clip always starts from zero even with restart == false.
    player
        .play(
            "b",
            PlayOptions {
                loop_mode: LoopMode::Loop,
                restart: false,
                ..PlayOptions::default()
            },
        )
        .unwrap();
    let state = player.state().unwrap();
    assert_eq!(state.clip, "b");
    assert_eq!(state.position_ns, 0);
    assert_eq!(state.loop_mode, LoopMode::Loop);
}

#[test]
fn stop_clears_all_layers_immediately() {
    let mut player = AnimationPlayer::new();
    player.add_clip(slide(
        "a",
        1_000,
        [0; 3],
        [1_000, 0, 0],
        vec![Marker::new(500, "x")],
    ));
    player.add_clip(slide("b", 1_000, [5; 3], [6; 3], Vec::new()));
    let mut scene = Scene::new();
    let entity = scene.spawn();
    let before = scene.to_text();

    player.play("a", PlayOptions::default()).unwrap();
    player.advance(100);
    player.pause();
    // Fade-out is not performed: `stop` drops every layer at once, even with a
    // non-zero fade argument.
    player.stop(500);
    assert_eq!(player.active_clip(), None);
    assert_eq!(player.state(), None);
    assert!(player.current_pose().unwrap().is_empty());
    assert_eq!(player.advance(100), AdvanceReport::default());
    player.resume();
    player.apply(&mut scene).unwrap();
    assert_eq!(scene.to_text(), before);
    assert_eq!(scene.transform(entity).unwrap(), Transform::identity());

    // Starting a crossfade and stopping mid-fade clears both layers.
    player.play("a", PlayOptions::default()).unwrap();
    player.advance(100);
    player
        .play(
            "b",
            PlayOptions {
                fade_ns: 100,
                ..PlayOptions::default()
            },
        )
        .unwrap();
    player.advance(50);
    assert!(player.state().unwrap().fading);
    player.stop(0);
    assert_eq!(player.state(), None);
    assert_eq!(player.advance(100), AdvanceReport::default());
    // Playing again after stop starts clean from zero.
    player.play("b", PlayOptions::default()).unwrap();
    assert_eq!(player.state().unwrap().position_ns, 0);
    assert!(!player.state().unwrap().fading);
}

#[test]
fn clip_registry_replaces_removes_and_active_layers_keep_snapshots() {
    let mut player = AnimationPlayer::new();
    let old_a = slide("a", 100, [0; 3], [100, 0, 0], Vec::new());
    let b = slide("b", 100, [0; 3], [50, 0, 0], Vec::new());
    let c = slide("c", 100, [0; 3], [25, 0, 0], Vec::new());
    assert_eq!(player.add_clip(old_a.clone()), None);
    assert_eq!(player.add_clip(b.clone()), None);
    assert_eq!(player.add_clip(c.clone()), None);
    assert_eq!(player.clip_names(), vec!["a", "b", "c"]);
    assert_eq!(player.clip("a"), Some(&old_a));
    assert_eq!(player.clip("zzz"), None);

    // Play "a", then replace and remove it in the registry.
    player.play("a", PlayOptions::default()).unwrap();
    player.advance(50);
    let replacement = slide("a", 100, [500; 3], [500; 3], Vec::new());
    assert_eq!(player.add_clip(replacement.clone()), Some(old_a));
    assert_eq!(player.clip("a"), Some(&replacement));
    assert_eq!(player.remove_clip("a"), Some(replacement));
    assert_eq!(player.remove_clip("a"), None);
    assert_eq!(player.clip_names(), vec!["b", "c"]);

    // The active layer keeps playing its snapshot of the original clip.
    assert_eq!(player.active_clip(), Some("a"));
    assert_eq!(
        player
            .current_pose()
            .unwrap()
            .get(id(1), &TrackProperty::Translation),
        Some(&KeyframeValue::Vec3i([50, 0, 0]))
    );
    player.advance(50);
    let mut scene = Scene::new();
    let entity = scene.spawn();
    let report = player.apply(&mut scene).unwrap();
    assert_eq!(report.applied_tracks, 1);
    assert_eq!(report.missing_entities, Vec::new());
    assert_eq!(scene.transform(entity).unwrap().translation_mm, [100, 0, 0]);
}

#[test]
fn player_apply_samples_current_pose_and_reports_missing_entities() {
    let mut scene = Scene::new();
    let one = scene.spawn();
    let two = scene.spawn();
    let rotation = [0, 0, 759_250_125, 759_250_125];
    let scale = [2 * Q16_ONE, 3 * Q16_ONE, 4 * Q16_ONE];
    scene
        .set_transform(one, Transform::from_trs([9, 9, 9], rotation, scale))
        .unwrap();
    scene
        .set_component(two, "hp", ComponentValue::Int(1))
        .unwrap();

    let clip = AnimationClip::new(
        "multi",
        100,
        vec![
            Track::new(
                TrackTarget::new(one, TrackProperty::Translation),
                vec![
                    Keyframe::new(0, KeyframeValue::Vec3i([0, 0, 0]), Interpolation::Linear),
                    Keyframe::new(
                        100,
                        KeyframeValue::Vec3i([100, 0, 0]),
                        Interpolation::Linear,
                    ),
                ],
            ),
            Track::new(
                TrackTarget::new(two, TrackProperty::Component("hp".to_owned())),
                vec![
                    Keyframe::new(0, KeyframeValue::Int(10), Interpolation::Linear),
                    Keyframe::new(100, KeyframeValue::Int(20), Interpolation::Linear),
                ],
            ),
            Track::new(
                TrackTarget::new(id(99), TrackProperty::Translation),
                vec![Keyframe::new(
                    0,
                    KeyframeValue::Vec3i([1, 2, 3]),
                    Interpolation::Step,
                )],
            ),
        ],
        Vec::new(),
    )
    .unwrap();
    let mut player = AnimationPlayer::new();
    player.add_clip(clip);
    player.play("multi", PlayOptions::default()).unwrap();

    // Before advancing, the pose is sampled at time 0.
    let report = player.apply(&mut scene).unwrap();
    assert_eq!(
        report,
        ApplyReport {
            applied_tracks: 2,
            applied_entities: 2,
            missing_entities: vec![id(99)],
        }
    );
    let transform = scene.transform(one).unwrap();
    assert_eq!(transform.translation_mm, [0, 0, 0]);
    assert_eq!(transform.rotation_q30, rotation);
    assert_eq!(transform.scale_q16, scale);
    assert_eq!(
        scene.get_component(two, "hp").unwrap(),
        Some(&ComponentValue::Int(10))
    );

    player.advance(50);
    player.apply(&mut scene).unwrap();
    assert_eq!(scene.transform(one).unwrap().translation_mm, [50, 0, 0]);
    assert_eq!(scene.transform(one).unwrap().rotation_q30, rotation);
    assert_eq!(scene.transform(one).unwrap().scale_q16, scale);
    assert_eq!(
        scene.get_component(two, "hp").unwrap(),
        Some(&ComponentValue::Int(15))
    );

    player.advance(50);
    player.apply(&mut scene).unwrap();
    assert_eq!(scene.transform(one).unwrap().translation_mm, [100, 0, 0]);
    assert_eq!(
        scene.get_component(two, "hp").unwrap(),
        Some(&ComponentValue::Int(20))
    );
}

#[test]
fn player_apply_skips_despawned_entities_and_scene_stays_usable() {
    let mut scene = Scene::new();
    let one = scene.spawn();
    let other = scene.spawn();
    scene
        .set_component(other, "keep", ComponentValue::Text("yes".to_owned()))
        .unwrap();

    let clip = AnimationClip::new(
        "one",
        100,
        vec![
            Track::new(
                TrackTarget::new(one, TrackProperty::Translation),
                vec![
                    Keyframe::new(0, KeyframeValue::Vec3i([0, 0, 0]), Interpolation::Linear),
                    Keyframe::new(
                        100,
                        KeyframeValue::Vec3i([100, 0, 0]),
                        Interpolation::Linear,
                    ),
                ],
            ),
            Track::new(
                TrackTarget::new(one, TrackProperty::Component("tag".to_owned())),
                vec![Keyframe::new(0, KeyframeValue::Int(7), Interpolation::Step)],
            ),
        ],
        Vec::new(),
    )
    .unwrap();
    let mut player = AnimationPlayer::new();
    player.add_clip(clip);
    player.play("one", PlayOptions::default()).unwrap();
    player.advance(20);
    assert!(scene.despawn(one));
    // The scene remains fully operable after the tracked entity disappeared.
    let spawned = scene.spawn();
    scene.set_parent(spawned, Some(other)).unwrap();
    assert_eq!(scene.children(other), &[spawned]);
    let report = player.apply(&mut scene).unwrap();
    assert_eq!(
        report,
        ApplyReport {
            applied_tracks: 0,
            applied_entities: 0,
            missing_entities: vec![one],
        }
    );
    assert_eq!(
        scene.get_component(other, "keep").unwrap(),
        Some(&ComponentValue::Text("yes".to_owned()))
    );
    assert_eq!(scene.len(), 2);
    assert_eq!(scene.entities(), vec![other, spawned]);
    assert_eq!(scene.transform(other).unwrap().translation_mm, [0, 0, 0]);
}

#[test]
fn finished_flag_is_only_set_for_once_clips() {
    let mut player = AnimationPlayer::new();
    player.add_clip(slide("a", 100, [0; 3], [100, 0, 0], Vec::new()));

    for mode in [LoopMode::Loop, LoopMode::PingPong] {
        player.play("a", options(mode)).unwrap();
        for dt in [10, 90, 100, 250, 1_000] {
            let report = player.advance(dt);
            assert!(!report.finished, "{mode:?} after {dt}");
            assert!(!player.state().unwrap().finished, "{mode:?} after {dt}");
        }
    }

    player.play("a", options(LoopMode::Once)).unwrap();
    let report = player.advance(99);
    assert!(!report.finished);
    let report = player.advance(1);
    assert!(report.finished);
    assert!(player.state().unwrap().finished);
    // Switching to a looping clip clears the finished state.
    player.play("a", options(LoopMode::Loop)).unwrap();
    assert!(!player.state().unwrap().finished);
    let report = player.advance(100);
    assert!(!report.finished);
}

#[test]
fn once_clip_with_marker_at_end_and_multiple_markers_is_ordered() {
    let mut player = AnimationPlayer::new();
    player.add_clip(slide(
        "a",
        1_000,
        [0; 3],
        [1_000, 0, 0],
        vec![
            Marker::new(0, "a"),
            Marker::new(200, "b"),
            Marker::new(200, "b2"),
            Marker::new(900, "c"),
            Marker::new(1_000, "d"),
        ],
    ));
    player.play("a", options(LoopMode::Once)).unwrap();
    let report = player.advance(250);
    assert_eq!(fired_names(&report), vec!["a", "b", "b2"]);
    let report = player.advance(750);
    assert_eq!(fired_names(&report), vec!["c", "d"]);
    assert!(report.finished);
    let report = player.advance(1_000);
    assert!(report.fired_markers.is_empty());
    assert!(report.finished);
}
