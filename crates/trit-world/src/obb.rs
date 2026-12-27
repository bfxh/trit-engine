//! Integer oriented-box (OBB) narrow phase for the authoritative world.
//!
//! `trit-sim`'s swept slider works on axis-aligned envelopes. This module
//! resolves the remaining oriented-box overlap in the world layer: SAT over
//! the 15 face/edge axes in integer arithmetic (unit directions in
//! millionths), with a single contact point and depth in millimetres. The
//! solver in `world_solver/solver_obb.rs` turns those contacts into position
//! correction plus a normal impulse and angular impulse. An identity
//! orientation gives exactly the old axis-aligned answer.

use super::*;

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

/// OBB contact between a box body and an axis-aligned static box.
pub(crate) fn body_static_contact(body: &Body, wall: &StaticBox) -> Option<ObbContact> {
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
    box_box_obb_contact(
        center,
        IDENTITY_ORIENTATION_Q30,
        half,
        body.center_mm,
        body.orientation_q30,
        body.half_mm,
    )
}

/// OBB contact between two box bodies.
pub(crate) fn body_body_contact(a: &Body, b: &Body) -> Option<ObbContact> {
    if !matches!(a.shape, Shape::Box) || !matches!(b.shape, Shape::Box) {
        return None;
    }
    box_box_obb_contact(
        a.center_mm,
        a.orientation_q30,
        a.half_mm,
        b.center_mm,
        b.orientation_q30,
        b.half_mm,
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
    fn rotated_extents_bound_the_oriented_corner() {
        let axes = axes_millionths(turn_z_45());
        let extents = rotated_extents_mm([1_000, 1_000, 1_000], &axes);
        assert_eq!(extents, [1_415, 1_415, 1_000]);
        assert!(is_rotated(turn_z_45()));
        assert!(!is_rotated(IDENTITY_ORIENTATION_Q30));
    }
}
