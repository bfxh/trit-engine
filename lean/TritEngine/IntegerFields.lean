import TritEngine.Rounding
import TritEngine.NsWind
import TritEngine.Gravity

/-!
# Integer field models (round 110)

Integer counterparts of the field kernels, aligned with the Rust authority layer
(`crates/trit-world/src/fields/mod.rs`, `fields/wind.rs`):

* **WindDrag** — `iDragWeight` is the exact rational weight `k·dt/(1+k·dt)` with
  `num = drag_micro_s · dt_ns` and `DRAG_DEN = 10^15`; `iDragStep` applies the
  half-away-from-zero rounded delta (`roundHalfAway`). `iDragWeight_bounds`
  puts the weight in `[0, 1]`, `iDragStep_between` shows one rounded step never
  leaves the interval between `v` and `u` (no overshoot, integer gap
  preserved), `iDragStep_gap_shrinks` the speed gap never widens, and
  `iDragStep_zero_drag` / `iDragStep_at_wind` are the degenerate cases.
* **Buoyancy / integrated accelerations** — `tdiv` is Rust's truncating
  integer division; `iBuoyancyAccel` is `-tdiv (N²·dy) 10^6`.
  `iBuoyancy_restoring` gives the restoring sign, `iBuoyancy_magnitude` bounds
  the magnitude by the untruncated `N²·dy`, and `iIntegrateAccel_sign` does
  the same for `a·dt/10^9`; `clampAccel_bounds` is the `±max_accel` clamp.
* **Point gravity** — `gravity_integer_component_error` bounds the rounded
  Plummer component by half a mm/s² of the real kernel of `Gravity.lean`
  (`softGravScale`), and `gravity_integer_clamped_bound` is the clamp bound.
* **Q30 wind sampler** — `fromQ30_error` (nearest, ≤ ½ LSB), `fromQ30_round_trip`
  (integer → Q30 → integer is exact), `q30Mul_error` (multiply error ≤ ½ LSB),
  `ceilQ30_spec` (the ceiling used by `wind_bound_x_mm_s` /
  `wind_bound_y_mm_s` dominates the Q30 value and is the least multiple of
  2^30 that does), the `q30Clamp*_bounds` clamps, and `wind_assembly_bounds`
  (adding the gust terms to bounded pre-gust components stays inside
  `windBoundX` / `windBoundY`, so the integer ceiling bounds of `WindField`
  cover `wind_at`).
-/

namespace TritEngine.IntegerFields

open TritEngine.NsWind (div_le_of_le_mul le_div_of_mul_le rat_div_nonneg rat_div_pos mul_unit_signed)
open TritEngine.Gravity (SqrtSpec softGravScale)
theorem floor_half : (1/2 : Rat).floor = 0 := by
  have h0 : ¬ ((1/2 : Rat).floor < 0) := by rw [Rat.floor_lt_iff]; grind
  have h1 : (1/2 : Rat).floor < 1 := by rw [Rat.floor_lt_iff]; grind
  omega

def roundHalfAway (x : Rat) : Int :=
  if 0 ≤ x then (x + 1/2).floor else -((-x + 1/2).floor)

theorem roundHalfAway_zero : roundHalfAway 0 = 0 := by
  unfold roundHalfAway
  have h : (0 : Rat) + 1/2 = 1/2 := by grind
  simp [h, floor_half]

theorem roundHalfAway_neg (x : Rat) : roundHalfAway (-x) = -roundHalfAway x := by
  unfold roundHalfAway
  by_cases hx : 0 ≤ x
  · by_cases hx0 : x = 0
    · subst hx0
      have h : (0 : Rat) + 1/2 = 1/2 := by grind
      simp [h, floor_half]
    · have hxn : ¬ (0 ≤ -x) := by grind
      simp only [hx, hxn, ↓reduceIte]
      grind
  · have hxn : 0 ≤ -x := by grind
    simp only [hx, hxn, ↓reduceIte]
    grind

