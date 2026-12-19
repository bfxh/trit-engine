//! Clip data model: tracks, keyframes, markers, limits and validation.
//!
//! All times are integer nanoseconds. A clip has a strictly positive duration
//! of at most [`MAX_DURATION_NS`] (24 hours). Tracks are keyed by
//! [`TrackTarget`] (`(entity, property)`) and are stored sorted by target.
//! Every clip obtained through [`AnimationClip::new`], [`AnimationClip::from_text`]
//! or [`AnimationClip::load`] has passed [`AnimationClip::validate`]; the fields
//! are private so invalid clips cannot be built by hand.

use std::collections::BTreeSet;
use std::fmt;

use trit_scene::{
    validate_component_name, EntityId, Scene, COMPONENT_TRANSFORM, QUATERNION_NORM_TOLERANCE_Q60,
};

use crate::apply::{apply_pose, ApplyReport};
use crate::error::AnimError;
use crate::eval::{sample_pose_at, ClipPose, LoopMode};

/// Largest clip duration in nanoseconds (24 hours).
pub const MAX_DURATION_NS: u64 = 24 * 60 * 60 * 1_000_000_000;
/// Maximum number of tracks in one clip.
pub const MAX_TRACKS: usize = 1024;
/// Maximum number of keyframes in one track.
pub const MAX_KEYFRAMES_PER_TRACK: usize = 4096;
/// Maximum total number of keyframes across all tracks of one clip.
pub const MAX_TOTAL_KEYFRAMES: usize = 65_536;
/// Maximum number of markers in one clip.
pub const MAX_MARKERS: usize = 1024;
/// Maximum byte length of a clip name or marker name.
pub const MAX_NAME_BYTES: usize = 64;
/// Maximum byte length of a `Text` keyframe value.
pub const MAX_KEYFRAME_TEXT_BYTES: usize = 4096;
/// Maximum accepted size of one clip text document (4 MiB).
pub const MAX_CLIP_TEXT_BYTES: usize = 4 * 1024 * 1024;

/// The property animated by one track.
///
/// The ordering of variants (`Translation`, `Rotation`, `Scale`, then
/// `Component(name)`) defines the canonical track order used by clip text.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TrackProperty {
    /// Local translation (`Transform::translation_mm`), animated with
    /// [`KeyframeValue::Vec3i`] keyframes.
    Translation,
    /// Local rotation (`Transform::rotation_q30`), animated with
    /// [`KeyframeValue::QuatQ30`] keyframes.
    Rotation,
    /// Local scale (`Transform::scale_q16`), animated with
    /// [`KeyframeValue::ScaleQ16`] keyframes.
    Scale,
    /// A generic named component, animated with `Vec3i`, `Float`, `Int`, `Bool`
    /// or `Text` keyframes. The name must be a valid component name; the
    /// reserved `transform` component is rejected (use the typed transform
    /// tracks instead).
    Component(String),
}

impl TrackProperty {
    /// Whether this is one of the typed transform tracks (`Translation`,
    /// `Rotation`, `Scale`).
    #[must_use]
    pub fn is_transform(&self) -> bool {
        !matches!(self, Self::Component(_))
    }

    /// The component name when this is a [`TrackProperty::Component`].
    #[must_use]
    pub fn component_name(&self) -> Option<&str> {
        match self {
            Self::Component(name) => Some(name),
            _ => None,
        }
    }

    /// Short canonical token (`translation`, `rotation`, `scale`,
    /// `component:<name>`).
    #[must_use]
    pub fn token(&self) -> String {
        match self {
            Self::Translation => "translation".to_owned(),
            Self::Rotation => "rotation".to_owned(),
            Self::Scale => "scale".to_owned(),
            Self::Component(name) => format!("component:{name}"),
        }
    }
}

impl fmt::Display for TrackProperty {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Translation => f.write_str("translation"),
            Self::Rotation => f.write_str("rotation"),
            Self::Scale => f.write_str("scale"),
            Self::Component(name) => write!(f, "component:{name}"),
        }
    }
}

