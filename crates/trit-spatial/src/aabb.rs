//! `Aabb` and camera-relative `AabbM`.
//!
//! Split out of `lib.rs` in round 107; same code, own module.

/// An axis-aligned box in integer millimetres, `min <= max` on every axis.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Aabb {
    /// Lower corner, millimetres.
    pub min: [i64; 3],
    /// Upper corner, millimetres.
    pub max: [i64; 3],
}

impl Aabb {
    /// Build from corners, normalising them so `min <= max` holds.
    pub fn new(a: [i64; 3], b: [i64; 3]) -> Self {
        Self {
            min: [a[0].min(b[0]), a[1].min(b[1]), a[2].min(b[2])],
            max: [a[0].max(b[0]), a[1].max(b[1]), a[2].max(b[2])],
        }
    }

    /// A cube around `center` with the same half extent on all axes.
    pub fn cube(center: [i64; 3], half_mm: i64) -> Self {
        Self {
            min: [
                center[0] - half_mm,
                center[1] - half_mm,
                center[2] - half_mm,
            ],
            max: [
                center[0] + half_mm,
                center[1] + half_mm,
                center[2] + half_mm,
            ],
        }
    }

    /// True when the two boxes share volume. Touching faces do not count.
    pub fn overlaps(&self, other: &Aabb) -> bool {
        (0..3).all(|axis| self.min[axis] < other.max[axis] && other.min[axis] < self.max[axis])
    }

    /// Overlap on the least-overlapping axis, allowing a gap of `eps_mm`.
    ///
    /// Positive depth means interpenetration, zero means flush, negative means a
    /// gap (down to `-eps_mm`). `None` means the boxes are further apart than
    /// `eps_mm` on at least one axis. [`Aabb::separation`] is the strict version:
    /// it stops at zero and cannot report "touching".
    pub fn contact(&self, other: &Aabb, eps_mm: i64) -> Option<(i64, usize)> {
        let mut best: Option<(i64, usize)> = None;
        for axis in 0..3 {
            let overlap = self.max[axis].min(other.max[axis]) - self.min[axis].max(other.min[axis]);
            if overlap < -eps_mm {
                return None;
            }
            if best.is_none_or(|(depth, _)| overlap < depth) {
                best = Some((overlap, axis));
            }
        }
        best
    }

    /// Box containing both.
    pub fn union(&self, other: &Aabb) -> Aabb {
        Aabb {
            min: [
                self.min[0].min(other.min[0]),
                self.min[1].min(other.min[1]),
                self.min[2].min(other.min[2]),
            ],
            max: [
                self.max[0].max(other.max[0]),
                self.max[1].max(other.max[1]),
                self.max[2].max(other.max[2]),
            ],
        }
    }

    /// Grow by `margin` on every side.
    pub fn expanded(&self, margin: i64) -> Aabb {
        Aabb {
            min: [
                self.min[0] - margin,
                self.min[1] - margin,
                self.min[2] - margin,
            ],
            max: [
                self.max[0] + margin,
                self.max[1] + margin,
                self.max[2] + margin,
            ],
        }
    }

    /// Centre point, rounded down.
    pub fn center(&self) -> [i64; 3] {
        [
            self.min[0] + (self.max[0] - self.min[0]) / 2,
            self.min[1] + (self.max[1] - self.min[1]) / 2,
            self.min[2] + (self.max[2] - self.min[2]) / 2,
        ]
    }

    /// Half extent on `axis`.
    pub fn half(&self, axis: usize) -> i64 {
        (self.max[axis] - self.min[axis]) / 2
    }

    /// The same box moved by `offset` millimetres.
    pub fn translated(&self, offset: [i64; 3]) -> Aabb {
        Aabb {
            min: [
                self.min[0] + offset[0],
                self.min[1] + offset[1],
                self.min[2] + offset[2],
            ],
            max: [
                self.max[0] + offset[0],
                self.max[1] + offset[1],
                self.max[2] + offset[2],
            ],
        }
    }

    /// How deep the two boxes overlap on their **cheapest** separation axis:
    /// `> 0` is the shortest distance they would have to move apart, `<= 0` means
    /// they do not share volume.
    ///
    /// Same number the scene checker reports as penetration depth, exposed here
    /// because a cross-scene sweep needs it too and duplicating the axis logic in
    /// two crates is how the two answers start to disagree.
    pub fn penetration(&self, other: &Aabb) -> i64 {
        let mut depth = i64::MAX;
        for axis in 0..3 {
            let overlap = self.max[axis].min(other.max[axis]) - self.min[axis].max(other.min[axis]);
            depth = depth.min(overlap);
        }
        depth
    }

    /// How far, and which way, to move this box to stop overlapping `other`.
    ///
    /// `(depth, axis, sign)`: move `depth` millimetres along `axis`, times `sign`.
    /// Picks the cheapest axis, the same one [`Aabb::penetration`] reports the
    /// depth of. `None` when the boxes only touch or are apart.
    pub fn separation(&self, other: &Aabb) -> Option<(i64, usize, i64)> {
        let mut best: Option<(i64, usize)> = None;
        for axis in 0..3 {
            let overlap = self.max[axis].min(other.max[axis]) - self.min[axis].max(other.min[axis]);
            if overlap <= 0 {
                return None;
            }
            if best.is_none_or(|(depth, _)| overlap < depth) {
                best = Some((overlap, axis));
            }
        }
        let (depth, axis) = best?;
        let sign = if self.center()[axis] <= other.center()[axis] {
            -1
        } else {
            1
        };
        Some((depth, axis, sign))
    }
}

/// A box in metres, the unit the view code works in.
#[derive(Clone, Copy, Debug)]
pub struct AabbM {
    /// Lower corner, metres.
    pub min: [f32; 3],
    /// Upper corner, metres.
    pub max: [f32; 3],
}

impl AabbM {
    /// Cube around `center` in metres.
    pub fn cube(center: [f32; 3], half_m: f32) -> Self {
        Self {
            min: [center[0] - half_m, center[1] - half_m, center[2] - half_m],
            max: [center[0] + half_m, center[1] + half_m, center[2] + half_m],
        }
    }

    /// Eight corners, in the order (x, y, z) bits from 0 to 7.
    pub fn corners(&self) -> [[f32; 3]; 8] {
        let mut corners = [[0.0; 3]; 8];
        for (index, corner) in corners.iter_mut().enumerate() {
            corner[0] = if index & 1 == 0 {
                self.min[0]
            } else {
                self.max[0]
            };
            corner[1] = if index & 2 == 0 {
                self.min[1]
            } else {
                self.max[1]
            };
            corner[2] = if index & 4 == 0 {
                self.min[2]
            } else {
                self.max[2]
            };
        }
        corners
    }
}
