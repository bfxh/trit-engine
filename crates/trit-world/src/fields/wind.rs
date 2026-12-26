//! Deterministic integer full wind field: boundary layer, tornado vortex,
//! suction rings and gust turbulence.
//!
//! This is the integer counterpart of [`WindParams::wind_at`] in
//! `crates/trit-physics/src/field.rs` and `windAt` in `lean/TritEngine/NsWind.lean`.
//! Every operation is integer arithmetic in a Q30 fixed-point format (`ONE = 2^30`)
//! with round-half-up on ties and floor division for negative angles, so results
//! are bit-identical on every platform: no floating point and no libm calls.
//!
//! Transcendentals are replaced by deterministic approximations:
//!
//! - `sin` / `cos`: argument reduced modulo `2π` into `[-π/2, π/2]`, then a
//!   degree-13 Taylor series in Q30, clamped to `[-1, 1]`;
//! - `exp(x)` for `x <= 0`: `x / 64`, degree-12 Taylor series, then six squarings;
//!   arguments at or below `-20` underflow to `0`;
//! - `x^0.1` for the boundary-layer profile: a 33-entry monotone Q30 table over
//!   `x ∈ [0.1, 1]` with linear interpolation, always in `(0, 1]`.
//!
//! Parameters are in the world's millimetre / microsecond units. `time_us` is an
//! explicit parameter, exactly like `WindParams::time`: a caller that wants an
//! animated field updates it with [`World::set_field`](crate::World::set_field)
//! (for example through the replay `SetField` command). An invalid field
//! samples as zero.

use super::{round_to_i64, FieldKind};

/// Q30 scale: `1.0` in fixed point.
const ONE: i128 = 1 << 30;
/// Half of [`ONE`], the rounding bias of Q30 multiplications.
const HALF: i128 = 1 << 29;
const PI_Q30: i128 = 3_373_259_426;
const TWO_PI_Q30: i128 = 6_746_518_852;
const HALF_PI_Q30: i128 = 1_686_629_713;

/// Largest allowed magnitude for length and time parameters (mm or µs).
const LIMIT_LEN: i64 = 1_000_000_000_000;
/// Largest allowed speed (mm/s).
const LIMIT_SPEED: i64 = 1_000_000_000;
/// Largest |position| fed into the sampler; far-away bodies saturate to this.
const POS_LIMIT_MM: i64 = 1_000_000_000;

/// Boundary-layer profile table: `round((0.1 + 0.9*i/32)^0.1 * 2^30)` for
/// `i = 0..=32`. Strictly increasing and at most [`ONE`].
const BL_TABLE: [i128; 33] = [
    852_903_448,
    874_305_595,
    891_829_579,
    906_713_482,
    919_677_927,
    931_180_654,
    941_531_203,
    950_949_014,
    959_595_507,
    967_592_997,
    975_036_459,
    982_001_162,
    988_547_804,
    994_726_067,
    1_000_577_150,
    1_006_135_608,
    1_011_430_717,
    1_016_487_506,
    1_021_327_545,
    1_025_969_560,
    1_030_429_914,
    1_034_722_992,
    1_038_861_510,
    1_042_856_764,
    1_046_718_838,
    1_050_456_770,
    1_054_078_696,
    1_057_591_962,
    1_061_003_230,
    1_064_318_556,
    1_067_543_465,
    1_070_683_010,
    1_073_741_824,
];

