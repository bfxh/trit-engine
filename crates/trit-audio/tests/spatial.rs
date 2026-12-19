//! Spatial attenuation/pan, event queueing, voice limits and mixing logic.

use trit_audio::{
    spatialize, AudioEvent, AudioListener, Bus, Clip, SceneAudio, SpatialError, SpatialParams,
    MAX_PENDING_EVENTS,
};

const RATE: u32 = 48_000;

fn clip(frames: usize) -> Clip {
    Clip::new(RATE, 1, vec![0.5; frames]).unwrap()
}

fn close(left: f32, right: f32) -> bool {
    (left - right).abs() < 1e-5
}

#[test]
fn spatialize_attenuation_and_pan_formulas() {
    let listener = AudioListener::default();
    let params = SpatialParams::new(1_000, 11_000).unwrap();

    // At the listener: full gain, center pan.
    let at = spatialize(&listener, [0, 0, 0], &params).unwrap();
    assert!(close(at.gain, 1.0));
    assert!(close(at.pan, 0.0));
    assert!(at.distance_mm == 0.0);

    // On +X: hard right.
    let right = spatialize(&listener, [1_000, 0, 0], &params).unwrap();
    assert!(close(right.gain, 1.0));
    assert!(close(right.pan, 1.0));
    let left = spatialize(&listener, [-1_000, 0, 0], &params).unwrap();
    assert!(close(left.pan, -1.0));

    // Midpoint of the linear roll-off: (11000 - 6000) / 10000 = 0.5.
    let mid = spatialize(&listener, [6_000, 0, 0], &params).unwrap();
    assert!(close(mid.gain, 0.5));
    assert!(close(mid.pan, 1.0));
    assert!(close(mid.distance_mm as f32, 6_000.0));

    // Inside min distance stays 1.0; at/beyond max is silent.
    let inside = spatialize(&listener, [500, 0, 0], &params).unwrap();
    assert!(close(inside.gain, 1.0));
    let far = spatialize(&listener, [11_000, 0, 0], &params).unwrap();
    assert!(close(far.gain, 0.0));
    let beyond = spatialize(&listener, [100_000, 0, 0], &params).unwrap();
    assert!(close(beyond.gain, 0.0));

    // Direction is normalized before projecting on the listener right vector:
    // (-3000, 4000, 0) has distance 5000, gain (11000-5000)/10000 = 0.6 and
    // pan -3000/5000 = -0.6.
    let diagonal = spatialize(&listener, [-3_000, 4_000, 0], &params).unwrap();
    assert!(close(diagonal.gain, 0.6));
    assert!(close(diagonal.pan, -0.6));

    // Rotated listener: right = +Z.
    let rotated = AudioListener::new([0, 0, 0], [0.0, 0.0, 1.0]).unwrap();
    let rotated_params = SpatialParams::new(1_000, 3_000).unwrap();
    let side = spatialize(&rotated, [0, 0, 2_000], &rotated_params).unwrap();
    assert!(close(side.gain, 0.5));
    assert!(close(side.pan, 1.0));
    let ignored = spatialize(&rotated, [2_000, 0, 0], &rotated_params).unwrap();
    assert!(close(ignored.pan, 0.0));

    // Non-unit right axis is normalized.
    let scaled = AudioListener::new([0, 0, 0], [4.0, 0.0, 0.0]).unwrap();
    let scaled_gain = spatialize(&scaled, [5_000, 0, 0], &params).unwrap();
    assert!(close(scaled_gain.pan, 1.0));
    assert!(close(scaled_gain.gain, 0.6));

    // Validation.
    assert!(matches!(
        SpatialParams::new(10, 0),
        Err(SpatialError::InvalidParams { .. })
    ));
    assert!(matches!(
        SpatialParams::new(20, 10),
        Err(SpatialError::InvalidParams { .. })
    ));
    assert!(matches!(
        AudioListener::new([0, 0, 0], [0.0, 0.0, 0.0]),
        Err(SpatialError::InvalidListener { .. })
    ));
    assert!(matches!(
        AudioListener::new([0, 0, 0], [f32::NAN, 0.0, 0.0]),
        Err(SpatialError::InvalidListener { .. })
    ));
    // min == max is allowed: full inside, silent outside.
    let step = SpatialParams::new(1_000, 1_000).unwrap();
    assert!(close(
        spatialize(&listener, [1_000, 0, 0], &step).unwrap().gain,
        1.0
    ));
    assert!(close(
        spatialize(&listener, [1_001, 0, 0], &step).unwrap().gain,
        0.0
    ));
}

