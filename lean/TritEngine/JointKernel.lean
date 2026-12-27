import TritEngine.Gravity
import TritEngine.FieldKernel

/-!
# Integer joint kernel (round 111)

Algebraic skeleton of the authoritative joints in `crates/trit-world/src/joints.rs`.
The Rust layer runs in truncating integer arithmetic; this file models the exact
rational identities the integer code approximates (one truncation per division).

* **Mass-weighted position projection** (used by `Distance` and `Hinge`):
  along the constraint axis, `a` moves by `error · mb/(ma+mb)` and `b` by
  `error · ma/(ma+mb)` (`error = len - rest`).
  - `joint_projection_closes_gap`: the projected gap equals `rest` exactly
    (`joint_hinge_closes_gap` is the `rest = 0` point-to-point case);
  - `joint_projection_com`: the mass-weighted centre of mass `ma·pa + mb·pb`
    does not move;
  - `joint_projection_fixed_a` / `joint_projection_fixed_b`: with one immovable
    body (`mass = 0`, weight 1 on the other side) only the movable body moves
    and the gap still becomes `rest`.
* **Velocity projection**: the relative speed along the axis is removed with
  the same weights, `dv_a = -vn · mb/(ma+mb)`, `dv_b = +vn · ma/(ma+mb)`.
  - `joint_velocity_zero`: the relative velocity along the axis becomes zero;
  - `joint_velocity_momentum`: total linear momentum along the axis is kept.
* **Spring** (`F = k·extension - c·vrel`, `vrel = dot(va - vb, dir)` positive
  when the bodies approach):
  - `spring_zero_at_rest`: at `len = rest` with no relative speed there is no
    impulse;
  - `spring_stretched_pulls_together`: stretched, approaching or at rest with
    `k > 0` gives positive tension (body `a` is pulled along `+dir` toward
    `b`, body `b` along `-dir`);
  - `spring_compressed_pushes_apart`: compressed and separating/at rest gives
    negative tension (bodies pushed apart);
  - `spring_damping_opposes_approach`: at `len = rest`, approaching (`vrel > 0`)
    with damping gives negative tension;
  - `spring_momentum_preserved`: the equal-and-opposite impulses divided by
    each mass leave `ma·va + mb·vb` unchanged.
* **Break threshold and connected-pair filter** (round 121):
  - `jointReducedMass` is symmetric in the two dynamic masses and
    `joint_load_zero_when_static` gives zero load for a static constraint;
  - `exceedsBreak` is the strict `limit < load` test used by
    `joint_exceeds_break`: `break_at_threshold_false` (exactly at the limit
    does not break) and `break_zero_limit_of_pos` (a positive load breaks a
    zero threshold);
  - `pairOrdered` is the canonical `(min, max)` body-pair key;
    `pair_ordered_symmetric` shows the ignored-pair lookup is independent of
    argument order.
* **Hinge axis alignment** (round 123): `error = axis_a × axis_b ≈ θ` and
  each tangent row solves `λ = -(row_speed + β·row)·Q30/k`; the bias is
  `+β·row`, so a positive tilt produces a restoring impulse. Split position
  correction rotates the bodies by `+row·ka/(ka+kb)` and
  `-row·kb/(ka+kb)`.
  - `alignment_bias_nonneg_of_row_nonneg`: a positive tilt row asks for a
    non-negative bias;
  - `alignment_impulse_cancels_row_speed`: the impulse drives the post-solve
    row speed to `-bias`, the restoring direction;
  - `hinge_alignment_split_zeroes_row`: the inverse-inertia weighted shares
    remove the row error exactly in the rational model.
* **Rotated anchors, lever arms, warm start and 180° fallback** (round 124):
  - `rotation2_preserves_norm`: rotating a body-local anchor by a unit 2D
    rotation (`c² + s² = 1`) preserves its squared distance from the centre;
    `anchor_offset_norm_preserved` is the anchor-offset form;
  - `point_effective_mass_zero_lever`: a centre anchor reduces the lever-arm
    effective mass `m·I / (I + m·r_perp²)` to the plain mass `m`;
    `point_effective_mass_pos` and `point_effective_mass_le_linear` show the
    lever arm keeps it positive and never increases it beyond `m`;
  - `pin_inertia_ge_centre`, `pin_inverse_le_centre_inverse` and
    `pin_inverse_positive`: the hinge-pin inertia `I + m·r_perp²` is at least
    the centre inertia, so its inverse (motor/limit impulse-to-spin rate) is
    positive and no larger than the centre-axis rate;
  - `warm_start_accumulates` / `warm_start_zero_identity`: cached point/anchor
    impulses add across ticks and a zero delta leaves the cache untouched;
  - `antiparallel_fallback_uses_half_turn`,
    `antiparallel_bias_nonneg` and `antiparallel_split_zeroes_half_turn`:
    near `dot ≤ −1 + ε` the alignment error is the deterministic half turn
    (`π·t1`), which produces a non-negative restoring bias and is cancelled by
    the inverse-inertia weighted split correction exactly like a regular row.
* **Hinge actuator warm start and limit position projection** (round 125):
  - `limitPositionDelta`: signed angular overshoot outside `[min, max]`
    (`min - angle` below, `max - angle` above, `0` inside);
  - `limit_position_delta_zero_inside`, `lower_limit_position_delta_lands_on_min`
    and `upper_limit_position_delta_lands_on_max`: the signed overshoot leaves
    an in-range angle untouched and lands an out-of-range angle on the stop;
  - `limitShareA` / `limitShareB` and `limit_split_shares_sum`: the two
    inverse-inertia weighted body shares sum to the full signed overshoot;
    `limit_split_lands_on_lower_stop` closes a lower-stop violation exactly,
    with velocities untouched (split position pass);
  - `releaseLimit`, `warm_limit_kept_when_penetrating` and
    `warm_limit_released_when_clear`: a cached one-sided limit impulse is
    replayed only while its stop is still penetrated, so the actuator
    warm-start cache cannot push past a cleared limit.
* **Cumulative hinge angle lift and zero-bias limits** (round 126):
  - `liftAngle` lifts a wrapped reading by whole `2π` turns (`lift_one_turn_shift`,
    `lift_wrap_plus_period`: wrapping by one period is absorbed by one fewer
    counted turn, so the cumulative angle is representation-independent);
    `lift_recovers_reading_one_turn_below` recovers a limit angle beyond `π`
    (e.g. `6.5 − 2π` lifted once is `6.5`), which the wrapped comparison missed;
  - zero-bias limit rows are pure one-sided velocity projections:
    `lower_limit_zero_bias_no_impulse_at_rest` /
    `lower_limit_zero_bias_no_impulse_when_separating` and
    `upper_limit_zero_bias_no_impulse_when_separating` show an already-resting
    or separating body gets no impulse, while
    `lower_limit_zero_bias_stops_approach` / `upper_limit_zero_bias_stops_approach`
    remove the approach to exactly zero spin (no Baumgarte `±bias` leftover);
  - `zero_bias_deep_overshoot_lands_without_velocity`: a body at rest deep past
    a stop receives no velocity impulse, and the round-125 split position pass
    lands the angle exactly on the stop without injecting energy.