/// Parameters of the integer full wind model, the authority-layer counterpart
/// of `trit-physics`'s `WindParams` and `NsWind.WindParams`.
///
/// Domain (see [`FieldSpec::is_active`]): `height_mm >= 1000` and at most
/// [`LIMIT_LEN`], other lengths within `±LIMIT_LEN`, speeds in `0..=LIMIT_SPEED`,
/// `wind_dir_micro` a unit vector within `1e-6`, `suction_micro` and
/// `drag_micro_s` in `0..=1_000_000_000`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindField {
    /// Tornado axis x (mm).
    pub center_x_mm: i64,
    /// Tornado axis z (mm).
    pub center_z_mm: i64,
    /// Time (µs); drives axis wander, ring rotation and gust phase.
    pub time_us: i64,
    /// Domain height `h` (mm), `>= 1000`; `h/2` is the vortex depth.
    pub height_mm: i64,
    /// Core radius `rc0` (mm); the effective core is `max(rc0, 4000)`.
    pub core_radius_mm: i64,
    /// Maximum tangential vortex speed (mm/s), `>= 0`.
    pub vortex_max_mm_s: i64,
    /// Maximum updraft (mm/s), `>= 0`.
    pub updraft_max_mm_s: i64,
    /// Ambient boundary-layer wind speed (mm/s), `>= 0`.
    pub ambient_mm_s: i64,
    /// Wind direction `(wdx, wdz)` in the x/z plane, 1e-6 units, unit length.
    pub wind_dir_micro: [i64; 2],
    /// Gust turbulence amplitude (mm/s), `>= 0`.
    pub gust_mm_s: i64,
    /// Suction strength in 1e-6 units, `>= 0`; values `<= 10_000` disable suction.
    pub suction_micro: i64,
    /// Whether the tornado vortex, suction and core updraft are active.
    pub tornado: bool,
    /// Linear drag coefficient toward the wind speed (1e-6 s⁻¹), `0..=1_000_000_000`.
    pub drag_micro_s: i64,
}

impl WindField {
    /// Whether every parameter is inside its documented domain.
    pub fn is_valid(&self) -> bool {
        let len = |v: i64| v.unsigned_abs() <= LIMIT_LEN as u64;
        let speed = |v: i64| (0..=LIMIT_SPEED).contains(&v);
        let dir = i128::from(self.wind_dir_micro[0]);
        let dir_z = i128::from(self.wind_dir_micro[1]);
        let dir_unit = (dir * dir + dir_z * dir_z - 1_000_000_000_000i128).abs() <= 1_000_000
            && dir.abs() <= 1_000_000
            && dir_z.abs() <= 1_000_000;
        len(self.center_x_mm)
            && len(self.center_z_mm)
            && len(self.time_us)
            && self.height_mm >= 1_000
            && len(self.height_mm)
            && len(self.core_radius_mm)
            && speed(self.vortex_max_mm_s)
            && speed(self.updraft_max_mm_s)
            && speed(self.ambient_mm_s)
            && speed(self.gust_mm_s)
            && dir_unit
            && (0..=1_000_000_000).contains(&self.suction_micro)
            && (0..=1_000_000_000).contains(&self.drag_micro_s)
    }

    /// Effective core radius `max(rc0, 4 m)` in millimetres.
    fn rc_mm(&self) -> i64 {
        self.core_radius_mm.max(4_000)
    }

    /// Wind velocity at `position_mm` in mm/s (`windAt` of `NsWind.lean`).
    ///
    /// Returns `[0; 3]` for invalid parameters.
    pub fn wind_at(&self, position_mm: [i64; 3]) -> [i64; 3] {
        if !self.is_valid() {
            return [0; 3];
        }
        let q = self.wind_at_q30(position_mm);
        [from_q30(q[0]), from_q30(q[1]), from_q30(q[2])]
    }

    /// Component bound on x and z (mm/s), `ceil(windBoundX)` in millimetres:
    /// `amb + vmax + kh + amb/5 + 6·sTerm + gust`.
    pub fn wind_bound_x_mm_s(&self) -> i64 {
        let q = to_q30(self.ambient_mm_s)
            + to_q30(self.vortex_max_mm_s)
            + self.kh_q30()
            + mul(to_q30(self.ambient_mm_s), ONE / 5)
            + 6 * self.s_term_q30()
            + to_q30(self.gust_mm_s);
        ceil_q30(q)
    }

    /// Component bound on y (mm/s), `ceil(windBoundY)` in millimetres:
    /// `wmax + amb/5 + 3·sTerm + gust`.
    pub fn wind_bound_y_mm_s(&self) -> i64 {
        let q = to_q30(self.updraft_max_mm_s)
            + mul(to_q30(self.ambient_mm_s), ONE / 5)
            + 3 * self.s_term_q30()
            + to_q30(self.gust_mm_s);
        ceil_q30(q)
    }

    /// `khTerm`: swirl term of the radial speed bound (Q30 mm/s).
    fn kh_q30(&self) -> i128 {
        let half_h = to_q30(self.height_mm / 2);
        let rc = to_q30(self.rc_mm());
        mul(div_q30(to_q30(self.updraft_max_mm_s), half_h.max(1)), rc)
    }

