//! Integer rigid-body angular dynamics for spheres, boxes and vertical capsules.
//!
//! Every body carries a diagonal body-space inertia tensor derived from its
//! mass and shape (`mass · mm²`), and a Q30 orientation that turns it into a
//! world-space inverse inertia. A world-space torque impulse becomes a spin
//! delta in milliradians per second, and the static-surface grip path resolves
//! a single contact-point tangential impulse with the same tensor, so sliding
//! boxes and capsules pick up roll spin and spinning ones slow down.
//!
//! The `trit-sim` collider stays an axis-aligned swept slider; oriented
//! box-box and box-static overlap left after the sweep is resolved by the
//! integer SAT narrow phase in `obb.rs` and `world_solver/solver_obb.rs`.
//! Support distances and contact offsets below use the body's orientation, so
//! the grip path also sees the rotated corner.

use super::*;

/// A millionth, used to keep contact normals integer while unit length.
const MILLION: i128 = 1_000_000;
/// Fixed-point scale for the inverse effective mass of one contact direction.
const KQ: i128 = 1 << 20;

/// Body-space diagonal inertia `[Ix, Iy, Iz]` in `mass · mm²`.
///
/// - **Box** with half extents `h`: `Ix = m (hy² + hz²) / 3` and cyclic.
/// - **Sphere** (`half_height_mm == 0`): `I = 2/5 m r²` on every axis.
/// - **Capsule**: solid cylinder (half-height `h`) plus sphere (`r`) composite
///   with `d = 3h + 2r`:
///   `Iy = m r² (15h + 8r) / (10 d)` about the long axis and
///   `Ix = Iz = m (15 h r² + 20 h³ + 16 r³) / (20 d)` across it.
///
/// A body with `mass == 0` is immovable and reports `[0; 3]` (infinite inertia).
pub(super) fn inertia_diagonal(body: &Body) -> [i128; 3] {
    let mass = body.mass as i128;
    if mass == 0 {
        return [0; 3];
    }
    match body.shape {
        Shape::Box => {
            let sq = |value: i64| {
                let extent = value.max(0) as i128;
                extent * extent
            };
            let [hx, hy, hz] = body.half_mm.map(sq);
            [
                mass * (hy + hz) / 3,
                mass * (hx + hz) / 3,
                mass * (hx + hy) / 3,
            ]
        }
        Shape::Capsule(capsule) => {
            let radius = capsule.radius_mm.max(0) as i128;
            let half_height = capsule.half_height_mm.max(0) as i128;
            if half_height == 0 {
                let inertia = 2 * mass * radius * radius / 5;
                return [inertia, inertia, inertia];
            }
            let denominator = 3 * half_height + 2 * radius;
            if denominator == 0 {
                return [0; 3];
            }
            let axis =
                mass * radius * radius * (15 * half_height + 8 * radius) / (10 * denominator);
            let across = mass
                * (15 * half_height * radius * radius
                    + 20 * half_height * half_height * half_height
                    + 16 * radius * radius * radius)
                / (20 * denominator);
            [across, axis, across]
        }
    }
}

/// Clamps a spin vector to [`MAX_BODY_SPIN_MRAD_S`] per component.
pub(super) fn clamp_spin(spin: [i128; 3]) -> [i64; 3] {
    let limit = MAX_BODY_SPIN_MRAD_S as i128;
    [
        spin[0].clamp(-limit, limit) as i64,
        spin[1].clamp(-limit, limit) as i64,
        spin[2].clamp(-limit, limit) as i64,
    ]
}

/// Turns a world-space torque impulse (`mass · mm² / s`) into a spin delta in
/// milliradians per second through the body's orientation and inertia tensor.
///
/// `Δω = 1000 · R I_local⁻¹ Rᵀ τ`. Axes with zero inertia (massless) absorb
/// nothing and contribute zero.
pub(super) fn angular_delta_mrad(body: &Body, torque_impulse: [i128; 3]) -> [i128; 3] {
    angular_delta_mrad_scaled(body, torque_impulse, 1)
}

