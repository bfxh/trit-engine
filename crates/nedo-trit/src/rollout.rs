//! Pure-Rust NeDO cloth rollout (inference path).
//!
//! This mirrors the reference solver's cloth path:
//!   * cloth model builder (area, bending hinges, edges, graph neighbours),
//!   * incremental-potential gradient (inertia, gravity, stretching, bending,
//!     body contact/friction, cloth-body and cloth-cloth contact/friction),
//!   * brute-force contact-pair detection with topology filters,
//!   * divide-and-truncate (DAT) intersection-free projection,
//!   * the LearnedOptimizer iteration loop using NTP/trit-core weights.
//!
//! No Python, PyTorch, Triton or Warp is used at runtime.

use std::collections::BTreeMap;
use std::fs;
use std::ops::{Add, AddAssign, Div, Mul, Neg, Sub, SubAssign};
use std::path::Path;

use super::{Tensor, unpack_ntp};
use crate::infer::Network;

#[path = "rollout_extra.rs"]
pub(crate) mod extra;
use extra::*;

const TERM_NAMES: [&str; 13] = [
    "inertia",
    "stretching",
    "bending",
    "gravity",
    "body_contact",
    "body_friction",
    "cloth_contact",
    "cloth_friction",
    "stitch",
    "attachment",
    "tet_elasticity",
    "body_target",
    "body_regulation",
];
const MIN_LOG_SCALE: f32 = -20.0;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct V3(pub [f32; 3]);

impl V3 {
    pub(crate) const ZERO: V3 = V3([0.0, 0.0, 0.0]);

    fn new(x: f32, y: f32, z: f32) -> Self {
        V3([x, y, z])
    }
    fn x(self) -> f32 {
        self.0[0]
    }
    fn y(self) -> f32 {
        self.0[1]
    }
    fn z(self) -> f32 {
        self.0[2]
    }
    fn dot(self, o: V3) -> f32 {
        self.0[0] * o.0[0] + self.0[1] * o.0[1] + self.0[2] * o.0[2]
    }
    pub(crate) fn cross(self, o: V3) -> V3 {
        V3([
            self.0[1] * o.0[2] - self.0[2] * o.0[1],
            self.0[2] * o.0[0] - self.0[0] * o.0[2],
            self.0[0] * o.0[1] - self.0[1] * o.0[0],
        ])
    }
    fn len_sq(self) -> f32 {
        self.dot(self)
    }
    pub(crate) fn len(self) -> f32 {
        self.len_sq().sqrt()
    }
    fn normalized(self) -> V3 {
        let l = self.len();
        if l > 0.0 { self * (1.0 / l) } else { V3::ZERO }
    }
    fn comp(self, k: usize) -> f32 {
        self.0[k]
    }
    fn set(&mut self, k: usize, v: f32) {
        self.0[k] = v;
    }
    fn is_finite(self) -> bool {
        self.0.iter().all(|v| v.is_finite())
    }
    fn min_comp(self, o: V3) -> V3 {
        V3([
            self.0[0].min(o.0[0]),
            self.0[1].min(o.0[1]),
            self.0[2].min(o.0[2]),
        ])
    }
    fn max_comp(self, o: V3) -> V3 {
        V3([
            self.0[0].max(o.0[0]),
            self.0[1].max(o.0[1]),
            self.0[2].max(o.0[2]),
        ])
    }
    fn abs(self) -> V3 {
        V3([self.0[0].abs(), self.0[1].abs(), self.0[2].abs()])
    }
}

impl Add for V3 {
    type Output = V3;
    fn add(self, o: V3) -> V3 {
        V3([self.0[0] + o.0[0], self.0[1] + o.0[1], self.0[2] + o.0[2]])
    }
}
impl AddAssign for V3 {
    fn add_assign(&mut self, o: V3) {
        *self = *self + o;
    }
}
impl Sub for V3 {
    type Output = V3;
    fn sub(self, o: V3) -> V3 {
        V3([self.0[0] - o.0[0], self.0[1] - o.0[1], self.0[2] - o.0[2]])
    }
}
impl SubAssign for V3 {
    fn sub_assign(&mut self, o: V3) {
        *self = *self - o;
    }
}
impl Mul<f32> for V3 {
    type Output = V3;
    fn mul(self, s: f32) -> V3 {
        V3([self.0[0] * s, self.0[1] * s, self.0[2] * s])
    }
}
impl Div<f32> for V3 {
    type Output = V3;
    fn div(self, s: f32) -> V3 {
        V3([self.0[0] / s, self.0[1] / s, self.0[2] / s])
    }
}
impl Neg for V3 {
    type Output = V3;
    fn neg(self) -> V3 {
        V3([-self.0[0], -self.0[1], -self.0[2]])
    }
}

fn clamp(x: f32, lo: f32, hi: f32) -> f32 {
    x.max(lo).min(hi)
}

/// Inverse of a row-major 3x3 matrix plus its determinant.
fn mat3_inverse(m: [[f64; 3]; 3]) -> ([f32; 9], f64) {
    let det = m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1])
        - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0])
        + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0]);
    assert!(det.abs() > 1e-18, "singular rest matrix");
    let inv = [
        (m[1][1] * m[2][2] - m[1][2] * m[2][1]) / det,
        (m[0][2] * m[2][1] - m[0][1] * m[2][2]) / det,
        (m[0][1] * m[1][2] - m[0][2] * m[1][1]) / det,
        (m[1][2] * m[2][0] - m[1][0] * m[2][2]) / det,
        (m[0][0] * m[2][2] - m[0][2] * m[2][0]) / det,
        (m[0][2] * m[1][0] - m[0][0] * m[1][2]) / det,
        (m[1][0] * m[2][1] - m[1][1] * m[2][0]) / det,
        (m[0][1] * m[2][0] - m[0][0] * m[2][1]) / det,
        (m[0][0] * m[1][1] - m[0][1] * m[1][0]) / det,
    ];
    (inv.map(|v| v as f32), det)
}

// ---------------------------------------------------------------------------
// Cloth model builder
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
struct DmInv {
    m00: f32,
    m10: f32,
    m01: f32,
    m11: f32,
}

/// Stable neo-Hookean tetrahedral elasticity (NeDO `TetEnergy`).
#[derive(Clone, Debug)]
struct TetData {
    tets: Vec<[usize; 4]>,
    /// Row-major 3x3 inverse of the rest edge matrix `[e1 e2 e3]`.
    dm_inv: Vec<[f32; 9]>,
    /// Tet volume multiplied by optional per-tet stiffness scale.
    volume: Vec<f32>,
    mu: f32,
    lam: f32,
}

/// NeDO `StitchEnergy`: stitch constraints plus body attachment springs.
#[derive(Clone, Debug, Default)]
pub(crate) struct StitchData {
    pub indices: Vec<[usize; 3]>,
    pub ratios: Vec<f32>,
    pub stiffness: f32,
    pub attachment_ids: Vec<usize>,
    pub attachment_targets: Vec<V3>,
    pub attachment_stiffness: f32,
}

#[path = "rollout_bodies.rs"]
pub(crate) mod bodies;

use bodies::{Mat3, SdfShape, SkinnedBody, SurfaceAttachment, parse_obj};

fn graph_components(nv: usize, edges: &[[usize; 2]]) -> (Vec<usize>, usize) {
    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); nv];
    for &[a, b] in edges {
        adj[a].push(b);
        adj[b].push(a);
    }
    let mut ids = vec![usize::MAX; nv];
    let mut count = 0usize;
    let mut queue = std::collections::VecDeque::new();
    for start in 0..nv {
        if ids[start] != usize::MAX {
            continue;
        }
        ids[start] = count;
        queue.clear();
        queue.push_back(start);
        while let Some(v) = queue.pop_front() {
            for &w in &adj[v] {
                if ids[w] == usize::MAX {
                    ids[w] = count;
                    queue.push_back(w);
                }
            }
        }
        count += 1;
    }
    (ids, count)
}

impl StitchData {
    fn apply(
        &self,
        x: &[V3],
        grad: &mut [V3],
        terms: &mut [f64; 13],
        compute_energy: bool,
        target_override: Option<&[V3]>,
    ) {
        for (idx, &[i, j, k]) in self.indices.iter().enumerate() {
            let r = self.ratios.get(idx).copied().unwrap_or(0.0);
            let gap = (x[i] - x[j]) - (x[k] - x[j]) * r;
            let force = gap * self.stiffness;
            grad[i] += force;
            grad[j] -= force * (1.0 - r);
            grad[k] -= force * r;
            if compute_energy {
                terms[8] += (0.5 * self.stiffness * gap.len_sq()) as f64;
            }
        }
        for (row, &id) in self.attachment_ids.iter().enumerate() {
            let target = target_override
                .and_then(|t| t.get(row).copied())
                .unwrap_or(self.attachment_targets[row]);
            let gap = x[id] - target;
            grad[id] += gap * self.attachment_stiffness;
            if compute_energy {
                terms[9] += (0.5 * self.attachment_stiffness * gap.len_sq()) as f64;
            }
        }
    }
}

pub(crate) struct ClothModel {
    rest: Vec<V3>,
    faces: Vec<[usize; 3]>,
    edges: Vec<[usize; 2]>,
    /// Bending hinge: [opposite_face0, opposite_face1, shared_u, shared_v].
    hinges: Vec<[usize; 4]>,
    dm_inv: Vec<DmInv>,
    area: Vec<f32>,
    mass: Vec<f32>,
    bending_weight: Vec<f32>,
    rest_edge_len: Vec<f32>,
    pinned: Vec<bool>,
    /// Solver MeshGraph neighbours: each vertex lists itself twice plus every
    /// unique edge neighbour (matching Solver.__init__ edge construction).
    neighbors: Vec<Vec<usize>>,
    /// Vertex-pair graph distance filter: `near[v][w]` = dist(v,w) <= filter_rings-1.
    near: Vec<Vec<bool>>,
    /// Present only for volumetric (tetrahedral) models.
    tet: Option<TetData>,
    /// Connected components of the solver MeshGraph (`scale_scope="component"`).
    component_ids: Vec<usize>,
    component_count: usize,
}

impl ClothModel {
    pub(crate) fn build(rest: Vec<V3>, faces: Vec<[usize; 3]>, cfg: &Config) -> Self {
        let nv = rest.len();
        let nf = faces.len();
        assert!(nv > 0 && nf > 0);
        let mut area = vec![0.0f32; nf];
        let mut dm_inv = Vec::with_capacity(nf);
        let mut vertex_area = vec![0.0f32; nv];
        for (fi, f) in faces.iter().enumerate() {
            let [i, j, k] = *f;
            let a = rest[i];
            let first = rest[j] - a;
            let second = rest[k] - a;
            let normal = first.cross(second);
            let ar = 0.5 * normal.len();
            assert!(ar > 1e-12, "rest triangle {fi} has zero area");
            area[fi] = ar;
            for &v in f {
                vertex_area[v] += ar / 3.0;
            }
            let basis0 = first.normalized();
            let basis1 = normal.normalized().cross(basis0).normalized();
            let m00 = basis0.dot(first);
            let m01 = basis0.dot(second);
            let m10 = basis1.dot(first);
            let m11 = basis1.dot(second);
            let det = m00 * m11 - m01 * m10;
            assert!(det.abs() > 1e-12, "singular rest triangle {fi}");
            dm_inv.push(DmInv {
                m00: m11 / det,
                m10: -m10 / det,
                m01: -m01 / det,
                m11: m00 / det,
            });
        }

        // Unique undirected edges, sorted, with incident faces.
        let mut edge_faces: BTreeMap<(usize, usize), Vec<usize>> = BTreeMap::new();
        for (fi, f) in faces.iter().enumerate() {
            for (a, b) in [(f[0], f[1]), (f[1], f[2]), (f[2], f[0])] {
                let key = if a < b { (a, b) } else { (b, a) };
                edge_faces.entry(key).or_default().push(fi);
            }
        }
        let mut edges = Vec::with_capacity(edge_faces.len());
        let mut hinges = Vec::new();
        let mut bending_weight = Vec::new();
        let mut rest_edge_len = Vec::with_capacity(edge_faces.len());
        let mut adj: Vec<Vec<usize>> = vec![Vec::new(); nv];
        for (&(u, v), fs) in &edge_faces {
            assert!(fs.len() <= 2, "non-manifold cloth edge ({u},{v})");
            edges.push([u, v]);
            rest_edge_len.push((rest[v] - rest[u]).len());
            adj[u].push(v);
            adj[v].push(u);
            if fs.len() == 2 {
                let opp = |fi: usize| -> usize {
                    faces[fi]
                        .iter()
                        .copied()
                        .find(|&c| c != u && c != v)
                        .expect("opposite vertex")
                };
                let o0 = opp(fs[0]);
                let o1 = opp(fs[1]);
                hinges.push([o0, o1, u, v]);
                let hinge_len = (rest[v] - rest[u]).len();
                bending_weight.push(cfg.edge_ke * hinge_len);
            }
        }

        // Solver graph: self loop twice, then each edge neighbour once.
        let mut neighbors: Vec<Vec<usize>> = (0..nv).map(|i| vec![i, i]).collect();
        for &[u, v] in &edges {
            neighbors[u].push(v);
            neighbors[v].push(u);
        }

        // Topology contact filter: dist(v, w) <= filter_rings - 1 (inclusive).
        let depth = cfg.filter_rings.saturating_sub(1);
        let mut near = vec![vec![false; nv]; nv];
        for s in 0..nv {
            let mut dist = vec![usize::MAX; nv];
            let mut queue = std::collections::VecDeque::new();
            dist[s] = 0;
            queue.push_back(s);
            while let Some(v) = queue.pop_front() {
                if dist[v] >= depth {
                    continue;
                }
                for &w in &adj[v] {
                    if dist[w] == usize::MAX {
                        dist[w] = dist[v] + 1;
                        queue.push_back(w);
                    }
                }
            }
            for w in 0..nv {
                near[s][w] = dist[w] <= depth;
            }
        }

        let (component_ids, component_count) = graph_components(nv, &edges);
        let mass: Vec<f32> = vertex_area.iter().map(|a| a * cfg.density).collect();
        Self {
            rest,
            faces,
            edges,
            hinges,
            dm_inv,
            area,
            mass,
            bending_weight,
            rest_edge_len,
            pinned: vec![false; nv],
            neighbors,
            near,
            tet: None,
            component_ids,
            component_count,
        }
    }

    pub(crate) fn vertex_masses(&self) -> &[f32] {
        &self.mass
    }

    pub(crate) fn face_indices(&self) -> &[[usize; 3]] {
        &self.faces
    }

    pub(crate) fn is_tet(&self) -> bool {
        self.tet.is_some()
    }

