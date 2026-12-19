use trit_audio::{
    AudioError, Bus, Clip, Mixer, PlaybackState, RenderStats, VoiceConfig, MAX_SAMPLE_RATE,
};

const EPS: f32 = 1e-6;
const CENTER: f32 = std::f32::consts::FRAC_1_SQRT_2;

fn mono_clip(rate: u32, samples: &[f32]) -> Clip {
    Clip::new(rate, 1, samples.to_vec()).expect("valid mono test clip")
}

fn stereo_clip(rate: u32, samples: &[f32]) -> Clip {
    Clip::new(rate, 2, samples.to_vec()).expect("valid stereo test clip")
}

fn voice(gain: f32, pan: f32, looping: bool, bus: Bus) -> VoiceConfig {
    VoiceConfig {
        gain,
        pan,
        looping,
        bus,
    }
}

fn assert_close(actual: &[f32], expected: &[f32], tolerance: f32) {
    assert_eq!(
        actual.len(),
        expected.len(),
        "length mismatch: actual {actual:?}, expected {expected:?}"
    );
    for (index, (a, e)) in actual.iter().zip(expected).enumerate() {
        assert!(
            (a - e).abs() <= tolerance,
            "sample {index}: actual {a}, expected {e} (tolerance {tolerance})"
        );
    }
}

#[test]
fn silent_mixer_overwrites_the_whole_buffer() {
    let mut mixer = Mixer::new(8_000, 2).unwrap();
    let mut out = [9.0_f32; 6];
    let stats = mixer.render(&mut out).unwrap();
    assert_eq!(out, [0.0; 6]);
    assert_eq!(
        stats,
        RenderStats {
            frames: 3,
            clipped_samples: 0
        }
    );
    assert_eq!(mixer.voice_count(), 0);
    assert_eq!(mixer.total_rendered_frames(), 3);
    assert_eq!(mixer.total_clipped_samples(), 0);

    let mut empty: [f32; 0] = [];
    assert_eq!(
        mixer.render(&mut empty).unwrap(),
        RenderStats {
            frames: 0,
            clipped_samples: 0
        }
    );
    assert_eq!(mixer.total_rendered_frames(), 3);

    let mut mono = Mixer::new(1, 1).unwrap();
    let mut mono_out = [7.0_f32; 4];
    let stats = mono.render(&mut mono_out).unwrap();
    assert_eq!(mono_out, [0.0; 4]);
    assert_eq!(stats.frames, 4);
    assert_eq!(mono.total_rendered_frames(), 4);
}

#[test]
fn mono_clip_applies_voice_gain_and_ignores_pan() {
    let mut mixer = Mixer::new(1_000, 1).unwrap();
    let clip = mono_clip(1_000, &[0.25, -0.5, 0.125]);
    let id = mixer
        .add_voice(&clip, voice(0.5, 0.75, false, Bus::Sfx))
        .unwrap();
    assert_eq!(id.get(), 1);

    let info = mixer.voice(id).unwrap();
    assert_eq!(info.id, id);
    assert_eq!(info.state, PlaybackState::Playing);
    assert_eq!(info.position, 0.0);
    assert_eq!(info.gain, 0.5);
    assert_eq!(info.pan, 0.75);
    assert!(!info.looping);
    assert_eq!(info.bus, Bus::Sfx);

    let mut out = [9.0_f32; 3];
    let stats = mixer.render(&mut out).unwrap();
    assert_close(&out, &[0.125, -0.25, 0.0625], EPS);
    assert_eq!(
        stats,
        RenderStats {
            frames: 3,
            clipped_samples: 0
        }
    );
    assert_eq!(mixer.voice_count(), 0);
    assert!(mixer.voice(id).is_none());
    assert_eq!(mixer.total_rendered_frames(), 3);
}

#[test]
fn constant_power_pan_on_stereo_output() {
    let mut mixer = Mixer::new(10, 2).unwrap();
    let one = mono_clip(10, &[1.0]);
    let id = mixer
        .add_voice(&one, voice(0.5, 0.0, true, Bus::Sfx))
        .unwrap();

    let mut center = [0.0_f32; 2];
    mixer.render(&mut center).unwrap();
    assert_close(&center, &[0.5 * CENTER, 0.5 * CENTER], EPS);

    mixer.set_voice_pan(id, -1.0).unwrap();
    let mut left = [0.0_f32; 2];
    mixer.render(&mut left).unwrap();
    assert_eq!(left, [0.5, 0.0]);

    mixer.set_voice_pan(id, 1.0).unwrap();
    let mut right = [0.0_f32; 2];
    mixer.render(&mut right).unwrap();
    assert_eq!(right, [0.0, 0.5]);

    mixer.set_voice_pan(id, -0.5).unwrap();
    let mut half_left = [0.0_f32; 2];
    mixer.render(&mut half_left).unwrap();
    // cos(pi/8) = 0.9238795, sin(pi/8) = 0.38268343, scaled by gain 0.5.
    assert_close(&half_left, &[0.461_939_75, 0.191_341_71], EPS);

    mixer.set_voice_gain(id, 1.0).unwrap();
    mixer.set_voice_pan(id, 0.0).unwrap();
    let mut louder = [0.0_f32; 2];
    mixer.render(&mut louder).unwrap();
    assert_close(&louder, &[CENTER, CENTER], EPS);
    assert_eq!(mixer.voice_count(), 1);
}

