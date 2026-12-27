//! Integer oriented-box (OBB) narrow phase for the authoritative world.
//!
//! `trit-sim`'s swept slider works on axis-aligned envelopes. This module
//! resolves the remaining oriented-box overlap in the world layer: SAT over
//! the 15 face/edge axes in integer arithmetic (unit directions in
//! millionths), with reference-face clipping for face contacts (up to four
//! contact points) and clipped overlapping edges for edge contacts (up to two
//! points). The solver in `world_solver/solver_obb.rs` turns those contacts
//! into position correction plus a normal impulse and angular impulse. An
//! identity orientation gives exactly the old axis-aligned answer.

use super::*;

/// Solver-side contact skin (mm). The manifold SAT accepts pairs separated by
/// up to this gap so a rounded-up projection that leaves a sub-millimetre gap
/// does not drop the pair (and its warm-start cache) on the next tick.
pub(crate) const OBB_CONTACT_SKIN_MM: i64 = 2;

/// One OBB contact: `normal_millionths` is a unit vector pointing from box A
/// towards box B, `depth_mm` is the rounded-up penetration depth (zero when
/// the boxes only touch), and `point_mm` is the midpoint of the two support
/// points along the normal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ObbContact {
    /// Unit normal from A to B, scaled by 1_000_000.
    pub normal_millionths: [i64; 3],
    /// Penetration depth, rounded up to whole millimetres; zero means touch.
    pub depth_mm: i64,
    /// Contact point in zone millimetres.
    pub point_mm: [i64; 3],
}

const MILLION: i128 = 1_000_000;

/// Q30 orientation columns as three unit world-space axes in millionths.
pub(crate) fn axes_millionths(orientation_q30: [i32; 4]) -> [[i128; 3]; 3] {
    [
        unit(quat_rotate(orientation_q30, [MILLION, 0, 0])),
        unit(quat_rotate(orientation_q30, [0, MILLION, 0])),
        unit(quat_rotate(orientation_q30, [0, 0, MILLION])),
    ]
}

/// Whether `orientation_q30` turns the body away from the identity basis.
pub(crate) fn is_rotated(orientation_q30: [i32; 4]) -> bool {
    let [x, y, z, w] = orientation_q30;
    x != 0 || y != 0 || z != 0 || (w.abs() - QUAT_ONE).abs() > 2
}

/// Whether `body` is a box whose orientation is not the identity basis.
pub(crate) fn is_rotated_box(body: &Body) -> bool {
    matches!(body.shape, Shape::Box) && is_rotated(body.orientation_q30)
}

/// Half extents of the rotated box's bounding envelope in world millimetres,
/// rounded up so the broad-phase box always contains the oriented box.
pub(crate) fn rotated_extents_mm(half_mm: [i64; 3], axes: &[[i128; 3]; 3]) -> [i64; 3] {
    let mut extents = [0i64; 3];
    for (axis, extent) in extents.iter_mut().enumerate() {
        let mut reach = 0i128;
        for (column, &half) in half_mm.iter().enumerate() {
            reach += half.max(0) as i128 * axes[column][axis].abs();
        }
        *extent = ((reach + MILLION - 1) / MILLION) as i64;
    }
    extents
}

fn neg3(v: [i128; 3]) -> [i128; 3] {
    [-v[0], -v[1], -v[2]]
}

fn dot3(a: [i128; 3], b: [i128; 3]) -> i128 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross3(a: [i128; 3], b: [i128; 3]) -> [i128; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn unit(v: [i128; 3]) -> [i128; 3] {
    let norm_sq = dot3(v, v);
    if norm_sq == 0 {
        return [0; 3];
    }
    let norm = norm_sq.isqrt();
    if norm == 0 {
        return [0; 3];
    }
    [
        v[0] * MILLION / norm,
        v[1] * MILLION / norm,
        v[2] * MILLION / norm,
    ]
}

/// Projection radius of an oriented box along a unit axis, in mm * 1e6.
fn support_radius(half_mm: [i64; 3], axes: &[[i128; 3]; 3], axis: [i128; 3]) -> i128 {
    let mut radius = 0i128;
    for (column, &half) in half_mm.iter().enumerate() {
        radius += half.max(0) as i128 * dot3(axes[column], axis).abs() / MILLION;
    }
    radius
}

/// Support point of an oriented box along a unit direction, in millimetres.
fn support_point(
    center_mm: [i64; 3],
    half_mm: [i64; 3],
    axes: &[[i128; 3]; 3],
    direction: [i128; 3],
) -> [i128; 3] {
    let mut offset = [0i128; 3];
    for (column, &half) in half_mm.iter().enumerate() {
        let projection = dot3(axes[column], direction);
        if projection == 0 {
            continue;
        }
        let signed = if projection > 0 {
            half.max(0) as i128
        } else {
            -half.max(0) as i128
        };
        for axis in 0..3 {
            offset[axis] += axes[column][axis] * signed / MILLION;
        }
    }
    [
        center_mm[0] as i128 + offset[0],
        center_mm[1] as i128 + offset[1],
        center_mm[2] as i128 + offset[2],
    ]
}

/// Integer SAT between two oriented boxes. Returns the minimum-overlap axis
/// (normal from A to B), rounded-up depth and a support-point contact.
pub fn box_box_obb_contact(
    a_center_mm: [i64; 3],
    a_orientation_q30: [i32; 4],
    a_half_mm: [i64; 3],
    b_center_mm: [i64; 3],
    b_orientation_q30: [i32; 4],
    b_half_mm: [i64; 3],
) -> Option<ObbContact> {
    let axes_a = axes_millionths(a_orientation_q30);
    let axes_b = axes_millionths(b_orientation_q30);
    let delta = [
        b_center_mm[0] as i128 - a_center_mm[0] as i128,
        b_center_mm[1] as i128 - a_center_mm[1] as i128,
        b_center_mm[2] as i128 - a_center_mm[2] as i128,
    ];
    let mut best_overlap = i128::MAX;
    let mut best_normal = [0i128; 3];
    let mut consider = |axis: [i128; 3]| -> bool {
        let norm_sq = dot3(axis, axis);
        if norm_sq <= 1_000_000 {
            return true;
        }
        let normal = unit(axis);
        if normal == [0; 3] {
            return true;
        }
        let ra = support_radius(a_half_mm, &axes_a, normal);
        let rb = support_radius(b_half_mm, &axes_b, normal);
        let projection = dot3(delta, normal);
        let overlap = ra + rb - projection.abs();
        if overlap < 0 {
            return false;
        }
        if overlap < best_overlap {
            best_overlap = overlap;
            best_normal = if projection < 0 { neg3(normal) } else { normal };
        }
        true
    };
    for axis in axes_a {
        if !consider(axis) {
            return None;
        }
    }
    for axis in axes_b {
        if !consider(axis) {
            return None;
        }
    }
    for &ea in &axes_a {
        for &eb in &axes_b {
            if !consider(cross3(ea, eb)) {
                return None;
            }
        }
    }
    let normal = best_normal;
    if normal == [0; 3] {
        return None;
    }
    let depth_mm = if best_overlap <= 0 {
        0
    } else {
        ((best_overlap + MILLION - 1) / MILLION) as i64
    };
    // Contact point: midpoint between the support point of A facing B and the
    // support point of B facing A. For face-face contact this lands on the
    // shared face midpoint; for an edge/corner it lands on the edge midpoint.
    let point_a = support_point(a_center_mm, a_half_mm, &axes_a, normal);
    let point_b = support_point(b_center_mm, b_half_mm, &axes_b, neg3(normal));
    let point_mm = [
        ((point_a[0] + point_b[0]) / 2) as i64,
        ((point_a[1] + point_b[1]) / 2) as i64,
        ((point_a[2] + point_b[2]) / 2) as i64,
    ];
    Some(ObbContact {
        normal_millionths: [normal[0] as i64, normal[1] as i64, normal[2] as i64],
        depth_mm,
        point_mm,
    })
}

/// Up to four contact points sharing one SAT normal and penetration depth.
///
/// Face contacts come from clipping the incident face polygon against the four
/// side planes of the reference face; edge contacts clip the overlapping edge
/// span (two points for near-parallel edges, one closest point otherwise).
/// `points()` returns only the populated prefix.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ObbManifold {
    /// Unit normal from A to B, scaled by 1_000_000.
    pub normal_millionths: [i64; 3],
    /// Penetration depth, rounded up to whole millimetres; zero means touch.
    pub depth_mm: i64,
    /// Contact points in zone millimetres; only `point_count` entries are used.
    pub points: [[i64; 3]; 4],
    /// Number of populated points (`1..=4`).
    pub point_count: usize,
}