#[test]
fn event_and_clip_name_validation() {
    assert!(matches!(
        AudioEvent::new(""),
        Err(SpatialError::InvalidName { .. })
    ));
    assert!(matches!(
        AudioEvent::new("bad\nname"),
        Err(SpatialError::InvalidName { .. })
    ));
    assert!(matches!(
        AudioEvent::new("x".repeat(65)),
        Err(SpatialError::InvalidName { .. })
    ));
    let valid = AudioEvent::new("footstep.stone")
        .unwrap()
        .with_priority(3)
        .with_gain(0.25)
        .with_pan(-0.5)
        .with_looping(true)
        .with_bus(Bus::Music);
    assert_eq!(valid.name, "footstep.stone");
    assert_eq!(valid.priority, 3);
    assert!(close(valid.gain, 0.25));
    assert!(close(valid.pan, -0.5));
    assert!(valid.looping);
    assert_eq!(valid.bus, Bus::Music);
    assert_eq!(valid.position_mm, None);
    assert!(valid.validate().is_ok());

    let invalid_gain = AudioEvent::new("e").unwrap().with_gain(-0.1);
    assert_eq!(
        invalid_gain.validate(),
        Err(SpatialError::InvalidGain(-0.1))
    );
    let nan_gain = AudioEvent::new("e").unwrap().with_gain(f32::NAN);
    assert!(matches!(
        nan_gain.validate(),
        Err(SpatialError::InvalidGain(value)) if value.is_nan()
    ));
    assert_eq!(
        AudioEvent::new("e").unwrap().with_pan(1.5).validate(),
        Err(SpatialError::InvalidPan(1.5))
    );
    let bad_spatial = AudioEvent::at("e", [1, 2, 3])
        .unwrap()
        .with_spatial(SpatialParams {
            min_distance_mm: 100,
            max_distance_mm: 0,
        });
    assert!(matches!(
        bad_spatial.validate(),
        Err(SpatialError::InvalidParams { .. })
    ));

    let mut audio = SceneAudio::new(RATE, 2).unwrap();
    assert!(matches!(
        audio.register_clip("", clip(4)),
        Err(SpatialError::InvalidName { .. })
    ));
    assert!(matches!(
        audio.register_clip("bad name\t", clip(4)),
        Err(SpatialError::InvalidName { .. })
    ));
    audio.register_clip("zeta", clip(4)).unwrap();
    audio.register_clip("alpha", clip(4)).unwrap();
    assert_eq!(audio.clip_names(), vec!["alpha", "zeta"]);
    assert!(audio.unregister_clip("alpha").is_some());
    assert!(audio.unregister_clip("alpha").is_none());
    assert_eq!(audio.clip_names(), vec!["zeta"]);

    // Invalid event is rejected when posted and never queued.
    assert!(matches!(
        audio.post_event(AudioEvent::new("e").unwrap().with_gain(f32::INFINITY)),
        Err(SpatialError::InvalidGain(_))
    ));
    assert_eq!(audio.pending_events(), 0);
}

#[test]
fn queue_is_bounded_and_missing_clips_are_dropped() {
    let mut audio = SceneAudio::new(RATE, 2).unwrap();
    let event = AudioEvent::new("missing").unwrap();
    for _ in 0..MAX_PENDING_EVENTS {
        audio.post_event(event.clone()).unwrap();
    }
    assert_eq!(audio.pending_events(), MAX_PENDING_EVENTS);
    assert_eq!(
        audio.post_event(event.clone()),
        Err(SpatialError::QueueFull)
    );
    let report = audio.flush_events().unwrap();
    assert_eq!(report.dropped_missing_clip, MAX_PENDING_EVENTS);
    assert!(report.triggered.is_empty());
    assert!(report.stolen.is_empty());
    assert_eq!(audio.pending_events(), 0);
    assert_eq!(audio.active_voice_count(), 0);

    for _ in 0..3 {
        audio.post_event(event.clone()).unwrap();
    }
    assert_eq!(audio.clear_pending_events(), 3);
    assert_eq!(audio.pending_events(), 0);
}

