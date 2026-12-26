import TritEngine.Basic

/-!
Fixed-point rounding and integer-range lemmas backing the kernel hardening
(round 105):

* `roundToMm` models the `(sum + 128) / 256` branch of
  `FrameGraph::world_transform` and `render_relative` — 8 fractional bits,
  rounding half away from zero.
* Rounding the fixed-point accumulator once moves it by at most half a
  millimetre (128 units of 1/256 mm).
* Whole-millimetre inputs survive rounding exactly, and away from exact ties
  adding a whole millimetre commutes with rounding.
* Round-half-away-from-zero is *not* translation invariant at exact ties:
  `+0.5 mm` rounds to `+1 mm` while `-0.5 mm` rounds to `-1 mm`; that is one
  more reason the kernel rounds the unrounded fixed-point accumulator once.
* Rounding at every level is *not* the same as rounding once: two
  half-millimetre halves rounded separately add up to 2 mm, rounded together
  they are 1 mm.  That one-millimetre gap is exactly the drift the old
  `compose`-per-level path produced.
* The `round_to_i64` range check accepts `[-2^63, 2^63)`; the value
  `i64::MAX as f64` rounds up to (`2^63`) is rejected instead of saturating.
-/

namespace TritEngine

/-- Fixed-point scale used by `FrameGraph::world_transform`: 8 fractional
bits, so one millimetre is 256 units. -/
def SUB_MM_SCALE : Int := 256

/-- Half a millimetre in fixed-point units. -/
def SUB_MM_HALF : Int := 128

/-- Round fixed-point units to whole millimetres, half away from zero. -/
def roundToMm (u : Int) : Int :=
  if 0 ≤ u then (u + SUB_MM_HALF) / SUB_MM_SCALE
  else -((-u + SUB_MM_HALF) / SUB_MM_SCALE)

/-- One rounding of a fixed-point accumulator moves it by at most half a
millimetre (128 units of 1/256 mm). -/
theorem roundToMm_error_le_half (u : Int) :
    -SUB_MM_HALF ≤ SUB_MM_SCALE * roundToMm u - u ∧
      SUB_MM_SCALE * roundToMm u - u ≤ SUB_MM_HALF := by
  unfold roundToMm SUB_MM_SCALE SUB_MM_HALF
  split <;> omega

/-- Whole-millimetre inputs survive rounding exactly: a translation-only
chain accumulated in fixed point and rounded once has no drift. -/
theorem roundToMm_exact_whole_mm (m : Int) :
    roundToMm (SUB_MM_SCALE * m) = m := by
  unfold roundToMm SUB_MM_SCALE SUB_MM_HALF
  by_cases h : 0 ≤ 256 * m
  · simp [h]
    omega
  · simp [h]
    omega

