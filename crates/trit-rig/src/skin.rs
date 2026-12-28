//! Geodesic voxel skinning with an optional on-device neural refiner.

use crate::error::RigError;
use crate::mesh::{dist_sq, Mesh};
use crate::neural::LocalSkinNet;
use crate::skeleton::Skeleton;
use crate::voxel::{dijkstra, units_to_mm, voxelize};

/// Maximum number of bone influences stored per vertex.
pub const MAX_INFLUENCES: usize = 4;
/// Integer weight sum representing 1.0 (Q16 with 65535 = full weight).
pub const WEIGHT_SUM_Q16: u32 = 65_535;

/// A single bone influence on a vertex.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Influence {
    /// Bone index, matching [`Skeleton::bones`] order.
    pub bone: u16,
    /// Normalized weight in Q16 units; all influences sum to [`WEIGHT_SUM_Q16`].
    pub weight_q16: u16,
}

/// Compact per-vertex skinning weights (at most four influences).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VertexWeights {
    /// Influences sorted by descending weight.
    pub influences: [Influence; MAX_INFLUENCES],
    /// Number of valid entries in [`VertexWeights::influences`].
    pub count: u8,
}

impl Default for VertexWeights {
    fn default() -> Self {
        Self {
            influences: [Influence::default(); MAX_INFLUENCES],
            count: 0,
        }
    }
}

impl VertexWeights {
    /// Sum of all stored Q16 weights.
    #[must_use]
    pub fn total_q16(&self) -> u32 {
        self.iter()
            .map(|influence| u32::from(influence.weight_q16))
            .sum()
    }

    /// Iterates over valid influences.
    pub fn iter(&self) -> impl Iterator<Item = &Influence> {
        self.influences[..usize::from(self.count)].iter()
    }

    /// Returns the Q16 weight for one bone, or zero when not present.
    #[must_use]
    pub fn weight_of(&self, bone: u16) -> u16 {
        self.iter()
            .find(|influence| influence.bone == bone)
            .map_or(0, |influence| influence.weight_q16)
    }
}

/// Options controlling geodesic skinning and the local neural refiner.
#[derive(Clone, Debug, PartialEq)]
pub struct SkinOptions {
    /// Voxel resolution along the longest mesh bounding-box axis.
    pub voxel_resolution: u32,
    /// Number of Jacobi Laplacian smoothing passes on the teacher weights.
    pub smooth_iterations: u8,
    /// Geodesic Voxel Binding falloff blend in `0..=1` (0 = inverse distance, 1 = inverse distance squared).
    pub falloff_alpha: f32,
    /// Whether to train and apply the tiny per-asset neural refiner.
    pub use_neural: bool,
    /// Hidden units in the local neural refiner (`4..=16`).
    pub neural_hidden: u8,
    /// Training epochs for the local neural refiner (`1..=200`).
    pub neural_epochs: u16,
    /// Initial SGD learning rate for the local neural refiner.
    pub neural_lr: f32,
}

impl Default for SkinOptions {
    fn default() -> Self {
        Self {
            voxel_resolution: 24,
            smooth_iterations: 2,
            falloff_alpha: 0.5,
            use_neural: true,
            neural_hidden: 8,
            neural_epochs: 24,
            neural_lr: 0.08,
        }
    }
}

impl SkinOptions {
    pub(crate) fn validate(&self) -> Result<(), RigError> {
        if self.smooth_iterations > 8 {
            return Err(RigError::InvalidOption {
                name: "smooth_iterations",
                reason: "must be 0..=8",
            });
        }
        if !self.falloff_alpha.is_finite() || !(0.0..=1.0).contains(&self.falloff_alpha) {
            return Err(RigError::InvalidOption {
                name: "falloff_alpha",
                reason: "must be finite and in 0..=1",
            });
        }
        if !(4..=16).contains(&self.neural_hidden) {
            return Err(RigError::InvalidOption {
                name: "neural_hidden",
                reason: "must be 4..=16",
            });
        }
        if !(1..=200).contains(&self.neural_epochs) {
            return Err(RigError::InvalidOption {
                name: "neural_epochs",
                reason: "must be 1..=200",
            });
        }
        if !self.neural_lr.is_finite() || self.neural_lr <= 0.0 || self.neural_lr > 1.0 {
            return Err(RigError::InvalidOption {
                name: "neural_lr",
                reason: "must be finite and in (0, 1]",
            });
        }
        Ok(())
    }
}

