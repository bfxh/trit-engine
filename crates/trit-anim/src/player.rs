//! Playback: clip registry, looping, time scaling, markers and crossfades.
//!
//! # Time model
//!
//! Each active layer owns a raw playhead `position_ns` that starts at `0` and
//! only moves forward. The clip time used for sampling is
//! [`LoopMode::map_time`] applied to that position, so `Once` plays `0..=duration`
//! and stops, `Loop` wraps at the duration boundary and `PingPong` reflects at
//! both ends. `advance(dt_ns)` converts real elapsed time with the layer's
//! `speed_q16`:
//!
//! ```text
//! effective_ns = round_half_away_from_zero(dt_ns * speed_q16 / 65536)
//! ```
//!
//! computed in `i128` and saturated to `u64::MAX`.
//!
//! # Markers
//!
//! Markers of the active clip fire on `advance`, never on `play`. A clip
//! started by `play` begins at raw position `0` with its starting position
//! included in the next advance's scan (`[0, p1]`), so markers at time `0`
//! fire on the first advance, even `advance(0)`. Later advances scan
//! `(previous, new]` in raw playhead space. On the raw timeline a marker at
//! clip time `m` occurs at every position where playback reaches `m`:
//!
//! - `Once`: only at raw `m`.
//! - `Loop`: at raw `m + k * duration` for `m < duration`; a marker at exactly
//!   `duration` occurs at `duration, 2 * duration, ...` (the end of each cycle),
//!   while a marker at `0` occurs at `0, duration, 2 * duration, ...`.
//! - `PingPong`: with period `2 * duration`, at raw `m + k * period` and
//!   `(period - m) + k * period` (single position for `m == 0` or `m == duration`).
//!
//! Within one `advance` call each marker fires at most once, at its first
//! occurrence inside the scanned interval, ordered by that raw occurrence
//! position and then by clip marker order `(time_ns, name)`. Markers already
//! reported on an earlier tick are never reported again unless playback
//! genuinely reaches them again (a new loop cycle or a PingPong reflection).
//! `seek` sets the playhead directly, treats markers at or before the new
//! position as already passed (no retroactive firing), and does not include the
//! seek position in the next scan. Markers of a fading-out layer are
//! suppressed; only the active clip reports markers.
//!
//! # Crossfades
//!
//! Calling `play` with `fade_ns > 0` while another clip is active keeps the old
//! layer running as the outgoing layer and starts the new clip at raw position
//! `0` as the active layer. Fade progress is measured in unscaled real time
//! (`dt_ns` passed to `advance`); after each advance the incoming weight is
//! `w = min(elapsed, fade_ns) / fade_ns` in `[0, 1]`. At `w == 1` the outgoing
//! layer is released and the fade is finished. See [`ClipPose`] and
//! [`AnimationPlayer::current_pose`] for the per-type blending rules.
//! Calling `play` again during a fade replaces the outgoing layer with the
//! previously active layer; the older outgoing layer is dropped. Calling
//! `stop` drops every layer immediately.

use std::collections::BTreeMap;

use trit_scene::{Scene, Q16_ONE};

use crate::apply::{apply_pose, ApplyReport};
use crate::clip::AnimationClip;
use crate::error::AnimError;
use crate::eval::{blend_poses, ClipPose, LoopMode};

/// Default playback speed in Q16 (`1.0 == 65536`).
pub const DEFAULT_SPEED_Q16: i32 = Q16_ONE;

/// Options for [`AnimationPlayer::play`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlayOptions {
    /// How clip time wraps or clamps.
    pub loop_mode: LoopMode,
    /// Crossfade duration in real nanoseconds; `0` switches immediately.
    pub fade_ns: u64,
    /// Whether replaying the currently active clip restarts it from `0`
    /// (`true`) or is ignored as a no-op (`false`).
    pub restart: bool,
    /// Time scale in Q16 (`1.0 == 65536`); must be strictly positive.
    pub speed_q16: i32,
}

impl Default for PlayOptions {
    fn default() -> Self {
        Self {
            loop_mode: LoopMode::Once,
            fade_ns: 0,
            restart: true,
            speed_q16: DEFAULT_SPEED_Q16,
        }
    }
}