    /// Build a volumetric NeDO model from a tetrahedral mesh (mirrors
    /// `TetModelBuilder.build`): boundary surface faces/edges, tet masses,
    /// stable neo-Hookean data, and the MeshGraph built from all tet edges.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn build_tet(
        rest: Vec<V3>,
        tets: Vec<[usize; 4]>,
        cfg: &Config,
        density: f32,
        tet_density: Option<&[f32]>,
        stiffness_scale: Option<&[f32]>,
        mu: f32,
        lam: f32,
    ) -> Self {
        let nv = rest.len();
        let nt = tets.len();
        assert!(nv > 0 && nt > 0, "tet model requires vertices and tets");
        let mut vertex_volume = vec![0.0f32; nv];
        let mut tet_dm_inv = Vec::with_capacity(nt);
        let mut tet_volume = Vec::with_capacity(nt);
        let mut mass = vec![0.0f32; nv];
        let mut graph_edges: std::collections::BTreeSet<(usize, usize)> = Default::default();
        for (ti, &t) in tets.iter().enumerate() {
            let [i, j, k, l] = t;
            let e1 = rest[j] - rest[i];
            let e2 = rest[k] - rest[i];
            let e3 = rest[l] - rest[i];
            let m = [
                [e1.x() as f64, e2.x() as f64, e3.x() as f64],
                [e1.y() as f64, e2.y() as f64, e3.y() as f64],
                [e1.z() as f64, e2.z() as f64, e3.z() as f64],
            ];
            let (inv, det) = mat3_inverse(m);
            let vol = (det / 6.0) as f32;
            assert!(vol > 1e-12, "rest tet {ti} has non-positive volume");
            vertex_volume[i] += vol / 4.0;
            vertex_volume[j] += vol / 4.0;
            vertex_volume[k] += vol / 4.0;
            vertex_volume[l] += vol / 4.0;
            tet_dm_inv.push(inv);
            let scaled = vol * stiffness_scale.map(|s| s[ti]).unwrap_or(1.0);
            tet_volume.push(scaled);
            if let Some(d) = tet_density {
                let m4 = vol * d[ti] / 4.0;
                mass[i] += m4;
                mass[j] += m4;
                mass[k] += m4;
                mass[l] += m4;
            }
            for (a, b) in [
                (t[0], t[1]),
                (t[0], t[2]),
                (t[0], t[3]),
                (t[1], t[2]),
                (t[1], t[3]),
                (t[2], t[3]),
            ] {
                graph_edges.insert(if a < b { (a, b) } else { (b, a) });
            }
        }
        if tet_density.is_none() {
            for v in 0..nv {
                assert!(
                    vertex_volume[v] > 0.0,
                    "every tet vertex must belong to a tet"
                );
                mass[v] = vertex_volume[v] * density;
            }
        }
        // Boundary triangles (single-tet incidence) with NeDO's outward winding.
        let mut face_count: BTreeMap<[usize; 3], usize> = BTreeMap::new();
        for &t in &tets {
            for f in [
                [t[0], t[2], t[1]],
                [t[0], t[3], t[2]],
                [t[0], t[1], t[3]],
                [t[1], t[2], t[3]],
            ] {
                let mut key = f;
                key.sort_unstable();
                *face_count.entry(key).or_insert(0) += 1;
            }
        }
        let mut faces = Vec::new();
        for &t in &tets {
            for f in [
                [t[0], t[2], t[1]],
                [t[0], t[3], t[2]],
                [t[0], t[1], t[3]],
                [t[1], t[2], t[3]],
            ] {
                let mut key = f;
                key.sort_unstable();
                if face_count[&key] == 1 {
                    faces.push(f);
                }
            }
        }
        let mut edge_faces: BTreeMap<(usize, usize), usize> = BTreeMap::new();
        for f in &faces {
            for (a, b) in [(f[0], f[1]), (f[1], f[2]), (f[2], f[0])] {
                let key = if a < b { (a, b) } else { (b, a) };
                *edge_faces.entry(key).or_insert(0) += 1;
            }
        }
        let edges: Vec<[usize; 2]> = edge_faces.keys().map(|&(a, b)| [a, b]).collect();
        let rest_edge_len: Vec<f32> = edges
            .iter()
            .map(|e| (rest[e[1]] - rest[e[0]]).len())
            .collect();
        let mut adj: Vec<Vec<usize>> = vec![Vec::new(); nv];
        for &[u, v] in &edges {
            adj[u].push(v);
            adj[v].push(u);
        }
        let mut near = vec![vec![false; nv]; nv];
        for s in 0..nv {
            let mut dist = vec![usize::MAX; nv];
            let mut queue = std::collections::VecDeque::new();
            dist[s] = 0;
            queue.push_back(s);
            while let Some(v) = queue.pop_front() {
                if dist[v] >= 1 {
                    continue;
                }
                for &w in &adj[v] {
                    if dist[w] == usize::MAX {
                        dist[w] = dist[v] + 1;
                        queue.push_back(w);
                    }
                }
            }
            for w in 0..nv {
                near[s][w] = dist[w] <= 1;
            }
        }
        // Apply the configured filter rings (boundary surface adjacency).
        let depth = cfg.filter_rings.saturating_sub(1);
        for s in 0..nv {
            let mut dist = vec![usize::MAX; nv];
            let mut queue = std::collections::VecDeque::new();
            dist[s] = 0;
            queue.push_back(s);
            while let Some(v) = queue.pop_front() {
                if dist[v] >= depth {
                    continue;
                }
                for &w in &adj[v] {
                    if dist[w] == usize::MAX {
                        dist[w] = dist[v] + 1;
                        queue.push_back(w);
                    }
                }
            }
            for w in 0..nv {
                near[s][w] = dist[w] <= depth;
            }
        }
        let mut neighbors: Vec<Vec<usize>> = (0..nv).map(|i| vec![i, i]).collect();
        for &(u, v) in &graph_edges {
            neighbors[u].push(v);
            neighbors[v].push(u);
        }
        let dummy_dm = faces
            .iter()
            .map(|_| DmInv {
                m00: 1.0,
                m10: 0.0,
                m01: 0.0,
                m11: 1.0,
            })
            .collect();
        let graph_pairs: Vec<[usize; 2]> = graph_edges.iter().map(|&(a, b)| [a, b]).collect();
        let (component_ids, component_count) = graph_components(nv, &graph_pairs);
        Self {
            rest,
            faces,
            edges,
            hinges: Vec::new(),
            dm_inv: dummy_dm,
            area: Vec::new(),
            mass,
            bending_weight: Vec::new(),
            rest_edge_len,
            pinned: vec![false; nv],
            neighbors,
            near,
            tet: Some(TetData {
                tets,
                dm_inv: tet_dm_inv,
                volume: tet_volume,
                mu,
                lam,
            }),
            component_ids,
            component_count,
        }
    }

    pub(crate) fn vertex_count(&self) -> usize {
        self.rest.len()
    }
    pub(crate) fn face_count(&self) -> usize {
        self.faces.len()
    }
    pub(crate) fn set_pinned(&mut self, vertex: usize, pinned: bool) -> Result<(), String> {
        let slot = self
            .pinned
            .get_mut(vertex)
            .ok_or_else(|| format!("cloth vertex {vertex} out of range"))?;
        *slot = pinned;
        Ok(())
    }
    pub(crate) fn rest_positions(&self) -> &[V3] {
        &self.rest
    }
    fn edge_count(&self) -> usize {
        self.edges.len()
    }

    fn vt_filtered(&self, v: usize, f: usize) -> bool {
        let ff = self.faces[f];
        self.near[v][ff[0]] || self.near[v][ff[1]] || self.near[v][ff[2]]
    }
    fn ee_filtered(&self, ea: usize, eb: usize) -> bool {
        let a = self.edges[ea];
        let b = self.edges[eb];
        self.near[a[0]][b[0]]
            || self.near[a[0]][b[1]]
            || self.near[a[1]][b[0]]
            || self.near[a[1]][b[1]]
    }

    fn edge_ratios(&self, x: &[V3]) -> Vec<f32> {
        self.edges
            .iter()
            .zip(&self.rest_edge_len)
            .map(|(e, &rl)| (x[e[1]] - x[e[0]]).len() / rl)
            .collect()
    }
}

// ---------------------------------------------------------------------------
// Geometry helpers (ported from Warp/NeDO kernels)
// ---------------------------------------------------------------------------

fn triangle_closest_point(a: V3, b: V3, c: V3, p: V3) -> (V3, V3) {
    let ab = b - a;
    let ac = c - a;
    let normal = ab.cross(ac);
    let area_sq = normal.len_sq();
    if area_sq > 0.0 {
        let v = (p - a).cross(ac).dot(normal) / area_sq;
        let w = ab.cross(p - a).dot(normal) / area_sq;
        let u = 1.0 - v - w;
        if u.min(v).min(w) >= 0.0 {
            return (a + ab * v + ac * w, V3::new(u, v, w));
        }
    }
    let vertices = [a, b, c];
    let mut closest = a;
    let mut bary = V3::new(1.0, 0.0, 0.0);
    let mut best = (p - a).len_sq();
    for i in 0..3 {
        let j = (i + 1) % 3;
        let edge = vertices[j] - vertices[i];
        let length_sq = edge.len_sq();
        if length_sq > 0.0 {
            let t = clamp((p - vertices[i]).dot(edge) / length_sq, 0.0, 1.0);
            let point = vertices[i] + edge * t;
            let distance = (p - point).len_sq();
            if distance < best {
                best = distance;
                closest = point;
                let mut b = V3::ZERO;
                b.set(i, 1.0 - t);
                b.set(j, t);
                bary = b;
            }
        }
    }
    (closest, bary)
}

/// Closest points on two segments; returns (s, t) on (a,b) and (c,d).
fn closest_point_edge_edge(a: V3, b: V3, c: V3, d: V3, eps: f32) -> (f32, f32) {
    let d1 = b - a;
    let d2 = d - c;
    let r = a - c;
    let aa = d1.len_sq();
    let ee = d2.len_sq();
    let f = d2.dot(r);
    let eps2 = eps * eps;
    let (mut s, mut t);
    if aa <= eps2 && ee <= eps2 {
        s = 0.0;
        t = 0.0;
    } else if aa <= eps2 {
        s = 0.0;
        t = clamp(f / ee, 0.0, 1.0);
    } else {
        let cc = d1.dot(r);
        if ee <= eps2 {
            t = 0.0;
            s = clamp(-cc / aa, 0.0, 1.0);
        } else {
            let bb = d1.dot(d2);
            let denom = aa * ee - bb * bb;
            s = if denom.abs() > 1e-30 {
                clamp((bb * f - cc * ee) / denom, 0.0, 1.0)
            } else {
                0.0
            };
            t = (bb * s + f) / ee;
            if t < 0.0 {
                t = 0.0;
                s = clamp(-cc / aa, 0.0, 1.0);
            } else if t > 1.0 {
                t = 1.0;
                s = clamp((bb - cc) / aa, 0.0, 1.0);
            }
        }
    }
    // Clamp numerically.
    s = clamp(s, 0.0, 1.0);
    t = clamp(t, 0.0, 1.0);
    (s, t)
}

fn contact_potential(distance: f32, radius: f32, stiffness: f32) -> (f32, f32) {
    let penetration = (radius - distance).max(0.0);
    let load = stiffness * (penetration / radius) * penetration;
    (load * penetration / 3.0, load)
}

fn friction_work(relative: V3, normal: V3, load: f32, epsilon: f32) -> (f32, V3) {
    let tangent = relative - normal * relative.dot(normal);
    let distance = tangent.len();
    let ratio = (distance / epsilon).min(1.0);
    let mut value = load * (distance - epsilon / 3.0);
    let mut derivative = load;
    if distance < epsilon {
        value = load * distance * ratio * (1.0 - ratio / 3.0);
        derivative = load * ratio * (2.0 - ratio);
    }
    let mut gradient = V3::ZERO;
    if distance > 0.0 {
        gradient = tangent * (derivative / distance);
        gradient -= normal * gradient.dot(normal);
    }
    (value, gradient)
}

fn normal_derivative(normal: V3, length: f32, gradient: V3) -> V3 {
    (gradient - normal * normal.dot(gradient)) / length
}

#[allow(clippy::too_many_arguments)]
fn stretching(
    a: V3,
    b: V3,
    dm: DmInv,
    area: f32,
    mu: f32,
    bulk: f32,
    slope: f32,
    compute_values: bool,
    compute_gradient: bool,
) -> (f32, V3, V3) {
    let f0 = a * dm.m00 + b * dm.m10;
    let f1 = a * dm.m01 + b * dm.m11;
    let cross = f0.cross(f1);
    let determinant = cross.len_sq();
    let ratio = determinant.max(1e-20).sqrt();
    let mut value = 0.0;
    let mut g1 = V3::ZERO;
    let mut g2 = V3::ZERO;
    if compute_values {
        let invariant = f0.len_sq() + f1.len_sq();
        let mut density =
            0.5 * mu * (invariant - 2.0 * ratio) + 0.5 * bulk * (ratio - 1.0) * (ratio - 1.0);
        if determinant < 1e-20 {
            density += slope * (determinant - 1e-20);
        }
        value = area * density;
    }
    if compute_gradient {
        let mut derivative = (bulk * (ratio - 1.0) - mu) / (2.0 * ratio);
        if determinant < 1e-20 {
            derivative = slope;
        }
        let p0 = (f0 * mu + f1.cross(cross) * (2.0 * derivative)) * area;
        let p1 = (f1 * mu + cross.cross(f0) * (2.0 * derivative)) * area;
        g1 = p0 * dm.m00 + p1 * dm.m01;
        g2 = p0 * dm.m10 + p1 * dm.m11;
    }
    (value, g1, g2)
}

fn bending(
    x0: V3,
    x1: V3,
    x2: V3,
    x3: V3,
    weight: f32,
    compute_values: bool,
    compute_gradient: bool,
) -> (f32, V3, V3, V3, V3) {
    let a = x2 - x0;
    let b = x3 - x0;
    let c = x3 - x1;
    let d = x2 - x1;
    let first = a.cross(b);
    let second = c.cross(d);
    let edge = x3 - x2;
    let al = first.len();
    let bl = second.len();
    let el = edge.len();
    let mut value = 0.0;
    let mut gi = V3::ZERO;
    let mut gj = V3::ZERO;
    let mut gk = V3::ZERO;
    let mut gl = V3::ZERO;
    if al >= 1e-6 && bl >= 1e-6 && el >= 1e-6 {
        let n1 = first / al;
        let n2 = second / bl;
        let tangent = edge / el;
        let cross = n1.cross(n2);
        let cosine = n1.dot(n2);
        let sine = tangent.dot(cross);
        let angle = sine.atan2(cosine);
        if compute_values {
            value = 0.5 * weight * angle * angle;
        }
        if compute_gradient {
            let scale = weight * angle / (cosine * cosine + sine * sine);
            let dc = -sine * scale;
            let ds = cosine * scale;
            let g1 = normal_derivative(n1, al, n2 * dc + n2.cross(tangent) * ds);
            let g2 = normal_derivative(n2, bl, n1 * dc + tangent.cross(n1) * ds);
            let ge = normal_derivative(tangent, el, cross * ds);
            let ga = b.cross(g1);
            let gb = g1.cross(a);
            let gc = d.cross(g2);
            let gd = g2.cross(c);
            gi = -ga - gb;
            gj = -gc - gd;
            gk = ga + gd - ge;
            gl = gb + gc + ge;
        }
    }
    (value, gi, gj, gk, gl)
}

// ---------------------------------------------------------------------------
// Body (static collision mesh components)
// ---------------------------------------------------------------------------

pub(crate) struct BodyComponent {
    verts: Vec<V3>,
    faces: Vec<[usize; 3]>,
    /// Optional analytic signed-distance shape (mesh fields are then ignored).
    sdf: Option<SdfShape>,
    /// Closed triangle mesh (used for parity sign inside/outside).
    closed: bool,
}

fn mesh_is_closed(faces: &[[usize; 3]]) -> bool {
    let mut edges: BTreeMap<(usize, usize), usize> = BTreeMap::new();
    for f in faces {
        for (a, b) in [(f[0], f[1]), (f[1], f[2]), (f[2], f[0])] {
            let key = if a < b { (a, b) } else { (b, a) };
            *edges.entry(key).or_insert(0) += 1;
        }
    }
    !edges.is_empty() && edges.values().all(|&c| c == 2)
}

fn ray_hits_triangle(origin: V3, dir: V3, a: V3, b: V3, c: V3) -> bool {
    let e1 = b - a;
    let e2 = c - a;
    let p = dir.cross(e2);
    let det = e1.dot(p);
    if det.abs() < 1e-12 {
        return false;
    }
    let inv = 1.0 / det;
    let tv = origin - a;
    let u = tv.dot(p) * inv;
    if !(0.0..=1.0).contains(&u) {
        return false;
    }
    let q = tv.cross(e1);
    let v = dir.dot(q) * inv;
    if v < 0.0 || u + v > 1.0 {
        return false;
    }
    let t = e2.dot(q) * inv;
    t > 1e-6
}

impl BodyComponent {
    pub(crate) fn from_mesh(verts: Vec<V3>, faces: Vec<[usize; 3]>) -> Self {
        assert!(!verts.is_empty() && !faces.is_empty(), "empty mesh body");
        let closed = mesh_is_closed(&faces);
        Self {
            verts,
            faces,
            sdf: None,
            closed,
        }
    }

    fn from_obj(path: &str) -> Self {
        let text = std::fs::read_to_string(path)
            .unwrap_or_else(|e| panic!("failed to read OBJ {path}: {e}"));
        let (verts, faces) = parse_obj(&text);
        Self::from_mesh(verts, faces)
    }

    pub(crate) fn from_sdf(shape: SdfShape) -> Self {
        Self {
            verts: Vec::new(),
            faces: Vec::new(),
            sdf: Some(shape),
            closed: true,
        }
    }

    fn icosphere(radius: f32, subdivisions: usize) -> Self {
        let t = (1.0 + 5.0f32.sqrt()) / 2.0;
        let mut verts = vec![
            V3::new(-1.0, t, 0.0),
            V3::new(1.0, t, 0.0),
            V3::new(-1.0, -t, 0.0),
            V3::new(1.0, -t, 0.0),
            V3::new(0.0, -1.0, t),
            V3::new(0.0, 1.0, t),
            V3::new(0.0, -1.0, -t),
            V3::new(0.0, 1.0, -t),
            V3::new(t, 0.0, -1.0),
            V3::new(t, 0.0, 1.0),
            V3::new(-t, 0.0, -1.0),
            V3::new(-t, 0.0, 1.0),
        ];
        for v in &mut verts {
            *v = v.normalized();
        }
        let mut faces = vec![
            [0, 11, 5],
            [0, 5, 1],
            [0, 1, 7],
            [0, 7, 10],
            [0, 10, 11],
            [1, 5, 9],
            [5, 11, 4],
            [11, 10, 2],
            [10, 7, 6],
            [7, 1, 8],
            [3, 9, 4],
            [3, 4, 2],
            [3, 2, 6],
            [3, 6, 8],
            [3, 8, 9],
            [4, 9, 5],
            [2, 4, 11],
            [6, 2, 10],
            [8, 6, 7],
            [9, 8, 1],
        ];
        for _ in 0..subdivisions {
            let mut mid: BTreeMap<(usize, usize), usize> = BTreeMap::new();
            let mut new_faces = Vec::with_capacity(faces.len() * 4);
            for f in &faces {
                let edge_mid = |a: usize,
                                b: usize,
                                verts: &mut Vec<V3>,
                                mid: &mut BTreeMap<(usize, usize), usize>|
                 -> usize {
                    let key = if a < b { (a, b) } else { (b, a) };
                    *mid.entry(key).or_insert_with(|| {
                        let p = (verts[a] + verts[b]).normalized();
                        verts.push(p);
                        verts.len() - 1
                    })
                };
                let ab = edge_mid(f[0], f[1], &mut verts, &mut mid);
                let bc = edge_mid(f[1], f[2], &mut verts, &mut mid);
                let ca = edge_mid(f[2], f[0], &mut verts, &mut mid);
                new_faces.push([f[0], ab, ca]);
                new_faces.push([f[1], bc, ab]);
                new_faces.push([f[2], ca, bc]);
                new_faces.push([ab, bc, ca]);
            }
            faces = new_faces;
        }
        // Scale and make every face outward-facing.
        for v in &mut verts {
            *v = *v * radius;
        }
        for f in &mut faces {
            let n = (verts[f[1]] - verts[f[0]]).cross(verts[f[2]] - verts[f[0]]);
            if n.dot(verts[f[0]] + verts[f[1]] + verts[f[2]]) < 0.0 {
                f.swap(1, 2);
            }
        }
        Self::from_mesh(verts, faces)
    }

