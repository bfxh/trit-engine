//! Bridge between [`trit_world`] (integer millimetres, vertical capsules and
//! axis-aligned boxes) and [`trit_physics`] (f64 metres, oriented boxes,
//! spheres and capsules).
//!
//! The two layers do not depend on each other: `trit-world` owns the
//! authoritative integer simulation and `trit-physics` is a self-contained
//! f64 solver for articulated / oriented rigid bodies. This crate is the only
//! place that names both, so either side can stay unaware of the other.
//!
//! # What crosses the bridge
//!
//! - **Units**: millimetres ↔ metres (`÷ 1000`), mm/s ↔ m/s, mrad/s ↔ rad/s.
//! - **Shapes**: a world box becomes an oriented box with the body's half
//!   extents; a world capsule with `half_height_mm == 0` becomes a sphere,
//!   otherwise a capsule with the same radius and half height.
//! - **Mass**: `mass == 0` in the world means immovable, which is
//!   [`BodyKind::Fixed`]; any other mass becomes a dynamic body of that many
//!   kilograms.
//! - **Orientation**: every shape in `trit-world` carries a Q30 orientation
//!   and a spin, so a body's orientation and angular velocity cross the
//!   bridge in both directions for boxes, capsules and spheres alike. (The
//!   integer collider stays an axis-aligned envelope while the physics layer
//!   is truly oriented; the bridge moves the state, not the geometry.)
//! - **Joints**: distance, hinge and spring joints cross in both directions
//!   (`joint_kind_to_physics` / `joint_kind_from_physics`). Anchor offsets are
//!   millimetres ↔ metres; spring stiffness (N/m) and damping (N·s/m) keep
//!   their units; hinge axes convert micro-units (1e6 = unit) ↔ unit f64 and
//!   are normalised by the physics constructor. World anchor offsets are
//!   world-axis offsets from the body centre while physics anchors are in the
//!   body-local frame, so the two agree for the axis-aligned world bodies
//!   (boxes, capsules) and for an identity orientation; a rotated sphere's
//!   anchors are passed through as local offsets. [`import_zone`] imports
//!   every joint whose zone matches and records the handles in
//!   [`ZoneImport::joints`]. Joint settings map `limits_urad` (microradians ↔
//!   radians, 1e6:1), motor target spin (mrad/s ↔ rad/s, 1000:1) and torque
//!   cap (mN·m ↔ N·m, 1000:1), `break_impulse` (`kg·mm/s` ↔ N·s, `1000:1`)
//!   and `collide_connected` through `joint_settings_to_physics` /
//!   `joint_settings_from_physics`. Physics joints hold no solved state, so the
//!   export direction is the kind/settings conversion.
//!
//! Typical use: import a zone's bodies and statics into a fresh
//! [`PhysicsWorld`], step it, then export the solved transforms back with
//! [`export_zone`]. Export uses [`World::teleport_body`],
//! [`World::set_velocity`], [`World::set_body_spin`] and
//! [`World::set_body_orientation_q30`], which also move the integer solver's
//! copy of the body, so the next `World::tick` starts from the new state.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

use trit_physics::{
    BodyDesc, BodyId, JointId, JointKind as PhysicsJointKind, JointMotor as PhysicsJointMotor,
    JointSettings as PhysicsJointSettings, PhysicsWorld, Quat, RigidBody, Shape as PhysicsShape,
};
use trit_world::{
    Body, JointKind as WorldJointKind, Shape as WorldShape, StaticBox, World, WorldJoint,
    WorldJointMotor, WorldJointSettings, MAX_AXIS_MICRO, MAX_SPRING_DAMPING_NS_M,
    MAX_SPRING_STIFFNESS_N_M,
};

/// Q30 one (`2^30`), the `trit-world` orientation scale.
const QUAT_ONE: f64 = 1_073_741_824.0;

/// Millimetres to metres.
pub fn mm_to_m(mm: i64) -> f64 {
    mm as f64 / 1000.0
}

/// Metres to millimetres, rounded to nearest.
pub fn m_to_mm(m: f64) -> i64 {
    (m * 1000.0).round() as i64
}

/// Millimetres per second to metres per second.
pub fn mm_s_to_m_s(mm_s: i64) -> f64 {
    mm_s as f64 / 1000.0
}

/// Metres per second to millimetres per second, rounded to nearest.
pub fn m_s_to_mm_s(m_s: f64) -> i64 {
    (m_s * 1000.0).round() as i64
}

