//! Penetration-depth and swept-TOI helpers for capsules, boxes and pairs.
//!
//! Split out of `lib.rs` in round 107; same code, own module.

use super::*;

/// Overlap depth for a pair, using the rounded shape when either side is a
/// capsule. A positive number is millimetres of shared volume; zero means the
/// envelopes touch or are apart.
pub(super) fn pair_depth(a: &Body, b: &Body, a_box: &Aabb, b_box: &Aabb) -> i64 {
    match (a.shape, b.shape) {
        (Shape::Box, Shape::Box) => a_box.penetration(b_box),
        (Shape::Capsule(capsule), Shape::Box) => capsule_box_depth(a.center_mm, capsule, b_box),
        (Shape::Box, Shape::Capsule(capsule)) => capsule_box_depth(b.center_mm, capsule, a_box),
        (Shape::Capsule(a_capsule), Shape::Capsule(b_capsule)) => {
            capsule_capsule_depth(a.center_mm, a_capsule, b.center_mm, b_capsule)
        }
    }
}

/// [`pair_depth`] with explicit centres: the swept pass asks what the pair
/// looked like at the start of the tick, when both envelopes may have moved.
pub(super) fn pair_depth_at(a: &Body, a_center: Point, b: &Body, b_center: Point) -> i64 {
    let a_box = a.aabb_at(a_center);
    let b_box = b.aabb_at(b_center);
    match (a.shape, b.shape) {
        (Shape::Box, Shape::Box) => a_box.penetration(&b_box),
        (Shape::Capsule(capsule), Shape::Box) => capsule_box_depth(a_center, capsule, &b_box),
        (Shape::Box, Shape::Capsule(capsule)) => capsule_box_depth(b_center, capsule, &a_box),
        (Shape::Capsule(a_capsule), Shape::Capsule(b_capsule)) => {
            capsule_capsule_depth(a_center, a_capsule, b_center, b_capsule)
        }
    }
}

/// Overlap depth between one body and one piece of static geometry.
pub(super) fn body_static_depth(body: &Body, center: Point, geometry: &StaticBody) -> i64 {
    let geometry_center = geometry.aabb.center();
    let geometry_center = Point::new(geometry_center[0], geometry_center[1], geometry_center[2]);
    match (body.shape, geometry.shape) {
        (Shape::Box, Shape::Box) => body.aabb_at(center).penetration(&geometry.aabb),
        (Shape::Capsule(capsule), Shape::Box) => capsule_box_depth(center, capsule, &geometry.aabb),
        (Shape::Box, Shape::Capsule(capsule)) => {
            capsule_box_depth(geometry_center, capsule, &body.aabb_at(center))
        }
        (Shape::Capsule(body_capsule), Shape::Capsule(static_capsule)) => {
            capsule_capsule_depth(center, body_capsule, geometry_center, static_capsule)
        }
    }
}

/// Earliest crossing of a static box by a moving capsule, using the same
/// rounded distance as the overlap pass instead of the box envelope.
pub(super) fn swept_capsule_box_toi(
    prev: Point,
    delta: [i64; 3],
    capsule: Capsule,
    boxed: &Aabb,
) -> Option<f32> {
    let min = [
        boxed.min[0] as f64,
        boxed.min[1] as f64,
        boxed.min[2] as f64,
    ];
    let max = [
        boxed.max[0] as f64,
        boxed.max[1] as f64,
        boxed.max[2] as f64,
    ];
    let reach = capsule.radius_mm as f64;
    swept_distance_toi(prev, delta, |center| {
        capsule_box_axis_distance(center, capsule, min, max) - reach
    })
}

/// Earliest crossing of a static capsule by a moving box. The box moves; the
/// capsule stays at `capsule_center`.
pub(super) fn swept_box_capsule_toi(
    prev: Point,
    delta: [i64; 3],
    half_mm: [i64; 3],
    capsule_center: [f64; 3],
    capsule: Capsule,
) -> Option<f32> {
    let half = half_mm.map(|half| half.max(0) as f64);
    let reach = capsule.radius_mm as f64;
    swept_distance_toi(prev, delta, |center| {
        let min = [
            center[0] - half[0],
            center[1] - half[1],
            center[2] - half[2],
        ];
        let max = [
            center[0] + half[0],
            center[1] + half[1],
            center[2] + half[2],
        ];
        capsule_box_axis_distance(capsule_center, capsule, min, max) - reach
    })
}

/// Earliest crossing of a static capsule by a moving capsule.
pub(super) fn swept_capsule_capsule_toi(
    prev: Point,
    delta: [i64; 3],
    capsule: Capsule,
    other_center: [f64; 3],
    other: Capsule,
) -> Option<f32> {
    let reach = (capsule.radius_mm + other.radius_mm) as f64;
    swept_distance_toi(prev, delta, |center| {
        capsule_capsule_axis_distance(center, capsule, other_center, other) - reach
    })
}

