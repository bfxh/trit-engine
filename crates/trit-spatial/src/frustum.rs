//! `Frustum` and basis helpers.
//!
//! Split out of `lib.rs` in round 107; same code, own module.

use super::*;

/// A conservative view test: says "no" only when the box is certainly invisible.
#[derive(Clone, Copy, Debug)]
pub struct Frustum {
    pub(super) eye_m: [f32; 3],
    pub(super) right: [f32; 3],
    pub(super) up: [f32; 3],
    pub(super) fwd: [f32; 3],
    pub(super) tan_x: f32,
    pub(super) tan_y: f32,
    pub(super) near_m: f32,
    pub(super) far_m: f32,
}

impl Frustum {
    /// Build from the same parameters the rasterizer uses.
    ///
    /// `yaw_deg = 0` looks along +z, `+90` along +x; `fov_y_deg` is the vertical
    /// field of view; `aspect` is width/height.
    pub fn new(
        eye_m: [f32; 3],
        yaw_deg: f32,
        pitch_deg: f32,
        fov_y_deg: f32,
        aspect: f32,
        near_m: f32,
        far_m: f32,
    ) -> Self {
        let (right, up, fwd) = basis(yaw_deg, pitch_deg);
        let tan_y = (fov_y_deg * std::f32::consts::PI / 360.0).tan();
        Self {
            eye_m,
            right,
            up,
            fwd,
            tan_x: tan_y * aspect,
            tan_y,
            near_m,
            far_m,
        }
    }

    /// Same, for geometry that is already relative to the eye.
    pub fn at_origin(
        yaw_deg: f32,
        pitch_deg: f32,
        fov_y_deg: f32,
        aspect: f32,
        near_m: f32,
        far_m: f32,
    ) -> Self {
        Self::new(
            [0.0; 3], yaw_deg, pitch_deg, fov_y_deg, aspect, near_m, far_m,
        )
    }

    /// Eye position.
    pub fn eye_m(&self) -> [f32; 3] {
        self.eye_m
    }

    /// Conservative visibility: `false` means "definitely not on screen".
    ///
    /// The box is rejected only if all eight corners are beyond the same boundary.
    /// A box hanging off a corner of the screen, outside both the left and near
    /// planes, is reported visible — one wasted draw, never a missing one.
    pub fn visible(&self, aabb: &AabbM) -> bool {
        let corners = aabb.corners();
        let mut outside_left = 0;
        let mut outside_right = 0;
        let mut outside_bottom = 0;
        let mut outside_top = 0;
        let mut outside_near = 0;
        let mut outside_far = 0;
        for corner in corners {
            let p = [
                corner[0] - self.eye_m[0],
                corner[1] - self.eye_m[1],
                corner[2] - self.eye_m[2],
            ];
            let x = dot(p, self.right);
            let y = dot(p, self.up);
            let z = dot(p, self.fwd);
            if z <= self.near_m {
                outside_near += 1;
                continue;
            }
            if z >= self.far_m {
                outside_far += 1;
                continue;
            }
            if x > z * self.tan_x {
                outside_right += 1;
            } else if x < -z * self.tan_x {
                outside_left += 1;
            }
            if y > z * self.tan_y {
                outside_top += 1;
            } else if y < -z * self.tan_y {
                outside_bottom += 1;
            }
        }
        let outside = [
            outside_left,
            outside_right,
            outside_bottom,
            outside_top,
            outside_near,
            outside_far,
        ];
        !outside.contains(&8)
    }
}

/// Camera basis: yaw 0 looks along +z, +90 along +x. Same convention as the
/// rasterizer, and the same reason: yaw is measured from +z toward +x.
pub(super) fn basis(yaw_deg: f32, pitch_deg: f32) -> ([f32; 3], [f32; 3], [f32; 3]) {
    let yaw = yaw_deg * std::f32::consts::PI / 180.0;
    let pitch = pitch_deg * std::f32::consts::PI / 180.0;
    let (sy, cy) = (yaw.sin(), yaw.cos());
    let (sp, cp) = (pitch.sin(), pitch.cos());
    let fwd = [sy * cp, sp, cy * cp];
    // Same construction as the rasterizer's, so a cull test and a projection
    // never disagree about which way is right.
    let right = normalize([fwd[2], 0.0, -fwd[0]]);
    let up = [
        fwd[1] * right[2] - fwd[2] * right[1],
        fwd[2] * right[0] - fwd[0] * right[2],
        fwd[0] * right[1] - fwd[1] * right[0],
    ];
    (right, up, fwd)
}

pub(super) fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

pub(super) fn normalize(v: [f32; 3]) -> [f32; 3] {
    let length = dot(v, v).sqrt();
    if length > 0.0 {
        [v[0] / length, v[1] / length, v[2] / length]
    } else {
        v
    }
}
