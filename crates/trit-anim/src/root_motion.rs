//! Root motion: extraction of root translation/rotation tracks from clips,
//! deterministic sampling of root deltas, accumulation and atomic application
//! to scene entities.
//!
//! # Model
//!
//! A [`RootMotionConfig`] selects the root entity and which of its local
//! transform tracks are considered root motion:
//!
//! - `extract_translation` (default `true`) selects the root entity's
//!   `Translation` track;
//! - `extract_rotation` (default `true`) selects the root entity's `Rotation`
//!   track;
//! - `keep_in_place` (default `false`) controls what
//!   [`extract_root_motion`] does with the selected tracks in the returned
//!   clip: with `false` they are removed so the returned clip animates the
//!   root in place; with `true` the root tracks are kept in place in the
//!   returned clip (which then equals the input clip). Only tracks that are
//!   selected by `extract_translation`/`extract_rotation` are ever removed;
//!   the root entity's `Scale` and `Component` tracks, every track of every
//!   other entity, the clip name, duration and markers are always preserved.
//!
//! Sampling is always done on the original clip and is independent of
//! `keep_in_place`. [`sample_root_motion`] returns the delta of the root pose
//! at `time_ns` relative to clip time `0`; [`sample_root_motion_between`]
//! returns the delta between two arbitrary raw times. Both map raw times
//! through [`LoopMode::map_time`] first.
//!
//! A clip that has no selected root track is not an error: extraction returns
//! an equivalent clip and sampling yields the identity component (`[0, 0, 0]`
//! translation delta or identity rotation) for the missing track.
//!
//! # Delta arithmetic
//!
//! - Translation delta: per-axis `i64` difference `to - from`, saturating at
//!   `i64::MIN`/`i64::MAX` instead of overflowing.
//! - Rotation delta: `q(to) * q(from)⁻¹` in `f64`, normalized, sign-canonical
//!   to the shortest arc (`w > 0`; when `w == 0` the first non-zero vector
//!   component is positive) and quantized back to a unit Q30 quaternion.
//! - [`RootMotionAccumulator`] adds translation deltas with saturating
//!   addition and composes rotation deltas by left multiplication
//!   (`rotation = delta * rotation`, matching `q(t) * q(0)⁻¹` composition),
//!   normalized and sign-canonicalized to the shortest arc.
//! - [`apply_root_motion`] applies a delta to the entity's **local**
//!   [`Transform`] in its parent space: translations add with saturating
//!   addition, rotations compose as `delta * current` (normalized to a unit
//!   Q30 quaternion, keeping the sign of the closest representation) and the
//!   scale is preserved unchanged.
//!
//! # Failure semantics
//!
//! [`apply_root_motion`] returns [`AnimError::Scene`] wrapping
//! [`trit_scene::SceneError::EntityNotFound`] when the entity does not exist
//! in the scene, and [`AnimError::InvalidRootMotion`] when the delta rotation
//! is not unit within the scene tolerance. Nothing is mutated on either
//! failure. If the scene write itself fails (for example because of a
//! component limit), the scene is restored from a full backup (entities,
//! components, hierarchy, queued events and counters) before the error is
//! returned, so application is all-or-nothing.

use trit_scene::{EntityId, Scene, Transform, Q30_ONE};

use crate::clip::{quaternion_is_unit, AnimationClip, Track, TrackProperty};
use crate::error::AnimError;
use crate::eval::{quat_normalize, quat_quantize, quat_scale, ClipPose, LoopMode};

/// One root motion delta: a translation in millimetres and a rotation delta as
/// a unit Q30 quaternion `[x, y, z, w]`.
///
/// The identity delta is `translation_delta_mm == [0, 0, 0]` and
/// `rotation_delta_q30 == [0, 0, 0, Q30_ONE]`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RootMotionSample {
    /// Translation difference in millimetres.
    pub translation_delta_mm: [i64; 3],
    /// Rotation difference as a unit quaternion in Q30.
    pub rotation_delta_q30: [i32; 4],
}

impl RootMotionSample {
    /// The identity delta: zero translation and identity rotation.
    #[must_use]
    pub const fn identity() -> Self {
        Self {
            translation_delta_mm: [0, 0, 0],
            rotation_delta_q30: [0, 0, 0, Q30_ONE],
        }
    }

