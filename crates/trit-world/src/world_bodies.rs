//! Triggers and body lifecycle: spawn, despawn, filters, velocities, shape changes.

use super::*;

impl World {
    /// Add a non-solid trigger volume to `zone` (created on demand).
    ///
    /// The volume never blocks anything; it only makes [`World::tick`] compare
    /// the bodies inside it against the previous tick and emit
    /// [`TriggerEvent`]s for the difference.
    pub fn add_trigger(&mut self, zone: u64, aabb: Aabb) -> u64 {
        self.zone_mut(zone);
        let id = self.next_trigger;
        self.next_trigger += 1;
        self.triggers.push(Trigger { id, zone, aabb });
        self.trigger_inside.insert(id, Vec::new());
        id
    }

    /// Remove a trigger. It reports no exits; the caller asked for it to be gone.
    pub fn remove_trigger(&mut self, id: u64) -> bool {
        let Some(index) = self.triggers.iter().position(|trigger| trigger.id == id) else {
            return false;
        };
        self.triggers.remove(index);
        self.trigger_inside.remove(&id);
        true
    }

    /// Every trigger, in creation order.
    pub fn triggers(&self) -> &[Trigger] {
        &self.triggers
    }

    /// The trigger with `id`, if it exists.
    pub fn trigger(&self, id: u64) -> Option<&Trigger> {
        self.triggers.iter().find(|trigger| trigger.id == id)
    }

    /// Bodies inside `id` after the last tick, sorted by id.
    ///
    /// `None` means no such trigger. This is the state *after* the events of the
    /// last tick were computed, so an `Enter` event's body is already in here.
    pub fn trigger_bodies(&self, id: u64) -> Option<&[u64]> {
        self.trigger_inside.get(&id).map(Vec::as_slice)
    }

    /// Crossings produced by the most recent [`World::tick`].
    ///
    /// Events are not drained by reading them: a frame that runs no tick keeps
    /// the previous tick's events, and a caller that reads twice sees the same
    /// slice. Order is trigger creation order, then body id.
    pub fn trigger_events(&self) -> &[TriggerEvent] {
        &self.trigger_events
    }

    /// Spawn a body in `zone` and get its id. Reacts to every layer.
    pub fn spawn(&mut self, zone: u64, body: Aabb, velocity_mm_s: [i64; 3], mass: u32) -> u64 {
        self.spawn_filtered(zone, body, velocity_mm_s, mass, LAYER_DEFAULT, u16::MAX)
    }

    /// Spawn a body on an explicit layer and mask.
    ///
    /// A pair reacts only when each side's mask contains the other's layer, so a
    /// bullet that should pass a wall still has to be on a layer the wall has in
    /// its mask — otherwise the wall's answer alone decides.
    pub fn spawn_filtered(
        &mut self,
        zone: u64,
        body: Aabb,
        velocity_mm_s: [i64; 3],
        mass: u32,
        layer: u16,
        mask: u16,
    ) -> u64 {
        self.spawn_filtered_asset(zone, body, velocity_mm_s, mass, layer, mask, 0)
    }

    /// [`World::spawn_filtered`] with an asset id for the renderer.
    ///
    /// `0` means "no package asset"; the frame's default is used. The world does
    /// not resolve the id: [`crate::LevelPack`] owns the id -> path table.
    #[allow(clippy::too_many_arguments)]
    pub fn spawn_filtered_asset(
        &mut self,
        zone: u64,
        body: Aabb,
        velocity_mm_s: [i64; 3],
        mass: u32,
        layer: u16,
        mask: u16,
        asset: u64,
    ) -> u64 {
        // Ids are world-wide, not per zone: two zones both holding "body 1" would
        // collide the moment a frame draws both.
        let id = self.next_body;
        self.next_body += 1;
        {
            let zone = self.zone_mut(zone);
            let center = body.center();
            let half = [body.half(0), body.half(1), body.half(2)];
            zone.bodies.push(Body {
                id,
                half_mm: half,
                center_mm: center,
                prev_center_mm: center,
                velocity_mm_s,
                orientation_q30: IDENTITY_ORIENTATION_Q30,
                prev_orientation_q30: IDENTITY_ORIENTATION_Q30,
                angular_velocity_mrad_s: [0; 3],
                support_velocity_mm_s: [0; 3],
                mass,
                layer,
                mask,
                stuck_ticks: 0,
                shape: Shape::Box,
                asset,
                friction_permille: DEFAULT_BODY_FRICTION_PERMILLE,
            });
            zone.grid.insert(body);
            id
        };
        self.sim
            .space_mut(zone)
            .add_body_mass(id, body, velocity_mm_s, mass);
        self.sim.space_mut(zone).set_body_filter(id, layer, mask);
        id
    }

