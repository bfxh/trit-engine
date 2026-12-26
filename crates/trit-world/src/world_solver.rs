//! `tick(dt_ns)`: platform advance, contact solver, spin integration, trigger observation.
//!
//! Split out of `lib.rs` in round 106; `impl World` blocks merge, callers are unchanged.

use super::*;

impl World {
    /// Advance every zone by `dt_ns`, then rebuild its grid.
    pub fn tick(&mut self, dt_ns: u64) -> WorldStats {
        // Platforms move first: a rider has to be carried before the solver
        // integrates it, or every lift starts with the body one delta inside the
        // floor and the step spends itself depenetrating.
        let support_before = self.advance_platforms(dt_ns);
        // The edits made since the previous tick become this tick's record, the
        // same one-tick shape contacts use: a tick that saw no edits reports none.
        self.static_sweeps = std::mem::take(&mut self.pending_sweeps);
        let solver = self.sim.step(dt_ns);
        let mut current: Vec<Contact> = self.sim.contacts().copied().collect();
        if self.sim.contacts_enabled() {
            current.sort_by(pair_cmp);
            self.contact_events = diff_contacts(&self.prev_contacts, &current);
            self.prev_contacts = current.clone();
        } else {
            self.prev_contacts.clear();
            self.contact_events.clear();
        }
        self.contacts = current;
        self.ticks += 1;
        let mut rebuilds = 0u64;
        let mut bodies = 0u64;
        for zone in &mut self.zones {
            let Some(space) = self.sim.space(zone.id) else {
                continue;
            };
            for body in &mut zone.bodies {
                let Some(mover) = space.mover(body.id) else {
                    continue;
                };
                body.prev_center_mm = body.center_mm;
                body.center_mm = mover.body().center();
                body.velocity_mm_s = mover.velocity();
                body.stuck_ticks = mover.blocked_ticks();
                bodies += 1;
            }
            zone.grid.clear();
            for body in &zone.bodies {
                zone.grid.insert(body.aabb());
            }
            rebuilds += 1;
        }
        self.grid_rebuilds += rebuilds;
        self.apply_static_contacts();
        self.apply_sphere_contacts();
        self.rebuild_support(support_before, dt_ns > 0);
        self.integrate_spins(dt_ns);
        self.observe_triggers();
        let stats = WorldStats {
            ticks: self.ticks,
            bodies,
            grid_rebuilds: rebuilds,
            solver,
        };
        self.last_stats = Some(stats);
        stats
    }

    /// Component-wise velocity addition without wrapping on extreme inputs.
    fn add_velocity(a: [i64; 3], b: [i64; 3]) -> [i64; 3] {
        [
            a[0].saturating_add(b[0]),
            a[1].saturating_add(b[1]),
            a[2].saturating_add(b[2]),
        ]
    }