    /// `sTerm`: per-step suction speed bound `0.42 · vmax · suction` (Q30 mm/s).
    fn s_term_q30(&self) -> i128 {
        let suction = self.suction_micro as i128 * ONE / 1_000_000;
        mul(mul(to_q30(self.vortex_max_mm_s), 42 * ONE / 100), suction)
    }

    fn time_q30(&self) -> i128 {
        to_q30(self.time_us)
    }

    fn wind_at_q30(&self, position_mm: [i64; 3]) -> [i128; 3] {
        let pos = [
            to_q30(position_mm[0].clamp(-POS_LIMIT_MM, POS_LIMIT_MM)),
            to_q30(position_mm[1].clamp(-POS_LIMIT_MM, POS_LIMIT_MM)),
            to_q30(position_mm[2].clamp(-POS_LIMIT_MM, POS_LIMIT_MM)),
        ];
        let pre = self.pre_gust_q30(pos);
        // Gust turbulence: the integer twin of `windAt`'s tx/ty/tz.
        let py = position_mm[1].clamp(-POS_LIMIT_MM, POS_LIMIT_MM) as i128;
        let px = position_mm[0].clamp(-POS_LIMIT_MM, POS_LIMIT_MM) as i128;
        let pz = position_mm[2].clamp(-POS_LIMIT_MM, POS_LIMIT_MM) as i128;
        let t = self.time_us as i128;
        // Angles in radians × 2^30 from mm (1e-3 m) and µs (1e-6 s) inputs.
        let a_tx =
            py * 170 * ONE / 1_000_000 + t * 52 * ONE / 10_000_000 + pz * 80 * ONE / 1_000_000;
        let a_tx2 = px * 90 * ONE / 1_000_000 - t * 31 * ONE / 10_000_000;
        let a_ty =
            px * 130 * ONE / 1_000_000 + pz * 110 * ONE / 1_000_000 + t * 44 * ONE / 10_000_000;
        let a_tz =
            py * 150 * ONE / 1_000_000 - t * 47 * ONE / 10_000_000 + px * 70 * ONE / 1_000_000;
        let tx = mul(sin_q30(a_tx), cos_q30(a_tx2));
        let ty = sin_q30(a_ty);
        let tz = cos_q30(a_tz);
        let ga = to_q30(self.gust_mm_s);
        [
            pre[0] + mul(tx, ga),
            pre[1] + mul(mul(ty, 55 * ONE / 100), ga),
            pre[2] + mul(tz, ga),
        ]
    }

    /// `axisXZ`: wandering tornado axis position at height `y` (Q30 mm).
    fn axis_xz_q30(&self, py_q30: i128) -> (i128, i128) {
        let h_q30 = to_q30(self.height_mm);
        let t = self.time_us as i128;
        let denom = to_q30(self.height_mm.max(10_000));
        let yn = py_q30 * 400 * ONE / denom;
        let u = div_q30(py_q30, h_q30).clamp(0, 5 * ONE / 4);
        let bend_factor = ONE - mul(62 * ONE / 100, u);
        let bend = mul(bend_factor, div_q30(h_q30, to_q30(400)));
        let a1 = yn * 11 / 1_000 - t * 85 * ONE / 100_000_000;
        let a2 = yn * 31 / 1_000 + t * 190 * ONE / 100_000_000;
        let a3 = yn * 9 / 1_000 - t * 67 * ONE / 100_000_000;
        let a4 = yn * 27 / 1_000 + t * 145 * ONE / 100_000_000;
        let a5 = t * 11 * ONE / 100_000_000;
        let a6 = t * 83 * ONE / 1_000_000_000;
        let bx = mul(
            bend,
            mul(15 * ONE, sin_q30(a1)) + mul(65 * ONE / 10, sin_q30(a2)),
        );
        let bz = mul(
            bend,
            mul(13 * ONE, cos_q30(a3)) + mul(55 * ONE / 10, cos_q30(a4)),
        );
        let ax = to_q30(self.center_x_mm) + mul(h_q30, mul(35 * ONE / 1_000, sin_q30(a5))) + bx;
        let az = to_q30(self.center_z_mm) + mul(h_q30, mul(22 * ONE / 1_000, cos_q30(a6))) + bz;
        (ax, az)
    }

