//! Nested simulation zones.
//!
//! Zones are simulation/authority regions, not load screens. A zone has a frame
//! and local bounds; nested zones can share a frame or cross frames. M0 only
//! models topology, containment, and deterministic point lookup.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use crate::error::KernelError;
use crate::id::{AuthorityId, FrameId, ZoneId};
use crate::math::Vec3Mm;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SimulationLevel {
    Active,
    Background,
    Dormant,
    Abstract,
}

impl fmt::Display for SimulationLevel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            Self::Active => "active",
            Self::Background => "background",
            Self::Dormant => "dormant",
            Self::Abstract => "abstract",
        };
        f.write_str(name)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ZoneBounds {
    pub min: Vec3Mm,
    pub max: Vec3Mm,
}

impl ZoneBounds {
    pub fn new(min: Vec3Mm, max: Vec3Mm) -> Result<Self, KernelError> {
        if min.x > max.x || min.y > max.y || min.z > max.z {
            return Err(KernelError::InvalidBounds);
        }
        Ok(Self { min, max })
    }

    pub fn contains(&self, point: Vec3Mm) -> bool {
        (self.min.x..=self.max.x).contains(&point.x)
            && (self.min.y..=self.max.y).contains(&point.y)
            && (self.min.z..=self.max.z).contains(&point.z)
    }

