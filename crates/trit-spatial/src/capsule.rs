//! `Capsule`, `Shape` and capsule distance helpers.
//!
//! Split out of `lib.rs` in round 107; same code, own module.

use super::*;

/// A vertical capsule, millimetres.
///
/// The segment runs along Y; `radius_mm` is the hemisphere radius and
/// `half_height_mm` is half the cylindrical part *without* the caps. A standing
/// player 900 mm tall with a 150 mm radius has `half_height_mm = 300`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Capsule {
    /// Hemisphere radius, millimetres.
    pub radius_mm: i64,
    /// Half the cylindrical section, excluding the two caps.
    pub half_height_mm: i64,
}

impl Capsule {
    /// A capsule with a positive radius and a non-negative segment half-length.
    pub fn new(radius_mm: i64, half_height_mm: i64) -> Self {
        assert!(radius_mm > 0, "capsule radius must be positive");
        assert!(
            half_height_mm >= 0,
            "capsule half height must be non-negative"
        );
        Self {
            radius_mm,
            half_height_mm,
        }
    }

    /// Bounding-box half extents.
    pub fn half_extents(&self) -> [i64; 3] {
        let half_y = self.half_height_mm + self.radius_mm;
        [self.radius_mm, half_y, self.radius_mm]
    }

    /// Whether this capsule touches an axis-aligned box at `center`.
    ///
    /// The capsule is the set of points within `radius` of its vertical
    /// segment, so the test is the distance between that segment and the box:
    /// per-axis gaps outside the box, zero when the segment is inside the
    /// slab. The AABBs overlapping is necessary but not sufficient — a box in
    /// the rounded corner can be inside the envelope and still clear the shape.
    pub fn overlaps_aabb(&self, center: [i64; 3], other: &Aabb) -> bool {
        let low_y = center[1] - self.half_height_mm;
        let high_y = center[1] + self.half_height_mm;
        let gap = |value: i64, min: i64, max: i64| -> i64 {
            if value < min {
                min - value
            } else if value > max {
                value - max
            } else {
                0
            }
        };
        let dx = gap(center[0], other.min[0], other.max[0]);
        let dz = gap(center[2], other.min[2], other.max[2]);
        let dy = if high_y < other.min[1] {
            other.min[1] - high_y
        } else if low_y > other.max[1] {
            low_y - other.max[1]
        } else {
            0
        };
        let (dx, dy, dz) = (dx as i128, dy as i128, dz as i128);
        let radius = self.radius_mm as i128;
        dx * dx + dy * dy + dz * dz <= radius * radius
    }

    /// Whether a point is inside this capsule at `center`.
    ///
    /// A point on the surface counts as inside, matching [`Ray::hit`]'s
    /// `t = 0` when the origin is on the shape.
    pub fn contains_point(&self, center: [i64; 3], point: [i64; 3]) -> bool {
        self.overlaps_aabb(center, &Aabb::new(point, point))
    }

    /// Whether this capsule at `center` overlaps another vertical capsule.
    ///
    /// Both are vertical segments with hemispherical caps, so the gap is the
    /// horizontal separation plus the vertical gap between the segments; the
    /// radii add. Surface contact counts as overlap.
    pub fn overlaps_capsule(
        &self,
        center: [i64; 3],
        other: &Capsule,
        other_center: [i64; 3],
    ) -> bool {
        let low_a = center[1] - self.half_height_mm;
        let high_a = center[1] + self.half_height_mm;
        let low_b = other_center[1] - other.half_height_mm;
        let high_b = other_center[1] + other.half_height_mm;
        let dy = if high_a < low_b {
            low_b - high_a
        } else if high_b < low_a {
            low_a - high_b
        } else {
            0
        };
        let dx = (center[0] - other_center[0]) as i128;
        let dy = dy as i128;
        let dz = (center[2] - other_center[2]) as i128;
        let reach = self.radius_mm as i128 + other.radius_mm as i128;
        dx * dx + dy * dy + dz * dz <= reach * reach
    }

