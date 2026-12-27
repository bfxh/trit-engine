//! Read-side overlap queries and world accessors.
//!
//! The body grid is keyed by [`Body::broad_aabb`], the rotated envelope for a
//! rotated box. Narrow phase is exact for every body kind: boxes use the
//! integer SAT oriented-box test when rotated (axis-aligned test otherwise),
//! capsules their segment distance, spheres their point distance. Statics are
//! axis-aligned boxes or vertical capsules. Rays and shape sweeps live in
//! `world_casts.rs`.

use super::*;
use crate::obb_queries::sphere_overlaps_oriented_box;

impl World {
    /// Every body and static box that overlaps `query` in `zone`.
    ///
    /// Bodies go through the zone's body grid; statics through the zone's own
    /// static grid, so neither waits for a tick. Empty for an unknown zone.
    /// Results are indices into the body table / static list, not copies.
    ///
    /// The grids are only the broad phase: a capsule body is tested by its
    /// rounded shape, a rotated box body by its exact oriented-box SAT, and an
    /// unrotated box body or box static by the exact AABB test. A query in a
    /// rotated box's envelope corner but outside its oriented shape is not a hit.
    pub fn overlaps(&self, zone: u64, query: Aabb) -> ZoneOverlap {
        self.overlaps_inner(zone, query, None)
    }

    /// [`World::overlaps`] for a query on `layer` that reacts to `mask`.
    ///
    /// The filter is the query's, not the boxes': a camera on its own layer can
    /// ask what it would collide with and get the same answer the solver would
    /// give a body that size.
    pub fn overlaps_filtered(&self, zone: u64, query: Aabb, layer: u16, mask: u16) -> ZoneOverlap {
        self.overlaps_inner(zone, query, Some((layer, mask)))
    }

    /// Every body and static box that overlaps a vertical capsule query.
    ///
    /// The capsule's AABB is only the broad phase. Bodies and statics are then
    /// tested by their real shape: a box uses the rounded capsule-box distance
    /// (an oriented box transforms the capsule segment into box space), a
    /// capsule uses the segment gap plus both radii. `center` is the query
    /// capsule's center, in the same millimetre space as the zone.
    pub fn overlaps_capsule(&self, zone: u64, center: [i64; 3], query: Capsule) -> ZoneOverlap {
        self.overlaps_capsule_inner(zone, center, query, None)
    }

    /// [`World::overlaps_capsule`] for a query on `layer` that reacts to `mask`.
    pub fn overlaps_capsule_filtered(
        &self,
        zone: u64,
        center: [i64; 3],
        query: Capsule,
        layer: u16,
        mask: u16,
    ) -> ZoneOverlap {
        self.overlaps_capsule_inner(zone, center, query, Some((layer, mask)))
    }

    /// Every body and static a sphere overlaps in `zone`.
    ///
    /// Exact narrow phase on both channels: a box is tested by the squared
    /// distance from the sphere centre to the box (per-axis gap; a rotated box
    /// in its local frame), a capsule by the distance to its vertical segment
    /// plus both radii. The sphere's bounding box is only the broad phase. A
    /// negative radius finds nothing.
    pub fn overlaps_sphere(&self, zone: u64, center: [i64; 3], radius_mm: i64) -> ZoneOverlap {
        self.overlaps_sphere_inner(zone, center, radius_mm, None)
    }

    /// [`World::overlaps_sphere`] for a query sphere on `layer` that reacts to `mask`.
    pub fn overlaps_sphere_filtered(
        &self,
        zone: u64,
        center: [i64; 3],
        radius_mm: i64,
        layer: u16,
        mask: u16,
    ) -> ZoneOverlap {
        self.overlaps_sphere_inner(zone, center, radius_mm, Some((layer, mask)))
    }