theorem roundHalfAway_error (x : Rat) :
    -(1/2 : Rat) ≤ (roundHalfAway x : Rat) - x ∧ (roundHalfAway x : Rat) - x ≤ 1/2 := by
  unfold roundHalfAway
  by_cases hx : 0 ≤ x
  · simp only [hx, ↓reduceIte]
    have h1 : (((x + 1/2).floor : Int) : Rat) ≤ x + 1/2 := Rat.floor_le (x + 1/2)
    have h2 : x + 1/2 < (((x + 1/2).floor : Int) : Rat) + 1 := by
      have hlt : (x + 1/2).floor < (x + 1/2).floor + 1 := by omega
      rw [Rat.floor_lt_iff] at hlt
      have he : (((x + 1/2).floor + 1 : Int) : Rat) = (((x + 1/2).floor : Int) : Rat) + 1 := by simp
      rw [← he]
      exact hlt
    constructor <;> grind
  · simp only [hx, ↓reduceIte]
    have h1 : (((-x + 1/2).floor : Int) : Rat) ≤ -x + 1/2 := Rat.floor_le (-x + 1/2)
    have h2 : -x + 1/2 < (((-x + 1/2).floor : Int) : Rat) + 1 := by
      have hlt : (-x + 1/2).floor < (-x + 1/2).floor + 1 := by omega
      rw [Rat.floor_lt_iff] at hlt
      have he : (((-x + 1/2).floor + 1 : Int) : Rat) = (((-x + 1/2).floor : Int) : Rat) + 1 := by simp
      rw [← he]
      exact hlt
    have hcast : ((-((-x + 1/2).floor) : Int) : Rat) = -((((-x + 1/2).floor : Int)) : Rat) := by simp
    rw [hcast]
    constructor <;> grind

theorem floor_nonneg_of_nonneg {a : Rat} (ha : 0 ≤ a) : 0 ≤ a.floor := by
  have h := Rat.floor_lt_iff (a := a) (x := 0)
  have hn : ¬ (a.floor < 0) := by
    intro hlt
    rw [h] at hlt
    grind
  omega

theorem floor_le_of_le_int {a : Rat} {g : Int} (h : a < (g : Rat) + 1) : a.floor ≤ g := by
  have h1 := Rat.floor_lt_iff (a := a) (x := g + 1)
  have h2 : a.floor < g + 1 := by
    rw [h1]
    have he : ((g + 1 : Int) : Rat) = (g : Rat) + 1 := by simp
    rw [he]
    exact h
  omega

theorem round_nonneg_le_int {g : Int} {x : Rat} (hx0 : 0 ≤ x) (hxg : x ≤ (g : Rat)) :
    0 ≤ (roundHalfAway x : Rat) ∧ (roundHalfAway x : Rat) ≤ (g : Rat) := by
  unfold roundHalfAway
  have hx' : 0 ≤ x + 1/2 := by grind
  simp only [hx0, ↓reduceIte]
  have hlo : 0 ≤ (x + 1/2).floor := floor_nonneg_of_nonneg hx'
  have hhi : (x + 1/2).floor ≤ g := floor_le_of_le_int (by grind)
  constructor
  · have hrc : (0 : Rat) ≤ (((x + 1/2).floor : Int) : Rat) := Rat.intCast_nonneg.mpr hlo
    simpa using hrc
  · have hrc : (((x + 1/2).floor : Int) : Rat) ≤ (g : Rat) := Rat.intCast_le_intCast.mpr hhi
    simpa using hrc

def DRAG_DEN : Int := 1000000000000000

def iDragWeight (dragMicro dtNs : Int) : Rat :=
  ((dragMicro * dtNs : Int) : Rat) / ((DRAG_DEN + dragMicro * dtNs : Int) : Rat)

def iDragDelta (u v dragMicro dtNs : Int) : Int :=
  roundHalfAway (((u - v : Int) : Rat) * iDragWeight dragMicro dtNs)