    /// Spawn a vertical capsule in `zone`.
    ///
    /// `center` is the capsule's centre (not its feet); `capsule.half_extents()`
    /// becomes `Body::half_mm`, so every existing AABB consumer still sees a
    /// correct bounding box while the solver uses the rounded shape.
    #[allow(clippy::too_many_arguments)]
    pub fn spawn_capsule_filtered_asset(
        &mut self,
        zone: u64,
        center: [i64; 3],
        capsule: Capsule,
        velocity_mm_s: [i64; 3],
        mass: u32,
        layer: u16,
        mask: u16,
        asset: u64,
    ) -> u64 {
        let id = self.next_body;
        self.next_body += 1;
        let aabb = capsule.aabb(center);
        {
            let zone = self.zone_mut(zone);
            zone.bodies.push(Body {
                id,
                half_mm: capsule.half_extents(),
                center_mm: center,
                prev_center_mm: center,
                velocity_mm_s,
                orientation_q30: IDENTITY_ORIENTATION_Q30,
                prev_orientation_q30: IDENTITY_ORIENTATION_Q30,
                angular_velocity_mrad_s: [0; 3],
                support_velocity_mm_s: [0; 3],
                mass,
                layer,
                mask,
                stuck_ticks: 0,
                shape: Shape::Capsule(capsule),
                asset,
                friction_permille: DEFAULT_BODY_FRICTION_PERMILLE,
            });
            zone.grid.insert(aabb);
        }
        self.sim
            .space_mut(zone)
            .add_capsule_mass(id, center, capsule, velocity_mm_s, mass);
        self.sim.space_mut(zone).set_body_filter(id, layer, mask);
        id
    }

    /// [`World::spawn_capsule_filtered_asset`] with no package asset.
    #[allow(clippy::too_many_arguments)]
    pub fn spawn_capsule_filtered(
        &mut self,
        zone: u64,
        center: [i64; 3],
        capsule: Capsule,
        velocity_mm_s: [i64; 3],
        mass: u32,
        layer: u16,
        mask: u16,
    ) -> u64 {
        self.spawn_capsule_filtered_asset(
            zone,
            center,
            capsule,
            velocity_mm_s,
            mass,
            layer,
            mask,
            0,
        )
    }

    /// Add a derived body (for example a cloth proxy) under an explicit id.
    ///
    /// The body enters the same integer body table and solver space as a normal
    /// body, so queries and renderers can see it, but `id == 0` and duplicate ids
    /// are refused. Derived bodies do not consume `next_body` and are skipped by
    /// scene serialization; the owner is responsible for updating and removing
    /// them. Use a dedicated non-interacting layer/mask so the rigid solver
    /// never pushes against them.
    #[allow(clippy::too_many_arguments)]
    pub fn spawn_derived_box(
        &mut self,
        zone: u64,
        id: u64,
        body: Aabb,
        layer: u16,
        mask: u16,
        asset: u64,
    ) -> bool {
        if id == 0 || self.bodies().any(|existing| existing.id == id) {
            return false;
        }
        self.zone_mut(zone);
        {
            let zone = self.zone_mut(zone);
            let center = body.center();
            zone.bodies.push(Body {
                id,
                half_mm: [body.half(0), body.half(1), body.half(2)],
                center_mm: center,
                prev_center_mm: center,
                velocity_mm_s: [0; 3],
                orientation_q30: IDENTITY_ORIENTATION_Q30,
                prev_orientation_q30: IDENTITY_ORIENTATION_Q30,
                angular_velocity_mrad_s: [0; 3],
                support_velocity_mm_s: [0; 3],
                mass: 0,
                layer,
                mask,
                stuck_ticks: 0,
                shape: Shape::Box,
                asset,
                friction_permille: DEFAULT_BODY_FRICTION_PERMILLE,
            });
            zone.grid.insert(body);
        }
        self.sim.space_mut(zone).add_body_mass(id, body, [0; 3], 0);
        self.sim.space_mut(zone).set_body_filter(id, layer, mask);
        self.derived_bodies.insert(id);
        true
    }

