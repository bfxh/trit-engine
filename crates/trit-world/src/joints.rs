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
//! Anchors are stored as offsets from the body centre in **body-local axes**
//! (millimetres) and rotated by the body's Q30 orientation into world space.
//! A moving or rotating body therefore carries its anchor and lever arm with
//! it, matching `trit-physics`'s local joint anchors. Point impulses and
//! position corrections include the lever-arm torque about the centre of mass.
//! A body with `mass == 0` is immovable and takes no correction; a joint
//! between two immovable bodies is inert.
//!
//! Joints are solved in ascending id order with Gauss-Seidel semantics: a later
//! joint reads the state the earlier one produced. Everything is integer
//! (`i128` intermediates, truncating division), so a recording replays bit for
//! bit.

use std::collections::HashSet;

use super::{
    angular_axis_delta_mrad, angular_axis_inv_scaled, angular_axis_inv_scaled_at_point,
    angular_delta_mrad_scaled, angular_torque_delta_urad_scaled, clamp_spin, quat_rotate,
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
    /// small misalignments. Exactly anti-parallel axes have a zero cross
    /// product; those fall back to a deterministic half turn about the first
    /// tangent of `axis_a`, so the split pass can bring the axes back parallel.
    fn error_q30(&self) -> [i128; 3] {
        alignment_error_q30(self.axis_a, self.axis_b)
    }
}

