//! Read-side queries: overlaps, raycasts, counters, body accessors.
//!
//! Split out of `lib.rs` in round 106; `impl World` blocks merge, callers are unchanged.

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

    /// Grid rebuilds since creation (one per zone per tick).
    pub fn grid_rebuilds(&self) -> u64 {
        self.grid_rebuilds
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
