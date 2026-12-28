//! Voxelization, solid fill and geodesic graph helpers.
//!
//! The grid is a regular uniform lattice in world millimetres. Surface voxels
//! are marked by point-to-triangle distance; for watertight meshes a flood fill
//! from the grid border labels every non-surface voxel as exterior or interior,
//! and the solid domain is `surface || interior`. Open surfaces fall back to a
//! surface-only domain so auto-rigging still works on non-watertight meshes.

use std::collections::VecDeque;

use crate::error::RigError;
use crate::mesh::{dist_sq, point_triangle_dist_sq, Mesh};

/// Minimum supported voxel resolution per longest bounding-box axis.
pub const MIN_VOXEL_RESOLUTION: u32 = 8;
/// Maximum supported voxel resolution per longest bounding-box axis.
pub const MAX_VOXEL_RESOLUTION: u32 = 48;
/// Maximum number of cells in one voxel grid.
pub const MAX_VOXEL_CELLS: usize = 1_500_000;

/// 26-neighbour offsets with integer geodesic cost units (axis = 1000).
pub(crate) const NEIGHBOR_OFFSETS: [([i32; 3], u32); 26] = build_neighbor_table();

const fn build_neighbor_table() -> [([i32; 3], u32); 26] {
    let mut table = [([0i32; 3], 0u32); 26];
    let mut slot = 0usize;
    let mut dx = -1i32;
    while dx <= 1 {
        let mut dy = -1i32;
        while dy <= 1 {
            let mut dz = -1i32;
            while dz <= 1 {
                if !(dx == 0 && dy == 0 && dz == 0) {
                    let diag = (if dx != 0 { 1 } else { 0 })
                        + (if dy != 0 { 1 } else { 0 })
                        + (if dz != 0 { 1 } else { 0 });
                    let cost = match diag {
                        1 => 1_000,
                        2 => 1_414,
                        _ => 1_732,
                    };
                    table[slot] = ([dx, dy, dz], cost);
                    slot += 1;
                }
                dz += 1;
            }
            dy += 1;
        }
        dx += 1;
    }
    table
}

/// A regular voxel grid covering a padded mesh bounding box.
#[derive(Clone, Debug)]
pub struct VoxelGrid {
    /// Grid dimensions `[nx, ny, nz]`.
    pub dims: [usize; 3],
    /// World position of grid corner `(0, 0, 0)` in millimetres.
    pub origin: [f32; 3],
    /// Edge length of one voxel in millimetres.
    pub cell_mm: f32,
    /// `surface || interior` (or `surface` only for open meshes).
    pub solid: Vec<bool>,
    /// Watertight interior voxels (empty for open-surface fallback).
    pub interior: Vec<bool>,
    /// Voxels touched by the mesh surface.
    pub surface: Vec<bool>,
}

impl VoxelGrid {
    /// Number of cells in the grid.
    #[must_use]
    pub fn cell_count(&self) -> usize {
        self.solid.len()
    }

    /// Decodes a linear index into `[ix, iy, iz]`.
    #[must_use]
    pub fn coords(&self, index: usize) -> [usize; 3] {
        let x = index % self.dims[0];
        let yz = index / self.dims[0];
        let y = yz % self.dims[1];
        let z = yz / self.dims[1];
        [x, y, z]
    }

    /// World-space centre of a voxel in millimetres.
    #[must_use]
    pub fn center(&self, index: usize) -> [f32; 3] {
        let [x, y, z] = self.coords(index);
        [
            self.origin[0] + (x as f32 + 0.5) * self.cell_mm,
            self.origin[1] + (y as f32 + 0.5) * self.cell_mm,
            self.origin[2] + (z as f32 + 0.5) * self.cell_mm,
        ]
    }

    /// Iterates the up-to-26 solid neighbours of a voxel with cost units.
    pub(crate) fn for_each_neighbor(&self, index: usize, mut visit: impl FnMut(usize, u32)) {
        let [x, y, z] = self.coords(index);
        for &([dx, dy, dz], cost) in &NEIGHBOR_OFFSETS {
            let nx = x as isize + dx as isize;
            let ny = y as isize + dy as isize;
            let nz = z as isize + dz as isize;
            if nx < 0
                || ny < 0
                || nz < 0
                || nx >= self.dims[0] as isize
                || ny >= self.dims[1] as isize
                || nz >= self.dims[2] as isize
            {
                continue;
            }
            let neighbor = (nz as usize * self.dims[1] + ny as usize) * self.dims[0] + nx as usize;
            if self.solid[neighbor] {
                visit(neighbor, cost);
            }
        }
    }

