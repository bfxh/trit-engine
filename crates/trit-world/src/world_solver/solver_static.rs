//! `World`: static contact normals, grip / tangent impulses and static contact application.

use super::*;

impl World {
    /// Unit contact normal, in millionths, pointing from the platform surface
    /// to the body centre. A box platform's top is flat; a capsule platform's
    /// top is the sphere at `centre_y + half_height + radius`.
    pub(super) fn contact_normal_millionths(
        body: &Body,
        platform: &StaticBody,
    ) -> Option<[i128; 3]> {
        const SCALE: i128 = 1_000_000;
        match platform.shape() {
            Shape::Box => Some([0, SCALE, 0]),
            Shape::Capsule(capsule) => {
                let top = platform.aabb();
                let center = top.center();
                let top_y = center[1] as i128 + capsule.half_height_mm as i128;
                let normal = [
                    body.center_mm[0] as i128 - center[0] as i128,
                    body.center_mm[1] as i128 - top_y,
                    body.center_mm[2] as i128 - center[2] as i128,
                ];
                let norm_sq = normal.iter().map(|value| value * value).sum::<i128>();
                if norm_sq == 0 {
                    return None;
                }
                let norm = norm_sq.isqrt();
                if norm == 0 {
                    return None;
                }
                Some([
                    normal[0] * SCALE / norm,
                    normal[1] * SCALE / norm,
                    normal[2] * SCALE / norm,
                ])
            }
        }
    }

    /// The M1.123 contact impulse for a sphere on a platform.
    ///
    /// This is a tangential impulse at the contact point, not a positional
    /// carry. `support_velocity` is the platform surface velocity, already
    /// scaled by `friction_permille`. The sphere's contact velocity is
    /// `v + ω × r` with `r = -R n`; the tangential part of its difference from
    /// the platform is reduced by `grip_permille`.
    ///
    /// For a sphere, `I = 2/5 m R²`, so the effective tangential mass is
    /// `2m/7`: the impulse needed to cancel the slip is `-(2m/7) v_slip`. The
    /// same impulse is applied to both linear and angular velocity, which is
    /// what lets an existing spin push the sphere and a moving platform spin
    /// it up. It is one impulse per tick, not a Coulomb normal-force solve:
    /// the world has no gravity or normal impulse. A grip of 0 is not passed
    /// here; it keeps the M1.122 kinematic carry.
    pub(super) fn rolling_grip_impulse(
        body: &Body,
        platform: &StaticBody,
        support_velocity: [i64; 3],
        grip_permille: u16,
    ) -> Option<([i64; 3], [i64; 3])> {
        let normal = Self::contact_normal_millionths(body, platform)?;
        Self::tangent_contact_impulse(body, normal, support_velocity, grip_permille)
    }