#[test]
fn stereo_clip_preserves_channels_and_balances_with_constant_power() {
    let mut mixer = Mixer::new(1, 2).unwrap();
    let clip = stereo_clip(1, &[0.8, -0.4]);
    let id = mixer
        .add_voice(&clip, voice(1.0, 0.0, true, Bus::Sfx))
        .unwrap();

    let mut center = [0.0_f32; 2];
    mixer.render(&mut center).unwrap();
    assert_close(&center, &[0.8 * CENTER, -0.4 * CENTER], EPS);

    mixer.set_voice_pan(id, -1.0).unwrap();
    let mut left = [0.0_f32; 2];
    mixer.render(&mut left).unwrap();
    assert_eq!(left, [0.8, 0.0]);

    mixer.set_voice_pan(id, 1.0).unwrap();
    let mut right = [0.0_f32; 2];
    mixer.render(&mut right).unwrap();
    assert_eq!(right, [0.0, -0.4]);
}

#[test]
fn channel_mapping_between_mono_and_stereo() {
    // Stereo source on a mono mixer: (L + R) * 0.5, pan ignored.
    let mut mono_mixer = Mixer::new(1, 1).unwrap();
    let stereo = stereo_clip(1, &[0.8, -0.2, -0.5, 0.1]);
    mono_mixer
        .add_voice(&stereo, voice(1.0, 0.7, false, Bus::Sfx))
        .unwrap();
    let mut mono_out = [0.0_f32; 2];
    mono_mixer.render(&mut mono_out).unwrap();
    assert_close(&mono_out, &[0.3, -0.2], EPS);
    assert_eq!(mono_mixer.voice_count(), 0);

    // Mono source on a stereo mixer: duplicated through the pan law.
    let mut stereo_mixer = Mixer::new(1, 2).unwrap();
    let mono = mono_clip(1, &[0.4, -0.4]);
    stereo_mixer
        .add_voice(&mono, VoiceConfig::default())
        .unwrap();
    let mut stereo_out = [0.0_f32; 4];
    stereo_mixer.render(&mut stereo_out).unwrap();
    assert_close(
        &stereo_out,
        &[0.4 * CENTER, 0.4 * CENTER, -0.4 * CENTER, -0.4 * CENTER],
        EPS,
    );
    assert_eq!(stereo_mixer.voice_count(), 0);
}

#[test]
fn pause_freezes_playback_until_resume() {
    let mut mixer = Mixer::new(1, 1).unwrap();
    let clip = mono_clip(1, &[0.1, 0.2, 0.3, 0.4]);
    let id = mixer.add_voice(&clip, VoiceConfig::default()).unwrap();

    let mut out = [0.0_f32; 2];
    mixer.render(&mut out).unwrap();
    assert_close(&out, &[0.1, 0.2], EPS);
    assert_eq!(mixer.voice(id).unwrap().position, 2.0);

    mixer.pause_voice(id).unwrap();
    mixer.pause_voice(id).unwrap(); // idempotent
    assert_eq!(mixer.voice(id).unwrap().state, PlaybackState::Paused);

    let mut paused = [9.0_f32; 3];
    let stats = mixer.render(&mut paused).unwrap();
    assert_eq!(paused, [0.0; 3]);
    assert_eq!(
        stats,
        RenderStats {
            frames: 3,
            clipped_samples: 0
        }
    );
    assert_eq!(mixer.voice(id).unwrap().position, 2.0);
    assert_eq!(mixer.voice_count(), 1);

    mixer.resume_voice(id).unwrap();
    mixer.resume_voice(id).unwrap(); // idempotent
    let mut resumed = [0.0_f32; 3];
    mixer.render(&mut resumed).unwrap();
    assert_close(&resumed, &[0.3, 0.4, 0.0], EPS);
    assert_eq!(mixer.voice_count(), 0);
    assert!(mixer.voice(id).is_none());
    assert_eq!(mixer.total_rendered_frames(), 8);
}

