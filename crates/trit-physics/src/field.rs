//! Deterministic force fields: gravity, buoyancy, wind and volume interventions.
//!
//! A field is plain data. [`PhysicsWorld::step`](crate::PhysicsWorld::step)
//! samples every enabled field once per dynamic body per step — bodies in
//! ascending index order, fields in ascending id order — before integrating
//! velocities, and adds the sampled acceleration as a central force. With no
//! fields the step is bit-identical to a world without this module.
//!
//! Formulas mirror the Lean models in `lean/TritEngine/`:
//!
//! - [`FieldKind::PointGravity`] is `softGravAccel` (Plummer softening,
//!   `Gravity.lean`), with the per-component clamp of `clampVec`; its norm is
//!   bounded by `(2/5)·GM/ε²` (`softGrav_norm_bound`).
//! - [`FieldKind::Buoyancy`] is `buoyancyAccel n2 z = -(n2*z)` with
//!   `bruntN2 = (g/theta)*grad` (`Gravity.lean`).
//! - [`FieldKind::Wind`] is the boundary-layer + vortex + suction + gust
//!   sampler `windAt` of `NsWind.lean`; its output stays inside
//!   [`WindParams::wind_bound_x`] / [`WindParams::wind_bound_y`]
//!   (`wind_at_component_bounds`).
//! - Wind drag uses the implicit step `k*(u - v)/(1 + k*dt)`; the resulting
//!   velocity is the convex blend `(1 - s)*v + s*u` with `s = k*dt/(1 + k*dt)`
//!   (`FieldKernel.lean`).

use crate::math::{is_finite3, length_sq, sub, Vec3};

/// Handle to a force field inside a [`PhysicsWorld`](crate::PhysicsWorld).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FieldId(pub usize);

impl FieldId {
    /// Underlying index in the world's field table.
    pub fn index(self) -> usize {
        self.0
    }
}

/// What a [`ForceField`] computes at a point.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum FieldKind {
    /// Softened point gravity (Plummer kernel):
    /// `a = GM·rel / (|rel|² + ε²)^{3/2}`, `rel = position - origin`.
    ///
    /// `gm` is `GM` (m³/s²), `softening` is `ε` (m, `> 0`). When `max_accel > 0`
    /// each acceleration component is clamped to `[-max_accel, max_accel]`
    /// (`clampVec` in `Gravity.lean`); before the clamp the norm is already
    /// `≤ (2/5)·GM/ε²` (`softGrav_norm_bound`). Non-finite or out-of-domain
    /// parameters make the field sample as zero.
    PointGravity {
        /// Field centre (m).
        origin: Vec3,
        /// Gravitational parameter `GM` (m³/s²), `>= 0`.
        gm: f64,
        /// Softening length `ε` (m), `> 0`.
        softening: f64,
        /// Per-component acceleration limit (m/s²); `<= 0` or non-finite means no clamp.
        max_accel: f64,
    },
    /// Stratified buoyancy around a reference height:
    /// `a_y = -brunt_n2·(y - reference_height)`.
    ///
    /// Mirrors `buoyancyAccel n2 z` in `Gravity.lean`: with `brunt_n2 > 0` the
    /// acceleration always points back toward `reference_height`
    /// (`buoyancy_restoring_direction`). `brunt_n2` is `N² = (g/θ)·∂θ/∂z`
    /// in 1/s² (`bruntN2`). `brunt_n2 < 0` is unstable and rejected.
    Buoyancy {
        /// Height where the restoring acceleration is zero (m).
        reference_height: f64,
        /// Brunt–Väisälä frequency squared `N²` (1/s²), `>= 0`.
        brunt_n2: f64,
        /// Per-component acceleration limit (m/s²); `<= 0` or non-finite means no clamp.
        max_accel: f64,
    },
    /// Wind velocity field with implicit linear drag toward the wind speed.
    ///
    /// The sampled acceleration is `drag·(u - v)/(1 + drag·dt)` where `u` is
    /// [`WindParams::wind_at`]. One step maps `v` to `(1 - s)·v + s·u` with
    /// `s = drag·dt/(1 + drag·dt)`, a convex blend that never overshoots
    /// (`FieldKernel.lean`). `drag == 0` means the wind field pushes nothing.
    Wind(WindParams),
    /// Constant acceleration inside an axis-aligned box `[min, max]`
    /// (boundaries inclusive). Points outside, or a box with `min > max` on
    /// any axis, are unaffected. This is the "physical intervention" field:
    /// updraft columns, conveyor belts, scripted pushes, gravity anomalies.
    BoxAccel {
        /// Minimum corner (m).
        min: Vec3,
        /// Maximum corner (m).
        max: Vec3,
        /// Acceleration inside the box (m/s²).
        accel: Vec3,
    },
}

