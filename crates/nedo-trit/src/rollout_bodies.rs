//! Extra body representations for NeDO rollout:
//! analytic signed-distance colliders, arbitrary OBJ triangle meshes and
//! linearly-blended-skinned (skeleton driven) body meshes.

use super::*;

/// Analytic signed-distance shape used as a collision body component.
#[derive(Clone, Debug)]
pub(crate) enum SdfShape {
    Sphere { center: V3, radius: f32 },
    Box { center: V3, half: V3 },
    Obb { center: V3, half: V3, axes: [V3; 3] },
    Torus { center: V3, major: f32, minor: f32 },
    Capsule { a: V3, b: V3, radius: f32 },
}

impl SdfShape {
    pub(crate) fn translate(&mut self, off: V3) {
        match self {
            SdfShape::Sphere { center, .. }
            | SdfShape::Box { center, .. }
            | SdfShape::Obb { center, .. }
            | SdfShape::Torus { center, .. } => {
                *center += off;
            }
            SdfShape::Capsule { a, b, .. } => {
                *a += off;
                *b += off;
            }
        }
    }

    /// Nearest surface point, outward unit normal and signed distance
    /// (positive outside, negative inside).
    pub(crate) fn query(&self, p: V3) -> (V3, V3, f32) {
        match *self {
            SdfShape::Sphere { center, radius } => {
                let rel = p - center;
                let len = rel.len();
                let n = if len > 1e-8 {
                    rel / len
                } else {
                    V3::new(0.0, 1.0, 0.0)
                };
                let sd = len - radius;
                (center + n * radius, n, sd)
            }
            SdfShape::Box { center, half } => {
                let rel = p - center;
                let q = V3::new(
                    clamp(rel.x(), -half.x(), half.x()),
                    clamp(rel.y(), -half.y(), half.y()),
                    clamp(rel.z(), -half.z(), half.z()),
                );
                let outside = rel - q;
                if outside.len_sq() > 1e-16 {
                    let d = outside.len();
                    let n = outside / d;
                    let sd = if half.x() * half.y() * half.z() > 0.0 {
                        // Exact outside distance to box surface.
                        d
                    } else {
                        d
                    };
                    return (center + q, n, sd);
                }
                // Inside: distance to nearest face.
                let dx = half.x() - rel.x().abs();
                let dy = half.y() - rel.y().abs();
                let dz = half.z() - rel.z().abs();
                let (d, axis) = if dx <= dy && dx <= dz {
                    (dx, 0)
                } else if dy <= dz {
                    (dy, 1)
                } else {
                    (dz, 2)
                };
                let s = if axis == 0 {
                    if rel.x() >= 0.0 { 1.0 } else { -1.0 }
                } else if axis == 1 {
                    if rel.y() >= 0.0 { 1.0 } else { -1.0 }
                } else if rel.z() >= 0.0 {
                    1.0
                } else {
                    -1.0
                };
                let mut n = V3::ZERO;
                n.set(axis, s);
                (p + n * d, n, -d)
            }
            SdfShape::Obb { center, half, axes } => {
                let rel = p - center;
                let local = V3::new(rel.dot(axes[0]), rel.dot(axes[1]), rel.dot(axes[2]));
                let to_world = |v: V3| axes[0] * v.x() + axes[1] * v.y() + axes[2] * v.z();
                let q = V3::new(
                    clamp(local.x(), -half.x(), half.x()),
                    clamp(local.y(), -half.y(), half.y()),
                    clamp(local.z(), -half.z(), half.z()),
                );
                let outside = local - q;
                if outside.len_sq() > 1e-16 {
                    let d = outside.len();
                    let n_local = outside / d;
                    return (center + to_world(q), to_world(n_local), d);
                }
                let dx = half.x() - local.x().abs();
                let dy = half.y() - local.y().abs();
                let dz = half.z() - local.z().abs();
                let (d, axis) = if dx <= dy && dx <= dz {
                    (dx, 0)
                } else if dy <= dz {
                    (dy, 1)
                } else {
                    (dz, 2)
                };
                let local_n = if axis == 0 {
                    V3::new(if local.x() >= 0.0 { 1.0 } else { -1.0 }, 0.0, 0.0)
                } else if axis == 1 {
                    V3::new(0.0, if local.y() >= 0.0 { 1.0 } else { -1.0 }, 0.0)
                } else {
                    V3::new(0.0, 0.0, if local.z() >= 0.0 { 1.0 } else { -1.0 })
                };
                (
                    center + to_world(local + local_n * d),
                    to_world(local_n),
                    -d,
                )
            }
            SdfShape::Torus {
                center,
                major,
                minor,
            } => {
                let rel = p - center;
                let rho = (rel.x() * rel.x() + rel.z() * rel.z()).sqrt();
                let qx = rho - major;
                let qy = rel.y();
                let len = (qx * qx + qy * qy).sqrt();
                let n = if len > 1e-8 {
                    let dir_x = if rho > 1e-8 { rel.x() / rho } else { 1.0 };
                    let dir_z = if rho > 1e-8 { rel.z() / rho } else { 0.0 };
                    V3::new(dir_x * qx, qy, dir_z * qx) / len
                } else {
                    V3::new(0.0, 1.0, 0.0)
                };
                let sd = len - minor;
                (p - n * sd, n, sd)
            }
            SdfShape::Capsule { a, b, radius } => {
                let ab = b - a;
                let denom = ab.len_sq().max(1e-16);
                let s = clamp((p - a).dot(ab) / denom, 0.0, 1.0);
                let axis_pt = a + ab * s;
                let rel = p - axis_pt;
                let len = rel.len();
                let n = if len > 1e-8 {
                    rel / len
                } else {
                    let perp = V3::new(0.0, 1.0, 0.0);
                    let proj = ab * (perp.dot(ab) / denom);
                    (perp - proj).normalized()
                };
                let sd = len - radius;
                (axis_pt + n * radius, n, sd)
            }
        }
    }
}

