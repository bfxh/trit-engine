import TritEngine.NsWind

/-!
# Integer contact rounding and angular orientation step (round 115)

Algebraic skeleton for two integer-layer operations of `trit-world`:

* **Inelastic momentum exchange** (`crates/trit-sim/src/sim/space_impulse.rs`,
  `apply_impulse`): the common velocity after a face contact is the total
  momentum divided by the total mass, using Rust's truncating integer
  division (Lean `Int.tdiv`). The momentum defect `M·v - P = P.tmod M` is
  strictly smaller than the total mass in magnitude, and the common speed
  differs from the exact rational centre-of-mass speed by less than 1 mm/s.
  For the round-114 unequal-mass case `m = 1, 2; v = 1000, 0` the defect is
  exactly 1 kg·mm/s (`q = 333`).
  - `commonVelocity_rounding_bound`: `|defect| < ma + mb` for any masses;
  - `commonVelocity_positive_defect`: approaching positive momentum loses at
    most `ma + mb - 1` kg·mm/s and never gains momentum;
  - `commonVelocity_error_lt_one`: the exact f64/common speed lies within
    1 mm/s of the truncated integer speed;
  - `unequal_mass_example`: `commonVelocity 1 2 1000 0 = 333` and the defect
    is `1`;
  - `resolvedCommon_fixed_a` / `resolvedCommon_fixed_b`: an immovable side
    (`mass = 0`) dictates the common velocity exactly, as in the Rust branch.
* **Angular-impulse orientation step** (`crates/trit-world/src/body_math.rs`,
  `integrate_orientation`): the small-angle delta quaternion
  `(ω·dt/2, 1)` (normalised) rotates a vector by
  `rotateSmall θ v = ((1-|θ|²/4)v + (θ·v)/2·θ + θ×v) / (1+|θ|²/4)`.
  - `rotateSmall_zero`: a zero angular step leaves every vector unchanged;
  - `rotateSmall_preserves_normSq`: the step is an exact rational rotation
    (length is preserved), so an angular impulse only changes the axis, not
    the orientation norm;
  - `rotateSmall_euler_residual`: the step equals the first-order update
    `v + θ×v` plus an explicit residual, which splits into a degree-two part
    `-(2a)v + (b/2)θ` and a degree-three part `-a·(θ×v)`;
  - `quadraticResidual_smul` / `cubicResidual_smul`: scaling the angular step
    by `s` scales the leading error by `s²` and the quaternion cubic term by
    `s³`, so splitting the tick shrinks the small-angle error accordingly.
-/

namespace TritEngine.IntegerContactKernel

open TritEngine.NsWind

/-! ## Integer inelastic momentum exchange -/

/-- Truncating momentum average, matching Rust `(ma·va + mb·vb) / (ma + mb)`
on `i128` and `i64` (division toward zero). -/
def commonVelocity (ma mb va vb : Int) : Int :=
  (ma * va + mb * vb).tdiv (ma + mb)

/-- Momentum of the two bodies before the exchange. -/
def contactMomentum (ma mb va vb : Int) : Int :=
  ma * va + mb * vb

/-- Momentum lost by rounding the common velocity: `P - (ma+mb)·q`. -/
def momentumDefect (ma mb va vb : Int) : Int :=
  contactMomentum ma mb va vb - (ma + mb) * commonVelocity ma mb va vb

/-- The Rust branch with the two masses: positive masses use the truncating
momentum average; a zero mass side dictates its own velocity. -/
def resolvedCommon (ma mb va vb : Int) : Int :=
  if ma = 0 then va
  else if mb = 0 then vb
  else commonVelocity ma mb va vb

