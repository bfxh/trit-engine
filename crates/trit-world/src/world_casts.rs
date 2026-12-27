//! Read-side ray casts and swept shape queries.
//!
//! Capsules and rotated boxes are tested by their real shape rather than their
//! grid envelope: a zone containing either falls back to walking the body
//! channel, because 3D DDA can only return the nearest envelope candidate and
//! cannot continue past a corner miss. Rotated box bodies use the exact
//! ray-OBB slab test, the exact 15-axis swept SAT for a box or oriented-box
//! sweep, a local-frame sphere sweep, and the exact capsule-OBB gap root for a
//! capsule sweep.

use super::*;
use crate::body_math::normalize_quat;
use crate::obb::is_rotated_box;
use crate::obb_queries::ray_oriented_box_hit;
use crate::sweep_math::SweepShape;

fn ray_body_hit(body: &Body, ray: &Ray) -> Option<f32> {
    match body.shape {
        Shape::Box if is_rotated_box(body) => {
            ray_oriented_box_hit(ray, body.center_mm, body.orientation_q30, body.half_mm)
        }
        Shape::Box => ray.hit(&body.aabb()),
        Shape::Capsule(capsule) => capsule.ray_hit(body.center_mm, ray),
    }
}

impl World {
    /// Sweeps a sphere of `radius_mm` from `ray.origin` along `ray` and returns
    /// the first body or static box it touches within `max_t`.
    ///
    /// This is the shape-cast counterpart of [`World::raycast`]: `t` is in the
    /// ray direction's units (millimetres for a unit direction / [`Ray::through`])
    /// and is the distance the sphere's centre travels before touching. Touching
    /// at the start reports `0`. Narrow phase is exact against the rounded
    /// shapes: a box is the Minkowski sum of the box and the sphere (rounded
    /// box, not a box inflated by `radius`), a capsule adds the radii to its
    /// vertical segment. Ties go to the body, same as [`World::raycast`]. A
    /// rotated box body is swept by its exact shape: a sphere in the box's
    /// local frame, a capsule with the capsule-OBB gap root, and a box with the
    /// 15-axis swept SAT.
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
    /// by the capsule's half height and the corners round by its radius;
    /// against a rotated box the 15-axis swept SAT finds the exact entry;
    /// a touching start reports `0`; ties go to the body. A negative half
    /// extent, a zero direction or a negative `max_t` returns `None`.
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

    /// Sweeps an oriented box (`half_mm`, `orientation_q30`, centred at
    /// `ray.origin`) along `ray` and returns the first body or static it touches
    /// within `max_t`.
    ///
    /// The orientation is held fixed during the sweep and `orientation_q30` is
    /// normalised before use (a zero quaternion becomes identity). Narrow phase
    /// is exact against the real shapes: against a box (axis-aligned or rotated)
    /// the 15-axis swept SAT finds the exact entry, against a sphere the box is
    /// swept in its local frame, and against a capsule the exact capsule-OBB gap
    /// root is used. A negative half extent, zero direction or negative `max_t`
    /// returns `None`; touching at the start reports `0`; ties go to the body.
    pub fn cast_oriented_box(
        &self,
        zone: u64,
        half_mm: [i64; 3],
        orientation_q30: [i32; 4],
        ray: &Ray,
        max_t: f32,
    ) -> Option<RayHit> {
        self.cast_oriented_box_inner(zone, half_mm, orientation_q30, ray, max_t, None)
    }

    /// [`World::cast_oriented_box`] for an oriented-box sweep on `layer` that
    /// reacts to `mask`.
    #[allow(clippy::too_many_arguments)]
    pub fn cast_oriented_box_filtered(
        &self,
        zone: u64,
        half_mm: [i64; 3],
        orientation_q30: [i32; 4],
        ray: &Ray,
        max_t: f32,
        layer: u16,
        mask: u16,
    ) -> Option<RayHit> {
        self.cast_oriented_box_inner(
            zone,
            half_mm,
            orientation_q30,
            ray,
            max_t,
            Some((layer, mask)),
        )
    }

    fn cast_oriented_box_inner(
        &self,
        zone: u64,
        half_mm: [i64; 3],
        orientation_q30: [i32; 4],
        ray: &Ray,
        max_t: f32,
        filter: Option<(u16, u16)>,
    ) -> Option<RayHit> {
        let orientation = normalize_quat(orientation_q30.map(i128::from));
        self.cast_shape_inner(
            zone,
            SweepShape::OrientedBox {
                half: half_mm.map(|half| half as f64),
                orientation_q30: orientation,
            },
            ray,
            max_t,
            filter,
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

    /// The nearest body or static box along `ray` in `zone`, within `max_t`.
    ///
    /// Both sides are grid marches (3D DDA), so an empty stretch costs cells,
    /// not boxes. Ties go to the body: a body standing exactly on a wall is
    /// still the thing the ray hit first. `t` is in the ray direction's units,
    /// millimetres for a unit direction / [`Ray::through`].
    ///
    /// Capsules are tested by their rounded shape and rotated boxes by their
    /// exact oriented-box slab on the body channel. A zone that contains either
    /// falls back to walking its bodies, because the DDA can only return the
    /// nearest envelope candidate and cannot continue past a corner miss;
    /// all-axis-aligned-box zones keep the grid path.
    pub fn raycast(&self, zone: u64, ray: &Ray, max_t: f32) -> Option<RayHit> {
        let zone_ref = self.zone(zone)?;
        let shaped_body = zone_ref
            .bodies
            .iter()
            .any(|body| body.shape.is_capsule() || is_rotated_box(body));
        let body = if shaped_body {
            // A capsule's envelope can be hit where its rounded cap is not, and a
            // rotated box's envelope can be hit where the oriented box is not.
            // The body grid returns only the nearest envelope candidate and
            // cannot continue past a miss, so such a zone walks its bodies.
            zone_ref
                .bodies
                .iter()
                .filter_map(|body| {
                    let t = ray_body_hit(body, ray)?;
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
            if let Some(t) = ray_body_hit(body, ray) {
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
}