`isqrt` exactness, `i128` truncation and saturation are not modelled here; the
Rust tests assert the integer bounds around these identities.
-/

namespace TritEngine.JointKernel

/-- Position of body `a` along the constraint axis after the mass-weighted
projection: `pa + error · mb/(ma+mb)`. -/
def projPosA (pa error ma mb : Rat) : Rat := pa + error * (mb / (ma + mb))

/-- Position of body `b` along the constraint axis: `pb - error · ma/(ma+mb)`. -/
def projPosB (pb error ma mb : Rat) : Rat := pb - error * (ma / (ma + mb))

/-- Velocity of body `a` after removing the relative speed `vn`:
`va - vn · mb/(ma+mb)`. -/
def projVelA (va vn ma mb : Rat) : Rat := va - vn * (mb / (ma + mb))

/-- Velocity of body `b` after removing the relative speed `vn`:
`vb + vn · ma/(ma+mb)`. -/
def projVelB (vb vn ma mb : Rat) : Rat := vb + vn * (ma / (ma + mb))

/-- Spring tension along the anchor line: `k·extension - c·vrel`. -/
def springTension (k c extension vrel : Rat) : Rat := k * extension - c * vrel

/-- The projected gap equals `rest` whenever the unprojected gap is
`rest + error` and `ma + mb ≠ 0`. -/
theorem joint_projection_closes_gap {pa pb rest error ma mb : Rat}
    (hM : ma + mb ≠ 0) (hgap : pb - pa = rest + error) :
    projPosB pb error ma mb - projPosA pa error ma mb = rest := by
  unfold projPosB projPosA
  rw [Rat.div_def]
  have hinv : (ma + mb) * (ma + mb)⁻¹ = 1 := Rat.mul_inv_cancel _ hM
  grind

/-- The mass-weighted centre of mass along the axis is unchanged. -/
theorem joint_projection_com {pa pb error ma mb : Rat} (hM : ma + mb ≠ 0) :
    ma * projPosA pa error ma mb + mb * projPosB pb error ma mb
      = ma * pa + mb * pb := by
  unfold projPosA projPosB
  rw [Rat.div_def]
  have hinv : (ma + mb) * (ma + mb)⁻¹ = 1 := Rat.mul_inv_cancel _ hM
  grind

/-- Hinge (point to point) is the `rest = 0` case: the anchors coincide. -/
theorem joint_hinge_closes_gap {pa pb error ma mb : Rat}
    (hM : ma + mb ≠ 0) (hgap : pb - pa = error) :
    projPosB pb error ma mb - projPosA pa error ma mb = 0 := by
  have h := joint_projection_closes_gap (pa := pa) (pb := pb) (rest := 0)
    (error := error) (ma := ma) (mb := mb) hM (by grind)
  grind

/-- With body `a` immovable the Rust weights are `(wa, wb, den) = (0, 1, 1)`:
body `a` stays put, body `b` becomes `pb - error`, and the gap is `rest`. -/
theorem joint_projection_fixed_a {pa pb rest error : Rat}
    (hgap : pb - pa = rest + error) :
    (pb - error) - pa = rest := by grind

/-- With body `b` immovable the Rust weights are `(wa, wb, den) = (1, 0, 1)`:
body `a` becomes `pa + error`, body `b` stays put, and the gap is `rest`. -/
theorem joint_projection_fixed_b {pa pb rest error : Rat}
    (hgap : pb - pa = rest + error) :
    pb - (pa + error) = rest := by grind

/-- Removing the relative speed along the axis makes the projected relative
speed zero. -/
theorem joint_velocity_zero {va vb ma mb : Rat} (hM : ma + mb ≠ 0) :
    projVelA va (va - vb) ma mb - projVelB vb (va - vb) ma mb = 0 := by
  unfold projVelA projVelB
  rw [Rat.div_def]
  have hinv : (ma + mb) * (ma + mb)⁻¹ = 1 := Rat.mul_inv_cancel _ hM
  grind

/-- Removing the relative speed keeps the total linear momentum along the axis. -/
theorem joint_velocity_momentum {va vb ma mb : Rat} (hM : ma + mb ≠ 0) :
    ma * projVelA va (va - vb) ma mb + mb * projVelB vb (va - vb) ma mb
      = ma * va + mb * vb := by
  unfold projVelA projVelB
  rw [Rat.div_def]
  have hinv : (ma + mb) * (ma + mb)⁻¹ = 1 := Rat.mul_inv_cancel _ hM
  grind

/-- At the rest length with zero relative speed the spring has no tension. -/
theorem spring_zero_at_rest (k c : Rat) : springTension k c 0 0 = 0 := by
  unfold springTension
  grind

/-- Stretched (`rest < len`), with `k > 0`, `c ≥ 0` and not separating
(`vrel ≤ 0`), the tension is positive: `a` is pulled toward `b`. -/
theorem spring_stretched_pulls_together {k c rest len vrel : Rat}
    (hk : 0 < k) (hlen : rest < len) (hc : 0 ≤ c) (hv : vrel ≤ 0) :
    0 < springTension k c (len - rest) vrel := by
  unfold springTension
  have he : 0 < len - rest := TritEngine.Gravity.sub_pos_of_lt hlen
  have hke : 0 < k * (len - rest) := Rat.mul_pos hk he
  have hcv_le : c * vrel ≤ 0 := by
    have hnv : 0 ≤ -vrel := by
      have h := TritEngine.Gravity.neg_le_neg_of_le hv
      simpa using h
    have hprod : 0 ≤ c * (-vrel) := Rat.mul_nonneg hc hnv
    have hneg : -(c * (-vrel)) ≤ 0 := TritEngine.Gravity.neg_nonpos_of_nonneg hprod
    grind
  have hneg : 0 ≤ -(c * vrel) := by
    have h := TritEngine.Gravity.neg_le_neg_of_le hcv_le
    simpa using h
  have hpos := TritEngine.Gravity.pos_of_nonneg_add_pos hke hneg
  grind

/-- Compressed (`len < rest`), with `k > 0`, `c ≥ 0` and not approaching
(`0 ≤ vrel`), the tension is negative: the bodies are pushed apart. -/
theorem spring_compressed_pushes_apart {k c rest len vrel : Rat}
    (hk : 0 < k) (hlen : len < rest) (hc : 0 ≤ c) (hv : 0 ≤ vrel) :
    springTension k c (len - rest) vrel < 0 := by
  unfold springTension
  have hpos : 0 < rest - len := TritEngine.Gravity.sub_pos_of_lt hlen
  have hke : k * (len - rest) < 0 := by
    have hkpos : 0 < k * (rest - len) := Rat.mul_pos hk hpos
    have h := TritEngine.Gravity.neg_of_pos hkpos
    grind
  have hcv : 0 ≤ c * vrel := Rat.mul_nonneg hc hv
  grind