/// The entity and property animated by one track.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TrackTarget {
    /// The animated entity; must be non-zero.
    pub entity: EntityId,
    /// The animated property.
    pub property: TrackProperty,
}

impl TrackTarget {
    /// Builds a target from an entity and a property.
    #[must_use]
    pub fn new(entity: EntityId, property: TrackProperty) -> Self {
        Self { entity, property }
    }
}

impl fmt::Display for TrackTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "entity {}.{}", self.entity, self.property)
    }
}

/// A keyframe value.
///
/// Floats must be finite. Equality treats `-0.0` and `+0.0` as equal and is
/// reflexive for every stored value (non-finite floats are rejected by clip
/// validation).
#[derive(Clone, Debug)]
pub enum KeyframeValue {
    /// Three signed 64-bit integers.
    Vec3i([i64; 3]),
    /// Unit quaternion `[x, y, z, w]` in Q30 (`1.0 == 1 << 30`); validated
    /// against the scene quaternion norm tolerance.
    QuatQ30([i32; 4]),
    /// Per-axis scale in Q16 (`1.0 == 1 << 16`); every axis must be strictly
    /// positive.
    ScaleQ16([i32; 3]),
    /// Finite 64-bit float.
    Float(f64),
    /// Signed 64-bit integer.
    Int(i64),
    /// Boolean.
    Bool(bool),
    /// UTF-8 text of at most [`MAX_KEYFRAME_TEXT_BYTES`] bytes.
    Text(String),
}

impl KeyframeValue {
    /// Short variant name for diagnostics.
    #[must_use]
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Vec3i(_) => "vec3i",
            Self::QuatQ30(_) => "quat_q30",
            Self::ScaleQ16(_) => "scale_q16",
            Self::Float(_) => "float",
            Self::Int(_) => "int",
            Self::Bool(_) => "bool",
            Self::Text(_) => "text",
        }
    }

    /// Borrows the vector, if this is `Vec3i`.
    #[must_use]
    pub fn as_vec3i(&self) -> Option<[i64; 3]> {
        match self {
            Self::Vec3i(value) => Some(*value),
            _ => None,
        }
    }

    /// Borrows the quaternion, if this is `QuatQ30`.
    #[must_use]
    pub fn as_quat_q30(&self) -> Option<[i32; 4]> {
        match self {
            Self::QuatQ30(value) => Some(*value),
            _ => None,
        }
    }

    /// Borrows the scale, if this is `ScaleQ16`.
    #[must_use]
    pub fn as_scale_q16(&self) -> Option<[i32; 3]> {
        match self {
            Self::ScaleQ16(value) => Some(*value),
            _ => None,
        }
    }

    /// Borrows the float, if this is `Float`.
    #[must_use]
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Float(value) => Some(*value),
            _ => None,
        }
    }

    /// Borrows the integer, if this is `Int`.
    #[must_use]
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Self::Int(value) => Some(*value),
            _ => None,
        }
    }

    /// Borrows the boolean, if this is `Bool`.
    #[must_use]
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(value) => Some(*value),
            _ => None,
        }
    }

    /// Borrows the text, if this is `Text`.
    #[must_use]
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::Text(value) => Some(value),
            _ => None,
        }
    }
}

fn canonical_f64(value: f64) -> f64 {
    if value == 0.0 {
        0.0
    } else {
        value
    }
}

impl PartialEq for KeyframeValue {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Vec3i(left), Self::Vec3i(right)) => left == right,
            (Self::QuatQ30(left), Self::QuatQ30(right)) => left == right,
            (Self::ScaleQ16(left), Self::ScaleQ16(right)) => left == right,
            (Self::Float(left), Self::Float(right)) => {
                canonical_f64(*left).total_cmp(&canonical_f64(*right)) == std::cmp::Ordering::Equal
            }
            (Self::Int(left), Self::Int(right)) => left == right,
            (Self::Bool(left), Self::Bool(right)) => left == right,
            (Self::Text(left), Self::Text(right)) => left == right,
            _ => false,
        }
    }
}

