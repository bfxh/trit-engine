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
//!   point), keeps both bodies' hinge axes parallel (two tangent velocity
//!   rows plus an inverse-inertia weighted split orientation correction), and
//!   optionally runs integer hinge actuators: angle limits and a motor about
//!   body `a`'s hinge axis (see [`WorldJointSettings`]). The actuator measures
//!   the relative orientation of the two bodies about the common axis.
//! - [`JointKind::Spring`] is a damped line spring: before the solver step it
//!   adds a velocity delta from `F = -(k·extension + c·relative speed)` along
//!   the line between the anchors, divided by each body's mass.
//!
//! Anchors are offsets from the body centre in **world axes** (millimetres).
//! A sphere's orientation never moves its centre, but boxes and capsules do
//! rotate now, so an anchored pair is only exact when the bodies stay
//! unrotated or the anchor sits at the centre; rotating anchors with body
//! orientation and lever-arm dynamics remain a documented parity gap against
//! `trit-physics`. A body with `mass == 0` is immovable and takes no
//! correction; a joint between two immovable bodies is inert.
//!
//! Joints are solved in ascending id order with Gauss-Seidel semantics: a later
//! joint reads the state the earlier one produced. Everything is integer
//! (`i128` intermediates, truncating division), so a recording replays bit for
//! bit.

use std::collections::HashSet;

use super::{
    angular_axis_delta_mrad, angular_axis_inv_scaled, clamp_spin, quat_rotate,
    rotate_orientation_urad, Shape, World,
};

/// Relative hinge frame: the angle of body `b` with respect to `a` around the
/// hinge axis plus both bodies' world-space hinge axes (Q30 unit vectors).
struct HingeFrame {
    angle_urad: i64,
    axis_a: [i128; 3],
    axis_b: [i128; 3],
}

impl HingeFrame {
    /// `axis_a × axis_b` in Q30, approximately the relative tilt vector `θ` for
    /// small misalignments.
    fn error_q30(&self) -> [i128; 3] {
        let error = cross(self.axis_a, self.axis_b);
        [error[0] / Q30, error[1] / Q30, error[2] / Q30]
    }
}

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
/// Hinge angle bias fed back per second (`0.2` per second at 60 Hz).
const BAUMGARTE_DEN: i128 = 5;
/// Largest angular bias a hinge limit may ask for, `20 rad/s` in mrad/s.
const MAX_ANGULAR_BIAS_MRAD_S: i128 = 20_000;
/// `atan(2^-i)` in microradians for the 20-step integer CORDIC in `atan2_urad`.
const CORDIC_ATAN_URAD: [i64; 20] = [
    785_398, 463_648, 244_979, 124_355, 62_419, 31_240, 15_624, 7_812, 3_906, 1_953, 977, 488, 244,
    122, 61, 31, 15, 8, 4, 2,
];
/// `π` in microradians, rounded to the nearest integer.
const PI_URAD: i128 = 3_141_593;

/// A hinge motor in the integer authority layer.
///
/// The motor drives body `b`'s angular velocity relative to body `a` about
/// `a`'s hinge axis. `target_velocity_mrad_s` and `max_torque_mnm` are
/// per-tick settings; the impulse cap per tick is
/// `max_torque_mnm · dt_ns / 1_000_000` (`1 mN·m · ns = 1e-6 kg·mm²/s`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WorldJointMotor {
    /// Target relative angular velocity about the hinge axis, mrad/s.
    pub target_velocity_mrad_s: i64,
    /// Largest torque the motor may apply, milli-newton-metres (`>= 0`).
    pub max_torque_mnm: i64,
}

impl WorldJointMotor {
    /// Whether the motor parameters are inside their documented domain.
    pub fn is_valid(&self) -> bool {
        self.max_torque_mnm >= 0
    }
}

/// Optional per-joint behavior for the integer authority layer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WorldJointSettings {
    /// Hinge angle limits `[min, max]` in microradians, `min <= max`, measured
    /// about body `a`'s hinge axis. Only used by [`JointKind::Hinge`]; `None`
    /// leaves rotation free.
    pub limits_urad: Option<[i64; 2]>,
    /// Hinge motor. Only used by [`JointKind::Hinge`].
    pub motor: Option<WorldJointMotor>,
    /// Break threshold in `kg·mm/s` (one N·s is `1000`). The joint is removed
    /// in a tick whose constraint load exceeds this value; `None` never
    /// breaks, and `Some(0)` breaks on any nonzero load. Must be `>= 0`.
    /// Angular impulses count against the same threshold with a one-metre
    /// lever arm: an internal torque impulse `J` contributes `J / 1000`.
    pub break_impulse: Option<i64>,
    /// Whether the two connected bodies still generate contacts with each
    /// other. Default `false`, matching `trit-physics`: joint halves that
    /// overlap at a pivot do not push each other apart.
    pub collide_connected: bool,
}

