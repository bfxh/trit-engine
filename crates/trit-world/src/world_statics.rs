//! Static geometry: adding, removing, moving and filtering static boxes.

use super::*;

impl World {
    /// Add a static box to `zone` (created on demand) and get its stable id.
    ///
    /// The id is world-wide, not per zone. Removing another static never renames
    /// this one, so a door or a destructible wall can be held by id.
    pub fn add_static(&mut self, zone: u64, aabb: Aabb) -> u64 {
        self.add_static_filtered(zone, aabb, LAYER_DEFAULT, u16::MAX)
    }

    /// Add a static box that draws with a package asset id.
    ///
    /// `0` means "no package asset"; the frame's default is used, matching
    /// [`Body::asset`]. The solver never sees the id.
    pub fn add_static_asset(&mut self, zone: u64, aabb: Aabb, asset: u64) -> u64 {
        self.add_static_filtered_asset(zone, aabb, LAYER_DEFAULT, u16::MAX, asset)
    }

    /// Add level geometry on an explicit layer and mask.
    pub fn add_static_filtered(&mut self, zone: u64, aabb: Aabb, layer: u16, mask: u16) -> u64 {
        self.add_static_filtered_asset(zone, aabb, layer, mask, 0)
    }

    /// Add a static vertical capsule with a package asset id.
    pub fn add_static_capsule_asset(
        &mut self,
        zone: u64,
        center: [i64; 3],
        capsule: Capsule,
        asset: u64,
    ) -> u64 {
        self.add_static_capsule_filtered_asset(
            zone,
            center,
            capsule,
            LAYER_DEFAULT,
            u16::MAX,
            asset,
        )
    }

    /// Add a static vertical capsule with a layer, mask and package asset id.
    pub fn add_static_capsule_filtered_asset(
        &mut self,
        zone: u64,
        center: [i64; 3],
        capsule: Capsule,
        layer: u16,
        mask: u16,
        asset: u64,
    ) -> u64 {
        let id = self.next_static;
        self.next_static += 1;
        {
            let zone_ref = self.zone_mut(zone);
            zone_ref.statics.push(StaticBody::new_capsule_filtered(
                id, center, capsule, layer, mask,
            ));
            zone_ref.static_grid.insert(capsule.aabb(center));
        }
        if asset != 0 {
            self.static_assets.insert(id, asset);
        }
        self.sim
            .space_mut(zone)
            .add_static_capsule_id_filtered(id, center, capsule, layer, mask);
        self.wake_zone(zone);
        id
    }

    /// Add level geometry with a layer, mask and package asset id.
    pub fn add_static_filtered_asset(
        &mut self,
        zone: u64,
        aabb: Aabb,
        layer: u16,
        mask: u16,
        asset: u64,
    ) -> u64 {
        let id = self.next_static;
        self.next_static += 1;
        {
            let zone_ref = self.zone_mut(zone);
            zone_ref
                .statics
                .push(StaticBox::new_filtered(id, aabb, layer, mask));
            zone_ref.static_grid.insert(aabb);
        }
        if asset != 0 {
            self.static_assets.insert(id, asset);
        }
        // The zone's list is for gameplay queries; the solver keeps its own copy
        // in the static grid. Forgetting this line is exactly the bug the wall
        // test caught: the body sailed through at 3.4 m.
        self.sim.space_mut(zone).add_static_id(id, aabb);
        self.sim.space_mut(zone).set_static_filter(id, layer, mask);
        self.wake_zone(zone);
        id
    }

    /// The package asset id of a static box, or `None` for the frame default.
    ///
    /// Static ids are world-wide, so the zone is not part of the lookup. Removal
    /// clears the entry; a stale id can never keep an asset alive.
    pub fn static_asset(&self, id: u64) -> Option<u64> {
        self.static_assets.get(&id).copied()
    }

