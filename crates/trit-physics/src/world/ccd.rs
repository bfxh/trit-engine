//! Adaptive continuous-collision sub-step count.

use super::*;
use crate::math::length;

/// How many equal sub-steps [`PhysicsWorld::step`] should run for `dt`.
///
/// One when CCD is off or no dynamic body is fast enough to move more
/// than `ccd_fraction` of its smallest feature in `dt`; otherwise the
/// largest ratio needed by any body, capped at `ccd_max_substeps`. Linear
/// travel is `|v| * dt`; rotation counts as `|omega| * bounding_radius *
/// dt`, so a spinning long box is split too.
pub(super) fn ccd_substeps_for(world: &PhysicsWorld, dt: f64) -> usize {
    let config = &world.config;
    if !config.ccd {
        return 1;
    }
    let max_substeps = config.ccd_max_substeps.max(1);
    let fraction = if config.ccd_fraction.is_finite() {
        config.ccd_fraction.clamp(0.05, 1.0)
    } else {
        0.5
    };
    let mut substeps = 1usize;
    for body in &world.bodies {
        if !body.is_dynamic() {
            continue;
        }
        let linear = length(body.linear_velocity);
        let radius = shape_bounding_radius(&body.shape);
        let angular = length(body.angular_velocity) * radius;
        let travel = (linear + angular) * dt;
        if !travel.is_finite() || travel <= 0.0 {
            continue;
        }
        let feature = (shape_smallest_feature(&body.shape) * fraction).max(1.0e-6);
        let needed = (travel / feature).ceil();
        if needed.is_finite() && needed > substeps as f64 {
            substeps = needed.min(max_substeps as f64) as usize;
        }
    }
    substeps.clamp(1, max_substeps)
}

/// Largest distance from a shape's centre to any of its points: the radius of
/// its bounding sphere. Used to turn angular speed into surface travel.
pub(super) fn shape_bounding_radius(shape: &Shape) -> f64 {
    match *shape {
        Shape::Sphere { radius } => radius,
        Shape::Box { half_extents } => length(half_extents),
        Shape::Capsule {
            radius,
            half_height,
        } => radius + half_height,
    }
}

/// Smallest thickness of a shape: the linear distance a body can travel in
/// one CCD sub-step before it could skip over this feature.
fn shape_smallest_feature(shape: &Shape) -> f64 {
    match *shape {
        Shape::Sphere { radius } => radius,
        Shape::Box { half_extents } => half_extents[0].min(half_extents[1]).min(half_extents[2]),
        Shape::Capsule {
            radius,
            half_height,
        } => {
            if half_height > 0.0 {
                radius.min(half_height)
            } else {
                radius
            }
        }
    }
}
