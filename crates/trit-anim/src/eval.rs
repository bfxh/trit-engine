//! Time mapping, easing curves, sampling, interpolation and pose blending.
//!
//! Everything here is pure and deterministic. Integer tracks interpolate in
//! `f64` as `a + (b - a) * eased` and round to nearest with ties away from
//! zero, then clamp to the interval between the two endpoint values so results
//! can neither overflow `i64` nor leave the range spanned by the keys. Scale
//! results are additionally clamped to at least `1` and floats are computed as
//! the overflow-free convex combination `a * (1 - f) + b * f` and canonicalize
//! `-0.0` to `+0.0`.

use std::collections::BTreeMap;

use trit_scene::{EntityId, Q30_ONE};

use crate::clip::{
    quaternion_is_unit, AnimationClip, Interpolation, KeyframeValue, Track, TrackProperty,
    TrackTarget,
};
use crate::error::AnimError;

/// How playback time is mapped onto the clip's `[0, duration]` range.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LoopMode {
    /// Clamp time to `[0, duration]`; the clip finishes at the end.
    Once,
    /// Wrap around with `time % duration`; the duration boundary maps to `0`.
    Loop,
    /// Triangle wave with period `2 * duration`: forward, then backward, then
    /// forward again.
    PingPong,
}

impl LoopMode {
    /// Maps a non-negative `time_ns` to a clip time in `[0, duration_ns]`.
    ///
    /// - `Once`: `min(time_ns, duration_ns)`.
    /// - `Loop`: `time_ns % duration_ns` (a time on a duration boundary maps to
    ///   `0`).
    /// - `PingPong`: let `m = time_ns % (2 * duration_ns)`; the result is `m`
    ///   when `m <= duration_ns` and `2 * duration_ns - m` otherwise. Times
    ///   `0`, `duration`, `2 * duration` map to `0`, `duration`, `0`.
    ///
    /// A zero duration defensively maps to `0`.
    #[must_use]
    pub fn map_time(self, time_ns: u64, duration_ns: u64) -> u64 {
        if duration_ns == 0 {
            return 0;
        }
        match self {
            Self::Once => time_ns.min(duration_ns),
            Self::Loop => time_ns % duration_ns,
            Self::PingPong => {
                let duration = u128::from(duration_ns);
                let period = 2 * duration;
                let phase = u128::from(time_ns) % period;
                let mapped = if phase <= duration {
                    phase
                } else {
                    period - phase
                };
                u64::try_from(mapped).unwrap_or(duration_ns)
            }
        }
    }

    /// Canonical text token (`once`, `loop`, `pingpong`).
    pub(crate) fn token(self) -> &'static str {
        match self {
            Self::Once => "once",
            Self::Loop => "loop",
            Self::PingPong => "pingpong",
        }
    }

    /// Parses a canonical text token.
    pub(crate) fn from_token(token: &str) -> Option<Self> {
        match token {
            "once" => Some(Self::Once),
            "loop" => Some(Self::Loop),
            "pingpong" => Some(Self::PingPong),
            _ => None,
        }
    }
}

impl Interpolation {
    /// Applies the easing curve to normalized progress `t`, clamped to
    /// `[0, 1]`.
    ///
    /// - `Step`: `0` for `t < 1` and `1` at `t == 1` (holds the left value).
    /// - `Linear`: `t`.
    /// - `EaseIn`: `t^2`.
    /// - `EaseOut`: `1 - (1 - t)^2`.
    /// - `EaseInOut`: `2t^2` for `t < 0.5`, `1 - 2(1 - t)^2` otherwise.
    /// - `SmoothStep`: `t^2 * (3 - 2t)`.
    #[must_use]
    pub fn apply(self, t: f64) -> f64 {
        let t = t.clamp(0.0, 1.0);
        match self {
            Self::Step => {
                if t >= 1.0 {
                    1.0
                } else {
                    0.0
                }
            }
            Self::Linear => t,
            Self::EaseIn => t * t,
            Self::EaseOut => {
                let inverse = 1.0 - t;
                1.0 - inverse * inverse
            }
            Self::EaseInOut => {
                if t < 0.5 {
                    2.0 * t * t
                } else {
                    let inverse = 1.0 - t;
                    1.0 - 2.0 * inverse * inverse
                }
            }
            Self::SmoothStep => t * t * (3.0 - 2.0 * t),
        }
    }