#[test]
fn stop_removes_voice_immediately_and_rejects_stale_id() {
    let mut mixer = Mixer::new(1, 1).unwrap();
    let clip = mono_clip(1, &[0.25, 0.5, 0.75]);
    let id = mixer.add_voice(&clip, VoiceConfig::default()).unwrap();

    let mut first = [0.0_f32; 1];
    mixer.render(&mut first).unwrap();
    assert_close(&first, &[0.25], EPS);

    mixer.stop_voice(id).unwrap();
    assert_eq!(mixer.voice_count(), 0);
    assert!(mixer.voice(id).is_none());

    let mut silence = [9.0_f32; 2];
    mixer.render(&mut silence).unwrap();
    assert_eq!(silence, [0.0, 0.0]);

    assert_eq!(mixer.stop_voice(id), Err(AudioError::UnknownVoice(id)));
    assert_eq!(mixer.pause_voice(id), Err(AudioError::UnknownVoice(id)));
    assert_eq!(mixer.resume_voice(id), Err(AudioError::UnknownVoice(id)));
    assert_eq!(mixer.seek_voice(id, 0), Err(AudioError::UnknownVoice(id)));
    assert_eq!(
        mixer.set_voice_gain(id, 0.5),
        Err(AudioError::UnknownVoice(id))
    );
    assert_eq!(
        mixer.set_voice_pan(id, 0.0),
        Err(AudioError::UnknownVoice(id))
    );
    assert_eq!(
        mixer.set_voice_bus(id, Bus::Music),
        Err(AudioError::UnknownVoice(id))
    );
    assert_eq!(
        mixer.set_voice_looping(id, true),
        Err(AudioError::UnknownVoice(id))
    );
}

#[test]
fn seek_is_exact_and_validates_range() {
    let mut mixer = Mixer::new(1, 1).unwrap();
    let clip = mono_clip(1, &[0.1, 0.2, 0.3, 0.4]);
    let id = mixer.add_voice(&clip, VoiceConfig::default()).unwrap();

    assert_eq!(
        mixer.seek_voice(id, 4),
        Err(AudioError::SeekOutOfRange {
            position: 4,
            frames: 4
        })
    );
    assert_eq!(
        mixer.seek_voice(id, u64::MAX),
        Err(AudioError::SeekOutOfRange {
            position: u64::MAX,
            frames: 4
        })
    );
    assert_eq!(mixer.voice(id).unwrap().position, 0.0);

    mixer.seek_voice(id, 2).unwrap();
    assert_eq!(mixer.voice(id).unwrap().position, 2.0);
    let mut out = [0.0_f32; 2];
    mixer.render(&mut out).unwrap();
    assert_close(&out, &[0.3, 0.4], EPS);
    assert_eq!(mixer.voice_count(), 0);

    // Seeking while paused stores the target without advancing time.
    let id2 = mixer.add_voice(&clip, VoiceConfig::default()).unwrap();
    mixer.pause_voice(id2).unwrap();
    mixer.seek_voice(id2, 1).unwrap();
    let mut paused = [0.0_f32; 2];
    mixer.render(&mut paused).unwrap();
    assert_eq!(paused, [0.0, 0.0]);
    assert_eq!(mixer.voice(id2).unwrap().state, PlaybackState::Paused);
    assert_eq!(mixer.voice(id2).unwrap().position, 1.0);

    mixer.resume_voice(id2).unwrap();
    let mut resumed = [0.0_f32; 2];
    mixer.render(&mut resumed).unwrap();
    assert_close(&resumed, &[0.2, 0.3], EPS);
    assert_eq!(mixer.voice(id2).unwrap().position, 3.0);

    // Seeking to the last frame plays it once and then completes.
    mixer.seek_voice(id2, 3).unwrap();
    let mut last = [0.0_f32; 2];
    mixer.render(&mut last).unwrap();
    assert_close(&last, &[0.4, 0.0], EPS);
    assert_eq!(mixer.voice_count(), 0);
    assert_eq!(mixer.seek_voice(id2, 0), Err(AudioError::UnknownVoice(id2)));
}