/// Parse a Wavefront OBJ (vertices and polygonal faces, fan-triangulated).
/// Texture/normal indices after `/` are ignored.
pub(crate) fn parse_obj_checked(text: &str) -> Result<(Vec<V3>, Vec<[usize; 3]>), String> {
    let mut verts: Vec<V3> = Vec::new();
    let mut faces: Vec<[usize; 3]> = Vec::new();
    for (line_index, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut it = line.split_whitespace();
        match it.next() {
            Some("v") => {
                let x: f32 = it.next().and_then(|s| s.parse().ok()).unwrap_or(0.0);
                let y: f32 = it.next().and_then(|s| s.parse().ok()).unwrap_or(0.0);
                let z: f32 = it.next().and_then(|s| s.parse().ok()).unwrap_or(0.0);
                if !x.is_finite() || !y.is_finite() || !z.is_finite() {
                    return Err(format!(
                        "OBJ line {} has a non-finite vertex coordinate",
                        line_index + 1
                    ));
                }
                verts.push(V3::new(x, y, z));
            }
            Some("f") => {
                let mut ids: Vec<usize> = Vec::new();
                for tok in it {
                    let idx_str = tok.split('/').next().unwrap_or("");
                    let raw: isize = idx_str.parse().unwrap_or(0);
                    if raw > 0 {
                        ids.push((raw - 1) as usize);
                    } else if raw < 0 {
                        let idx = verts.len() as isize + raw;
                        if idx >= 0 {
                            ids.push(idx as usize);
                        }
                    }
                }
                if ids.len() >= 3 {
                    for k in 1..ids.len() - 1 {
                        faces.push([ids[0], ids[k], ids[k + 1]]);
                    }
                }
            }
            _ => {}
        }
    }
    if verts.is_empty() || faces.is_empty() {
        return Err("OBJ contains no geometry".to_owned());
    }
    for (face_index, face) in faces.iter().enumerate() {
        for &index in face {
            if index >= verts.len() {
                return Err(format!(
                    "OBJ face {face_index} references vertex {index} out of range ({})",
                    verts.len()
                ));
            }
        }
    }
    Ok((verts, faces))
}