/// Warm-start impulses carried from one tick to the next for one hinge:
/// accumulated point-anchor impulses along the three world axes, accumulated
/// alignment torques along the previous tick's two tangent rows, the hinge
/// axis the alignment cache was computed for (so a large axis rotation
/// discards the stale torque cache), and the actuator rows' accumulated motor
/// and lower/upper limit impulses.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct JointWarmState {
    anchor: [i128; 3],
    align: [i128; 2],
    align_axis: [i128; 3],
    /// Motor angular impulse about the pin (`kg·mm²/s`, signed).
    motor: i128,
    /// Lower-limit angular impulse (`>= 0`).
    lower_limit: i128,
    /// Upper-limit angular impulse (`<= 0`).
    upper_limit: i128,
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
/// Sequential-impulse velocity iterations run for each hinge per tick.
///
/// A hinge couples its point-anchor rows (whose lever arms turn point
/// velocity into spin) with the two axis-alignment rows and the optional
/// motor/limit rows. One pass cannot propagate a torque through that coupling
/// (a motor would spin the box around its centre instead of swinging it
/// about the pin), so the rows are relaxed in place like `trit-physics`'s
/// sequential-impulse loop.
const HINGE_VELOCITY_ITERATIONS: usize = 8;
/// Alignment warm-start cache is reused only while the hinge axis stays
/// within about 1/1000 of its previous direction.
const WARM_AXIS_TOLERANCE: i128 = 1_000;
/// Extra fixed-point units carried by point-impulse scalars (`λ × 1000`).
///
/// A point anchor away from the centre of mass has a tiny effective mass: a
/// full `kg·mm/s` unit of linear impulse would change the anchor velocity by
/// tens of `mm/s`, and a `kg·mm` position impulse would vanish to zero on
/// truncation. Scaling the scalar keeps the coupled linear/rotational shares
/// meaningful before they are rounded into integer velocities or microns.
const IMPULSE_SCALE: i128 = 1_000;
/// `atan(2^-i)` in microradians for the 20-step integer CORDIC in `atan2_urad`.
const CORDIC_ATAN_URAD: [i64; 20] = [
    785_398, 463_648, 244_979, 124_355, 62_419, 31_240, 15_624, 7_812, 3_906, 1_953, 977, 488, 244,
    122, 61, 31, 15, 8, 4, 2,
];
/// `π` in microradians, rounded to the nearest integer.
const PI_URAD: i128 = 3_141_593;
const TWO_PI_URAD: i128 = 6_283_186;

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
        /// Anchor on body `a`, offset from its centre in body `a`'s local axes (mm).
        anchor_a_mm: [i64; 3],
        /// Anchor on body `b`, offset from its centre in body `b`'s local axes (mm).
        anchor_b_mm: [i64; 3],
        /// Rod length in millimetres, `>= 0`.
        rest_mm: i64,
    },
    /// Point-to-point hinge: the two anchor points coincide and the two hinge
    /// axes stay parallel while relative spin about the axis remains free.
    Hinge {
        /// Anchor on body `a`, offset from its centre in body `a`'s local axes (mm).
        anchor_a_mm: [i64; 3],
        /// Anchor on body `b`, offset from its centre in body `b`'s local axes (mm).
        anchor_b_mm: [i64; 3],
        /// Hinge axis in body `a`'s frame, unit-ish micro-units.
        axis_a_micro: [i64; 3],
        /// Hinge axis in body `b`'s frame, unit-ish micro-units.
        axis_b_micro: [i64; 3],
    },
    /// Damped line spring between the two anchor points.
    Spring {
        /// Anchor on body `a`, offset from its centre in body `a`'s local axes (mm).
        anchor_a_mm: [i64; 3],
        /// Anchor on body `b`, offset from its centre in body `b`'s local axes (mm).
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

    /// Both local anchor offsets of this joint, in each body's own axes.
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
    /// Cumulative relative hinge angle in microradians (unwrapped about the
    /// hinge axis, so it may exceed `[-π, π]`). Always `0` on non-hinge
    /// joints. Used by hinge limits so stops can sit beyond one turn.
    pub angle_urad: i64,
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
        let body_a = *source.body(a)?;
        let body_b = *source.body(b)?;
        let initial_angle = if matches!(kind, JointKind::Hinge { .. }) {
            hinge_angle_of_bodies(&body_a, &body_b, &kind).unwrap_or(0)
        } else {
            0
        };
        let id = self.next_joint;
        self.next_joint = self.next_joint.saturating_add(1);
        self.joints.push(WorldJoint {
            id,
            zone,
            a,
            b,
            kind,
            settings,
            angle_urad: initial_angle,
        });
        self.wake_body_island(zone, a);
        self.wake_body_island(zone, b);
        Some(id)
    }

    /// Replaces an existing joint's limits, motor, break threshold and
    /// collision filter. `false` for a missing id or invalid settings.
    pub fn set_joint_settings(&mut self, id: u64, settings: WorldJointSettings) -> bool {
        if !settings.is_valid() {
            return false;
        }
        let target = self
            .joints
            .iter_mut()
            .find(|joint| joint.id == id)
            .map(|joint| {
                joint.settings = settings;
                (joint.zone, joint.a, joint.b)
            });
        match target {
            Some((zone, a, b)) => {
                self.joint_warm.remove(&id);
                self.wake_body_island(zone, a);
                self.wake_body_island(zone, b);
                true
            }
            None => false,
        }
    }

    /// Replaces an existing joint's parameters. `false` for a missing id or an
    /// out-of-domain `kind`. A hinge's cumulative angle is reset to the
    /// current wrapped pose of the new hinge frame; non-hinge joints reset the
    /// stored angle to `0`.
    pub fn set_joint(&mut self, id: u64, kind: JointKind) -> bool {
        if !kind.is_valid() {
            return false;
        }
        let Some((zone, a, b)) = self
            .joints
            .iter()
            .find(|joint| joint.id == id)
            .map(|joint| (joint.zone, joint.a, joint.b))
        else {
            return false;
        };
        let angle = if matches!(kind, JointKind::Hinge { .. }) {
            self.joint_bodies(zone, a, b)
                .and_then(|[body_a, body_b]| hinge_angle_of_bodies(&body_a, &body_b, &kind))
                .unwrap_or(0)
        } else {
            0
        };
        match self.joints.iter_mut().find(|joint| joint.id == id) {
            Some(joint) => {
                joint.kind = kind;
                joint.angle_urad = angle;
                self.joint_warm.remove(&id);
                self.wake_body_island(zone, a);
                self.wake_body_island(zone, b);
                true
            }
            None => false,
        }
    }

    /// Sets a hinge's cumulative relative angle in microradians and clears its
    /// warm cache. Returns `false` for a missing or non-hinge joint. The next
    /// tick unwraps the measured body pose relative to this value, so setting
    /// it to `wrapped + k·2π` selects turn `k`.
    pub fn set_joint_angle(&mut self, id: u64, angle_urad: i64) -> bool {
        let target = self
            .joints
            .iter_mut()
            .find(|joint| joint.id == id)
            .filter(|joint| matches!(joint.kind, JointKind::Hinge { .. }))
            .map(|joint| {
                joint.angle_urad = angle_urad;
                (joint.zone, joint.a, joint.b)
            });
        match target {
            Some((zone, a, b)) => {
                self.joint_warm.remove(&id);
                self.wake_body_island(zone, a);
                self.wake_body_island(zone, b);
                true
            }
            None => false,
        }
    }

    /// Removes a joint by id. Remaining ids keep their order and meaning.
    pub fn remove_joint(&mut self, id: u64) -> bool {
        let before = self.joints.len();
        self.joints.retain(|joint| joint.id != id);
        self.joint_warm.remove(&id);
        self.joints.len() != before
    }

    /// Removes every joint; the next [`World::add_joint`] id keeps increasing.
    pub fn clear_joints(&mut self) {
        self.joints.clear();
        self.joint_warm.clear();
    }

    /// All joints in ascending id order.
    pub fn joints(&self) -> &[WorldJoint] {
        &self.joints
    }

    /// Joint lookup by id.
    pub fn joint(&self, id: u64) -> Option<&WorldJoint> {
        self.joints.iter().find(|joint| joint.id == id)
    }

    /// Cumulative relative hinge angle of body `b` with respect to body `a`
    /// about `a`'s hinge axis, in microradians. The wrapped `[-π, π]` pose is
    /// unwrapped to the branch closest to the stored cumulative angle, so a
    /// hinge that has turned past a full revolution reports angles outside
    /// `[-π, π]`. `None` for a missing or non-hinge joint, a missing body, or a
    /// degenerate axis.
    pub fn hinge_angle_urad(&self, id: u64) -> Option<i64> {
        let joint = self.joint(id)?;
        if !matches!(joint.kind, JointKind::Hinge { .. }) {
            return None;
        }
        let [a, b] = self.joint_bodies(joint.zone, joint.a, joint.b)?;
        let wrapped = hinge_angle_of_bodies(&a, &b, &joint.kind)?;
        Some(unwrap_angle_urad(wrapped, joint.angle_urad))
    }

    /// Re-anchors a hinge's stored cumulative angle to the current wrapped
    /// body pose (nearest turn). Called at the start and end of every hinge
    /// solve so teleports/rotations between ticks and the split position pass
    /// keep the cumulative angle in sync without ever jumping a full turn.
    fn refresh_hinge_angle(&mut self, id: u64) -> Option<i64> {
        let (zone, a, b, kind, reference) = self
            .joints
            .iter()
            .find(|joint| joint.id == id)
            .filter(|joint| matches!(joint.kind, JointKind::Hinge { .. }))
            .map(|joint| (joint.zone, joint.a, joint.b, joint.kind, joint.angle_urad))?;
        let [body_a, body_b] = self.joint_bodies(zone, a, b)?;
        let wrapped = hinge_angle_of_bodies(&body_a, &body_b, &kind)?;
        let updated = unwrap_angle_urad(wrapped, reference);
        if let Some(joint) = self.joints.iter_mut().find(|joint| joint.id == id) {
            joint.angle_urad = updated;
        }
        Some(updated)
    }

    /// Number of joints in the world.
    pub fn joint_count(&self) -> usize {
        self.joints.len()
    }

    /// Drop every joint that names `body` in `zone`.
    pub(super) fn remove_joints_touching(&mut self, zone: u64, body: u64) {
        let removed: Vec<u64> = self
            .joints
            .iter()
            .filter(|joint| joint.zone == zone && (joint.a == body || joint.b == body))
            .map(|joint| joint.id)
            .collect();
        for id in removed {
            self.joint_warm.remove(&id);
        }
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
            if self.joint_endpoint_inactive(joint.zone, joint.a)
                && self.joint_endpoint_inactive(joint.zone, joint.b)
            {
                continue;
            }
            let Some([a, b]) = self.joint_bodies(joint.zone, joint.a, joint.b) else {
                continue;
            };
            let (pa, ra) = world_anchor(&a, anchor_a_mm);
            let (pb, rb) = world_anchor(&b, anchor_b_mm);
            let gap = [pb[0] - pa[0], pb[1] - pa[1], pb[2] - pa[2]];
            let len = isqrt(dot(gap, gap));
            if len == 0 {
                continue;
            }
            let dir_q30 = [0, 1, 2].map(|axis| gap[axis] * Q30 / len);
            let extension = len - i128::from(rest_mm);
            let va = point_velocity(&a, ra);
            let vb = point_velocity(&b, rb);
            let rel_v = [va[0] - vb[0], va[1] - vb[1], va[2] - vb[2]];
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
            // The helper takes the impulse on `b` and applies the opposite on
            // `a`; both act at the local anchors, so off-centre anchors also
            // produce torque about the body's centre of mass.
            let impulse_on_b = [
                -dir_q30[0] * impulse / Q30,
                -dir_q30[1] * impulse / Q30,
                -dir_q30[2] * impulse / Q30,
            ];
            self.apply_point_impulse_vector(joint.zone, &a, &b, ra, rb, impulse_on_b);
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

    /// Solves the whole hinge for `joint`: point-anchor rows (three world axes
    /// with lever arms and warm start), two axis-alignment rows, optional
    /// motor and limits, then split anchor/orientation position projection.
    /// Returns `true` when the joint breaks; the caller removes it and skips
    /// later joints in the same tick.
    fn solve_hinge_constraints(
        &mut self,
        joint: &WorldJoint,
        dt_ns: u64,
        load_scaled: &mut i128,
        touched: &mut HashSet<u64>,
    ) -> bool {
        let Some([a0, b0]) = self.joint_bodies(joint.zone, joint.a, joint.b) else {
            return false;
        };
        let Some(frame0) = hinge_frame(&a0, &b0, &joint.kind) else {
            return false;
        };
        // Re-anchor the stored cumulative angle to the pose entering this
        // tick, then unwrap every limit read to that branch. A stop beyond
        // `[-π, π]` (or a hinge that has turned past a full turn) is compared
        // against the cumulative angle, not the wrapped one.
        let current_angle = self
            .refresh_hinge_angle(joint.id)
            .unwrap_or(joint.angle_urad);
        let (anchor_a, anchor_b) = joint.kind.anchors_mm();

        if dt_ns > 0 {
            let (pa, ra) = world_anchor(&a0, anchor_a);
            let (pb, rb) = world_anchor(&b0, anchor_b);
            let gap = [pb[0] - pa[0], pb[1] - pa[1], pb[2] - pa[2]];
            let len = isqrt(dot(gap, gap));
            let va = point_velocity(&a0, ra);
            let vb = point_velocity(&b0, rb);
            let sep = [vb[0] - va[0], vb[1] - va[1], vb[2] - va[2]];
            let (demand_speed, k_dir) = if len > 0 {
                let dir = [0, 1, 2].map(|axis| gap[axis] * Q30 / len);
                let k = point_axis_inv_scaled(&a0, ra, dir) + point_axis_inv_scaled(&b0, rb, dir);
                let vn = dot(sep, dir) / Q30;
                (vn.abs().max(len * NS_PER_S / i128::from(dt_ns)), k)
            } else {
                let axis = (0..3).max_by_key(|&index| sep[index].abs()).unwrap_or(0);
                let unit = unit_axis_q30(axis);
                let k = point_axis_inv_scaled(&a0, ra, unit) + point_axis_inv_scaled(&b0, rb, unit);
                (sep[axis].abs(), k)
            };
            if k_dir > 0 {
                let load = demand_speed * Q30 / k_dir;
                if exceeds_break(&joint.settings, load) {
                    return true;
                }
                *load_scaled = load * 1000;
            }
        }

        let warm = self.joint_warm.get(&joint.id).copied().unwrap_or_default();
        let mut anchor_total = [0i128; 3];
        let mut align_total = [0i128; 2];
        let tangents = tangent_basis_q30(frame0.axis_a);
        let axis_ok = warm.align_axis != [0; 3]
            && dot(warm.align_axis, frame0.axis_a) > Q30 * Q30 - Q30 * Q30 / WARM_AXIS_TOLERANCE;
        let axis = frame0.axis_a;
        // Actuators turn the door about its pin, so their effective inertia
        // includes the parallel-axis term `m·L²`.
        let (_, axis_arm_a) = world_anchor(&a0, anchor_a);
        let (_, axis_arm_b) = world_anchor(&b0, anchor_b);
        let k_axis = angular_axis_inv_scaled_at_point(&a0, axis_arm_a, axis)
            + angular_axis_inv_scaled_at_point(&b0, axis_arm_b, axis);
        let angle = i128::from(unwrap_angle_urad(frame0.angle_urad, current_angle));
        // Limits are velocity-only rows: the split position projection above
        // (and in the next tick) removes the penetration without injecting a
        // Baumgarte velocity that would add energy to a resting stop.
        let motor_cap = joint.settings.motor.map_or(0, |motor| {
            i128::from(motor.max_torque_mnm) * i128::from(dt_ns) / 1_000_000
        });
        let mut motor_total = 0i128;
        let mut lower_total = 0i128;
        let mut upper_total = 0i128;
        if dt_ns > 0 {
            if warm.anchor != [0; 3] {
                let (_, ra) = world_anchor(&a0, anchor_a);
                let (_, rb) = world_anchor(&b0, anchor_b);
                anchor_total = warm.anchor;
                self.apply_point_impulse_vector_scaled(
                    joint.zone,
                    &a0,
                    &b0,
                    ra,
                    rb,
                    warm.anchor,
                    IMPULSE_SCALE,
                );
            }
            if axis_ok {
                align_total = warm.align;
                for (index, tangent) in tangents.iter().enumerate() {
                    if align_total[index] != 0 {
                        self.apply_hinge_impulse(
                            joint.zone,
                            &a0,
                            &b0,
                            *tangent,
                            align_total[index],
                        );
                    }
                }
            }
            // Actuator warm start: replay the previous tick's motor and limit
            // impulses when the hinge axis is still the one they were solved
            // for. Cached limit impulses are kept only while that stop is
            // still penetrated; the motor is clamped to today's torque cap.
            if k_axis > 0 && axis_ok {
                if joint.settings.motor.is_some() && motor_cap > 0 {
                    let replay = warm.motor.clamp(-motor_cap, motor_cap);
                    if replay != 0 {
                        motor_total = replay;
                        self.apply_hinge_impulse_at_anchor(
                            joint.zone, &a0, &b0, axis_arm_a, axis_arm_b, axis, replay,
                        );
                    }
                }
                if let Some([min, max]) = joint.settings.limits_urad {
                    if i128::from(min) - angle > 0 && warm.lower_limit > 0 {
                        lower_total = warm.lower_limit;
                        self.apply_hinge_impulse_at_anchor(
                            joint.zone,
                            &a0,
                            &b0,
                            axis_arm_a,
                            axis_arm_b,
                            axis,
                            lower_total,
                        );
                    }
                    if angle - i128::from(max) > 0 && warm.upper_limit < 0 {
                        upper_total = warm.upper_limit;
                        self.apply_hinge_impulse_at_anchor(
                            joint.zone,
                            &a0,
                            &b0,
                            axis_arm_a,
                            axis_arm_b,
                            axis,
                            upper_total,
                        );
                    }
                }
            }
        }

        if dt_ns > 0 {
            let error = frame0.error_q30();
            let mut align_k = [0i128; 2];
            let mut align_bias = [0i128; 2];
            for index in 0..2 {
                let tangent = tangents[index];
                if tangent == [0; 3] {
                    continue;
                }
                align_k[index] =
                    angular_axis_inv_scaled(&a0, tangent) + angular_axis_inv_scaled(&b0, tangent);
                let row_urad = (dot(error, tangent) / Q30) * 1_000_000 / Q30;
                align_bias[index] = (row_urad * NS_PER_S
                    / (BAUMGARTE_DEN * i128::from(dt_ns) * 1_000))
                    .clamp(-MAX_ANGULAR_BIAS_MRAD_S, MAX_ANGULAR_BIAS_MRAD_S);
            }

            for _ in 0..HINGE_VELOCITY_ITERATIONS {
                for index in 0..2 {
                    if align_k[index] <= 0 {
                        continue;
                    }
                    let Some([a_now, b_now]) = self.joint_bodies(joint.zone, joint.a, joint.b)
                    else {
                        return false;
                    };
                    let relative = [0, 1, 2].map(|component| {
                        i128::from(b_now.angular_velocity_mrad_s[component])
                            - i128::from(a_now.angular_velocity_mrad_s[component])
                    });
                    let row_speed = dot(relative, tangents[index]) / Q30;
                    let delta = -(row_speed + align_bias[index]) * Q30 / align_k[index];
                    if delta == 0 {
                        continue;
                    }
                    let (applied, broken) =
                        budget_angular_impulse(joint.settings.break_impulse, load_scaled, delta);
                    if applied != 0 {
                        align_total[index] += applied;
                        self.apply_hinge_impulse(
                            joint.zone,
                            &a_now,
                            &b_now,
                            tangents[index],
                            applied,
                        );
                    }
                    if broken {
                        return true;
                    }
                }

                if k_axis > 0
                    && (joint.settings.motor.is_some() || joint.settings.limits_urad.is_some())
                {
                    if let Some(motor) = joint.settings.motor {
                        if motor_cap > 0 {
                            let Some([a_now, b_now]) =
                                self.joint_bodies(joint.zone, joint.a, joint.b)
                            else {
                                return false;
                            };
                            let w_rel = hinge_relative_spin(&a_now, &b_now, axis);
                            let desired = i128::from(motor.target_velocity_mrad_s) - w_rel;
                            let raw = desired * Q30 / k_axis;
                            let new_total = (motor_total + raw).clamp(-motor_cap, motor_cap);
                            let delta = new_total - motor_total;
                            if delta != 0 {
                                let (applied, broken) = budget_angular_impulse(
                                    joint.settings.break_impulse,
                                    load_scaled,
                                    delta,
                                );
                                if applied != 0 {
                                    motor_total += applied;
                                    self.apply_hinge_impulse_at_anchor(
                                        joint.zone, &a_now, &b_now, axis_arm_a, axis_arm_b, axis,
                                        applied,
                                    );
                                }
                                if broken {
                                    return true;
                                }
                            }
                        }
                    }

                    if let Some([min, max]) = joint.settings.limits_urad {
                        let lower_penetration = i128::from(min) - angle;
                        if lower_penetration > 0 {
                            let Some([a_now, b_now]) =
                                self.joint_bodies(joint.zone, joint.a, joint.b)
                            else {
                                return false;
                            };
                            let w_rel = hinge_relative_spin(&a_now, &b_now, axis);
                            let raw = ((-w_rel) * Q30 / k_axis).max(0);
                            let new_total = (lower_total + raw).max(0);
                            let delta = new_total - lower_total;
                            if delta != 0 {
                                let (applied, broken) = budget_angular_impulse(
                                    joint.settings.break_impulse,
                                    load_scaled,
                                    delta,
                                );
                                if applied != 0 {
                                    lower_total += applied;
                                    self.apply_hinge_impulse_at_anchor(
                                        joint.zone, &a_now, &b_now, axis_arm_a, axis_arm_b, axis,
                                        applied,
                                    );
                                }
                                if broken {
                                    return true;
                                }
                            }
                        }
                        let upper_penetration = angle - i128::from(max);
                        if upper_penetration > 0 {
                            let Some([a_now, b_now]) =
                                self.joint_bodies(joint.zone, joint.a, joint.b)
                            else {
                                return false;
                            };
                            let w_rel = hinge_relative_spin(&a_now, &b_now, axis);
                            let raw = (-w_rel * Q30 / k_axis).min(0);
                            let new_total = (upper_total + raw).min(0);
                            let delta = new_total - upper_total;
                            if delta != 0 {
                                let (applied, broken) = budget_angular_impulse(
                                    joint.settings.break_impulse,
                                    load_scaled,
                                    delta,
                                );
                                if applied != 0 {
                                    upper_total += applied;
                                    self.apply_hinge_impulse_at_anchor(
                                        joint.zone, &a_now, &b_now, axis_arm_a, axis_arm_b, axis,
                                        applied,
                                    );
                                }
                                if broken {
                                    return true;
                                }
                            }
                        }
                    }
                }

                // Point-anchor rows run last so the actuator's final torque
                // change is always followed by the pin reaction: a motor can
                // spin the door about its pin instead of leaving the anchor
                // sliding.
                for axis_index in 0..3 {
                    let Some([a_now, b_now]) = self.joint_bodies(joint.zone, joint.a, joint.b)
                    else {
                        return false;
                    };
                    let (_, ra) = world_anchor(&a_now, anchor_a);
                    let (_, rb) = world_anchor(&b_now, anchor_b);
                    let unit = unit_axis_q30(axis_index);
                    let k = point_axis_inv_scaled(&a_now, ra, unit)
                        + point_axis_inv_scaled(&b_now, rb, unit);
                    if k <= 0 {
                        continue;
                    }
                    let va = point_velocity(&a_now, ra);
                    let vb = point_velocity(&b_now, rb);
                    let row_speed = vb[axis_index] - va[axis_index];
                    if row_speed == 0 {
                        continue;
                    }
                    let delta = -row_speed * Q30 * IMPULSE_SCALE / k;
                    if delta == 0 {
                        continue;
                    }
                    // The anchor demand was budgeted before the loop so a
                    // breaking hinge applies no partial anchor constraint.
                    anchor_total[axis_index] += delta;
                    self.apply_point_impulse(joint.zone, &a_now, &b_now, ra, rb, unit, delta);
                }
            }

            self.joint_warm.insert(
                joint.id,
                JointWarmState {
                    anchor: anchor_total,
                    align: align_total,
                    align_axis: frame0.axis_a,
                    motor: motor_total,
                    lower_limit: lower_total,
                    upper_limit: upper_total,
                },
            );
        }

        let mut moved = false;
        // Anchor rows are projected one world axis at a time and rotate the
        // bodies through their lever arms, so correcting X perturbs Z. Sweep
        // anchor, alignment and limit rows a few times until the coupled rows
        // stop moving.
        for _ in 0..4 {
            let mut sweep = self.correct_hinge_anchor_position(joint, anchor_a, anchor_b);
            if self.correct_hinge_alignment_position(joint) {
                sweep = true;
            }
            if self.correct_hinge_limits_position(joint, current_angle) {
                sweep = true;
            }
            if !sweep {
                break;
            }
            moved = true;
        }
        if moved {
            touched.insert(joint.zone);
        }
        // Store the post-projection cumulative angle so limits and the public
        // `hinge_angle_urad` report the branch the split pass left the hinge
        // on, not the pre-correction wrapped pose.
        self.refresh_hinge_angle(joint.id);
        false
    }

    /// Split positional projection of a hinge's two local anchors: zeroes the
    /// world-axis components of `pb - pa` in turn, translating centres and
    /// rotating bodies through the lever arms. Returns true if anything moved.
    fn correct_hinge_anchor_position(
        &mut self,
        joint: &WorldJoint,
        anchor_a: [i64; 3],
        anchor_b: [i64; 3],
    ) -> bool {
        let mut moved = false;
        for axis in 0..3 {
            let Some([a, b]) = self.joint_bodies(joint.zone, joint.a, joint.b) else {
                return moved;
            };
            let (pa, ra) = world_anchor(&a, anchor_a);
            let (pb, rb) = world_anchor(&b, anchor_b);
            let gap = [pb[0] - pa[0], pb[1] - pa[1], pb[2] - pa[2]];
            let row = gap[axis];
            if row == 0 {
                continue;
            }
            let unit = unit_axis_q30(axis);
            let k = point_axis_inv_scaled(&a, ra, unit) + point_axis_inv_scaled(&b, rb, unit);
            if k <= 0 {
                continue;
            }
            let lambda = -row * Q30 * IMPULSE_SCALE / k;
            if lambda == 0 {
                continue;
            }
            if self.apply_point_position_impulse(joint.zone, &a, &b, ra, rb, unit, lambda) {
                moved = true;
            }
        }
        moved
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

    /// Split positional projection of a hinge's angular limits: rotates the
    /// two bodies about the hinge axis by inverse-inertia weighted shares of
    /// the signed overshoot (`min - angle` below the lower stop, `max - angle`
    /// above the upper stop). Like the alignment split pass it changes neither
    /// velocities nor the break budget, so a hard stop does not inject bounce
    /// velocity.
    fn correct_hinge_limits_position(&mut self, joint: &WorldJoint, angle_reference: i64) -> bool {
        let Some([min, max]) = joint.settings.limits_urad else {
            return false;
        };
        if min > max {
            return false;
        }
        let Some([a, b]) = self.joint_bodies(joint.zone, joint.a, joint.b) else {
            return false;
        };
        let Some(frame) = hinge_frame(&a, &b, &joint.kind) else {
            return false;
        };
        let angle = i128::from(unwrap_angle_urad(frame.angle_urad, angle_reference));
        let desired = if angle < i128::from(min) {
            i128::from(min) - angle
        } else if angle > i128::from(max) {
            i128::from(max) - angle
        } else {
            0
        };
        if desired == 0 {
            return false;
        }
        let k_a = angular_axis_inv_scaled(&a, frame.axis_a);
        let k_b = angular_axis_inv_scaled(&b, frame.axis_a);
        let k = k_a + k_b;
        if k <= 0 {
            return false;
        }
        let share_b = desired * k_b / k;
        let share_a = desired * k_a / k;
        // A positive rotation of `b` about the hinge axis (and/or a negative
        // rotation of `a`) increases the relative hinge angle, so the weighted
        // shares move the angle from `angle` to the violated stop.
        let delta_b = [
            frame.axis_a[0] * share_b / Q30,
            frame.axis_a[1] * share_b / Q30,
            frame.axis_a[2] * share_b / Q30,
        ];
        let delta_a = [
            -frame.axis_a[0] * share_a / Q30,
            -frame.axis_a[1] * share_a / Q30,
            -frame.axis_a[2] * share_a / Q30,
        ];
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

    /// Applies a hinge-axis torque impulse `lambda` as a rotation about the
    /// pin rather than about each centre of mass: spins change by
    /// `λ · k_pin / Q30` (pin inertia including `m·L²`) and centre velocities
    /// take the matching `−Δω × arm / 1000` so the material anchor stays put.
    #[allow(clippy::too_many_arguments)]
    fn apply_hinge_impulse_at_anchor(
        &mut self,
        zone: u64,
        a: &crate::Body,
        b: &crate::Body,
        ra: [i128; 3],
        rb: [i128; 3],
        axis: [i128; 3],
        lambda: i128,
    ) {
        for (body, arm, sign) in [(a, ra, -1i128), (b, rb, 1i128)] {
            let k_pin = angular_axis_inv_scaled_at_point(body, arm, axis);
            if k_pin <= 0 {
                continue;
            }
            let magnitude = lambda * sign * k_pin / Q30;
            if magnitude == 0 {
                continue;
            }
            let dspin = [
                axis[0] * magnitude / Q30,
                axis[1] * magnitude / Q30,
                axis[2] * magnitude / Q30,
            ];
            let lever = cross(dspin, arm);
            let dv = [-lever[0] / 1_000, -lever[1] / 1_000, -lever[2] / 1_000];
            self.add_body_spin(zone, body.id, dspin);
            self.add_body_velocity(zone, body.id, dv);
        }
    }

    /// Applies `impulse_on_b` (`kg·mm/s`) at the two world anchors: `+` on
    /// body `b`, `-` on body `a`, including each anchor's lever-arm torque.
    fn apply_point_impulse_vector(
        &mut self,
        zone: u64,
        a: &crate::Body,
        b: &crate::Body,
        ra: [i128; 3],
        rb: [i128; 3],
        impulse_on_b: [i128; 3],
    ) {
        self.apply_point_impulse_vector_scaled(zone, a, b, ra, rb, impulse_on_b, 1);
    }

    /// Fixed-point variant of [`World::apply_point_impulse_vector`]:
    /// `impulse_on_b_scaled` carries `scale` extra units per `kg·mm/s`, so the
    /// linear and rotational velocity deltas share one rounding step.
    #[allow(clippy::too_many_arguments)]
    fn apply_point_impulse_vector_scaled(
        &mut self,
        zone: u64,
        a: &crate::Body,
        b: &crate::Body,
        ra: [i128; 3],
        rb: [i128; 3],
        impulse_on_b_scaled: [i128; 3],
        scale: i128,
    ) {
        if impulse_on_b_scaled == [0; 3] || scale <= 0 {
            return;
        }
        for (body, arm, sign) in [(a, ra, -1i128), (b, rb, 1i128)] {
            let impulse = [
                impulse_on_b_scaled[0] * sign,
                impulse_on_b_scaled[1] * sign,
                impulse_on_b_scaled[2] * sign,
            ];
            if body.mass > 0 {
                let mass = i128::from(body.mass) * scale;
                self.add_body_velocity(
                    zone,
                    body.id,
                    [impulse[0] / mass, impulse[1] / mass, impulse[2] / mass],
                );
            }
            let spin = angular_delta_mrad_scaled(body, cross(arm, impulse), scale);
            if spin != [0; 3] {
                self.add_body_spin(zone, body.id, spin);
            }
        }
    }

    /// Applies a scalar point impulse `lambda_scaled / IMPULSE_SCALE`
    /// (`kg·mm/s`) along the Q30 unit `dir_q30` at the two anchors: `+` on
    /// body `b`, `-` on body `a`.
    #[allow(clippy::too_many_arguments)]
    fn apply_point_impulse(
        &mut self,
        zone: u64,
        a: &crate::Body,
        b: &crate::Body,
        ra: [i128; 3],
        rb: [i128; 3],
        dir_q30: [i128; 3],
        lambda_scaled: i128,
    ) {
        if lambda_scaled == 0 {
            return;
        }
        let impulse_on_b_scaled = [
            dir_q30[0] * lambda_scaled / Q30,
            dir_q30[1] * lambda_scaled / Q30,
            dir_q30[2] * lambda_scaled / Q30,
        ];
        self.apply_point_impulse_vector_scaled(
            zone,
            a,
            b,
            ra,
            rb,
            impulse_on_b_scaled,
            IMPULSE_SCALE,
        );
    }

    /// Split positional point correction: shifts centres by `impulse/mass`
    /// and rotates bodies by `I⁻¹(r × impulse)` in microradians, where
    /// `impulse_on_b` (`kg·mm`) is applied `+` on `b` and `-` on `a`. The
    /// scalar is scaled by [`IMPULSE_SCALE`] so a tiny lever-arm share survives
    /// integer truncation.
    #[allow(clippy::too_many_arguments)]
    fn apply_point_position_impulse(
        &mut self,
        zone: u64,
        a: &crate::Body,
        b: &crate::Body,
        ra: [i128; 3],
        rb: [i128; 3],
        dir_q30: [i128; 3],
        lambda_scaled: i128,
    ) -> bool {
        if lambda_scaled == 0 {
            return false;
        }
        let impulse_on_b_scaled = [
            dir_q30[0] * lambda_scaled / Q30,
            dir_q30[1] * lambda_scaled / Q30,
            dir_q30[2] * lambda_scaled / Q30,
        ];
        let mut moved = false;
        for (body, arm, sign) in [(a, ra, -1i128), (b, rb, 1i128)] {
            if body.mass == 0 {
                continue;
            }
            let impulse_scaled = [
                impulse_on_b_scaled[0] * sign,
                impulse_on_b_scaled[1] * sign,
                impulse_on_b_scaled[2] * sign,
            ];
            let mass = i128::from(body.mass) * IMPULSE_SCALE;
            let delta = [
                impulse_scaled[0] / mass,
                impulse_scaled[1] / mass,
                impulse_scaled[2] / mass,
            ];
            if self.shift_body_center(zone, body.id, delta) {
                moved = true;
            }
            let angle =
                angular_torque_delta_urad_scaled(body, cross(arm, impulse_scaled), IMPULSE_SCALE);
            if self.rotate_body_orientation_urad(zone, body.id, angle) {
                moved = true;
            }
        }
        moved
    }

    /// Solves distance rods here and hands every hinge to
    /// [`World::solve_hinge_constraints`] (anchors with lever arms, axis
    /// alignment, motor and limits, warm start). Local anchors rotate with
    /// each body's orientation.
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
            if matches!(joint.kind, JointKind::Spring { .. }) {
                continue;
            }
            if self.joint_endpoint_inactive(joint.zone, joint.a)
                && self.joint_endpoint_inactive(joint.zone, joint.b)
            {
                continue;
            }
            if matches!(joint.kind, JointKind::Hinge { .. }) {
                let mut load_scaled = 0i128;
                if self.solve_hinge_constraints(joint, dt_ns, &mut load_scaled, &mut touched) {
                    broken.push(joint.id);
                }
                continue;
            }
            let JointKind::Distance { rest_mm, .. } = joint.kind else {
                continue;
            };
            let Some([a, b]) = self.joint_bodies(joint.zone, joint.a, joint.b) else {
                continue;
            };
            let (anchor_a, anchor_b) = joint.kind.anchors_mm();
            let (pa, ra) = world_anchor(&a, anchor_a);
            let (pb, rb) = world_anchor(&b, anchor_b);
            let gap = [pb[0] - pa[0], pb[1] - pa[1], pb[2] - pa[2]];
            let len = isqrt(dot(gap, gap));
            if len == 0 {
                continue;
            }
            let dir_q30 = [0, 1, 2].map(|axis| gap[axis] * Q30 / len);
            let k_q30 =
                point_axis_inv_scaled(&a, ra, dir_q30) + point_axis_inv_scaled(&b, rb, dir_q30);
            if k_q30 <= 0 {
                continue;
            }
            let error = len - i128::from(rest_mm);
            let va = point_velocity(&a, ra);
            let vb = point_velocity(&b, rb);
            let rel = [va[0] - vb[0], va[1] - vb[1], va[2] - vb[2]];
            let vn = dot(rel, dir_q30) / Q30;
            if dt_ns > 0 {
                // Constraint load in kg·mm/s: the larger of the velocity and
                // position-error speeds converted through the effective mass
                // along the rod (including both lever arms). For centre
                // anchors this is exactly the old reduced-mass formula.
                let speed = vn.abs().max(error.abs() * NS_PER_S / i128::from(dt_ns));
                let load = speed * Q30 / k_q30;
                if exceeds_break(&joint.settings, load) {
                    broken.push(joint.id);
                    continue;
                }
            }
            if vn != 0 {
                let lambda = vn * Q30 * IMPULSE_SCALE / k_q30;
                self.apply_point_impulse(joint.zone, &a, &b, ra, rb, dir_q30, lambda);
            }
            if error != 0 {
                let lambda_pos = -error * Q30 * IMPULSE_SCALE / k_q30;
                if self
                    .apply_point_position_impulse(joint.zone, &a, &b, ra, rb, dir_q30, lambda_pos)
                {
                    touched.insert(joint.zone);
                }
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

/// World-space offset from a body's centre to its local anchor (mm). Anchors
/// are stored in the body's local frame, matching `trit-physics`; the body's
/// Q30 orientation rotates them into world axes.
fn rotated_anchor(body: &crate::Body, anchor_mm: [i64; 3]) -> [i128; 3] {
    quat_rotate(
        body.orientation_q30,
        [
            i128::from(anchor_mm[0]),
            i128::from(anchor_mm[1]),
            i128::from(anchor_mm[2]),
        ],
    )
}

/// World position and lever arm (from the centre) of a body-local anchor.
fn world_anchor(body: &crate::Body, anchor_mm: [i64; 3]) -> ([i128; 3], [i128; 3]) {
    let arm = rotated_anchor(body, anchor_mm);
    let point = [
        i128::from(body.center_mm[0]) + arm[0],
        i128::from(body.center_mm[1]) + arm[1],
        i128::from(body.center_mm[2]) + arm[2],
    ];
    (point, arm)
}

/// Velocity of the material point at lever arm `arm` (mm): `v + ω × r / 1000`.
/// Spin is in mrad/s, so the cross product is divided by 1000 to stay mm/s.
fn point_velocity(body: &crate::Body, arm: [i128; 3]) -> [i128; 3] {
    let spin = body.angular_velocity_mrad_s.map(i128::from);
    let cross = cross(spin, arm);
    [
        i128::from(body.velocity_mm_s[0]) + cross[0] / 1_000,
        i128::from(body.velocity_mm_s[1]) + cross[1] / 1_000,
        i128::from(body.velocity_mm_s[2]) + cross[2] / 1_000,
    ]
}

/// Effective inverse mass at a point anchor along a Q30 unit axis, scaled by
/// Q30 (`1/kg · Q30`): `Q30/m + (r × t)ᵀ I⁻¹ (r × t) · Q30`.
pub(crate) fn point_axis_inv_scaled(
    body: &crate::Body,
    arm: [i128; 3],
    axis_q30: [i128; 3],
) -> i128 {
    let mut k = if body.mass > 0 {
        Q30 / i128::from(body.mass)
    } else {
        0
    };
    let lever = cross(arm, axis_q30);
    let lever_sq = dot(lever, lever);
    if lever_sq <= 0 {
        return k;
    }
    let lever_len = isqrt(lever_sq);
    if lever_len == 0 {
        return k;
    }
    let unit = [
        lever[0] * Q30 / lever_len,
        lever[1] * Q30 / lever_len,
        lever[2] * Q30 / lever_len,
    ];
    let k_axis = angular_axis_inv_scaled(body, unit);
    if k_axis != 0 {
        // `lever_len` is `mm · Q30`: `lever_len² / Q30` is `mm² · Q30` and
        // `k_axis / (1000 · Q30)` removes the torque-to-spin scale, leaving
        // `L² · (uᵀ I⁻¹ u) · Q30`.
        k += (lever_len * lever_len / Q30) * k_axis / (1_000 * Q30);
    }
    k
}

/// Q30 unit vector along world axis `0 = X, 1 = Y, 2 = Z`.
fn unit_axis_q30(axis: usize) -> [i128; 3] {
    match axis {
        0 => [Q30, 0, 0],
        1 => [0, Q30, 0],
        _ => [0, 0, Q30],
    }
}

/// Alignment error vector in Q30 for a hinge frame.
///
/// Normal case: `axis_a × axis_b` in Q30 (≈ the relative tilt angle). When
/// the axes are exactly anti-parallel (dot ≈ −1, cross ≈ 0) the cross product
/// cannot express which way to turn, so pick the deterministic first tangent
/// of `axis_a` and ask for a half turn about it (`π · t1` in Q30). Both bodies'
/// inverse-inertia weighted split shares then rotate the movable side back by
/// 180° to the parallel configuration instead of leaving the hinge stuck.
fn alignment_error_q30(axis_a: [i128; 3], axis_b: [i128; 3]) -> [i128; 3] {
    let dot_ab = dot(axis_a, axis_b);
    // Within ~0.0014 rad of an exact half turn: dot < -(1 - 1e-6) in Q30².
    let near_anti_parallel = dot_ab < -(Q30 * Q30 - Q30 * Q30 / 1_000_000);
    if near_anti_parallel {
        let tangent = tangent_basis_q30(axis_a)[0];
        return [
            tangent[0] * PI_URAD / 1_000_000,
            tangent[1] * PI_URAD / 1_000_000,
            tangent[2] * PI_URAD / 1_000_000,
        ];
    }
    let error = cross(axis_a, axis_b);
    [error[0] / Q30, error[1] / Q30, error[2] / Q30]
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
pub(crate) fn tangent_basis_q30(axis: [i128; 3]) -> [[i128; 3]; 2] {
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

pub(crate) fn hinge_angle_of_bodies(
    a: &crate::Body,
    b: &crate::Body,
    kind: &JointKind,
) -> Option<i64> {
    hinge_frame(a, b, kind).map(|frame| frame.angle_urad)
}

/// Unwraps a wrapped `[-π, π]` hinge angle to the `2π` branch closest to
/// `reference`. Exact half-turn ties round away from zero.
pub(crate) fn unwrap_angle_urad(wrapped: i64, reference: i64) -> i64 {
    let diff = i128::from(reference) - i128::from(wrapped);
    let half = TWO_PI_URAD / 2;
    let turns = if diff >= 0 {
        (diff + half) / TWO_PI_URAD
    } else {
        -((-diff + half) / TWO_PI_URAD)
    };
    (i128::from(wrapped) + turns * TWO_PI_URAD).clamp(i128::from(i64::MIN), i128::from(i64::MAX))
        as i64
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
pub(crate) fn isqrt(n: i128) -> i128 {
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

#[cfg(test)]
mod tests {
    use super::{JointKind, World, WorldJointMotor, WorldJointSettings};
    use trit_spatial::Capsule;

    const DT: u64 = 16_666_667;

    fn hinge_setup() -> (World, u64) {
        let mut world = World::new(2_000);
        let radius = Capsule::new(100, 0);
        let post = world.spawn_capsule_filtered(1, [0, 1_000, 0], radius, [0; 3], 0, 1, u16::MAX);
        let door =
            world.spawn_capsule_filtered(1, [1_000, 1_000, 0], radius, [0, 0, 400], 2, 1, u16::MAX);
        let id = world
            .add_joint(
                1,
                post,
                door,
                JointKind::Hinge {
                    anchor_a_mm: [0; 3],
                    anchor_b_mm: [-1_000, 0, 0],
                    axis_a_micro: [0, 1_000_000, 0],
                    axis_b_micro: [0, 1_000_000, 0],
                },
            )
            .expect("hinge");
        (world, id)
    }

    #[test]
    fn hinge_warm_start_cache_is_populated_and_invalidated() {
        let (mut world, id) = hinge_setup();
        assert!(world.joint_warm.is_empty());
        world.tick(DT);
        let warm = world
            .joint_warm
            .get(&id)
            .copied()
            .expect("hinge accumulates warm-start state");
        assert!(
            warm.anchor.iter().any(|value| *value != 0),
            "off-axis initial motion should leave an anchor impulse: {:?}",
            warm.anchor
        );

        // Changing settings, replacing the joint, removing it and clearing all
        // joints must discard stale accumulated impulses.
        assert!(world.set_joint_settings(id, WorldJointSettings::default()));
        assert!(!world.joint_warm.contains_key(&id));
        world.tick(DT);
        assert!(world.joint_warm.contains_key(&id));

        assert!(world.remove_joint(id));
        assert!(!world.joint_warm.contains_key(&id));

        let (mut world, id) = hinge_setup();
        world.tick(DT);
        assert!(world.joint_warm.contains_key(&id));
        let replacement = JointKind::Hinge {
            anchor_a_mm: [0; 3],
            anchor_b_mm: [-1_000, 0, 0],
            axis_a_micro: [0, 1_000_000, 0],
            axis_b_micro: [0, 1_000_000, 0],
        };
        assert!(world.set_joint(id, replacement));
        assert!(!world.joint_warm.contains_key(&id));
        world.tick(DT);
        assert!(world.joint_warm.contains_key(&id));

        world.clear_joints();
        assert!(world.joint_warm.is_empty());
    }

    #[test]
    fn hinge_actuator_warm_start_cache_is_populated_and_invalidated() {
        let (mut world, id) = hinge_setup();
        let settings = WorldJointSettings {
            // The door starts at angle 0, below the lower stop at 1 mrad, and
            // spins at 400 mrad/s against a motor targeting 0.
            limits_urad: Some([1_000, 500_000]),
            motor: Some(WorldJointMotor {
                target_velocity_mrad_s: 0,
                max_torque_mnm: 1_000,
            }),
            ..WorldJointSettings::default()
        };
        assert!(world.set_joint_settings(id, settings));
        world.tick(DT);
        let warm = world.joint_warm.get(&id).copied().expect("warm state");
        assert!(
            warm.motor != 0,
            "motor target 0 should leave a braking impulse: {:?}",
            warm
        );
        assert!(
            warm.lower_limit > 0,
            "angle below the lower stop should leave a positive limit impulse: {:?}",
            warm
        );
        assert_eq!(warm.upper_limit, 0, "upper stop is inactive: {:?}", warm);

        let second = world.joint_warm.get(&id).copied().unwrap_or_default();
        assert!(second.lower_limit > 0, "limit cache survives a tick");
        assert!(world.set_joint_settings(id, WorldJointSettings::default()));
        assert!(!world.joint_warm.contains_key(&id));
    }
}