    /// Canonical text token for the interpolation.
    pub(crate) fn token(self) -> &'static str {
        match self {
            Self::Step => "step",
            Self::Linear => "linear",
            Self::EaseIn => "easein",
            Self::EaseOut => "easeout",
            Self::EaseInOut => "easeinout",
            Self::SmoothStep => "smoothstep",
        }
    }

    /// Parses a canonical text token.
    pub(crate) fn from_token(token: &str) -> Option<Self> {
        match token {
            "step" => Some(Self::Step),
            "linear" => Some(Self::Linear),
            "easein" => Some(Self::EaseIn),
            "easeout" => Some(Self::EaseOut),
            "easeinout" => Some(Self::EaseInOut),
            "smoothstep" => Some(Self::SmoothStep),
            _ => None,
        }
    }
}

/// The sampled value of every track of a clip (or of a blended player pose).
///
/// Entries are keyed by [`TrackTarget`] in ascending target order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClipPose {
    values: BTreeMap<TrackTarget, KeyframeValue>,
}

impl ClipPose {
    /// An empty pose.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub(crate) fn from_values(values: BTreeMap<TrackTarget, KeyframeValue>) -> Self {
        Self { values }
    }

    /// Looks up the sampled value for a target.
    #[must_use]
    pub fn value(&self, target: &TrackTarget) -> Option<&KeyframeValue> {
        self.values.get(target)
    }

    /// Looks up the sampled value for an entity and property.
    #[must_use]
    pub fn get(&self, entity: EntityId, property: &TrackProperty) -> Option<&KeyframeValue> {
        self.value(&TrackTarget::new(entity, property.clone()))
    }

    /// All sampled values in ascending target order.
    #[must_use]
    pub fn values(&self) -> &BTreeMap<TrackTarget, KeyframeValue> {
        &self.values
    }

    /// Iterates over sampled values in ascending target order.
    pub fn iter(&self) -> impl Iterator<Item = (&TrackTarget, &KeyframeValue)> {
        self.values.iter()
    }

    /// Number of sampled tracks.
    #[must_use]
    pub fn len(&self) -> usize {
        self.values.len()
    }

    /// Whether the pose contains no tracks.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }
}

fn lerp_i64(a: i64, b: i64, progress: f64) -> i64 {
    if a == b {
        return a;
    }
    let low = a.min(b);
    let high = a.max(b);
    let raw = (a as f64) + ((b as f64) - (a as f64)) * progress;
    let clamped = raw.clamp(low as f64, high as f64);
    // `f64::round` rounds half-way cases away from zero.
    let rounded = clamped.round() as i128;
    rounded.clamp(i128::from(low), i128::from(high)) as i64
}

fn lerp_vec3i(a: [i64; 3], b: [i64; 3], progress: f64) -> [i64; 3] {
    let mut out = [0i64; 3];
    for ((slot, &left), &right) in out.iter_mut().zip(a.iter()).zip(b.iter()) {
        *slot = lerp_i64(left, right, progress);
    }
    out
}

fn lerp_scale_q16(a: [i32; 3], b: [i32; 3], progress: f64) -> [i32; 3] {
    let mut out = [1i32; 3];
    for ((slot, &left), &right) in out.iter_mut().zip(a.iter()).zip(b.iter()) {
        let value = lerp_i64(i64::from(left), i64::from(right), progress);
        let clamped = value.clamp(1, i64::from(i32::MAX));
        *slot = i32::try_from(clamped).unwrap_or(i32::MAX);
    }
    out
}

/// Convex combination of two finite floats; never overflows and canonicalizes
/// `-0.0` to `+0.0`.
fn lerp_float(a: f64, b: f64, progress: f64) -> f64 {
    let progress = progress.clamp(0.0, 1.0);
    let value = a * (1.0 - progress) + b * progress;
    if value == 0.0 {
        0.0
    } else {
        value
    }
}

fn checked_float(value: f64) -> Result<f64, AnimError> {
    if value.is_finite() {
        Ok(if value == 0.0 { 0.0 } else { value })
    } else {
        Err(AnimError::Invariant(
            "interpolated float is not finite".to_owned(),
        ))
    }
}

pub(crate) fn quat_scale(q: [i32; 4]) -> [f64; 4] {
    let one = f64::from(Q30_ONE);
    q.map(|component| f64::from(component) / one)
}

pub(crate) fn quat_normalize(q: [f64; 4]) -> [f64; 4] {
    let norm_squared = q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3];
    let norm = norm_squared.sqrt();
    if norm > 0.0 && norm.is_finite() {
        q.map(|component| component / norm)
    } else {
        // Defensive fallback; validated inputs always have a positive norm.
        [0.0, 0.0, 0.0, 1.0]
    }
}

