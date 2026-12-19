//! Spatial audio, event queues and voice-limit policy on top of [`Mixer`].
//!
//! This module is pure logic and opens no device. [`spatialize`] computes a
//! deterministic distance attenuation and stereo pan from a [`AudioListener`]
//! and a source position in integer millimetres; [`SceneAudio`] owns a
//! [`Mixer`], a clip registry, a FIFO event queue, spatial voice bookkeeping
//! and voice-limit policies (per event name and globally) with priority-based
//! voice stealing.
//!
//! # Spatial model
//!
//! Let `d` be the Euclidean distance in millimetres between the listener and
//! the source, `min = min_distance_mm` and `max = max_distance_mm` with
//! `min <= max` and `max > 0`:
//!
//! - `d <= min`: attenuation `1.0` (full gain);
//! - `d >= max`: attenuation `0.0` (silent);
//! - otherwise: linear roll-off `(max - d) / (max - min)`.
//!
//! The pan is the dot product of the normalized source direction (listener to
//! source) with the listener's normalized `right` vector, clamped to
//! `[-1.0, 1.0]` (`-1` hard left, `+1` hard right). A source at the listener
//! position (`d == 0`) pans to `0.0`. With the default listener (`right =
//! [1, 0, 0]`) a source on `+X` pans fully right and one on `-X` fully left.
//!
//! # Voice limits and stealing
//!
//! When an event is flushed, the event's clip is looked up by event name; a
//! missing clip drops the event and counts it in
//! [`AudioFlushReport::dropped_missing_clip`]. Limits are then enforced before
//! the voice is added:
//!
//! 1. If `max_voices_per_event` active voices already play this event name,
//!    the worst such voice (lowest `priority`, then lowest [`VoiceId`], i.e.
//!    the oldest) is compared with the incoming priority. A strictly higher
//!    priority steals that voice; otherwise the event is dropped.
//! 2. If `max_voices` voices are active globally, the same comparison and
//!    stealing applies to the worst active voice overall.
//!
//! A dropped event is counted in [`AudioFlushReport::dropped_limit`]; every
//! stolen [`VoiceId`] is stopped in the mixer and listed in
//! [`AudioFlushReport::stolen`]. Equal priorities never steal.
//!
//! Finished one-shot voices are pruned from the bookkeeping automatically at
//! the start of every [`SceneAudio::flush_events`],
//! [`SceneAudio::update_listener`], [`SceneAudio::move_voice`] and
//! [`SceneAudio::render`], and whenever [`SceneAudio::prune_finished`] is
//! called explicitly.

use std::collections::{BTreeMap, VecDeque};
use std::fmt;

use crate::{AudioError, Bus, Clip, Mixer, RenderStats, VoiceConfig, VoiceId};

/// Default global voice limit of [`SceneAudio`].
pub const DEFAULT_MAX_VOICES: usize = 32;
/// Default per-event-name voice limit of [`SceneAudio`].
pub const DEFAULT_MAX_VOICES_PER_EVENT: usize = 8;
/// Maximum number of queued events waiting for [`SceneAudio::flush_events`].
pub const MAX_PENDING_EVENTS: usize = 256;
/// Maximum byte length of an event or clip name.
pub const MAX_AUDIO_NAME_BYTES: usize = 64;
/// Default minimum distance (full gain inside) in millimetres.
pub const DEFAULT_MIN_DISTANCE_MM: u64 = 0;
/// Default maximum distance (silent beyond) in millimetres.
pub const DEFAULT_MAX_DISTANCE_MM: u64 = 50_000;