/// A force field: the on/off flag plus its [`FieldKind`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ForceField {
    /// Disabled fields sample as zero and are skipped by the world.
    pub enabled: bool,
    /// Formula and parameters.
    pub kind: FieldKind,
}

impl ForceField {
    /// An enabled field of `kind`.
    pub fn new(kind: FieldKind) -> Self {
        Self {
            enabled: true,
            kind,
        }
    }

    /// Builder form: sets the enabled flag.
    pub fn with_enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    /// Whether the field is enabled and its parameters are in domain.
    pub fn is_active(&self) -> bool {
        self.enabled && self.kind.is_valid()
    }

    /// Acceleration contributed at `position` for a body moving at `velocity`,
    /// with step `dt` seconds.
    ///
    /// Returns zero for disabled or invalid fields and never returns
    /// non-finite values.
    pub fn sample(&self, position: Vec3, velocity: Vec3, dt: f64) -> Vec3 {
        if !self.enabled
            || !is_finite3(position)
            || !is_finite3(velocity)
            || !dt.is_finite()
            || dt <= 0.0
        {
            return [0.0; 3];
        }
        let accel = self.kind.accel(position, velocity, dt);
        if is_finite3(accel) {
            accel
        } else {
            [0.0; 3]
        }
    }
}

impl FieldKind {
    /// Whether every parameter is finite and inside its documented domain.
    pub fn is_valid(&self) -> bool {
        match *self {
            FieldKind::PointGravity {
                origin,
                gm,
                softening,
                max_accel,
            } => {
                is_finite3(origin)
                    && gm.is_finite()
                    && gm >= 0.0
                    && softening.is_finite()
                    && softening > 0.0
                    && (max_accel.is_finite() || max_accel == f64::INFINITY)
            }
            FieldKind::Buoyancy {
                reference_height,
                brunt_n2,
                max_accel,
            } => {
                reference_height.is_finite()
                    && brunt_n2.is_finite()
                    && brunt_n2 >= 0.0
                    && (max_accel.is_finite() || max_accel == f64::INFINITY)
            }
            FieldKind::Wind(params) => params.is_valid(),
            FieldKind::BoxAccel { min, max, accel } => {
                is_finite3(min) && is_finite3(max) && is_finite3(accel)
            }
        }
    }

    fn accel(&self, position: Vec3, velocity: Vec3, dt: f64) -> Vec3 {
        if !self.is_valid() {
            return [0.0; 3];
        }
        match *self {
            FieldKind::PointGravity {
                origin,
                gm,
                softening,
                max_accel,
            } => {
                let rel = sub(position, origin);
                let r2 = length_sq(rel);
                let eps2 = softening * softening;
                let denom = (r2 + eps2) * (r2 + eps2).sqrt();
                let s = gm / denom;
                clamp_accel([rel[0] * s, rel[1] * s, rel[2] * s], max_accel)
            }
            FieldKind::Buoyancy {
                reference_height,
                brunt_n2,
                max_accel,
            } => clamp_accel(
                [0.0, -brunt_n2 * (position[1] - reference_height), 0.0],
                max_accel,
            ),
            FieldKind::Wind(params) => {
                if params.drag <= 0.0 {
                    return [0.0; 3];
                }
                let wind = params.wind_at(position);
                if !is_finite3(wind) {
                    return [0.0; 3];
                }
                let k = params.drag;
                let s = k / (1.0 + k * dt);
                crate::math::scale(sub(wind, velocity), s)
            }
            FieldKind::BoxAccel { min, max, accel } => {
                let inside = (0..3).all(|axis| {
                    min[axis] <= max[axis]
                        && position[axis] >= min[axis]
                        && position[axis] <= max[axis]
                });
                if inside {
                    accel
                } else {
                    [0.0; 3]
                }
            }
        }
    }
}

