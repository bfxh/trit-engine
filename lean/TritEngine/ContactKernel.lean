import TritEngine.Gravity
import TritEngine.JointKernel

/-!
# Contact solver kernel (round 113)

Algebraic skeleton of the `f64` contact solver in
`crates/trit-physics/src/world/solver.rs`, modelled over the exact rationals.

* **Split-impulse position pass** (`solve_contact_positions`): a contact with
  penetration `pen` above the slop is pushed by `correction · (pen - slop)`
  leaving `slop` untouched. Inverse masses `ia`, `ib` split the impulse
  `lambda = excess · correction / (ia + ib)`, body `a` moves by `-lambda · ia`
  and body `b` by `+lambda · ib`.
  - `split_push_lands_at_slop`: for `0 ≤ c ≤ 1` the new penetration lies in
    `[slop, pen]` — the push never overshoots past `slop` and never deepens;
  - `split_push_zero_at_slop`: `pen = slop` produces no push;
  - `split_push_com`: the mass-weighted centre `xa/ia + xb/ib` is unchanged;
  - `split_push_fixed_a`: with `ia = 0` body `a` stays put and `b` moves by
    exactly `excess · correction` (same for `b` fixed, symmetrically).
* **Velocity solver** (`solve_manifold` / `warm_start_manifolds`):
  - `normal_impulse_nonneg` / `normal_impulse_positive`: the accumulated
    normal impulse after `max(0, old + lambda)` is non-negative, and equals
    `old + lambda` whenever that is already non-negative;
  - `warm_tangent_within_cone`: replayed friction impulse clamped to
    `[-μ·jn, μ·jn]` stays inside the Coulomb cone;
  - `restitution_bias_nonneg`: a contact approaching faster than the
    threshold gets a non-negative separating bias `-e·vn0`.
-/

namespace TritEngine.ContactKernel

/-- Penetration left after the split-impulse push: `pen - c·(pen - slop)`. -/
def pushedPenetration (pen correction slop : Rat) : Rat :=
  pen - correction * (pen - slop)

/-- Normal impulse of one position-pass push: `excess · correction / (ia + ib)`
where `ia`, `ib` are the inverse masses along the normal. -/
def splitLambda (excess correction ia ib : Rat) : Rat :=
  excess * correction / (ia + ib)

/-- Position of body `a` after the push: `xa - lambda · ia`. -/
def splitPushA (xa lambda ia : Rat) : Rat := xa - lambda * ia

/-- Position of body `b` after the push: `xb + lambda · ib`. -/
def splitPushB (xb lambda ib : Rat) : Rat := xb + lambda * ib

/-- Friction impulse after clamping to the Coulomb cone `[-bound, bound]`. -/
def clampCone (bound x : Rat) : Rat := min bound (max (-bound) x)

/-- For `0 ≤ c ≤ 1`, the pushed penetration stays between `slop` and the
original penetration: no overshoot past the slop and no deepening. -/
theorem split_push_lands_at_slop {pen correction slop : Rat}
    (hc0 : 0 ≤ correction) (hc1 : correction ≤ 1) (hpen : slop ≤ pen) :
    slop ≤ pushedPenetration pen correction slop ∧
      pushedPenetration pen correction slop ≤ pen := by
  have hd : 0 ≤ pen - slop := by grind
  have h1c : 0 ≤ 1 - correction := by grind
  have hprod : 0 ≤ (1 - correction) * (pen - slop) := Rat.mul_nonneg h1c hd
  have hpush : 0 ≤ correction * (pen - slop) := Rat.mul_nonneg hc0 hd
  unfold pushedPenetration
  constructor <;> grind

/-- At the slop (`pen = slop`) the push is zero: the contact stays put. -/
theorem split_push_zero_at_slop (correction slop : Rat) :
    pushedPenetration slop correction slop = slop := by
  unfold pushedPenetration
  grind

/-- The push conserves the mass-weighted centre: with masses `1/ia`, `1/ib`
the weighted positions `xa/ia + xb/ib` are unchanged. -/
theorem split_push_com {xa xb lambda ia ib : Rat} (hia : ia ≠ 0) (hib : ib ≠ 0) :
    (1 / ia) * splitPushA xa lambda ia + (1 / ib) * splitPushB xb lambda ib
      = xa / ia + xb / ib := by
  unfold splitPushA splitPushB
  rw [Rat.div_def, Rat.div_def, Rat.div_def, Rat.div_def]
  have ha : ia * ia⁻¹ = 1 := Rat.mul_inv_cancel _ hia
  have hb : ib * ib⁻¹ = 1 := Rat.mul_inv_cancel _ hib
  grind

/-- With body `a` immovable (`ia = 0`) body `a` stays put and body `b`
moves by exactly `excess · correction`. -/
theorem split_push_fixed_a {xa xb excess correction ib : Rat} (hib : ib ≠ 0) :
    splitPushA xa (splitLambda excess correction 0 ib) 0 = xa ∧
      splitPushB xb (splitLambda excess correction 0 ib) ib
        = xb + excess * correction := by
  unfold splitPushA splitPushB splitLambda
  rw [Rat.div_def]
  have hb : ib * ib⁻¹ = 1 := Rat.mul_inv_cancel _ hib
  constructor <;> grind

/-- Mirror of `split_push_fixed_a`: with body `b` immovable (`ib = 0`) body
`b` stays put and body `a` moves by `excess · correction`. -/
theorem split_push_fixed_b {xa xb excess correction ia : Rat} (hia : ia ≠ 0) :
    splitPushA xa (splitLambda excess correction ia 0) ia
        = xa - excess * correction ∧
      splitPushB xb (splitLambda excess correction ia 0) 0 = xb := by
  unfold splitPushA splitPushB splitLambda
  rw [Rat.div_def]
  have ha : ia * ia⁻¹ = 1 := Rat.mul_inv_cancel _ hia
  constructor <;> grind

/-- The accumulated normal impulse after `max(0, old + lambda)` is never
negative. -/
theorem normal_impulse_nonneg (old lambda : Rat) :
    0 ≤ max 0 (old + lambda) := by
  grind

/-- When `old + lambda` is already non-negative the clamp keeps it exactly. -/
theorem normal_impulse_positive (old lambda : Rat) (h : 0 ≤ old + lambda) :
    max 0 (old + lambda) = old + lambda := by
  grind

/-- A replayed friction impulse clamped to `[-bound, bound]` stays inside the
Coulomb cone. -/
theorem warm_tangent_within_cone {bound x : Rat} (hb : 0 ≤ bound) :
    -bound ≤ clampCone bound x ∧ clampCone bound x ≤ bound := by
  unfold clampCone
  grind

/-- An impact closing faster than the restitution threshold gets a
non-negative separating bias `-e·vn0`. -/
theorem restitution_bias_nonneg {restitution vn0 : Rat}
    (he : 0 ≤ restitution) (hv : vn0 < 0) :
    0 ≤ -restitution * vn0 := by
  have hnv : 0 ≤ -vn0 := by grind
  have hprod : 0 ≤ restitution * (-vn0) := Rat.mul_nonneg he hnv
  grind

#print axioms split_push_lands_at_slop
#print axioms split_push_zero_at_slop
#print axioms split_push_com
#print axioms split_push_fixed_a
#print axioms split_push_fixed_b
#print axioms normal_impulse_nonneg
#print axioms normal_impulse_positive
#print axioms warm_tangent_within_cone
#print axioms restitution_bias_nonneg

end TritEngine.ContactKernel