impl Eq for KeyframeValue {}

/// How the value moves from one keyframe to the next.
///
/// A keyframe's interpolation describes the segment that starts at that
/// keyframe and ends at the following keyframe; the interpolation stored on
/// the last keyframe of a track is ignored. Easing functions map normalized
/// progress `t` in `[0, 1]` to `[0, 1]` and the eased progress is then used for
/// every value type (translation, scale, float, int, quaternion slerp).
///
/// `Bool` and `Text` keyframes always hold the left value until the next key
/// is reached, regardless of the interpolation kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Interpolation {
    /// Hold the left value for the whole segment; switch at the next key time.
    Step,
    /// Linear progress `t`.
    Linear,
    /// Quadratic ease-in: `t^2`.
    EaseIn,
    /// Quadratic ease-out: `1 - (1 - t)^2`.
    EaseOut,
    /// Quadratic ease-in-out: `2t^2` for `t < 0.5`, `1 - 2(1 - t)^2` otherwise.
    EaseInOut,
    /// Cubic smoothstep: `t^2 * (3 - 2t)`.
    SmoothStep,
}

/// One keyframe: a time, a value and the interpolation towards the next key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Keyframe {
    /// Time in nanoseconds, in `0..=duration_ns`.
    pub time_ns: u64,
    /// The value at this key time.
    pub value: KeyframeValue,
    /// Interpolation from this key to the next key (ignored on the last key).
    pub interpolation: Interpolation,
}

impl Keyframe {
    /// Builds a keyframe.
    #[must_use]
    pub fn new(time_ns: u64, value: KeyframeValue, interpolation: Interpolation) -> Self {
        Self {
            time_ns,
            value,
            interpolation,
        }
    }
}

/// An ordered list of keyframes animating one target.
///
/// Keyframes must be non-empty, have strictly increasing times, all use the
/// same value type, and each value must match the target property. A single
/// keyframe is a valid constant track.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Track {
    /// The animated entity and property.
    pub target: TrackTarget,
    /// Keyframes in strictly ascending time order.
    pub keyframes: Vec<Keyframe>,
}

impl Track {
    /// Builds a track without validating it; pass it to [`AnimationClip::new`].
    #[must_use]
    pub fn new(target: TrackTarget, keyframes: Vec<Keyframe>) -> Self {
        Self { target, keyframes }
    }
}

/// A named point in time that the player reports when playback crosses it.
///
/// Markers are stored in strictly increasing `(time_ns, name)` order; several
/// markers may share a time as long as their names are in ascending order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Marker {
    /// Time in nanoseconds, in `0..=duration_ns`.
    pub time_ns: u64,
    /// Marker name: 1 to [`MAX_NAME_BYTES`] bytes, no control characters.
    pub name: String,
}

impl Marker {
    /// Builds a marker without validating it; pass it to [`AnimationClip::new`].
    #[must_use]
    pub fn new(time_ns: u64, name: impl Into<String>) -> Self {
        Self {
            time_ns,
            name: name.into(),
        }
    }
}

/// Whether a Q30 quaternion `[x, y, z, w]` is unit within the scene tolerance.
///
/// The squared norm `x² + y² + z² + w²` must lie within
/// `QUATERNION_NORM_TOLERANCE_Q60` of `2^60`.
#[must_use]
pub fn quaternion_is_unit(rotation_q30: [i32; 4]) -> bool {
    let mut norm = 0i128;
    for component in rotation_q30 {
        let wide = i128::from(component);
        norm += wide * wide;
    }
    let target = 1i128 << 60;
    (norm - target).abs() <= i128::from(QUATERNION_NORM_TOLERANCE_Q60)
}