pub(crate) fn quat_quantize(q: [f64; 4]) -> [i32; 4] {
    let one = f64::from(Q30_ONE);
    q.map(|component| {
        let scaled = (component * one)
            .round()
            .clamp(f64::from(i32::MIN), f64::from(i32::MAX));
        scaled as i32
    })
}

/// Shortest-arc spherical linear interpolation of two Q30 unit quaternions.
///
/// Both inputs are normalized in `f64` first. If the dot product is negative
/// the second quaternion is negated so the interpolation always takes the
/// shortest arc; near-parallel inputs (`dot > 0.9995`) use normalized linear
/// interpolation instead of dividing by a vanishing `sin(theta)`. The result
/// is quantized back to Q30 and must satisfy [`quaternion_is_unit`].
pub(crate) fn quat_slerp_q30(a: [i32; 4], b: [i32; 4], progress: f64) -> [i32; 4] {
    let progress = progress.clamp(0.0, 1.0);
    let from = quat_normalize(quat_scale(a));
    let mut to = quat_normalize(quat_scale(b));
    let mut dot = from[0] * to[0] + from[1] * to[1] + from[2] * to[2] + from[3] * to[3];
    if dot < 0.0 {
        dot = -dot;
        for component in &mut to {
            *component = -*component;
        }
    }
    let blended = if dot > 0.9995 {
        let mut out = [0.0f64; 4];
        for ((slot, &left), &right) in out.iter_mut().zip(from.iter()).zip(to.iter()) {
            *slot = left * (1.0 - progress) + right * progress;
        }
        quat_normalize(out)
    } else {
        let dot = dot.min(1.0);
        let theta = dot.acos();
        let sin_theta = theta.sin();
        let weight_from = ((1.0 - progress) * theta).sin() / sin_theta;
        let weight_to = (progress * theta).sin() / sin_theta;
        let mut out = [0.0f64; 4];
        for ((slot, &left), &right) in out.iter_mut().zip(from.iter()).zip(to.iter()) {
            *slot = left * weight_from + right * weight_to;
        }
        quat_normalize(out)
    };
    quat_quantize(blended)
}

fn checked_unit_quat(q: [i32; 4]) -> Result<[i32; 4], AnimError> {
    if quaternion_is_unit(q) {
        Ok(q)
    } else {
        Err(AnimError::Invariant(format!(
            "interpolated quaternion {q:?} violates the unit norm tolerance"
        )))
    }
}

fn interpolate_keyframes(
    from: &KeyframeValue,
    to: &KeyframeValue,
    progress: f64,
    target: &TrackTarget,
) -> Result<KeyframeValue, AnimError> {
    match (from, to) {
        (KeyframeValue::Vec3i(left), KeyframeValue::Vec3i(right)) => {
            Ok(KeyframeValue::Vec3i(lerp_vec3i(*left, *right, progress)))
        }
        (KeyframeValue::ScaleQ16(left), KeyframeValue::ScaleQ16(right)) => Ok(
            KeyframeValue::ScaleQ16(lerp_scale_q16(*left, *right, progress)),
        ),
        (KeyframeValue::QuatQ30(left), KeyframeValue::QuatQ30(right)) => Ok(
            KeyframeValue::QuatQ30(checked_unit_quat(quat_slerp_q30(*left, *right, progress))?),
        ),
        (KeyframeValue::Float(left), KeyframeValue::Float(right)) => Ok(KeyframeValue::Float(
            checked_float(lerp_float(*left, *right, progress))?,
        )),
        (KeyframeValue::Int(left), KeyframeValue::Int(right)) => {
            Ok(KeyframeValue::Int(lerp_i64(*left, *right, progress)))
        }
        (KeyframeValue::Bool(left), KeyframeValue::Bool(_)) => Ok(KeyframeValue::Bool(*left)),
        (KeyframeValue::Text(left), KeyframeValue::Text(_)) => {
            Ok(KeyframeValue::Text(left.clone()))
        }
        _ => Err(AnimError::Invariant(format!(
            "cannot interpolate between {} and {} on {target}",
            from.kind(),
            to.kind()
        ))),
    }
}