    /// The rolling grip of a static support, per mille.
    ///
    /// Returns `None` for an id that is not a static in this world. A static
    /// without an override reports [`DEFAULT_STATIC_ROLLING_GRIP_PERMILLE`].
    pub fn static_rolling_grip(&self, id: u64) -> Option<u16> {
        let exists = self
            .zones
            .iter()
            .any(|zone| zone.statics.iter().any(|wall| wall.id() == id));
        exists.then(|| self.static_rolling_grip_value(id))
    }

    /// The effective grip without the existence check; the scene writer
    /// already has a static in hand, so serializing must not rescan every zone
    /// for every record.
    pub(crate) fn static_rolling_grip_value(&self, id: u64) -> u16 {
        self.static_rolling_grips
            .get(&id)
            .copied()
            .unwrap_or(DEFAULT_STATIC_ROLLING_GRIP_PERMILLE)
    }

    /// Change how strongly a static support pulls a touching sphere into
    /// rolling, per mille. Values above 1000 are clamped; `0` is frictionless.
    /// `false` for an id that is not a static in `zone`.
    pub fn set_static_rolling_grip(&mut self, zone: u64, id: u64, grip_permille: u16) -> bool {
        let exists = self
            .zone(zone)
            .is_some_and(|zone| zone.statics.iter().any(|wall| wall.id() == id));
        if !exists {
            return false;
        }
        let grip = grip_permille.min(1_000);
        if grip == DEFAULT_STATIC_ROLLING_GRIP_PERMILLE {
            self.static_rolling_grips.remove(&id);
        } else {
            self.static_rolling_grips.insert(id, grip);
        }
        true
    }

    /// Coulomb friction of a static surface, per mille.
    ///
    /// Returns `None` for an id that is not a static in this world. A static
    /// without an override reports [`DEFAULT_STATIC_FRICTION_PERMILLE`].
    pub fn static_friction(&self, id: u64) -> Option<u16> {
        let exists = self
            .zones
            .iter()
            .any(|zone| zone.statics.iter().any(|wall| wall.id() == id));
        exists.then(|| self.static_friction_value(id))
    }

    /// The effective static friction without the existence check; the scene
    /// writer and OBB solver already hold a static id.
    pub(crate) fn static_friction_value(&self, id: u64) -> u16 {
        self.static_frictions
            .get(&id)
            .copied()
            .unwrap_or(DEFAULT_STATIC_FRICTION_PERMILLE)
    }

    /// Change a static surface's Coulomb friction, per mille, clamped to
    /// [`MAX_BODY_FRICTION_PERMILLE`].
    ///
    /// Applies to resolved OBB contacts on the next tick; `0` is frictionless
    /// ice, `1000` is full grip. Returns `false` for a missing zone or static.
    /// The zone is woken so resting stacks resolve their contacts again.
    pub fn set_static_friction(&mut self, zone: u64, id: u64, friction_permille: u16) -> bool {
        let exists = self
            .zone(zone)
            .is_some_and(|zone| zone.statics.iter().any(|wall| wall.id() == id));
        if !exists {
            return false;
        }
        let friction = friction_permille.min(MAX_BODY_FRICTION_PERMILLE);
        if friction == DEFAULT_STATIC_FRICTION_PERMILLE {
            self.static_frictions.remove(&id);
        } else {
            self.static_frictions.insert(id, friction);
        }
        self.wake_zone(zone);
        true
    }

    /// Change which package asset a static box draws with; `0` clears it.
    pub fn set_static_asset(&mut self, zone: u64, id: u64, asset: u64) -> bool {
        let exists = self
            .zone(zone)
            .is_some_and(|zone| zone.statics.iter().any(|wall| wall.id() == id));
        if !exists {
            return false;
        }
        if asset == 0 {
            self.static_assets.remove(&id);
        } else {
            self.static_assets.insert(id, asset);
        }
        true
    }

