import TritEngine.Basic
import TritEngine.ObbQueryKernel

/-!
# Swept oriented-box SAT kernel (round 117)

Rational skeleton for the exact swept SAT added in
`crates/trit-world/src/obb.rs::swept_aabb_obb_toi`:

* **Projection under translation**
  (`swept_projection`): for the relative centre `b - (a + t * delta)`, the
  signed separation along a fixed SAT axis is `d0 - t * dv`, with
  `d0 = n·(b - a)` and `dv = n·delta`. That is the linear function the Rust
  swept SAT intersects per axis.
* **One axis interval** (`axis_overlap_iff_interval`): for `dv ≠ 0`, the
  closed overlap band `-r ≤ d0 - dv*t ≤ r` is exactly
  `axisLo d0 dv r ≤ t ∧ t ≤ axisHi d0 dv r`, where the endpoints are the two
  boundary times `(d0 - r)/dv` and `(d0 + r)/dv` in the order determined by
  the sign of `dv` (the same order as the `min`/`max` pair in Rust).
* **SAT interval intersection** (`swept_hit_iff`,
  `no_hit_of_entry_gt_exit`): a list of per-axis intervals is hit at time
  `t` with `0 ≤ t ≤ limit` iff the maximum lower bound (the entry) is at most
  `t` and `t` is at most the minimum upper bound (the exit). If entry > exit
  no time in `[0, limit]` satisfies all axes, so the boxes never touch during
  the sweep. This is the 15-axis separation argument used by the Rust solver.
-/

namespace TritEngine.SweptObbKernel

open TritEngine
open TritEngine.ObbQueryKernel

/-! ### Rat order helpers for the axis boundary times -/

theorem rat_sub_le_iff_sub_le (a b r : Rat) : a - r ≤ b ↔ a - b ≤ r := by
  rw [Rat.le_iff_sub_nonneg (a - r) b, Rat.le_iff_sub_nonneg (a - b) r]
  have h : b - (a - r) = r - (a - b) := by grind
  rw [h]

theorem rat_neg_le_sub_iff (a b r : Rat) : -r ≤ a - b ↔ b - r ≤ a := by
  rw [Rat.le_iff_sub_nonneg (-r) (a - b), Rat.le_iff_sub_nonneg (b - r) a]
  have h : (a - b) - (-r) = a - (b - r) := by grind
  rw [h]

theorem rat_le_add_iff_sub_le (a b r : Rat) : a ≤ b + r ↔ a - b ≤ r := by
  rw [Rat.le_iff_sub_nonneg a (b + r), Rat.le_iff_sub_nonneg (a - b) r]
  have h : (b + r) - a = r - (a - b) := by grind
  rw [h]

theorem rat_neg_le_add_iff (a b r : Rat) : -r ≤ a + b ↔ -(a + r) ≤ b := by
  rw [Rat.le_iff_sub_nonneg (-r) (a + b), Rat.le_iff_sub_nonneg (-(a + r)) b]
  have h : (a + b) - (-r) = b - (-(a + r)) := by grind
  rw [h]

theorem rat_add_le_iff_le_neg_sub (a b r : Rat) : a + b ≤ r ↔ b ≤ -(a - r) := by
  rw [Rat.le_iff_sub_nonneg (a + b) r, Rat.le_iff_sub_nonneg b (-(a - r))]
  have h : r - (a + b) = -(a - r) - b := by grind
  rw [h]

theorem rat_div_le_iff_le_mul {a b c : Rat} (hb : 0 < b) :
    a / b ≤ c ↔ a ≤ c * b := by
  constructor
  · intro h
    by_cases hle : a ≤ c * b
    · exact hle
    · have hcb : c * b < a := Rat.not_le.1 hle
      have hc : c < a / b := (Rat.lt_div_iff hb).2 hcb
      exact absurd hc (Rat.not_lt.2 h)
  · intro h
    by_cases hle : a / b ≤ c
    · exact hle
    · have hc : c < a / b := Rat.not_le.1 hle
      have hcb : c * b < a := (Rat.lt_div_iff hb).1 hc
      exact absurd hcb (Rat.not_lt.2 h)

