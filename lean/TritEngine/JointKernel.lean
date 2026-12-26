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

end TritEngine.JointKernel