/// Milliradians per second to radians per second.
pub fn mrad_s_to_rad_s(mrad_s: i64) -> f64 {
    mrad_s as f64 / 1000.0
}

/// Radians per second to milliradians per second, rounded to nearest.
pub fn rad_s_to_mrad_s(rad_s: f64) -> i64 {
    (rad_s * 1000.0).round() as i64
}

/// A `trit-world` Q30 quaternion `[x, y, z, w]` as a physics quaternion.
///
/// Normalised, so a slightly off-unit stored value still yields a valid
/// rotation; a zero quaternion becomes the identity.
pub fn quat_from_q30(q: [i32; 4]) -> Quat {
    Quat {
        x: q[0] as f64 / QUAT_ONE,
        y: q[1] as f64 / QUAT_ONE,
        z: q[2] as f64 / QUAT_ONE,
        w: q[3] as f64 / QUAT_ONE,
    }
    .normalized()
}

/// A physics quaternion as a `trit-world` Q30 quaternion `[x, y, z, w]`.
///
/// Normalised, sign-canonicalised to `w >= 0` (same rule as the world's own
/// `normalize_quat`) and rounded to the nearest Q30 step.
pub fn quat_to_q30(q: Quat) -> [i32; 4] {
    let mut q = q.normalized();
    if q.w < 0.0 {
        q = Quat {
            x: -q.x,
            y: -q.y,
            z: -q.z,
            w: -q.w,
        };
    }
    let component = |value: f64| -> i32 { (value * QUAT_ONE).round() as i32 };
    [
        component(q.x),
        component(q.y),
        component(q.z),
        component(q.w),
    ]
}

/// Physics shape for a world body: box extents from `half_mm`, capsule from
/// its radius and half height, sphere when the capsule has no segment.
pub fn body_shape(body: &Body) -> PhysicsShape {
    match body.shape {
        WorldShape::Box => PhysicsShape::Box {
            half_extents: [
                mm_to_m(body.half_mm[0]),
                mm_to_m(body.half_mm[1]),
                mm_to_m(body.half_mm[2]),
            ],
        },
        WorldShape::Capsule(capsule) => {
            if capsule.half_height_mm == 0 {
                PhysicsShape::Sphere {
                    radius: mm_to_m(capsule.radius_mm),
                }
            } else {
                PhysicsShape::Capsule {
                    radius: mm_to_m(capsule.radius_mm),
                    half_height: mm_to_m(capsule.half_height_mm),
                }
            }
        }
    }
}

/// Physics shape for a world static: a box from its AABB, a capsule from its
/// own geometry (centre at the AABB's centre), a sphere when it has no segment.
pub fn static_shape(wall: &StaticBox) -> PhysicsShape {
    match wall.shape() {
        WorldShape::Box => {
            let aabb = wall.aabb();
            PhysicsShape::Box {
                half_extents: [
                    mm_to_m(aabb.max[0] - aabb.min[0]) * 0.5,
                    mm_to_m(aabb.max[1] - aabb.min[1]) * 0.5,
                    mm_to_m(aabb.max[2] - aabb.min[2]) * 0.5,
                ],
            }
        }
        WorldShape::Capsule(capsule) => {
            if capsule.half_height_mm == 0 {
                PhysicsShape::Sphere {
                    radius: mm_to_m(capsule.radius_mm),
                }
            } else {
                PhysicsShape::Capsule {
                    radius: mm_to_m(capsule.radius_mm),
                    half_height: mm_to_m(capsule.half_height_mm),
                }
            }
        }
    }
}

/// World-space centre of a world static: the AABB centre for a box and the
/// capsule centre for a capsule (its AABB is centred on it too).
pub fn static_center_mm(wall: &StaticBox) -> [i64; 3] {
    wall.aabb().center()
}