/// A snapshot of the active layer's playback state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlayerState {
    /// Name of the active clip.
    pub clip: String,
    /// Raw playhead position in nanoseconds (unbounded for `Loop`/`PingPong`,
    /// clamped to the duration for `Once`).
    pub position_ns: u64,
    /// Clip time after loop mapping, in `[0, duration_ns]`.
    pub clip_time_ns: u64,
    /// Loop mode of the active layer.
    pub loop_mode: LoopMode,
    /// Time scale of the active layer in Q16.
    pub speed_q16: i32,
    /// Whether the player is paused.
    pub paused: bool,
    /// Whether a crossfade is currently in progress.
    pub fading: bool,
    /// Elapsed fade time in nanoseconds (clamped to the fade duration).
    pub fade_elapsed_ns: u64,
    /// Total fade duration in nanoseconds (`0` when not fading).
    pub fade_duration_ns: u64,
    /// Whether the active layer is a `Once` clip that reached its duration.
    pub finished: bool,
}

/// One marker reported by [`AnimationPlayer::advance`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FiredMarker {
    /// Name of the clip that owns the marker.
    pub clip: String,
    /// Marker name.
    pub name: String,
    /// Marker time in clip-local nanoseconds.
    pub time_ns: u64,
}

/// What one [`AnimationPlayer::advance`] call did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AdvanceReport {
    /// Markers crossed by the active clip during this advance, in firing order.
    pub fired_markers: Vec<FiredMarker>,
    /// Whether the active layer is a `Once` clip that has reached its
    /// duration after this advance (stays `true` on later advances while it
    /// remains active; always `false` when paused or when no clip is active).
    pub finished: bool,
    /// Whether a crossfade completed during this advance (the outgoing layer
    /// was released on this tick).
    pub transition_finished: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Layer {
    clip: AnimationClip,
    loop_mode: LoopMode,
    speed_q16: i32,
    position_ns: u64,
    include_start: bool,
    frozen: bool,
}

impl Layer {
    fn new(clip: AnimationClip, loop_mode: LoopMode, speed_q16: i32) -> Self {
        Self {
            clip,
            loop_mode,
            speed_q16,
            position_ns: 0,
            include_start: true,
            frozen: false,
        }
    }

    fn map_time(&self) -> u64 {
        self.loop_mode
            .map_time(self.position_ns, self.clip.duration_ns())
    }

    fn sample(&self) -> Result<ClipPose, AnimError> {
        self.clip.evaluate(self.map_time())
    }

    fn finished(&self) -> bool {
        self.loop_mode == LoopMode::Once && self.frozen
    }

