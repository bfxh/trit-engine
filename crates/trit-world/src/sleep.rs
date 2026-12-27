//! Sleeping islands and solver pruning for the integer authority layer.
//!
//! Sleeping is opt-in through [`World::with_sleeping`] / [`World::set_sleeping_enabled`].
//! A body is eligible once its linear speed is at most
//! [`SLEEP_LINEAR_SPEED_MM_S`], its spin at most [`SLEEP_ANGULAR_SPEED_MRAD_S`]
//! and it is not driven by a spring or an active hinge motor. Bodies connected
//! by joints or touching through the body grid form one island: if any member
//! is still moving, the whole island stays awake; once every member stays slow
//! for [`SLEEP_TICKS`] consecutive ticks the island sleeps together with zero
//! velocity and spin.
//!
//! While asleep the main solver passes skip the body (`solver_skipped` counts
//! the skipped body iterations), its grid box is left untouched, and the next
//! tick's force fields skip it too — gravity or wind that was already balanced
//! by contact does not keep waking it. Editing the body, a joint, a platform or
//! a force field wakes the affected island immediately; an awake body sweeping
//! into a sleeper wakes that sleeper after the solver step.
//!
//! Sleep state is runtime state only: it is never serialized into scene files.

use std::collections::BTreeSet;

use super::*;

/// Largest linear speed (per axis, mm/s) a body may have and still fall asleep.
pub const SLEEP_LINEAR_SPEED_MM_S: i64 = 20;
/// Largest angular speed (per axis, mrad/s) a body may have and still fall asleep.
pub const SLEEP_ANGULAR_SPEED_MRAD_S: i64 = 20;
/// Consecutive slow ticks an island needs before it sleeps.
pub const SLEEP_TICKS: u32 = 30;

impl World {
    /// Enable or disable sleeping islands for this world (off by default).
    pub fn with_sleeping(mut self, enabled: bool) -> Self {
        self.sleep_enabled = enabled;
        if !enabled {
            self.wake_all();
        }
        self
    }

    /// Turn sleeping islands on or off. Turning it off wakes every sleeper.
    pub fn set_sleeping_enabled(&mut self, enabled: bool) {
        self.sleep_enabled = enabled;
        if !enabled {
            self.wake_all();
        }
    }

    /// Whether sleeping islands are enabled.
    pub fn sleep_enabled(&self) -> bool {
        self.sleep_enabled
    }

    /// Whether a body is currently asleep.
    pub fn is_sleeping(&self, zone: u64, id: u64) -> bool {
        self.sleeping.contains(&(zone, id))
    }

    /// Number of sleeping bodies across all zones.
    pub fn sleeping_count(&self) -> usize {
        self.sleeping.len()
    }

    /// Wake a body and its joint island. Returns `false` only when the body
    /// does not exist; waking an already awake body is a valid no-op.
    pub fn wake_body(&mut self, zone: u64, id: u64) -> bool {
        if !self.body_exists(zone, id) {
            return false;
        }
        self.wake_body_island(zone, id);
        true
    }

    /// Wake every sleeping body in the world.
    pub fn wake_all(&mut self) {
        let sleeping: Vec<(u64, u64)> = self.sleeping.iter().copied().collect();
        for (zone, id) in sleeping {
            self.wake_body_island(zone, id);
        }
        self.sleep_idle.clear();
    }

    /// Force a dynamic body to sleep immediately. Returns `false` for a missing
    /// or immovable body. The rest of its joint island is woken if it was split.
    pub fn sleep_body(&mut self, zone: u64, id: u64) -> bool {
        let Some(body) = self.body(zone, id) else {
            return false;
        };
        if body.mass == 0 {
            return false;
        }
        self.mark_sleeping(zone, id);
        true
    }

    /// Whether a body exists in a zone.
    fn body_exists(&self, zone: u64, id: u64) -> bool {
        self.zones
            .iter()
            .any(|candidate| candidate.id == zone && candidate.body(id).is_some())
    }

    /// Look up one authoritative body.
    fn body(&self, zone: u64, id: u64) -> Option<Body> {
        self.zones
            .iter()
            .find(|candidate| candidate.id == zone)
            .and_then(|candidate| candidate.body(id))
            .copied()
    }