theorem rat_le_div_iff_mul_le {a b c : Rat} (hb : 0 < b) :
    a ≤ c / b ↔ a * b ≤ c := by
  constructor
  · intro h
    by_cases hle : a * b ≤ c
    · exact hle
    · have hcb : c < a * b := Rat.not_le.1 hle
      have hc : c / b < a := (Rat.div_lt_iff hb).2 (by simpa [Rat.mul_comm] using hcb)
      exact absurd hc (Rat.not_lt.2 h)
  · intro h
    by_cases hle : a ≤ c / b
    · exact hle
    · have hc : c / b < a := Rat.not_le.1 hle
      have hcb : c < a * b := (Rat.div_lt_iff hb).1 hc
      exact absurd hcb (Rat.not_lt.2 h)

theorem rat_inv_neg (b : Rat) : (-b)⁻¹ = -b⁻¹ := by
  by_cases hb : b = 0
  · simp [hb]
  · have hmul : (-b) * (-b⁻¹) = 1 := by
      have h := Rat.mul_inv_cancel b hb
      grind
    exact Rat.inv_eq_of_mul_eq_one hmul

theorem rat_div_neg_eq (a b : Rat) : a / (-b) = -(a / b) := by
  rw [Rat.div_def, Rat.div_def, rat_inv_neg, Rat.mul_neg]

theorem rat_neg_div_eq (a b : Rat) : -(a / b) = (-a) / b := by
  rw [Rat.div_def, Rat.div_def, Rat.neg_mul]

/-! ### One swept SAT axis -/

/-- Lower bound of the time band where `|d0 - dv*t| ≤ r` holds.

For `dv > 0` this is `(d0 - r)/dv`; for `dv < 0` it is `(d0 + r)/dv`.
These are the two boundary times swapped according to the sign of `dv`. -/
def axisLo (d0 dv r : Rat) : Rat :=
  if 0 < dv then (d0 - r) / dv else (d0 + r) / dv

/-- Upper bound of the time band where `|d0 - dv*t| ≤ r` holds. -/
def axisHi (d0 dv r : Rat) : Rat :=
  if 0 < dv then (d0 + r) / dv else (d0 - r) / dv

theorem axis_overlap_iff_interval (d0 dv r t : Rat) (hdv : dv ≠ 0) :
    (-r ≤ d0 - dv * t ∧ d0 - dv * t ≤ r) ↔
      axisLo d0 dv r ≤ t ∧ t ≤ axisHi d0 dv r := by
  by_cases hpos : 0 < dv
  · simp [axisLo, axisHi, hpos]
    constructor
    · intro h
      constructor
      · apply (rat_div_le_iff_le_mul hpos).2
        rw [Rat.mul_comm t dv]
        exact (rat_sub_le_iff_sub_le d0 (dv * t) r).2 h.2
      · apply (rat_le_div_iff_mul_le hpos).2
        rw [Rat.mul_comm t dv]
        have h1 := (rat_neg_le_sub_iff d0 (dv * t) r).1 h.1
        have h2 := (rat_sub_le_iff_sub_le (dv * t) d0 r).1 h1
        exact (rat_le_add_iff_sub_le (dv * t) d0 r).2 h2
    · intro h
      constructor
      · have h2 := (rat_le_div_iff_mul_le hpos).1 h.2
        rw [Rat.mul_comm t dv] at h2
        have h3 := (rat_le_add_iff_sub_le (dv * t) d0 r).1 h2
        have h4 := (rat_sub_le_iff_sub_le (dv * t) d0 r).2 h3
        exact (rat_neg_le_sub_iff d0 (dv * t) r).2 h4
      · have h1 := (rat_div_le_iff_le_mul hpos).1 h.1
        rw [Rat.mul_comm t dv] at h1
        exact (rat_sub_le_iff_sub_le d0 (dv * t) r).1 h1
  · have hneg : dv < 0 := by
      have hle : dv ≤ 0 := Rat.not_lt.1 hpos
      exact Rat.lt_of_le_of_ne hle hdv
    let w := -dv
    have hw : 0 < w := by unfold w; grind
    have hdv_eq : dv = -w := by unfold w; grind
    simp [axisLo, axisHi, hpos]
    simp only [hdv_eq, rat_div_neg_eq, rat_neg_div_eq]
    have hbody : d0 - (-w) * t = d0 + w * t := by grind
    constructor
    · intro h
      rw [hbody] at h
      constructor
      · apply (rat_div_le_iff_le_mul hw).2
        rw [Rat.mul_comm t w]
        exact (rat_neg_le_add_iff d0 (w * t) r).1 h.1
      · apply (rat_le_div_iff_mul_le hw).2
        rw [Rat.mul_comm t w]
        exact (rat_add_le_iff_le_neg_sub d0 (w * t) r).1 h.2
    · intro h
      constructor
      · rw [hbody]
        have h1 := (rat_div_le_iff_le_mul hw).1 h.1
        rw [Rat.mul_comm t w] at h1
        exact (rat_neg_le_add_iff d0 (w * t) r).2 h1
      · rw [hbody]
        have h2 := (rat_le_div_iff_mul_le hw).1 h.2
        rw [Rat.mul_comm t w] at h2
        exact (rat_add_le_iff_le_neg_sub d0 (w * t) r).2 h2

