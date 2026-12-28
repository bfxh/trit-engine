//! Projection, capsule tessellation and small vector / color helpers.

use super::*;

/// Camera basis from yaw/pitch in degrees: yaw 0 looks along +z, +90 along +x.
pub(super) fn basis(yaw_deg: f32, pitch_deg: f32) -> ([f32; 3], [f32; 3], [f32; 3]) {
    let yaw = yaw_deg * PI / 180.0;
    let pitch = pitch_deg * PI / 180.0;
    let (sy, cy) = (yaw.sin(), yaw.cos());
    let (sp, cp) = (pitch.sin(), pitch.cos());
    let fwd = [sy * cp, sp, cy * cp];
    // right = normalise(world up × forward), flat by construction.
    let right = normalize3([fwd[2], 0.0, -fwd[0]]);
    let up = [
        fwd[1] * right[2] - fwd[2] * right[1],
        fwd[2] * right[0] - fwd[0] * right[2],
        fwd[0] * right[1] - fwd[1] * right[0],
    ];
    (right, up, fwd)
}

/// Projects the eight corners of a box to screen space, or `None` if any corner
/// is behind the near plane (no clipping, see the crate docs).
#[allow(clippy::too_many_arguments)]
pub(super) fn project_box(
    center: [f32; 3],
    half: [f32; 3],
    rotation: Option<[f32; 4]>,
    right: [f32; 3],
    up: [f32; 3],
    fwd: [f32; 3],
    aspect: f32,
    f: f32,
    width: u32,
    height: u32,
) -> Option<[[f32; 3]; 8]> {
    let mut out = [[0.0f32; 3]; 8];
    for (i, slot) in out.iter_mut().enumerate() {
        let local = [
            if i & 1 == 0 { -half[0] } else { half[0] },
            if i & 2 == 0 { -half[1] } else { half[1] },
            if i & 4 == 0 { -half[2] } else { half[2] },
        ];
        let rotated = rotation.map_or(local, |q| rotate_quat(q, local));
        let p = [
            center[0] + rotated[0],
            center[1] + rotated[1],
            center[2] + rotated[2],
        ];
        let z = dot3(p, fwd);
        if z < NEAR_M {
            return None;
        }
        let x = dot3(p, right);
        let y = dot3(p, up);
        let ndc_x = (x / z) * f / aspect;
        let ndc_y = (y / z) * f;
        *slot = [
            (ndc_x * 0.5 + 0.5) * width as f32,
            (0.5 - ndc_y * 0.5) * height as f32,
            1.0 / z,
        ];
    }
    Some(out)
}

/// Rotate `v` by the unit quaternion `q` (`[x, y, z, w]`).
pub(super) fn rotate_quat(q: [f32; 4], v: [f32; 3]) -> [f32; 3] {
    let qv = [q[0], q[1], q[2]];
    let t = cross(qv, v);
    let t = [t[0] * 2.0, t[1] * 2.0, t[2] * 2.0];
    let w_t = [t[0] * q[3], t[1] * q[3], t[2] * q[3]];
    add3(v, add3(w_t, cross(qv, t)))
}

/// Project one camera-relative point. `None` means it is behind the near plane.
#[allow(clippy::too_many_arguments)]
pub(super) fn project_point(
    p: [f32; 3],
    right: [f32; 3],
    up: [f32; 3],
    fwd: [f32; 3],
    aspect: f32,
    f: f32,
    width: u32,
    height: u32,
) -> Option<[f32; 3]> {
    let z = dot3(p, fwd);
    if z < NEAR_M {
        return None;
    }
    let x = dot3(p, right);
    let y = dot3(p, up);
    let ndc_x = (x / z) * f / aspect;
    let ndc_y = (y / z) * f;
    Some([
        (ndc_x * 0.5 + 0.5) * width as f32,
        (0.5 - ndc_y * 0.5) * height as f32,
        1.0 / z,
    ])
}