/// Clamps each component of `accel` to `[-max_accel, max_accel]` when
/// `max_accel` is finite and positive (`clampVec` in `Gravity.lean`).
fn clamp_accel(mut accel: Vec3, max_accel: f64) -> Vec3 {
    if max_accel.is_finite() && max_accel > 0.0 {
        for component in &mut accel {
            *component = component.clamp(-max_accel, max_accel);
        }
    }
    accel
}

/// Parameters of the [`FieldKind::Wind`] sampler; every name maps onto the
/// same-named field of `WindParams` in `lean/TritEngine/NsWind.lean`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WindParams {
    /// Tornado axis x (m).
    pub center_x: f64,
    /// Tornado axis z (m).
    pub center_z: f64,
    /// Time (s); drives axis wander, ring rotation and gust phase.
    pub time: f64,
    /// Domain height `h` (m), `> 0`; `h/2` is the vortex depth.
    pub height: f64,
    /// Core radius `rc0` (m); the effective core is `max(rc0, 4)`.
    pub core_radius: f64,
    /// Maximum tangential vortex speed `vmax` (m/s), `>= 0`.
    pub vortex_max: f64,
    /// Maximum updraft `wmax` (m/s), `>= 0`.
    pub updraft_max: f64,
    /// Ambient boundary-layer wind speed `amb` (m/s), `>= 0`.
    pub ambient: f64,
    /// Wind direction `(wdx, wdz)` in the x/z plane, `wdx² + wdz² = 1`.
    pub wind_dir: [f64; 2],
    /// Gust turbulence amplitude `ga` (m/s), `>= 0`.
    pub gust: f64,
    /// Suction strength `suction`, `>= 0`; values `<= 0.01` disable the suction steps.
    pub suction: f64,
    /// Whether the tornado vortex, suction and core updraft are active.
    pub tornado: bool,
    /// Linear drag coefficient toward the wind speed (1/s), `>= 0`;
    /// `0` means the wind pushes nothing.
    pub drag: f64,
}

impl WindParams {
    /// Whether every parameter is finite and inside `ValidWind` from `NsWind.lean`.
    pub fn is_valid(&self) -> bool {
        self.center_x.is_finite()
            && self.center_z.is_finite()
            && self.time.is_finite()
            && self.height.is_finite()
            && self.height > 0.0
            && self.core_radius.is_finite()
            && self.vortex_max.is_finite()
            && self.vortex_max >= 0.0
            && self.updraft_max.is_finite()
            && self.updraft_max >= 0.0
            && self.ambient.is_finite()
            && self.ambient >= 0.0
            && self.gust.is_finite()
            && self.gust >= 0.0
            && self.suction.is_finite()
            && self.suction >= 0.0
            && self.drag.is_finite()
            && self.drag >= 0.0
            && self.wind_dir[0].is_finite()
            && self.wind_dir[1].is_finite()
            && (self.wind_dir[0] * self.wind_dir[0] + self.wind_dir[1] * self.wind_dir[1] - 1.0)
                .abs()
                <= 1.0e-6
    }

    /// Effective core radius `max(rc0, 4)`.
    fn rc(&self) -> f64 {
        self.core_radius.max(4.0)
    }

    /// `khTerm`: swirl term of the radial speed bound (m/s).
    fn kh_term(&self) -> f64 {
        (self.updraft_max / (self.height * 0.5)) * self.rc()
    }

    /// `sTerm`: per-step suction speed bound (m/s).
    fn s_term(&self) -> f64 {
        0.42 * self.vortex_max * self.suction
    }

    /// `windBoundX`: component bound on x and z (m/s), `wind_at_component_bounds`.
    pub fn wind_bound_x(&self) -> f64 {
        self.ambient
            + (self.vortex_max + self.kh_term() + self.ambient * 0.2)
            + 6.0 * self.s_term()
            + self.gust
    }

    /// `windBoundY`: component bound on y (m/s), `wind_at_component_bounds`.
    pub fn wind_bound_y(&self) -> f64 {
        self.updraft_max + self.ambient * 0.2 + 3.0 * self.s_term() + self.gust
    }

    /// Wind velocity at `position` in m/s (`windAt` in `NsWind.lean`).
    ///
    /// Returns `[0.0; 3]` for invalid parameters or a non-finite position.
    pub fn wind_at(&self, position: Vec3) -> Vec3 {
        if !self.is_valid() || !is_finite3(position) {
            return [0.0; 3];
        }
        self.wind_at_unchecked(position)
    }

