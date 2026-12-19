//! Atomic application of sampled poses to a generic scene.
//!
//! A pose is applied in two phases. First every entry is checked and merged
//! into a per-entity plan: `Translation`, `Rotation` and `Scale` entries for
//! one entity are merged on top of that entity's current local transform (only
//! the covered components are replaced) and `Component(name)` entries become
//! `ComponentValue`s. Missing entities are skipped and reported. Only when the
//! whole plan is valid is the scene mutated; the scene is backed up first and
//! restored verbatim (including queued events and counters) if any scene write
//! fails, so application is all-or-nothing.

use std::collections::{BTreeMap, BTreeSet};

use trit_scene::{
    validate_component_name, ComponentValue, EntityId, Scene, Transform, COMPONENT_TRANSFORM,
};

use crate::clip::{quaternion_is_unit, KeyframeValue, TrackProperty, TrackTarget};
use crate::error::AnimError;
use crate::eval::ClipPose;

/// What one [`crate::apply_pose`] call did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ApplyReport {
    /// Number of pose entries applied to entities that exist in the scene.
    pub applied_tracks: usize,
    /// Number of distinct entities that were modified.
    pub applied_entities: usize,
    /// Entities referenced by the pose but missing from the scene, in
    /// ascending order and without duplicates.
    pub missing_entities: Vec<EntityId>,
}

#[derive(Default)]
struct EntityPlan {
    transform: Option<Transform>,
    components: Vec<(String, ComponentValue)>,
}

fn mismatch(target: &TrackTarget, reason: impl Into<String>) -> AnimError {
    AnimError::PoseMismatch {
        target: target.clone(),
        reason: reason.into(),
    }
}

fn transform_plan<'a>(
    scene: &Scene,
    plans: &'a mut BTreeMap<EntityId, EntityPlan>,
    entity: EntityId,
) -> Result<&'a mut Transform, AnimError> {
    let plan = plans.entry(entity).or_default();
    if plan.transform.is_none() {
        plan.transform = Some(scene.transform(entity)?);
    }
    plan.transform
        .as_mut()
        .ok_or_else(|| AnimError::Invariant("transform plan entry is missing".to_owned()))
}

fn component_value_from_keyframe(
    value: &KeyframeValue,
    target: &TrackTarget,
) -> Result<ComponentValue, AnimError> {
    match value {
        KeyframeValue::Vec3i(vector) => Ok(ComponentValue::Vec3i(*vector)),
        KeyframeValue::Float(number) => {
            if number.is_finite() {
                Ok(ComponentValue::Float(*number))
            } else {
                Err(mismatch(target, "float keyframe value must be finite"))
            }
        }
        KeyframeValue::Int(number) => Ok(ComponentValue::Int(*number)),
        KeyframeValue::Bool(flag) => Ok(ComponentValue::Bool(*flag)),
        KeyframeValue::Text(text) => Ok(ComponentValue::Text(text.clone())),
        KeyframeValue::QuatQ30(_) | KeyframeValue::ScaleQ16(_) => Err(mismatch(
            target,
            format!("component tracks cannot store {} keyframes", value.kind()),
        )),
    }
}

/// Applies a sampled pose to `scene`, atomically.
///
/// # Semantics
///
/// - Entries are processed in ascending [`TrackTarget`] order.
/// - Targets whose entity is not in the scene are skipped and listed once in
///   [`ApplyReport::missing_entities`] (ascending). This lets a clip keep
///   playing while entities are spawned later or have been despawned.
/// - `Translation`, `Rotation` and `Scale` entries for one entity are merged
///   into a single final [`Transform`] based on `scene.transform(entity)`:
///   only the covered components are replaced, uncovered components (and an
///   absent `transform` component's identity defaults) are preserved. The
///   merged transform is validated before anything is written, and stored with
///   one `set_transform` call.
/// - `Component(name)` entries are stored with `scene.set_component`, one call
///   per entry; `Vec3i`, `Float`, `Int`, `Bool` and `Text` keyframes map to the
///   matching [`ComponentValue`] variant.
/// - If any scene write fails (for example a component-limit error), the scene
///   is restored from a backup taken before the first write, including its
///   entity table, next id, queued events and dropped-event counter, and the
///   error is returned.
///
/// An empty pose is a no-op returning the default report.
pub fn apply_pose(scene: &mut Scene, pose: &ClipPose) -> Result<ApplyReport, AnimError> {
    let mut missing: BTreeSet<EntityId> = BTreeSet::new();
    let mut plans: BTreeMap<EntityId, EntityPlan> = BTreeMap::new();
    let mut applied_tracks = 0usize;

    for (target, value) in pose.values() {
        let entity = target.entity;
        if !scene.contains(entity) {
            missing.insert(entity);
            continue;
        }
        match &target.property {
            TrackProperty::Translation => {
                let KeyframeValue::Vec3i(translation) = value else {
                    return Err(mismatch(
                        target,
                        format!("translation requires Vec3i, found {}", value.kind()),
                    ));
                };
                transform_plan(scene, &mut plans, entity)?.translation_mm = *translation;
            }
            TrackProperty::Rotation => {
                let KeyframeValue::QuatQ30(rotation) = value else {
                    return Err(mismatch(
                        target,
                        format!("rotation requires QuatQ30, found {}", value.kind()),
                    ));
                };
                if !quaternion_is_unit(*rotation) {
                    return Err(mismatch(
                        target,
                        "rotation quaternion is not unit within the scene tolerance",
                    ));
                }
                transform_plan(scene, &mut plans, entity)?.rotation_q30 = *rotation;
            }
            TrackProperty::Scale => {
                let KeyframeValue::ScaleQ16(scale) = value else {
                    return Err(mismatch(
                        target,
                        format!("scale requires ScaleQ16, found {}", value.kind()),
                    ));
                };
                if let Some((axis, &entry)) = scale.iter().enumerate().find(|(_, &e)| e <= 0) {
                    return Err(mismatch(
                        target,
                        format!("scale axis {axis} must be strictly positive, got {entry}"),
                    ));
                }
                transform_plan(scene, &mut plans, entity)?.scale_q16 = *scale;
            }
            TrackProperty::Component(name) => {
                validate_component_name(name)
                    .map_err(|_| mismatch(target, format!("invalid component name {name:?}")))?;
                if name == COMPONENT_TRANSFORM {
                    return Err(mismatch(
                        target,
                        "the reserved `transform` component cannot be animated as a component track",
                    ));
                }
                let component = component_value_from_keyframe(value, target)?;
                component.validate().map_err(|error| {
                    mismatch(target, format!("invalid component value: {error}"))
                })?;
                let plan = plans.entry(entity).or_default();
                plan.components.push((name.clone(), component));
            }
        }
        applied_tracks += 1;
    }

    // Validate every planned transform before touching the scene.
    for plan in plans.values() {
        if let Some(transform) = &plan.transform {
            transform.validate()?;
        }
    }

    if !plans.is_empty() {
        let backup = scene.clone();
        let outcome = (|| -> Result<(), AnimError> {
            for (entity, plan) in &plans {
                if let Some(transform) = &plan.transform {
                    scene.set_transform(*entity, *transform)?;
                }
                for (name, value) in &plan.components {
                    scene.set_component(*entity, name, value.clone())?;
                }
            }
            Ok(())
        })();
        if let Err(error) = outcome {
            *scene = backup;
            return Err(error);
        }
    }

    Ok(ApplyReport {
        applied_tracks,
        applied_entities: plans.len(),
        missing_entities: missing.into_iter().collect(),
    })
}