    fn overlaps_sphere_inner(
        &self,
        zone: u64,
        center: [i64; 3],
        radius_mm: i64,
        filter: Option<(u16, u16)>,
    ) -> ZoneOverlap {
        let empty = ZoneOverlap {
            zone,
            ..ZoneOverlap::default()
        };
        let Some(zone_ref) = self.zone(zone) else {
            return empty;
        };
        if radius_mm < 0 {
            return empty;
        }
        let r = radius_mm as i128;
        // Inflated by one millimetre: the grid drops boxes whose AABB only
        // touches the query, while the narrow phase below counts touching as
        // overlapping (same `<=` rule as `Capsule::overlaps_capsule`).
        let broad = Aabb::new(
            [
                center[0] - radius_mm - 1,
                center[1] - radius_mm - 1,
                center[2] - radius_mm - 1,
            ],
            [
                center[0] + radius_mm + 1,
                center[1] + radius_mm + 1,
                center[2] + radius_mm + 1,
            ],
        );
        let bodies = zone_ref
            .grid
            .query(broad)
            .into_iter()
            .filter_map(|index| zone_ref.bodies.get(index as usize))
            .filter(|body| match filter {
                Some((layer, mask)) => interacts(body.layer, body.mask, layer, mask),
                None => true,
            })
            .filter(|body| match body.shape {
                Shape::Box if crate::obb::is_rotated_box(body) => sphere_overlaps_oriented_box(
                    center,
                    radius_mm,
                    body.center_mm,
                    body.orientation_q30,
                    body.half_mm,
                ),
                Shape::Box => {
                    let aabb = body.aabb();
                    point_box_dist_sq(center, aabb.min, aabb.max) <= r * r
                }
                Shape::Capsule(capsule) => {
                    sphere_capsule_overlap(center, r, body.center_mm, capsule)
                }
            })
            .map(|body| body.id)
            .collect();
        let statics = zone_ref
            .static_grid
            .query(broad)
            .into_iter()
            .filter_map(|index| zone_ref.statics.get(index as usize))
            .filter(|wall| match filter {
                Some((layer, mask)) => wall.interacts_with(layer, mask),
                None => true,
            })
            .filter(|wall| match wall.shape() {
                Shape::Box => {
                    let aabb = wall.aabb();
                    point_box_dist_sq(center, aabb.min, aabb.max) <= r * r
                }
                Shape::Capsule(capsule) => {
                    sphere_capsule_overlap(center, r, wall.aabb().center(), capsule)
                }
            })
            .map(StaticBox::id)
            .collect();
        ZoneOverlap {
            zone,
            bodies,
            statics,
        }
    }

    /// Every body and static an axis-aligned box overlaps in `zone`.
    ///
    /// `center` and `half_mm` describe the query box in the zone's millimetre
    /// space. The box's AABB is the broad phase; the narrow phase is exact: a
    /// rotated box body uses the oriented-box SAT, an unrotated box body or
    /// static keeps the AABB test, a capsule uses the rounded
    /// capsule-versus-box distance, so a query in the envelope corner but
    /// outside the radius is not a hit. A negative half extent finds nothing.
    pub fn overlaps_box(&self, zone: u64, center: [i64; 3], half_mm: [i64; 3]) -> ZoneOverlap {
        self.overlaps_box_inner(zone, center, half_mm, None)
    }

    /// [`World::overlaps_box`] for a query box on `layer` that reacts to `mask`.
    pub fn overlaps_box_filtered(
        &self,
        zone: u64,
        center: [i64; 3],
        half_mm: [i64; 3],
        layer: u16,
        mask: u16,
    ) -> ZoneOverlap {
        self.overlaps_box_inner(zone, center, half_mm, Some((layer, mask)))
    }