impl ObbManifold {
    /// The populated contact points, in deterministic deepest-first order.
    pub fn points(&self) -> &[[i64; 3]] {
        &self.points[..self.point_count.min(4)]
    }

    fn single(normal_millionths: [i64; 3], depth_mm: i64, point_mm: [i64; 3]) -> Self {
        Self {
            normal_millionths,
            depth_mm,
            points: [point_mm, [0; 3], [0; 3], [0; 3]],
            point_count: 1,
        }
    }
}

#[derive(Clone, Copy)]
enum SatFeature {
    FaceA(usize),
    FaceB(usize),
    Edge { edge_a: usize, edge_b: usize },
}

fn sub3(a: [i128; 3], b: [i128; 3]) -> [i128; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn scaled_point(point_mm: [i64; 3]) -> [i128; 3] {
    [
        point_mm[0] as i128 * MILLION,
        point_mm[1] as i128 * MILLION,
        point_mm[2] as i128 * MILLION,
    ]
}

fn axis_offset(axes: &[[i128; 3]; 3], column: usize, amount_mm: i128) -> [i128; 3] {
    [
        axes[column][0] * amount_mm,
        axes[column][1] * amount_mm,
        axes[column][2] * amount_mm,
    ]
}

fn round_scaled(value: i128) -> i64 {
    let rounded = if value >= 0 {
        (value + MILLION / 2) / MILLION
    } else {
        (value - MILLION / 2) / MILLION
    };
    rounded.clamp(i64::MIN as i128, i64::MAX as i128) as i64
}

fn support_midpoint_mm(
    a_center_mm: [i64; 3],
    a_half_mm: [i64; 3],
    axes_a: &[[i128; 3]; 3],
    b_center_mm: [i64; 3],
    b_half_mm: [i64; 3],
    axes_b: &[[i128; 3]; 3],
    normal: [i128; 3],
) -> [i64; 3] {
    let point_a = support_point(a_center_mm, a_half_mm, axes_a, normal);
    let point_b = support_point(b_center_mm, b_half_mm, axes_b, neg3(normal));
    [
        ((point_a[0] + point_b[0]) / 2) as i64,
        ((point_a[1] + point_b[1]) / 2) as i64,
        ((point_a[2] + point_b[2]) / 2) as i64,
    ]
}

/// Clip one convex polygon against the half-space
/// `dot(point - plane_point, plane_normal) / 1e12 <= half_mm` (points and
/// normals are both scaled by 1e6).
fn clip_polygon_plane(
    poly: Vec<[i128; 3]>,
    plane_point: [i128; 3],
    plane_normal: [i128; 3],
    half_mm: i128,
) -> Vec<[i128; 3]> {
    if poly.is_empty() {
        return poly;
    }
    // Points are millimetres scaled by 1e6; the normal is scaled by 1e6, so
    // the dot product is millimetres scaled by 1e12.
    let offset_scaled = half_mm * MILLION * MILLION;
    let mut out = Vec::with_capacity(poly.len() + 1);
    for i in 0..poly.len() {
        let a = poly[i];
        let b = poly[(i + 1) % poly.len()];
        let da = dot3(sub3(a, plane_point), plane_normal) - offset_scaled;
        let db = dot3(sub3(b, plane_point), plane_normal) - offset_scaled;
        let inside_a = da <= 0;
        let inside_b = db <= 0;
        if inside_a {
            out.push(a);
        }
        if inside_a != inside_b {
            let denom = da - db;
            if denom != 0 {
                out.push([
                    a[0] + (b[0] - a[0]) * da / denom,
                    a[1] + (b[1] - a[1]) * da / denom,
                    a[2] + (b[2] - a[2]) * da / denom,
                ]);
            }
        }
    }
    out
}

/// Reference-face clipping for a face-axis contact. `normal` points from A to
/// B; when `reference_is_b` the reference face belongs to B and its outward
/// normal is `-normal`.
#[allow(clippy::too_many_arguments)]
fn face_manifold(
    a_center_mm: [i64; 3],
    axes_a: &[[i128; 3]; 3],
    a_half_mm: [i64; 3],
    b_center_mm: [i64; 3],
    axes_b: &[[i128; 3]; 3],
    b_half_mm: [i64; 3],
    normal: [i128; 3],
    reference_is_b: bool,
    k: usize,
    depth_mm: i64,
    skin_mm: i64,
) -> Option<ObbManifold> {
    let (ref_center, ref_axes, ref_half, ref_normal, other_center, other_axes, other_half) =
        if reference_is_b {
            (
                b_center_mm,
                axes_b,
                b_half_mm,
                neg3(normal),
                a_center_mm,
                axes_a,
                a_half_mm,
            )
        } else {
            (
                a_center_mm,
                axes_a,
                a_half_mm,
                normal,
                b_center_mm,
                axes_b,
                b_half_mm,
            )
        };

    let sign = if dot3(ref_axes[k], ref_normal) >= 0 {
        1
    } else {
        -1
    };
    let face_center = {
        let base = scaled_point(ref_center);
        let offset = axis_offset(ref_axes, k, sign * ref_half[k].max(0) as i128);
        [
            base[0] + offset[0],
            base[1] + offset[1],
            base[2] + offset[2],
        ]
    };

    let u = (k + 1) % 3;
    let v = (k + 2) % 3;
    let side_u = ref_axes[u];
    let side_v = ref_axes[v];

    // Incident face on the other box: its face normal most anti-parallel to
    // the reference outward normal.
    let mut inc_k = 0usize;
    let mut inc_abs = -1i128;
    for (index, axis) in other_axes.iter().enumerate() {
        let d = dot3(*axis, ref_normal).abs();
        if d > inc_abs {
            inc_abs = d;
            inc_k = index;
        }
    }
    let inc_sign = if dot3(other_axes[inc_k], ref_normal) > 0 {
        -1
    } else {
        1
    };
    let inc_center = {
        let base = scaled_point(other_center);
        let offset = axis_offset(
            other_axes,
            inc_k,
            inc_sign * other_half[inc_k].max(0) as i128,
        );
        [
            base[0] + offset[0],
            base[1] + offset[1],
            base[2] + offset[2],
        ]
    };
    let iu = (inc_k + 1) % 3;
    let iv = (inc_k + 2) % 3;
    let eu = axis_offset(other_axes, iu, other_half[iu].max(0) as i128);
    let ev = axis_offset(other_axes, iv, other_half[iv].max(0) as i128);
    let corner = |su: i128, sv: i128| {
        [
            inc_center[0] + eu[0] * su + ev[0] * sv,
            inc_center[1] + eu[1] * su + ev[1] * sv,
            inc_center[2] + eu[2] * su + ev[2] * sv,
        ]
    };
    let mut poly = vec![corner(1, 1), corner(-1, 1), corner(-1, -1), corner(1, -1)];

    let half_u = ref_half[u].max(0) as i128;
    let half_v = ref_half[v].max(0) as i128;
    poly = clip_polygon_plane(poly, face_center, side_u, half_u);
    if poly.is_empty() {
        return None;
    }
    poly = clip_polygon_plane(poly, face_center, neg3(side_u), half_u);
    if poly.is_empty() {
        return None;
    }
    poly = clip_polygon_plane(poly, face_center, side_v, half_v);
    if poly.is_empty() {
        return None;
    }
    poly = clip_polygon_plane(poly, face_center, neg3(side_v), half_v);
    if poly.is_empty() {
        return None;
    }

    let skin_separation = i128::from(skin_mm.max(0)) * MILLION * MILLION;
    let mut contacts: Vec<(i128, [i64; 3])> = Vec::new();
    for point in poly {
        // Positive separation means the incident vertex lies in front of the
        // reference face; keep points behind it or within the contact skin.
        let separation = dot3(sub3(point, face_center), ref_normal);
        if separation > skin_separation {
            continue;
        }
        let point_mm = [
            round_scaled(point[0]),
            round_scaled(point[1]),
            round_scaled(point[2]),
        ];
        if contacts.iter().any(|(_, existing)| *existing == point_mm) {
            continue;
        }
        contacts.push((-separation, point_mm));
    }
    contacts.sort_by(|left, right| right.0.cmp(&left.0).then_with(|| left.1.cmp(&right.1)));
    contacts.truncate(4);
    if contacts.is_empty() {
        return None;
    }

    let normal_millionths = [normal[0] as i64, normal[1] as i64, normal[2] as i64];
    let mut manifold = ObbManifold::single(normal_millionths, depth_mm, contacts[0].1);
    manifold.point_count = contacts.len();
    for (slot, (_, point_mm)) in contacts.into_iter().enumerate() {
        manifold.points[slot] = point_mm;
    }
    Some(manifold)
}

fn add3(a: [i128; 3], b: [i128; 3]) -> [i128; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

fn midpoint3(a: [i128; 3], b: [i128; 3]) -> [i128; 3] {
    [(a[0] + b[0]) / 2, (a[1] + b[1]) / 2, (a[2] + b[2]) / 2]
}

fn round_scaled_point(point: [i128; 3]) -> [i64; 3] {
    [
        round_scaled(point[0]),
        round_scaled(point[1]),
        round_scaled(point[2]),
    ]
}

/// Support edge of a box along `direction`, parallel to box axis `edge_axis`.
/// Returns the two endpoints in millionths-of-a-millimetre coordinates.
fn support_edge_endpoints(
    center_mm: [i64; 3],
    half_mm: [i64; 3],
    axes: &[[i128; 3]; 3],
    edge_axis: usize,
    direction: [i128; 3],
) -> ([i128; 3], [i128; 3]) {
    let mut middle = scaled_point(center_mm);
    for column in 0..3 {
        if column == edge_axis {
            continue;
        }
        let sign = if dot3(axes[column], direction) >= 0 {
            1
        } else {
            -1
        };
        let offset = axis_offset(axes, column, sign * half_mm[column].max(0) as i128);
        middle = add3(middle, offset);
    }
    let half_edge = axis_offset(axes, edge_axis, half_mm[edge_axis].max(0) as i128);
    (sub3(middle, half_edge), add3(middle, half_edge))
}

fn point_on_segment_scaled(
    origin: [i128; 3],
    direction: [i128; 3],
    numerator: i128,
    denominator: i128,
) -> [i128; 3] {
    if denominator <= 0 {
        return origin;
    }
    [
        origin[0] + direction[0] * numerator / denominator,
        origin[1] + direction[1] * numerator / denominator,
        origin[2] + direction[2] * numerator / denominator,
    ]
}

fn clamp_ratio_to(numerator: i128, denominator: i128, max_len: i128) -> (i128, i128) {
    if denominator <= 0 || numerator <= 0 {
        (0, 1)
    } else if numerator >= max_len * denominator {
        (max_len, 1)
    } else {
        (numerator, denominator)
    }
}

/// Unit direction in millionths and segment length in millimetres for a
/// scaled edge vector. Normalising the edge keeps the closest-point algebra
/// in a small range (unit vectors in millionths, parameters in millimetres)
/// instead of squaring multi-metre scaled edge vectors into i128 overflow.
fn normalize_edge(direction: [i128; 3]) -> ([i128; 3], i128) {
    let length_sq = dot3(direction, direction);
    if length_sq <= 0 {
        return ([0; 3], 0);
    }
    let length = length_sq.isqrt();
    if length <= 0 {
        return ([0; 3], 0);
    }
    let length_mm = (length + MILLION / 2) / MILLION;
    (
        [
            direction[0] * MILLION / length,
            direction[1] * MILLION / length,
            direction[2] * MILLION / length,
        ],
        length_mm.max(1),
    )
}

fn closest_point_on_segment_scaled(
    point: [i128; 3],
    origin: [i128; 3],
    unit_direction: [i128; 3],
    norm_sq: i128,
    length_mm: i128,
) -> [i128; 3] {
    if norm_sq <= 0 || length_mm <= 0 {
        return origin;
    }
    let (num, den) = clamp_ratio_to(
        dot3(sub3(point, origin), unit_direction),
        norm_sq,
        length_mm,
    );
    point_on_segment_scaled(origin, unit_direction, num, den)
}

fn closest_endpoint_midpoint(
    p0: [i128; 3],
    p1: [i128; 3],
    q0: [i128; 3],
    q1: [i128; 3],
) -> [i128; 3] {
    let mut best = (i128::MAX, midpoint3(p0, q0));
    for p in [p0, p1] {
        for q in [q0, q1] {
            let d = sub3(p, q);
            let dist_sq = dot3(d, d);
            if dist_sq < best.0 {
                best = (dist_sq, midpoint3(p, q));
            }
        }
    }
    best.1
}

/// Closest contact points between two finite edge segments. Non-parallel
/// edges meet at one closest-point midpoint; parallel/near-parallel edges
/// clip their overlapping span and return both endpoints (up to two points).
fn edge_edge_points_scaled(
    p0: [i128; 3],
    p1: [i128; 3],
    q0: [i128; 3],
    q1: [i128; 3],
) -> ([[i128; 3]; 2], usize) {
    let d1 = sub3(p1, p0);
    let d2 = sub3(q1, q0);
    let (unit1, len1) = normalize_edge(d1);
    let (unit2, len2) = normalize_edge(d2);
    if len1 <= 0 && len2 <= 0 {
        let point = midpoint3(p0, q0);
        return ([point, point], 1);
    }
    if len1 <= 0 {
        let q = closest_point_on_segment_scaled(p0, q0, unit2, dot3(unit2, unit2), len2);
        let point = midpoint3(p0, q);
        return ([point, point], 1);
    }
    if len2 <= 0 {
        let p = closest_point_on_segment_scaled(q0, p0, unit1, dot3(unit1, unit1), len1);
        let point = midpoint3(p, q0);
        return ([point, point], 1);
    }
    let a = dot3(unit1, unit1);
    let b = dot3(unit1, unit2);
    let c = dot3(unit2, unit2);
    let w = sub3(p0, q0);
    let d = dot3(unit1, w);
    let e = dot3(unit2, w);
    let ac = a * c;
    let denom = ac - b * b;
    let near_parallel = denom <= 0 || denom <= ac / 1_000_000;
    if !near_parallel {
        let s_raw = b * e - c * d;
        let t_raw = a * e - b * d;
        let (s_num, s_den, t_num, t_den) = if s_raw <= 0 {
            let (tn, td) = clamp_ratio_to(e, c, len2);
            (0, 1, tn, td)
        } else if s_raw >= denom * len1 {
            let (tn, td) = clamp_ratio_to(e + b * len1, c, len2);
            (len1, 1, tn, td)
        } else if t_raw <= 0 {
            let (sn, sd) = clamp_ratio_to(-d, a, len1);
            (sn, sd, 0, 1)
        } else if t_raw >= denom * len2 {
            let (sn, sd) = clamp_ratio_to(b * len2 - d, a, len1);
            (sn, sd, len2, 1)
        } else {
            (s_raw, denom, t_raw, denom)
        };
        let p = point_on_segment_scaled(p0, unit1, s_num, s_den);
        let q = point_on_segment_scaled(q0, unit2, t_num, t_den);
        let point = midpoint3(p, q);
        return ([point, point], 1);
    }

    // Project Q onto P's span (parameterised in millimetres along `unit1`)
    // and clip to [0, len1].
    let u0 = dot3(sub3(q0, p0), unit1);
    let u1 = dot3(sub3(q1, p0), unit1);
    let lo = u0.min(u1).max(0);
    let hi = u0.max(u1).min(a * len1);
    if hi <= lo {
        let point = closest_endpoint_midpoint(p0, p1, q0, q1);
        return ([point, point], 1);
    }
    let p_lo = point_on_segment_scaled(p0, unit1, lo, a);
    let p_hi = point_on_segment_scaled(p0, unit1, hi, a);
    let q_lo = closest_point_on_segment_scaled(p_lo, q0, unit2, c, len2);
    let q_hi = closest_point_on_segment_scaled(p_hi, q0, unit2, c, len2);
    let first = midpoint3(p_lo, q_lo);
    let second = midpoint3(p_hi, q_hi);
    if first == second {
        return ([first, first], 1);
    }
    let mut ordered = [first, second];
    if ordered[1] < ordered[0] {
        ordered.swap(0, 1);
    }
    (ordered, 2)
}

#[allow(clippy::too_many_arguments)]
fn edge_manifold(
    a_center_mm: [i64; 3],
    axes_a: &[[i128; 3]; 3],
    a_half_mm: [i64; 3],
    b_center_mm: [i64; 3],
    axes_b: &[[i128; 3]; 3],
    b_half_mm: [i64; 3],
    normal_millionths: [i64; 3],
    depth_mm: i64,
    edge_a: usize,
    edge_b: usize,
) -> ObbManifold {
    let normal = normal_millionths.map(i128::from);
    let (p0, p1) = support_edge_endpoints(a_center_mm, a_half_mm, axes_a, edge_a, normal);
    let (q0, q1) = support_edge_endpoints(b_center_mm, b_half_mm, axes_b, edge_b, neg3(normal));
    let (points, count) = edge_edge_points_scaled(p0, p1, q0, q1);
    let first = round_scaled_point(points[0]);
    let mut manifold = ObbManifold::single(normal_millionths, depth_mm, first);
    if count == 2 {
        let second = round_scaled_point(points[1]);
        if second != first {
            manifold.points[1] = second;
            manifold.point_count = 2;
        }
    }
    manifold
}

/// Integer SAT between two oriented boxes returning an exact-overlap contact
/// manifold. Face axes clip the incident face against the reference face
/// sides (up to four points); an edge axis clips the overlapping edge span
/// (up to two points for near-parallel edges, otherwise one closest point).
pub fn box_box_obb_manifold(
    a_center_mm: [i64; 3],
    a_orientation_q30: [i32; 4],
    a_half_mm: [i64; 3],
    b_center_mm: [i64; 3],
    b_orientation_q30: [i32; 4],
    b_half_mm: [i64; 3],
) -> Option<ObbManifold> {
    box_box_obb_manifold_with_skin(
        a_center_mm,
        a_orientation_q30,
        a_half_mm,
        b_center_mm,
        b_orientation_q30,
        b_half_mm,
        0,
    )
}

/// Solver manifold SAT accepting pairs with a gap of up to `skin_mm`
/// millimetres. Non-overlapping skin contacts get `depth_mm = 0` and still
/// carry points so the velocity rows can stop an approaching body while the
/// warm-start cache survives the rounded-up projection.
#[allow(clippy::too_many_arguments)]
pub(crate) fn box_box_obb_manifold_with_skin(
    a_center_mm: [i64; 3],
    a_orientation_q30: [i32; 4],
    a_half_mm: [i64; 3],
    b_center_mm: [i64; 3],
    b_orientation_q30: [i32; 4],
    b_half_mm: [i64; 3],
    skin_mm: i64,
) -> Option<ObbManifold> {
    let axes_a = axes_millionths(a_orientation_q30);
    let axes_b = axes_millionths(b_orientation_q30);
    let delta = [
        b_center_mm[0] as i128 - a_center_mm[0] as i128,
        b_center_mm[1] as i128 - a_center_mm[1] as i128,
        b_center_mm[2] as i128 - a_center_mm[2] as i128,
    ];
    let skin_scaled = i128::from(skin_mm.max(0)) * MILLION;
    let mut best_overlap = i128::MAX;
    let mut best_score = i128::MAX;
    let mut best_normal = [0i128; 3];
    let mut best_feature = SatFeature::FaceA(0);
    let mut consider = |axis: [i128; 3], feature: SatFeature, edge: bool| -> bool {
        let norm_sq = dot3(axis, axis);
        if norm_sq <= 1_000_000 {
            return true;
        }
        let normal = unit(axis);
        if normal == [0; 3] {
            return true;
        }
        let ra = support_radius(a_half_mm, &axes_a, normal);
        let rb = support_radius(b_half_mm, &axes_b, normal);
        let projection = dot3(delta, normal);
        let overlap = ra + rb - projection.abs();
        if overlap < -skin_scaled {
            return false;
        }
        // Slightly prefer face axes on a tie so resting boxes keep a stable
        // clipped face manifold instead of flipping to an edge axis.
        let score = overlap + if edge { MILLION / 10 } else { 0 };
        if score < best_score {
            best_score = score;
            best_overlap = overlap;
            best_normal = if projection < 0 { neg3(normal) } else { normal };
            best_feature = feature;
        }
        true
    };
    for (index, axis) in axes_a.iter().enumerate() {
        if !consider(*axis, SatFeature::FaceA(index), false) {
            return None;
        }
    }
    for (index, axis) in axes_b.iter().enumerate() {
        if !consider(*axis, SatFeature::FaceB(index), false) {
            return None;
        }
    }
    for (edge_a, &ea) in axes_a.iter().enumerate() {
        for (edge_b, &eb) in axes_b.iter().enumerate() {
            if !consider(cross3(ea, eb), SatFeature::Edge { edge_a, edge_b }, true) {
                return None;
            }
        }
    }
    let normal = best_normal;
    if normal == [0; 3] {
        return None;
    }
    let depth_mm = if best_overlap <= 0 {
        0
    } else {
        ((best_overlap + MILLION - 1) / MILLION) as i64
    };
    let normal_millionths = [normal[0] as i64, normal[1] as i64, normal[2] as i64];
    match best_feature {
        SatFeature::Edge { edge_a, edge_b } => Some(edge_manifold(
            a_center_mm,
            &axes_a,
            a_half_mm,
            b_center_mm,
            &axes_b,
            b_half_mm,
            normal_millionths,
            depth_mm,
            edge_a,
            edge_b,
        )),
        SatFeature::FaceA(k) => face_manifold(
            a_center_mm,
            &axes_a,
            a_half_mm,
            b_center_mm,
            &axes_b,
            b_half_mm,
            normal,
            false,
            k,
            depth_mm,
            skin_mm,
        )
        .or_else(|| {
            let point_mm = support_midpoint_mm(
                a_center_mm,
                a_half_mm,
                &axes_a,
                b_center_mm,
                b_half_mm,
                &axes_b,
                normal,
            );
            Some(ObbManifold::single(normal_millionths, depth_mm, point_mm))
        }),
        SatFeature::FaceB(k) => face_manifold(
            a_center_mm,
            &axes_a,
            a_half_mm,
            b_center_mm,
            &axes_b,
            b_half_mm,
            normal,
            true,
            k,
            depth_mm,
            skin_mm,
        )
        .or_else(|| {
            let point_mm = support_midpoint_mm(
                a_center_mm,
                a_half_mm,
                &axes_a,
                b_center_mm,
                b_half_mm,
                &axes_b,
                normal,
            );
            Some(ObbManifold::single(normal_millionths, depth_mm, point_mm))
        }),
    }
}

/// One oriented box in the swept-SAT frame: centre, three unit world-space
/// axis columns (derived from a Q30 orientation) and non-negative half extents.
#[derive(Clone, Copy)]
pub(crate) struct SweptObb {
    center: [f64; 3],
    axes: [[f64; 3]; 3],
    half: [f64; 3],
}

/// Builds a swept-SAT box from integer millimetres and a Q30 orientation.
pub(crate) fn swept_obb_from_q30(
    center: [f64; 3],
    orientation_q30: [i32; 4],
    half: [f64; 3],
) -> SweptObb {
    let axes = axes_millionths(orientation_q30).map(|axis| {
        [
            axis[0] as f64 / 1_000_000.0,
            axis[1] as f64 / 1_000_000.0,
            axis[2] as f64 / 1_000_000.0,
        ]
    });
    SweptObb {
        center,
        axes,
        half: [half[0].max(0.0), half[1].max(0.0), half[2].max(0.0)],
    }
}

/// Earliest fraction `t` in `[0, limit]` at which box `a` moving by `delta`
/// touches box `b`, both with fixed arbitrary orientations.
///
/// The 15 SAT axes (three face normals of each box plus nine edge crosses)
/// stay fixed while one box translates, so every axis's separation constraint
/// is linear in `t`; the entry is the maximum of the per-axis lower bounds and
/// the exit the minimum of the upper bounds. Each box's reach along an axis is
/// the support radius `Σ half_i · |axis_i · n|`. That makes this an exact
/// swept separator for oriented boxes in translation, not a sampled or
/// envelope test.
pub(crate) fn swept_obb_toi(a: SweptObb, b: SweptObb, delta: [f64; 3], limit: f64) -> Option<f64> {
    if limit < 0.0 || !limit.is_finite() {
        return None;
    }
    let relative = [
        b.center[0] - a.center[0],
        b.center[1] - a.center[1],
        b.center[2] - a.center[2],
    ];
    let mut entry = 0.0_f64;
    let mut exit = limit;
    let mut test_axis = |axis: [f64; 3]| -> bool {
        let len_sq = axis[0] * axis[0] + axis[1] * axis[1] + axis[2] * axis[2];
        if len_sq <= 1.0e-20 {
            return true;
        }
        let inv = 1.0 / len_sq.sqrt();
        let n = [axis[0] * inv, axis[1] * inv, axis[2] * inv];
        let reach_a: f64 = a
            .axes
            .iter()
            .zip(a.half)
            .map(|(column, half)| {
                half * (column[0] * n[0] + column[1] * n[1] + column[2] * n[2]).abs()
            })
            .sum();
        let reach_b: f64 = b
            .axes
            .iter()
            .zip(b.half)
            .map(|(column, half)| {
                half * (column[0] * n[0] + column[1] * n[1] + column[2] * n[2]).abs()
            })
            .sum();
        let reach = reach_a + reach_b;
        let d0 = n[0] * relative[0] + n[1] * relative[1] + n[2] * relative[2];
        let dv = n[0] * delta[0] + n[1] * delta[1] + n[2] * delta[2];
        if dv.abs() <= 1.0e-12 {
            return d0.abs() <= reach + 1.0e-9;
        }
        let t1 = (d0 - reach) / dv;
        let t2 = (d0 + reach) / dv;
        let (lo, hi) = if t1 <= t2 { (t1, t2) } else { (t2, t1) };
        if lo > entry {
            entry = lo;
        }
        if hi < exit {
            exit = hi;
        }
        entry <= exit + 1.0e-9
    };
    for axis in a.axes {
        if !test_axis(axis) {
            return None;
        }
    }
    for axis in b.axes {
        if !test_axis(axis) {
            return None;
        }
    }
    for ea in a.axes {
        for eb in b.axes {
            let cross = [
                ea[1] * eb[2] - ea[2] * eb[1],
                ea[2] * eb[0] - ea[0] * eb[2],
                ea[0] * eb[1] - ea[1] * eb[0],
            ];
            let norm_sq = cross[0] * cross[0] + cross[1] * cross[1] + cross[2] * cross[2];
            if norm_sq <= 1.0e-6 {
                continue;
            }
            if !test_axis(cross) {
                return None;
            }
        }
    }
    let t = entry.max(0.0);
    (t <= exit + 1.0e-9 && t <= limit + 1.0e-9).then_some(t.min(limit))
}

/// Earliest fraction `t` in `[0, limit]` at which an axis-aligned box moving
/// by `delta` touches a static oriented box.
pub(crate) fn swept_aabb_obb_toi(
    a_center: [f64; 3],
    a_half: [f64; 3],
    delta: [f64; 3],
    b_center_mm: [i64; 3],
    b_orientation_q30: [i32; 4],
    b_half_mm: [i64; 3],
    limit: f64,
) -> Option<f64> {
    let a = swept_obb_from_q30(a_center, IDENTITY_ORIENTATION_Q30, a_half);
    let b = swept_obb_from_q30(
        [
            b_center_mm[0] as f64,
            b_center_mm[1] as f64,
            b_center_mm[2] as f64,
        ],
        b_orientation_q30,
        [
            b_half_mm[0].max(0) as f64,
            b_half_mm[1].max(0) as f64,
            b_half_mm[2].max(0) as f64,
        ],
    );
    swept_obb_toi(a, b, delta, limit)
}

/// OBB contact manifold between a box body and an axis-aligned static box.
pub(crate) fn body_static_manifold(body: &Body, wall: &StaticBox) -> Option<ObbManifold> {
    if !matches!(body.shape, Shape::Box) || !matches!(wall.shape(), Shape::Box) {
        return None;
    }
    let aabb = wall.aabb();
    let center = aabb.center();
    let min = aabb.min;
    let max = aabb.max;
    let half = [
        (max[0] - min[0]) / 2,
        (max[1] - min[1]) / 2,
        (max[2] - min[2]) / 2,
    ];
    box_box_obb_manifold_with_skin(
        center,
        IDENTITY_ORIENTATION_Q30,
        half,
        body.center_mm,
        body.orientation_q30,
        body.half_mm,
        OBB_CONTACT_SKIN_MM,
    )
}

/// OBB contact manifold between two box bodies.
pub(crate) fn body_body_manifold(a: &Body, b: &Body) -> Option<ObbManifold> {
    if !matches!(a.shape, Shape::Box) || !matches!(b.shape, Shape::Box) {
        return None;
    }
    box_box_obb_manifold_with_skin(
        a.center_mm,
        a.orientation_q30,
        a.half_mm,
        b.center_mm,
        b.orientation_q30,
        b.half_mm,
        OBB_CONTACT_SKIN_MM,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Quaternion for a 45-degree turn about +z (half-angle 22.5°).
    fn turn_z_45() -> [i32; 4] {
        let scale = QUAT_ONE as f64;
        let s = (std::f64::consts::FRAC_PI_8.sin() * scale).round() as i32;
        let c = (std::f64::consts::FRAC_PI_8.cos() * scale).round() as i32;
        [0, 0, s, c]
    }

    /// Quaternion for a 45-degree turn about +x (half-angle 22.5°).
    fn turn_x_45() -> [i32; 4] {
        let scale = QUAT_ONE as f64;
        let s = (std::f64::consts::FRAC_PI_8.sin() * scale).round() as i32;
        let c = (std::f64::consts::FRAC_PI_8.cos() * scale).round() as i32;
        [s, 0, 0, c]
    }

    #[test]
    fn rotated_box_sat_separates_corner_from_aabb_and_finds_overlap() {
        // A unit cube turned 45 degrees about z reaches sqrt(2) ~ 1.414 in x/y
        // instead of 1.0. A second axis-aligned cube with its near face at
        // x = 1.20 clears the rotated cube's AABB (1.414) but not its true
        // corner? The rotated cube's support along x is sqrt(2) = 1.414, so
        // x=1.20 overlaps; at x=1.50 it is clear.
        let q45 = turn_z_45();
        let a = box_box_obb_contact(
            [0, 0, 0],
            q45,
            [1_000, 1_000, 1_000],
            [2_200, 0, 0],
            IDENTITY_ORIENTATION_Q30,
            [1_000, 1_000, 1_000],
        );
        let hit = a.expect("rotated cube touches the box at x = 1.2");
        assert_eq!(hit.normal_millionths, [1_000_000, 0, 0]);
        // 1.414 + 1.0 - 2.2 = 0.214 -> 215 mm rounded up.
        assert!(
            (205..=225).contains(&hit.depth_mm),
            "depth {}",
            hit.depth_mm
        );

        let b = box_box_obb_contact(
            [0, 0, 0],
            q45,
            [1_000, 1_000, 1_000],
            [2_600, 0, 0],
            IDENTITY_ORIENTATION_Q30,
            [1_000, 1_000, 1_000],
        );
        assert!(b.is_none(), "at x = 2.6 the boxes are separated");
    }

    #[test]
    fn upright_boxes_match_the_axis_aligned_overlap() {
        let hit = box_box_obb_contact(
            [0, 0, 0],
            IDENTITY_ORIENTATION_Q30,
            [1_000, 1_000, 1_000],
            [1_500, 0, 0],
            IDENTITY_ORIENTATION_Q30,
            [1_000, 1_000, 1_000],
        )
        .expect("overlap");
        assert_eq!(hit.normal_millionths, [1_000_000, 0, 0]);
        assert_eq!(hit.depth_mm, 500);
        assert_eq!(hit.point_mm, [750, 0, 0]);
        // Touching faces are a zero-depth contact, not a separation.
        let touch = box_box_obb_contact(
            [0, 0, 0],
            IDENTITY_ORIENTATION_Q30,
            [1_000, 1_000, 1_000],
            [2_000, 0, 0],
            IDENTITY_ORIENTATION_Q30,
            [1_000, 1_000, 1_000],
        )
        .expect("touching");
        assert_eq!(touch.depth_mm, 0);
        // Any gap is a separation.
        assert!(box_box_obb_contact(
            [0, 0, 0],
            IDENTITY_ORIENTATION_Q30,
            [1_000, 1_000, 1_000],
            [2_001, 0, 0],
            IDENTITY_ORIENTATION_Q30,
            [1_000, 1_000, 1_000],
        )
        .is_none());
    }

    #[test]
    fn face_face_manifold_has_four_clipped_corners() {
        let manifold = box_box_obb_manifold(
            [0, 0, 0],
            IDENTITY_ORIENTATION_Q30,
            [1_000, 1_000, 1_000],
            [1_500, 0, 0],
            IDENTITY_ORIENTATION_Q30,
            [1_000, 1_000, 1_000],
        )
        .expect("overlapping upright boxes");
        assert_eq!(manifold.normal_millionths, [1_000_000, 0, 0]);
        assert_eq!(manifold.depth_mm, 500);
        assert_eq!(manifold.point_count, 4);
        let mut points: Vec<[i64; 3]> = manifold.points().to_vec();
        points.sort();
        assert_eq!(
            points,
            vec![
                [500, -1_000, -1_000],
                [500, -1_000, 1_000],
                [500, 1_000, -1_000],
                [500, 1_000, 1_000],
            ]
        );
    }

    #[test]
    fn diagonal_face_overlap_clips_to_reference_face_sides() {
        let manifold = box_box_obb_manifold(
            [0, 0, 0],
            IDENTITY_ORIENTATION_Q30,
            [1_000, 1_000, 1_000],
            [1_500, 1_500, 0],
            IDENTITY_ORIENTATION_Q30,
            [1_000, 1_000, 1_000],
        )
        .expect("overlapping diagonal faces");
        assert_eq!(manifold.normal_millionths, [1_000_000, 0, 0]);
        assert_eq!(manifold.depth_mm, 500);
        assert_eq!(manifold.point_count, 4);
        let mut ys: Vec<i64> = manifold.points().iter().map(|point| point[1]).collect();
        ys.sort();
        assert_eq!(ys, vec![500, 500, 1_000, 1_000]);
        assert!(manifold.points().iter().all(|point| point[0] == 500));
    }

    #[test]
    fn rotated_box_on_floor_gets_two_edge_contact_points() {
        let manifold = box_box_obb_manifold(
            [0, -250, 0],
            IDENTITY_ORIENTATION_Q30,
            [4_000, 250, 4_000],
            [0, 150, 0],
            turn_z_45(),
            [200, 100, 100],
        )
        .expect("rotated box edge penetrates the floor");
        assert_eq!(manifold.normal_millionths, [0, 1_000_000, 0]);
        assert_eq!(manifold.depth_mm, 63);
        assert_eq!(manifold.point_count, 2);
        let points = manifold.points();
        assert_eq!(points[0][0], points[1][0]);
        assert_eq!(points[0][1], points[1][1]);
        assert_eq!(points[0][2], -points[1][2]);
        assert!(points[0][2] < 0 && points[1][2] > 0);
    }

    #[test]
    fn skin_manifold_keeps_small_gap_and_rejects_gap_beyond_skin() {
        let a_half = [1_000, 1_000, 1_000];
        let b_half = [1_000, 1_000, 1_000];
        let a_center = [0, 0, 0];
        let b_gap_1 = [2_001, 0, 0];
        let b_gap_3 = [2_003, 0, 0];

        // The public exact-overlap API still treats any gap as separation.
        assert!(box_box_obb_manifold(
            a_center,
            IDENTITY_ORIENTATION_Q30,
            a_half,
            b_gap_1,
            IDENTITY_ORIENTATION_Q30,
            b_half,
        )
        .is_none());

        let skin = box_box_obb_manifold_with_skin(
            a_center,
            IDENTITY_ORIENTATION_Q30,
            a_half,
            b_gap_1,
            IDENTITY_ORIENTATION_Q30,
            b_half,
            OBB_CONTACT_SKIN_MM,
        )
        .expect("a 1 mm gap is inside the 2 mm contact skin");
        assert_eq!(skin.normal_millionths, [1_000_000, 0, 0]);
        assert_eq!(skin.depth_mm, 0);
        assert_eq!(skin.point_count, 4);
        assert!(skin.points().iter().all(|point| point[0] == 1_001));

        assert!(box_box_obb_manifold_with_skin(
            a_center,
            IDENTITY_ORIENTATION_Q30,
            a_half,
            b_gap_3,
            IDENTITY_ORIENTATION_Q30,
            b_half,
            OBB_CONTACT_SKIN_MM,
        )
        .is_none());
    }

    #[test]
    fn skew_edge_edges_meet_at_one_closest_point() {
        // A long box along x with a 45-degree yz cross-section and a long box
        // along z with a 45-degree xy cross-section cross on perpendicular
        // edges: the SAT axis is cross(x, z) = y, and the edges meet near
        // (0, 140, 0) at a single closest point.
        let manifold = box_box_obb_manifold(
            [0, 0, 0],
            turn_x_45(),
            [1_000, 100, 100],
            [0, 280, 0],
            turn_z_45(),
            [100, 100, 1_000],
        )
        .expect("perpendicular support edges overlap");
        assert_eq!(manifold.normal_millionths, [0, 1_000_000, 0]);
        assert_eq!(manifold.depth_mm, 3);
        assert_eq!(manifold.point_count, 1);
        let point = manifold.points()[0];
        assert_eq!(point[0], 0);
        assert!((138..=142).contains(&point[1]), "point {point:?}");
        assert_eq!(point[2], 0);

        // Direct segment test: crossing perpendicular segments return one
        // midpoint at the crossing, not two endpoints.
        let scale = 1_000_000i128;
        let (points, count) = edge_edge_points_scaled(
            [-1_000 * scale, 0, 0],
            [1_000 * scale, 0, 0],
            [0, -500 * scale, -1_000 * scale],
            [0, -500 * scale, 1_000 * scale],
        );
        assert_eq!(count, 1);
        assert_eq!(points[0], [0, -250 * scale, 0]);
    }

    #[test]
    fn parallel_edge_edges_return_overlapping_span_endpoints() {
        let scale = 1_000_000i128;
        let (points, count) = edge_edge_points_scaled(
            [-1_000 * scale, 0, 0],
            [1_000 * scale, 0, 0],
            [0, 100 * scale, 0],
            [2_000 * scale, 100 * scale, 0],
        );
        assert_eq!(count, 2);
        // P runs [-1000, 1000], Q runs [0, 2000]; the overlap is [0, 1000]
        // at the midpoint between the two parallel lines (y = 50).
        assert_eq!(points[0], [0, 50 * scale, 0]);
        assert_eq!(points[1], [1_000 * scale, 50 * scale, 0]);

        // A near-parallel second edge (1 mm offset over the 2 m length) still
        // takes the two-point overlap path instead of flipping to one point.
        let (near_points, near_count) = edge_edge_points_scaled(
            [-1_000 * scale, 0, 0],
            [1_000 * scale, 0, 0],
            [0, 100 * scale, 0],
            [2_000 * scale, 101 * scale, 0],
        );
        assert_eq!(near_count, 2);
        assert_eq!(near_points[0][0], 0);
        // The tilted second edge shifts its nearest point by at most the
        // 1 mm offset, so the clipped span end stays within 1 mm of x = 1000.
        assert!(
            (999_000_000..=1_000_000_000).contains(&near_points[1][0]),
            "near-parallel span end {:?}",
            near_points[1]
        );
    }

    #[test]
    fn rotated_extents_bound_the_oriented_corner() {
        let axes = axes_millionths(turn_z_45());
        let extents = rotated_extents_mm([1_000, 1_000, 1_000], &axes);
        assert_eq!(extents, [1_415, 1_415, 1_000]);
        assert!(is_rotated(turn_z_45()));
        assert!(!is_rotated(IDENTITY_ORIENTATION_Q30));
    }
}