    /// Whether this delta is the identity: zero translation and a rotation
    /// equal to the identity quaternion (`[0, 0, 0, Q30_ONE]` or its negated
    /// representation `[0, 0, 0, -Q30_ONE]`).
    #[must_use]
    pub fn is_identity(&self) -> bool {
        self.translation_delta_mm == [0, 0, 0]
            && self.rotation_delta_q30[0] == 0
            && self.rotation_delta_q30[1] == 0
            && self.rotation_delta_q30[2] == 0
            && (self.rotation_delta_q30[3] == Q30_ONE || self.rotation_delta_q30[3] == -Q30_ONE)
    }
}

impl Default for RootMotionSample {
    fn default() -> Self {
        Self::identity()
    }
}

/// Configuration of root motion extraction and sampling.
///
/// `new(root_entity)` enables both translation and rotation extraction and
/// leaves the extracted tracks removed (`keep_in_place == false`). See the
/// module documentation for the exact meaning of every flag.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RootMotionConfig {
    /// Entity whose local `Translation`/`Rotation` tracks are root motion;
    /// must be non-zero.
    pub root_entity: EntityId,
    /// Whether the root entity's `Translation` track is extracted and
    /// sampled.
    pub extract_translation: bool,
    /// Whether the root entity's `Rotation` track is extracted and sampled.
    pub extract_rotation: bool,
    /// When `true`, [`extract_root_motion`] keeps the selected root tracks in
    /// place in the returned clip instead of removing them.
    pub keep_in_place: bool,
}

impl RootMotionConfig {
    /// Builds a configuration extracting both translation and rotation and
    /// removing the extracted tracks from the clip returned by
    /// [`extract_root_motion`].
    #[must_use]
    pub fn new(root_entity: EntityId) -> Self {
        Self {
            root_entity,
            extract_translation: true,
            extract_rotation: true,
            keep_in_place: false,
        }
    }

    /// Returns this configuration with `extract_translation` set.
    #[must_use]
    pub fn with_extract_translation(mut self, extract_translation: bool) -> Self {
        self.extract_translation = extract_translation;
        self
    }

    /// Returns this configuration with `extract_rotation` set.
    #[must_use]
    pub fn with_extract_rotation(mut self, extract_rotation: bool) -> Self {
        self.extract_rotation = extract_rotation;
        self
    }

    /// Returns this configuration with `keep_in_place` set.
    #[must_use]
    pub fn with_keep_in_place(mut self, keep_in_place: bool) -> Self {
        self.keep_in_place = keep_in_place;
        self
    }

    fn validate(&self) -> Result<(), AnimError> {
        if !self.root_entity.is_valid() {
            return Err(AnimError::InvalidRootMotion(
                "root_entity must be non-zero".to_owned(),
            ));
        }
        Ok(())
    }
}

/// Produces the in-place clip for `clip` under `config`.
///
/// The returned clip keeps the input's name, duration and markers. Every
/// track is preserved except the root entity's `Translation` track when
/// `extract_translation && !keep_in_place` and the root entity's `Rotation`
/// track when `extract_rotation && !keep_in_place`. In particular the root's
/// `Scale` and component tracks and all tracks of other entities are never
/// touched. With `keep_in_place == true` (or when both extract flags are
/// `false`) the result equals the input clip. A clip without root tracks is
/// not an error: the result is an equivalent clip.
///
/// # Errors
///
/// - [`AnimError::InvalidRootMotion`]: `root_entity` is zero.
/// - Any clip validation error from rebuilding the clip (defensive; validated
///   clips cannot trigger it).
pub fn extract_root_motion(
    clip: &AnimationClip,
    config: &RootMotionConfig,
) -> Result<AnimationClip, AnimError> {
    config.validate()?;
    clip.validate()?;
    let mut tracks: Vec<Track> = Vec::with_capacity(clip.tracks().len());
    for track in clip.tracks() {
        let selected = track.target.entity == config.root_entity
            && ((config.extract_translation
                && track.target.property == TrackProperty::Translation)
                || (config.extract_rotation && track.target.property == TrackProperty::Rotation));
        if selected && !config.keep_in_place {
            continue;
        }
        tracks.push(track.clone());
    }
    AnimationClip::new(
        clip.name(),
        clip.duration_ns(),
        tracks,
        clip.markers().to_vec(),
    )
}

