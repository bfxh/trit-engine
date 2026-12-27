//! Integer joints for the authority layer.
//!
//! A [`WorldJoint`] ties two bodies of one zone together with a constraint
//! solved once per tick in deterministic integer millimetre arithmetic:
//!
//! - [`JointKind::Distance`] keeps two anchor points at a fixed distance
//!   (a rigid rod). Position is projected after the solver step, weighted by
//!   mass so the centre of mass does not move; the relative velocity along the
//!   rod is then removed the same way.
//! - [`JointKind::Hinge`] keeps the two anchor points coincident (point to
//!   point). The axes are carried for `trit-physics` and rendering; the integer
//!   layer has no oriented collider, so it enforces the anchor only.
//! - [`JointKind::Spring`] is a damped line spring: before the solver step it
//!   adds a velocity delta from `F = -(k·extension + c·relative speed)` along
//!   the line between the anchors, divided by each body's mass.
//!
//! Anchors are offsets from the body centre in **world axes** (millimetres):
//! boxes and capsules do not rotate in the integer solver, so a body-local
//! anchor and a world-axis offset are the same thing for them, and a sphere's
//! orientation never moves its centre. A body with `mass == 0` is immovable
//! and takes no correction; a joint between two immovable bodies is inert.
//!
//! Joints are solved in ascending id order with Gauss-Seidel semantics: a later
//! joint reads the state the earlier one produced. Everything is integer
//! (`i128` intermediates, truncating division), so a recording replays bit for
//! bit.

use std::collections::HashSet;

use crate::{Shape, World};

/// Q30 one, the fixed-point scale for constraint directions.
const Q30: i128 = 1 << 30;
/// Nanoseconds per second.
const NS_PER_S: i128 = 1_000_000_000;
/// Largest accepted axis component, in micro-units (`1_000_000` = unit).
pub const MAX_AXIS_MICRO: i64 = 1_000_000;
/// Largest accepted spring stiffness, in N/m.
pub const MAX_SPRING_STIFFNESS_N_M: i64 = 1_000_000_000;
/// Largest accepted spring damping, in N·s/m.
pub const MAX_SPRING_DAMPING_NS_M: i64 = 1_000_000_000;

/// Optional per-joint behavior for the integer authority layer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WorldJointSettings {
    /// Break threshold in `kg·mm/s` (one N·s is `1000`). The joint is removed
    /// in a tick whose constraint load exceeds this value; `None` never
    /// breaks, and `Some(0)` breaks on any nonzero load. Must be `>= 0`.
    pub break_impulse: Option<i64>,
    /// Whether the two connected bodies still generate contacts with each
    /// other. Default `false`, matching `trit-physics`: joint halves that
    /// overlap at a pivot do not push each other apart.
    pub collide_connected: bool,
}

impl WorldJointSettings {
    /// Whether every setting is inside its documented domain.
    pub fn is_valid(&self) -> bool {
        match self.break_impulse {
            Some(limit) => limit >= 0,
            None => true,
        }
    }
}

fn exceeds_break(settings: &WorldJointSettings, load: i128) -> bool {
    matches!(settings.break_impulse, Some(limit) if load > i128::from(limit))
}

/// What kind of constraint a [`WorldJoint`] is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JointKind {
    /// Rigid rod: the two anchor points stay `rest_mm` apart.
    Distance {
        /// Anchor on body `a`, offset from its centre in world axes (mm).
        anchor_a_mm: [i64; 3],
        /// Anchor on body `b`, offset from its centre in world axes (mm).
        anchor_b_mm: [i64; 3],
        /// Rod length in millimetres, `>= 0`.
        rest_mm: i64,
    },
    /// Point-to-point hinge: the two anchor points coincide. Axes are kept for
    /// `trit-physics` / rendering; the integer layer enforces the anchor only.
    Hinge {
        /// Anchor on body `a`, offset from its centre in world axes (mm).
        anchor_a_mm: [i64; 3],
        /// Anchor on body `b`, offset from its centre in world axes (mm).
        anchor_b_mm: [i64; 3],
        /// Hinge axis in body `a`'s frame, unit-ish micro-units.
        axis_a_micro: [i64; 3],
        /// Hinge axis in body `b`'s frame, unit-ish micro-units.
        axis_b_micro: [i64; 3],
    },
    /// Damped line spring between the two anchor points.
    Spring {
        /// Anchor on body `a`, offset from its centre in world axes (mm).
        anchor_a_mm: [i64; 3],
        /// Anchor on body `b`, offset from its centre in world axes (mm).
        anchor_b_mm: [i64; 3],
        /// Rest length in millimetres, `>= 0`.
        rest_mm: i64,
        /// Stiffness `k` in N/m (`kg/s²`), `0..=MAX_SPRING_STIFFNESS_N_M`.
        stiffness_n_m: i64,
        /// Damping `c` in N·s/m, `0..=MAX_SPRING_DAMPING_NS_M`.
        damping_ns_m: i64,
    },
}

