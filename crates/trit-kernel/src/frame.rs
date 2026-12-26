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
mod tests;
