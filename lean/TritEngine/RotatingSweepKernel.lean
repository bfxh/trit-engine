import TritEngine.SweptObbKernel

/-!
# Rotating-box conservative sweep kernel (round 119)

Algebraic skeleton for the conservative interval pruning in
`crates/trit-world/src/rotating_cast.rs`:

* **Inflated-box containment** (`inflated_contains_shifted`,
  `inflate_mono`): if a point's local coordinates are bounded by `half` and
  it is displaced by at most `b` in every coordinate, then the shifted point
  lies inside the box with half extents `half + b`. This is the algebraic
  step behind the interval envelope: slerp keeps every orientation in an
  interval within an angular bound of the midpoint, and the resulting chord
  displacement is folded into `b`; the midpoint fixed-orientation OBB with
  `half + b` therefore contains the real rotating box at every instant of the
  interval. `inflate_mono` records that a larger bound only adds containment.
* **Projection bound for arbitrary interior points**
  (`insideProjectionBound`): unlike `SweptObbKernel.supportProjectionBound`,
  which only treats signed corners `±half`, every point of a box is a local
  offset `u` with `|u_i| ≤ half_i`. Its projection along a SAT axis `n` is
  still bounded by `reachQ half axes n = Σ_i half_i * |axis_i·n|`.
* **Separation pruning** (`separated_inside_points`,
  `inflated_separation_prunes`): if the centre projection gap of two boxes
  along `n` exceeds `reach_a + reach_b`, then no interior point of A and no
  interior point of B share a projection on `n`. Combined with inflated
  containment, a miss of the inflated fixed-orientation swept SAT therefore
  certifies that the real rotating box cannot touch the target anywhere in
  that interval.

The trigonometric chord bound `2 R sin(delta/2) ≤ R delta` and the Q30/f64
rounding of the midpoint orientation are not formalised here; they are the
geometric premise supplied by the Rust caller (with a `1e-3 mm` slack).
-/

namespace TritEngine.RotatingSweepKernel

open TritEngine
open TritEngine.ObbQueryKernel
open TritEngine.SweptObbKernel

/-- Coordinatewise absolute containment in an oriented box's local frame:
`|u_i| ≤ half_i` for each of the three local axes. -/
def inBox (half p : V3Q) : Prop :=
  p.1.abs ≤ half.1 ∧ p.2.1.abs ≤ half.2.1 ∧ p.2.2.abs ≤ half.2.2

/-- A displacement vector with every coordinate bounded by `b`. -/
def shiftBound (b : Rat) (e : V3Q) : Prop :=
  e.1.abs ≤ b ∧ e.2.1.abs ≤ b ∧ e.2.2.abs ≤ b

/-- Inflate every half extent by `b`. -/
def inflate (half : V3Q) (b : Rat) : V3Q :=
  (half.1 + b, half.2.1 + b, half.2.2 + b)

theorem inflate_nonneg (half : V3Q) (b : Rat)
    (hh1 : 0 ≤ half.1) (hh2 : 0 ≤ half.2.1) (hh3 : 0 ≤ half.2.2)
    (hb : 0 ≤ b) :
    0 ≤ (inflate half b).1 ∧ 0 ≤ (inflate half b).2.1 ∧
      0 ≤ (inflate half b).2.2 := by
  unfold inflate
  grind

/-- A coordinatewise-bounded shift of a point inside `half` stays inside the
inflated box `half + b`. -/
theorem inflated_contains_shifted (half p e : V3Q) (b : Rat)
    (hp : inBox half p) (he : shiftBound b e) :
    inBox (inflate half b) (qadd p e) := by
  unfold inBox shiftBound inflate qadd at *
  have h1 : (p.1 + e.1).abs ≤ p.1.abs + e.1.abs := abs_add_le p.1 e.1
  have h2 : (p.2.1 + e.2.1).abs ≤ p.2.1.abs + e.2.1.abs :=
    abs_add_le p.2.1 e.2.1
  have h3 : (p.2.2 + e.2.2).abs ≤ p.2.2.abs + e.2.2.abs :=
    abs_add_le p.2.2 e.2.2
  constructor
  · exact Rat.le_trans h1 (by grind)
  · constructor
    · exact Rat.le_trans h2 (by grind)
    · exact Rat.le_trans h3 (by grind)

/-- Enlarging the inflation bound preserves containment. -/
theorem inflate_mono (half p : V3Q) {b1 b2 : Rat} (hb : b1 ≤ b2)
    (hp : inBox (inflate half b1) p) : inBox (inflate half b2) p := by
  unfold inBox inflate at *
  grind

/-- Local offset `u` expressed in world coordinates through box axes. -/
def localPoint (axes : M3Q) (u : V3Q) : V3Q :=
  qadd (qadd (qsmul u.1 axes.1) (qsmul u.2.1 axes.2.1))
    (qsmul u.2.2 axes.2.2)

theorem dotQ_localPoint (n : V3Q) (axes : M3Q) (u : V3Q) :
    dotQ n (localPoint axes u) =
      u.1 * dotQ n axes.1 + u.2.1 * dotQ n axes.2.1 +
        u.2.2 * dotQ n axes.2.2 := by
  unfold localPoint dotQ qadd qsmul
  grind

theorem abs_mul_le_of_abs_le (u h d : Rat) (hu : u.abs ≤ h) :
    (u * d).abs ≤ h * d.abs := by
  rw [abs_mul]
  exact Rat.mul_le_mul_of_nonneg_right hu Rat.abs_nonneg

