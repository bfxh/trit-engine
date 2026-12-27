//! `World`: sphere-pair impulses and sphere contact application.

use super::*;

impl World {
    /// Tangential impulse between two spheres.
    ///
    /// `normal` points from `b` into `a`. The contact points are `-Ra n` on a
    /// and `+Rb n` on b; both linear and angular velocities change, with equal
    /// and opposite impulses. The effective tangential mass of two spheres is
    /// `2·ma·mb / (7·(ma+mb))`; `grip` is applied as a fraction of that. This is
    /// one ideal impulse per pair per tick, not a persistent Coulomb contact.
    pub(super) fn sphere_pair_impulse(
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
    pub(super) fn apply_sphere_contacts(&mut self) {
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
                if !body.is_sphere() || body.mass == 0 || self.is_sleeping(zone.id, body.id) {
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
                    if self.joint_blocks_pair(zone.id, local[i].id, other.id) {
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
}
