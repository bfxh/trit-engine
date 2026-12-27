//! Deterministic integer force fields: point gravity, buoyancy, box interventions and wind drag.
//!
//! Fields are plain data in the world's integer millimetre / millimetre-per-second
//! units. [`World::tick`] samples every active field once per body, in ascending
//! body-id order and then ascending field-id order, and applies the summed
//! velocity delta before the solver step. With no active field the tick is
//! unchanged — the phase is skipped entirely.
//!
//! Sampling is deterministic on every platform: only IEEE-754 `+ − × ÷ sqrt`
//! (correctly rounded) and integer arithmetic are used, never transcendentals.
//! The formulas follow `crates/trit-physics/src/field.rs` and the Lean models
//! in `lean/TritEngine/` (`Gravity.lean`, `FieldKernel.lean`):
//!
//! - [`FieldKind::PointGravity`] — softened Plummer gravity clamped per component;
//! - [`FieldKind::Buoyancy`] — `a_y = -N²·(y - reference_y)` restoring toward the reference height;
//! - [`FieldKind::BoxAccel`] — constant acceleration inside an inclusive box;
//! - [`FieldKind::WindDrag`] — implicit drag toward a wind velocity, the integer
//!   counterpart of `dragStep` in `FieldKernel.lean`;
//! - [`FieldKind::Wind`] — the full boundary-layer + tornado vortex + suction +
//!   gust sampler of `NsWind.lean`, in deterministic Q30 fixed point (see
//!   [`WindField`] and the `wind` submodule).
//!
//! Fields are part of the world state: scene text (`to_scene_text`) writes one
//! `field <id> <zone> <enabled> <kind> ...` record per field and a fourth
//! `next field` number on the `next` line (version 12), so a saved scene,
//! replay seed or checkpoint reloads with the same fields and never reuses a
//! live id. Older version 1-11 text loads; its `storm` records are read the
//! same way, because the header names the oldest schema that can express the
//! file and the record vocabulary is shared.

use crate::types::World;

mod wind;

pub use wind::WindField;

/// A force field stored in a [`World`]: id, owning zone and parameters.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WorldField {
    /// Stable field id inside the world (ascending sampling order).
    pub id: u64,
    /// Zone the field applies to.
    pub zone: u64,
    /// Formula and parameters.
    pub spec: FieldSpec,
}

/// A pure-data force field: on/off flag plus its [`FieldKind`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FieldSpec {
    /// Disabled fields sample as zero and are skipped by [`World::tick`].
    pub enabled: bool,
    /// Formula and parameters.
    pub kind: FieldKind,
}

impl FieldSpec {
    /// An enabled field of `kind`.
    pub fn new(kind: FieldKind) -> Self {
        Self {
            enabled: true,
            kind,
        }
    }

    /// Builder form of [`FieldSpec::enabled`].
    pub fn with_enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    /// Whether the field is enabled and its parameters are in domain.
    pub fn is_active(&self) -> bool {
        self.enabled && self.kind.is_valid()
    }

    /// Velocity delta (mm/s) over `dt_ns` for a body at `position_mm` moving at
    /// `velocity_mm_s`. Returns zero for disabled/invalid fields or `dt_ns == 0`.
    pub fn velocity_delta(
        &self,
        position_mm: [i64; 3],
        velocity_mm_s: [i64; 3],
        dt_ns: u64,
    ) -> [i64; 3] {
        if !self.enabled || dt_ns == 0 || !self.kind.is_valid() {
            return [0; 3];
        }
        self.kind.velocity_delta(position_mm, velocity_mm_s, dt_ns)
    }
}