    /// Apply a tangential contact impulse to a sphere.
    ///
    /// `normal` is a unit vector scaled by 1e6, pointing from the surface into
    /// the sphere. `surface_velocity` is the velocity of the other surface at
    /// the contact. For a static support it is zero; a platform passes its
    /// friction-scaled support velocity. The same `J` updates linear and angular
    /// velocity, so a rolling sphere can push itself and a moving surface can
    /// spin it up. One impulse per tick, not a Coulomb normal-force solve.
    pub(super) fn tangent_contact_impulse(
        body: &Body,
        normal: [i128; 3],
        surface_velocity: [i64; 3],
        grip_permille: u16,
    ) -> Option<([i64; 3], [i64; 3])> {
        const SCALE: i128 = 1_000_000;
        let radius = body.sphere_radius_mm()?;
        let mass = body.mass as i128;
        if radius <= 0 || mass <= 0 {
            return None;
        }
        let r = [
            -radius as i128 * normal[0] / SCALE,
            -radius as i128 * normal[1] / SCALE,
            -radius as i128 * normal[2] / SCALE,
        ];
        let omega = body.angular_velocity_mrad_s.map(|value| value as i128);
        let velocity = body.velocity_mm_s.map(|value| value as i128);
        let contact = [
            velocity[0] + (omega[1] * r[2] - omega[2] * r[1]) / 1_000,
            velocity[1] + (omega[2] * r[0] - omega[0] * r[2]) / 1_000,
            velocity[2] + (omega[0] * r[1] - omega[1] * r[0]) / 1_000,
        ];
        let relative = [
            contact[0] - surface_velocity[0] as i128,
            contact[1] - surface_velocity[1] as i128,
            contact[2] - surface_velocity[2] as i128,
        ];
        let dot =
            (relative[0] * normal[0] + relative[1] * normal[1] + relative[2] * normal[2]) / SCALE;
        let tangent = [
            relative[0] - normal[0] * dot / SCALE,
            relative[1] - normal[1] * dot / SCALE,
            relative[2] - normal[2] * dot / SCALE,
        ];
        let grip = grip_permille.min(1_000) as i128;
        // J = -v_t * 2m/7 * grip/1000.
        let impulse = [
            -tangent[0] * 2 * mass * grip / (7 * 1_000),
            -tangent[1] * 2 * mass * grip / (7 * 1_000),
            -tangent[2] * 2 * mass * grip / (7 * 1_000),
        ];
        let next_velocity = [
            (velocity[0] + impulse[0] / mass) as i64,
            (velocity[1] + impulse[1] / mass) as i64,
            (velocity[2] + impulse[2] / mass) as i64,
        ];
        let inertia = 2 * mass * radius as i128 * radius as i128 / 5;
        if inertia == 0 {
            return None;
        }
        let torque = [
            r[1] * impulse[2] - r[2] * impulse[1],
            r[2] * impulse[0] - r[0] * impulse[2],
            r[0] * impulse[1] - r[1] * impulse[0],
        ];
        let next_omega = [
            (omega[0] + torque[0] * 1_000 / inertia).clamp(
                -(MAX_BODY_SPIN_MRAD_S as i128),
                MAX_BODY_SPIN_MRAD_S as i128,
            ) as i64,
            (omega[1] + torque[1] * 1_000 / inertia).clamp(
                -(MAX_BODY_SPIN_MRAD_S as i128),
                MAX_BODY_SPIN_MRAD_S as i128,
            ) as i64,
            (omega[2] + torque[2] * 1_000 / inertia).clamp(
                -(MAX_BODY_SPIN_MRAD_S as i128),
                MAX_BODY_SPIN_MRAD_S as i128,
            ) as i64,
        ];
        Some((next_velocity, next_omega))
    }

    /// Unit contact normal, in millionths, pointing from the static surface to
    /// the body centre, if the body's support reaches within `skin_mm`.
    ///
    /// Works for every body shape: a sphere reduces to the classic
    /// centre-versus-radius test, a box uses its support distance
    /// `hx|nx| + hy|ny| + hz|nz|`, and a vertical capsule uses
    /// `radius + half_height·|ny|`. For a box static the normal points from the
    /// closest point of the static envelope to the centre; for a capsule
    /// static it points from the nearest point of the axis segment. A centre
    /// inside the static envelope returns `None`; the solver owns
    /// depenetration.
    pub(super) fn static_contact_normal_millionths(
        body: &Body,
        wall: &StaticBody,
        skin_mm: i64,
        center: [i64; 3],
    ) -> Option<[i128; 3]> {
        const SCALE: i128 = 1_000_000;
        let (delta, gap_limit) = match wall.shape() {
            Shape::Box => {
                let aabb = wall.aabb();
                let closest = [
                    center[0].clamp(aabb.min[0], aabb.max[0]),
                    center[1].clamp(aabb.min[1], aabb.max[1]),
                    center[2].clamp(aabb.min[2], aabb.max[2]),
                ];
                (
                    [
                        center[0] as i128 - closest[0] as i128,
                        center[1] as i128 - closest[1] as i128,
                        center[2] as i128 - closest[2] as i128,
                    ],
                    None,
                )
            }
            Shape::Capsule(capsule) => {
                let aabb = wall.aabb();
                let axis = aabb.center();
                let low = axis[1] as i128 - capsule.half_height_mm as i128;
                let high = axis[1] as i128 + capsule.half_height_mm as i128;
                let nearest_y = (center[1] as i128).clamp(low, high);
                (
                    [
                        center[0] as i128 - axis[0] as i128,
                        center[1] as i128 - nearest_y,
                        center[2] as i128 - axis[2] as i128,
                    ],
                    Some(capsule.radius_mm.max(0) as i128 * SCALE + skin_mm as i128 * SCALE),
                )
            }
        };
        let norm_sq = delta[0] * delta[0] + delta[1] * delta[1] + delta[2] * delta[2];
        if norm_sq == 0 {
            return None;
        }
        let norm = norm_sq.isqrt();
        if norm == 0 {
            return None;
        }
        let normal = [
            delta[0] * SCALE / norm,
            delta[1] * SCALE / norm,
            delta[2] * SCALE / norm,
        ];
        let limit = support_millionths(body, normal) + gap_limit.unwrap_or(skin_mm as i128 * SCALE);
        if norm * SCALE > limit {
            return None;
        }
        Some(normal)
    }