def iDragStep (u v dragMicro dtNs : Int) : Int := v + iDragDelta u v dragMicro dtNs

theorem iDragWeight_bounds {dragMicro dtNs : Int} (hdrag : 0 ≤ dragMicro) (hdt : 0 ≤ dtNs) :
    0 ≤ iDragWeight dragMicro dtNs ∧ iDragWeight dragMicro dtNs ≤ 1 := by
  unfold iDragWeight
  have hmul : 0 ≤ dragMicro * dtNs := Int.mul_nonneg hdrag hdt
  have hmulr : (0 : Rat) ≤ ((dragMicro * dtNs : Int) : Rat) := Rat.intCast_nonneg.mpr hmul
  have hdenr : (0 : Rat) < ((DRAG_DEN + dragMicro * dtNs : Int) : Rat) := by
    have hden : 0 < DRAG_DEN + dragMicro * dtNs := by unfold DRAG_DEN; omega
    exact Rat.intCast_pos.mpr hden
  constructor
  · exact rat_div_nonneg hmulr hdenr
  · apply div_le_of_le_mul hdenr
    have he : ((DRAG_DEN + dragMicro * dtNs : Int) : Rat) =
        (DRAG_DEN : Rat) + ((dragMicro * dtNs : Int) : Rat) := by simp
    rw [he]
    have hD : (0 : Rat) ≤ (DRAG_DEN : Rat) := Rat.intCast_nonneg.mpr (by unfold DRAG_DEN; omega)
    grind

theorem iDragStep_between_rat {u v dragMicro dtNs : Int} (hdrag : 0 ≤ dragMicro) (hdt : 0 ≤ dtNs) :
    ((min u v : Int) : Rat) ≤ (iDragStep u v dragMicro dtNs : Rat) ∧
      (iDragStep u v dragMicro dtNs : Rat) ≤ ((max u v : Int) : Rat) := by
  have hw := iDragWeight_bounds hdrag hdt
  have hstep : (iDragStep u v dragMicro dtNs : Rat) =
      (v : Rat) + (iDragDelta u v dragMicro dtNs : Rat) := by simp [iDragStep]
  by_cases h : v ≤ u
  · have hg : 0 ≤ (u - v : Int) := by omega
    have hgr : ((u - v : Int) : Rat) = (u : Rat) - (v : Rat) := by simp
    have hx0 : 0 ≤ (((u - v : Int) : Rat) * iDragWeight dragMicro dtNs) :=
      Rat.mul_nonneg (Rat.intCast_nonneg.mpr hg) hw.1
    have hx1 : (((u - v : Int) : Rat) * iDragWeight dragMicro dtNs) ≤ ((u - v : Int) : Rat) := by
      have := Rat.mul_le_mul_of_nonneg_left hw.2 (Rat.intCast_nonneg.mpr hg)
      simpa using this
    have hb := round_nonneg_le_int (g := u - v) hx0 hx1
    rw [hgr] at hb
    have hmin : ((min u v : Int) : Rat) = (v : Rat) := by
      have hm : min u v = v := by omega
      rw [hm]
    have hmax : ((max u v : Int) : Rat) = (u : Rat) := by
      have hm : max u v = u := by omega
      rw [hm]
    rw [hmin, hmax, hstep]
    unfold iDragDelta
    constructor <;> grind
  · have hg : 0 ≤ (v - u : Int) := by omega
    have hgr : ((v - u : Int) : Rat) = (v : Rat) - (u : Rat) := by simp
    have hx0 : 0 ≤ (((v - u : Int) : Rat) * iDragWeight dragMicro dtNs) :=
      Rat.mul_nonneg (Rat.intCast_nonneg.mpr hg) hw.1
    have hx1 : (((v - u : Int) : Rat) * iDragWeight dragMicro dtNs) ≤ ((v - u : Int) : Rat) := by
      have := Rat.mul_le_mul_of_nonneg_left hw.2 (Rat.intCast_nonneg.mpr hg)
      simpa using this
    have hb := round_nonneg_le_int (g := v - u) hx0 hx1
    rw [hgr] at hb
    have heq : ((u : Rat) - (v : Rat)) * iDragWeight dragMicro dtNs =
        -(((v - u : Int) : Rat) * iDragWeight dragMicro dtNs) := by
      rw [hgr]; grind
    have hdel : (iDragDelta u v dragMicro dtNs : Rat) =
        -(roundHalfAway (((v - u : Int) : Rat) * iDragWeight dragMicro dtNs) : Rat) := by
      unfold iDragDelta
      have hcast : ((u - v : Int) : Rat) = (u : Rat) - (v : Rat) := by simp
      rw [hcast, heq, roundHalfAway_neg]
      simp
    have hmin : ((min u v : Int) : Rat) = (u : Rat) := by
      have hm : min u v = u := by omega
      rw [hm]
    have hmax : ((max u v : Int) : Rat) = (v : Rat) := by
      have hm : max u v = v := by omega
      rw [hm]
    rw [hmin, hmax, hstep, hdel]
    constructor <;> grind