/// [`BodyDesc`] for a world body.
///
/// `mass == 0` yields a fixed body; otherwise a dynamic body of `mass` kg.
/// Every shape imports its orientation, spin and per-body Coulomb friction
/// (`friction_permille / 1000`). Damping knobs stay at the `BodyDesc` defaults
/// because the world body does not carry them.
pub fn desc_from_body(body: &Body) -> BodyDesc {
    let shape = body_shape(body);
    let dynamic = body.mass != 0;
    let mut desc = if dynamic {
        BodyDesc::dynamic(shape).with_mass(body.mass as f64)
    } else {
        BodyDesc::fixed(shape)
    };
    desc.friction = body.friction_permille as f64 / 1_000.0;
    desc.position = [
        mm_to_m(body.center_mm[0]),
        mm_to_m(body.center_mm[1]),
        mm_to_m(body.center_mm[2]),
    ];
    desc.linear_velocity = [
        mm_s_to_m_s(body.velocity_mm_s[0]),
        mm_s_to_m_s(body.velocity_mm_s[1]),
        mm_s_to_m_s(body.velocity_mm_s[2]),
    ];
    desc.rotation = quat_from_q30(body.orientation_q30);
    desc.angular_velocity = [
        mrad_s_to_rad_s(body.angular_velocity_mrad_s[0]),
        mrad_s_to_rad_s(body.angular_velocity_mrad_s[1]),
        mrad_s_to_rad_s(body.angular_velocity_mrad_s[2]),
    ];
    desc
}

/// Adds a world body to `physics` and returns its handle.
pub fn import_body(physics: &mut PhysicsWorld, body: &Body) -> BodyId {
    physics.add_body(desc_from_body(body))
}

/// Adds a world static to `physics` as a fixed body and returns its handle.
pub fn import_static(physics: &mut PhysicsWorld, wall: &StaticBox) -> BodyId {
    let center = static_center_mm(wall);
    physics.add_body(BodyDesc::fixed(static_shape(wall)).at([
        mm_to_m(center[0]),
        mm_to_m(center[1]),
        mm_to_m(center[2]),
    ]))
}

/// Micro-unit hinge axis (`1_000_000` = one) as a physics unit vector.
///
/// The value is passed through as `micro / 1e6`; the physics joint
/// constructor normalises it and falls back to +Y for a zero axis.
pub fn axis_from_micro(axis_micro: [i64; 3]) -> [f64; 3] {
    [
        axis_micro[0] as f64 / 1_000_000.0,
        axis_micro[1] as f64 / 1_000_000.0,
        axis_micro[2] as f64 / 1_000_000.0,
    ]
}

/// Physics hinge axis as world micro-units, rounded and clamped to
/// `±MAX_AXIS_MICRO` so the result is always a valid world axis.
pub fn axis_to_micro(axis: [f64; 3]) -> [i64; 3] {
    let max = MAX_AXIS_MICRO as f64;
    let convert = |value: f64| -> i64 {
        if value.is_finite() {
            (value * 1_000_000.0).round().clamp(-max, max) as i64
        } else {
            0
        }
    };
    [convert(axis[0]), convert(axis[1]), convert(axis[2])]
}

fn point_from_mm(offset_mm: [i64; 3]) -> [f64; 3] {
    [
        mm_to_m(offset_mm[0]),
        mm_to_m(offset_mm[1]),
        mm_to_m(offset_mm[2]),
    ]
}

fn point_to_mm(offset_m: [f64; 3]) -> [i64; 3] {
    [
        m_to_mm(offset_m[0]),
        m_to_mm(offset_m[1]),
        m_to_mm(offset_m[2]),
    ]
}

fn non_negative_to_i64(value: f64, max: i64) -> i64 {
    if value.is_finite() {
        (value.round() as i64).clamp(0, max)
    } else {
        0
    }
}

/// Cumulative hinge angle from world microradians to physics radians.
pub fn joint_angle_to_physics(angle_urad: i64) -> f64 {
    angle_urad as f64 / 1_000_000.0
}

/// Cumulative hinge angle from physics radians to world microradians
/// (rounded; non-finite input becomes `0`).
pub fn joint_angle_from_physics(angle_rad: f64) -> i64 {
    if angle_rad.is_finite() {
        scaled_round_to_i64(angle_rad, 1_000_000.0)
    } else {
        0
    }
}