#[test]
fn looping_wraps_seamlessly_across_blocks() {
    // 3 source frames at 2 Hz rendered at 4 Hz: 6 output frames per loop.
    let clip = mono_clip(2, &[0.0, 0.5, 1.0]);
    let mut mixer = Mixer::new(4, 1).unwrap();
    let id = mixer
        .add_voice(&clip, voice(1.0, 0.0, true, Bus::Sfx))
        .unwrap();

    let mut first = [0.0_f32; 4];
    mixer.render(&mut first).unwrap();
    assert_close(&first, &[0.0, 0.25, 0.5, 0.75], EPS);
    assert_eq!(mixer.voice(id).unwrap().position, 2.0);

    let mut second = [0.0_f32; 8];
    mixer.render(&mut second).unwrap();
    // The second output frame interpolates from the last source frame (1.0)
    // to the first (0.0), so the wrap has no gap or duplicated boundary frame.
    assert_close(&second, &[1.0, 0.5, 0.0, 0.25, 0.5, 0.75, 1.0, 0.5], EPS);
    assert_eq!(mixer.voice_count(), 1);
    assert_eq!(mixer.voice(id).unwrap().position, 0.0);

    // The same 12 frames rendered in one call must match the block split.
    let mut reference_mixer = Mixer::new(4, 1).unwrap();
    reference_mixer
        .add_voice(&clip, voice(1.0, 0.0, true, Bus::Sfx))
        .unwrap();
    let mut reference = [0.0_f32; 12];
    reference_mixer.render(&mut reference).unwrap();
    let mut combined = Vec::new();
    combined.extend_from_slice(&first);
    combined.extend_from_slice(&second);
    assert_eq!(combined, reference);
    assert_eq!(reference_mixer.voice_count(), 1);
}

#[test]
fn single_frame_loop_repeats_without_gaps() {
    let clip = mono_clip(3, &[0.4]);
    let mut mixer = Mixer::new(4, 1).unwrap();
    let id = mixer
        .add_voice(&clip, voice(1.0, 0.0, true, Bus::Sfx))
        .unwrap();

    let mut first = [0.0_f32; 2];
    mixer.render(&mut first).unwrap();
    assert_close(&first, &[0.4, 0.4], EPS);
    assert_eq!(mixer.voice(id).unwrap().position, 0.5);

    let mut second = [0.0_f32; 3];
    mixer.render(&mut second).unwrap();
    assert_close(&second, &[0.4, 0.4, 0.4], EPS);
    assert_eq!(mixer.voice(id).unwrap().position, 0.75);
    assert_eq!(mixer.voice_count(), 1);
}

#[test]
fn resampling_upsamples_and_holds_last_frame_at_the_end() {
    // 2 source frames at 1 Hz become 8 output frames at 4 Hz (step 0.25).
    let clip = mono_clip(1, &[0.25, 0.75]);
    let mut mixer = Mixer::new(4, 1).unwrap();
    let id = mixer.add_voice(&clip, VoiceConfig::default()).unwrap();

    let mut first = [0.0_f32; 3];
    mixer.render(&mut first).unwrap();
    assert_close(&first, &[0.25, 0.375, 0.5], EPS);
    assert_eq!(mixer.voice_count(), 1);
    assert_eq!(mixer.voice(id).unwrap().position, 0.75);

    let mut second = [0.0_f32; 5];
    let stats = mixer.render(&mut second).unwrap();
    // Phases 1.0, 1.25, 1.5, 1.75: the last source frame is held, never read past.
    assert_close(&second, &[0.625, 0.75, 0.75, 0.75, 0.75], EPS);
    assert_eq!(stats.frames, 5);
    assert_eq!(stats.clipped_samples, 0);
    assert_eq!(mixer.voice_count(), 0);
    assert!(mixer.voice(id).is_none());

    let mut after = [1.0_f32; 2];
    mixer.render(&mut after).unwrap();
    assert_eq!(after, [0.0, 0.0]);
}

#[test]
fn resampling_downsamples_with_exact_phase_across_blocks() {
    // 4 source frames at 4 Hz rendered one frame at a time at 3 Hz (step 4/3).
    let clip = mono_clip(4, &[0.0, 0.3, 0.6, 0.9]);
    let mut mixer = Mixer::new(3, 1).unwrap();
    let id = mixer.add_voice(&clip, VoiceConfig::default()).unwrap();

    let mut observed = Vec::new();
    for _ in 0..4 {
        let mut frame = [9.0_f32; 1];
        mixer.render(&mut frame).unwrap();
        observed.push(frame[0]);
    }
    assert_close(&observed, &[0.0, 0.4, 0.8, 0.0], EPS);
    assert!(mixer.voice(id).is_none());
    assert_eq!(mixer.voice_count(), 0);

    // Integer decimation: 5 source frames at 4 Hz rendered at 2 Hz (step 2).
    let ramp = mono_clip(4, &[0.0, 0.25, 0.5, 0.75, 1.0]);
    let mut decimator = Mixer::new(2, 1).unwrap();
    let id = decimator.add_voice(&ramp, VoiceConfig::default()).unwrap();
    let mut observed = Vec::new();
    for _ in 0..4 {
        let mut frame = [9.0_f32; 1];
        let stats = decimator.render(&mut frame).unwrap();
        assert_eq!(stats.clipped_samples, 0);
        observed.push(frame[0]);
    }
    assert_close(&observed, &[0.0, 0.5, 1.0, 0.0], EPS);
    assert!(decimator.voice(id).is_none());
    assert_eq!(decimator.voice_count(), 0);
}

