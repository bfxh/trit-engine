import Std

namespace TritEngine.NsFloat

open Float.Model.UnpackedFloat (Accuracy ExtendedMantissa)

def Describes (accuracy : Accuracy) (m : Nat) (x : Rat) : Prop :=
  match accuracy with
  | .exact => x = m
  | .inexact .lt => (m : Rat) < x ∧ x < (m : Rat) + 1/2
  | .inexact .eq => x = (m : Rat) + 1/2
  | .inexact .gt => (m : Rat) + 1/2 < x ∧ x < (m : Rat) + 1

theorem nearest_even_half_ulp (accuracy : Accuracy) (m : Nat) (x : Rat)
    (h : Describes accuracy m x) :
    -(1/2 : Rat) ≤ (accuracy.roundToNearestEven m : Rat) - x ∧
      (accuracy.roundToNearestEven m : Rat) - x ≤ 1/2 := by
  cases accuracy with
  | exact => simp [Describes] at h; simp [Accuracy.roundToNearestEven, h]; grind
  | inexact order =>
    cases order with
    | lt => simp [Describes] at h; simp [Accuracy.roundToNearestEven]; grind
    | eq =>
      have hm : m % 2 = 0 ∨ m % 2 = 1 := by omega
      rcases hm with hm | hm <;> simp [Describes] at h <;>
        simp [Accuracy.roundToNearestEven, hm] <;> grind
    | gt => simp [Describes] at h; simp [Accuracy.roundToNearestEven]; grind

theorem nearest_even_tie (m : Nat) :
    (Accuracy.inexact .eq |>.roundToNearestEven m) % 2 = 0 := by
  simp only [Accuracy.roundToNearestEven]
  omega

theorem rounding_does_not_drop_a_whole_ulp (accuracy : Accuracy) (m : Nat) :
    m ≤ accuracy.roundToNearestEven m ∧ accuracy.roundToNearestEven m ≤ m + 1 := by
  cases accuracy with
  | exact => simp [Accuracy.roundToNearestEven]
  | inexact order => cases order <;> simp [Accuracy.roundToNearestEven] <;> omega

theorem scaled_half_ulp (accuracy : Accuracy) (m : Nat) (x hstep : Rat)
    (hx : Describes accuracy m x) (hh : 0 ≤ hstep) :
    -hstep/2 ≤ (accuracy.roundToNearestEven m : Rat)*hstep - x*hstep ∧
      (accuracy.roundToNearestEven m : Rat)*hstep - x*hstep ≤ hstep/2 := by
  have he := nearest_even_half_ulp accuracy m x hx
  have hlo := Rat.mul_nonneg hh (show 0 ≤ (accuracy.roundToNearestEven m : Rat)-x+1/2 by grind)
  have hhi := Rat.mul_nonneg hh (show 0 ≤ 1/2-((accuracy.roundToNearestEven m : Rat)-x) by grind)
  grind

def project32 (u pnext p dt dx : Float32) : Float32 :=
  u - dt * ((pnext - p) / dx)

def project32Model (u pnext p dt dx : Float32.Model) : Float32.Model :=
  u - dt * ((pnext - p) / dx)

theorem projection_uses_ieee_model (u pnext p dt dx : Float32) :
    (project32 u pnext p dt dx).toModel =
      project32Model u.toModel pnext.toModel p.toModel dt.toModel dx.toModel := by
  rfl

def coupled32 (enabled : Bool) (base delta weight scale : Float32) : Float32 :=
  if enabled then base + delta * weight / scale else base

theorem disabled_coupling_preserves_bits (base delta weight scale : Float32) :
    (coupled32 false base delta weight scale).toBits = base.toBits := by
  rfl

theorem projection_reference_one :
    (project32 (Float32.ofBits 0x3f800000) (Float32.ofBits 0x40000000)
      (Float32.ofBits 0x3f800000) (Float32.ofBits 0x3f000000)
      (Float32.ofBits 0x3f800000)).toBits = 0x3f000000 := by decide

theorem signed_zero_reference :
    (Float32.ofBits 0x80000000).toBits = 0x80000000 := by decide

