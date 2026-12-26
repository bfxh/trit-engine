//! Narrow-phase collision detection producing contact points with normals
//! pointing from body A to body B.

use crate::math::{add, cross, dot, length_sq, lerp, neg, scale, sub, Quat, Vec3};
use crate::shape::Shape;

/// One contact point before the solver attaches impulses.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ContactCandidate {
    pub point: Vec3,
    pub penetration: f64,
    /// Unit normal pointing from body A towards body B.
    pub normal: Vec3,
}

/// Computes contact points between two positioned shapes.
pub(crate) fn collide_pair(
    shape_a: Shape,
    pos_a: Vec3,
    rot_a: Quat,
    shape_b: Shape,
    pos_b: Vec3,
    rot_b: Quat,
) -> Vec<ContactCandidate> {
    match (shape_a, shape_b) {
        (Shape::Sphere { radius: ra }, Shape::Sphere { radius: rb }) => {
            collide_spheres(pos_a, ra, pos_b, rb)
        }
        (Shape::Sphere { radius }, Shape::Box { half_extents: half }) => {
            collide_sphere_box(pos_a, radius, pos_b, rot_b, half, false)
        }
        (Shape::Box { half_extents: half }, Shape::Sphere { radius }) => {
            collide_sphere_box(pos_b, radius, pos_a, rot_a, half, true)
        }
        (
            Shape::Sphere { radius },
            Shape::Capsule {
                radius: cr,
                half_height,
            },
        ) => {
            let (a, b) = capsule_segment(pos_b, rot_b, half_height);
            collide_sphere_capsule(pos_a, radius, a, b, cr, false)
        }
        (
            Shape::Capsule {
                radius: cr,
                half_height,
            },
            Shape::Sphere { radius },
        ) => {
            let (a, b) = capsule_segment(pos_a, rot_a, half_height);
            collide_sphere_capsule(pos_b, radius, a, b, cr, true)
        }
        (
            Shape::Capsule {
                radius: ra,
                half_height: ha,
            },
            Shape::Capsule {
                radius: rb,
                half_height: hb,
            },
        ) => {
            let (a0, a1) = capsule_segment(pos_a, rot_a, ha);
            let (b0, b1) = capsule_segment(pos_b, rot_b, hb);
            collide_capsules(a0, a1, ra, b0, b1, rb)
        }
        (Shape::Box { half_extents: ha }, Shape::Box { half_extents: hb }) => {
            collide_boxes(pos_a, rot_a, ha, pos_b, rot_b, hb)
        }
        (
            Shape::Box { half_extents },
            Shape::Capsule {
                radius,
                half_height,
            },
        ) => collide_box_capsule(
            pos_a,
            rot_a,
            half_extents,
            pos_b,
            rot_b,
            radius,
            half_height,
            false,
        ),
        (
            Shape::Capsule {
                radius,
                half_height,
            },
            Shape::Box { half_extents },
        ) => collide_box_capsule(
            pos_b,
            rot_b,
            half_extents,
            pos_a,
            rot_a,
            radius,
            half_height,
            true,
        ),
    }
}

fn capsule_segment(center: Vec3, rot: Quat, half_height: f64) -> (Vec3, Vec3) {
    let axis = rot.rotate([0.0, half_height, 0.0]);
    (sub(center, axis), add(center, axis))
}

fn collide_spheres(pos_a: Vec3, ra: f64, pos_b: Vec3, rb: f64) -> Vec<ContactCandidate> {
    let delta = sub(pos_b, pos_a);
    let dist_sq = length_sq(delta);
    let reach = ra + rb;
    if dist_sq >= reach * reach {
        return Vec::new();
    }
    let dist = dist_sq.sqrt();
    let normal = if dist > 1.0e-9 {
        scale(delta, 1.0 / dist)
    } else {
        [0.0, 1.0, 0.0]
    };
    let penetration = reach - dist;
    let point = add(pos_a, scale(normal, ra - penetration * 0.5));
    vec![ContactCandidate {
        point,
        penetration,
        normal,
    }]
}