    fn overlaps_box_inner(
        &self,
        zone: u64,
        center: [i64; 3],
        half_mm: [i64; 3],
        filter: Option<(u16, u16)>,
    ) -> ZoneOverlap {
        if half_mm.iter().any(|half| *half < 0) {
            return ZoneOverlap {
                zone,
                ..ZoneOverlap::default()
            };
        }
        let query = Aabb::new(
            [
                center[0] - half_mm[0],
                center[1] - half_mm[1],
                center[2] - half_mm[2],
            ],
            [
                center[0] + half_mm[0],
                center[1] + half_mm[1],
                center[2] + half_mm[2],
            ],
        );
        self.overlaps_inner(zone, query, filter)
    }

    fn overlaps_capsule_inner(
        &self,
        zone: u64,
        center: [i64; 3],
        query: Capsule,
        filter: Option<(u16, u16)>,
    ) -> ZoneOverlap {
        let Some(zone_ref) = self.zone(zone) else {
            return ZoneOverlap {
                zone,
                ..ZoneOverlap::default()
            };
        };
        let broad = query.aabb(center);
        let bodies = zone_ref
            .grid
            .query(broad)
            .into_iter()
            .filter_map(|index| zone_ref.bodies.get(index as usize))
            .filter(|body| match filter {
                Some((layer, mask)) => interacts(body.layer, body.mask, layer, mask),
                None => true,
            })
            .filter(|body| match body.shape {
                Shape::Box => crate::sweep::body_overlaps_capsule(body, center, query),
                Shape::Capsule(other) => query.overlaps_capsule(center, &other, body.center_mm),
            })
            .map(|body| body.id)
            .collect();
        let statics = zone_ref
            .static_grid
            .query(broad)
            .into_iter()
            .filter_map(|index| zone_ref.statics.get(index as usize))
            .filter(|wall| match filter {
                Some((layer, mask)) => wall.interacts_with(layer, mask),
                None => true,
            })
            .filter(|wall| match wall.shape() {
                Shape::Box => query.overlaps_aabb(center, &wall.aabb()),
                Shape::Capsule(other) => {
                    query.overlaps_capsule(center, &other, wall.aabb().center())
                }
            })
            .map(StaticBox::id)
            .collect();
        ZoneOverlap {
            zone,
            bodies,
            statics,
        }
    }

    fn overlaps_inner(&self, zone: u64, query: Aabb, filter: Option<(u16, u16)>) -> ZoneOverlap {
        let Some(zone_ref) = self.zone(zone) else {
            return ZoneOverlap {
                zone,
                ..ZoneOverlap::default()
            };
        };
        let bodies = zone_ref
            .grid
            .query(query)
            .into_iter()
            .filter_map(|index| zone_ref.bodies.get(index as usize))
            .filter(|body| match filter {
                Some((layer, mask)) => interacts(body.layer, body.mask, layer, mask),
                None => true,
            })
            .filter(|body| match body.shape {
                Shape::Box => crate::sweep::body_overlaps_box(body, &query),
                Shape::Capsule(capsule) => capsule.overlaps_aabb(body.center_mm, &query),
            })
            .map(|body| body.id)
            .collect();
        let statics = zone_ref
            .static_grid
            .query(query)
            .into_iter()
            .filter_map(|index| zone_ref.statics.get(index as usize))
            .filter(|wall| match filter {
                Some((layer, mask)) => wall.interacts_with(layer, mask),
                None => true,
            })
            .filter(|wall| match wall.shape() {
                Shape::Box => query.overlaps(&wall.aabb()),
                Shape::Capsule(capsule) => capsule.overlaps_aabb(wall.aabb().center(), &query),
            })
            .map(StaticBox::id)
            .collect();
        ZoneOverlap {
            zone,
            bodies,
            statics,
        }
    }

    /// Begin / Stay / End edges produced by the most recent [`World::tick`].
    ///
    /// One event per pair per tick, ordered by `(space, body, other)`. Like
    /// trigger events this is "the last tick's", not a queue: reading does not
    /// drain it, and a tick with no changes produces an empty slice. Disabling
    /// contacts drops the history, so re-enabling reports `Begin` even for a
    /// pair that never stopped touching.
    pub fn contact_events(&self) -> &[ContactEvent] {
        &self.contact_events
    }

