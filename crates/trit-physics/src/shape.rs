//! Collision shapes supported by the solver.

use crate::math::{Quat, Vec3};

/// Geometry of a rigid body's collider.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Shape {
    /// Sphere with the given radius (metres).
    Sphere {
        /// Radius in metres (> 0).
        radius: f64,
    },
    /// Oriented box with half extents along the body's local X/Y/Z axes.
    Box {
        /// Half extents in metres (each > 0).
        half_extents: Vec3,
    },
    /// Capsule: a line segment along the body's local Y axis of total length
    /// `2 * half_height`, inflated by `radius`.
    Capsule {
        /// Radius in metres (> 0).
        radius: f64,
        /// Half length of the inner segment in metres (>= 0).
        half_height: f64,
    },
}

impl Shape {
    /// Sphere helper.
    pub fn sphere(radius: f64) -> Self {
        Self::Sphere { radius }
    }

    /// Box helper taking half extents `[hx, hy, hz]`.
    pub fn cuboid(half_extents: Vec3) -> Self {
        Self::Box { half_extents }
    }

    /// Box helper for a cube with the same half extent on every axis.
    pub fn cube(half_extent: f64) -> Self {
        Self::Box {
            half_extents: [half_extent; 3],
        }
    }

    /// Capsule helper (`half_height` is the half length of the inner segment,
    /// excluding the round caps).
    pub fn capsule(radius: f64, half_height: f64) -> Self {
        Self::Capsule {
            radius,
            half_height,
        }
    }

    /// Whether every dimension is finite and positive (capsule half height may
    /// be zero for a sphere-equivalent capsule).
    pub fn is_valid(&self) -> bool {
        match *self {
            Self::Sphere { radius } => radius.is_finite() && radius > 0.0,
            Self::Box { half_extents } => half_extents.iter().all(|h| h.is_finite() && *h > 0.0),
            Self::Capsule {
                radius,
                half_height,
            } => {
                radius.is_finite() && radius > 0.0 && half_height.is_finite() && half_height >= 0.0
            }
        }
    }

    /// World-space axis-aligned bounding box `(min, max)`.
    pub(crate) fn aabb(&self, position: Vec3, rotation: Quat) -> (Vec3, Vec3) {
        match *self {
            Self::Sphere { radius } => (
                [
                    position[0] - radius,
                    position[1] - radius,
                    position[2] - radius,
                ],
                [
                    position[0] + radius,
                    position[1] + radius,
                    position[2] + radius,
                ],
            ),
            Self::Box { half_extents } => {
                let ax = rotation.rotate([half_extents[0], 0.0, 0.0]);
                let ay = rotation.rotate([0.0, half_extents[1], 0.0]);
                let az = rotation.rotate([0.0, 0.0, half_extents[2]]);
                let ext = [
                    ax[0].abs() + ay[0].abs() + az[0].abs(),
                    ax[1].abs() + ay[1].abs() + az[1].abs(),
                    ax[2].abs() + ay[2].abs() + az[2].abs(),
                ];
                (
                    [
                        position[0] - ext[0],
                        position[1] - ext[1],
                        position[2] - ext[2],
                    ],
                    [
                        position[0] + ext[0],
                        position[1] + ext[1],
                        position[2] + ext[2],
                    ],
                )
            }
            Self::Capsule {
                radius,
                half_height,
            } => {
                let axis = rotation.rotate([0.0, half_height, 0.0]);
                let ext = [
                    axis[0].abs() + radius,
                    axis[1].abs() + radius,
                    axis[2].abs() + radius,
                ];
                (
                    [
                        position[0] - ext[0],
                        position[1] - ext[1],
                        position[2] - ext[2],
                    ],
                    [
                        position[0] + ext[0],
                        position[1] + ext[1],
                        position[2] + ext[2],
                    ],
                )
            }
        }
    }

    /// Principal inertia diagonal `[Ix, Iy, Iz]` in the body frame for `mass`.
    ///
    /// Capsules use a cylinder + two hemisphere approximation (mass split by
    /// volume) so the solver needs no integration tables.
    pub(crate) fn inertia_diagonal(&self, mass: f64) -> Vec3 {
        match *self {
            Self::Sphere { radius } => {
                let i = 0.4 * mass * radius * radius;
                [i, i, i]
            }
            Self::Box { half_extents } => {
                let [hx, hy, hz] = half_extents;
                [
                    mass * (hy * hy + hz * hz) / 3.0,
                    mass * (hx * hx + hz * hz) / 3.0,
                    mass * (hx * hx + hy * hy) / 3.0,
                ]
            }
            Self::Capsule {
                radius,
                half_height,
            } => {
                let half_len = half_height.max(1.0e-4);
                let volume_cyl = std::f64::consts::PI * radius * radius * 2.0 * half_len;
                let volume_caps = 4.0 / 3.0 * std::f64::consts::PI * radius.powi(3);
                let total = volume_cyl + volume_caps;
                let mass_cyl = mass * volume_cyl / total;
                let mass_caps = mass * volume_caps / total;
                let i_axis = 0.5 * mass_cyl * radius * radius + 0.4 * mass_caps * radius * radius;
                let i_side = mass_cyl * (3.0 * radius * radius + 4.0 * half_len * half_len) / 12.0
                    + mass_caps * (0.4 * radius * radius + half_len * half_len);
                [i_side, i_axis, i_side]
            }
        }
    }
}