/// Summary of a skinning solve.
#[derive(Clone, Debug, PartialEq)]
pub struct SkinReport {
    /// Number of mesh vertices skinned.
    pub vertices: usize,
    /// Number of bones in the input skeleton.
    pub bones: usize,
    /// Whether the local neural refiner was trained and applied.
    pub neural_used: bool,
    /// Training epochs completed by the local neural refiner (zero when disabled).
    pub neural_epochs: u16,
    /// Mean per-vertex distillation loss before training.
    pub loss_before: f32,
    /// Mean per-vertex distillation loss after training.
    pub loss_after: f32,
    /// Maximum influences used by any vertex (`1..=4`).
    pub max_influences_used: usize,
}

/// Skinning result: compact per-vertex influences plus diagnostics.
#[derive(Clone, Debug, PartialEq)]
pub struct SkinWeights {
    /// One entry per mesh vertex.
    pub vertices: Vec<VertexWeights>,
    /// Number of bones.
    pub bone_count: usize,
    /// Diagnostics and neural training metrics.
    pub report: SkinReport,
}

impl SkinWeights {
    /// Total number of vertex influences across the mesh.
    #[must_use]
    pub fn influence_count(&self) -> usize {
        self.vertices
            .iter()
            .map(|weights| usize::from(weights.count))
            .sum()
    }

    /// Returns weights for one vertex.
    #[must_use]
    pub fn vertex(&self, index: usize) -> &VertexWeights {
        &self.vertices[index]
    }
}