    /// Note that a body received activity from outside the sleep logic.
    ///
    /// A sleeping body wakes with its whole island and clears its warm-start
    /// caches; an awake body only resets its idle counter.
    pub(super) fn note_activity(&mut self, zone: u64, id: u64) {
        if self.sleeping.contains(&(zone, id)) {
            self.wake_body_island(zone, id);
        } else {
            self.sleep_idle.remove(&(zone, id));
        }
    }

    /// Whether a body may be skipped as inert in joint solver checks: either it
    /// is asleep, immovable, or missing.
    pub(super) fn joint_endpoint_inactive(&self, zone: u64, id: u64) -> bool {
        self.sleeping.contains(&(zone, id)) || self.body(zone, id).is_none_or(|body| body.mass == 0)
    }

    /// Wake every sleeper in the joint island containing `id`.
    pub(super) fn wake_body_island(&mut self, zone: u64, id: u64) {
        let mut island: Vec<u64> = Vec::new();
        let mut stack: Vec<u64> = vec![id];
        let mut visited: BTreeSet<u64> = BTreeSet::new();
        while let Some(current) = stack.pop() {
            if !visited.insert(current) {
                continue;
            }
            if let Some(body) = self.body(zone, current) {
                if body.mass != 0 {
                    island.push(current);
                }
            } else {
                continue;
            }
            for joint in &self.joints {
                if joint.zone != zone {
                    continue;
                }
                let other = if joint.a == current {
                    Some(joint.b)
                } else if joint.b == current {
                    Some(joint.a)
                } else {
                    None
                };
                if let Some(other) = other {
                    if !visited.contains(&other) && self.body(zone, other).is_some() {
                        stack.push(other);
                    }
                }
            }
        }
        for body_id in island {
            let key = (zone, body_id);
            self.sleep_idle.remove(&key);
            if self.sleeping.remove(&key) {
                self.clear_sleep_warm(zone, body_id);
            }
        }
        self.sleep_idle.remove(&(zone, id));
    }

    /// Wake every body of a zone (used after static or field edits).
    pub(super) fn wake_zone(&mut self, zone: u64) {
        self.sleep_idle
            .retain(|(candidate, _), _| *candidate != zone);
        let mut sleeping: Vec<u64> = self
            .sleeping
            .iter()
            .filter(|(candidate, _)| *candidate == zone)
            .map(|(_, id)| *id)
            .collect();
        sleeping.sort_unstable();
        for id in sleeping {
            self.wake_body_island(zone, id);
        }
    }

    /// Wake sleepers that a moving platform is carrying this tick.
    pub(super) fn wake_platform_riders(&mut self) {
        if self.platforms.is_empty() || self.sleeping.is_empty() {
            return;
        }
        let mut ids: Vec<u64> = self.platforms.keys().copied().collect();
        ids.sort_unstable();
        let mut riders: Vec<(u64, u64)> = Vec::new();
        for id in ids {
            let Some(platform) = self.platforms.get(&id).copied() else {
                continue;
            };
            if platform.velocity_mm_s == [0; 3] {
                continue;
            }
            let Some(zone) = self.zones.iter().find(|zone| zone.id == platform.zone) else {
                continue;
            };
            let Some(wall) = zone.statics.iter().find(|wall| wall.id() == id) else {
                continue;
            };
            for body in &zone.bodies {
                if self.sleeping.contains(&(zone.id, body.id)) && Self::rides_platform(body, wall) {
                    riders.push((zone.id, body.id));
                }
            }
        }
        for (zone, id) in riders {
            self.wake_body_island(zone, id);
        }
    }

    /// Clear the warm-start cache entries that mention `id`.
    fn clear_sleep_warm(&mut self, zone: u64, id: u64) {
        self.obb_warm
            .retain(|(candidate, a, b), _| !(*candidate == zone && (*a == id || *b == id)));
        let joint_ids: BTreeSet<u64> = self
            .joints
            .iter()
            .filter(|joint| joint.zone == zone && (joint.a == id || joint.b == id))
            .map(|joint| joint.id)
            .collect();
        self.joint_warm
            .retain(|joint_id, _| !joint_ids.contains(joint_id));
    }

