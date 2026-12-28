//! Triangle mesh input and lightweight geometric helpers.

use crate::error::RigError;

/// A triangle mesh with vertex positions in millimetres.
///
/// The mesh is intentionally minimal so file importers (OBJ, glTF, engine
/// scene assets) can feed it without pulling render or asset dependencies into
/// this crate. Triangles are counter-clockwise or clockwise; voxelization and
/// geodesics are orientation-independent.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Mesh {
    /// Vertex positions in millimetres.
    pub vertices: Vec<[f32; 3]>,
    /// Triangle indices into [`Mesh::vertices`].
    pub triangles: Vec<[u32; 3]>,
}

impl Mesh {
    /// Builds a closed axis-aligned box given its minimum and maximum corners.
    #[must_use]
    pub fn box_mesh(min: [f32; 3], max: [f32; 3]) -> Self {
        let (x0, y0, z0) = (min[0], min[1], min[2]);
        let (x1, y1, z1) = (max[0], max[1], max[2]);
        let vertices = vec![
            [x0, y0, z0],
            [x1, y0, z0],
            [x1, y1, z0],
            [x0, y1, z0],
            [x0, y0, z1],
            [x1, y0, z1],
            [x1, y1, z1],
            [x0, y1, z1],
        ];
        let triangles = vec![
            [0, 2, 1],
            [0, 3, 2],
            [4, 5, 6],
            [4, 6, 7],
            [0, 1, 5],
            [0, 5, 4],
            [1, 2, 6],
            [1, 6, 5],
            [2, 3, 7],
            [2, 7, 6],
            [3, 0, 4],
            [3, 4, 7],
        ];
        Self {
            vertices,
            triangles,
        }
    }

    /// Validates vertex coordinates and triangle indices.
    pub fn validate(&self) -> Result<(), RigError> {
        if self.vertices.is_empty() {
            return Err(RigError::EmptyMesh);
        }
        if self.triangles.is_empty() {
            return Err(RigError::NoTriangles);
        }
        for (index, vertex) in self.vertices.iter().enumerate() {
            if !vertex.iter().all(|value| value.is_finite()) {
                return Err(RigError::NonFiniteVertex { vertex: index });
            }
        }
        let vertex_count = u32::try_from(self.vertices.len()).unwrap_or(u32::MAX);
        for (triangle, indices) in self.triangles.iter().enumerate() {
            for &vertex in indices {
                if vertex >= vertex_count {
                    return Err(RigError::InvalidTriangle { triangle, vertex });
                }
            }
        }
        Ok(())
    }

    /// Returns the component-wise minimum and maximum corners.
    #[must_use]
    pub fn aabb(&self) -> ([f32; 3], [f32; 3]) {
        let mut min = [f32::INFINITY; 3];
        let mut max = [f32::NEG_INFINITY; 3];
        for vertex in &self.vertices {
            for axis in 0..3 {
                min[axis] = min[axis].min(vertex[axis]);
                max[axis] = max[axis].max(vertex[axis]);
            }
        }
        (min, max)
    }

    /// Deduplicated undirected mesh edges in ascending vertex-index order.
    #[must_use]
    pub fn edges(&self) -> Vec<(u32, u32)> {
        let mut edges = Vec::with_capacity(self.triangles.len() * 3 / 2);
        for triangle in &self.triangles {
            for (a, b) in [
                (triangle[0], triangle[1]),
                (triangle[1], triangle[2]),
                (triangle[2], triangle[0]),
            ] {
                if a != b {
                    edges.push(if a < b { (a, b) } else { (b, a) });
                }
            }
        }
        edges.sort_unstable();
        edges.dedup();
        edges
    }
}

/// Squared distance between two points.
#[must_use]
pub(crate) fn dist_sq(a: [f32; 3], b: [f32; 3]) -> f32 {
    let dx = a[0] - b[0];
    let dy = a[1] - b[1];
    let dz = a[2] - b[2];
    dx * dx + dy * dy + dz * dz
}

/// Squared distance from point `p` to triangle `(a, b, c)`.
#[must_use]
pub(crate) fn point_triangle_dist_sq(p: [f32; 3], a: [f32; 3], b: [f32; 3], c: [f32; 3]) -> f32 {
    fn sub(u: [f32; 3], v: [f32; 3]) -> [f32; 3] {
        [u[0] - v[0], u[1] - v[1], u[2] - v[2]]
    }
    fn add(u: [f32; 3], v: [f32; 3]) -> [f32; 3] {
        [u[0] + v[0], u[1] + v[1], u[2] + v[2]]
    }
    fn mul(u: [f32; 3], s: f32) -> [f32; 3] {
        [u[0] * s, u[1] * s, u[2] * s]
    }
    fn dot(u: [f32; 3], v: [f32; 3]) -> f32 {
        u[0] * v[0] + u[1] * v[1] + u[2] * v[2]
    }
    fn clamp01(value: f32) -> f32 {
        value.clamp(0.0, 1.0)
    }

    let ab = sub(b, a);
    let ac = sub(c, a);
    let ap = sub(p, a);
    let d1 = dot(ab, ap);
    let d2 = dot(ac, ap);
    if d1 <= 0.0 && d2 <= 0.0 {
        return dist_sq(p, a);
    }

    let bp = sub(p, b);
    let d3 = dot(ab, bp);
    let d4 = dot(ac, bp);
    if d3 >= 0.0 && d4 <= d3 {
        return dist_sq(p, b);
    }

    let vc = d1 * d4 - d3 * d2;
    if vc <= 0.0 && d1 >= 0.0 && d3 <= 0.0 {
        let v = clamp01(d1 / (d1 - d3));
        return dist_sq(p, add(a, mul(ab, v)));
    }

    let cp = sub(p, c);
    let d5 = dot(ab, cp);
    let d6 = dot(ac, cp);
    if d6 >= 0.0 && d5 <= d6 {
        return dist_sq(p, c);
    }

    let vb = d5 * d2 - d1 * d6;
    if vb <= 0.0 && d2 >= 0.0 && d6 <= 0.0 {
        let w = clamp01(d2 / (d2 - d6));
        return dist_sq(p, add(a, mul(ac, w)));
    }

    let va = d3 * d6 - d5 * d4;
    if va <= 0.0 && (d4 - d3) >= 0.0 && (d5 - d6) >= 0.0 {
        let w = clamp01((d4 - d3) / ((d4 - d3) + (d5 - d6)));
        return dist_sq(p, add(b, mul(sub(c, b), w)));
    }

    let denom = 1.0 / (va + vb + vc);
    let v = vb * denom;
    let w = vc * denom;
    let closest = add(a, add(mul(ab, v), mul(ac, w)));
    dist_sq(p, closest)
}