    fn ground_box(side: f32, thickness: f32) -> Self {
        let hx = side * 0.5;
        let hz = side * 0.5;
        let y0 = -thickness;
        let y1 = 0.0;
        let verts = vec![
            V3::new(-hx, y0, -hz),
            V3::new(hx, y0, -hz),
            V3::new(hx, y0, hz),
            V3::new(-hx, y0, hz),
            V3::new(-hx, y1, -hz),
            V3::new(hx, y1, -hz),
            V3::new(hx, y1, hz),
            V3::new(-hx, y1, hz),
        ];
        let mut faces = vec![
            [4, 5, 6],
            [4, 6, 7],
            [0, 2, 1],
            [0, 3, 2],
            [0, 1, 5],
            [0, 5, 4],
            [1, 2, 6],
            [1, 6, 5],
            [2, 3, 7],
            [2, 7, 6],
            [3, 0, 4],
            [3, 4, 7],
        ];
        let center = V3::new(0.0, (y0 + y1) * 0.5, 0.0);
        for f in &mut faces {
            let n = (verts[f[1]] - verts[f[0]]).cross(verts[f[2]] - verts[f[0]]);
            let fc = (verts[f[0]] + verts[f[1]] + verts[f[2]]) / 3.0;
            if n.dot(fc - center) < 0.0 {
                f.swap(1, 2);
            }
        }
        Self::from_mesh(verts, faces)
    }

    fn translate(&mut self, offset: V3) {
        if let Some(sdf) = &mut self.sdf {
            sdf.translate(offset);
        }
        for v in &mut self.verts {
            *v += offset;
        }
    }

    /// Closest surface point and outward normal; `gap` is signed distance
    /// (positive outside, negative inside).
    fn query(&self, p: V3) -> (V3, V3, f32) {
        if let Some(sdf) = &self.sdf {
            return sdf.query(p);
        }
        let mut best_d2 = f32::INFINITY;
        let mut best_point = self.verts[0];
        let mut best_face_n = V3::new(0.0, 1.0, 0.0);
        for f in &self.faces {
            let a = self.verts[f[0]];
            let b = self.verts[f[1]];
            let c = self.verts[f[2]];
            let (cl, _) = triangle_closest_point(a, b, c, p);
            let d2 = (p - cl).len_sq();
            if d2 < best_d2 {
                best_d2 = d2;
                best_point = cl;
                best_face_n = (b - a).cross(c - a).normalized();
            }
        }
        let dist = best_d2.sqrt();
        let rel = p - best_point;
        let inside = if self.closed {
            let dir = V3::new(1.0, 0.000_123, 0.000_357).normalized();
            let mut hits = 0usize;
            for f in &self.faces {
                if ray_hits_triangle(p, dir, self.verts[f[0]], self.verts[f[1]], self.verts[f[2]]) {
                    hits += 1;
                }
            }
            hits % 2 == 1
        } else {
            rel.dot(best_face_n) < 0.0
        };
        let normal = if dist > 1e-7 {
            if inside {
                (best_point - p) / dist
            } else {
                (p - best_point) / dist
            }
        } else if inside {
            -best_face_n
        } else {
            best_face_n
        };
        let gap = if inside { -dist } else { dist };
        (best_point, normal, gap)
    }
}

pub(crate) struct Body {
    components: Vec<BodyComponent>,
}

impl Body {
    fn all_vertices(&self) -> Vec<V3> {
        let mut out = Vec::new();
        for c in &self.components {
            out.extend_from_slice(&c.verts);
        }
        out
    }

    fn query(&self, cloth: &[V3]) -> BodyContact {
        let shapes = self.components.len();
        let mut bc = BodyContact {
            shapes,
            points: vec![V3::ZERO; cloth.len() * shapes],
            normals: vec![V3::ZERO; cloth.len() * shapes],
            displacement: vec![V3::ZERO; cloth.len() * shapes],
        };
        for (i, &p) in cloth.iter().enumerate() {
            for (s, comp) in self.components.iter().enumerate() {
                let (closest, normal, _gap) = comp.query(p);
                bc.points[i * shapes + s] = closest;
                bc.normals[i * shapes + s] = normal;
            }
        }
        bc
    }

    /// Minimum signed distance over all components (most penetrating wins).
    fn min_signed_distance(&self, p: V3) -> f32 {
        self.components
            .iter()
            .map(|c| c.query(p).2)
            .fold(f32::INFINITY, f32::min)
    }
}

struct BodyContact {
    shapes: usize,
    points: Vec<V3>,
    normals: Vec<V3>,
    displacement: Vec<V3>,
}

// ---------------------------------------------------------------------------
// Contact detection & pairs
// ---------------------------------------------------------------------------

#[derive(Clone, Default)]
struct ContactPairs {
    vt: Vec<(usize, usize)>,
    ee: Vec<(usize, usize)>,
}

impl ContactPairs {
    #[cfg(test)]
    fn len(&self) -> usize {
        self.vt.len() + self.ee.len()
    }
}

#[derive(Clone)]
struct Snapshot {
    reference: Vec<V3>,
    contacts: ContactPairs,
}

fn detect_contacts(model: &ClothModel, pos: &[V3], radius: f32, cfg: &Config) -> ContactPairs {
    if cfg.broad_phase && radius > 0.0 {
        detect_contacts_grid(model, pos, radius, cfg)
    } else {
        detect_contacts_brute(model, pos, radius, cfg)
    }
}

fn detect_contacts_brute(
    model: &ClothModel,
    pos: &[V3],
    radius: f32,
    cfg: &Config,
) -> ContactPairs {
    let nf = model.face_count();
    let ne = model.edge_count();
    let r2 = radius * radius;
    let mut vt = Vec::new();
    for v in 0..pos.len() {
        let p = pos[v];
        for f in 0..nf {
            if model.vt_filtered(v, f) {
                continue;
            }
            let ff = model.faces[f];
            let a = pos[ff[0]];
            let b = pos[ff[1]];
            let c = pos[ff[2]];
            let lo = a.min_comp(b).min_comp(c);
            let hi = a.max_comp(b).max_comp(c);
            let gap = lo - p;
            let gap2 = p - hi;
            let g = V3::new(
                gap.x().max(gap2.x()).max(0.0),
                gap.y().max(gap2.y()).max(0.0),
                gap.z().max(gap2.z()).max(0.0),
            );
            if g.len_sq() >= r2 {
                continue;
            }
            let (cl, _) = triangle_closest_point(a, b, c, p);
            if (p - cl).len_sq() < r2 {
                vt.push((v, f));
            }
        }
    }
    let mut ee = Vec::new();
    for ea in 0..ne {
        let a0 = pos[model.edges[ea][0]];
        let a1 = pos[model.edges[ea][1]];
        let lo1 = a0.min_comp(a1);
        let hi1 = a0.max_comp(a1);
        for eb in (ea + 1)..ne {
            if model.ee_filtered(ea, eb) {
                continue;
            }
            let b0 = pos[model.edges[eb][0]];
            let b1 = pos[model.edges[eb][1]];
            let lo2 = b0.min_comp(b1);
            let hi2 = b0.max_comp(b1);
            let gap = lo1 - hi2;
            let gap2 = lo2 - hi1;
            let g = V3::new(
                gap.x().max(gap2.x()).max(0.0),
                gap.y().max(gap2.y()).max(0.0),
                gap.z().max(gap2.z()).max(0.0),
            );
            if g.len_sq() >= r2 {
                continue;
            }
            let (s, t) = closest_point_edge_edge(a0, a1, b0, b1, cfg.edge_eps);
            let sep = (a0 + (a1 - a0) * s) - (b0 + (b1 - b0) * t);
            if sep.len_sq() < r2 {
                ee.push((ea, eb));
            }
        }
    }
    ContactPairs { vt, ee }
}

const MAX_CELLS_PER_PRIMITIVE: i64 = 4096;

type GridCell = (i32, i32, i32);

fn cell_of(p: V3, inv: f32) -> GridCell {
    (
        (p.x() * inv).floor() as i32,
        (p.y() * inv).floor() as i32,
        (p.z() * inv).floor() as i32,
    )
}

fn cell_span(lo: V3, hi: V3, inv: f32) -> Option<(GridCell, GridCell)> {
    let a = cell_of(lo, inv);
    let b = cell_of(hi, inv);
    let nx = (b.0 as i64 - a.0 as i64 + 1).max(1);
    let ny = (b.1 as i64 - a.1 as i64 + 1).max(1);
    let nz = (b.2 as i64 - a.2 as i64 + 1).max(1);
    if nx.saturating_mul(ny).saturating_mul(nz) > MAX_CELLS_PER_PRIMITIVE {
        return None;
    }
    Some((a, b))
}

fn grid_hash_insert(
    hash: &mut std::collections::HashMap<GridCell, Vec<usize>>,
    lo: V3,
    hi: V3,
    inv: f32,
    id: usize,
) -> bool {
    let Some((a, b)) = cell_span(lo, hi, inv) else {
        return false;
    };
    for x in a.0..=b.0 {
        for y in a.1..=b.1 {
            for z in a.2..=b.2 {
                hash.entry((x, y, z)).or_default().push(id);
            }
        }
    }
    true
}

/// Uniform-grid spatial hash broad phase for cloth VT/EE self contacts.
/// Faces/edges are inserted into the cells covered by their radius-expanded
/// AABBs; vertices/edges query the cells of their unexpanded AABB. Any pair
/// within `radius` therefore shares at least one cell. Primitive boxes that
/// span too many cells fall back to a "large" list tested against everything.
fn detect_contacts_grid(model: &ClothModel, pos: &[V3], radius: f32, cfg: &Config) -> ContactPairs {
    let nv = pos.len();
    let nf = model.face_count();
    let ne = model.edge_count();
    let r2 = radius * radius;
    let cell = radius.max(1e-4);
    let inv = 1.0 / cell;
    let pad = V3::new(radius, radius, radius);

    // Hash expanded face boxes.
    let mut face_hash: std::collections::HashMap<GridCell, Vec<usize>> =
        std::collections::HashMap::new();
    let mut large_faces = Vec::new();
    let mut face_lo = Vec::with_capacity(nf);
    let mut face_hi = Vec::with_capacity(nf);
    for (f, ff) in model.faces.iter().enumerate() {
        let ff = *ff;
        let lo = pos[ff[0]].min_comp(pos[ff[1]]).min_comp(pos[ff[2]]);
        let hi = pos[ff[0]].max_comp(pos[ff[1]]).max_comp(pos[ff[2]]);
        face_lo.push(lo);
        face_hi.push(hi);
        if !grid_hash_insert(&mut face_hash, lo - pad, hi + pad, inv, f) {
            large_faces.push(f);
        }
    }

    let mut vt = Vec::new();
    let mut marks = vec![0usize; nf];
    for (stamp, v) in (0..nv).enumerate() {
        let stamp = stamp + 1;
        let p = pos[v];
        let c = cell_of(p, inv);
        let mut test_face = |f: usize, vt: &mut Vec<(usize, usize)>| {
            if marks[f] == stamp {
                return;
            }
            marks[f] = stamp;
            if model.vt_filtered(v, f) {
                return;
            }
            let lo = face_lo[f];
            let hi = face_hi[f];
            let gap = lo - p;
            let gap2 = p - hi;
            let g = V3::new(
                gap.x().max(gap2.x()).max(0.0),
                gap.y().max(gap2.y()).max(0.0),
                gap.z().max(gap2.z()).max(0.0),
            );
            if g.len_sq() >= r2 {
                return;
            }
            let ff = model.faces[f];
            let (cl, _) = triangle_closest_point(pos[ff[0]], pos[ff[1]], pos[ff[2]], p);
            if (p - cl).len_sq() < r2 {
                vt.push((v, f));
            }
        };
        if let Some(list) = face_hash.get(&c) {
            for &f in list {
                test_face(f, &mut vt);
            }
        }
        for &f in &large_faces {
            test_face(f, &mut vt);
        }
    }

    // Hash expanded edge boxes.
    let mut edge_hash: std::collections::HashMap<GridCell, Vec<usize>> =
        std::collections::HashMap::new();
    let mut large_edges = Vec::new();
    let mut edge_lo = Vec::with_capacity(ne);
    let mut edge_hi = Vec::with_capacity(ne);
    for e in 0..ne {
        let a = pos[model.edges[e][0]];
        let b = pos[model.edges[e][1]];
        let lo = a.min_comp(b);
        let hi = a.max_comp(b);
        edge_lo.push(lo);
        edge_hi.push(hi);
        if !grid_hash_insert(&mut edge_hash, lo - pad, hi + pad, inv, e) {
            large_edges.push(e);
        }
    }

    let mut ee = Vec::new();
    let mut candidates: Vec<usize> = Vec::new();
    for ea in 0..ne {
        let lo1 = edge_lo[ea];
        let hi1 = edge_hi[ea];
        candidates.clear();
        if let Some((a, b)) = cell_span(lo1, hi1, inv) {
            for x in a.0..=b.0 {
                for y in a.1..=b.1 {
                    for z in a.2..=b.2 {
                        if let Some(list) = edge_hash.get(&(x, y, z)) {
                            for &eb in list {
                                if eb > ea {
                                    candidates.push(eb);
                                }
                            }
                        }
                    }
                }
            }
        } else {
            candidates.extend((ea + 1)..ne);
        }
        for &eb in &large_edges {
            if eb > ea {
                candidates.push(eb);
            }
        }
        candidates.sort_unstable();
        candidates.dedup();
        let a0 = pos[model.edges[ea][0]];
        let a1 = pos[model.edges[ea][1]];
        for &eb in &candidates {
            if model.ee_filtered(ea, eb) {
                continue;
            }
            let lo2 = edge_lo[eb];
            let hi2 = edge_hi[eb];
            let gap = lo1 - hi2;
            let gap2 = lo2 - hi1;
            let g = V3::new(
                gap.x().max(gap2.x()).max(0.0),
                gap.y().max(gap2.y()).max(0.0),
                gap.z().max(gap2.z()).max(0.0),
            );
            if g.len_sq() >= r2 {
                continue;
            }
            let b0 = pos[model.edges[eb][0]];
            let b1 = pos[model.edges[eb][1]];
            let (s, t) = closest_point_edge_edge(a0, a1, b0, b1, cfg.edge_eps);
            let sep = (a0 + (a1 - a0) * s) - (b0 + (b1 - b0) * t);
            if sep.len_sq() < r2 {
                ee.push((ea, eb));
            }
        }
    }
    ContactPairs { vt, ee }
}

// ---------------------------------------------------------------------------
// Energy & gradient
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Default)]
pub(crate) struct EnergyTerms(pub [f64; 13]);

impl EnergyTerms {
    pub(crate) fn total(&self) -> f64 {
        self.0.iter().sum()
    }
}

struct BodyTerms {
    energy: f32,
    work: f32,
    contact_grad: V3,
    slip_grad: V3,
}

fn body_terms(x_i: V3, current_i: V3, bc: &BodyContact, i: usize, cfg: &Config) -> BodyTerms {
    let mut out = BodyTerms {
        energy: 0.0,
        work: 0.0,
        contact_grad: V3::ZERO,
        slip_grad: V3::ZERO,
    };
    let epsilon = cfg.friction_eps * cfg.dt;
    for s in 0..bc.shapes {
        let k = i * bc.shapes + s;
        let normal = bc.normals[k];
        let gap = (x_i - bc.points[k]).dot(normal);
        let (value, load) =
            contact_potential(gap, cfg.body_contact_radius, cfg.body_contact_stiffness);
        if load > 0.0 {
            out.energy += value;
            out.contact_grad -= normal * load;
            let relative = x_i - current_i - bc.displacement[k];
            let (fval, fgrad) = friction_work(relative, normal, cfg.friction * load, epsilon);
            out.work += fval;
            out.slip_grad += fgrad;
        }
    }
    out
}

