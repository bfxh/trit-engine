//! Cloth state owned directly by [`Runtime`].
//!
//! A cloth layer is a `trit_scene::Scene` plus its [`ClothSystem`] attached to
//! one runtime [`SceneId`]. The runtime steps every attached cloth layer after
//! each owned fixed step (the same place `WorldSet::tick` runs), and once per
//! executed fixed step on non-owned [`Runtime::advance_with`] /
//! [`Runtime::advance_with_dt`] / `frame_with*` paths, advancing it by that
//! step's `dt_ns` (the cloth solver substeps to its own `ClothSpec::dt_ns`) and
//! appending analytic SDF colliders derived from the matching world's bodies
//! and statics. Its state is kept in [`Runtime::checkpoint`], and the scene is
//! exposed for spawning entities, reading positions and queuing impulses
//! between frames.

use std::collections::BTreeMap;
use std::fmt;

use trit_cloth::{
    parse_surface_attachments_unchecked, ClothAttachmentOverride, ClothCollider, ClothEntityState,
    ClothError, ClothSystem, CLOTH_SURFACE_ATTACHMENTS_COMPONENT,
};
use trit_kernel::prelude::*;
use trit_scene::Scene;
use trit_view_adapter::{shape_hint, InstanceSpec, ShapeSpec};
use trit_world::{Aabb, Shape, World, WorldSet, IDENTITY_ORIENTATION_Q30};

use crate::{cloth_instance_id, Runtime, SceneId};

/// Collision layer reserved for runtime-owned cloth proxy bodies. Proxies use
/// mask 0, so they stay in the integer body table but never interact with the
/// rigid solver or the cloth collider derivation.
pub const CLOTH_PROXY_LAYER: u16 = 0x8000;
/// Asset marker carried by cloth proxy bodies in the integer body table.
pub const CLOTH_PROXY_MARKER_ASSET: u64 = 1 << 63;

/// Stable body id reserved for the cloth proxy of `entity` (high bit set, so
/// it can never collide with ids handed out by `World::spawn*`).
#[must_use]
pub const fn cloth_proxy_body_id(entity: u64) -> u64 {
    (1u64 << 63) | (entity & !(1u64 << 63))
}

/// Whether `body` is a runtime cloth proxy rather than a rigid body.
#[must_use]
pub fn is_cloth_proxy_body(body: &crate::Body) -> bool {
    body.id & (1u64 << 63) != 0
        && body.layer == CLOTH_PROXY_LAYER
        && body.asset == CLOTH_PROXY_MARKER_ASSET
}

fn cloth_proxy_aabb(state: &ClothEntityState) -> Option<Aabb> {
    let mut min = [f64::INFINITY; 3];
    let mut max = [f64::NEG_INFINITY; 3];
    for p in &state.positions_m {
        if p.iter().any(|v| !v.is_finite()) {
            continue;
        }
        for axis in 0..3 {
            let mm = f64::from(p[axis]) * 1000.0;
            min[axis] = min[axis].min(mm);
            max[axis] = max[axis].max(mm);
        }
    }
    if !min.iter().all(|v| v.is_finite()) || !max.iter().all(|v| v.is_finite()) {
        return None;
    }
    let min = [
        min[0].floor() as i64 - 1,
        min[1].floor() as i64 - 1,
        min[2].floor() as i64 - 1,
    ];
    let mut max = [
        max[0].ceil() as i64 + 1,
        max[1].ceil() as i64 + 1,
        max[2].ceil() as i64 + 1,
    ];
    for axis in 0..3 {
        if max[axis] - min[axis] < 2 {
            max[axis] = min[axis] + 2;
        }
    }
    Some(Aabb::new(min, max))
}