/-- At the rest length, approaching (`vrel > 0`) with damping `c > 0` gives
negative tension: damping pushes the bodies apart. -/
theorem spring_damping_opposes_approach {k c vrel : Rat} (hc : 0 < c) (hv : 0 < vrel) :
    springTension k c 0 vrel < 0 := by
  unfold springTension
  have hcv : 0 < c * vrel := Rat.mul_pos hc hv
  grind

/-- Equal-and-opposite spring impulses divided by each mass change total
momentum by zero: `ma·(I/ma) + mb·(-(I/mb)) = 0`. -/
theorem spring_momentum_preserved {impulse ma mb : Rat} (hma : ma ≠ 0) (hmb : mb ≠ 0) :
    ma * (impulse / ma) + mb * (-(impulse / mb)) = 0 := by
  rw [Rat.div_def, Rat.div_def]
  have ha : ma * ma⁻¹ = 1 := Rat.mul_inv_cancel _ hma
  have hb : mb * mb⁻¹ = 1 := Rat.mul_inv_cancel _ hmb
  grind

/-- Reduced mass of two dynamic bodies along a joint constraint. -/
def jointReducedMass (ma mb : Rat) : Rat := ma * mb / (ma + mb)

/-- Maximum of two rationals as a plain comparison (avoids relying on `max`
simplification lemmas in this toolchain). -/
def maxQ (a b : Rat) : Rat := if a ≤ b then b else a

/-- Joint load for a relative speed `vn`, positional error `error` divided by
step time (`error · nsPerS / dt`) and reduced mass; mirrors the Rust formula
`max(|vn|, |error|·NS_PER_S/dt) · reduced_mass`. -/
def jointLoad (vn error nsPerS dt mass : Rat) : Rat :=
  maxQ vn.abs (error.abs * nsPerS / dt) * mass

/-- A joint breaks when its load is strictly greater than its threshold. -/
def exceedsBreak (load limit : Rat) : Prop := limit < load

/-- The canonical unordered body-pair key used by the connected-pair filter. -/
def pairOrdered (a b : Nat) : Nat × Nat := (min a b, max a b)

theorem reduced_mass_symmetric (ma mb : Rat) :
    jointReducedMass ma mb = jointReducedMass mb ma := by
  unfold jointReducedMass
  grind

theorem joint_load_zero_when_static (nsPerS dt mass : Rat) :
    jointLoad 0 0 nsPerS dt mass = 0 := by
  unfold jointLoad maxQ
  have hzero : (0 : Rat) / dt = 0 := by
    rw [Rat.div_def, Rat.zero_mul]
  simp [hzero]

theorem break_strictly_above_iff {load limit : Rat} :
    exceedsBreak load limit ↔ limit < load := Iff.rfl

theorem break_at_threshold_false (limit : Rat) : ¬ exceedsBreak limit limit := by
  unfold exceedsBreak
  grind

theorem break_zero_limit_of_pos {load : Rat} (h : 0 < load) :
    exceedsBreak load 0 := by
  unfold exceedsBreak
  grind

theorem pair_ordered_symmetric (a b : Nat) :
    pairOrdered a b = pairOrdered b a := by
  unfold pairOrdered
  simp [Nat.min_comm, Nat.max_comm]

/-- Symmetric clamp of a hinge motor impulse to `[-cap, cap]`, mirroring
`i128::clamp(-cap, cap)` in `solve_hinge_actuators`. -/
def clampImpulse (impulse cap : Rat) : Rat :=
  if cap < impulse then cap else if impulse < -cap then -cap else impulse

/-- Relative hinge spin after an angular impulse along the axis: the integer
layer computes `Δω = impulse · k / Q30` where `k` is the scaled inverse
inertia (`angular_axis_inv_scaled`). -/
def applyHingeImpulse (w impulse q30 k : Rat) : Rat := w + impulse * k / q30

/-- Motor impulse that reaches `target_velocity` from relative spin `w`:
`lambda = (target − w) · Q30 / k` before the torque cap in the Rust code. -/
def motorImpulse (target w q30 k : Rat) : Rat := (target - w) * q30 / k

/-- Minimum of two rationals with a plain comparison (avoids relying on `min`
simp lemmas in this toolchain). -/
def minQ (a b : Rat) : Rat := if a ≤ b then a else b

/-- Lower hinge-limit impulse: only pushes the relative angle up
(`max(0, (bias − w) · Q30 / k)`). -/
def lowerLimitImpulse (bias w q30 k : Rat) : Rat :=
  maxQ 0 ((bias - w) * q30 / k)

/-- Upper hinge-limit impulse: only pushes the relative angle down
(`min(0, −(w + bias) · Q30 / k)`). -/
def upperLimitImpulse (bias w q30 k : Rat) : Rat :=
  minQ 0 (-(w + bias) * q30 / k)

/-- Baumgarte limit bias before clamping to the maximum:
`penetration · nsPerSecond / (den · dt_ns · 1000)` in mrad/s. -/
def limitBias (penetration nsPerS dt den maxBias : Rat) : Rat :=
  minQ (penetration * nsPerS / (den * dt * 1000)) maxBias

/-- Remaining break budget for an angular impulse. `limitScaled` is the
threshold in the same scaled unit as the accumulated angular load. -/
def angularBudgetRemaining (limitScaled load : Rat) : Rat :=
  maxQ 0 (limitScaled - load)

/-- An uncapped motor impulse drives the relative hinge spin exactly to its
target (`w + ((target − w)·Q30/k)·k/Q30 = target`). -/
theorem motor_impulse_reaches_target {target w q30 k : Rat}
    (hq : q30 ≠ 0) (hk : k ≠ 0) :
    applyHingeImpulse w (motorImpulse target w q30 k) q30 k = target := by
  unfold applyHingeImpulse motorImpulse
  rw [Rat.div_def, Rat.div_def]
  have hqinv : q30 * q30⁻¹ = 1 := Rat.mul_inv_cancel _ hq
  have hkinv : k * k⁻¹ = 1 := Rat.mul_inv_cancel _ hk
  grind

/-- A motor impulse clamped to `[-cap, cap]` stays inside the torque impulse
budget. -/
theorem clamp_impulse_within_cap {impulse cap : Rat} (hcap : 0 ≤ cap) :
    -cap ≤ clampImpulse impulse cap ∧ clampImpulse impulse cap ≤ cap := by
  unfold clampImpulse
  by_cases h1 : cap < impulse
  · simp [h1]; grind
  · by_cases h2 : impulse < -cap
    · simp [h1, h2]; grind
    · simp [h1, h2]; grind

/-- A motor impulse already inside `[-cap, cap]` is not changed by the clamp. -/
theorem clamp_impulse_eq_self_of_within {impulse cap : Rat}
    (hl : -cap ≤ impulse) (hu : impulse ≤ cap) :
    clampImpulse impulse cap = impulse := by
  unfold clampImpulse
  by_cases h1 : cap < impulse
  · simp [h1]; grind
  · by_cases h2 : impulse < -cap
    · simp [h1, h2]; grind
    · simp [h1, h2]