    /// The statistics of the most recent [`World::tick`], if any.
    ///
    /// One tick per call: a frame that runs two fixed steps keeps only the last
    /// step's counters. A gate that needs every step has to tick the world itself.
    pub fn last_stats(&self) -> Option<WorldStats> {
        self.last_stats
    }

    /// The zone for `id`, created empty on first use — the same on-demand rule the
    /// solver uses, so a scene that was never touched costs nothing.
    pub fn zone_mut(&mut self, id: u64) -> &mut Zone {
        if let Some(index) = self.zones.iter().position(|zone| zone.id == id) {
            return &mut self.zones[index];
        }
        self.zones.push(Zone {
            id,
            bodies: Vec::new(),
            statics: Vec::new(),
            grid: Grid::new(self.cell_mm),
            static_grid: Grid::new(self.cell_mm),
            grid_ids: Vec::new(),
        });
        self.zones.last_mut().expect("just pushed")
    }

    /// The zone for `id`, if it exists.
    pub fn zone(&self, id: u64) -> Option<&Zone> {
        self.zones.iter().find(|zone| zone.id == id)
    }

    /// Every zone, in creation order.
    pub fn zones(&self) -> &[Zone] {
        &self.zones
    }

    /// Ticks run so far.
    pub fn ticks(&self) -> u64 {
        self.ticks
    }

    /// Grid rebuilds since creation: one per zone on the first tick and on
    /// every later tick where some body in the zone changed bounds (moved,
    /// appeared or was removed). A tick where nothing moved skips the
    /// rebuild and adds zero.
    /// Total full zone-grid rebuilds since creation.
    pub fn grid_rebuilds(&self) -> u64 {
        self.grid_rebuilds
    }

    /// Total incremental body-box patches applied to zone grids.
    pub fn grid_updates(&self) -> u64 {
        self.grid_updates
    }

    /// Every body in every zone.
    pub fn bodies(&self) -> impl Iterator<Item = &Body> {
        self.zones.iter().flat_map(|zone| zone.bodies.iter())
    }

    /// How many bodies the world holds.
    pub fn body_count(&self) -> usize {
        self.zones.iter().map(|zone| zone.bodies.len()).sum()
    }
}

/// Squared distance from `point` to the axis-aligned box `[min, max]`; zero
/// when the point is inside or on the box.
fn point_box_dist_sq(point: [i64; 3], min: [i64; 3], max: [i64; 3]) -> i128 {
    let gap = |value: i64, lo: i64, hi: i64| -> i128 {
        if value < lo {
            (lo as i128) - (value as i128)
        } else if value > hi {
            (value as i128) - (hi as i128)
        } else {
            0
        }
    };
    let dx = gap(point[0], min[0], max[0]);
    let dy = gap(point[1], min[1], max[1]);
    let dz = gap(point[2], min[2], max[2]);
    dx * dx + dy * dy + dz * dz
}

/// Whether a sphere at `center` with radius `radius` (squared radius `r`) touches
/// a vertical capsule at `capsule_center`: the distance from the sphere centre
/// to the capsule's vertical segment is at most the sum of the radii.
fn sphere_capsule_overlap(
    center: [i64; 3],
    radius: i128,
    capsule_center: [i64; 3],
    capsule: Capsule,
) -> bool {
    let low = capsule_center[1] - capsule.half_height_mm;
    let high = capsule_center[1] + capsule.half_height_mm;
    let dy = if center[1] < low {
        (low as i128) - (center[1] as i128)
    } else if center[1] > high {
        (center[1] as i128) - (high as i128)
    } else {
        0
    };
    let dx = (center[0] as i128) - (capsule_center[0] as i128);
    let dz = (center[2] as i128) - (capsule_center[2] as i128);
    let reach = radius + capsule.radius_mm as i128;
    dx * dx + dy * dy + dz * dz <= reach * reach
}
