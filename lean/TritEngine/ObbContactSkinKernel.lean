import TritEngine.Basic

/-!
# OBB contact skin and edge-span clipping kernel (round 129)

Rational skeleton for the contact-skin and edge-edge changes in
`crates/trit-world/src/obb.rs`:

* **Skin monotonicity** (`contact_skin_admits`): a pair whose separation is
  admitted by a smaller skin is also admitted by any larger skin. This is the
  order fact behind `skin_mm = 2` keeping a rounded-up sub-millimetre gap
  contact alive instead of dropping the pair on the next tick.
* **Clamped projection span** (`spanLo`, `spanHi`): when two near-parallel
  edge segments are projected onto one axis of length `L`, clipping both
  projections to `[0, L]` yields endpoints inside the finite segment
  (`span_bounds`). The Rust solver uses the same clamp for its two-point
  edge-edge contact span, and falls back to the single closest endpoint pair
  when the clipped interval is empty.

Not modelled: integer unit-vector normalisation rounding, the relative
`10^-6` near-parallel threshold, `i128` division truncation and coordinate
rounding to whole millimetres (covered by Rust unit tests and `trit-bridge`
parity).
-/

namespace TritEngine.ObbContactSkinKernel

open TritEngine

/-- A gap is a skin contact when its separation does not exceed the skin. -/
def admitted (separation skin : Rat) : Prop := separation ≤ skin

/-- A separation admitted by a smaller non-negative skin is admitted by any
larger skin. -/
theorem contact_skin_admits {separation skinSmall skinLarge : Rat}
    (hadmitted : admitted separation skinSmall) (horder : skinSmall ≤ skinLarge) :
    admitted separation skinLarge := by
  unfold admitted at *
  grind

/-- Lower endpoint of a projected span clipped to `[0, L]`. -/
def spanLo (length a b : Rat) : Rat :=
  max 0 (min length (min a b))

/-- Upper endpoint of a projected span clipped to `[0, L]`. -/
def spanHi (length a b : Rat) : Rat :=
  min length (max 0 (max a b))

/-- Clipped projection endpoints stay inside the finite segment `[0, L]`. -/
theorem span_bounds {length a b : Rat} (hlength : 0 ≤ length) :
    0 ≤ spanLo length a b ∧ spanLo length a b ≤ length ∧
      0 ≤ spanHi length a b ∧ spanHi length a b ≤ length := by
  unfold spanLo spanHi
  grind

/-- The clipped span endpoints are ordered: the lower projection never
exceeds the upper projection. The Rust solver emits a two-point edge manifold
only when the clipped endpoints are distinct (`hi > lo`). -/
theorem span_lo_le_hi {length a b : Rat} (hlength : 0 ≤ length) :
    spanLo length a b ≤ spanHi length a b := by
  unfold spanLo spanHi
  grind

#check @contact_skin_admits
#check @span_bounds
#check @span_lo_le_hi
#print axioms contact_skin_admits
#print axioms span_bounds
#print axioms span_lo_le_hi

end TritEngine.ObbContactSkinKernel