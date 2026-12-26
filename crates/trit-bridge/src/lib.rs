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
//! - **Orientation**: only a sphere may carry a non-identity orientation in
//!   `trit-world`, so only a sphere's orientation and spin are imported and
//!   written back. A box or a capsule with a segment keeps the world's
//!   axis-aligned orientation; its physics rotation is reported as identity
//!   and never exported back.
//!
//! Typical use: import a zone's bodies and statics into a fresh
//! [`PhysicsWorld`], step it, then export the solved transforms back with
//! [`export_zone`]. Export uses [`World::teleport_body`],
//! [`World::set_velocity`], [`World::set_body_spin`] and
//! [`World::set_body_orientation_q30`], which also move the integer solver's
//! copy of the body, so the next `World::tick` starts from the new state.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

use trit_physics::{BodyDesc, BodyId, PhysicsWorld, Quat, RigidBody, Shape as PhysicsShape};
use trit_world::{Body, Shape as WorldShape, StaticBox, World};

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
/// A sphere imports its orientation and spin; a box or a capsule with a
/// segment imports identity rotation (its physics rotation is not driven by
/// the axis-aligned world state). Material and damping knobs stay at the
/// `BodyDesc` defaults because the world body does not carry them.
pub fn desc_from_body(body: &Body) -> BodyDesc {
    let shape = body_shape(body);
    let dynamic = body.mass != 0;
    let mut desc = if dynamic {
        BodyDesc::dynamic(shape).with_mass(body.mass as f64)
    } else {
        BodyDesc::fixed(shape)
    };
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
    if body.is_sphere() {
        desc.rotation = quat_from_q30(body.orientation_q30);
        desc.angular_velocity = [
            mrad_s_to_rad_s(body.angular_velocity_mrad_s[0]),
            mrad_s_to_rad_s(body.angular_velocity_mrad_s[1]),
            mrad_s_to_rad_s(body.angular_velocity_mrad_s[2]),
        ];
    } else {
        desc.rotation = Quat::IDENTITY;
        desc.angular_velocity = [0.0; 3];
    }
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

/// Handles of everything [`import_zone`] added: world body id → physics id,
/// and world static id → physics id, both in source order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ZoneImport {
    /// Dynamic and fixed bodies from the zone.
    pub bodies: Vec<(u64, BodyId)>,
    /// Static boxes and capsules from the zone.
    pub statics: Vec<(u64, BodyId)>,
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
    out
}

/// Writes a solved physics body back into a plain world [`Body`] value.
///
/// Always updates `center_mm` and `velocity_mm_s`. For a sphere it also
/// writes `orientation_q30` and `angular_velocity_mrad_s`; a box or a capsule
/// with a segment keeps its world orientation and spin untouched, because
/// the integer solver has no oriented collider for them. `prev_center_mm`,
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
    if body.is_sphere() {
        body.orientation_q30 = quat_to_q30(rigid.rotation());
        let spin = rigid.angular_velocity();
        body.angular_velocity_mrad_s = [
            rad_s_to_mrad_s(spin[0]),
            rad_s_to_mrad_s(spin[1]),
            rad_s_to_mrad_s(spin[2]),
        ];
    }
}

/// Writes a solved physics body back into `world`'s zone body `body_id`.
///
/// Goes through the world's public setters (teleport, velocity, spin and —
/// for a sphere — orientation), so the integer solver's copy of the body is
/// moved too and the next tick starts from the solved state. Returns `false`
/// when the zone or body does not exist.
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
    if body.is_sphere() {
        ok &= world.set_body_orientation_q30(zone, body_id, exported.orientation_q30);
        ok &= world.set_body_spin(zone, body_id, exported.angular_velocity_mrad_s);
    }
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