/-- Equal-and-opposite angular impulses (`a` gets `−I`, `b` gets `+I`)
divided by their inertias preserve total angular momentum along the hinge
axis: `Ia·wa + Ib·wb`. -/
theorem hinge_angular_momentum_preserved {wa wb ia ib impulse : Rat}
    (hia : ia ≠ 0) (hib : ib ≠ 0) :
    ia * (wa - impulse / ia) + ib * (wb + impulse / ib) = ia * wa + ib * wb := by
  rw [Rat.div_def, Rat.div_def]
  have ha : ia * ia⁻¹ = 1 := Rat.mul_inv_cancel _ hia
  have hb : ib * ib⁻¹ = 1 := Rat.mul_inv_cancel _ hib
  grind

/-- A lower hinge-limit impulse is always non-negative (it can only push the
relative angle up, never pull it down). -/
theorem lower_limit_impulse_nonneg (bias w q30 k : Rat) :
    0 ≤ lowerLimitImpulse bias w q30 k := by
  unfold lowerLimitImpulse maxQ
  by_cases h : 0 ≤ (bias - w) * q30 / k
  · simp [h]
  · simp [h]

/-- An upper hinge-limit impulse is always non-positive (it can only push the
relative angle down, never pull it up). -/
theorem upper_limit_impulse_nonpos (bias w q30 k : Rat) :
    upperLimitImpulse bias w q30 k ≤ 0 := by
  unfold upperLimitImpulse minQ
  by_cases h : 0 ≤ -(w + bias) * q30 / k
  · simp [h]
  · simp [h]; grind

/-- With a positive bias, zero relative spin and positive `q30`/`k`, the lower
limit sets the separating spin to `+bias`. -/
theorem lower_limit_sets_separating_spin {bias q30 k : Rat}
    (hb : 0 ≤ bias) (hq : 0 < q30) (hk : 0 < k) :
    applyHingeImpulse 0 (lowerLimitImpulse bias 0 q30 k) q30 k = bias := by
  have hqne : q30 ≠ 0 := by grind
  have hkne : k ≠ 0 := by grind
  have hnonneg : 0 ≤ bias * q30 / k :=
    TritEngine.NsWind.rat_div_nonneg (Rat.mul_nonneg hb (by grind)) hk
  have hx : (bias - 0) * q30 / k = bias * q30 / k := by grind
  unfold lowerLimitImpulse maxQ applyHingeImpulse
  rw [hx, ite_eq_left hnonneg]
  rw [Rat.div_def, Rat.div_def]
  have hqinv : q30 * q30⁻¹ = 1 := Rat.mul_inv_cancel _ hqne
  have hkinv : k * k⁻¹ = 1 := Rat.mul_inv_cancel _ hkne
  grind

/-- With a positive bias, zero relative spin and positive `q30`/`k`, the upper
limit sets the separating spin to `−bias`. -/
theorem upper_limit_sets_separating_spin {bias q30 k : Rat}
    (hb : 0 ≤ bias) (hq : 0 < q30) (hk : 0 < k) :
    applyHingeImpulse 0 (upperLimitImpulse bias 0 q30 k) q30 k = -bias := by
  have hqne : q30 ≠ 0 := by grind
  have hkne : k ≠ 0 := by grind
  have hnonneg : 0 ≤ bias * q30 / k :=
    TritEngine.NsWind.rat_div_nonneg (Rat.mul_nonneg hb (by grind)) hk
  have hxle : -(bias * q30 / k) ≤ 0 := by grind
  have hmin : minQ 0 (-(bias * q30 / k)) = -(bias * q30 / k) := by
    unfold minQ
    by_cases hle : 0 ≤ -(bias * q30 / k)
    · simp [hle]; grind
    · simp [hle]
  have hx : -(0 + bias) * q30 / k = -(bias * q30 / k) := by grind
  unfold upperLimitImpulse applyHingeImpulse
  rw [hx, hmin]
  rw [Rat.div_def, Rat.div_def]
  have hqinv : q30 * q30⁻¹ = 1 := Rat.mul_inv_cancel _ hqne
  have hkinv : k * k⁻¹ = 1 := Rat.mul_inv_cancel _ hkne
  grind

/-- A non-negative Baumgarte penetration, non-negative time scale, positive
denominator/dt and non-negative cap produce a non-negative limit bias. -/
theorem limit_bias_nonneg {penetration nsPerS dt den maxBias : Rat}
    (hpen : 0 ≤ penetration) (hns : 0 ≤ nsPerS) (hden : 0 < den)
    (hdt : 0 < dt) (hmax : 0 ≤ maxBias) :
    0 ≤ limitBias penetration nsPerS dt den maxBias := by
  have h1000 : (0 : Rat) < 1000 := by decide
  have hprod : 0 < den * dt := Rat.mul_pos hden hdt
  have hdenom : 0 < den * dt * 1000 := Rat.mul_pos hprod h1000
  have hfrac : 0 ≤ penetration * nsPerS / (den * dt * 1000) :=
    TritEngine.NsWind.rat_div_nonneg (Rat.mul_nonneg hpen hns) hdenom
  unfold limitBias minQ
  by_cases h : penetration * nsPerS / (den * dt * 1000) ≤ maxBias
  · simp [h, hfrac]
  · simp [h, hmax]

/-- Once the accumulated load reaches the scaled break budget, the remaining
angular-impulse allowance is zero. -/
theorem angular_budget_zero_when_exhausted {budget load : Rat} (h : budget ≤ load) :
    angularBudgetRemaining budget load = 0 := by
  unfold angularBudgetRemaining maxQ
  by_cases hx : 0 ≤ budget - load
  · have hzero : budget - load = 0 := by grind
    simp [hzero]
  · simp [hx]

/-- While the load is below the scaled budget, the remaining angular-impulse
allowance equals `budget − load`. -/
theorem angular_budget_positive_remaining {budget load : Rat}
    (h : 0 ≤ budget - load) :
    angularBudgetRemaining budget load = budget - load := by
  unfold angularBudgetRemaining maxQ
  simp [h]

/-- Symmetric clamp to `[-maxAbs, maxAbs]`. -/
def clampSymmetric (value maxAbs : Rat) : Rat :=
  minQ (maxQ value (-maxAbs)) maxAbs

/-- Hinge alignment Baumgarte bias for one tangent row: `clamp(factor·row)`
with the positive sign fixed in round 123 so a positive tilt row yields a
restoring bias. -/
def alignmentBias (row factor maxBias : Rat) : Rat :=
  clampSymmetric (row * factor) maxBias

/-- Velocity impulse for one hinge axis-alignment row:
`-(rowSpeed + bias)·Q30/k`. -/
def alignmentImpulse (rowSpeed row factor q30 k maxBias : Rat) : Rat :=
  -(rowSpeed + alignmentBias row factor maxBias) * q30 / k