/-- Remainder of truncating division lies strictly between `-b` and `b`. -/
theorem tmod_bounds {a b : Int} (hb : 0 < b) : -b < a.tmod b ∧ a.tmod b < b := by
  have hmodnat : (a.tmod b).natAbs < b.natAbs := by
    rw [Int.natAbs_tmod]
    exact Nat.mod_lt _ (Int.natAbs_pos.mpr (by omega))
  have hcast : ((a.tmod b).natAbs : Int) < ((b.natAbs : Nat) : Int) := by
    exact_mod_cast hmodnat
  have h1 : ((a.tmod b).natAbs : Int) < b := by
    simpa [Int.natAbs_of_nonneg (by omega : (0 : Int) ≤ b)] using hcast
  rcases Int.natAbs_eq (a.tmod b) with h | h <;> omega

/-- Any nonzero total mass: the momentum defect is strictly smaller in
magnitude than the total mass. -/
theorem commonVelocity_rounding_bound {ma mb va vb : Int} (hm : ma + mb ≠ 0) :
    (momentumDefect ma mb va vb).natAbs < (ma + mb).natAbs := by
  unfold momentumDefect contactMomentum commonVelocity
  have hdef : ma * va + mb * vb - (ma + mb) * ((ma * va + mb * vb).tdiv (ma + mb))
      = (ma * va + mb * vb).tmod (ma + mb) := by
    have hsum := Int.mul_tdiv_add_tmod (ma * va + mb * vb) (ma + mb)
    grind
  rw [hdef, Int.natAbs_tmod]
  exact Nat.mod_lt _ (Int.natAbs_pos.mpr hm)

/-- With non-negative momentum and positive total mass, the truncating average
never creates momentum and loses strictly less than the total mass. -/
theorem commonVelocity_positive_defect {ma mb va vb : Int}
    (hP : 0 ≤ ma * va + mb * vb) (hM : 0 < ma + mb) :
    0 ≤ momentumDefect ma mb va vb ∧ momentumDefect ma mb va vb < ma + mb := by
  unfold momentumDefect contactMomentum commonVelocity
  have hdef : ma * va + mb * vb - (ma + mb) * ((ma * va + mb * vb).tdiv (ma + mb))
      = (ma * va + mb * vb).tmod (ma + mb) := by
    have hsum := Int.mul_tdiv_add_tmod (ma * va + mb * vb) (ma + mb)
    grind
  rw [hdef]
  exact ⟨Int.tmod_nonneg (ma + mb) hP, Int.tmod_lt_of_pos (ma * va + mb * vb) hM⟩

/-- The exact centre-of-mass speed lies within 1 mm/s of the truncated
integer common speed. -/
theorem commonVelocity_error_lt_one {ma mb va vb : Int} (hM : 0 < ma + mb) :
    let P := ma * va + mb * vb
    let M := ma + mb
    let q := P.tdiv M
    (P : Rat) / (M : Rat) - (q : Rat) < 1 ∧
      -(1 : Rat) < (P : Rat) / (M : Rat) - (q : Rat) := by
  intro P M q
  let r := P.tmod M
  have hsum : M * q + r = P := Int.mul_tdiv_add_tmod P M
  have hP : (P : Rat) = (M : Rat) * (q : Rat) + (r : Rat) := by
    exact_mod_cast hsum.symm
  have hMrat : (0 : Rat) < (M : Rat) := by exact_mod_cast hM
  have hMne : (M : Rat) ≠ 0 := by grind
  have hdiff : (P : Rat) / (M : Rat) - (q : Rat) = (r : Rat) / (M : Rat) := by
    rw [hP, Rat.div_def, Rat.div_def]
    have hinv : (M : Rat) * (M : Rat)⁻¹ = 1 := Rat.mul_inv_cancel _ hMne
    grind
  have hr : -(M : Rat) < (r : Rat) ∧ (r : Rat) < (M : Rat) := by
    have hb := tmod_bounds (a := P) (b := M) hM
    dsimp only [r]
    constructor
    · exact_mod_cast hb.1
    · exact_mod_cast hb.2
  rw [hdiff]
  constructor
  · have hinv : 0 < (M : Rat)⁻¹ := Rat.inv_pos.mpr hMrat
    have hmul := Rat.mul_lt_mul_of_pos_right hr.2 hinv
    rw [Rat.div_def]
    have hright : (M : Rat) * (M : Rat)⁻¹ = 1 := Rat.mul_inv_cancel _ hMne
    grind
  · have hinv : 0 < (M : Rat)⁻¹ := Rat.inv_pos.mpr hMrat
    have hmul := Rat.mul_lt_mul_of_pos_right hr.1 hinv
    rw [Rat.div_def]
    have hright : (-(M : Rat)) * (M : Rat)⁻¹ = -1 := by
      rw [Rat.neg_mul, Rat.mul_inv_cancel _ hMne]
    grind