/// Samples the root motion delta of `clip` at raw `time_ns` relative to clip
/// time `0`.
///
/// `time_ns` is mapped through `loop_mode.map_time(time_ns, duration_ns)`
/// first, so `Loop` wraps and `PingPong` reflects. The result is
/// `sample_root_motion_between(clip, config, 0, time_ns, loop_mode)`.
///
/// # Errors
///
/// - [`AnimError::InvalidRootMotion`]: `root_entity` is zero or a root
///   rotation track holds a quaternion outside the unit tolerance.
/// - Sampling errors from [`AnimationClip::evaluate`].
pub fn sample_root_motion(
    clip: &AnimationClip,
    config: &RootMotionConfig,
    time_ns: u64,
    loop_mode: LoopMode,
) -> Result<RootMotionSample, AnimError> {
    sample_root_motion_between(clip, config, 0, time_ns, loop_mode)
}

/// Samples the root motion delta between two raw times of `clip`.
///
/// Both raw times are mapped through `loop_mode.map_time(time_ns,
/// duration_ns)` before evaluation, and the delta is the pose at the mapped
/// `to_time_ns` relative to the pose at the mapped `from_time_ns`:
///
/// - translation: `to - from` per axis with saturating `i64` arithmetic;
/// - rotation: `q(to) * q(from)⁻¹`, normalized and sign-canonicalized to the
///   shortest arc, quantized to Q30.
///
/// Components disabled in `config` (or missing a root track in `clip`) yield
/// the identity value. Because the deltas telescope, feeding per-step deltas
/// of successive raw times into a [`RootMotionAccumulator`] reproduces
/// `sample_root_motion` at the end time, also across `Loop` wraps and
/// `PingPong` reflections.
///
/// # Errors
///
/// - [`AnimError::InvalidRootMotion`]: `root_entity` is zero, a root rotation
///   value is not unit, or the composed delta quaternion is not unit.
/// - Sampling errors from [`AnimationClip::evaluate`].
pub fn sample_root_motion_between(
    clip: &AnimationClip,
    config: &RootMotionConfig,
    from_time_ns: u64,
    to_time_ns: u64,
    loop_mode: LoopMode,
) -> Result<RootMotionSample, AnimError> {
    config.validate()?;
    let duration = clip.duration_ns();
    let from = clip.evaluate(loop_mode.map_time(from_time_ns, duration))?;
    let to = clip.evaluate(loop_mode.map_time(to_time_ns, duration))?;
    root_motion_between_poses(&from, &to, config)
}

fn root_motion_between_poses(
    from: &ClipPose,
    to: &ClipPose,
    config: &RootMotionConfig,
) -> Result<RootMotionSample, AnimError> {
    let mut delta = RootMotionSample::identity();
    if config.extract_translation {
        let before = from
            .get(config.root_entity, &TrackProperty::Translation)
            .and_then(|value| value.as_vec3i());
        let after = to
            .get(config.root_entity, &TrackProperty::Translation)
            .and_then(|value| value.as_vec3i());
        if let (Some(before), Some(after)) = (before, after) {
            let mut translation = [0i64; 3];
            for ((slot, &start), &end) in
                translation.iter_mut().zip(before.iter()).zip(after.iter())
            {
                *slot = end.saturating_sub(start);
            }
            delta.translation_delta_mm = translation;
        }
    }
    if config.extract_rotation {
        let before = from
            .get(config.root_entity, &TrackProperty::Rotation)
            .and_then(|value| value.as_quat_q30());
        let after = to
            .get(config.root_entity, &TrackProperty::Rotation)
            .and_then(|value| value.as_quat_q30());
        if let (Some(before), Some(after)) = (before, after) {
            delta.rotation_delta_q30 = quat_delta_q30(before, after)?;
        }
    }
    Ok(delta)
}

