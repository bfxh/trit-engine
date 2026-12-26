//! `Ray` and swept-TOI helpers.
//!
//! Split out of `lib.rs` in round 107; same code, own module.

use super::*;

/// A ray in millimetre space.
#[derive(Clone, Copy, Debug)]
pub struct Ray {
    /// Start of the ray, millimetres.
    pub origin: [i64; 3],
    /// Direction; need not be unit length. `t` in [`Ray::hit`] is measured in
    /// these units, so a unit direction makes `t` millimetres.
    pub dir: [f32; 3],
}

impl Ray {
    /// Ray from `origin` towards `dir`.
    pub fn new(origin: [i64; 3], dir: [f32; 3]) -> Self {
        assert!(dir.iter().any(|&d| d != 0.0), "a ray needs a direction");
        Self { origin, dir }
    }

    /// Ray from `origin` through `target`, normalised so `t` is millimetres.
    pub fn through(origin: [i64; 3], target: [i64; 3]) -> Self {
        let d = [
            (target[0] - origin[0]) as f32,
            (target[1] - origin[1]) as f32,
            (target[2] - origin[2]) as f32,
        ];
        let length = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt();
        Self::new(origin, [d[0] / length, d[1] / length, d[2] / length])
    }

    /// Distance along `dir` to the first surface of `aabb`, or `None`.
    ///
    /// An origin inside the box reports `0`. Axis-aligned slab test: each axis
    /// gives an interval of `t` where the ray is inside the slab, and the hit is
    /// the intersection of the three with the ray's forward half-line.
    pub fn hit(&self, aabb: &Aabb) -> Option<f32> {
        self.hit_axis(aabb).map(|(t, _)| t)
    }

    /// [`Ray::hit`] plus the slab that set the entry time: the face the ray came
    /// through, as an axis index. `move_and_slide` needs it to know which
    /// component of the motion a wall just ate.
    pub fn hit_axis(&self, aabb: &Aabb) -> Option<(f32, usize)> {
        if self.dir == [0.0, 0.0, 0.0] {
            return None;
        }
        let mut enter = f32::NEG_INFINITY;
        let mut exit = f32::INFINITY;
        let mut axis = 0usize;
        for i in 0..3 {
            let d = self.dir[i];
            let origin = self.origin[i] as f32;
            let (lo, hi) = (aabb.min[i] as f32, aabb.max[i] as f32);
            if d == 0.0 {
                if origin < lo || origin > hi {
                    return None;
                }
                continue;
            }
            let inverse = 1.0 / d;
            let mut near = (lo - origin) * inverse;
            let mut far = (hi - origin) * inverse;
            if near > far {
                std::mem::swap(&mut near, &mut far);
            }
            if near > enter {
                enter = near;
                axis = i;
            }
            exit = exit.min(far);
        }
        let start = enter.max(0.0);
        (start <= exit).then_some((start, axis))
    }
}

/// Fraction of `delta` at which `a`, moving from where it is, first touches the
/// static `b`. `Some(0.0)` when they already overlap, `None` when the motion never
/// touches.
///
/// This is the test a per-tick overlap check cannot do: a 20 mm knife wall and a
/// body moving 60 mm per tick never overlap at either end of the tick, and only
/// the swept volume shows the crossing.
pub fn sweep_toi(a: &Aabb, delta: [i64; 3], b: &Aabb) -> Option<f32> {
    sweep_toi_axis(a, delta, b).map(|(t, _)| t)
}

/// [`sweep_toi`] plus the axis whose slab set the entry time.
///
/// The axis is the face `a` arrives through, so a caller that wants to keep a gap
/// can shorten only that component instead of all three.
pub fn sweep_toi_axis(a: &Aabb, delta: [i64; 3], b: &Aabb) -> Option<(f32, usize)> {
    // Minkowski sum: sweeping `a` against `b` is casting `a`'s centre against `b`
    // grown by `a`'s half extents.
    let grown = Aabb::new(
        [
            b.min[0] - a.half(0),
            b.min[1] - a.half(1),
            b.min[2] - a.half(2),
        ],
        [
            b.max[0] + a.half(0),
            b.max[1] + a.half(1),
            b.max[2] + a.half(2),
        ],
    );
    let centre = a.center();
    let ray = Ray {
        origin: centre,
        dir: [delta[0] as f32, delta[1] as f32, delta[2] as f32],
    };
    let (t, axis) = ray.hit_axis(&grown)?;
    (t <= 1.0).then_some((t, axis))
}