    /// Whether a body is standing on a platform's top surface.
    ///
    /// A box platform uses its rectangular top: a box rides when its envelope
    /// overlaps the footprint, and a capsule rides when its bottom point — the
    /// centre in x/z — is over that footprint. A capsule platform's top is a
    /// spherical cap, not the envelope's flat top: at horizontal distance `d`
    /// from its axis the surface is `centre_y + half_height + sqrt(r² - d²)`.
    /// A box rider touches the highest point under its footprint; a capsule
    /// rider touches the platform's top sphere with its own bottom sphere. A
    /// box rider's centre must stay over the disc so it cannot overhang; a
    /// capsule rider's centre may sit outside the disc because its bottom sphere
    /// still reaches the cap.
    fn rides_platform(body: &Body, platform: &StaticBox) -> bool {
        let top = platform.aabb();
        let aabb = body.aabb();
        match platform.shape() {
            Shape::Box => {
                let vertical = (aabb.min[1] - top.max[1]).abs() <= RIDE_SKIN_MM;
                if !vertical {
                    return false;
                }
                match body.shape {
                    Shape::Box => {
                        aabb.max[0] > top.min[0]
                            && aabb.min[0] < top.max[0]
                            && aabb.max[2] > top.min[2]
                            && aabb.min[2] < top.max[2]
                    }
                    Shape::Capsule(_) => {
                        body.center_mm[0] >= top.min[0]
                            && body.center_mm[0] <= top.max[0]
                            && body.center_mm[2] >= top.min[2]
                            && body.center_mm[2] <= top.max[2]
                    }
                }
            }
            Shape::Capsule(capsule) => {
                let center = top.center();
                let dx = body.center_mm[0] as i128 - center[0] as i128;
                let dz = body.center_mm[2] as i128 - center[2] as i128;
                let radius = capsule.radius_mm as i128;
                let distance_sq = dx * dx + dz * dz;
                // A box may overhang, so its centre must stay over the disc. A
                // capsule's bottom sphere can touch the cap from outside the
                // disc; its reach is the two radii together.
                let limit = match body.shape {
                    Shape::Box => radius,
                    Shape::Capsule(body_capsule) => radius + body_capsule.radius_mm as i128,
                };
                if distance_sq > limit * limit {
                    return false;
                }
                let surface_y = match body.shape {
                    Shape::Box => {
                        // The cap is highest where it is closest to the axis;
                        // a flat box bottom rests on that highest point.
                        let nearest_x = center[0].clamp(aabb.min[0], aabb.max[0]) as i128;
                        let nearest_z = center[2].clamp(aabb.min[2], aabb.max[2]) as i128;
                        let ndx = nearest_x - center[0] as i128;
                        let ndz = nearest_z - center[2] as i128;
                        let nearest_sq = ndx * ndx + ndz * ndz;
                        center[1] as i128
                            + capsule.half_height_mm as i128
                            + (radius * radius - nearest_sq).max(0).isqrt()
                    }
                    Shape::Capsule(body_capsule) => {
                        let body_radius = body_capsule.radius_mm as i128;
                        let reach = radius + body_radius;
                        let separation_sq = reach * reach - distance_sq;
                        center[1] as i128
                            + capsule.half_height_mm as i128
                            + separation_sq.max(0).isqrt()
                            - body_radius
                    }
                };
                (aabb.min[1] as i128 - surface_y).abs() <= RIDE_SKIN_MM as i128
            }
        }
    }

    /// The platform velocity a rider can inherit at its contact.
    ///
    /// A box platform's top is flat, so the whole velocity is tangent after
    /// `friction_permille` scales it. A capsule platform's cap is curved: the
    /// horizontal part of the platform velocity is projected onto the contact
    /// tangent plane. The vertical part still lifts the rider because the carry
    /// is positional. The projection can give the recorded velocity a vertical
    /// component; that is the down-slope exit from the cap. A sphere's spin is
    /// separate: [`World::rolling_spin`] turns this tangent velocity into an
    /// angular velocity, while a box or segmented capsule never rotates.
    fn support_velocity(
        body: &Body,
        platform: &StaticBody,
        velocity: [i64; 3],
        friction_permille: u16,
    ) -> [i64; 3] {
        let friction = friction_permille.min(1_000) as i128;
        let hx = velocity[0] as i128 * friction / 1_000;
        let hz = velocity[2] as i128 * friction / 1_000;
        let Shape::Capsule(capsule) = platform.shape() else {
            return [hx as i64, velocity[1], hz as i64];
        };
        if hx == 0 && hz == 0 {
            return [0, velocity[1], 0];
        }
        let top = platform.aabb();
        let center = top.center();
        let radius = capsule.radius_mm as i128;
        if radius <= 0 {
            return velocity;
        }
        let (nx, ny, nz) = match body.shape {
            Shape::Capsule(body_capsule) => {
                let bottom_y = body.center_mm[1] as i128 - body_capsule.half_height_mm as i128;
                (
                    body.center_mm[0] as i128 - center[0] as i128,
                    bottom_y - (center[1] as i128 + capsule.half_height_mm as i128),
                    body.center_mm[2] as i128 - center[2] as i128,
                )
            }
            Shape::Box => {
                let aabb = body.aabb();
                let nearest_x = center[0].clamp(aabb.min[0], aabb.max[0]) as i128;
                let nearest_z = center[2].clamp(aabb.min[2], aabb.max[2]) as i128;
                let ndx = nearest_x - center[0] as i128;
                let ndz = nearest_z - center[2] as i128;
                let cap = (radius * radius - ndx * ndx - ndz * ndz).max(0).isqrt();
                (ndx, cap, ndz)
            }
        };
        let norm_sq = nx * nx + ny * ny + nz * nz;
        if norm_sq == 0 {
            return velocity;
        }
        let dot = hx * nx + hz * nz;
        [
            (hx - dot * nx / norm_sq) as i64,
            (velocity[1] as i128 - dot * ny / norm_sq) as i64,
            (hz - dot * nz / norm_sq) as i64,
        ]
    }