/// Why a spatial-audio operation was rejected.
#[derive(Clone, Debug, PartialEq)]
pub enum SpatialError {
    /// The listener orientation/position was invalid.
    InvalidListener {
        /// What was wrong.
        reason: &'static str,
    },
    /// The spatial parameters were invalid.
    InvalidParams {
        /// What was wrong.
        reason: &'static str,
    },
    /// An event or clip name was empty, too long or contained control bytes.
    InvalidName {
        /// What the name identifies (`"event name"` or `"clip name"`).
        kind: &'static str,
        /// The rejected name.
        name: String,
    },
    /// An event gain was not finite or was negative.
    InvalidGain(f32),
    /// An event pan was not finite or was outside `[-1.0, 1.0]`.
    InvalidPan(f32),
    /// A voice limit was zero.
    InvalidLimits {
        /// What was wrong.
        reason: &'static str,
    },
    /// The pending event queue already holds [`MAX_PENDING_EVENTS`] events.
    QueueFull,
    /// The voice id is not an active voice of this scene mixer.
    UnknownVoice(VoiceId),
}

impl fmt::Display for SpatialError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidListener { reason } => write!(formatter, "invalid listener: {reason}"),
            Self::InvalidParams { reason } => {
                write!(formatter, "invalid spatial params: {reason}")
            }
            Self::InvalidName { kind, name } => write!(formatter, "invalid {kind} {name:?}"),
            Self::InvalidGain(gain) => {
                write!(
                    formatter,
                    "event gain must be finite and non-negative, got {gain}"
                )
            }
            Self::InvalidPan(pan) => {
                write!(
                    formatter,
                    "event pan must be finite and within [-1, 1], got {pan}"
                )
            }
            Self::InvalidLimits { reason } => write!(formatter, "invalid voice limit: {reason}"),
            Self::QueueFull => write!(
                formatter,
                "pending audio event queue is full ({MAX_PENDING_EVENTS} events)"
            ),
            Self::UnknownVoice(id) => write!(formatter, "audio voice {id} is not active"),
        }
    }
}

impl std::error::Error for SpatialError {}

/// Position and right-pointing orientation of the audio listener.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AudioListener {
    /// Listener position in millimetres.
    pub position_mm: [i64; 3],
    /// Right-pointing axis used for panning; must be finite and non-zero
    /// (normalized internally, so it does not need to be unit length).
    pub right: [f32; 3],
}

impl Default for AudioListener {
    fn default() -> Self {
        Self {
            position_mm: [0, 0, 0],
            right: [1.0, 0.0, 0.0],
        }
    }
}

impl AudioListener {
    /// Builds a validated listener.
    pub fn new(position_mm: [i64; 3], right: [f32; 3]) -> Result<Self, SpatialError> {
        let listener = Self { position_mm, right };
        listener.validate()?;
        Ok(listener)
    }

    /// Checks that the right axis is finite and non-zero.
    pub fn validate(&self) -> Result<(), SpatialError> {
        if self.right.iter().any(|value| !value.is_finite()) {
            return Err(SpatialError::InvalidListener {
                reason: "right axis must be finite",
            });
        }
        let length_sq: f64 = self
            .right
            .iter()
            .map(|&value| f64::from(value) * f64::from(value))
            .sum();
        if length_sq <= 0.0 {
            return Err(SpatialError::InvalidListener {
                reason: "right axis must be non-zero",
            });
        }
        Ok(())
    }

    fn normalized_right(&self) -> [f64; 3] {
        let length_sq: f64 = self
            .right
            .iter()
            .map(|&value| f64::from(value) * f64::from(value))
            .sum();
        let length = length_sq.sqrt();
        [
            f64::from(self.right[0]) / length,
            f64::from(self.right[1]) / length,
            f64::from(self.right[2]) / length,
        ]
    }
}

/// Distance attenuation parameters in millimetres.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SpatialParams {
    /// Full gain for sources at or inside this distance.
    pub min_distance_mm: u64,
    /// Silent for sources at or beyond this distance; must be non-zero.
    pub max_distance_mm: u64,
}

impl Default for SpatialParams {
    fn default() -> Self {
        Self {
            min_distance_mm: DEFAULT_MIN_DISTANCE_MM,
            max_distance_mm: DEFAULT_MAX_DISTANCE_MM,
        }
    }
}

