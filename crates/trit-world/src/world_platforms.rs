//! Moving platforms: a static box with a velocity whose riders inherit its support velocity.
//!
//! Split out of `lib.rs` in round 106; `impl World` blocks merge, callers are unchanged.

use super::*;

impl World {
    /// Add a moving platform: a static box with a velocity and riders.
    ///
    /// `velocity_mm_s` is applied every tick; `[0; 3]` is an ordinary static box
    /// that happens to be listed as a platform. Riders are found by standing on
    /// the top face at the start of the tick, so a platform that moves out from
    /// under a body leaves it where it is.
    pub fn add_platform(
        &mut self,
        zone: u64,
        aabb: Aabb,
        velocity_mm_s: [i64; 3],
        layer: u16,
        mask: u16,
    ) -> u64 {
        let id = self.add_static_filtered(zone, aabb, layer, mask);
        self.install_platform(zone, id, velocity_mm_s);
        id
    }

    /// Add a moving platform whose static body is a vertical capsule.
    ///
    /// The capsule keeps its shape while it moves; the platform's rideable top
    /// is the disc at the envelope's top, so a body's centre must fall inside the
    /// capsule radius. Everything else — velocity, layer, mask, sweep record —
    /// is the same as [`World::add_platform`].
    pub fn add_capsule_platform(
        &mut self,
        zone: u64,
        center: [i64; 3],
        capsule: Capsule,
        velocity_mm_s: [i64; 3],
        layer: u16,
        mask: u16,
    ) -> u64 {
        let id = self.add_static_capsule_filtered_asset(zone, center, capsule, layer, mask, 0);
        self.install_platform(zone, id, velocity_mm_s);
        id
    }

    fn install_platform(&mut self, zone: u64, id: u64, velocity_mm_s: [i64; 3]) {
        self.static_prev.remove(&id);
        self.platforms.insert(
            id,
            Platform {
                zone,
                id,
                velocity_mm_s,
                friction_permille: 1_000,
                rolling_grip_permille: 0,
            },
        );
    }

    /// Change a platform's velocity. `false` for an id that is not one.
    pub fn set_platform_velocity(&mut self, id: u64, velocity_mm_s: [i64; 3]) -> bool {
        if let Some(platform) = self.platforms.get_mut(&id) {
            platform.velocity_mm_s = velocity_mm_s;
            true
        } else {
            false
        }
    }

    /// Change a platform's sideways friction, per mille. Values above 1000 are
    /// clamped; 1000 is full static carry, 0 is frictionless. `false` for an id
    /// that is not a platform.
    pub fn set_platform_friction(&mut self, id: u64, friction_permille: u16) -> bool {
        if let Some(platform) = self.platforms.get_mut(&id) {
            platform.friction_permille = friction_permille.min(1_000);
            true
        } else {
            false
        }
    }

    /// Change how strongly a platform's horizontal motion pulls a supported
    /// sphere into the sphere's own velocity, per mille. Values above 1000 are
    /// clamped; `0` keeps the kinematic carry, `1000` makes the sphere track
    /// the platform horizontally. `false` for an id that is not a platform.
    pub fn set_platform_rolling_grip(&mut self, id: u64, grip_permille: u16) -> bool {
        if let Some(platform) = self.platforms.get_mut(&id) {
            platform.rolling_grip_permille = grip_permille.min(1_000);
            true
        } else {
            false
        }
    }

    /// Bodies that have been stuck for at least `min_ticks`, in zone then id order.
    pub fn stuck_bodies(&self, min_ticks: u32) -> Vec<StuckBody> {
        let mut stuck = Vec::new();
        if min_ticks == 0 {
            return stuck;
        }
        for zone in &self.zones {
            for body in &zone.bodies {
                if body.stuck_ticks >= min_ticks {
                    stuck.push(StuckBody {
                        zone: zone.id,
                        body: body.id,
                        ticks: body.stuck_ticks,
                    });
                }
            }
        }
        stuck.sort_unstable_by_key(|stuck| (stuck.zone, stuck.body));
        stuck
    }

    /// The platform with `id`, if that static box is one.
    pub fn platform(&self, id: u64) -> Option<Platform> {
        self.platforms.get(&id).copied()
    }
}