/-- Round-114 unequal-mass face contact: total momentum 1000 over mass 3
gives common speed 333, losing exactly 1 kg·mm/s. -/
theorem unequal_mass_example :
    commonVelocity 1 2 1000 0 = 333 ∧ momentumDefect 1 2 1000 0 = 1 := by
  decide

/-- A fixed body `a` (`mass = 0`) keeps its velocity and the other side takes
it, matching the explicit Rust branch. -/
theorem resolvedCommon_fixed_a (mb va vb : Int) :
    resolvedCommon 0 mb va vb = va := by
  unfold resolvedCommon
  simp

/-- A fixed body `b` (`mass = 0`) dictates its own velocity when `a` is
movable. -/
theorem resolvedCommon_fixed_b {ma va vb : Int} (hma : ma ≠ 0) :
    resolvedCommon ma 0 va vb = vb := by
  unfold resolvedCommon
  simp [hma]

/-- Positive masses go through the truncating momentum average. -/
theorem resolvedCommon_positive {ma mb va vb : Int} (hma : ma ≠ 0) (hmb : mb ≠ 0) :
    resolvedCommon ma mb va vb = commonVelocity ma mb va vb := by
  unfold resolvedCommon
  simp [hma, hmb]

/-! ## Angular-impulse orientation step -/

/-- A 3-vector over exact rationals. -/
@[ext] structure V3 where
  x : Rat
  y : Rat
  z : Rat
  deriving DecidableEq, Repr

def vadd (a b : V3) : V3 := ⟨a.x + b.x, a.y + b.y, a.z + b.z⟩

def vscale (s : Rat) (a : V3) : V3 := ⟨s * a.x, s * a.y, s * a.z⟩

def dot (a b : V3) : Rat := a.x * b.x + a.y * b.y + a.z * b.z

def cross (a b : V3) : V3 :=
  ⟨a.y * b.z - a.z * b.y, a.z * b.x - a.x * b.z, a.x * b.y - a.y * b.x⟩

def normSq (v : V3) : Rat := dot v v

/-- `|θ|² / 4`, the squared vector part of the unnormalised delta quaternion
`(θ/2, 1)` built by `integrate_orientation`. -/
def halfAngleNormSq (theta : V3) : Rat :=
  (theta.x * theta.x + theta.y * theta.y + theta.z * theta.z) / 4

/-- The denominator `1 + |θ|²/4` of the delta quaternion rotation. -/
def stepDenom (theta : V3) : Rat := 1 + halfAngleNormSq theta

theorem stepDenom_pos (theta : V3) : 0 < stepDenom theta := by
  unfold stepDenom halfAngleNormSq
  have hx := rat_sq_nn theta.x
  have hy := rat_sq_nn theta.y
  have hz := rat_sq_nn theta.z
  have hxy := Rat.add_nonneg hx hy
  have hsum : 0 ≤ theta.x * theta.x + theta.y * theta.y + theta.z * theta.z :=
    Rat.add_nonneg hxy hz
  have h4inv : 0 < (4 : Rat)⁻¹ := Rat.inv_pos.mpr (by decide)
  have hquarter : 0 ≤ (theta.x * theta.x + theta.y * theta.y + theta.z * theta.z) / 4 := by
    rw [Rat.div_def]
    exact Rat.mul_nonneg hsum (by grind)
  grind

