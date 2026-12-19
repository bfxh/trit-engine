//! Deterministic voice table, buses and PCM renderer.

use std::f32::consts::FRAC_PI_4;
use std::fmt;

use crate::clip::Clip;
use crate::error::{check_channels, check_gain, check_pan, check_sample_rate, AudioError};

/// Identifier of a voice inside a [`Mixer`].
///
/// Ids start at 1 and strictly increase. An id is never reused, even after its
/// voice is stopped or finishes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct VoiceId(u64);

impl VoiceId {
    /// Returns the numeric id.
    pub fn get(self) -> u64 {
        self.0
    }
}

impl fmt::Display for VoiceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Mix bus a voice is routed to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Bus {
    /// Sound-effects bus (the default).
    #[default]
    Sfx,
    /// Music bus.
    Music,
}

/// Creation parameters for a voice.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VoiceConfig {
    /// Linear voice gain; finite and non-negative. Defaults to `1.0`.
    pub gain: f32,
    /// Stereo pan in `[-1.0, 1.0]`: `-1` is hard left, `0` center, `+1` hard
    /// right. Ignored by mono mixers. Defaults to `0.0`.
    pub pan: f32,
    /// Whether playback wraps from the last frame back to frame 0.
    pub looping: bool,
    /// Bus this voice is routed to. Defaults to [`Bus::Sfx`].
    pub bus: Bus,
}

impl Default for VoiceConfig {
    fn default() -> Self {
        Self {
            gain: 1.0,
            pan: 0.0,
            looping: false,
            bus: Bus::Sfx,
        }
    }
}

/// Playback state of a live voice.
///
/// A stopped or finished voice is removed from the mixer and has no state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaybackState {
    /// The voice contributes audio and advances every rendered frame.
    Playing,
    /// The voice contributes silence and does not advance.
    Paused,
}

/// Read-only snapshot of a live voice.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VoiceInfo {
    /// The voice's identifier.
    pub id: VoiceId,
    /// Current linear gain.
    pub gain: f32,
    /// Current pan in `[-1.0, 1.0]`.
    pub pan: f32,
    /// Whether the voice loops.
    pub looping: bool,
    /// Bus the voice is routed to.
    pub bus: Bus,
    /// Whether the voice is playing or paused.
    pub state: PlaybackState,
    /// Phase of the next source sample, in source frames (`phase / mixer sample rate`).
    pub position: f64,
}

/// Statistics for a single [`Mixer::render`] call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RenderStats {
    /// Number of output frames written (`out.len() / mixer.channels()`).
    pub frames: usize,
    /// Number of output samples clamped to `[-1.0, 1.0]` during this call.
    pub clipped_samples: u64,
}

/// Deterministic PCM mixer with a voice table, two buses and a master gain.
///
/// The mixer performs no I/O and owns no thread or clock. The caller decides
/// block sizes; `render` advances active voices by exactly the number of frames
/// it writes. See the [crate-level contract](crate#mixing-contract) for the pan,
/// channel-mapping and resampling formulas.
#[derive(Debug)]
pub struct Mixer {
    sample_rate: u32,
    channels: u16,
    master_gain: f32,
    bus_gains: [f32; 2],
    voices: Vec<Voice>,
    next_voice_id: u64,
    rendered_frames: u64,
    clipped_samples: u64,
}

impl Mixer {
    /// Creates an empty mixer at `sample_rate` Hz with 1 (mono) or 2 (stereo) channels.
    ///
    /// Master and both bus gains start at `1.0`; the first voice id will be `1`.
    ///
    /// # Errors
    ///
    /// - [`AudioError::InvalidSampleRate`] if `sample_rate` is 0 or above
    ///   [`MAX_SAMPLE_RATE`](crate::MAX_SAMPLE_RATE).
    /// - [`AudioError::UnsupportedChannels`] if `channels` is not 1 or 2.
    pub fn new(sample_rate: u32, channels: u16) -> Result<Self, AudioError> {
        check_sample_rate(sample_rate)?;
        check_channels(channels)?;
        Ok(Self {
            sample_rate,
            channels,
            master_gain: 1.0,
            bus_gains: [1.0, 1.0],
            voices: Vec::new(),
            next_voice_id: 1,
            rendered_frames: 0,
            clipped_samples: 0,
        })
    }

    /// Returns the mixer's output sample rate in Hz.
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// Returns the mixer's output channel count (1 or 2).
    pub fn channels(&self) -> u16 {
        self.channels
    }