/// Computes skinning weights for an existing skeleton using geodesic voxel
/// binding and an optional local neural refiner trained on this asset.
pub fn skin_mesh(
    mesh: &Mesh,
    skeleton: &Skeleton,
    options: &SkinOptions,
) -> Result<SkinWeights, RigError> {
    mesh.validate()?;
    skeleton.validate()?;
    options.validate()?;
    let bones = skeleton.bones();
    if bones.is_empty() {
        return Err(RigError::TooFewJoints {
            got: skeleton.joint_count(),
        });
    }
    let grid = voxelize(mesh, options.voxel_resolution)?;
    let bone_count = bones.len();
    let vertex_count = mesh.vertices.len();
    let (min, max) = mesh.aabb();
    let diagonal =
        ((max[0] - min[0]).powi(2) + (max[1] - min[1]).powi(2) + (max[2] - min[2]).powi(2)).sqrt();
    if !diagonal.is_finite() || diagonal <= 1.0e-3 {
        return Err(RigError::EmptyVoxelDomain);
    }
    let center = [
        (min[0] + max[0]) * 0.5,
        (min[1] + max[1]) * 0.5,
        (min[2] + max[2]) * 0.5,
    ];
    let half_extent = [
        ((max[0] - min[0]) * 0.5).max(1.0e-6),
        ((max[1] - min[1]) * 0.5).max(1.0e-6),
        ((max[2] - min[2]) * 0.5).max(1.0e-6),
    ];

    // Geodesic distance field from each bone, in voxel-edge cost units.
    let mut bone_fields: Vec<Vec<u32>> = Vec::with_capacity(bone_count);
    for bone in &bones {
        let a = skeleton.joints[usize::from(bone.parent_joint)].position_mm;
        let b = skeleton.joints[usize::from(bone.child_joint)].position_mm;
        let start = [a[0] as f32, a[1] as f32, a[2] as f32];
        let end = [b[0] as f32, b[1] as f32, b[2] as f32];
        let length = dist_sq(start, end).sqrt();
        let steps = ((length / (grid.cell_mm * 0.75)).ceil() as usize).clamp(2, 512);
        let mut seen = vec![false; grid.cell_count()];
        let mut seeds = Vec::new();
        for step in 0..=steps {
            let t = step as f32 / steps as f32;
            let sample = [
                start[0] + (end[0] - start[0]) * t,
                start[1] + (end[1] - start[1]) * t,
                start[2] + (end[2] - start[2]) * t,
            ];
            if let Some((index, _)) = grid.nearest_solid(sample) {
                if !seen[index] {
                    seen[index] = true;
                    seeds.push(index);
                }
            }
        }
        if seeds.is_empty() {
            let midpoint = [
                (start[0] + end[0]) * 0.5,
                (start[1] + end[1]) * 0.5,
                (start[2] + end[2]) * 0.5,
            ];
            let (index, _) = grid
                .nearest_solid(midpoint)
                .ok_or(RigError::EmptyVoxelDomain)?;
            seeds.push(index);
        }
        bone_fields.push(dijkstra(&grid, &seeds));
    }

    let mut vertex_voxels = Vec::with_capacity(vertex_count);
    let mut vertex_offsets = Vec::with_capacity(vertex_count);
    for vertex in &mesh.vertices {
        let (index, offset) = grid
            .nearest_solid(*vertex)
            .ok_or(RigError::EmptyVoxelDomain)?;
        vertex_voxels.push(index);
        vertex_offsets.push(offset);
    }

    // Normalized geodesic distance matrix and raw inverse-distance weights.
    let alpha = options.falloff_alpha;
    let mut normalized_distances = vec![0.0f32; vertex_count * bone_count];
    let mut dense = vec![vec![0.0f32; bone_count]; vertex_count];
    for (vertex, (&voxel, &offset)) in vertex_voxels.iter().zip(vertex_offsets.iter()).enumerate() {
        let mut sum = 0.0f32;
        for bone in 0..bone_count {
            let units = bone_fields[bone][voxel];
            let distance_mm = if units == u32::MAX {
                diagonal
            } else {
                units_to_mm(units, grid.cell_mm) + offset
            };
            let dn = (distance_mm / diagonal).clamp(1.0e-4, 100.0);
            normalized_distances[vertex * bone_count + bone] = dn;
            let weight = 1.0 / ((1.0 - alpha) * dn + alpha * dn * dn);
            dense[vertex][bone] = weight;
            sum += weight;
        }
        if sum > 0.0 {
            for value in &mut dense[vertex] {
                *value /= sum;
            }
        }
    }

    // Laplacian smoothing of the teacher weights along mesh edges.
    let edges = mesh.edges();
    let mut adjacency = vec![Vec::<usize>::new(); vertex_count];
    for &(a, b) in &edges {
        let (a, b) = (a as usize, b as usize);
        adjacency[a].push(b);
        adjacency[b].push(a);
    }
    for _ in 0..options.smooth_iterations {
        let previous = dense.clone();
        for vertex in 0..vertex_count {
            if adjacency[vertex].is_empty() {
                continue;
            }
            let mut average = vec![0.0f32; bone_count];
            for &neighbor in &adjacency[vertex] {
                for (slot, value) in average.iter_mut().enumerate() {
                    *value += previous[neighbor][slot];
                }
            }
            let scale = 1.0 / adjacency[vertex].len() as f32;
            let mut sum = 0.0f32;
            for (slot, value) in average.iter_mut().enumerate() {
                let blended = 0.5 * previous[vertex][slot] + 0.5 * *value * scale;
                *value = blended;
                sum += blended;
            }
            if sum > 0.0 {
                for value in &mut average {
                    *value /= sum;
                }
                dense[vertex].clone_from(&average);
            }
        }
    }

    // Teacher probabilities.
    let mut teacher = Vec::with_capacity(vertex_count);
    for row in &dense {
        let sum: f32 = row.iter().sum();
        if sum > 0.0 && sum.is_finite() {
            teacher.push(row.iter().map(|value| value / sum).collect::<Vec<f32>>());
        } else {
            let uniform = 1.0 / bone_count as f32;
            teacher.push(vec![uniform; bone_count]);
        }
    }

    let mut loss_before = 0.0f32;
    let mut loss_after = 0.0f32;
    let mut probabilities = teacher.clone();
    if options.use_neural {
        let input_dim = bone_count * 2 + 3;
        let mut features = Vec::with_capacity(vertex_count);
        for (vertex_index, vertex) in mesh.vertices.iter().enumerate() {
            let mut feature = Vec::with_capacity(input_dim);
            for bone in 0..bone_count {
                let dn = normalized_distances[vertex_index * bone_count + bone];
                feature.push((-dn * 4.0).exp());
                feature.push((-dn * 16.0).exp());
            }
            for axis in 0..3 {
                feature.push(((vertex[axis] - center[axis]) / half_extent[axis]).clamp(-1.0, 1.0));
            }
            features.push(feature);
        }
        let seed =
            0x5452_4947_0000_0001u64 ^ (vertex_count as u64).rotate_left(17) ^ (bone_count as u64);
        let mut network = LocalSkinNet::new(
            input_dim,
            usize::from(options.neural_hidden),
            bone_count,
            seed,
        )?;
        let (before, after) = network.train(
            &features,
            &teacher,
            options.neural_epochs,
            options.neural_lr,
        );
        loss_before = before;
        loss_after = after;
        probabilities.clear();
        for feature in &features {
            probabilities.push(network.predict(feature));
        }
    }

    let mut vertices = Vec::with_capacity(vertex_count);
    let mut max_influences_used = 0usize;
    for row in &probabilities {
        let packed = pack_weights(row);
        max_influences_used = max_influences_used.max(usize::from(packed.count));
        vertices.push(packed);
    }
    let report = SkinReport {
        vertices: vertex_count,
        bones: bone_count,
        neural_used: options.use_neural,
        neural_epochs: if options.use_neural {
            options.neural_epochs
        } else {
            0
        },
        loss_before,
        loss_after,
        max_influences_used,
    };
    Ok(SkinWeights {
        vertices,
        bone_count,
        report,
    })
}

