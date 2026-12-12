//! **L1 · geometry and space** — boxes, grid, frustum, rays, sweep. Shared by both branches: the solver and the renderer may both use it, and it uses neither.
//!
//! Space, cheaply: axis-aligned boxes, a uniform grid that turns "every pair" into
//! "pairs that share a cell", and a conservative frustum test.
//!
//! The engine had none of this. `trit-check` compared every body with every other
//! body (O(n²), fine for eleven cubes, hopeless for a thousand props) and the
//! rasterizer projected every instance whether or not it could appear on screen.
//! Both are the same missing piece: a way to ask "which things are near this one"
//! without walking the whole list.
//!
//! Three answers live here, and they are deliberately different in strength:
//!
//! - [`Grid`] gives **candidates**: boxes that share at least one cell. Cheap, no
//!   false negatives, and plenty of false positives — the caller still runs an
//!   exact overlap test. One uniform cell size for everything is the price; a big
//!   box spanning many cells bloats every list it touches, which is why the cell
//!   size is a constructor argument rather than a constant.
//! - [`Frustum`] gives **a conservative yes/no** on visibility: it says "no" only
//!   when all eight corners are outside the *same* plane. A box that misses the
//!   frustum by straddling two planes can slip through as "visible" — that costs a
//!   draw call, never a hole in the picture. When the two goals conflict, this one
//!   errs toward drawing.
//! - `Aabb` operations are integer millimetres, matching the rest of the engine, so
//!   "did these two overlap" has one answer on every platform. The frustum test is
//!   `f32` because it starts from the same yaw/pitch/fov floats the renderer uses.
//!
//! Nothing here allocates per query except the returned vectors; the grid owns its
//! cells and is meant to be rebuilt when the set of bodies changes, not mutated per
//! frame. §5.29 has the measured numbers for both claims.

#![deny(missing_docs)]