    /// Returns the current master gain.
    pub fn master_gain(&self) -> f32 {
        self.master_gain
    }

    /// Sets the master gain, applied to every voice on every bus.
    ///
    /// The gain must be finite and non-negative; values above `1.0` are allowed
    /// and can drive output clipping. Changes take effect at the next
    /// [`render`](Self::render) call with no ramping.
    ///
    /// # Errors
    ///
    /// [`AudioError::InvalidGain`] if `gain` is NaN, infinite or negative; the
    /// previous gain is kept.
    pub fn set_master_gain(&mut self, gain: f32) -> Result<(), AudioError> {
        self.master_gain = check_gain(gain)?;
        Ok(())
    }

    /// Returns the current gain of `bus`.
    pub fn bus_gain(&self, bus: Bus) -> f32 {
        self.bus_gains[bus_index(bus)]
    }

    /// Sets the gain of `bus`, applied only to voices routed to that bus.
    ///
    /// The gain must be finite and non-negative; values above `1.0` are allowed
    /// and can drive output clipping. Changes take effect at the next
    /// [`render`](Self::render) call with no ramping.
    ///
    /// # Errors
    ///
    /// [`AudioError::InvalidGain`] if `gain` is NaN, infinite or negative; the
    /// previous gain is kept.
    pub fn set_bus_gain(&mut self, bus: Bus, gain: f32) -> Result<(), AudioError> {
        let gain = check_gain(gain)?;
        self.bus_gains[bus_index(bus)] = gain;
        Ok(())
    }

    /// Adds a voice playing `clip` from frame 0 and returns its fresh id.
    ///
    /// The clip's sample storage is shared, not copied. The voice starts in
    /// [`PlaybackState::Playing`].
    ///
    /// # Errors
    ///
    /// - [`AudioError::InvalidGain`] or [`AudioError::InvalidPan`] for an
    ///   invalid [`VoiceConfig`]; nothing is added.
    /// - [`AudioError::VoiceIdExhausted`] if no further id can be issued.
    pub fn add_voice(&mut self, clip: &Clip, config: VoiceConfig) -> Result<VoiceId, AudioError> {
        let gain = check_gain(config.gain)?;
        let pan = check_pan(config.pan)?;
        let next_after = self
            .next_voice_id
            .checked_add(1)
            .ok_or(AudioError::VoiceIdExhausted)?;
        let id = VoiceId(self.next_voice_id);
        self.next_voice_id = next_after;
        self.voices.push(Voice {
            id,
            clip: clip.clone(),
            gain,
            pan,
            looping: config.looping,
            bus: config.bus,
            state: PlaybackState::Playing,
            phase: 0,
            finished: false,
        });
        Ok(id)
    }

    /// Pauses a voice. Pausing a paused voice is a no-op.
    ///
    /// A paused voice adds silence and neither its phase nor any elapsed time
    /// advances until it is resumed.
    ///
    /// # Errors
    ///
    /// [`AudioError::UnknownVoice`] if `id` is not a live voice.
    pub fn pause_voice(&mut self, id: VoiceId) -> Result<(), AudioError> {
        let voice = self.voice_mut(id)?;
        voice.state = PlaybackState::Paused;
        Ok(())
    }

    /// Resumes a paused voice from the phase where it stopped. Resuming a
    /// playing voice is a no-op.
    ///
    /// # Errors
    ///
    /// [`AudioError::UnknownVoice`] if `id` is not a live voice.
    pub fn resume_voice(&mut self, id: VoiceId) -> Result<(), AudioError> {
        let voice = self.voice_mut(id)?;
        voice.state = PlaybackState::Playing;
        Ok(())
    }

    /// Stops and removes a voice immediately. Its id is never reused.
    ///
    /// # Errors
    ///
    /// [`AudioError::UnknownVoice`] if `id` is not a live voice (already
    /// stopped, already finished, or never created).
    pub fn stop_voice(&mut self, id: VoiceId) -> Result<(), AudioError> {
        let index = self.voice_index(id)?;
        self.voices.remove(index);
        Ok(())
    }