    fn advance(&mut self, dt_ns: u64, fired: &mut Vec<FiredMarker>) {
        if self.frozen {
            return;
        }
        let effective = effective_dt_ns(dt_ns, self.speed_q16);
        let duration = self.clip.duration_ns();
        let previous = self.position_ns;
        let next = match self.loop_mode {
            LoopMode::Once => previous.saturating_add(effective).min(duration),
            LoopMode::Loop | LoopMode::PingPong => previous.saturating_add(effective),
        };
        if self.include_start || next > previous {
            collect_fired_markers(
                &self.clip,
                self.loop_mode,
                previous,
                next,
                self.include_start,
                fired,
            );
        }
        self.include_start = false;
        self.position_ns = next;
        if self.loop_mode == LoopMode::Once && next >= duration {
            self.frozen = true;
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Fade {
    elapsed_ns: u64,
    duration_ns: u64,
}

/// Plays validated clips on a generic scene with looping, markers and
/// crossfades.
///
/// The player never touches a scene on its own: call [`AnimationPlayer::advance`]
/// to move playback (and collect markers), then [`AnimationPlayer::apply`] or
/// [`AnimationPlayer::current_pose`] to sample the current (possibly blended)
/// pose.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AnimationPlayer {
    clips: BTreeMap<String, AnimationClip>,
    current: Option<Layer>,
    outgoing: Option<Layer>,
    fade: Option<Fade>,
    paused: bool,
}

impl AnimationPlayer {
    /// Creates an empty player.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a clip under its name, replacing and returning any previous
    /// clip with the same name.
    ///
    /// Clips are validated at construction, so registration cannot fail.
    /// Replacing or removing a clip never disturbs playback: active layers keep
    /// their own snapshot of the clip they were started with.
    pub fn add_clip(&mut self, clip: AnimationClip) -> Option<AnimationClip> {
        self.clips.insert(clip.name().to_owned(), clip)
    }

    /// Removes and returns the clip registered under `name`, if any. Active
    /// layers keep playing their snapshot.
    pub fn remove_clip(&mut self, name: &str) -> Option<AnimationClip> {
        self.clips.remove(name)
    }

    /// Looks up a registered clip by name.
    #[must_use]
    pub fn clip(&self, name: &str) -> Option<&AnimationClip> {
        self.clips.get(name)
    }

    /// Registered clip names in ascending order.
    #[must_use]
    pub fn clip_names(&self) -> Vec<&str> {
        self.clips.keys().map(String::as_str).collect()
    }

    /// Starts playing the registered clip `name`.
    ///
    /// # Semantics
    ///
    /// - Unknown clip names return [`AnimError::UnknownClip`]; a non-positive
    ///   `speed_q16` returns [`AnimError::InvalidSpeed`].
    /// - With `restart == false` and `name` already the active clip, the call
    ///   is a no-op: position, loop mode, speed and any running fade stay
    ///   unchanged. Otherwise the clip starts again from raw position `0`.
    /// - With `fade_ns == 0`, or when nothing is currently active, the new clip
    ///   replaces the previous state immediately and any running fade is
    ///   cancelled.
    /// - With `fade_ns > 0` and an active clip, the active layer becomes the
    ///   outgoing layer (it keeps advancing, without firing markers), the
    ///   previously outgoing layer is dropped if a fade was already running,
    ///   and a fresh fade of `fade_ns` real nanoseconds starts at elapsed `0`.
    /// - Markers at time `0` are not fired by `play`; they fire on the next
    ///   `advance`.
    pub fn play(&mut self, name: &str, options: PlayOptions) -> Result<(), AnimError> {
        if options.speed_q16 <= 0 {
            return Err(AnimError::InvalidSpeed(options.speed_q16));
        }
        let Some(clip) = self.clips.get(name) else {
            return Err(AnimError::UnknownClip(name.to_owned()));
        };
        if !options.restart {
            if let Some(current) = &self.current {
                if current.clip.name() == name {
                    return Ok(());
                }
            }
        }
        let layer = Layer::new(clip.clone(), options.loop_mode, options.speed_q16);
        if options.fade_ns > 0 && self.current.is_some() {
            self.outgoing = self.current.take();
            self.fade = Some(Fade {
                elapsed_ns: 0,
                duration_ns: options.fade_ns,
            });
        } else {
            self.outgoing = None;
            self.fade = None;
        }
        self.current = Some(layer);
        Ok(())
    }

    /// Stops playback immediately, dropping the active clip, any outgoing fade
    /// layer and any running fade. The paused flag is left unchanged.
    ///
    /// `fade_ns` is accepted for call-site compatibility but fade-out is not
    /// performed: there is no target pose to blend toward, so every layer is
    /// released at once and the scene simply keeps the last applied pose.
    pub fn stop(&mut self, _fade_ns: u64) {
        self.current = None;
        self.outgoing = None;
        self.fade = None;
    }

    /// Pauses playback. While paused, [`AnimationPlayer::advance`] is inert and
    /// returns the default report. Sampling and applying still work and return
    /// the pose at the current position.
    pub fn pause(&mut self) {
        self.paused = true;
    }

    /// Resumes playback after [`AnimationPlayer::pause`].
    pub fn resume(&mut self) {
        self.paused = false;
    }

    /// Whether the player is paused.
    #[must_use]
    pub fn is_paused(&self) -> bool {
        self.paused
    }

    /// Moves the active layer's raw playhead to `time_ns`, clamped to
    /// `[0, duration_ns]`.
    ///
    /// Only the active layer is affected; an outgoing fade layer, fade progress
    /// and paused state are unchanged. Markers at or before the new position are
    /// treated as already passed and are not fired retroactively; after a seek
    /// the next advance scans `(position, new_position]`.
    ///
    /// # Errors
    ///
    /// Returns [`AnimError::NoActiveClip`] when no clip is active.
    pub fn seek(&mut self, time_ns: u64) -> Result<(), AnimError> {
        let Some(layer) = self.current.as_mut() else {
            return Err(AnimError::NoActiveClip);
        };
        let duration = layer.clip.duration_ns();
        let position = time_ns.min(duration);
        layer.position_ns = position;
        layer.include_start = false;
        layer.frozen = layer.loop_mode == LoopMode::Once && position >= duration;
        Ok(())
    }

    /// Name of the active clip, if any.
    #[must_use]
    pub fn active_clip(&self) -> Option<&str> {
        self.current.as_ref().map(|layer| layer.clip.name())
    }

    /// A snapshot of the active layer's state, or `None` when nothing is
    /// active.
    #[must_use]
    pub fn state(&self) -> Option<PlayerState> {
        let layer = self.current.as_ref()?;
        let (fading, fade_elapsed_ns, fade_duration_ns) = match &self.fade {
            Some(fade) => (
                true,
                fade.elapsed_ns.min(fade.duration_ns),
                fade.duration_ns,
            ),
            None => (false, 0, 0),
        };
        Some(PlayerState {
            clip: layer.clip.name().to_owned(),
            position_ns: layer.position_ns,
            clip_time_ns: layer.map_time(),
            loop_mode: layer.loop_mode,
            speed_q16: layer.speed_q16,
            paused: self.paused,
            fading,
            fade_elapsed_ns,
            fade_duration_ns,
            finished: layer.finished(),
        })
    }

    /// Advances playback by `dt_ns` real nanoseconds and reports markers and
    /// completion flags.
    ///
    /// When paused or when no clip is active, nothing changes and the default
    /// (empty) report is returned. Otherwise both the active layer and any
    /// outgoing fade layer advance by their own speed-scaled `dt_ns`, while the
    /// fade clock advances by the unscaled `dt_ns`. Reaching the end of a
    /// `Once` clip freezes its playhead at the duration; repeated advances do
    /// not fire markers again.
    pub fn advance(&mut self, dt_ns: u64) -> AdvanceReport {
        let mut report = AdvanceReport::default();
        if self.paused {
            return report;
        }
        let Some(current) = self.current.as_mut() else {
            return report;
        };
        current.advance(dt_ns, &mut report.fired_markers);
        if let Some(outgoing) = self.outgoing.as_mut() {
            let mut ignored = Vec::new();
            outgoing.advance(dt_ns, &mut ignored);
        }
        if let Some(fade) = self.fade.as_mut() {
            fade.elapsed_ns = fade.elapsed_ns.saturating_add(dt_ns);
            if fade.elapsed_ns >= fade.duration_ns {
                self.fade = None;
                self.outgoing = None;
                report.transition_finished = true;
            }
        }
        report.finished = self.current.as_ref().is_some_and(Layer::finished);
        report
    }

    /// The current pose: the active layer's sampled pose, or the crossfade
    /// blend of the outgoing and incoming poses while a fade is in progress.
    ///
    /// Returns an empty pose when no clip is active. The incoming weight is
    /// `w = elapsed / fade_duration` (before any advance after `play` it is
    /// `0`). Blending rules:
    ///
    /// - `Vec3i`, `ScaleQ16`, `Float` and `Int`: linear blend between outgoing
    ///   and incoming with incoming weight `w` (integer results rounded to
    ///   nearest, ties away from zero; scale clamped to at least `1`; float
    ///   convex combination stays finite).
    /// - `QuatQ30`: shortest-arc slerp from outgoing to incoming with weight
    ///   `w`, quantized to a unit Q30 quaternion.
    /// - `Bool` and `Text`: the incoming value once `w >= 0.5`, otherwise the
    ///   outgoing value.
    /// - Component tracks whose value types differ between the two clips
    ///   switch to the incoming value once `w >= 0.5`.
    /// - Tracks present on only one side are not attenuated: an outgoing-only
    ///   track keeps its outgoing value for the whole fade and disappears when
    ///   the fade completes; an incoming-only track contributes its incoming
    ///   value at full strength from the start.
    pub fn current_pose(&self) -> Result<ClipPose, AnimError> {
        let Some(current) = &self.current else {
            return Ok(ClipPose::default());
        };
        let incoming = current.sample()?;
        match (&self.outgoing, &self.fade) {
            (Some(outgoing), Some(fade)) if fade.elapsed_ns < fade.duration_ns => {
                let old = outgoing.sample()?;
                let weight = fade.elapsed_ns as f64 / fade.duration_ns as f64;
                blend_poses(&old, &incoming, weight)
            }
            _ => Ok(incoming),
        }
    }

    /// Samples the current pose and applies it to `scene` atomically (see
    /// [`crate::apply_pose`]).
    ///
    /// With no active clip this is a no-op returning the default report.
    pub fn apply(&self, scene: &mut Scene) -> Result<ApplyReport, AnimError> {
        let pose = self.current_pose()?;
        apply_pose(scene, &pose)
    }
}

/// Snapshot of one playback layer, used by the state machine text codec.
///
/// The clip is the layer's own frozen snapshot (which may differ from the
/// registry clip if the registry entry was replaced while the layer played).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PlayerLayerSnapshot {
    pub(crate) clip: AnimationClip,
    pub(crate) loop_mode: LoopMode,
    pub(crate) speed_q16: i32,
    pub(crate) position_ns: u64,
    pub(crate) include_start: bool,
    pub(crate) frozen: bool,
}

/// Full snapshot of an [`AnimationPlayer`], used by the state machine text
/// codec to restore playback exactly.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PlayerSnapshot {
    pub(crate) current: Option<PlayerLayerSnapshot>,
    pub(crate) outgoing: Option<PlayerLayerSnapshot>,
    /// `(elapsed_ns, duration_ns)` of the running fade.
    pub(crate) fade: Option<(u64, u64)>,
    pub(crate) paused: bool,
}

