import TritEngine.Basic

/-!
# Oriented-box query kernel (round 116)

Algebraic skeleton for the integer oriented-box query helpers added in
`crates/trit-world/src/obb.rs`, `obb_queries.rs`, `world_queries.rs` and
`world_casts.rs`:

* **Rotated broad-phase envelope** (`rotated_extents_mm` / `Body::broad_aabb`):
  the reach along one world axis is the sum of `half_j * |axis_j|` in
  millionths, rounded up by `(reach + 10^6 - 1) / 10^6`. `ceilMillion_spec`
  records the ceiling identity; `cornerFitsEnvelope` shows every signed corner
  coordinate in millionths lies inside the rounded envelope;
  `envelope_within_sum_half` shows that for unit axes (each component at most
  `10^6` millionths) the rounded half extent never exceeds `hx + hy + hz`.
* **Sphere / point local distance** (`local_box_distance_sq` /
  `sphere_overlaps_oriented_box`): `localDistSq_eq_zero_iff_inside` shows that
  the squared local distance is zero exactly when every local coordinate lies
  in `[-half, half]`, which is the sphere-centre test in the box's local frame.
* **Ray local transform** (`ray_oriented_box_hit`): a rotation matrix is linear
  over `Rat` (`matVec_add`, `matVec_smul`), so
  `matVec (origin + t*dir) = matVec origin + t*matVec dir`
  (`ray_local_parameter`). Rotation therefore preserves the ray parameter `t`
  when the ray is moved into the box's local slab frame.
-/

namespace TritEngine.ObbQueryKernel

open TritEngine

def MILLION : Int := 1000000

def absI (x : Int) : Int := if x < 0 then -x else x

theorem absI_nonneg (x : Int) : 0 ≤ absI x := by
  unfold absI
  split <;> omega

theorem absI_of_nonneg {x : Int} (h : 0 ≤ x) : absI x = x := by
  unfold absI
  have : ¬ x < 0 := by omega
  simp [this]

theorem int_sq_nonneg (x : Int) : 0 ≤ x * x := by
  by_cases h : 0 ≤ x
  · exact Int.mul_nonneg h h
  · have h' : 0 ≤ -x := by omega
    have hm := Int.mul_nonneg h' h'
    grind

theorem int_sq_pos_of_ne_zero {x : Int} (hx : x ≠ 0) : 0 < x * x := by
  have h0 := int_sq_nonneg x
  have hne : x * x ≠ 0 := by
    intro h
    apply hx
    have : x = 0 ∨ x = 0 := Int.mul_eq_zero.mp h
    exact this.elim id id
  omega

theorem absI_mul_le (h a bound : Int) (hh : 0 ≤ h) (ha : absI a ≤ bound) :
    absI (h * a) ≤ h * bound := by
  unfold absI at ha ⊢
  by_cases hneg : a < 0
  · rw [ite_eq_left hneg] at ha
    by_cases hz : h = 0
    · simp [hz]
    · have hpos : 0 < h := by omega
      have hy : h * a < 0 := Int.mul_neg_of_pos_of_neg hpos hneg
      rw [ite_eq_left hy]
      have hle : -(h * a) = h * (-a) := by grind
      rw [hle]
      exact Int.mul_le_mul_of_nonneg_left ha hh
  · rw [ite_eq_right hneg] at ha
    have ha0 : 0 ≤ a := by omega
    have hge : 0 ≤ h * a := Int.mul_nonneg hh ha0
    rw [ite_eq_right (by omega : ¬ h * a < 0)]
    exact Int.mul_le_mul_of_nonneg_left ha hh

def envelopeReach (h axis : Vec3) : Int :=
  absI (h.x * axis.x) + absI (h.y * axis.y) + absI (h.z * axis.z)

def cornerDot (h s axis : Vec3) : Int :=
  s.x * h.x * axis.x + s.y * h.y * axis.y + s.z * h.z * axis.z

def ceilMillion (reach : Int) : Int := (reach + MILLION - 1) / MILLION

theorem ceilMillion_spec (reach : Int) :
    reach ≤ MILLION * ceilMillion reach ∧
      MILLION * ceilMillion reach < reach + MILLION := by
  unfold ceilMillion MILLION
  have h1 := Int.ediv_mul_le (a := reach + 1000000 - 1) (b := 1000000) (by decide)
  have h2 := Int.lt_ediv_add_one_mul_self (a := reach + 1000000 - 1) (b := 1000000) (by decide)
  constructor <;> omega