impl SpatialParams {
    /// Builds validated spatial parameters.
    pub fn new(min_distance_mm: u64, max_distance_mm: u64) -> Result<Self, SpatialError> {
        let params = Self {
            min_distance_mm,
            max_distance_mm,
        };
        params.validate()?;
        Ok(params)
    }

    /// Checks `max_distance_mm > 0` and `min_distance_mm <= max_distance_mm`.
    pub fn validate(&self) -> Result<(), SpatialError> {
        if self.max_distance_mm == 0 {
            return Err(SpatialError::InvalidParams {
                reason: "max_distance_mm must be non-zero",
            });
        }
        if self.min_distance_mm > self.max_distance_mm {
            return Err(SpatialError::InvalidParams {
                reason: "min_distance_mm must not exceed max_distance_mm",
            });
        }
        Ok(())
    }
}

/// Result of spatializing one source position against a listener.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpatialGain {
    /// Distance attenuation in `[0.0, 1.0]`.
    pub gain: f32,
    /// Stereo pan in `[-1.0, 1.0]` (`-1` left, `+1` right).
    pub pan: f32,
    /// Euclidean distance between listener and source in millimetres.
    pub distance_mm: f64,
}

/// Computes distance attenuation and stereo pan for one source position.
///
/// See the [module documentation](self) for the exact formulas.
pub fn spatialize(
    listener: &AudioListener,
    source_position_mm: [i64; 3],
    params: &SpatialParams,
) -> Result<SpatialGain, SpatialError> {
    listener.validate()?;
    params.validate()?;
    let delta = [
        source_position_mm[0] as f64 - listener.position_mm[0] as f64,
        source_position_mm[1] as f64 - listener.position_mm[1] as f64,
        source_position_mm[2] as f64 - listener.position_mm[2] as f64,
    ];
    let distance_mm = (delta[0] * delta[0] + delta[1] * delta[1] + delta[2] * delta[2]).sqrt();
    let gain = if distance_mm <= params.min_distance_mm as f64 {
        1.0
    } else if distance_mm >= params.max_distance_mm as f64 {
        0.0
    } else {
        ((params.max_distance_mm as f64 - distance_mm)
            / (params.max_distance_mm - params.min_distance_mm) as f64) as f32
    };
    let pan = if distance_mm == 0.0 {
        0.0
    } else {
        let right = listener.normalized_right();
        let dot = (delta[0] / distance_mm) * right[0]
            + (delta[1] / distance_mm) * right[1]
            + (delta[2] / distance_mm) * right[2];
        dot.clamp(-1.0, 1.0) as f32
    };
    Ok(SpatialGain {
        gain,
        pan,
        distance_mm,
    })
}

/// A queued or flushed audio event.
#[derive(Clone, Debug, PartialEq)]
pub struct AudioEvent {
    /// Clip registry key to play.
    pub name: String,
    /// World position in millimetres for a spatialized event; `None` plays
    /// non-spatialized at `pan`.
    pub position_mm: Option<[i64; 3]>,
    /// Distance attenuation parameters used when `position_mm` is `Some`.
    pub spatial: SpatialParams,
    /// Linear base gain; finite and non-negative (default `1.0`).
    pub gain: f32,
    /// Stereo pan used when `position_mm` is `None` (default `0.0`).
    pub pan: f32,
    /// Higher values win voice-limit comparisons (default `0`).
    pub priority: u8,
    /// Whether the voice loops (default `false`).
    pub looping: bool,
    /// Mix bus (default [`Bus::Sfx`]).
    pub bus: Bus,
}

impl AudioEvent {
    /// Builds a validated non-spatial event with default parameters.
    pub fn new(name: impl Into<String>) -> Result<Self, SpatialError> {
        let event = Self {
            name: name.into(),
            position_mm: None,
            spatial: SpatialParams::default(),
            gain: 1.0,
            pan: 0.0,
            priority: 0,
            looping: false,
            bus: Bus::Sfx,
        };
        event.validate()?;
        Ok(event)
    }