#[test]
fn finished_voice_is_removed_and_ids_are_never_reused() {
    let mut mixer = Mixer::new(1, 1).unwrap();
    let short = mono_clip(1, &[0.1, 0.2]);
    let long = mono_clip(1, &[0.5, 0.5, 0.5, 0.5]);

    let a = mixer.add_voice(&short, VoiceConfig::default()).unwrap();
    let b = mixer.add_voice(&long, VoiceConfig::default()).unwrap();
    assert_eq!((a.get(), b.get()), (1, 2));

    let mut out = [0.0_f32; 2];
    mixer.render(&mut out).unwrap();
    assert_close(&out, &[0.6, 0.7], EPS);
    assert!(mixer.voice(a).is_none());
    assert_eq!(mixer.voice_count(), 1);
    assert_eq!(mixer.voice(b).unwrap().position, 2.0);
    assert_eq!(
        mixer.voices().map(|info| info.id).collect::<Vec<_>>(),
        vec![b]
    );

    let c = mixer.add_voice(&short, VoiceConfig::default()).unwrap();
    assert_eq!(c.get(), 3);
    assert!(c > b && b > a);
    assert_eq!(
        mixer.voices().map(|info| info.id.get()).collect::<Vec<_>>(),
        vec![2, 3]
    );

    let mut second = [0.0_f32; 2];
    mixer.render(&mut second).unwrap();
    assert_close(&second, &[0.6, 0.7], EPS);
    assert!(mixer.voice(b).is_none());
    assert!(mixer.voice(c).is_none());
    assert_eq!(mixer.voice_count(), 0);

    let d = mixer.add_voice(&short, VoiceConfig::default()).unwrap();
    assert_eq!(d.get(), 4);
    assert!(d > c);
    assert_eq!(mixer.total_rendered_frames(), 4);
}

#[test]
fn clips_are_shared_between_voices() {
    let mut mixer = Mixer::new(1, 1).unwrap();
    let clip = mono_clip(1, &[0.1, 0.2, 0.3]);
    let shared = clip.clone();
    assert_eq!(clip.samples().as_ptr(), shared.samples().as_ptr());

    let a = mixer.add_voice(&clip, VoiceConfig::default()).unwrap();
    let b = mixer.add_voice(&shared, VoiceConfig::default()).unwrap();
    mixer.pause_voice(b).unwrap();

    // Voices keep the shared storage alive after external handles are dropped.
    drop(clip);
    drop(shared);

    let mut out = [0.0_f32; 3];
    mixer.render(&mut out).unwrap();
    assert_close(&out, &[0.1, 0.2, 0.3], EPS); // paused b contributes nothing
    assert!(mixer.voice(a).is_none());
    assert_eq!(mixer.voice(b).unwrap().state, PlaybackState::Paused);
    assert_eq!(mixer.voice(b).unwrap().position, 0.0);
    assert_eq!(mixer.voice_count(), 1);

    mixer.resume_voice(b).unwrap();
    let mut resumed = [0.0_f32; 2];
    mixer.render(&mut resumed).unwrap();
    assert_close(&resumed, &[0.1, 0.2], EPS);
    assert_eq!(mixer.voice(b).unwrap().position, 2.0);

    let mut last = [0.0_f32; 2];
    mixer.render(&mut last).unwrap();
    assert_close(&last, &[0.3, 0.0], EPS);
    assert_eq!(mixer.voice_count(), 0);
}