fn sample_track(track: &Track, time_ns: u64) -> Result<KeyframeValue, AnimError> {
    let keys = &track.keyframes;
    let Some(first) = keys.first() else {
        return Err(AnimError::EmptyTrack(track.target.clone()));
    };
    if time_ns <= first.time_ns {
        return Ok(first.value.clone());
    }
    let Some(last) = keys.last() else {
        return Ok(first.value.clone());
    };
    if time_ns >= last.time_ns {
        return Ok(last.value.clone());
    }
    let index = match keys.binary_search_by(|key| key.time_ns.cmp(&time_ns)) {
        Ok(exact) => return Ok(keys[exact].value.clone()),
        Err(insert) => insert.saturating_sub(1),
    };
    let Some(left) = keys.get(index) else {
        return Ok(first.value.clone());
    };
    let Some(right) = keys.get(index + 1) else {
        return Ok(left.value.clone());
    };
    if matches!(left.interpolation, Interpolation::Step)
        || matches!(left.value, KeyframeValue::Bool(_) | KeyframeValue::Text(_))
    {
        return Ok(left.value.clone());
    }
    let span = right.time_ns - left.time_ns;
    if span == 0 {
        return Err(AnimError::Invariant(
            "track contains duplicate keyframe times".to_owned(),
        ));
    }
    let elapsed = time_ns - left.time_ns;
    let progress = (elapsed as f64 / span as f64).clamp(0.0, 1.0);
    let eased = left.interpolation.apply(progress);
    interpolate_keyframes(&left.value, &right.value, eased, &track.target)
}

/// Samples every track of `clip` at `time_ns` (already mapped into
/// `[0, duration_ns]`).
pub(crate) fn sample_pose_at(clip: &AnimationClip, time_ns: u64) -> Result<ClipPose, AnimError> {
    let time_ns = time_ns.min(clip.duration_ns());
    let mut values = BTreeMap::new();
    for track in clip.tracks() {
        let value = sample_track(track, time_ns)?;
        values.insert(track.target.clone(), value);
    }
    Ok(ClipPose::from_values(values))
}

fn blend_keyframe_values(
    outgoing: &KeyframeValue,
    incoming: &KeyframeValue,
    weight: f64,
) -> Result<KeyframeValue, AnimError> {
    match (outgoing, incoming) {
        (KeyframeValue::Vec3i(old), KeyframeValue::Vec3i(new)) => {
            Ok(KeyframeValue::Vec3i(lerp_vec3i(*old, *new, weight)))
        }
        (KeyframeValue::ScaleQ16(old), KeyframeValue::ScaleQ16(new)) => {
            Ok(KeyframeValue::ScaleQ16(lerp_scale_q16(*old, *new, weight)))
        }
        (KeyframeValue::QuatQ30(old), KeyframeValue::QuatQ30(new)) => Ok(KeyframeValue::QuatQ30(
            checked_unit_quat(quat_slerp_q30(*old, *new, weight))?,
        )),
        (KeyframeValue::Float(old), KeyframeValue::Float(new)) => Ok(KeyframeValue::Float(
            checked_float(lerp_float(*old, *new, weight))?,
        )),
        (KeyframeValue::Int(old), KeyframeValue::Int(new)) => {
            Ok(KeyframeValue::Int(lerp_i64(*old, *new, weight)))
        }
        (KeyframeValue::Bool(old), KeyframeValue::Bool(new)) => {
            Ok(KeyframeValue::Bool(if weight >= 0.5 { *new } else { *old }))
        }
        (KeyframeValue::Text(old), KeyframeValue::Text(new)) => {
            Ok(KeyframeValue::Text(if weight >= 0.5 {
                new.clone()
            } else {
                old.clone()
            }))
        }
        // Different value types (only possible between unrelated component
        // tracks of two clips): switch discretely at the midpoint.
        (old, new) => Ok(if weight >= 0.5 {
            new.clone()
        } else {
            old.clone()
        }),
    }
}

/// Blends an outgoing pose into an incoming pose with incoming weight
/// `weight` in `[0, 1]`.
///
/// Tracks present on both sides are blended by type: `Vec3i`, `ScaleQ16`,
/// `Float` and `Int` interpolate linearly (rounded, scale clamped positive),
/// `QuatQ30` uses shortest-arc slerp, `Bool` and `Text` switch to the incoming
/// value at `weight >= 0.5`, and mismatched component value types switch at
/// `weight >= 0.5` as well. Tracks present on only one side keep that side's
/// value at full strength for the whole fade.
pub(crate) fn blend_poses(
    outgoing: &ClipPose,
    incoming: &ClipPose,
    weight: f64,
) -> Result<ClipPose, AnimError> {
    let weight = weight.clamp(0.0, 1.0);
    let mut values = BTreeMap::new();
    for (target, old_value) in outgoing.values() {
        let value = match incoming.values().get(target) {
            Some(new_value) => blend_keyframe_values(old_value, new_value, weight)?,
            None => old_value.clone(),
        };
        values.insert(target.clone(), value);
    }
    for (target, new_value) in incoming.values() {
        if !outgoing.values().contains_key(target) {
            values.insert(target.clone(), new_value.clone());
        }
    }
    Ok(ClipPose::from_values(values))
}