/// Checks that `name` satisfies the shared name rule: 1 to
/// [`MAX_NAME_BYTES`] bytes with no control characters.
pub(crate) fn validate_name(what: &'static str, name: &str) -> Result<(), AnimError> {
    if name.is_empty() {
        return Err(AnimError::InvalidName {
            what,
            reason: "name must not be empty".to_owned(),
        });
    }
    if name.len() > MAX_NAME_BYTES {
        return Err(AnimError::InvalidName {
            what,
            reason: format!(
                "name of {} bytes exceeds {MAX_NAME_BYTES} bytes",
                name.len()
            ),
        });
    }
    if let Some(control) = name.chars().find(|ch| ch.is_control()) {
        return Err(AnimError::InvalidName {
            what,
            reason: format!("name contains control character U+{:04X}", control as u32),
        });
    }
    Ok(())
}

/// Checks that `value` is a legal keyframe value for `property`.
///
/// Returns a human-readable reason on failure. Shared with the text parser so
/// validation errors can be reported with a line number.
pub(crate) fn check_keyframe_value(
    property: &TrackProperty,
    value: &KeyframeValue,
) -> Result<(), String> {
    match (property, value) {
        (TrackProperty::Translation, KeyframeValue::Vec3i(_)) => Ok(()),
        (TrackProperty::Rotation, KeyframeValue::QuatQ30(rotation)) => {
            if quaternion_is_unit(*rotation) {
                Ok(())
            } else {
                Err(format!(
                    "quaternion {rotation:?} is not unit within the scene norm tolerance"
                ))
            }
        }
        (TrackProperty::Scale, KeyframeValue::ScaleQ16(scale)) => {
            if let Some((axis, &entry)) = scale.iter().enumerate().find(|(_, &entry)| entry <= 0) {
                Err(format!(
                    "scale axis {axis} must be strictly positive, got {entry}"
                ))
            } else {
                Ok(())
            }
        }
        (TrackProperty::Component(_), KeyframeValue::Vec3i(_))
        | (TrackProperty::Component(_), KeyframeValue::Int(_))
        | (TrackProperty::Component(_), KeyframeValue::Bool(_)) => Ok(()),
        (TrackProperty::Component(_), KeyframeValue::Float(number)) => {
            if number.is_finite() {
                Ok(())
            } else {
                Err(format!("float {number} must be finite"))
            }
        }
        (TrackProperty::Component(_), KeyframeValue::Text(text)) => {
            if text.len() > MAX_KEYFRAME_TEXT_BYTES {
                Err(format!(
                    "text of {} bytes exceeds {MAX_KEYFRAME_TEXT_BYTES} bytes",
                    text.len()
                ))
            } else {
                Ok(())
            }
        }
        (TrackProperty::Component(_), KeyframeValue::QuatQ30(_))
        | (TrackProperty::Component(_), KeyframeValue::ScaleQ16(_)) => Err(format!(
            "component tracks do not accept {} keyframes",
            value.kind()
        )),
        (TrackProperty::Translation, other) => Err(format!(
            "translation tracks require Vec3i keyframes, found {}",
            other.kind()
        )),
        (TrackProperty::Rotation, other) => Err(format!(
            "rotation tracks require QuatQ30 keyframes, found {}",
            other.kind()
        )),
        (TrackProperty::Scale, other) => Err(format!(
            "scale tracks require ScaleQ16 keyframes, found {}",
            other.kind()
        )),
    }
}