#[test]
fn bus_and_master_gains_scale_buses_and_clip_counts_accumulate() {
    let mut mixer = Mixer::new(1, 1).unwrap();
    let sfx_clip = mono_clip(1, &[0.8, 0.8, 0.8]);
    let music_clip = mono_clip(1, &[0.4, 0.4, 0.4]);
    let sfx = mixer
        .add_voice(&sfx_clip, voice(1.0, 0.0, false, Bus::Sfx))
        .unwrap();
    let music = mixer
        .add_voice(&music_clip, voice(1.0, 0.0, false, Bus::Music))
        .unwrap();
    assert_eq!(mixer.master_gain(), 1.0);
    assert_eq!(mixer.bus_gain(Bus::Sfx), 1.0);
    assert_eq!(mixer.bus_gain(Bus::Music), 1.0);

    let mut first = [0.0_f32; 1];
    let stats = mixer.render(&mut first).unwrap();
    assert_eq!(first, [1.0]); // 0.8 + 0.4 = 1.2, hard-clipped
    assert_eq!(
        stats,
        RenderStats {
            frames: 1,
            clipped_samples: 1
        }
    );
    assert_eq!(mixer.total_clipped_samples(), 1);

    mixer.set_bus_gain(Bus::Sfx, 0.5).unwrap();
    mixer.set_bus_gain(Bus::Music, 0.25).unwrap();
    mixer.set_master_gain(0.5).unwrap();
    let mut second = [0.0_f32; 2];
    let stats = mixer.render(&mut second).unwrap();
    let expected = 0.8 * 0.5 * 0.5 + 0.4 * 0.25 * 0.5; // 0.25
    assert_close(&second, &[expected, expected], EPS);
    assert_eq!(
        stats,
        RenderStats {
            frames: 2,
            clipped_samples: 0
        }
    );
    assert_eq!(mixer.total_clipped_samples(), 1);
    assert_eq!(mixer.voice_count(), 0);
    assert!(mixer.voice(sfx).is_none());
    assert!(mixer.voice(music).is_none());

    // Changing the Music bus must not affect a SFX-only voice; master affects all.
    let sfx_only = mono_clip(1, &[0.8, 0.8]);
    let sfx_id = mixer
        .add_voice(&sfx_only, voice(1.0, 0.0, false, Bus::Sfx))
        .unwrap();
    let mut sfx_frame = [0.0_f32; 1];
    mixer.render(&mut sfx_frame).unwrap();
    assert_close(&sfx_frame, &[0.2], EPS); // 0.8 * 0.5 * 0.5

    mixer.set_bus_gain(Bus::Music, 0.0).unwrap();
    mixer.set_bus_gain(Bus::Sfx, 0.5).unwrap();
    let mut sfx_frame = [0.0_f32; 1];
    mixer.render(&mut sfx_frame).unwrap();
    assert_close(&sfx_frame, &[0.2], EPS);
    assert_eq!(mixer.voice_count(), 0);
    assert!(mixer.voice(sfx_id).is_none());

    mixer.set_master_gain(0.25).unwrap();
    let tail = mono_clip(1, &[0.8, 0.8]);
    let tail_id = mixer
        .add_voice(&tail, voice(1.0, 0.0, false, Bus::Sfx))
        .unwrap();
    let mut tail_out = [0.0_f32; 2];
    mixer.render(&mut tail_out).unwrap();
    assert_close(&tail_out, &[0.1, 0.1], EPS); // 0.8 * 0.5 * 0.25
    assert!(mixer.voice(tail_id).is_none());
    assert_eq!(mixer.total_rendered_frames(), 7);
    assert_eq!(mixer.total_clipped_samples(), 1);
}

#[test]
fn hard_clipping_is_counted_per_output_sample_not_limited() {
    let mut mixer = Mixer::new(1, 2).unwrap();
    let hot = mono_clip(1, &[0.75]);
    let id_a = mixer
        .add_voice(&hot, voice(1.0, 0.0, true, Bus::Sfx))
        .unwrap();
    let id_b = mixer
        .add_voice(&hot, voice(1.0, 0.0, true, Bus::Sfx))
        .unwrap();

    // Two center-panned voices: 0.75 * 0.7071 * 2 = 1.06066 per channel.
    let mut out = [0.0_f32; 4];
    let stats = mixer.render(&mut out).unwrap();
    assert_eq!(out, [1.0, 1.0, 1.0, 1.0]);
    assert_eq!(
        stats,
        RenderStats {
            frames: 2,
            clipped_samples: 4
        }
    );
    assert_eq!(mixer.total_clipped_samples(), 4);
    assert!(out.iter().all(|sample| (-1.0..=1.0).contains(sample)));

    // With -6 dB master the same voices no longer clip.
    mixer.set_master_gain(0.5).unwrap();
    let mut unclipped = [0.0_f32; 2];
    let stats = mixer.render(&mut unclipped).unwrap();
    let expected = 2.0 * 0.75 * 0.5 * CENTER;
    assert_close(&unclipped, &[expected, expected], EPS);
    assert_eq!(
        stats,
        RenderStats {
            frames: 1,
            clipped_samples: 0
        }
    );
    assert_eq!(mixer.total_clipped_samples(), 4);

    // Negative overflow clamps to -1.0 and is counted as well.
    mixer.stop_voice(id_a).unwrap();
    mixer.stop_voice(id_b).unwrap();
    mixer.set_master_gain(1.0).unwrap();
    let negative = mono_clip(1, &[-0.75]);
    mixer
        .add_voice(&negative, voice(1.0, 0.0, true, Bus::Sfx))
        .unwrap();
    mixer
        .add_voice(&negative, voice(1.0, 0.0, true, Bus::Sfx))
        .unwrap();
    let mut negative_out = [0.0_f32; 2];
    let stats = mixer.render(&mut negative_out).unwrap();
    assert_eq!(negative_out, [-1.0, -1.0]);
    assert_eq!(stats.clipped_samples, 2);
    assert_eq!(mixer.total_clipped_samples(), 6);

    // Exact +/-1.0 sums are in range and do not count as clipped.
    let mut boundary = Mixer::new(1, 1).unwrap();
    let half = mono_clip(1, &[0.5]);
    boundary.add_voice(&half, VoiceConfig::default()).unwrap();
    boundary.add_voice(&half, VoiceConfig::default()).unwrap();
    let mut positive = [0.0_f32; 1];
    let stats = boundary.render(&mut positive).unwrap();
    assert_eq!(positive, [1.0]);
    assert_eq!(stats.clipped_samples, 0);
    assert_eq!(boundary.total_clipped_samples(), 0);

    let mut boundary_negative = Mixer::new(1, 1).unwrap();
    let negative_half = mono_clip(1, &[-0.5]);
    boundary_negative
        .add_voice(&negative_half, VoiceConfig::default())
        .unwrap();
    boundary_negative
        .add_voice(&negative_half, VoiceConfig::default())
        .unwrap();
    let mut negative_edge = [0.0_f32; 1];
    let stats = boundary_negative.render(&mut negative_edge).unwrap();
    assert_eq!(negative_edge, [-1.0]);
    assert_eq!(stats.clipped_samples, 0);
    assert_eq!(boundary_negative.total_clipped_samples(), 0);
}