impl ClothModel {
    /// Energy and analytical gradient of NeDO's incremental potential.
    #[allow(clippy::too_many_arguments)]
    fn energy_and_grad(
        &self,
        x: &[V3],
        inertial: &[V3],
        current: &[V3],
        body: Option<&BodyContact>,
        contacts: &ContactPairs,
        cfg: &Config,
        compute_energy: bool,
    ) -> (Vec<V3>, EnergyTerms) {
        let nv = self.vertex_count();
        let dt = cfg.dt;
        let inv_dt2 = 1.0 / (dt * dt);
        let mut grad = vec![V3::ZERO; nv];
        let mut terms = [0.0f64; 13];
        let mut acc = |idx: usize, v: f32| {
            if compute_energy {
                terms[idx] += v as f64;
            }
        };

        // Vertex terms: inertia, gravity, body contact.
        for i in 0..nv {
            let disp = x[i] - inertial[i];
            acc(0, self.mass[i] * disp.len_sq() * 0.5 * inv_dt2);
            acc(3, cfg.gravity * self.mass[i] * x[i].y());
            grad[i] += disp * (self.mass[i] * inv_dt2);
            let gy = grad[i].y() + cfg.gravity * self.mass[i];
            grad[i].set(1, gy);
            if let Some(bc) = body {
                let bt = body_terms(x[i], current[i], bc, i, cfg);
                acc(4, bt.energy);
                acc(5, bt.work);
                grad[i] += bt.contact_grad + bt.slip_grad;
            }
        }

        // Cloth stretching + bending, or stable neo-Hookean tet elasticity.
        if let Some(tet) = &self.tet {
            for (ti, &[i, j, k, l]) in tet.tets.iter().enumerate() {
                let dm = &tet.dm_inv[ti];
                let e1 = x[j] - x[i];
                let e2 = x[k] - x[i];
                let e3 = x[l] - x[i];
                // F = [e1 e2 e3] * dm_inv; columns of F.
                let f0 = e1 * dm[0] + e2 * dm[3] + e3 * dm[6];
                let f1 = e1 * dm[1] + e2 * dm[4] + e3 * dm[7];
                let f2 = e1 * dm[2] + e2 * dm[5] + e3 * dm[8];
                let c0 = f1.cross(f2);
                let c1 = f2.cross(f0);
                let c2 = f0.cross(f1);
                let mu = tet.mu;
                let lam = tet.lam;
                let stretch = f0.dot(c0) - 1.0 - mu / lam;
                let invariant = f0.len_sq() + f1.len_sq() + f2.len_sq();
                let vol = tet.volume[ti];
                let value = vol
                    * (0.5 * mu * (invariant - 3.0) + 0.5 * lam * stretch * stretch
                        - 0.5 * mu * mu / lam);
                acc(10, value);
                let pressure = lam * stretch;
                let s0 = f0 * mu + c0 * pressure;
                let s1 = f1 * mu + c1 * pressure;
                let s2 = f2 * mu + c2 * pressure;
                // h = volume * stress * dm_inv^T; columns map to (j, k, l).
                let gj = (s0 * dm[0] + s1 * dm[1] + s2 * dm[2]) * vol;
                let gk = (s0 * dm[3] + s1 * dm[4] + s2 * dm[5]) * vol;
                let gl = (s0 * dm[6] + s1 * dm[7] + s2 * dm[8]) * vol;
                grad[i] -= gj + gk + gl;
                grad[j] += gj;
                grad[k] += gk;
                grad[l] += gl;
            }
        } else {
            let mu = cfg.tri_ke;
            let bulk = cfg.tri_ka + cfg.tri_ke;
            let slope = (bulk * (1e-10 - 1.0) - cfg.tri_ke) / 2e-10;
            for f in 0..self.faces.len() {
                let [i, j, k] = self.faces[f];
                let a = x[j] - x[i];
                let b = x[k] - x[i];
                let (value, g1, g2) = stretching(
                    a,
                    b,
                    self.dm_inv[f],
                    self.area[f],
                    mu,
                    bulk,
                    slope,
                    compute_energy,
                    true,
                );
                acc(1, value);
                grad[i] -= g1 + g2;
                grad[j] += g1;
                grad[k] += g2;
            }
            for (h, hinge) in self.hinges.iter().enumerate() {
                let [i, j, k, l] = *hinge;
                let (value, gi, gj, gk, gl) = bending(
                    x[i],
                    x[j],
                    x[k],
                    x[l],
                    self.bending_weight[h],
                    compute_energy,
                    true,
                );
                acc(2, value);
                grad[i] += gi;
                grad[j] += gj;
                grad[k] += gk;
                grad[l] += gl;
            }
        }

        // Cloth-cloth contact / friction.
        if cfg.cloth_contact_stiffness != 0.0 {
            let epsilon = cfg.friction_eps * dt;
            let cloth_friction = cfg.cloth_friction.unwrap_or(cfg.friction);
            for &(v, f) in &contacts.vt {
                let ff = self.faces[f];
                let ids = [v, ff[0], ff[1], ff[2]];
                let p = x[ids[0]];
                let a = x[ids[1]];
                let b = x[ids[2]];
                let c = x[ids[3]];
                let (cl, bary) = triangle_closest_point(a, b, c, p);
                let sep = p - cl;
                let weights = [1.0, -bary.x(), -bary.y(), -bary.z()];
                self.accumulate_cloth_contact(
                    x,
                    current,
                    ids,
                    weights,
                    sep,
                    cfg,
                    cloth_friction,
                    epsilon,
                    &mut grad,
                    &mut terms,
                    compute_energy,
                );
            }
            for &(ea, eb) in &contacts.ee {
                let a = self.edges[ea];
                let b = self.edges[eb];
                let ids = [a[0], a[1], b[0], b[1]];
                let pa0 = x[ids[0]];
                let pa1 = x[ids[1]];
                let pb0 = x[ids[2]];
                let pb1 = x[ids[3]];
                let (s, t) = closest_point_edge_edge(pa0, pa1, pb0, pb1, cfg.edge_eps);
                let sep = (pa0 + (pa1 - pa0) * s) - (pb0 + (pb1 - pb0) * t);
                let weights = [1.0 - s, s, t - 1.0, -t];
                self.accumulate_cloth_contact(
                    x,
                    current,
                    ids,
                    weights,
                    sep,
                    cfg,
                    cloth_friction,
                    epsilon,
                    &mut grad,
                    &mut terms,
                    compute_energy,
                );
            }
        }
        (grad, EnergyTerms(terms))
    }