theorem mul_absI_le (s y : Int) (hs1 : -1 ≤ s) (hs2 : s ≤ 1) :
    -absI y ≤ s * y ∧ s * y ≤ absI y := by
  by_cases hy : y < 0
  · have hpos : 0 ≤ -y := by omega
    have hlow := Int.mul_le_mul_of_nonneg_right hs1 hpos
    have hup := Int.mul_le_mul_of_nonneg_right hs2 hpos
    unfold absI
    simp [hy]
    constructor <;> grind
  · have hy0 : 0 ≤ y := by omega
    have hlow := Int.mul_le_mul_of_nonneg_right hs1 hy0
    have hup := Int.mul_le_mul_of_nonneg_right hs2 hy0
    unfold absI
    simp [hy]
    constructor <;> grind

theorem axis_term_bound (s h a : Int) (hs1 : -1 ≤ s) (hs2 : s ≤ 1) :
    -absI (h * a) ≤ s * h * a ∧ s * h * a ≤ absI (h * a) := by
  have := mul_absI_le s (h * a) hs1 hs2
  constructor
  · have heq : s * (h * a) = s * h * a := by grind
    rw [← heq]
    exact this.1
  · have heq : s * (h * a) = s * h * a := by grind
    rw [← heq]
    exact this.2

theorem cornerFitsEnvelope (h s axis : Vec3)
    (hs1 : -1 ≤ s.x ∧ s.x ≤ 1) (hs2 : -1 ≤ s.y ∧ s.y ≤ 1)
    (hs3 : -1 ≤ s.z ∧ s.z ≤ 1) :
    -(MILLION * ceilMillion (envelopeReach h axis)) ≤ cornerDot h s axis ∧
      cornerDot h s axis ≤ MILLION * ceilMillion (envelopeReach h axis) := by
  have b1 := axis_term_bound s.x h.x axis.x hs1.1 hs1.2
  have b2 := axis_term_bound s.y h.y axis.y hs2.1 hs2.2
  have b3 := axis_term_bound s.z h.z axis.z hs3.1 hs3.2
  have cs := (ceilMillion_spec (envelopeReach h axis)).1
  unfold cornerDot envelopeReach at *
  constructor <;> omega

theorem envelope_within_sum_half (h axis : Vec3)
    (hh1 : 0 ≤ h.x) (hh2 : 0 ≤ h.y) (hh3 : 0 ≤ h.z)
    (ha1 : absI axis.x ≤ MILLION) (ha2 : absI axis.y ≤ MILLION)
    (ha3 : absI axis.z ≤ MILLION) :
    ceilMillion (envelopeReach h axis) ≤ h.x + h.y + h.z := by
  have hm1 := absI_mul_le h.x axis.x MILLION hh1 ha1
  have hm2 := absI_mul_le h.y axis.y MILLION hh2 ha2
  have hm3 := absI_mul_le h.z axis.z MILLION hh3 ha3
  have cs := (ceilMillion_spec (envelopeReach h axis)).2
  unfold envelopeReach MILLION at *
  omega

def axisExcess (p h : Int) : Int :=
  if h < p then p - h else if p < -h then -h - p else 0

def localDistSq (p h : Vec3) : Int :=
  axisExcess p.x h.x * axisExcess p.x h.x +
    axisExcess p.y h.y * axisExcess p.y h.y +
      axisExcess p.z h.z * axisExcess p.z h.z

theorem axisExcess_nonneg {p h : Int} (_hh : 0 ≤ h) : 0 ≤ axisExcess p h := by
  unfold axisExcess
  by_cases h1 : h < p
  · rw [ite_eq_left h1]
    omega
  · by_cases h2 : p < -h
    · rw [ite_eq_right h1, ite_eq_left h2]
      omega
    · rw [ite_eq_right h1, ite_eq_right h2]
      omega

theorem axisExcess_eq_zero_iff {p h : Int} (_hh : 0 ≤ h) :
    axisExcess p h = 0 ↔ -h ≤ p ∧ p ≤ h := by
  unfold axisExcess
  by_cases h1 : h < p
  · rw [ite_eq_left h1]
    constructor <;> intro _ <;> omega
  · rw [ite_eq_right h1]
    by_cases h2 : p < -h
    · rw [ite_eq_left h2]
      constructor <;> intro _ <;> omega
    · rw [ite_eq_right h2]
      simp
      omega