/-- Post-impulse row speed: `rowSpeed + impulse·k/Q30`. -/
def applyAlignmentImpulse (rowSpeed impulse k q30 : Rat) : Rat :=
  rowSpeed + impulse * k / q30

/-- Rotation share applied to body `a` during split position correction:
`+row·ka/(ka+kb)`. -/
def splitShareA (row ka kb : Rat) : Rat := row * ka / (ka + kb)

/-- Rotation share applied to body `b` during split position correction:
`-row·kb/(ka+kb)`. -/
def splitShareB (row ka kb : Rat) : Rat := -row * kb / (ka + kb)

/-- A non-negative tilt row with non-negative bias factor and cap produces a
non-negative alignment bias (hence a positive, restoring impulse direction). -/
theorem alignment_bias_nonneg_of_row_nonneg {row factor maxBias : Rat}
    (hrow : 0 ≤ row) (hfactor : 0 ≤ factor) (hmax : 0 ≤ maxBias) :
    0 ≤ alignmentBias row factor maxBias := by
  have hx_nonneg : 0 ≤ row * factor := by
    have h := Rat.mul_nonneg hfactor hrow
    grind
  have hneg_nonpos : -maxBias ≤ 0 :=
    TritEngine.Gravity.neg_nonpos_of_nonneg hmax
  have hmaxQ : maxQ (row * factor) (-maxBias) = row * factor := by
    unfold maxQ
    by_cases hle : row * factor ≤ -maxBias
    · have hge : -maxBias ≤ row * factor := Rat.le_trans hneg_nonpos hx_nonneg
      have heq : row * factor = -maxBias := Rat.le_antisymm hle hge
      simp [heq]
    · simp [hle]
  unfold alignmentBias clampSymmetric
  rw [hmaxQ]
  unfold minQ
  by_cases hhi : row * factor ≤ maxBias
  · simp [hhi, hx_nonneg]
  · simp [hhi, hmax]

/-- After an uncapped alignment impulse the row speed equals `-bias`, i.e. the
solver asks for the spin that removes the measured tilt. -/
theorem alignment_impulse_cancels_row_speed {rowSpeed row factor q30 k maxBias : Rat}
    (hq : q30 ≠ 0) (hk : k ≠ 0) :
    applyAlignmentImpulse rowSpeed
        (alignmentImpulse rowSpeed row factor q30 k maxBias) k q30
      = -alignmentBias row factor maxBias := by
  unfold applyAlignmentImpulse alignmentImpulse
  rw [Rat.div_def, Rat.div_def]
  have hqinv : q30 * q30⁻¹ = 1 := Rat.mul_inv_cancel _ hq
  have hkinv : k * k⁻¹ = 1 := Rat.mul_inv_cancel _ hk
  grind

/-- Split position correction with inverse-inertia shares removes the row
error exactly: `row + share_b − share_a = 0`. -/
theorem hinge_alignment_split_zeroes_row {row ka kb : Rat}
    (hsum : ka + kb ≠ 0) :
    row + splitShareB row ka kb - splitShareA row ka kb = 0 := by
  unfold splitShareA splitShareB
  rw [Rat.div_def, Rat.div_def]
  have hinv : (ka + kb) * (ka + kb)⁻¹ = 1 := Rat.mul_inv_cancel _ hsum
  grind

/-- Squared perpendicular lever arm `|r|² − (r·u)²`. -/
def perpSq (armSq projSq : Rat) : Rat := armSq - projSq

/-- Effective mass at a point anchor along a constraint axis:
`m·I / (I + m·r_perp²)`, the reciprocal of `1/m + r_perp²/I`. -/
def pointEffectiveMass (m perpSqVal iAxis : Rat) : Rat :=
  m * iAxis / (iAxis + m * perpSqVal)

/-- Hinge-pin inertia about an axis through the anchor:
`I_cm + m·r_perp²` (parallel-axis theorem in the scalar axis model). -/
def pinInertia (iAxis m perpSqVal : Rat) : Rat := iAxis + m * perpSqVal

/-- Scaled inverse pin inertia (`1000 / (I + m·r_perp²)`), the motor/limit
impulse-to-spin rate used by `angular_axis_inv_scaled_at_point`. -/
def pinInv (iAxis m perpSqVal : Rat) : Rat := 1000 / pinInertia iAxis m perpSqVal

/-- Rotate a 2D body-local vector `(x, y)` by a unit rotation `(c, s)`. -/
def rotate2 (c s x y : Rat) : Rat × Rat := (c * x - s * y, s * x + c * y)

/-- Squared Euclidean norm of a 2D vector. -/
def normSq2 (p : Rat × Rat) : Rat := p.1 * p.1 + p.2 * p.2

/-- A unit 2D rotation preserves the squared length of a body-local anchor
offset, so a rotating body carries its anchor at the same radius. -/
theorem rotation2_preserves_norm {c s x y : Rat} (hunit : c * c + s * s = 1) :
    normSq2 (rotate2 c s x y) = x * x + y * y := by
  unfold normSq2 rotate2
  grind

/-- Anchor-offset form of `rotation2_preserves_norm`: the world offset from
the centre keeps the local anchor's length when the body orientation rotates. -/
theorem anchor_offset_norm_preserved {c s ax ay : Rat} (hunit : c * c + s * s = 1) :
    normSq2 (rotate2 c s ax ay) = normSq2 (ax, ay) := by
  unfold normSq2
  exact rotation2_preserves_norm hunit

/-- A non-negative perpendicular squared distance keeps `perpSq` non-negative. -/
theorem lever_perp_sq_nonneg {armSq projSq : Rat} (h : projSq ≤ armSq) :
    0 ≤ perpSq armSq projSq := by
  unfold perpSq
  grind

/-- At a centre anchor (`r_perp = 0`) the lever-arm effective mass equals the
plain body mass. -/
theorem point_effective_mass_zero_lever {m iAxis : Rat} (hi : iAxis ≠ 0) :
    pointEffectiveMass m 0 iAxis = m := by
  unfold pointEffectiveMass
  have hden : iAxis + m * 0 = iAxis := by grind
  rw [hden]
  rw [Rat.div_def, Rat.mul_assoc, Rat.mul_inv_cancel _ hi, Rat.mul_one]

/-- With positive mass and centre inertia and non-negative perpendicular arm,
the lever-arm effective mass is positive. -/
theorem point_effective_mass_pos {m perpSqVal iAxis : Rat}
    (hm : 0 < m) (hi : 0 < iAxis) (hp : 0 ≤ perpSqVal) :
    0 < pointEffectiveMass m perpSqVal iAxis := by
  unfold pointEffectiveMass
  have hnum : 0 < m * iAxis := Rat.mul_pos hm hi
  have hmp : 0 ≤ m * perpSqVal := Rat.mul_nonneg (by grind) hp
  have hden : 0 < iAxis + m * perpSqVal :=
    TritEngine.Gravity.pos_of_nonneg_add_pos hi hmp
  exact TritEngine.NsWind.rat_div_pos hnum hden