fn validate_parts(
    name: &str,
    duration_ns: u64,
    tracks: &[Track],
    markers: &[Marker],
) -> Result<(), AnimError> {
    validate_name("clip name", name)?;
    if duration_ns == 0 || duration_ns > MAX_DURATION_NS {
        return Err(AnimError::InvalidDuration {
            duration_ns,
            limit_ns: MAX_DURATION_NS,
        });
    }
    if markers.len() > MAX_MARKERS {
        return Err(AnimError::LimitExceeded {
            what: "markers",
            limit: MAX_MARKERS,
            actual: markers.len(),
        });
    }
    if tracks.len() > MAX_TRACKS {
        return Err(AnimError::LimitExceeded {
            what: "tracks",
            limit: MAX_TRACKS,
            actual: tracks.len(),
        });
    }

    let mut previous_marker: Option<(u64, &str)> = None;
    for (index, marker) in markers.iter().enumerate() {
        validate_name("marker name", &marker.name)?;
        if marker.time_ns > duration_ns {
            return Err(AnimError::InvalidMarker {
                index,
                reason: format!(
                    "time {} ns is beyond the clip duration {duration_ns} ns",
                    marker.time_ns
                ),
            });
        }
        if let Some((previous_time, previous_name)) = previous_marker {
            if (marker.time_ns, marker.name.as_str()) <= (previous_time, previous_name) {
                return Err(AnimError::InvalidMarker {
                    index,
                    reason: "markers must be strictly increasing by (time_ns, name)".to_owned(),
                });
            }
        }
        previous_marker = Some((marker.time_ns, marker.name.as_str()));
    }

    let mut seen_targets = BTreeSet::new();
    let mut total_keyframes = 0usize;
    for track in tracks {
        let target = &track.target;
        if !target.entity.is_valid() {
            return Err(AnimError::InvalidEntity);
        }
        if let TrackProperty::Component(component) = &target.property {
            if validate_component_name(component).is_err() {
                return Err(AnimError::InvalidComponent(component.clone()));
            }
            if component == COMPONENT_TRANSFORM {
                return Err(AnimError::InvalidComponent(component.clone()));
            }
        }
        if !seen_targets.insert(target.clone()) {
            return Err(AnimError::DuplicateTrack(target.clone()));
        }
        let Some(first_key) = track.keyframes.first() else {
            return Err(AnimError::EmptyTrack(target.clone()));
        };
        if track.keyframes.len() > MAX_KEYFRAMES_PER_TRACK {
            return Err(AnimError::LimitExceeded {
                what: "keyframes per track",
                limit: MAX_KEYFRAMES_PER_TRACK,
                actual: track.keyframes.len(),
            });
        }
        total_keyframes = total_keyframes.saturating_add(track.keyframes.len());
        if total_keyframes > MAX_TOTAL_KEYFRAMES {
            return Err(AnimError::LimitExceeded {
                what: "total keyframes",
                limit: MAX_TOTAL_KEYFRAMES,
                actual: total_keyframes,
            });
        }
        let first_kind = std::mem::discriminant(&first_key.value);
        let mut previous_time: Option<u64> = None;
        for (index, key) in track.keyframes.iter().enumerate() {
            if key.time_ns > duration_ns {
                return Err(AnimError::InvalidKeyTime {
                    target: target.clone(),
                    index,
                    time_ns: key.time_ns,
                    reason: "keyframe time is beyond the clip duration",
                });
            }
            if let Some(previous) = previous_time {
                if key.time_ns <= previous {
                    return Err(AnimError::InvalidKeyTime {
                        target: target.clone(),
                        index,
                        time_ns: key.time_ns,
                        reason: "keyframe times must be strictly increasing",
                    });
                }
            }
            previous_time = Some(key.time_ns);
            if std::mem::discriminant(&key.value) != first_kind {
                return Err(AnimError::MixedValueTypes {
                    target: target.clone(),
                    index,
                });
            }
            check_keyframe_value(&target.property, &key.value).map_err(|reason| {
                AnimError::InvalidValue {
                    target: target.clone(),
                    index,
                    reason,
                }
            })?;
        }
    }
    Ok(())
}

/// A validated, deterministic keyframe animation clip.
///
/// Construction through [`AnimationClip::new`] (or the text codec) validates
/// all invariants and stores tracks sorted by [`TrackTarget`], so two clips
/// with the same content are equal regardless of the order tracks were given
/// in. Markers keep their validated `(time_ns, name)` order.
///
/// Tracks and markers may both be empty. Markers may share a time when their
/// names are distinct and ascending.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AnimationClip {
    name: String,
    duration_ns: u64,
    tracks: Vec<Track>,
    markers: Vec<Marker>,
}