    /// Seeks a live voice to source frame `frame`, which must be in
    /// `0..clip.frames()`.
    ///
    /// The seek is sample-exact and does not change the playback state: a
    /// paused voice stays paused at the new position. A one-shot voice seeked
    /// to the last frame plays that frame and then finishes.
    ///
    /// # Errors
    ///
    /// - [`AudioError::UnknownVoice`] if `id` is not a live voice.
    /// - [`AudioError::SeekOutOfRange`] if `frame >= clip.frames()`; the voice
    ///   position is left unchanged.
    pub fn seek_voice(&mut self, id: VoiceId, frame: u64) -> Result<(), AudioError> {
        let index = self.voice_index(id)?;
        let frames_u64 = frames_as_u64(self.voices[index].clip.frames());
        if frame >= frames_u64 {
            return Err(AudioError::SeekOutOfRange {
                position: frame,
                frames: frames_u64,
            });
        }
        let rate = u128::from(self.sample_rate);
        self.voices[index].phase = u128::from(frame) * rate;
        Ok(())
    }

    /// Sets a voice's linear gain. Applied at the next render call, without ramping.
    ///
    /// # Errors
    ///
    /// - [`AudioError::UnknownVoice`] if `id` is not a live voice.
    /// - [`AudioError::InvalidGain`] if `gain` is NaN, infinite or negative;
    ///   the previous gain is kept.
    pub fn set_voice_gain(&mut self, id: VoiceId, gain: f32) -> Result<(), AudioError> {
        let voice = self.voice_mut(id)?;
        let gain = check_gain(gain)?;
        voice.gain = gain;
        Ok(())
    }

    /// Sets a voice's stereo pan in `[-1.0, 1.0]`. Applied at the next render
    /// call, without ramping; ignored while the mixer output is mono.
    ///
    /// # Errors
    ///
    /// - [`AudioError::UnknownVoice`] if `id` is not a live voice.
    /// - [`AudioError::InvalidPan`] if `pan` is NaN, infinite or outside
    ///   `[-1.0, 1.0]`; the previous pan is kept.
    pub fn set_voice_pan(&mut self, id: VoiceId, pan: f32) -> Result<(), AudioError> {
        let voice = self.voice_mut(id)?;
        let pan = check_pan(pan)?;
        voice.pan = pan;
        Ok(())
    }

    /// Routes a voice to another bus. Applied at the next render call.
    ///
    /// # Errors
    ///
    /// [`AudioError::UnknownVoice`] if `id` is not a live voice.
    pub fn set_voice_bus(&mut self, id: VoiceId, bus: Bus) -> Result<(), AudioError> {
        let voice = self.voice_mut(id)?;
        voice.bus = bus;
        Ok(())
    }

    /// Enables or disables looping for a live voice.
    ///
    /// The change takes effect from the current phase: enabling loops when the
    /// voice reaches the clip end; disabling lets the current pass finish at
    /// the clip end.
    ///
    /// # Errors
    ///
    /// [`AudioError::UnknownVoice`] if `id` is not a live voice.
    pub fn set_voice_looping(&mut self, id: VoiceId, looping: bool) -> Result<(), AudioError> {
        let voice = self.voice_mut(id)?;
        voice.looping = looping;
        Ok(())
    }

    /// Returns a snapshot of a live voice, or `None` if it is not live.
    pub fn voice(&self, id: VoiceId) -> Option<VoiceInfo> {
        self.voices
            .iter()
            .find(|voice| voice.id == id)
            .map(|voice| voice.info(self.sample_rate))
    }