/// What a [`FieldSpec`] computes for a body.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldKind {
    /// Softened point gravity (Plummer kernel):
    /// `a = GM·rel / (|rel|² + ε²)^{3/2}`, `rel = position - center`.
    ///
    /// Units are millimetres and seconds: `gm_mm3_s2` is `GM` (mm³/s²),
    /// `softening_mm` is `ε > 0`. Each acceleration component is clamped to
    /// `[-max_accel_mm_s2, max_accel_mm_s2]` when `max_accel_mm_s2 > 0`.
    PointGravity {
        /// Field centre (mm).
        center_mm: [i64; 3],
        /// Gravitational parameter `GM` (mm³/s²), `>= 0`.
        gm_mm3_s2: i64,
        /// Softening length `ε` (mm), `> 0`.
        softening_mm: i64,
        /// Per-component acceleration limit (mm/s²); `0` means no clamp.
        max_accel_mm_s2: i64,
    },
    /// Stratified buoyancy around a reference height:
    /// `a_y = -(brunt_n2 · (y - reference_y)) / 10^6`, in mm/s².
    ///
    /// `brunt_n2_micro_s2` is `N² = (g/θ)·∂θ/∂z` in 1e-6 s⁻² (`>= 0`); with a
    /// positive value the vertical acceleration always points back toward
    /// `reference_y_mm`. Each component is clamped to `±max_accel_mm_s2` when
    /// `max_accel_mm_s2 > 0`.
    Buoyancy {
        /// Height where the restoring acceleration is zero (mm).
        reference_y_mm: i64,
        /// Brunt–Väisälä frequency squared `N²` in 1e-6 s⁻², `>= 0`.
        brunt_n2_micro_s2: i64,
        /// Per-component acceleration limit (mm/s²); `0` means no clamp.
        max_accel_mm_s2: i64,
    },
    /// Constant acceleration inside an axis-aligned box `[min_mm, max_mm]`
    /// (boundaries inclusive). A box with `min_mm > max_mm` on any axis
    /// captures nothing.
    BoxAccel {
        /// Minimum corner (mm).
        min_mm: [i64; 3],
        /// Maximum corner (mm).
        max_mm: [i64; 3],
        /// Acceleration inside the box (mm/s²).
        accel_mm_s2: [i64; 3],
    },
    /// Implicit linear wind drag toward `velocity_mm_s`:
    /// `v' = v + (u - v)·s`, `s = k·dt / (1 + k·dt)` with `k = drag_micro_s / 10^6`.
    ///
    /// The integer counterpart of `dragStep` in `lean/TritEngine/FieldKernel.lean`:
    /// the weight `s` lies in `[0, 1]`, so a body never overshoots the wind
    /// velocity.
    WindDrag {
        /// Target wind velocity (mm/s).
        velocity_mm_s: [i64; 3],
        /// Drag coefficient `k` in 1e-6 s⁻¹, `0..=1_000_000_000`.
        drag_micro_s: i64,
    },
    /// Full wind model: boundary layer + tornado vortex + suction rings + gust
    /// turbulence, sampled in deterministic fixed point and dragged toward
    /// implicitly like [`FieldKind::WindDrag`].
    ///
    /// The velocity at `position_mm` is [`WindField::wind_at`]; the per-tick
    /// velocity delta is `(wind - v)·k·dt / (1 + k·dt)` with
    /// `k = drag_micro_s / 10^6`. Disabled or out-of-domain fields sample zero.
    Wind(WindField),
}

impl FieldKind {
    /// Whether every parameter is inside its documented domain.
    pub fn is_valid(&self) -> bool {
        match *self {
            FieldKind::PointGravity {
                gm_mm3_s2,
                softening_mm,
                max_accel_mm_s2,
                ..
            } => gm_mm3_s2 >= 0 && softening_mm > 0 && max_accel_mm_s2 >= 0,
            FieldKind::Buoyancy {
                brunt_n2_micro_s2,
                max_accel_mm_s2,
                ..
            } => brunt_n2_micro_s2 >= 0 && max_accel_mm_s2 >= 0,
            FieldKind::BoxAccel { .. } => true,
            FieldKind::WindDrag { drag_micro_s, .. } => (0..=1_000_000_000).contains(&drag_micro_s),
            FieldKind::Wind(field) => field.is_valid(),
        }
    }

