//! `World`: tick stepping, velocity and platform support velocity.

use super::*;

impl World {
    /// Advance every zone by `dt_ns`, then patch its grid for the bodies whose
    /// bounds changed (or rebuild it fully when the body table changed).
    pub fn tick(&mut self, dt_ns: u64) -> WorldStats {
        // A moving platform must wake its sleeping riders before the carry, or
        // the carry would teleport an asleep body and leave its velocity zero.
        self.wake_platform_riders();
        // Platforms move first: a rider has to be carried before the solver
        // integrates it, or every lift starts with the body one delta inside the
        // floor and the step spends itself depenetrating.
        let support_before = self.advance_platforms(dt_ns);
        // Force fields adjust velocities once per tick before the solver moves
        // anything; with no active field this is a no-op.
        self.apply_fields(dt_ns);
        // Spring joints add their velocity delta before anything moves, like
        // fields do. Distance and hinge joints are projected after the step.
        self.apply_joint_forces(dt_ns);
        // Refresh which body pairs are connected by a non-colliding joint
        // before the solver's swept/push/contact passes see them.
        self.sync_joint_contact_filters();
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
        let mut updates = 0u64;
        let mut bodies = 0u64;
        let mut disturbed: Vec<(u64, u64)> = Vec::new();
        for zone in &mut self.zones {
            let Some(space) = self.sim.space(zone.id) else {
                continue;
            };
            for body in &mut zone.bodies {
                let Some(mover) = space.mover(body.id) else {
                    continue;
                };
                let was_asleep = self.sleeping.contains(&(zone.id, body.id));
                let old_center = body.center_mm;
                body.prev_center_mm = old_center;
                body.center_mm = mover.body().center();
                body.velocity_mm_s = mover.velocity();
                body.stuck_ticks = mover.blocked_ticks();
                if was_asleep
                    && (body.center_mm != old_center
                        || body.velocity_mm_s != [0; 3]
                        || body.angular_velocity_mrad_s != [0; 3])
                {
                    disturbed.push((zone.id, body.id));
                }
                bodies += 1;
            }
            // Incremental broad phase: when the body table kept the same ids
            // in the same slots (the common case: nobody spawned or despawned
            // this tick), patch only the boxes that moved. A spawn, despawn or
            // reorder changes the slot -> id map and forces one full rebuild.
            let same_slots = zone.grid_ids.len() == zone.bodies.len()
                && zone
                    .grid_ids
                    .iter()
                    .zip(&zone.bodies)
                    .all(|(&id, body)| id == body.id);
            if !same_slots {
                zone.grid.clear();
                for body in &zone.bodies {
                    zone.grid.insert(body.broad_aabb());
                }
                zone.grid_ids = zone.bodies.iter().map(|body| body.id).collect();
                rebuilds += 1;
            } else {
                for (index, body) in zone.bodies.iter().enumerate() {
                    // A sleeping body's box did not change; leave its grid slot
                    // untouched and count the skipped iteration.
                    if self.sleeping.contains(&(zone.id, body.id)) {
                        continue;
                    }
                    if zone.grid.update(index as u32, body.broad_aabb()) {
                        updates += 1;
                    }
                }
            }
        }
        for (zone, id) in disturbed {
            self.wake_body_island(zone, id);
        }
        // An awake dynamic body sweeping into a sleeper wakes that island
        // before the contact/OBB passes would otherwise ignore it.
        self.wake_sleepers_touched();
        self.grid_rebuilds += rebuilds;
        self.grid_updates += updates;
        self.apply_static_contacts();
        self.apply_sphere_contacts();
        // Integrate spin before the joint solver so a joint's split position
        // correction (which rotates bodies directly) is not immediately rotated
        // a second time by the spin the velocity pass just produced. Translation
        // and rotation now both use the pre-solve velocity for this tick.
        self.integrate_spins(dt_ns);
        self.solve_joint_constraints(dt_ns);
        if dt_ns > 0 {
            // OBB contacts run after the main spin pass (they need the joints'
            // projected velocity), so integrate only the spin they changed and
            // keep their one-tick orientation response.
            let before_obb = self.snapshot_spins();
            self.resolve_obb_contacts();
            self.integrate_spin_changes(dt_ns, &before_obb);
        }
        // Support rolling spin is kinematic and applied last; its overwrite of a
        // supported sphere's spin still turns the sphere on the same tick.
        let before_support = self.snapshot_spins();
        self.rebuild_support(support_before, dt_ns > 0);
        self.integrate_spin_changes(dt_ns, &before_support);
        self.observe_triggers();
        // Six body-level solver stages (grid patch, static contacts, sphere
        // contacts, spin integration, OBB contacts, support rebuild) skipped
        // one iteration for every body that stayed asleep through this tick.
        let skipped = self.sleeping.len() as u64 * 6;
        self.update_sleep();
        let stats = WorldStats {
            ticks: self.ticks,
            bodies,
            grid_rebuilds: rebuilds,
            grid_updates: updates,
            sleeping_bodies: self.sleeping.len() as u64,
            solver_skipped: skipped,
            solver,
        };
        self.last_stats = Some(stats);
        stats
    }

    /// Component-wise velocity addition without wrapping on extreme inputs.
    pub(super) fn add_velocity(a: [i64; 3], b: [i64; 3]) -> [i64; 3] {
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
    pub(crate) fn rides_platform(body: &Body, platform: &StaticBox) -> bool {
        let top = platform.aabb();
        let aabb = body.broad_aabb();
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
    pub(super) fn support_velocity(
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
                let aabb = body.broad_aabb();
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
}