/// Sphere against an oriented box. `flip` swaps roles so the returned normal
/// still points from A to B (when `flip` is true, A is the box and B the sphere).
fn collide_sphere_box(
    sphere_pos: Vec3,
    radius: f64,
    box_pos: Vec3,
    box_rot: Quat,
    half: Vec3,
    flip: bool,
) -> Vec<ContactCandidate> {
    let local = box_rot.conjugate().rotate(sub(sphere_pos, box_pos));
    let closest = [
        local[0].clamp(-half[0], half[0]),
        local[1].clamp(-half[1], half[1]),
        local[2].clamp(-half[2], half[2]),
    ];
    let diff = sub(local, closest);
    let dist_sq = length_sq(diff);
    if dist_sq > radius * radius {
        return Vec::new();
    }
    let (local_normal_sphere_to_box, local_point, penetration) = if dist_sq > 1.0e-12 {
        let dist = dist_sq.sqrt();
        let dir = scale(diff, 1.0 / dist);
        let penetration = radius - dist;
        // Normal from sphere centre towards the closest point on the box.
        (neg(dir), closest, penetration)
    } else {
        // Centre is inside the box: push out through the nearest face.
        let mut axis = 0;
        let mut best_gap = f64::INFINITY;
        for i in 0..3 {
            let gap = half[i] - local[i].abs();
            if gap < best_gap {
                best_gap = gap;
                axis = i;
            }
        }
        let mut out = [0.0; 3];
        out[axis] = if local[axis] >= 0.0 { 1.0 } else { -1.0 };
        let mut face = local;
        face[axis] = half[axis] * out[axis];
        (neg(out), face, radius + best_gap)
    };
    let normal_sphere_to_box = box_rot.rotate(local_normal_sphere_to_box);
    let point = add(box_pos, box_rot.rotate(local_point));
    let normal = if flip {
        neg(normal_sphere_to_box)
    } else {
        normal_sphere_to_box
    };
    vec![ContactCandidate {
        point,
        penetration,
        normal,
    }]
}

fn collide_sphere_capsule(
    sphere_pos: Vec3,
    radius: f64,
    seg_a: Vec3,
    seg_b: Vec3,
    cap_radius: f64,
    flip: bool,
) -> Vec<ContactCandidate> {
    let (closest, _) = closest_point_on_segment(seg_a, seg_b, sphere_pos);
    let delta = sub(sphere_pos, closest);
    let dist_sq = length_sq(delta);
    let reach = radius + cap_radius;
    if dist_sq >= reach * reach {
        return Vec::new();
    }
    let dist = dist_sq.sqrt();
    // `from_capsule` points from the capsule axis towards the sphere centre.
    let from_capsule = if dist > 1.0e-9 {
        scale(delta, 1.0 / dist)
    } else {
        [0.0, 1.0, 0.0]
    };
    let penetration = reach - dist;
    let point = add(closest, scale(from_capsule, cap_radius - penetration * 0.5));
    // Normal from A to B: sphere→capsule = -from_capsule; capsule→sphere = from_capsule.
    let normal = if flip {
        from_capsule
    } else {
        neg(from_capsule)
    };
    vec![ContactCandidate {
        point,
        penetration,
        normal,
    }]
}

fn collide_capsules(
    a0: Vec3,
    a1: Vec3,
    ra: f64,
    b0: Vec3,
    b1: Vec3,
    rb: f64,
) -> Vec<ContactCandidate> {
    let (ca, cb) = closest_points_segments(a0, a1, b0, b1);
    let delta = sub(cb, ca);
    let dist_sq = length_sq(delta);
    let reach = ra + rb;
    if dist_sq >= reach * reach {
        return Vec::new();
    }
    let dist = dist_sq.sqrt();
    let normal = if dist > 1.0e-9 {
        scale(delta, 1.0 / dist)
    } else {
        [0.0, 1.0, 0.0]
    };
    let penetration = reach - dist;
    let point = add(ca, scale(normal, ra - penetration * 0.5));
    vec![ContactCandidate {
        point,
        penetration,
        normal,
    }]
}