/-- Exact rational rotation for the `integrate_orientation` small-angle delta
quaternion `(θ/2, 1)`, normalised by `1 + |θ|²/4`. -/
def rotateSmall (theta v : V3) : V3 :=
  let a := halfAngleNormSq theta
  let b := dot theta v
  let c := cross theta v
  let d := stepDenom theta
  ⟨((1 - a) * v.x + (b / 2) * theta.x + c.x) / d,
   ((1 - a) * v.y + (b / 2) * theta.y + c.y) / d,
   ((1 - a) * v.z + (b / 2) * theta.z + c.z) / d⟩

/-- First-order (Euler) update `v + θ × v`. -/
def eulerStep (theta v : V3) : V3 := vadd v (cross theta v)

/-- Numerator of the second-order residual of the small-angle rotation. -/
def residualNumerator (theta v : V3) : V3 :=
  let a := halfAngleNormSq theta
  let b := dot theta v
  let c := cross theta v
  ⟨-(2 * a) * v.x + (b / 2) * theta.x - a * c.x,
   -(2 * a) * v.y + (b / 2) * theta.y - a * c.y,
   -(2 * a) * v.z + (b / 2) * theta.z - a * c.z⟩

/-- A zero angular step leaves every vector unchanged. -/
theorem rotateSmall_zero (v : V3) : rotateSmall ⟨0, 0, 0⟩ v = v := by
  have hD : stepDenom ⟨0, 0, 0⟩ = 1 := by
    unfold stepDenom halfAngleNormSq
    grind
  unfold rotateSmall
  rw [hD]
  unfold halfAngleNormSq dot cross
  dsimp only
  ext <;> grind

/-- Dividing three components by `d` preserves their sum of squares when
the numerator sum of squares is `(v·v)·d²`. -/
theorem norm_of_scaled_components {vx vy vz nx ny nz d : Rat}
    (hN : nx * nx + ny * ny + nz * nz = (vx * vx + vy * vy + vz * vz) * (d * d))
    (hd : d ≠ 0) :
    (nx * d⁻¹) * (nx * d⁻¹) + (ny * d⁻¹) * (ny * d⁻¹) + (nz * d⁻¹) * (nz * d⁻¹)
      = vx * vx + vy * vy + vz * vz := by
  have hinv2 : d⁻¹ * d⁻¹ = (d * d)⁻¹ := (Rat.inv_mul_rev d d).symm
  have hfac : (nx * d⁻¹) * (nx * d⁻¹) + (ny * d⁻¹) * (ny * d⁻¹) + (nz * d⁻¹) * (nz * d⁻¹)
      = (nx * nx + ny * ny + nz * nz) * (d⁻¹ * d⁻¹) := by grind
  have hd2 : d * d ≠ 0 := by grind
  rw [hfac, hinv2, hN, Rat.mul_assoc, Rat.mul_inv_cancel _ hd2, Rat.mul_one]

/-- The small-angle delta step preserves vector length exactly: it is a
rotation, so an angular impulse never changes the orientation norm. -/
theorem rotateSmall_preserves_normSq (theta v : V3) :
    normSq (rotateSmall theta v) = normSq v := by
  let a := halfAngleNormSq theta
  let b := dot theta v
  let c := cross theta v
  let d := stepDenom theta
  let nx := (1 - a) * v.x + (b / 2) * theta.x + c.x
  let ny := (1 - a) * v.y + (b / 2) * theta.y + c.y
  let nz := (1 - a) * v.z + (b / 2) * theta.z + c.z
  have hd : d ≠ 0 := by
    dsimp only [d]
    have hpos := stepDenom_pos theta
    grind
  have hN : nx * nx + ny * ny + nz * nz
      = (v.x * v.x + v.y * v.y + v.z * v.z) * (d * d) := by
    dsimp only [nx, ny, nz, a, b, c, d]
    unfold stepDenom
    unfold halfAngleNormSq dot cross
    dsimp only
    grind
  have hcomp : rotateSmall theta v = ⟨nx / d, ny / d, nz / d⟩ := by
    unfold rotateSmall
    rfl
  rw [hcomp]
  unfold normSq dot
  dsimp only
  rw [Rat.div_def, Rat.div_def, Rat.div_def]
  exact norm_of_scaled_components hN hd