    /// `wdirOf`: normalised boundary-layer wind direction in the x/z plane.
    fn wind_dir_unit_q30(&self) -> (i128, i128) {
        let dx = self.wind_dir_micro[0] as i128 * ONE / 1_000_000 + ONE / 10_000;
        let dz = self.wind_dir_micro[1] as i128 * ONE / 1_000_000;
        let len = isqrt(dx * dx + dz * dz);
        if len == 0 {
            return (0, 0);
        }
        (dx * ONE / len, dz * ONE / len)
    }

    /// `blFactor`: boundary-layer profile factor in `(0, 1]`.
    fn bl_factor_q30(&self, py_q30: i128) -> i128 {
        let denom = to_q30((self.height_mm / 4).max(10_000));
        let ratio = div_q30(py_q30, denom).clamp(ONE / 10, ONE);
        // Position in `[0, 32]` (Q30) along the 33-entry table.
        let pos = ((ratio - ONE / 10) * 320 / 9).clamp(0, 32 * ONE);
        let idx = (pos >> 30).min(31) as usize;
        let frac = pos - (idx as i128) * ONE;
        let base = BL_TABLE[idx];
        let next = BL_TABLE[idx + 1];
        (base + (next - base) * frac / ONE).clamp(1, ONE)
    }

    /// `boundaryLayerVel` (Q30 mm/s).
    fn boundary_layer_vel_q30(&self, py_q30: i128) -> [i128; 3] {
        let (wx, wz) = self.wind_dir_unit_q30();
        let bl = self.bl_factor_q30(py_q30);
        let amb = to_q30(self.ambient_mm_s);
        [mul(mul(wx, amb), bl), 0, mul(mul(wz, amb), bl)]
    }

    /// `vortexWup` (Q30 mm/s).
    fn vortex_wup_q30(&self, py_q30: i128, r_q30: i128) -> i128 {
        let half_h = to_q30(self.height_mm / 2);
        let u = div_q30(py_q30, half_h.max(1));
        if u <= 0 || u >= 2 * ONE {
            return 0;
        }
        let s = mul(u, 2 * ONE - u);
        let rc = to_q30(self.rc_mm());
        if r_q30 < rc {
            let q = div_q30(r_q30, rc);
            mul(mul(to_q30(self.updraft_max_mm_s), ONE - mul(q, q)), s)
        } else {
            0
        }
    }

    /// `vortexUr` (Q30 mm/s).
    fn vortex_ur_q30(&self, py_q30: i128, r_q30: i128) -> i128 {
        let half_h_mm = self.height_mm / 2;
        let half_h = to_q30(half_h_mm);
        let u = div_q30(py_q30, half_h.max(1));
        if u <= 0 || u >= 2 * ONE {
            return 0;
        }
        let wmax = to_q30(self.updraft_max_mm_s);
        let k = -mul(div_q30(wmax, half_h.max(ONE)), ONE - u);
        let rc = to_q30(self.rc_mm());
        if r_q30 < rc {
            let q = div_q30(r_q30, rc);
            mul(mul(k, r_q30), ONE - mul(HALF, mul(q, q)))
        } else if r_q30 > 0 {
            mul(mul(k, rc), div_q30(rc, 2 * r_q30))
        } else {
            0
        }
    }

    /// `windVortexVel` (Q30 mm/s).
    fn wind_vortex_vel_q30(&self, py_q30: i128, rel_x: i128, rel_z: i128, r: i128) -> [i128; 3] {
        let wmax = to_q30(self.updraft_max_mm_s);
        if r < to_q30(50) {
            return [0, mul(wmax, 3 * ONE / 10), 0];
        }
        let vmax = to_q30(self.vortex_max_mm_s);
        let rc = to_q30(self.rc_mm());
        let vtheta = if r <= rc {
            mul(vmax, div_q30(r, rc))
        } else {
            mul(vmax, div_q30(rc, r))
        };
        let ur = self.vortex_ur_q30(py_q30, r);
        let ux = div_q30(rel_x, r);
        let uz = div_q30(rel_z, r);
        [
            -mul(uz, vtheta) + mul(ux, ur),
            self.vortex_wup_q30(py_q30, r),
            mul(ux, vtheta) + mul(uz, ur),
        ]
    }

    /// `suctionRatio`: radial falloff of the suction strength (dimensionless Q30).
    fn suction_ratio_q30(&self, sr_q30: i128) -> i128 {
        let ring = mul(to_q30(self.rc_mm()), 28 * ONE / 100);
        if ring <= 0 {
            return 0;
        }
        if sr_q30 <= ring {
            div_q30(sr_q30, ring).clamp(0, ONE)
        } else {
            div_q30(ring, sr_q30).clamp(0, ONE)
        }
    }

