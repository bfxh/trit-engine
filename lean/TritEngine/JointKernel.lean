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

end TritEngine.JointKernel