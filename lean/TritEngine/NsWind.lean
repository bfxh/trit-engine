import TritEngine.Ns3d

namespace TritEngine.NsWind

open TritEngine.Ns3d

abbrev V3 := Rat × Rat × Rat

def vadd (a b : V3) : V3 := (a.1+b.1, a.2.1+b.2.1, a.2.2+b.2.2)
def addField {n} (a b : Velocity n) : Velocity n := fun c => vadd (a c) (b c)
def weightedField {n} (w : Scalar n) (u : Velocity n) : Velocity n :=
  fun c => (w c*(u c).1, w c*(u c).2.1, w c*(u c).2.2)

theorem divergence_add {n} (a b : Velocity n) (h : Rat) (c : Cell n) :
    divergence (addField a b) h c = divergence a h c + divergence b h c := by
  simp [divergence, addField, vadd]
  grind

def fadeCorrection {n} (w : Scalar n) (u : Velocity n) (h : Rat) : Scalar n := fun c =>
  ((w c-w (left c))*(u (left c)).1 + (w c-w (down c))*(u (down c)).2.1
    + (w c-w (back c))*(u (back c)).2.2) * h

theorem fade_divergence {n} (w : Scalar n) (u : Velocity n) (h : Rat) (c : Cell n) :
    divergence (weightedField w u) h c =
      w c * divergence u h c + fadeCorrection w u h c := by
  simp [divergence, weightedField, fadeCorrection]
  grind

theorem total_pressure_rhs {n} (base delta : Velocity n) (p : Scalar n)
    (h dt : Rat) (hdt : dt ≠ 0) (c : Cell n) :
    divergence (project (addField base delta) p h dt) h c =
      dt * ((divergence base h c + divergence delta h c)/dt - laplacian p h c) := by
  rw [projection_divergence, divergence_add]
  grind

def coupled (enabled : Bool) (base delta w scale : Rat) : Rat :=
  if enabled then base + delta*w/scale else base

theorem disabled_identity (base delta w scale : Rat) :
    coupled false base delta w scale = base := by rfl

theorem zero_weight_identity (base delta scale : Rat) :
    coupled true base delta 0 scale = base := by
  unfold coupled
  simp only [↓reduceIte]
  rw [Rat.mul_zero, Rat.div_def, Rat.zero_mul, Rat.add_zero]

theorem meter_unit_identity (base delta w scale : Rat) (hs : scale ≠ 0) :
    (coupled true base delta w scale - base)*scale = delta*w := by
  simp only [coupled, ↓reduceIte]
  rw [Rat.div_def]
  grind

theorem scaled_delta_bound (base delta w scale bound : Rat) (hs : scale ≠ 0)
    (hd : -bound≤delta ∧ delta≤bound) (hw : 0≤w ∧ w≤1) (hb : 0≤bound) :
    -bound≤(coupled true base delta w scale-base)*scale ∧
      (coupled true base delta w scale-base)*scale≤bound := by
  rw [meter_unit_identity base delta w scale hs]
  have h0 := Rat.mul_nonneg hw.1 (show 0≤delta+bound by grind)
  have h1 := Rat.mul_nonneg hw.1 (show 0≤bound-delta by grind)
  have h2 := Rat.mul_nonneg hb (show 0≤1-w by grind)
  grind

def smoothWeight (t : Rat) : Rat := t*t*(3-2*t)

theorem smooth_weight_bounds (t : Rat) (ht : 0≤t ∧ t≤1) :
    0≤smoothWeight t ∧ smoothWeight t≤1 := by
  have h0 := Rat.mul_nonneg ht.1 ht.1
  have h1 := Rat.mul_nonneg h0 (show 0≤3-2*t by grind)
  have h2 : 0≤1-t := by grind
  have h3 := Rat.mul_nonneg h2 h2
  have h4 := Rat.mul_nonneg h3 (show 0≤1+2*t by grind)
  unfold smoothWeight
  grind

def convective (u grad : V3) : Rat := u.1*grad.1 + u.2.1*grad.2.1 + u.2.2*grad.2.2

theorem convective_split (base delta gradBase gradDelta : V3) :
    convective (vadd base delta) (vadd gradBase gradDelta) =
      convective base gradBase + convective base gradDelta +
      convective delta gradBase + convective delta gradDelta := by
  simp [convective, vadd]
  grind

def nsResidual (timeDeriv : Rat) (u grad : V3) (pressureGrad lap force viscosity : Rat) : Rat :=
  timeDeriv + convective u grad + pressureGrad - viscosity*lap - force

theorem perturbation_residual (base delta gradBase gradDelta : V3)
    (ta td pa pd la ld fa fd nu : Rat) :
    nsResidual (ta+td) (vadd base delta) (vadd gradBase gradDelta) (pa+pd) (la+ld) (fa+fd) nu =
      nsResidual ta base gradBase pa la fa nu +
        (td + convective base gradDelta + convective delta gradBase + convective delta gradDelta
          + pd - nu*ld - fd) := by
  unfold nsResidual
  rw [convective_split]
  grind

def constantDelta : Velocity 1 := fun _ => (1,0,0)
def rampWeight : Scalar 1 := fun c => c.1.val

theorem fading_can_create_divergence :
    divergence constantDelta 1 ((1 : Fin 2), (0 : Fin 2), (0 : Fin 2)) = 0 ∧
      divergence (weightedField rampWeight constantDelta) 1 ((1 : Fin 2), (0 : Fin 2), (0 : Fin 2)) = 1 := by
  have hl : left ((1 : Fin 2), (0 : Fin 2), (0 : Fin 2)) = ((0 : Fin 2), (0 : Fin 2), (0 : Fin 2)) := by
    simp [left, prev]
  have hd : down ((1 : Fin 2), (0 : Fin 2), (0 : Fin 2)) = ((1 : Fin 2), (1 : Fin 2), (0 : Fin 2)) := by
    simp [down, prev]
  have hb : back ((1 : Fin 2), (0 : Fin 2), (0 : Fin 2)) = ((1 : Fin 2), (0 : Fin 2), (1 : Fin 2)) := by
    simp [back, prev]
  simp only [divergence]
  rw [hl, hd, hb]
  simp [weightedField, constantDelta, rampWeight]
  grind


theorem rat_sq_nn (x : Rat) : 0 ≤ x*x := by
  by_cases h : 0 ≤ x
  · exact Rat.mul_nonneg h h
  · have h1 := Rat.mul_nonneg (show 0 ≤ -x by grind) (show 0 ≤ -x by grind)
    have he : (-x)*(-x) = x*x := by grind
    grind

theorem rat_div_pos {a b : Rat} (ha : 0 < a) (hb : 0 < b) : 0 < a / b := by
  rw [Rat.div_def]
  exact Rat.mul_pos ha (Rat.inv_pos.mpr hb)

theorem rat_div_nonneg {a b : Rat} (ha : 0 ≤ a) (hb : 0 < b) : 0 ≤ a / b := by
  rw [Rat.div_def]
  have hi : 0 ≤ b⁻¹ := by have h := Rat.inv_pos.mpr hb; grind
  exact Rat.mul_nonneg ha hi

theorem div_mul_cancel' (a w : Rat) (hw : w ≠ 0) : (a / w) * w = a := by
  rw [Rat.div_def, Rat.mul_assoc, Rat.inv_mul_cancel w hw, Rat.mul_one]

theorem div_le_of_le_mul {x w c : Rat} (hw : 0 < w) (hx : x ≤ c * w) : x / w ≤ c := by
  have hw0 : w ≠ 0 := by grind
  have hi : 0 ≤ w⁻¹ := by have h := Rat.inv_pos.mpr hw; grind
  have h := Rat.mul_le_mul_of_nonneg_right hx hi
  have hre : c * w * w⁻¹ = c := by
    rw [Rat.mul_assoc, Rat.mul_inv_cancel w hw0, Rat.mul_one]
  rw [hre, ← Rat.div_def] at h
  exact h

theorem le_div_of_mul_le {x w c : Rat} (hw : 0 < w) (hx : c * w ≤ x) : c ≤ x / w := by
  have hw0 : w ≠ 0 := by grind
  have hi : 0 ≤ w⁻¹ := by have h := Rat.inv_pos.mpr hw; grind
  have h := Rat.mul_le_mul_of_nonneg_right hx hi
  have hre : c * w * w⁻¹ = c := by
    rw [Rat.mul_assoc, Rat.mul_inv_cancel w hw0, Rat.mul_one]
  rw [hre, ← Rat.div_def] at h
  exact h