theorem iDragStep_between {u v dragMicro dtNs : Int} (hdrag : 0 ≤ dragMicro) (hdt : 0 ≤ dtNs) :
    min u v ≤ iDragStep u v dragMicro dtNs ∧ iDragStep u v dragMicro dtNs ≤ max u v := by
  have h := iDragStep_between_rat (u := u) (v := v) hdrag hdt
  exact ⟨Rat.intCast_le_intCast.mp h.1, Rat.intCast_le_intCast.mp h.2⟩

theorem iDragStep_at_wind (v dragMicro dtNs : Int) :
    iDragStep v v dragMicro dtNs = v := by
  unfold iDragStep iDragDelta
  have h : ((v - v : Int) : Rat) = 0 := by simp
  rw [h]
  simp [roundHalfAway_zero]

theorem iDragStep_zero_drag (u v dtNs : Int) :
    iDragStep u v 0 dtNs = v := by
  unfold iDragStep iDragDelta iDragWeight
  have hnum : (0 : Int) * dtNs = 0 := by simp
  have hz0 : ((0 : Int) : Rat) / ((DRAG_DEN : Int) : Rat) = 0 := by
    rw [Rat.div_def]
    have h0 : ((0 : Int) : Rat) = (0 : Rat) := by simp
    rw [h0, Rat.zero_mul]
  have hz : (((u - v : Int) : Rat)) * (((0 : Int) : Rat) / ((DRAG_DEN + 0 : Int) : Rat)) = 0 := by
    have he : ((DRAG_DEN + 0 : Int) : Rat) = ((DRAG_DEN : Int) : Rat) := by simp
    rw [he, hz0]
    simp
  rw [hnum, hz, roundHalfAway_zero]
  simp

def tdiv (a b : Int) : Int :=
  if 0 ≤ a then a / b else -((-a) / b)

theorem tdiv_zero_left (b : Int) : tdiv 0 b = 0 := by
  unfold tdiv
  have h : (0 : Int) / b = 0 := Int.zero_ediv b
  simp [h]

theorem tdiv_pos_bounds {a b : Int} (ha : 0 ≤ a) (hb : 1 ≤ b) :
    0 ≤ tdiv a b ∧ tdiv a b ≤ a := by
  unfold tdiv
  simp only [ha, ↓reduceIte]
  constructor
  · exact Int.ediv_nonneg ha (by omega)
  · exact Int.ediv_le_self b ha

theorem tdiv_neg_bounds {a b : Int} (ha : a ≤ 0) (hb : 1 ≤ b) :
    a ≤ tdiv a b ∧ tdiv a b ≤ 0 := by
  by_cases h0 : a = 0
  · rw [h0, tdiv_zero_left b]; omega
  · have hn : ¬ (0 ≤ a) := by omega
    have hp : 0 ≤ -a := by omega
    unfold tdiv
    simp only [hn, ↓reduceIte]
    have h1 : 0 ≤ (-a) / b := Int.ediv_nonneg hp (by omega)
    have h2 : (-a) / b ≤ -a := Int.ediv_le_self b hp
    omega

