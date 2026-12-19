//! Deterministic, device-free PCM mixing and WAV decoding for TRIT.
//!
//! `trit-audio` is a pure value library: it owns no threads, opens no devices,
//! reads no clock and makes no sound by itself. The caller chooses block sizes
//! and calls [`Mixer::render`] on its own thread; identical call sequences
//! produce identical samples.
//!
//! # API
//!
//! - [`Clip`]: immutable, shareable interleaved `f32` PCM (`Arc<[f32]>` inside).
//! - [`decode_wav`] / [`Clip::from_wav`]: strict RIFF/WAVE PCM decoder for
//!   8-bit unsigned and 16-bit signed samples, mono or stereo.
//! - [`Mixer`]: sample-rate/channel converter, voice table and bus mixer.
//!   Voices are configured with [`VoiceConfig`] (`gain`, `pan`, `looping`,
//!   [`Bus`]), identified by never-reused [`VoiceId`]s, and controlled with
//!   pause/resume/stop/seek/gain/pan methods.
//! - [`AudioError`] and [`WavError`]: every invalid parameter, unknown voice,
//!   out-of-range seek, unaligned buffer and malformed file is an explicit error.
//! - Spatial and event logic ([`SceneAudio`], [`spatialize`],
//!   [`AudioListener`], [`SpatialParams`], [`AudioEvent`]): deterministic
//!   distance attenuation and stereo pan from millimetre positions, a clip
//!   registry, a bounded FIFO event queue and per-event/global voice limits
//!   with priority stealing, all rendering through the same device-free
//!   [`Mixer`]. No device backend or audio thread is involved.
//!
//! # Mixing contract
//!
//! [`Mixer::render`] fills an interleaved `f32` buffer for the mixer's channel
//! count. For each output frame it evaluates playing voices at their exact
//! rational phase, sums them in ascending [`VoiceId`] order, and hard-clips each
//! output sample to `[-1, 1]`. It is a clipper, not a limiter: there is no
//! look-ahead, envelope or headroom management. Every clamped sample is counted
//! in [`RenderStats`] and in [`Mixer::total_clipped_samples`].
//!
//! Let `g = voice.gain * bus_gain * master.gain`. With stereo output,
//! `theta = (pan + 1) * PI / 4`, `lg = cos(theta)` and `rg = sin(theta)`:
//!
//! | source | left output | right output |
//! | --- | --- | --- |
//! | mono `s` | `s * g * lg` | `s * g * rg` |
//! | stereo `(l, r)` | `l * g * lg` | `r * g * rg` |
//!
//! Hard pan is exact (`lg = 1, rg = 0` at `-1`; `lg = 0, rg = 1` at `+1`). This
//! is constant-power panning for mono sources; a stereo source is attenuated by
//! `1 / sqrt(2)` per channel at center (`pan = 0`), so pan acts as a
//! constant-power balance on stereo clips. With mono output, `pan` is ignored:
//! a mono source contributes `s * g`, and a stereo source is folded as
//! `(l + r) * 0.5 * g`.
//!
//! Resampling is linear. A voice phase counts source frames in units of
//! `1 / mixer.sample_rate`, advances by `clip.sample_rate` per output frame,
//! starts at 0, and wraps modulo `clip.frames() * mixer.sample_rate` while
//! looping. Paused voices neither sound nor advance. A non-looping voice holds
//! its last frame through the final fractional frame and is removed as soon as
//! its next phase would reach the clip end.
//!
//! # WAV support
//!
//! [`decode_wav`] accepts little-endian RIFF/WAVE with PCM format tag 1, 8-bit
//! unsigned or 16-bit signed samples, 1 or 2 channels, and a sample rate in
//! `1..=MAX_SAMPLE_RATE`. Unknown chunks are skipped with RIFF even-byte
//! padding. It rejects (with [`WavError`]) float/extensible/other formats,
//! other bit depths, other channel counts, bad rates, inconsistent
//! `block_align`/`byte_rate`, empty or misaligned data, duplicate/missing
//! chunks, truncation, missing chunk padding, and inputs above [`MAX_WAV_BYTES`]
//! or [`MAX_WAV_FRAMES`].
//!
//! # Non-goals
//!
//! No audio device, platform backend, FFI or `unsafe`; no audio/device thread,
//! mixing callback, speaker playback or file streaming; no network, editor or
//! physics; no wall clock or randomness; no pitch/speed change, filters, gain
//! ramping, dithering or a professional limiter; no float WAV, 24/32-bit PCM,
//! ADPCM, RF64 or WAVE_FORMAT_EXTENSIBLE.
//!
//! ```
//! use trit_audio::{Clip, Mixer, VoiceConfig};
//!
//! let clip = Clip::new(48_000, 1, vec![0.5, -0.5, 0.25, 0.0]).unwrap();
//! let mut mixer = Mixer::new(48_000, 2).unwrap();
//! let voice = mixer.add_voice(&clip, VoiceConfig::default()).unwrap();
//! let mut out = vec![0.0; 8]; // 4 interleaved stereo frames
//! let stats = mixer.render(&mut out).unwrap();
//! assert_eq!(stats.frames, 4);
//! assert_eq!(stats.clipped_samples, 0);
//! assert!(mixer.voice(voice).is_none()); // the one-shot finished
//! ```

#![forbid(unsafe_code)]
#![deny(missing_docs)]

mod clip;
mod error;
mod mixer;
mod spatial;
mod wav;

pub use clip::Clip;
pub use error::{AudioError, WavError, MAX_SAMPLE_RATE};
pub use mixer::{Bus, Mixer, PlaybackState, RenderStats, VoiceConfig, VoiceId, VoiceInfo};
pub use spatial::{
    spatialize, AudioEvent, AudioFlushReport, AudioListener, SceneAudio, SceneVoice, SpatialError,
    SpatialGain, SpatialParams, DEFAULT_MAX_DISTANCE_MM, DEFAULT_MAX_VOICES,
    DEFAULT_MAX_VOICES_PER_EVENT, DEFAULT_MIN_DISTANCE_MM, MAX_AUDIO_NAME_BYTES,
    MAX_PENDING_EVENTS,
};
pub use wav::{decode_wav, MAX_WAV_BYTES, MAX_WAV_FRAMES};