    /// Whether `id` is a derived body in the integer body table.
    pub fn is_derived_body(&self, id: u64) -> bool {
        self.derived_bodies.contains(&id)
    }

    /// Update a derived body's box in place. Returns false for an unknown id.
    pub fn update_derived_box(&mut self, zone: u64, id: u64, body: Aabb) -> bool {
        if !self.derived_bodies.contains(&id) {
            return false;
        }
        let Some(existing_zone) = self.zones.iter().find(|z| z.id == zone) else {
            return false;
        };
        if !existing_zone.bodies.iter().any(|b| b.id == id) {
            return false;
        }
        let center = body.center();
        let half = [body.half(0), body.half(1), body.half(2)];
        let _ = self.set_body_half_keep_feet(zone, id, half);
        let _ = self.teleport_body(zone, id, center);
        true
    }

    /// Remove a derived body. Refuses normal bodies so callers cannot use this
    /// as a general-purpose despawn.
    pub fn despawn_derived(&mut self, zone: u64, id: u64) -> bool {
        if !self.derived_bodies.remove(&id) {
            return false;
        }
        self.despawn(zone, id)
    }

    /// Remove a body from a zone.
    pub fn despawn(&mut self, zone: u64, id: u64) -> bool {
        self.derived_bodies.remove(&id);
        let removed = {
            let Some(zone) = self.zones.iter_mut().find(|z| z.id == zone) else {
                return false;
            };
            let before = zone.bodies.len();
            zone.bodies.retain(|body| body.id != id);
            zone.bodies.len() != before
        };
        if !removed {
            return false;
        }
        self.sim.space_mut(zone).remove_body(id);
        self.sleeping.remove(&(zone, id));
        self.sleep_idle.remove(&(zone, id));
        self.remove_joints_touching(zone, id);
        // Queries read the body grid; leaving the dead box there would hand out
        // an index that no longer exists until the next tick rebuild.
        self.rebuild_body_grid(zone);
        true
    }

    fn rebuild_body_grid(&mut self, zone: u64) {
        if let Some(zone) = self.zones.iter_mut().find(|z| z.id == zone) {
            zone.grid.clear();
            for body in &zone.bodies {
                zone.grid.insert(body.broad_aabb());
            }
            zone.grid_ids.clear();
        }
    }

    /// Change which layers a body is and reacts to; next tick onwards.
    pub fn set_body_filter(&mut self, zone: u64, id: u64, layer: u16, mask: u16) -> bool {
        let found = {
            let Some(zone_ref) = self.zones.iter_mut().find(|z| z.id == zone) else {
                return false;
            };
            let Some(body) = zone_ref.bodies.iter_mut().find(|body| body.id == id) else {
                return false;
            };
            body.layer = layer;
            body.mask = mask;
            true
        };
        if found {
            self.sim.space_mut(zone).set_body_filter(id, layer, mask);
            self.note_activity(zone, id);
        }
        found
    }

    /// Change which package asset a body draws with (`0` = frame default).
    pub fn set_body_asset(&mut self, zone: u64, id: u64, asset: u64) -> bool {
        let Some(zone_ref) = self.zones.iter_mut().find(|z| z.id == zone) else {
            return false;
        };
        let Some(body) = zone_ref.bodies.iter_mut().find(|body| body.id == id) else {
            return false;
        };
        body.asset = asset;
        true
    }