    /// Builds a spatial event at `position_mm` with default parameters.
    pub fn at(name: impl Into<String>, position_mm: [i64; 3]) -> Result<Self, SpatialError> {
        let mut event = Self::new(name)?;
        event.position_mm = Some(position_mm);
        Ok(event)
    }

    /// Sets the spatial attenuation parameters.
    #[must_use]
    pub fn with_spatial(mut self, spatial: SpatialParams) -> Self {
        self.spatial = spatial;
        self
    }

    /// Sets the linear base gain.
    #[must_use]
    pub fn with_gain(mut self, gain: f32) -> Self {
        self.gain = gain;
        self
    }

    /// Sets the non-spatial pan.
    #[must_use]
    pub fn with_pan(mut self, pan: f32) -> Self {
        self.pan = pan;
        self
    }

    /// Sets the priority.
    #[must_use]
    pub fn with_priority(mut self, priority: u8) -> Self {
        self.priority = priority;
        self
    }

    /// Sets looping.
    #[must_use]
    pub fn with_looping(mut self, looping: bool) -> Self {
        self.looping = looping;
        self
    }

    /// Sets the mix bus.
    #[must_use]
    pub fn with_bus(mut self, bus: Bus) -> Self {
        self.bus = bus;
        self
    }

    /// Validates the name, gain, pan and spatial parameters.
    pub fn validate(&self) -> Result<(), SpatialError> {
        validate_name("event name", &self.name)?;
        if !self.gain.is_finite() || self.gain < 0.0 {
            return Err(SpatialError::InvalidGain(self.gain));
        }
        if !self.pan.is_finite() || !(-1.0..=1.0).contains(&self.pan) {
            return Err(SpatialError::InvalidPan(self.pan));
        }
        if self.position_mm.is_some() {
            self.spatial.validate()?;
        }
        Ok(())
    }
}

/// Snapshot of one active (or queued) scene voice.
#[derive(Clone, Debug, PartialEq)]
pub struct SceneVoice {
    /// Mixer voice identifier.
    pub id: VoiceId,
    /// Event/clip name.
    pub event: String,
    /// Priority used for stealing comparisons.
    pub priority: u8,
    /// Current effective gain (base gain times distance attenuation).
    pub gain: f32,
    /// Current effective pan (spatial pan when positioned, else event pan).
    pub pan: f32,
    /// Current source position when the voice is spatialized.
    pub position_mm: Option<[i64; 3]>,
    /// Whether the voice loops.
    pub looping: bool,
    /// Mix bus.
    pub bus: Bus,
}

/// Outcome of one [`SceneAudio::flush_events`] call.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AudioFlushReport {
    /// Voice ids created by this flush, in trigger order.
    pub triggered: Vec<VoiceId>,
    /// Voice ids stopped to make room, in stealing order.
    pub stolen: Vec<VoiceId>,
    /// Events dropped because a voice limit was full and stealing was not
    /// allowed (incoming priority not strictly higher).
    pub dropped_limit: usize,
    /// Events dropped because no clip was registered for their name.
    pub dropped_missing_clip: usize,
}

struct ActiveVoice {
    event: String,
    priority: u8,
    base_gain: f32,
    gain: f32,
    pan: f32,
    position_mm: Option<[i64; 3]>,
    spatial: SpatialParams,
    looping: bool,
    bus: Bus,
}

/// Device-free scene audio: mixer, clip registry, event queue, spatial voices
/// and voice-limit policies.
///
/// See the [module documentation](self) for the spatial model and voice
/// stealing rules. The caller drives everything explicitly: register clips,
/// post events, call [`SceneAudio::flush_events`] (for example once per game
/// frame) and call [`SceneAudio::render`] with its own PCM buffer. Nothing
/// opens a device or reads a clock.
pub struct SceneAudio {
    mixer: Mixer,
    listener: AudioListener,
    clips: BTreeMap<String, Clip>,
    voices: BTreeMap<VoiceId, ActiveVoice>,
    queue: VecDeque<AudioEvent>,
    max_voices: usize,
    max_voices_per_event: usize,
}