use std::collections::{HashMap, HashSet};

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
fn tiny_capsule_distance(x: f32, y: f32, z: f32, low: f32, high: f32) -> f32 {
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

/// A uniform grid over integer millimetres: the coarse phase of "what is near what".
#[derive(Clone, Debug)]
pub struct Grid {
    cell_mm: i64,
    items: Vec<Aabb>,
    cells: HashMap<[i64; 3], Vec<u32>>,
    bounds: Option<Aabb>,
}

impl Grid {
    /// A grid whose cells are `cell_mm` on a side. Panics on a non-positive cell:
    /// zero would make every box share every cell, which is the O(n²) it replaces.
    pub fn new(cell_mm: i64) -> Self {
        assert!(cell_mm > 0, "cell size must be positive");
        Self {
            cell_mm,
            items: Vec::new(),
            cells: HashMap::new(),
            bounds: None,
        }
    }

    /// Cell edge in millimetres.
    pub fn cell_mm(&self) -> i64 {
        self.cell_mm
    }

    /// Insert a box and get the id used by [`Grid::pairs`] and [`Grid::query`].
    pub fn insert(&mut self, aabb: Aabb) -> u32 {
        let id = self.items.len() as u32;
        for cell in self.cells_of(&aabb) {
            let bucket = self.cells.entry(cell).or_default();
            // Sorted insert keeps the candidate order stable between runs, which
            // matters when a report lists pairs.
            let at = bucket.partition_point(|&existing| existing < id);
            bucket.insert(at, id);
        }
        self.items.push(aabb);
        self.bounds = Some(match self.bounds {
            Some(known) => known.union(&aabb),
            None => aabb,
        });
        id
    }

    /// Empty the grid but keep its allocations.
    ///
    /// A streamed world rebuilds its broad phase every frame; reusing the hash map
    /// and the id list keeps that from turning into an allocator benchmark. Ids
    /// restart at 0, exactly as on a fresh grid.
    pub fn clear(&mut self) {
        // Keep the buckets: a streamed world refills the same cells every frame,
        // and dropping 4 000 small vectors per frame costs more than the hashing
        // does. If the grid wandered far more cells than it holds boxes, drop the
        // table instead of hoarding empty buckets forever.
        let keep = self.items.len().saturating_mul(2).max(256);
        if self.cells.len() > keep {
            self.cells.clear();
        } else {
            for bucket in self.cells.values_mut() {
                bucket.clear();
            }
        }
        self.items.clear();
        self.bounds = None;
    }

    /// Number of boxes inserted.
    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// True when nothing was inserted.
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Box containing everything inserted, or `None` on an empty grid.
    pub fn bounds(&self) -> Option<Aabb> {
        self.bounds
    }

    /// How many cells hold at least one box.
    pub fn occupied_cells(&self) -> usize {
        self.cells
            .values()
            .filter(|bucket| !bucket.is_empty())
            .count()
    }

    /// Candidate pairs: boxes that share a cell, `(a, b)` with `a < b`, sorted.
    ///
    /// Candidates are not overlaps. A pair that shares a cell but not volume is
    /// still returned, and the caller decides — that is what "broad phase" means.
    pub fn pairs(&self) -> Vec<(u32, u32)> {
        let mut seen = HashSet::new();
        for bucket in self.cells.values() {
            for (offset, &a) in bucket.iter().enumerate() {
                for &b in &bucket[offset + 1..] {
                    seen.insert((a, b));
                }
            }
        }
        let mut pairs: Vec<(u32, u32)> = seen.into_iter().collect();
        pairs.sort_unstable();
        pairs
    }

    /// Candidate pairs that also overlap exactly, sorted. The short answer for
    /// callers that do not need their own narrow phase.
    pub fn overlapping_pairs(&self) -> Vec<(u32, u32)> {
        self.pairs()
            .into_iter()
            .filter(|&(a, b)| self.items[a as usize].overlaps(&self.items[b as usize]))
            .collect()
    }

    /// Ids whose box may intersect `query`, in ascending id order.
    pub fn query(&self, query: Aabb) -> Vec<u32> {
        let mut hits = Vec::new();
        self.query_into(query, &mut hits);
        hits
    }

    /// [`Grid::query`] into a caller-owned buffer: no allocation per call.
    ///
    /// Moving a thousand bodies per frame is a thousand queries per frame; a
    /// fresh `Vec` (and the dedup set behind it) each time is most of the cost.
    pub fn query_into(&self, query: Aabb, hits: &mut Vec<u32>) {
        hits.clear();
        let (lo, hi) = self.cell_range(&query);
        for x in lo[0]..=hi[0] {
            for y in lo[1]..=hi[1] {
                for z in lo[2]..=hi[2] {
                    if let Some(bucket) = self.cells.get(&[x, y, z]) {
                        for &id in bucket {
                            if self.items[id as usize].overlaps(&query) {
                                hits.push(id);
                            }
                        }
                    }
                }
            }
        }
        hits.sort_unstable();
        hits.dedup();
    }

    /// The box that was inserted under `id`.
    pub fn get(&self, id: u32) -> Option<Aabb> {
        self.items.get(id as usize).copied()
    }

    /// Cells a box touches; a box that is a single point still occupies one.
    fn cell_range(&self, aabb: &Aabb) -> ([i64; 3], [i64; 3]) {
        let lo = [
            aabb.min[0].div_euclid(self.cell_mm),
            aabb.min[1].div_euclid(self.cell_mm),
            aabb.min[2].div_euclid(self.cell_mm),
        ];
        let hi = [
            aabb.max[0].div_euclid(self.cell_mm),
            aabb.max[1].div_euclid(self.cell_mm),
            aabb.max[2].div_euclid(self.cell_mm),
        ];
        (lo, hi)
    }

    fn cells_of(&self, aabb: &Aabb) -> Vec<[i64; 3]> {
        let (lo, hi) = self.cell_range(aabb);
        let mut cells = Vec::new();
        for x in lo[0]..=hi[0] {
            for y in lo[1]..=hi[1] {
                for z in lo[2]..=hi[2] {
                    cells.push([x, y, z]);
                }
            }
        }
        cells
    }

    /// Nearest box along `ray` within `max_t`, as `(id, t)` with `t` in the same
    /// units as `ray.dir` (millimetres for a unit direction).
    ///
    /// Walks the cells the ray crosses (3D DDA) and stops as soon as the nearest
    /// hit is closer than the exit of the current cell, so a long ray in an empty
    /// level costs the number of cells it crosses, not the number of boxes.
    pub fn raycast(&self, ray: &Ray, max_t: f32) -> Option<(u32, f32)> {
        let cell_mm = self.cell_mm as f32;
        let origin = [
            ray.origin[0] as f32,
            ray.origin[1] as f32,
            ray.origin[2] as f32,
        ];
        let bounds = self.bounds?;
        // Clip to the grid: a ray that starts outside it (a shot from a camera
        // far above the level, a line of sight from another room) must still
        // enter the DDA at the boundary instead of breaking on the first cell.
        let mut enter = f32::NEG_INFINITY;
        let mut exit = f32::INFINITY;
        for axis in 0..3 {
            let d = ray.dir[axis];
            if d == 0.0 {
                if origin[axis] < bounds.min[axis] as f32 || origin[axis] > bounds.max[axis] as f32
                {
                    return None;
                }
                continue;
            }
            let inverse = 1.0 / d;
            let mut near = (bounds.min[axis] as f32 - origin[axis]) * inverse;
            let mut far = (bounds.max[axis] as f32 - origin[axis]) * inverse;
            if near > far {
                std::mem::swap(&mut near, &mut far);
            }
            enter = enter.max(near);
            exit = exit.min(far);
        }
        if enter > exit || exit < 0.0 || enter > max_t {
            return None;
        }
        let start_t = enter.max(0.0);
        let entry = [
            origin[0] + ray.dir[0] * start_t,
            origin[1] + ray.dir[1] * start_t,
            origin[2] + ray.dir[2] * start_t,
        ];
        let mut cell = [
            (entry[0] / cell_mm).floor() as i64,
            (entry[1] / cell_mm).floor() as i64,
            (entry[2] / cell_mm).floor() as i64,
        ];
        let mut step = [0i64; 3];
        let mut t_max = [f32::INFINITY; 3];
        let mut t_delta = [f32::INFINITY; 3];
        for axis in 0..3 {
            let d = ray.dir[axis];
            if d == 0.0 {
                continue;
            }
            step[axis] = if d > 0.0 { 1 } else { -1 };
            let boundary = if d > 0.0 {
                (cell[axis] + 1) as f32 * cell_mm
            } else {
                cell[axis] as f32 * cell_mm
            };
            t_max[axis] = (boundary - origin[axis]) / d;
            t_delta[axis] = cell_mm / d.abs();
        }

        let lo_cell = [
            bounds.min[0].div_euclid(self.cell_mm),
            bounds.min[1].div_euclid(self.cell_mm),
            bounds.min[2].div_euclid(self.cell_mm),
        ];
        let hi_cell = [
            bounds.max[0].div_euclid(self.cell_mm),
            bounds.max[1].div_euclid(self.cell_mm),
            bounds.max[2].div_euclid(self.cell_mm),
        ];

        let mut best: Option<(u32, f32)> = None;
        // A ray longer than the grid is not worth walking box by box; the cap is
        // large enough for any level this engine will hold.
        for _ in 0..1_000_000 {
            if let Some(bucket) = self.cells.get(&cell) {
                for &id in bucket {
                    if let Some(t) = ray.hit(&self.items[id as usize]) {
                        if t <= max_t && best.is_none_or(|(_, best_t)| t < best_t) {
                            best = Some((id, t));
                        }
                    }
                }
            }
            let exit = t_max[0].min(t_max[1]).min(t_max[2]);
            if exit > max_t || !exit.is_finite() {
                break;
            }
            if best.is_some_and(|(_, best_t)| best_t <= exit) {
                break;
            }
            if (0..3).any(|axis| cell[axis] < lo_cell[axis] || cell[axis] > hi_cell[axis]) {
                break;
            }
            // Step across the nearest cell boundary. Ties go to x, then y, then z,
            // which is arbitrary but deterministic.
            let axis = if t_max[0] <= t_max[1] && t_max[0] <= t_max[2] {
                0
            } else if t_max[1] <= t_max[2] {
                1
            } else {
                2
            };
            cell[axis] += step[axis];
            t_max[axis] += t_delta[axis];
        }
        best
    }
}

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

/// A conservative view test: says "no" only when the box is certainly invisible.
#[derive(Clone, Copy, Debug)]
pub struct Frustum {
    eye_m: [f32; 3],
    right: [f32; 3],
    up: [f32; 3],
    fwd: [f32; 3],
    tan_x: f32,
    tan_y: f32,
    near_m: f32,
    far_m: f32,
}

impl Frustum {
    /// Build from the same parameters the rasterizer uses.
    ///
    /// `yaw_deg = 0` looks along +z, `+90` along +x; `fov_y_deg` is the vertical
    /// field of view; `aspect` is width/height.
    pub fn new(
        eye_m: [f32; 3],
        yaw_deg: f32,
        pitch_deg: f32,
        fov_y_deg: f32,
        aspect: f32,
        near_m: f32,
        far_m: f32,
    ) -> Self {
        let (right, up, fwd) = basis(yaw_deg, pitch_deg);
        let tan_y = (fov_y_deg * std::f32::consts::PI / 360.0).tan();
        Self {
            eye_m,
            right,
            up,
            fwd,
            tan_x: tan_y * aspect,
            tan_y,
            near_m,
            far_m,
        }
    }

    /// Same, for geometry that is already relative to the eye.
    pub fn at_origin(
        yaw_deg: f32,
        pitch_deg: f32,
        fov_y_deg: f32,
        aspect: f32,
        near_m: f32,
        far_m: f32,
    ) -> Self {
        Self::new(
            [0.0; 3], yaw_deg, pitch_deg, fov_y_deg, aspect, near_m, far_m,
        )
    }

    /// Eye position.
    pub fn eye_m(&self) -> [f32; 3] {
        self.eye_m
    }

    /// Conservative visibility: `false` means "definitely not on screen".
    ///
    /// The box is rejected only if all eight corners are beyond the same boundary.
    /// A box hanging off a corner of the screen, outside both the left and near
    /// planes, is reported visible — one wasted draw, never a missing one.
    pub fn visible(&self, aabb: &AabbM) -> bool {
        let corners = aabb.corners();
        let mut outside_left = 0;
        let mut outside_right = 0;
        let mut outside_bottom = 0;
        let mut outside_top = 0;
        let mut outside_near = 0;
        let mut outside_far = 0;
        for corner in corners {
            let p = [
                corner[0] - self.eye_m[0],
                corner[1] - self.eye_m[1],
                corner[2] - self.eye_m[2],
            ];
            let x = dot(p, self.right);
            let y = dot(p, self.up);
            let z = dot(p, self.fwd);
            if z <= self.near_m {
                outside_near += 1;
                continue;
            }
            if z >= self.far_m {
                outside_far += 1;
                continue;
            }
            if x > z * self.tan_x {
                outside_right += 1;
            } else if x < -z * self.tan_x {
                outside_left += 1;
            }
            if y > z * self.tan_y {
                outside_top += 1;
            } else if y < -z * self.tan_y {
                outside_bottom += 1;
            }
        }
        let outside = [
            outside_left,
            outside_right,
            outside_bottom,
            outside_top,
            outside_near,
            outside_far,
        ];
        !outside.contains(&8)
    }
}

/// Camera basis: yaw 0 looks along +z, +90 along +x. Same convention as the
/// rasterizer, and the same reason: yaw is measured from +z toward +x.
fn basis(yaw_deg: f32, pitch_deg: f32) -> ([f32; 3], [f32; 3], [f32; 3]) {
    let yaw = yaw_deg * std::f32::consts::PI / 180.0;
    let pitch = pitch_deg * std::f32::consts::PI / 180.0;
    let (sy, cy) = (yaw.sin(), yaw.cos());
    let (sp, cp) = (pitch.sin(), pitch.cos());
    let fwd = [sy * cp, sp, cy * cp];
    // Same construction as the rasterizer's, so a cull test and a projection
    // never disagree about which way is right.
    let right = normalize([fwd[2], 0.0, -fwd[0]]);
    let up = [
        fwd[1] * right[2] - fwd[2] * right[1],
        fwd[2] * right[0] - fwd[0] * right[2],
        fwd[0] * right[1] - fwd[1] * right[0],
    ];
    (right, up, fwd)
}

fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn normalize(v: [f32; 3]) -> [f32; 3] {
    let length = dot(v, v).sqrt();
    if length > 0.0 {
        [v[0] / length, v[1] / length, v[2] / length]
    } else {
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Deterministic LCG, same generator the demo uses.
    struct Lcg(u64);

    impl Lcg {
        fn next(&mut self) -> u64 {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            self.0 >> 11
        }

        fn below(&mut self, span: i64) -> i64 {
            (self.next() % span as u64) as i64
        }
    }

    #[test]
    fn touching_boxes_do_not_overlap_but_intersecting_ones_do() {
        let a = Aabb::cube([0, 0, 0], 500);
        assert!(!a.overlaps(&Aabb::cube([1_000, 0, 0], 500)), "faces touch");
        assert!(a.overlaps(&Aabb::cube([999, 0, 0], 500)));
    }

    #[test]
    fn the_grid_finds_every_overlapping_pair_and_no_duplicates() {
        let boxes = [
            Aabb::cube([0, 0, 0], 500),
            Aabb::cube([900, 0, 0], 500),
            Aabb::cube([10_000, 0, 0], 500),
            Aabb::cube([10_400, 0, 0], 500),
            Aabb::cube([0, 900, 0], 500),
        ];
        let mut grid = Grid::new(2_000);
        for b in boxes {
            grid.insert(b);
        }
        let pairs = grid.overlapping_pairs();
        assert_eq!(pairs, vec![(0, 1), (0, 4), (1, 4), (2, 3)]);
        // Candidate list has no duplicates either.
        let candidates = grid.pairs();
        let mut deduped = candidates.clone();
        deduped.dedup();
        assert_eq!(candidates, deduped);
    }

    #[test]
    fn the_grid_never_misses_a_pair_that_the_naive_loop_finds() {
        // Deterministic scatter: a corner of the LCG is a fine stand-in for a
        // scene, and the point is the two answers must agree exactly.
        let mut state = 0x2545_F491_4F6C_DD1Du64;
        let mut next = || {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
            (state >> 33) as i64 % 40_000
        };
        let boxes: Vec<Aabb> = (0..200)
            .map(|_| Aabb::cube([next(), next(), next()], 600))
            .collect();
        let mut grid = Grid::new(3_000);
        for b in &boxes {
            grid.insert(*b);
        }
        let mut naive = Vec::new();
        for (i, a) in boxes.iter().enumerate() {
            for (j, b) in boxes.iter().enumerate().skip(i + 1) {
                if a.overlaps(b) {
                    naive.push((i as u32, j as u32));
                }
            }
        }
        assert_eq!(grid.overlapping_pairs(), naive);
    }

    #[test]
    fn a_query_returns_only_boxes_it_touches() {
        let mut grid = Grid::new(1_000);
        let far = grid.insert(Aabb::cube([50_000, 0, 0], 500));
        let near = grid.insert(Aabb::cube([0, 0, 0], 500));
        let hits = grid.query(Aabb::cube([100, 0, 0], 100));
        assert_eq!(hits, vec![near]);
        assert!(!hits.contains(&far));
    }

    #[test]
    fn a_box_in_front_is_visible_and_one_behind_is_not() {
        let frustum = Frustum::at_origin(0.0, 0.0, 60.0, 16.0 / 9.0, 0.15, 200.0);
        assert!(frustum.visible(&AabbM::cube([0.0, 0.0, 10.0], 1.0)));
        assert!(!frustum.visible(&AabbM::cube([0.0, 0.0, -10.0], 1.0)));
        assert!(!frustum.visible(&AabbM::cube([0.0, 0.0, 400.0], 1.0)));
    }

    #[test]
    fn a_box_just_outside_the_side_is_culled() {
        let frustum = Frustum::at_origin(0.0, 0.0, 60.0, 1.0, 0.15, 200.0);
        // At 10 m the half width is 10 * tan(30°) ≈ 5.77 m; put it at 30 m.
        assert!(frustum.visible(&AabbM::cube([5.0, 0.0, 10.0], 0.2)));
        assert!(!frustum.visible(&AabbM::cube([30.0, 0.0, 10.0], 0.2)));
    }

    #[test]
    fn a_box_straddling_two_planes_is_kept_not_culled() {
        // Diagonally off the corner: outside left *and* bottom, but no single
        // plane has all eight corners outside it. Conservative means keep.
        let frustum = Frustum::at_origin(0.0, 0.0, 60.0, 1.0, 0.15, 200.0);
        assert!(frustum.visible(&AabbM::cube([10.0, -10.0, 10.0], 8.0)));
    }

    #[test]
    fn a_ray_hits_the_near_face() {
        let box_ahead = Aabb::cube([0, 0, 1_000], 100);
        let ray = Ray::new([0, 0, 0], [0.0, 0.0, 1.0]);
        assert_eq!(ray.hit(&box_ahead), Some(900.0));

        let behind = Ray::new([0, 0, 0], [0.0, 0.0, -1.0]);
        assert_eq!(behind.hit(&box_ahead), None);
    }

    #[test]
    fn a_ray_that_misses_returns_none_and_an_inside_origin_returns_zero() {
        let box_ahead = Aabb::cube([0, 0, 1_000], 100);
        let beside = Ray::new([500, 0, 0], [0.0, 0.0, 1.0]);
        assert_eq!(beside.hit(&box_ahead), None);

        let inside = Ray::new([0, 0, 1_000], [0.0, 0.0, 1.0]);
        assert_eq!(inside.hit(&box_ahead), Some(0.0));
    }

    #[test]
    fn a_fast_body_crosses_a_thin_wall_between_two_ticks() {
        // 20 mm body, 200 mm of travel, 20 mm wall: at both ends of the tick the
        // body is clear of the wall, and only the swept volume sees the crossing.
        let body = Aabb::cube([0, 0, -100], 10);
        let wall = Aabb::new([-1_000, -1_000, 0], [1_000, 1_000, 20]);
        assert!(!body.overlaps(&wall));
        let moved = Aabb::cube([0, 0, 100], 10);
        assert!(!moved.overlaps(&wall));

        let toi = sweep_toi(&body, [0, 0, 200], &wall).expect("must hit the wall");
        assert!((toi - 0.45).abs() < 1e-4, "toi {toi}");

        let beside = sweep_toi(&Aabb::cube([5_000, 0, -100], 10), [0, 0, 200], &wall);
        assert_eq!(beside, None);
    }

    #[test]
    fn penetration_is_the_cheapest_axis_and_clear_resets_ids() {
        let a = Aabb::cube([0, 0, 0], 500);
        assert_eq!(a.penetration(&Aabb::cube([120, 0, 0], 500)), 880);
        assert_eq!(a.penetration(&Aabb::cube([1_000, 0, 0], 500)), 0);
        assert!(a.penetration(&Aabb::cube([2_000, 0, 0], 500)) < 0);

        let mut grid = Grid::new(2_000);
        grid.insert(Aabb::cube([0, 0, 0], 500));
        grid.insert(Aabb::cube([600, 0, 0], 500));
        let before = grid.overlapping_pairs();
        grid.clear();
        assert!(grid.is_empty());
        assert_eq!(grid.occupied_cells(), 0);
        assert_eq!(grid.bounds(), None);
        // Same scene rebuilt after a clear must give the same ids and pairs.
        let id = grid.insert(Aabb::cube([0, 0, 0], 500));
        assert_eq!(id, 0);
        grid.insert(Aabb::cube([600, 0, 0], 500));
        assert_eq!(grid.overlapping_pairs(), before);
    }

    #[test]
    fn the_grid_raycast_finds_the_same_nearest_box_as_testing_everything() {
        let mut rng = Lcg(0x1a2b_3c4d);
        let boxes: Vec<Aabb> = (0..500)
            .map(|_| {
                Aabb::cube(
                    [
                        rng.below(40_000) - 20_000,
                        rng.below(40_000) - 20_000,
                        rng.below(40_000) - 20_000,
                    ],
                    200 + rng.below(800),
                )
            })
            .collect();
        let mut grid = Grid::new(2_000);
        for &b in &boxes {
            grid.insert(b);
        }

        for _ in 0..40 {
            let origin = [
                rng.below(40_000) - 20_000,
                rng.below(40_000) - 20_000,
                rng.below(40_000) - 20_000,
            ];
            let target = [
                rng.below(40_000) - 20_000,
                rng.below(40_000) - 20_000,
                rng.below(40_000) - 20_000,
            ];
            let ray = Ray::through(origin, target);

            let brute = boxes
                .iter()
                .enumerate()
                .filter_map(|(id, b)| ray.hit(b).map(|t| (id as u32, t)))
                .min_by(|a, b| a.1.partial_cmp(&b.1).unwrap());
            let walked = grid.raycast(&ray, 1e9);
            match (brute, walked) {
                (None, None) => {}
                (Some((id, t)), Some((hit_id, hit_t))) => {
                    assert!((hit_t - t).abs() < 1e-2, "t {hit_t} vs {t}");
                    assert_eq!(hit_id, id);
                }
                (brute, walked) => panic!("brute {brute:?} vs grid {walked:?}"),
            }
        }
    }

    #[test]
    fn a_ray_from_outside_the_grid_still_enters_it() {
        let mut grid = Grid::new(1_000);
        let id = grid.insert(Aabb::cube([0, 0, 0], 500));

        let from_left = Ray::new([-5_000, 0, 0], [1.0, 0.0, 0.0]);
        let (hit, t) = grid.raycast(&from_left, 10_000.0).expect("enters the grid");
        assert_eq!(hit, id);
        assert!((t - 4_500.0).abs() < 1e-3, "t = {t}");

        // The same ray, but stopping before the box, must not hit.
        assert!(grid.raycast(&from_left, 4_000.0).is_none());
        // A ray that misses the grid entirely.
        let away = Ray::new([-5_000, 0, 0], [0.0, 1.0, 0.0]);
        assert!(grid.raycast(&away, 10_000.0).is_none());
    }

    #[test]
    fn yaw_rotates_what_is_visible() {
        // 45° off the forward axis: outside a 60° cone (half angle 30°), inside
        // once the camera turns to face it.
        let diagonal = AabbM::cube([30.0, 0.0, 30.0], 0.5);
        assert!(!Frustum::at_origin(0.0, 0.0, 60.0, 1.0, 0.15, 200.0).visible(&diagonal));
        assert!(Frustum::at_origin(45.0, 0.0, 60.0, 1.0, 0.15, 200.0).visible(&diagonal));
    }
}