    /// Distance along `ray` to the capsule's surface at `center`, or `None`.
    ///
    /// Exact for a vertical capsule: the side is a cylinder clipped to the
    /// segment's `y` range, the ends are hemispheres. An origin inside reports
    /// `0`, matching [`Ray::hit`] on an AABB.
    pub fn ray_hit(&self, center: [i64; 3], ray: &Ray) -> Option<f32> {
        let r = self.radius_mm as f32;
        let cx = center[0] as f32;
        let cy = center[1] as f32;
        let cz = center[2] as f32;
        let ox = ray.origin[0] as f32 - cx;
        let oy = ray.origin[1] as f32 - cy;
        let oz = ray.origin[2] as f32 - cz;
        let dx = ray.dir[0];
        let dy = ray.dir[1];
        let dz = ray.dir[2];
        let low = -(self.half_height_mm as f32);
        let high = self.half_height_mm as f32;
        if tiny_capsule_distance(ox, oy, oz, low, high) <= r {
            return Some(0.0);
        }
        let mut best: Option<f32> = None;
        let mut keep = |t: f32| {
            if t >= 0.0 && best.is_none_or(|best| t < best) {
                best = Some(t);
            }
        };
        // Cylindrical side: (ox + dx t)^2 + (oz + dz t)^2 = r^2.
        let a = dx * dx + dz * dz;
        if a > 1e-12 {
            let b = 2.0 * (ox * dx + oz * dz);
            let c = ox * ox + oz * oz - r * r;
            let disc = b * b - 4.0 * a * c;
            if disc >= 0.0 {
                let root = disc.sqrt();
                for t in [(-b - root) / (2.0 * a), (-b + root) / (2.0 * a)] {
                    let y = oy + dy * t;
                    if y >= low && y <= high {
                        keep(t);
                    }
                }
            }
        }
        // Spherical caps: only the half beyond the segment counts.
        let sphere_a = dx * dx + dy * dy + dz * dz;
        for (end, cap_low) in [(low, true), (high, false)] {
            let oy = oy - end;
            if sphere_a <= 1e-12 {
                continue;
            }
            let b = 2.0 * (ox * dx + oy * dy + oz * dz);
            let c = ox * ox + oy * oy + oz * oz - r * r;
            let disc = b * b - 4.0 * sphere_a * c;
            if disc < 0.0 {
                continue;
            }
            let root = disc.sqrt();
            for t in [
                (-b - root) / (2.0 * sphere_a),
                (-b + root) / (2.0 * sphere_a),
            ] {
                let y = oy + dy * t + end;
                if (cap_low && y <= low) || (!cap_low && y >= high) {
                    keep(t);
                }
            }
        }
        best
    }

    /// The capsule's axis-aligned bounding box at `center`.
    pub fn aabb(&self, center: [i64; 3]) -> Aabb {
        let half = self.half_extents();
        Aabb::new(
            [
                center[0] - half[0],
                center[1] - half[1],
                center[2] - half[2],
            ],
            [
                center[0] + half[0],
                center[1] + half[1],
                center[2] + half[2],
            ],
        )
    }
}

/// Distance from a point to the capsule's vertical segment, with the segment
/// given by its centre `y` offset and half height.
pub(super) fn tiny_capsule_distance(x: f32, y: f32, z: f32, low: f32, high: f32) -> f32 {
    let clamped = y.clamp(low, high);
    let dy = y - clamped;
    (x * x + dy * dy + z * z).sqrt()
}

/// The collision shape of a body.
///
/// `Box` is the original shape; `Capsule` is opt-in, so every existing body
/// keeps its old behaviour bit for bit. Both keep an AABB for broad phase,
/// rendering, triggers and the checker; only the narrow phase differs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Shape {
    /// Axis-aligned box.
    #[default]
    Box,
    /// Vertical capsule.
    Capsule(Capsule),
}

impl Shape {
    /// The capsule, if this is one.
    pub fn capsule(&self) -> Option<Capsule> {
        match self {
            Self::Capsule(capsule) => Some(*capsule),
            Self::Box => None,
        }
    }

    /// Whether this shape has a rounded narrow phase.
    pub fn is_capsule(&self) -> bool {
        matches!(self, Self::Capsule(_))
    }
}