theorem le_upper_of_sq {x w : Rat} (hw : 0 < w) (h : x*x ≤ w*w) : x ≤ w := by
  by_cases hx : x ≤ w
  · exact hx
  · have hxx : w < x := by grind
    have hp := Rat.mul_pos (show 0 < x - w by grind) (show 0 < x + w by grind)
    have he : (x - w)*(x + w) = x*x - w*w := by grind
    grind

theorem abs_le_of_sq_le {x w : Rat} (hw : 0 < w) (h : x*x ≤ w*w) : -w ≤ x ∧ x ≤ w := by
  have h1 : x ≤ w := le_upper_of_sq hw h
  have hnx : (-x)*(-x) ≤ w*w := by
    have he : (-x)*(-x) = x*x := by grind
    rw [he]
    exact h
  have h2 : -x ≤ w := le_upper_of_sq hw hnx
  grind

theorem ratio_in_unit {x w : Rat} (hw : 0 < w) (h : x*x ≤ w*w) : -1 ≤ x/w ∧ x/w ≤ 1 := by
  have hs := abs_le_of_sq_le hw h
  constructor
  · apply le_div_of_mul_le hw
    grind
  · apply div_le_of_le_mul hw
    grind

theorem mul_unit_le_of_nonneg {a s S : Rat} (h1 : -1 ≤ a ∧ a ≤ 1) (h2 : 0 ≤ s ∧ s ≤ S) :
    -S ≤ a*s ∧ a*s ≤ S := by
  have hup := Rat.mul_le_mul_of_nonneg_right h1.2 h2.1
  have hlo := Rat.mul_le_mul_of_nonneg_right h1.1 h2.1
  grind

theorem mul_unit_signed {a s S : Rat} (ha : -1 ≤ a ∧ a ≤ 1) (hs : -S ≤ s ∧ s ≤ S) (_hS : 0 ≤ S) :
    -S ≤ a*s ∧ a*s ≤ S := by
  by_cases hs0 : 0 ≤ s
  · exact mul_unit_le_of_nonneg ha (show 0 ≤ s ∧ s ≤ S by grind)
  · have h := mul_unit_le_of_nonneg ha (show 0 ≤ -s ∧ -s ≤ S by grind)
    have he : a*(-s) = -(a*s) := by grind
    rw [he] at h
    grind

theorem mul_unit_interval {a b : Rat} (ha : -1 ≤ a ∧ a ≤ 1) (hb : -1 ≤ b ∧ b ≤ 1) :
    -1 ≤ a*b ∧ a*b ≤ 1 := by
  by_cases hb0 : 0 ≤ b
  · have hup := Rat.mul_le_mul_of_nonneg_right ha.2 hb0
    have hlo := Rat.mul_le_mul_of_nonneg_right ha.1 hb0
    grind
  · have h := mul_unit_le_of_nonneg ha (show 0 ≤ -b ∧ -b ≤ 1 by constructor <;> grind)
    have he : a*(-b) = -(a*b) := by grind
    rw [he] at h
    grind

theorem abs_mul_le_prod_of_bounds {k f K F : Rat}
    (hk : -K ≤ k ∧ k ≤ K) (hK : 0 ≤ K) (hf : 0 ≤ f ∧ f ≤ F) (_hF : 0 ≤ F) :
    -K*F ≤ k*f ∧ k*f ≤ K*F := by
  have h1 := Rat.mul_le_mul_of_nonneg_right hk.1 hf.1
  have h2 := Rat.mul_le_mul_of_nonneg_right hk.2 hf.1
  have h3 := Rat.mul_le_mul_of_nonneg_left hf.2 hK
  grind

def vsub (a b : V3) : V3 := (a.1-b.1, a.2.1-b.2.1, a.2.2-b.2.2)

def subField {n} (a b : Velocity n) : Velocity n := fun c => vsub (a c) (b c)

theorem divergence_sub {n} (a b : Velocity n) (h : Rat) (c : Cell n) :
    divergence (subField a b) h c = divergence a h c - divergence b h c := by
  simp [divergence, subField, vsub]
  grind

theorem const_field_div_free {n} (v : V3) (h : Rat) (c : Cell n) :
    divergence (fun _ => v) h c = 0 := by
  simp [divergence]
  grind

def mixField {n} (a b : Velocity n) (w : Scalar n) : Velocity n := fun c =>
  (blend (a c).1 (b c).1 (w c), blend (a c).2.1 (b c).2.1 (w c), blend (a c).2.2 (b c).2.2 (w c))

theorem mix_divergence {n} (a b : Velocity n) (w : Scalar n) (h : Rat) (c : Cell n) :
    divergence (mixField a b w) h c =
      (1 - w c)*divergence a h c + w c*divergence b h c +
        fadeCorrection w (subField b a) h c := by
  simp [divergence, mixField, fadeCorrection, subField, vsub, blend]
  grind

theorem two_div_free_fields_window_blend_divergent :
    divergence (fun _ => (1, 0, 0) : Velocity 1) 1 ((1 : Fin 2), (0 : Fin 2), (0 : Fin 2)) = 0 ∧
      divergence (fun _ => (3, 0, 0) : Velocity 1) 1 ((1 : Fin 2), (0 : Fin 2), (0 : Fin 2)) = 0 ∧
      divergence (mixField (fun _ => (1, 0, 0)) (fun _ => (3, 0, 0)) rampWeight) 1
        ((1 : Fin 2), (0 : Fin 2), (0 : Fin 2)) = 2 := by
  have hl : left ((1 : Fin 2), (0 : Fin 2), (0 : Fin 2)) = ((0 : Fin 2), (0 : Fin 2), (0 : Fin 2)) := by
    simp [left, prev]
  have hd : down ((1 : Fin 2), (0 : Fin 2), (0 : Fin 2)) = ((1 : Fin 2), (1 : Fin 2), (0 : Fin 2)) := by
    simp [down, prev]
  have hb : back ((1 : Fin 2), (0 : Fin 2), (0 : Fin 2)) = ((1 : Fin 2), (0 : Fin 2), (1 : Fin 2)) := by
    simp [back, prev]
  simp only [divergence]
  rw [hl, hd, hb]
  simp [mixField, rampWeight, blend]
  grind

def boundaryLayerField {n} (dirX dirZ speed : Rat) (bl : Nat → Rat) : Velocity n := fun c =>
  (dirX * speed * bl c.2.1.val, 0, dirZ * speed * bl c.2.1.val)

theorem boundary_layer_divergence_zero {n} (dirX dirZ speed : Rat) (bl : Nat → Rat) (invDx : Rat)
    (c : Cell n) :
    divergence (boundaryLayerField dirX dirZ speed bl) invDx c = 0 := by
  rcases c with ⟨x, y, z⟩
  simp [divergence, boundaryLayerField, left, down, back]
  grind

def maskField {n} (mask : Velocity n) (u : Velocity n) : Velocity n := fun c =>
  ((u c).1 * (mask c).1, (u c).2.1 * (mask c).2.1, (u c).2.2 * (mask c).2.2)

def projectMasked {n} (u : Velocity n) (p : Scalar n) (mask : Velocity n) (invDx dt : Rat) : Velocity n :=
  fun c => maskField mask (project u p invDx dt) c

theorem project_total_eq_base_plus_perturb {n} (base delta : Velocity n) (p : Scalar n)
    (invDx dt : Rat) :
    project (addField base delta) p invDx dt = addField base (project delta p invDx dt) := by
  funext c
  apply Prod.ext
  · simp [project, addField, vadd, gradient]
    grind
  · apply Prod.ext <;> simp [project, addField, vadd, gradient] <;> grind

theorem project_masked_add_base_eq {n} (base delta : Velocity n) (p : Scalar n) (mask : Velocity n)
    (invDx dt : Rat) :
    projectMasked (addField base delta) p mask invDx dt =
      maskField mask (addField base (project delta p invDx dt)) := by
  funext c
  apply Prod.ext
  · simp [projectMasked, maskField, project, addField, vadd, gradient]
    grind
  · apply Prod.ext <;> simp [projectMasked, maskField, project, addField, vadd, gradient] <;> grind

theorem perturb_only_leaves_base_divergence {n} (base delta : Velocity n) (p : Scalar n)
    (invDx dt : Rat) (hdt : dt ≠ 0) (c : Cell n)
    (hp : laplacian p invDx c = divergence delta invDx c / dt) :
    divergence (addField base (project delta p invDx dt)) invDx c = divergence base invDx c := by
  rw [divergence_add, projection_divergence, hp]
  grind

theorem total_rhs_cancels_total_divergence {n} (base delta : Velocity n) (p : Scalar n)
    (invDx dt : Rat) (hdt : dt ≠ 0) (c : Cell n)
    (hp : laplacian p invDx c = (divergence base invDx c + divergence delta invDx c) / dt) :
    divergence (addField base (project delta p invDx dt)) invDx c = 0 := by
  rw [divergence_add, projection_divergence, hp]
  grind