/// Physics joint kind for a world joint kind.
///
/// Anchors convert millimetres → metres as raw offsets, the rest length
/// converts millimetres → metres, hinge axes convert micro-units → unit f64
/// (the constructor normalises them), and spring stiffness (N/m) and damping
/// (N·s/m) keep their units as f64.
pub fn joint_kind_to_physics(kind: &WorldJointKind) -> PhysicsJointKind {
    match *kind {
        WorldJointKind::Distance {
            anchor_a_mm,
            anchor_b_mm,
            rest_mm,
        } => PhysicsJointKind::distance(
            point_from_mm(anchor_a_mm),
            point_from_mm(anchor_b_mm),
            mm_to_m(rest_mm),
        ),
        WorldJointKind::Hinge {
            anchor_a_mm,
            anchor_b_mm,
            axis_a_micro,
            axis_b_micro,
        } => PhysicsJointKind::hinge(
            point_from_mm(anchor_a_mm),
            point_from_mm(anchor_b_mm),
            axis_from_micro(axis_a_micro),
            axis_from_micro(axis_b_micro),
        ),
        WorldJointKind::Spring {
            anchor_a_mm,
            anchor_b_mm,
            rest_mm,
            stiffness_n_m,
            damping_ns_m,
        } => PhysicsJointKind::spring(
            point_from_mm(anchor_a_mm),
            point_from_mm(anchor_b_mm),
            mm_to_m(rest_mm),
            stiffness_n_m as f64,
            damping_ns_m as f64,
        ),
    }
}

/// World joint kind for a physics joint kind, suitable for
/// [`World::add_joint`] / [`World::set_joint`].
///
/// Anchors and rest lengths round to whole millimetres (rest clamped `>= 0`),
/// hinge axes become micro-units clamped to `±MAX_AXIS_MICRO`, and spring
/// stiffness / damping round to whole units and clamp to their world maxima,
/// so the returned kind always satisfies `JointKind::is_valid`.
pub fn joint_kind_from_physics(kind: &PhysicsJointKind) -> WorldJointKind {
    match *kind {
        PhysicsJointKind::Distance {
            local_anchor_a,
            local_anchor_b,
            rest_length,
        } => WorldJointKind::Distance {
            anchor_a_mm: point_to_mm(local_anchor_a),
            anchor_b_mm: point_to_mm(local_anchor_b),
            rest_mm: non_negative_to_i64(rest_length * 1000.0, i64::MAX / 2),
        },
        PhysicsJointKind::Hinge {
            local_anchor_a,
            local_anchor_b,
            local_axis_a,
            local_axis_b,
        } => WorldJointKind::Hinge {
            anchor_a_mm: point_to_mm(local_anchor_a),
            anchor_b_mm: point_to_mm(local_anchor_b),
            axis_a_micro: axis_to_micro(local_axis_a),
            axis_b_micro: axis_to_micro(local_axis_b),
        },
        PhysicsJointKind::Spring {
            local_anchor_a,
            local_anchor_b,
            rest_length,
            stiffness,
            damping,
        } => WorldJointKind::Spring {
            anchor_a_mm: point_to_mm(local_anchor_a),
            anchor_b_mm: point_to_mm(local_anchor_b),
            rest_mm: non_negative_to_i64(rest_length * 1000.0, i64::MAX / 2),
            stiffness_n_m: non_negative_to_i64(stiffness, MAX_SPRING_STIFFNESS_N_M),
            damping_ns_m: non_negative_to_i64(damping, MAX_SPRING_DAMPING_NS_M),
        },
    }
}

/// Physics joint settings for a world joint settings record.
///
/// `limits_urad` converts microradians to radians (`÷ 1e6`), the motor target
/// converts mrad/s to rad/s and the torque cap converts mN·m to N·m (`÷ 1000`
/// each), `break_impulse` converts `kg·mm/s` to N·s by dividing by `1000`, and
/// `collide_connected` passes through.
pub fn joint_settings_to_physics(settings: &WorldJointSettings) -> PhysicsJointSettings {
    PhysicsJointSettings {
        limits: settings
            .limits_urad
            .map(|[min, max]| [min as f64 / 1_000_000.0, max as f64 / 1_000_000.0]),
        motor: settings.motor.map(|motor| {
            PhysicsJointMotor::new(
                motor.target_velocity_mrad_s as f64 / 1_000.0,
                motor.max_torque_mnm as f64 / 1_000.0,
            )
        }),
        break_impulse: settings.break_impulse.map(|value| value as f64 / 1000.0),
        collide_connected: settings.collide_connected,
    }
}

/// Rounds a finite physical value to a scaled `i64`, saturating at the bounds.
fn scaled_round_to_i64(value: f64, scale: f64) -> i64 {
    let scaled = (value * scale).round();
    if scaled >= i64::MAX as f64 {
        i64::MAX
    } else if scaled <= i64::MIN as f64 {
        i64::MIN
    } else {
        scaled as i64
    }
}