    /// Iterates over snapshots of all live voices (playing and paused) in
    /// ascending [`VoiceId`] order.
    pub fn voices(&self) -> impl Iterator<Item = VoiceInfo> + '_ {
        self.voices
            .iter()
            .map(move |voice| voice.info(self.sample_rate))
    }

    /// Returns the number of live voices, including paused ones.
    pub fn voice_count(&self) -> usize {
        self.voices.len()
    }

    /// Returns the total number of output frames written since construction.
    ///
    /// Saturates at `u64::MAX` instead of wrapping.
    pub fn total_rendered_frames(&self) -> u64 {
        self.rendered_frames
    }

    /// Returns the total number of output samples hard-clipped since
    /// construction, across all [`render`](Self::render) calls.
    ///
    /// Saturates at `u64::MAX` instead of wrapping.
    pub fn total_clipped_samples(&self) -> u64 {
        self.clipped_samples
    }

    /// Renders the next block of interleaved `f32` samples into `out`.
    ///
    /// # Buffer and timing
    ///
    /// - `out.len()` must be a multiple of the mixer's channel count; an
    ///   unaligned buffer returns [`AudioError::UnalignedOutput`] before `out`
    ///   is modified or any voice advances.
    /// - On success the entire buffer is overwritten with
    ///   `out.len() / channels` frames of interleaved output (`[l, r, ...]` for
    ///   stereo). An empty buffer is valid: it yields zero frames, overwrites
    ///   nothing and advances no voice.
    /// - Only frames actually written advance time. Paused voices contribute
    ///   silence and keep their phase.
    ///
    /// # Mixing and clipping
    ///
    /// Playing voices are evaluated at their exact rational phase, summed in
    /// ascending [`VoiceId`] order and then hard-clipped per output sample to
    /// `[-1.0, 1.0]`. This is a plain clipper, not a limiter. Each clamped
    /// sample increments both [`RenderStats::clipped_samples`] and
    /// [`total_clipped_samples`](Self::total_clipped_samples). Non-finite
    /// accumulation caused by overflowing finite inputs is written as `0.0`
    /// and counted as clipped, so output samples are always finite.
    ///
    /// With `g = voice.gain * bus_gain(bus) * master_gain`:
    ///
    /// - Stereo output: `lg = cos((pan + 1) * PI / 4)`, `rg = sin((pan + 1) * PI / 4)`,
    ///   with exact `(1, 0)` at `pan = -1` and `(0, 1)` at `pan = +1`.
    ///   A mono source `s` contributes `s * g * lg` left and `s * g * rg`
    ///   right; a stereo source `(l, r)` contributes `l * g * lg` left and
    ///   `r * g * rg` right.
    /// - Mono output: `pan` is ignored. A mono source contributes `s * g`; a
    ///   stereo source contributes `(l + r) * 0.5 * g`.
    ///
    /// # Resampling, looping and completion
    ///
    /// A voice's phase is an exact integer count of source time in units of
    /// `1 / mixer.sample_rate` frames. It advances by `clip.sample_rate` per
    /// output frame, equivalent to a step of `clip.sample_rate / mixer.sample_rate`
    /// source frames. For `i0 = phase / mixer.sample_rate` and
    /// `frac = (phase % mixer.sample_rate) / mixer.sample_rate`, the output is
    /// linearly interpolated as `a + (b - a) * frac` between source frame `i0`
    /// and `i0 + 1`.
    ///
    /// - When `i0` is the last frame, the next frame is frame 0 if the voice
    ///   is looping, making the wrap seamless across interpolation and blocks;
    ///   otherwise the last frame is held for the remainder of the final
    ///   fractional frame, and frame `frames` is never read.
    /// - A looping voice wraps its phase modulo `clip.frames() * mixer.sample_rate`
    ///   and is never removed by rendering.
    /// - A one-shot voice is removed automatically after the block in which
    ///   its next phase would reach the clip end. It never contributes beyond
    ///   its clip length.
    pub fn render(&mut self, out: &mut [f32]) -> Result<RenderStats, AudioError> {
        let out_channels = usize::from(self.channels);
        if !out.len().is_multiple_of(out_channels) {
            return Err(AudioError::UnalignedOutput {
                len: out.len(),
                channels: self.channels,
            });
        }
        let frames = out.len() / out_channels;
        out.fill(0.0);

        let mix_rate = self.sample_rate;
        let rate_u128 = u128::from(mix_rate);
        let master_gain = self.master_gain;
        let bus_gains = self.bus_gains;

        for voice in &mut self.voices {
            if voice.finished || voice.state != PlaybackState::Playing {
                continue;
            }
            let clip = &voice.clip;
            let clip_frames = clip.frames();
            let clip_channels = usize::from(clip.channels());
            let samples = clip.samples();
            let step = u128::from(clip.sample_rate());
            // clip_frames fits in 64 bits and the mixer rate is capped at
            // 384 kHz, so this product cannot overflow u128.
            let modulus = (clip_frames as u128) * rate_u128;
            let looping = voice.looping;
            let voice_gain = voice.gain * bus_gains[bus_index(voice.bus)] * master_gain;
            let (pan_left, pan_right) = if out_channels == 2 {
                pan_gains(voice.pan)
            } else {
                (1.0, 1.0)
            };

            for output_frame in 0..frames {
                // Invariant: a live voice has 0 <= phase < modulus, so the
                // frame index is in bounds and frac is in [0, 1).
                let phase = voice.phase;
                let i0 = (phase / rate_u128) as usize;
                let remainder = (phase % rate_u128) as u32;
                let frac = remainder as f32 / mix_rate as f32;
                let base = i0 * clip_channels;
                let next_base = if i0 + 1 < clip_frames {
                    Some(base + clip_channels)
                } else if looping {
                    Some(0)
                } else {
                    None
                };
                let first = &samples[base..base + clip_channels];
                let second = next_base.map(|next| &samples[next..next + clip_channels]);
                let sample_at = |channel: usize| -> f32 {
                    let a = first[channel];
                    match second {
                        Some(b) => {
                            let next = b[channel];
                            a + (next - a) * frac
                        }
                        None => a,
                    }
                };

                let out_base = output_frame * out_channels;
                if out_channels == 2 {
                    if clip_channels == 1 {
                        let value = sample_at(0) * voice_gain;
                        out[out_base] += value * pan_left;
                        out[out_base + 1] += value * pan_right;
                    } else {
                        out[out_base] += sample_at(0) * voice_gain * pan_left;
                        out[out_base + 1] += sample_at(1) * voice_gain * pan_right;
                    }
                } else if clip_channels == 1 {
                    out[out_base] += sample_at(0) * voice_gain;
                } else {
                    out[out_base] += (sample_at(0) + sample_at(1)) * 0.5 * voice_gain;
                }

                if looping {
                    voice.phase = (phase + step) % modulus;
                } else {
                    let next_phase = phase + step;
                    if next_phase >= modulus {
                        voice.phase = modulus;
                        voice.finished = true;
                        break;
                    }
                    voice.phase = next_phase;
                }
            }
        }

        let mut clipped_samples: u64 = 0;
        for sample in out.iter_mut() {
            let value = *sample;
            if value > 1.0 {
                *sample = 1.0;
                clipped_samples = clipped_samples.saturating_add(1);
            } else if value < -1.0 {
                *sample = -1.0;
                clipped_samples = clipped_samples.saturating_add(1);
            } else if value.is_nan() {
                // Only reachable when finite, huge contributions overflow to
                // +inf and -inf and cancel; count it as clipped and keep the
                // output finite.
                *sample = 0.0;
                clipped_samples = clipped_samples.saturating_add(1);
            }
        }

        self.voices.retain(|voice| !voice.finished);
        let frames_u64 = u64::try_from(frames).unwrap_or(u64::MAX);
        self.rendered_frames = self.rendered_frames.saturating_add(frames_u64);
        self.clipped_samples = self.clipped_samples.saturating_add(clipped_samples);

        Ok(RenderStats {
            frames,
            clipped_samples,
        })
    }

    fn voice_index(&self, id: VoiceId) -> Result<usize, AudioError> {
        self.voices
            .iter()
            .position(|voice| voice.id == id)
            .ok_or(AudioError::UnknownVoice(id))
    }

    fn voice_mut(&mut self, id: VoiceId) -> Result<&mut Voice, AudioError> {
        let index = self.voice_index(id)?;
        Ok(&mut self.voices[index])
    }
}

