//! Hierarchical frames: Universe -> Galaxy -> StarSystem -> Planet -> Surface
//! -> LandingZone -> LocalGrid -> Part.
//!
//! M0 only models frame transforms and topology. It does not create entities,
//! physics bodies, or render objects.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use crate::error::KernelError;
use crate::id::FrameId;
use crate::math::{FrameTransform, Quat, Vec3Mm};

/// Fixed-point accumulator used by [`FrameGraph::world_transform`]:
/// 8 fractional bits (1/256 mm) in an `i128`.
pub(crate) const SUB_MILLIMETRE_BITS: u32 = 8;
pub(crate) const SUB_MILLIMETRE_SCALE: f64 = 256.0;
const SUB_MILLIMETRE_HALF: i128 = 1 << (SUB_MILLIMETRE_BITS - 1);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FrameKind {
    Universe,
    StarSystem,
    Star,
    Planet,
    Moon,
    Surface,
    LandingZone,
    LocalGrid,
    Part,
    Other,
}

impl fmt::Display for FrameKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            Self::Universe => "universe",
            Self::StarSystem => "star-system",
            Self::Star => "star",
            Self::Planet => "planet",
            Self::Moon => "moon",
            Self::Surface => "surface",
            Self::LandingZone => "landing-zone",
            Self::LocalGrid => "local-grid",
            Self::Part => "part",
            Self::Other => "other",
        };
        f.write_str(name)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Frame {
    id: FrameId,
    name: String,
    parent: Option<FrameId>,
    kind: FrameKind,
    transform: FrameTransform,
}

