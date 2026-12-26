//! Uniform spatial `Grid`.

use super::*;

/// A uniform grid over integer millimetres: the coarse phase of "what is near what".
#[derive(Clone, Debug)]
pub struct Grid {
    pub(super) cell_mm: i64,
    pub(super) items: Vec<Aabb>,
    pub(super) cells: HashMap<[i64; 3], Vec<u32>>,
    pub(super) bounds: Option<Aabb>,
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

    /// Move box `id` to `aabb`, touching only the cells the old and new boxes
    /// occupy.
    ///
    /// Returns `true` when the stored box changed (and the grid was patched),
    /// `false` for an unknown id or an identical box. Cell buckets keep their
    /// sorted order, so query results are identical to a full rebuild.
    pub fn update(&mut self, id: u32, aabb: Aabb) -> bool {
        let Some(old) = self.items.get(id as usize).copied() else {
            return false;
        };
        if old == aabb {
            return false;
        }
        let old_cells = self.cells_of(&old);
        let new_cells = self.cells_of(&aabb);
        for cell in old_cells {
            if let Some(bucket) = self.cells.get_mut(&cell) {
                bucket.retain(|&existing| existing != id);
            }
        }
        for cell in new_cells {
            let bucket = self.cells.entry(cell).or_default();
            let at = bucket.partition_point(|&existing| existing < id);
            bucket.insert(at, id);
        }
        self.items[id as usize] = aabb;
        let touches_bounds = match self.bounds {
            None => true,
            Some(bounds) => {
                old.min[0] <= bounds.min[0]
                    || old.min[1] <= bounds.min[1]
                    || old.min[2] <= bounds.min[2]
                    || old.max[0] >= bounds.max[0]
                    || old.max[1] >= bounds.max[1]
                    || old.max[2] >= bounds.max[2]
            }
        };
        if touches_bounds {
            self.bounds = self
                .items
                .iter()
                .copied()
                .reduce(|left, right| left.union(&right));
        } else if let Some(bounds) = self.bounds.as_mut() {
            *bounds = bounds.union(&aabb);
        }
        true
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
    pub(super) fn cell_range(&self, aabb: &Aabb) -> ([i64; 3], [i64; 3]) {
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

    pub(super) fn cells_of(&self, aabb: &Aabb) -> Vec<[i64; 3]> {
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
