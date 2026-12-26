//! Free geometry helpers: capsule distance/TOI, normal clamping and scaling.
//!
//! Split out of `sim.rs` in round 107; same code, own module.

use super::*;

/// Shorten one axis at `t`, then give back the skin so contact never becomes
/// overlap. Truncation, not rounding: rounding up would land inside the other box.
pub(super) fn center_f64(boxed: &Aabb) -> [f64; 3] {
    let center = boxed.center();
    [center[0] as f64, center[1] as f64, center[2] as f64]
}

pub(super) fn dominant_axis(normal: [f64; 3]) -> u8 {
    let mut axis = 0;
    for candidate in 1..3 {
        if normal[candidate].abs() > normal[axis].abs() {
            axis = candidate;
        }
    }
    axis as u8
}

pub(super) fn normal_mm(normal: [f64; 3]) -> [i64; 3] {
    [
        (normal[0] * 1_000.0).round() as i64,
        (normal[1] * 1_000.0).round() as i64,
        (normal[2] * 1_000.0).round() as i64,
    ]
}

pub(super) fn normal_shift(normal: [f64; 3], amount: i64) -> [i64; 3] {
    let mut shift = [0i64; 3];
    for axis in 0..3 {
        shift[axis] = (normal[axis] * amount as f64).round() as i64;
    }
    shift
}

/// Distance between two vertical capsules and the normal from `b` toward `a`.
///
/// Both segments run along Y, so the horizontal offset is constant and only the
/// vertical gap between the two segments varies. The surface distance subtracts
/// both radii. When the segments overlap completely the closest points are
/// ambiguous; the bounding boxes' least-penetration axis supplies a stable push
/// direction, matching what the depenetration pass needs.
pub(crate) fn capsule_capsule_distance(
    a_center: [f64; 3],
    a: Capsule,
    b_center: [f64; 3],
    b: Capsule,
) -> (f64, [f64; 3]) {
    let dx = a_center[0] - b_center[0];
    let dz = a_center[2] - b_center[2];
    let horizontal = (dx * dx + dz * dz).sqrt();
    let a_min = a_center[1] - a.half_height_mm as f64;
    let a_max = a_center[1] + a.half_height_mm as f64;
    let b_min = b_center[1] - b.half_height_mm as f64;
    let b_max = b_center[1] + b.half_height_mm as f64;
    let (vertical_gap, vertical_sign) = if a_max < b_min {
        // `a` is below `b`; the normal from `b` toward `a` points down.
        (b_min - a_max, -1.0)
    } else if b_max < a_min {
        // `a` is above `b`; the normal from `b` toward `a` points up.
        (a_min - b_max, 1.0)
    } else {
        (0.0, 1.0)
    };
    let segment_distance = (horizontal * horizontal + vertical_gap * vertical_gap).sqrt();
    let gap = segment_distance - a.radius_mm as f64 - b.radius_mm as f64;
    if segment_distance > 1.0e-9 {
        let normal = [
            dx / segment_distance,
            vertical_sign * vertical_gap / segment_distance,
            dz / segment_distance,
        ];
        (gap, normal)
    } else {
        let a_box = a.aabb([
            a_center[0].round() as i64,
            a_center[1].round() as i64,
            a_center[2].round() as i64,
        ]);
        let b_box = b.aabb([
            b_center[0].round() as i64,
            b_center[1].round() as i64,
            b_center[2].round() as i64,
        ]);
        let Some((_, axis, sign)) = a_box.separation(&b_box) else {
            return (gap, [0.0, 1.0, 0.0]);
        };
        let mut normal = [0.0; 3];
        normal[axis] = sign as f64;
        (gap, normal)
    }
}

pub(crate) fn capsule_capsule_toi(
    a_center: [f64; 3],
    a: Capsule,
    b_center: [f64; 3],
    b: Capsule,
    delta: [f64; 3],
) -> Option<(f64, [f64; 3])> {
    if delta == [0.0, 0.0, 0.0] {
        return None;
    }
    let mut t = 0.0f64;
    for _ in 0..24 {
        let at = [
            a_center[0] + delta[0] * t,
            a_center[1] + delta[1] * t,
            a_center[2] + delta[2] * t,
        ];
        let (gap, normal) = capsule_capsule_distance(at, a, b_center, b);
        let approach = delta[0] * normal[0] + delta[1] * normal[1] + delta[2] * normal[2];
        if gap <= SKIN_MM as f64 {
            if approach < -1.0e-9 {
                return Some((t, normal));
            }
            return None;
        }
        if approach >= -1.0e-9 {
            return None;
        }
        let dt = (gap - SKIN_MM as f64) / -approach;
        if dt <= 1.0e-9 {
            return Some((t, normal));
        }
        t += dt;
        if t >= 1.0 {
            return None;
        }
    }
    None
}

/// Signed gap between a capsule mover and a box mover, and the normal from the
/// box toward the capsule. `None` means this pair has no capsule side.
///
/// Positive is a gap, zero is flush, negative is overlap. This is the same
/// closest-point distance the static slider uses, so a capsule's body contact
/// is the same rounded shape as its wall contact.
pub(super) fn capsule_pair_distance(a: &Mover, b: &Mover) -> Option<(f64, [f64; 3])> {
    match (a.shape, b.shape) {
        (Shape::Capsule(capsule), Shape::Box) => {
            Some(capsule_box(center_f64(&a.body), capsule, &b.body))
        }
        (Shape::Box, Shape::Capsule(capsule)) => {
            let (distance, normal) = capsule_box(center_f64(&b.body), capsule, &a.body);
            // capsule_box points from a (the box) toward b (the capsule);
            // the pair contract points from b back toward a.
            Some((distance, [-normal[0], -normal[1], -normal[2]]))
        }
        (Shape::Capsule(a_capsule), Shape::Capsule(b_capsule)) => Some(capsule_capsule_distance(
            center_f64(&a.body),
            a_capsule,
            center_f64(&b.body),
            b_capsule,
        )),
        _ => None,
    }
}