/// Synchronizes derived cloth proxy bodies into `world`'s integer body table.
///
/// One mass-0, non-interacting box per live cloth entity is created (or moved
/// and resized in place) at the entity's current millimetre bounds. Proxies are
/// runtime state only: scene serialization skips them, and the next cloth step
/// recreates them after a checkpoint restore.
pub(crate) fn sync_cloth_proxies(world: &mut World, states: &[ClothEntityState]) {
    let zone = world.zones().first().map(|z| z.id()).unwrap_or(1);
    let mut live = std::collections::BTreeSet::new();
    for state in states {
        let Some(aabb) = cloth_proxy_aabb(state) else {
            continue;
        };
        let id = cloth_proxy_body_id(state.entity.0);
        live.insert(id);
        let existing = world
            .bodies()
            .find(|body| body.id == id)
            .map(|body| body.id);
        if existing.is_some() {
            if world.is_derived_body(id) {
                let _ = world.update_derived_box(zone, id, aabb);
            }
        } else {
            let _ = world.spawn_derived_box(
                zone,
                id,
                aabb,
                CLOTH_PROXY_LAYER,
                0,
                CLOTH_PROXY_MARKER_ASSET,
            );
        }
    }
    let stale: Vec<(u64, u64)> = world
        .zones()
        .iter()
        .flat_map(|z| z.bodies().iter().map(move |b| (z.id(), b)))
        .filter(|(_, body)| is_cloth_proxy_body(body) && !live.contains(&body.id))
        .map(|(zone, body)| (zone, body.id))
        .collect();
    for (zone, id) in stale {
        world.despawn_derived(zone, id);
    }
}

/// Removes every derived cloth proxy from `world`.
pub(crate) fn clear_cloth_proxies(world: &mut World) {
    let proxies: Vec<(u64, u64)> = world
        .zones()
        .iter()
        .flat_map(|z| z.bodies().iter().map(move |b| (z.id(), b)))
        .filter(|(_, body)| is_cloth_proxy_body(body))
        .map(|(zone, body)| (zone, body.id))
        .collect();
    for (zone, id) in proxies {
        world.despawn_derived(zone, id);
    }
}

/// Converts millimetres to the metre-space collider representation.
fn mm_to_m(p: [i64; 3]) -> [f32; 3] {
    [
        p[0] as f32 / 1000.0,
        p[1] as f32 / 1000.0,
        p[2] as f32 / 1000.0,
    ]
}

fn box_collider(center_mm: [i64; 3], half_mm: [i64; 3]) -> Option<ClothCollider> {
    if half_mm.iter().any(|&half| half <= 0) {
        return None;
    }
    Some(ClothCollider::Box {
        center: mm_to_m(center_mm),
        half: mm_to_m(half_mm),
    })
}

fn capsule_collider(
    center_mm: [i64; 3],
    radius_mm: i64,
    half_height_mm: i64,
) -> Option<ClothCollider> {
    if radius_mm <= 0 || half_height_mm < 0 {
        return None;
    }
    let radius = radius_mm as f32 / 1000.0;
    if half_height_mm == 0 {
        return Some(ClothCollider::Sphere {
            center: mm_to_m(center_mm),
            radius,
        });
    }
    let half = half_height_mm;
    Some(ClothCollider::Capsule {
        a: mm_to_m([
            center_mm[0],
            center_mm[1].saturating_sub(half),
            center_mm[2],
        ]),
        b: mm_to_m([
            center_mm[0],
            center_mm[1].saturating_add(half),
            center_mm[2],
        ]),
        radius,
    })
}

fn body_collider(body: &crate::Body) -> Option<ClothCollider> {
    match body.shape {
        Shape::Capsule(capsule) => {
            capsule_collider(body.center_mm, capsule.radius_mm, capsule.half_height_mm)
        }
        Shape::Box => {
            if body.orientation_q30 == IDENTITY_ORIENTATION_Q30 {
                let aabb = body.broad_aabb();
                box_collider(aabb.center(), [aabb.half(0), aabb.half(1), aabb.half(2)])
            } else if body.half_mm.iter().all(|&half| half > 0) {
                let collider = ClothCollider::Obb {
                    center: mm_to_m(body.center_mm),
                    half: mm_to_m(body.half_mm),
                    orientation_q30: body.orientation_q30,
                };
                if collider.validate().is_ok() {
                    Some(collider)
                } else {
                    let aabb = body.broad_aabb();
                    box_collider(aabb.center(), [aabb.half(0), aabb.half(1), aabb.half(2)])
                }
            } else {
                None
            }
        }
    }
}