    /// Put one body to sleep, zeroing its velocity, spin and support carry.
    fn mark_sleeping(&mut self, zone: u64, id: u64) {
        let key = (zone, id);
        if !self.sleeping.insert(key) {
            return;
        }
        self.sleep_idle.remove(&key);
        self.clear_sleep_warm(zone, id);
        if let Some(zone_ref) = self.zones.iter_mut().find(|candidate| candidate.id == zone) {
            if let Some(body) = zone_ref.bodies.iter_mut().find(|body| body.id == id) {
                body.velocity_mm_s = [0; 3];
                body.angular_velocity_mrad_s = [0; 3];
                body.support_velocity_mm_s = [0; 3];
                body.prev_center_mm = body.center_mm;
                body.prev_orientation_q30 = body.orientation_q30;
            }
        }
        self.sim.space_mut(zone).set_velocity(id, [0; 3]);
    }

    /// Wake sleepers that an awake dynamic body swept into or now touches.
    pub(super) fn wake_sleepers_touched(&mut self) {
        if self.sleeping.is_empty() {
            return;
        }
        let mut touched: Vec<(u64, u64)> = Vec::new();
        let margin = trit_sim::SKIN_MM * 4;
        for (zone, id) in self.sleeping.iter().copied() {
            let Some(zone_ref) = self.zones.iter().find(|candidate| candidate.id == zone) else {
                continue;
            };
            let Some(sleeper) = zone_ref.body(id) else {
                continue;
            };
            let sleeper_box = sleeper.broad_aabb().expanded(margin);
            for body in &zone_ref.bodies {
                if body.id == id || body.mass == 0 || self.sleeping.contains(&(zone, body.id)) {
                    continue;
                }
                let mut now = *body;
                now.center_mm = body.prev_center_mm;
                let swept_before = now.broad_aabb();
                let swept = body.broad_aabb().union(&swept_before);
                if swept.overlaps(&sleeper_box) {
                    touched.push((zone, id));
                    break;
                }
            }
        }
        for (zone, id) in touched {
            self.wake_body_island(zone, id);
        }
    }