fn pack_weights(probabilities: &[f32]) -> VertexWeights {
    let mut ranked: Vec<(usize, f32)> = probabilities
        .iter()
        .enumerate()
        .map(|(bone, &value)| (bone, value.max(0.0)))
        .collect();
    ranked.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    ranked.truncate(MAX_INFLUENCES);
    let sum: f32 = ranked.iter().map(|&(_, value)| value).sum();
    let mut result = VertexWeights::default();
    if !sum.is_finite() || sum <= 0.0 {
        result.influences[0] = Influence {
            bone: 0,
            weight_q16: WEIGHT_SUM_Q16 as u16,
        };
        result.count = 1;
        return result;
    }
    let mut quantized: Vec<(u16, i64)> = ranked
        .iter()
        .map(|&(bone, value)| {
            let q = (f64::from(value / sum) * f64::from(WEIGHT_SUM_Q16)).round() as i64;
            (bone as u16, q)
        })
        .collect();
    let total: i64 = quantized.iter().map(|&(_, q)| q).sum();
    let diff = i64::from(WEIGHT_SUM_Q16) - total;
    quantized[0].1 += diff;
    let mut count = 0usize;
    for (bone, q) in quantized {
        if q > 0 {
            result.influences[count] = Influence {
                bone,
                weight_q16: q as u16,
            };
            count += 1;
        }
    }
    if count == 0 {
        result.influences[0] = Influence {
            bone: 0,
            weight_q16: WEIGHT_SUM_Q16 as u16,
        };
        count = 1;
    }
    result.count = count as u8;
    result
}