/// Earliest time the capsule side reaches the box side, plus the normal that
/// pushes the capsule away from the box.
pub(super) fn capsule_pair_toi(a: &Mover, b: &Mover) -> Option<(f64, [f64; 3])> {
    match (a.shape, b.shape) {
        (Shape::Capsule(capsule), Shape::Box) => {
            let (gap, _) = capsule_box(center_f64(&a.prev), capsule, &b.prev);
            if gap < 0.0 {
                // Already inside: depenetration owns this, not the sweep.
                return None;
            }
            let rel = [
                (a.plan[0] - b.plan[0]) as f64,
                (a.plan[1] - b.plan[1]) as f64,
                (a.plan[2] - b.plan[2]) as f64,
            ];
            if rel == [0.0, 0.0, 0.0] {
                return None;
            }
            capsule_toi(center_f64(&a.prev), capsule, rel, &b.prev).filter(|(time, _)| *time < 1.0)
        }
        (Shape::Box, Shape::Capsule(capsule)) => {
            let (gap, _) = capsule_box(center_f64(&b.prev), capsule, &a.prev);
            if gap < 0.0 {
                return None;
            }
            let rel = [
                (b.plan[0] - a.plan[0]) as f64,
                (b.plan[1] - a.plan[1]) as f64,
                (b.plan[2] - a.plan[2]) as f64,
            ];
            if rel == [0.0, 0.0, 0.0] {
                return None;
            }
            capsule_toi(center_f64(&b.prev), capsule, rel, &a.prev)
                .filter(|(time, _)| *time < 1.0)
                .map(|(time, normal)| (time, [-normal[0], -normal[1], -normal[2]]))
        }
        (Shape::Capsule(a_capsule), Shape::Capsule(b_capsule)) => {
            let (gap, _) = capsule_capsule_distance(
                center_f64(&a.prev),
                a_capsule,
                center_f64(&b.prev),
                b_capsule,
            );
            if gap < 0.0 {
                return None;
            }
            let rel = [
                (a.plan[0] - b.plan[0]) as f64,
                (a.plan[1] - b.plan[1]) as f64,
                (a.plan[2] - b.plan[2]) as f64,
            ];
            if rel == [0.0, 0.0, 0.0] {
                return None;
            }
            capsule_capsule_toi(
                center_f64(&a.prev),
                a_capsule,
                center_f64(&b.prev),
                b_capsule,
                rel,
            )
            .filter(|(time, _)| *time < 1.0)
        }
        _ => None,
    }
}

pub(super) fn clamp_to_normal(delta: [i64; 3], t: f32, normal: [f64; 3]) -> [i64; 3] {
    // `t == 0` is a pair already touching: keep the tangential part of this
    // frame's request instead of freezing the mover against the surface.
    let factor = if t <= 0.0 { 1.0 } else { t as f64 };
    let mut out = [0i64; 3];
    for axis in 0..3 {
        out[axis] = (delta[axis] as f64 * factor).round() as i64;
    }
    let into = out[0] as f64 * normal[0] + out[1] as f64 * normal[1] + out[2] as f64 * normal[2];
    if into < 0.0 {
        // Remove the component that goes into the surface, then keep one skin
        // of clearance, exactly like the axis-aligned clamp does.
        for axis in 0..3 {
            out[axis] -= (normal[axis] * into).round() as i64;
            out[axis] += (normal[axis] * SKIN_MM as f64).round() as i64;
        }
    }
    out
}

pub(super) fn clamp_to(delta: [i64; 3], t: f32, face: usize) -> [i64; 3] {
    let mut out = [0i64; 3];
    for axis in 0..3 {
        let d = delta[axis];
        if d == 0 {
            continue;
        }
        let n = (d as f64 * t as f64) as i64;
        let n = if axis == face && n != 0 {
            n - d.signum() * SKIN_MM
        } else {
            n
        };
        out[axis] = if d > 0 { n.max(0) } else { n.min(0) };
    }
    out
}

/// `velocity * dt` in millimetres, rounded to nearest, through i128 so a fast
/// body over a long frame cannot wrap.
///
/// Rounding, not truncation, because the leftover matters: 120 Hz and 60 Hz must
/// cover the same distance over the same wall time, and truncating loses up to a
/// millimetre per step — 60 mm after one second at 120 mm/s. With rounding the
/// two rates agree exactly whenever the per-step distance is a whole millimetre.
pub(super) fn scale(velocity_mm_s: [i64; 3], dt_ns: u64) -> [i64; 3] {
    let dt = dt_ns as i128;
    let half = 500_000_000i128;
    let axis = |v: i64| {
        let n = v as i128 * dt;
        (if n >= 0 {
            (n + half) / 1_000_000_000
        } else {
            (n - half) / 1_000_000_000
        }) as i64
    };
    [
        axis(velocity_mm_s[0]),
        axis(velocity_mm_s[1]),
        axis(velocity_mm_s[2]),
    ]
}
