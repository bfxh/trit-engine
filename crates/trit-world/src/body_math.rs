//! Quaternion helpers, orientation integration and `ZoneSolve`.

use super::*;

/// Whether a Q30 quaternion is close enough to unit length for the contract.
pub(super) fn quat_is_unit(q: [i32; 4]) -> bool {
    let norm_sq: i128 = q
        .iter()
        .map(|value| (*value as i128) * (*value as i128))
        .sum();
    let norm = norm_sq.isqrt();
    (norm - QUAT_ONE as i128).abs() <= QUAT_ONE as i128 / 1_000
}

/// Normalise a Q30 quaternion, rounding to the nearest Q30 component.
///
/// The sign is canonicalised to `w >= 0`; `q` and `-q` are the same rotation,
/// and a stable sign keeps the scene text deterministic.
pub(super) fn normalize_quat(mut q: [i128; 4]) -> [i32; 4] {
    let norm_sq: i128 = q.iter().map(|value| value * value).sum();
    if norm_sq == 0 {
        return IDENTITY_ORIENTATION_Q30;
    }
    let norm = norm_sq.isqrt();
    if norm == 0 {
        return IDENTITY_ORIENTATION_Q30;
    }
    if q[3] < 0 {
        for value in &mut q {
            *value = -*value;
        }
    }
    let scale = QUAT_ONE as i128;
    [
        ((q[0] * scale + norm / 2) / norm) as i32,
        ((q[1] * scale + norm / 2) / norm) as i32,
        ((q[2] * scale + norm / 2) / norm) as i32,
        ((q[3] * scale + norm / 2) / norm) as i32,
    ]
}

/// Multiply two Q30 quaternions and normalise the result.
pub(super) fn quat_mul(a: [i32; 4], b: [i32; 4]) -> [i32; 4] {
    let (ax, ay, az, aw) = (a[0] as i128, a[1] as i128, a[2] as i128, a[3] as i128);
    let (bx, by, bz, bw) = (b[0] as i128, b[1] as i128, b[2] as i128, b[3] as i128);
    let scale = QUAT_ONE as i128;
    normalize_quat([
        (aw * bx + ax * bw + ay * bz - az * by) / scale,
        (aw * by - ax * bz + ay * bw + az * bx) / scale,
        (aw * bz + ax * by - ay * bx + az * bw) / scale,
        (aw * bw - ax * bx - ay * by - az * bz) / scale,
    ])
}

/// Rotate a vector by a Q30 unit quaternion `[x, y, z, w]` (`q · v · q⁻¹`).
///
/// Pure integer: the quaternion components are Q30, `v` is in any integer
/// unit (mm, mass·mm²/s, …), and every division truncates toward zero.
pub(super) fn quat_rotate(q: [i32; 4], v: [i128; 3]) -> [i128; 3] {
    let scale = QUAT_ONE as i128;
    let (x, y, z, w) = (q[0] as i128, q[1] as i128, q[2] as i128, q[3] as i128);
    // t = 2 · (q_vec × v)
    let tx = 2 * (y * v[2] - z * v[1]) / scale;
    let ty = 2 * (z * v[0] - x * v[2]) / scale;
    let tz = 2 * (x * v[1] - y * v[0]) / scale;
    // v' = v + w · t + q_vec × t
    [
        v[0] + (w * tx + (y * tz - z * ty)) / scale,
        v[1] + (w * ty + (z * tx - x * tz)) / scale,
        v[2] + (w * tz + (x * ty - y * tx)) / scale,
    ]
}

/// Rotate a world-space vector into the body's local frame (`q⁻¹ · v · q`).
pub(super) fn quat_rotate_inverse(q: [i32; 4], v: [i128; 3]) -> [i128; 3] {
    quat_rotate([-q[0], -q[1], -q[2], q[3]], v)
}