theorem localDistSq_eq_zero_iff_inside (p h : Vec3)
    (hh1 : 0 ≤ h.x) (hh2 : 0 ≤ h.y) (hh3 : 0 ≤ h.z) :
    localDistSq p h = 0 ↔
      -h.x ≤ p.x ∧ p.x ≤ h.x ∧ -h.y ≤ p.y ∧ p.y ≤ h.y ∧
        -h.z ≤ p.z ∧ p.z ≤ h.z := by
  unfold localDistSq
  constructor
  · intro h0
    let a := axisExcess p.x h.x * axisExcess p.x h.x
    let b := axisExcess p.y h.y * axisExcess p.y h.y
    let c := axisExcess p.z h.z * axisExcess p.z h.z
    have ha : 0 ≤ a := int_sq_nonneg _
    have hb : 0 ≤ b := int_sq_nonneg _
    have hc : 0 ≤ c := int_sq_nonneg _
    change a + b + c = 0 at h0
    have ea : a = 0 := by omega
    have eb : b = 0 := by omega
    have ec : c = 0 := by omega
    have e1 : axisExcess p.x h.x = 0 := by
      by_cases hz : axisExcess p.x h.x = 0
      · exact hz
      · have hp := int_sq_pos_of_ne_zero hz
        change 0 < a at hp
        omega
    have e2 : axisExcess p.y h.y = 0 := by
      by_cases hz : axisExcess p.y h.y = 0
      · exact hz
      · have hp := int_sq_pos_of_ne_zero hz
        change 0 < b at hp
        omega
    have e3 : axisExcess p.z h.z = 0 := by
      by_cases hz : axisExcess p.z h.z = 0
      · exact hz
      · have hp := int_sq_pos_of_ne_zero hz
        change 0 < c at hp
        omega
    have i1 := (axisExcess_eq_zero_iff (p := p.x) (h := h.x) hh1).1 e1
    have i2 := (axisExcess_eq_zero_iff (p := p.y) (h := h.y) hh2).1 e2
    have i3 := (axisExcess_eq_zero_iff (p := p.z) (h := h.z) hh3).1 e3
    omega
  · intro hi
    have e1 := (axisExcess_eq_zero_iff (p := p.x) (h := h.x) hh1).2 (by omega)
    have e2 := (axisExcess_eq_zero_iff (p := p.y) (h := h.y) hh2).2 (by omega)
    have e3 := (axisExcess_eq_zero_iff (p := p.z) (h := h.z) hh3).2 (by omega)
    rw [e1, e2, e3]
    decide

abbrev V3Q := Rat × Rat × Rat
abbrev M3Q := V3Q × V3Q × V3Q

def qadd (a b : V3Q) : V3Q := (a.1 + b.1, a.2.1 + b.2.1, a.2.2 + b.2.2)

def qsmul (t : Rat) (v : V3Q) : V3Q := (t * v.1, t * v.2.1, t * v.2.2)

def matVec (m : M3Q) (v : V3Q) : V3Q :=
  (m.1.1 * v.1 + m.1.2.1 * v.2.1 + m.1.2.2 * v.2.2,
   m.2.1.1 * v.1 + m.2.1.2.1 * v.2.1 + m.2.1.2.2 * v.2.2,
   m.2.2.1 * v.1 + m.2.2.2.1 * v.2.1 + m.2.2.2.2 * v.2.2)

theorem matVec_add (m : M3Q) (a b : V3Q) :
    matVec m (qadd a b) = qadd (matVec m a) (matVec m b) := by
  unfold matVec qadd
  grind

theorem matVec_smul (m : M3Q) (t : Rat) (v : V3Q) :
    matVec m (qsmul t v) = qsmul t (matVec m v) := by
  unfold matVec qsmul
  simp only [Rat.mul_add, Rat.mul_comm]
  grind

theorem ray_local_parameter (m : M3Q) (o d : V3Q) (t : Rat) :
    matVec m (qadd o (qsmul t d)) = qadd (matVec m o) (qsmul t (matVec m d)) := by
  rw [matVec_add, matVec_smul]

#print axioms ceilMillion_spec
#print axioms cornerFitsEnvelope
#print axioms envelope_within_sum_half
#print axioms localDistSq_eq_zero_iff_inside
#print axioms matVec_add
#print axioms matVec_smul
#print axioms ray_local_parameter

end TritEngine.ObbQueryKernel