    /// Give every body touching a static surface its contact grip impulse.
    ///
    /// Spheres keep the M1.123 closed-form `2m/7` tangential impulse that turns
    /// sliding into rolling. A box or a capsule gets the single-contact-point
    /// impulse built on its inertia tensor and orientation: tangential slip at
    /// the support point is cancelled by `grip_permille`, changing both linear
    /// and angular velocity (a sliding box picks up roll spin, a tumbling one
    /// is slowed by the surface).
    ///
    /// All static contacts are applied in static-table order, not only the
    /// upward one; a body in a floor-wall corner therefore gets both tangential
    /// constraints in one Gauss-Seidel pass. Platforms are skipped: they have
    /// their own support path and must not receive the impulse twice. The query
    /// is expanded by [`RIDE_SKIN_MM`] because the solver leaves a small gap at
    /// rest.
    pub(super) fn apply_static_contacts(&mut self) {
        let mut driven: Vec<(u64, u64, [i64; 3], [i64; 3])> = Vec::new();
        for zone in &self.zones {
            for body in &zone.bodies {
                if body.mass == 0 || self.is_sleeping(zone.id, body.id) {
                    continue;
                }
                // Use the pre-solver centre: a body may have rolled or slid a
                // long way off a curved cap during this tick, but the contact
                // that applied the impulse is the one at the start of the step.
                let center = body.prev_center_mm;
                let skin = RIDE_SKIN_MM;
                let query = Aabb::new(
                    [
                        center[0] - body.half_mm[0] - skin,
                        center[1] - body.half_mm[1] - skin,
                        center[2] - body.half_mm[2] - skin,
                    ],
                    [
                        center[0] + body.half_mm[0] + skin,
                        center[1] + body.half_mm[1] + skin,
                        center[2] + body.half_mm[2] + skin,
                    ],
                );
                let mut local = *body;
                for index in zone.static_grid.query(query) {
                    let Some(wall) = zone.statics.get(index as usize) else {
                        continue;
                    };
                    if self.platforms.contains_key(&wall.id())
                        || !wall.interacts_with(body.layer, body.mask)
                    {
                        continue;
                    }
                    let Some(normal) =
                        Self::static_contact_normal_millionths(&local, wall, skin, center)
                    else {
                        continue;
                    };
                    let grip = self
                        .static_rolling_grips
                        .get(&wall.id())
                        .copied()
                        .unwrap_or(DEFAULT_STATIC_ROLLING_GRIP_PERMILLE);
                    if grip == 0 {
                        continue;
                    }
                    if body.is_sphere() {
                        let radius = body.sphere_radius_mm().unwrap_or(0);
                        if radius <= 0 {
                            continue;
                        }
                        if let Some((velocity, omega)) =
                            Self::tangent_contact_impulse(&local, normal, [0; 3], grip)
                        {
                            local.velocity_mm_s = velocity;
                            local.angular_velocity_mrad_s = omega;
                        }
                    } else if let Some((velocity, omega)) =
                        solid_contact_impulse(&local, normal, [0; 3], grip)
                    {
                        local.velocity_mm_s = velocity;
                        local.angular_velocity_mrad_s = omega;
                    }
                }
                if local.velocity_mm_s != body.velocity_mm_s
                    || local.angular_velocity_mrad_s != body.angular_velocity_mrad_s
                {
                    driven.push((
                        zone.id,
                        body.id,
                        local.velocity_mm_s,
                        local.angular_velocity_mrad_s,
                    ));
                }
            }
        }
        for (zone, id, velocity, omega) in driven {
            self.sim.space_mut(zone).set_velocity(id, velocity);
            if let Some(zone_ref) = self.zones.iter_mut().find(|zone_ref| zone_ref.id == zone) {
                if let Some(body) = zone_ref.bodies.iter_mut().find(|body| body.id == id) {
                    body.velocity_mm_s = velocity;
                    body.angular_velocity_mrad_s = omega;
                }
            }
        }
    }
}