impl AnimationPlayer {
    /// The registered clip registry.
    pub(crate) fn clips_internal(&self) -> &BTreeMap<String, AnimationClip> {
        &self.clips
    }

    /// Captures the complete playback state of this player.
    pub(crate) fn snapshot(&self) -> PlayerSnapshot {
        fn layer_snapshot(layer: &Layer) -> PlayerLayerSnapshot {
            PlayerLayerSnapshot {
                clip: layer.clip.clone(),
                loop_mode: layer.loop_mode,
                speed_q16: layer.speed_q16,
                position_ns: layer.position_ns,
                include_start: layer.include_start,
                frozen: layer.frozen,
            }
        }
        PlayerSnapshot {
            current: self.current.as_ref().map(layer_snapshot),
            outgoing: self.outgoing.as_ref().map(layer_snapshot),
            fade: self.fade.map(|fade| (fade.elapsed_ns, fade.duration_ns)),
            paused: self.paused,
        }
    }

    /// Rebuilds a player from a clip registry and a captured snapshot,
    /// validating every playback invariant. Errors are reported as
    /// [`AnimError::Invariant`]; the text codec validates first and maps
    /// failures to line-addressed parse errors.
    pub(crate) fn restore(
        clips: BTreeMap<String, AnimationClip>,
        snapshot: PlayerSnapshot,
    ) -> Result<Self, AnimError> {
        fn layer_from_snapshot(snapshot: PlayerLayerSnapshot) -> Result<Layer, AnimError> {
            if snapshot.speed_q16 <= 0 {
                return Err(AnimError::Invariant(format!(
                    "layer speed_q16 must be positive, got {}",
                    snapshot.speed_q16
                )));
            }
            let duration = snapshot.clip.duration_ns();
            match snapshot.loop_mode {
                LoopMode::Once => {
                    if snapshot.position_ns > duration {
                        return Err(AnimError::Invariant(format!(
                            "once layer position {} ns exceeds clip duration {duration} ns",
                            snapshot.position_ns
                        )));
                    }
                    let expected_frozen = snapshot.position_ns >= duration;
                    if snapshot.frozen != expected_frozen {
                        return Err(AnimError::Invariant(
                            "once layer frozen flag does not match its position".to_owned(),
                        ));
                    }
                }
                LoopMode::Loop | LoopMode::PingPong => {
                    if snapshot.frozen {
                        return Err(AnimError::Invariant(
                            "looping layer cannot be frozen".to_owned(),
                        ));
                    }
                }
            }
            if snapshot.include_start && snapshot.position_ns != 0 {
                return Err(AnimError::Invariant(
                    "layer can only include its start at position 0".to_owned(),
                ));
            }
            Ok(Layer {
                clip: snapshot.clip,
                loop_mode: snapshot.loop_mode,
                speed_q16: snapshot.speed_q16,
                position_ns: snapshot.position_ns,
                include_start: snapshot.include_start,
                frozen: snapshot.frozen,
            })
        }

        let current = snapshot.current.map(layer_from_snapshot).transpose()?;
        let outgoing = snapshot.outgoing.map(layer_from_snapshot).transpose()?;
        if outgoing.is_some() != snapshot.fade.is_some() {
            return Err(AnimError::Invariant(
                "an outgoing layer and a fade must be present together".to_owned(),
            ));
        }
        if outgoing.is_some() && current.is_none() {
            return Err(AnimError::Invariant(
                "an outgoing layer requires an active layer".to_owned(),
            ));
        }
        let fade = match snapshot.fade {
            Some((elapsed_ns, duration_ns)) => {
                if duration_ns == 0 || elapsed_ns > duration_ns {
                    return Err(AnimError::Invariant(format!(
                        "invalid fade elapsed {elapsed_ns} ns / duration {duration_ns} ns"
                    )));
                }
                Some(Fade {
                    elapsed_ns,
                    duration_ns,
                })
            }
            None => None,
        };
        Ok(Self {
            clips,
            current,
            outgoing,
            fade,
            paused: snapshot.paused,
        })
    }
}

