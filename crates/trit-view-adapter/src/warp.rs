//! Rotation-only late warp, as a CPU reference.
//!
//! A camera that only rotates induces an exact 2D **homography** between two
//! frames: every ray keeps its origin, so no parallax, no depth buffer and no
//! inpainting are needed. This is the cheap half of post-render warp and the
//! one the aiming study found carries most of the benefit.
//!
//! Conventions, fixed here so the shader can match them:
//!
//! - camera space is right-handed: `+X` right, `+Y` up, `+Z` forward;
//! - `R(pose) = Ry(yaw) * Rx(pitch)`, so positive yaw turns right and positive
//!   pitch looks up;
//! - projections use `K = [[f/aspect, 0, 0], [0, f, 0], [0, 0, 1]]` with
//!   `f = 1 / tan(fov_y / 2)`, and NDC is `[-1, 1]` with `+Y` up.
//!
//! The homography maps the **old** frame's NDC to the **new** camera's NDC:
//!
//! ```text
//! H = K_new * (R_new^T * R_old) * K_old^-1
//! ```
//!
//! Because it is a pure rotation, the only artifacts are at the frame border:
//! content that was outside the old field of view simply was not rendered.
//! [`WarpPlan::guard_band`] says how much extra field of view to render so that
//! the border never shows empty pixels.
//!
//! Screen-space UI must **not** go through this warp: health bars, crosshairs
//! and minimaps live in display space and would swim.
//!
//! When the camera also **translates** the homography is no longer exact: the
//! mapping depends on each pixel's depth. [`DepthWarp`] is the per-pixel CPU
//! reference for that case, and the one a shader with a depth buffer has to
//! match.

use crate::CameraPose;

/// Camera state a frame was rendered with.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WarpSource {
    /// Rotation and lens used for the frame.
    pub pose: CameraPose,
    /// Viewport width divided by height.
    pub aspect: f32,
}

impl WarpSource {
    /// Pairs a pose with an aspect ratio; non-finite or non-positive aspect
    /// falls back to `1.0` so the math stays finite.
    pub fn new(pose: CameraPose, aspect: f32) -> Self {
        let aspect = if aspect.is_finite() && aspect > 0.0 {
            aspect
        } else {
            1.0
        };
        Self { pose, aspect }
    }
}

/// Homography plus the border margin it implies.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WarpPlan {
    old: WarpSource,
    new: WarpSource,
    homography: [[f32; 3]; 3],
    yaw_delta_deg: f32,
    pitch_delta_deg: f32,
    guard_band: [f32; 2],
}

impl WarpPlan {
    /// Builds the warp from the frame that was rendered to the camera now.
    ///
    /// Callers must keep the camera **position** unchanged: this matrix only
    /// accounts for rotation and lens. Moving the camera needs a depth-based
    /// reprojection instead.
    pub fn between(old: WarpSource, new: WarpSource) -> Self {
        let yaw_delta_deg = shortest_delta_deg(old.pose.yaw_deg, new.pose.yaw_deg);
        let pitch_delta_deg = shortest_delta_deg(old.pose.pitch_deg, new.pose.pitch_deg);

        let r_old = rotation(old.pose);
        let r_new = rotation(new.pose);
        let r_delta = mat3_mul(transpose(r_new), r_old);

        let k_new = intrinsic(new.pose, new.aspect);
        let k_old_inv = intrinsic_inverse(old.pose, old.aspect);

        let homography = normalize(mat3_mul(mat3_mul(k_new, r_delta), k_old_inv));

        let mut plan = Self {
            old,
            new,
            homography,
            yaw_delta_deg,
            pitch_delta_deg,
            guard_band: [0.0, 0.0],
        };
        plan.guard_band = plan.measure_guard_band();
        plan
    }

    /// The 3x3 homography, row-major, mapping old NDC to new NDC.
    pub fn homography(&self) -> [[f32; 3]; 3] {
        self.homography
    }