    fn wind_at_unchecked(&self, position: Vec3) -> Vec3 {
        let pre = self.pre_gust_wind(position);
        let [px, py, pz] = position;
        let t = self.time;
        let tx = (py * 0.17 + t * 5.2 + pz * 0.08).sin() * (px * 0.09 - t * 3.1).cos();
        let ty = (px * 0.13 + pz * 0.11 + t * 4.4).sin();
        let tz = (py * 0.15 - t * 4.7 + px * 0.07).cos();
        let ga = self.gust;
        [pre[0] + tx * ga, pre[1] + ty * 0.55 * ga, pre[2] + tz * ga]
    }

    /// `preGustWind`: boundary layer, then tornado vortex, blend and suction
    /// steps, before the gust turbulence of `windAt`.
    fn pre_gust_wind(&self, position: Vec3) -> Vec3 {
        let [px, py, pz] = position;
        let axis = self.axis_xz(py);
        let rel_x = px - axis.0;
        let rel_z = pz - axis.1;
        let r = (rel_x * rel_x + rel_z * rel_z).sqrt();
        let base = self.boundary_layer_vel(py);
        if !self.tornado {
            return base;
        }
        let rc = self.rc();
        // `smoothWeightWgsl`: clamp the blend parameter into `[0, 1]` first, as
        // `NsWind.preGustWind` does; clamping the weight itself is not enough,
        // because `t²(3 - 2t)` rises again for `t < 0`.
        let t = ((r - rc * 6.0) / (rc * 1.15 - rc * 6.0)).clamp(0.0, 1.0);
        let vw = smooth_weight(t);
        let vort = self.wind_vortex_vel(py, rel_x, rel_z, r);
        let blended = self.vortex_mix_input(vort, base);
        let mixed = mix_v3(base, blended, vw);
        if self.suction > 0.01 && r > rc * 0.25 && r < rc * 2.4 && py < self.height * 0.55 {
            let s0 = self.suction_vortex_step(position, 0, mixed);
            let s1 = self.suction_vortex_step(position, 1, s0);
            self.suction_vortex_step(position, 2, s1)
        } else {
            mixed
        }
    }

    /// `vortexMixInput`: vortex plus one fifth of the boundary-layer wind.
    fn vortex_mix_input(&self, vort: Vec3, base: Vec3) -> Vec3 {
        [
            vort[0] + base[0] * 0.2,
            vort[1] + base[1] * 0.2,
            vort[2] + base[2] * 0.2,
        ]
    }

    /// `axisXZ`: wandering tornado axis position at height `y`.
    fn axis_xz(&self, y: f64) -> (f64, f64) {
        let t = self.time;
        let yn = y * (400.0 / self.height.max(10.0));
        let u = (y / self.height).clamp(0.0, 1.25);
        let bend = (1.0 - 0.62 * u) * (self.height / 400.0);
        let bx = bend * (15.0 * (yn * 0.011 - t * 0.85).sin() + 6.5 * (yn * 0.031 + t * 1.9).sin());
        let bz =
            bend * (13.0 * (yn * 0.009 - t * 0.67).cos() + 5.5 * (yn * 0.027 + t * 1.45).cos());
        (
            self.center_x + self.height * 0.035 * (t * 0.11).sin() + bx,
            self.center_z + self.height * 0.022 * (t * 0.083).cos() + bz,
        )
    }

    /// `wdirOf`: normalised boundary-layer wind direction in the x/z plane.
    fn wind_dir_unit(&self) -> (f64, f64) {
        let dx = self.wind_dir[0] + 0.0001;
        let dz = self.wind_dir[1];
        let len = (dx * dx + dz * dz).sqrt();
        (dx / len, dz / len)
    }

    /// `blFactor`: boundary-layer profile factor in `(0, 1]`.
    fn bl_factor(&self, y: f64) -> f64 {
        let ratio = y / (self.height * 0.25).max(10.0);
        ratio.clamp(0.1, 1.0).powf(0.1)
    }

    /// `boundaryLayerVel`: ambient wind along the direction, scaled by `blFactor`.
    fn boundary_layer_vel(&self, y: f64) -> Vec3 {
        let (wx, wz) = self.wind_dir_unit();
        let bl = self.bl_factor(y);
        [wx * self.ambient * bl, 0.0, wz * self.ambient * bl]
    }