#[test]
fn spatial_voices_follow_listener_and_source_movement() {
    let mut audio = SceneAudio::new(RATE, 2).unwrap();
    audio.register_clip("beep", clip(16)).unwrap();
    let params = SpatialParams::new(1_000, 3_000).unwrap();

    audio
        .post_event(
            AudioEvent::at("beep", [2_000, 0, 0])
                .unwrap()
                .with_spatial(params)
                .with_gain(0.8),
        )
        .unwrap();
    let report = audio.flush_events().unwrap();
    assert_eq!(report.triggered.len(), 1);
    let id = report.triggered[0];

    // Distance 2000 in [1000, 3000] -> gain 0.8 * 0.5 = 0.4, hard right.
    let voice = audio.active_voice(id).unwrap();
    assert!(close(voice.gain, 0.4));
    assert!(close(voice.pan, 1.0));
    assert_eq!(voice.position_mm, Some([2_000, 0, 0]));
    let mixed = audio.mixer().voice(id).unwrap();
    assert!(close(mixed.gain, 0.4));
    assert!(close(mixed.pan, 1.0));

    // Rotate the listener: +Z is now right, so +X becomes center pan.
    audio
        .update_listener(AudioListener::new([0, 0, 0], [0.0, 0.0, 1.0]).unwrap())
        .unwrap();
    let voice = audio.active_voice(id).unwrap();
    assert!(close(voice.gain, 0.4));
    assert!(close(voice.pan, 0.0));

    // Move the source onto the new right axis.
    audio.move_voice(id, [0, 0, 2_000]).unwrap();
    let voice = audio.active_voice(id).unwrap();
    assert!(close(voice.gain, 0.4));
    assert!(close(voice.pan, 1.0));
    assert_eq!(voice.position_mm, Some([0, 0, 2_000]));

    // Move the listener within min distance: full base gain.
    audio
        .update_listener(AudioListener::new([0, 0, 1_500], [0.0, 0.0, 1.0]).unwrap())
        .unwrap();
    let voice = audio.active_voice(id).unwrap();
    assert!(close(voice.gain, 0.8));
    assert!(close(voice.pan, 1.0));
    assert!(close(audio.mixer().voice(id).unwrap().gain, 0.8));

    // A non-spatial voice uses its configured pan until moved.
    audio
        .post_event(
            AudioEvent::new("beep")
                .unwrap()
                .with_gain(0.5)
                .with_pan(-0.5),
        )
        .unwrap();
    let report = audio.flush_events().unwrap();
    let second = report.triggered[0];
    let voice = audio.active_voice(second).unwrap();
    assert_eq!(voice.position_mm, None);
    assert!(close(voice.gain, 0.5));
    assert!(close(voice.pan, -0.5));
    audio.move_voice(second, [0, 0, 1_500]).unwrap();
    let voice = audio.active_voice(second).unwrap();
    assert_eq!(voice.position_mm, Some([0, 0, 1_500]));
    // Default params [0, 50_000]: distance 0 -> gain 0.5, pan 0.
    assert!(close(voice.gain, 0.5));
    assert!(close(voice.pan, 0.0));

    // Unknown voice and invalid listener fail explicitly.
    audio
        .post_event(AudioEvent::new("beep").unwrap().with_looping(true))
        .unwrap();
    let looping = audio.flush_events().unwrap().triggered[0];
    let mut other = SceneAudio::new(RATE, 2).unwrap();
    other.set_voice_limits(8, 8).unwrap();
    other.register_clip("x", clip(16)).unwrap();
    let mut foreign = None;
    for _ in 0..8 {
        other
            .post_event(AudioEvent::new("x").unwrap().with_looping(true))
            .unwrap();
        foreign = other.flush_events().unwrap().triggered.pop();
    }
    let foreign = foreign.expect("foreign id");
    assert_eq!(
        audio.move_voice(foreign, [0, 0, 0]),
        Err(SpatialError::UnknownVoice(foreign))
    );
    assert!(matches!(
        audio.update_listener(AudioListener {
            position_mm: [0, 0, 0],
            right: [0.0, 0.0, 0.0],
        }),
        Err(SpatialError::InvalidListener { .. })
    ));
    assert!(audio.active_voice(looping).is_some());
}