    #[allow(clippy::too_many_arguments)]
    fn accumulate_cloth_contact(
        &self,
        x: &[V3],
        current: &[V3],
        ids: [usize; 4],
        weights: [f32; 4],
        separation: V3,
        cfg: &Config,
        cloth_friction: f32,
        epsilon: f32,
        grad: &mut [V3],
        terms: &mut [f64; 13],
        compute_energy: bool,
    ) {
        let distance = separation.len();
        if !distance.is_finite() || distance >= cfg.cloth_contact_radius {
            return;
        }
        let (value, mut load) = contact_potential(
            distance,
            cfg.cloth_contact_radius,
            cfg.cloth_contact_stiffness,
        );
        let normal = if distance > 0.0 {
            separation / distance
        } else {
            load = 0.0;
            V3::ZERO
        };
        let mut relative = V3::ZERO;
        for k in 0..4 {
            relative += (x[ids[k]] - current[ids[k]]) * weights[k];
        }
        let (work, slip_gradient) = friction_work(relative, normal, cloth_friction * load, epsilon);
        let force = -normal * load + slip_gradient;
        for k in 0..4 {
            grad[ids[k]] += force * weights[k];
        }
        if compute_energy {
            terms[6] += value as f64;
            terms[7] += work as f64;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn energy_and_grad_with_stitches(
        &self,
        x: &[V3],
        inertial: &[V3],
        current: &[V3],
        body: Option<&BodyContact>,
        contacts: &ContactPairs,
        cfg: &Config,
        stitches: &StitchData,
        compute_energy: bool,
        attachment_targets: Option<&[V3]>,
    ) -> (Vec<V3>, EnergyTerms) {
        let (mut grad, mut terms) =
            self.energy_and_grad(x, inertial, current, body, contacts, cfg, compute_energy);
        stitches.apply(
            x,
            &mut grad,
            &mut terms.0,
            compute_energy,
            attachment_targets,
        );
        (grad, terms)
    }
}

// ---------------------------------------------------------------------------
// DAT: divide and truncate (separator planes + swept-radius truncation)
// ---------------------------------------------------------------------------

const SEPARATION_EPS: f32 = 1e-6;
const FP32_EPS: f32 = 1.1920929e-7;

fn separation_eps(scale: f32) -> f32 {
    SEPARATION_EPS.max(4.0 * FP32_EPS * scale)
}

fn certify_separator(raw_n: V3, pos: &[V3], neg: &[V3]) -> (bool, V3, V3, f32) {
    let length = raw_n.len();
    if length <= 1e-9 {
        return (false, V3::ZERO, neg[0], 0.0);
    }
    let n = raw_n / length;
    let origin = neg[0];
    let mut pos_min = n.dot(pos[0] - origin);
    for &p in &pos[1..] {
        let proj = n.dot(p - origin);
        if proj < pos_min {
            pos_min = proj;
        }
    }
    let mut neg_support = neg[0];
    let mut neg_max = 0.0f32;
    for &v in &neg[1..] {
        let proj = n.dot(v - origin);
        if proj > neg_max {
            neg_max = proj;
            neg_support = v;
        }
    }
    let gap = pos_min - neg_max;
    (gap > 0.0, n, neg_support, gap)
}

fn certify_unoriented(axis: V3, pos: &[V3], neg: &[V3]) -> (bool, V3, V3, f32) {
    let r = certify_separator(axis, pos, neg);
    if r.0 {
        r
    } else {
        certify_separator(-axis, pos, neg)
    }
}

fn feature_cross(u: V3, v: V3) -> V3 {
    let u2 = u.len_sq();
    let v2 = v.len_sq();
    if u2 <= 1e-18 || v2 <= 1e-18 {
        return V3::ZERO;
    }
    let c = u.cross(v);
    let c2 = c.len_sq();
    if c2 <= 1e-8 * u2 * v2 {
        V3::ZERO
    } else {
        c / c2.sqrt()
    }
}

fn closest_on_segment(p: V3, a: V3, b: V3) -> V3 {
    let d = b - a;
    let d2 = d.len_sq();
    if d2 <= 1e-18 {
        return a;
    }
    if (p - a).len_sq() <= (p - b).len_sq() {
        let t = clamp((p - a).dot(d) / d2, 0.0, 1.0);
        a + d * t
    } else {
        let t = clamp((p - b).dot(-d) / d2, 0.0, 1.0);
        b - d * t
    }
}

fn vt_separator(v: V3, a: V3, b: V3, c: V3, eps: f32) -> (V3, V3, f32) {
    let pv = [v];
    let tri = [a, b, c];
    let (closest, _) = triangle_closest_point(a, b, c, v);
    let axis0 = v - closest;
    let (valid, best_n, best_support, best_gap) = certify_unoriented(axis0, &pv, &tri);
    if valid && best_gap >= 2.0 * eps {
        return (best_n, best_support, best_gap);
    }
    let (mut best_n, mut best_support, mut best_gap) = if valid {
        (best_n, best_support, best_gap)
    } else {
        (V3::ZERO, a, 0.0)
    };
    let face_n = feature_cross(b - a, c - a);
    for i in 0..4 {
        let axis = match i {
            0 => face_n,
            1 => face_n.cross(b - a),
            2 => face_n.cross(c - a),
            _ => face_n.cross(c - b),
        };
        let (ok, n, support, gap) = certify_unoriented(axis, &pv, &tri);
        if ok && gap > best_gap {
            best_n = n;
            best_support = support;
            best_gap = gap;
        }
    }
    (best_n, best_support, best_gap)
}

fn ee_separator(a0: V3, a1: V3, b0: V3, b1: V3, eps: f32) -> (V3, V3, f32) {
    let ea = [a0, a1];
    let eb = [b0, b1];
    let da = a1 - a0;
    let db = b1 - b0;
    let (s, t) = closest_point_edge_edge(a0, a1, b0, b1, 1e-18);
    let axis0 = (a0 + da * s) - (b0 + db * t);
    let (mut best_valid, mut best_n, mut best_support, mut best_gap) =
        certify_unoriented(axis0, &ea, &eb);
    if best_valid && best_gap >= 2.0 * eps {
        return (best_n, best_support, best_gap);
    }
    if !best_valid {
        best_gap = 0.0;
    }
    let da2 = da.len_sq();
    let db2 = db.len_sq();
    let cross_axis = feature_cross(db, da);
    for i in 1..8 {
        let axis = match i {
            1 => cross_axis,
            2 => a0 - closest_on_segment(a0, b0, b1),
            3 => a1 - closest_on_segment(a1, b0, b1),
            4 => closest_on_segment(b0, a0, a1) - b0,
            5 => closest_on_segment(b1, a0, a1) - b1,
            6 => {
                if da2 > 1e-18 {
                    axis0 - da * (axis0.dot(da) / da2)
                } else {
                    V3::ZERO
                }
            }
            _ => {
                if db2 > 1e-18 {
                    axis0 - db * (axis0.dot(db) / db2)
                } else {
                    V3::ZERO
                }
            }
        };
        let (valid, n, support, gap) = certify_unoriented(axis, &ea, &eb);
        if valid && gap > best_gap {
            best_valid = true;
            best_n = n;
            best_support = support;
            best_gap = gap;
        }
    }
    let _ = best_valid;
    (best_n, best_support, best_gap)
}

fn division_plane(
    n: V3,
    neg_support: V3,
    gap: f32,
    pos_approach: f32,
    neg_approach: f32,
    eps: f32,
) -> (V3, f32) {
    let mut ratio = 0.5;
    if gap >= 2.0 * eps {
        let total = pos_approach + neg_approach;
        if total > 0.0 {
            ratio = neg_approach / total;
        }
        let lo = 0.05f32.max(eps / gap);
        ratio = clamp(ratio, lo, 1.0 - lo);
    }
    (neg_support + n * (ratio * gap), ratio)
}

fn plane_truncation_t(v: V3, dv: V3, n: V3, plane: V3, gamma: f32, min_dist: f32) -> f32 {
    let s0 = n.dot(v - plane) - min_dist;
    let s1 = s0 + n.dot(dv);
    if s0 < 0.0 {
        if s1 >= s0 {
            return 1.0;
        }
        return 0.0;
    }
    if s1 >= 0.0 {
        return 1.0;
    }
    clamp((s0 / (s0 - s1)) * gamma, 0.0, 1.0)
}

#[allow(clippy::too_many_arguments)]
fn vt_division_plane(
    v: V3,
    dv: V3,
    t0: V3,
    dt0: V3,
    t1: V3,
    dt1: V3,
    t2: V3,
    dt2: V3,
) -> Option<(V3, V3, f32)> {
    let scale = 1.0f32
        .max(v.abs().x().max(v.abs().y()).max(v.abs().z()))
        .max(t0.abs().x().max(t0.abs().y()).max(t0.abs().z()))
        .max(t1.abs().x().max(t1.abs().y()).max(t1.abs().z()))
        .max(t2.abs().x().max(t2.abs().y()).max(t2.abs().z()));
    let eps = separation_eps(scale);
    let (n, support, gap) = vt_separator(v, t0, t1, t2, eps);
    if gap <= 0.0 {
        return None;
    }
    let v_approach = (-n.dot(dv)).max(0.0);
    let t_approach = n.dot(dt0).max(n.dot(dt1)).max(n.dot(dt2)).max(0.0);
    let (plane, _) = division_plane(n, support, gap, v_approach, t_approach, eps);
    Some((n, plane, eps))
}

#[allow(clippy::too_many_arguments)]
fn ee_division_plane(
    a0: V3,
    da0: V3,
    a1: V3,
    da1: V3,
    b0: V3,
    db0: V3,
    b1: V3,
    db1: V3,
) -> Option<(V3, V3, f32)> {
    let scale = 1.0f32
        .max(a0.abs().x().max(a0.abs().y()).max(a0.abs().z()))
        .max(a1.abs().x().max(a1.abs().y()).max(a1.abs().z()))
        .max(b0.abs().x().max(b0.abs().y()).max(b0.abs().z()))
        .max(b1.abs().x().max(b1.abs().y()).max(b1.abs().z()))
        .max(1.0);
    let eps = separation_eps(scale);
    let (n, support, gap) = ee_separator(a0, a1, b0, b1, eps);
    if gap <= 0.0 {
        return None;
    }
    let a_approach = (-n.dot(da0)).max(-n.dot(da1)).max(0.0);
    let b_approach = n.dot(db0).max(n.dot(db1)).max(0.0);
    let (plane, _) = division_plane(n, support, gap, a_approach, b_approach, eps);
    Some((n, plane, eps))
}

struct DatResult {
    positions: Vec<V3>,
    needs_refresh: bool,
}

/// NeDO DAT projection: clip update directions by separator planes of every
/// contact pair, then truncate so no vertex leaves its reference ball.
fn dat_project(
    model: &ClothModel,
    snapshot: &Snapshot,
    proposed: &[V3],
    current: &[V3],
    cfg: &Config,
) -> DatResult {
    let nv = current.len();
    let displacement: Vec<V3> = (0..nv).map(|i| proposed[i] - current[i]).collect();
    let mut fractions = vec![1.0f32; nv];
    let gamma = cfg.dat_gamma;

    for &(v, f) in &snapshot.contacts.vt {
        let ff = model.faces[f];
        if let Some((normal, plane, eps)) = vt_division_plane(
            current[v],
            displacement[v],
            current[ff[0]],
            displacement[ff[0]],
            current[ff[1]],
            displacement[ff[1]],
            current[ff[2]],
            displacement[ff[2]],
        ) {
            let t = plane_truncation_t(current[v], displacement[v], normal, plane, gamma, eps);
            if t < 1.0 {
                fractions[v] = fractions[v].min(t);
            }
            for &corner in &ff {
                let t = plane_truncation_t(
                    current[corner],
                    displacement[corner],
                    -normal,
                    plane,
                    gamma,
                    eps,
                );
                if t < 1.0 {
                    fractions[corner] = fractions[corner].min(t);
                }
            }
        }
    }
    for &(ea, eb) in &snapshot.contacts.ee {
        let a = model.edges[ea];
        let b = model.edges[eb];
        if let Some((normal, plane, eps)) = ee_division_plane(
            current[a[0]],
            displacement[a[0]],
            current[a[1]],
            displacement[a[1]],
            current[b[0]],
            displacement[b[0]],
            current[b[1]],
            displacement[b[1]],
        ) {
            for &id in &a {
                let t =
                    plane_truncation_t(current[id], displacement[id], normal, plane, gamma, eps);
                if t < 1.0 {
                    fractions[id] = fractions[id].min(t);
                }
            }
            for &id in &b {
                let t =
                    plane_truncation_t(current[id], displacement[id], -normal, plane, gamma, eps);
                if t < 1.0 {
                    fractions[id] = fractions[id].min(t);
                }
            }
        }
    }

    let radius = gamma * cfg.query_radius * 0.5;
    let refresh_radius = radius * (1.0 - 1e-6);
    let mut positions = Vec::with_capacity(nv);
    let mut needs_refresh = false;
    let r2 = radius * radius;
    for i in 0..nv {
        let point = current[i];
        let direction = displacement[i] * fractions[i];
        let offset = point - snapshot.reference[i];
        let a = direction.len_sq();
        let b = 2.0 * offset.dot(direction);
        let c = offset.len_sq() - r2;
        let mut budget = 1.0f32;
        if (offset + direction).len() > radius && a > 0.0 {
            let disc = (b * b - 4.0 * a * c).max(0.0).sqrt();
            let root = if b >= 0.0 {
                -2.0 * c / (b + disc).max(1e-30)
            } else {
                (-b + disc) / (2.0 * a).max(1e-30)
            };
            budget = clamp(root, 0.0, 1.0);
        }
        let pos = point + direction * budget;
        if budget < 1.0 || (pos - snapshot.reference[i]).len() >= refresh_radius {
            needs_refresh = true;
        }
        positions.push(pos);
    }
    DatResult {
        positions,
        needs_refresh,
    }
}

// ---------------------------------------------------------------------------
// Config / solver
// ---------------------------------------------------------------------------

pub(crate) fn empty_body() -> Body {
    Body {
        components: Vec::new(),
    }
}

/// Builds a collision body from prepared SDF or triangle-mesh components.
pub(crate) fn body_from_components(components: Vec<BodyComponent>) -> Body {
    Body { components }
}

#[derive(Clone, Debug)]
pub(crate) struct Config {
    pub dt: f32,
    pub gravity: f32,
    pub damping_rate: f32,
    pub density: f32,
    pub tri_ke: f32,
    pub tri_ka: f32,
    pub edge_ke: f32,
    pub friction: f32,
    pub cloth_friction: Option<f32>,
    pub body_contact_radius: f32,
    pub body_contact_stiffness: f32,
    pub cloth_contact_radius: f32,
    pub cloth_contact_stiffness: f32,
    pub friction_eps: f32,
    pub iterations: usize,
    pub dat: bool,
    pub query_radius: f32,
    pub dat_gamma: f32,
    pub initialization: String,
    pub filter_rings: usize,
    pub edge_eps: f32,
    pub initial_scale: f32,
    pub reuse_contacts: bool,
    /// "global" or "component": per-connected-component gradient normalization
    /// and learned step scale (NeDO `scale_scope`).
    pub scale_scope: String,
    /// Use the uniform-grid broad phase for self contacts (false = brute force).
    pub broad_phase: bool,
}

impl Default for Config {
    fn default() -> Self {
        // Mirrors NeDO config.yaml defaults.
        Self {
            dt: 1.0 / 300.0,
            gravity: 9.81,
            damping_rate: 0.0,
            density: 0.2,
            tri_ke: 10.0,
            tri_ka: 20.0,
            edge_ke: 0.001,
            friction: 0.6,
            cloth_friction: None,
            body_contact_radius: 0.002,
            body_contact_stiffness: 1000.0,
            cloth_contact_radius: 0.002,
            cloth_contact_stiffness: 1000.0,
            friction_eps: 0.01,
            iterations: 30,
            dat: true,
            query_radius: 0.02,
            dat_gamma: 0.85,
            initialization: "adaptive".into(),
            filter_rings: 2,
            edge_eps: 1e-5,
            initial_scale: 1e-4,
            reuse_contacts: true,
            scale_scope: "global".into(),
            broad_phase: true,
        }
    }
}

impl Config {
    fn max_log_scale(&self) -> Option<f32> {
        if self.dat {
            Some((0.5 * self.dat_gamma * self.query_radius).ln())
        } else {
            None
        }
    }
    fn component_count(&self, available: usize) -> usize {
        if self.scale_scope == "component" {
            available.max(1)
        } else {
            1
        }
    }
}

#[derive(Clone, Default)]
pub(crate) struct Control {
    /// Dynamic pin targets, parallel to `Solver::pin_targets`.
    pub(crate) pin_targets: Vec<V3>,
    /// Dynamic attachment targets, parallel to `StitchData::attachment_ids`.
    pub(crate) attachment_targets: Vec<V3>,
}

#[derive(Clone)]
struct History {
    last_gradient: Vec<V3>,
    last_update: Vec<V3>,
    /// One 3-axis log step scale per component (length 1 for global scope).
    log_scale: Vec<[f32; 3]>,
}

pub(crate) struct State {
    positions: Vec<V3>,
    velocity: Vec<V3>,
    previous_velocity: Option<Vec<V3>>,
    history: Option<History>,
    collision_snapshot: Option<Snapshot>,
    frame: usize,
}

impl State {
    pub(crate) fn positions(&self) -> &[V3] {
        &self.positions
    }

    pub(crate) fn frame(&self) -> usize {
        self.frame
    }
    pub(crate) fn velocities(&self) -> &[V3] {
        &self.velocity
    }

    pub(crate) fn apply_velocity_impulse(
        &mut self,
        vertex: usize,
        delta: V3,
    ) -> Result<(), String> {
        let slot = self
            .velocity
            .get_mut(vertex)
            .ok_or_else(|| format!("cloth vertex {vertex} out of range"))?;
        *slot += delta;
        Ok(())
    }

    pub(crate) fn shift_position(&mut self, vertex: usize, delta: V3) -> Result<(), String> {
        let slot = self
            .positions
            .get_mut(vertex)
            .ok_or_else(|| format!("cloth vertex {vertex} out of range"))?;
        *slot += delta;
        if !slot.0.iter().all(|value| value.is_finite()) {
            return Err(format!(
                "cloth vertex {vertex} became non-finite after projection"
            ));
        }
        Ok(())
    }
}

fn push_state_vec(out: &mut String, vec: &[V3]) {
    for p in vec {
        for c in p.0 {
            out.push_str(&format!("{:08x} ", c.to_bits()));
        }
    }
}

fn parse_state_vec<'a>(
    tokens: &mut impl Iterator<Item = &'a str>,
    nv: usize,
    label: &str,
) -> Result<Vec<V3>, String> {
    let mut out = Vec::with_capacity(nv);
    for v in 0..nv {
        let mut p = [0.0f32; 3];
        for slot in &mut p {
            let token = tokens
                .next()
                .ok_or_else(|| format!("state {label}: missing vertex {v}"))?;
            let bits = u32::from_str_radix(token, 16)
                .map_err(|_| format!("state {label}: bad hex word {token}"))?;
            *slot = f32::from_bits(bits);
            if !slot.is_finite() {
                return Err(format!("state {label}: non-finite value at vertex {v}"));
            }
        }
        out.push(V3(p));
    }
    Ok(out)
}

/// Deterministic text snapshot of a cloth solver state (history, velocities,
/// frame counter; collision snapshots are rebuilt lazily on the next step).
pub(crate) fn state_snapshot_text(state: &State) -> String {
    let nv = state.positions.len();
    let mut out = format!("trit-cloth-state 1\nframe {}\nnv {}\n", state.frame, nv);
    out.push_str("positions ");
    push_state_vec(&mut out, &state.positions);
    out.push('\n');
    out.push_str("velocity ");
    push_state_vec(&mut out, &state.velocity);
    out.push('\n');
    match &state.previous_velocity {
        Some(prev) => {
            out.push_str("previous 1 ");
            push_state_vec(&mut out, prev);
        }
        None => out.push_str("previous 0 "),
    }
    out.push('\n');
    match &state.history {
        Some(history) => {
            out.push_str(&format!("history 1 {} ", history.log_scale.len()));
            for scale in &history.log_scale {
                for value in scale {
                    out.push_str(&format!("{:08x} ", value.to_bits()));
                }
            }
            out.push('\n');
            out.push_str("last_gradient ");
            push_state_vec(&mut out, &history.last_gradient);
            out.push('\n');
            out.push_str("last_update ");
            push_state_vec(&mut out, &history.last_update);
        }
        None => out.push_str("history 0 "),
    }
    out.push('\n');
    out
}

pub(crate) fn state_from_snapshot_text(text: &str) -> Result<State, String> {
    let mut tokens = text.split_whitespace();
    if tokens.next() != Some("trit-cloth-state") || tokens.next() != Some("1") {
        return Err("bad cloth state header".to_owned());
    }
    let next_usize =
        |tokens: &mut std::str::SplitWhitespace<'_>, label: &str| -> Result<usize, String> {
            tokens
                .next()
                .ok_or_else(|| format!("state missing {label}"))?
                .parse::<usize>()
                .map_err(|_| format!("state bad {label}"))
        };
    if tokens.next() != Some("frame") {
        return Err("state missing frame".to_owned());
    }
    let frame = next_usize(&mut tokens, "frame")?;
    if tokens.next() != Some("nv") {
        return Err("state missing nv".to_owned());
    }
    let nv = next_usize(&mut tokens, "nv")?;
    if nv == 0 {
        return Err("state nv must be positive".to_owned());
    }
    if tokens.next() != Some("positions") {
        return Err("state missing positions".to_owned());
    }
    let positions = parse_state_vec(&mut tokens, nv, "positions")?;
    if tokens.next() != Some("velocity") {
        return Err("state missing velocity".to_owned());
    }
    let velocity = parse_state_vec(&mut tokens, nv, "velocity")?;
    if tokens.next() != Some("previous") {
        return Err("state missing previous".to_owned());
    }
    let has_previous = match tokens.next() {
        Some("0") => false,
        Some("1") => true,
        _ => return Err("state bad previous flag".to_owned()),
    };
    let previous_velocity = if has_previous {
        Some(parse_state_vec(&mut tokens, nv, "previous")?)
    } else {
        None
    };
    if tokens.next() != Some("history") {
        return Err("state missing history".to_owned());
    }
    let has_history = match tokens.next() {
        Some("0") => false,
        Some("1") => true,
        _ => return Err("state bad history flag".to_owned()),
    };
    let history = if has_history {
        let comps = next_usize(&mut tokens, "history components")?;
        if comps == 0 {
            return Err("state history needs at least one scale".to_owned());
        }
        let mut log_scale = Vec::with_capacity(comps);
        for _ in 0..comps {
            let mut scale = [0.0f32; 3];
            for slot in &mut scale {
                let token = tokens
                    .next()
                    .ok_or_else(|| "state missing log_scale".to_owned())?;
                let bits = u32::from_str_radix(token, 16)
                    .map_err(|_| format!("state bad log_scale word {token}"))?;
                *slot = f32::from_bits(bits);
                if !slot.is_finite() {
                    return Err("state log_scale is not finite".to_owned());
                }
            }
            log_scale.push(scale);
        }
        if tokens.next() != Some("last_gradient") {
            return Err("state missing last_gradient".to_owned());
        }
        let last_gradient = parse_state_vec(&mut tokens, nv, "last_gradient")?;
        if tokens.next() != Some("last_update") {
            return Err("state missing last_update".to_owned());
        }
        let last_update = parse_state_vec(&mut tokens, nv, "last_update")?;
        Some(History {
            last_gradient,
            last_update,
            log_scale,
        })
    } else {
        None
    };
    if tokens.next().is_some() {
        return Err("state has trailing tokens".to_owned());
    }
    Ok(State {
        positions,
        velocity,
        previous_velocity,
        history,
        collision_snapshot: None,
        frame,
    })
}

/// NeDO `node_features`: per-component or global gradient RMS normalization
/// plus history and adaptive update-scale channels.
fn node_features_components(
    gradient: &[V3],
    pinned: &[bool],
    history: &History,
    component_ids: &[usize],
    num_components: usize,
) -> Vec<Vec<f32>> {
    let nv = gradient.len();
    let tiny = f32::MIN_POSITIVE;
    let mut raw = vec![V3::ZERO; nv];
    for i in 0..nv {
        if !pinned[i] {
            raw[i] = gradient[i];
        }
    }
    let mut rms_per_vertex = vec![tiny; nv];
    if num_components <= 1 {
        let mut peak = 0.0f32;
        for v in &raw {
            for c in 0..3 {
                peak = peak.max(v.comp(c).abs());
            }
        }
        let free = pinned.iter().filter(|p| !**p).count();
        let count = (free * 3).max(1) as f32;
        let inv_peak = if peak > 0.0 { 1.0 / peak } else { 1.0 };
        let mut sum_sq = 0.0f64;
        for v in &raw {
            for c in 0..3 {
                let s = v.comp(c) * inv_peak;
                sum_sq += (s * s) as f64;
            }
        }
        let mean_square = (sum_sq as f32) / count;
        let rms = (peak * mean_square.max(tiny).sqrt()).max(tiny);
        rms_per_vertex.fill(rms);
    } else {
        let mut peaks = vec![0.0f32; num_components];
        let mut free_counts = vec![0usize; num_components];
        for i in 0..nv {
            let c = component_ids[i];
            if !pinned[i] {
                free_counts[c] += 1;
                for k in 0..3 {
                    peaks[c] = peaks[c].max(raw[i].comp(k).abs());
                }
            }
        }
        let mut sq_sum = vec![0.0f64; num_components];
        for i in 0..nv {
            let c = component_ids[i];
            let peak = peaks[c];
            let inv = if peak > 0.0 { 1.0 / peak } else { 1.0 };
            for k in 0..3 {
                let s = raw[i].comp(k) * inv;
                sq_sum[c] += (s * s) as f64;
            }
        }
        for i in 0..nv {
            let c = component_ids[i];
            let count = (free_counts[c] * 3).max(1) as f32;
            let mean_square = (sq_sum[c] as f32) / count;
            let rms = (peaks[c] * mean_square.max(tiny).sqrt()).max(tiny);
            rms_per_vertex[i] = rms;
        }
    }
    let soft_clip = |v: f32| 10.0 * (v / 10.0).tanh();
    let mut features = Vec::with_capacity(nv);
    for i in 0..nv {
        let comp = if num_components > 1 {
            component_ids[i]
        } else {
            0
        };
        let ls = history
            .log_scale
            .get(comp)
            .copied()
            .unwrap_or_else(|| *history.log_scale.last().unwrap());
        let update_scale = [
            ls[0].exp().max(tiny),
            ls[1].exp().max(tiny),
            ls[2].exp().max(tiny),
        ];
        let rms = rms_per_vertex[i];
        let mut row = vec![0.0f32; 9];
        let (lg, lu) = if pinned[i] {
            (V3::ZERO, V3::ZERO)
        } else {
            (history.last_gradient[i], history.last_update[i])
        };
        for c in 0..3 {
            row[c] = soft_clip(raw[i].comp(c) / rms);
            row[3 + c] = soft_clip(lg.comp(c) / rms);
            row[6 + c] = soft_clip(lu.comp(c) / update_scale[c]);
        }
        features.push(row);
    }
    features
}

fn update_log_scales(
    prev: &[[f32; 3]],
    controllers: &[[f32; 3]],
    max_scale: Option<f32>,
) -> Vec<[f32; 3]> {
    controllers
        .iter()
        .enumerate()
        .map(|(c, ctrl)| {
            let old = prev
                .get(c)
                .copied()
                .unwrap_or_else(|| *prev.last().unwrap());
            let mut s = [0.0f32; 3];
            for a in 0..3 {
                let mut v = (old[a] + ctrl[a]).max(MIN_LOG_SCALE);
                if let Some(hi) = max_scale {
                    v = v.min(hi);
                }
                s[a] = v;
            }
            s
        })
        .collect()
}

pub(crate) struct Solver<'a> {
    model: &'a ClothModel,
    body: &'a Body,
    net: &'a Network,
    cfg: &'a Config,
    stitches: StitchData,
    pin_targets: Vec<(usize, V3)>,
    prescribe_pins: bool,
    attachment_bindings: Vec<SurfaceAttachment>,
}