pub(crate) fn parse_obj(text: &str) -> (Vec<V3>, Vec<[usize; 3]>) {
    parse_obj_checked(text).unwrap_or_else(|error| panic!("{error}"))
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Mat3 {
    pub a: [[f32; 3]; 3],
}

impl Mat3 {
    pub(crate) const IDENTITY: Mat3 = Mat3 {
        a: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
    };

    #[allow(dead_code)]
    pub(crate) fn rot_x(angle: f32) -> Self {
        let (s, c) = angle.sin_cos();
        Mat3 {
            a: [[1.0, 0.0, 0.0], [0.0, c, -s], [0.0, s, c]],
        }
    }
    #[allow(dead_code)]
    pub(crate) fn rot_y(angle: f32) -> Self {
        let (s, c) = angle.sin_cos();
        Mat3 {
            a: [[c, 0.0, s], [0.0, 1.0, 0.0], [-s, 0.0, c]],
        }
    }
    pub(crate) fn rot_z(angle: f32) -> Self {
        let (s, c) = angle.sin_cos();
        Mat3 {
            a: [[c, -s, 0.0], [s, c, 0.0], [0.0, 0.0, 1.0]],
        }
    }
    pub(crate) fn mul(self, o: Mat3) -> Mat3 {
        let mut r = [[0.0f32; 3]; 3];
        for i in 0..3 {
            for j in 0..3 {
                r[i][j] = (0..3).map(|k| self.a[i][k] * o.a[k][j]).sum();
            }
        }
        Mat3 { a: r }
    }
    pub(crate) fn apply(self, v: V3) -> V3 {
        V3::new(
            self.a[0][0] * v.x() + self.a[0][1] * v.y() + self.a[0][2] * v.z(),
            self.a[1][0] * v.x() + self.a[1][1] * v.y() + self.a[1][2] * v.z(),
            self.a[2][0] * v.x() + self.a[2][1] * v.y() + self.a[2][2] * v.z(),
        )
    }
}

/// Rigid/affine transform `p -> R p + t`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Affine {
    pub r: Mat3,
    pub t: V3,
}

impl Affine {
    pub(crate) fn identity() -> Self {
        Affine {
            r: Mat3::IDENTITY,
            t: V3::ZERO,
        }
    }
    #[allow(dead_code)]
    pub(crate) fn apply(&self, p: V3) -> V3 {
        self.r.apply(p) + self.t
    }
    /// `self ∘ other`: apply `other` first, then `self`.
    pub(crate) fn compose(&self, other: Affine) -> Affine {
        Affine {
            r: self.r.mul(other.r),
            t: self.r.apply(other.t) + self.t,
        }
    }
}

/// Body mesh driven by a small skeleton with dual-quaternion skinning (DQS).
#[derive(Clone, Debug)]
pub(crate) struct SkinnedBody {
    pub rest: Vec<V3>,
    pub faces: Vec<[usize; 3]>,
    pub joints: Vec<V3>,
    pub parents: Vec<Option<usize>>,
    /// Up to four bone influences per vertex (from `trit-rig`).
    pub bone_ids: Vec<[usize; 4]>,
    pub weights: Vec<[f32; 4]>,
}

impl SkinnedBody {
    /// Build a closed tube along the X axis (rest bottom rests on y = 0),
    /// suitable for an animated bending arm under a cloth sheet.
    pub(crate) fn tube_x(radius: f32, length: f32, segments: usize, rings: usize) -> Self {
        let mut rest = Vec::new();
        let s = segments.max(3);
        let r = rings.max(1);
        for ring in 0..=r {
            let x = -0.5 * length + length * ring as f32 / r as f32;
            for j in 0..s {
                let th = 2.0 * std::f32::consts::PI * j as f32 / s as f32;
                rest.push(V3::new(x, radius + radius * th.cos(), radius * th.sin()));
            }
        }
        let mut faces = Vec::new();
        for ring in 0..r {
            for j in 0..s {
                let j1 = (j + 1) % s;
                let a = ring * s + j;
                let b = ring * s + j1;
                let c = (ring + 1) * s + j;
                let d = (ring + 1) * s + j1;
                faces.push([a, c, b]);
                faces.push([b, c, d]);
            }
        }
        let c0 = rest.len();
        rest.push(V3::new(-0.5 * length, radius, 0.0));
        let c1 = rest.len();
        rest.push(V3::new(0.5 * length, radius, 0.0));
        for j in 0..s {
            let j1 = (j + 1) % s;
            faces.push([c0, j1, j]);
            let base = r * s;
            faces.push([c1, base + j, base + j1]);
        }
        let center = V3::new(0.0, radius, 0.0);
        for f in &mut faces {
            let n = (rest[f[1]] - rest[f[0]]).cross(rest[f[2]] - rest[f[0]]);
            let fc = (rest[f[0]] + rest[f[1]] + rest[f[2]]) / 3.0;
            if n.dot(fc - center) < 0.0 {
                f.swap(1, 2);
            }
        }
        let mut body = Self::auto_rig(rest, faces, 0, 3);
        // Re-center extracted joints on the tube axis so the demo bends cleanly.
        let n = body.joints.len();
        for (i, joint) in body.joints.iter_mut().enumerate() {
            let t = if n > 1 {
                i as f32 / (n - 1) as f32
            } else {
                0.5
            };
            *joint = V3::new(-0.5 * length + length * t, radius, 0.0);
        }
        body
    }