#[test]
fn non_finite_accumulation_is_clamped_and_counted() {
    // Finite inputs can still overflow to infinity when multiplied; the sum is
    // hard-clipped and counted like any other out-of-range sample.
    let mut mixer = Mixer::new(1, 1).unwrap();
    let positive = mono_clip(1, &[f32::MAX]);
    mixer
        .add_voice(&positive, voice(f32::MAX, 0.0, true, Bus::Sfx))
        .unwrap();
    let mut out = [0.0_f32; 1];
    let stats = mixer.render(&mut out).unwrap();
    assert_eq!(out, [1.0]);
    assert_eq!(stats.clipped_samples, 1);
    assert_eq!(mixer.total_clipped_samples(), 1);

    // +inf and -inf cancelling to NaN still yields a finite sample and a count.
    let negative = mono_clip(1, &[-f32::MAX]);
    let mut cancel = Mixer::new(1, 1).unwrap();
    cancel
        .add_voice(&positive, voice(f32::MAX, 0.0, true, Bus::Sfx))
        .unwrap();
    cancel
        .add_voice(&negative, voice(f32::MAX, 0.0, true, Bus::Sfx))
        .unwrap();
    let mut out = [1.0_f32; 1];
    let stats = cancel.render(&mut out).unwrap();
    assert_eq!(out, [0.0]);
    assert!(out[0].is_finite());
    assert_eq!(stats.clipped_samples, 1);
    assert_eq!(cancel.total_clipped_samples(), 1);
}

#[test]
fn render_rejects_unaligned_buffer_and_keeps_state() {
    let mut mixer = Mixer::new(1, 2).unwrap();
    let clip = mono_clip(1, &[0.25, 0.5]);
    let id = mixer.add_voice(&clip, VoiceConfig::default()).unwrap();

    let mut unaligned = [7.0_f32, 8.0, 9.0];
    assert_eq!(
        mixer.render(&mut unaligned),
        Err(AudioError::UnalignedOutput {
            len: 3,
            channels: 2
        })
    );
    assert_eq!(unaligned, [7.0, 8.0, 9.0]);
    assert_eq!(mixer.voice(id).unwrap().position, 0.0);
    assert_eq!(mixer.total_rendered_frames(), 0);

    let mut empty: [f32; 0] = [];
    assert_eq!(
        mixer.render(&mut empty).unwrap(),
        RenderStats {
            frames: 0,
            clipped_samples: 0
        }
    );
    assert_eq!(mixer.voice(id).unwrap().position, 0.0);

    let mut aligned = [9.0_f32; 4];
    let stats = mixer.render(&mut aligned).unwrap();
    assert_eq!(stats.frames, 2);
    assert_eq!(stats.clipped_samples, 0);
    assert_close(
        &aligned,
        &[0.25 * CENTER, 0.25 * CENTER, 0.5 * CENTER, 0.5 * CENTER],
        EPS,
    );
    assert_eq!(mixer.voice_count(), 0);
}

