//! `SpaceSim`: adding, editing, filtering and removing statics and bodies.

use super::*;

impl SpaceSim {
    /// Add a static box with a space-assigned id. The grid is rebuilt at the
    /// start of the next step.
    pub fn add_static(&mut self, aabb: Aabb) -> &mut Self {
        let id = self.next_static;
        self.next_static += 1;
        self.add_static_id(id, aabb)
    }

    /// Add a static box with a caller-supplied id.
    ///
    /// The space keeps ids stable across removals; a duplicate id is allowed
    /// but makes [`SpaceSim::remove_static`] remove every box with that id.
    pub fn add_static_id(&mut self, id: u64, aabb: Aabb) -> &mut Self {
        self.next_static = self.next_static.max(id.saturating_add(1));
        self.statics.push(StaticBox::new(id, aabb));
        self.dirty = true;
        self
    }

    /// Add a vertical capsule with a caller-supplied id.
    pub fn add_static_capsule_id(
        &mut self,
        id: u64,
        center: [i64; 3],
        capsule: Capsule,
    ) -> &mut Self {
        self.next_static = self.next_static.max(id.saturating_add(1));
        self.statics
            .push(StaticBody::new_capsule(id, center, capsule));
        self.dirty = true;
        self
    }

    /// Add a vertical capsule with an explicit layer and mask.
    pub fn add_static_capsule_id_filtered(
        &mut self,
        id: u64,
        center: [i64; 3],
        capsule: Capsule,
        layer: u16,
        mask: u16,
    ) -> &mut Self {
        self.next_static = self.next_static.max(id.saturating_add(1));
        self.statics.push(StaticBody::new_capsule_filtered(
            id, center, capsule, layer, mask,
        ));
        self.dirty = true;
        self
    }

    /// Move one static body by id, keeping its id; true if it was there.
    ///
    /// A box may change size; a capsule may only translate, because its envelope
    /// is fixed by `radius` and `half_height`. Passing a different envelope for
    /// a capsule returns `false` rather than silently turning it into a box.
    ///
    /// This is a teleport, not a kinematic body: the box gets no velocity and
    /// does not carry a mover standing on it. A body that ends up inside the new
    /// box is separated by the next step's depenetration.
    pub fn set_static_aabb(&mut self, id: u64, aabb: Aabb) -> bool {
        let Some(wall) = self.statics.iter_mut().find(|wall| wall.id() == id) else {
            return false;
        };
        if let Shape::Capsule(capsule) = wall.shape() {
            if capsule.aabb(aabb.center()) != aabb {
                return false;
            }
        }
        wall.aabb = aabb;
        self.dirty = true;
        true
    }

    /// Remove every static box with `id`; true if one was removed.
    pub fn remove_static(&mut self, id: u64) -> bool {
        let before = self.statics.len();
        self.statics.retain(|wall| wall.id() != id);
        let removed = self.statics.len() != before;
        if removed {
            self.dirty = true;
        }
        removed
    }

    /// Replace every static box, assigning ids `0..n`.
    pub fn set_statics(&mut self, statics: Vec<Aabb>) -> &mut Self {
        self.statics = statics
            .into_iter()
            .enumerate()
            .map(|(id, aabb)| StaticBox::new(id as u64, aabb))
            .collect();
        self.next_static = self.statics.len() as u64;
        self.dirty = true;
        self
    }

    /// Add a mover with mass 1. Ids are the caller's; duplicates are allowed but
    /// make [`SpaceSim::mover`] return the first one.
    pub fn add_body(&mut self, id: u64, body: Aabb, velocity_mm_s: [i64; 3]) -> &mut Self {
        self.add_body_mass(id, body, velocity_mm_s, 1)
    }

    /// Add a mover with an explicit mass. `0` means immovable: it still moves if
    /// it has velocity, but it never loses or gains any of it in a collision.
    pub fn add_body_mass(
        &mut self,
        id: u64,
        body: Aabb,
        velocity_mm_s: [i64; 3],
        mass: u32,
    ) -> &mut Self {
        let empty = MoveResult {
            from: body,
            to: body,
            delta: [0; 3],
            slides: 0,
            pushed_mm: 0,
            hit: false,
        };
        self.movers.push(Mover {
            id,
            body,
            prev: body,
            shape: Shape::Box,
            velocity_mm_s,
            mass,
            layer: LAYER_DEFAULT,
            mask: u16::MAX,
            asked: [0; 3],
            blocked_ticks: 0,
            plan: [0; 3],
            last: empty,
        });
        self
    }

    /// Add a vertical capsule mover with mass 1.
    ///
    /// The stored box is the capsule's AABB, so grids, rendering and triggers
    /// need no new case. The narrow phase uses the rounded shape.
    pub fn add_capsule(
        &mut self,
        id: u64,
        center: [i64; 3],
        capsule: Capsule,
        velocity_mm_s: [i64; 3],
    ) -> &mut Self {
        self.add_capsule_mass(id, center, capsule, velocity_mm_s, 1)
    }