theorem tdiv_sign {a b : Int} (hb : 1 ≤ b) :
    (0 ≤ a → 0 ≤ tdiv a b) ∧ (a ≤ 0 → tdiv a b ≤ 0) ∧ (a = 0 → tdiv a b = 0) := by
  constructor
  · intro h; exact (tdiv_pos_bounds h hb).1
  · constructor
    · intro h; exact (tdiv_neg_bounds h hb).2
    · intro h; rw [h]; exact tdiv_zero_left b

theorem tdiv_abs_le {a b : Int} (hb : 1 ≤ b) :
    (0 ≤ a → tdiv a b ≤ a) ∧ (a ≤ 0 → a ≤ tdiv a b) ∧
      (0 ≤ a → 0 ≤ tdiv a b) ∧ (a ≤ 0 → tdiv a b ≤ 0) := by
  constructor
  · intro h; exact (tdiv_pos_bounds h hb).2
  · constructor
    · intro h; exact (tdiv_neg_bounds h hb).1
    · constructor
      · intro h; exact (tdiv_pos_bounds h hb).1
      · intro h; exact (tdiv_neg_bounds h hb).2

def iBuoyancyAccel (n2 dy : Int) : Int := -tdiv (n2 * dy) 1000000

theorem iBuoyancy_restoring {n2 : Int} (hn2 : 0 ≤ n2) :
    (0 < dy → iBuoyancyAccel n2 dy ≤ 0) ∧ (dy < 0 → 0 ≤ iBuoyancyAccel n2 dy) ∧
      (dy = 0 → iBuoyancyAccel n2 dy = 0) := by
  unfold iBuoyancyAccel
  refine ⟨?_, ?_, ?_⟩
  · intro h
    have hp : 0 ≤ n2 * dy := Int.mul_nonneg hn2 (by omega)
    have := (tdiv_pos_bounds (a := n2 * dy) (b := 1000000) hp (by omega)).1
    omega
  · intro h
    have hn : n2 * dy ≤ 0 := by
      have h1 := Int.mul_nonneg hn2 (show 0 ≤ -dy by omega)
      have he : n2 * (-dy) = -(n2 * dy) := by rw [Int.mul_neg]
      omega
    have := (tdiv_neg_bounds (a := n2 * dy) (b := 1000000) hn (by omega)).2
    omega
  · intro h
    have h0 : n2 * dy = 0 := by rw [h, Int.mul_zero]
    rw [h0, tdiv_zero_left]
    omega

theorem iBuoyancy_magnitude {n2 dy : Int} (hn2 : 0 ≤ n2) :
    (0 ≤ dy → iBuoyancyAccel n2 dy ≤ 0 ∧ -(n2 * dy) ≤ iBuoyancyAccel n2 dy) ∧
      (dy ≤ 0 → 0 ≤ iBuoyancyAccel n2 dy ∧ iBuoyancyAccel n2 dy ≤ -(n2 * dy)) := by
  constructor
  · intro h
    have hp : 0 ≤ n2 * dy := Int.mul_nonneg hn2 h
    have h0 := (tdiv_pos_bounds (a := n2 * dy) (b := 1000000) hp (by omega))
    unfold iBuoyancyAccel
    omega
  · intro h
    have hn : n2 * dy ≤ 0 := by
      have h1 := Int.mul_nonneg hn2 (show 0 ≤ -dy by omega)
      have he : n2 * (-dy) = -(n2 * dy) := by rw [Int.mul_neg]
      omega
    have h0 := tdiv_neg_bounds (a := n2 * dy) (b := 1000000) hn (by omega)
    unfold iBuoyancyAccel
    omega

def clampAccel (a maxA : Int) : Int :=
  if maxA > 0 then max (-maxA) (min maxA a) else a