/// Derives static analytic SDF colliders from every body and static solid of a
/// [`World`].
///
/// - Capsules and zero-length capsules (spheres) map exactly: vertical capsules
///   keep their segment endpoints and radius, spheres use their centre/radius.
/// - Axis-aligned boxes become `Box`. Rotated body boxes become exact `Obb`
///   colliders carrying the body's Q30 orientation; static boxes use `Box`.
/// - Degenerate solids (a zero half extent or non-positive radius) are skipped.
///   A body carrying an invalid orientation falls back to its axis-aligned
///   `broad_aabb` envelope.
/// - Output order is deterministic: all bodies in zone/body order, then all
///   statics in zone/static order. The list is not stored in cloth checkpoints;
///   runtime coupling recomputes it after each world tick.
#[must_use]
pub fn cloth_world_colliders(world: &World) -> Vec<ClothCollider> {
    let mut out = Vec::new();
    for body in world.bodies() {
        if is_cloth_proxy_body(body) {
            continue;
        }
        if let Some(collider) = body_collider(body) {
            out.push(collider);
        }
    }
    for zone in world.zones() {
        for solid in zone.statics() {
            let collider = match solid.shape() {
                Shape::Capsule(capsule) => capsule_collider(
                    solid.aabb().center(),
                    capsule.radius_mm,
                    capsule.half_height_mm,
                ),
                Shape::Box => {
                    let aabb = solid.aabb();
                    box_collider(aabb.center(), [aabb.half(0), aabb.half(1), aabb.half(2)])
                }
            };
            if let Some(collider) = collider {
                out.push(collider);
            }
        }
    }
    out
}

