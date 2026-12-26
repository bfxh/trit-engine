//! Read-side queries: overlaps, raycasts, counters, body accessors.

use super::*;

impl World {
    /// Every body and static box that overlaps `query` in `zone`.
    ///
    /// Bodies go through the zone's body grid; statics through the zone's own
    /// static grid, so neither waits for a tick. Empty for an unknown zone.
    /// Results are indices into the body table / static list, not copies.
    ///
    /// The grids are only the broad phase: a capsule body is tested by its
    /// rounded shape, so a query in its envelope corner but outside the radius is
    /// not a hit. Box bodies and box statics keep the exact AABB test.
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
    /// tested by their real shape: a box uses the rounded capsule-box distance,
    /// a capsule uses the segment gap plus both radii. `center` is the query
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
    /// distance from the sphere centre to the box (per-axis gap), a capsule by
    /// the distance to its vertical segment plus both radii. The sphere's
    /// bounding box is only the broad phase. A negative radius finds nothing.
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
    /// box body or static keeps the AABB test, a capsule uses the rounded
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

    /// Sweeps a sphere of `radius_mm` from `ray.origin` along `ray` and returns
    /// the first body or static box it touches within `max_t`.
    ///
    /// This is the shape-cast counterpart of [`World::raycast`]: `t` is in the
    /// ray direction's units (millimetres for a unit direction / [`Ray::through`])
    /// and is the distance the sphere's centre travels before touching. Touching
    /// at the start reports `0`. Narrow phase is exact against the rounded
    /// shapes: a box is the Minkowski sum of the box and the sphere (rounded
    /// box, not a box inflated by `radius`), a capsule adds the radii to its
    /// vertical segment. Ties go to the body, same as [`World::raycast`].
    ///
    /// Walks the zone's bodies and statics linearly (no grid acceleration); a
    /// negative radius, a zero direction or a negative `max_t` returns `None`.
    pub fn cast_sphere(&self, zone: u64, radius_mm: i64, ray: &Ray, max_t: f32) -> Option<RayHit> {
        self.cast_shape_inner(zone, SweepShape::Sphere { radius_mm }, ray, max_t, None)
    }

    /// [`World::cast_sphere`] for a sphere sweep on `layer` that reacts to `mask`.
    pub fn cast_sphere_filtered(
        &self,
        zone: u64,
        radius_mm: i64,
        ray: &Ray,
        max_t: f32,
        layer: u16,
        mask: u16,
    ) -> Option<RayHit> {
        self.cast_shape_inner(
            zone,
            SweepShape::Sphere { radius_mm },
            ray,
            max_t,
            Some((layer, mask)),
        )
    }

    /// Sweeps a vertical capsule `capsule` from `ray.origin` (its centre) along
    /// `ray` and returns the first body or static it touches within `max_t`.
    ///
    /// Exact Minkowski sweep: against a box the rounded box grows by the
    /// capsule's half height along y and by its radius as the rounding; against
    /// a vertical capsule the segments merge (half heights add) and the radii
    /// add. Touching at the start reports `0`; ties go to the body. A negative
    /// radius or half height, a zero direction or a negative `max_t` returns
    /// `None`.
    pub fn cast_capsule(
        &self,
        zone: u64,
        capsule: Capsule,
        ray: &Ray,
        max_t: f32,
    ) -> Option<RayHit> {
        self.cast_shape_inner(zone, SweepShape::Capsule(capsule), ray, max_t, None)
    }

    /// [`World::cast_capsule`] for a capsule sweep on `layer` that reacts to `mask`.
    pub fn cast_capsule_filtered(
        &self,
        zone: u64,
        capsule: Capsule,
        ray: &Ray,
        max_t: f32,
        layer: u16,
        mask: u16,
    ) -> Option<RayHit> {
        self.cast_shape_inner(
            zone,
            SweepShape::Capsule(capsule),
            ray,
            max_t,
            Some((layer, mask)),
        )
    }