impl WorldJointSettings {
    /// Whether every setting is inside its documented domain.
    pub fn is_valid(&self) -> bool {
        let limits_ok = match self.limits_urad {
            Some([min, max]) => min <= max,
            None => true,
        };
        let motor_ok = match self.motor {
            Some(motor) => motor.is_valid(),
            None => true,
        };
        let break_ok = match self.break_impulse {
            Some(limit) => limit >= 0,
            None => true,
        };
        limits_ok && motor_ok && break_ok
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

    /// Replaces an existing joint's limits, motor, break threshold and
    /// collision filter. `false` for a missing id or invalid settings.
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

    /// Relative hinge angle of body `b` with respect to body `a` about `a`'s
    /// hinge axis, in microradians in `[-π, π]`. `None` for a missing or
    /// non-hinge joint, a missing body, or a degenerate axis.
    pub fn hinge_angle_urad(&self, id: u64) -> Option<i64> {
        let joint = self.joint(id)?;
        let [a, b] = self.joint_bodies(joint.zone, joint.a, joint.b)?;
        hinge_angle_of_bodies(&a, &b, &joint.kind)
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

    /// Adds `delta` to a body's angular velocity (saturating at the spin cap).
    fn add_body_spin(&mut self, zone_id: u64, id: u64, delta: [i128; 3]) {
        if delta == [0; 3] {
            return;
        }
        let Some(body) = self
            .zones
            .iter_mut()
            .find(|zone| zone.id == zone_id)
            .and_then(|zone| zone.bodies.iter_mut().find(|body| body.id == id))
        else {
            return;
        };
        let spin = [0, 1, 2].map(|axis| body.angular_velocity_mrad_s[axis] as i128 + delta[axis]);
        body.angular_velocity_mrad_s = clamp_spin(spin);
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

    /// Solves every rotational hinge row for `joint`: axis alignment (velocity
    /// plus split orientation correction) always runs, followed by optional
    /// motor and limits. Returns `true` when the joint breaks; the caller
    /// removes it and skips later joints in the same tick.
    fn solve_hinge_constraints(
        &mut self,
        joint: &WorldJoint,
        dt_ns: u64,
        load_scaled: &mut i128,
        touched: &mut HashSet<u64>,
    ) -> bool {
        if dt_ns == 0 {
            return false;
        }
        let Some([a, b]) = self.joint_bodies(joint.zone, joint.a, joint.b) else {
            return false;
        };
        let Some(frame) = hinge_frame(&a, &b, &joint.kind) else {
            return false;
        };
        if self.solve_hinge_alignment_velocity(joint, &a, &b, &frame, dt_ns, load_scaled) {
            return true;
        }

        if joint.settings.motor.is_some() || joint.settings.limits_urad.is_some() {
            let Some([a, b]) = self.joint_bodies(joint.zone, joint.a, joint.b) else {
                return false;
            };
            let Some(frame) = hinge_frame(&a, &b, &joint.kind) else {
                return false;
            };
            let axis = frame.axis_a;
            let k = angular_axis_inv_scaled(&a, axis) + angular_axis_inv_scaled(&b, axis);
            if k > 0 {
                if let Some(motor) = joint.settings.motor {
                    let cap = i128::from(motor.max_torque_mnm) * i128::from(dt_ns) / 1_000_000;
                    if cap > 0 {
                        let w_rel = hinge_relative_spin(&a, &b, axis);
                        let desired = i128::from(motor.target_velocity_mrad_s) - w_rel;
                        let lambda = (desired * Q30 / k).clamp(-cap, cap);
                        if lambda != 0 {
                            let (applied, broken) = budget_angular_impulse(
                                joint.settings.break_impulse,
                                load_scaled,
                                lambda,
                            );
                            if applied != 0 {
                                self.apply_hinge_impulse(joint.zone, &a, &b, axis, applied);
                            }
                            if broken {
                                return true;
                            }
                        }
                    }
                }

                if let Some([min, max]) = joint.settings.limits_urad {
                    let angle = i128::from(frame.angle_urad);
                    let bias = |penetration: i128| -> i128 {
                        (penetration * NS_PER_S / (BAUMGARTE_DEN * i128::from(dt_ns) * 1_000))
                            .min(MAX_ANGULAR_BIAS_MRAD_S)
                    };
                    let lower_penetration = i128::from(min) - angle;
                    if lower_penetration > 0 {
                        let Some([a_now, b_now]) = self.joint_bodies(joint.zone, joint.a, joint.b)
                        else {
                            return false;
                        };
                        let w_rel = hinge_relative_spin(&a_now, &b_now, axis);
                        let lambda = ((bias(lower_penetration) - w_rel) * Q30 / k).max(0);
                        if lambda != 0 {
                            let (applied, broken) = budget_angular_impulse(
                                joint.settings.break_impulse,
                                load_scaled,
                                lambda,
                            );
                            if applied != 0 {
                                self.apply_hinge_impulse(joint.zone, &a, &b, axis, applied);
                            }
                            if broken {
                                return true;
                            }
                        }
                    }
                    let upper_penetration = angle - i128::from(max);
                    if upper_penetration > 0 {
                        let Some([a_now, b_now]) = self.joint_bodies(joint.zone, joint.a, joint.b)
                        else {
                            return false;
                        };
                        let w_rel = hinge_relative_spin(&a_now, &b_now, axis);
                        let lambda = (-(w_rel + bias(upper_penetration)) * Q30 / k).min(0);
                        if lambda != 0 {
                            let (applied, broken) = budget_angular_impulse(
                                joint.settings.break_impulse,
                                load_scaled,
                                lambda,
                            );
                            if applied != 0 {
                                self.apply_hinge_impulse(joint.zone, &a, &b, axis, applied);
                            }
                            if broken {
                                return true;
                            }
                        }
                    }
                }
            }
        }

        if self.correct_hinge_alignment_position(joint) {
            touched.insert(joint.zone);
        }
        false
    }

    /// One velocity row per tangent for "the two hinge axes stay parallel".
    ///
    /// `error = axis_a × axis_b ≈ θ` (B relative to A) and each row solves
    /// `Δω·t = -(row_speed + β·row)`, so a positive impulse increases both the
    /// tangent spin and the tilt row in the same direction. Impulses count
    /// against the joint's break budget like motor/limit torques.
    fn solve_hinge_alignment_velocity(
        &mut self,
        joint: &WorldJoint,
        a: &crate::Body,
        b: &crate::Body,
        frame: &HingeFrame,
        dt_ns: u64,
        load_scaled: &mut i128,
    ) -> bool {
        let error = frame.error_q30();
        for tangent in tangent_basis_q30(frame.axis_a) {
            if tangent == [0; 3] {
                continue;
            }
            let k = angular_axis_inv_scaled(a, tangent) + angular_axis_inv_scaled(b, tangent);
            if k <= 0 {
                continue;
            }
            let row_urad = (dot(error, tangent) / Q30) * 1_000_000 / Q30;
            let Some([a_now, b_now]) = self.joint_bodies(joint.zone, joint.a, joint.b) else {
                return false;
            };
            let relative = [0, 1, 2].map(|axis| {
                i128::from(b_now.angular_velocity_mrad_s[axis])
                    - i128::from(a_now.angular_velocity_mrad_s[axis])
            });
            let row_speed = dot(relative, tangent) / Q30;
            let bias = (row_urad * NS_PER_S / (BAUMGARTE_DEN * i128::from(dt_ns) * 1_000))
                .clamp(-MAX_ANGULAR_BIAS_MRAD_S, MAX_ANGULAR_BIAS_MRAD_S);
            let lambda = -(row_speed + bias) * Q30 / k;
            if lambda == 0 {
                continue;
            }
            let (applied, broken) =
                budget_angular_impulse(joint.settings.break_impulse, load_scaled, lambda);
            if applied != 0 {
                self.apply_hinge_impulse(joint.zone, a, b, tangent, applied);
            }
            if broken {
                return true;
            }
        }
        false
    }

    /// Split positional correction for hinge axes: rotates the two bodies by
    /// inverse-inertia weighted shares of `-θ` (the sign that reduces
    /// `axis_a × axis_b`). Unlike the velocity pass it does not change spin or
    /// spend break budget, matching the split-impulse position pass.
    fn correct_hinge_alignment_position(&mut self, joint: &WorldJoint) -> bool {
        let Some([a, b]) = self.joint_bodies(joint.zone, joint.a, joint.b) else {
            return false;
        };
        let Some(frame) = hinge_frame(&a, &b, &joint.kind) else {
            return false;
        };
        let error = frame.error_q30();
        let mut delta_a = [0i128; 3];
        let mut delta_b = [0i128; 3];
        for tangent in tangent_basis_q30(frame.axis_a) {
            if tangent == [0; 3] {
                continue;
            }
            let k_a = angular_axis_inv_scaled(&a, tangent);
            let k_b = angular_axis_inv_scaled(&b, tangent);
            let k = k_a + k_b;
            if k <= 0 {
                continue;
            }
            let row_urad = (dot(error, tangent) / Q30) * 1_000_000 / Q30;
            if row_urad == 0 {
                continue;
            }
            let share_b = row_urad * k_b / k;
            let share_a = row_urad * k_a / k;
            for axis in 0..3 {
                delta_b[axis] -= tangent[axis] * share_b / Q30;
                delta_a[axis] += tangent[axis] * share_a / Q30;
            }
        }
        let moved_a = self.rotate_body_orientation_urad(joint.zone, joint.a, delta_a);
        let moved_b = self.rotate_body_orientation_urad(joint.zone, joint.b, delta_b);
        moved_a || moved_b
    }

    fn rotate_body_orientation_urad(
        &mut self,
        zone_id: u64,
        body_id: u64,
        delta_urad: [i128; 3],
    ) -> bool {
        if delta_urad == [0; 3] {
            return false;
        }
        let Some(zone) = self.zones.iter_mut().find(|zone| zone.id == zone_id) else {
            return false;
        };
        let Some(body) = zone.bodies.iter_mut().find(|body| body.id == body_id) else {
            return false;
        };
        if body.mass == 0 {
            return false;
        }
        let next = rotate_orientation_urad(body.orientation_q30, delta_urad);
        if next == body.orientation_q30 {
            return false;
        }
        body.orientation_q30 = next;
        true
    }

    fn apply_hinge_impulse(
        &mut self,
        zone: u64,
        a: &crate::Body,
        b: &crate::Body,
        axis: [i128; 3],
        lambda: i128,
    ) {
        let delta_a = angular_axis_delta_mrad(a, axis, -lambda);
        let delta_b = angular_axis_delta_mrad(b, axis, lambda);
        self.add_body_spin(zone, a.id, delta_a);
        self.add_body_spin(zone, b.id, delta_b);
    }

    /// Projects every distance / hinge constraint once: positions first (mass
    /// weighted), then the relative velocity along the constraint axis. Hinge
    /// joints additionally align axes and apply orientation correction /
    /// actuators (`solve_hinge_constraints`).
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
                // A coincident hinge anchor still has orientation actuators.
                if matches!(joint.kind, JointKind::Hinge { .. }) {
                    let mut load_scaled = 0i128;
                    if self.solve_hinge_constraints(joint, dt_ns, &mut load_scaled, &mut touched) {
                        broken.push(joint.id);
                    }
                }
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
            let mut load_scaled = 0i128;
            if dt_ns > 0 {
                // Constraint load in kg·mm/s: the larger of the velocity
                // impulse and the position-error impulse, scaled by the
                // reduced mass (the movable mass when one side is immovable).
                // Keep it scaled by 1000 so an angular impulse (kg·mm²/s)
                // adds directly against the same threshold (one-metre lever).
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
                load_scaled = load * 1000;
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

            // Hinge rotation runs after the point-to-point anchor row: axes
            // stay parallel, then the motor drives the relative spin, and the
            // limits win last at the stops.
            if matches!(joint.kind, JointKind::Hinge { .. })
                && self.solve_hinge_constraints(joint, dt_ns, &mut load_scaled, &mut touched)
            {
                broken.push(joint.id);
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

fn cross(a: [i128; 3], b: [i128; 3]) -> [i128; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn normalize_q30(v: [i128; 3]) -> Option<[i128; 3]> {
    let norm_sq = dot(v, v);
    if norm_sq <= 0 {
        return None;
    }
    let norm = isqrt(norm_sq);
    if norm == 0 {
        return None;
    }
    Some([v[0] * Q30 / norm, v[1] * Q30 / norm, v[2] * Q30 / norm])
}

fn normalize_axis_micro(axis: [i64; 3]) -> Option<[i128; 3]> {
    normalize_q30([
        i128::from(axis[0]),
        i128::from(axis[1]),
        i128::from(axis[2]),
    ])
}

/// The deterministic tangent basis `trit-physics` derives from a hinge axis.
fn tangent_basis_q30(axis: [i128; 3]) -> [[i128; 3]; 2] {
    let helper = if axis[0].abs() * 1000 > 577 * Q30 {
        [0, Q30, 0]
    } else {
        [Q30, 0, 0]
    };
    let t1 = normalize_q30(cross(axis, helper)).unwrap_or([Q30, 0, 0]);
    let t2 = normalize_q30(cross(axis, t1)).unwrap_or([0, 0, Q30]);
    [t1, t2]
}

/// Relative hinge angle, both world-space hinge axes and the common axis.
/// `None` for non-hinge joints or degenerate axes.
fn hinge_frame(a: &crate::Body, b: &crate::Body, kind: &JointKind) -> Option<HingeFrame> {
    let JointKind::Hinge {
        axis_a_micro,
        axis_b_micro,
        ..
    } = *kind
    else {
        return None;
    };
    let local_axis_a = normalize_axis_micro(axis_a_micro)?;
    let local_axis_b = normalize_axis_micro(axis_b_micro)?;
    let axis_a = normalize_q30(quat_rotate(a.orientation_q30, local_axis_a))?;
    let axis_b = normalize_q30(quat_rotate(b.orientation_q30, local_axis_b))?;
    let local_ref_a = tangent_basis_q30(local_axis_a)[0];
    let local_ref_b = tangent_basis_q30(local_axis_b)[0];
    let ref_a = normalize_q30(quat_rotate(a.orientation_q30, local_ref_a))?;
    let ref_b = normalize_q30(quat_rotate(b.orientation_q30, local_ref_b))?;
    let sin = dot(cross(ref_a, ref_b), axis_a) / (Q30 * Q30);
    let cos = dot(ref_a, ref_b) / Q30;
    Some(HingeFrame {
        angle_urad: atan2_urad(sin, cos),
        axis_a,
        axis_b,
    })
}

fn hinge_angle_of_bodies(a: &crate::Body, b: &crate::Body, kind: &JointKind) -> Option<i64> {
    hinge_frame(a, b, kind).map(|frame| frame.angle_urad)
}

fn hinge_relative_spin(a: &crate::Body, b: &crate::Body, axis: [i128; 3]) -> i128 {
    let relative = [0, 1, 2].map(|index| {
        i128::from(b.angular_velocity_mrad_s[index]) - i128::from(a.angular_velocity_mrad_s[index])
    });
    dot(relative, axis) / Q30
}

/// Integer `atan2(y, x)` in microradians in `[-π, π]` by 20-step CORDIC.
fn atan2_urad(y: i128, x: i128) -> i64 {
    if x == 0 {
        return match y.cmp(&0) {
            std::cmp::Ordering::Greater => (PI_URAD / 2) as i64,
            std::cmp::Ordering::Less => -(PI_URAD / 2) as i64,
            std::cmp::Ordering::Equal => 0,
        };
    }
    if y == 0 {
        return if x > 0 { 0 } else { PI_URAD as i64 };
    }
    let (mut vx, mut vy, mut angle) = if x > 0 {
        (x, y, 0i128)
    } else if y > 0 {
        (y, -x, PI_URAD / 2)
    } else {
        (-y, x, -PI_URAD / 2)
    };
    for (index, atan) in CORDIC_ATAN_URAD.iter().enumerate() {
        let dx = vx >> index;
        let dy = vy >> index;
        if vy > 0 {
            vx += dy;
            vy -= dx;
            angle += i128::from(*atan);
        } else {
            vx -= dy;
            vy += dx;
            angle -= i128::from(*atan);
        }
    }
    angle.clamp(-PI_URAD, PI_URAD) as i64
}

/// Budgets one angular impulse (`kg·mm²/s`) against the joint's break load.
/// Returns the applied impulse and whether the combined load crossed the
/// threshold (in which case only the remaining budget is applied).
fn budget_angular_impulse(
    limit: Option<i64>,
    load_scaled: &mut i128,
    impulse: i128,
) -> (i128, bool) {
    let demand = impulse.abs();
    if demand == 0 {
        return (0, false);
    }
    let Some(limit) = limit else {
        *load_scaled += demand;
        return (impulse, false);
    };
    let budget = i128::from(limit) * 1000;
    let remaining = (budget - *load_scaled).max(0);
    if demand > remaining {
        *load_scaled = budget;
        (impulse * remaining / demand, true)
    } else {
        *load_scaled += demand;
        (impulse, false)
    }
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