/// Fixed-point variant of [`angular_delta_mrad`]: `torque_scaled` carries
/// `scale` extra units per `kg·mm²/s`, letting a scaled linear impulse retain
/// sub-unit torque precision instead of vanishing to zero on truncation.
pub(super) fn angular_delta_mrad_scaled(
    body: &Body,
    torque_scaled: [i128; 3],
    scale: i128,
) -> [i128; 3] {
    let inertia = inertia_diagonal(body);
    if inertia == [0; 3] || torque_scaled == [0; 3] || scale <= 0 {
        return [0; 3];
    }
    let local = quat_rotate_inverse(body.orientation_q30, torque_scaled);
    let local_delta = [0, 1, 2].map(|index| {
        if inertia[index] > 0 {
            local[index] * 1_000 / (scale * inertia[index])
        } else {
            0
        }
    });
    quat_rotate(body.orientation_q30, local_delta)
}

/// Fixed-point variant of the pin-axis orientation step: `torque_scaled`
/// carries `scale` extra units per `kg·mm²`.
pub(super) fn angular_torque_delta_urad_scaled(
    body: &Body,
    torque_scaled: [i128; 3],
    scale: i128,
) -> [i128; 3] {
    let inertia = inertia_diagonal(body);
    if inertia == [0; 3] || torque_scaled == [0; 3] || scale <= 0 {
        return [0; 3];
    }
    let local = quat_rotate_inverse(body.orientation_q30, torque_scaled);
    let local_delta = [0, 1, 2].map(|index| {
        if inertia[index] > 0 {
            local[index] * 1_000_000 / (scale * inertia[index])
        } else {
            0
        }
    });
    quat_rotate(body.orientation_q30, local_delta)
}

/// Scaled inverse inertia along a world-space unit axis (`Q30`), in
/// `mrad/s` per torque impulse (`kg·mm²/s`): the integer `k` used by hinge
/// motors and limits, so `impulse = delta_w · Q30 / k`.
///
/// The axis is a Q30 unit vector; a body with zero inertia contributes zero.
pub(super) fn angular_axis_inv_scaled(body: &Body, axis_q30: [i128; 3]) -> i128 {
    let inertia = inertia_diagonal(body);
    if inertia == [0; 3] {
        return 0;
    }
    let local = quat_rotate_inverse(body.orientation_q30, axis_q30);
    let scale = QUAT_ONE as i128;
    let mut sum = 0i128;
    for index in 0..3 {
        if inertia[index] > 0 {
            sum += local[index] * local[index] / inertia[index];
        }
    }
    // `1000` turns `kg·mm²` inertia into `mrad/s`; divide by `Q30` to keep the
    // result scaled by `Q30`.
    1_000 * sum / scale
}

/// Scaled inverse rotational inertia about a world-space axis through a point
/// offset `arm` (mm) from the body's centre, scaled by Q30:
/// `10³ · Q30 / (uᵀ I u + m · (|r|² − (r·u)²))`. A motor or limit torque acts
/// about the hinge axis through the pin, so its impulse-to-spin rate uses this
/// pin inertia instead of the centre-of-mass one.
pub(super) fn angular_axis_inv_scaled_at_point(
    body: &Body,
    arm: [i128; 3],
    axis_q30: [i128; 3],
) -> i128 {
    let mass = i128::from(body.mass);
    if mass == 0 {
        return 0;
    }
    let inertia = inertia_diagonal(body);
    let local = quat_rotate_inverse(body.orientation_q30, axis_q30);
    let scale = QUAT_ONE as i128;
    let mut i_axis_num = 0i128;
    for index in 0..3 {
        i_axis_num += local[index] * local[index] * inertia[index];
    }
    let dot_arm = arm[0] * axis_q30[0] + arm[1] * axis_q30[1] + arm[2] * axis_q30[2];
    let projection = dot_arm / scale;
    let arm_sq = arm[0] * arm[0] + arm[1] * arm[1] + arm[2] * arm[2];
    let perp_sq = (arm_sq - projection * projection).max(0);
    let pin_num = i_axis_num + scale * scale * mass * perp_sq;
    if pin_num <= 0 {
        return 0;
    }
    scale * scale * scale * 1_000 / pin_num
}