fn validate_sample(sample: &RootMotionSample) -> Result<(), AnimError> {
    if !quaternion_is_unit(sample.rotation_delta_q30) {
        return Err(AnimError::InvalidRootMotion(format!(
            "rotation delta {:?} is not unit within the scene tolerance",
            sample.rotation_delta_q30
        )));
    }
    Ok(())
}

fn checked_delta_quat(q: [i32; 4], what: &str) -> Result<[i32; 4], AnimError> {
    if quaternion_is_unit(q) {
        Ok(q)
    } else {
        Err(AnimError::InvalidRootMotion(format!(
            "{what} quaternion {q:?} violates the unit norm tolerance"
        )))
    }
}

/// Makes a unit quaternion representation canonical for the shortest arc:
/// `w > 0`, or `w == 0` with the first non-zero vector component positive.
fn canonicalize_sign(q: [i32; 4]) -> [i32; 4] {
    let negative = q[3] < 0
        || (q[3] == 0
            && q[..3]
                .iter()
                .copied()
                .find(|&component| component != 0)
                .is_some_and(|component| component < 0));
    if negative {
        q.map(|component| component.saturating_neg())
    } else {
        q
    }
}

/// Quaternion delta `to * from⁻¹`, normalized and canonicalized to the
/// shortest arc.
fn quat_delta_q30(from: [i32; 4], to: [i32; 4]) -> Result<[i32; 4], AnimError> {
    if !quaternion_is_unit(from) || !quaternion_is_unit(to) {
        return Err(AnimError::InvalidRootMotion(
            "root rotation quaternion is not unit within the scene tolerance".to_owned(),
        ));
    }
    if from == to {
        return Ok([0, 0, 0, Q30_ONE]);
    }
    let start = quat_normalize(quat_scale(from));
    let end = quat_normalize(quat_scale(to));
    let inverse = [-start[0], -start[1], -start[2], start[3]];
    let [tx, ty, tz, tw] = end;
    let [ix, iy, iz, iw] = inverse;
    let product = [
        tw * ix + tx * iw + ty * iz - tz * iy,
        tw * iy - tx * iz + ty * iw + tz * ix,
        tw * iz + tx * iy - ty * ix + tz * iw,
        tw * iw - tx * ix - ty * iy - tz * iz,
    ];
    let normalized = quat_normalize(product);
    let quantized = canonicalize_sign(quat_quantize(normalized));
    checked_delta_quat(quantized, "rotation delta")
}

/// Composes two Q30 rotations as `left * right`, normalized to a unit Q30
/// quaternion without changing the representation sign.
fn compose_rotation_q30(left: [i32; 4], right: [i32; 4]) -> Result<[i32; 4], AnimError> {
    let a = quat_normalize(quat_scale(left));
    let b = quat_normalize(quat_scale(right));
    let [lx, ly, lz, lw] = a;
    let [rx, ry, rz, rw] = b;
    let product = [
        lw * rx + lx * rw + ly * rz - lz * ry,
        lw * ry - lx * rz + ly * rw + lz * rx,
        lw * rz + lx * ry - ly * rx + lz * rw,
        lw * rw - lx * rx - ly * ry - lz * rz,
    ];
    let quantized = quat_quantize(quat_normalize(product));
    checked_delta_quat(quantized, "composed rotation")
}

/// Accumulates root motion deltas into one composed delta.
///
/// Translation accumulates per axis with saturating `i64` addition. Rotation
/// deltas are left-multiplied (`rotation = delta * rotation`, the composition
/// matching `q(t) * q(0)⁻¹`) and canonicalized to the shortest arc. The
/// accumulator starts at the identity delta and can be reset with
/// [`RootMotionAccumulator::reset`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RootMotionAccumulator {
    translation_mm: [i64; 3],
    rotation_q30: [i32; 4],
}

impl Default for RootMotionAccumulator {
    fn default() -> Self {
        Self::new()
    }
}

impl RootMotionAccumulator {
    /// Creates an accumulator holding the identity delta.
    #[must_use]
    pub fn new() -> Self {
        Self {
            translation_mm: [0, 0, 0],
            rotation_q30: [0, 0, 0, Q30_ONE],
        }
    }

    /// Accumulated translation in millimetres.
    #[must_use]
    pub fn translation_mm(&self) -> [i64; 3] {
        self.translation_mm
    }