    /// Returns the nearest solid voxel to a world point and its centre distance.
    #[must_use]
    pub(crate) fn nearest_solid(&self, point: [f32; 3]) -> Option<(usize, f32)> {
        let ix = ((point[0] - self.origin[0]) / self.cell_mm).floor() as isize;
        let iy = ((point[1] - self.origin[1]) / self.cell_mm).floor() as isize;
        let iz = ((point[2] - self.origin[2]) / self.cell_mm).floor() as isize;
        let mut best: Option<(usize, f32)> = None;
        for radius in 0..=3isize {
            for dz in -radius..=radius {
                for dy in -radius..=radius {
                    for dx in -radius..=radius {
                        if dx.abs() != radius && dy.abs() != radius && dz.abs() != radius {
                            continue;
                        }
                        let (x, y, z) = (ix + dx, iy + dy, iz + dz);
                        if x < 0
                            || y < 0
                            || z < 0
                            || x >= self.dims[0] as isize
                            || y >= self.dims[1] as isize
                            || z >= self.dims[2] as isize
                        {
                            continue;
                        }
                        let index =
                            (z as usize * self.dims[1] + y as usize) * self.dims[0] + x as usize;
                        if !self.solid[index] {
                            continue;
                        }
                        let d2 = dist_sq(point, self.center(index));
                        if best.is_none_or(|(_, current)| d2 < current * current) {
                            best = Some((index, d2));
                        }
                    }
                }
            }
            if best.is_some() {
                break;
            }
        }
        if let Some((index, d2)) = best {
            return Some((index, d2.sqrt()));
        }
        // Skeleton bones or coarse vertices may sit outside the shell: scan all
        // solid voxels as a deterministic fallback.
        let mut best_index = None;
        let mut best_d2 = f32::INFINITY;
        for (index, &solid) in self.solid.iter().enumerate() {
            if solid {
                let d2 = dist_sq(point, self.center(index));
                if d2 < best_d2 {
                    best_d2 = d2;
                    best_index = Some(index);
                }
            }
        }
        best_index.map(|index| (index, best_d2.sqrt()))
    }
}