    /// Update idle counters and put whole islands to sleep at the end of a tick.
    pub(super) fn update_sleep(&mut self) {
        if !self.sleep_enabled || self.sleeping.is_empty() && self.zones.is_empty() {
            return;
        }
        let mut wake_list: Vec<(u64, u64)> = Vec::new();
        let mut sleep_list: Vec<(u64, u64)> = Vec::new();
        let mut idle_next: Vec<((u64, u64), u32)> = Vec::new();
        let mut idle_reset: Vec<(u64, u64)> = Vec::new();
        for zone in &self.zones {
            let dynamic: Vec<usize> = zone
                .bodies
                .iter()
                .enumerate()
                .filter(|(_, body)| body.mass != 0)
                .map(|(index, _)| index)
                .collect();
            let n = dynamic.len();
            if n == 0 {
                continue;
            }
            let mut slot_of: HashMap<u64, usize> = HashMap::with_capacity(n);
            for (slot, &index) in dynamic.iter().enumerate() {
                slot_of.insert(zone.bodies[index].id, slot);
            }
            let mut parent: Vec<usize> = (0..n).collect();
            fn find(parent: &mut [usize], mut value: usize) -> usize {
                while parent[value] != value {
                    parent[value] = parent[parent[value]];
                    value = parent[value];
                }
                value
            }
            fn union(parent: &mut [usize], a: usize, b: usize) {
                let ra = find(parent, a);
                let rb = find(parent, b);
                if ra != rb {
                    parent[rb] = ra;
                }
            }
            for joint in &self.joints {
                if joint.zone != zone.id {
                    continue;
                }
                if let (Some(&sa), Some(&sb)) = (slot_of.get(&joint.a), slot_of.get(&joint.b)) {
                    union(&mut parent, sa, sb);
                }
            }
            // Touching bodies share an island too: a slow body resting on a
            // moving one must stay awake until both settle.
            for slot in 0..n {
                let body = &zone.bodies[dynamic[slot]];
                let query = body.broad_aabb().expanded(trit_sim::SKIN_MM * 2);
                for index in zone.grid.query(query) {
                    let Some(&other_slot) = slot_of.get(&zone.bodies[index as usize].id) else {
                        continue;
                    };
                    if other_slot <= slot {
                        continue;
                    }
                    let other = &zone.bodies[dynamic[other_slot]];
                    if body
                        .broad_aabb()
                        .overlaps(&other.broad_aabb().expanded(trit_sim::SKIN_MM * 2))
                    {
                        union(&mut parent, slot, other_slot);
                    }
                }
            }
            let mut groups: HashMap<usize, Vec<usize>> = HashMap::new();
            for slot in 0..n {
                let root = find(&mut parent, slot);
                groups.entry(root).or_default().push(slot);
            }
            let mut roots: Vec<usize> = groups.keys().copied().collect();
            roots.sort_unstable();
            for root in roots {
                let members = &groups[&root];
                let mut all_eligible = true;
                let mut all_sleeping = true;
                let mut group_idle = u32::MAX;
                let mut any_ineligible_sleeping = false;
                for &slot in members {
                    let body = &zone.bodies[dynamic[slot]];
                    let key = (zone.id, body.id);
                    let asleep = self.sleeping.contains(&key);
                    all_sleeping &= asleep;
                    let eligible = Self::sleep_eligible(body, zone.id, &self.joints);
                    if !eligible {
                        all_eligible = false;
                        any_ineligible_sleeping |= asleep;
                    }
                    group_idle = group_idle.min(self.sleep_idle.get(&key).copied().unwrap_or(0));
                }
                if all_sleeping && all_eligible {
                    continue;
                }
                if !all_eligible {
                    for &slot in members {
                        idle_reset.push((zone.id, zone.bodies[dynamic[slot]].id));
                    }
                    if any_ineligible_sleeping {
                        wake_list.push((zone.id, zone.bodies[dynamic[members[0]]].id));
                    }
                    continue;
                }
                let next = group_idle.saturating_add(1);
                if next >= SLEEP_TICKS {
                    for &slot in members {
                        sleep_list.push((zone.id, zone.bodies[dynamic[slot]].id));
                    }
                } else {
                    for &slot in members {
                        idle_next.push(((zone.id, zone.bodies[dynamic[slot]].id), next));
                    }
                }
            }
        }
        for (zone, id) in idle_reset {
            self.sleep_idle.remove(&(zone, id));
        }
        for (key, next) in idle_next {
            self.sleep_idle.insert(key, next);
        }
        for (zone, id) in wake_list {
            self.wake_body_island(zone, id);
        }
        for (zone, id) in sleep_list {
            self.mark_sleeping(zone, id);
        }
    }

    /// Whether one body is slow and undriven enough to join a sleeping island.
    fn sleep_eligible(body: &Body, zone: u64, joints: &[crate::joints::WorldJoint]) -> bool {
        if body.mass == 0 {
            return false;
        }
        if body
            .velocity_mm_s
            .iter()
            .any(|v| v.abs() > SLEEP_LINEAR_SPEED_MM_S)
            || body
                .angular_velocity_mrad_s
                .iter()
                .any(|w| w.abs() > SLEEP_ANGULAR_SPEED_MRAD_S)
            || body.support_velocity_mm_s != [0; 3]
        {
            return false;
        }
        for joint in joints {
            if joint.zone != zone || (joint.a != body.id && joint.b != body.id) {
                continue;
            }
            match joint.kind {
                JointKind::Spring {
                    stiffness_n_m,
                    damping_ns_m,
                    ..
                } if stiffness_n_m != 0 || damping_ns_m != 0 => return false,
                JointKind::Hinge { .. } => {
                    if let Some(motor) = joint.settings.motor {
                        if motor.max_torque_mnm > 0 && motor.target_velocity_mrad_s != 0 {
                            return false;
                        }
                    }
                }
                _ => {}
            }
        }
        true
    }
}