theorem total_project_divergence_zero {n} (base delta : Velocity n) (p : Scalar n)
    (invDx dt : Rat) (hdt : dt ≠ 0) (c : Cell n)
    (hp : laplacian p invDx c = (divergence base invDx c + divergence delta invDx c) / dt) :
    divergence (project (addField base delta) p invDx dt) invDx c = 0 := by
  rw [projection_divergence, divergence_add, hp]
  grind

def advectScalar {n} (u : Velocity n) (q : Scalar n) (invDx : Rat) : Scalar n := fun c =>
  (u c).1 * (q c - q (left c)) * invDx +
  (u c).2.1 * (q c - q (down c)) * invDx +
  (u c).2.2 * (q c - q (back c)) * invDx

theorem advection_add_split {n} (base delta : Velocity n) (qb qd : Scalar n) (invDx : Rat) (c : Cell n) :
    advectScalar (addField base delta) (fun c => qb c + qd c) invDx c =
      advectScalar base qb invDx c + advectScalar base qd invDx c +
        advectScalar delta qb invDx c + advectScalar delta qd invDx c := by
  simp [advectScalar, addField, vadd]
  grind

structure WindParams where
  cx : Rat
  cz : Rat
  t : Rat
  h : Rat
  rc0 : Rat
  vmax : Rat
  wmax : Rat
  amb : Rat
  wdx : Rat
  wdz : Rat
  ga : Rat
  suction : Rat
  tornadoOn : Bool

structure ValidWind (p : WindParams) : Prop where
  hpos : 0 < p.h
  vmax_nn : 0 ≤ p.vmax
  wmax_nn : 0 ≤ p.wmax
  amb_nn : 0 ≤ p.amb
  ga_nn : 0 ≤ p.ga
  suction_nn : 0 ≤ p.suction
  wdir_unit : p.wdx*p.wdx + p.wdz*p.wdz = 1

structure Transcend where
  sinF : Rat → Rat
  cosF : Rat → Rat
  expF : Rat → Rat
  powBl : Rat → Rat
  len2 : Rat → Rat → Rat

structure TranscendSpec (T : Transcend) : Prop where
  sin_bounds : ∀ x, -1 ≤ T.sinF x ∧ T.sinF x ≤ 1
  cos_bounds : ∀ x, -1 ≤ T.cosF x ∧ T.cosF x ≤ 1
  exp_pos : ∀ x, 0 < T.expF x
  exp_le_one_of_nonpos : ∀ x, x ≤ 0 → T.expF x ≤ 1
  powBl_bounds : ∀ u, 1/10 ≤ u → u ≤ 1 → 0 < T.powBl u ∧ T.powBl u ≤ 1
  len2_nonneg : ∀ x z, 0 ≤ T.len2 x z
  len2_sq : ∀ x z, (T.len2 x z)*(T.len2 x z) = x*x + z*z

def clampR (lo hi x : Rat) : Rat := max lo (min hi x)

theorem clampR_bounds {lo hi x : Rat} (h : lo ≤ hi) : lo ≤ clampR lo hi x ∧ clampR lo hi x ≤ hi := by
  unfold clampR
  grind

def smoothWeightWgsl (e0 e1 x : Rat) : Rat := smoothWeight (clampR 0 1 ((x - e0)/(e1 - e0)))

theorem smooth_weight_wgsl_bounds {e0 e1 x : Rat} (_he : e1 - e0 ≠ 0) :
    0 ≤ smoothWeightWgsl e0 e1 x ∧ smoothWeightWgsl e0 e1 x ≤ 1 := by
  unfold smoothWeightWgsl
  exact smooth_weight_bounds _ (clampR_bounds (by grind : (0 : Rat) ≤ 1))

def axisXZ (T : Transcend) (p : WindParams) (y : Rat) : Rat × Rat :=
  let yn := y * (400 / max p.h 10)
  let u := clampR 0 (5/4) (y / p.h)
  let bend := (1 - (31/50)*u) * (p.h / 400)
  let bx := bend * (15 * T.sinF (yn*(11/1000) - p.t*(17/20)) + (65/10) * T.sinF (yn*(31/1000) + p.t*(19/10)))
  let bz := bend * (13 * T.cosF (yn*(9/1000) - p.t*(67/100)) + (55/10) * T.cosF (yn*(27/1000) + p.t*(29/20)))
  (p.cx + p.h*(35/1000)*T.sinF (p.t*(11/100)) + bx,
   p.cz + p.h*(22/1000)*T.cosF (p.t*(83/1000)) + bz)

def wdirLen (T : Transcend) (p : WindParams) : Rat := T.len2 (p.wdx + 1/10000) p.wdz

theorem le_add_right_of_nonneg {X Z : Rat} (hZ : 0 ≤ Z) : X ≤ X + Z := by
  have h : X + 0 ≤ X + Z := (Rat.add_le_add_left).mpr hZ
  rw [Rat.add_zero] at h
  exact h

theorem le_add_left_of_nonneg {X Z : Rat} (hX : 0 ≤ X) : Z ≤ X + Z := by
  have h : Z + 0 ≤ Z + X := (Rat.add_le_add_left).mpr hX
  rw [Rat.add_zero, Rat.add_comm Z X] at h
  exact h

theorem wdir_len_pos (T : Transcend) (ht : TranscendSpec T) (p : WindParams) (hv : ValidWind p) :
    0 < wdirLen T p := by
  have hnn : 0 ≤ wdirLen T p := ht.len2_nonneg (p.wdx + 1/10000) p.wdz
  have hsq : wdirLen T p * wdirLen T p =
      (p.wdx + 1/10000)*(p.wdx + 1/10000) + p.wdz*p.wdz := ht.len2_sq _ _
  have hwz : 0 ≤ p.wdz*p.wdz := rat_sq_nn p.wdz
  have hwu := hv.wdir_unit
  have hwdx2 : p.wdx*p.wdx ≤ 1 := by grind
  have hs1 : 0 ≤ (p.wdx - 1)*(p.wdx - 1) := rat_sq_nn (p.wdx - 1)
  have hs2 : 0 ≤ (p.wdx + 1)*(p.wdx + 1) := rat_sq_nn (p.wdx + 1)
  have hwlow : -1 ≤ p.wdx := by grind
  have hwhigh : p.wdx ≤ 1 := by grind
  have hpos2 : 0 < (p.wdx + 1/10000)*(p.wdx + 1/10000) + p.wdz*p.wdz := by
    have hexp : (p.wdx + 1/10000)*(p.wdx + 1/10000) + p.wdz*p.wdz =
        p.wdx*p.wdx + p.wdz*p.wdz + (1/5000)*p.wdx + 1/100000000 := by grind
    rw [hexp, hwu]
    grind
  by_cases hl0 : wdirLen T p = 0
  · rw [hl0] at hsq
    grind
  · grind

theorem wdir_len_ne_zero (T : Transcend) (ht : TranscendSpec T) (p : WindParams) (hv : ValidWind p) :
    wdirLen T p ≠ 0 := by
  have h := wdir_len_pos T ht p hv
  grind

def wdirOf (T : Transcend) (p : WindParams) : Rat × Rat :=
  ((p.wdx + 1/10000) / wdirLen T p, p.wdz / wdirLen T p)

theorem wdir_bounds (T : Transcend) (ht : TranscendSpec T) (p : WindParams) (hv : ValidWind p) :
    -1 ≤ (wdirOf T p).1 ∧ (wdirOf T p).1 ≤ 1 ∧
      -1 ≤ (wdirOf T p).2 ∧ (wdirOf T p).2 ≤ 1 := by
  have hwpos := wdir_len_pos T ht p hv
  have hsq : wdirLen T p * wdirLen T p =
      (p.wdx + 1/10000)*(p.wdx + 1/10000) + p.wdz*p.wdz := ht.len2_sq _ _
  have hwz : 0 ≤ p.wdz*p.wdz := rat_sq_nn p.wdz
  have hwx : 0 ≤ (p.wdx + 1/10000)*(p.wdx + 1/10000) := rat_sq_nn _
  have hx2' : (p.wdx + 1/10000)*(p.wdx + 1/10000) ≤
      (p.wdx + 1/10000)*(p.wdx + 1/10000) + p.wdz*p.wdz := le_add_right_of_nonneg hwz
  have hz2' : p.wdz*p.wdz ≤
      (p.wdx + 1/10000)*(p.wdx + 1/10000) + p.wdz*p.wdz := le_add_left_of_nonneg hwx
  have hx2 : (p.wdx + 1/10000)*(p.wdx + 1/10000) ≤ wdirLen T p * wdirLen T p := by
    rw [hsq]
    exact hx2'
  have hz2 : p.wdz*p.wdz ≤ wdirLen T p * wdirLen T p := by
    rw [hsq]
    exact hz2'
  have hxb := ratio_in_unit hwpos hx2
  have hzb := ratio_in_unit hwpos hz2
  unfold wdirOf
  exact ⟨hxb.1, hxb.2, hzb.1, hzb.2⟩