/-- A fixed-point value strictly within half a millimetre of a whole
millimetre `m` rounds to `m`: away from the exact ties (where round-half-away
is not translation invariant) adding whole millimetres commutes with rounding.
This is the formal core of "whole-millimetre contributions survive the single
rounding exactly". -/
theorem roundToMm_whole_add_small (m r : Int)
    (h1 : -SUB_MM_HALF < r) (h2 : r < SUB_MM_HALF) :
    roundToMm (SUB_MM_SCALE * m + r) = m := by
  simp only [SUB_MM_HALF] at h1 h2
  have hpos : (SUB_MM_SCALE * m + r + SUB_MM_HALF) / SUB_MM_SCALE
      = (r + SUB_MM_HALF) / SUB_MM_SCALE + m := by
    have h : SUB_MM_SCALE * m + r + SUB_MM_HALF =
        (r + SUB_MM_HALF) + m * SUB_MM_SCALE := by
      unfold SUB_MM_SCALE SUB_MM_HALF; omega
    rw [h]
    exact Int.add_mul_ediv_right _ m (by unfold SUB_MM_SCALE; decide)
  have hneg : (-(SUB_MM_SCALE * m + r) + SUB_MM_HALF) / SUB_MM_SCALE
      = (-r + SUB_MM_HALF) / SUB_MM_SCALE + (-m) := by
    have h : -(SUB_MM_SCALE * m + r) + SUB_MM_HALF =
        (-r + SUB_MM_HALF) + (-m) * SUB_MM_SCALE := by
      unfold SUB_MM_SCALE SUB_MM_HALF; omega
    rw [h]
    exact Int.add_mul_ediv_right _ (-m) (by unfold SUB_MM_SCALE; decide)
  have hz1 : (r + SUB_MM_HALF) / SUB_MM_SCALE = 0 := by
    apply Int.ediv_eq_zero_of_lt
    · unfold SUB_MM_HALF; omega
    · unfold SUB_MM_SCALE SUB_MM_HALF; omega
  have hz2 : (-r + SUB_MM_HALF) / SUB_MM_SCALE = 0 := by
    apply Int.ediv_eq_zero_of_lt
    · unfold SUB_MM_HALF; omega
    · unfold SUB_MM_SCALE SUB_MM_HALF; omega
  unfold roundToMm
  by_cases h : 0 ≤ SUB_MM_SCALE * m + r
  · simp only [h, ↓reduceIte, hpos, hz1, Int.zero_add]
  · simp only [h, ↓reduceIte, hneg, hz2, Int.zero_add, Int.neg_neg]

/-- At exact ties round-half-away-from-zero is *not* translation invariant:
`+0.5 mm` rounds to `+1 mm`, but `+0.5 mm - 1 mm = -0.5 mm` rounds to
`-1 mm`, so shifting the whole chain by a whole millimetre can flip the tie.
This is why `roundToMm_whole_add_small` excludes `r = ±128` and why the
kernel's accumulator rounds the unrounded fixed-point sum only once. -/
theorem roundToMm_tie_not_translation_invariant :
    roundToMm (SUB_MM_HALF - SUB_MM_SCALE * 1) ≠ roundToMm SUB_MM_HALF - 1 := by
  decide

/-- Rounding per level drifts: two half-millimetre halves rounded separately
sum to 2 mm, rounded together they are 1 mm — the 1 mm error the old
compose-per-level `world_transform` accumulated on a deep chain. -/
theorem per_level_rounding_drifts :
    roundToMm SUB_MM_HALF + roundToMm SUB_MM_HALF =
      roundToMm (SUB_MM_HALF + SUB_MM_HALF) + 1 := by
  decide

/-- `i64::MIN` as an integer. -/
def I64_MIN : Int := -9223372036854775808

/-- `i64::MAX` as an integer. -/
def I64_MAX : Int := 9223372036854775807

/-- The range check `round_to_i64` uses after the fix: the half-open
interval `[-2^63, 2^63)`. -/
def inI64Range (x : Int) : Bool := decide (I64_MIN ≤ x ∧ x ≤ I64_MAX)

theorem i64_min_is_in_range : inI64Range I64_MIN = true := by decide

theorem i64_max_is_in_range : inI64Range I64_MAX = true := by decide

/-- `2^63` — what `i64::MAX as f64` rounds up to — is rejected instead of
saturating to `i64::MAX`. -/
theorem two_pow_63_is_out_of_range : inI64Range (I64_MAX + 1) = false := by
  decide

theorem two_pow_63_is_one_past_max : I64_MAX + 1 = 9223372036854775808 := by
  decide

#print axioms roundToMm_error_le_half
#print axioms roundToMm_exact_whole_mm
#print axioms roundToMm_whole_add_small
#print axioms roundToMm_tie_not_translation_invariant
#print axioms per_level_rounding_drifts
#print axioms i64_min_is_in_range
#print axioms i64_max_is_in_range
#print axioms two_pow_63_is_out_of_range
#print axioms two_pow_63_is_one_past_max

end TritEngine