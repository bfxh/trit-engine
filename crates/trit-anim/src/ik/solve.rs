//! IK solution record, vector helpers and chain solving.
//!
//! Split out of `ik.rs` in round 107; same code, own module.

use super::*;

// ---------------------------------------------------------------------------
// FABRIK inverse-kinematics solver
// ---------------------------------------------------------------------------

/// Result of solving one [`IkChain`] in world millimetres.
#[derive(Clone, Debug, PartialEq)]
pub struct IkSolution {
    /// Solved joint positions in world millimetres, in chain order
    /// (`joints[0]` is the root-most joint, the last entry is the effector).
    pub joint_positions_mm: Vec<[f64; 3]>,
    /// FABRIK iterations performed (`0` when the chain is unreachable and
    /// stretched straight, or when `weight == 0`).
    pub iterations: u16,
    /// Remaining distance between the final effector position and the target.
    pub error_mm: f64,
    /// Whether `error_mm <= tolerance_mm` on the returned (weighted) pose.
    pub reached: bool,
}

pub(super) type V3 = [f64; 3];

pub(super) fn sub3(a: V3, b: V3) -> V3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

pub(super) fn add3(a: V3, b: V3) -> V3 {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

pub(super) fn scale3(a: V3, s: f64) -> V3 {
    [a[0] * s, a[1] * s, a[2] * s]
}

pub(super) fn dot3(a: V3, b: V3) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

pub(super) fn cross3(a: V3, b: V3) -> V3 {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

pub(super) fn len3(a: V3) -> f64 {
    dot3(a, a).sqrt()
}

pub(super) fn normalize3(a: V3, fallback: V3) -> V3 {
    let length = len3(a);
    if length > 1.0e-9 && length.is_finite() {
        scale3(a, 1.0 / length)
    } else {
        fallback
    }
}

pub(super) fn finite3(a: V3) -> bool {
    a[0].is_finite() && a[1].is_finite() && a[2].is_finite()
}

/// Solves `chain` for `target_mm` using FABRIK over `joint_positions_mm`.
///
/// `joint_positions_mm` must contain one world-space position per
/// `chain.joints` entry (root-most first, effector last). Bone lengths are
/// taken from those initial positions and preserved exactly by the solver.
/// `pole_mm` (optional) rotates the intermediate joints around the
/// root→effector axis so the chain bends toward the pole without changing any
/// segment length or endpoint. `chain.weight` blends the solved pose back
/// toward the input positions (`0` returns the input unchanged, `1` uses the
/// solved pose), and `reached` is evaluated on the blended result against
/// `chain.tolerance_mm`.
///
/// Unreachable targets stretch the chain straight toward the target from the
/// fixed first joint. Non-finite inputs are rejected with
/// [`AnimError::InvalidIk`].
pub fn solve_ik_chain(
    chain: &IkChain,
    joint_positions_mm: &[[f64; 3]],
    target_mm: [f64; 3],
    pole_mm: Option<[f64; 3]>,
) -> Result<IkSolution, AnimError> {
    chain.validate()?;
    if joint_positions_mm.len() != chain.joints.len() {
        return Err(AnimError::InvalidIk(format!(
            "chain {:?}: expected {} joint positions, got {}",
            chain.name,
            chain.joints.len(),
            joint_positions_mm.len()
        )));
    }
    if !finite3(target_mm) || joint_positions_mm.iter().any(|point| !finite3(*point)) {
        return Err(AnimError::InvalidIk(format!(
            "chain {:?}: joint positions and target must be finite",
            chain.name
        )));
    }
    if pole_mm.is_some_and(|pole| !finite3(pole)) {
        return Err(AnimError::InvalidIk(format!(
            "chain {:?}: pole target must be finite",
            chain.name
        )));
    }
    let original = joint_positions_mm.to_vec();
    let count = original.len();
    let tolerance = f64::from(chain.tolerance_mm);
    if chain.weight <= 0.0 {
        let error = len3(sub3(original[count - 1], target_mm));
        return Ok(IkSolution {
            joint_positions_mm: original,
            iterations: 0,
            error_mm: error,
            reached: error <= tolerance,
        });
    }

    let mut lengths = Vec::with_capacity(count - 1);
    for pair in original.windows(2) {
        lengths.push(len3(sub3(pair[1], pair[0])));
    }
    let total_length: f64 = lengths.iter().sum();
    let root = original[0];
    let mut points = original.clone();
    let mut iterations = 0u16;

    let root_to_target = sub3(target_mm, root);
    if total_length <= len3(root_to_target) || count == 1 {
        let direction = normalize3(root_to_target, [0.0, 1.0, 0.0]);
        for index in 1..count {
            points[index] = add3(points[index - 1], scale3(direction, lengths[index - 1]));
        }
        iterations = 0;
    } else {
        for _ in 0..chain.iterations {
            // Backward pass: pin the effector to the target.
            points[count - 1] = target_mm;
            for index in (0..count - 1).rev() {
                let direction = normalize3(sub3(points[index], points[index + 1]), [0.0, 1.0, 0.0]);
                points[index] = add3(points[index + 1], scale3(direction, lengths[index]));
            }
            // Forward pass: pin the root-most joint back to its origin.
            points[0] = root;
            for index in 1..count {
                let direction = normalize3(sub3(points[index], points[index - 1]), [0.0, 1.0, 0.0]);
                points[index] = add3(points[index - 1], scale3(direction, lengths[index - 1]));
            }
            iterations = iterations.saturating_add(1);
            let error = len3(sub3(points[count - 1], target_mm));
            if error <= tolerance {
                break;
            }
        }
    }

    // Pole adjustment: rotate interior joints around the root→effector axis.
    if count >= 3 {
        if let Some(pole) = pole_mm {
            let root_point = points[0];
            let axis = sub3(points[count - 1], root_point);
            let axis_len = len3(axis);
            if axis_len > 1.0e-6 {
                let axis_n = scale3(axis, 1.0 / axis_len);
                let pole_vec = sub3(pole, root_point);
                let pole_perp = sub3(pole_vec, scale3(axis_n, dot3(pole_vec, axis_n)));
                let pole_len = len3(pole_perp);
                if pole_len > 1.0e-6 {
                    let pole_dir = scale3(pole_perp, 1.0 / pole_len);
                    let mut bend = [0.0; 3];
                    for point in &points[1..count - 1] {
                        let rel = sub3(*point, root_point);
                        bend = add3(bend, sub3(rel, scale3(axis_n, dot3(rel, axis_n))));
                    }
                    let bend_len = len3(bend);
                    if bend_len > 1.0e-6 {
                        let bend_dir = scale3(bend, 1.0 / bend_len);
                        let cos_angle = dot3(bend_dir, pole_dir).clamp(-1.0, 1.0);
                        let sin_angle = dot3(cross3(bend_dir, pole_dir), axis_n);
                        let angle = sin_angle.atan2(cos_angle);
                        if angle.abs() > 1.0e-9 {
                            let (sin_a, cos_a) = angle.sin_cos();
                            for point in &mut points[1..count - 1] {
                                let v = sub3(*point, root_point);
                                let rotated = add3(
                                    add3(scale3(v, cos_a), scale3(cross3(axis_n, v), sin_a)),
                                    scale3(axis_n, dot3(axis_n, v) * (1.0 - cos_a)),
                                );
                                *point = add3(root_point, rotated);
                            }
                        }
                    }
                }
            }
        }
    }

    let weight = f64::from(chain.weight).clamp(0.0, 1.0);
    if weight < 1.0 {
        for (point, start) in points.iter_mut().zip(original.iter()) {
            *point = add3(*start, scale3(sub3(*point, *start), weight));
        }
    }
    let error = len3(sub3(points[count - 1], target_mm));
    Ok(IkSolution {
        joint_positions_mm: points,
        iterations,
        error_mm: error,
        reached: error <= tolerance,
    })
}

/// Convenience wrapper that reads the chain joints' world positions from
/// `scene` and solves `chain` toward `target_mm` (world millimetres).
///
/// The chain's pole entity, when present, supplies the pole target from its
/// world position.
pub fn solve_ik_chain_scene(
    scene: &Scene,
    chain: &IkChain,
    target_mm: [i64; 3],
) -> Result<IkSolution, AnimError> {
    chain.validate()?;
    let mut positions = Vec::with_capacity(chain.joints.len());
    for &joint in &chain.joints {
        let transform = scene.world_transform(joint).map_err(|error| {
            AnimError::InvalidIk(format!(
                "chain {:?}: joint {joint} has no world transform: {error}",
                chain.name
            ))
        })?;
        positions.push([
            transform.translation[0] as f64,
            transform.translation[1] as f64,
            transform.translation[2] as f64,
        ]);
    }
    let pole_mm = match chain.pole {
        Some(pole) => {
            let transform = scene.world_transform(pole).map_err(|error| {
                AnimError::InvalidIk(format!(
                    "chain {:?}: pole {pole} has no world transform: {error}",
                    chain.name
                ))
            })?;
            Some([
                transform.translation[0] as f64,
                transform.translation[1] as f64,
                transform.translation[2] as f64,
            ])
        }
        None => None,
    };
    solve_ik_chain(
        chain,
        &positions,
        [
            target_mm[0] as f64,
            target_mm[1] as f64,
            target_mm[2] as f64,
        ],
        pole_mm,
    )
}