/-- One vector component of the small-angle step: the exact rotation divided
by `1 + a` equals the Euler term plus `(1 + a)⁻¹` times the residual
numerator. -/
theorem small_step_component {a b tx vx cx : Rat} (hd : 1 + a ≠ 0) :
    ((1 - a) * vx + (b * 2⁻¹) * tx + cx) * (1 + a)⁻¹
      = (vx + cx) + (1 + a)⁻¹ * (-(2 * a) * vx + (b * 2⁻¹) * tx - a * cx) := by
  have hN : (1 - a) * vx + (b * 2⁻¹) * tx + cx
      = (vx + cx) * (1 + a) + (-(2 * a) * vx + (b * 2⁻¹) * tx - a * cx) := by
    grind
  rw [hN, Rat.add_mul, Rat.mul_assoc, Rat.mul_inv_cancel _ hd, Rat.mul_one,
    Rat.mul_comm _ ((1 + a)⁻¹)]

/-- Exact split: the small-angle step equals `v + θ×v` plus the residual
numerator divided by `1 + |θ|²/4`. -/
theorem rotateSmall_euler_residual (theta v : V3) :
    rotateSmall theta v =
      vadd (eulerStep theta v) (vscale ((stepDenom theta)⁻¹) (residualNumerator theta v)) := by
  have hd : 1 + halfAngleNormSq theta ≠ 0 := by
    have hpos := stepDenom_pos theta
    unfold stepDenom at hpos
    grind
  unfold rotateSmall eulerStep vadd vscale residualNumerator
  dsimp only
  apply V3.ext
  · simp only [Rat.div_def, stepDenom]
    exact small_step_component (a := halfAngleNormSq theta) (b := dot theta v)
      (tx := theta.x) (vx := v.x) (cx := (cross theta v).x) hd
  · simp only [Rat.div_def, stepDenom]
    exact small_step_component (a := halfAngleNormSq theta) (b := dot theta v)
      (tx := theta.y) (vx := v.y) (cx := (cross theta v).y) hd
  · simp only [Rat.div_def, stepDenom]
    exact small_step_component (a := halfAngleNormSq theta) (b := dot theta v)
      (tx := theta.z) (vx := v.z) (cx := (cross theta v).z) hd

/-- Scaling a vector scales the dot product. -/
theorem dot_vscale (s : Rat) (a b : V3) :
    dot (vscale s a) b = s * dot a b := by
  unfold dot vscale
  dsimp only
  grind

/-- Scaling the left factor of a cross product scales the result. -/
theorem cross_vscale (s : Rat) (a b : V3) :
    cross (vscale s a) b = vscale s (cross a b) := by
  unfold cross vscale
  dsimp only
  ext <;> grind

/-- `|θ|²/4` is quadratic in the angular step. -/
theorem halfAngleNormSq_vscale (s : Rat) (a : V3) :
    halfAngleNormSq (vscale s a) = s * s * halfAngleNormSq a := by
  unfold halfAngleNormSq vscale
  dsimp only
  grind

/-- Degree-two part of the residual: `-(2a)v + (b/2)θ`. -/
def quadraticResidual (theta v : V3) : V3 :=
  let a := halfAngleNormSq theta
  let b := dot theta v
  ⟨-(2 * a) * v.x + (b / 2) * theta.x,
   -(2 * a) * v.y + (b / 2) * theta.y,
   -(2 * a) * v.z + (b / 2) * theta.z⟩

/-- Degree-three part of the residual: `-a·(θ×v)`, the `|θ|²·(θ×v)` term of
the exact quaternion rotation. -/
def cubicResidual (theta v : V3) : V3 :=
  let a := halfAngleNormSq theta
  let c := cross theta v
  ⟨-(a * c.x), -(a * c.y), -(a * c.z)⟩