    /// Unit contact normal, in millionths, pointing from the platform surface
    /// to the body centre. A box platform's top is flat; a capsule platform's
    /// top is the sphere at `centre_y + half_height + radius`.
    fn contact_normal_millionths(body: &Body, platform: &StaticBody) -> Option<[i128; 3]> {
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
    fn rolling_grip_impulse(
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
    fn tangent_contact_impulse(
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

    /// Unit normal from a static surface to a sphere, if it is within the
    /// contact skin. Any static face is valid now: floor tops, side walls and
    /// ceilings all use the same tangential impulse. A sphere whose centre is
    /// inside the static envelope returns `None`; the solver owns depenetration.
    fn static_contact_normal_millionths(
        body: &Body,
        wall: &StaticBody,
        skin_mm: i64,
        center: [i64; 3],
    ) -> Option<[i128; 3]> {
        const SCALE: i128 = 1_000_000;
        let radius = body.sphere_radius_mm()?;
        let (delta, limit) = match wall.shape() {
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
                    radius as i128 + skin_mm as i128,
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
                    radius as i128 + capsule.radius_mm as i128 + skin_mm as i128,
                )
            }
        };
        let norm_sq = delta[0] * delta[0] + delta[1] * delta[1] + delta[2] * delta[2];
        if norm_sq == 0 {
            return None;
        }
        let norm = norm_sq.isqrt();
        if norm > limit {
            return None;
        }
        Some([
            delta[0] * SCALE / norm,
            delta[1] * SCALE / norm,
            delta[2] * SCALE / norm,
        ])
    }

    /// Give every sphere touching a static surface the M1.123 tangential
    /// impulse. Static surfaces have zero velocity, so this turns sliding into
    /// rolling and lets an existing spin push the sphere.
    ///
    /// All static contacts are applied in static-table order, not only the
    /// upward one; a ball in a floor-wall corner therefore gets both tangential
    /// constraints in one Gauss-Seidel pass. Platforms are skipped: they have
    /// their own support path and must not receive the impulse twice. The query
    /// is expanded by [`RIDE_SKIN_MM`] because the solver leaves a small gap at
    /// rest.
    fn apply_static_contacts(&mut self) {
        let mut driven: Vec<(u64, u64, [i64; 3], [i64; 3])> = Vec::new();
        for zone in &self.zones {
            for body in &zone.bodies {
                if !body.is_sphere() || body.mass == 0 {
                    continue;
                }
                let radius = body.sphere_radius_mm().unwrap_or(0);
                if radius <= 0 {
                    continue;
                }
                // Use the pre-solver centre: the sphere may have rolled a long
                // way off a curved cap during this tick, but the contact that
                // applied the impulse is the one at the start of the step.
                let center = body.prev_center_mm;
                let skin = RIDE_SKIN_MM;
                let query = Aabb::new(
                    [
                        center[0] - radius - skin,
                        center[1] - radius - skin,
                        center[2] - radius - skin,
                    ],
                    [
                        center[0] + radius + skin,
                        center[1] + radius + skin,
                        center[2] + radius + skin,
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
                    if let Some((velocity, omega)) =
                        Self::tangent_contact_impulse(&local, normal, [0; 3], grip)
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

    /// Tangential impulse between two spheres.
    ///
    /// `normal` points from `b` into `a`. The contact points are `-Ra n` on a
    /// and `+Rb n` on b; both linear and angular velocities change, with equal
    /// and opposite impulses. The effective tangential mass of two spheres is
    /// `2·ma·mb / (7·(ma+mb))`; `grip` is applied as a fraction of that. This is
    /// one ideal impulse per pair per tick, not a persistent Coulomb contact.
    fn sphere_pair_impulse(
        a: &Body,
        b: &Body,
        normal: [i128; 3],
        grip_permille: u16,
    ) -> Option<SpherePairImpulse> {
        const SCALE: i128 = 1_000_000;
        let radius_a = a.sphere_radius_mm()?;
        let radius_b = b.sphere_radius_mm()?;
        let mass_a = a.mass as i128;
        let mass_b = b.mass as i128;
        if radius_a <= 0 || radius_b <= 0 || mass_a <= 0 || mass_b <= 0 {
            return None;
        }
        let ra = [
            -radius_a as i128 * normal[0] / SCALE,
            -radius_a as i128 * normal[1] / SCALE,
            -radius_a as i128 * normal[2] / SCALE,
        ];
        let rb = [
            radius_b as i128 * normal[0] / SCALE,
            radius_b as i128 * normal[1] / SCALE,
            radius_b as i128 * normal[2] / SCALE,
        ];
        let omega_a = a.angular_velocity_mrad_s.map(|value| value as i128);
        let omega_b = b.angular_velocity_mrad_s.map(|value| value as i128);
        let velocity_a = a.velocity_mm_s.map(|value| value as i128);
        let velocity_b = b.velocity_mm_s.map(|value| value as i128);
        let contact_a = [
            velocity_a[0] + (omega_a[1] * ra[2] - omega_a[2] * ra[1]) / 1_000,
            velocity_a[1] + (omega_a[2] * ra[0] - omega_a[0] * ra[2]) / 1_000,
            velocity_a[2] + (omega_a[0] * ra[1] - omega_a[1] * ra[0]) / 1_000,
        ];
        let contact_b = [
            velocity_b[0] + (omega_b[1] * rb[2] - omega_b[2] * rb[1]) / 1_000,
            velocity_b[1] + (omega_b[2] * rb[0] - omega_b[0] * rb[2]) / 1_000,
            velocity_b[2] + (omega_b[0] * rb[1] - omega_b[1] * rb[0]) / 1_000,
        ];
        let relative = [
            contact_a[0] - contact_b[0],
            contact_a[1] - contact_b[1],
            contact_a[2] - contact_b[2],
        ];
        let dot =
            (relative[0] * normal[0] + relative[1] * normal[1] + relative[2] * normal[2]) / SCALE;
        let tangent = [
            relative[0] - normal[0] * dot / SCALE,
            relative[1] - normal[1] * dot / SCALE,
            relative[2] - normal[2] * dot / SCALE,
        ];
        let grip = grip_permille.min(1_000) as i128;
        // J = -v_t * 2·ma·mb/(7·(ma+mb)) * grip/1000.
        let denominator = 7 * (mass_a + mass_b) * 1_000;
        let impulse = [
            -tangent[0] * 2 * mass_a * mass_b * grip / denominator,
            -tangent[1] * 2 * mass_a * mass_b * grip / denominator,
            -tangent[2] * 2 * mass_a * mass_b * grip / denominator,
        ];
        let next_velocity_a = [
            (velocity_a[0] + impulse[0] / mass_a) as i64,
            (velocity_a[1] + impulse[1] / mass_a) as i64,
            (velocity_a[2] + impulse[2] / mass_a) as i64,
        ];
        let next_velocity_b = [
            (velocity_b[0] - impulse[0] / mass_b) as i64,
            (velocity_b[1] - impulse[1] / mass_b) as i64,
            (velocity_b[2] - impulse[2] / mass_b) as i64,
        ];
        let inertia_a = 2 * mass_a * radius_a as i128 * radius_a as i128 / 5;
        let inertia_b = 2 * mass_b * radius_b as i128 * radius_b as i128 / 5;
        if inertia_a == 0 || inertia_b == 0 {
            return None;
        }
        let torque_a = [
            ra[1] * impulse[2] - ra[2] * impulse[1],
            ra[2] * impulse[0] - ra[0] * impulse[2],
            ra[0] * impulse[1] - ra[1] * impulse[0],
        ];
        let torque_b = [
            rb[1] * -impulse[2] - rb[2] * -impulse[1],
            rb[2] * -impulse[0] - rb[0] * -impulse[2],
            rb[0] * -impulse[1] - rb[1] * -impulse[0],
        ];
        let clamp_spin = |value: i128| {
            value.clamp(
                -(MAX_BODY_SPIN_MRAD_S as i128),
                MAX_BODY_SPIN_MRAD_S as i128,
            ) as i64
        };
        Some((
            next_velocity_a,
            [
                clamp_spin(omega_a[0] + torque_a[0] * 1_000 / inertia_a),
                clamp_spin(omega_a[1] + torque_a[1] * 1_000 / inertia_a),
                clamp_spin(omega_a[2] + torque_a[2] * 1_000 / inertia_a),
            ],
            next_velocity_b,
            [
                clamp_spin(omega_b[0] + torque_b[0] * 1_000 / inertia_b),
                clamp_spin(omega_b[1] + torque_b[1] * 1_000 / inertia_b),
                clamp_spin(omega_b[2] + torque_b[2] * 1_000 / inertia_b),
            ],
        ))
    }

    /// Apply tangential friction between touching spheres.
    ///
    /// Pairs are visited once, in body-table order, and the first pair's impulse
    /// is visible to the next pair through the local body table. Only the
    /// tangent is touched; the normal response and depenetration stay in
    /// `trit-sim`. The body grid is the broad phase, expanded by [`RIDE_SKIN_MM`].
    fn apply_sphere_contacts(&mut self) {
        const SCALE: i128 = 1_000_000;
        let mut driven: Vec<(u64, u64, [i64; 3], [i64; 3])> = Vec::new();
        for zone in &self.zones {
            let mut local = zone.bodies.clone();
            // The live body grid was rebuilt after the solver, so it holds
            // end-of-step centres. A fast pair can be touching at the start and
            // far apart at the end; build a small start-of-step sphere grid for
            // the broad phase instead of querying the live one.
            let mut start_grid = Grid::new(zone.grid.cell_mm());
            let mut sphere_indices: Vec<usize> = Vec::new();
            for (index, body) in local.iter().enumerate() {
                if !body.is_sphere() || body.mass == 0 {
                    continue;
                }
                let radius = body.sphere_radius_mm().unwrap_or(0);
                if radius <= 0 {
                    continue;
                }
                start_grid.insert(Aabb::cube(body.prev_center_mm, radius + RIDE_SKIN_MM));
                sphere_indices.push(index);
            }
            for slot in 0..sphere_indices.len() {
                let i = sphere_indices[slot];
                let radius = local[i].sphere_radius_mm().unwrap_or(0);
                if radius <= 0 {
                    continue;
                }
                let query = Aabb::cube(local[i].prev_center_mm, radius + RIDE_SKIN_MM);
                for index in start_grid.query(query) {
                    let j = sphere_indices[index as usize];
                    if j <= i {
                        continue;
                    }
                    let other = local[j];
                    if !other.is_sphere() || other.mass == 0 {
                        continue;
                    }
                    if !interacts(local[i].layer, local[i].mask, other.layer, other.mask) {
                        continue;
                    }
                    let radius_a = local[i].sphere_radius_mm().unwrap_or(0);
                    let radius_b = other.sphere_radius_mm().unwrap_or(0);
                    if radius_a <= 0 || radius_b <= 0 {
                        continue;
                    }
                    // Contact geometry comes from the start of the step, as
                    // with static contacts: the solver may already have moved
                    // the pair apart by `velocity * dt`.
                    let delta = [
                        local[i].prev_center_mm[0] as i128 - other.prev_center_mm[0] as i128,
                        local[i].prev_center_mm[1] as i128 - other.prev_center_mm[1] as i128,
                        local[i].prev_center_mm[2] as i128 - other.prev_center_mm[2] as i128,
                    ];
                    let norm_sq = delta[0] * delta[0] + delta[1] * delta[1] + delta[2] * delta[2];
                    if norm_sq == 0 {
                        continue;
                    }
                    let norm = norm_sq.isqrt();
                    if norm > radius_a as i128 + radius_b as i128 + RIDE_SKIN_MM as i128 {
                        continue;
                    }
                    let normal = [
                        delta[0] * SCALE / norm,
                        delta[1] * SCALE / norm,
                        delta[2] * SCALE / norm,
                    ];
                    if let Some((va, wa, vb, wb)) = Self::sphere_pair_impulse(
                        &local[i],
                        &other,
                        normal,
                        SPHERE_PAIR_GRIP_PERMILLE,
                    ) {
                        local[i].velocity_mm_s = va;
                        local[i].angular_velocity_mrad_s = wa;
                        local[j].velocity_mm_s = vb;
                        local[j].angular_velocity_mrad_s = wb;
                    }
                }
            }
            for (index, original) in zone.bodies.iter().enumerate() {
                let updated = &local[index];
                if updated.velocity_mm_s != original.velocity_mm_s
                    || updated.angular_velocity_mrad_s != original.angular_velocity_mrad_s
                {
                    driven.push((
                        zone.id,
                        original.id,
                        updated.velocity_mm_s,
                        updated.angular_velocity_mrad_s,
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
    fn advance_platforms(&mut self, dt_ns: u64) -> HashMap<(u64, u64), [i64; 3]> {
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

    /// Recompute which bodies a platform is actually supporting after a tick.
    ///
    /// `before` is the support map captured before the carry. A body that was
    /// supported then but is not supported now has just left (jumped, stepped
    /// off, was stopped by a wall, or lost its platform); its last support
    /// velocity is added to its own velocity exactly once. A body that is still
    /// supported keeps its own solver velocity and only records the platform
    /// velocity, so the next carry cannot double-apply it. `inherit` is false
    /// for a zero-dt tick, which must not invent momentum.
    /// Kinematic rolling spin for a supported sphere.
    ///
    /// The effective centre velocity is the body's own velocity plus the
    /// residual platform tangent velocity recorded by
    /// [`Self::support_velocity`]. For a gripped sphere that residual is zero:
    /// the platform motion is already in the body's velocity. For a sphere of
    /// radius `R` on a surface with unit normal `n`, rolling without slipping
    /// gives `ω = (n × v_t) / R`; this is the same expression in milliradians
    /// per second. It stays a visual/kinematic rule for the no-grip path:
    /// M1.123's contact impulse changes both velocity and spin, and a gripped
    /// sphere does not call this function. A non-sphere returns zero because
    /// its collider is not rotationally symmetric.
    fn rolling_spin(body: &Body, platform: &StaticBody, support_velocity: [i64; 3]) -> [i64; 3] {
        let Some(radius) = body.sphere_radius_mm() else {
            return [0; 3];
        };
        let normal: [i128; 3] = match platform.shape() {
            Shape::Box => [0, 1, 0],
            Shape::Capsule(capsule) => {
                let top = platform.aabb();
                let center = top.center();
                let top_y = center[1] as i128 + capsule.half_height_mm as i128;
                [
                    body.center_mm[0] as i128 - center[0] as i128,
                    body.center_mm[1] as i128 - top_y,
                    body.center_mm[2] as i128 - center[2] as i128,
                ]
            }
        };
        let norm_sq = normal[0] * normal[0] + normal[1] * normal[1] + normal[2] * normal[2];
        if norm_sq == 0 || radius <= 0 {
            return [0; 3];
        }
        let velocity = Self::add_velocity(body.velocity_mm_s, support_velocity);
        let vx = velocity[0] as i128;
        let vy = velocity[1] as i128;
        let vz = velocity[2] as i128;
        let dot = vx * normal[0] + vy * normal[1] + vz * normal[2];
        let tx = vx - dot * normal[0] / norm_sq;
        let ty = vy - dot * normal[1] / norm_sq;
        let tz = vz - dot * normal[2] / norm_sq;
        let cross = [
            normal[1] * tz - normal[2] * ty,
            normal[2] * tx - normal[0] * tz,
            normal[0] * ty - normal[1] * tx,
        ];
        let denominator = radius as i128 * norm_sq.isqrt();
        if denominator == 0 {
            return [0; 3];
        }
        cross.map(|value| {
            (value * 1_000 / denominator).clamp(
                -(MAX_BODY_SPIN_MRAD_S as i128),
                MAX_BODY_SPIN_MRAD_S as i128,
            ) as i64
        })
    }

    fn rebuild_support(&mut self, before: HashMap<(u64, u64), [i64; 3]>, inherit: bool) {
        let mut after = HashMap::new();
        let mut rolling = HashMap::new();
        let mut ids: Vec<u64> = self.platforms.keys().copied().collect();
        ids.sort_unstable();
        for id in ids {
            let Some(platform) = self.platforms.get(&id).copied() else {
                continue;
            };
            let Some(zone_ref) = self.zones.iter().find(|zone| zone.id == platform.zone) else {
                continue;
            };
            let Some(wall) = zone_ref.statics.iter().find(|wall| wall.id() == id) else {
                continue;
            };
            for body in &zone_ref.bodies {
                if !interacts(wall.layer(), wall.mask(), body.layer, body.mask) {
                    continue;
                }
                if Self::rides_platform(body, wall) {
                    let support = Self::support_velocity(
                        body,
                        wall,
                        platform.velocity_mm_s,
                        platform.friction_permille,
                    );
                    let grip = platform.rolling_grip_permille.min(1_000);
                    if body.is_sphere() && grip > 0 && platform.friction_permille > 0 {
                        // The contact impulse already changed both velocity and
                        // spin; a second kinematic spin here would overwrite it.
                        after.insert((platform.zone, body.id), [0; 3]);
                    } else {
                        after.insert((platform.zone, body.id), support);
                        if body.is_sphere() {
                            rolling.insert(
                                (platform.zone, body.id),
                                Self::rolling_spin(body, wall, support),
                            );
                        }
                    }
                }
            }
        }

        let mut inherited = Vec::new();
        for zone in &mut self.zones {
            for body in &mut zone.bodies {
                let key = (zone.id, body.id);
                let was = before.get(&key).copied().unwrap_or([0; 3]);
                let now = after.get(&key).copied().unwrap_or([0; 3]);
                body.support_velocity_mm_s = now;
                if let Some(spin) = rolling.get(&key) {
                    body.angular_velocity_mrad_s = *spin;
                }
                if inherit && was != [0; 3] && !after.contains_key(&key) {
                    body.velocity_mm_s = Self::add_velocity(body.velocity_mm_s, was);
                    inherited.push((zone.id, body.id, body.velocity_mm_s));
                }
            }
        }
        for (zone, body, velocity) in inherited {
            self.sim.space_mut(zone).set_velocity(body, velocity);
        }
    }

    /// Advance every sphere's orientation by its spin and remember the previous
    /// sample for view interpolation.
    ///
    /// Non-spheres are pinned to identity here, not just at spawn: their
    /// collider has no orientation, so a stray scene value cannot leak into a
    /// rendered box or capsule that the solver does not match.
    fn integrate_spins(&mut self, dt_ns: u64) {
        for zone in &mut self.zones {
            for body in &mut zone.bodies {
                body.prev_orientation_q30 = body.orientation_q30;
                if body.is_sphere() {
                    body.orientation_q30 = integrate_orientation(
                        body.orientation_q30,
                        body.angular_velocity_mrad_s,
                        dt_ns,
                    );
                } else {
                    body.orientation_q30 = IDENTITY_ORIENTATION_Q30;
                    body.angular_velocity_mrad_s = [0; 3];
                }
            }
        }
    }

    /// Diff every trigger against the tick that just ran.
    ///
    /// Broad phase is the zone's body grid (rebuilt above), so a trigger costs
    /// the nearby bodies, not the whole zone. The result is deterministic:
    /// triggers in creation order, exits before enters, body ids sorted.
    fn observe_triggers(&mut self) {
        let Self {
            zones,
            triggers,
            trigger_inside,
            trigger_events,
            ..
        } = self;
        trigger_events.clear();
        for trigger in triggers.iter() {
            let Some(zone) = zones.iter().find(|zone| zone.id == trigger.zone) else {
                continue;
            };
            let mut now: Vec<u64> = zone
                .grid
                .query(trigger.aabb)
                .into_iter()
                .filter_map(|index| zone.bodies.get(index as usize))
                .filter(|body| body.aabb().overlaps(&trigger.aabb))
                .map(|body| body.id)
                .collect();
            now.sort_unstable();
            now.dedup();
            let Some(was) = trigger_inside.get_mut(&trigger.id) else {
                continue;
            };
            for body in was.iter().copied() {
                if now.binary_search(&body).is_err() {
                    trigger_events.push(TriggerEvent {
                        trigger: trigger.id,
                        body,
                        phase: TriggerPhase::Exit,
                    });
                }
            }
            for body in now.iter().copied() {
                if was.binary_search(&body).is_err() {
                    trigger_events.push(TriggerEvent {
                        trigger: trigger.id,
                        body,
                        phase: TriggerPhase::Enter,
                    });
                }
            }
            *was = now;
        }
    }
}