/// Distance from a vertical capsule segment to an axis-aligned box, turned into
/// overlap depth. When the segment itself enters the box the distance is zero
/// and the reported depth is only the radius: the checker wants a signal and a
/// relative severity, not a minimum translation vector.
pub(super) fn capsule_box_depth(center: Point, capsule: Capsule, boxed: &Aabb) -> i64 {
    let bounds = [
        [
            boxed.min[0] as f64,
            boxed.min[1] as f64,
            boxed.min[2] as f64,
        ],
        [
            boxed.max[0] as f64,
            boxed.max[1] as f64,
            boxed.max[2] as f64,
        ],
    ];
    let distance = capsule_box_axis_distance(
        [center.x as f64, center.y as f64, center.z as f64],
        capsule,
        bounds[0],
        bounds[1],
    );
    depth_from(distance, capsule.radius_mm as f64)
}

/// Distance from the capsule's axis segment to a box. Subtracting the radius
/// turns it into overlap depth; the swept pass instead asks whether this
/// distance falls below the radius somewhere along the path.
pub(super) fn capsule_box_axis_distance(
    center: [f64; 3],
    capsule: Capsule,
    min: [f64; 3],
    max: [f64; 3],
) -> f64 {
    let dx = axis_gap_f64(center[0], min[0], max[0]);
    let dz = axis_gap_f64(center[2], min[2], max[2]);
    let low = center[1] - capsule.half_height_mm as f64;
    let high = center[1] + capsule.half_height_mm as f64;
    let dy = if high < min[1] {
        min[1] - high
    } else if low > max[1] {
        low - max[1]
    } else {
        0.0
    };
    (dx * dx + dy * dy + dz * dz).sqrt()
}

/// Two vertical capsules: horizontal axis distance plus the gap between their
/// cylinder segments, compared with the two radii.
pub(super) fn capsule_capsule_depth(
    a_center: Point,
    a: Capsule,
    b_center: Point,
    b: Capsule,
) -> i64 {
    let distance = capsule_capsule_axis_distance(
        [a_center.x as f64, a_center.y as f64, a_center.z as f64],
        a,
        [b_center.x as f64, b_center.y as f64, b_center.z as f64],
        b,
    );
    depth_from(distance, (a.radius_mm + b.radius_mm) as f64)
}

pub(super) fn capsule_capsule_axis_distance(
    a_center: [f64; 3],
    a: Capsule,
    b_center: [f64; 3],
    b: Capsule,
) -> f64 {
    let dx = a_center[0] - b_center[0];
    let dz = a_center[2] - b_center[2];
    let a_low = a_center[1] - a.half_height_mm as f64;
    let a_high = a_center[1] + a.half_height_mm as f64;
    let b_low = b_center[1] - b.half_height_mm as f64;
    let b_high = b_center[1] + b.half_height_mm as f64;
    let gap_y = (b_low - a_high).max(a_low - b_high).max(0.0);
    (dx * dx + dz * dz + gap_y * gap_y).sqrt()
}

pub(super) fn axis_gap_f64(value: f64, min: f64, max: f64) -> f64 {
    if value < min {
        min - value
    } else if value > max {
        value - max
    } else {
        0.0
    }
}

pub(super) fn depth_from(distance: f64, reach: f64) -> i64 {
    let depth = reach - distance;
    if depth <= 0.0 {
        0
    } else {
        depth.floor() as i64
    }
}

pub(super) fn center_delta(from: Point, to: Point) -> [i64; 3] {
    [to.x - from.x, to.y - from.y, to.z - from.z]
}

pub(super) fn length_sq(delta: [i64; 3]) -> i128 {
    delta[0] as i128 * delta[0] as i128
        + delta[1] as i128 * delta[1] as i128
        + delta[2] as i128 * delta[2] as i128
}

/// Time of impact for a moving body against another body.
///
/// Box-box keeps the exact slab sweep. Once either side is a capsule the
/// envelope sweep is too pessimistic at the rounded corners: it would call a
/// near miss a crossing. The rounded narrow phase is a distance function, so
/// the sweep asks when that distance first falls below the radius (or the sum
/// of radii) along the path. Box-box is left on `sweep_toi` because an exact
/// slab answer is both cheaper and less code.
pub(super) fn pair_sweep_toi(
    mover: &Body,
    prev: Point,
    delta: [i64; 3],
    other: &Body,
    other_prev: Point,
) -> Option<f32> {
    match (mover.shape, other.shape) {
        (Shape::Box, Shape::Box) => {
            sweep_toi(&mover.aabb_at(prev), delta, &other.aabb_at(other_prev))
        }
        (Shape::Capsule(capsule), Shape::Box) => {
            swept_capsule_box_toi(prev, delta, capsule, &other.aabb_at(other_prev))
        }
        (Shape::Box, Shape::Capsule(capsule)) => swept_box_capsule_toi(
            prev,
            delta,
            mover.half_mm,
            [
                other_prev.x as f64,
                other_prev.y as f64,
                other_prev.z as f64,
            ],
            capsule,
        ),
        (Shape::Capsule(a_capsule), Shape::Capsule(b_capsule)) => swept_capsule_capsule_toi(
            prev,
            delta,
            a_capsule,
            [
                other_prev.x as f64,
                other_prev.y as f64,
                other_prev.z as f64,
            ],
            b_capsule,
        ),
    }
}