    /// Automatically skin an arbitrary mesh with `trit-rig` (voxel geodesic
    /// skeleton + geodesic teacher weights + optional local neural refiner).
    /// Falls back to the legacy axis-spaced rig only if `trit-rig` rejects the
    /// mesh (for example a degenerate/ultra-thin shape).
    pub(crate) fn auto_rig(
        rest: Vec<V3>,
        faces: Vec<[usize; 3]>,
        axis: usize,
        bone_count: usize,
    ) -> Self {
        let vertices_mm: Vec<[f32; 3]> = rest
            .iter()
            .map(|p| [p.x() * 1000.0, p.y() * 1000.0, p.z() * 1000.0])
            .collect();
        let mesh = trit_rig::Mesh {
            vertices: vertices_mm,
            triangles: faces
                .iter()
                .map(|face| [face[0] as u32, face[1] as u32, face[2] as u32])
                .collect(),
        };
        let max_joints = bone_count.clamp(2, 32) as u16;
        let options = trit_rig::AutoRigOptions {
            voxel_resolution: 20,
            max_joints,
            skin: trit_rig::SkinOptions::default(),
        };
        if let Ok(result) = trit_rig::auto_rig_with_min_joints(&mesh, &options, max_joints) {
            let joints: Vec<V3> = result
                .skeleton
                .joints
                .iter()
                .map(|joint| {
                    V3::new(
                        joint.position_mm[0] as f32 / 1000.0,
                        joint.position_mm[1] as f32 / 1000.0,
                        joint.position_mm[2] as f32 / 1000.0,
                    )
                })
                .collect();
            let parents: Vec<Option<usize>> = result
                .skeleton
                .joints
                .iter()
                .map(|joint| joint.parent.map(usize::from))
                .collect();
            let bones = result.skeleton.bones();
            let mut bone_ids = Vec::with_capacity(rest.len());
            let mut weights = Vec::with_capacity(rest.len());
            for vertex in &result.weights.vertices {
                let mut ids = [0usize; 4];
                let mut ws = [0.0f32; 4];
                for (slot, influence) in vertex.iter().enumerate().take(4) {
                    let bone = usize::from(influence.bone);
                    let joint = bones
                        .get(bone)
                        .map_or(joint_root_or_zero(&parents), |b| usize::from(b.child_joint));
                    ids[slot] = joint;
                    ws[slot] = f32::from(influence.weight_q16) / 65535.0;
                }
                if ws.iter().sum::<f32>() <= 0.0 {
                    ids[0] = 0;
                    ws[0] = 1.0;
                }
                bone_ids.push(ids);
                weights.push(ws);
            }
            return Self {
                rest,
                faces,
                joints,
                parents,
                bone_ids,
                weights,
            };
        }
        Self::auto_rig_axis(rest, faces, axis, bone_count)
    }