    /// Acceleration (mm/s²) at `position_mm` for the acceleration fields;
    /// `None` for the drag-based fields ([`FieldKind::WindDrag`], [`FieldKind::Wind`]).
    fn accel_mm_s2(&self, position_mm: [i64; 3]) -> Option<[i64; 3]> {
        match *self {
            FieldKind::PointGravity {
                center_mm,
                gm_mm3_s2,
                softening_mm,
                max_accel_mm_s2,
            } => {
                let rel = [
                    position_mm[0] as i128 - center_mm[0] as i128,
                    position_mm[1] as i128 - center_mm[1] as i128,
                    position_mm[2] as i128 - center_mm[2] as i128,
                ];
                let dx = rel[0] as f64;
                let dy = rel[1] as f64;
                let dz = rel[2] as f64;
                let eps = softening_mm as f64;
                let r2 = dx * dx + dy * dy + dz * dz;
                let eps2 = eps * eps;
                let denom = (r2 + eps2) * (r2 + eps2).sqrt();
                let s = if denom > 0.0 && denom.is_finite() {
                    gm_mm3_s2 as f64 / denom
                } else {
                    0.0
                };
                let accel = [
                    round_to_i64(dx * s),
                    round_to_i64(dy * s),
                    round_to_i64(dz * s),
                ];
                Some(clamp_accel(accel, max_accel_mm_s2))
            }
            FieldKind::Buoyancy {
                reference_y_mm,
                brunt_n2_micro_s2,
                max_accel_mm_s2,
            } => {
                let dy = position_mm[1] as i128 - reference_y_mm as i128;
                let ay = -(brunt_n2_micro_s2 as i128 * dy / 1_000_000) as i64;
                Some(clamp_accel([0, ay, 0], max_accel_mm_s2))
            }
            FieldKind::BoxAccel {
                min_mm,
                max_mm,
                accel_mm_s2,
            } => {
                let inside = (0..3).all(|axis| {
                    min_mm[axis] <= max_mm[axis]
                        && position_mm[axis] >= min_mm[axis]
                        && position_mm[axis] <= max_mm[axis]
                });
                Some(if inside { accel_mm_s2 } else { [0; 3] })
            }
            FieldKind::WindDrag { .. } | FieldKind::Wind(_) => None,
        }
    }

    /// Velocity delta (mm/s) over `dt_ns` for one body sample.
    pub fn velocity_delta(
        &self,
        position_mm: [i64; 3],
        velocity_mm_s: [i64; 3],
        dt_ns: u64,
    ) -> [i64; 3] {
        if !self.is_valid() || dt_ns == 0 {
            return [0; 3];
        }
        match *self {
            FieldKind::WindDrag {
                velocity_mm_s: wind,
                drag_micro_s,
            } => {
                let num = drag_micro_s as f64 * dt_ns as f64;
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
            _ => {
                if let Some(delta) = self.wind_velocity_delta(position_mm, velocity_mm_s, dt_ns) {
                    return delta;
                }
                match self.accel_mm_s2(position_mm) {
                    Some(accel) => accel.map(|a| integrate_accel(a, dt_ns)),
                    None => [0; 3],
                }
            }
        }
    }
}

/// Rounds a finite f64 to an i64, saturating at the integer bounds.
fn round_to_i64(value: f64) -> i64 {
    if value.is_nan() {
        return 0;
    }
    let rounded = value.round();
    if rounded >= i64::MAX as f64 {
        i64::MAX
    } else if rounded <= i64::MIN as f64 {
        i64::MIN
    } else {
        rounded as i64
    }
}

/// Clamps each component to `[-max, max]` when `max > 0`.
fn clamp_accel(mut accel: [i64; 3], max: i64) -> [i64; 3] {
    if max > 0 {
        for component in &mut accel {
            *component = (*component).clamp(-max, max);
        }
    }
    accel
}

/// `a · dt` in mm/s, truncated toward zero; saturates at the i64 bounds.
fn integrate_accel(accel_mm_s2: i64, dt_ns: u64) -> i64 {
    let dv = accel_mm_s2 as i128 * dt_ns as i128 / 1_000_000_000;
    dv.clamp(i64::MIN as i128, i64::MAX as i128) as i64
}

impl World {
    /// Adds a field to `zone` and returns its stable id (ascending with each add).
    ///
    /// The zone does not need to exist yet; a field for a missing zone is
    /// simply never sampled.
    pub fn add_field(&mut self, zone: u64, spec: FieldSpec) -> u64 {
        let id = self.next_field;
        self.next_field = self.next_field.saturating_add(1);
        self.fields.push(WorldField { id, zone, spec });
        self.wake_zone(zone);
        id
    }