    /// Maps one old-frame NDC point to the new camera's NDC.
    ///
    /// `None` when the point lands behind the new camera (`w <= 0`), which can
    /// only happen for very large rotations.
    pub fn apply(&self, ndc: [f32; 2]) -> Option<[f32; 2]> {
        let h = &self.homography;
        let w = h[2][0] * ndc[0] + h[2][1] * ndc[1] + h[2][2];
        if w <= 1e-6 {
            return None;
        }
        let x = (h[0][0] * ndc[0] + h[0][1] * ndc[1] + h[0][2]) / w;
        let y = (h[1][0] * ndc[0] + h[1][1] * ndc[1] + h[1][2]) / w;
        (x.is_finite() && y.is_finite()).then_some([x, y])
    }

    /// The opposite warp, for hole detection: new NDC back to old NDC.
    pub fn reversed(&self) -> Self {
        Self::between(self.new, self.old)
    }

    /// NDC margin the old frame must cover so that the warped frame has no
    /// empty border, `[x, y]`.
    ///
    /// Render the 3D pass with at least this much extra field of view; a
    /// shader that only clamps to the border can use it as a cheap fallback.
    pub fn guard_band(&self) -> [f32; 2] {
        self.guard_band
    }

    /// Yaw change from the rendered frame to the current camera, in degrees,
    /// shortest way around.
    pub fn yaw_delta_deg(&self) -> f32 {
        self.yaw_delta_deg
    }

    /// Pitch change from the rendered frame to the current camera, in degrees.
    pub fn pitch_delta_deg(&self) -> f32 {
        self.pitch_delta_deg
    }

    /// Whether the warp is small enough to skip entirely.
    pub fn is_identity(&self, eps_deg: f32) -> bool {
        self.yaw_delta_deg.abs() <= eps_deg
            && self.pitch_delta_deg.abs() <= eps_deg
            && (self.old.pose.fov_y_deg - self.new.pose.fov_y_deg).abs() <= f32::EPSILON
    }

    fn measure_guard_band(&self) -> [f32; 2] {
        let mut band = [0.0_f32; 2];
        // Corners and edge midpoints: a perspective homography is not affine,
        // so the worst displacement is not always at a corner.
        let probes = [
            [-1.0, -1.0],
            [1.0, -1.0],
            [1.0, 1.0],
            [-1.0, 1.0],
            [0.0, -1.0],
            [0.0, 1.0],
            [-1.0, 0.0],
            [1.0, 0.0],
        ];
        for probe in probes {
            if let Some(moved) = self.apply(probe) {
                band[0] = band[0].max((moved[0] - probe[0]).abs());
                band[1] = band[1].max((moved[1] - probe[1]).abs());
            } else {
                // The probe fell behind the camera: the whole frame is suspect.
                band = [2.0, 2.0];
            }
        }
        band
    }
}

/// General late warp: rotation, lens **and** camera translation, per pixel.
///
/// Translation breaks the homography — how far a pixel moves now depends on its
/// depth. With the depth buffer in hand the reprojection is exact:
///
/// ```text
/// x_old = z_old * K_old^-1 * [u_old, 1]                  // undo projection
/// x_new = R_new^T * R_old * x_old - R_new^T * delta_m     // new camera space
/// u_new = project(K_new, x_new)
/// ```
///
/// `camera_delta_m` is `C_new - C_old` in the render frame's axes: how far the
/// camera has moved since this frame was drawn. Positive `X` moves the camera
/// right, so the image shifts left.
///
/// Use [`WarpPlan`] when the camera only rotated: that case is an exact
/// homography, needs no depth, and has no interior holes. Interior holes
/// (disocclusion) are inherent here and are **not** filled by this type; it only
/// reports where the old frame stops covering the new one
/// ([`DepthWarp::border_margin_ndc`]). Filling them needs the previous frame's
/// colour plus a strategy (stretch, clamp, or reproject from the last two frames).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DepthWarp {
    old: WarpSource,
    new: WarpSource,
    delta_m: [f32; 3],
    /// `R_new^T * R_old`.
    r_delta: [[f32; 3]; 3],
    /// `-R_new^T * delta_m`, the constant term in new camera space.
    offset_m: [f32; 3],
    k_new: [[f32; 3]; 3],
    k_old_inv: [[f32; 3]; 3],
}