    /// Legacy uniform-axis rig kept as a deterministic fallback when
    /// `trit-rig` cannot voxelize a degenerate mesh.
    fn auto_rig_axis(
        mut rest: Vec<V3>,
        faces: Vec<[usize; 3]>,
        axis: usize,
        bone_count: usize,
    ) -> Self {
        let bones = bone_count.max(2);
        let coord = |p: V3| match axis {
            0 => p.x(),
            1 => p.y(),
            _ => p.z(),
        };
        let mut lo = f32::INFINITY;
        let mut hi = f32::NEG_INFINITY;
        for &p in &rest {
            lo = lo.min(coord(p));
            hi = hi.max(coord(p));
        }
        let mut joints: Vec<V3> = (0..bones)
            .map(|i| {
                let t = if bones > 1 {
                    i as f32 / (bones - 1) as f32
                } else {
                    0.5
                };
                let mut p = rest[0];
                match axis {
                    0 => p.set(0, lo + (hi - lo) * t),
                    1 => p.set(1, lo + (hi - lo) * t),
                    _ => p.set(2, lo + (hi - lo) * t),
                }
                p
            })
            .collect();
        // Center unconstrained coordinates on the mesh centroid for nicer bends.
        let mut centroid = V3::ZERO;
        for &p in &rest {
            centroid += p;
        }
        centroid = centroid / rest.len() as f32;
        for j in &mut joints {
            match axis {
                0 => {
                    j.set(1, centroid.y());
                    j.set(2, centroid.z());
                }
                1 => {
                    j.set(0, centroid.x());
                    j.set(2, centroid.z());
                }
                _ => {
                    j.set(0, centroid.x());
                    j.set(1, centroid.y());
                }
            }
        }
        let mut bone_ids = Vec::with_capacity(rest.len());
        let mut weights = Vec::with_capacity(rest.len());
        let span = (hi - lo).max(1e-8);
        for p in &mut rest {
            let t = ((coord(*p) - lo) / span).clamp(0.0, 1.0);
            let scaled = t * (bones - 1) as f32;
            let i0 = (scaled.floor() as usize).min(bones - 1);
            let i1 = (i0 + 1).min(bones - 1);
            let w1 = if i0 == i1 { 0.0 } else { scaled - i0 as f32 };
            bone_ids.push([i0, i1, i0, i0]);
            weights.push([1.0 - w1, w1, 0.0, 0.0]);
        }
        let parents = (0..bones)
            .map(|i| if i == 0 { None } else { Some(i - 1) })
            .collect();
        Self {
            rest,
            faces,
            joints,
            parents,
            bone_ids,
            weights,
        }
    }

    /// Dual-quaternion-skinning (DQS) pose from per-bone local rotations
    /// (about each joint) and local translations. Returns skinned vertices.
    ///
    /// Every world bone transform is converted to a unit dual quaternion;
    /// vertex influences are blended with antipodality correction and the
    /// blended rigid transform is applied to the rest point. Unlike LBS this
    /// keeps bone lengths rigid under large twists (no candy-wrapper
    /// collapse).
    pub(crate) fn pose(&self, rotations: &[Mat3], translations: &[V3]) -> Vec<V3> {
        let n = self.joints.len();
        assert_eq!(rotations.len(), n);
        let mut world = vec![Affine::identity(); n];
        for i in 0..n {
            let t = translations.get(i).copied().unwrap_or(V3::ZERO);
            let r = rotations[i];
            let joint = self.joints[i];
            let local = Affine {
                r,
                t: joint - r.apply(joint) + t,
            };
            world[i] = match self.parents[i] {
                Some(p) => {
                    assert!(p < i, "joint parents must precede children");
                    world[p].compose(local)
                }
                None => local,
            };
        }
        let dual: Vec<DualQuat> = world.iter().map(DualQuat::from_affine).collect();
        self.rest
            .iter()
            .enumerate()
            .map(|(vi, &p)| {
                let ids = self.bone_ids[vi];
                let ws = self.weights[vi];
                let mut reference: Option<[f32; 4]> = None;
                let mut blended_re = [0.0f32; 4];
                let mut blended_dual = [0.0f32; 4];
                for slot in 0..4 {
                    let weight = ws[slot];
                    if weight <= 0.0 {
                        continue;
                    }
                    let dq = dual[ids[slot]];
                    let sign = match reference {
                        None => {
                            reference = Some(dq.r);
                            1.0
                        }
                        Some(reference) => {
                            if quat_dot(dq.r, reference) < 0.0 {
                                -1.0
                            } else {
                                1.0
                            }
                        }
                    };
                    let scaled = weight * sign;
                    for k in 0..4 {
                        blended_re[k] += dq.r[k] * scaled;
                        blended_dual[k] += dq.d[k] * scaled;
                    }
                }
                let norm = quat_len(blended_re);
                if norm <= 1e-8 {
                    return p;
                }
                for k in 0..4 {
                    blended_re[k] /= norm;
                    blended_dual[k] /= norm;
                }
                transform_by_dual_quat(p, blended_re, blended_dual)
            })
            .collect()
    }
}

#[derive(Clone, Copy)]
struct DualQuat {
    r: [f32; 4],
    d: [f32; 4],
}