/// World joint settings for a physics joint settings record.
///
/// `limits` converts radians to microradians (× 1e6), the motor target
/// converts rad/s to mrad/s and `max_torque` converts N·m to mN·m (× 1000),
/// all rounded to the nearest integer. Hinge limits with a non-finite component
/// or `min > max` become `None`; a motor with a non-finite target, negative or
/// non-finite torque becomes `None`. `break_impulse` converts N·s to
/// `kg·mm/s` rounded to the nearest integer; negative or non-finite thresholds
/// become "never breaks".
pub fn joint_settings_from_physics(settings: &PhysicsJointSettings) -> WorldJointSettings {
    let break_impulse = match settings.break_impulse {
        Some(value) if value.is_finite() && value >= 0.0 => {
            Some(scaled_round_to_i64(value, 1_000.0))
        }
        _ => None,
    };
    let limits_urad = match settings.limits {
        Some([min, max]) if min.is_finite() && max.is_finite() && min <= max => Some([
            scaled_round_to_i64(min, 1_000_000.0),
            scaled_round_to_i64(max, 1_000_000.0),
        ]),
        _ => None,
    };
    let motor = match settings.motor {
        Some(motor)
            if motor.target_velocity.is_finite()
                && motor.max_torque.is_finite()
                && motor.max_torque >= 0.0 =>
        {
            Some(WorldJointMotor {
                target_velocity_mrad_s: scaled_round_to_i64(motor.target_velocity, 1_000.0),
                max_torque_mnm: scaled_round_to_i64(motor.max_torque, 1_000.0),
            })
        }
        _ => None,
    };
    WorldJointSettings {
        limits_urad,
        motor,
        break_impulse,
        collide_connected: settings.collide_connected,
    }
}

/// Adds `joint` to `physics`, resolving its world body ids through the
/// `(world body id, physics handle)` table returned by [`import_zone`] or
/// [`import_body`].
///
/// Returns `None` when either body is not in the table or the physics solver
/// refuses the pair (same handle or out-of-range). Both the joint kind and all
/// of its settings (limits, motor, break threshold, collision filter) are
/// imported.
pub fn import_joint(
    physics: &mut PhysicsWorld,
    bodies: &[(u64, BodyId)],
    joint: &WorldJoint,
) -> Option<JointId> {
    let lookup = |world_id: u64| -> Option<BodyId> {
        bodies
            .iter()
            .find(|(id, _)| *id == world_id)
            .map(|(_, handle)| *handle)
    };
    let a = lookup(joint.a)?;
    let b = lookup(joint.b)?;
    let handle = physics.add_joint_with(
        a,
        b,
        joint_kind_to_physics(&joint.kind),
        joint_settings_to_physics(&joint.settings),
    );
    if let Some(handle) = handle {
        if matches!(joint.kind, WorldJointKind::Hinge { .. }) {
            // Carry the cumulative turn (`wrapped + k·2π`), not just the wrapped
            // pose the physics constructor derives from the bodies.
            physics.set_joint_angle(handle, joint_angle_to_physics(joint.angle_urad));
        }
    }
    handle
}

/// Handles of everything [`import_zone`] added: world body id → physics id,
/// and world static id → physics id, both in source order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ZoneImport {
    /// Dynamic and fixed bodies from the zone.
    pub bodies: Vec<(u64, BodyId)>,
    /// Static boxes and capsules from the zone.
    pub statics: Vec<(u64, BodyId)>,
    /// Joints of the zone whose two bodies were imported, world joint id →
    /// physics handle.
    pub joints: Vec<(u64, JointId)>,
}

/// Imports every body and static of one zone of `world` into `physics`.
///
/// An unknown zone imports nothing. Import is append-only: callers that
/// import several zones into one solver get one handle table per call.
pub fn import_zone(physics: &mut PhysicsWorld, world: &World, zone: u64) -> ZoneImport {
    let mut out = ZoneImport::default();
    let Some(source) = world.zone(zone) else {
        return out;
    };
    for body in source.bodies() {
        out.bodies.push((body.id, import_body(physics, body)));
    }
    for wall in source.statics() {
        out.statics.push((wall.id(), import_static(physics, wall)));
    }
    for joint in world.joints() {
        if joint.zone != zone {
            continue;
        }
        if let Some(handle) = import_joint(physics, &out.bodies, joint) {
            out.joints.push((joint.id, handle));
        }
    }
    out
}