/-- Every interior point of a box (`|u_i| ≤ half_i`) projects along a SAT axis
within the same support radius `reachQ` as its corners. -/
theorem insideProjectionBound (half : V3Q) (axes : M3Q) (n u : V3Q)
    (hu : inBox half u) :
    (dotQ n (localPoint axes u)).abs ≤ reachQ half axes n := by
  rw [dotQ_localPoint]
  let t1 := u.1 * dotQ n axes.1
  let t2 := u.2.1 * dotQ n axes.2.1
  let t3 := u.2.2 * dotQ n axes.2.2
  have b1 : t1.abs ≤ half.1 * (dotQ n axes.1).abs :=
    abs_mul_le_of_abs_le u.1 half.1 (dotQ n axes.1) hu.1
  have b2 : t2.abs ≤ half.2.1 * (dotQ n axes.2.1).abs :=
    abs_mul_le_of_abs_le u.2.1 half.2.1 (dotQ n axes.2.1) hu.2.1
  have b3 : t3.abs ≤ half.2.2 * (dotQ n axes.2.2).abs :=
    abs_mul_le_of_abs_le u.2.2 half.2.2 (dotQ n axes.2.2) hu.2.2
  have ht1 := abs_add_le t1 t2
  have ht2 := abs_add_le (t1 + t2) t3
  have htri : (t1 + t2 + t3).abs ≤ t1.abs + t2.abs + t3.abs := by grind
  have hsum : t1.abs + t2.abs + t3.abs ≤ reachQ half axes n := by
    unfold reachQ
    change t1.abs + t2.abs + t3.abs ≤
      half.1 * (dotQ n axes.1).abs +
        half.2.1 * (dotQ n axes.2.1).abs +
          half.2.2 * (dotQ n axes.2.2).abs
    grind
  exact Rat.le_trans htri hsum

/-- Separating-axis pruning for arbitrary interior points: a centre gap
exceeding the sum of support radii prevents any interior point pair from
sharing a projection on `n`. -/
theorem separated_inside_points
    (cA : V3Q) (cB : V3Q) (halfA : V3Q) (axesA : M3Q)
    (halfB : V3Q) (axesB : M3Q) (n uA uB : V3Q)
    (huA : inBox halfA uA) (huB : inBox halfB uB)
    (hsep : reachQ halfA axesA n + reachQ halfB axesB n <
      (dotQ n (qsub cB cA)).abs) :
    dotQ n (qsub (qadd cB (localPoint axesB uB))
                 (qadd cA (localPoint axesA uA))) ≠ 0 := by
  intro hzero
  have hA := insideProjectionBound halfA axesA n uA huA
  have hB := insideProjectionBound halfB axesB n uB huB
  let d := dotQ n (qsub cB cA)
  let e := dotQ n (localPoint axesB uB) - dotQ n (localPoint axesA uA)
  have hsplit :
      dotQ n (qsub (qadd cB (localPoint axesB uB))
                   (qadd cA (localPoint axesA uA))) = d + e := by
    unfold d e dotQ qsub qadd localPoint qadd qsmul
    grind
  rw [hsplit] at hzero
  have hrel : e.abs ≤ reachQ halfA axesA n + reachQ halfB axesB n := by
    have htri : e.abs ≤ (dotQ n (localPoint axesB uB)).abs +
        (dotQ n (localPoint axesA uA)).abs := by
      unfold e
      exact abs_sub_le (dotQ n (localPoint axesB uB))
        (dotQ n (localPoint axesA uA))
    have hsum : (dotQ n (localPoint axesB uB)).abs +
        (dotQ n (localPoint axesA uA)).abs ≤
        reachQ halfA axesA n + reachQ halfB axesB n := by
      grind
    exact Rat.le_trans htri hsum
  have hdm : d = -e := by
    unfold d e at *
    grind
  have hdle : d.abs ≤ e.abs := by
    rw [hdm, Rat.abs_neg]
    exact Rat.le_refl
  have hdr : d.abs ≤ reachQ halfA axesA n + reachQ halfB axesB n :=
    Rat.le_trans hdle hrel
  have hsep' : reachQ halfA axesA n + reachQ halfB axesB n < d.abs := hsep
  exact (Rat.not_lt.2 hdr) hsep'

/-- Inflated-envelope pruning: if every actual point `uA` lies in the inflated
box `inflate halfA b` and the inflated box's centre gap to B exceeds the
inflated reach sum, then no actual point of A can coincide with any point of
B along the swept SAT axis. -/
theorem inflated_separation_prunes
    (cA : V3Q) (cB : V3Q) (halfA : V3Q) (axesA : M3Q)
    (halfB : V3Q) (axesB : M3Q) (n uA uB : V3Q) (b : Rat)
    (huA : inBox (inflate halfA b) uA) (huB : inBox halfB uB)
    (hsep : reachQ (inflate halfA b) axesA n + reachQ halfB axesB n <
      (dotQ n (qsub cB cA)).abs) :
    dotQ n (qsub (qadd cB (localPoint axesB uB))
                 (qadd cA (localPoint axesA uA))) ≠ 0 :=
  separated_inside_points cA cB (inflate halfA b) axesA halfB axesB n uA uB
    huA huB hsep

#print axioms inflate_nonneg
#print axioms inflated_contains_shifted
#print axioms inflate_mono
#print axioms dotQ_localPoint
#print axioms abs_mul_le_of_abs_le
#print axioms insideProjectionBound
#print axioms separated_inside_points
#print axioms inflated_separation_prunes

end TritEngine.RotatingSweepKernel