    /// Replaces an existing field's parameters (including its enabled flag).
    pub fn set_field(&mut self, id: u64, spec: FieldSpec) -> bool {
        let zone = match self.fields.iter_mut().find(|field| field.id == id) {
            Some(field) => {
                field.spec = spec;
                Some(field.zone)
            }
            None => None,
        };
        if let Some(zone) = zone {
            self.wake_zone(zone);
            true
        } else {
            false
        }
    }

    /// Removes a field by id. Remaining ids keep their order and meaning.
    pub fn remove_field(&mut self, id: u64) -> bool {
        let zone = self
            .fields
            .iter()
            .find(|field| field.id == id)
            .map(|field| field.zone);
        let before = self.fields.len();
        self.fields.retain(|field| field.id != id);
        if let Some(zone) = zone {
            self.wake_zone(zone);
        }
        self.fields.len() != before
    }

    /// Removes every field; the next [`World::add_field`] id keeps increasing.
    pub fn clear_fields(&mut self) {
        let zones: Vec<u64> = self.fields.iter().map(|field| field.zone).collect();
        self.fields.clear();
        for zone in zones {
            self.wake_zone(zone);
        }
    }

    /// All fields in ascending id order.
    pub fn fields(&self) -> &[WorldField] {
        &self.fields
    }

    /// Field lookup by id.
    pub fn field(&self, id: u64) -> Option<&WorldField> {
        self.fields.iter().find(|field| field.id == id)
    }

    /// Applies every active field to the bodies of its zone, before the solver step.
    ///
    /// Bodies are visited in ascending id order inside each zone, fields in
    /// ascending id order; deltas are summed in i128 and saturated to i64.
    pub(super) fn apply_fields(&mut self, dt_ns: u64) {
        if dt_ns == 0 || !self.fields.iter().any(|field| field.spec.is_active()) {
            return;
        }
        let mut updates: Vec<(u64, u64, [i64; 3])> = Vec::new();
        for zone in &self.zones {
            let mut specs: Vec<FieldSpec> = Vec::new();
            for field in &self.fields {
                if field.zone == zone.id && field.spec.is_active() {
                    specs.push(field.spec);
                }
            }
            if specs.is_empty() {
                continue;
            }
            let mut ids: Vec<u64> = zone.bodies.iter().map(|body| body.id).collect();
            ids.sort_unstable();
            for id in ids {
                let Some(body) = zone.bodies.iter().find(|body| body.id == id) else {
                    continue;
                };
                if self.sleeping.contains(&(zone.id, id)) {
                    continue;
                }
                let mut total = [0i128; 3];
                for spec in &specs {
                    let delta = spec.velocity_delta(body.center_mm, body.velocity_mm_s, dt_ns);
                    for axis in 0..3 {
                        total[axis] += delta[axis] as i128;
                    }
                }
                if total == [0; 3] {
                    continue;
                }
                let mut next = [0i64; 3];
                for axis in 0..3 {
                    let value = body.velocity_mm_s[axis] as i128 + total[axis];
                    next[axis] = value.clamp(i64::MIN as i128, i64::MAX as i128) as i64;
                }
                updates.push((zone.id, id, next));
            }
        }
        for (zone, id, velocity) in updates {
            if let Some(zone_ref) = self.zones.iter_mut().find(|candidate| candidate.id == zone) {
                if let Some(body) = zone_ref.bodies.iter_mut().find(|body| body.id == id) {
                    body.velocity_mm_s = velocity;
                }
            }
            self.sim.space_mut(zone).set_velocity(id, velocity);
        }
    }
}