theorem subnormal_reference :
    (Float32.ofBits 0x00000001 + Float32.ofBits 0x00000001).toBits = 0x00000002 := by decide

theorem ties_even_reference :
    (Float32.ofBits 0x3f800000 + Float32.ofBits 0x33800000).toBits = 0x3f800000 := by decide

theorem overflow_reference :
    (Float32.ofBits 0x7f7fffff * Float32.ofBits 0x40000000).toBits = 0x7f800000 := by decide

def mZero : Float32.Model := Float32.Model.ofBits 0x00000000
def mOne : Float32.Model := Float32.Model.ofBits 0x3f800000

def f32Zero : Float32 := Float32.ofBits 0x00000000
def f32One : Float32 := Float32.ofBits 0x3f800000

def NormalOrZeroBits (b : UInt32) : Bool :=
  let n := b.toNat
  let e := (n >>> 23) % 256
  let m := n % 8388608
  (e == 0 && m == 0) || (Nat.ble 1 e && Nat.ble e 254)

def SubnormalBits (b : UInt32) : Bool :=
  let n := b.toNat
  let e := (n >>> 23) % 256
  let m := n % 8388608
  e == 0 && m != 0

def FiniteBits (b : UInt32) : Bool :=
  Nat.blt ((b.toNat >>> 23) % 256) 255

def NormalOrZero (x : Float32.Model) : Bool := NormalOrZeroBits x.toBits

def projectStages (u pnext p dt dx : Float32.Model) :
    Float32.Model × Float32.Model × Float32.Model :=
  let d := pnext - p
  let g := d / dx
  (d, g, u - dt * g)

theorem project_stages_eq_model (u pnext p dt dx : Float32.Model) :
    (projectStages u pnext p dt dx).2.2 = project32Model u pnext p dt dx := by
  rfl

def project32FmaModel (u pnext p dt dx : Float32.Model) : Float32.Model :=
  Float32.Model.fma (-dt) ((pnext - p) / dx) u

def projectFmaStages (u pnext p dt dx : Float32.Model) :
    Float32.Model × Float32.Model × Float32.Model :=
  let d := pnext - p
  let g := d / dx
  (d, g, Float32.Model.fma (-dt) g u)

theorem project_fma_stages_eq_model (u pnext p dt dx : Float32.Model) :
    (projectFmaStages u pnext p dt dx).2.2 = project32FmaModel u pnext p dt dx := by
  rfl

structure Jacobi6 (α : Type) where
  p0 : α
  w0 : α
  p1 : α
  w1 : α
  p2 : α
  w2 : α
  p3 : α
  w3 : α
  p4 : α
  w4 : α
  p5 : α
  w5 : α

section GenericJacobi
variable {α : Type} [HAdd α α α] [HSub α α α] [HMul α α α] [HDiv α α α]

def jacobiStages (z o : α) (pcenter div dx dt omega denom : α) (a : Jacobi6 α) :
    α × α × α × α :=
  let s1 := (z + a.p0*a.w0) + a.p1*a.w1
  let s2 := (s1 + a.p2*a.w2) + a.p3*a.w3
  let s3 := (s2 + a.p4*a.w4) + a.p5*a.w5
  let rhs := div / dt
  let nxt := (s3 - rhs * dx * dx) / denom
  (s3, rhs, nxt, pcenter * (o - omega) + nxt * omega)
end GenericJacobi

def jacobi32 (pcenter div dx dt omega denom : Float32) (a : Jacobi6 Float32) : Float32 :=
  (jacobiStages f32Zero f32One pcenter div dx dt omega denom a).2.2.2

def jacobi32Model (pcenter div dx dt omega denom : Float32.Model) (a : Jacobi6 Float32.Model) : Float32.Model :=
  (jacobiStages mZero mOne pcenter div dx dt omega denom a).2.2.2

