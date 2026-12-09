//! Hierarchical frames: Universe -> Galaxy -> StarSystem -> Planet -> Surface
//! -> LandingZone -> LocalGrid -> Part.
//!
//! M0 only models frame transforms and topology. It does not create entities,
//! physics bodies, or render objects.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use crate::error::KernelError;
use crate::id::FrameId;
use crate::math::{FrameTransform, Vec3Mm};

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
    pub fn world_transform(&self, frame: FrameId) -> Result<FrameTransform, KernelError> {
        let mut transform = FrameTransform::IDENTITY;
        for id in self.path(frame)? {
            let current = self.frames.get(&id).ok_or(KernelError::FrameNotFound(id))?;
            transform = transform
                .compose(current.transform)
                .ok_or(KernelError::InvalidTransform)?;
        }
        Ok(transform)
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
}