/// Voxelizes a mesh into a padded solid domain.
pub(crate) fn voxelize(mesh: &Mesh, resolution: u32) -> Result<VoxelGrid, RigError> {
    if !(MIN_VOXEL_RESOLUTION..=MAX_VOXEL_RESOLUTION).contains(&resolution) {
        return Err(RigError::VoxelResolution {
            requested: resolution,
            min: MIN_VOXEL_RESOLUTION,
            max: MAX_VOXEL_RESOLUTION,
        });
    }
    let (min, max) = mesh.aabb();
    let extent = [max[0] - min[0], max[1] - min[1], max[2] - min[2]];
    let longest = extent[0].max(extent[1]).max(extent[2]);
    if !longest.is_finite() || longest <= 1.0e-3 {
        return Err(RigError::EmptyVoxelDomain);
    }
    let res = resolution as f32;
    let cell_mm = longest / (res - 4.0);
    let mut dims = [0usize; 3];
    for axis in 0..3 {
        let span = extent[axis] / cell_mm;
        dims[axis] = (span.ceil() as usize).saturating_add(4);
    }
    let cells = dims[0]
        .checked_mul(dims[1])
        .and_then(|value| value.checked_mul(dims[2]))
        .ok_or(RigError::GridTooLarge {
            cells: usize::MAX,
            limit: MAX_VOXEL_CELLS,
        })?;
    if cells > MAX_VOXEL_CELLS {
        return Err(RigError::GridTooLarge {
            cells,
            limit: MAX_VOXEL_CELLS,
        });
    }

    let origin = [
        min[0] - 2.0 * cell_mm,
        min[1] - 2.0 * cell_mm,
        min[2] - 2.0 * cell_mm,
    ];
    let mut surface = vec![false; cells];
    let radius = 0.78 * cell_mm;
    let radius_sq = radius * radius;

    for triangle in &mesh.triangles {
        let a = mesh.vertices[triangle[0] as usize];
        let b = mesh.vertices[triangle[1] as usize];
        let c = mesh.vertices[triangle[2] as usize];
        let tri_min = [
            a[0].min(b[0]).min(c[0]),
            a[1].min(b[1]).min(c[1]),
            a[2].min(b[2]).min(c[2]),
        ];
        let tri_max = [
            a[0].max(b[0]).max(c[0]),
            a[1].max(b[1]).max(c[1]),
            a[2].max(b[2]).max(c[2]),
        ];
        let mut lo = [0usize; 3];
        let mut hi = [0usize; 3];
        for axis in 0..3 {
            let low = ((tri_min[axis] - radius - origin[axis]) / cell_mm).floor();
            let high = ((tri_max[axis] + radius - origin[axis]) / cell_mm).ceil();
            lo[axis] = (low.max(0.0) as usize).min(dims[axis] - 1);
            hi[axis] = (high.max(0.0) as usize).min(dims[axis] - 1);
        }
        for z in lo[2]..=hi[2] {
            for y in lo[1]..=hi[1] {
                for x in lo[0]..=hi[0] {
                    let index = (z * dims[1] + y) * dims[0] + x;
                    if surface[index] {
                        continue;
                    }
                    let point = [
                        origin[0] + (x as f32 + 0.5) * cell_mm,
                        origin[1] + (y as f32 + 0.5) * cell_mm,
                        origin[2] + (z as f32 + 0.5) * cell_mm,
                    ];
                    if point_triangle_dist_sq(point, a, b, c) <= radius_sq {
                        surface[index] = true;
                    }
                }
            }
        }
    }
    if !surface.iter().any(|&value| value) {
        return Err(RigError::EmptyVoxelDomain);
    }

    // Flood the exterior from non-surface border voxels through non-surface
    // cells (6-connected fill is sufficient for a closed shell).
    let mut exterior = vec![false; cells];
    let mut queue = VecDeque::new();
    let push_exterior = |index: usize, exterior: &mut Vec<bool>, queue: &mut VecDeque<usize>| {
        if !surface[index] && !exterior[index] {
            exterior[index] = true;
            queue.push_back(index);
        }
    };
    for z in 0..dims[2] {
        for y in 0..dims[1] {
            for x in [0, dims[0] - 1] {
                push_exterior((z * dims[1] + y) * dims[0] + x, &mut exterior, &mut queue);
            }
            for x in 0..dims[0] {
                for zz in [0, dims[2] - 1] {
                    push_exterior((zz * dims[1] + y) * dims[0] + x, &mut exterior, &mut queue);
                }
            }
        }
    }
    for z in 0..dims[2] {
        for y in [0, dims[1] - 1] {
            for x in 0..dims[0] {
                push_exterior((z * dims[1] + y) * dims[0] + x, &mut exterior, &mut queue);
            }
        }
    }
    while let Some(index) = queue.pop_front() {
        let [x, y, z] = decode(index, dims);
        let mut visit = |nx: usize, ny: usize, nz: usize| {
            let neighbor = (nz * dims[1] + ny) * dims[0] + nx;
            if !surface[neighbor] && !exterior[neighbor] {
                exterior[neighbor] = true;
                queue.push_back(neighbor);
            }
        };
        if x > 0 {
            visit(x - 1, y, z);
        }
        if x + 1 < dims[0] {
            visit(x + 1, y, z);
        }
        if y > 0 {
            visit(x, y - 1, z);
        }
        if y + 1 < dims[1] {
            visit(x, y + 1, z);
        }
        if z > 0 {
            visit(x, y, z - 1);
        }
        if z + 1 < dims[2] {
            visit(x, y, z + 1);
        }
    }

    let mut interior = vec![false; cells];
    let mut interior_count = 0usize;
    for index in 0..cells {
        if !surface[index] && !exterior[index] {
            interior[index] = true;
            interior_count += 1;
        }
    }
    let surface_count = surface.iter().filter(|&&value| value).count();
    let watertight = interior_count >= 2 && interior_count >= surface_count / 20;

    let mut solid = vec![false; cells];
    if watertight {
        for index in 0..cells {
            solid[index] = surface[index] || interior[index];
        }
    } else {
        interior.fill(false);
        solid.clone_from(&surface);
    }
    if !solid.iter().any(|&value| value) {
        return Err(RigError::EmptyVoxelDomain);
    }
    Ok(VoxelGrid {
        dims,
        origin,
        cell_mm,
        solid,
        interior,
        surface,
    })
}

fn decode(index: usize, dims: [usize; 3]) -> [usize; 3] {
    let x = index % dims[0];
    let yz = index / dims[0];
    [x, yz % dims[1], yz / dims[1]]
}

/// Runs a multi-source Dijkstra over solid voxels and returns geodesic costs in
/// integer cost units (`1 unit = cell_mm / 1000`).
pub(crate) fn dijkstra(grid: &VoxelGrid, seeds: &[usize]) -> Vec<u32> {
    use std::cmp::Reverse;
    use std::collections::BinaryHeap;

    let mut dist = vec![u32::MAX; grid.cell_count()];
    let mut heap = BinaryHeap::new();
    for &seed in seeds {
        if grid.solid[seed] && dist[seed] != 0 {
            dist[seed] = 0;
            heap.push((Reverse(0u32), seed));
        }
    }
    while let Some((Reverse(cost), index)) = heap.pop() {
        if cost > dist[index] {
            continue;
        }
        grid.for_each_neighbor(index, |neighbor, step| {
            let next = cost.saturating_add(step);
            if next < dist[neighbor] {
                dist[neighbor] = next;
                heap.push((Reverse(next), neighbor));
            }
        });
    }
    dist
}

/// Returns geodesic distance in millimetres from an integer-cost map.
#[must_use]
pub(crate) fn units_to_mm(units: u32, cell_mm: f32) -> f32 {
    units as f32 * cell_mm / 1000.0
}