theorem jacobi_uses_ieee_model (pcenter div dx dt omega denom : Float32) (a : Jacobi6 Float32) :
    (jacobi32 pcenter div dx dt omega denom a).toModel =
      jacobi32Model pcenter.toModel div.toModel dx.toModel dt.toModel omega.toModel denom.toModel
        ⟨a.p0.toModel, a.w0.toModel, a.p1.toModel, a.w1.toModel, a.p2.toModel, a.w2.toModel,
          a.p3.toModel, a.w3.toModel, a.p4.toModel, a.w4.toModel, a.p5.toModel, a.w5.toModel⟩ := by
  rfl

/-- WGSL `mix(x, y, a)` 编译为 SPIR-V `FMix`；在本机 GPU 的 `IeeeRte` 控制下实测等价于单次舍入 `fma(a, y - x, x)`。 -/
def jacobiMixStages (z o : Float32.Model) (pcenter div dx dt omega denom : Float32.Model)
    (a : Jacobi6 Float32.Model) : Float32.Model × Float32.Model × Float32.Model × Float32.Model :=
  let st := jacobiStages z o pcenter div dx dt omega denom a
  let nxt := st.2.2.1
  (st.1, st.2.1, nxt, Float32.Model.fma omega (nxt - pcenter) pcenter)

def jacobiMix32Model (pcenter div dx dt omega denom : Float32.Model) (a : Jacobi6 Float32.Model) : Float32.Model :=
  (jacobiMixStages mZero mOne pcenter div dx dt omega denom a).2.2.2

theorem jacobi_mix_stages_first_three_eq (z o pcenter div dx dt omega denom : Float32.Model)
    (a : Jacobi6 Float32.Model) :
    (jacobiMixStages z o pcenter div dx dt omega denom a).1 = (jacobiStages z o pcenter div dx dt omega denom a).1 ∧
      (jacobiMixStages z o pcenter div dx dt omega denom a).2.1 = (jacobiStages z o pcenter div dx dt omega denom a).2.1 ∧
      (jacobiMixStages z o pcenter div dx dt omega denom a).2.2.1 = (jacobiStages z o pcenter div dx dt omega denom a).2.2.1 := by
  exact ⟨rfl, rfl, rfl⟩

def coupleStagesModel (enabled : Bool) (base delta weight scale : Float32.Model) :
    Float32.Model × Float32.Model × Float32.Model :=
  if enabled then
    let m := delta * weight
    let q := m / scale
    (m, q, base + q)
  else
    (mZero, mZero, base)

def coupled32Model (enabled : Bool) (base delta weight scale : Float32.Model) : Float32.Model :=
  if enabled then base + delta * weight / scale else base

theorem couple_stages_eq_model (enabled : Bool) (base delta weight scale : Float32.Model) :
    (coupleStagesModel enabled base delta weight scale).2.2 =
      coupled32Model enabled base delta weight scale := by
  cases enabled <;> rfl

theorem coupled32_uses_ieee_model (enabled : Bool) (base delta weight scale : Float32) :
    (coupled32 enabled base delta weight scale).toModel =
      coupled32Model enabled base.toModel delta.toModel weight.toModel scale.toModel := by
  cases enabled <;> rfl

theorem disabled_coupling_model_preserves_bits (base delta weight scale : Float32.Model) :
    (coupled32Model false base delta weight scale).toBits = base.toBits := by
  rfl

theorem signed_zero_addition_not_bit_neutral :
    (Float32.Model.ofBits 0x80000000 + Float32.Model.ofBits 0x00000000).toBits = 0x00000000 ∧
      (Float32.Model.ofBits 0x80000000).toBits ≠ 0x00000000 := by
  decide

theorem fma_differs_from_separate :
    (Float32.Model.ofBits 0x3f8d3e43 - Float32.Model.ofBits 0x3c889aaa * Float32.Model.ofBits 0x3f8309af).toBits ≠
      (Float32.Model.fma (-(Float32.Model.ofBits 0x3c889aaa)) (Float32.Model.ofBits 0x3f8309af)
        (Float32.Model.ofBits 0x3f8d3e43)).toBits := by
  decide