def blFactor (T : Transcend) (p : WindParams) (y : Rat) : Rat :=
  T.powBl (clampR (1/10) 1 (y / max (p.h*(1/4)) 10))

theorem blFactor_bounds (T : Transcend) (ht : TranscendSpec T) (p : WindParams) (_hv : ValidWind p)
    (y : Rat) :
    0 < blFactor T p y ∧ blFactor T p y ≤ 1 := by
  have hb := clampR_bounds (lo := 1/10) (hi := 1) (x := y / max (p.h*(1/4)) 10) (by grind)
  exact ht.powBl_bounds _ hb.1 hb.2

def boundaryLayerVel (T : Transcend) (p : WindParams) (y : Rat) : V3 :=
  let wd := wdirOf T p
  (wd.1 * p.amb * blFactor T p y, 0, wd.2 * p.amb * blFactor T p y)

theorem boundary_layer_vel_bounds (T : Transcend) (ht : TranscendSpec T) (p : WindParams)
    (hv : ValidWind p) (y : Rat) :
    -p.amb ≤ (boundaryLayerVel T p y).1 ∧ (boundaryLayerVel T p y).1 ≤ p.amb ∧
      (boundaryLayerVel T p y).2.1 = 0 ∧
      -p.amb ≤ (boundaryLayerVel T p y).2.2 ∧ (boundaryLayerVel T p y).2.2 ≤ p.amb := by
  have hwd := wdir_bounds T ht p hv
  have hbl := blFactor_bounds T ht p hv y
  have hab := hv.amb_nn
  have hbl1 : blFactor T p y ≥ 0 := by have h := hbl.1; grind
  have hbx : p.amb * blFactor T p y ≤ p.amb := by
    have h := Rat.mul_le_mul_of_nonneg_left hbl.2 hab
    grind
  have hbn : 0 ≤ p.amb * blFactor T p y := Rat.mul_nonneg hab hbl1
  have hwx1 : -1 ≤ (wdirOf T p).1 ∧ (wdirOf T p).1 ≤ 1 := by constructor <;> grind
  have hwz1 : -1 ≤ (wdirOf T p).2 ∧ (wdirOf T p).2 ≤ 1 := by constructor <;> grind
  have hx2 := mul_unit_le_of_nonneg hwx1 (show 0 ≤ p.amb * blFactor T p y ∧ p.amb * blFactor T p y ≤ p.amb from ⟨hbn, hbx⟩)
  have hz2 := mul_unit_le_of_nonneg hwz1 (show 0 ≤ p.amb * blFactor T p y ∧ p.amb * blFactor T p y ≤ p.amb from ⟨hbn, hbx⟩)
  unfold boundaryLayerVel
  try dsimp only
  have he1 : (wdirOf T p).1 * p.amb * blFactor T p y = (wdirOf T p).1 * (p.amb * blFactor T p y) := by grind
  have he2 : (wdirOf T p).2 * p.amb * blFactor T p y = (wdirOf T p).2 * (p.amb * blFactor T p y) := by grind
  rw [he1, he2]
  exact ⟨by grind, by grind, rfl, by grind, by grind⟩


def khTerm (p : WindParams) : Rat := (p.wmax / (p.h*(1/2))) * max p.rc0 4

def sTerm (p : WindParams) : Rat := (21/50)*p.vmax*p.suction

theorem khTerm_nonneg (p : WindParams) (hv : ValidWind p) : 0 ≤ khTerm p := by
  have hh : 0 < p.h*(1/2) := by have h := hv.hpos; grind
  have hrc : 0 ≤ max p.rc0 4 := by grind
  unfold khTerm
  exact Rat.mul_nonneg (rat_div_nonneg hv.wmax_nn hh) hrc

theorem sTerm_nonneg (p : WindParams) (hv : ValidWind p) : 0 ≤ sTerm p := by
  unfold sTerm
  have h1 := Rat.mul_nonneg (show (0 : Rat) ≤ 21/50 by grind) hv.vmax_nn
  exact Rat.mul_nonneg h1 hv.suction_nn


def vortexVtheta (p : WindParams) (r : Rat) : Rat :=
  if r ≤ max p.rc0 4 then p.vmax*r/max p.rc0 4 else p.vmax*max p.rc0 4/r

theorem vtheta_bounds (p : WindParams) (hv : ValidWind p) {r : Rat} (hr : 0 < r) :
    0 ≤ vortexVtheta p r ∧ vortexVtheta p r ≤ p.vmax := by
  have hrc0 : 0 < max p.rc0 4 := by grind
  have hvmax := hv.vmax_nn
  unfold vortexVtheta
  by_cases h : r ≤ max p.rc0 4
  · simp only [h]
    have hlo := rat_div_nonneg (Rat.mul_nonneg hvmax (show 0 ≤ r by grind)) hrc0
    have hhi : p.vmax*r ≤ p.vmax*max p.rc0 4 := Rat.mul_le_mul_of_nonneg_left h hvmax
    have hle : p.vmax*r/max p.rc0 4 ≤ p.vmax := div_le_of_le_mul hrc0 (by grind)
    constructor <;> grind
  · simp only [h]
    have hlo := rat_div_nonneg (Rat.mul_nonneg hvmax (show 0 ≤ max p.rc0 4 by grind)) hr
    have hhi : p.vmax*max p.rc0 4 ≤ p.vmax*r := Rat.mul_le_mul_of_nonneg_left (by grind) hvmax
    have hle : p.vmax*max p.rc0 4/r ≤ p.vmax := div_le_of_le_mul hr (by grind)
    constructor <;> grind


def vortexWup (p : WindParams) (py r : Rat) : Rat :=
  let u := py / (p.h*(1/2))
  if 0 < u ∧ u < 2 then
    let s := u*(2 - u)
    if r < max p.rc0 4 then
      let q := r / max p.rc0 4
      p.wmax*(1 - q*q)*s
    else 0
  else 0

theorem vortex_wup_bounds (p : WindParams) (hv : ValidWind p) {py r : Rat} (hr : 5/100 ≤ r) :
    0 ≤ vortexWup p py r ∧ vortexWup p py r ≤ p.wmax := by
  have hwmax := hv.wmax_nn
  have hrc0 : 0 < max p.rc0 4 := by grind
  unfold vortexWup
  try dsimp only
  by_cases huv : 0 < py / (p.h*(1/2)) ∧ py / (p.h*(1/2)) < 2
  · simp only [huv]
    try dsimp only
    generalize hu : py / (p.h*(1/2)) = u at huv ⊢
    by_cases hrq : r < max p.rc0 4
    · simp only [hrq]
      try dsimp only
      have hnn' : 0 ≤ u*(2 - u) := Rat.mul_nonneg (by grind) (by grind)
      have hsq := rat_sq_nn (u - 1)
      have hs1 : u*(2 - u) ≤ 1 := by grind
      generalize hq : r / max p.rc0 4 = q
      have hq0 : 0 < q := by rw [← hq]; exact rat_div_pos (by grind) hrc0
      have hq1 : q ≤ 1 := by rw [← hq]; exact div_le_of_le_mul hrc0 (by grind)
      have hqq0 : 0 ≤ q*q := rat_sq_nn q
      have hqq1 : q*q ≤ 1 := by
        have h := Rat.mul_le_mul_of_nonneg_right hq1 (show 0 ≤ q by grind)
        grind
      have hwq0 : 0 ≤ p.wmax*(1 - q*q) := Rat.mul_nonneg hwmax (by grind)
      have hwq1 : p.wmax*(1 - q*q) ≤ p.wmax := by
        have h := Rat.mul_le_mul_of_nonneg_left (show 1 - q*q ≤ (1 : Rat) by grind) hwmax
        grind
      have hmul0 := Rat.mul_nonneg hwq0 hnn'
      have hmul1 := Rat.mul_le_mul_of_nonneg_left hs1 hwq0
      constructor <;> grind
    · simp only [hrq]
      constructor <;> grind
  · simp only [huv]
    constructor <;> grind