impl DepthWarp {
    /// Builds the warp from the rendered frame to the camera now.
    ///
    /// A non-finite translation degrades to zero (rotation-only) instead of
    /// poisoning every pixel.
    pub fn between(old: WarpSource, new: WarpSource, camera_delta_m: [f32; 3]) -> Self {
        let delta_m = if camera_delta_m.iter().all(|v| v.is_finite()) {
            camera_delta_m
        } else {
            [0.0; 3]
        };
        let r_new_t = transpose(rotation(new.pose));
        let r_delta = mat3_mul(r_new_t, rotation(old.pose));
        let offset_m = mat3_mul_vec(r_new_t, [-delta_m[0], -delta_m[1], -delta_m[2]]);
        Self {
            old,
            new,
            delta_m,
            r_delta,
            offset_m,
            k_new: intrinsic(new.pose, new.aspect),
            k_old_inv: intrinsic_inverse(old.pose, old.aspect),
        }
    }

    /// Camera movement used by this warp, in render-frame axes.
    pub fn camera_delta_m(&self) -> [f32; 3] {
        self.delta_m
    }

    /// Whether the camera stood still, within `eps_m` on every axis.
    pub fn is_pure_rotation(&self, eps_m: f32) -> bool {
        self.delta_m.iter().all(|d| d.abs() <= eps_m)
    }

    /// The opposite warp, for hole classification and parity checks.
    pub fn reversed(&self) -> Self {
        Self::between(
            self.new,
            self.old,
            [-self.delta_m[0], -self.delta_m[1], -self.delta_m[2]],
        )
    }

    /// Reprojects one old-frame pixel to the new camera's NDC.
    ///
    /// `depth_m` is the **linear** depth along the old camera's `+Z` axis (not
    /// `z_ndc`, not 1/w). Returns `None` for a non-positive or non-finite depth,
    /// or when the point ends up behind the new camera.
    pub fn reproject(&self, old_ndc: [f32; 2], depth_m: f32) -> Option<[f32; 2]> {
        self.reproject_with_depth(old_ndc, depth_m)
            .map(|(ndc, _)| ndc)
    }

    /// Reprojects one old-frame pixel and also returns its depth in the **new**
    /// camera's space.
    ///
    /// The second value is what a forward rasterizer needs for its depth test:
    /// two source pixels can land on the same destination pixel, and the one
    /// that is nearer *to the new camera* must win — which is not the same order
    /// as the old depth once the camera moved.
    pub fn reproject_with_depth(&self, old_ndc: [f32; 2], depth_m: f32) -> Option<([f32; 2], f32)> {
        if !depth_m.is_finite() || depth_m <= 0.0 {
            return None;
        }
        let ray = mat3_mul_vec(self.k_old_inv, [old_ndc[0], old_ndc[1], 1.0]);
        let x_old = [ray[0] * depth_m, ray[1] * depth_m, ray[2] * depth_m];
        let rotated = mat3_mul_vec(self.r_delta, x_old);
        let x_new = [
            rotated[0] + self.offset_m[0],
            rotated[1] + self.offset_m[1],
            rotated[2] + self.offset_m[2],
        ];
        if x_new[2] <= 1e-6 {
            return None;
        }
        let projected = mat3_mul_vec(self.k_new, [x_new[0] / x_new[2], x_new[1] / x_new[2], 1.0]);
        if projected[2].abs() <= 1e-9 {
            return None;
        }
        let ndc = [projected[0] / projected[2], projected[1] / projected[2]];
        (ndc[0].is_finite() && ndc[1].is_finite()).then_some((ndc, x_new[2]))
    }