pub(crate) fn new_solver<'a>(
    model: &'a ClothModel,
    body: &'a Body,
    net: &'a Network,
    cfg: &'a Config,
    stitches: StitchData,
    pin_targets: Vec<(usize, V3)>,
    prescribe_pins: bool,
) -> Solver<'a> {
    Solver {
        model,
        body,
        net,
        cfg,
        stitches,
        pin_targets,
        prescribe_pins,
        attachment_bindings: Vec::new(),
    }
}

pub(crate) fn initial_state(positions: Vec<V3>) -> State {
    State {
        velocity: vec![V3::ZERO; positions.len()],
        positions,
        previous_velocity: None,
        history: None,
        collision_snapshot: None,
        frame: 0,
    }
}

impl<'a> Solver<'a> {
    fn detect(&self, positions: &[V3]) -> Snapshot {
        Snapshot {
            reference: positions.to_vec(),
            contacts: detect_contacts(self.model, positions, self.cfg.query_radius, self.cfg),
        }
    }

    fn predict(&self, state: &State, pins: &[(usize, V3)]) -> (Vec<V3>, Vec<V3>) {
        let dt = self.cfg.dt;
        let damping = if self.cfg.damping_rate != 0.0 {
            (-self.cfg.damping_rate * dt).exp()
        } else {
            1.0
        };
        let vel_scale = dt * damping;
        let gravity_step = self.cfg.gravity * dt * dt;
        let prev = state
            .previous_velocity
            .as_ref()
            .expect("previous_velocity initialised");
        let mut inertial = Vec::with_capacity(state.positions.len());
        let mut target = Vec::with_capacity(state.positions.len());
        for i in 0..state.positions.len() {
            let inert = state.positions[i] + state.velocity[i] * vel_scale;
            inertial.push(inert);
            let t = match self.cfg.initialization.as_str() {
                "inertial" => inert,
                "gravity" => V3::new(inert.x(), inert.y() - gravity_step, inert.z()),
                _ => {
                    let dy = clamp(
                        (prev[i].y() - state.velocity[i].y()) * dt,
                        0.0,
                        gravity_step,
                    );
                    V3::new(inert.x(), inert.y() - dy, inert.z())
                }
            };
            target.push(t);
        }
        for &(idx, pin) in pins {
            inertial[idx] = pin;
            target[idx] = pin;
        }
        (inertial, target)
    }

    fn node_features(&self, gradient: &[V3], history: &History) -> Vec<Vec<f32>> {
        let ncomp = self.cfg.component_count(self.model.component_count);
        if ncomp <= 1 {
            let zeros = vec![0usize; self.model.vertex_count()];
            node_features_components(gradient, &self.model.pinned, history, &zeros, 1)
        } else {
            node_features_components(
                gradient,
                &self.model.pinned,
                history,
                &self.model.component_ids,
                ncomp,
            )
        }
    }

    fn constrain(&self, proposal: &mut [V3], pins: &[(usize, V3)]) {
        for &(idx, pin) in pins {
            proposal[idx] = pin;
        }
    }

    #[allow(dead_code)]
    fn step(&self, state: &mut State, compute_energy: bool) -> EnergyTerms {
        self.step_control(state, compute_energy, &Control::default())
    }

    pub(crate) fn step_control(
        &self,
        state: &mut State,
        compute_energy: bool,
        control: &Control,
    ) -> EnergyTerms {
        let nv = state.positions.len();
        let dt = self.cfg.dt;
        let pins: Vec<(usize, V3)> = self
            .pin_targets
            .iter()
            .enumerate()
            .map(|(k, &(idx, default))| {
                (idx, control.pin_targets.get(k).copied().unwrap_or(default))
            })
            .collect();
        if self.prescribe_pins {
            for &(idx, pin) in &pins {
                state.positions[idx] = pin;
            }
        }
        let attachment_override: Option<Vec<V3>> = if self.stitches.attachment_ids.is_empty() {
            None
        } else {
            let base = if control.attachment_targets.len() == self.stitches.attachment_ids.len() {
                control.attachment_targets.clone()
            } else {
                self.stitches.attachment_targets.clone()
            };
            if self.attachment_bindings.is_empty() {
                Some(base)
            } else {
                let body_verts = self.body.all_vertices();
                Some(bodies::resolve_surface_targets(
                    &self.attachment_bindings,
                    &base,
                    &body_verts,
                ))
            }
        };
        let att_opt = attachment_override.as_deref();
        let body_contact = self.body.query(&state.positions);
        let ncomp = self.cfg.component_count(self.model.component_count);
        let global_zeros;
        let comp_ids: &[usize] = if ncomp <= 1 {
            global_zeros = vec![0usize; nv];
            &global_zeros
        } else {
            &self.model.component_ids
        };
        if state.previous_velocity.is_none() {
            state.previous_velocity = Some(state.velocity.clone());
        }
        let (inertial, target) = self.predict(state, &pins);

        let mut snapshot: Option<Snapshot>;
        let mut candidate: Vec<V3>;
        if self.cfg.dat {
            if !self.cfg.reuse_contacts || state.collision_snapshot.is_none() {
                state.collision_snapshot = Some(self.detect(&state.positions));
            }
            snapshot = state.collision_snapshot.clone();
            candidate = state.positions.clone();
            for _ in 0..8 {
                let proj = dat_project(
                    self.model,
                    snapshot.as_ref().unwrap(),
                    &target,
                    &candidate,
                    self.cfg,
                );
                candidate = proj.positions;
                if !proj.needs_refresh {
                    break;
                }
                snapshot = Some(self.detect(&candidate));
            }
            state.collision_snapshot = snapshot.clone();
        } else {
            snapshot = Some(self.detect(&target));
            state.collision_snapshot = snapshot.clone();
            candidate = target;
        }
        self.constrain(&mut candidate, &pins);

        if state.history.is_none() {
            state.history = Some(History {
                last_gradient: vec![V3::ZERO; nv],
                last_update: vec![V3::ZERO; nv],
                log_scale: vec![[self.cfg.initial_scale.ln(); 3]; ncomp],
            });
        }

        let mut terms = EnergyTerms::default();
        let max_log_scale = self.cfg.max_log_scale();
        for _ in 0..self.cfg.iterations {
            let history = state.history.as_ref().unwrap().clone();
            let (grad, _) = self.model.energy_and_grad_with_stitches(
                &candidate,
                &inertial,
                &state.positions,
                Some(&body_contact),
                &snapshot.as_ref().unwrap().contacts,
                self.cfg,
                &self.stitches,
                false,
                att_opt,
            );
            let features = self.node_features(&grad, &history);
            let (direction, controllers) =
                self.net
                    .forward_components(&features, &self.model.neighbors, comp_ids, ncomp);
            let log_scale = update_log_scales(&history.log_scale, &controllers, max_log_scale);
            let mut proposal: Vec<V3> = (0..nv)
                .map(|i| {
                    let d = V3::new(direction[i * 3], direction[i * 3 + 1], direction[i * 3 + 2]);
                    let ls = log_scale[comp_ids[i]];
                    candidate[i]
                        + V3::new(
                            d.x() * ls[0].exp(),
                            d.y() * ls[1].exp(),
                            d.z() * ls[2].exp(),
                        )
                })
                .collect();
            self.constrain(&mut proposal, &pins);
            if self.cfg.dat {
                let proj = dat_project(
                    self.model,
                    snapshot.as_ref().unwrap(),
                    &proposal,
                    &candidate,
                    self.cfg,
                );
                proposal = proj.positions;
                if proj.needs_refresh {
                    snapshot = Some(self.detect(&proposal));
                    state.collision_snapshot = snapshot.clone();
                }
            }
            let new_update: Vec<V3> = (0..nv).map(|i| proposal[i] - candidate[i]).collect();
            let raw_gradient: Vec<V3> = (0..nv)
                .map(|i| {
                    if self.model.pinned[i] {
                        V3::ZERO
                    } else {
                        grad[i]
                    }
                })
                .collect();
            state.history = Some(History {
                last_gradient: raw_gradient,
                last_update: new_update,
                log_scale,
            });
            candidate = proposal;
        }

        if compute_energy {
            let (_, t) = self.model.energy_and_grad_with_stitches(
                &candidate,
                &inertial,
                &state.positions,
                Some(&body_contact),
                &snapshot.as_ref().unwrap().contacts,
                self.cfg,
                &self.stitches,
                true,
                att_opt,
            );
            terms = t;
        }

        let old_positions = &state.positions;
        let velocity: Vec<V3> = (0..nv)
            .map(|i| (candidate[i] - old_positions[i]) / dt)
            .collect();
        let old_velocity = state.velocity.clone();
        state.positions = candidate;
        state.previous_velocity = Some(old_velocity);
        state.velocity = velocity;
        state.frame += 1;
        if !self.cfg.reuse_contacts {
            state.collision_snapshot = None;
        }
        if !state.positions.iter().all(|p| p.is_finite()) {
            panic!("non-finite cloth position at frame {}", state.frame);
        }
        terms
    }
}

// ---------------------------------------------------------------------------
// Scene construction
// ---------------------------------------------------------------------------

struct Scene {
    model: ClothModel,
    body: Body,
    initial: Vec<V3>,
}

#[derive(Clone, Debug)]
struct SceneArgs {
    res: usize,
    side: f32,
    sphere_radius: f32,
    layers: usize,
    layer_gap: f32,
    height: f32,
    sphere_subdivisions: usize,
    ground_side: f32,
    ground_thickness: f32,
    pins: bool,
    stitches: bool,
    attach: bool,
    attach_body: bool,
    prescribe_pins: bool,
    twist_rate: f32,
    sdf_shape: String,
    body_obj: String,
    scene: String,
}

impl Default for SceneArgs {
    fn default() -> Self {
        Self {
            res: 11,
            side: 0.55,
            sphere_radius: 0.12,
            layers: 1,
            layer_gap: 0.006,
            height: 0.06,
            sphere_subdivisions: 2,
            ground_side: 2.0,
            ground_thickness: 0.1,
            pins: false,
            stitches: false,
            attach: false,
            attach_body: false,
            prescribe_pins: false,
            twist_rate: 1.5,
            sdf_shape: "torus".into(),
            body_obj: String::new(),
            scene: "cloth".into(),
        }
    }
}

fn shift_cloth(scene: &mut Scene, dy: f32) {
    if dy == 0.0 {
        return;
    }
    let off = V3::new(0.0, dy, 0.0);
    for p in &mut scene.model.rest {
        *p += off;
    }
    for p in &mut scene.initial {
        *p += off;
    }
}

/// Cloth scene colliding with analytic SDF primitive plus the ground box.
fn build_sdf_scene(args: &SceneArgs, cfg: &Config) -> Scene {
    let r = args.sphere_radius;
    let (shape, top) = match args.sdf_shape.as_str() {
        "box" => {
            let half = V3::new(r * 0.8, r * 0.5, r * 0.8);
            (
                SdfShape::Box {
                    center: V3::new(0.0, half.y(), 0.0),
                    half,
                },
                half.y() * 2.0,
            )
        }
        "capsule" => {
            let cr = r * 0.35;
            (
                SdfShape::Capsule {
                    a: V3::new(-r * 0.6, cr, 0.0),
                    b: V3::new(r * 0.6, cr, 0.0),
                    radius: cr,
                },
                cr * 2.0,
            )
        }
        "sphere" => (
            SdfShape::Sphere {
                center: V3::new(0.0, r, 0.0),
                radius: r,
            },
            r * 2.0,
        ),
        _ => {
            let major = r * 0.8;
            let minor = r * 0.35;
            (
                SdfShape::Torus {
                    center: V3::new(0.0, minor, 0.0),
                    major,
                    minor,
                },
                minor * 2.0,
            )
        }
    };
    let mut scene = build_scene(args, cfg);
    let cur = scene.initial[0].y();
    shift_cloth(&mut scene, top + args.height - cur);
    scene.body.components = vec![
        BodyComponent::from_sdf(shape),
        BodyComponent::ground_box(args.ground_side, args.ground_thickness),
    ];
    scene
}

/// Cloth scene colliding with an arbitrary closed/open triangle mesh from OBJ.
fn build_obj_scene(args: &SceneArgs, cfg: &Config) -> Scene {
    assert!(
        !args.body_obj.is_empty(),
        "--scene obj requires --body-obj <file.obj>"
    );
    let comp = BodyComponent::from_obj(&args.body_obj);
    let top = comp
        .verts
        .iter()
        .map(|p| p.y())
        .fold(f32::NEG_INFINITY, f32::max);
    let mut scene = build_scene(args, cfg);
    let cur = scene.initial[0].y();
    shift_cloth(&mut scene, top + args.height - cur);
    let ground = BodyComponent::ground_box(args.ground_side, args.ground_thickness);
    scene.body.components = vec![comp, ground];
    scene
}

fn build_scene(args: &SceneArgs, cfg: &Config) -> Scene {
    let n = args.res;
    assert!(n >= 3);
    let mut rest = Vec::with_capacity(n * n * args.layers);
    for layer in 0..args.layers {
        let angle = (layer as f32 * 18.0f32).to_radians();
        let (c, s) = (angle.cos(), angle.sin());
        let base_y = 2.0 * args.sphere_radius + args.height;
        for i in 0..n {
            let x = -args.side * 0.5 + args.side * (i as f32) / ((n - 1) as f32);
            for j in 0..n {
                let z = -args.side * 0.5 + args.side * (j as f32) / ((n - 1) as f32);
                let rx = x * c + z * s;
                let rz = -x * s + z * c;
                rest.push(V3::new(rx, base_y + layer as f32 * args.layer_gap, rz));
            }
        }
    }
    let mut faces = Vec::with_capacity((n - 1) * (n - 1) * 2 * args.layers);
    for layer in 0..args.layers {
        let off = layer * n * n;
        for i in 0..(n - 1) {
            for j in 0..(n - 1) {
                let a = off + i * n + j;
                let b = a + n;
                faces.push([a, b + 1, b]);
                faces.push([a, a + 1, b + 1]);
            }
        }
    }
    let mut sphere = BodyComponent::icosphere(args.sphere_radius, args.sphere_subdivisions);
    sphere.translate(V3::new(0.0, args.sphere_radius, 0.0));
    let ground = BodyComponent::ground_box(args.ground_side, args.ground_thickness);
    let body = Body {
        components: vec![sphere, ground],
    };
    let initial = rest.clone();
    let mut model = ClothModel::build(rest, faces, cfg);
    if args.pins {
        // Pin one complete boundary row (j == 0) to its initial position.
        for layer in 0..args.layers {
            for i in 0..n {
                model.pinned[layer * n * n + i * n] = true;
            }
        }
    }
    Scene {
        model,
        body,
        initial,
    }
}

/// Volumetric tet scene (analogous to NeDO's layered beam / squishy ball):
/// a tet mesh dropped onto the ground, optionally pinned on its x-min face.
fn build_tet_scene(args: &SceneArgs, cfg: &Config) -> Scene {
    let nx = args.res.clamp(3, 16);
    let (ny, nz) = (2usize, 2usize);
    let cell = (args.side / nx as f32).max(0.02);
    let (mut rest, mut tets) = cuboid_tets_for_scene(nx, ny, nz, cell);
    let center_x = rest.iter().map(|p| p.x()).fold(f32::INFINITY, f32::min);
    let center_z = rest.iter().map(|p| p.z()).fold(f32::INFINITY, f32::min);
    let span_z = rest.iter().map(|p| p.z()).fold(f32::NEG_INFINITY, f32::max) - center_z;
    let shift = V3::new(
        -(center_x + nx as f32 * cell * 0.5),
        args.height,
        -(center_z + span_z * 0.5),
    );
    for p in &mut rest {
        *p += shift;
    }
    for t in &mut tets {
        let e1 = rest[t[1]] - rest[t[0]];
        let e2 = rest[t[2]] - rest[t[0]];
        let e3 = rest[t[3]] - rest[t[0]];
        if e1.dot(e2.cross(e3)) < 0.0 {
            t.swap(1, 2);
        }
    }
    let mu = 100000.0 / (2.0 * 1.4);
    let lam = 100000.0 * 0.4 / (1.4 * 0.2) + mu;
    let mut model = ClothModel::build_tet(rest.clone(), tets, cfg, 1000.0, None, None, mu, lam);
    if args.pins {
        let min_x = rest.iter().map(|p| p.x()).fold(f32::INFINITY, f32::min);
        for (i, p) in rest.iter().enumerate() {
            if (p.x() - min_x).abs() < 1e-6 {
                model.pinned[i] = true;
            }
        }
    }
    let body = Body {
        components: vec![BodyComponent::ground_box(
            args.ground_side,
            args.ground_thickness,
        )],
    };
    Scene {
        model,
        body,
        initial: rest,
    }
}