impl fmt::Debug for SceneAudio {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SceneAudio")
            .field("mixer", &self.mixer)
            .field("listener", &self.listener)
            .field("clips", &self.clips.keys().collect::<Vec<_>>())
            .field("active_voices", &self.voices.len())
            .field("pending_events", &self.queue.len())
            .field("max_voices", &self.max_voices)
            .field("max_voices_per_event", &self.max_voices_per_event)
            .finish()
    }
}

impl SceneAudio {
    /// Creates an empty scene audio with default voice limits
    /// ([`DEFAULT_MAX_VOICES`], [`DEFAULT_MAX_VOICES_PER_EVENT`]) and the
    /// default listener.
    pub fn new(sample_rate: u32, channels: u16) -> Result<Self, AudioError> {
        Ok(Self {
            mixer: Mixer::new(sample_rate, channels)?,
            listener: AudioListener::default(),
            clips: BTreeMap::new(),
            voices: BTreeMap::new(),
            queue: VecDeque::new(),
            max_voices: DEFAULT_MAX_VOICES,
            max_voices_per_event: DEFAULT_MAX_VOICES_PER_EVENT,
        })
    }

    /// The underlying mixer (read-only; use the delegating methods on this type
    /// for gain changes).
    pub fn mixer(&self) -> &Mixer {
        &self.mixer
    }

    /// Current listener.
    pub fn listener(&self) -> &AudioListener {
        &self.listener
    }

    /// Replaces the listener and recomputes gain/pan of every active spatial
    /// voice immediately.
    pub fn update_listener(&mut self, listener: AudioListener) -> Result<(), SpatialError> {
        listener.validate()?;
        self.listener = listener;
        self.prune_finished();
        let spatial: Vec<(VoiceId, f32, [i64; 3], SpatialParams)> = self
            .voices
            .iter()
            .filter_map(|(&id, voice)| {
                voice
                    .position_mm
                    .map(|position| (id, voice.base_gain, position, voice.spatial))
            })
            .collect();
        for (id, base_gain, position, params) in spatial {
            let spatial = spatialize(&self.listener, position, &params)?;
            let gain = base_gain * spatial.gain;
            let pan = spatial.pan;
            let _ = self.mixer.set_voice_gain(id, gain);
            let _ = self.mixer.set_voice_pan(id, pan);
            if let Some(voice) = self.voices.get_mut(&id) {
                voice.gain = gain;
                voice.pan = pan;
            }
        }
        Ok(())
    }

    /// Moves an existing voice to `position_mm` (making it spatial if it was
    /// not) and recomputes its gain/pan.
    pub fn move_voice(&mut self, id: VoiceId, position_mm: [i64; 3]) -> Result<(), SpatialError> {
        self.prune_finished();
        let Some(voice) = self.voices.get_mut(&id) else {
            return Err(SpatialError::UnknownVoice(id));
        };
        voice.position_mm = Some(position_mm);
        let base_gain = voice.base_gain;
        let params = voice.spatial;
        let spatial = spatialize(&self.listener, position_mm, &params)?;
        let gain = base_gain * spatial.gain;
        let pan = spatial.pan;
        let _ = self.mixer.set_voice_gain(id, gain);
        let _ = self.mixer.set_voice_pan(id, pan);
        if let Some(voice) = self.voices.get_mut(&id) {
            voice.gain = gain;
            voice.pan = pan;
        }
        Ok(())
    }