    /// Accumulated rotation as a unit Q30 quaternion.
    #[must_use]
    pub fn rotation_q30(&self) -> [i32; 4] {
        self.rotation_q30
    }

    /// The accumulated delta as a [`RootMotionSample`].
    #[must_use]
    pub fn sample(&self) -> RootMotionSample {
        RootMotionSample {
            translation_delta_mm: self.translation_mm,
            rotation_delta_q30: self.rotation_q30,
        }
    }

    /// Resets the accumulator to the identity delta.
    pub fn reset(&mut self) {
        *self = Self::new();
    }

    /// Folds `delta` into the accumulated total.
    ///
    /// `delta.rotation_delta_q30` must be unit within the scene tolerance;
    /// otherwise [`AnimError::InvalidRootMotion`] is returned and the
    /// accumulator stays unchanged. An identity delta is a no-op.
    pub fn accumulate(&mut self, delta: &RootMotionSample) -> Result<(), AnimError> {
        validate_sample(delta)?;
        if delta.is_identity() {
            return Ok(());
        }
        let mut translation = [0i64; 3];
        for ((slot, &current), &step) in translation
            .iter_mut()
            .zip(self.translation_mm.iter())
            .zip(delta.translation_delta_mm.iter())
        {
            *slot = current.saturating_add(step);
        }
        let rotation = canonicalize_sign(compose_rotation_q30(
            delta.rotation_delta_q30,
            self.rotation_q30,
        )?);
        self.translation_mm = translation;
        self.rotation_q30 = rotation;
        Ok(())
    }
}

/// What one [`apply_root_motion`] call did: the entity and its local
/// transform before and after the applied delta.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SceneRootMotionReport {
    /// The entity whose local transform was updated.
    pub entity: EntityId,
    /// Local transform before applying the delta.
    pub previous: Transform,
    /// Local transform after applying the delta.
    pub applied: Transform,
}

/// Applies a root motion delta to `entity`'s local [`Transform`] in `scene`,
/// atomically.
///
/// # Semantics
///
/// - The entity must exist in `scene`; a missing entity returns
///   [`AnimError::Scene`] wrapping
///   [`trit_scene::SceneError::EntityNotFound`] and leaves the scene
///   unchanged.
/// - `delta.rotation_delta_q30` must be unit within the scene tolerance;
///   otherwise [`AnimError::InvalidRootMotion`] is returned and the scene is
///   unchanged.
/// - The delta is applied to the **local** transform (parent space, not the
///   composed world transform): `translation_mm` adds per axis with saturating
///   `i64` addition, `rotation_q30` becomes `delta * current` normalized and
///   quantized to a unit Q30 quaternion, and `scale_q16` is preserved. A
///   missing `transform` component starts from the identity transform. The
///   identity delta leaves the transform untouched.
/// - The merged transform is validated before any write; if `set_transform`
///   fails (for example a component-limit violation), the scene is restored
///   from a full backup (entities, components, hierarchy, queued events and
///   counters) before the error is returned.
pub fn apply_root_motion(
    scene: &mut Scene,
    entity: EntityId,
    delta: &RootMotionSample,
) -> Result<SceneRootMotionReport, AnimError> {
    validate_sample(delta)?;
    let previous = scene.transform(entity)?;
    if delta.is_identity() {
        return Ok(SceneRootMotionReport {
            entity,
            previous,
            applied: previous,
        });
    }
    let mut applied = previous;
    for ((slot, &current), &step) in applied
        .translation_mm
        .iter_mut()
        .zip(previous.translation_mm.iter())
        .zip(delta.translation_delta_mm.iter())
    {
        *slot = current.saturating_add(step);
    }
    applied.rotation_q30 = compose_rotation_q30(delta.rotation_delta_q30, previous.rotation_q30)?;
    applied.scale_q16 = previous.scale_q16;
    applied.validate()?;
    let backup = scene.clone();
    if let Err(error) = scene.set_transform(entity, applied) {
        *scene = backup;
        return Err(AnimError::Scene(error));
    }
    Ok(SceneRootMotionReport {
        entity,
        previous,
        applied,
    })
}