    /// NDC displacement of the screen centre at `depth_m`.
    ///
    /// The cheapest way to answer "how much will this frame swim". Sign follows
    /// the image, not the camera: moving right gives a negative `x`.
    pub fn shift_ndc(&self, depth_m: f32) -> Option<[f32; 2]> {
        self.reproject([0.0, 0.0], depth_m)
    }

    /// Border margin `[x, y]` the old frame must cover for the nearest geometry.
    ///
    /// A conservative bound: every probe is evaluated at `min_depth_m`, which is
    /// where translation displaces the image most. It covers content that left
    /// the frame; it says nothing about interior disocclusion.
    ///
    /// `[2.0, 2.0]` means the probe ended up behind the camera and the frame is
    /// not salvageable.
    pub fn border_margin_ndc(&self, min_depth_m: f32) -> [f32; 2] {
        let mut band = [0.0_f32; 2];
        let probes = [
            [-1.0, -1.0],
            [1.0, -1.0],
            [1.0, 1.0],
            [-1.0, 1.0],
            [0.0, -1.0],
            [0.0, 1.0],
            [-1.0, 0.0],
            [1.0, 0.0],
        ];
        for probe in probes {
            match self.reproject(probe, min_depth_m) {
                Some(moved) => {
                    band[0] = band[0].max((moved[0] - probe[0]).abs());
                    band[1] = band[1].max((moved[1] - probe[1]).abs());
                }
                None => return [2.0, 2.0],
            }
        }
        band
    }
}

/// Shortest signed difference `to - from` in degrees, in `(-180, 180]`.
pub(crate) fn shortest_delta_deg(from: f32, to: f32) -> f32 {
    let delta = (to - from + 180.0).rem_euclid(360.0) - 180.0;
    if delta == -180.0 {
        180.0
    } else {
        delta
    }
}

/// `Ry(yaw) * Rx(pitch)` in a `+Z` forward basis.
fn rotation(pose: CameraPose) -> [[f32; 3]; 3] {
    let (sy, cy) = pose.yaw_deg.to_radians().sin_cos();
    let (sp, cp) = pose.pitch_deg.to_radians().sin_cos();
    let ry = [[cy, 0.0, sy], [0.0, 1.0, 0.0], [-sy, 0.0, cy]];
    let rx = [[1.0, 0.0, 0.0], [0.0, cp, sp], [0.0, -sp, cp]];
    mat3_mul(ry, rx)
}

fn focal(pose: CameraPose) -> f32 {
    1.0 / (pose.fov_y_deg.to_radians() * 0.5).tan()
}

fn intrinsic(pose: CameraPose, aspect: f32) -> [[f32; 3]; 3] {
    let f = focal(pose);
    [[f / aspect, 0.0, 0.0], [0.0, f, 0.0], [0.0, 0.0, 1.0]]
}

fn intrinsic_inverse(pose: CameraPose, aspect: f32) -> [[f32; 3]; 3] {
    let f = focal(pose);
    [[aspect / f, 0.0, 0.0], [0.0, 1.0 / f, 0.0], [0.0, 0.0, 1.0]]
}

fn mat3_mul(a: [[f32; 3]; 3], b: [[f32; 3]; 3]) -> [[f32; 3]; 3] {
    let mut out = [[0.0_f32; 3]; 3];
    for row in 0..3 {
        for col in 0..3 {
            out[row][col] = (0..3).map(|k| a[row][k] * b[k][col]).sum();
        }
    }
    out
}

fn mat3_mul_vec(m: [[f32; 3]; 3], v: [f32; 3]) -> [f32; 3] {
    [
        m[0][0] * v[0] + m[0][1] * v[1] + m[0][2] * v[2],
        m[1][0] * v[0] + m[1][1] * v[1] + m[1][2] * v[2],
        m[2][0] * v[0] + m[2][1] * v[1] + m[2][2] * v[2],
    ]
}

fn transpose(m: [[f32; 3]; 3]) -> [[f32; 3]; 3] {
    let mut out = [[0.0_f32; 3]; 3];
    for row in 0..3 {
        for col in 0..3 {
            out[row][col] = m[col][row];
        }
    }
    out
}