/// Change in angular velocity (`mrad/s`, world axes) produced by a torque
/// impulse `impulse` along the Q30 unit `axis_q30` (`kg·mm²/s`).
pub(super) fn angular_axis_delta_mrad(
    body: &Body,
    axis_q30: [i128; 3],
    impulse: i128,
) -> [i128; 3] {
    let inertia = inertia_diagonal(body);
    if inertia == [0; 3] || impulse == 0 {
        return [0; 3];
    }
    let local = quat_rotate_inverse(body.orientation_q30, axis_q30);
    let scale = QUAT_ONE as i128;
    let local_delta = [0, 1, 2].map(|index| {
        if inertia[index] > 0 {
            local[index] * impulse * 1_000 / (scale * inertia[index])
        } else {
            0
        }
    });
    quat_rotate(body.orientation_q30, local_delta)
}

/// Support distance from the centre along `normal_millionths`, scaled by 1e6.
///
/// A box uses its oriented half extents:
/// `hx|n'x| + hy|n'y| + hz|n'z|` where `n'` is the normal in body space; a
/// vertical capsule returns `r·1e6 + half_height·|ny|`; a sphere returns
/// `r·1e6`.
pub(super) fn support_millionths(body: &Body, normal_millionths: [i128; 3]) -> i128 {
    match body.shape {
        Shape::Box => {
            let local = quat_rotate_inverse(body.orientation_q30, normal_millionths);
            body.half_mm[0].max(0) as i128 * local[0].abs()
                + body.half_mm[1].max(0) as i128 * local[1].abs()
                + body.half_mm[2].max(0) as i128 * local[2].abs()
        }
        Shape::Capsule(capsule) => {
            capsule.radius_mm.max(0) as i128 * MILLION
                + capsule.half_height_mm.max(0) as i128 * normal_millionths[1].abs()
        }
    }
}

/// Contact-point offset from the centre for a unit normal `normal_millionths`
/// that points from the surface into the body: the point of the shape that
/// touches the surface.
///
/// A box uses the corner of its half extents facing the surface (its bottom
/// face centre on a flat floor), a capsule the support point along `-n`, and a
/// sphere `-R n`. The returned offset is in millimetres.
pub(super) fn support_offset(body: &Body, normal_millionths: [i128; 3]) -> [i128; 3] {
    let sign = |value: i128| match value.cmp(&0) {
        std::cmp::Ordering::Greater => 1,
        std::cmp::Ordering::Less => -1,
        std::cmp::Ordering::Equal => 0,
    };
    match body.shape {
        Shape::Box => {
            let local = quat_rotate_inverse(body.orientation_q30, normal_millionths);
            let local_offset = [
                -(body.half_mm[0].max(0) as i128) * sign(local[0]),
                -(body.half_mm[1].max(0) as i128) * sign(local[1]),
                -(body.half_mm[2].max(0) as i128) * sign(local[2]),
            ];
            quat_rotate(body.orientation_q30, local_offset)
        }
        Shape::Capsule(capsule) => {
            let radius = capsule.radius_mm.max(0) as i128;
            let half_height = capsule.half_height_mm.max(0) as i128;
            [
                -radius * normal_millionths[0] / MILLION,
                -radius * normal_millionths[1] / MILLION - half_height * sign(normal_millionths[1]),
                -radius * normal_millionths[2] / MILLION,
            ]
        }
    }
}

/// Orthonormal tangent pair for a unit normal in millionths.
fn tangent_pair(normal: [i128; 3]) -> [[i128; 3]; 2] {
    let axis = if normal[0].abs() <= normal[1].abs() && normal[0].abs() <= normal[2].abs() {
        [1_000_000, 0, 0]
    } else if normal[1].abs() <= normal[2].abs() {
        [0, 1_000_000, 0]
    } else {
        [0, 0, 1_000_000]
    };
    let first = normalize_millionths(cross3(normal, axis));
    let second = normalize_millionths(cross3(normal, first));
    [first, second]
}

/// Normalises a vector to millionths; a zero vector stays zero.
fn normalize_millionths(v: [i128; 3]) -> [i128; 3] {
    let norm_sq = v[0] * v[0] + v[1] * v[1] + v[2] * v[2];
    if norm_sq == 0 {
        return [0; 3];
    }
    let norm = norm_sq.isqrt();
    if norm == 0 {
        return [0; 3];
    }
    [
        v[0] * MILLION / norm,
        v[1] * MILLION / norm,
        v[2] * MILLION / norm,
    ]
}

