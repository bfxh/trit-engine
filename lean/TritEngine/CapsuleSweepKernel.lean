import TritEngine.ObbQueryKernel

/-!
# Capsule-OBB sweep kernel (round 120)

Algebraic skeleton for `sweep_gap_root` in
`crates/trit-world/src/sweep_math.rs`, which finds the first touch of a
vertical capsule (or sphere / capsule pair) swept against a static or oriented
box. For two convex shapes under linear translation the signed gap is convex
along the sweep parameter, so the solver runs a ternary search to bracket the
minimum and then a bisection for the first non-positive sample.

This file records the pure-rational invariants of that algorithm:

* `ternary_order`: the two interior third-points satisfy `lo ≤ a < b ≤ hi`;
* `ternary_chord_bounds`: a convex function at the third-points is bounded by
  the corresponding chord values `(2 f(lo) + f(hi)) / 3` and
  `(f(lo) + 2 f(hi)) / 3` (the inequalities that justify comparing `f(a)` and
  `f(b)` to discard one outer third of a convex objective);
* `ternary_left_width` / `ternary_right_width`: either kept interval has
  exactly two thirds of the previous width, so the ternary loop contracts;
* `bisection_keeps_sign_change`: if `f(lo) > 0` and `f(hi) ≤ 0`, checking the
  midpoint keeps a half-interval whose endpoints still straddle zero, which is
  the bracket invariant of the binary root pass;
* `localDistSq_nonneg`: the integer squared-distance sum from
  `ObbQueryKernel::localDistSq` (capsule segment point vs local box) is
  non-negative; `localDistSq_eq_zero_iff_inside` in `ObbQueryKernel` already
  proves it is zero exactly when the point lies inside the local box.

Not modelled: the Euclidean geometry of capsule/OBB distance, the convexity
proof of that distance under translation, and the exact f64 iteration counts
(covered by Rust unit and cross-layer parity tests).
-/

namespace TritEngine.CapsuleSweepKernel

open TritEngine
open TritEngine.ObbQueryKernel

/-- A function `f` is convex on `[lo, hi]` when every chord lies above the
graph. -/
def IsConvexOn (f : Rat → Rat) (lo hi : Rat) : Prop :=
  ∀ x y u v : Rat, lo ≤ x → x ≤ hi → lo ≤ y → y ≤ hi →
    0 ≤ u → 0 ≤ v → u + v = 1 →
      f (u * x + v * y) ≤ u * f x + v * f y

/-- Left interior third-point. -/
def ternaryA (lo hi : Rat) : Rat := (2 * lo + hi) / 3

/-- Right interior third-point. -/
def ternaryB (lo hi : Rat) : Rat := (lo + 2 * hi) / 3

theorem ternary_order {lo hi : Rat} (h : lo < hi) :
    lo ≤ ternaryA lo hi ∧ ternaryA lo hi < ternaryB lo hi ∧
      ternaryB lo hi ≤ hi := by
  unfold ternaryA ternaryB
  constructor
  · grind
  · constructor <;> grind

/-- Convexity controls the two interior third-point values by their chords. -/
theorem ternary_chord_bounds (f : Rat → Rat) (lo hi : Rat)
    (hconv : IsConvexOn f lo hi) (hlo : lo < hi) :
    f (ternaryA lo hi) ≤ (2 * f lo + f hi) / 3 ∧
      f (ternaryB lo hi) ≤ (f lo + 2 * f hi) / 3 := by
  constructor
  · have h := hconv lo hi (2 / 3) (1 / 3)
      (by grind) (by grind) (by grind) (by grind)
      (by grind) (by grind) (by grind)
    have hleft : (2 / 3 : Rat) * lo + (1 / 3) * hi = (2 * lo + hi) / 3 := by
      grind
    have hright : (2 / 3 : Rat) * f lo + (1 / 3) * f hi =
        (2 * f lo + f hi) / 3 := by grind
    rw [hleft, hright] at h
    unfold ternaryA
    exact h
  · have h := hconv lo hi (1 / 3) (2 / 3)
      (by grind) (by grind) (by grind) (by grind)
      (by grind) (by grind) (by grind)
    have hleft : (1 / 3 : Rat) * lo + (2 / 3) * hi = (lo + 2 * hi) / 3 := by
      grind
    have hright : (1 / 3 : Rat) * f lo + (2 / 3) * f hi =
        (f lo + 2 * f hi) / 3 := by grind
    rw [hleft, hright] at h
    unfold ternaryB
    exact h

/-- The left kept interval `[lo, b]` has two thirds of the original width. -/
theorem ternary_left_width (lo hi : Rat) :
    ternaryB lo hi - lo = 2 * (hi - lo) / 3 := by
  unfold ternaryB
  grind

/-- The right kept interval `[a, hi]` also has two thirds of the width. -/
theorem ternary_right_width (lo hi : Rat) :
    hi - ternaryA lo hi = 2 * (hi - lo) / 3 := by
  unfold ternaryA
  grind

/-- One bisection step keeps a half-interval whose endpoint values still
straddle zero (positive at the left, non-positive at the right). -/
theorem bisection_keeps_sign_change (f : Rat → Rat) (lo hi : Rat)
    (hlo : lo ≤ hi) (hpos : 0 < f lo) (hneg : f hi ≤ 0) :
    let mid := (lo + hi) / 2
    (f mid ≤ 0 ∧ 0 < f lo ∧ f mid ≤ 0 ∧ lo ≤ mid ∧ mid ≤ hi ∧
        mid - lo = (hi - lo) / 2) ∨
    (0 < f mid ∧ 0 < f mid ∧ f hi ≤ 0 ∧ lo ≤ mid ∧ mid ≤ hi ∧
        hi - mid = (hi - lo) / 2) := by
  dsimp only
  by_cases h : f ((lo + hi) / 2) ≤ 0
  · left
    constructor
    · exact h
    · constructor
      · exact hpos
      · constructor
        · exact h
        · constructor
          · grind
          · constructor
            · grind
            · grind
  · right
    constructor
    · grind
    · constructor
      · grind
      · constructor
        · exact hneg
        · constructor
          · grind
          · constructor
            · grind
            · grind

/-- The squared local box distance used by the capsule-OBB gap is
non-negative (its zero set is characterised in `ObbQueryKernel`). -/
theorem localDistSq_nonneg (p h : Vec3) :
    0 ≤ localDistSq p h := by
  unfold localDistSq
  have hx := int_sq_nonneg (axisExcess p.x h.x)
  have hy := int_sq_nonneg (axisExcess p.y h.y)
  have hz := int_sq_nonneg (axisExcess p.z h.z)
  omega

#print axioms ternary_order
#print axioms ternary_chord_bounds
#print axioms ternary_left_width
#print axioms ternary_right_width
#print axioms bisection_keeps_sign_change
#print axioms localDistSq_nonneg

end TritEngine.CapsuleSweepKernel