    /// Change a body's Coulomb friction, per mille, clamped to
    /// [`MAX_BODY_FRICTION_PERMILLE`].
    ///
    /// Applies to resolved OBB contacts on the next tick; `0` is frictionless
    /// ice, `1000` is full grip. Returns `false` for a missing zone or body.
    /// The body is woken so a resting stack resolves its contacts again.
    pub fn set_body_friction(&mut self, zone: u64, id: u64, friction_permille: u16) -> bool {
        let friction = friction_permille.min(MAX_BODY_FRICTION_PERMILLE);
        let Some(zone_ref) = self.zones.iter_mut().find(|z| z.id == zone) else {
            return false;
        };
        let Some(body) = zone_ref.bodies.iter_mut().find(|body| body.id == id) else {
            return false;
        };
        body.friction_permille = friction;
        self.note_activity(zone, id);
        true
    }

    /// Change which layers a static box is and reacts to; next tick onwards.
    pub fn set_static_filter(&mut self, zone: u64, id: u64, layer: u16, mask: u16) -> bool {
        let found = {
            let Some(zone_ref) = self.zones.iter_mut().find(|z| z.id == zone) else {
                return false;
            };
            let Some(index) = zone_ref.statics.iter().position(|wall| wall.id() == id) else {
                return false;
            };
            let previous = zone_ref.statics[index];
            zone_ref.statics[index] = previous.with_filter(layer, mask);
            true
        };
        if found {
            self.sim.space_mut(zone).set_static_filter(id, layer, mask);
            self.wake_zone(zone);
        }
        found
    }

    /// Set a body's velocity by id.
    pub fn set_velocity(&mut self, zone: u64, id: u64, velocity_mm_s: [i64; 3]) -> bool {
        let found = {
            let Some(zone) = self.zones.iter_mut().find(|z| z.id == zone) else {
                return false;
            };
            match zone.bodies.iter_mut().find(|body| body.id == id) {
                Some(body) => {
                    body.velocity_mm_s = velocity_mm_s;
                    true
                }
                None => false,
            }
        };
        found && self.sim.space_mut(zone).set_velocity(id, velocity_mm_s) && {
            if velocity_mm_s != [0; 3] {
                self.note_activity(zone, id);
            }
            true
        }
    }

    /// Set a body's angular velocity, milliradians per second, world axes.
    ///
    /// Every shape — sphere, box and vertical capsule — carries a spin and a
    /// Q30 orientation, integrated every tick. Values are clamped to
    /// [`MAX_BODY_SPIN_MRAD_S`] per component. Returns `false` for a missing
    /// body. While a sphere is supported, the kinematic rolling rule overwrites
    /// this on the next tick; a box or capsule keeps its spin until a contact
    /// impulse or the world's fields change it.
    pub fn set_body_spin(&mut self, zone: u64, id: u64, spin_mrad_s: [i64; 3]) -> bool {
        let spin =
            spin_mrad_s.map(|value| value.clamp(-MAX_BODY_SPIN_MRAD_S, MAX_BODY_SPIN_MRAD_S));
        let Some(zone_ref) = self.zones.iter_mut().find(|z| z.id == zone) else {
            return false;
        };
        let Some(body) = zone_ref.bodies.iter_mut().find(|body| body.id == id) else {
            return false;
        };
        body.angular_velocity_mrad_s = spin;
        if spin != [0; 3] {
            self.note_activity(zone, id);
        }
        true
    }

    /// A body's current spin, or `None` for a missing body or zone.
    pub fn body_spin(&self, zone: u64, id: u64) -> Option<[i64; 3]> {
        self.zone(zone)
            .and_then(|zone| zone.body(id))
            .map(|body| body.angular_velocity_mrad_s)
    }