#[test]
fn voice_limits_steal_by_priority_then_oldest_and_drop_equal() {
    let mut audio = SceneAudio::new(RATE, 2).unwrap();
    audio.set_voice_limits(2, 1).unwrap();
    assert_eq!(audio.voice_limits(), (2, 1));
    audio.register_clip("a", clip(32)).unwrap();
    audio.register_clip("b", clip(32)).unwrap();
    audio.register_clip("c", clip(32)).unwrap();

    audio
        .post_event(
            AudioEvent::new("a")
                .unwrap()
                .with_priority(1)
                .with_looping(true),
        )
        .unwrap();
    let first = audio.flush_events().unwrap().triggered[0];
    audio
        .post_event(
            AudioEvent::new("b")
                .unwrap()
                .with_priority(5)
                .with_looping(true),
        )
        .unwrap();
    let second = audio.flush_events().unwrap().triggered[0];
    assert_eq!(audio.active_voice_count(), 2);

    // Per-event limit (1 active "a"): priority 2 beats the active "a" (1).
    audio
        .post_event(
            AudioEvent::new("a")
                .unwrap()
                .with_priority(2)
                .with_looping(true),
        )
        .unwrap();
    let report = audio.flush_events().unwrap();
    assert_eq!(report.stolen, vec![first]);
    assert_eq!(report.dropped_limit, 0);
    let third = report.triggered[0];
    assert!(audio.active_voice(first).is_none());
    assert_eq!(audio.active_voice_count(), 2);

    // Equal priority does not steal the same-event voice.
    audio
        .post_event(
            AudioEvent::new("a")
                .unwrap()
                .with_priority(2)
                .with_looping(true),
        )
        .unwrap();
    let report = audio.flush_events().unwrap();
    assert!(report.triggered.is_empty());
    assert!(report.stolen.is_empty());
    assert_eq!(report.dropped_limit, 1);

    // Global limit (2): priority 3 beats the worst active voice (a priority 2,
    // id third), not b (priority 5).
    audio
        .post_event(
            AudioEvent::new("c")
                .unwrap()
                .with_priority(3)
                .with_looping(true),
        )
        .unwrap();
    let report = audio.flush_events().unwrap();
    assert_eq!(report.stolen, vec![third]);
    let fourth = report.triggered[0];
    assert_eq!(audio.active_voice_count(), 2);
    assert!(audio.active_voice(second).is_some());
    assert!(audio.active_voice(fourth).is_some());

    // Priority 2 cannot displace b(5) or c(3).
    audio
        .post_event(
            AudioEvent::new("c")
                .unwrap()
                .with_priority(2)
                .with_looping(true),
        )
        .unwrap();
    let report = audio.flush_events().unwrap();
    assert_eq!(report.dropped_limit, 1);
    assert!(report.stolen.is_empty());

    // Higher priority displaces the new worst (c priority 3).
    audio
        .post_event(
            AudioEvent::new("a")
                .unwrap()
                .with_priority(9)
                .with_looping(true),
        )
        .unwrap();
    let report = audio.flush_events().unwrap();
    assert_eq!(report.stolen, vec![fourth]);
    assert_eq!(report.triggered.len(), 1);

    // Equal priority at the global limit drops rather than stealing.
    let limit = audio.voice_limits();
    audio.set_voice_limits(2, 2).unwrap();
    assert_eq!(audio.voice_limits(), (2, 2));
    assert_ne!(limit, (2, 2));
    audio
        .post_event(
            AudioEvent::new("c")
                .unwrap()
                .with_priority(5)
                .with_looping(true),
        )
        .unwrap();
    let report = audio.flush_events().unwrap();
    // b has priority 5 and is older than the last a(9) but the worst active is
    // b(5) (tie with c(5) is only compared when c is active); incoming 5 does
    // not strictly exceed it.
    assert_eq!(report.dropped_limit, 1);
    assert!(report.stolen.is_empty());

    // Invalid limits are rejected and keep old values.
    assert!(matches!(
        audio.set_voice_limits(0, 1),
        Err(SpatialError::InvalidLimits { .. })
    ));
    assert!(matches!(
        audio.set_voice_limits(1, 0),
        Err(SpatialError::InvalidLimits { .. })
    ));
    assert_eq!(audio.voice_limits(), (2, 2));
}