/// Integrate a world-axis angular velocity into a Q30 orientation.
///
/// The tick is split so each sub-step is at most 50 mrad. At that size the
/// small-angle delta `[θx/2, θy/2, θz/2, 1]` is accurate enough for a visual
/// orientation while staying pure integer arithmetic (no `sin`/`cos` platform
/// drift). This is a kinematic integrator, not a rigid-body inertia solve.
pub(super) fn integrate_orientation(
    mut orientation: [i32; 4],
    spin: [i64; 3],
    dt_ns: u64,
) -> [i32; 4] {
    if dt_ns == 0 || spin == [0; 3] {
        return orientation;
    }
    let speed_sq: i128 = spin
        .iter()
        .map(|value| (*value as i128) * (*value as i128))
        .sum();
    let speed = speed_sq.isqrt();
    if speed == 0 {
        return orientation;
    }
    let max_step_ns = (50_i128 * 1_000_000_000 / speed).max(1) as u64;
    let mut remaining = dt_ns;
    while remaining > 0 {
        let step = remaining.min(max_step_ns);
        // Keep sub-milliradian rotation: `spin · dt` is in `mrad · ns`, and
        // `Q30 / 2000` converts half the radian angle to quaternion units
        // (`1 mrad` = `1e-3 rad`; half = `/ 2000`). Truncating the angle to
        // whole milliradians first would drop small spins entirely.
        let rad_q30 = |component: i64| {
            component as i128 * step as i128 * QUAT_ONE as i128 / 2_000_000_000_000
        };
        let delta = normalize_quat([
            rad_q30(spin[0]),
            rad_q30(spin[1]),
            rad_q30(spin[2]),
            QUAT_ONE as i128,
        ]);
        orientation = quat_mul(delta, orientation);
        remaining -= step;
    }
    orientation
}

/// Rotates a Q30 orientation by a world-axis angular displacement in
/// microradians, splitting into chunks of at most `50 mrad` so each small-angle
/// delta quaternion stays accurate. Pure integer, canonicalised like
/// [`normalize_quat`].
pub(super) fn rotate_orientation_urad(
    mut orientation: [i32; 4],
    mut delta_urad: [i128; 3],
) -> [i32; 4] {
    const MAX_STEP_URAD: i128 = 50_000;
    const HALF_URAD: i128 = 2_000_000;
    while delta_urad != [0; 3] {
        let max_abs = delta_urad
            .iter()
            .map(|value| value.abs())
            .max()
            .unwrap_or(0);
        if max_abs == 0 {
            break;
        }
        let chunk = if max_abs > MAX_STEP_URAD {
            [
                delta_urad[0] * MAX_STEP_URAD / max_abs,
                delta_urad[1] * MAX_STEP_URAD / max_abs,
                delta_urad[2] * MAX_STEP_URAD / max_abs,
            ]
        } else {
            delta_urad
        };
        let delta = normalize_quat([
            chunk[0] * QUAT_ONE as i128 / HALF_URAD,
            chunk[1] * QUAT_ONE as i128 / HALF_URAD,
            chunk[2] * QUAT_ONE as i128 / HALF_URAD,
            QUAT_ONE as i128,
        ]);
        orientation = quat_mul(delta, orientation);
        if chunk == delta_urad {
            break;
        }
        delta_urad = [
            delta_urad[0] - chunk[0],
            delta_urad[1] - chunk[1],
            delta_urad[2] - chunk[2],
        ];
    }
    orientation
}

/// The solver's counters for one zone's last step.
///
/// [`WorldStats::solver`] sums every zone, so it can say *that* something was
/// pushed but not *where*. This is the per-zone slice; a check gate uses it to
/// judge each zone against its own solver, instead of blaming the world.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ZoneSolve {
    /// Movers this zone separated from another mover in the last step.
    pub pushed: u64,
    /// Depenetration this zone applied in the last step, millimetres.
    pub pushed_mm: i64,
}

impl ZoneSolve {
    pub(super) fn of(stats: SpaceStats) -> Self {
        Self {
            pushed: stats.pushed,
            pushed_mm: stats.pushed_mm,
        }
    }
}