    /// Sets the per-event and global voice limits; both must be non-zero.
    ///
    /// Lowering a limit below the current active count does not stop existing
    /// voices immediately; the next flushed event enforces the new limit.
    pub fn set_voice_limits(
        &mut self,
        max_voices: usize,
        max_voices_per_event: usize,
    ) -> Result<(), SpatialError> {
        if max_voices == 0 {
            return Err(SpatialError::InvalidLimits {
                reason: "max_voices must be non-zero",
            });
        }
        if max_voices_per_event == 0 {
            return Err(SpatialError::InvalidLimits {
                reason: "max_voices_per_event must be non-zero",
            });
        }
        self.max_voices = max_voices;
        self.max_voices_per_event = max_voices_per_event;
        Ok(())
    }

    /// Current `(max_voices, max_voices_per_event)` limits.
    pub fn voice_limits(&self) -> (usize, usize) {
        (self.max_voices, self.max_voices_per_event)
    }

    /// Delegates to [`Mixer::set_master_gain`].
    pub fn set_master_gain(&mut self, gain: f32) -> Result<(), AudioError> {
        self.mixer.set_master_gain(gain)
    }

    /// Delegates to [`Mixer::set_bus_gain`].
    pub fn set_bus_gain(&mut self, bus: Bus, gain: f32) -> Result<(), AudioError> {
        self.mixer.set_bus_gain(bus, gain)
    }

    /// Registers or replaces the clip played for `name`.
    pub fn register_clip(
        &mut self,
        name: impl Into<String>,
        clip: Clip,
    ) -> Result<(), SpatialError> {
        let name = name.into();
        validate_name("clip name", &name)?;
        self.clips.insert(name, clip);
        Ok(())
    }

    /// Removes and returns the clip registered for `name`.
    pub fn unregister_clip(&mut self, name: &str) -> Option<Clip> {
        self.clips.remove(name)
    }

    /// Registered clip names in ascending order.
    pub fn clip_names(&self) -> Vec<&str> {
        self.clips.keys().map(String::as_str).collect()
    }

    /// Queues a validated event for the next [`SceneAudio::flush_events`].
    ///
    /// Fails with [`SpatialError::QueueFull`] when [`MAX_PENDING_EVENTS`]
    /// events are already waiting.
    pub fn post_event(&mut self, event: AudioEvent) -> Result<(), SpatialError> {
        event.validate()?;
        if self.queue.len() >= MAX_PENDING_EVENTS {
            return Err(SpatialError::QueueFull);
        }
        self.queue.push_back(event);
        Ok(())
    }

    /// Number of queued events waiting to be flushed.
    pub fn pending_events(&self) -> usize {
        self.queue.len()
    }

    /// Drops every queued (not yet flushed) event and returns how many were
    /// dropped.
    pub fn clear_pending_events(&mut self) -> usize {
        let count = self.queue.len();
        self.queue.clear();
        count
    }

    /// Flushes queued events in FIFO order, applying clip lookup, spatial
    /// computation and voice limits.
    pub fn flush_events(&mut self) -> Result<AudioFlushReport, AudioError> {
        let mut report = AudioFlushReport::default();
        self.prune_finished();
        while let Some(event) = self.queue.pop_front() {
            let Some(clip) = self.clips.get(&event.name).cloned() else {
                report.dropped_missing_clip += 1;
                continue;
            };
            let (gain, pan) = match event.position_mm {
                Some(position) => {
                    // Validation at post time guarantees the listener and
                    // params are valid and spatialize cannot fail.
                    let spatial = spatialize(&self.listener, position, &event.spatial).unwrap_or(
                        SpatialGain {
                            gain: 0.0,
                            pan: 0.0,
                            distance_mm: 0.0,
                        },
                    );
                    (event.gain * spatial.gain, spatial.pan)
                }
                None => (event.gain, event.pan),
            };
            if !self.make_room(&event, &mut report) {
                report.dropped_limit += 1;
                continue;
            }
            let config = VoiceConfig {
                gain,
                pan,
                looping: event.looping,
                bus: event.bus,
            };
            let id = self.mixer.add_voice(&clip, config)?;
            self.voices.insert(
                id,
                ActiveVoice {
                    event: event.name,
                    priority: event.priority,
                    base_gain: event.gain,
                    gain,
                    pan,
                    position_mm: event.position_mm,
                    spatial: event.spatial,
                    looping: event.looping,
                    bus: event.bus,
                },
            );
            report.triggered.push(id);
        }
        self.prune_finished();
        Ok(report)
    }