impl DualQuat {
    fn from_affine(affine: &Affine) -> Self {
        let r = quat_from_mat3(affine.r);
        let t = [0.0, affine.t.x(), affine.t.y(), affine.t.z()];
        // d = 0.5 * (0, t) * r
        let product = quat_mul(t, r);
        let d = [
            product[0] * 0.5,
            product[1] * 0.5,
            product[2] * 0.5,
            product[3] * 0.5,
        ];
        Self { r, d }
    }
}

fn quat_dot(a: [f32; 4], b: [f32; 4]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2] + a[3] * b[3]
}

fn quat_len(q: [f32; 4]) -> f32 {
    quat_dot(q, q).sqrt()
}

fn quat_mul(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    let (aw, ax, ay, az) = (a[0], a[1], a[2], a[3]);
    let (bw, bx, by, bz) = (b[0], b[1], b[2], b[3]);
    [
        aw * bw - ax * bx - ay * by - az * bz,
        aw * bx + ax * bw + ay * bz - az * by,
        aw * by - ax * bz + ay * bw + az * bx,
        aw * bz + ax * by - ay * bx + az * bw,
    ]
}

fn quat_conj(q: [f32; 4]) -> [f32; 4] {
    [q[0], -q[1], -q[2], -q[3]]
}

fn quat_rotate(p: V3, q: [f32; 4]) -> V3 {
    let pure = [0.0, p.x(), p.y(), p.z()];
    let rotated = quat_mul(quat_mul(q, pure), quat_conj(q));
    V3([rotated[1], rotated[2], rotated[3]])
}

fn transform_by_dual_quat(p: V3, r: [f32; 4], d: [f32; 4]) -> V3 {
    let rotated = quat_rotate(p, r);
    let translation = quat_mul(d, quat_conj(r));
    rotated
        + V3([
            translation[1] * 2.0,
            translation[2] * 2.0,
            translation[3] * 2.0,
        ])
}

fn quat_from_mat3(m: Mat3) -> [f32; 4] {
    let a = m.a;
    let trace = a[0][0] + a[1][1] + a[2][2];
    let q = if trace > 0.0 {
        let s = (trace + 1.0).sqrt() * 2.0;
        [
            0.25 * s,
            (a[2][1] - a[1][2]) / s,
            (a[0][2] - a[2][0]) / s,
            (a[1][0] - a[0][1]) / s,
        ]
    } else if a[0][0] > a[1][1] && a[0][0] > a[2][2] {
        let s = (1.0 + a[0][0] - a[1][1] - a[2][2]).sqrt() * 2.0;
        [
            (a[2][1] - a[1][2]) / s,
            0.25 * s,
            (a[0][1] + a[1][0]) / s,
            (a[0][2] + a[2][0]) / s,
        ]
    } else if a[1][1] > a[2][2] {
        let s = (1.0 + a[1][1] - a[0][0] - a[2][2]).sqrt() * 2.0;
        [
            (a[0][2] - a[2][0]) / s,
            (a[0][1] + a[1][0]) / s,
            0.25 * s,
            (a[1][2] + a[2][1]) / s,
        ]
    } else {
        let s = (1.0 + a[2][2] - a[0][0] - a[1][1]).sqrt() * 2.0;
        [
            (a[1][0] - a[0][1]) / s,
            (a[0][2] + a[2][0]) / s,
            (a[1][2] + a[2][1]) / s,
            0.25 * s,
        ]
    };
    let norm = quat_len(q);
    if norm > 0.0 {
        [q[0] / norm, q[1] / norm, q[2] / norm, q[3] / norm]
    } else {
        [1.0, 0.0, 0.0, 0.0]
    }
}

fn joint_root_or_zero(parents: &[Option<usize>]) -> usize {
    parents.iter().position(Option::is_none).unwrap_or(0)
}

/// Attachment spring bound to a moving triangle surface (barycentric point
/// plus an offset in the triangle's local frame), matching NeDO's
/// `attachment_targets` surface evaluation.
#[derive(Clone, Debug)]
pub(crate) struct SurfaceAttachment {
    pub row: usize,
    pub tri: [usize; 3],
    pub bary: [f32; 3],
    pub offset: [f32; 3],
}

pub(crate) fn triangle_frame(verts: &[V3], tri: [usize; 3]) -> (V3, V3, V3) {
    let p0 = verts[tri[0]];
    let p1 = verts[tri[1]];
    let p2 = verts[tri[2]];
    let first = (p1 - p0).normalized();
    let normal = first.cross(p2 - p0).normalized();
    let second = normal.cross(first);
    (first, second, normal)
}