/-- A non-zero lever arm never increases effective mass beyond the plain mass:
`m·I / (I + m·r_perp²) ≤ m`. -/
theorem point_effective_mass_le_linear {m perpSqVal iAxis : Rat}
    (hm : 0 < m) (hi : 0 < iAxis) (hp : 0 ≤ perpSqVal) :
    pointEffectiveMass m perpSqVal iAxis ≤ m := by
  unfold pointEffectiveMass
  have hmp : 0 ≤ m * perpSqVal := Rat.mul_nonneg (by grind) hp
  have hden : 0 < iAxis + m * perpSqVal :=
    TritEngine.Gravity.pos_of_nonneg_add_pos hi hmp
  apply TritEngine.NsWind.div_le_of_le_mul hden
  have hmul : m * iAxis ≤ m * iAxis + m * (m * perpSqVal) := by
    have hnonneg : 0 ≤ m * (m * perpSqVal) := Rat.mul_nonneg (by grind) hmp
    grind
  have hdist : m * (iAxis + m * perpSqVal) = m * iAxis + m * (m * perpSqVal) := by
    rw [Rat.mul_add]
  rw [hdist]
  exact hmul

/-- The pin-axis inertia includes the parallel-axis lever-arm term and is at
least the centre-of-mass axis inertia. -/
theorem pin_inertia_ge_centre {iAxis m perpSqVal : Rat}
    (hm : 0 ≤ m) (hp : 0 ≤ perpSqVal) :
    iAxis ≤ pinInertia iAxis m perpSqVal := by
  unfold pinInertia
  have hmp : 0 ≤ m * perpSqVal := Rat.mul_nonneg hm hp
  grind

/-- The motor/limit impulse-to-spin rate about the pin is positive for a
positive centre inertia and non-negative lever-arm term. -/
theorem pin_inverse_positive {iAxis m perpSqVal : Rat}
    (hi : 0 < iAxis) (hm : 0 ≤ m) (hp : 0 ≤ perpSqVal) :
    0 < pinInv iAxis m perpSqVal := by
  unfold pinInv pinInertia
  have hmp : 0 ≤ m * perpSqVal := Rat.mul_nonneg hm hp
  have hden : 0 < iAxis + m * perpSqVal :=
    TritEngine.Gravity.pos_of_nonneg_add_pos hi hmp
  have h1000 : (0 : Rat) < 1000 := by decide
  exact TritEngine.NsWind.rat_div_pos h1000 hden