impl JointKind {
    /// Whether every parameter is inside its documented domain.
    pub fn is_valid(&self) -> bool {
        match *self {
            JointKind::Distance { rest_mm, .. } => rest_mm >= 0,
            JointKind::Hinge {
                axis_a_micro,
                axis_b_micro,
                ..
            } => axis_ok(axis_a_micro) && axis_ok(axis_b_micro),
            JointKind::Spring {
                rest_mm,
                stiffness_n_m,
                damping_ns_m,
                ..
            } => {
                rest_mm >= 0
                    && (0..=MAX_SPRING_STIFFNESS_N_M).contains(&stiffness_n_m)
                    && (0..=MAX_SPRING_DAMPING_NS_M).contains(&damping_ns_m)
            }
        }
    }

    /// Both anchor offsets of this joint, in world axes.
    pub fn anchors_mm(&self) -> ([i64; 3], [i64; 3]) {
        match *self {
            JointKind::Distance {
                anchor_a_mm,
                anchor_b_mm,
                ..
            }
            | JointKind::Hinge {
                anchor_a_mm,
                anchor_b_mm,
                ..
            }
            | JointKind::Spring {
                anchor_a_mm,
                anchor_b_mm,
                ..
            } => (anchor_a_mm, anchor_b_mm),
        }
    }
}

fn axis_ok(axis: [i64; 3]) -> bool {
    if axis.iter().any(|c| c.abs() > MAX_AXIS_MICRO) {
        return false;
    }
    let norm_sq: i128 = axis.iter().map(|c| i128::from(*c) * i128::from(*c)).sum();
    norm_sq > 0
}

/// A joint attached to the world by [`World::add_joint`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WorldJoint {
    /// Stable id, ascending with each add.
    pub id: u64,
    /// Zone holding both bodies.
    pub zone: u64,
    /// First body.
    pub a: u64,
    /// Second body.
    pub b: u64,
    /// Constraint parameters.
    pub kind: JointKind,
    /// Break threshold and connected-body collision filter.
    pub settings: WorldJointSettings,
}

impl World {
    /// Adds a joint between bodies `a` and `b` of an existing `zone` with
    /// [`WorldJointSettings::default`].
    ///
    /// Returns `None` — without consuming an id or changing the world — when
    /// `zone` or either body is missing, `a == b`, or `kind` is out of domain.
    pub fn add_joint(&mut self, zone: u64, a: u64, b: u64, kind: JointKind) -> Option<u64> {
        self.add_joint_with_settings(zone, a, b, kind, WorldJointSettings::default())
    }

    /// Adds a joint with explicit break threshold and collision filter.
    ///
    /// Same validation and id rules as [`World::add_joint`]; `settings` must
    /// also pass [`WorldJointSettings::is_valid`].
    pub fn add_joint_with_settings(
        &mut self,
        zone: u64,
        a: u64,
        b: u64,
        kind: JointKind,
        settings: WorldJointSettings,
    ) -> Option<u64> {
        if a == b || !kind.is_valid() || !settings.is_valid() {
            return None;
        }
        let source = self.zones.iter().find(|candidate| candidate.id == zone)?;
        if source.body(a).is_none() || source.body(b).is_none() {
            return None;
        }
        let id = self.next_joint;
        self.next_joint = self.next_joint.saturating_add(1);
        self.joints.push(WorldJoint {
            id,
            zone,
            a,
            b,
            kind,
            settings,
        });
        Some(id)
    }

    /// Replaces an existing joint's break threshold and collision filter.
    /// `false` for a missing id or invalid settings.
    pub fn set_joint_settings(&mut self, id: u64, settings: WorldJointSettings) -> bool {
        if !settings.is_valid() {
            return false;
        }
        match self.joints.iter_mut().find(|joint| joint.id == id) {
            Some(joint) => {
                joint.settings = settings;
                true
            }
            None => false,
        }
    }