theorem linear_step_error_bound (u g uHat gHat dt eu eg dtMax : Rat)
    (hu : u - eu ≤ uHat ∧ uHat ≤ u + eu)
    (hg : g - eg ≤ gHat ∧ gHat ≤ g + eg)
    (ht : 0 ≤ dt ∧ dt ≤ dtMax) (heg : 0 ≤ eg) (_heu : 0 ≤ eu) :
    u - dt*g - (eu + dtMax*eg) ≤ uHat - dt*gHat ∧
      uHat - dt*gHat ≤ u - dt*g + (eu + dtMax*eg) := by
  have hscale := Rat.mul_nonneg (show 0 ≤ dtMax - dt by grind) heg
  have hd0 := Rat.mul_nonneg ht.1 (show 0 ≤ gHat - g + eg by grind)
  have hd1 := Rat.mul_nonneg ht.1 (show 0 ≤ eg - (gHat - g) by grind)
  grind

theorem mean6_error_invariant (a b c d e f a' b' c' d' e' f' eps : Rat)
    (ha : a - eps ≤ a' ∧ a' ≤ a + eps) (hb : b - eps ≤ b' ∧ b' ≤ b + eps)
    (hc : c - eps ≤ c' ∧ c' ≤ c + eps) (hd : d - eps ≤ d' ∧ d' ≤ d + eps)
    (he : e - eps ≤ e' ∧ e' ≤ e + eps) (hf : f - eps ≤ f' ∧ f' ≤ f + eps) :
    (a+b+c+d+e+f)/6 - eps ≤ (a'+b'+c'+d'+e'+f')/6 ∧
      (a'+b'+c'+d'+e'+f')/6 ≤ (a+b+c+d+e+f)/6 + eps := by
  grind

theorem blend_error_bound (target x y t eps : Rat)
    (hx : x - eps ≤ target ∧ target ≤ x + eps)
    (hy : y - eps ≤ target ∧ target ≤ y + eps)
    (ht : 0 ≤ t ∧ t ≤ 1) :
    (1 - t)*x + t*y - eps ≤ target ∧ target ≤ (1 - t)*x + t*y + eps := by
  have h0 := Rat.mul_nonneg (show 0 ≤ 1 - t by grind) (show 0 ≤ target - x + eps by grind)
  have h1 := Rat.mul_nonneg (show 0 ≤ 1 - t by grind) (show 0 ≤ x + eps - target by grind)
  have h2 := Rat.mul_nonneg ht.1 (show 0 ≤ target - y + eps by grind)
  have h3 := Rat.mul_nonneg ht.1 (show 0 ≤ y + eps - target by grind)
  grind

theorem jacobi_blend_error_invariant (center nxt target omega eps : Rat)
    (hc : center - eps ≤ target ∧ target ≤ center + eps)
    (hn : nxt - eps ≤ target ∧ target ≤ nxt + eps)
    (ho : 0 ≤ omega ∧ omega ≤ 1) :
    center*(1 - omega) + nxt*omega - eps ≤ target ∧
      target ≤ center*(1 - omega) + nxt*omega + eps := by
  have h : center*(1 - omega) + nxt*omega = (1 - omega)*center + omega*nxt := by grind
  rw [h]
  exact blend_error_bound target center nxt omega eps hc hn ho

#print axioms nearest_even_half_ulp
#print axioms nearest_even_tie
#print axioms rounding_does_not_drop_a_whole_ulp
#print axioms scaled_half_ulp
#print axioms projection_uses_ieee_model
#print axioms disabled_coupling_preserves_bits
#print axioms projection_reference_one
#print axioms signed_zero_reference
#print axioms subnormal_reference
#print axioms ties_even_reference
#print axioms overflow_reference
#print axioms project_stages_eq_model
#print axioms project_fma_stages_eq_model
#print axioms jacobi_uses_ieee_model
#print axioms jacobi_mix_stages_first_three_eq
#print axioms couple_stages_eq_model
#print axioms coupled32_uses_ieee_model
#print axioms disabled_coupling_model_preserves_bits
#print axioms signed_zero_addition_not_bit_neutral
#print axioms fma_differs_from_separate
#print axioms linear_step_error_bound
#print axioms mean6_error_invariant
#print axioms blend_error_bound
#print axioms jacobi_blend_error_invariant

end TritEngine.NsFloat