/-! ### Intersecting the axis intervals (entry / exit) -/

def ratMax (a b : Rat) : Rat := if a ≤ b then b else a

def ratMin (a b : Rat) : Rat := if a ≤ b then a else b

theorem ratMax_le_iff (a b t : Rat) : ratMax a b ≤ t ↔ a ≤ t ∧ b ≤ t := by
  by_cases h : a ≤ b
  · simp only [ratMax, h, ite_true]
    constructor
    · intro hbt; exact ⟨Rat.le_trans h hbt, hbt⟩
    · intro hx; exact hx.2
  · have hb : b < a := Rat.not_le.1 h
    simp only [ratMax, h, ite_false]
    constructor
    · intro hat; exact ⟨hat, Rat.le_trans (Rat.le_of_lt hb) hat⟩
    · intro hx; exact hx.1

theorem ratMin_ge_iff (a b t : Rat) : t ≤ ratMin a b ↔ t ≤ a ∧ t ≤ b := by
  by_cases h : a ≤ b
  · simp only [ratMin, h, ite_true]
    constructor
    · intro hta; exact ⟨hta, Rat.le_trans hta h⟩
    · intro hx; exact hx.1
  · have hb : b < a := Rat.not_le.1 h
    simp only [ratMin, h, ite_false]
    constructor
    · intro htb; exact ⟨Rat.le_trans htb (Rat.le_of_lt hb), htb⟩
    · intro hx; exact hx.2

/-- SAT entry: the maximum of the starting bound and every axis lower bound. -/
def foldEntry (acc : Rat) (ivs : List (Rat × Rat)) : Rat :=
  ivs.foldl (fun a iv => ratMax a iv.1) acc

/-- SAT exit: the minimum of the limit and every axis upper bound. -/
def foldExit (acc : Rat) (ivs : List (Rat × Rat)) : Rat :=
  ivs.foldl (fun a iv => ratMin a iv.2) acc

theorem foldEntry_le_iff (ivs : List (Rat × Rat)) (acc t : Rat) :
    foldEntry acc ivs ≤ t ↔ acc ≤ t ∧ ∀ iv ∈ ivs, iv.1 ≤ t := by
  induction ivs generalizing acc with
  | nil => simp [foldEntry]
  | cons head rest ih =>
      change foldEntry (ratMax acc head.1) rest ≤ t ↔
        acc ≤ t ∧ ∀ iv ∈ head :: rest, iv.1 ≤ t
      rw [ih (ratMax acc head.1), ratMax_le_iff]
      constructor
      · intro h
        refine ⟨h.1.1, ?_⟩
        intro iv hiv
        simp only [List.mem_cons] at hiv
        cases hiv with
        | inl heq => subst heq; exact h.1.2
        | inr hin => exact h.2 iv hin
      · intro h
        refine ⟨⟨h.1, ?_⟩, ?_⟩
        · exact h.2 head (by simp)
        · intro iv hiv
          exact h.2 iv (by simp [hiv])