    /// Saturating volume in mm^3. Huge system zones may saturate; tie-breaking
    /// then falls through to depth and stable zone id.
    pub fn volume_mm3(&self) -> u128 {
        fn extent(min: i64, max: i64) -> u128 {
            let diff = i128::from(max) - i128::from(min);
            if diff < 0 {
                0
            } else {
                diff as u128
            }
        }

        extent(self.min.x, self.max.x)
            .saturating_mul(extent(self.min.y, self.max.y))
            .saturating_mul(extent(self.min.z, self.max.z))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Zone {
    id: ZoneId,
    name: String,
    parent: Option<ZoneId>,
    frame: FrameId,
    bounds: ZoneBounds,
    simulation: SimulationLevel,
    authority: AuthorityId,
    depth: u32,
}

impl Zone {
    pub fn id(&self) -> ZoneId {
        self.id
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn parent(&self) -> Option<ZoneId> {
        self.parent
    }

    pub fn frame(&self) -> FrameId {
        self.frame
    }

    pub fn bounds(&self) -> ZoneBounds {
        self.bounds
    }

    pub fn simulation(&self) -> SimulationLevel {
        self.simulation
    }

    pub fn authority(&self) -> AuthorityId {
        self.authority
    }

    pub fn depth(&self) -> u32 {
        self.depth
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ZoneHit {
    pub zone: ZoneId,
    pub depth: u32,
    pub volume_mm3: u128,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ZoneTransition {
    pub from: Option<ZoneId>,
    pub to: ZoneId,
    pub frame: FrameId,
}

#[derive(Debug)]
pub struct ZoneGraph {
    zones: BTreeMap<ZoneId, Zone>,
    next_id: u64,
}

impl Default for ZoneGraph {
    fn default() -> Self {
        Self::new()
    }
}

impl ZoneGraph {
    pub fn new() -> Self {
        Self {
            zones: BTreeMap::new(),
            next_id: 1,
        }
    }

    pub fn len(&self) -> usize {
        self.zones.len()
    }

    pub fn is_empty(&self) -> bool {
        self.zones.is_empty()
    }

    pub fn get(&self, id: ZoneId) -> Option<&Zone> {
        self.zones.get(&id)
    }

    pub fn iter(&self) -> impl Iterator<Item = &Zone> {
        self.zones.values()
    }

    pub fn add_root(
        &mut self,
        name: impl Into<String>,
        frame: FrameId,
        bounds: ZoneBounds,
        simulation: SimulationLevel,
        authority: AuthorityId,
    ) -> Result<ZoneId, KernelError> {
        let id = self.alloc_id()?;
        self.zones.insert(
            id,
            Zone {
                id,
                name: name.into(),
                parent: None,
                frame,
                bounds,
                simulation,
                authority,
                depth: 0,
            },
        );
        Ok(id)
    }

    pub fn add_child(
        &mut self,
        parent: ZoneId,
        name: impl Into<String>,
        frame: FrameId,
        bounds: ZoneBounds,
        simulation: SimulationLevel,
        authority: AuthorityId,
    ) -> Result<ZoneId, KernelError> {
        let parent_zone = self
            .zones
            .get(&parent)
            .ok_or(KernelError::ParentZoneNotFound(parent))?;
        let depth = parent_zone
            .depth
            .checked_add(1)
            .ok_or(KernelError::Overflow)?;

        let id = self.alloc_id()?;
        self.zones.insert(
            id,
            Zone {
                id,
                name: name.into(),
                parent: Some(parent),
                frame,
                bounds,
                simulation,
                authority,
                depth,
            },
        );
        Ok(id)
    }

    pub fn path(&self, zone: ZoneId) -> Result<Vec<ZoneId>, KernelError> {
        let mut path = Vec::new();
        let mut visited = BTreeSet::new();
        let mut cursor = Some(zone);

        while let Some(id) = cursor {
            if !visited.insert(id) {
                return Err(KernelError::ZoneCycle);
            }
            let current = self.zones.get(&id).ok_or(KernelError::ZoneNotFound)?;
            path.push(id);
            cursor = current.parent;
        }

        path.reverse();
        Ok(path)
    }

    /// Point lookup in a specific frame. Deepest containing zone wins; ties
    /// break by smaller volume, then stable zone id. This order is deterministic
    /// and independent of hash iteration.
    pub fn locate_hit(&self, frame: FrameId, point: Vec3Mm) -> Option<ZoneHit> {
        let mut best: Option<ZoneHit> = None;

        for zone in self.zones.values() {
            if zone.frame != frame || !zone.bounds.contains(point) {
                continue;
            }

            let candidate = ZoneHit {
                zone: zone.id,
                depth: zone.depth,
                volume_mm3: zone.bounds.volume_mm3(),
            };

            let replace = match best {
                None => true,
                Some(current) => {
                    candidate.depth > current.depth
                        || (candidate.depth == current.depth
                            && candidate.volume_mm3 < current.volume_mm3)
                        || (candidate.depth == current.depth
                            && candidate.volume_mm3 == current.volume_mm3
                            && candidate.zone < current.zone)
                }
            };

            if replace {
                best = Some(candidate);
            }
        }

        best
    }

    pub fn locate(&self, frame: FrameId, point: Vec3Mm) -> Option<ZoneId> {
        self.locate_hit(frame, point).map(|hit| hit.zone)
    }

    pub fn transition(
        &self,
        from: Option<ZoneId>,
        frame: FrameId,
        point: Vec3Mm,
    ) -> Result<ZoneTransition, KernelError> {
        let to = self.locate(frame, point).ok_or(KernelError::ZoneNotFound)?;
        Ok(ZoneTransition { from, to, frame })
    }

    fn alloc_id(&mut self) -> Result<ZoneId, KernelError> {
        let id = ZoneId(self.next_id);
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

    fn bounds(size: i64) -> ZoneBounds {
        ZoneBounds::new(Vec3Mm::splat(-size), Vec3Mm::splat(size)).unwrap()
    }

    fn build() -> (ZoneGraph, ZoneId, ZoneId, ZoneId) {
        let mut graph = ZoneGraph::new();
        let system = graph
            .add_root(
                "system",
                FrameId::new(1),
                bounds(1_000_000_000_000),
                SimulationLevel::Active,
                AuthorityId::new(1),
            )
            .unwrap();
        let planet = graph
            .add_child(
                system,
                "planet",
                FrameId::new(2),
                bounds(1_000_000),
                SimulationLevel::Active,
                AuthorityId::new(2),
            )
            .unwrap();
        let landing = graph
            .add_child(
                planet,
                "landing",
                FrameId::new(2),
                bounds(100),
                SimulationLevel::Active,
                AuthorityId::new(3),
            )
            .unwrap();
        (graph, system, planet, landing)
    }

    #[test]
    fn nested_zones_have_stable_paths() {
        let (graph, system, planet, landing) = build();
        assert_eq!(graph.path(landing).unwrap(), vec![system, planet, landing]);
        assert_eq!(graph.get(landing).unwrap().depth(), 2);
    }

    #[test]
    fn deepest_zone_wins() {
        let (graph, _, _, landing) = build();
        assert_eq!(
            graph.locate(FrameId::new(2), Vec3Mm::new(10, 10, 10)),
            Some(landing)
        );
    }

    #[test]
    fn frame_mismatch_does_not_locate() {
        let (graph, _, _, _) = build();
        assert_eq!(graph.locate(FrameId::new(3), Vec3Mm::ZERO), None);
    }

    #[test]
    fn overlapping_siblings_tie_break_on_zone_id() {
        let mut graph = ZoneGraph::new();
        let system = graph
            .add_root(
                "system",
                FrameId::new(1),
                bounds(100),
                SimulationLevel::Active,
                AuthorityId::new(1),
            )
            .unwrap();
        let first = graph
            .add_child(
                system,
                "first",
                FrameId::new(1),
                bounds(10),
                SimulationLevel::Active,
                AuthorityId::new(1),
            )
            .unwrap();
        let second = graph
            .add_child(
                system,
                "second",
                FrameId::new(1),
                bounds(10),
                SimulationLevel::Active,
                AuthorityId::new(1),
            )
            .unwrap();

        assert!(first < second);
        assert_eq!(graph.locate(FrameId::new(1), Vec3Mm::ZERO), Some(first));
    }

    #[test]
    fn transition_reports_source_and_target() {
        let (graph, system, _, landing) = build();
        let transition = graph
            .transition(Some(system), FrameId::new(2), Vec3Mm::new(5, 5, 5))
            .unwrap();
        assert_eq!(transition.from, Some(system));
        assert_eq!(transition.to, landing);
    }

    #[test]
    fn empty_lookup_is_none() {
        let (graph, _, _, _) = build();
        assert_eq!(graph.locate(FrameId::new(99), Vec3Mm::ZERO), None);
        assert_eq!(
            graph
                .transition(None, FrameId::new(99), Vec3Mm::ZERO)
                .unwrap_err(),
            KernelError::ZoneNotFound
        );
    }

    #[test]
    fn invalid_bounds_are_rejected() {
        let err = ZoneBounds::new(Vec3Mm::new(1, 0, 0), Vec3Mm::new(0, 0, 0)).unwrap_err();
        assert_eq!(err, KernelError::InvalidBounds);
    }

    #[test]
    fn bounds_include_both_edges_and_reject_outside_points() {
        let bounds = ZoneBounds::new(Vec3Mm::ZERO, Vec3Mm::new(10, 20, 30)).unwrap();
        assert!(bounds.contains(Vec3Mm::ZERO));
        assert!(bounds.contains(Vec3Mm::new(10, 20, 30)));
        assert!(!bounds.contains(Vec3Mm::new(11, 0, 0)));
    }

    #[test]
    fn path_for_unknown_zone_is_explicit() {
        let graph = ZoneGraph::new();
        assert_eq!(
            graph.path(ZoneId::new(99)).unwrap_err(),
            KernelError::ZoneNotFound
        );
    }

    #[test]
    fn volume_saturates_for_huge_bounds() {
        let huge = ZoneBounds::new(Vec3Mm::splat(i64::MIN), Vec3Mm::splat(i64::MAX)).unwrap();
        assert_eq!(huge.volume_mm3(), u128::MAX);
    }
}