    /// Set a body's orientation, Q30 unit quaternion `[x, y, z, w]`.
    ///
    /// Works for every shape. The quaternion is normalised (a zero one falls
    /// back to identity) and written to both the current and previous
    /// orientation, so view interpolation does not smear across the jump.
    /// Returns `false` for a missing body.
    pub fn set_body_orientation_q30(
        &mut self,
        zone: u64,
        id: u64,
        orientation_q30: [i32; 4],
    ) -> bool {
        let found = {
            let Some(zone_ref) = self.zones.iter_mut().find(|z| z.id == zone) else {
                return false;
            };
            let Some(body) = zone_ref.bodies.iter_mut().find(|body| body.id == id) else {
                return false;
            };
            let orientation = normalize_quat(orientation_q30.map(i128::from));
            body.orientation_q30 = orientation;
            body.prev_orientation_q30 = orientation;
            true
        };
        // A rotated box can reach outside its unrotated half extents; queries
        // made between this call and the next tick must still find it.
        if found {
            self.rebuild_body_grid(zone);
            self.note_activity(zone, id);
        }
        found
    }

    /// Body-space principal moments of inertia `[Ix, Iy, Iz]` in `mass · mm²`.
    ///
    /// Box: `Ix = m (hy² + hz²) / 3` and cyclic. Sphere: `2/5 m r²`.
    /// Capsule: a solid cylinder plus sphere composite, see the crate docs'
    /// angular dynamics notes. `None` for a missing body; `[0; 3]` for an
    /// immovable one (`mass == 0`, infinite inertia).
    pub fn body_inertia_diagonal(&self, zone: u64, id: u64) -> Option<[i128; 3]> {
        let body = self.zone(zone)?.body(id)?;
        Some(inertia_diagonal(body))
    }

    /// Apply a pure world-space torque impulse `mass · mm² / s` to a body.
    ///
    /// The spin delta is `1000 · R I_local⁻¹ Rᵀ τ` milliradians per second,
    /// through the body's orientation and shape inertia, clamped to
    /// [`MAX_BODY_SPIN_MRAD_S`]. Returns `false` for a missing body or an
    /// immovable one (`mass == 0`).
    pub fn apply_body_angular_impulse(
        &mut self,
        zone: u64,
        id: u64,
        torque_impulse: [i64; 3],
    ) -> bool {
        let Some(zone_ref) = self.zones.iter_mut().find(|z| z.id == zone) else {
            return false;
        };
        let Some(body) = zone_ref.bodies.iter_mut().find(|body| body.id == id) else {
            return false;
        };
        if body.mass == 0 {
            return false;
        }
        let delta = angular_delta_mrad(body, torque_impulse.map(i128::from));
        let spin = [0, 1, 2].map(|axis| body.angular_velocity_mrad_s[axis] as i128 + delta[axis]);
        body.angular_velocity_mrad_s = clamp_spin(spin);
        self.note_activity(zone, id);
        true
    }

    /// Apply a world-space linear impulse `mass · mm / s` at `offset_mm` from
    /// the body's centre of mass.
    ///
    /// Updates the linear velocity by `J / m` and the spin by the angular
    /// impulse `r × J` through the inertia tensor, then hands the new linear
    /// velocity to the solver so the next tick starts from it. An off-centre
    /// kick both moves and tumbles the body; a centre kick (`offset_mm == [0;
    /// 3]`) only moves it. Returns `false` for a missing body or an immovable
    /// one (`mass == 0`).
    pub fn apply_body_impulse_at_point(
        &mut self,
        zone: u64,
        id: u64,
        impulse_mass_mm_s: [i64; 3],
        offset_mm: [i64; 3],
    ) -> bool {
        let updated = {
            let Some(zone_ref) = self.zones.iter_mut().find(|z| z.id == zone) else {
                return false;
            };
            let Some(body) = zone_ref.bodies.iter_mut().find(|body| body.id == id) else {
                return false;
            };
            if body.mass == 0 {
                return false;
            }
            let mass = body.mass as i128;
            let velocity = [
                (body.velocity_mm_s[0] as i128 + impulse_mass_mm_s[0] as i128 / mass) as i64,
                (body.velocity_mm_s[1] as i128 + impulse_mass_mm_s[1] as i128 / mass) as i64,
                (body.velocity_mm_s[2] as i128 + impulse_mass_mm_s[2] as i128 / mass) as i64,
            ];
            let torque = [
                offset_mm[1] as i128 * impulse_mass_mm_s[2] as i128
                    - offset_mm[2] as i128 * impulse_mass_mm_s[1] as i128,
                offset_mm[2] as i128 * impulse_mass_mm_s[0] as i128
                    - offset_mm[0] as i128 * impulse_mass_mm_s[2] as i128,
                offset_mm[0] as i128 * impulse_mass_mm_s[1] as i128
                    - offset_mm[1] as i128 * impulse_mass_mm_s[0] as i128,
            ];
            let delta = angular_delta_mrad(body, torque);
            let spin =
                [0, 1, 2].map(|axis| body.angular_velocity_mrad_s[axis] as i128 + delta[axis]);
            body.velocity_mm_s = velocity;
            body.angular_velocity_mrad_s = clamp_spin(spin);
            velocity
        };
        self.sim.space_mut(zone).set_velocity(id, updated);
        if updated != [0; 3] {
            self.note_activity(zone, id);
        }
        true
    }