pub(crate) fn surface_target(verts: &[V3], a: &SurfaceAttachment) -> V3 {
    let p0 = verts[a.tri[0]];
    let p1 = verts[a.tri[1]];
    let p2 = verts[a.tri[2]];
    let base = p0 * a.bary[0] + p1 * a.bary[1] + p2 * a.bary[2];
    let (first, second, normal) = triangle_frame(verts, a.tri);
    base + first * a.offset[0] + second * a.offset[1] + normal * a.offset[2]
}

/// Find the nearest surface triangle for `p` and encode its local-frame
/// offset so it can follow a deforming/moving body.
pub(crate) fn bind_to_surface(
    row: usize,
    p: V3,
    verts: &[V3],
    faces: &[[usize; 3]],
) -> SurfaceAttachment {
    let mut best = f32::INFINITY;
    let mut best_tri = faces[0];
    let mut best_bary = V3::new(1.0, 0.0, 0.0);
    let mut best_pt = verts[faces[0][0]];
    for &f in faces {
        let (cl, bary) = triangle_closest_point(verts[f[0]], verts[f[1]], verts[f[2]], p);
        let d2 = (p - cl).len_sq();
        if d2 < best {
            best = d2;
            best_tri = f;
            best_bary = bary;
            best_pt = cl;
        }
    }
    let (first, second, normal) = triangle_frame(verts, best_tri);
    let off = p - best_pt;
    SurfaceAttachment {
        row,
        tri: best_tri,
        bary: [best_bary.x(), best_bary.y(), best_bary.z()],
        offset: [off.dot(first), off.dot(second), off.dot(normal)],
    }
}

pub(crate) fn resolve_surface_targets(
    bindings: &[SurfaceAttachment],
    base_targets: &[V3],
    body_verts: &[V3],
) -> Vec<V3> {
    let mut out = base_targets.to_vec();
    for b in bindings {
        if b.row < out.len() {
            out[b.row] = surface_target(body_verts, b);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{Mat3, SkinnedBody, V3};

    #[test]
    fn skinned_body_consumes_trit_rig_and_keeps_q16_weights() {
        let body = SkinnedBody::tube_x(0.05, 0.3, 8, 4);
        assert!(
            body.joints.len() >= 3 && body.joints.len() <= 4,
            "tube_x should request intermediate bend joints, got {}",
            body.joints.len()
        );
        assert_eq!(body.parents.len(), body.joints.len());
        for (i, parent) in body.parents.iter().enumerate() {
            if let Some(p) = parent {
                assert!(*p < i, "parent must precede child");
            }
        }
        for weights in &body.weights {
            let sum: f32 = weights.iter().sum();
            assert!((sum - 1.0).abs() <= 1.0e-3, "weights sum {sum}");
        }
        let rotations = vec![Mat3::IDENTITY; body.joints.len()];
        let translations = vec![V3::ZERO; body.joints.len()];
        let posed = body.pose(&rotations, &translations);
        for (a, b) in body.rest.iter().zip(&posed) {
            assert!((*a - *b).len() < 1.0e-3);
        }
    }

    #[test]
    fn dual_quaternion_skinning_keeps_distance_under_large_twist() {
        let body = SkinnedBody {
            rest: vec![V3([0.1, 0.0, 0.0]), V3([0.1, 0.1, 0.0])],
            faces: Vec::new(),
            joints: vec![V3([0.0, 0.0, 0.0]), V3([0.1, 0.0, 0.0])],
            parents: vec![None, Some(0)],
            bone_ids: vec![[0, 1, 0, 0], [0, 1, 0, 0]],
            weights: vec![[0.5, 0.5, 0.0, 0.0], [0.5, 0.5, 0.0, 0.0]],
        };
        let rotations = vec![Mat3::IDENTITY, Mat3::rot_x(170.0_f32.to_radians())];
        let posed = body.pose(&rotations, &[V3::ZERO, V3::ZERO]);
        let distance = (posed[1] - posed[0]).len();
        // A linear blend would collapse this 0.1 m segment to ~0.0087 m
        // (2 * 0.05 * cos(85°)); dual quaternions keep it rigid.
        assert!(
            (distance - 0.1).abs() < 1.0e-4,
            "DQS should preserve distance, got {distance}"
        );
    }
}