theorem k_factor_bounds (p : WindParams) (hv : ValidWind p) {u : Rat} (hu : -1 ≤ 1 - u ∧ 1 - u ≤ 1) :
    -(p.wmax / (p.h*(1/2))) ≤ -p.wmax*(1 - u)/(p.h*(1/2)) ∧
      -p.wmax*(1 - u)/(p.h*(1/2)) ≤ p.wmax / (p.h*(1/2)) := by
  have hh : 0 < p.h*(1/2) := by have h := hv.hpos; grind
  have hm1 := Rat.mul_le_mul_of_nonneg_left hu.2 hv.wmax_nn
  have hm2 := Rat.mul_le_mul_of_nonneg_left hu.1 hv.wmax_nn
  constructor
  · apply le_div_of_mul_le hh
    have he : (-(p.wmax/(p.h*(1/2))))*(p.h*(1/2)) = -p.wmax := by
      have he1 : (-(p.wmax/(p.h*(1/2)))) = (-p.wmax)/(p.h*(1/2)) := by rw [Rat.div_def]; grind
      rw [he1, div_mul_cancel' _ _ (by grind)]
    rw [he]
    grind
  · apply div_le_of_le_mul hh
    rw [div_mul_cancel' _ _ (by grind)]
    grind

def vortexUr (p : WindParams) (py r : Rat) : Rat :=
  let u := py / (p.h*(1/2))
  if 0 < u ∧ u < 2 then
    let k := -p.wmax*(1 - u)/(p.h*(1/2))
    if r < max p.rc0 4 then
      let q := r / max p.rc0 4
      k*r*(1 - (1/2)*q*q)
    else
      k*max p.rc0 4*max p.rc0 4/(2*r)
  else 0


theorem vortex_ur_bounds (p : WindParams) (hv : ValidWind p) {py r : Rat} (hr : 5/100 ≤ r) :
    -khTerm p ≤ vortexUr p py r ∧ vortexUr p py r ≤ khTerm p := by
  have hkh := khTerm_nonneg p hv
  have hrc0 : 0 < max p.rc0 4 := by grind
  have hh : 0 < p.h*(1/2) := by have h := hv.hpos; grind
  have hwdiv : 0 ≤ p.wmax/(p.h*(1/2)) := rat_div_nonneg hv.wmax_nn hh
  have hkd : khTerm p = (p.wmax/(p.h*(1/2)))*max p.rc0 4 := rfl
  unfold vortexUr
  try dsimp only
  by_cases huv : 0 < py / (p.h*(1/2)) ∧ py / (p.h*(1/2)) < 2
  · simp only [huv]
    try dsimp only
    generalize hu : py / (p.h*(1/2)) = u at huv ⊢
    have hk0 := k_factor_bounds (u := u) p hv (by constructor <;> grind)
    generalize hKeq : p.wmax / (p.h*(1/2)) = K at hk0 hwdiv hkd ⊢
    generalize hkeq : -p.wmax*(1 - u)/(p.h*(1/2)) = k at hk0 ⊢
    by_cases hrq : r < max p.rc0 4
    · simp only [hrq]
      try dsimp only
      generalize hq : r / max p.rc0 4 = q
      have hq0 : 0 < q := by rw [← hq]; exact rat_div_pos (by grind) hrc0
      have hq1 : q ≤ 1 := by rw [← hq]; exact div_le_of_le_mul hrc0 (by grind)
      have hqq := Rat.mul_le_mul_of_nonneg_right hq1 (show 0 ≤ q by grind)
      have hqq0 : 0 ≤ q*q := rat_sq_nn q
      have hfac : 0 ≤ 1 - (1/2)*q*q ∧ 1 - (1/2)*q*q ≤ 1 := by
        constructor <;> grind
      have hkr := abs_mul_le_prod_of_bounds hk0 hwdiv
        (show 0 ≤ r ∧ r ≤ max p.rc0 4 by constructor <;> grind) (show (0 : Rat) ≤ max p.rc0 4 by grind)
      have hkrK : -(K*max p.rc0 4) ≤ k*r ∧ k*r ≤ K*max p.rc0 4 := by grind
      have hmul := abs_mul_le_prod_of_bounds hkrK (by grind) hfac (by grind : (0 : Rat) ≤ 1)
      constructor <;> grind
    · simp only [hrq]
      try dsimp only
      have hden : 0 < 2*r := by grind
      have hrc : max p.rc0 4 ≤ 2*r := by grind
      have hm1 := Rat.mul_le_mul_of_nonneg_right hk0.1 (show 0 ≤ max p.rc0 4 by grind)
      have hm2 := Rat.mul_le_mul_of_nonneg_right hk0.2 (show 0 ≤ max p.rc0 4 by grind)
      have hm1' := Rat.mul_le_mul_of_nonneg_right hm1 (show 0 ≤ max p.rc0 4 by grind)
      have hm2' := Rat.mul_le_mul_of_nonneg_right hm2 (show 0 ≤ max p.rc0 4 by grind)
      have hscale := Rat.mul_le_mul_of_nonneg_left hrc (show 0 ≤ K*max p.rc0 4 by grind)
      constructor
      · apply le_div_of_mul_le hden
        rw [hkd]
        grind
      · apply div_le_of_le_mul hden
        rw [hkd]
        grind
  · simp only [huv]
    constructor <;> grind


def windVortexVel (p : WindParams) (py relX relZ r : Rat) : V3 :=
  if r < 5/100 then
    (0, p.wmax*(3/10), 0)
  else
    (-(relZ / r)*vortexVtheta p r + (relX / r)*vortexUr p py r,
     vortexWup p py r,
     (relX / r)*vortexVtheta p r + (relZ / r)*vortexUr p py r)

theorem wind_vortex_bounds (p : WindParams) (hv : ValidWind p) (py relX relZ r : Rat)
    (hrl : r*r = relX*relX + relZ*relZ) :
    -(p.vmax + khTerm p) ≤ (windVortexVel p py relX relZ r).1 ∧
      (windVortexVel p py relX relZ r).1 ≤ p.vmax + khTerm p ∧
      0 ≤ (windVortexVel p py relX relZ r).2.1 ∧
      (windVortexVel p py relX relZ r).2.1 ≤ p.wmax ∧
      -(p.vmax + khTerm p) ≤ (windVortexVel p py relX relZ r).2.2 ∧
      (windVortexVel p py relX relZ r).2.2 ≤ p.vmax + khTerm p := by
  have hvmax := hv.vmax_nn
  have hwmax := hv.wmax_nn
  have hkh := khTerm_nonneg p hv
  unfold windVortexVel
  by_cases hcut : r < 5/100
  · simp only [hcut]
    try dsimp only
    have hw0 : 0 ≤ p.wmax*(3/10) := Rat.mul_nonneg hwmax (by grind)
    have hw1 : p.wmax*(3/10) ≤ p.wmax := by
      have h := Rat.mul_le_mul_of_nonneg_left (show (3/10 : Rat) ≤ 1 by grind) hwmax
      grind
    constructor <;> grind
  · simp only [hcut]
    try dsimp only
    have hr0 : 0 < r := by grind
    have hrx2 : relX*relX ≤ r*r := by have hs := rat_sq_nn relZ; grind
    have hrz2 : relZ*relZ ≤ r*r := by have hs := rat_sq_nn relX; grind
    generalize hrxE : relX / r = rx
    generalize hrzE : relZ / r = rz
    generalize hvtE : vortexVtheta p r = vt
    generalize hurE : vortexUr p py r = ur
    generalize hwupE : vortexWup p py r = wup
    have hrx : -1 ≤ rx ∧ rx ≤ 1 := by rw [← hrxE]; exact ratio_in_unit hr0 hrx2
    have hrz : -1 ≤ rz ∧ rz ≤ 1 := by rw [← hrzE]; exact ratio_in_unit hr0 hrz2
    have hvt0 := vtheta_bounds p hv hr0
    have hvt : 0 ≤ vt ∧ vt ≤ p.vmax := by rw [← hvtE]; exact hvt0
    have hvtS : -p.vmax ≤ vt ∧ vt ≤ p.vmax := by grind
    have huv : -khTerm p ≤ ur ∧ ur ≤ khTerm p := by rw [← hurE]; exact vortex_ur_bounds p hv (by grind)
    have huw : 0 ≤ wup ∧ wup ≤ p.wmax := by rw [← hwupE]; exact vortex_wup_bounds p hv (by grind)
    have hm1 := mul_unit_signed hrz (show -p.vmax ≤ -vt ∧ -vt ≤ p.vmax by constructor <;> grind) hvmax
    have hm2 := mul_unit_signed hrx (show -khTerm p ≤ ur ∧ ur ≤ khTerm p from huv) hkh
    have hm3 := mul_unit_signed hrx (show -p.vmax ≤ vt ∧ vt ≤ p.vmax from hvtS) hvmax
    have hm4 := mul_unit_signed hrz (show -khTerm p ≤ ur ∧ ur ≤ khTerm p from huv) hkh
    constructor <;> grind


def suctionRatio (p : WindParams) (sr : Rat) : Rat :=
  if sr ≤ max p.rc0 4*(7/25) then sr/(max p.rc0 4*(7/25)) else (max p.rc0 4*(7/25))/sr

def suctionSv (p : WindParams) (sr : Rat) : Rat := sTerm p * suctionRatio p sr

def suctionEv (T : Transcend) (p : WindParams) (sr : Rat) : Rat :=
  T.expF (-(sr*sr)/((max p.rc0 4*(7/25))*(max p.rc0 4*(7/25))*2))

theorem suction_ratio_bounds (p : WindParams) {sr : Rat} (hsr : 0 < sr) :
    0 ≤ suctionRatio p sr ∧ suctionRatio p sr ≤ 1 := by
  have hsrc0 : 0 < max p.rc0 4*(7/25) := by grind
  unfold suctionRatio
  by_cases h : sr ≤ max p.rc0 4*(7/25)
  · simp only [h]
    have h0 := rat_div_pos hsr hsrc0
    have h1 : sr/(max p.rc0 4*(7/25)) ≤ 1 := div_le_of_le_mul hsrc0 (by grind)
    constructor <;> grind
  · simp only [h]
    have h0 := rat_div_pos hsrc0 hsr
    have h1 : (max p.rc0 4*(7/25))/sr ≤ 1 := div_le_of_le_mul hsr (by grind)
    constructor <;> grind

theorem suction_sv_bounds (p : WindParams) (hv : ValidWind p) {sr : Rat} (hsr : 0 < sr) :
    0 ≤ suctionSv p sr ∧ suctionSv p sr ≤ sTerm p := by
  have hS := sTerm_nonneg p hv
  have hr := suction_ratio_bounds p hsr
  unfold suctionSv
  have h1 := Rat.mul_le_mul_of_nonneg_left hr.2 hS
  have h0 := Rat.mul_nonneg hS hr.1
  constructor <;> grind

theorem suction_ev_bounds (T : Transcend) (ht : TranscendSpec T) (p : WindParams) (sr : Rat) :
    0 ≤ suctionEv T p sr ∧ suctionEv T p sr ≤ 1 := by
  have hsrc0 : 0 < max p.rc0 4*(7/25) := by grind
  have hden : 0 < (max p.rc0 4*(7/25))*(max p.rc0 4*(7/25))*2 := by
    have hm := Rat.mul_pos hsrc0 hsrc0
    grind
  have hsq := rat_sq_nn sr
  have hexpo : -(sr*sr)/((max p.rc0 4*(7/25))*(max p.rc0 4*(7/25))*2) ≤ 0 := by
    apply div_le_of_le_mul hden
    grind
  have h0 := ht.exp_pos (-(sr*sr)/((max p.rc0 4*(7/25))*(max p.rc0 4*(7/25))*2))
  have h1 := ht.exp_le_one_of_nonpos _ hexpo
  unfold suctionEv
  constructor <;> grind

def suctionStep (T : Transcend) (p : WindParams) (dx dz sr : Rat) (out : V3) : V3 :=
  (out.1 + (-(dz/sr))*suctionSv p sr - (dx/sr)*suctionSv p sr*(9/20),
   out.2.1 + suctionSv p sr*(7/20)*suctionEv T p sr,
   out.2.2 + (dx/sr)*suctionSv p sr - (dz/sr)*suctionSv p sr*(9/20))

theorem suction_step_bounds (T : Transcend) (ht : TranscendSpec T) (p : WindParams)
    (hv : ValidWind p) {dx dz sr : Rat} {out : V3}
    (hsr : 1/2 ≤ sr) (hx : dx*dx ≤ sr*sr) (hz : dz*dz ≤ sr*sr) :
    out.1 - 2*sTerm p ≤ (suctionStep T p dx dz sr out).1 ∧
      (suctionStep T p dx dz sr out).1 ≤ out.1 + 2*sTerm p ∧
      out.2.1 ≤ (suctionStep T p dx dz sr out).2.1 ∧
      (suctionStep T p dx dz sr out).2.1 ≤ out.2.1 + sTerm p ∧
      out.2.2 - 2*sTerm p ≤ (suctionStep T p dx dz sr out).2.2 ∧
      (suctionStep T p dx dz sr out).2.2 ≤ out.2.2 + 2*sTerm p := by
  have sr0 : 0 < sr := by grind
  have hS := sTerm_nonneg p hv
  have hsv := suction_sv_bounds p hv sr0
  have hsvS : -sTerm p ≤ suctionSv p sr ∧ suctionSv p sr ≤ sTerm p := by constructor <;> grind
  have hev := suction_ev_bounds T ht p sr
  have hux := ratio_in_unit sr0 hx
  have huz := ratio_in_unit sr0 hz
  have hA := mul_unit_signed (a := -(dz/sr)) (s := suctionSv p sr) (S := sTerm p)
    (by constructor <;> grind) hsvS hS
  have huxsv := mul_unit_signed (a := dx/sr) (s := suctionSv p sr) (S := sTerm p) hux hsvS hS
  have huzsv := mul_unit_signed (a := dz/sr) (s := suctionSv p sr) (S := sTerm p) huz hsvS hS
  have hB := abs_mul_le_prod_of_bounds (k := (dx/sr)*suctionSv p sr) (f := (9/20 : Rat))
    (K := sTerm p) (F := 1) huxsv hS (by constructor <;> grind) (by grind)
  have hC := abs_mul_le_prod_of_bounds (k := (dz/sr)*suctionSv p sr) (f := (9/20 : Rat))
    (K := sTerm p) (F := 1) huzsv hS (by constructor <;> grind) (by grind)
  have hsv7 : 0 ≤ suctionSv p sr*(7/20) ∧ suctionSv p sr*(7/20) ≤ sTerm p := by
    have h1 := Rat.mul_le_mul_of_nonneg_right hsv.2 (show (0 : Rat) ≤ 7/20 by grind)
    have h2 := Rat.mul_le_mul_of_nonneg_left (show (7/20 : Rat) ≤ 1 by grind) hS
    have h0 := Rat.mul_nonneg hsv.1 (show (0 : Rat) ≤ 7/20 by grind)
    constructor <;> grind
  have hE0 : 0 ≤ suctionSv p sr*(7/20)*suctionEv T p sr := Rat.mul_nonneg hsv7.1 (by grind)
  have hE1 : suctionSv p sr*(7/20)*suctionEv T p sr ≤ sTerm p := by
    have h := Rat.mul_le_mul_of_nonneg_left hev.2 hsv7.1
    grind
  unfold suctionStep
  try dsimp only
  constructor <;> grind


theorem len_plus_half_props (T : Transcend) (ht : TranscendSpec T) (dx dz : Rat) :
    1/2 ≤ T.len2 dx dz + 1/2 ∧
      dx*dx ≤ (T.len2 dx dz + 1/2)*(T.len2 dx dz + 1/2) ∧
      dz*dz ≤ (T.len2 dx dz + 1/2)*(T.len2 dx dz + 1/2) := by
  have hL := ht.len2_nonneg dx dz
  have hsq := ht.len2_sq dx dz
  have hz := rat_sq_nn dz
  have hx := rat_sq_nn dx
  have hsr : 1/2 ≤ T.len2 dx dz + 1/2 := by grind
  have hprod : 0 ≤ (T.len2 dx dz + 1/2 - T.len2 dx dz)*(T.len2 dx dz + 1/2 + T.len2 dx dz) :=
    Rat.mul_nonneg (by grind) (by grind)
  generalize hLvar : T.len2 dx dz = L at hL hsq hsr hprod ⊢
  refine ⟨hsr, ?_, ?_⟩ <;> grind

def suctionVortexStep (T : Transcend) (p : WindParams) (px py pz : Rat) (s : Nat) (out : V3) : V3 :=
  let rc := max p.rc0 4
  let ang := p.t*(33/20) + (s : Rat)*(20944/10000) + py*(1/250)
  let ringR := rc*(41/50)
  let scx := (axisXZ T p py).1 + T.cosF ang*ringR
  let scz := (axisXZ T p py).2 + T.sinF ang*ringR
  let dx := px - scx
  let dz := pz - scz
  let sr := T.len2 dx dz + 1/2
  suctionStep T p dx dz sr out

theorem suction_vortex_step_bounds (T : Transcend) (ht : TranscendSpec T) (p : WindParams)
    (hv : ValidWind p) (px py pz : Rat) (s : Nat) (out : V3) :
    out.1 - 2*sTerm p ≤ (suctionVortexStep T p px py pz s out).1 ∧
      (suctionVortexStep T p px py pz s out).1 ≤ out.1 + 2*sTerm p ∧
      out.2.1 ≤ (suctionVortexStep T p px py pz s out).2.1 ∧
      (suctionVortexStep T p px py pz s out).2.1 ≤ out.2.1 + sTerm p ∧
      out.2.2 - 2*sTerm p ≤ (suctionVortexStep T p px py pz s out).2.2 ∧
      (suctionVortexStep T p px py pz s out).2.2 ≤ out.2.2 + 2*sTerm p := by
  unfold suctionVortexStep
  try dsimp only
  apply suction_step_bounds T ht p hv
  · exact (len_plus_half_props T ht _ _).1
  · exact (len_plus_half_props T ht _ _).2.1
  · exact (len_plus_half_props T ht _ _).2.2


def mixV3 (a b : V3) (t : Rat) : V3 :=
  (blend a.1 b.1 t, blend a.2.1 b.2.1 t, blend a.2.2 b.2.2 t)

theorem mixV3_bounds (a b : V3) (t Bx By : Rat)
    (hxa : -Bx ≤ a.1 ∧ a.1 ≤ Bx) (hxb : -Bx ≤ b.1 ∧ b.1 ≤ Bx)
    (hya : -By ≤ a.2.1 ∧ a.2.1 ≤ By) (hyb : -By ≤ b.2.1 ∧ b.2.1 ≤ By)
    (hza : -Bx ≤ a.2.2 ∧ a.2.2 ≤ Bx) (hzb : -Bx ≤ b.2.2 ∧ b.2.2 ≤ Bx)
    (ht : 0 ≤ t ∧ t ≤ 1) :
    -Bx ≤ (mixV3 a b t).1 ∧ (mixV3 a b t).1 ≤ Bx ∧
      -By ≤ (mixV3 a b t).2.1 ∧ (mixV3 a b t).2.1 ≤ By ∧
      -Bx ≤ (mixV3 a b t).2.2 ∧ (mixV3 a b t).2.2 ≤ Bx := by
  have h1 := blend_bounds a.1 b.1 t (-Bx) Bx hxa hxb ht
  have h2 := blend_bounds a.2.1 b.2.1 t (-By) By hya hyb ht
  have h3 := blend_bounds a.2.2 b.2.2 t (-Bx) Bx hza hzb ht
  unfold mixV3
  refine ⟨by grind, by grind, by grind, by grind, by grind, by grind⟩

def vortexMixInput (vort : V3) (base : V3) : V3 :=
  (vort.1 + base.1*(1/5), vort.2.1 + base.2.1*(1/5), vort.2.2 + base.2.2*(1/5))

def windBoundXMix (p : WindParams) : Rat :=
  p.amb + (p.vmax + khTerm p + p.amb*(1/5))

def windBoundXPre (p : WindParams) : Rat :=
  windBoundXMix p + 6*sTerm p

def windBoundYMix (p : WindParams) : Rat :=
  p.wmax + p.amb*(1/5)

def windBoundYPre (p : WindParams) : Rat :=
  windBoundYMix p + 3*sTerm p

theorem vortex_mix_input_bounds (p : WindParams) (hv : ValidWind p) {vort base : V3}
    (hvort : -(p.vmax + khTerm p) ≤ vort.1 ∧ vort.1 ≤ p.vmax + khTerm p ∧
      0 ≤ vort.2.1 ∧ vort.2.1 ≤ p.wmax ∧
      -(p.vmax + khTerm p) ≤ vort.2.2 ∧ vort.2.2 ≤ p.vmax + khTerm p)
    (hbase : -p.amb ≤ base.1 ∧ base.1 ≤ p.amb ∧ base.2.1 = 0 ∧
      -p.amb ≤ base.2.2 ∧ base.2.2 ≤ p.amb) :
    -windBoundXMix p ≤ (vortexMixInput vort base).1 ∧ (vortexMixInput vort base).1 ≤ windBoundXMix p ∧
      0 ≤ (vortexMixInput vort base).2.1 ∧ (vortexMixInput vort base).2.1 ≤ p.wmax + p.amb*(1/5) ∧
      -windBoundXMix p ≤ (vortexMixInput vort base).2.2 ∧ (vortexMixInput vort base).2.2 ≤ windBoundXMix p := by
  have hamb := hv.amb_nn
  have hvmax := hv.vmax_nn
  have hwmax := hv.wmax_nn
  have hkh := khTerm_nonneg p hv
  have hamb5 : 0 ≤ p.amb*(1/5) := Rat.mul_nonneg hamb (by grind)
  have h05 : (0 : Rat) ≤ 1/5 := by grind
  have hbx1 := Rat.mul_le_mul_of_nonneg_right (show -p.amb ≤ base.1 by grind) h05
  have hbx2 := Rat.mul_le_mul_of_nonneg_right (show base.1 ≤ p.amb by grind) h05
  have hbx3 := Rat.mul_le_mul_of_nonneg_right (show -p.amb ≤ base.2.2 by grind) h05
  have hbx4 := Rat.mul_le_mul_of_nonneg_right (show base.2.2 ≤ p.amb by grind) h05
  have hby0 := Rat.mul_nonneg (show (0 : Rat) ≤ base.2.1 by grind) h05
  have hwxm : windBoundXMix p = p.amb + (p.vmax + khTerm p + p.amb*(1/5)) := rfl
  unfold vortexMixInput
  refine ⟨by grind, by grind, by grind, by grind, by grind, by grind⟩

def preGustWind (T : Transcend) (p : WindParams) (px py pz : Rat) : V3 :=
  let ax := axisXZ T p py
  let relX := px - ax.1
  let relZ := pz - ax.2
  let r := T.len2 relX relZ
  let base := boundaryLayerVel T p py
  if p.tornadoOn = true then
    let rc := max p.rc0 4
    let vw := smoothWeightWgsl (rc*6) (rc*(23/20)) r
    let vort := windVortexVel p py relX relZ r
    let b2 := vortexMixInput vort base
    let mixed := mixV3 base b2 vw
    if p.suction > 1/100 ∧ r > rc*(1/4) ∧ r < rc*(12/5) ∧ py < p.h*(11/20) then
      suctionVortexStep T p px py pz 2 (suctionVortexStep T p px py pz 1 (suctionVortexStep T p px py pz 0 mixed))
    else mixed
  else base

theorem pre_gust_bounds (T : Transcend) (ht : TranscendSpec T) (p : WindParams)
    (hv : ValidWind p) (px py pz : Rat) :
    -windBoundXPre p ≤ (preGustWind T p px py pz).1 ∧ (preGustWind T p px py pz).1 ≤ windBoundXPre p ∧
      -windBoundYPre p ≤ (preGustWind T p px py pz).2.1 ∧ (preGustWind T p px py pz).2.1 ≤ windBoundYPre p ∧
      -windBoundXPre p ≤ (preGustWind T p px py pz).2.2 ∧ (preGustWind T p px py pz).2.2 ≤ windBoundXPre p := by
  have hamb := hv.amb_nn
  have hvmax := hv.vmax_nn
  have hwmax := hv.wmax_nn
  have hkh := khTerm_nonneg p hv
  have hS := sTerm_nonneg p hv
  have hamb5 : 0 ≤ p.amb*(1/5) := Rat.mul_nonneg hamb (by grind)
  have hwxm : windBoundXMix p = p.amb + (p.vmax + khTerm p + p.amb*(1/5)) := rfl
  have hwxp : windBoundXPre p = windBoundXMix p + 6*sTerm p := rfl
  have hym : windBoundYMix p = p.wmax + p.amb*(1/5) := rfl
  have hwyp : windBoundYPre p = windBoundYMix p + 3*sTerm p := rfl
  have hwx0 : 0 ≤ windBoundXPre p := by grind
  have hwy0 : 0 ≤ windBoundYPre p := by grind
  have hden_ne : max p.rc0 4*(23/20) - max p.rc0 4*6 ≠ 0 := by grind
  unfold preGustWind
  try dsimp only
  generalize hax : axisXZ T p py = ax
  generalize hrelX : px - ax.1 = relX
  generalize hrelZ : pz - ax.2 = relZ
  generalize hr : T.len2 relX relZ = r
  generalize hbaseE : boundaryLayerVel T p py = base
  have hbase : -p.amb ≤ base.1 ∧ base.1 ≤ p.amb ∧ base.2.1 = 0 ∧
      -p.amb ≤ base.2.2 ∧ base.2.2 ≤ p.amb := by
    rw [← hbaseE]
    exact boundary_layer_vel_bounds T ht p hv py
  by_cases htorn : p.tornadoOn = true
  · simp only [htorn]
    try dsimp only
    generalize hvwE : smoothWeightWgsl (max p.rc0 4*6) (max p.rc0 4*(23/20)) r = vw
    generalize hvortE : windVortexVel p py relX relZ r = vort
    have hvw : 0 ≤ vw ∧ vw ≤ 1 := by
      rw [← hvwE]
      exact smooth_weight_wgsl_bounds hden_ne
    have hvort : -(p.vmax + khTerm p) ≤ vort.1 ∧ vort.1 ≤ p.vmax + khTerm p ∧
        0 ≤ vort.2.1 ∧ vort.2.1 ≤ p.wmax ∧
        -(p.vmax + khTerm p) ≤ vort.2.2 ∧ vort.2.2 ≤ p.vmax + khTerm p := by
      rw [← hvortE]
      exact wind_vortex_bounds p hv py relX relZ r (by rw [← hr]; exact ht.len2_sq _ _)
    have hb2 := vortex_mix_input_bounds p hv hvort hbase
    have hmix0 := mixV3_bounds base (vortexMixInput vort base) vw (windBoundXMix p) (windBoundYMix p)
      (hxa := by grind) (hxb := by grind)
      (hya := by grind) (hyb := by grind)
      (hza := by grind) (hzb := by grind)
      hvw
    by_cases hsuc : p.suction > 1/100 ∧ r > max p.rc0 4*(1/4) ∧ r < max p.rc0 4*(12/5) ∧ py < p.h*(11/20)
    · simp only [hsuc]
      try dsimp only
      generalize hmixE : mixV3 base (vortexMixInput vort base) vw = mixed
      have hmix : -windBoundXMix p ≤ mixed.1 ∧ mixed.1 ≤ windBoundXMix p ∧
          -windBoundYMix p ≤ mixed.2.1 ∧ mixed.2.1 ≤ windBoundYMix p ∧
          -windBoundXMix p ≤ mixed.2.2 ∧ mixed.2.2 ≤ windBoundXMix p := by
        rw [← hmixE]
        exact hmix0
      have hs0 := suction_vortex_step_bounds T ht p hv px py pz 0 mixed
      have hs1 := suction_vortex_step_bounds T ht p hv px py pz 1 (suctionVortexStep T p px py pz 0 mixed)
      have hs2 := suction_vortex_step_bounds T ht p hv px py pz 2
        (suctionVortexStep T p px py pz 1 (suctionVortexStep T p px py pz 0 mixed))
      refine ⟨by grind, by grind, by grind, by grind, by grind, by grind⟩
    · simp only [hsuc]
      refine ⟨by grind, by grind, by grind, by grind, by grind, by grind⟩
  · simp only [htorn]
    refine ⟨by grind, by grind, by grind, by grind, by grind, by grind⟩


def windAt (T : Transcend) (p : WindParams) (px py pz : Rat) : V3 :=
  let pre := preGustWind T p px py pz
  let tx := T.sinF (py*(17/100) + p.t*(26/5) + pz*(2/25)) * T.cosF (px*(9/100) - p.t*(31/10))
  let ty := T.sinF (px*(13/100) + pz*(11/100) + p.t*(22/5))
  let tz := T.cosF (py*(15/100) - p.t*(47/10) + px*(7/100))
  (pre.1 + tx*p.ga, pre.2.1 + ty*(11/20)*p.ga, pre.2.2 + tz*p.ga)

def windBoundX (p : WindParams) : Rat := windBoundXPre p + p.ga

def windBoundY (p : WindParams) : Rat := windBoundYPre p + p.ga

theorem wind_at_component_bounds (T : Transcend) (ht : TranscendSpec T) (p : WindParams)
    (hv : ValidWind p) (px py pz : Rat) :
    -windBoundX p ≤ (windAt T p px py pz).1 ∧ (windAt T p px py pz).1 ≤ windBoundX p ∧
      -windBoundY p ≤ (windAt T p px py pz).2.1 ∧ (windAt T p px py pz).2.1 ≤ windBoundY p ∧
      -windBoundX p ≤ (windAt T p px py pz).2.2 ∧ (windAt T p px py pz).2.2 ≤ windBoundX p := by
  have hga := hv.ga_nn
  have hpre := pre_gust_bounds T ht p hv px py pz
  have hsin1 := ht.sin_bounds (py*(17/100) + p.t*(26/5) + pz*(2/25))
  have hcos1 := ht.cos_bounds (px*(9/100) - p.t*(31/10))
  have htx := mul_unit_interval hsin1 hcos1
  have hty := ht.sin_bounds (px*(13/100) + pz*(11/100) + p.t*(22/5))
  have htz := ht.cos_bounds (py*(15/100) - p.t*(47/10) + px*(7/100))
  have htxg : -p.ga ≤ (T.sinF (py*(17/100) + p.t*(26/5) + pz*(2/25)) * T.cosF (px*(9/100) - p.t*(31/10)))*p.ga ∧
      (T.sinF (py*(17/100) + p.t*(26/5) + pz*(2/25)) * T.cosF (px*(9/100) - p.t*(31/10)))*p.ga ≤ p.ga :=
    mul_unit_signed htx (show -p.ga ≤ p.ga ∧ p.ga ≤ p.ga by constructor <;> grind) hga
  have hty1 : -1 ≤ T.sinF (px*(13/100) + pz*(11/100) + p.t*(22/5))*(11/20) ∧
      T.sinF (px*(13/100) + pz*(11/100) + p.t*(22/5))*(11/20) ≤ 1 := by
    have h0 := Rat.mul_le_mul_of_nonneg_right (show T.sinF (px*(13/100) + pz*(11/100) + p.t*(22/5)) ≤ (1 : Rat) from hty.2) (show (0 : Rat) ≤ 11/20 by grind)
    have h2 := Rat.mul_le_mul_of_nonneg_right (show (-1 : Rat) ≤ T.sinF (px*(13/100) + pz*(11/100) + p.t*(22/5)) from hty.1) (show (0 : Rat) ≤ 11/20 by grind)
    constructor <;> grind
  have htyg := mul_unit_signed hty1 (show -p.ga ≤ p.ga ∧ p.ga ≤ p.ga by constructor <;> grind) hga
  have htzg := mul_unit_signed htz (show -p.ga ≤ p.ga ∧ p.ga ≤ p.ga by constructor <;> grind) hga
  unfold windAt windBoundX windBoundY
  try dsimp only
  grind


theorem wind_at_divisors_nonzero (T : Transcend) (ht : TranscendSpec T) (p : WindParams)
    (hv : ValidWind p) (r : Rat) :
    p.h ≠ 0 ∧
      max p.h 10 ≠ 0 ∧
      max (p.h*(1/4)) 10 ≠ 0 ∧
      p.h*(1/2) ≠ 0 ∧
      max p.rc0 4 ≠ 0 ∧
      wdirLen T p ≠ 0 ∧
      (max p.rc0 4*(23/20) - max p.rc0 4*6) ≠ 0 ∧
      max p.rc0 4*(7/25) ≠ 0 ∧
      (max p.rc0 4*(7/25))*(max p.rc0 4*(7/25))*2 ≠ 0 ∧
      (5/100 ≤ r → r ≠ 0 ∧ 2*r ≠ 0) ∧
      (∀ dx dz : Rat, T.len2 dx dz + 1/2 ≠ 0) := by
  have hh := hv.hpos
  have hsrc : 0 < max p.rc0 4*(7/25) := by grind
  have hsrc_sq : 0 < (max p.rc0 4*(7/25))*(max p.rc0 4*(7/25)) := Rat.mul_pos hsrc hsrc
  have hsrc_den : 0 < (max p.rc0 4*(7/25))*(max p.rc0 4*(7/25))*2 := by grind
  refine ⟨by grind, by grind, by grind, by grind, by grind,
    wdir_len_ne_zero T ht p hv, by grind, by grind, by grind, ?_, ?_⟩
  · intro hr
    constructor <;> grind
  · intro dx dz
    have hL := ht.len2_nonneg dx dz
    grind

#print axioms divergence_add
#print axioms fade_divergence
#print axioms total_pressure_rhs
#print axioms disabled_identity
#print axioms zero_weight_identity
#print axioms meter_unit_identity
#print axioms scaled_delta_bound
#print axioms smooth_weight_bounds
#print axioms convective_split
#print axioms perturbation_residual
#print axioms fading_can_create_divergence

#print axioms divergence_sub
#print axioms mix_divergence
#print axioms two_div_free_fields_window_blend_divergent
#print axioms boundary_layer_divergence_zero
#print axioms project_total_eq_base_plus_perturb
#print axioms project_masked_add_base_eq
#print axioms perturb_only_leaves_base_divergence
#print axioms total_rhs_cancels_total_divergence
#print axioms total_project_divergence_zero
#print axioms advection_add_split
#print axioms wind_vortex_bounds
#print axioms suction_vortex_step_bounds
#print axioms pre_gust_bounds
#print axioms wind_at_component_bounds
#print axioms wind_at_divisors_nonzero

end TritEngine.NsWind