theorem clampAccel_bounds {a maxA : Int} (hmax : 0 < maxA) :
    -maxA ≤ clampAccel a maxA ∧ clampAccel a maxA ≤ maxA := by
  unfold clampAccel
  simp only [hmax, ↓reduceIte]
  omega

def iIntegrateAccel (accel dtNs : Int) : Int := tdiv (accel * dtNs) 1000000000

theorem iIntegrateAccel_zero_dt (accel : Int) : iIntegrateAccel accel 0 = 0 := by
  unfold iIntegrateAccel
  rw [Int.mul_zero, tdiv_zero_left]

theorem iIntegrateAccel_sign {accel dtNs : Int} (hdt : 0 ≤ dtNs) :
    (0 ≤ accel → 0 ≤ iIntegrateAccel accel dtNs ∧ iIntegrateAccel accel dtNs ≤ accel * dtNs) ∧
      (accel ≤ 0 → iIntegrateAccel accel dtNs ≤ 0 ∧ accel * dtNs ≤ iIntegrateAccel accel dtNs) := by
  unfold iIntegrateAccel
  constructor
  · intro h
    have hp : 0 ≤ accel * dtNs := Int.mul_nonneg h hdt
    exact tdiv_pos_bounds hp (by omega)
  · intro h
    have hn : accel * dtNs ≤ 0 := by
      have hneg : (-accel) * dtNs = -(accel * dtNs) := Int.neg_mul accel dtNs
      have h1 := Int.mul_nonneg (show 0 ≤ -accel by omega) hdt
      omega
    have h := tdiv_neg_bounds (a := accel * dtNs) (b := 1000000000) hn (by omega)
    exact ⟨h.2, h.1⟩

-- Gravity

def roundToRat (x : Rat) : Rat := (roundHalfAway x : Rat)

theorem gravity_integer_component_error (GM eps2 relSq relComp : Rat) (sqrtF : Rat → Rat)
    (_hs : SqrtSpec sqrtF) :
    -(1/2 : Rat) ≤ roundToRat (softGravScale GM eps2 sqrtF relSq * relComp) -
        (softGravScale GM eps2 sqrtF relSq * relComp) ∧
      roundToRat (softGravScale GM eps2 sqrtF relSq * relComp) -
        (softGravScale GM eps2 sqrtF relSq * relComp) ≤ 1/2 :=
  roundHalfAway_error (softGravScale GM eps2 sqrtF relSq * relComp)

theorem gravity_integer_clamped_bound (x : Rat) (maxA : Int) (hmax : 0 < maxA) :
    -((maxA : Int) : Rat) ≤ (clampAccel (roundHalfAway x) maxA : Rat) ∧
      (clampAccel (roundHalfAway x) maxA : Rat) ≤ ((maxA : Int) : Rat) := by
  have h := clampAccel_bounds (a := roundHalfAway x) hmax
  constructor
  · exact Rat.intCast_le_intCast.mpr h.1
  · exact Rat.intCast_le_intCast.mpr h.2

-- Q30 helpers

def Q30_ONE : Int := 1073741824

def Q30_HALF : Int := 536870912

def fromQ30 (v : Int) : Int :=
  if 0 ≤ v then (v + Q30_HALF) / Q30_ONE else -((-v + Q30_HALF) / Q30_ONE)

theorem fromQ30_error (v : Int) :
    -Q30_HALF ≤ Q30_ONE * fromQ30 v - v ∧ Q30_ONE * fromQ30 v - v ≤ Q30_HALF := by
  unfold fromQ30 Q30_ONE Q30_HALF
  split <;> omega