    /// Sweeps an axis-aligned box (`half_mm`, centred at `ray.origin`) along
    /// `ray` and returns the first body or static it touches within `max_t`.
    ///
    /// Exact Minkowski sweep: against a box the two axis-aligned boxes add
    /// their half extents; against a vertical capsule the box's y extent grows
    /// by the capsule's half height and the corners round by its radius; a
    /// touching start reports `0`; ties go to the body. A negative half extent,
    /// a zero direction or a negative `max_t` returns `None`.
    pub fn cast_box(&self, zone: u64, half_mm: [i64; 3], ray: &Ray, max_t: f32) -> Option<RayHit> {
        self.cast_shape_inner(zone, SweepShape::Box(half_mm), ray, max_t, None)
    }

    /// [`World::cast_box`] for a box sweep on `layer` that reacts to `mask`.
    pub fn cast_box_filtered(
        &self,
        zone: u64,
        half_mm: [i64; 3],
        ray: &Ray,
        max_t: f32,
        layer: u16,
        mask: u16,
    ) -> Option<RayHit> {
        self.cast_shape_inner(
            zone,
            SweepShape::Box(half_mm),
            ray,
            max_t,
            Some((layer, mask)),
        )
    }

    fn cast_shape_inner(
        &self,
        zone: u64,
        sweep: SweepShape,
        ray: &Ray,
        max_t: f32,
        filter: Option<(u16, u16)>,
    ) -> Option<RayHit> {
        let zone_ref = self.zone(zone)?;
        if !sweep.is_valid() || max_t.is_nan() || max_t < 0.0 {
            return None;
        }
        let origin = [
            ray.origin[0] as f64,
            ray.origin[1] as f64,
            ray.origin[2] as f64,
        ];
        let dir = [ray.dir[0] as f64, ray.dir[1] as f64, ray.dir[2] as f64];
        if dir == [0.0, 0.0, 0.0] {
            return None;
        }
        let limit = max_t as f64;
        let mut best: Option<(HitTarget, f32)> = None;
        let mut consider = |target: HitTarget, t: f64| {
            let t = t as f32;
            if t > max_t {
                return;
            }
            let replace = match best {
                None => true,
                Some((HitTarget::Static(_), best_t)) => t <= best_t,
                Some((HitTarget::Body(_), best_t)) => t < best_t,
            };
            if replace {
                best = Some((target, t));
            }
        };
        for wall in &zone_ref.statics {
            if let Some((layer, mask)) = filter {
                if !wall.interacts_with(layer, mask) {
                    continue;
                }
            }
            if let Some(t) = sweep.sweep_static(origin, dir, wall, limit) {
                consider(HitTarget::Static(wall.id()), t);
            }
        }
        for body in &zone_ref.bodies {
            if let Some((layer, mask)) = filter {
                if !interacts(body.layer, body.mask, layer, mask) {
                    continue;
                }
            }
            if let Some(t) = sweep.sweep_body(origin, dir, body, limit) {
                consider(HitTarget::Body(body.id), t);
            }
        }
        best.map(|(target, t)| RayHit { zone, target, t })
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
                Shape::Box => query.overlaps_aabb(center, &body.aabb()),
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
                Shape::Box => query.overlaps(&body.aabb()),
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

    /// The nearest body or static box along `ray` in `zone`, within `max_t`.
    ///
    /// Both sides are grid marches (3D DDA), so an empty stretch costs cells,
    /// not boxes. Ties go to the body: a body standing exactly on a wall is
    /// still the thing the ray hit first. `t` is in the ray direction's units,
    /// millimetres for a unit direction / [`Ray::through`].
    ///
    /// Capsules are tested by their rounded shape on both channels. A zone that
    /// contains one falls back to walking that channel, because the DDA can
    /// only return the nearest envelope candidate and cannot continue past a
    /// corner miss; all-box zones keep the grid path.
    pub fn raycast(&self, zone: u64, ray: &Ray, max_t: f32) -> Option<RayHit> {
        let zone_ref = self.zone(zone)?;
        let shaped_body = zone_ref.bodies.iter().any(|body| body.shape.is_capsule());
        let body = if shaped_body {
            // A capsule's envelope can be hit where its rounded cap is not. The
            // body grid returns only the nearest envelope candidate and cannot
            // continue past a miss, so a zone with a capsule walks its bodies.
            zone_ref
                .bodies
                .iter()
                .filter_map(|body| {
                    let t = match body.shape {
                        Shape::Box => ray.hit(&body.aabb()),
                        Shape::Capsule(capsule) => capsule.ray_hit(body.center_mm, ray),
                    }?;
                    (t <= max_t).then_some((body.id, t))
                })
                .min_by(|(_, a), (_, b)| a.total_cmp(b))
        } else {
            zone_ref
                .grid
                .raycast(ray, max_t)
                .and_then(|(index, t)| zone_ref.bodies.get(index as usize).map(|body| (body.id, t)))
        };
        let capsule = zone_ref
            .statics
            .iter()
            .any(|wall| wall.shape().is_capsule());
        let wall = if capsule {
            // A capsule's envelope can be hit where its rounded corner is not.
            // The grid has no way to say "continue past this candidate", so a
            // zone with a shaped static falls back to walking its walls.
            zone_ref
                .statics
                .iter()
                .filter_map(|wall| {
                    let t = match wall.shape() {
                        Shape::Box => ray.hit(&wall.aabb()),
                        Shape::Capsule(capsule) => capsule.ray_hit(wall.aabb().center(), ray),
                    }?;
                    (t <= max_t).then_some((wall.id(), t))
                })
                .min_by(|(_, a), (_, b)| a.total_cmp(b))
        } else {
            zone_ref
                .static_grid
                .raycast(ray, max_t)
                .and_then(|(index, t)| {
                    zone_ref
                        .statics
                        .get(index as usize)
                        .map(|wall| (wall.id(), t))
                })
        };
        Self::nearest_ray_hit(zone, body, wall)
    }

    /// [`World::raycast`] for a ray on `layer` that reacts to `mask`.
    ///
    /// Walks the zone's boxes instead of the grid: the grid can only answer
    /// "nearest of everything", so skipping a filtered hit would need a second
    /// cast from just past it, and a ray grazing a face makes that cast start
    /// inside the next box. Linear is slower but exact; a game that casts on its
    /// own layer does it a few times a frame, not per pixel.
    pub fn raycast_filtered(
        &self,
        zone: u64,
        ray: &Ray,
        max_t: f32,
        layer: u16,
        mask: u16,
    ) -> Option<RayHit> {
        let zone_ref = self.zone(zone)?;
        let mut best: Option<(HitTarget, f32)> = None;
        let mut consider = |target: HitTarget, t: f32| {
            if t > max_t {
                return;
            }
            // A body wins a tie: standing exactly on a wall is still the thing
            // the ray reached first, same rule as the unfiltered cast.
            let replace = match best {
                None => true,
                Some((HitTarget::Static(_), best_t)) => t <= best_t,
                Some((HitTarget::Body(_), best_t)) => t < best_t,
            };
            if replace {
                best = Some((target, t));
            }
        };
        for wall in &zone_ref.statics {
            if !wall.interacts_with(layer, mask) {
                continue;
            }
            let t = match wall.shape() {
                Shape::Box => ray.hit(&wall.aabb()),
                Shape::Capsule(capsule) => capsule.ray_hit(wall.aabb().center(), ray),
            };
            if let Some(t) = t {
                consider(HitTarget::Static(wall.id()), t);
            }
        }
        for body in &zone_ref.bodies {
            if !interacts(body.layer, body.mask, layer, mask) {
                continue;
            }
            let t = match body.shape {
                Shape::Box => ray.hit(&body.aabb()),
                Shape::Capsule(capsule) => capsule.ray_hit(body.center_mm, ray),
            };
            if let Some(t) = t {
                consider(HitTarget::Body(body.id), t);
            }
        }
        best.map(|(target, t)| RayHit { zone, target, t })
    }

    fn nearest_ray_hit(
        zone: u64,
        body: Option<(u64, f32)>,
        wall: Option<(u64, f32)>,
    ) -> Option<RayHit> {
        match (body, wall) {
            (Some((_, t)), Some((index, wall_t))) if wall_t < t => Some(RayHit {
                zone,
                target: HitTarget::Static(index),
                t: wall_t,
            }),
            (Some((id, t)), _) => Some(RayHit {
                zone,
                target: HitTarget::Body(id),
                t,
            }),
            (None, Some((index, t))) => Some(RayHit {
                zone,
                target: HitTarget::Static(index),
                t,
            }),
            (None, None) => None,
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

fn axis_crossings(origin: f64, dir: f64, bound: f64, limit: f64, out: &mut Vec<f64>) {
    if dir == 0.0 {
        return;
    }
    let t = (bound - origin) / dir;
    if t > 0.0 && t < limit {
        out.push(t);
    }
}

/// Smallest `t` in `[0, limit]` where a continuously differentiable distance
/// function first reaches zero, with a piecewise-quadratic squared distance.
///
/// `breakpoints` are the `t` values where the nearest feature changes (the
/// squared distance is a quadratic `qa t² + qb t + qc` on each open interval);
/// `coeffs(mid)` returns that quadratic for the interval containing `mid`.
fn sweep_entry(
    mut breakpoints: Vec<f64>,
    limit: f64,
    mut coeffs: impl FnMut(f64) -> (f64, f64, f64),
) -> Option<f64> {
    breakpoints.push(0.0);
    breakpoints.push(limit);
    breakpoints.sort_by(|a, b| a.total_cmp(b));
    breakpoints.dedup_by(|a, b| (*a - *b).abs() <= 1.0e-9);
    let eval = |(qa, qb, qc): (f64, f64, f64), t: f64| qa * t * t + qb * t + qc;
    if limit <= 0.0 {
        return (eval(coeffs(0.0), 0.0) <= 0.0).then_some(0.0);
    }
    for window in breakpoints.windows(2) {
        let (lo, hi) = (window[0], window[1]);
        if hi < 0.0 || lo > limit {
            continue;
        }
        let (lo, hi) = (lo.max(0.0), hi.min(limit));
        if hi < lo {
            continue;
        }
        let at_lo = coeffs(lo);
        if eval(at_lo, lo) <= 0.0 {
            return Some(lo);
        }
        let mid = 0.5 * (lo + hi);
        let (qa, qb, qc) = coeffs(mid);
        if qa.abs() <= 1.0e-12 {
            if qb != 0.0 {
                let t = -qc / qb;
                if t > lo && t <= hi {
                    return Some(t);
                }
            }
        } else {
            let disc = qb * qb - 4.0 * qa * qc;
            if disc >= 0.0 {
                let root = disc.sqrt();
                let r1 = (-qb - root) / (2.0 * qa);
                let r2 = (-qb + root) / (2.0 * qa);
                let (low_root, high_root) = if r1 <= r2 { (r1, r2) } else { (r2, r1) };
                // With F(lo) > 0: an upward parabola enters the negative region
                // at its lower root, a downward one leaves it at its upper root.
                let candidate = if qa > 0.0 { low_root } else { high_root };
                if candidate > lo && candidate <= hi {
                    return Some(candidate);
                }
            }
        }
        if eval((qa, qb, qc), hi) <= 0.0 {
            return Some(hi);
        }
    }
    None
}

/// Exact sweep of a sphere (centre `origin`, radius `radius`) along `dir`
/// against an axis-aligned box: the Minkowski sum of the box and the sphere is
/// the box grown by `radius` with rounded edges and corners.
fn sweep_box(origin: [f64; 3], dir: [f64; 3], radius: f64, aabb: &Aabb, limit: f64) -> Option<f64> {
    let min = [aabb.min[0] as f64, aabb.min[1] as f64, aabb.min[2] as f64];
    let max = [aabb.max[0] as f64, aabb.max[1] as f64, aabb.max[2] as f64];
    let mut points = Vec::with_capacity(8);
    for axis in 0..3 {
        axis_crossings(origin[axis], dir[axis], min[axis], limit, &mut points);
        axis_crossings(origin[axis], dir[axis], max[axis], limit, &mut points);
    }
    sweep_entry(points, limit, |mid| {
        let mut qa = 0.0;
        let mut qb = 0.0;
        let mut qc = -radius * radius;
        for axis in 0..3 {
            let p = origin[axis] + dir[axis] * mid;
            let (m, c) = if p < min[axis] {
                (-dir[axis], min[axis] - origin[axis])
            } else if p > max[axis] {
                (dir[axis], origin[axis] - max[axis])
            } else {
                (0.0, 0.0)
            };
            qa += m * m;
            qb += 2.0 * m * c;
            qc += c * c;
        }
        (qa, qb, qc)
    })
}

/// Exact sweep of a sphere (centre `origin`, radius `radius`) along `dir`
/// against a vertical capsule segment (`center`, half height `half_height`):
/// equivalent to a sphere of radius `radius + capsule_radius` against the
/// segment.
fn sweep_capsule(
    origin: [f64; 3],
    dir: [f64; 3],
    radius: f64,
    center: [i64; 3],
    half_height: f64,
    limit: f64,
) -> Option<f64> {
    let cx = center[0] as f64;
    let cy = center[1] as f64;
    let cz = center[2] as f64;
    let low = cy - half_height;
    let high = cy + half_height;
    let mut points = Vec::with_capacity(2);
    axis_crossings(origin[1], dir[1], low, limit, &mut points);
    axis_crossings(origin[1], dir[1], high, limit, &mut points);
    sweep_entry(points, limit, |mid| {
        let mut qa = 0.0;
        let mut qb = 0.0;
        let mut qc = -radius * radius;
        for axis in [0usize, 2] {
            let base = if axis == 0 { cx } else { cz };
            let m = dir[axis];
            let c = origin[axis] - base;
            qa += m * m;
            qb += 2.0 * m * c;
            qc += c * c;
        }
        let py = origin[1] + dir[1] * mid;
        let (m, c) = if py < low {
            (-dir[1], low - origin[1])
        } else if py > high {
            (dir[1], origin[1] - high)
        } else {
            (0.0, 0.0)
        };
        qa += m * m;
        qb += 2.0 * m * c;
        qc += c * c;
        (qa, qb, qc)
    })
}

/// The convex shape a [`World::cast_sphere`] / [`World::cast_capsule`] /
/// [`World::cast_box`] sweep moves. Each variant is centred on the ray origin;
/// every sweep is the exact Minkowski sum of the moving shape and travel, so
/// rounded corners stay rounded.
#[derive(Clone, Copy, Debug)]
enum SweepShape {
    /// Sphere of `radius_mm`.
    Sphere { radius_mm: i64 },
    /// Vertical capsule (same convention as a capsule body).
    Capsule(Capsule),
    /// Axis-aligned box with `half_mm` half extents.
    Box([i64; 3]),
}

impl SweepShape {
    fn is_valid(&self) -> bool {
        match self {
            Self::Sphere { radius_mm } => *radius_mm >= 0,
            Self::Capsule(capsule) => capsule.radius_mm >= 0 && capsule.half_height_mm >= 0,
            Self::Box(half) => half.iter().all(|h| *h >= 0),
        }
    }

    /// Sweep against a static axis-aligned box.
    ///
    /// Every variant is a box/segment "core" swept with a rounding radius:
    /// box ⊕ box adds half extents (radius 0), capsule ⊕ box extends the box
    /// along y by the capsule's half height and rounds by its radius, sphere ⊕
    /// box is the rounded box itself.
    fn sweep_box(&self, origin: [f64; 3], dir: [f64; 3], aabb: &Aabb, limit: f64) -> Option<f64> {
        match self {
            Self::Sphere { radius_mm } => sweep_box(origin, dir, *radius_mm as f64, aabb, limit),
            Self::Capsule(capsule) => {
                let extended = Aabb::new(
                    [
                        aabb.min[0],
                        aabb.min[1] - capsule.half_height_mm,
                        aabb.min[2],
                    ],
                    [
                        aabb.max[0],
                        aabb.max[1] + capsule.half_height_mm,
                        aabb.max[2],
                    ],
                );
                sweep_box(origin, dir, capsule.radius_mm as f64, &extended, limit)
            }
            Self::Box(half) => {
                let extended = Aabb::new(
                    [
                        aabb.min[0] - half[0],
                        aabb.min[1] - half[1],
                        aabb.min[2] - half[2],
                    ],
                    [
                        aabb.max[0] + half[0],
                        aabb.max[1] + half[1],
                        aabb.max[2] + half[2],
                    ],
                );
                sweep_box(origin, dir, 0.0, &extended, limit)
            }
        }
    }

    /// Sweep against a static vertical capsule at `center`.
    ///
    /// Capsule ⊕ capsule merges the two vertical segments (half heights add)
    /// and adds the radii. A sphere is a capsule with zero half height, so the
    /// two round variants share one formula; box ⊕ capsule extends the box
    /// along y by the capsule's half height and rounds it by the capsule radius.
    fn sweep_capsule(
        &self,
        origin: [f64; 3],
        dir: [f64; 3],
        center: [i64; 3],
        target: Capsule,
        limit: f64,
    ) -> Option<f64> {
        match self {
            Self::Sphere { radius_mm } => sweep_capsule(
                origin,
                dir,
                *radius_mm as f64 + target.radius_mm as f64,
                center,
                target.half_height_mm as f64,
                limit,
            ),
            Self::Capsule(capsule) => sweep_capsule(
                origin,
                dir,
                capsule.radius_mm as f64 + target.radius_mm as f64,
                center,
                (capsule.half_height_mm + target.half_height_mm) as f64,
                limit,
            ),
            Self::Box(half) => {
                let reach =
                    |axis: usize| half[axis] + if axis == 1 { target.half_height_mm } else { 0 };
                let extended = Aabb::new(
                    [
                        center[0] - reach(0),
                        center[1] - reach(1),
                        center[2] - reach(2),
                    ],
                    [
                        center[0] + reach(0),
                        center[1] + reach(1),
                        center[2] + reach(2),
                    ],
                );
                sweep_box(origin, dir, target.radius_mm as f64, &extended, limit)
            }
        }
    }

    fn sweep_static(
        &self,
        origin: [f64; 3],
        dir: [f64; 3],
        wall: &StaticBox,
        limit: f64,
    ) -> Option<f64> {
        match wall.shape() {
            Shape::Box => self.sweep_box(origin, dir, &wall.aabb(), limit),
            Shape::Capsule(capsule) => {
                self.sweep_capsule(origin, dir, wall.aabb().center(), capsule, limit)
            }
        }
    }

    fn sweep_body(&self, origin: [f64; 3], dir: [f64; 3], body: &Body, limit: f64) -> Option<f64> {
        match body.shape {
            Shape::Box => self.sweep_box(origin, dir, &body.aabb(), limit),
            Shape::Capsule(capsule) => {
                self.sweep_capsule(origin, dir, body.center_mm, capsule, limit)
            }
        }
    }
}