theorem le_foldExit_iff (ivs : List (Rat × Rat)) (acc t : Rat) :
    t ≤ foldExit acc ivs ↔ t ≤ acc ∧ ∀ iv ∈ ivs, t ≤ iv.2 := by
  induction ivs generalizing acc with
  | nil => simp [foldExit]
  | cons head rest ih =>
      change t ≤ foldExit (ratMin acc head.2) rest ↔
        t ≤ acc ∧ ∀ iv ∈ head :: rest, t ≤ iv.2
      rw [ih (ratMin acc head.2), ratMin_ge_iff]
      constructor
      · intro h
        refine ⟨h.1.1, ?_⟩
        intro iv hiv
        simp only [List.mem_cons] at hiv
        cases hiv with
        | inl heq => subst heq; exact h.1.2
        | inr hin => exact h.2 iv hin
      · intro h
        refine ⟨⟨h.1, ?_⟩, ?_⟩
        · exact h.2 head (by simp)
        · intro iv hiv
          exact h.2 iv (by simp [hiv])

/-- Every axis overlaps at time `t`. -/
def AllHit (ivs : List (Rat × Rat)) (t : Rat) : Prop :=
  ∀ iv ∈ ivs, iv.1 ≤ t ∧ t ≤ iv.2

theorem swept_hit_iff (ivs : List (Rat × Rat)) (limit t : Rat) :
    (AllHit ivs t ∧ 0 ≤ t ∧ t ≤ limit) ↔
      foldEntry 0 ivs ≤ t ∧ t ≤ foldExit limit ivs := by
  constructor
  · intro h
    refine ⟨?_, ?_⟩
    · exact (foldEntry_le_iff ivs 0 t).2 ⟨h.2.1, fun iv hiv => (h.1 iv hiv).1⟩
    · exact (le_foldExit_iff ivs limit t).2 ⟨h.2.2, fun iv hiv => (h.1 iv hiv).2⟩
  · intro h
    have he := (foldEntry_le_iff ivs 0 t).1 h.1
    have hx := (le_foldExit_iff ivs limit t).1 h.2
    refine ⟨?_, he.1, hx.1⟩
    intro iv hiv
    exact ⟨he.2 iv hiv, hx.2 iv hiv⟩

theorem no_hit_of_entry_gt_exit (ivs : List (Rat × Rat)) (limit t : Rat)
    (h : foldExit limit ivs < foldEntry 0 ivs) :
    ¬ (AllHit ivs t ∧ 0 ≤ t ∧ t ≤ limit) := by
  intro hh
  have hs := (swept_hit_iff ivs limit t).1 hh
  have h1 : foldExit limit ivs ≤ t := Rat.le_trans (Rat.le_of_lt h) hs.1
  have heq : foldExit limit ivs = t := Rat.le_antisymm h1 hs.2
  have h2 : foldEntry 0 ivs ≤ foldExit limit ivs := by
    rw [heq]
    exact hs.1
  exact (Rat.not_le.2 h) h2

/-! ### Projection linearity under translation -/

def dotQ (a b : V3Q) : Rat := a.1 * b.1 + a.2.1 * b.2.1 + a.2.2 * b.2.2

def qsub (a b : V3Q) : V3Q := (a.1 - b.1, a.2.1 - b.2.1, a.2.2 - b.2.2)

theorem swept_projection (n a b delta : V3Q) (t : Rat) :
    dotQ n (qsub b (qadd a (qsmul t delta))) =
      dotQ n (qsub b a) - t * dotQ n delta := by
  unfold dotQ qsub qadd qsmul
  grind

#print axioms axis_overlap_iff_interval
#print axioms foldEntry_le_iff
#print axioms le_foldExit_iff
#print axioms swept_hit_iff
#print axioms no_hit_of_entry_gt_exit
#print axioms swept_projection

end TritEngine.SweptObbKernel