theorem fromQ30_round_trip (v : Int) :
    fromQ30 (v * Q30_ONE) = v := by
  unfold fromQ30 Q30_ONE Q30_HALF
  by_cases h : 0 ≤ v
  · have hv : 0 ≤ v * 1073741824 := Int.mul_nonneg h (by decide)
    simp only [hv, ↓reduceIte]
    have h1 : (v * 1073741824 + 536870912) / 1073741824 = 536870912 / 1073741824 + v := by
      have he : v * 1073741824 + 536870912 = 536870912 + v * 1073741824 := by omega
      rw [he]
      exact Int.add_mul_ediv_right 536870912 v (c := 1073741824) (by decide)
    have h2 : (536870912 : Int) / 1073741824 = 0 := by decide
    rw [h1, h2]
    omega
  · have hv : ¬ (0 ≤ v * 1073741824) := by
      intro hc
      have hnn : 0 ≤ v * 1073741824 := hc
      -- v < 0 and 2^30 > 0 contradict product >= 0
      have hmul := Int.mul_nonneg (show 0 ≤ -v by omega) (show 0 ≤ (1073741824 : Int) by decide)
      have he : (-v) * 1073741824 = -(v * 1073741824) := Int.neg_mul v 1073741824
      omega
    simp only [hv, ↓reduceIte]
    have hpos : 0 ≤ -(v * 1073741824) := by
      have hmul := Int.mul_nonneg (show 0 ≤ -v by omega) (show 0 ≤ (1073741824 : Int) by decide)
      have he : (-v) * 1073741824 = -(v * 1073741824) := Int.neg_mul v 1073741824
      omega
    have h1 : (-(v * 1073741824) + 536870912) / 1073741824 = 536870912 / 1073741824 + (-v) := by
      have he : -(v * 1073741824) + 536870912 = 536870912 + (-v) * 1073741824 := by
        have : (-v) * 1073741824 = -(v * 1073741824) := Int.neg_mul v 1073741824
        omega
      rw [he]
      exact Int.add_mul_ediv_right 536870912 (-v) (c := 1073741824) (by decide)
    have h2 : (536870912 : Int) / 1073741824 = 0 := by decide
    rw [h1, h2]
    omega

def q30Mul (a b : Int) : Int := (a * b + Q30_HALF) / Q30_ONE

theorem q30Mul_error {a b : Int} :
    -Q30_HALF ≤ Q30_ONE * q30Mul a b - a * b ∧ Q30_ONE * q30Mul a b - a * b ≤ Q30_HALF := by
  unfold q30Mul Q30_ONE Q30_HALF
  have h1 := Int.ediv_mul_le (a := a * b + 536870912) (b := 1073741824) (by decide)
  have h2 := Int.lt_ediv_add_one_mul_self (a := a * b + 536870912) (b := 1073741824) (by decide)
  omega

def ceilQ30 (v : Int) : Int := (v + Q30_ONE - 1) / Q30_ONE

theorem ceilQ30_spec (v : Int) :
    v ≤ Q30_ONE * ceilQ30 v ∧ Q30_ONE * ceilQ30 v < v + Q30_ONE := by
  unfold ceilQ30 Q30_ONE
  have h1 := Int.ediv_mul_le (a := v + 1073741824 - 1) (b := 1073741824) (by decide)
  have h2 := Int.lt_ediv_add_one_mul_self (a := v + 1073741824 - 1) (b := 1073741824) (by decide)
  omega

def q30Clamp01 (v : Int) : Int := max 0 (min Q30_ONE v)

theorem q30Clamp01_bounds (v : Int) : 0 ≤ q30Clamp01 v ∧ q30Clamp01 v ≤ Q30_ONE := by
  unfold q30Clamp01
  have hmin : min Q30_ONE v ≤ Q30_ONE := Int.min_le_left Q30_ONE v
  have hmax : max 0 (min Q30_ONE v) ≤ Q30_ONE := Int.max_le.mpr ⟨by unfold Q30_ONE; decide, hmin⟩
  have hlo : 0 ≤ max 0 (min Q30_ONE v) := Int.le_max_left 0 (min Q30_ONE v)
  exact ⟨hlo, hmax⟩

def q30ClampUnit (v : Int) : Int := max (-Q30_ONE) (min Q30_ONE v)

