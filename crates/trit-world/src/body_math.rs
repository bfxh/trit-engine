//! Quaternion helpers, orientation integration and `ZoneSolve`.
//!
//! Split out of `lib.rs` in round 107; same code, own module.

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
        let ax = spin[0] as i128 * step as i128 / 1_000_000_000;
        let ay = spin[1] as i128 * step as i128 / 1_000_000_000;
        let az = spin[2] as i128 * step as i128 / 1_000_000_000;
        let delta = normalize_quat([
            ax * QUAT_ONE as i128 / 2_000,
            ay * QUAT_ONE as i128 / 2_000,
            az * QUAT_ONE as i128 / 2_000,
            QUAT_ONE as i128,
        ]);
        orientation = quat_mul(delta, orientation);
        remaining -= step;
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