fn cuboid_tets_for_scene(nx: usize, ny: usize, nz: usize, cell: f32) -> (Vec<V3>, Vec<[usize; 4]>) {
    let stride = |i: usize, j: usize, k: usize| (i * (ny + 1) + j) * (nz + 1) + k;
    let mut rest = Vec::new();
    for i in 0..=nx {
        for j in 0..=ny {
            for k in 0..=nz {
                rest.push(V3::new(i as f32 * cell, j as f32 * cell, k as f32 * cell));
            }
        }
    }
    let mut tets = Vec::new();
    for cx in 0..nx {
        for cy in 0..ny {
            for cz in 0..nz {
                for order in [
                    [0usize, 1, 2],
                    [0, 2, 1],
                    [1, 0, 2],
                    [1, 2, 0],
                    [2, 0, 1],
                    [2, 1, 0],
                ] {
                    let mut corners = [[cx, cy, cz]; 4];
                    for (step, axis) in order.iter().enumerate() {
                        corners[step + 1] = corners[step];
                        corners[step + 1][*axis] += 1;
                    }
                    let mut tet = corners.map(|c| stride(c[0], c[1], c[2]));
                    let e1 = rest[tet[1]] - rest[tet[0]];
                    let e2 = rest[tet[2]] - rest[tet[0]];
                    let e3 = rest[tet[3]] - rest[tet[0]];
                    if e1.dot(e2.cross(e3)) < 0.0 {
                        tet.swap(1, 2);
                    }
                    tets.push(tet);
                }
            }
        }
    }
    (rest, tets)
}

struct Metrics {
    body_max_depth_mm: f32,
    penetrating_vertices: usize,
    min_gap_mm: f32,
    edge_max: f32,
    edge_p99: f32,
    bad_edge_fraction: f32,
    active_cloth_contacts: usize,
    min_cloth_sep_mm: Option<f32>,
}

fn collect_metrics(scene: &Scene, positions: &[V3], cfg: &Config) -> Metrics {
    let mut max_depth = 0.0f32;
    let mut min_gap = f32::INFINITY;
    let mut penetrating = 0usize;
    for &p in positions {
        let gap = scene.body.min_signed_distance(p);
        min_gap = min_gap.min(gap);
        if gap < 0.0 {
            max_depth = max_depth.max(-gap);
        }
        if gap < -1e-4 {
            penetrating += 1;
        }
    }
    let ratios = scene.model.edge_ratios(positions);
    let mut sorted = ratios.clone();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let edge_max = sorted.last().copied().unwrap_or(0.0);
    let idx = ((sorted.len() as f32 - 1.0) * 0.99).round() as usize;
    let edge_p99 = sorted[idx.min(sorted.len().saturating_sub(1))];
    let bad = sorted.iter().filter(|&&r| r > 4.0).count() as f32 / sorted.len() as f32;

    // Active cloth-cloth separations among current filtered candidates.
    let pairs = detect_contacts(
        &scene.model,
        positions,
        cfg.cloth_contact_radius.max(cfg.query_radius),
        cfg,
    );
    let mut active = 0usize;
    let mut min_sep = f32::INFINITY;
    for &(v, f) in &pairs.vt {
        let ff = scene.model.faces[f];
        let (cl, _) = triangle_closest_point(
            positions[ff[0]],
            positions[ff[1]],
            positions[ff[2]],
            positions[v],
        );
        let d = (positions[v] - cl).len();
        if d < cfg.cloth_contact_radius {
            active += 1;
            min_sep = min_sep.min(d);
        }
    }
    for &(ea, eb) in &pairs.ee {
        let a = scene.model.edges[ea];
        let b = scene.model.edges[eb];
        let (s, t) = closest_point_edge_edge(
            positions[a[0]],
            positions[a[1]],
            positions[b[0]],
            positions[b[1]],
            cfg.edge_eps,
        );
        let sep = (positions[a[0]] + (positions[a[1]] - positions[a[0]]) * s)
            - (positions[b[0]] + (positions[b[1]] - positions[b[0]]) * t);
        let d = sep.len();
        if d < cfg.cloth_contact_radius {
            active += 1;
            min_sep = min_sep.min(d);
        }
    }
    Metrics {
        body_max_depth_mm: max_depth * 1000.0,
        penetrating_vertices: penetrating,
        min_gap_mm: min_gap * 1000.0,
        edge_max,
        edge_p99,
        bad_edge_fraction: bad,
        active_cloth_contacts: active,
        min_cloth_sep_mm: if min_sep.is_finite() {
            Some(min_sep * 1000.0)
        } else {
            None
        },
    }
}

// ---------------------------------------------------------------------------
// CLI
// ---------------------------------------------------------------------------

fn load_network(path: &Path) -> Network {
    let bytes = fs::read(path).expect("read packed NTP");
    let tensors: Vec<Tensor> = unpack_ntp(&bytes);
    Network::from_tensors(&tensors)
}