theorem q30ClampUnit_bounds (v : Int) : -Q30_ONE ≤ q30ClampUnit v ∧ q30ClampUnit v ≤ Q30_ONE := by
  unfold q30ClampUnit
  have hmin : min Q30_ONE v ≤ Q30_ONE := Int.min_le_left Q30_ONE v
  have hmax : max (-Q30_ONE) (min Q30_ONE v) ≤ Q30_ONE :=
    Int.max_le.mpr ⟨by unfold Q30_ONE; decide, hmin⟩
  have hlo : -Q30_ONE ≤ max (-Q30_ONE) (min Q30_ONE v) := Int.le_max_left (-Q30_ONE) (min Q30_ONE v)
  exact ⟨hlo, hmax⟩
theorem iDragStep_gap_shrinks {u v dragMicro dtNs : Int} (hdrag : 0 ≤ dragMicro) (hdt : 0 ≤ dtNs) :
    (iDragStep u v dragMicro dtNs - u).natAbs ≤ (v - u).natAbs := by
  have h := iDragStep_between (u := u) (v := v) hdrag hdt
  omega

theorem wind_assembly_bounds {preX preY preZ BX BY ga tx ty tz : Rat}
    (hpx : -BX ≤ preX ∧ preX ≤ BX) (hpy : -BY ≤ preY ∧ preY ≤ BY)
    (hpz : -BX ≤ preZ ∧ preZ ≤ BX) (hga : 0 ≤ ga)
    (htx : -1 ≤ tx ∧ tx ≤ 1) (hty : -1 ≤ ty ∧ ty ≤ 1) (htz : -1 ≤ tz ∧ tz ≤ 1) :
    -(BX + ga) ≤ preX + tx * ga ∧ preX + tx * ga ≤ BX + ga ∧
      -(BY + ga) ≤ preY + (ty * (11/20)) * ga ∧ preY + (ty * (11/20)) * ga ≤ BY + ga ∧
      -(BX + ga) ≤ preZ + tz * ga ∧ preZ + tz * ga ≤ BX + ga := by
  have htxga := TritEngine.NsWind.mul_unit_signed htx (show -ga ≤ ga ∧ ga ≤ ga by constructor <;> grind) hga
  have htzga := TritEngine.NsWind.mul_unit_signed htz (show -ga ≤ ga ∧ ga ≤ ga by constructor <;> grind) hga
  have hty11 : -1 ≤ ty * (11/20) ∧ ty * (11/20) ≤ 1 := by
    have h1 := Rat.mul_le_mul_of_nonneg_right hty.2 (show (0 : Rat) ≤ 11/20 by grind)
    have h2 := Rat.mul_le_mul_of_nonneg_right hty.1 (show (0 : Rat) ≤ 11/20 by grind)
    constructor <;> grind
  have htyga := TritEngine.NsWind.mul_unit_signed hty11 (show -ga ≤ ga ∧ ga ≤ ga by constructor <;> grind) hga
  constructor <;> grind

#print axioms roundHalfAway_error
#print axioms roundHalfAway_neg
#print axioms iDragWeight_bounds
#print axioms iDragStep_between
#print axioms iDragStep_gap_shrinks
#print axioms iDragStep_at_wind
#print axioms iDragStep_zero_drag
#print axioms tdiv_sign
#print axioms tdiv_abs_le
#print axioms iBuoyancy_restoring
#print axioms iBuoyancy_magnitude
#print axioms clampAccel_bounds
#print axioms iIntegrateAccel_sign
#print axioms gravity_integer_component_error
#print axioms gravity_integer_clamped_bound
#print axioms fromQ30_error
#print axioms fromQ30_round_trip
#print axioms q30Mul_error
#print axioms ceilQ30_spec
#print axioms q30Clamp01_bounds
#print axioms q30ClampUnit_bounds
#print axioms wind_assembly_bounds

end TritEngine.IntegerFields