/-- The pin-axis inverse inertia is no larger than the centre-axis inverse
`1000/I`: the lever arm adds inertia, never removes it. -/
theorem pin_inverse_le_centre_inverse {iAxis m perpSqVal : Rat}
    (hi : 0 < iAxis) (hm : 0 ≤ m) (hp : 0 ≤ perpSqVal) :
    pinInv iAxis m perpSqVal ≤ 1000 / iAxis := by
  unfold pinInv pinInertia
  have hmp : 0 ≤ m * perpSqVal := Rat.mul_nonneg hm hp
  have hden : 0 < iAxis + m * perpSqVal :=
    TritEngine.Gravity.pos_of_nonneg_add_pos hi hmp
  apply TritEngine.NsWind.div_le_of_le_mul hden
  rw [Rat.div_def]
  have hiinv : iAxis * iAxis⁻¹ = 1 := Rat.mul_inv_cancel _ (by grind)
  have hnonneg : 0 ≤ 1000 * m * perpSqVal := by
    have h1 : (0 : Rat) ≤ 1000 * m := Rat.mul_nonneg (by decide) hm
    exact Rat.mul_nonneg h1 hp
  have hcalc : (1000 * iAxis⁻¹) * (iAxis + m * perpSqVal)
      = 1000 + (1000 * m * perpSqVal) * iAxis⁻¹ := by
    rw [Rat.mul_add]
    have hiinv' : iAxis⁻¹ * iAxis = 1 := by rw [Rat.mul_comm]; exact hiinv
    have hfirst : (1000 * iAxis⁻¹) * iAxis = 1000 := by
      rw [Rat.mul_assoc, hiinv', Rat.mul_one]
    rw [hfirst]
    grind
  rw [hcalc]
  have hterm : 0 ≤ (1000 * m * perpSqVal) * iAxis⁻¹ := by
    have hiinv_nonneg : 0 ≤ iAxis⁻¹ := by have h := Rat.inv_pos.mpr hi; grind
    exact Rat.mul_nonneg hnonneg hiinv_nonneg
  grind

/-- Warm-start cache update: the cached impulse plus the new tick's delta. -/
def warmStart (cached delta : Rat) : Rat := cached + delta

/-- Warm-start accumulation is associative over successive ticks. -/
theorem warm_start_accumulates (cached d1 d2 : Rat) :
    warmStart (warmStart cached d1) d2 = cached + (d1 + d2) := by
  unfold warmStart
  grind

/-- A zero warm-start delta leaves the cached impulse unchanged. -/
theorem warm_start_zero_identity (cached : Rat) :
    warmStart cached 0 = cached := by
  unfold warmStart
  grind

/-- Deterministic half-turn magnitude `PI_URAD / 1_000_000`, the Q30 fallback
row used when the hinge axes are anti-parallel. -/
def halfTurn : Rat := 3141593 / 1000000

theorem half_turn_nonneg : 0 ≤ halfTurn := by
  unfold halfTurn
  exact TritEngine.NsWind.rat_div_nonneg (by grind) (by grind)

/-- Error selection with the anti-parallel fallback: near a half turn the
cross product vanishes, so the solver substitutes the deterministic `π·t1`
row; otherwise it uses the regular cross-product angle. -/
def alignmentErrorWithFallback (antiParallel : Prop) [Decidable antiParallel]
    (cross fallback : Rat) : Rat :=
  if antiParallel then fallback else cross

/-- Anti-parallel hinge axes select the deterministic half-turn fallback. -/
theorem antiparallel_fallback_uses_half_turn {anti : Prop} [Decidable anti]
    (h : anti) (crossValue : Rat) :
    alignmentErrorWithFallback anti crossValue halfTurn = halfTurn := by
  unfold alignmentErrorWithFallback
  simp [h]

/-- Non-anti-parallel hinge axes keep the ordinary cross-product row. -/
theorem nonantiparallel_uses_cross {anti : Prop} [Decidable anti]
    (h : ¬ anti) (crossValue : Rat) :
    alignmentErrorWithFallback anti crossValue halfTurn = crossValue := by
  unfold alignmentErrorWithFallback
  simp [h]

/-- A half-turn fallback row produces a non-negative alignment bias for any
non-negative factor and cap. -/
theorem antiparallel_bias_nonneg {factor maxBias : Rat}
    (hf : 0 ≤ factor) (hm : 0 ≤ maxBias) :
    0 ≤ alignmentBias halfTurn factor maxBias :=
  alignment_bias_nonneg_of_row_nonneg half_turn_nonneg hf hm

/-- The split position shares cancel the half-turn fallback row just like any
regular alignment row. -/
theorem antiparallel_split_zeroes_half_turn {ka kb : Rat}
    (hsum : ka + kb ≠ 0) :
    halfTurn + splitShareB halfTurn ka kb - splitShareA halfTurn ka kb = 0 :=
  hinge_alignment_split_zeroes_row (row := halfTurn) hsum

/-- Signed hinge-limit overshoot for split position projection: positive
below the lower stop (`min - angle`), negative above the upper stop
(`max - angle`), zero inside `[min, max]`. -/
def limitPositionDelta (angle min max : Rat) : Rat :=
  if angle < min then min - angle else if max < angle then max - angle else 0

/-- An angle already inside its limits needs no split position correction. -/
theorem limit_position_delta_zero_inside {angle min max : Rat}
    (hlo : min ≤ angle) (hhi : angle ≤ max) :
    limitPositionDelta angle min max = 0 := by
  unfold limitPositionDelta
  have h1 : ¬ angle < min := by grind
  have h2 : ¬ max < angle := by grind
  simp [h1, h2]

/-- Below the lower stop, adding the signed overshoot lands the angle exactly
on `min`. -/
theorem lower_limit_position_delta_lands_on_min {angle min max : Rat}
    (h : angle < min) :
    angle + limitPositionDelta angle min max = min := by
  unfold limitPositionDelta
  simp [h]
  grind

/-- Above the upper stop, adding the (negative) signed overshoot lands the
angle exactly on `max`. -/
theorem upper_limit_position_delta_lands_on_max {angle min max : Rat}
    (hmin : min ≤ max) (h : max < angle) :
    angle + limitPositionDelta angle min max = max := by
  unfold limitPositionDelta
  have h1 : ¬ angle < min := by grind
  simp [h1, h]
  grind

/-- Signed angular overshoot applied to body `a` by the limit split pass
(`-desired·ka/(ka+kb)` about the hinge axis). -/
def limitShareA (desired ka kb : Rat) : Rat := desired * ka / (ka + kb)

/-- Signed angular overshoot applied to body `b` by the limit split pass
(`+desired·kb/(ka+kb)` about the hinge axis). -/
def limitShareB (desired ka kb : Rat) : Rat := desired * kb / (ka + kb)

/-- Inverse-inertia weighted shares of the split limit projection sum to the
full signed overshoot. -/
theorem limit_split_shares_sum {desired ka kb : Rat}
    (hsum : ka + kb ≠ 0) :
    limitShareA desired ka kb + limitShareB desired ka kb = desired := by
  unfold limitShareA limitShareB
  rw [Rat.div_def, Rat.div_def]
  have hinv : (ka + kb) * (ka + kb)⁻¹ = 1 := Rat.mul_inv_cancel _ hsum
  grind

/-- A lower-stop overshoot is closed by the split share sum: the relative
hinge angle lands exactly on `min` without touching velocities. -/
theorem limit_split_lands_on_lower_stop {angle min max ka kb : Rat}
    (h : angle < min) (hsum : ka + kb ≠ 0) :
    angle
      + limitShareA (limitPositionDelta angle min max) ka kb
      + limitShareB (limitPositionDelta angle min max) ka kb = min := by
  unfold limitPositionDelta
  simp [h]
  have hs := limit_split_shares_sum (desired := min - angle) (ka := ka) (kb := kb) hsum
  grind

/-- Warm-started limit impulse retained while its stop is still penetrated. -/
def releaseLimit (penetrating : Prop) [Decidable penetrating] (cached : Rat) : Rat :=
  if penetrating then cached else 0

theorem warm_limit_kept_when_penetrating {penetrating : Prop} [Decidable penetrating]
    (h : penetrating) (cached : Rat) :
    releaseLimit penetrating cached = cached := by
  unfold releaseLimit
  simp [h]

/-- Warm-started limit impulse dropped once the stop is clear, so a stale
one-sided impulse is never replayed outside the limit. -/
theorem warm_limit_released_when_clear {penetrating : Prop} [Decidable penetrating]
    (h : ¬ penetrating) (cached : Rat) :
    releaseLimit penetrating cached = 0 := by
  unfold releaseLimit
  simp [h]

/-! ### Round 126: cumulative hinge angle lift and zero-bias limits -/

/-- Lift a wrapped hinge reading by `turn` whole periods (`2π` in Rust). -/
def liftAngle (wrapped period : Rat) (turn : Int) : Rat :=
  wrapped + (turn : Rat) * period

/-- Adding one whole turn to the lift adds exactly one period. -/
theorem lift_one_turn_shift (wrapped period : Rat) (turn : Int) :
    liftAngle wrapped period (turn + 1) = liftAngle wrapped period turn + period := by
  unfold liftAngle
  push_cast
  grind

/-- Wrapping the reading by one period is absorbed by one fewer counted turn:
the physical cumulative angle is unchanged. -/
theorem lift_wrap_plus_period (wrapped period : Rat) (turn : Int) :
    liftAngle (wrapped + period) period turn = liftAngle wrapped period (turn + 1) := by
  rw [lift_one_turn_shift]
  unfold liftAngle
  grind

/-- A reading wrapped below the lower stop (`target - period`) lifted by one
turn recovers the true cumulative angle inside limits beyond `π`. -/
theorem lift_recovers_reading_one_turn_below {target period : Rat} :
    liftAngle (target - period) period 1 = target := by
  unfold liftAngle
  push_cast
  grind

/-- With zero bias, the lower limit impulse at rest is zero: position error
never creates a velocity. -/
theorem lower_limit_zero_bias_no_impulse_at_rest (q30 k : Rat) :
    lowerLimitImpulse 0 0 q30 k = 0 := by
  unfold lowerLimitImpulse maxQ
  have hz : (0 - 0) * q30 / k = 0 := by
    rw [Rat.div_def]
    grind
  rw [hz]
  simp

/-- With zero bias and the relative spin already separating (`0 ≤ w`), the
lower stop applies no impulse. -/
theorem lower_limit_zero_bias_no_impulse_when_separating {w q30 k : Rat}
    (hw : 0 ≤ w) (hq : 0 < q30) (hk : 0 < k) :
    lowerLimitImpulse 0 w q30 k = 0 := by
  have hneg : (-w) * q30 ≤ 0 :=
    TritEngine.Gravity.mul_nonpos_of_nonpos_pos (by grind) hq
  have hle : (-w) * q30 / k ≤ 0 := by
    rw [Rat.div_def]
    exact TritEngine.Gravity.mul_nonpos_of_nonpos_pos hneg (Rat.inv_pos.mpr hk)
  have hx : (0 - w) * q30 / k = (-w) * q30 / k := by grind
  unfold lowerLimitImpulse maxQ
  rw [hx]
  by_cases h0 : (0 : Rat) ≤ (-w) * q30 / k
  · have hz : (-w) * q30 / k = 0 := by grind
    simp [hz]
  · simp [h0]

/-- With zero bias and approaching the lower stop (`w ≤ 0`), the velocity
inequality removes the approach and leaves zero relative spin — no bias term
adds a separating velocity. -/
theorem lower_limit_zero_bias_stops_approach {w q30 k : Rat}
    (hw : w ≤ 0) (hq : 0 < q30) (hk : 0 < k) :
    applyHingeImpulse w (lowerLimitImpulse 0 w q30 k) q30 k = 0 := by
  have hqne : q30 ≠ 0 := by grind
  have hkne : k ≠ 0 := by grind
  have hnonneg : 0 ≤ (-w) * q30 / k :=
    TritEngine.NsWind.rat_div_nonneg (Rat.mul_nonneg (by grind) (by grind)) hk
  have hx : (0 - w) * q30 / k = (-w) * q30 / k := by grind
  unfold lowerLimitImpulse maxQ applyHingeImpulse
  rw [hx, ite_eq_left hnonneg]
  rw [Rat.div_def, Rat.div_def]
  have hqinv : q30 * q30⁻¹ = 1 := Rat.mul_inv_cancel _ hqne
  have hkinv : k * k⁻¹ = 1 := Rat.mul_inv_cancel _ hkne
  grind

/-- With zero bias and the relative spin already separating (`w ≤ 0`), the
upper stop applies no impulse. -/
theorem upper_limit_zero_bias_no_impulse_when_separating {w q30 k : Rat}
    (hw : w ≤ 0) (hq : 0 < q30) (hk : 0 < k) :
    upperLimitImpulse 0 w q30 k = 0 := by
  have hnonneg : 0 ≤ (-w) * q30 / k :=
    TritEngine.NsWind.rat_div_nonneg (Rat.mul_nonneg (by grind) (by grind)) hk
  have hx : -(w + 0) * q30 / k = (-w) * q30 / k := by grind
  unfold upperLimitImpulse minQ
  rw [hx]
  simp [hnonneg]

/-- With zero bias and approaching the upper stop (`0 ≤ w`), the velocity
inequality removes the approach and leaves zero relative spin. -/
theorem upper_limit_zero_bias_stops_approach {w q30 k : Rat}
    (hw : 0 ≤ w) (hq : 0 < q30) (hk : 0 < k) :
    applyHingeImpulse w (upperLimitImpulse 0 w q30 k) q30 k = 0 := by
  have hqne : q30 ≠ 0 := by grind
  have hkne : k ≠ 0 := by grind
  have hnonneg : 0 ≤ w * q30 / k :=
    TritEngine.NsWind.rat_div_nonneg (Rat.mul_nonneg hw (by grind)) hk
  have hle : -(w * q30 / k) ≤ 0 := by grind
  have hmin : minQ 0 (-(w * q30 / k)) = -(w * q30 / k) := by
    unfold minQ
    by_cases hle0 : 0 ≤ -(w * q30 / k)
    · simp [hle0]; grind
    · simp [hle0]
  have hx : -(w + 0) * q30 / k = -(w * q30 / k) := by grind
  unfold upperLimitImpulse applyHingeImpulse
  rw [hx, hmin]
  rw [Rat.div_def, Rat.div_def]
  have hqinv : q30 * q30⁻¹ = 1 := Rat.mul_inv_cancel _ hqne
  have hkinv : k * k⁻¹ = 1 := Rat.mul_inv_cancel _ hkne
  grind

/-- Zero-bias limit pair: a body at rest deep past the lower stop gets no
velocity impulse, and the split position pass lands the angle exactly on the
stop without injecting energy. -/
theorem zero_bias_deep_overshoot_lands_without_velocity {angle min max q30 k : Rat}
    (h : angle < min) :
    applyHingeImpulse 0 (lowerLimitImpulse 0 0 q30 k) q30 k = 0 ∧
      angle + limitPositionDelta angle min max = min := by
  refine ⟨?_, lower_limit_position_delta_lands_on_min h⟩
  rw [lower_limit_zero_bias_no_impulse_at_rest]
  unfold applyHingeImpulse
  simp [Rat.div_def]
  grind

#print axioms lift_one_turn_shift
#print axioms lift_wrap_plus_period
#print axioms lift_recovers_reading_one_turn_below
#print axioms lower_limit_zero_bias_no_impulse_at_rest
#print axioms lower_limit_zero_bias_no_impulse_when_separating
#print axioms lower_limit_zero_bias_stops_approach
#print axioms upper_limit_zero_bias_no_impulse_when_separating
#print axioms upper_limit_zero_bias_stops_approach
#print axioms zero_bias_deep_overshoot_lands_without_velocity
#print axioms joint_projection_closes_gap
#print axioms joint_projection_com
#print axioms joint_hinge_closes_gap
#print axioms joint_projection_fixed_a
#print axioms joint_projection_fixed_b
#print axioms joint_velocity_zero
#print axioms joint_velocity_momentum
#print axioms spring_zero_at_rest
#print axioms spring_stretched_pulls_together
#print axioms spring_compressed_pushes_apart
#print axioms spring_damping_opposes_approach
#print axioms spring_momentum_preserved
#print axioms reduced_mass_symmetric
#print axioms joint_load_zero_when_static
#print axioms break_strictly_above_iff
#print axioms break_at_threshold_false
#print axioms break_zero_limit_of_pos
#print axioms pair_ordered_symmetric
#print axioms motor_impulse_reaches_target
#print axioms clamp_impulse_within_cap
#print axioms clamp_impulse_eq_self_of_within
#print axioms hinge_angular_momentum_preserved
#print axioms lower_limit_impulse_nonneg
#print axioms upper_limit_impulse_nonpos
#print axioms lower_limit_sets_separating_spin
#print axioms upper_limit_sets_separating_spin
#print axioms limit_bias_nonneg
#print axioms angular_budget_zero_when_exhausted
#print axioms angular_budget_positive_remaining
#print axioms alignment_bias_nonneg_of_row_nonneg
#print axioms alignment_impulse_cancels_row_speed
#print axioms hinge_alignment_split_zeroes_row
#print axioms rotation2_preserves_norm
#print axioms anchor_offset_norm_preserved
#print axioms lever_perp_sq_nonneg
#print axioms point_effective_mass_zero_lever
#print axioms point_effective_mass_pos
#print axioms point_effective_mass_le_linear
#print axioms pin_inertia_ge_centre
#print axioms pin_inverse_positive
#print axioms pin_inverse_le_centre_inverse
#print axioms warm_start_accumulates
#print axioms warm_start_zero_identity
#print axioms half_turn_nonneg
#print axioms antiparallel_fallback_uses_half_turn
#print axioms nonantiparallel_uses_cross
#print axioms antiparallel_bias_nonneg
#print axioms antiparallel_split_zeroes_half_turn
#print axioms limit_position_delta_zero_inside
#print axioms lower_limit_position_delta_lands_on_min
#print axioms upper_limit_position_delta_lands_on_max
#print axioms limit_split_shares_sum
#print axioms limit_split_lands_on_lower_stop
#print axioms warm_limit_kept_when_penetrating
#print axioms warm_limit_released_when_clear

end TritEngine.JointKernel