/-- The residual numerator splits into its degree-two and degree-three
parts. -/
theorem residualNumerator_decomposes (theta v : V3) :
    residualNumerator theta v = vadd (quadraticResidual theta v) (cubicResidual theta v) := by
  unfold residualNumerator quadraticResidual cubicResidual vadd
  dsimp only
  ext <;> grind

/-- The degree-two residual is homogeneous of degree two in `θ`: halving the
angular step quarters this part of the small-angle error. -/
theorem quadraticResidual_smul (s : Rat) (theta v : V3) :
    quadraticResidual (vscale s theta) v = vscale (s * s) (quadraticResidual theta v) := by
  unfold quadraticResidual
  rw [halfAngleNormSq_vscale, dot_vscale]
  simp only [vscale, Rat.div_def]
  have hx : -(2 * (s * s * halfAngleNormSq theta)) * v.x
      = s * s * (-(2 * halfAngleNormSq theta) * v.x) := by
    have h : -(2 * (s * s * halfAngleNormSq theta))
        = s * s * (-(2 * halfAngleNormSq theta)) := by grind
    rw [h, Rat.mul_assoc]
  have hy : -(2 * (s * s * halfAngleNormSq theta)) * v.y
      = s * s * (-(2 * halfAngleNormSq theta) * v.y) := by
    have h : -(2 * (s * s * halfAngleNormSq theta))
        = s * s * (-(2 * halfAngleNormSq theta)) := by grind
    rw [h, Rat.mul_assoc]
  have hz : -(2 * (s * s * halfAngleNormSq theta)) * v.z
      = s * s * (-(2 * halfAngleNormSq theta) * v.z) := by
    have h : -(2 * (s * s * halfAngleNormSq theta))
        = s * s * (-(2 * halfAngleNormSq theta)) := by grind
    rw [h, Rat.mul_assoc]
  have ht : ∀ (t : Rat),
      (s * dot theta v * 2⁻¹) * (s * t) = s * s * (dot theta v * 2⁻¹ * t) := by
    intro t
    grind
  ext
  · dsimp only
    rw [hx, ht, Rat.mul_add]
  · dsimp only
    rw [hy, ht, Rat.mul_add]
  · dsimp only
    rw [hz, ht, Rat.mul_add]

/-- The degree-three residual is homogeneous of degree three in `θ`: halving
the angular step divides this part by eight. -/
theorem cubicResidual_smul (s : Rat) (theta v : V3) :
    cubicResidual (vscale s theta) v = vscale (s * s * s) (cubicResidual theta v) := by
  unfold cubicResidual
  rw [halfAngleNormSq_vscale, cross_vscale]
  simp only [vscale]
  have hc : ∀ (cx : Rat),
      -((s * s * halfAngleNormSq theta) * (s * cx))
        = s * s * s * -(halfAngleNormSq theta * cx) := by
    intro cx
    have hgrp : (s * s * halfAngleNormSq theta) * (s * cx)
        = (s * s * s) * (halfAngleNormSq theta * cx) := by grind
    rw [hgrp, Rat.mul_neg]
  ext
  · exact hc (cross theta v).x
  · exact hc (cross theta v).y
  · exact hc (cross theta v).z

#print axioms tmod_bounds
#print axioms commonVelocity_rounding_bound
#print axioms commonVelocity_positive_defect
#print axioms commonVelocity_error_lt_one
#print axioms unequal_mass_example
#print axioms resolvedCommon_fixed_a
#print axioms resolvedCommon_fixed_b
#print axioms resolvedCommon_positive
#print axioms stepDenom_pos
#print axioms norm_of_scaled_components
#print axioms rotateSmall_zero
#print axioms rotateSmall_preserves_normSq
#print axioms small_step_component
#print axioms rotateSmall_euler_residual
#print axioms dot_vscale
#print axioms cross_vscale
#print axioms halfAngleNormSq_vscale
#print axioms residualNumerator_decomposes
#print axioms quadraticResidual_smul
#print axioms cubicResidual_smul

end TritEngine.IntegerContactKernel