    /// The previous tick's box for a moving platform, for interpolation.
    ///
    /// `None` for a static that has never moved as a platform, including a plain
    /// wall and a door moved by [`World::move_static`]. Static ids are
    /// world-wide, so the zone is not part of the lookup.
    pub fn static_prev_aabb(&self, id: u64) -> Option<Aabb> {
        self.static_prev.get(&id).copied()
    }

    /// Remove a static box from `zone` by id; true if it was there.
    ///
    /// The solver drops it on the next step and the query grid is rebuilt now,
    /// so [`World::raycast`] / [`World::overlaps`] stop seeing it immediately.
    /// Contacts that already reference it produce their `End` on the next tick.
    pub fn remove_static(&mut self, zone: u64, id: u64) -> bool {
        let removed = {
            let Some(zone_ref) = self.zones.iter_mut().find(|z| z.id == zone) else {
                return false;
            };
            let before = zone_ref.statics.len();
            zone_ref.statics.retain(|wall| wall.id() != id);
            if zone_ref.statics.len() == before {
                false
            } else {
                rebuild_static_grid(zone_ref);
                true
            }
        };
        if !removed {
            return false;
        }
        self.sim.space_mut(zone).remove_static(id);
        self.platforms.remove(&id);
        self.static_assets.remove(&id);
        self.static_rolling_grips.remove(&id);
        self.static_frictions.remove(&id);
        self.static_prev.remove(&id);
        self.wake_zone(zone);
        true
    }

    /// Move a static body by id, keeping its id; true if it was there.
    ///
    /// A box may be resized. A capsule may only be translated: its envelope half
    /// extents are fixed by `radius` and `half_height`, so a different envelope
    /// is rejected rather than silently turning it into a box.
    ///
    /// The query grid is rebuilt now; the solver sees the new body on the next
    /// step. This is a teleport rather than a moving platform: the body has no
    /// velocity, does not carry a body standing on it, and a body left inside
    /// the new body is pushed out by depenetration.
    pub fn move_static(&mut self, zone: u64, id: u64, aabb: Aabb) -> bool {
        let mut sweeps = Vec::new();
        let new_aabb;
        let moved = {
            let Some(zone_ref) = self.zones.iter_mut().find(|z| z.id == zone) else {
                return false;
            };
            let Some(index) = zone_ref.statics.iter().position(|wall| wall.id() == id) else {
                return false;
            };
            let previous = zone_ref.statics[index];
            let old = previous.aabb();
            let next = if previous.shape().is_capsule() {
                // A capsule's envelope is a function of its shape; only a
                // translation can keep both the shape and the broad-phase box.
                // Resizing would silently turn the capsule into a box, so it is
                // rejected instead.
                if (0..3).any(|axis| old.half(axis) != aabb.half(axis)) {
                    return false;
                }
                previous.moved_to(aabb.center())
            } else {
                StaticBox::new_filtered(id, aabb, previous.layer(), previous.mask())
            };
            let new = next.aabb();
            new_aabb = new;
            zone_ref.statics[index] = next;
            rebuild_static_grid(zone_ref);
            collect_sweeps(
                SweepEdit {
                    zone,
                    geometry: id,
                    old,
                    new,
                    shape: previous.shape(),
                    layer: previous.layer(),
                    mask: previous.mask(),
                },
                &zone_ref.bodies,
                &[],
                &mut sweeps,
            );
            true
        };
        if !moved {
            return false;
        }
        // A hand move is a teleport: never interpolate a door slide as if it
        // were a platform. The next platform tick will establish a fresh pair.
        self.static_prev.remove(&id);
        self.pending_sweeps.extend(sweeps);
        self.sim.space_mut(zone).set_static_aabb(id, new_aabb);
        self.wake_zone(zone);
        true
    }

    /// Crossings the most recent tick took responsibility for.
    ///
    /// One tick of latency, like [`World::contact_events`]: an edit made between
    /// two ticks is reported by the next tick, because before it the world has
    /// not decided what that tick means. A tick with no edits clears the list.
    pub fn static_sweeps(&self) -> &[StaticSweep] {
        &self.static_sweeps
    }
}