/// Converts real elapsed nanoseconds to layer time using a Q16 speed, rounding
/// to nearest with ties away from zero in `i128` and saturating at `u64::MAX`.
pub(crate) fn effective_dt_ns(dt_ns: u64, speed_q16: i32) -> u64 {
    let speed = i128::from(speed_q16.max(0));
    let scaled = i128::from(dt_ns) * speed;
    let rounded = (scaled + i128::from(Q16_ONE / 2)) / i128::from(Q16_ONE);
    u64::try_from(rounded).unwrap_or(u64::MAX)
}

fn ceil_div(numerator: u128, denominator: u128) -> u128 {
    numerator / denominator + u128::from(!numerator.is_multiple_of(denominator))
}

/// Smallest `base + k * period` (`k >= 0`) that is at least `lower`.
fn first_at_or_after(base: u128, period: u128, lower: u128) -> u128 {
    if lower <= base {
        base
    } else {
        base + ceil_div(lower - base, period) * period
    }
}

/// First raw playhead position at or after `lower` where `loop_mode` reaches
/// the clip time `marker_time` (for `Once`, `Some` only when the single
/// occurrence at raw `marker_time` is at or after `lower`).
fn first_occurrence(
    loop_mode: LoopMode,
    duration: u64,
    marker_time: u64,
    lower: u128,
) -> Option<u128> {
    let duration = u128::from(duration);
    let m = u128::from(marker_time);
    match loop_mode {
        LoopMode::Once => Some(m).filter(|&raw| raw >= lower),
        LoopMode::Loop => {
            if m < duration {
                Some(first_at_or_after(m, duration, lower))
            } else {
                // A marker at `duration` sits at the end of each cycle:
                // raw = k * duration for k >= 1.
                let cycles = ceil_div(lower, duration).max(1);
                Some(cycles * duration)
            }
        }
        LoopMode::PingPong => {
            let period = 2 * duration;
            let raw = if m == 0 {
                first_at_or_after(0, period, lower)
            } else if m == duration {
                first_at_or_after(duration, period, lower)
            } else {
                let rising = first_at_or_after(m, period, lower);
                let falling = first_at_or_after(period - m, period, lower);
                rising.min(falling)
            };
            Some(raw)
        }
    }
}

fn collect_fired_markers(
    clip: &AnimationClip,
    loop_mode: LoopMode,
    previous: u64,
    next: u64,
    include_start: bool,
    out: &mut Vec<FiredMarker>,
) {
    let lower = if include_start {
        u128::from(previous)
    } else {
        u128::from(previous) + 1
    };
    let upper = u128::from(next);
    if lower > upper {
        return;
    }
    let duration = clip.duration_ns();
    let mut hits: Vec<(u128, usize)> = Vec::new();
    for (index, marker) in clip.markers().iter().enumerate() {
        if let Some(raw) = first_occurrence(loop_mode, duration, marker.time_ns, lower) {
            if raw <= upper {
                hits.push((raw, index));
            }
        }
    }
    hits.sort_unstable();
    for (_, index) in hits {
        if let Some(marker) = clip.markers().get(index) {
            out.push(FiredMarker {
                clip: clip.name().to_owned(),
                name: marker.name.clone(),
                time_ns: marker.time_ns,
            });
        }
    }
}