    /// `suctionEv`: exponential vertical falloff of the suction updraft.
    fn suction_ev_q30(&self, sr_q30: i128) -> i128 {
        let ring = mul(to_q30(self.rc_mm()), 28 * ONE / 100);
        if ring <= 0 {
            return 1;
        }
        let ratio = div_q30(sr_q30, ring);
        let u = mul(ratio, ratio) / 2;
        exp_neg_q30(u)
    }

    /// `suctionStep`: one suction-ring step added to `out`.
    fn suction_step_q30(&self, dx: i128, dz: i128, sr: i128, out: [i128; 3]) -> [i128; 3] {
        let sv = mul(self.s_term_q30(), self.suction_ratio_q30(sr));
        let ev = self.suction_ev_q30(sr);
        let rx = div_q30(dx, sr);
        let rz = div_q30(dz, sr);
        [
            out[0] - mul(rz, sv) - mul(mul(rx, sv), 45 * ONE / 100),
            out[1] + mul(mul(sv, 35 * ONE / 100), ev),
            out[2] + mul(rx, sv) - mul(mul(rz, sv), 45 * ONE / 100),
        ]
    }

    /// `suctionVortexStep`: suction around one rotating ring point at step `s`.
    fn suction_vortex_step_q30(&self, pos: [i128; 3], step: u32, out: [i128; 3]) -> [i128; 3] {
        let rc = to_q30(self.rc_mm());
        let t = self.time_q30();
        let ang =
            t * 165 / 100_000_000 + step as i128 * (20_944 * ONE / 10_000) + pos[1] * 4 / 1_000_000;
        let ring_r = mul(rc, 82 * ONE / 100);
        let (ax, az) = self.axis_xz_q30(pos[1]);
        let scx = ax + mul(cos_q30(ang), ring_r);
        let scz = az + mul(sin_q30(ang), ring_r);
        let dx = pos[0] - scx;
        let dz = pos[2] - scz;
        let sr = isqrt(dx * dx + dz * dz) + to_q30(500);
        self.suction_step_q30(dx, dz, sr, out)
    }

    /// `preGustWind`: boundary layer, then tornado vortex, blend and suction
    /// steps, before the gust turbulence of `windAt`.
    fn pre_gust_q30(&self, pos: [i128; 3]) -> [i128; 3] {
        let (ax, az) = self.axis_xz_q30(pos[1]);
        let rel_x = pos[0] - ax;
        let rel_z = pos[2] - az;
        let r = isqrt(rel_x * rel_x + rel_z * rel_z);
        let base = self.boundary_layer_vel_q30(pos[1]);
        if !self.tornado {
            return base;
        }
        let rc = to_q30(self.rc_mm());
        let lo = mul(rc, 6 * ONE);
        let hi = mul(rc, 115 * ONE / 100);
        let t = clamp_q30(div_q30(r - lo, hi - lo));
        let vw = mul(mul(t, t), 3 * ONE - 2 * t);
        let vort = self.wind_vortex_vel_q30(pos[1], rel_x, rel_z, r);
        let blended = [
            vort[0] + mul(base[0], ONE / 5),
            vort[1] + mul(base[1], ONE / 5),
            vort[2] + mul(base[2], ONE / 5),
        ];
        let mixed = [
            mul(ONE - vw, base[0]) + mul(vw, blended[0]),
            mul(ONE - vw, base[1]) + mul(vw, blended[1]),
            mul(ONE - vw, base[2]) + mul(vw, blended[2]),
        ];
        let suck = self.suction_micro > 10_000
            && r > mul(rc, ONE / 4)
            && r < mul(rc, 12 * ONE / 5)
            && pos[1] < mul(to_q30(self.height_mm), 55 * ONE / 100);
        if suck {
            let s0 = self.suction_vortex_step_q30(pos, 0, mixed);
            let s1 = self.suction_vortex_step_q30(pos, 1, s0);
            self.suction_vortex_step_q30(pos, 2, s1)
        } else {
            mixed
        }
    }