    /// Replaces an existing joint's parameters. `false` for a missing id or an
    /// out-of-domain `kind`.
    pub fn set_joint(&mut self, id: u64, kind: JointKind) -> bool {
        if !kind.is_valid() {
            return false;
        }
        match self.joints.iter_mut().find(|joint| joint.id == id) {
            Some(joint) => {
                joint.kind = kind;
                true
            }
            None => false,
        }
    }

    /// Removes a joint by id. Remaining ids keep their order and meaning.
    pub fn remove_joint(&mut self, id: u64) -> bool {
        let before = self.joints.len();
        self.joints.retain(|joint| joint.id != id);
        self.joints.len() != before
    }

    /// Removes every joint; the next [`World::add_joint`] id keeps increasing.
    pub fn clear_joints(&mut self) {
        self.joints.clear();
    }

    /// All joints in ascending id order.
    pub fn joints(&self) -> &[WorldJoint] {
        &self.joints
    }

    /// Joint lookup by id.
    pub fn joint(&self, id: u64) -> Option<&WorldJoint> {
        self.joints.iter().find(|joint| joint.id == id)
    }

    /// Number of joints in the world.
    pub fn joint_count(&self) -> usize {
        self.joints.len()
    }

    /// Drop every joint that names `body` in `zone`.
    pub(super) fn remove_joints_touching(&mut self, zone: u64, body: u64) {
        self.joints
            .retain(|joint| !(joint.zone == zone && (joint.a == body || joint.b == body)));
    }

    /// Reads both bodies of a joint.
    fn joint_bodies(&self, zone_id: u64, a: u64, b: u64) -> Option<[crate::Body; 2]> {
        let zone = self.zones.iter().find(|zone| zone.id == zone_id)?;
        let a = *zone.body(a)?;
        let b = *zone.body(b)?;
        Some([a, b])
    }

    /// Adds `delta` to a body's velocity (saturating), in the authority copy
    /// and in the solver.
    fn add_body_velocity(&mut self, zone_id: u64, id: u64, delta: [i128; 3]) {
        if delta == [0; 3] {
            return;
        }
        let Some(body) = self
            .zones
            .iter()
            .find(|zone| zone.id == zone_id)
            .and_then(|zone| zone.body(id))
        else {
            return;
        };
        let mut next = [0i64; 3];
        for axis in 0..3 {
            next[axis] = (body.velocity_mm_s[axis] as i128 + delta[axis])
                .clamp(i64::MIN as i128, i64::MAX as i128) as i64;
        }
        self.set_velocity(zone_id, id, next);
    }

    /// Shifts a body's centre by `delta` (mm), moving `prev_center_mm` with it
    /// and teleporting the solver's mover onto the new box.
    fn shift_body_center(&mut self, zone_id: u64, id: u64, delta: [i128; 3]) -> bool {
        if delta == [0; 3] {
            return false;
        }
        let (center, aabb, shape) = {
            let Some(zone) = self
                .zones
                .iter_mut()
                .find(|candidate| candidate.id == zone_id)
            else {
                return false;
            };
            let Some(body) = zone.bodies.iter_mut().find(|body| body.id == id) else {
                return false;
            };
            let mut center = [0i64; 3];
            for axis in 0..3 {
                let value = (body.center_mm[axis] as i128 + delta[axis])
                    .clamp(i64::MIN as i128, i64::MAX as i128) as i64;
                center[axis] = value;
                body.center_mm[axis] = value;
                body.prev_center_mm[axis] = (body.prev_center_mm[axis] as i128 + delta[axis])
                    .clamp(i64::MIN as i128, i64::MAX as i128)
                    as i64;
            }
            (center, body.aabb(), body.shape)
        };
        let _ = match shape {
            Shape::Capsule(capsule) => self
                .sim
                .space_mut(zone_id)
                .teleport_capsule(id, center, capsule),
            Shape::Box => self.sim.space_mut(zone_id).teleport_body(id, aabb),
        };
        true
    }