#[test]
fn constructor_and_parameter_errors_are_explicit() {
    assert_eq!(
        Mixer::new(0, 2).unwrap_err(),
        AudioError::InvalidSampleRate { sample_rate: 0 }
    );
    assert_eq!(
        Mixer::new(MAX_SAMPLE_RATE + 1, 2).unwrap_err(),
        AudioError::InvalidSampleRate {
            sample_rate: MAX_SAMPLE_RATE + 1
        }
    );
    assert_eq!(
        Mixer::new(48_000, 0).unwrap_err(),
        AudioError::UnsupportedChannels { channels: 0 }
    );
    assert_eq!(
        Mixer::new(48_000, 3).unwrap_err(),
        AudioError::UnsupportedChannels { channels: 3 }
    );
    assert!(Mixer::new(1, 1).is_ok());
    assert!(Mixer::new(MAX_SAMPLE_RATE, 2).is_ok());

    assert_eq!(
        VoiceConfig::default(),
        VoiceConfig {
            gain: 1.0,
            pan: 0.0,
            looping: false,
            bus: Bus::Sfx
        }
    );

    let clip = mono_clip(1, &[0.5, 0.5]);
    let mut mixer = Mixer::new(1, 2).unwrap();
    for gain in [-1.0, f32::INFINITY, f32::NEG_INFINITY] {
        assert_eq!(
            mixer
                .add_voice(&clip, voice(gain, 0.0, false, Bus::Sfx))
                .unwrap_err(),
            AudioError::InvalidGain { gain }
        );
    }
    assert!(matches!(
        mixer.add_voice(&clip, voice(f32::NAN, 0.0, false, Bus::Sfx)),
        Err(AudioError::InvalidGain { gain }) if gain.is_nan()
    ));
    for pan in [-1.01, 1.01, f32::INFINITY, f32::NEG_INFINITY] {
        assert_eq!(
            mixer
                .add_voice(&clip, voice(1.0, pan, false, Bus::Sfx))
                .unwrap_err(),
            AudioError::InvalidPan { pan }
        );
    }
    assert!(matches!(
        mixer.add_voice(&clip, voice(1.0, f32::NAN, false, Bus::Sfx)),
        Err(AudioError::InvalidPan { pan }) if pan.is_nan()
    ));
    assert_eq!(mixer.voice_count(), 0);

    // Failed adds did not consume an id, and defaults are sane.
    let id = mixer.add_voice(&clip, VoiceConfig::default()).unwrap();
    assert_eq!(id.get(), 1);
    let info = mixer.voice(id).unwrap();
    assert_eq!(info.gain, 1.0);
    assert_eq!(info.pan, 0.0);
    assert!(!info.looping);
    assert_eq!(info.bus, Bus::Sfx);

    assert_eq!(
        mixer.set_voice_gain(id, -0.1).unwrap_err(),
        AudioError::InvalidGain { gain: -0.1 }
    );
    assert!(matches!(
        mixer.set_voice_gain(id, f32::NAN),
        Err(AudioError::InvalidGain { gain }) if gain.is_nan()
    ));
    assert_eq!(mixer.voice(id).unwrap().gain, 1.0);

    assert_eq!(
        mixer.set_voice_pan(id, 1.5).unwrap_err(),
        AudioError::InvalidPan { pan: 1.5 }
    );
    assert!(matches!(
        mixer.set_voice_pan(id, f32::NAN),
        Err(AudioError::InvalidPan { pan }) if pan.is_nan()
    ));
    assert_eq!(mixer.voice(id).unwrap().pan, 0.0);

    for gain in [-1.0, f32::INFINITY] {
        assert_eq!(
            mixer.set_master_gain(gain).unwrap_err(),
            AudioError::InvalidGain { gain }
        );
        assert_eq!(
            mixer.set_bus_gain(Bus::Music, gain).unwrap_err(),
            AudioError::InvalidGain { gain }
        );
    }
    assert!(matches!(
        mixer.set_master_gain(f32::NAN),
        Err(AudioError::InvalidGain { gain }) if gain.is_nan()
    ));
    assert!(matches!(
        mixer.set_bus_gain(Bus::Sfx, f32::NAN),
        Err(AudioError::InvalidGain { gain }) if gain.is_nan()
    ));
    assert_eq!(mixer.master_gain(), 1.0);
    assert_eq!(mixer.bus_gain(Bus::Sfx), 1.0);
    assert_eq!(mixer.bus_gain(Bus::Music), 1.0);

    // Zero gain is valid; valid setter paths update the stored voice state.
    mixer.set_master_gain(0.0).unwrap();
    assert_eq!(mixer.master_gain(), 0.0);
    mixer.set_master_gain(1.0).unwrap();
    mixer.set_bus_gain(Bus::Sfx, 0.25).unwrap();
    assert_eq!(mixer.bus_gain(Bus::Sfx), 0.25);
    mixer.set_voice_gain(id, 0.5).unwrap();
    mixer.set_voice_pan(id, -1.0).unwrap();
    mixer.set_voice_pan(id, 1.0).unwrap();
    mixer.set_voice_bus(id, Bus::Music).unwrap();
    mixer.set_voice_looping(id, true).unwrap();
    let info = mixer.voice(id).unwrap();
    assert_eq!(info.gain, 0.5);
    assert_eq!(info.pan, 1.0);
    assert_eq!(info.bus, Bus::Music);
    assert!(info.looping);
}