/// Triangles of a vertical capsule: a cylinder plus two hemispherical caps.
/// Segment count is deliberately low; this is a reference silhouette, not a
/// production tessellator.
pub(super) fn capsule_triangles(
    center: [f32; 3],
    radius: f32,
    half_height: f32,
) -> Vec<[[f32; 3]; 3]> {
    const SEGMENTS: usize = 20;
    const CAP_RINGS: usize = 6;
    let bottom_pole = [center[0], center[1] - half_height - radius, center[2]];
    let top_pole = [center[0], center[1] + half_height + radius, center[2]];
    // Cap rings exclude the poles; a fan closes each tip. If the pole ring were
    // included as a zero-radius ring, every triangle touching it would have two
    // identical vertices and the tip would be a hole.
    let mut rings: Vec<Vec<[f32; 3]>> = Vec::with_capacity(2 * CAP_RINGS);
    for i in 1..=CAP_RINGS {
        let phi = -PI / 2.0 + (PI / 2.0) * i as f32 / CAP_RINGS as f32;
        rings.push(capsule_ring(
            center,
            radius * phi.cos(),
            center[1] - half_height + radius * phi.sin(),
        ));
    }
    for i in 0..CAP_RINGS {
        let phi = (PI / 2.0) * i as f32 / CAP_RINGS as f32;
        rings.push(capsule_ring(
            center,
            radius * phi.cos(),
            center[1] + half_height + radius * phi.sin(),
        ));
    }
    let mut triangles = Vec::with_capacity(2 * SEGMENTS + (rings.len() - 1) * SEGMENTS * 2);
    for s in 0..SEGMENTS {
        let j = (s + 1) % SEGMENTS;
        triangles.push([bottom_pole, rings[0][s], rings[0][j]]);
    }
    for pair in rings.windows(2) {
        let (lower, upper) = (&pair[0], &pair[1]);
        for s in 0..SEGMENTS {
            let j = (s + 1) % SEGMENTS;
            triangles.push([lower[s], lower[j], upper[j]]);
            triangles.push([lower[s], upper[j], upper[s]]);
        }
    }
    let last = rings.last().expect("cap rings");
    for s in 0..SEGMENTS {
        let j = (s + 1) % SEGMENTS;
        triangles.push([top_pole, last[s], last[j]]);
    }
    triangles
}

pub(super) fn capsule_ring(center: [f32; 3], radius: f32, y: f32) -> Vec<[f32; 3]> {
    const SEGMENTS: usize = 20;
    let mut ring = Vec::with_capacity(SEGMENTS);
    for s in 0..SEGMENTS {
        let theta = 2.0 * PI * s as f32 / SEGMENTS as f32;
        ring.push([
            center[0] + radius * theta.cos(),
            y,
            center[2] + radius * theta.sin(),
        ]);
    }
    ring
}

pub(super) fn add3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

pub(super) fn sub3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

pub(super) fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

pub(super) fn edge(a: [f32; 3], b: [f32; 3], p: [f32; 3]) -> f32 {
    (b[0] - a[0]) * (p[1] - a[1]) - (b[1] - a[1]) * (p[0] - a[0])
}

pub(super) fn dot3(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

pub(super) fn normalize3(v: [f32; 3]) -> [f32; 3] {
    let n = dot3(v, v).sqrt();
    if n <= f32::EPSILON {
        return [0.0, 0.0, 0.0];
    }
    [v[0] / n, v[1] / n, v[2] / n]
}

pub(super) fn lerp3(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
    ]
}

pub(super) fn to_u8(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}

/// Stable colour per asset: hue from the id, saturation/value fixed so cubes stay
/// readable against the ground.
pub(super) fn tint(asset: u64, flags: u32) -> [f32; 3] {
    let hue = ((asset.wrapping_mul(2_654_435_761) >> 8) & 0xffff) as f32 / 65_535.0;
    let mut rgb = hsv_to_rgb(hue, 0.55, 0.92);
    if flags & 1 != 0 {
        // Flagged instances read as hot: keeps golden-image diffs legible.
        rgb = [0.92, 0.36, 0.24];
    }
    rgb
}

pub(super) fn hsv_to_rgb(h: f32, s: f32, v: f32) -> [f32; 3] {
    let i = (h * 6.0).floor() as i32;
    let f = h * 6.0 - i as f32;
    let p = v * (1.0 - s);
    let q = v * (1.0 - s * f);
    let t = v * (1.0 - s * (1.0 - f));
    match i.rem_euclid(6) {
        0 => [v, t, p],
        1 => [q, v, p],
        2 => [p, v, t],
        3 => [p, q, v],
        4 => [t, p, v],
        _ => [v, p, q],
    }
}

pub(super) fn fnv(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for byte in bytes {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(0x100_0000_01b3);
    }
    hash
}