    /// Applies every spring joint's force as a velocity delta, before the
    /// solver step. Joints run in ascending id order.
    pub(super) fn apply_joint_forces(&mut self, dt_ns: u64) {
        if dt_ns == 0 || self.joints.is_empty() {
            return;
        }
        let joints = self.joints.clone();
        let mut broken = Vec::new();
        for joint in &joints {
            let JointKind::Spring {
                anchor_a_mm,
                anchor_b_mm,
                rest_mm,
                stiffness_n_m,
                damping_ns_m,
            } = joint.kind
            else {
                continue;
            };
            if stiffness_n_m == 0 && damping_ns_m == 0 {
                continue;
            }
            let Some([a, b]) = self.joint_bodies(joint.zone, joint.a, joint.b) else {
                continue;
            };
            let pa = offset_point(a.center_mm, anchor_a_mm);
            let pb = offset_point(b.center_mm, anchor_b_mm);
            let gap = [pb[0] - pa[0], pb[1] - pa[1], pb[2] - pa[2]];
            let len = isqrt(dot(gap, gap));
            if len == 0 {
                continue;
            }
            let dir_q30 = [0, 1, 2].map(|axis| gap[axis] * Q30 / len);
            let extension = len - i128::from(rest_mm);
            let rel_v =
                [0, 1, 2].map(|axis| a.velocity_mm_s[axis] as i128 - b.velocity_mm_s[axis] as i128);
            let vrel = dot(rel_v, dir_q30) / Q30;
            // `vrel` is positive when the bodies approach; damping opposes it.
            let stretch = i128::from(stiffness_n_m) * extension - i128::from(damping_ns_m) * vrel;
            if stretch == 0 {
                continue;
            }
            let impulse = stretch * i128::from(dt_ns) / NS_PER_S;
            if impulse == 0 {
                continue;
            }
            if exceeds_break(&joint.settings, impulse.abs()) {
                broken.push(joint.id);
                continue;
            }
            // Body `a` is pulled toward `b` (+dir), body `b` toward `a` (-dir).
            for (body, sign) in [(a, 1i128), (b, -1i128)] {
                if body.mass == 0 {
                    continue;
                }
                let mass = i128::from(body.mass);
                let delta = [0, 1, 2].map(|axis| sign * (impulse / mass) * dir_q30[axis] / Q30);
                self.add_body_velocity(joint.zone, body.id, delta);
            }
        }
        for id in broken {
            self.remove_joint(id);
        }
    }

    /// Installs every non-colliding joint's body pair into its solver space so
    /// the swept pass, push pass and contact observation skip them.
    pub(super) fn sync_joint_contact_filters(&mut self) {
        let mut pairs_by_zone: Vec<(u64, Vec<(u64, u64)>)> = self
            .zones
            .iter()
            .map(|zone| (zone.id, Vec::new()))
            .collect();
        for joint in &self.joints {
            if joint.settings.collide_connected {
                continue;
            }
            let Some((_, pairs)) = pairs_by_zone
                .iter_mut()
                .find(|(zone, _)| *zone == joint.zone)
            else {
                continue;
            };
            let pair = if joint.a <= joint.b {
                (joint.a, joint.b)
            } else {
                (joint.b, joint.a)
            };
            if !pairs.contains(&pair) {
                pairs.push(pair);
            }
        }
        for (zone, pairs) in pairs_by_zone {
            if self.sim.space(zone).is_some() {
                self.sim.space_mut(zone).set_ignored_pairs(pairs);
            }
        }
    }

    /// Whether a non-colliding joint in `zone` connects `a` and `b`.
    pub(super) fn joint_blocks_pair(&self, zone: u64, a: u64, b: u64) -> bool {
        self.joints.iter().any(|joint| {
            joint.zone == zone
                && !joint.settings.collide_connected
                && ((joint.a == a && joint.b == b) || (joint.a == b && joint.b == a))
        })
    }