    fn make_room(&mut self, event: &AudioEvent, report: &mut AudioFlushReport) -> bool {
        loop {
            let same_event = self
                .voices
                .values()
                .filter(|voice| voice.event == event.name)
                .count();
            if same_event >= self.max_voices_per_event {
                let Some(worst) = self.worst_voice(Some(&event.name)) else {
                    return true;
                };
                if event.priority <= worst.1 {
                    return false;
                }
                self.steal(worst.0, report);
                continue;
            }
            if self.voices.len() >= self.max_voices {
                let Some(worst) = self.worst_voice(None) else {
                    return true;
                };
                if event.priority <= worst.1 {
                    return false;
                }
                self.steal(worst.0, report);
                continue;
            }
            return true;
        }
    }

    /// Worst active voice by `(priority, id)` ascending: lowest priority, then
    /// oldest id.
    fn worst_voice(&self, event_filter: Option<&str>) -> Option<(VoiceId, u8)> {
        self.voices
            .iter()
            .filter(|(_, voice)| match event_filter {
                Some(name) => voice.event == name,
                None => true,
            })
            .min_by_key(|(&id, voice)| (voice.priority, id.get()))
            .map(|(&id, voice)| (id, voice.priority))
    }

    fn steal(&mut self, id: VoiceId, report: &mut AudioFlushReport) {
        let _ = self.mixer.stop_voice(id);
        self.voices.remove(&id);
        report.stolen.push(id);
    }

    /// Removes bookkeeping for voices that finished or were stopped in the
    /// mixer, returning the pruned ids in ascending order.
    pub fn prune_finished(&mut self) -> Vec<VoiceId> {
        let finished: Vec<VoiceId> = self
            .voices
            .keys()
            .copied()
            .filter(|id| self.mixer.voice(*id).is_none())
            .collect();
        for id in &finished {
            self.voices.remove(id);
        }
        finished
    }

    /// Snapshot of one active voice.
    pub fn active_voice(&self, id: VoiceId) -> Option<SceneVoice> {
        self.mixer.voice(id)?;
        self.voices.get(&id).map(|voice| snapshot(id, voice))
    }

    /// Snapshots of all active voices in ascending [`VoiceId`] order.
    pub fn active_voices(&self) -> Vec<SceneVoice> {
        self.voices
            .iter()
            .filter(|(&id, _)| self.mixer.voice(id).is_some())
            .map(|(&id, voice)| snapshot(id, voice))
            .collect()
    }

    /// Number of active voices.
    pub fn active_voice_count(&self) -> usize {
        self.voices
            .keys()
            .filter(|id| self.mixer.voice(**id).is_some())
            .count()
    }

    /// Renders the next block, pruning finished voices first.
    pub fn render(&mut self, out: &mut [f32]) -> Result<RenderStats, AudioError> {
        self.prune_finished();
        let stats = self.mixer.render(out)?;
        self.prune_finished();
        Ok(stats)
    }
}

fn snapshot(id: VoiceId, voice: &ActiveVoice) -> SceneVoice {
    SceneVoice {
        id,
        event: voice.event.clone(),
        priority: voice.priority,
        gain: voice.gain,
        pan: voice.pan,
        position_mm: voice.position_mm,
        looping: voice.looping,
        bus: voice.bus,
    }
}

fn validate_name(kind: &'static str, name: &str) -> Result<(), SpatialError> {
    if name.is_empty() || name.len() > MAX_AUDIO_NAME_BYTES || name.chars().any(char::is_control) {
        return Err(SpatialError::InvalidName {
            kind,
            name: name.to_owned(),
        });
    }
    Ok(())
}