/// Integer cross product.
fn cross3(a: [i128; 3], b: [i128; 3]) -> [i128; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

/// Integer dot product.
fn dot3(a: [i128; 3], b: [i128; 3]) -> i128 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

/// Tangential grip impulse for a box or capsule resting on a surface.
///
/// One contact point at [`support_offset`]; `normal` (unit, millionths) points
/// from the surface into the body. For each tangent direction `t`, the slip
/// velocity at the contact `v + ω × r` is cancelled by `grip / 1000` using the
/// effective inverse mass `1/m + (r × t)·I⁻¹(r × t)`, so the same impulse
/// updates linear and angular velocity. A sphere keeps its closed-form
/// `2m/7` path in `solver_static` and returns `None` here.
pub(super) fn solid_contact_impulse(
    body: &Body,
    normal: [i128; 3],
    surface_velocity: [i64; 3],
    grip_permille: u16,
) -> Option<([i64; 3], [i64; 3])> {
    let mass = body.mass as i128;
    if mass == 0 || body.is_sphere() {
        return None;
    }
    let inertia = inertia_diagonal(body);
    if inertia == [0; 3] {
        return None;
    }
    let grip = grip_permille.min(1_000) as i128;
    if grip == 0 {
        return None;
    }
    let offset = support_offset(body, normal);
    let mut velocity = body.velocity_mm_s.map(i128::from);
    let mut omega = body.angular_velocity_mrad_s.map(i128::from);
    for tangent in tangent_pair(normal) {
        if tangent == [0; 3] {
            continue;
        }
        let spin_at_contact = cross3(omega, offset);
        let contact = [
            velocity[0] + spin_at_contact[0] / 1_000,
            velocity[1] + spin_at_contact[1] / 1_000,
            velocity[2] + spin_at_contact[2] / 1_000,
        ];
        let relative = [
            contact[0] - surface_velocity[0] as i128,
            contact[1] - surface_velocity[1] as i128,
            contact[2] - surface_velocity[2] as i128,
        ];
        let normal_speed = dot3(relative, normal) / MILLION;
        let tangential = [
            relative[0] - normal[0] * normal_speed / MILLION,
            relative[1] - normal[1] * normal_speed / MILLION,
            relative[2] - normal[2] * normal_speed / MILLION,
        ];
        let slip = dot3(tangential, tangent) / MILLION;
        if slip == 0 {
            continue;
        }
        // Effective inverse mass in Q20: 1/m + Σ c_local_i² / I_i.
        let lever = cross3(offset, tangent);
        let lever_unit = [lever[0] / MILLION, lever[1] / MILLION, lever[2] / MILLION];
        let local_lever = quat_rotate_inverse(body.orientation_q30, lever_unit);
        let mut inverse_effective = KQ / mass;
        for axis in 0..3 {
            if inertia[axis] > 0 {
                inverse_effective += local_lever[axis] * local_lever[axis] * KQ / inertia[axis];
            }
        }
        if inverse_effective <= 0 {
            continue;
        }
        let impulse_magnitude = -slip * grip * KQ / (1_000 * inverse_effective);
        if impulse_magnitude == 0 {
            continue;
        }
        let impulse = [
            tangent[0] * impulse_magnitude / MILLION,
            tangent[1] * impulse_magnitude / MILLION,
            tangent[2] * impulse_magnitude / MILLION,
        ];
        velocity[0] += impulse[0] / mass;
        velocity[1] += impulse[1] / mass;
        velocity[2] += impulse[2] / mass;
        let torque = cross3(offset, impulse);
        let delta = angular_delta_mrad(body, torque);
        omega[0] += delta[0];
        omega[1] += delta[1];
        omega[2] += delta[2];
    }
    if omega == body.angular_velocity_mrad_s.map(i128::from)
        && velocity == body.velocity_mm_s.map(i128::from)
    {
        return None;
    }
    Some((
        [velocity[0] as i64, velocity[1] as i64, velocity[2] as i64],
        clamp_spin(omega),
    ))
}