    /// [`SpaceSim::add_capsule`] with an explicit mass.
    pub fn add_capsule_mass(
        &mut self,
        id: u64,
        center: [i64; 3],
        capsule: Capsule,
        velocity_mm_s: [i64; 3],
        mass: u32,
    ) -> &mut Self {
        let body = capsule.aabb(center);
        let empty = MoveResult {
            from: body,
            to: body,
            delta: [0; 3],
            slides: 0,
            pushed_mm: 0,
            hit: false,
        };
        self.movers.push(Mover {
            id,
            body,
            prev: body,
            shape: Shape::Capsule(capsule),
            velocity_mm_s,
            mass,
            layer: LAYER_DEFAULT,
            mask: u16::MAX,
            asked: [0; 3],
            blocked_ticks: 0,
            plan: [0; 3],
            last: empty,
        });
        self
    }

    /// Move a capsule and replace its shape in one teleport.
    ///
    /// Crouch/stand changes the segment length; the caller keeps the feet where
    /// they are by computing the new centre.
    pub fn teleport_capsule(&mut self, id: u64, center: [i64; 3], capsule: Capsule) -> bool {
        if let Some(mover) = self.movers.iter_mut().find(|mover| mover.id == id) {
            let body = capsule.aabb(center);
            mover.body = body;
            mover.prev = body;
            mover.shape = Shape::Capsule(capsule);
            true
        } else {
            false
        }
    }

    /// Change a mover's velocity; the step applies it next tick.
    pub fn set_velocity(&mut self, id: u64, velocity_mm_s: [i64; 3]) -> bool {
        if let Some(mover) = self.movers.iter_mut().find(|mover| mover.id == id) {
            mover.velocity_mm_s = velocity_mm_s;
            true
        } else {
            false
        }
    }

    /// Put a mover's box somewhere else without touching its velocity.
    ///
    /// This is a carry, not a move: the previous box is left alone so the next
    /// step's sweep starts from where the body actually was, and the caller that
    /// carried it (a platform) is responsible for not putting it inside a wall.
    pub fn place_body(&mut self, id: u64, body: Aabb) -> bool {
        if let Some(mover) = self.movers.iter_mut().find(|mover| mover.id == id) {
            mover.body = body;
            true
        } else {
            false
        }
    }

    /// Put a mover's box somewhere else and forget the old box.
    ///
    /// Unlike [`SpaceSim::place_body`], the next step starts from the new box:
    /// this is a teleport/resize, not a carry. A character controller uses it for
    /// a step-up or a crouch, where the body really is at the new place and
    /// sweeping from the old one would collide with the obstacle it stepped over.
    pub fn teleport_body(&mut self, id: u64, body: Aabb) -> bool {
        if let Some(mover) = self.movers.iter_mut().find(|mover| mover.id == id) {
            mover.body = body;
            mover.prev = body;
            true
        } else {
            false
        }
    }

    /// Change a mover's mass.
    pub fn set_mass(&mut self, id: u64, mass: u32) -> bool {
        if let Some(mover) = self.movers.iter_mut().find(|mover| mover.id == id) {
            mover.mass = mass;
            true
        } else {
            false
        }
    }

    /// Change which layers a mover is and reacts to.
    ///
    /// Takes effect on the next step; a contact already made this step stands.
    pub fn set_body_filter(&mut self, id: u64, layer: u16, mask: u16) -> bool {
        if let Some(mover) = self.movers.iter_mut().find(|mover| mover.id == id) {
            mover.layer = layer;
            mover.mask = mask;
            true
        } else {
            false
        }
    }

    /// Change which layers a static box is and reacts to.
    ///
    /// Takes effect on the next step; queries see the old filter until the grid
    /// is rebuilt, which is what the world's own static grid handles.
    pub fn set_static_filter(&mut self, id: u64, layer: u16, mask: u16) -> bool {
        let mut found = false;
        for wall in &mut self.statics {
            if wall.id == id {
                wall.layer = layer;
                wall.mask = mask;
                found = true;
            }
        }
        found
    }

    /// Replace the body pairs that must neither collide nor push each other.
    ///
    /// Each pair is `(a, b)` in either order; ids are canonicalised, sorted and
    /// deduplicated. Takes effect on the next step: the swept pass, push pass,
    /// contact observation and impulse exchange skip a listed pair even if its
    /// layer/mask filters would otherwise interact. Stale ids that no longer name
    /// a mover simply never match. Pass an empty iterator to clear the table.
    pub fn set_ignored_pairs(&mut self, pairs: impl IntoIterator<Item = (u64, u64)>) {
        self.ignored_pairs.clear();
        self.ignored_pairs
            .extend(pairs.into_iter().map(|(a, b)| pair_key(a, b)));
        self.ignored_pairs.sort_unstable();
        self.ignored_pairs.dedup();
    }

    /// The ignored body pairs, sorted and canonicalised.
    pub fn ignored_pairs(&self) -> &[(u64, u64)] {
        &self.ignored_pairs
    }

    /// Whether `a` and `b` are currently configured to ignore each other.
    pub fn ignores_pair(&self, a: u64, b: u64) -> bool {
        pair_is_ignored(&self.ignored_pairs, a, b)
    }

    /// Drop a mover by id.
    pub fn remove_body(&mut self, id: u64) -> bool {
        let before = self.movers.len();
        self.movers.retain(|mover| mover.id != id);
        self.movers.len() != before
    }

    /// Rebuild the static grid if statics changed since the last rebuild.
    pub(super) fn ensure_grid(&mut self) {
        if !self.dirty {
            return;
        }
        self.grid.clear();
        for wall in &self.statics {
            self.grid.insert(wall.aabb());
        }
        self.dirty = false;
        self.rebuilds += 1;
    }
}