/// Writes a solved physics body back into a plain world [`Body`] value.
///
/// Always updates `center_mm`, `velocity_mm_s`, `orientation_q30` and
/// `angular_velocity_mrad_s` for every shape: the integer world carries a Q30
/// orientation and spin for boxes and capsules too. `prev_center_mm`,
/// `prev_orientation_q30` and `support_velocity_mm_s` are left alone: they
/// belong to the world's own interpolation and tick state.
pub fn export_body(rigid: &RigidBody, body: &mut Body) {
    let position = rigid.position();
    let velocity = rigid.linear_velocity();
    body.center_mm = [
        m_to_mm(position[0]),
        m_to_mm(position[1]),
        m_to_mm(position[2]),
    ];
    body.velocity_mm_s = [
        m_s_to_mm_s(velocity[0]),
        m_s_to_mm_s(velocity[1]),
        m_s_to_mm_s(velocity[2]),
    ];
    body.orientation_q30 = quat_to_q30(rigid.rotation());
    let spin = rigid.angular_velocity();
    body.angular_velocity_mrad_s = [
        rad_s_to_mrad_s(spin[0]),
        rad_s_to_mrad_s(spin[1]),
        rad_s_to_mrad_s(spin[2]),
    ];
}

/// Writes a solved physics body back into `world`'s zone body `body_id`.
///
/// Goes through the world's public setters (teleport, velocity, spin and
/// orientation), so the integer solver's copy of the body is moved too and
/// the next tick starts from the solved state. Returns `false` when the zone
/// or body does not exist.
pub fn export_body_to_world(world: &mut World, zone: u64, body_id: u64, rigid: &RigidBody) -> bool {
    let Some(body) = world
        .zone(zone)
        .and_then(|zone| zone.body(body_id))
        .copied()
    else {
        return false;
    };
    let mut exported = Body {
        center_mm: [0; 3],
        velocity_mm_s: [0; 3],
        orientation_q30: body.orientation_q30,
        angular_velocity_mrad_s: body.angular_velocity_mrad_s,
        ..body
    };
    export_body(rigid, &mut exported);
    let mut ok = world.teleport_body(zone, body_id, exported.center_mm);
    ok &= world.set_velocity(zone, body_id, exported.velocity_mm_s);
    ok &= world.set_body_orientation_q30(zone, body_id, exported.orientation_q30);
    ok &= world.set_body_spin(zone, body_id, exported.angular_velocity_mrad_s);
    ok
}

/// Writes every solved body listed in `bodies` (as returned by
/// [`import_zone`]) back into `world` and returns how many were written.
///
/// Pairs whose world body or physics handle is missing are skipped.
pub fn export_zone(
    world: &mut World,
    zone: u64,
    bodies: &[(u64, BodyId)],
    physics: &PhysicsWorld,
) -> usize {
    let mut written = 0;
    for &(body_id, physics_id) in bodies {
        if physics_id.index() >= physics.len() {
            continue;
        }
        if world
            .zone(zone)
            .and_then(|zone| zone.body(body_id))
            .is_none()
        {
            continue;
        }
        let rigid = physics.body(physics_id);
        if export_body_to_world(world, zone, body_id, rigid) {
            written += 1;
        }
    }
    written
}

/// Writes a solved physics hinge's cumulative angle back into `world` as the
/// integer joint's cumulative microradian angle (`set_joint_angle`), keeping
/// the turn count across the bridge. Returns `false` when either handle is
/// missing/non-hinge or the world rejects the id.
pub fn export_joint_angle_to_world(
    world: &mut World,
    world_joint_id: u64,
    physics: &PhysicsWorld,
    physics_joint: JointId,
) -> bool {
    let Some(angle_rad) = physics.hinge_angle_cumulative(physics_joint) else {
        return false;
    };
    world.set_joint_angle(world_joint_id, joint_angle_from_physics(angle_rad))
}

/// Writes every cumulative hinge angle listed in `joints` (as returned by
/// [`ZoneImport::joints`]) back into `world` and returns how many were
/// written. Pairs whose world or physics joint is missing/non-hinge are
/// skipped.
pub fn export_zone_joints(
    world: &mut World,
    joints: &[(u64, JointId)],
    physics: &PhysicsWorld,
) -> usize {
    let mut written = 0;
    for &(world_joint_id, physics_joint) in joints {
        if export_joint_angle_to_world(world, world_joint_id, physics, physics_joint) {
            written += 1;
        }
    }
    written
}