    /// Implicit drag velocity delta over `dt_ns`, reusing the [`FieldKind::WindDrag`]
    /// weight `k·dt / (1 + k·dt)`.
    fn drag_delta(&self, position_mm: [i64; 3], velocity_mm_s: [i64; 3], dt_ns: u64) -> [i64; 3] {
        let wind = self.wind_at(position_mm);
        let num = self.drag_micro_s as f64 * dt_ns as f64;
        let den = 1_000_000_000_000_000.0 + num;
        let weight = num / den;
        if weight <= 0.0 {
            return [0; 3];
        }
        let mut delta = [0i64; 3];
        for axis in 0..3 {
            let gap = (wind[axis] as i128 - velocity_mm_s[axis] as i128) as f64;
            delta[axis] = round_to_i64(gap * weight);
        }
        delta
    }
}

impl FieldKind {
    /// Velocity delta (mm/s) of a [`FieldKind::Wind`] sample.
    pub(super) fn wind_velocity_delta(
        &self,
        position_mm: [i64; 3],
        velocity_mm_s: [i64; 3],
        dt_ns: u64,
    ) -> Option<[i64; 3]> {
        match self {
            FieldKind::Wind(field) => Some(field.drag_delta(position_mm, velocity_mm_s, dt_ns)),
            _ => None,
        }
    }
}

/// Q30 multiply with round-half-up; callers keep magnitudes inside `i128`.
fn mul(a: i128, b: i128) -> i128 {
    (a * b + HALF) >> 30
}

/// Q30 division `a / b` truncated toward zero (`0` when `b == 0`).
fn div_q30(a: i128, b: i128) -> i128 {
    if b == 0 {
        return 0;
    }
    a * ONE / b
}

fn to_q30(value: i64) -> i128 {
    value as i128 * ONE
}

/// Rounds a Q30 value to the nearest integer, half away from zero.
fn from_q30(value: i128) -> i64 {
    let rounded = if value >= 0 {
        (value + HALF) >> 30
    } else {
        -((-value + HALF) >> 30)
    };
    rounded.clamp(i64::MIN as i128, i64::MAX as i128) as i64
}

/// Rounds a Q30 value up to the next integer (toward `+∞`), saturating at `i64`.
fn ceil_q30(value: i128) -> i64 {
    let rounded = (value + ONE - 1) >> 30;
    rounded.clamp(i64::MIN as i128, i64::MAX as i128) as i64
}

fn clamp_q30(value: i128) -> i128 {
    value.clamp(0, ONE)
}

/// Integer square root: the largest `r` with `r * r <= n` (`0` for `n <= 0`).
fn isqrt(n: i128) -> i128 {
    if n <= 0 {
        return 0;
    }
    let bits = 128 - n.leading_zeros() as i32;
    let mut x = 1i128 << ((bits + 1) / 2);
    loop {
        let y = (x + n / x) / 2;
        if y >= x {
            return x;
        }
        x = y;
    }
}

/// Q30 `sin(x)` with `x` in Q30 radians.
fn sin_q30(angle: i128) -> i128 {
    let mut x = angle % TWO_PI_Q30;
    if x > PI_Q30 {
        x -= TWO_PI_Q30;
    }
    if x < -PI_Q30 {
        x += TWO_PI_Q30;
    }
    if x > HALF_PI_Q30 {
        x = PI_Q30 - x;
    } else if x < -HALF_PI_Q30 {
        x = -PI_Q30 - x;
    }
    let x2 = mul(x, x);
    let mut term = x;
    let mut sum = x;
    let mut n: i128 = 1;
    while n <= 6 {
        term = -(term * x2 / (ONE * (2 * n) * (2 * n + 1)));
        sum += term;
        n += 1;
    }
    sum.clamp(-ONE, ONE)
}

/// Q30 `cos(x)` with `x` in Q30 radians.
fn cos_q30(angle: i128) -> i128 {
    sin_q30(angle + HALF_PI_Q30)
}

/// Q30 `exp(-u)` for `u >= 0`: `u / 64` through a degree-12 Taylor series,
/// then six squarings. Arguments at or above `20` underflow to `0`.
fn exp_neg_q30(u: i128) -> i128 {
    if u <= 0 {
        return ONE;
    }
    if u >= 20 * ONE {
        return 0;
    }
    let x = u / 64;
    let mut sum = ONE;
    let mut term = ONE;
    let mut n: i128 = 1;
    while n <= 12 {
        term = -(term * x / (ONE * n));
        sum += term;
        n += 1;
    }
    for _ in 0..6 {
        sum = mul(sum, sum);
    }
    sum.clamp(0, ONE)
}