impl AnimationClip {
    /// Validates the parts and builds a clip with tracks sorted by target.
    ///
    /// # Errors
    ///
    /// Returns an [`AnimError`] when the name, duration, markers, tracks,
    /// keyframes, values or limits violate the clip rules. Nothing is returned
    /// on failure.
    pub fn new(
        name: impl Into<String>,
        duration_ns: u64,
        mut tracks: Vec<Track>,
        markers: Vec<Marker>,
    ) -> Result<Self, AnimError> {
        let name = name.into();
        validate_parts(&name, duration_ns, &tracks, &markers)?;
        tracks.sort_by(|left, right| left.target.cmp(&right.target));
        Ok(Self {
            name,
            duration_ns,
            tracks,
            markers,
        })
    }

    /// Re-checks every clip invariant.
    ///
    /// Clips obtained from this crate's constructors and codecs already satisfy
    /// all rules; this method exists for callers that want to assert it.
    pub fn validate(&self) -> Result<(), AnimError> {
        validate_parts(&self.name, self.duration_ns, &self.tracks, &self.markers)
    }

    /// The clip name (1 to [`MAX_NAME_BYTES`] bytes, no control characters).
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The clip duration in nanoseconds (`1..=MAX_DURATION_NS`).
    #[must_use]
    pub fn duration_ns(&self) -> u64 {
        self.duration_ns
    }

    /// Tracks in canonical target order.
    #[must_use]
    pub fn tracks(&self) -> &[Track] {
        &self.tracks
    }

    /// Markers in strictly increasing `(time_ns, name)` order.
    #[must_use]
    pub fn markers(&self) -> &[Marker] {
        &self.markers
    }

    /// Looks up one track by target.
    #[must_use]
    pub fn track(&self, entity: EntityId, property: &TrackProperty) -> Option<&Track> {
        let target = TrackTarget::new(entity, property.clone());
        self.tracks
            .binary_search_by(|track| track.target.cmp(&target))
            .ok()
            .map(|index| &self.tracks[index])
    }

    /// Sorted, de-duplicated entities referenced by at least one track.
    #[must_use]
    pub fn entities(&self) -> Vec<EntityId> {
        let mut entities: BTreeSet<EntityId> = BTreeSet::new();
        for track in &self.tracks {
            entities.insert(track.target.entity);
        }
        entities.into_iter().collect()
    }

    /// Samples every track at clip-local `time_ns`, clamped to
    /// `[0, duration_ns]`.
    ///
    /// The result holds one entry per track keyed by its target. Times before
    /// the first key return the first key's value; times after the last key
    /// return the last key's value; a time exactly on a key returns that key's
    /// value unchanged.
    pub fn evaluate(&self, time_ns: u64) -> Result<ClipPose, AnimError> {
        sample_pose_at(self, time_ns.min(self.duration_ns))
    }

    /// Maps `time_ns` through `loop_mode` (see [`LoopMode::map_time`]) and then
    /// evaluates the pose at the mapped clip time.
    pub fn sample(&self, time_ns: u64, loop_mode: LoopMode) -> Result<ClipPose, AnimError> {
        let mapped = loop_mode.map_time(time_ns, self.duration_ns);
        self.evaluate(mapped)
    }

    /// Samples the clip at `time_ns` under `loop_mode` and applies the pose to
    /// `scene` atomically (see [`apply_pose`]).
    pub fn apply_sample(
        &self,
        scene: &mut Scene,
        time_ns: u64,
        loop_mode: LoopMode,
    ) -> Result<ApplyReport, AnimError> {
        let pose = self.sample(time_ns, loop_mode)?;
        apply_pose(scene, &pose)
    }
}