    /// Move a body to a new centre and forget the old one.
    ///
    /// This is a teleport, not a velocity: the next [`World::tick`] starts the
    /// body's sweep from the new box. A character controller uses it for a
    /// step-up, where the body really has climbed onto the step.
    pub fn teleport_body(&mut self, zone: u64, id: u64, center_mm: [i64; 3]) -> bool {
        let (aabb, shape) = {
            let Some(zone_ref) = self.zones.iter_mut().find(|z| z.id == zone) else {
                return false;
            };
            let Some(body) = zone_ref.bodies.iter_mut().find(|body| body.id == id) else {
                return false;
            };
            body.center_mm = center_mm;
            body.prev_center_mm = center_mm;
            body.support_velocity_mm_s = [0; 3];
            (body.aabb(), body.shape)
        };
        let moved = match shape {
            Shape::Capsule(capsule) => self
                .sim
                .space_mut(zone)
                .teleport_capsule(id, center_mm, capsule),
            Shape::Box => self.sim.space_mut(zone).teleport_body(id, aabb),
        };
        self.rebuild_body_grid(zone);
        if moved {
            self.note_activity(zone, id);
        }
        moved
    }

    /// Change a body's half extents while keeping its feet at the same height.
    ///
    /// Used by crouch / stand: the centre moves down or up by the change in
    /// height, so the contact with the floor is preserved. Returns `false` for a
    /// missing body or a negative extent.
    pub fn set_body_half_keep_feet(&mut self, zone: u64, id: u64, half_mm: [i64; 3]) -> bool {
        if half_mm.iter().any(|extent| *extent < 0) {
            return false;
        }
        self.set_body_shape_keep_feet(zone, id, Shape::Box, half_mm)
    }

    /// Change a body's capsule while keeping its feet at the same height.
    pub fn set_body_capsule_keep_feet(&mut self, zone: u64, id: u64, capsule: Capsule) -> bool {
        self.set_body_shape_keep_feet(zone, id, Shape::Capsule(capsule), capsule.half_extents())
    }

    fn set_body_shape_keep_feet(
        &mut self,
        zone: u64,
        id: u64,
        shape: Shape,
        half_mm: [i64; 3],
    ) -> bool {
        if half_mm.iter().any(|extent| *extent < 0) {
            return false;
        }
        let (aabb, center) = {
            let Some(zone_ref) = self.zones.iter_mut().find(|z| z.id == zone) else {
                return false;
            };
            let Some(body) = zone_ref.bodies.iter_mut().find(|body| body.id == id) else {
                return false;
            };
            let feet = body.center_mm[1] - body.half_mm[1];
            body.shape = shape;
            body.half_mm = half_mm;
            body.center_mm[1] = feet + half_mm[1];
            body.prev_center_mm = body.center_mm;
            body.support_velocity_mm_s = [0; 3];
            (body.aabb(), body.center_mm)
        };
        let changed = match shape {
            Shape::Capsule(capsule) => self
                .sim
                .space_mut(zone)
                .teleport_capsule(id, center, capsule),
            Shape::Box => self.sim.space_mut(zone).teleport_body(id, aabb),
        };
        self.rebuild_body_grid(zone);
        if changed {
            self.note_activity(zone, id);
        }
        changed
    }
}