#[test]
fn tie_steals_lowest_id_and_missing_clip_does_not_consume_budget() {
    let mut audio = SceneAudio::new(RATE, 2).unwrap();
    audio.set_voice_limits(2, 2).unwrap();
    audio.register_clip("a", clip(32)).unwrap();
    audio.register_clip("b", clip(32)).unwrap();
    audio.register_clip("c", clip(32)).unwrap();

    audio
        .post_event(
            AudioEvent::new("a")
                .unwrap()
                .with_priority(1)
                .with_looping(true),
        )
        .unwrap();
    let a_id = audio.flush_events().unwrap().triggered[0];
    audio
        .post_event(
            AudioEvent::new("b")
                .unwrap()
                .with_priority(1)
                .with_looping(true),
        )
        .unwrap();
    let b_id = audio.flush_events().unwrap().triggered[0];

    // Incoming c(2) steals the oldest of the two priority-1 voices (a_id).
    audio
        .post_event(
            AudioEvent::new("c")
                .unwrap()
                .with_priority(2)
                .with_looping(true),
        )
        .unwrap();
    let report = audio.flush_events().unwrap();
    assert_eq!(report.stolen, vec![a_id]);
    assert_eq!(report.triggered.len(), 1);

    // A missing clip between valid events is dropped without stealing.
    audio
        .post_event(AudioEvent::new("ghost").unwrap().with_priority(9))
        .unwrap();
    audio
        .post_event(
            AudioEvent::new("c")
                .unwrap()
                .with_priority(9)
                .with_looping(true),
        )
        .unwrap();
    let report = audio.flush_events().unwrap();
    assert_eq!(report.dropped_missing_clip, 1);
    assert_eq!(report.stolen, vec![b_id]);
    assert_eq!(report.triggered.len(), 1);
    assert_eq!(audio.active_voice_count(), 2);
}

#[test]
fn finished_oneshot_is_pruned_and_spatial_output_is_panned() {
    let mut audio = SceneAudio::new(RATE, 2).unwrap();
    audio.set_voice_limits(1, 1).unwrap();
    let one_shot = Clip::new(RATE, 1, vec![0.5; 4]).unwrap();
    audio.register_clip("ping", one_shot).unwrap();
    let params = SpatialParams::new(1_000, 2_000).unwrap();

    audio
        .post_event(
            AudioEvent::at("ping", [1_000, 0, 0])
                .unwrap()
                .with_spatial(params),
        )
        .unwrap();
    let report = audio.flush_events().unwrap();
    let id = report.triggered[0];

    // 4 stereo frames consume the whole 4-frame one-shot clip.
    let mut out = vec![0.0f32; 8];
    let stats = audio.render(&mut out).unwrap();
    assert_eq!(stats.frames, 4);
    assert_eq!(stats.clipped_samples, 0);
    // Hard-right pan: right channel 0.5, left channel 0.0.
    assert_eq!(out, vec![0.0, 0.5, 0.0, 0.5, 0.0, 0.5, 0.0, 0.5]);
    assert!(audio.active_voice(id).is_none());
    assert_eq!(audio.active_voice_count(), 0);
    assert!(audio.prune_finished().is_empty());

    // The slot is free again without stealing.
    audio.register_clip("looping", clip(8)).unwrap();
    audio
        .post_event(AudioEvent::new("looping").unwrap().with_looping(true))
        .unwrap();
    let report = audio.flush_events().unwrap();
    assert_eq!(report.triggered.len(), 1);
    assert!(report.stolen.is_empty());
    assert_eq!(audio.active_voice_count(), 1);
}
