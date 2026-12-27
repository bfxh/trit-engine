//! `World`: rolling spin, support rebuild, spin integration and trigger observation.

use super::*;

impl World {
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
    pub(super) fn rolling_spin(
        body: &Body,
        platform: &StaticBody,
        support_velocity: [i64; 3],
    ) -> [i64; 3] {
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

    pub(super) fn rebuild_support(&mut self, before: HashMap<(u64, u64), [i64; 3]>, inherit: bool) {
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
                if self.sleeping.contains(&(platform.zone, body.id)) {
                    continue;
                }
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

    /// Advance every body's orientation by its spin and remember the previous
    /// sample for view interpolation.
    ///
    /// Every shape — sphere, box and vertical capsule — integrates its Q30
    /// orientation the same way: a free body tumbles, a spinning one keeps
    /// turning, and a resting body with zero spin keeps its orientation.
    /// Contact impulses and the angular impulse API are what change the spin;
    /// this step only integrates it.
    pub(super) fn integrate_spins(&mut self, dt_ns: u64) {
        let sleeping = &self.sleeping;
        for zone in &mut self.zones {
            for body in &mut zone.bodies {
                body.prev_orientation_q30 = body.orientation_q30;
                if sleeping.contains(&(zone.id, body.id)) {
                    continue;
                }
                if body.angular_velocity_mrad_s != [0; 3] {
                    body.orientation_q30 = integrate_orientation(
                        body.orientation_q30,
                        body.angular_velocity_mrad_s,
                        dt_ns,
                    );
                }
            }
        }
    }

    /// Copy every body's current spin, so a late solver stage can integrate the
    /// change it made without applying the already-integrated spin twice.
    pub(super) fn snapshot_spins(&self) -> Vec<Vec<[i64; 3]>> {
        self.zones
            .iter()
            .map(|zone| {
                zone.bodies
                    .iter()
                    .map(|body| body.angular_velocity_mrad_s)
                    .collect()
            })
            .collect()
    }

    /// Integrate only the spin delta introduced since `before` was captured.
    pub(super) fn integrate_spin_changes(&mut self, dt_ns: u64, before: &[Vec<[i64; 3]>]) {
        if dt_ns == 0 {
            return;
        }
        for (zone_index, zone) in self.zones.iter_mut().enumerate() {
            let Some(saved) = before.get(zone_index) else {
                continue;
            };
            for (body_index, body) in zone.bodies.iter_mut().enumerate() {
                if self.sleeping.contains(&(zone.id, body.id)) {
                    continue;
                }
                let Some(previous) = saved.get(body_index) else {
                    continue;
                };
                let delta = [
                    body.angular_velocity_mrad_s[0].saturating_sub(previous[0]),
                    body.angular_velocity_mrad_s[1].saturating_sub(previous[1]),
                    body.angular_velocity_mrad_s[2].saturating_sub(previous[2]),
                ];
                if delta != [0; 3] {
                    body.orientation_q30 =
                        integrate_orientation(body.orientation_q30, delta, dt_ns);
                }
            }
        }
    }

    /// Diff every trigger against the tick that just ran.
    ///
    /// Broad phase is the zone's body grid (rebuilt above), so a trigger costs
    /// the nearby bodies, not the whole zone. The result is deterministic:
    /// triggers in creation order, exits before enters, body ids sorted.
    pub(super) fn observe_triggers(&mut self) {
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
                .filter(|body| body.broad_aabb().overlaps(&trigger.aabb))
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