pub(crate) fn cmd_rollout(ntp_path: &str, tail: &[String]) {
    let mut cfg = Config::default();
    let mut sarg = SceneArgs::default();
    let mut frames = 60usize;
    let mut print_every = 10usize;
    let mut i = 0;
    while i < tail.len() {
        let flag = tail[i].as_str();
        let mut next = || -> &str {
            i += 1;
            tail.get(i)
                .map(String::as_str)
                .unwrap_or_else(|| panic!("missing value for {flag}"))
        };
        match flag {
            "--frames" => frames = next().parse().expect("frames"),
            "--print-every" => print_every = next().parse().expect("print-every"),
            "--res" => sarg.res = next().parse().expect("res"),
            "--side" => sarg.side = next().parse().expect("side"),
            "--sphere-radius" => sarg.sphere_radius = next().parse().expect("sphere-radius"),
            "--layers" => sarg.layers = next().parse().expect("layers"),
            "--layer-gap" => sarg.layer_gap = next().parse().expect("layer-gap"),
            "--height" => sarg.height = next().parse().expect("height"),
            "--sphere-subdivisions" => {
                sarg.sphere_subdivisions = next().parse().expect("sphere-subdivisions")
            }
            "--ground-side" => sarg.ground_side = next().parse().expect("ground-side"),
            "--ground-thickness" => {
                sarg.ground_thickness = next().parse().expect("ground-thickness")
            }
            "--iterations" => cfg.iterations = next().parse().expect("iterations"),
            "--filter-rings" => cfg.filter_rings = next().parse().expect("filter-rings"),
            "--query-radius" => cfg.query_radius = next().parse().expect("query-radius"),
            "--dt" => cfg.dt = next().parse().expect("dt"),
            "--no-dat" => cfg.dat = false,
            "--no-broadphase" => cfg.broad_phase = false,
            "--scale-scope" => cfg.scale_scope = next().to_string(),
            "--pins" => sarg.pins = true,
            "--stitches" => sarg.stitches = true,
            "--attach" => sarg.attach = true,
            "--attach-body" => sarg.attach_body = true,
            "--prescribe-pins" => sarg.prescribe_pins = true,
            "--twist-rate" => sarg.twist_rate = next().parse().expect("twist-rate"),
            "--sdf-shape" => sarg.sdf_shape = next().to_string(),
            "--body-obj" => sarg.body_obj = next().to_string(),
            "--scene" => sarg.scene = next().to_string(),
            "--body-stiffness" => {
                cfg.body_contact_stiffness = next().parse().expect("body-stiffness")
            }
            "--body-radius" => cfg.body_contact_radius = next().parse().expect("body-radius"),
            _ => panic!("unknown rollout flag: {flag}"),
        }
        i += 1;
    }

    if !matches!(cfg.scale_scope.as_str(), "global" | "component") {
        panic!("--scale-scope must be global or component");
    }
    let net = load_network(Path::new(ntp_path));
    if matches!(
        sarg.scene.as_str(),
        "deform" | "joint" | "tet_deform" | "tet_joint" | "skinned"
    ) {
        run_coupled_cli(ntp_path, &mut sarg, &cfg, &net, frames, print_every);
        return;
    }
    let mut scene = if sarg.scene == "tet" {
        if !tail.iter().any(|a| a == "--no-dat") {
            cfg.dat = false;
        }
        build_tet_scene(&sarg, &cfg)
    } else if sarg.scene == "sdf" {
        build_sdf_scene(&sarg, &cfg)
    } else if sarg.scene == "obj" {
        build_obj_scene(&sarg, &cfg)
    } else {
        build_scene(&sarg, &cfg)
    };
    if sarg.scene == "twist" {
        let n = sarg.res;
        for i in 0..n {
            scene.model.pinned[i * n] = true;
            scene.model.pinned[i * n + n - 1] = true;
        }
        sarg.prescribe_pins = true;
    }
    let nv = scene.model.vertex_count();
    println!(
        "Rust-only NeDO rollout: scene={} NTP={} verts={} faces={} edges={} hinges={} tets={} iterations={} dat={} scale_scope={} components={} broad_phase={} frames={}",
        sarg.scene,
        ntp_path,
        nv,
        scene.model.face_count(),
        scene.model.edge_count(),
        scene.model.hinges.len(),
        scene.model.tet.as_ref().map(|t| t.tets.len()).unwrap_or(0),
        cfg.iterations,
        cfg.dat,
        cfg.scale_scope,
        scene.model.component_count,
        if cfg.broad_phase { "grid" } else { "brute" },
        frames
    );
    // Optional stitch / attachment constraints for the cloth scene (NeDO
    // StitchEnergy). Stitches connect every other top-layer vertex (layers >= 2)
    // to the midpoint of a bottom-layer edge; attachments tether the j == 0 row
    // to its initial positions.
    let mut extra_constraints = StitchData::default();
    if sarg.stitches && sarg.layers >= 2 {
        let n = sarg.res;
        extra_constraints.stiffness = 50.0;
        for i in 0..n {
            for j in (0..n - 1).step_by(2) {
                let top = n * n + i * n + j;
                let bj = i * n + j;
                let bk = bj + 1;
                extra_constraints.indices.push([top, bj, bk]);
                extra_constraints.ratios.push(0.5);
            }
        }
    }
    if sarg.attach {
        let n = sarg.res;
        extra_constraints.attachment_stiffness = 50.0;
        for i in 0..n {
            let id = i * n;
            extra_constraints.attachment_ids.push(id);
            extra_constraints.attachment_targets.push(scene.initial[id]);
        }
    }
    let pin_targets: Vec<(usize, V3)> = (0..nv)
        .filter(|&i| scene.model.pinned[i])
        .map(|i| (i, scene.initial[i]))
        .collect();
    let twist = sarg.scene == "twist";
    let twist_signs: Vec<f32> = if twist {
        let n = sarg.res;
        pin_targets
            .iter()
            .map(|&(idx, _)| {
                let j = idx % n;
                if j == n - 1 { 1.0 } else { -1.0 }
            })
            .collect()
    } else {
        Vec::new()
    };
    let twist_target = |p: V3, sign: f32, time: f32| -> V3 {
        let angle = sign * sarg.twist_rate * time;
        let (s, c) = angle.sin_cos();
        V3::new(p.x() * c + p.z() * s, p.y(), -p.x() * s + p.z() * c)
    };
    let solver = Solver {
        model: &scene.model,
        body: &scene.body,
        net: &net,
        cfg: &cfg,
        stitches: extra_constraints,
        pin_targets: pin_targets.clone(),
        prescribe_pins: sarg.prescribe_pins,
        attachment_bindings: Vec::new(),
    };
    let mut state = State {
        positions: scene.initial.clone(),
        velocity: vec![V3::ZERO; nv],
        previous_velocity: None,
        history: None,
        collision_snapshot: None,
        frame: 0,
    };
    let start = std::time::Instant::now();
    let mut last_terms = EnergyTerms::default();
    let mut worst_depth = 0.0f32;
    let mut worst_penetrating = 0usize;
    for f in 0..frames {
        let mut control = Control::default();
        if twist {
            let time = (f as f32 + 1.0) * cfg.dt;
            control.pin_targets = pin_targets
                .iter()
                .enumerate()
                .map(|(k, &(_, p))| twist_target(p, twist_signs[k], time))
                .collect();
        }
        let terms = solver.step_control(
            &mut state,
            f % print_every == 0 || f + 1 == frames,
            &control,
        );
        last_terms = terms;
        if f % print_every == 0 || f + 1 == frames {
            let m = collect_metrics(&scene, &state.positions, &cfg);
            worst_depth = worst_depth.max(m.body_max_depth_mm);
            worst_penetrating = worst_penetrating.max(m.penetrating_vertices);
            println!(
                "frame {:4} body_depth_mm={:7.3} penetrating_verts={:3} min_gap_mm={:8.3} edge_max={:.3} active_cloth={} min_cloth_sep_mm={}",
                state.frame,
                m.body_max_depth_mm,
                m.penetrating_vertices,
                m.min_gap_mm,
                m.edge_max,
                m.active_cloth_contacts,
                m.min_cloth_sep_mm
                    .map(|v| format!("{v:.3}"))
                    .unwrap_or_else(|| "-".into())
            );
        }
    }
    let m = collect_metrics(&scene, &state.positions, &cfg);
    println!(
        "done in {:.2}s: body_max_depth_mm={:.3} (worst {:.3}), penetrating_verts={} (worst {}), min_gap_mm={:.3}, edge_max={:.3}, edge_p99={:.3}, bad_edge_fraction={:.4}, active_cloth_contacts={}",
        start.elapsed().as_secs_f64(),
        m.body_max_depth_mm,
        worst_depth,
        m.penetrating_vertices,
        worst_penetrating,
        m.min_gap_mm,
        m.edge_max,
        m.edge_p99,
        m.bad_edge_fraction,
        m.active_cloth_contacts
    );
    let pin_count = scene.model.pinned.iter().filter(|p| **p).count();
    if pin_count > 0 {
        let final_time = frames as f32 * cfg.dt;
        let drift = pin_targets
            .iter()
            .enumerate()
            .map(|(k, &(idx, p))| {
                let target = if twist {
                    twist_target(p, twist_signs[k], final_time)
                } else {
                    p
                };
                (state.positions[idx] - target).len()
            })
            .fold(0.0f32, f32::max);
        println!(
            "pins: count={} max_drift_mm={:.6} dynamic={}",
            pin_count,
            drift * 1000.0,
            twist
        );
    }
    let total = last_terms.total();
    print!("final energy total={total:.6e}");
    for (name, v) in TERM_NAMES.iter().zip(last_terms.0) {
        print!(" {name}={v:.3e}");
    }
    println!();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grid_scene(n: usize, side: f32) -> ClothModel {
        let cfg = Config {
            dat: false,
            iterations: 1,
            ..Config::default()
        };
        let mut rest = Vec::new();
        for i in 0..n {
            let x = -side * 0.5 + side * i as f32 / (n - 1) as f32;
            for j in 0..n {
                let z = -side * 0.5 + side * j as f32 / (n - 1) as f32;
                rest.push(V3::new(x, 0.5, z));
            }
        }
        let mut faces = Vec::new();
        for i in 0..(n - 1) {
            for j in 0..(n - 1) {
                let a = i * n + j;
                let b = a + n;
                faces.push([a, b + 1, b]);
                faces.push([a, a + 1, b + 1]);
            }
        }
        ClothModel::build(rest, faces, &cfg)
    }

    fn cuboid_tets(nx: usize, ny: usize, nz: usize, cell: f32) -> (Vec<V3>, Vec<[usize; 4]>) {
        let stride = |i: usize, j: usize, k: usize| (i * (ny + 1) + j) * (nz + 1) + k;
        let mut rest = Vec::new();
        for i in 0..=nx {
            for j in 0..=ny {
                for k in 0..=nz {
                    rest.push(V3::new(i as f32 * cell, j as f32 * cell, k as f32 * cell));
                }
            }
        }
        let mut tets = Vec::new();
        for cx in 0..nx {
            for cy in 0..ny {
                for cz in 0..nz {
                    for order in [
                        [0, 1, 2],
                        [0, 2, 1],
                        [1, 0, 2],
                        [1, 2, 0],
                        [2, 0, 1],
                        [2, 1, 0],
                    ] {
                        let mut corners = [[cx, cy, cz]; 4];
                        for (step, axis) in order.iter().enumerate() {
                            corners[step + 1] = corners[step];
                            corners[step + 1][*axis] += 1;
                        }
                        let mut tet = corners.map(|c| stride(c[0], c[1], c[2]));
                        let e1 = rest[tet[1]] - rest[tet[0]];
                        let e2 = rest[tet[2]] - rest[tet[0]];
                        let e3 = rest[tet[3]] - rest[tet[0]];
                        if e1.dot(e2.cross(e3)) < 0.0 {
                            tet.swap(1, 2);
                        }
                        tets.push(tet);
                    }
                }
            }
        }
        (rest, tets)
    }

    #[test]
    fn tet_elasticity_rest_and_gradient() {
        let cfg = Config {
            gravity: 0.0,
            cloth_contact_stiffness: 0.0,
            ..Config::default()
        };
        let (rest, tets) = cuboid_tets(2, 1, 1, 0.05);
        let mu = 100000.0 / (2.0 * 1.4);
        let lam = 100000.0 * 0.4 / (1.4 * 0.2) + mu;
        let model = ClothModel::build_tet(rest.clone(), tets, &cfg, 1000.0, None, None, mu, lam);
        assert_eq!(model.faces.len(), 20);
        // Rest state has zero energy and zero gradient.
        let (grad0, terms0) = model.energy_and_grad(
            &rest,
            &rest,
            &rest,
            None,
            &ContactPairs::default(),
            &cfg,
            true,
        );
        assert!(
            terms0.0[10].abs() < 1e-4,
            "rest tet energy {}",
            terms0.0[10]
        );
        for g in &grad0 {
            assert!(g.len() < 1e-2, "rest tet gradient {:?}", g);
        }
        // Non-affine deformation: FD check.
        let x: Vec<V3> = rest
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let t = i as f32;
                V3::new(
                    p.x() + 0.004 * (t * 1.7).sin(),
                    p.y() + 0.003 * (t * 2.3).cos(),
                    p.z() + 0.002 * (t * 0.9).sin(),
                )
            })
            .collect();
        let (grad, _) =
            model.energy_and_grad(&x, &x, &x, None, &ContactPairs::default(), &cfg, true);
        let eps = 1e-5f32;
        let mut worst = 0.0f32;
        for idx in 0..x.len() {
            for c in 0..3 {
                let mut xp = x.clone();
                let mut xm = x.clone();
                let vp = xp[idx].comp(c) + eps;
                xp[idx].set(c, vp);
                let vm = xm[idx].comp(c) - eps;
                xm[idx].set(c, vm);
                let (_, ep) =
                    model.energy_and_grad(&xp, &x, &x, None, &ContactPairs::default(), &cfg, true);
                let (_, em) =
                    model.energy_and_grad(&xm, &x, &x, None, &ContactPairs::default(), &cfg, true);
                let fd = ((ep.0[10] - em.0[10]) / (2.0 * eps as f64)) as f32;
                let g = grad[idx].comp(c);
                let rel = (fd - g).abs() / (1.0 + fd.abs().max(g.abs()));
                worst = worst.max(rel);
            }
        }
        assert!(worst < 5e-3, "tet gradient FD mismatch: {worst}");
    }

    #[test]
    fn stitch_and_attachment_gradient_match_finite_difference() {
        let cfg = Config {
            gravity: 0.0,
            cloth_contact_stiffness: 0.0,
            ..Config::default()
        };
        let model = grid_scene(3, 0.2);
        let x: Vec<V3> = model
            .rest
            .iter()
            .enumerate()
            .map(|(i, p)| *p + V3::new(0.01 * (i as f32 * 1.1).sin(), 0.02, 0.008 * i as f32))
            .collect();
        let current = model.rest.clone();
        let stitches = StitchData {
            indices: vec![[1, 4, 7], [2, 5, 8]],
            ratios: vec![0.35, 0.7],
            stiffness: 50.0,
            attachment_ids: vec![0, 8],
            attachment_targets: vec![model.rest[0], model.rest[8] + V3::new(0.0, 0.01, 0.0)],
            attachment_stiffness: 30.0,
        };
        let (grad, terms) = model.energy_and_grad_with_stitches(
            &x,
            &current,
            &current,
            None,
            &ContactPairs::default(),
            &cfg,
            &stitches,
            true,
            None,
        );
        assert!(terms.0[8] > 0.0 && terms.0[9] > 0.0);
        let eps = 1e-5f32;
        let mut worst = 0.0f32;
        for idx in 0..x.len() {
            for c in 0..3 {
                let mut xp = x.clone();
                let mut xm = x.clone();
                let vp = xp[idx].comp(c) + eps;
                xp[idx].set(c, vp);
                let vm = xm[idx].comp(c) - eps;
                xm[idx].set(c, vm);
                let (_, ep) = model.energy_and_grad_with_stitches(
                    &xp,
                    &current,
                    &current,
                    None,
                    &ContactPairs::default(),
                    &cfg,
                    &stitches,
                    true,
                    None,
                );
                let (_, em) = model.energy_and_grad_with_stitches(
                    &xm,
                    &current,
                    &current,
                    None,
                    &ContactPairs::default(),
                    &cfg,
                    &stitches,
                    true,
                    None,
                );
                let fd = ((ep.total() - em.total()) / (2.0 * eps as f64)) as f32;
                let g = grad[idx].comp(c);
                let rel = (fd - g).abs() / (1.0 + fd.abs().max(g.abs()));
                worst = worst.max(rel);
            }
        }
        assert!(worst < 5e-3, "stitch/attachment FD mismatch: {worst}");
    }

    #[test]
    fn stretching_and_bending_vanish_at_rest() {
        let model = grid_scene(5, 0.4);
        let x = model.rest.clone();
        let zero = vec![V3::ZERO; x.len()];
        let (grad, terms) = model.energy_and_grad(
            &x,
            &x,
            &x,
            Some(&BodyContact {
                shapes: 0,
                points: vec![],
                normals: vec![],
                displacement: vec![],
            }),
            &ContactPairs::default(),
            &Config {
                gravity: 0.0,
                ..Config::default()
            },
            true,
        );
        assert!(
            terms.0[1].abs() < 1e-5,
            "stretching energy at rest {}",
            terms.0[1]
        );
        assert!(
            terms.0[2].abs() < 1e-5,
            "bending energy at rest {}",
            terms.0[2]
        );
        for g in &grad {
            assert!(g.len() < 1e-3, "rest gradient not zero: {:?}", g);
        }
        let _ = zero;
    }

    #[test]
    fn finite_difference_gradient() {
        let model = grid_scene(4, 0.2);
        let n = model.vertex_count();
        // Perturb vertices and bring the sheet just above the ground and a
        // non-neighbouring vertex close to an opposite face for cloth contact.
        let mut x: Vec<V3> = model
            .rest
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let t = i as f32;
                V3::new(
                    p.x() + 0.01 * (t * 1.3).sin(),
                    0.001,
                    p.z() + 0.015 * (t * 2.1).sin(),
                )
            })
            .collect();
        x[0] = V3::new(0.06, 0.0012, 0.06);
        let current: Vec<V3> = x
            .iter()
            .map(|p| *p + V3::new(0.0004, 0.0, -0.0003))
            .collect();
        let inertial: Vec<V3> = x.iter().map(|p| *p + V3::new(0.0, 0.001, 0.0)).collect();
        let body = Body {
            components: vec![BodyComponent::ground_box(2.0, 0.1)],
        };
        let bc = body.query(&x);

        let check = |label: &str,
                     gx: &[V3],
                     gi: &[V3],
                     gc: &[V3],
                     b: Option<&BodyContact>,
                     pairs: &ContactPairs,
                     c: &Config| {
            let (grad, _) = model.energy_and_grad(gx, gi, gc, b, pairs, c, true);
            let eps = 1e-5f32;
            let mut worst = (0.0f32, 0usize, 0usize, 0.0f32, 0.0f32);
            for idx in 0..n {
                for k in 0..3 {
                    let mut xp = gx.to_vec();
                    let mut xm = gx.to_vec();
                    let vp = xp[idx].comp(k) + eps;
                    xp[idx].set(k, vp);
                    let vm = xm[idx].comp(k) - eps;
                    xm[idx].set(k, vm);
                    let (_, ep) = model.energy_and_grad(&xp, gi, gc, b, pairs, c, true);
                    let (_, em) = model.energy_and_grad(&xm, gi, gc, b, pairs, c, true);
                    let fd = ((ep.total() - em.total()) / (2.0 * eps as f64)) as f32;
                    let g = grad[idx].comp(k);
                    let rel = (fd - g).abs() / (1.0 + fd.abs().max(g.abs()));
                    if rel > worst.0 {
                        worst = (rel, idx, k, fd, g);
                    }
                }
            }
            println!("{label}: worst={worst:?}");
            worst
        };

        let base = Config {
            gravity: 3.0,
            dt: 0.01,
            tri_ke: 20.0,
            tri_ka: 30.0,
            edge_ke: 0.01,
            friction: 0.0,
            cloth_contact_stiffness: 0.0,
            ..Config::default()
        };
        let w_elastic = check(
            "elastic-only",
            &x,
            &inertial,
            &current,
            None,
            &ContactPairs::default(),
            &base,
        );

        let mut cb = base.clone();
        cb.body_contact_stiffness = 1000.0;
        let w_body = check(
            "elastic+body",
            &x,
            &inertial,
            &current,
            Some(&bc),
            &ContactPairs::default(),
            &cb,
        );

        let mut cc = base.clone();
        cc.cloth_contact_stiffness = 100.0;
        let contacts = detect_contacts(&model, &x, cc.query_radius, &cc);
        assert!(contacts.len() >= 2, "expected both VT and EE candidates");
        let pair0 = contacts
            .vt
            .iter()
            .copied()
            .find(|&(v, _)| v == 0)
            .expect("vertex 0 VT contact");
        let ff = model.faces[pair0.1];
        let (cl, _) = triangle_closest_point(x[ff[0]], x[ff[1]], x[ff[2]], x[0]);
        assert!(
            (x[0] - cl).len() < cc.cloth_contact_radius,
            "VT pair must be active"
        );
        let w_cloth = check(
            "elastic+clothcontact",
            &x,
            &inertial,
            &current,
            None,
            &contacts,
            &cc,
        );
        let (g_el, _) = model.energy_and_grad(
            &x,
            &inertial,
            &current,
            None,
            &ContactPairs::default(),
            &cc,
            false,
        );
        let (g_cc, _) = model.energy_and_grad(&x, &inertial, &current, None, &contacts, &cc, false);
        assert!(
            (g_cc[0].y() - g_el[0].y()).abs() > 1e-3,
            "cloth contact must contribute to gradient"
        );

        // NeDO's analytical friction gradient treats the normal load as fixed
        // (semi-implicit friction), so the conservative finite-difference check
        // disables friction; `friction_work` has its own fixed-load FD test.
        let mut full = cb.clone();
        full.cloth_contact_stiffness = 100.0;
        full.friction = 0.0;
        full.cloth_friction = Some(0.0);
        let contacts_full = detect_contacts(&model, &x, full.query_radius, &full);
        let w_full = check(
            "full(no friction)",
            &x,
            &inertial,
            &current,
            Some(&bc),
            &contacts_full,
            &full,
        );

        for (label, w) in [
            ("elastic", w_elastic),
            ("body", w_body),
            ("cloth", w_cloth),
            ("full", w_full),
        ] {
            assert!(
                w.0 < 5e-3,
                "finite difference mismatch for {label}: {:?}",
                w
            );
        }
    }

    #[test]
    fn friction_work_gradient_matches_finite_difference() {
        let load = 0.37f32;
        let eps = 1e-4f32;
        let samples = [
            (V3::new(4e-4, -2e-4, 3e-4), V3::new(0.0, 1.0, 0.0)),
            (V3::new(-3e-5, 0.0, 6e-5), V3::new(0.0, 1.0, 0.0)),
            (V3::new(5e-5, 3e-5, -2e-5), V3::new(0.6, 0.8, 0.0)),
        ];
        for (rel, normal) in samples {
            let (_, g) = friction_work(rel, normal, load, eps);
            let h = 1e-6f32;
            for c in 0..3 {
                let mut rp = rel;
                let mut rm = rel;
                rp.set(c, rp.comp(c) + h);
                rm.set(c, rm.comp(c) - h);
                let (vp, _) = friction_work(rp, normal, load, eps);
                let (vm, _) = friction_work(rm, normal, load, eps);
                let fd = (vp - vm) / (2.0 * h);
                assert!(
                    (fd - g.comp(c)).abs() < 2e-3,
                    "friction grad mismatch c={c} fd={fd} g={}",
                    g.comp(c)
                );
            }
        }
    }

    #[test]
    fn dat_keeps_vertex_within_reference_radius() {
        let cfg = Config::default();
        let model = grid_scene(3, 0.2);
        let reference = model.rest.clone();
        let snapshot = Snapshot {
            reference: reference.clone(),
            contacts: ContactPairs::default(),
        };
        let proposed: Vec<V3> = reference
            .iter()
            .map(|p| *p + V3::new(0.1, -0.1, 0.05))
            .collect();
        let out = dat_project(&model, &snapshot, &proposed, &reference, &cfg);
        let radius = cfg.dat_gamma * cfg.query_radius * 0.5;
        for (a, b) in out.positions.iter().zip(&reference) {
            assert!((*a - *b).len() <= radius + 1e-5);
        }
        assert!(out.needs_refresh);
    }

    #[test]
    fn dat_blocks_vertex_tunneling_through_face() {
        let cfg = Config::default();
        let model = grid_scene(4, 0.2);
        let y0 = model.rest[0].y();
        let far_face = (0..model.faces.len())
            .max_by(|&a, &b| {
                let ca = (model.rest[model.faces[a][0]]
                    + model.rest[model.faces[a][1]]
                    + model.rest[model.faces[a][2]])
                    / 3.0;
                let cb = (model.rest[model.faces[b][0]]
                    + model.rest[model.faces[b][1]]
                    + model.rest[model.faces[b][2]])
                    / 3.0;
                (ca - model.rest[0])
                    .len()
                    .partial_cmp(&(cb - model.rest[0]).len())
                    .unwrap()
            })
            .unwrap();
        let fc = (model.rest[model.faces[far_face][0]]
            + model.rest[model.faces[far_face][1]]
            + model.rest[model.faces[far_face][2]])
            / 3.0;
        let mut reference = model.rest.clone();
        reference[0] = V3::new(fc.x(), y0 + 0.001, fc.z());
        let contacts = detect_contacts(&model, &reference, cfg.query_radius, &cfg);
        assert!(
            contacts.vt.contains(&(0, far_face)),
            "expected vertex 0 over far face"
        );
        let snapshot = Snapshot {
            reference: reference.clone(),
            contacts,
        };
        let mut proposed = reference.clone();
        proposed[0].set(1, y0 - 0.2); // one-step tunneling attempt
        let out = dat_project(&model, &snapshot, &proposed, &reference, &cfg);
        assert!(
            out.positions[0].y() > y0 - 1e-4,
            "DAT should stop vertex above face, got y={} (y0={y0})",
            out.positions[0].y()
        );
        let travel = (out.positions[0] - reference[0]).len();
        assert!(travel < 0.002, "DAT step too large: travel={travel}");
    }

    #[test]
    fn grid_broadphase_matches_brute_force() {
        let cfg = Config {
            broad_phase: true,
            ..Config::default()
        };
        let model = grid_scene(7, 0.3);
        // Fold the sheet into a loose pile and add one huge face/edge that
        // exceeds the per-primitive cell budget to exercise the fallback list.
        let mut pos: Vec<V3> = model
            .rest
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let t = i as f32;
                V3::new(
                    p.x() * 0.55 + 0.07 * (t * 0.9).sin(),
                    p.y() + 0.09 * (t * 1.7).cos() + 0.02 * (t * 0.3).sin(),
                    p.z() * 0.55 + 0.06 * (t * 1.3).cos(),
                )
            })
            .collect();
        pos[0] = V3::new(40.0, 0.5, 40.0);
        for radius in [0.02f32, 0.08, 0.2] {
            let brute = detect_contacts_brute(&model, &pos, radius, &cfg);
            let grid = detect_contacts_grid(&model, &pos, radius, &cfg);
            let mut bvt = brute.vt.clone();
            let mut gvt = grid.vt.clone();
            bvt.sort_unstable();
            gvt.sort_unstable();
            assert_eq!(bvt, gvt, "VT mismatch at radius {radius}");
            let mut bee = brute.ee.clone();
            let mut gee = grid.ee.clone();
            bee.sort_unstable();
            gee.sort_unstable();
            assert_eq!(bee, gee, "EE mismatch at radius {radius}");
            assert!(!grid.vt.is_empty() || !grid.ee.is_empty());
        }
        // Broad phase flag on Config dispatches to the same result set.
        let via_config = detect_contacts(&model, &pos, 0.08, &cfg);
        let mut via_brute = detect_contacts(
            &model,
            &pos,
            0.08,
            &Config {
                broad_phase: false,
                ..cfg.clone()
            },
        );
        let mut via_config = via_config;
        via_config.vt.sort_unstable();
        via_config.ee.sort_unstable();
        via_brute.vt.sort_unstable();
        via_brute.ee.sort_unstable();
        assert_eq!(via_config.vt, via_brute.vt);
        assert_eq!(via_config.ee, via_brute.ee);
    }

    #[test]
    fn dynamic_pin_targets_follow_control() {
        let cfg = Config {
            gravity: 0.0,
            dat: false,
            iterations: 1,
            initial_scale: 0.02,
            ..Config::default()
        };
        let net = Network::zeros_for_test();
        let mut scene = grid_scene(4, 0.2);
        // Pin one corner and prescribe it (position-level kinematic pin).
        scene.pinned[0] = true;
        let body = Body { components: vec![] };
        let solver = Solver {
            model: &scene,
            body: &body,
            net: &net,
            cfg: &cfg,
            stitches: StitchData::default(),
            pin_targets: vec![(0, scene.rest[0])],
            prescribe_pins: true,
            attachment_bindings: Vec::new(),
        };
        let mut state = State {
            positions: scene.rest.clone(),
            velocity: vec![V3::ZERO; scene.vertex_count()],
            previous_velocity: None,
            history: None,
            collision_snapshot: None,
            frame: 0,
        };
        let mut target = scene.rest[0];
        for f in 0..6 {
            target += V3::new(0.01, 0.004 * (f as f32).sin(), -0.005);
            let control = Control {
                pin_targets: vec![target],
                attachment_targets: Vec::new(),
            };
            solver.step_control(&mut state, false, &control);
            assert!(
                (state.positions[0] - target).len() < 1e-6,
                "dynamic pin drift at frame {f}: {:?}",
                state.positions[0]
            );
        }
        let state_history = state.history.as_ref().unwrap();
        assert_eq!(state_history.log_scale.len(), 1);
    }
}