fn sub3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn dot3(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn norm3(v: [f32; 3]) -> f32 {
    dot3(v, v).sqrt()
}

fn unit3(v: [f32; 3]) -> Option<[f32; 3]> {
    let len = norm3(v);
    if !len.is_finite() || len <= 1e-6 {
        return None;
    }
    Some([v[0] / len, v[1] / len, v[2] / len])
}

/// Quaternion `[x, y, z, w]` for orthonormal local axes `ex, ey, ez`.
fn quat_from_axes_q30(ex: [f32; 3], ey: [f32; 3], ez: [f32; 3]) -> [i32; 4] {
    // Rotation matrix rows are the world components of local x/y/z axes.
    let m00 = ex[0];
    let m01 = ey[0];
    let m02 = ez[0];
    let m10 = ex[1];
    let m11 = ey[1];
    let m12 = ez[1];
    let m20 = ex[2];
    let m21 = ey[2];
    let m22 = ez[2];
    let trace = m00 + m11 + m22;
    let q = if trace > 0.0 {
        let s = (trace + 1.0).sqrt() * 2.0;
        [(m21 - m12) / s, (m02 - m20) / s, (m10 - m01) / s, 0.25 * s]
    } else if m00 > m11 && m00 > m22 {
        let s = (1.0 + m00 - m11 - m22).sqrt() * 2.0;
        [0.25 * s, (m01 + m10) / s, (m02 + m20) / s, (m21 - m12) / s]
    } else if m11 > m22 {
        let s = (1.0 + m11 - m00 - m22).sqrt() * 2.0;
        [(m01 + m10) / s, 0.25 * s, (m12 + m21) / s, (m02 - m20) / s]
    } else {
        let s = (1.0 + m22 - m00 - m11).sqrt() * 2.0;
        [(m02 + m20) / s, (m12 + m21) / s, 0.25 * s, (m10 - m01) / s]
    };
    let len = (q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).sqrt();
    if !len.is_finite() || len <= 0.0 {
        return [0, 0, 0, 1_073_741_824];
    }
    const Q30: f32 = 1_073_741_824.0;
    [
        (q[0] / len * Q30).round() as i32,
        (q[1] / len * Q30).round() as i32,
        (q[2] / len * Q30).round() as i32,
        (q[3] / len * Q30).round() as i32,
    ]
}

/// Builds one oriented thin box per cloth triangle. The box is oriented along
/// the triangle's longest edge and covers the triangle's full altitude, so the
/// existing `InstanceView::shape = Box` view contract can draw cloth without a
/// second media type. Positions are integer millimetres.
pub(crate) fn cloth_render_instances(
    layer: &RuntimeCloth,
    asset: u64,
    frame: FrameId,
) -> Vec<InstanceSpec> {
    let mut out = Vec::new();
    for state in layer.system.entity_states() {
        append_entity_instances(&mut out, &state, asset, frame);
    }
    out
}

fn append_entity_instances(
    out: &mut Vec<InstanceSpec>,
    state: &ClothEntityState,
    asset: u64,
    frame: FrameId,
) {
    for (face_index, face) in state.faces.iter().enumerate() {
        let p = [face[0], face[1], face[2]].map(|index| {
            let vertex = state.positions_m.get(index).copied().unwrap_or([0.0; 3]);
            [
                vertex[0] * 1_000.0,
                vertex[1] * 1_000.0,
                vertex[2] * 1_000.0,
            ]
        });
        let edges = [(0usize, 1usize, 2usize), (1, 2, 0), (2, 0, 1)];
        let Some((a, b, c)) = edges
            .iter()
            .map(|&(a, b, c)| {
                let len_sq = dot3(sub3(p[b], p[a]), sub3(p[b], p[a]));
                (len_sq, a, b, c)
            })
            .filter(|(len_sq, ..)| len_sq.is_finite())
            .max_by(|left, right| left.0.total_cmp(&right.0))
            .map(|(_, a, b, c)| (a, b, c))
        else {
            continue;
        };
        let u = sub3(p[b], p[a]);
        let len = norm3(u);
        let Some(ex) = unit3(u) else {
            continue;
        };
        let w = sub3(p[c], p[a]);
        let proj = dot3(w, ex);
        let perp = [
            w[0] - ex[0] * proj,
            w[1] - ex[1] * proj,
            w[2] - ex[2] * proj,
        ];
        let alt = norm3(perp);
        let Some(ez) = unit3(perp) else {
            continue;
        };
        let ey = cross3(ez, ex);
        let center = [
            p[a][0] + u[0] * 0.5 + ez[0] * alt * 0.5,
            p[a][1] + u[1] * 0.5 + ez[1] * alt * 0.5,
            p[a][2] + u[2] * 0.5 + ez[2] * alt * 0.5,
        ];
        if !center.iter().all(|v| v.is_finite()) {
            continue;
        }
        let half_mm = [
            (len * 0.5).ceil().max(1.0) as i64,
            1,
            (alt * 0.5).ceil().max(1.0) as i64,
        ];
        let center_mm = Vec3Mm::new(
            center[0].round() as i64,
            center[1].round() as i64,
            center[2].round() as i64,
        );
        let rotation = quat_from_axes_q30(ex, ey, ez);
        out.push(InstanceSpec {
            id: cloth_instance_id(state.entity.get(), face_index as u64),
            asset,
            position: WorldPos::new(frame, center_mm),
            prev_position: None,
            rotation_q30: Some(rotation),
            prev_rotation_q30: None,
            shape: Some(ShapeSpec::Box { half_mm }),
            flags: shape_hint::with_box(0, half_mm),
        });
    }
}

const REACTION_MARGIN_MM: f64 = 20.0;
const REACTION_MIN_NORMAL_SPEED_MM_S: f64 = 0.05;
const Q30_F: f64 = 1_073_741_824.0;

struct ReactionBody {
    zone: u64,
    id: u64,
    center_mm: [f64; 3],
    mass_kg: f64,
    velocity_mm_s: [f64; 3],
    spin_rad_s: [f64; 3],
    friction: f64,
    shape: ReactionShape,
}

enum ReactionShape {
    Box {
        half: [f64; 3],
        axes: [[f64; 3]; 3],
    },
    Capsule {
        a: [f64; 3],
        b: [f64; 3],
        radius: f64,
    },
}

#[derive(Default)]
struct ReactionAccum {
    linear: [f64; 3],
    torque: [f64; 3],
}

fn sub_f(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn dot_f(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross_f(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn norm_f(v: [f64; 3]) -> f64 {
    dot_f(v, v).sqrt()
}

fn scale_f(v: [f64; 3], s: f64) -> [f64; 3] {
    [v[0] * s, v[1] * s, v[2] * s]
}

fn add_f(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

fn q30_axes_f64(q: [i32; 4]) -> [[f64; 3]; 3] {
    let [mut x, mut y, mut z, mut w] = q.map(|value| f64::from(value) / Q30_F);
    let norm = (x * x + y * y + z * z + w * w).sqrt();
    if norm > 0.0 {
        let inv = 1.0 / norm;
        x *= inv;
        y *= inv;
        z *= inv;
        w *= inv;
    }
    let (xx, yy, zz) = (x * x, y * y, z * z);
    let (xy, xz, yz) = (x * y, x * z, y * z);
    let (wx, wy, wz) = (w * x, w * y, w * z);
    [
        [1.0 - 2.0 * (yy + zz), 2.0 * (xy + wz), 2.0 * (xz - wy)],
        [2.0 * (xy - wz), 1.0 - 2.0 * (xx + zz), 2.0 * (yz + wx)],
        [2.0 * (xz + wy), 2.0 * (yz - wx), 1.0 - 2.0 * (xx + yy)],
    ]
}

impl ReactionShape {
    /// Returns `(normal from body surface toward the cloth vertex, closest
    /// surface point)` in millimetres, or `None` outside the contact margin.
    fn contact(&self, p: [f64; 3], margin: f64) -> Option<([f64; 3], [f64; 3])> {
        match self {
            Self::Box { half, axes } => {
                let local = [dot_f(p, axes[0]), dot_f(p, axes[1]), dot_f(p, axes[2])];
                let clamped = [
                    local[0].clamp(-half[0], half[0]),
                    local[1].clamp(-half[1], half[1]),
                    local[2].clamp(-half[2], half[2]),
                ];
                let delta = sub_f(local, clamped);
                let dist_sq = dot_f(delta, delta);
                if dist_sq > margin * margin {
                    return None;
                }
                let (normal_local, surface_local) = if dist_sq > 1e-18 {
                    let inv = 1.0 / dist_sq.sqrt();
                    (scale_f(delta, inv), clamped)
                } else {
                    let mut axis = 0usize;
                    let mut best = half[0] - local[0].abs();
                    for candidate in 1..3 {
                        let pen = half[candidate] - local[candidate].abs();
                        if pen < best {
                            best = pen;
                            axis = candidate;
                        }
                    }
                    let sign = if local[axis] >= 0.0 { 1.0 } else { -1.0 };
                    let mut surface = local;
                    surface[axis] = sign * half[axis];
                    let mut normal = [0.0; 3];
                    normal[axis] = sign;
                    (normal, surface)
                };
                let normal = [
                    axes[0][0] * normal_local[0]
                        + axes[1][0] * normal_local[1]
                        + axes[2][0] * normal_local[2],
                    axes[0][1] * normal_local[0]
                        + axes[1][1] * normal_local[1]
                        + axes[2][1] * normal_local[2],
                    axes[0][2] * normal_local[0]
                        + axes[1][2] * normal_local[1]
                        + axes[2][2] * normal_local[2],
                ];
                let surface = [
                    axes[0][0] * surface_local[0]
                        + axes[1][0] * surface_local[1]
                        + axes[2][0] * surface_local[2],
                    axes[0][1] * surface_local[0]
                        + axes[1][1] * surface_local[1]
                        + axes[2][1] * surface_local[2],
                    axes[0][2] * surface_local[0]
                        + axes[1][2] * surface_local[1]
                        + axes[2][2] * surface_local[2],
                ];
                Some((normal, surface))
            }
            Self::Capsule { a, b, radius } => {
                let ab = sub_f(*b, *a);
                let denom = dot_f(ab, ab);
                let t = if denom > 1e-18 {
                    (dot_f(sub_f(p, *a), ab) / denom).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let axis_point = add_f(*a, scale_f(ab, t));
                let delta = sub_f(p, axis_point);
                let dist = norm_f(delta);
                if dist > *radius + margin {
                    return None;
                }
                let normal = if dist > 1e-9 {
                    scale_f(delta, 1.0 / dist)
                } else {
                    [0.0, 1.0, 0.0]
                };
                let surface = add_f(axis_point, scale_f(normal, *radius));
                Some((normal, surface))
            }
        }
    }
}

fn reaction_bodies(world: &World) -> Vec<ReactionBody> {
    let mut out = Vec::new();
    for zone in world.zones() {
        for body in zone.bodies() {
            if body.mass == 0 {
                continue;
            }
            let center_mm = body.center_mm.map(|v| v as f64);
            let velocity_mm_s = body.velocity_mm_s.map(|v| v as f64);
            let spin_rad_s = body.angular_velocity_mrad_s.map(|v| v as f64 / 1_000.0);
            let friction = f64::from(body.friction_permille) / 1_000.0;
            let shape = match body.shape {
                Shape::Capsule(capsule) => {
                    if capsule.radius_mm <= 0 || capsule.half_height_mm < 0 {
                        continue;
                    }
                    let half = capsule.half_height_mm as f64;
                    ReactionShape::Capsule {
                        a: [center_mm[0], center_mm[1] - half, center_mm[2]],
                        b: [center_mm[0], center_mm[1] + half, center_mm[2]],
                        radius: capsule.radius_mm as f64,
                    }
                }
                Shape::Box => {
                    if body.half_mm.iter().any(|&half| half <= 0) {
                        continue;
                    }
                    let axis = if body.orientation_q30 == IDENTITY_ORIENTATION_Q30 {
                        [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]
                    } else {
                        q30_axes_f64(body.orientation_q30)
                    };
                    ReactionShape::Box {
                        half: body.half_mm.map(|v| v as f64),
                        axes: axis,
                    }
                }
            };
            out.push(ReactionBody {
                zone: zone.id(),
                id: body.id,
                center_mm,
                mass_kg: f64::from(body.mass),
                velocity_mm_s,
                spin_rad_s,
                friction,
                shape,
            });
        }
    }
    out
}

fn cloth_body_reactions(
    layer: &RuntimeCloth,
    bodies: &[ReactionBody],
) -> BTreeMap<(u64, u64), ReactionAccum> {
    let mut out: BTreeMap<(u64, u64), ReactionAccum> = BTreeMap::new();
    for state in layer.system.entity_states() {
        let count = state
            .positions_m
            .len()
            .min(state.velocities_m_s.len())
            .min(state.masses_kg.len());
        for vertex in 0..count {
            let mass = f64::from(state.masses_kg[vertex]);
            if !mass.is_finite() || mass <= 0.0 {
                continue;
            }
            let p = state.positions_m[vertex].map(|v| f64::from(v) * 1_000.0);
            if !p.iter().all(|v| v.is_finite()) {
                continue;
            }
            let cloth_velocity = state.velocities_m_s[vertex].map(|v| f64::from(v) * 1_000.0);
            for body in bodies {
                let Some((normal, surface)) = body.shape.contact(p, REACTION_MARGIN_MM) else {
                    continue;
                };
                let offset = sub_f(surface, body.center_mm);
                let body_velocity = add_f(body.velocity_mm_s, cross_f(body.spin_rad_s, offset));
                let relative = sub_f(cloth_velocity, body_velocity);
                let normal_speed = dot_f(relative, normal);
                if normal_speed >= -REACTION_MIN_NORMAL_SPEED_MM_S {
                    continue;
                }
                let inv_mass = 1.0 / mass + 1.0 / body.mass_kg;
                let normal_impulse = -normal_speed / inv_mass;
                let relative_tangent = sub_f(relative, scale_f(normal, normal_speed));
                let tangent_speed = norm_f(relative_tangent);
                let (tangent_impulse, tangent_dir) = if tangent_speed > 1e-9 {
                    let raw = (tangent_speed / inv_mass).min(body.friction * normal_impulse);
                    (raw, scale_f(relative_tangent, 1.0 / tangent_speed))
                } else {
                    (0.0, [0.0; 3])
                };
                let body_impulse = [
                    -normal[0] * normal_impulse + tangent_dir[0] * tangent_impulse,
                    -normal[1] * normal_impulse + tangent_dir[1] * tangent_impulse,
                    -normal[2] * normal_impulse + tangent_dir[2] * tangent_impulse,
                ];
                let torque = cross_f(offset, body_impulse);
                let accum = out.entry((body.zone, body.id)).or_default();
                accum.linear = add_f(accum.linear, body_impulse);
                accum.torque = add_f(accum.torque, torque);
            }
        }
    }
    out
}

fn round_i64(value: f64) -> i64 {
    if value.is_finite() {
        value.round() as i64
    } else {
        0
    }
}

fn apply_cloth_reactions(world: &mut World, reactions: &BTreeMap<(u64, u64), ReactionAccum>) {
    for (&(zone, id), accum) in reactions {
        let linear = accum.linear.map(round_i64);
        if linear != [0; 3] {
            let _ = world.apply_body_impulse_at_point(zone, id, linear, [0; 3]);
        }
        let torque = accum.torque.map(round_i64);
        if torque != [0; 3] {
            let _ = world.apply_body_angular_impulse(zone, id, torque);
        }
    }
}

/// A cloth scene and solver owned by the runtime.
pub(crate) struct RuntimeCloth {
    pub(crate) scene: Scene,
    pub(crate) system: ClothSystem,
}

impl fmt::Debug for RuntimeCloth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RuntimeCloth").finish_non_exhaustive()
    }
}

impl RuntimeCloth {
    pub(crate) fn new(scene: Scene, system: ClothSystem) -> Self {
        Self { scene, system }
    }
}

fn rotate_q30_offset(q: [i32; 4], v: [f32; 3]) -> [f64; 3] {
    let scale = f64::from(1u32 << 30);
    let mut x = f64::from(q[0]) / scale;
    let mut y = f64::from(q[1]) / scale;
    let mut z = f64::from(q[2]) / scale;
    let mut w = f64::from(q[3]) / scale;
    let norm = (x * x + y * y + z * z + w * w).sqrt();
    if !norm.is_finite() || norm == 0.0 {
        return [f64::from(v[0]), f64::from(v[1]), f64::from(v[2])];
    }
    x /= norm;
    y /= norm;
    z /= norm;
    w /= norm;
    let (vx, vy, vz) = (f64::from(v[0]), f64::from(v[1]), f64::from(v[2]));
    let tx = 2.0 * (y * vz - z * vy);
    let ty = 2.0 * (z * vx - x * vz);
    let tz = 2.0 * (x * vy - y * vx);
    [
        vx + w * tx + (y * tz - z * ty),
        vy + w * ty + (z * tx - x * tz),
        vz + w * tz + (x * ty - y * tx),
    ]
}

fn surface_attachment_overrides(
    layer: &RuntimeCloth,
    world: &World,
) -> Result<BTreeMap<trit_scene::EntityId, ClothAttachmentOverride>, ClothError> {
    let mut out = BTreeMap::new();
    for entity in layer
        .scene
        .entities_with_component(CLOTH_SURFACE_ATTACHMENTS_COMPONENT)?
    {
        let Some(value) = layer
            .scene
            .get_component(entity, CLOTH_SURFACE_ATTACHMENTS_COMPONENT)?
        else {
            continue;
        };
        let items = parse_surface_attachments_unchecked(value)?;
        if items.is_empty() {
            continue;
        }
        let stiffness = items[0].stiffness;
        let mut indices = Vec::with_capacity(items.len());
        let mut targets = Vec::with_capacity(items.len());
        for item in items {
            let body = world
                .zone(item.zone)
                .and_then(|zone| zone.body(item.body))
                .ok_or_else(|| {
                    ClothError::Invalid(format!(
                        "surface attachment body {}:{} not found",
                        item.zone, item.body
                    ))
                })?;
            let rotated = rotate_q30_offset(body.orientation_q30, item.offset_mm);
            let target = [
                (body.center_mm[0] as f64 + rotated[0]) as f32 / 1000.0,
                (body.center_mm[1] as f64 + rotated[1]) as f32 / 1000.0,
                (body.center_mm[2] as f64 + rotated[2]) as f32 / 1000.0,
            ];
            if target.iter().any(|value| !value.is_finite()) {
                return Err(ClothError::Invalid(format!(
                    "surface attachment body {}:{} resolved to a non-finite target",
                    item.zone, item.body
                )));
            }
            indices.push(item.vertex);
            targets.push(target);
        }
        out.insert(
            entity,
            ClothAttachmentOverride {
                indices,
                targets,
                stiffness,
            },
        );
    }
    Ok(out)
}

impl Runtime {
    /// Attaches an empty cloth layer to runtime scene `id`, using the default
    /// deterministic negative-gradient cloth network.
    ///
    /// Returns `false` when `id` is not a live runtime scene. Calling this on
    /// a scene that already has a cloth layer leaves the existing layer alone
    /// and returns `true`.
    pub fn attach_cloth(&mut self, id: SceneId) -> bool {
        if self.scene_index(id).is_none() {
            return false;
        }
        self.cloth
            .entry(id)
            .or_insert_with(|| RuntimeCloth::new(Scene::new(), ClothSystem::default()));
        true
    }

    /// Attaches a caller-provided cloth scene and solver to runtime scene `id`.
    ///
    /// Replaces an existing cloth layer for the same scene. Returns `false`
    /// when `id` is not a live runtime scene.
    pub fn attach_cloth_with(&mut self, id: SceneId, scene: Scene, system: ClothSystem) -> bool {
        if self.scene_index(id).is_none() {
            return false;
        }
        let index = self.scene_index(id);
        if let Some(index) = index {
            if let Some(world) = self.scenes.get_mut(index) {
                clear_cloth_proxies(world);
            }
        }
        self.cloth.insert(id, RuntimeCloth::new(scene, system));
        true
    }

    /// Removes the cloth layer attached to `id`, returning its scene and solver.
    pub fn remove_cloth(&mut self, id: SceneId) -> Option<(Scene, ClothSystem)> {
        let removed = self.cloth.remove(&id);
        if removed.is_some() {
            if let Some(index) = self.scene_index(id) {
                if let Some(world) = self.scenes.get_mut(index) {
                    clear_cloth_proxies(world);
                }
            }
        }
        removed.map(|layer| (layer.scene, layer.system))
    }

    /// Cloth scene attached to runtime scene `id`, if any.
    #[must_use]
    pub fn cloth_scene(&self, id: SceneId) -> Option<&Scene> {
        self.cloth.get(&id).map(|layer| &layer.scene)
    }

    /// Mutable cloth scene attached to runtime scene `id`.
    ///
    /// Use this between frames to spawn cloth entities, edit pin targets,
    /// change colliders or queue a one-shot `cloth.impulse`.
    pub fn cloth_scene_mut(&mut self, id: SceneId) -> Option<&mut Scene> {
        self.cloth.get_mut(&id).map(|layer| &mut layer.scene)
    }

    /// Cloth solver attached to runtime scene `id`, if any.
    #[must_use]
    pub fn cloth_system(&self, id: SceneId) -> Option<&ClothSystem> {
        self.cloth.get(&id).map(|layer| &layer.system)
    }

    /// Mutable cloth solver attached to runtime scene `id`.
    pub fn cloth_system_mut(&mut self, id: SceneId) -> Option<&mut ClothSystem> {
        self.cloth.get_mut(&id).map(|layer| &mut layer.system)
    }

    /// Runtime scene ids that currently have a cloth layer, in ascending order.
    #[must_use]
    pub fn cloth_ids(&self) -> Vec<SceneId> {
        self.cloth.keys().copied().collect()
    }

    /// Render instances for the cloth layer attached to runtime scene `id`.
    ///
    /// One oriented thin box is emitted per surface triangle (authored cloth
    /// triangles or tetrahedral boundary faces), using the same camera-relative
    /// [`InstanceSpec`] contract as rigid bodies. The owned-frame path appends
    /// these automatically for the active scene; callers of non-owned
    /// `frame_with*` can append them to their own instance list.
    #[must_use]
    pub fn cloth_render_instances(&self, id: SceneId, asset: u64) -> Vec<InstanceSpec> {
        self.cloth.get(&id).map_or_else(Vec::new, |layer| {
            cloth_render_instances(layer, asset, self.camera.frame)
        })
    }

    /// Steps every attached cloth layer by one owned fixed step.
    ///
    /// Each layer advances by `dt_ns` of simulation time (the cloth system
    /// substeps against each entity's `ClothSpec::dt_ns` and keeps the
    /// remainder in its checkpointed state). Before stepping, colliders are
    /// derived from the runtime world that owns the layer's `SceneId` and added
    /// after the entity's own `cloth.colliders`; layer order is ascending
    /// [`SceneId`].
    ///
    /// Called automatically inside owned fixed steps and after the simulate
    /// callback of every executed non-owned fixed step; exposed to the crate so
    /// both frame paths share one implementation.
    pub(crate) fn step_cloth_layers(
        cloth: &mut BTreeMap<SceneId, RuntimeCloth>,
        scenes: &mut WorldSet,
        scene_ids: &[SceneId],
        dt_ns: u64,
    ) -> Result<(), ClothError> {
        for (&id, layer) in cloth.iter_mut() {
            let index = scene_ids.iter().position(|scene_id| *scene_id == id);
            let (extra, reactions, attachment_overrides) =
                match index.and_then(|index| scenes.get(index).map(|w| (index, w))) {
                    Some((_, world)) => {
                        let extra = cloth_world_colliders(world);
                        let bodies = reaction_bodies(world);
                        let reactions = cloth_body_reactions(layer, &bodies);
                        let overrides = surface_attachment_overrides(layer, world)?;
                        (extra, reactions, overrides)
                    }
                    None => (Vec::new(), BTreeMap::new(), BTreeMap::new()),
                };
            layer
                .system
                .step_scene_elapsed_with_colliders_and_attachments(
                    &mut layer.scene,
                    dt_ns,
                    &extra,
                    &attachment_overrides,
                )?;
            if let Some(index) = index {
                if let Some(world) = scenes.get_mut(index) {
                    apply_cloth_reactions(world, &reactions);
                    sync_cloth_proxies(world, &layer.system.entity_states());
                }
            }
        }
        Ok(())
    }
}
