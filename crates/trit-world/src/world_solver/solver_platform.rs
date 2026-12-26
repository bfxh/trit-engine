//! `World`: advancing riding platforms.
//!
//! Split out of `world_solver.rs` in round 107; same code, own module.

use super::*;

impl World {
    /// Move every platform by `velocity * dt` and carry its riders.
    ///
    /// Riders are found on the *old* shape: a body whose bottom sits on the top
    /// surface and whose centre is over the rideable footprint (a rectangle for
    /// a box platform, a spherical cap for a capsule platform). They move by the
    /// platform's delta, not by its velocity — the carry is positional, and the
    /// solver still integrates each body's own velocity on top. The sideways
    /// part of that delta is scaled by `friction_permille`; vertical motion is
    /// always carried. A body the platform sweeps through without standing on
    /// it is not carried; it becomes
    /// a [`StaticSweep`].
    ///
    /// A sphere with a positive effective `rolling_grip_permille` is the
    /// exception: its horizontal motion is an impulse at the contact, applied
    /// to both linear and angular velocity, not a velocity blend. The carry
    /// then only covers the residual `delta - v_new·dt`, so the platform still
    /// moves the sphere with it while the solver integrates the new velocity;
    /// a stationary platform applies the impulse but carries nothing, which is
    /// what lets a spinning ball start moving. The vertical delta is always
    /// carried, so lifts never become vertical velocity.
    ///
    /// Returns the support map as it was at the start of the tick. The map is
    /// fed to [`World::rebuild_support`] after the solver has run, which is the
    /// only place that can tell whether the carry actually kept the body on the
    /// platform.
    pub(super) fn advance_platforms(&mut self, dt_ns: u64) -> HashMap<(u64, u64), [i64; 3]> {
        let mut riding_before = HashMap::new();
        for zone in &self.zones {
            for body in &zone.bodies {
                if body.support_velocity_mm_s != [0; 3] {
                    riding_before.insert((zone.id, body.id), body.support_velocity_mm_s);
                }
            }
        }
        if self.platforms.is_empty() || dt_ns == 0 {
            return riding_before;
        }
        let mut ids: Vec<u64> = self.platforms.keys().copied().collect();
        ids.sort_unstable();
        let mut sweeps = Vec::new();
        let mut moved: Vec<(u64, u64, Aabb)> = Vec::new();
        let mut carried: Vec<(u64, Vec<(u64, Aabb)>)> = Vec::new();
        let mut driven: Vec<(u64, u64, [i64; 3], [i64; 3])> = Vec::new();
        let mut prevs: Vec<(u64, Aabb)> = Vec::new();
        for id in ids {
            let Some(platform) = self.platforms.get(&id).copied() else {
                continue;
            };
            let delta = platform
                .velocity_mm_s
                .map(|v| (v as i128 * dt_ns as i128 / 1_000_000_000) as i64);
            let Some(zone_ref) = self.zones.iter_mut().find(|z| z.id == platform.zone) else {
                continue;
            };
            let Some(index) = zone_ref.statics.iter().position(|wall| wall.id() == id) else {
                continue;
            };
            let previous = zone_ref.statics[index];
            let old = previous.aabb();
            // Record the pair even when this tick's delta rounds to zero: the
            // platform stopped, so the view must stop between the same two
            // boxes, not replay last tick's motion.
            prevs.push((id, old));
            if delta == [0, 0, 0] && platform.rolling_grip_permille == 0 {
                continue;
            }
            let mut new = old;
            for axis in 0..3 {
                new.min[axis] += delta[axis];
                new.max[axis] += delta[axis];
            }
            let mut riders: Vec<(u64, Aabb)> = Vec::new();
            for body in &zone_ref.bodies {
                if !interacts(previous.layer(), previous.mask(), body.layer, body.mask) {
                    continue;
                }
                if Self::rides_platform(body, &previous) {
                    let support = Self::support_velocity(
                        body,
                        &previous,
                        platform.velocity_mm_s,
                        platform.friction_permille,
                    );
                    let grip = platform.rolling_grip_permille.min(1_000);
                    let impulse = if body.is_sphere() && grip > 0 && platform.friction_permille > 0
                    {
                        Self::rolling_grip_impulse(body, &previous, support, grip)
                    } else {
                        None
                    };
                    if let Some((velocity, omega)) = impulse {
                        // The impulse already carries the platform's tangent
                        // motion in both v and ω. Remove only the part the
                        // solver will integrate from the positional carry, so
                        // the platform does not move the sphere twice. A
                        // stationary platform has no carry: the impulse is
                        // free to start a spinning ball.
                        riding_before.insert((platform.zone, body.id), [0; 3]);
                        driven.push((platform.zone, body.id, velocity, omega));
                        let dt = dt_ns as i128;
                        let residual = |delta: i64, velocity: i64| -> i64 {
                            if delta == 0 {
                                0
                            } else {
                                (delta as i128 - velocity as i128 * dt / 1_000_000_000) as i64
                            }
                        };
                        let mut carried = body.aabb();
                        for (axis, value) in [
                            residual(delta[0], velocity[0]),
                            delta[1],
                            residual(delta[2], velocity[2]),
                        ]
                        .into_iter()
                        .enumerate()
                        {
                            carried.min[axis] += value;
                            carried.max[axis] += value;
                        }
                        riders.push((body.id, carried));
                        continue;
                    }
                    riding_before.insert((platform.zone, body.id), support);
                    let friction = platform.friction_permille.min(1_000) as i128;
                    let carried_delta = [
                        (delta[0] as i128 * friction / 1_000) as i64,
                        delta[1],
                        (delta[2] as i128 * friction / 1_000) as i64,
                    ];
                    let mut carried = body.aabb();
                    for axis in 0..3 {
                        carried.min[axis] += carried_delta[axis];
                        carried.max[axis] += carried_delta[axis];
                    }
                    riders.push((body.id, carried));
                }
            }
            let rider_ids: Vec<u64> = riders.iter().map(|(id, _)| *id).collect();
            let next = previous.moved_to(new.center());
            let new = next.aabb();
            zone_ref.statics[index] = next;
            rebuild_static_grid(zone_ref);
            collect_sweeps(
                SweepEdit {
                    zone: platform.zone,
                    geometry: id,
                    old,
                    new,
                    shape: previous.shape(),
                    layer: previous.layer(),
                    mask: previous.mask(),
                },
                &zone_ref.bodies,
                &rider_ids,
                &mut sweeps,
            );
            carried.push((platform.zone, riders));
            moved.push((platform.zone, id, new));
        }
        for (id, old) in prevs {
            self.static_prev.insert(id, old);
        }
        for (zone, id, aabb) in moved {
            self.sim.space_mut(zone).set_static_aabb(id, aabb);
        }
        // Positions live in the solver; the world's own copies catch up at the
        // end of `tick`. Moving them here as well would make the solver overwrite
        // the carry in the same tick.
        for (zone, riders) in carried {
            let space = self.sim.space_mut(zone);
            for (id, aabb) in riders {
                space.place_body(id, aabb);
            }
        }
        // A gripped sphere's horizontal motion and spin are integrated by the
        // solver / orientation step from this impulse; a non-gripped rider
        // keeps its old velocity.
        for (zone, id, velocity, omega) in driven {
            self.sim.space_mut(zone).set_velocity(id, velocity);
            if let Some(zone_ref) = self.zones.iter_mut().find(|zone_ref| zone_ref.id == zone) {
                if let Some(body) = zone_ref.bodies.iter_mut().find(|body| body.id == id) {
                    body.velocity_mm_s = velocity;
                    body.angular_velocity_mrad_s = omega;
                }
            }
        }
        self.pending_sweeps.extend(sweeps);
        riding_before
    }
}