fn closest_point_on_segment(a: Vec3, b: Vec3, p: Vec3) -> (Vec3, f64) {
    let ab = sub(b, a);
    let len_sq = length_sq(ab);
    let t = if len_sq > 1.0e-14 {
        (dot(sub(p, a), ab) / len_sq).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (add(a, scale(ab, t)), t)
}

/// Closest points between segments `[p1, q1]` and `[p2, q2]` (Ericson).
fn closest_points_segments(p1: Vec3, q1: Vec3, p2: Vec3, q2: Vec3) -> (Vec3, Vec3) {
    let d1 = sub(q1, p1);
    let d2 = sub(q2, p2);
    let r = sub(p1, p2);
    let a = dot(d1, d1);
    let e = dot(d2, d2);
    let f = dot(d2, r);
    let (s, t);
    if a <= 1.0e-14 && e <= 1.0e-14 {
        return (p1, p2);
    }
    if a <= 1.0e-14 {
        s = 0.0;
        t = (f / e).clamp(0.0, 1.0);
    } else {
        let c = dot(d1, r);
        if e <= 1.0e-14 {
            t = 0.0;
            s = (-c / a).clamp(0.0, 1.0);
        } else {
            let b = dot(d1, d2);
            let denom = a * e - b * b;
            let mut s_val = if denom.abs() > 1.0e-12 {
                ((b * f - c * e) / denom).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let mut t_val = (b * s_val + f) / e;
            if t_val < 0.0 {
                t_val = 0.0;
                s_val = (-c / a).clamp(0.0, 1.0);
            } else if t_val > 1.0 {
                t_val = 1.0;
                s_val = ((b - c) / a).clamp(0.0, 1.0);
            }
            s = s_val;
            t = t_val;
        }
    }
    (add(p1, scale(d1, s)), add(p2, scale(d2, t)))
}

fn box_axes(rot: Quat) -> [Vec3; 3] {
    [
        rot.rotate([1.0, 0.0, 0.0]),
        rot.rotate([0.0, 1.0, 0.0]),
        rot.rotate([0.0, 0.0, 1.0]),
    ]
}

fn box_support_radius(axes: &[Vec3; 3], half: Vec3, axis: Vec3) -> f64 {
    half[0] * dot(axes[0], axis).abs()
        + half[1] * dot(axes[1], axis).abs()
        + half[2] * dot(axes[2], axis).abs()
}

/// Separating axis and gap between two oriented boxes, used by speculative
/// contacts. The returned axis is unit length and points from A towards B;
/// the gap is the largest signed separation over the 15 box SAT axes (zero
/// when the boxes touch or overlap, so the caller treats that as touching).
pub(crate) fn box_box_gap(
    pos_a: Vec3,
    rot_a: Quat,
    ha: Vec3,
    pos_b: Vec3,
    rot_b: Quat,
    hb: Vec3,
) -> (f64, Vec3) {
    let axes_a = box_axes(rot_a);
    let axes_b = box_axes(rot_b);
    let t = sub(pos_b, pos_a);
    let mut best_gap = f64::NEG_INFINITY;
    let mut best_normal = [0.0, 1.0, 0.0];
    let mut consider = |axis: Vec3| {
        let len_sq = length_sq(axis);
        if len_sq < 1.0e-10 {
            return;
        }
        let n = scale(axis, 1.0 / len_sq.sqrt());
        let ra = box_support_radius(&axes_a, ha, n);
        let rb = box_support_radius(&axes_b, hb, n);
        let signed = dot(t, n);
        let gap = signed.abs() - (ra + rb);
        if gap > best_gap {
            best_gap = gap;
            best_normal = if signed < 0.0 { neg(n) } else { n };
        }
    };
    for axis in axes_a {
        consider(axis);
    }
    for axis in axes_b {
        consider(axis);
    }
    for &ea in &axes_a {
        for &eb in &axes_b {
            consider(cross(ea, eb));
        }
    }
    (best_gap.max(0.0), best_normal)
}

#[derive(Clone, Copy)]
enum SatAxis {
    FaceA(usize),
    FaceB(usize),
    Edge(usize, usize),
}

fn collide_boxes(
    pos_a: Vec3,
    rot_a: Quat,
    ha: Vec3,
    pos_b: Vec3,
    rot_b: Quat,
    hb: Vec3,
) -> Vec<ContactCandidate> {
    let axes_a = box_axes(rot_a);
    let axes_b = box_axes(rot_b);
    let t = sub(pos_b, pos_a);
    let mut best_overlap = f64::INFINITY;
    let mut best_axis = [0.0, 1.0, 0.0];
    let mut best_kind = SatAxis::FaceA(1);
    let mut found = false;

    let mut consider = |axis: Vec3, kind: SatAxis, edge: bool| -> bool {
        let len_sq = length_sq(axis);
        if len_sq < 1.0e-10 {
            return true;
        }
        let n = scale(axis, 1.0 / len_sq.sqrt());
        let ra = box_support_radius(&axes_a, ha, n);
        let rb = box_support_radius(&axes_b, hb, n);
        let dist = dot(t, n).abs();
        let overlap = ra + rb - dist;
        if overlap <= 0.0 {
            return false;
        }
        // Slightly prefer face axes over edge axes to keep manifolds stable.
        let score = if edge { overlap + 1.0e-4 } else { overlap };
        if score < best_overlap {
            best_overlap = score;
            best_axis = if dot(t, n) < 0.0 { neg(n) } else { n };
            best_kind = kind;
            found = true;
        }
        true
    };

    for (i, &axis) in axes_a.iter().enumerate() {
        if !consider(axis, SatAxis::FaceA(i), false) {
            return Vec::new();
        }
    }
    for (j, &axis) in axes_b.iter().enumerate() {
        if !consider(axis, SatAxis::FaceB(j), false) {
            return Vec::new();
        }
    }
    for (i, &axis_a) in axes_a.iter().enumerate() {
        for (j, &axis_b) in axes_b.iter().enumerate() {
            let axis = cross(axis_a, axis_b);
            if !consider(axis, SatAxis::Edge(i, j), true) {
                return Vec::new();
            }
        }
    }
    if !found {
        return Vec::new();
    }
    let axis = best_axis; // points from A to B
    match best_kind {
        SatAxis::Edge(i, j) => {
            // Extreme edge on A parallel to axes_a[i] towards B.
            let mut ca = pos_a;
            for k in 0..3 {
                if k != i {
                    let sign = if dot(axes_a[k], t) >= 0.0 { 1.0 } else { -1.0 };
                    ca = add(ca, scale(axes_a[k], sign * ha[k]));
                }
            }
            let a0 = sub(ca, scale(axes_a[i], ha[i]));
            let a1 = add(ca, scale(axes_a[i], ha[i]));
            // Extreme edge on B parallel to axes_b[j] towards A.
            let mut cb = pos_b;
            for k in 0..3 {
                if k != j {
                    let sign = if dot(axes_b[k], t) <= 0.0 { 1.0 } else { -1.0 };
                    cb = add(cb, scale(axes_b[k], sign * hb[k]));
                }
            }
            let b0 = sub(cb, scale(axes_b[j], hb[j]));
            let b1 = add(cb, scale(axes_b[j], hb[j]));
            let (p_a, p_b) = closest_points_segments(a0, a1, b0, b1);
            vec![ContactCandidate {
                point: lerp(p_a, p_b, 0.5),
                penetration: best_overlap.max(0.0),
                normal: axis,
            }]
        }
        SatAxis::FaceA(k) => face_contact(
            pos_a,
            rot_a,
            &axes_a,
            ha,
            false,
            k,
            pos_b,
            &axes_b,
            hb,
            axis,
            best_overlap,
        ),
        SatAxis::FaceB(k) => face_contact(
            pos_b,
            rot_b,
            &axes_b,
            hb,
            true,
            k,
            pos_a,
            &axes_a,
            ha,
            axis,
            best_overlap,
        ),
    }
}

/// Reference-face clipping for a box-box face contact.
///
/// When `reference_is_b`, the reference box is B (so the face axis index `k`
/// belongs to B) and `other_*` describe A; `axis` always points from A to B.
#[allow(clippy::too_many_arguments)]
fn face_contact(
    ref_pos: Vec3,
    _ref_rot: Quat,
    ref_axes: &[Vec3; 3],
    ref_half: Vec3,
    reference_is_b: bool,
    k: usize,
    other_pos: Vec3,
    other_axes: &[Vec3; 3],
    other_half: Vec3,
    axis: Vec3,
    overlap: f64,
) -> Vec<ContactCandidate> {
    // Outward normal of the reference face towards the incident box.
    let ref_normal = if reference_is_b { neg(axis) } else { axis };
    let sign = if dot(ref_axes[k], ref_normal) >= 0.0 {
        1.0
    } else {
        -1.0
    };
    let face_normal = scale(ref_axes[k], sign);
    let face_center = add(ref_pos, scale(ref_axes[k], sign * ref_half[k]));
    let u = (k + 1) % 3;
    let v = (k + 2) % 3;
    let side_u = ref_axes[u];
    let side_v = ref_axes[v];

    // Incident face on the other box: the face whose outward normal is most
    // anti-parallel to `face_normal` (each axis provides both a + and - face,
    // so pick the axis with the largest |dot| and orient it against the normal).
    let mut inc_k = 0;
    let mut inc_abs = -1.0;
    for (i, &axis) in other_axes.iter().enumerate() {
        let d = dot(axis, face_normal).abs();
        if d > inc_abs {
            inc_abs = d;
            inc_k = i;
        }
    }
    let inc_sign = if dot(other_axes[inc_k], face_normal) > 0.0 {
        -1.0
    } else {
        1.0
    };
    let inc_center = add(
        other_pos,
        scale(other_axes[inc_k], inc_sign * other_half[inc_k]),
    );
    let iu = (inc_k + 1) % 3;
    let iv = (inc_k + 2) % 3;
    let eu = scale(other_axes[iu], other_half[iu]);
    let ev = scale(other_axes[iv], other_half[iv]);
    let mut poly = vec![
        add(add(inc_center, eu), ev),
        add(sub(inc_center, eu), ev),
        sub(sub(inc_center, eu), ev),
        sub(add(inc_center, eu), ev),
    ];

    // Clip the incident polygon against the reference face side planes.
    poly = clip_polygon(poly, face_center, side_u, ref_half[u]);
    if poly.is_empty() {
        return Vec::new();
    }
    poly = clip_polygon(poly, face_center, neg(side_u), ref_half[u]);
    if poly.is_empty() {
        return Vec::new();
    }
    poly = clip_polygon(poly, face_center, side_v, ref_half[v]);
    if poly.is_empty() {
        return Vec::new();
    }
    poly = clip_polygon(poly, face_center, neg(side_v), ref_half[v]);
    if poly.is_empty() {
        return Vec::new();
    }

    let mut contacts: Vec<ContactCandidate> = poly
        .into_iter()
        .filter_map(|point| {
            let separation = dot(sub(point, face_center), face_normal);
            let penetration = -separation;
            if penetration >= -1.0e-4 {
                Some(ContactCandidate {
                    point,
                    penetration: penetration.max(0.0).min(overlap.max(0.0) + 1.0e-3),
                    normal: axis,
                })
            } else {
                None
            }
        })
        .collect();
    contacts.sort_by(|a, b| b.penetration.total_cmp(&a.penetration));
    contacts.truncate(4);
    contacts
}

fn clip_polygon(poly: Vec<Vec3>, plane_point: Vec3, plane_normal: Vec3, offset: f64) -> Vec<Vec3> {
    if poly.is_empty() {
        return poly;
    }
    let mut out = Vec::with_capacity(poly.len() + 1);
    for i in 0..poly.len() {
        let a = poly[i];
        let b = poly[(i + 1) % poly.len()];
        let da = dot(sub(a, plane_point), plane_normal) - offset;
        let db = dot(sub(b, plane_point), plane_normal) - offset;
        let inside_a = da <= 1.0e-9;
        let inside_b = db <= 1.0e-9;
        if inside_a {
            out.push(a);
        }
        if inside_a != inside_b {
            let denom = da - db;
            if denom.abs() > 1.0e-14 {
                let t = (da / denom).clamp(0.0, 1.0);
                out.push(lerp(a, b, t));
            }
        }
    }
    out
}

/// Box (A) against capsule (B) when `flip` is false; when `flip` is true the
/// arguments describe capsule (first seven params) vs box (last three) swapped
/// so the returned normal still points from A to B.
#[allow(clippy::too_many_arguments)]
fn collide_box_capsule(
    box_pos: Vec3,
    box_rot: Quat,
    half: Vec3,
    cap_pos: Vec3,
    cap_rot: Quat,
    radius: f64,
    half_height: f64,
    flip: bool,
) -> Vec<ContactCandidate> {
    let (seg_a, seg_b) = capsule_segment(cap_pos, cap_rot, half_height);
    let inv = box_rot.conjugate();
    let local_a = inv.rotate(sub(seg_a, box_pos));
    let local_b = inv.rotate(sub(seg_b, box_pos));
    // Closest point on the local segment to the box: convex in t, so golden
    // section search converges to the global minimum.
    let dist_sq_to_box = |t: f64| -> f64 {
        let p = lerp(local_a, local_b, t);
        let c = [
            p[0].clamp(-half[0], half[0]),
            p[1].clamp(-half[1], half[1]),
            p[2].clamp(-half[2], half[2]),
        ];
        length_sq(sub(p, c))
    };
    let mut lo = 0.0_f64;
    let mut hi = 1.0_f64;
    for _ in 0..48 {
        let m1 = lo + (hi - lo) / 3.0;
        let m2 = hi - (hi - lo) / 3.0;
        if dist_sq_to_box(m1) <= dist_sq_to_box(m2) {
            hi = m2;
        } else {
            lo = m1;
        }
    }
    let t = (lo + hi) * 0.5;
    let local_p = lerp(local_a, local_b, t);
    let local_closest = [
        local_p[0].clamp(-half[0], half[0]),
        local_p[1].clamp(-half[1], half[1]),
        local_p[2].clamp(-half[2], half[2]),
    ];
    let diff = sub(local_p, local_closest);
    let dist_sq = length_sq(diff);
    let (local_normal_capsule_to_box, local_point, penetration) = if dist_sq > 1.0e-12 {
        if dist_sq >= radius * radius {
            return Vec::new();
        }
        let dist = dist_sq.sqrt();
        let dir = scale(diff, 1.0 / dist);
        // From capsule axis point towards the box surface: -dir.
        (neg(dir), local_closest, radius - dist)
    } else {
        // Segment point is inside the box: push out through the nearest face.
        let mut axis = 0;
        let mut best_gap = f64::INFINITY;
        for i in 0..3 {
            let gap = half[i] - local_p[i].abs();
            if gap < best_gap {
                best_gap = gap;
                axis = i;
            }
        }
        let mut out = [0.0; 3];
        out[axis] = if local_p[axis] >= 0.0 { 1.0 } else { -1.0 };
        let mut face = local_p;
        face[axis] = half[axis] * out[axis];
        (neg(out), face, radius + best_gap)
    };
    let normal_capsule_to_box = box_rot.rotate(local_normal_capsule_to_box);
    let point = add(box_pos, box_rot.rotate(local_point));
    // Default roles: A=box, B=capsule → normal = -(capsule→box) = box→capsule.
    let normal = if flip {
        normal_capsule_to_box
    } else {
        neg(normal_capsule_to_box)
    };
    vec![ContactCandidate {
        point,
        penetration,
        normal,
    }]
}