#[derive(Debug)]
struct Voice {
    id: VoiceId,
    clip: Clip,
    gain: f32,
    pan: f32,
    looping: bool,
    bus: Bus,
    state: PlaybackState,
    /// Phase in units of `1 / mixer.sample_rate` source frames.
    phase: u128,
    finished: bool,
}

impl Voice {
    fn info(&self, mix_rate: u32) -> VoiceInfo {
        VoiceInfo {
            id: self.id,
            gain: self.gain,
            pan: self.pan,
            looping: self.looping,
            bus: self.bus,
            state: self.state,
            position: self.phase as f64 / f64::from(mix_rate),
        }
    }
}

fn bus_index(bus: Bus) -> usize {
    match bus {
        Bus::Sfx => 0,
        Bus::Music => 1,
    }
}

/// Constant-power pan gains. Hard pans are exact so no tiny opposite-channel
/// residue leaks from `cos(PI / 2)` rounding.
fn pan_gains(pan: f32) -> (f32, f32) {
    if pan <= -1.0 {
        (1.0, 0.0)
    } else if pan >= 1.0 {
        (0.0, 1.0)
    } else {
        let angle = (pan + 1.0) * FRAC_PI_4;
        (angle.cos(), angle.sin())
    }
}

fn frames_as_u64(frames: usize) -> u64 {
    u64::try_from(frames).unwrap_or(u64::MAX)
}