/// Scales the homography so `h[2][2]` is 1, keeping the numbers small.
fn normalize(mut m: [[f32; 3]; 3]) -> [[f32; 3]; 3] {
    let scale = m[2][2];
    if scale.abs() > 1e-6 {
        for row in &mut m {
            for value in row {
                *value /= scale;
            }
        }
    }
    m
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source(yaw: f32, pitch: f32, fov: f32, aspect: f32) -> WarpSource {
        WarpSource {
            pose: CameraPose {
                fov_y_deg: fov,
                ..CameraPose::new(yaw, pitch)
            },
            aspect,
        }
    }

    /// Independent oracle: project a world direction with each camera directly.
    fn project(pose: CameraPose, aspect: f32, world: [f32; 3]) -> [f32; 2] {
        let r = rotation(pose);
        // view = R^T * world
        let view = [
            r[0][0] * world[0] + r[1][0] * world[1] + r[2][0] * world[2],
            r[0][1] * world[0] + r[1][1] * world[1] + r[2][1] * world[2],
            r[0][2] * world[0] + r[1][2] * world[1] + r[2][2] * world[2],
        ];
        let f = focal(pose);
        [view[0] / view[2] * f / aspect, view[1] / view[2] * f]
    }

    fn assert_close(actual: [f32; 2], expected: [f32; 2], eps: f32) {
        assert!(
            (actual[0] - expected[0]).abs() < eps && (actual[1] - expected[1]).abs() < eps,
            "{actual:?} != {expected:?}"
        );
    }

    #[test]
    fn identity_when_nothing_moved() {
        let src = source(12.0, 3.0, 60.0, 16.0 / 9.0);
        let plan = WarpPlan::between(src, src);
        assert!(plan.is_identity(0.0));
        assert!(plan.guard_band()[0] < 1e-5 && plan.guard_band()[1] < 1e-5);
        for probe in [[-1.0, -1.0], [0.0, 0.0], [0.7, -0.3]] {
            assert_close(plan.apply(probe).unwrap(), probe, 1e-5);
        }
    }

    #[test]
    fn homography_matches_direct_projection() {
        let old = source(0.0, 0.0, 60.0, 16.0 / 9.0);
        let cases = [
            (5.0_f32, 0.0_f32, 60.0_f32),
            (-7.5, 3.0, 60.0),
            (15.0, -6.0, 75.0),
            (30.0, 10.0, 90.0),
        ];
        // World directions in front of both cameras.
        let worlds = [
            [0.0_f32, 0.0, 1.0],
            [0.25, 0.1, 1.0],
            [-0.4, -0.2, 1.0],
            [0.5, 0.35, 1.0],
        ];

        for (yaw, pitch, fov) in cases {
            let new = source(yaw, pitch, fov, 16.0 / 9.0);
            let plan = WarpPlan::between(old, new);
            for world in worlds {
                let old_ndc = project(old.pose, old.aspect, world);
                let new_ndc = project(new.pose, new.aspect, world);
                let warped = plan.apply(old_ndc).expect("in front of the camera");
                assert_close(warped, new_ndc, 2e-3);
            }
        }
    }

    #[test]
    fn reversed_warp_returns_to_the_old_frame() {
        let old = source(-20.0, 5.0, 70.0, 4.0 / 3.0);
        let new = source(-14.0, 2.0, 70.0, 4.0 / 3.0);
        let plan = WarpPlan::between(old, new);
        let back = plan.reversed();

        let probe = [0.3, -0.45];
        let moved = plan.apply(probe).unwrap();
        let returned = back.apply(moved).unwrap();
        assert_close(returned, probe, 2e-3);
    }

    /// Analytic horizontal margin, derived from angles instead of matrices, so
    /// the band is checked by a second route.
    fn analytic_band_x(fov_y: f32, aspect: f32, yaw_deg: f32) -> f32 {
        let tx = (fov_y.to_radians() * 0.5).tan() * aspect;
        let edge = tx.atan();
        let yaw = yaw_deg.to_radians();
        let left = ((-edge - yaw).tan() / tx + 1.0).abs();
        let right = ((edge - yaw).tan() / tx - 1.0).abs();
        left.max(right)
    }

    #[test]
    fn guard_band_grows_with_rotation() {
        let base = source(0.0, 0.0, 60.0, 16.0 / 9.0);
        let small = WarpPlan::between(base, source(2.0, 0.0, 60.0, 16.0 / 9.0));
        let large = WarpPlan::between(base, source(12.0, 0.0, 60.0, 16.0 / 9.0));

        assert!(small.guard_band()[0] > 0.0);
        assert!(large.guard_band()[0] > small.guard_band()[0] * 3.0);

        let expected = analytic_band_x(60.0, 16.0 / 9.0, 12.0);
        assert!(
            (large.guard_band()[0] - expected).abs() < 0.02,
            "{:?} vs analytic {expected}",
            large.guard_band()
        );
    }

    #[test]
    fn yaw_wrap_uses_the_short_way_around() {
        let base = source(179.0, 0.0, 60.0, 1.0);
        let plan = WarpPlan::between(base, source(-179.0, 0.0, 60.0, 1.0));
        assert!((plan.yaw_delta_deg() - 2.0).abs() < 1e-4);
        assert!(!plan.is_identity(1.0));

        let expected = analytic_band_x(60.0, 1.0, 2.0);
        assert!(
            (plan.guard_band()[0] - expected).abs() < 0.02,
            "{:?} vs analytic {expected}",
            plan.guard_band()
        );
    }

    #[test]
    fn lens_change_alone_is_a_uniform_zoom() {
        let base = source(0.0, 0.0, 60.0, 1.0);
        let plan = WarpPlan::between(base, source(0.0, 0.0, 90.0, 1.0));
        let center = plan.apply([0.0, 0.0]).unwrap();
        assert_close(center, [0.0, 0.0], 1e-5);

        // Narrower fov warps the image outward.
        let inward = WarpPlan::between(source(0.0, 0.0, 90.0, 1.0), base);
        let edge = inward.apply([0.5, 0.0]).unwrap();
        assert!(edge[0] > 0.5 && edge[0] < 1.0);
    }

    #[test]
    fn aspect_falls_back_to_one_and_probes_stay_finite() {
        let src = WarpSource::new(CameraPose::DEFAULT, f32::NAN);
        assert_eq!(src.aspect, 1.0);
        let plan = WarpPlan::between(src, WarpSource::new(CameraPose::new(10.0, 5.0), 0.0));
        assert!(plan.homography().iter().flatten().all(|v| v.is_finite()));
    }

    /// Projection with an explicit camera position, used as the oracle.
    fn project_from(
        pose: CameraPose,
        aspect: f32,
        camera: [f32; 3],
        world: [f32; 3],
    ) -> ([f32; 2], f32) {
        let r = rotation(pose);
        let v = [
            world[0] - camera[0],
            world[1] - camera[1],
            world[2] - camera[2],
        ];
        let x = r[0][0] * v[0] + r[1][0] * v[1] + r[2][0] * v[2];
        let y = r[0][1] * v[0] + r[1][1] * v[1] + r[2][1] * v[2];
        let z = r[0][2] * v[0] + r[1][2] * v[1] + r[2][2] * v[2];
        let f = focal(pose);
        ([x / z * f / aspect, y / z * f], z)
    }

    #[test]
    fn translation_reprojection_matches_direct_projection() {
        let old = source(0.0, 0.0, 60.0, 16.0 / 9.0);
        let new = source(0.0, 0.0, 60.0, 16.0 / 9.0);
        let delta = [0.6_f32, -0.25, 0.0];
        let warp = DepthWarp::between(old, new, delta);
        assert_eq!(warp.camera_delta_m(), delta);
        assert!(!warp.is_pure_rotation(0.1));

        // Near, mid and far geometry, off-axis in both directions.
        let worlds = [
            [0.0_f32, 0.0, 10.0],
            [2.0, 1.0, 8.0],
            [-3.0, -1.0, 20.0],
            [1.5, -0.5, 100.0],
            [0.2, 0.1, 1.5],
        ];
        for world in worlds {
            let (u_old, z_old) = project_from(old.pose, old.aspect, [0.0; 3], world);
            let (u_new, _) = project_from(new.pose, new.aspect, delta, world);
            let warped = warp.reproject(u_old, z_old).expect("in front of both");
            assert_close(warped, u_new, 2e-3);
        }
    }

    #[test]
    fn zero_translation_matches_the_rotation_homography() {
        let old = source(0.0, 0.0, 60.0, 16.0 / 9.0);
        let new = source(9.0, -4.0, 70.0, 16.0 / 9.0);
        let warp = DepthWarp::between(old, new, [0.0; 3]);
        let plan = WarpPlan::between(old, new);
        assert!(warp.is_pure_rotation(0.0));

        for probe in [[0.0, 0.0], [0.7, 0.3], [-0.9, 0.55]] {
            // With no translation the depth cancels out entirely.
            let near = warp.reproject(probe, 0.8).expect("near");
            let far = warp.reproject(probe, 250.0).expect("far");
            assert_close(near, far, 1e-3);
            assert_close(near, plan.apply(probe).expect("homography"), 2e-3);
        }
    }

    #[test]
    fn near_geometry_shifts_more_than_far_geometry() {
        let src = source(0.0, 0.0, 60.0, 1.0);
        // Camera moved 0.5 m right; the image must move left.
        let warp = DepthWarp::between(src, src, [0.5, 0.0, 0.0]);
        let near = warp.shift_ndc(2.0).expect("near");
        let far = warp.shift_ndc(20.0).expect("far");

        assert!(near[0] < -0.05, "image should move left, got {near:?}");
        // Shift goes as 1/depth: ten times closer, ten times the shift.
        assert!((near[0] / far[0] - 10.0).abs() < 1e-3);
        assert!(near[1].abs() < 1e-6);
    }

    #[test]
    fn reprojection_rejects_invalid_depth_and_points_behind() {
        let src = source(0.0, 0.0, 60.0, 1.0);
        // Camera moved 5 m forward, so anything closer than 5 m is behind it.
        let warp = DepthWarp::between(src, src, [0.0, 0.0, 5.0]);

        assert!(warp.reproject([0.0, 0.0], 0.0).is_none());
        assert!(warp.reproject([0.0, 0.0], -1.0).is_none());
        assert!(warp.reproject([0.0, 0.0], f32::NAN).is_none());
        assert!(warp.reproject([0.0, 0.0], 2.0).is_none());
        assert!(warp.reproject([0.0, 0.0], 10.0).is_some());
    }

    #[test]
    fn border_margin_covers_the_shift_at_the_nearest_depth() {
        let src = source(0.0, 0.0, 60.0, 16.0 / 9.0);
        let warp = DepthWarp::between(src, src, [0.5, 0.0, 0.0]);

        let margin = warp.border_margin_ndc(3.0);
        let centre = warp.shift_ndc(3.0).expect("centre");
        assert!(margin[0] >= centre[0].abs() - 1e-5);
        // Closer geometry needs a wider band; very far geometry needs almost none.
        assert!(warp.border_margin_ndc(1.0)[0] > margin[0]);
        assert!(warp.border_margin_ndc(1000.0)[0] < 0.01);
    }

    #[test]
    fn border_margin_gives_up_when_probes_go_behind_the_camera() {
        let src = source(0.0, 0.0, 60.0, 1.0);
        // 10 m forward with 1 m of geometry left: every corner is behind.
        let warp = DepthWarp::between(src, src, [0.0, 0.0, 10.0]);
        assert_eq!(warp.border_margin_ndc(1.0), [2.0, 2.0]);
    }
}