    /// Projects every distance / hinge constraint once: positions first (mass
    /// weighted), then the relative velocity along the constraint axis.
    ///
    /// Joints whose load this tick exceeds `settings.break_impulse` are
    /// skipped and removed without touching either body. Runs after the solver
    /// step and the contact passes; zones that had a body moved get their body
    /// grid rebuilt so later queries see the new boxes.
    pub(super) fn solve_joint_constraints(&mut self, dt_ns: u64) {
        if self.joints.is_empty() {
            return;
        }
        let joints = self.joints.clone();
        let mut broken = Vec::new();
        let mut touched: HashSet<u64> = HashSet::new();
        for joint in &joints {
            let (rest_mm,) = match joint.kind {
                JointKind::Distance { rest_mm, .. } => (rest_mm,),
                JointKind::Hinge { .. } => (0,),
                JointKind::Spring { .. } => continue,
            };
            let Some([a, b]) = self.joint_bodies(joint.zone, joint.a, joint.b) else {
                continue;
            };
            let (anchor_a, anchor_b) = joint.kind.anchors_mm();
            let pa = offset_point(a.center_mm, anchor_a);
            let pb = offset_point(b.center_mm, anchor_b);
            let gap = [pb[0] - pa[0], pb[1] - pa[1], pb[2] - pa[2]];
            let len = isqrt(dot(gap, gap));
            if len == 0 {
                continue;
            }
            let dir_q30 = [0, 1, 2].map(|axis| gap[axis] * Q30 / len);

            // Mass-weighted share of a correction. With one immovable body the movable
            // one takes the whole correction; with two dynamic bodies each takes the
            // other's mass over the total so the centre of mass does not move.
            let (wa, wb, den) = match (a.mass, b.mass) {
                (0, 0) => continue,
                (0, _) => (0, 1, 1),
                (_, 0) => (1, 0, 1),
                (ma, mb) => (
                    i128::from(mb),
                    i128::from(ma),
                    i128::from(ma) + i128::from(mb),
                ),
            };
            if den == 0 {
                continue;
            }

            let error = len - i128::from(rest_mm);
            let rel =
                [0, 1, 2].map(|axis| a.velocity_mm_s[axis] as i128 - b.velocity_mm_s[axis] as i128);
            let vn = dot(rel, dir_q30) / Q30;
            if dt_ns > 0 {
                // Constraint load in kg·mm/s: the larger of the velocity
                // impulse and the position-error impulse, scaled by the
                // reduced mass (the movable mass when one side is immovable).
                let (ma, mb) = (i128::from(a.mass), i128::from(b.mass));
                let (num, mass_den) = match (ma, mb) {
                    (0, 0) => (0, 1),
                    (0, _) => (mb, 1),
                    (_, 0) => (ma, 1),
                    _ => (ma * mb, ma + mb),
                };
                let speed = vn.abs().max(error.abs() * NS_PER_S / i128::from(dt_ns));
                let load = speed * num / mass_den;
                if exceeds_break(&joint.settings, load) {
                    broken.push(joint.id);
                    continue;
                }
            }

            if error != 0 {
                let mut delta_a = [0i128; 3];
                let mut delta_b = [0i128; 3];
                for axis in 0..3 {
                    let full = dir_q30[axis] * error / Q30;
                    delta_a[axis] = full * wa / den;
                    delta_b[axis] = -full * wb / den;
                }
                let moved_a = self.shift_body_center(joint.zone, joint.a, delta_a);
                let moved_b = self.shift_body_center(joint.zone, joint.b, delta_b);
                if moved_a || moved_b {
                    touched.insert(joint.zone);
                }
            }

            // Remove the relative velocity along the constraint axis.
            if vn != 0 {
                let mut dv_a = [0i128; 3];
                let mut dv_b = [0i128; 3];
                for axis in 0..3 {
                    let full = dir_q30[axis] * vn / Q30;
                    dv_a[axis] = -full * wa / den;
                    dv_b[axis] = full * wb / den;
                }
                self.add_body_velocity(joint.zone, joint.a, dv_a);
                self.add_body_velocity(joint.zone, joint.b, dv_b);
            }
        }
        for id in broken {
            self.remove_joint(id);
        }
        for zone in touched {
            if let Some(zone) = self.zones.iter_mut().find(|candidate| candidate.id == zone) {
                zone.grid.clear();
                for body in &zone.bodies {
                    zone.grid.insert(body.broad_aabb());
                }
            }
        }
    }
}

fn offset_point(center: [i64; 3], anchor: [i64; 3]) -> [i128; 3] {
    [
        i128::from(center[0]) + i128::from(anchor[0]),
        i128::from(center[1]) + i128::from(anchor[1]),
        i128::from(center[2]) + i128::from(anchor[2]),
    ]
}

fn dot(a: [i128; 3], b: [i128; 3]) -> i128 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

/// Largest integer `r` with `r * r <= n`; `0` for `n <= 0`.
fn isqrt(n: i128) -> i128 {
    if n <= 0 {
        return 0;
    }
    let bits = 128 - n.leading_zeros() as i32;
    let mut x = 1i128 << ((bits + 1) / 2);
    loop {
        let y = (x + n / x) / 2;
        if y >= x {
            return x;
        }
        x = y;
    }
}