    /// `vortexVtheta`: tangential speed around the core.
    fn vortex_vtheta(&self, r: f64) -> f64 {
        let rc = self.rc();
        if r <= rc {
            self.vortex_max * r / rc
        } else {
            self.vortex_max * rc / r
        }
    }

    /// `vortexWup`: updraft inside the vortex core.
    fn vortex_wup(&self, py: f64, r: f64) -> f64 {
        let half_h = self.height * 0.5;
        let u = py / half_h;
        if u > 0.0 && u < 2.0 {
            let s = u * (2.0 - u);
            let rc = self.rc();
            if r < rc {
                let q = r / rc;
                self.updraft_max * (1.0 - q * q) * s
            } else {
                0.0
            }
        } else {
            0.0
        }
    }

    /// `vortexUr`: radial inflow profile.
    fn vortex_ur(&self, py: f64, r: f64) -> f64 {
        let half_h = self.height * 0.5;
        let u = py / half_h;
        if u > 0.0 && u < 2.0 {
            let k = -self.updraft_max * (1.0 - u) / half_h;
            let rc = self.rc();
            if r < rc {
                let q = r / rc;
                k * r * (1.0 - 0.5 * q * q)
            } else {
                k * rc * rc / (2.0 * r)
            }
        } else {
            0.0
        }
    }

    /// `windVortexVel`: tangential + radial + updraft velocity of the vortex.
    fn wind_vortex_vel(&self, py: f64, rel_x: f64, rel_z: f64, r: f64) -> Vec3 {
        if r < 0.05 {
            return [0.0, self.updraft_max * 0.3, 0.0];
        }
        let vtheta = self.vortex_vtheta(r);
        let ur = self.vortex_ur(py, r);
        let ux = rel_x / r;
        let uz = rel_z / r;
        [
            -uz * vtheta + ux * ur,
            self.vortex_wup(py, r),
            ux * vtheta + uz * ur,
        ]
    }

    /// `suctionRatio`: radial falloff of the suction strength.
    fn suction_ratio(&self, sr: f64) -> f64 {
        let ring = self.rc() * 0.28;
        if sr <= ring {
            sr / ring
        } else {
            ring / sr
        }
    }

    /// `suctionSv`: suction speed for radius `sr`.
    fn suction_sv(&self, sr: f64) -> f64 {
        self.s_term() * self.suction_ratio(sr)
    }

    /// `suctionEv`: exponential vertical falloff of the suction updraft.
    fn suction_ev(&self, sr: f64) -> f64 {
        let ring = self.rc() * 0.28;
        (-(sr * sr) / (ring * ring * 2.0)).exp()
    }

    /// `suctionStep`: one suction-ring step added to `out`.
    fn suction_step(&self, dx: f64, dz: f64, sr: f64, out: Vec3) -> Vec3 {
        let sv = self.suction_sv(sr);
        let ev = self.suction_ev(sr);
        let rx = dx / sr;
        let rz = dz / sr;
        [
            out[0] + (-rz) * sv - rx * sv * 0.45,
            out[1] + sv * 0.35 * ev,
            out[2] + rx * sv - rz * sv * 0.45,
        ]
    }

    /// `suctionVortexStep`: suction around one rotating ring point at step `s`.
    fn suction_vortex_step(&self, position: Vec3, step: u32, out: Vec3) -> Vec3 {
        let [px, py, pz] = position;
        let rc = self.rc();
        let ang = self.time * 1.65 + f64::from(step) * 2.0944 + py * 0.004;
        let ring_r = rc * 0.82;
        let axis = self.axis_xz(py);
        let scx = axis.0 + ang.cos() * ring_r;
        let scz = axis.1 + ang.sin() * ring_r;
        let dx = px - scx;
        let dz = pz - scz;
        let sr = (dx * dx + dz * dz).sqrt() + 0.5;
        self.suction_step(dx, dz, sr, out)
    }
}

/// `smoothWeight t = t*t*(3 - 2*t)`.
fn smooth_weight(t: f64) -> f64 {
    t * t * (3.0 - 2.0 * t)
}

/// `mixV3`: component-wise `blend a b t`, `blend = (1 - t)*a + t*b`.
fn mix_v3(a: Vec3, b: Vec3, t: f64) -> Vec3 {
    [
        (1.0 - t) * a[0] + t * b[0],
        (1.0 - t) * a[1] + t * b[1],
        (1.0 - t) * a[2] + t * b[2],
    ]
}