impl Frame {
    pub fn id(&self) -> FrameId {
        self.id
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn parent(&self) -> Option<FrameId> {
        self.parent
    }

    pub fn kind(&self) -> FrameKind {
        self.kind
    }

    pub fn transform(&self) -> FrameTransform {
        self.transform
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OriginRebase {
    pub frame: FrameId,
    pub old_origin_mm: Vec3Mm,
    pub new_origin_mm: Vec3Mm,
    /// Delta in the frame's parent coordinates. For a root frame this is world
    /// coordinates.
    pub delta_mm: Vec3Mm,
}

#[derive(Debug)]
pub struct FrameGraph {
    frames: BTreeMap<FrameId, Frame>,
    next_id: u64,
}

impl Default for FrameGraph {
    fn default() -> Self {
        Self::new()
    }
}

impl FrameGraph {
    pub fn new() -> Self {
        Self {
            frames: BTreeMap::new(),
            next_id: 1,
        }
    }

    pub fn len(&self) -> usize {
        self.frames.len()
    }

    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    pub fn get(&self, id: FrameId) -> Option<&Frame> {
        self.frames.get(&id)
    }

    pub fn iter(&self) -> impl Iterator<Item = &Frame> {
        self.frames.values()
    }

    pub fn children(&self, parent: FrameId) -> impl Iterator<Item = &Frame> {
        self.frames
            .values()
            .filter(move |frame| frame.parent == Some(parent))
    }

    pub fn add_root(
        &mut self,
        name: impl Into<String>,
        kind: FrameKind,
    ) -> Result<FrameId, KernelError> {
        let id = self.alloc_id()?;
        self.frames.insert(
            id,
            Frame {
                id,
                name: name.into(),
                parent: None,
                kind,
                transform: FrameTransform::IDENTITY,
            },
        );
        Ok(id)
    }

    pub fn add_child(
        &mut self,
        parent: FrameId,
        name: impl Into<String>,
        kind: FrameKind,
        transform: FrameTransform,
    ) -> Result<FrameId, KernelError> {
        if !self.frames.contains_key(&parent) {
            return Err(KernelError::ParentFrameNotFound(parent));
        }
        if !transform.is_finite() {
            return Err(KernelError::InvalidTransform);
        }

        let id = self.alloc_id()?;
        self.frames.insert(
            id,
            Frame {
                id,
                name: name.into(),
                parent: Some(parent),
                kind,
                transform,
            },
        );
        Ok(id)
    }

    /// Root -> target path. Used by transform composition and diagnostics.
    pub fn path(&self, frame: FrameId) -> Result<Vec<FrameId>, KernelError> {
        let mut path = Vec::new();
        let mut visited = BTreeSet::new();
        let mut cursor = Some(frame);

        while let Some(id) = cursor {
            if !visited.insert(id) {
                return Err(KernelError::FrameCycle);
            }
            let current = self.frames.get(&id).ok_or(KernelError::FrameNotFound(id))?;
            path.push(id);
            cursor = current.parent;
        }

        path.reverse();
        Ok(path)
    }

    /// Compose root -> target transforms. This is a representation query; it
    /// does not mutate the graph.
    ///
    /// Each local translation is rotated in `f64` by the accumulated rotation
    /// and accumulated in fixed-point (`1/256 mm`), then rounded to integer
    /// millimetres once at the end. Rounding every level to millimetres
    /// instead (what [`FrameTransform::compose`] does for one step) drifts by
    /// up to ~0.87 mm per rotated level — a six-level rotated chain measured
    /// ~1 mm off the exact value. Accumulating in fixed point also keeps a
    /// small local offset from being swallowed by a huge parent translation.
    pub fn world_transform(&self, frame: FrameId) -> Result<FrameTransform, KernelError> {
        let (accumulator, rotation) = self.world_translation_units(frame)?;

        let mut translation = [0_i64; 3];
        for (out, sum) in translation.iter_mut().zip(accumulator) {
            // Round half away from zero, matching `f64::round`.
            let rounded_mm = if sum >= 0 {
                (sum + SUB_MILLIMETRE_HALF) >> SUB_MILLIMETRE_BITS
            } else {
                -((-sum + SUB_MILLIMETRE_HALF) >> SUB_MILLIMETRE_BITS)
            };
            *out = i64::try_from(rounded_mm).map_err(|_| KernelError::Overflow)?;
        }

        Ok(FrameTransform::new(
            Vec3Mm::new(translation[0], translation[1], translation[2]),
            rotation,
        ))
    }

    /// World translation of `frame` in fixed-point `1/256 mm` units, before
    /// the final rounding to integer millimetres, plus the accumulated world
    /// rotation. `world_transform` rounds this to millimetres;
    /// camera-relative subtraction keeps the extra precision so two rounded
    /// positions never add up to a full millimetre of error.
    pub(crate) fn world_translation_units(
        &self,
        frame: FrameId,
    ) -> Result<([i128; 3], Quat), KernelError> {
        let mut rotation = Quat::IDENTITY;
        let mut accumulator = [0_i128; 3];

        for id in self.path(frame)? {
            let current = self.frames.get(&id).ok_or(KernelError::FrameNotFound(id))?;
            let local = current.transform;
            if !local.is_finite() {
                return Err(KernelError::InvalidTransform);
            }

            let rotated = rotation.rotate_vec3(local.translation_mm.to_f64());
            for (sum, value) in accumulator.iter_mut().zip(rotated) {
                let scaled = value * SUB_MILLIMETRE_SCALE;
                if !scaled.is_finite() {
                    return Err(KernelError::Overflow);
                }
                *sum += scaled.round() as i128;
            }
            rotation = (rotation * local.rotation).normalize();
        }

        Ok((accumulator, rotation))
    }

    /// Replace a frame's local transform (relative to its parent; for a root
    /// frame, relative to the world origin). Returns the previous transform.
    ///
    /// This is how a frame actually moves — an orbiting planet, a rotating
    /// surface — without rebuilding the graph. Non-finite input is rejected
    /// with [`KernelError::InvalidTransform`] and leaves the graph unchanged.
    pub fn set_local_transform(
        &mut self,
        frame: FrameId,
        transform: FrameTransform,
    ) -> Result<FrameTransform, KernelError> {
        if !self.frames.contains_key(&frame) {
            return Err(KernelError::FrameNotFound(frame));
        }
        if !transform.is_finite() {
            return Err(KernelError::InvalidTransform);
        }
        let normalized = FrameTransform::new(transform.translation_mm, transform.rotation);
        let slot = self
            .frames
            .get_mut(&frame)
            .ok_or(KernelError::FrameNotFound(frame))?;
        Ok(std::mem::replace(&mut slot.transform, normalized))
    }

    /// Remove a leaf frame. Frames that still have children are rejected with
    /// [`KernelError::FrameHasChildren`]; remove the subtree bottom-up. Removed
    /// ids are never reused.
    pub fn remove_frame(&mut self, frame: FrameId) -> Result<Frame, KernelError> {
        if !self.frames.contains_key(&frame) {
            return Err(KernelError::FrameNotFound(frame));
        }
        if self
            .frames
            .values()
            .any(|candidate| candidate.parent == Some(frame))
        {
            return Err(KernelError::FrameHasChildren(frame));
        }
        self.frames
            .remove(&frame)
            .ok_or(KernelError::FrameNotFound(frame))
    }

    /// Move `frame` under `new_parent`. Returns the previous parent.
    ///
    /// With `keep_world`, the frame's local transform is recomputed from its
    /// old world transform so the world position does not change (rounded to
    /// millimetres); otherwise the local translation/rotation carry over
    /// unchanged. Reparenting a frame under itself or one of its descendants is
    /// rejected with [`KernelError::FrameCycle`].
    pub fn reparent(
        &mut self,
        frame: FrameId,
        new_parent: FrameId,
        keep_world: bool,
    ) -> Result<Option<FrameId>, KernelError> {
        let current = self
            .frames
            .get(&frame)
            .ok_or(KernelError::FrameNotFound(frame))?;
        if !self.frames.contains_key(&new_parent) {
            return Err(KernelError::ParentFrameNotFound(new_parent));
        }

        // Walk from the prospective parent to the root: meeting `frame` means
        // the new parent is inside `frame`'s own subtree.
        let mut cursor = Some(new_parent);
        while let Some(id) = cursor {
            if id == frame {
                return Err(KernelError::FrameCycle);
            }
            cursor = self.frames.get(&id).and_then(|candidate| candidate.parent);
        }

        let new_local = if keep_world {
            let world = self.world_transform(frame)?;
            let parent_world = self.world_transform(new_parent)?;
            let parent_inverse = parent_world
                .inverse()
                .ok_or(KernelError::InvalidTransform)?;
            parent_inverse
                .compose(world)
                .ok_or(KernelError::InvalidTransform)?
        } else {
            current.transform
        };
        let old_parent = current.parent;

        let slot = self
            .frames
            .get_mut(&frame)
            .ok_or(KernelError::FrameNotFound(frame))?;
        slot.parent = Some(new_parent);
        slot.transform = new_local;
        Ok(old_parent)
    }

    /// Move a frame origin by `delta_mm`, expressed in the frame's parent
    /// coordinates. Direct child frames are counter-adjusted so their world
    /// transforms do not change.
    ///
    /// Direct entities owned by the frame still need the same local adjustment;
    /// that belongs to the entity layer (not M0).
    pub fn rebase_origin(
        &mut self,
        frame: FrameId,
        delta_mm: Vec3Mm,
    ) -> Result<OriginRebase, KernelError> {
        let current = self
            .frames
            .get(&frame)
            .ok_or(KernelError::FrameNotFound(frame))?;

        let old_origin_mm = current.transform.translation_mm;
        let new_origin_mm = old_origin_mm
            .checked_add(delta_mm)
            .ok_or(KernelError::Overflow)?;

        let frame_rotation = current.transform.rotation;

        let child_ids: Vec<FrameId> = self
            .frames
            .values()
            .filter(|candidate| candidate.parent == Some(frame))
            .map(|candidate| candidate.id)
            .collect();

        // `delta_mm` is expressed in the frame's parent coordinates. The
        // child's local translation is expressed in this frame's coordinates,
        // so the parent rotation cancels out:
        //
        //   world_delta = parent_rotation * delta
        //   child_adjustment = -frame_rotation^-1 * parent_rotation^-1 * world_delta
        //                    = -frame_rotation^-1 * delta
        let child_adjustment = frame_rotation.conjugate().normalize().rotate_vec3([
            -delta_mm.x as f64,
            -delta_mm.y as f64,
            -delta_mm.z as f64,
        ]);
        let child_adjustment_mm =
            Vec3Mm::from_f64_rounded(child_adjustment).ok_or(KernelError::InvalidTransform)?;

        // Precompute all child updates before mutating, so an overflow leaves
        // the graph unchanged.
        let mut child_updates = Vec::with_capacity(child_ids.len());
        for child_id in child_ids {
            let child = self
                .frames
                .get(&child_id)
                .ok_or(KernelError::FrameNotFound(child_id))?;
            let updated = child
                .transform
                .translation_mm
                .checked_add(child_adjustment_mm)
                .ok_or(KernelError::Overflow)?;
            child_updates.push((child_id, updated));
        }

        self.frames
            .get_mut(&frame)
            .ok_or(KernelError::FrameNotFound(frame))?
            .transform
            .translation_mm = new_origin_mm;

        for (child_id, updated) in child_updates {
            self.frames
                .get_mut(&child_id)
                .ok_or(KernelError::FrameNotFound(child_id))?
                .transform
                .translation_mm = updated;
        }

        Ok(OriginRebase {
            frame,
            old_origin_mm,
            new_origin_mm,
            delta_mm,
        })
    }

    fn alloc_id(&mut self) -> Result<FrameId, KernelError> {
        let id = FrameId(self.next_id);
        self.next_id = self
            .next_id
            .checked_add(1)
            .ok_or(KernelError::IdSpaceExhausted)?;
        Ok(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::math::Quat;

    fn identity() -> FrameTransform {
        FrameTransform::IDENTITY
    }

    fn translated(x: i64, y: i64, z: i64) -> FrameTransform {
        FrameTransform::from_translation(Vec3Mm::new(x, y, z))
    }

    #[test]
    fn builds_root_and_children_with_paths() {
        let mut graph = FrameGraph::new();
        let universe = graph.add_root("Universe", FrameKind::Universe).unwrap();
        let system = graph
            .add_child(universe, "Sol", FrameKind::StarSystem, identity())
            .unwrap();
        let planet = graph
            .add_child(system, "Terra", FrameKind::Planet, translated(10, 0, 0))
            .unwrap();

        assert_eq!(graph.path(planet).unwrap(), vec![universe, system, planet]);
        assert_eq!(
            graph.world_transform(planet).unwrap().translation_mm,
            Vec3Mm::new(10, 0, 0)
        );
        assert_eq!(graph.children(system).count(), 1);
    }

    #[test]
    fn missing_parent_is_explicit() {
        let mut graph = FrameGraph::new();
        let missing = FrameId::new(99);
        let err = graph
            .add_child(missing, "orphan", FrameKind::Other, identity())
            .unwrap_err();
        assert_eq!(err, KernelError::ParentFrameNotFound(missing));
    }

    #[test]
    fn unknown_frame_paths_and_transforms_are_explicit() {
        let graph = FrameGraph::new();
        let missing = FrameId::new(7);

        assert_eq!(
            graph.path(missing).unwrap_err(),
            KernelError::FrameNotFound(missing)
        );
        assert_eq!(
            graph.world_transform(missing).unwrap_err(),
            KernelError::FrameNotFound(missing)
        );
    }

    #[test]
    fn world_transform_composes_child_translation() {
        let mut graph = FrameGraph::new();
        let universe = graph.add_root("Universe", FrameKind::Universe).unwrap();
        let system = graph
            .add_child(
                universe,
                "Sol",
                FrameKind::StarSystem,
                translated(100, 0, 0),
            )
            .unwrap();
        let planet = graph
            .add_child(system, "Terra", FrameKind::Planet, translated(10, 20, 0))
            .unwrap();

        assert_eq!(
            graph.world_transform(planet).unwrap().translation_mm,
            Vec3Mm::new(110, 20, 0)
        );
    }

    #[test]
    fn rebase_preserves_child_world_transform_identity_rotation() {
        let mut graph = FrameGraph::new();
        let universe = graph.add_root("Universe", FrameKind::Universe).unwrap();
        let surface = graph
            .add_child(universe, "Surface", FrameKind::Surface, translated(0, 0, 0))
            .unwrap();
        let landing = graph
            .add_child(
                surface,
                "Landing",
                FrameKind::LandingZone,
                translated(10, 0, 0),
            )
            .unwrap();

        let before = graph.world_transform(landing).unwrap();
        let event = graph
            .rebase_origin(surface, Vec3Mm::new(4_000_000, 0, 0))
            .unwrap();
        let after = graph.world_transform(landing).unwrap();

        assert_eq!(event.old_origin_mm, Vec3Mm::ZERO);
        assert_eq!(event.new_origin_mm, Vec3Mm::new(4_000_000, 0, 0));
        assert_eq!(before.translation_mm, after.translation_mm);
        assert_eq!(
            graph.get(landing).unwrap().transform().translation_mm,
            Vec3Mm::new(-3_999_990, 0, 0)
        );
    }

    #[test]
    fn rebase_preserves_child_world_transform_with_rotated_frame() {
        let mut graph = FrameGraph::new();
        let universe = graph.add_root("Universe", FrameKind::Universe).unwrap();
        let surface = graph
            .add_child(
                universe,
                "Surface",
                FrameKind::Surface,
                FrameTransform::new(
                    Vec3Mm::ZERO,
                    Quat::from_axis_angle([0.0, 0.0, 1.0], std::f64::consts::FRAC_PI_2),
                ),
            )
            .unwrap();
        let landing = graph
            .add_child(
                surface,
                "Landing",
                FrameKind::LandingZone,
                translated(10, 0, 0),
            )
            .unwrap();

        let before = graph.world_transform(landing).unwrap();
        graph
            .rebase_origin(surface, Vec3Mm::new(4_000_000, 0, 0))
            .unwrap();
        let after = graph.world_transform(landing).unwrap();

        // Rounding to millimetres is expected; the world position must not drift
        // by more than one millimetre.
        assert!((before.translation_mm.x - after.translation_mm.x).abs() <= 1);
        assert!((before.translation_mm.y - after.translation_mm.y).abs() <= 1);
        assert!((before.translation_mm.z - after.translation_mm.z).abs() <= 1);
    }

    #[test]
    fn rebase_preserves_child_world_transform_with_rotated_parent() {
        let mut graph = FrameGraph::new();
        let universe = graph.add_root("Universe", FrameKind::Universe).unwrap();
        let planet = graph
            .add_child(
                universe,
                "Planet",
                FrameKind::Planet,
                FrameTransform::new(
                    Vec3Mm::new(1_000_000, 0, 0),
                    Quat::from_axis_angle([0.0, 0.0, 1.0], 0.30),
                ),
            )
            .unwrap();
        let surface = graph
            .add_child(
                planet,
                "Surface",
                FrameKind::Surface,
                FrameTransform::from_translation(Vec3Mm::new(0, 6_000_000_000, 0)),
            )
            .unwrap();
        let landing = graph
            .add_child(
                surface,
                "Landing",
                FrameKind::LandingZone,
                translated(10, 0, 0),
            )
            .unwrap();

        let before = graph.world_transform(landing).unwrap();
        graph
            .rebase_origin(surface, Vec3Mm::new(4_000_000, 0, 0))
            .unwrap();
        let after = graph.world_transform(landing).unwrap();

        assert!((before.translation_mm.x - after.translation_mm.x).abs() <= 1);
        assert!((before.translation_mm.y - after.translation_mm.y).abs() <= 1);
        assert!((before.translation_mm.z - after.translation_mm.z).abs() <= 1);
    }

    #[test]
    fn rebase_overflow_is_atomic() {
        let mut graph = FrameGraph::new();
        let universe = graph.add_root("Universe", FrameKind::Universe).unwrap();
        let surface = graph
            .add_child(
                universe,
                "Surface",
                FrameKind::Surface,
                translated(i64::MAX, 0, 0),
            )
            .unwrap();

        let before = graph.get(surface).unwrap().transform();
        let err = graph
            .rebase_origin(surface, Vec3Mm::new(1, 0, 0))
            .unwrap_err();
        assert_eq!(err, KernelError::Overflow);
        assert_eq!(graph.get(surface).unwrap().transform(), before);
    }

    #[test]
    fn set_local_transform_moves_a_frame_and_returns_the_previous_value() {
        let mut graph = FrameGraph::new();
        let universe = graph.add_root("Universe", FrameKind::Universe).unwrap();
        let system = graph
            .add_child(universe, "Sol", FrameKind::StarSystem, identity())
            .unwrap();
        let planet = graph
            .add_child(system, "Terra", FrameKind::Planet, translated(10, 0, 0))
            .unwrap();

        let old = graph
            .set_local_transform(planet, translated(250, 0, 0))
            .unwrap();
        assert_eq!(old.translation_mm, Vec3Mm::new(10, 0, 0));
        assert_eq!(
            graph.world_transform(planet).unwrap().translation_mm,
            Vec3Mm::new(250, 0, 0)
        );
        assert_eq!(
            graph.get(planet).unwrap().transform().translation_mm,
            Vec3Mm::new(250, 0, 0)
        );
    }

    #[test]
    fn set_local_transform_rejects_bad_input_without_mutating() {
        let mut graph = FrameGraph::new();
        let universe = graph.add_root("Universe", FrameKind::Universe).unwrap();
        let before = graph.get(universe).unwrap().transform();

        let nan_rotation = Quat {
            x: f64::NAN,
            y: 0.0,
            z: 0.0,
            w: 1.0,
        };
        assert_eq!(
            graph
                .set_local_transform(
                    universe,
                    FrameTransform::new(Vec3Mm::new(1, 2, 3), nan_rotation)
                )
                .unwrap_err(),
            KernelError::InvalidTransform
        );
        assert_eq!(graph.get(universe).unwrap().transform(), before);
        assert_eq!(
            graph
                .set_local_transform(FrameId::new(999), identity())
                .unwrap_err(),
            KernelError::FrameNotFound(FrameId::new(999))
        );
    }

    #[test]
    fn remove_frame_only_removes_leaves() {
        let mut graph = FrameGraph::new();
        let universe = graph.add_root("Universe", FrameKind::Universe).unwrap();
        let system = graph
            .add_child(universe, "Sol", FrameKind::StarSystem, identity())
            .unwrap();
        let planet = graph
            .add_child(system, "Terra", FrameKind::Planet, translated(10, 0, 0))
            .unwrap();

        assert_eq!(
            graph.remove_frame(system).unwrap_err(),
            KernelError::FrameHasChildren(system)
        );
        assert_eq!(graph.len(), 3);

        let removed = graph.remove_frame(planet).unwrap();
        assert_eq!(removed.id(), planet);
        assert_eq!(graph.len(), 2);
        assert_eq!(graph.children(system).count(), 0);
        assert_eq!(
            graph.world_transform(planet).unwrap_err(),
            KernelError::FrameNotFound(planet)
        );
        assert_eq!(
            graph.remove_frame(planet).unwrap_err(),
            KernelError::FrameNotFound(planet)
        );

        // Ids of removed frames are never handed out again.
        let next = graph
            .add_child(system, "Mars", FrameKind::Planet, identity())
            .unwrap();
        assert_ne!(next, planet);
    }

    #[test]
    fn reparent_keep_world_preserves_world_transform() {
        let mut graph = FrameGraph::new();
        let universe = graph.add_root("Universe", FrameKind::Universe).unwrap();
        let system = graph
            .add_child(
                universe,
                "Sol",
                FrameKind::StarSystem,
                translated(100, 0, 0),
            )
            .unwrap();
        let planet = graph
            .add_child(system, "Terra", FrameKind::Planet, translated(10, 20, 0))
            .unwrap();
        let other = graph
            .add_child(
                universe,
                "Other",
                FrameKind::StarSystem,
                FrameTransform::new(Vec3Mm::new(0, 500, 0), Quat::IDENTITY),
            )
            .unwrap();
        let landing = graph
            .add_child(
                planet,
                "Landing",
                FrameKind::LandingZone,
                translated(7, 0, 0),
            )
            .unwrap();

        let before = graph.world_transform(landing).unwrap();
        let old_parent = graph.reparent(landing, other, true).unwrap();
        assert_eq!(old_parent, Some(planet));
        let after = graph.world_transform(landing).unwrap();
        assert_eq!(after.translation_mm, before.translation_mm);
        assert_eq!(graph.path(landing).unwrap(), vec![universe, other, landing]);
        assert_eq!(graph.get(landing).unwrap().parent(), Some(other));
    }

    #[test]
    fn reparent_without_keep_world_carries_local_transform() {
        let mut graph = FrameGraph::new();
        let universe = graph.add_root("Universe", FrameKind::Universe).unwrap();
        let other = graph
            .add_child(universe, "Other", FrameKind::Other, translated(1000, 0, 0))
            .unwrap();
        let moving = graph
            .add_child(universe, "Moving", FrameKind::Other, translated(10, 0, 0))
            .unwrap();

        graph.reparent(moving, other, false).unwrap();
        assert_eq!(
            graph.world_transform(moving).unwrap().translation_mm,
            Vec3Mm::new(1010, 0, 0)
        );
    }

    #[test]
    fn reparent_rejects_cycles_and_missing_frames() {
        let mut graph = FrameGraph::new();
        let universe = graph.add_root("Universe", FrameKind::Universe).unwrap();
        let system = graph
            .add_child(universe, "Sol", FrameKind::StarSystem, identity())
            .unwrap();
        let planet = graph
            .add_child(system, "Terra", FrameKind::Planet, identity())
            .unwrap();

        assert_eq!(
            graph.reparent(system, planet, true).unwrap_err(),
            KernelError::FrameCycle
        );
        assert_eq!(
            graph.reparent(system, system, false).unwrap_err(),
            KernelError::FrameCycle
        );
        assert_eq!(
            graph.reparent(planet, FrameId::new(999), true).unwrap_err(),
            KernelError::ParentFrameNotFound(FrameId::new(999))
        );
        assert_eq!(
            graph
                .reparent(FrameId::new(999), universe, true)
                .unwrap_err(),
            KernelError::FrameNotFound(FrameId::new(999))
        );
        // Failed reparents left the topology alone.
        assert_eq!(graph.path(planet).unwrap(), vec![universe, system, planet]);
    }

    #[test]
    fn deep_rotated_chain_world_transform_stays_within_half_a_millimetre() {
        // Six rotated/nested levels: the old per-level rounding accumulated
        // ~1 mm of drift here; single-rounding keeps it inside half a mm.
        let level = std::f64::consts::PI / 180.0;
        let steps = [
            FrameTransform::from_translation(Vec3Mm::new(1_000_000_000_000, 0, 0)),
            FrameTransform::new(
                Vec3Mm::ZERO,
                Quat::from_axis_angle([0.0, 0.0, 1.0], 23.0 * level),
            ),
            FrameTransform::new(
                Vec3Mm::new(3_000_000_000, 1_000_000_000, 0),
                Quat::from_axis_angle([1.0, 0.0, 0.0], 17.0 * level),
            ),
            FrameTransform::new(
                Vec3Mm::new(123_456_789, 5_432_100, 7_777_777),
                Quat::from_axis_angle([0.0, 1.0, 0.0], 40.0 * level),
            ),
            FrameTransform::new(
                Vec3Mm::new(10_000, 20_000, 30_000),
                Quat::from_axis_angle([0.0, 0.0, 1.0], 63.0 * level),
            ),
            FrameTransform::new(
                Vec3Mm::new(500, 600, 700),
                Quat::from_axis_angle([1.0, 0.0, 0.0], 51.0 * level),
            ),
        ];

        let mut graph = FrameGraph::new();
        let mut parent = graph.add_root("Universe", FrameKind::Universe).unwrap();
        let mut exact_translation = [0.0_f64; 3];
        let mut exact_rotation = Quat::IDENTITY;

        for (index, step) in steps.iter().enumerate() {
            let cursor = graph
                .add_child(parent, format!("L{index}"), FrameKind::Other, *step)
                .unwrap();
            parent = cursor;

            let rotated = exact_rotation.rotate_vec3(step.translation_mm.to_f64());
            for (sum, value) in exact_translation.iter_mut().zip(rotated) {
                *sum += value;
            }
            exact_rotation = (exact_rotation * step.rotation).normalize();

            let world = graph.world_transform(cursor).unwrap();
            let got = world.translation_mm.to_f64();
            for (axis, (got, exact)) in got.iter().zip(exact_translation).enumerate() {
                let error = (got - exact).abs();
                assert!(
                    error <= 0.500_001,
                    "level {index} axis {axis}: got {got}, exact {exact}, error {error} mm"
                );
            }
        }
    }

    #[test]
    fn world_transform_does_not_swallow_small_offsets_beside_huge_translations() {
        let mut graph = FrameGraph::new();
        let universe = graph.add_root("Universe", FrameKind::Universe).unwrap();
        let big = 9_000_000_000_000_000_000_i64;
        let system = graph
            .add_child(
                universe,
                "Sol",
                FrameKind::StarSystem,
                translated(big, 0, 0),
            )
            .unwrap();
        let planet = graph
            .add_child(system, "Terra", FrameKind::Planet, translated(1_000, 0, 0))
            .unwrap();

        // `big` is beyond f64's exact-integer range (2^53); accumulating the
        // chain in f64 would drop the 1_000 mm offset entirely.
        assert_eq!(
            graph.world_transform(planet).unwrap().translation_mm,
            Vec3Mm::new(big + 1_000, 0, 0)
        );
    }
}
