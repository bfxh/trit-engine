import TritEngine.NsWind

namespace TritEngine.Gravity

open TritEngine.Ns3d
open TritEngine.NsWind

abbrev Vec3 := Rat × Rat × Rat

def vadd3 (a b : Vec3) : Vec3 := (a.1 + b.1, a.2.1 + b.2.1, a.2.2 + b.2.2)
def vscale3 (s : Rat) (a : Vec3) : Vec3 := (s * a.1, s * a.2.1, s * a.2.2)

theorem gring_sq_sum (s x y z : Rat) : (s*x)*(s*x) + (s*y)*(s*y) + (s*z)*(s*z) = s*s*(x*x+y*y+z*z) := by
  grind

theorem gring_lhs_cancel (s x y z d : Rat) :
    ((s*x)*(s*x)+(s*y)*(s*y)+(s*z)*(s*z))*(d*d) = (s*d)*(s*d)*(x*x+y*y+z*z) := by
  grind

theorem gring_rhs_pack (B d eps2 : Rat) :
    (B*B*(d*d))*(eps2*eps2) = (B*eps2)*(B*eps2)*(d*d) := by
  grind

theorem mul_bounds_sym {a b A B : Rat} (ha : -A ≤ a ∧ a ≤ A) (hb : -B ≤ b ∧ b ≤ B) (_hA : 0 ≤ A) (_hB : 0 ≤ B) :
    -A*B ≤ a*b ∧ a*b ≤ A*B := by
  have p1 := Rat.mul_nonneg (show 0 ≤ A - a by grind) (show 0 ≤ B - b by grind)
  have p2 := Rat.mul_nonneg (show 0 ≤ A + a by grind) (show 0 ≤ B + b by grind)
  have p3 := Rat.mul_nonneg (show 0 ≤ A - a by grind) (show 0 ≤ B + b by grind)
  have p4 := Rat.mul_nonneg (show 0 ≤ A + a by grind) (show 0 ≤ B - b by grind)
  grind

theorem le_of_mul_le_mul_right_pos {a b c : Rat} (hc : 0 < c) (h : a*c ≤ b*c) : a ≤ b := by
  have hi : 0 ≤ c⁻¹ := by have hh := Rat.inv_pos.mpr hc; grind
  have hm := Rat.mul_le_mul_of_nonneg_right h hi
  have hac : a*c*c⁻¹ = a := by rw [Rat.mul_assoc, Rat.mul_inv_cancel c (by grind), Rat.mul_one]
  have hbc : b*c*c⁻¹ = b := by rw [Rat.mul_assoc, Rat.mul_inv_cancel c (by grind), Rat.mul_one]
  rw [hac, hbc] at hm
  exact hm

theorem div_le_div_of_cross {a b c d : Rat} (hb : 0 < b) (hd : 0 < d) (h : a*d ≤ c*b) : a / b ≤ c / d := by
  apply div_le_of_le_mul hb
  have he : (c / d) * b = (c * b) / d := by rw [Rat.div_def]; grind
  rw [he]
  exact le_div_of_mul_le hd h

structure SqrtSpec (sqrtF : Rat → Rat) : Prop where
  sqrt_pos : ∀ x, 0 < x → 0 < sqrtF x
  sqrt_sq : ∀ x, 0 < x → sqrtF x * sqrtF x = x

structure ExpSpec (expF : Rat → Rat) : Prop where
  exp_zero : expF 0 = 1
  exp_pos : ∀ x, 0 < expF x
  exp_add : ∀ a b, expF (a + b) = expF a * expF b
  exp_le_one_nonpos : ∀ x, x ≤ 0 → expF x ≤ 1
  exp_neg_le_inv : ∀ s, 0 ≤ s → expF (-s) * (1 + s) ≤ 1
  exp_neg_le_sq_inv : ∀ s, 0 ≤ s → expF (-s) * (1 + s) * (1 + s) ≤ 2

structure TrigSpec (sinF cosF : Rat → Rat) : Prop where
  sin_zero : sinF 0 = 0
  cos_zero : cosF 0 = 1
  sin_bounds : ∀ x, -1 ≤ sinF x ∧ sinF x ≤ 1
  cos_bounds : ∀ x, -1 ≤ cosF x ∧ cosF x ≤ 1

def plummerDen (r2 eps2 : Rat) (sqrtF : Rat → Rat) : Rat :=
  (r2 + eps2) * sqrtF (r2 + eps2)

theorem plummer_denom_pos {r2 eps2 : Rat} (hr2 : 0 ≤ r2) (he : 0 < eps2) (sqrtF : Rat → Rat)
    (hs : SqrtSpec sqrtF) :
    0 < plummerDen r2 eps2 sqrtF := by
  unfold plummerDen
  have hS : 0 < r2 + eps2 := by grind
  exact Rat.mul_pos hS (hs.sqrt_pos _ hS)

def softGravScale (GM eps2 : Rat) (sqrtF : Rat → Rat) (r2 : Rat) : Rat :=
  GM / plummerDen r2 eps2 sqrtF

def softGravAccel (GM eps2 : Rat) (sqrtF : Rat → Rat) (rel : Vec3) : Vec3 :=
  let s := softGravScale GM eps2 sqrtF (rel.1*rel.1 + rel.2.1*rel.2.1 + rel.2.2*rel.2.2)
  (s * rel.1, s * rel.2.1, s * rel.2.2)

theorem softGrav_center_zero (GM eps2 : Rat) (sqrtF : Rat → Rat) :
    softGravAccel GM eps2 sqrtF (0, 0, 0) = (0, 0, 0) := by
  unfold softGravAccel softGravScale
  try dsimp only
  simp [plummerDen, Rat.div_def]

theorem softGrav_sq_kernel_cross {u e : Rat} (hu : 0 ≤ u) (he : 0 < e) :
    27 * e * e * u ≤ 4 * ((u + e)*(u + e)*(u + e)) := by
  have h1 := Rat.mul_nonneg (rat_sq_nn (2*u - e)) (show 0 ≤ u + 4*e by grind)
  grind

theorem softGrav_sq_kernel_bound {u e : Rat} (hu : 0 ≤ u) (he : 0 < e) :
    u / ((u + e)*(u + e)*(u + e)) ≤ 4 / (27 * e * e) := by
  have hD : 0 < (u + e)*(u + e)*(u + e) := by
    have h1 : 0 < u + e := by grind
    have h2 := Rat.mul_pos h1 h1
    exact Rat.mul_pos h2 h1
  have h27 : 0 < 27 * e * e := by
    have h1 := Rat.mul_pos he he
    grind
  apply div_le_div_of_cross hD h27
  have hc := softGrav_sq_kernel_cross hu he
  grind

theorem gring_final_inq {GM e r2 S : Rat} (hker : 27*e*e*r2 ≤ 4*(S*S*S)) (hS0 : 0 ≤ S*S*S) (hGM0 : 0 ≤ GM*GM) :
    (GM*GM*r2)*(e*e) ≤ (GM*(2/5))*(GM*(2/5))*(S*S*S) := by
  have hM := Rat.mul_le_mul_of_nonneg_left hker hGM0
  have hprod := Rat.mul_nonneg hGM0 hS0
  grind

theorem softGrav_norm_sq_bound {GM eps2 r2 : Rat} (_hGM : 0 ≤ GM) (he : 0 < eps2)
    (hr2 : 0 ≤ r2) (sqrtF : Rat → Rat) (hs : SqrtSpec sqrtF) (rel : Vec3)
    (hrel : rel.1*rel.1 + rel.2.1*rel.2.1 + rel.2.2*rel.2.2 = r2) :
    (softGravAccel GM eps2 sqrtF rel).1*(softGravAccel GM eps2 sqrtF rel).1 +
      (softGravAccel GM eps2 sqrtF rel).2.1*(softGravAccel GM eps2 sqrtF rel).2.1 +
      (softGravAccel GM eps2 sqrtF rel).2.2*(softGravAccel GM eps2 sqrtF rel).2.2 ≤
        (GM*(2/5)/eps2) * (GM*(2/5)/eps2) := by
  rcases rel with ⟨rx, ry, rz⟩
  have hdpos : 0 < plummerDen r2 eps2 sqrtF := plummer_denom_pos hr2 he sqrtF hs
  have hRsq := hs.sqrt_sq (r2 + eps2) (show 0 < r2 + eps2 by grind)
  have hd2 : plummerDen r2 eps2 sqrtF * plummerDen r2 eps2 sqrtF =
      (r2 + eps2)*(r2 + eps2)*(r2 + eps2) := by
    unfold plummerDen
    grind
  have hker := softGrav_sq_kernel_cross hr2 he
  have he2 : 0 < eps2 * eps2 := Rat.mul_pos he he
  have hdef : softGravAccel GM eps2 sqrtF (rx, ry, rz) =
      (softGravScale GM eps2 sqrtF r2 * rx,
       softGravScale GM eps2 sqrtF r2 * ry,
       softGravScale GM eps2 sqrtF r2 * rz) := by
    unfold softGravAccel
    try dsimp only
    rw [hrel]
  rw [hdef]
  have hsd0 : softGravScale GM eps2 sqrtF r2 * plummerDen r2 eps2 sqrtF = GM := by
    unfold softGravScale
    exact div_mul_cancel' GM _ (by grind)
  have hBc0 : (GM*(2/5)/eps2)*eps2 = GM*(2/5) := div_mul_cancel' _ _ (by grind)
  generalize hde : plummerDen r2 eps2 sqrtF = d at hsd0 hdpos hd2 ⊢
  generalize hse : softGravScale GM eps2 sqrtF r2 = s at hsd0 ⊢
  generalize hbe : GM*(2/5)/eps2 = B at hBc0 ⊢
  have hdd : 0 < d*d := Rat.mul_pos hdpos hdpos
  apply le_of_mul_le_mul_right_pos hdd
  rw [gring_lhs_cancel, hsd0, hrel]
  apply le_of_mul_le_mul_right_pos he2
  rw [gring_rhs_pack, hBc0, hd2]
  have hS0 : 0 ≤ (r2 + eps2)*(r2 + eps2)*(r2 + eps2) := by
    have hS : 0 < r2 + eps2 := by grind
    have hSq := Rat.mul_nonneg (show 0 ≤ r2 + eps2 by grind) (show 0 ≤ r2 + eps2 by grind)
    exact Rat.mul_nonneg hSq (show 0 ≤ r2 + eps2 by grind)
  exact gring_final_inq hker hS0 (rat_sq_nn GM)

theorem softGrav_norm_bound {GM eps2 r2 : Rat} (hGM : 0 < GM) (he : 0 < eps2)
    (hr2 : 0 ≤ r2) (sqrtF : Rat → Rat) (hs : SqrtSpec sqrtF) (rel : Vec3)
    (hrel : rel.1*rel.1 + rel.2.1*rel.2.1 + rel.2.2*rel.2.2 = r2)
    (len : Rat) (hlensq : len*len =
      (softGravAccel GM eps2 sqrtF rel).1*(softGravAccel GM eps2 sqrtF rel).1 +
        (softGravAccel GM eps2 sqrtF rel).2.1*(softGravAccel GM eps2 sqrtF rel).2.1 +
        (softGravAccel GM eps2 sqrtF rel).2.2*(softGravAccel GM eps2 sqrtF rel).2.2) :
    len ≤ GM*(2/5)/eps2 := by
  have hBpos : 0 < GM*(2/5)/eps2 := by
    have hQ : 0 < GM*(2/5) := by grind
    exact rat_div_pos hQ he
  have hsq := softGrav_norm_sq_bound (show 0 ≤ GM by grind) he hr2 sqrtF hs rel hrel
  exact le_upper_of_sq hBpos (by rw [hlensq]; exact hsq)

theorem softGrav_bound_antitone_in_eps {GM e1 e2 : Rat} (hGM : 0 < GM) (he1 : 0 < e1) (he12 : e1 ≤ e2) :
    GM*(2/5)/e2 ≤ GM*(2/5)/e1 := by
  have he2 : 0 < e2 := by grind
  have hQ : 0 ≤ GM*(2/5) := by grind
  have hmul : GM*(2/5)*e1 ≤ GM*(2/5)*e2 := Rat.mul_le_mul_of_nonneg_left he12 hQ
  exact div_le_div_of_cross he2 he1 hmul



def anomalyWindow (Rin Rout r : Rat) : Rat :=
  1 - smoothWeight (clampR 0 1 ((r - Rin)/(Rout - Rin)))

theorem anomaly_window_bounds {Rin Rout r : Rat} (_hR : Rin < Rout) :
    0 ≤ anomalyWindow Rin Rout r ∧ anomalyWindow Rin Rout r ≤ 1 := by
  have hs := smooth_weight_bounds (clampR 0 1 ((r - Rin)/(Rout - Rin)))
    (clampR_bounds (show (0 : Rat) ≤ 1 by grind))
  unfold anomalyWindow
  constructor <;> grind

theorem anomaly_window_inner_one {Rin Rout r : Rat} (hR : Rin < Rout) (hr : r ≤ Rin) :
    anomalyWindow Rin Rout r = 1 := by
  have hd : 0 < Rout - Rin := by grind
  have ht : (r - Rin)/(Rout - Rin) ≤ 0 := div_le_of_le_mul hd (by grind)
  have hclamp : clampR 0 1 ((r - Rin)/(Rout - Rin)) = 0 := by
    unfold clampR
    grind
  unfold anomalyWindow
  rw [hclamp]
  simp [smoothWeight]
  grind

theorem anomaly_window_outer_zero {Rin Rout r : Rat} (hR : Rin < Rout) (hr : r ≥ Rout) :
    anomalyWindow Rin Rout r = 0 := by
  have hd : 0 < Rout - Rin := by grind
  have ht : (1 : Rat) ≤ (r - Rin)/(Rout - Rin) := le_div_of_mul_le hd (by grind)
  have hclamp : clampR 0 1 ((r - Rin)/(Rout - Rin)) = 1 := by
    unfold clampR
    grind
  unfold anomalyWindow
  rw [hclamp]
  simp [smoothWeight]
  grind

def anomalyDelta (w q : Rat) (dG : Vec3) : Vec3 :=
  vscale3 (w*q) dG

theorem anomaly_delta_zero_outside {Rin Rout r q : Rat} (hR : Rin < Rout) (hr : r ≥ Rout) (dG : Vec3) :
    anomalyDelta (anomalyWindow Rin Rout r) q dG = (0, 0, 0) := by
  have hw := anomaly_window_outer_zero hR hr
  unfold anomalyDelta vscale3
  rw [hw]
  simp

theorem anomaly_delta_bounds {w q Q M : Rat} (hw : 0 ≤ w ∧ w ≤ 1) (hq : -Q ≤ q ∧ q ≤ Q)
    (hQ : 0 ≤ Q) (hM : 0 ≤ M) {dG : Vec3}
    (hd : (-M ≤ dG.1 ∧ dG.1 ≤ M) ∧ (-M ≤ dG.2.1 ∧ dG.2.1 ≤ M) ∧ (-M ≤ dG.2.2 ∧ dG.2.2 ≤ M)) :
    -Q*M ≤ (anomalyDelta w q dG).1 ∧ (anomalyDelta w q dG).1 ≤ Q*M ∧
      -Q*M ≤ (anomalyDelta w q dG).2.1 ∧ (anomalyDelta w q dG).2.1 ≤ Q*M ∧
      -Q*M ≤ (anomalyDelta w q dG).2.2 ∧ (anomalyDelta w q dG).2.2 ≤ Q*M := by
  have hwq0 := mul_bounds_sym (a := w) (b := q) (A := 1) (B := Q)
    (show -1 ≤ w ∧ w ≤ 1 by constructor <;> grind) hq (by grind : (0 : Rat) ≤ 1) hQ
  have hW : -Q ≤ w*q ∧ w*q ≤ Q := by
    have hL : -1*Q ≤ w*q := hwq0.1
    have hR : w*q ≤ 1*Q := hwq0.2
    constructor <;> grind
  have h1 := mul_bounds_sym (a := w*q) (b := dG.1) (A := Q) (B := M) hW hd.1 hQ hM
  have h2 := mul_bounds_sym (a := w*q) (b := dG.2.1) (A := Q) (B := M) hW hd.2.1 hQ hM
  have h3 := mul_bounds_sym (a := w*q) (b := dG.2.2) (A := Q) (B := M) hW hd.2.2 hQ hM
  unfold anomalyDelta vscale3
  exact ⟨h1.1, h1.2, h2.1, h2.2, h3.1, h3.2⟩

def sumVec3 : List Vec3 → Vec3
  | [] => (0, 0, 0)
  | x :: xs => vadd3 x (sumVec3 xs)

theorem sum_vec3_bound (xs : List Vec3) (B : Rat) (_hB : 0 ≤ B)
    (hx : ∀ v, v ∈ xs → (-B ≤ v.1 ∧ v.1 ≤ B) ∧ (-B ≤ v.2.1 ∧ v.2.1 ≤ B) ∧ (-B ≤ v.2.2 ∧ v.2.2 ≤ B)) :
    -(xs.length : Rat)*B ≤ (sumVec3 xs).1 ∧ (sumVec3 xs).1 ≤ (xs.length : Rat)*B ∧
      -(xs.length : Rat)*B ≤ (sumVec3 xs).2.1 ∧ (sumVec3 xs).2.1 ≤ (xs.length : Rat)*B ∧
      -(xs.length : Rat)*B ≤ (sumVec3 xs).2.2 ∧ (sumVec3 xs).2.2 ≤ (xs.length : Rat)*B := by
  induction xs with
  | nil =>
    simp [sumVec3]
  | cons a xs ih =>
    have hmem : a ∈ a :: xs := by simp
    have ha := hx a hmem
    have htail : ∀ v, v ∈ xs → (-B ≤ v.1 ∧ v.1 ≤ B) ∧ (-B ≤ v.2.1 ∧ v.2.1 ≤ B) ∧ (-B ≤ v.2.2 ∧ v.2.2 ≤ B) := by
      intro v hv
      exact hx v (by simp [hv])
    have hih := ih htail
    simp only [sumVec3, vadd3, List.length_cons]
    have hcast : ((xs.length + 1 : Nat) : Rat) = (xs.length : Rat) + 1 := by simp
    rw [hcast]
    constructor <;> grind

def clampVec (Gmax : Rat) (v : Vec3) : Vec3 :=
  (clampR (-Gmax) Gmax v.1, clampR (-Gmax) Gmax v.2.1, clampR (-Gmax) Gmax v.2.2)

theorem clampR_eq_of_mem {lo hi x : Rat} (h1 : lo ≤ x) (h2 : x ≤ hi) : clampR lo hi x = x := by
  unfold clampR
  grind

theorem clamp_vec_bounds {Gmax : Rat} (hG : 0 ≤ Gmax) (v : Vec3) :
    -Gmax ≤ (clampVec Gmax v).1 ∧ (clampVec Gmax v).1 ≤ Gmax ∧
      -Gmax ≤ (clampVec Gmax v).2.1 ∧ (clampVec Gmax v).2.1 ≤ Gmax ∧
      -Gmax ≤ (clampVec Gmax v).2.2 ∧ (clampVec Gmax v).2.2 ≤ Gmax := by
  have h1 := clampR_bounds (lo := -Gmax) (hi := Gmax) (x := v.1) (by grind)
  have h2 := clampR_bounds (lo := -Gmax) (hi := Gmax) (x := v.2.1) (by grind)
  have h3 := clampR_bounds (lo := -Gmax) (hi := Gmax) (x := v.2.2) (by grind)
  unfold clampVec
  exact ⟨h1.1, h1.2, h2.1, h2.2, h3.1, h3.2⟩

theorem clamp_vec_id {Gmax : Rat} {v : Vec3}
    (hv : (-Gmax ≤ v.1 ∧ v.1 ≤ Gmax) ∧ (-Gmax ≤ v.2.1 ∧ v.2.1 ≤ Gmax) ∧ (-Gmax ≤ v.2.2 ∧ v.2.2 ≤ Gmax)) :
    clampVec Gmax v = v := by
  have e1 := clampR_eq_of_mem hv.1.1 hv.1.2
  have e2 := clampR_eq_of_mem hv.2.1.1 hv.2.1.2
  have e3 := clampR_eq_of_mem hv.2.2.1 hv.2.2.2
  unfold clampVec
  rw [e1, e2, e3]

def effectiveGravity (enabled : Bool) (gBase : Vec3) (rawAnomSum : Vec3) (q Gmax : Rat) : Vec3 :=
  if enabled then clampVec Gmax (vadd3 gBase (vscale3 q rawAnomSum)) else gBase

theorem effective_gravity_disabled (gBase rawAnom : Vec3) (q Gmax : Rat) :
    effectiveGravity false gBase rawAnom q Gmax = gBase := by
  rfl

theorem effective_gravity_q_zero_restores_base {Gmax : Rat} (gBase rawAnom : Vec3) (_hG : 0 ≤ Gmax)
    (hbase : (-Gmax ≤ gBase.1 ∧ gBase.1 ≤ Gmax) ∧ (-Gmax ≤ gBase.2.1 ∧ gBase.2.1 ≤ Gmax) ∧
      (-Gmax ≤ gBase.2.2 ∧ gBase.2.2 ≤ Gmax)) :
    effectiveGravity true gBase rawAnom 0 Gmax = gBase := by
  have hz : vscale3 (0 : Rat) rawAnom = (0, 0, 0) := by
    unfold vscale3
    simp
  have hv : vadd3 gBase (0, 0, 0) = gBase := by
    unfold vadd3
    apply Prod.ext
    · grind
    · apply Prod.ext <;> grind
  unfold effectiveGravity
  simp only [↓reduceIte]
  rw [hz, hv]
  exact clamp_vec_id hbase

theorem effective_gravity_bounds {Gmax : Rat} (enabled : Bool) (gBase rawAnom : Vec3) (q : Rat)
    (hG : 0 ≤ Gmax)
    (hbase : (-Gmax ≤ gBase.1 ∧ gBase.1 ≤ Gmax) ∧ (-Gmax ≤ gBase.2.1 ∧ gBase.2.1 ≤ Gmax) ∧
      (-Gmax ≤ gBase.2.2 ∧ gBase.2.2 ≤ Gmax)) :
    -Gmax ≤ (effectiveGravity enabled gBase rawAnom q Gmax).1 ∧
      (effectiveGravity enabled gBase rawAnom q Gmax).1 ≤ Gmax ∧
      -Gmax ≤ (effectiveGravity enabled gBase rawAnom q Gmax).2.1 ∧
        (effectiveGravity enabled gBase rawAnom q Gmax).2.1 ≤ Gmax ∧
        -Gmax ≤ (effectiveGravity enabled gBase rawAnom q Gmax).2.2 ∧
          (effectiveGravity enabled gBase rawAnom q Gmax).2.2 ≤ Gmax := by
  have hb6 : -Gmax ≤ gBase.1 ∧ gBase.1 ≤ Gmax ∧ -Gmax ≤ gBase.2.1 ∧ gBase.2.1 ≤ Gmax ∧
      -Gmax ≤ gBase.2.2 ∧ gBase.2.2 ≤ Gmax := by grind
  have hc := clamp_vec_bounds hG (vadd3 gBase (vscale3 q rawAnom))
  cases enabled with
  | false => simpa [effectiveGravity] using hb6
  | true => simpa [effectiveGravity] using hc


def recoveryUnder (expF cosF sinF : Rat → Rat) (t wn zeta sd : Rat) : Rat :=
  expF (-(zeta*wn*t)) * (cosF (wn*sd*t) + (zeta/sd)*sinF (wn*sd*t))

def recoveryUnderEnv (expF : Rat → Rat) (t wn zeta sd : Rat) : Rat :=
  (1 + zeta/sd) * expF (-(zeta*wn*t))

theorem recovery_under_init (expF cosF sinF : Rat → Rat) (wn zeta sd : Rat)
    (hexp : ExpSpec expF) (htrig : TrigSpec sinF cosF) :
    recoveryUnder expF cosF sinF 0 wn zeta sd = 1 := by
  unfold recoveryUnder
  have he : expF (-(zeta*wn*0)) = 1 := by
    rw [show -(zeta*wn*0) = 0 by grind, hexp.exp_zero]
  have hc : cosF (wn*sd*0) = 1 := by
    rw [show wn*sd*0 = 0 by grind, htrig.cos_zero]
  have hs : sinF (wn*sd*0) = 0 := by
    rw [show wn*sd*0 = 0 by grind, htrig.sin_zero]
  rw [he, hc, hs]
  grind

theorem recovery_under_envelope (expF cosF sinF : Rat → Rat) (t wn zeta sd : Rat)
    (hexp : ExpSpec expF) (htrig : TrigSpec sinF cosF) (hz : 0 ≤ zeta) (hsd : 0 < sd) :
    0 ≤ recoveryUnderEnv expF t wn zeta sd ∧
      -recoveryUnderEnv expF t wn zeta sd ≤ recoveryUnder expF cosF sinF t wn zeta sd ∧
      recoveryUnder expF cosF sinF t wn zeta sd ≤ recoveryUnderEnv expF t wn zeta sd := by
  have hEpos := hexp.exp_pos (-(zeta*wn*t))
  have hk0 : 0 ≤ zeta/sd := rat_div_nonneg hz hsd
  have hcos := htrig.cos_bounds (wn*sd*t)
  have hsin := htrig.sin_bounds (wn*sd*t)
  have hEenv := hEpos
  unfold recoveryUnder recoveryUnderEnv
  generalize hEvar : expF (-(zeta*wn*t)) = E at hEpos hEenv ⊢
  generalize hkvar : zeta/sd = k at hk0 ⊢
  generalize hcvar : cosF (wn*sd*t) = c at hcos ⊢
  generalize hsvar : sinF (wn*sd*t) = s at hsin ⊢
  have hks := mul_unit_signed (a := s) (s := k) (S := k) hsin (by constructor <;> grind) hk0
  have hC : -(1 + k) ≤ c + k*s ∧ c + k*s ≤ 1 + k := by
    constructor <;> grind
  have hlo := Rat.mul_le_mul_of_nonneg_left hC.1 (show 0 ≤ E by grind)
  have hhi := Rat.mul_le_mul_of_nonneg_left hC.2 (show 0 ≤ E by grind)
  have hprodE := Rat.mul_nonneg (show 0 ≤ 1 + k by grind) (show 0 ≤ E by grind)
  constructor
  · exact hprodE
  · constructor <;> grind


theorem pos_of_nonneg_add_pos {a b : Rat} (ha : 0 < a) (hb : 0 ≤ b) : 0 < a + b := by grind
theorem neg_le_neg_of_le {a b : Rat} (h : a ≤ b) : -b ≤ -a := by grind
theorem neg_of_pos {x : Rat} (h : 0 < x) : -x < 0 := by grind

theorem nonneg_of_pos {x : Rat} (h : 0 < x) : 0 ≤ x := by grind
theorem ne_of_pos {x : Rat} (h : 0 < x) : x ≠ 0 := by grind
theorem le_chain {a b c : Rat} (h1 : a ≤ b) (h2 : b ≤ c) : a ≤ c := by grind
theorem gring_assoc_c (t eps al : Rat) : t*(eps*al) = eps*(al*t) := by grind

theorem eps_from_exp_inv_bound {E s C eps : Rat}
    (hE : 0 ≤ E) (heps : 0 < eps)
    (hinv : E*(1 + s) ≤ 1) (htC : C ≤ eps*s) :
    C*E ≤ eps := by
  have hCep : C ≤ eps*(1 + s) := by grind
  have hm1 := Rat.mul_le_mul_of_nonneg_right hCep hE
  have hm2 := Rat.mul_le_mul_of_nonneg_left hinv (show 0 ≤ eps by grind)
  have hEeps : 0 ≤ eps*E := Rat.mul_nonneg (show 0 ≤ eps by grind) hE
  have hmono : C*E ≤ eps := by grind
  exact hmono

theorem recovery_under_converges (expF cosF sinF : Rat → Rat) {wn zeta sd eps : Rat}
    (hexp : ExpSpec expF) (htrig : TrigSpec sinF cosF)
    (hz : 0 < zeta) (hsd : 0 < sd) (hwn : 0 < wn) (heps : 0 < eps) :
    ∃ T : Rat, 0 ≤ T ∧ ∀ t : Rat, T ≤ t →
      -eps ≤ recoveryUnder expF cosF sinF t wn zeta sd ∧
        recoveryUnder expF cosF sinF t wn zeta sd ≤ eps := by
  have hal : 0 < zeta*wn := Rat.mul_pos hz hwn
  have hk0 : 0 ≤ zeta/sd := rat_div_nonneg (nonneg_of_pos hz) hsd
  have hCpos : 0 < 1 + zeta/sd := pos_of_nonneg_add_pos (show (0 : Rat) < 1 by decide) hk0
  have hden : 0 < eps*(zeta*wn) := Rat.mul_pos heps hal
  have hT0 : 0 ≤ (1 + zeta/sd)/(eps*(zeta*wn)) := rat_div_nonneg (nonneg_of_pos hCpos) hden
  refine ⟨(1 + zeta/sd)/(eps*(zeta*wn)), hT0, ?_⟩
  intro t ht
  have henv := recovery_under_envelope expF cosF sinF t wn zeta sd hexp htrig (nonneg_of_pos hz) hsd
  have ht0 : 0 ≤ t := le_chain hT0 ht
  have hs0 : 0 ≤ zeta*wn*t := Rat.mul_nonneg (nonneg_of_pos hal) ht0
  have hinv := hexp.exp_neg_le_inv (zeta*wn*t) hs0
  have hmul_t := Rat.mul_le_mul_of_nonneg_right ht (nonneg_of_pos hden)
  have hcancel : ((1 + zeta/sd)/(eps*(zeta*wn)))*(eps*(zeta*wn)) = 1 + zeta/sd :=
    div_mul_cancel' _ _ (ne_of_pos hden)
  rw [hcancel, gring_assoc_c] at hmul_t
  have henv_le : recoveryUnderEnv expF t wn zeta sd ≤ eps := by
    unfold recoveryUnderEnv
    exact eps_from_exp_inv_bound (nonneg_of_pos (hexp.exp_pos (-(zeta*wn*t)))) heps hinv hmul_t
  have hlo : -eps ≤ recoveryUnder expF cosF sinF t wn zeta sd :=
    le_chain (neg_le_neg_of_le henv_le) henv.2.1
  have hhi : recoveryUnder expF cosF sinF t wn zeta sd ≤ eps :=
    le_chain henv.2.2 henv_le
  exact ⟨hlo, hhi⟩
theorem recovery_under_half_turn_value (expF cosF sinF : Rat → Rat) {pi t wn zeta sd : Rat}
    (ht : wn*sd*t = pi) (hcos : cosF pi = -1) (hsin : sinF pi = 0) :
    recoveryUnder expF cosF sinF t wn zeta sd = -expF (-(zeta*wn*t)) := by
  unfold recoveryUnder
  rw [ht, hcos, hsin, Rat.mul_zero]
  grind

theorem recovery_under_half_turn_at_pi_div (expF cosF sinF : Rat → Rat) {pi wn zeta sd : Rat}
    (hwn : 0 < wn) (hsd : 0 < sd) (hcos : cosF pi = -1) (hsin : sinF pi = 0) :
    recoveryUnder expF cosF sinF (pi/(wn*sd)) wn zeta sd = -expF (-(zeta*wn*(pi/(wn*sd)))) := by
  have hprod : 0 < wn*sd := Rat.mul_pos hwn hsd
  have hcomm : wn*sd*(pi/(wn*sd)) = (pi/(wn*sd))*(wn*sd) := Rat.mul_comm (wn*sd) (pi/(wn*sd))
  have ht : wn*sd*(pi/(wn*sd)) = pi := by
    rw [hcomm]
    exact div_mul_cancel' pi (wn*sd) (ne_of_pos hprod)
  exact recovery_under_half_turn_value (t := pi/(wn*sd)) (zeta := zeta) expF cosF sinF ht hcos hsin

theorem recovery_under_overshoot_exists (expF cosF sinF : Rat → Rat) {pi t wn zeta sd : Rat}
    (hexp : ExpSpec expF) (htrig : TrigSpec sinF cosF)
    (ht : wn*sd*t = pi) (hcos : cosF pi = -1) (hsin : sinF pi = 0) :
    recoveryUnder expF cosF sinF 0 wn zeta sd = 1 ∧
      recoveryUnder expF cosF sinF t wn zeta sd = -expF (-(zeta*wn*t)) ∧
      recoveryUnder expF cosF sinF t wn zeta sd < 0 := by
  have h0 := recovery_under_init expF cosF sinF wn zeta sd hexp htrig
  have hv := recovery_under_half_turn_value (zeta := zeta) expF cosF sinF ht hcos hsin
  have hneg := neg_of_pos (hexp.exp_pos (-(zeta*wn*t)))
  exact ⟨h0, hv, by rw [hv]; exact hneg⟩



theorem grat_pos_one : (0 : Rat) < 1 := by decide
theorem grat_pos_two : (0 : Rat) < 2 := by decide

theorem one_add_nonneg {x : Rat} (hx : 0 ≤ x) : 0 ≤ 1 + x := by grind
theorem one_add_pos {x : Rat} (hx : 0 ≤ x) : 0 < 1 + x := by grind
theorem neg_le_of_nonneg {q eps : Rat} (heps : 0 ≤ eps) (hq : 0 ≤ q) : -eps ≤ q := by grind
theorem pos_of_gt_one {x : Rat} (hx : 1 < x) : 0 < x := by grind
theorem sub_nonpos_of_le {a b : Rat} (h : a ≤ b) : a - b ≤ 0 := by grind
theorem neg_nonpos_of_nonneg {x : Rat} (hx : 0 ≤ x) : -x ≤ 0 := by grind

theorem mul_nonpos_of_nonpos_pos {b e : Rat} (hb : b ≤ 0) (he : 0 < e) : b*e ≤ 0 := by
  have h := Rat.mul_nonneg (show 0 ≤ -b by grind) (show 0 ≤ e by grind)
  grind

theorem mul_nonneg_of_nonpos_nonpos {b d : Rat} (hb : b ≤ 0) (hd : d ≤ 0) : 0 ≤ b*d := by
  have h := Rat.mul_nonneg (show 0 ≤ -b by grind) (show 0 ≤ -d by grind)
  grind

theorem eq_of_mul_eq_mul_right_pos {a b c : Rat} (hc : 0 < c) (h : a*c = b*c) : a = b := by
  have h1 := le_of_mul_le_mul_right_pos hc (show a*c ≤ b*c by grind)
  have h2 := le_of_mul_le_mul_right_pos hc (show b*c ≤ a*c by grind)
  grind

theorem le_eps_of_scale {x L C eps : Rat} (hL : 0 < L) (h1 : x*L ≤ C) (h2 : C ≤ eps*L) : x ≤ eps := by
  apply le_of_mul_le_mul_right_pos hL
  grind

theorem eps_times_one_add_ge {eps s C : Rat} (heps : 0 ≤ eps) (hs : 0 ≤ s) (hC : C ≤ eps*s) :
    C ≤ eps*(1 + s) := by
  have hp := Rat.mul_nonneg heps hs
  grind

def recoveryCrit (expF : Rat → Rat) (t wn : Rat) : Rat :=
  (1 + wn*t) * expF (-(wn*t))

theorem recovery_crit_init (expF : Rat → Rat) (wn : Rat) (hexp : ExpSpec expF) :
    recoveryCrit expF 0 wn = 1 := by
  unfold recoveryCrit
  have he : expF (-(wn*0)) = 1 := by
    rw [show -(wn*0) = 0 by grind, hexp.exp_zero]
  rw [he]
  grind

theorem crit_scaled_helper {E s : Rat} (h : E*(1 + s)*(1 + s) ≤ 2) :
    (1 + s)*E*(1 + s) ≤ 2 := by
  grind

theorem recovery_crit_scaled_bound (expF : Rat → Rat) (hexp : ExpSpec expF) {t wn : Rat}
    (ht : 0 ≤ t) (hw : 0 ≤ wn) :
    recoveryCrit expF t wn * (1 + wn*t) ≤ 2 := by
  have hs0 : 0 ≤ wn*t := Rat.mul_nonneg hw ht
  have h := hexp.exp_neg_le_sq_inv (wn*t) hs0
  unfold recoveryCrit
  exact crit_scaled_helper h

theorem recovery_crit_bounds (expF : Rat → Rat) (hexp : ExpSpec expF) {t wn : Rat}
    (ht : 0 ≤ t) (hw : 0 ≤ wn) :
    0 ≤ recoveryCrit expF t wn ∧ recoveryCrit expF t wn ≤ 1 := by
  have hs0 : 0 ≤ wn*t := Rat.mul_nonneg hw ht
  have hE0 := nonneg_of_pos (hexp.exp_pos (-(wn*t)))
  have hinv := hexp.exp_neg_le_inv (wn*t) hs0
  have hLnon := one_add_nonneg hs0
  unfold recoveryCrit
  constructor
  · exact Rat.mul_nonneg hLnon hE0
  · rw [Rat.mul_comm (1 + wn*t) (expF (-(wn*t)))]
    exact hinv

theorem recovery_crit_converges (expF : Rat → Rat) {wn eps : Rat}
    (hexp : ExpSpec expF) (hwn : 0 < wn) (heps : 0 < eps) :
    ∃ T : Rat, 0 ≤ T ∧ ∀ t : Rat, T ≤ t →
      -eps ≤ recoveryCrit expF t wn ∧ recoveryCrit expF t wn ≤ eps := by
  have hden : 0 < eps*wn := Rat.mul_pos heps hwn
  have hT0 : 0 ≤ 2/(eps*wn) := rat_div_nonneg (nonneg_of_pos grat_pos_two) hden
  refine ⟨2/(eps*wn), hT0, ?_⟩
  intro t ht
  have ht0 : 0 ≤ t := le_chain hT0 ht
  have hs0 : 0 ≤ wn*t := Rat.mul_nonneg (nonneg_of_pos hwn) ht0
  have hb := recovery_crit_bounds expF hexp ht0 (nonneg_of_pos hwn)
  have hscale := recovery_crit_scaled_bound expF hexp ht0 (nonneg_of_pos hwn)
  have hLpos := one_add_pos hs0
  have hmul_t := Rat.mul_le_mul_of_nonneg_right ht (nonneg_of_pos hden)
  rw [div_mul_cancel' 2 (eps*wn) (ne_of_pos hden), gring_assoc_c] at hmul_t
  have h2 : 2 ≤ eps*(1 + wn*t) := eps_times_one_add_ge (nonneg_of_pos heps) hs0 hmul_t
  have hhi : recoveryCrit expF t wn ≤ eps := le_eps_of_scale hLpos hscale h2
  have hlo : -eps ≤ recoveryCrit expF t wn := neg_le_of_nonneg (nonneg_of_pos heps) hb.1
  exact ⟨hlo, hhi⟩



theorem add_pos_pos {a b : Rat} (ha : 0 < a) (hb : 0 < b) : 0 < a + b := by grind
theorem le_of_lt_rat {a b : Rat} (h : a < b) : a ≤ b := by grind

theorem gring_lin_c (zeta sd : Rat) : (zeta + sd) + (sd - zeta) = 2*sd := by grind
theorem gring_add_mul (a b c : Rat) : (a + b)*c = a*c + b*c := by grind
theorem gring_exp_arg_sum (zeta sd wn t : Rat) :
    (-((zeta - sd)*wn*t)) + (-(2*sd*wn*t)) = -((zeta + sd)*wn*t) := by grind
theorem gring_over_form (A B E1 Ed : Rat) : E1*(A + B*Ed) = A*E1 + B*(E1*Ed) := by grind

def overCoeffA (zeta sd : Rat) : Rat := (zeta + sd)/(2*sd)
def overCoeffB (zeta sd : Rat) : Rat := (sd - zeta)/(2*sd)

def recoveryOver (expF : Rat → Rat) (t wn zeta sd : Rat) : Rat :=
  overCoeffA zeta sd * expF (-((zeta - sd)*wn*t)) + overCoeffB zeta sd * expF (-((zeta + sd)*wn*t))

theorem over_coeffs_sum_one {zeta sd : Rat} (hsd : 0 < sd) :
    overCoeffA zeta sd + overCoeffB zeta sd = 1 := by
  have h2sd : 0 < 2*sd := Rat.mul_pos grat_pos_two hsd
  apply eq_of_mul_eq_mul_right_pos h2sd
  rw [gring_add_mul]
  have hA : overCoeffA zeta sd*(2*sd) = zeta + sd := by
    unfold overCoeffA
    exact div_mul_cancel' (zeta + sd) (2*sd) (ne_of_pos h2sd)
  have hB : overCoeffB zeta sd*(2*sd) = sd - zeta := by
    unfold overCoeffB
    exact div_mul_cancel' (sd - zeta) (2*sd) (ne_of_pos h2sd)
  rw [hA, hB, Rat.one_mul]
  exact gring_lin_c zeta sd

theorem over_coeffA_pos {zeta sd : Rat} (hz : 0 < zeta) (hsd : 0 < sd) :
    0 < overCoeffA zeta sd := by
  unfold overCoeffA
  exact rat_div_pos (add_pos_pos hz hsd) (Rat.mul_pos grat_pos_two hsd)

theorem sd_lt_zeta_of_sq {sd zeta : Rat} (_hsd : 0 < sd) (hz : 0 < zeta) (hsq : sd*sd = zeta*zeta - 1) :
    sd < zeta := by
  have hle : sd ≤ zeta := le_upper_of_sq hz (by rw [hsq]; grind)
  have hne : sd ≠ zeta := by
    intro heq
    rw [heq] at hsq
    grind
  grind

theorem over_coeffB_nonpos {zeta sd : Rat} (hsdz : sd < zeta) (hsd : 0 < sd) :
    overCoeffB zeta sd ≤ 0 := by
  unfold overCoeffB
  have h2sd : 0 < 2*sd := Rat.mul_pos grat_pos_two hsd
  apply div_le_of_le_mul h2sd
  rw [Rat.zero_mul]
  exact sub_nonpos_of_le (le_of_lt_rat hsdz)

theorem over_bounds_pure {A B E1 Ed : Rat}
    (hB0 : B ≤ 0) (hE1 : 0 < E1) (hEd : 0 < Ed) (hEd1 : Ed ≤ 1) (hAB : A + B = 1) :
    0 < E1*(A + B*Ed) ∧ E1*(A + B*Ed) ≤ A*E1 := by
  have hEdm : 0 ≤ 1 - Ed := by grind
  have hBm : 0 ≤ -B := by grind
  have hp := Rat.mul_nonneg hBm hEdm
  have hbr : 0 < A + B*Ed := by grind
  constructor
  · exact Rat.mul_pos hE1 hbr
  · have hBnon : 0 ≤ -B := by grind
    have hE1n := nonneg_of_pos hE1
    have hEdn := nonneg_of_pos hEd
    have hp1 := Rat.mul_nonneg hBnon hE1n
    have hp2 := Rat.mul_nonneg hp1 hEdn
    grind

theorem recovery_over_init (expF : Rat → Rat) {wn zeta sd : Rat}
    (hsd : 0 < sd) (hexp : ExpSpec expF) :
    recoveryOver expF 0 wn zeta sd = 1 := by
  unfold recoveryOver
  have he1 : expF (-((zeta - sd)*wn*0)) = 1 := by simp [hexp.exp_zero]
  have he2 : expF (-((zeta + sd)*wn*0)) = 1 := by simp [hexp.exp_zero]
  rw [he1, he2, Rat.mul_one, Rat.mul_one]
  exact over_coeffs_sum_one hsd

theorem recovery_over_pos_and_env (expF : Rat → Rat) (hexp : ExpSpec expF) {t wn zeta sd : Rat}
    (ht : 0 ≤ t) (hwn : 0 < wn) (hz : 1 < zeta) (hsd : 0 < sd) (hsq : sd*sd = zeta*zeta - 1) :
    0 < recoveryOver expF t wn zeta sd ∧
      recoveryOver expF t wn zeta sd ≤ overCoeffA zeta sd * expF (-((zeta - sd)*wn*t)) := by
  have hsdz : sd < zeta := sd_lt_zeta_of_sq hsd (pos_of_gt_one hz) hsq
  have hApos := over_coeffA_pos (pos_of_gt_one hz) hsd
  have hB0 := over_coeffB_nonpos hsdz hsd
  have hAB := over_coeffs_sum_one (zeta := zeta) hsd
  have hE1pos := hexp.exp_pos (-((zeta - sd)*wn*t))
  have hEdpos := hexp.exp_pos (-(2*sd*wn*t))
  have h0a : (0 : Rat) ≤ 2*sd*wn := Rat.mul_nonneg (nonneg_of_pos (Rat.mul_pos grat_pos_two hsd)) (nonneg_of_pos hwn)
  have h0b : (0 : Rat) ≤ 2*sd*wn*t := Rat.mul_nonneg h0a ht
  have hEd_le := hexp.exp_le_one_nonpos (-(2*sd*wn*t)) (neg_nonpos_of_nonneg h0b)
  have hadd := hexp.exp_add (-((zeta - sd)*wn*t)) (-(2*sd*wn*t))
  rw [gring_exp_arg_sum] at hadd
  have hform : recoveryOver expF t wn zeta sd =
      overCoeffA zeta sd*expF (-((zeta - sd)*wn*t)) +
        overCoeffB zeta sd*(expF (-((zeta - sd)*wn*t))*expF (-(2*sd*wn*t))) := by
    unfold recoveryOver
    rw [hadd]
  rw [hform]
  generalize hAvar : overCoeffA zeta sd = A at hApos hAB ⊢
  generalize hBvar : overCoeffB zeta sd = B at hB0 hAB ⊢
  generalize hE1var : expF (-((zeta - sd)*wn*t)) = E1 at hE1pos ⊢
  generalize hEdvar : expF (-(2*sd*wn*t)) = Ed at hEdpos hEd_le ⊢
  have hbr := over_bounds_pure hB0 hE1pos hEdpos hEd_le hAB
  rw [gring_over_form] at hbr
  exact hbr



theorem sub_pos_of_lt {a b : Rat} (h : a < b) : 0 < b - a := by grind
theorem not_lt_of_gt_rat {a b : Rat} (h : a < b) : ¬ (b < a) := by grind
theorem ne_of_gt_sym {a b : Rat} (h : a < b) : b ≠ a := by grind
theorem not_lt_of_eq_rat {a b : Rat} (h : a = b) : ¬ (a < b) := by grind

theorem scale_le_of_factor_le {A E L : Rat} (hA : 0 ≤ A) (h : E*L ≤ 1) : (A*E)*L ≤ A := by
  have hm := Rat.mul_le_mul_of_nonneg_left h hA
  grind

theorem recovery_over_converges (expF : Rat → Rat) {wn zeta sd eps : Rat}
    (hexp : ExpSpec expF) (hwn : 0 < wn) (hz : 1 < zeta) (hsd : 0 < sd)
    (hsq : sd*sd = zeta*zeta - 1) (heps : 0 < eps) :
    ∃ T : Rat, 0 ≤ T ∧ ∀ t : Rat, T ≤ t →
      -eps ≤ recoveryOver expF t wn zeta sd ∧ recoveryOver expF t wn zeta sd ≤ eps := by
  have hsdz : sd < zeta := sd_lt_zeta_of_sq (zeta := zeta) hsd (pos_of_gt_one hz) hsq
  have hzs : 0 < zeta - sd := sub_pos_of_lt hsdz
  have hal : 0 < (zeta - sd)*wn := Rat.mul_pos hzs hwn
  have hApos := over_coeffA_pos (pos_of_gt_one hz) hsd
  have hden : 0 < eps*((zeta - sd)*wn) := Rat.mul_pos heps hal
  have hT0 : 0 ≤ overCoeffA zeta sd/(eps*((zeta - sd)*wn)) :=
    rat_div_nonneg (nonneg_of_pos hApos) hden
  refine ⟨overCoeffA zeta sd/(eps*((zeta - sd)*wn)), hT0, ?_⟩
  intro t ht
  have ht0 : 0 ≤ t := le_chain hT0 ht
  have hs0 : 0 ≤ (zeta - sd)*wn*t := Rat.mul_nonneg (nonneg_of_pos hal) ht0
  have hb := recovery_over_pos_and_env expF hexp ht0 hwn hz hsd hsq
  have hinv := hexp.exp_neg_le_inv ((zeta - sd)*wn*t) hs0
  have hLpos : 0 < 1 + (zeta - sd)*wn*t := one_add_pos hs0
  have hmul_t := Rat.mul_le_mul_of_nonneg_right ht (nonneg_of_pos hden)
  rw [div_mul_cancel' (overCoeffA zeta sd) (eps*((zeta - sd)*wn)) (ne_of_pos hden), gring_assoc_c] at hmul_t
  have h2 : overCoeffA zeta sd ≤ eps*(1 + (zeta - sd)*wn*t) :=
    eps_times_one_add_ge (nonneg_of_pos heps) hs0 hmul_t
  have h1 : (overCoeffA zeta sd * expF (-((zeta - sd)*wn*t)))*(1 + (zeta - sd)*wn*t) ≤
      overCoeffA zeta sd :=
    scale_le_of_factor_le (nonneg_of_pos hApos) hinv
  have hscale_q : recoveryOver expF t wn zeta sd * (1 + (zeta - sd)*wn*t) ≤ overCoeffA zeta sd :=
    le_chain (Rat.mul_le_mul_of_nonneg_right hb.2 (nonneg_of_pos hLpos)) h1
  have hhi : recoveryOver expF t wn zeta sd ≤ eps := le_eps_of_scale hLpos hscale_q h2
  have hlo : -eps ≤ recoveryOver expF t wn zeta sd := neg_le_of_nonneg (nonneg_of_pos heps) (nonneg_of_pos hb.1)
  exact ⟨hlo, hhi⟩

def gravityRecoveryQ (expF cosF sinF sqrtF : Rat → Rat) (t wn zeta : Rat) : Rat :=
  if zeta < 1 then
    recoveryUnder expF cosF sinF t wn zeta (sqrtF (1 - zeta*zeta))
  else if zeta = 1 then
    recoveryCrit expF t wn
  else
    recoveryOver expF t wn zeta (sqrtF (zeta*zeta - 1))

theorem grq_under_branch (expF cosF sinF sqrtF : Rat → Rat) {t wn zeta : Rat} (hz : zeta < 1) :
    gravityRecoveryQ expF cosF sinF sqrtF t wn zeta =
      recoveryUnder expF cosF sinF t wn zeta (sqrtF (1 - zeta*zeta)) := by
  simp only [gravityRecoveryQ, hz, ↓reduceIte]

theorem grq_crit_branch (expF cosF sinF sqrtF : Rat → Rat) {t wn zeta : Rat} (hz : zeta = 1) :
    gravityRecoveryQ expF cosF sinF sqrtF t wn zeta = recoveryCrit expF t wn := by
  have h3 : ¬ ((1 : Rat) < 1) := not_lt_of_eq_rat (rfl : (1 : Rat) = 1)
  simp only [gravityRecoveryQ, hz, h3, ↓reduceIte]

theorem grq_over_branch (expF cosF sinF sqrtF : Rat → Rat) {t wn zeta : Rat} (hz : 1 < zeta) :
    gravityRecoveryQ expF cosF sinF sqrtF t wn zeta =
      recoveryOver expF t wn zeta (sqrtF (zeta*zeta - 1)) := by
  have h1 : ¬ (zeta < 1) := not_lt_of_gt_rat hz
  have h2 : zeta ≠ 1 := ne_of_gt_sym hz
  simp only [gravityRecoveryQ, h1, h2, ↓reduceIte]

theorem one_sub_sq_pos {zeta : Rat} (h0 : 0 < zeta) (h1 : zeta < 1) : 0 < 1 - zeta*zeta := by
  have hm := Rat.mul_le_mul_of_nonneg_right (le_of_lt_rat h1) (nonneg_of_pos h0)
  have hrl : zeta*zeta ≤ zeta := by grind
  grind

theorem sq_gt_one_of_gt_one {z : Rat} (h : 1 < z) : 1 < z*z := by
  have hz : 0 < z := pos_of_gt_one h
  have hs := rat_sq_nn (z - 1)
  grind

theorem gravity_recovery_q_under_init (expF cosF sinF sqrtF : Rat → Rat) {wn zeta : Rat}
    (hexp : ExpSpec expF) (htrig : TrigSpec sinF cosF)
    (h1 : zeta < 1) :
    gravityRecoveryQ expF cosF sinF sqrtF 0 wn zeta = 1 := by
  rw [grq_under_branch expF cosF sinF sqrtF h1]
  exact recovery_under_init expF cosF sinF wn zeta (sqrtF (1 - zeta*zeta)) hexp htrig

theorem gravity_recovery_q_crit_init (expF cosF sinF sqrtF : Rat → Rat) {wn zeta : Rat}
    (hexp : ExpSpec expF) (hz : zeta = 1) :
    gravityRecoveryQ expF cosF sinF sqrtF 0 wn zeta = 1 := by
  rw [grq_crit_branch expF cosF sinF sqrtF hz]
  exact recovery_crit_init expF wn hexp

theorem gravity_recovery_q_over_init (expF cosF sinF sqrtF : Rat → Rat) {wn zeta : Rat}
    (hsqrt : SqrtSpec sqrtF) (hexp : ExpSpec expF) (hz : 1 < zeta) :
    gravityRecoveryQ expF cosF sinF sqrtF 0 wn zeta = 1 := by
  have hsq1 := sq_gt_one_of_gt_one hz
  have hpos : 0 < zeta*zeta - 1 := by
    have hsub := sub_pos_of_lt hsq1
    grind
  have hsd : 0 < sqrtF (zeta*zeta - 1) := hsqrt.sqrt_pos _ hpos
  rw [grq_over_branch expF cosF sinF sqrtF hz]
  exact recovery_over_init expF (zeta := zeta) hsd hexp

theorem gravity_recovery_q_under_converges (expF cosF sinF sqrtF : Rat → Rat) {wn zeta eps : Rat}
    (hsqrt : SqrtSpec sqrtF) (hexp : ExpSpec expF) (htrig : TrigSpec sinF cosF)
    (h0 : 0 < zeta) (h1 : zeta < 1) (hwn : 0 < wn) (heps : 0 < eps) :
    ∃ T : Rat, 0 ≤ T ∧ ∀ t : Rat, T ≤ t →
      -eps ≤ gravityRecoveryQ expF cosF sinF sqrtF t wn zeta ∧
        gravityRecoveryQ expF cosF sinF sqrtF t wn zeta ≤ eps := by
  have hsd := hsqrt.sqrt_pos (1 - zeta*zeta) (one_sub_sq_pos h0 h1)
  have hc := recovery_under_converges expF cosF sinF (sd := sqrtF (1 - zeta*zeta)) hexp htrig h0 hsd hwn heps
  refine ⟨hc.choose, hc.choose_spec.1, ?_⟩
  intro t ht
  rw [grq_under_branch expF cosF sinF sqrtF h1]
  exact hc.choose_spec.2 t ht

theorem gravity_recovery_q_crit_converges (expF cosF sinF sqrtF : Rat → Rat) {wn zeta eps : Rat}
    (hexp : ExpSpec expF) (hz : zeta = 1) (hwn : 0 < wn) (heps : 0 < eps) :
    ∃ T : Rat, 0 ≤ T ∧ ∀ t : Rat, T ≤ t →
      -eps ≤ gravityRecoveryQ expF cosF sinF sqrtF t wn zeta ∧
        gravityRecoveryQ expF cosF sinF sqrtF t wn zeta ≤ eps := by
  have hc := recovery_crit_converges expF hexp hwn heps
  refine ⟨hc.choose, hc.choose_spec.1, ?_⟩
  intro t ht
  rw [grq_crit_branch expF cosF sinF sqrtF hz]
  exact hc.choose_spec.2 t ht

theorem gravity_recovery_q_over_converges (expF cosF sinF sqrtF : Rat → Rat) {wn zeta eps : Rat}
    (hsqrt : SqrtSpec sqrtF) (hexp : ExpSpec expF)
    (hz : 1 < zeta) (hwn : 0 < wn) (heps : 0 < eps) :
    ∃ T : Rat, 0 ≤ T ∧ ∀ t : Rat, T ≤ t →
      -eps ≤ gravityRecoveryQ expF cosF sinF sqrtF t wn zeta ∧
        gravityRecoveryQ expF cosF sinF sqrtF t wn zeta ≤ eps := by
  have hsq1 := sq_gt_one_of_gt_one hz
  have hpos : 0 < zeta*zeta - 1 := by
    have hsub := sub_pos_of_lt hsq1
    grind
  have hsd := hsqrt.sqrt_pos (zeta*zeta - 1) hpos
  have hsdsq := hsqrt.sqrt_sq (zeta*zeta - 1) hpos
  have hc := recovery_over_converges expF (zeta := zeta) (sd := sqrtF (zeta*zeta - 1)) hexp hwn hz hsd hsdsq heps
  refine ⟨hc.choose, hc.choose_spec.1, ?_⟩
  intro t ht
  rw [grq_over_branch expF cosF sinF sqrtF hz]
  exact hc.choose_spec.2 t ht

theorem gring_rate_lhs (A B R1 R2 c : Rat) :
    (A*(-R1) + B*(-R2))*c = (A*c)*(-R1) + (B*c)*(-R2) := by grind
theorem gring_rate_fin (zeta sd wn : Rat) :
    (zeta + sd)*(-((zeta - sd)*wn)) + (sd - zeta)*(-((zeta + sd)*wn)) = 0 := by grind
theorem gring_neg_add_self (x : Rat) : -x + x = 0 := by grind
theorem gring_neg_mul_add (z wn : Rat) : -z*wn + z*wn = 0 := by grind

theorem over_initial_rate_zero {zeta sd wn : Rat} (hsd : 0 < sd) :
    overCoeffA zeta sd * (-((zeta - sd)*wn)) + overCoeffB zeta sd * (-((zeta + sd)*wn)) = 0 := by
  have h2sd : 0 < 2*sd := Rat.mul_pos grat_pos_two hsd
  have hA : overCoeffA zeta sd*(2*sd) = zeta + sd := by
    unfold overCoeffA
    exact div_mul_cancel' (zeta + sd) (2*sd) (ne_of_pos h2sd)
  have hB : overCoeffB zeta sd*(2*sd) = sd - zeta := by
    unfold overCoeffB
    exact div_mul_cancel' (sd - zeta) (2*sd) (ne_of_pos h2sd)
  apply eq_of_mul_eq_mul_right_pos h2sd
  rw [gring_rate_lhs, hA, hB, Rat.zero_mul]
  exact gring_rate_fin zeta sd wn

theorem under_initial_rate_coeff_zero {zeta sd wn : Rat} (hsd : 0 < sd) :
    -zeta*wn + (zeta/sd)*(wn*sd) = 0 := by
  have hterm : (zeta/sd)*(wn*sd) = zeta*wn := by
    rw [show wn*sd = sd*wn from Rat.mul_comm wn sd, ← Rat.mul_assoc,
      div_mul_cancel' zeta sd (ne_of_pos hsd)]
  rw [hterm]
  exact gring_neg_mul_add zeta wn



def buoyancyAccel (n2 z : Rat) : Rat := -(n2*z)

theorem neg_pos_of_neg {z : Rat} (h : z < 0) : 0 < -z := by grind

theorem gring_mul_neg_right (a b : Rat) : a*(-b) = -(a*b) := by grind

theorem buoyancy_restoring_direction {n2 : Rat} (hn2 : 0 < n2) :
    (0 < z → buoyancyAccel n2 z < 0) ∧ (z < 0 → buoyancyAccel n2 z > 0) ∧
      (z = 0 → buoyancyAccel n2 z = 0) := by
  refine ⟨?_, ?_, ?_⟩
  · intro hz
    have hm := Rat.mul_pos hn2 hz
    have hneg := neg_of_pos hm
    unfold buoyancyAccel
    exact hneg
  · intro hz
    have hzn := neg_pos_of_neg hz
    have hm := Rat.mul_pos hn2 hzn
    rw [gring_mul_neg_right] at hm
    unfold buoyancyAccel
    exact hm
  · intro hz
    unfold buoyancyAccel
    rw [hz, Rat.mul_zero]
    grind

def bruntN2 (g theta grad : Rat) : Rat := (g/theta)*grad

theorem brunt_n2_nonneg {g theta grad : Rat} (hg : 0 ≤ g) (htheta : 0 < theta) (hgrad : 0 ≤ grad) :
    0 ≤ bruntN2 g theta grad := by
  unfold bruntN2
  exact Rat.mul_nonneg (rat_div_nonneg hg htheta) hgrad

theorem brunt_n2_monotone_in_g {g1 g2 theta grad : Rat} (h12 : g1 ≤ g2) (htheta : 0 < theta) (hgrad : 0 ≤ grad) :
    bruntN2 g1 theta grad ≤ bruntN2 g2 theta grad := by
  have hgdiv : g1/theta ≤ g2/theta :=
    div_le_div_of_cross (a := g1) (b := theta) (c := g2) (d := theta) htheta htheta
      (Rat.mul_le_mul_of_nonneg_right h12 (nonneg_of_pos htheta))
  unfold bruntN2
  exact Rat.mul_le_mul_of_nonneg_right hgdiv hgrad

def streamGravityWave {n} (psi : Scalar n) (invDx : Rat) : Velocity n := fun c =>
  ((psi (down c) - psi c)*invDx, (psi c - psi (left c))*invDx, 0)

theorem stream_gravity_wave_div_free {n} (psi : Scalar n) (invDx : Rat) (c : Cell n) :
    divergence (streamGravityWave psi invDx) invDx c = 0 := by
  rcases c with ⟨x, y, z⟩
  simp [divergence, streamGravityWave, left, down]
  grind

def sampleShearPsi : Scalar 2 := fun c => (c.1.val : Rat) * (c.2.1.val : Rat)

theorem sample_shear_wave_nonzero_div_free :
    divergence (streamGravityWave sampleShearPsi 1) 1 ((1 : Fin 3), (1 : Fin 3), (0 : Fin 3)) = 0 ∧
      (streamGravityWave sampleShearPsi 1 ((1 : Fin 3), (0 : Fin 3), (0 : Fin 3))).1 ≠
        (streamGravityWave sampleShearPsi 1 ((1 : Fin 3), (2 : Fin 3), (0 : Fin 3))).1 := by
  constructor
  · exact stream_gravity_wave_div_free sampleShearPsi 1 _
  · simp only [streamGravityWave]
    try dsimp only
    have hd1 : down ((1 : Fin 3), (0 : Fin 3), (0 : Fin 3)) = ((1 : Fin 3), (2 : Fin 3), (0 : Fin 3)) := by
      simp [down, prev]
    have hd2 : down ((1 : Fin 3), (2 : Fin 3), (0 : Fin 3)) = ((1 : Fin 3), (1 : Fin 3), (0 : Fin 3)) := by
      simp [down, prev]
    rw [hd1, hd2]
    simp [sampleShearPsi]
    grind

def eulerStep (dt k x v : Rat) : Rat × Rat := (x + dt*v, v - dt*(k*x))

def mechEnergy (k x v : Rat) : Rat := (k/2)*x*x + (1/2)*v*v

theorem explicit_euler_energy_blowup :
    let s1 := eulerStep (1/10) 100 1 0
    let s2 := eulerStep (1/10) 100 s1.1 s1.2
    mechEnergy 100 s1.1 s1.2 = 2 * mechEnergy 100 1 0 ∧
      mechEnergy 100 s2.1 s2.2 > mechEnergy 100 s1.1 s1.2 := by
  try dsimp only
  unfold eulerStep mechEnergy
  try dsimp only
  grind

#print axioms mul_bounds_sym
#print axioms softGrav_center_zero
#print axioms softGrav_sq_kernel_cross
#print axioms softGrav_sq_kernel_bound
#print axioms softGrav_norm_sq_bound
#print axioms softGrav_norm_bound
#print axioms softGrav_bound_antitone_in_eps
#print axioms anomaly_window_bounds
#print axioms anomaly_window_inner_one
#print axioms anomaly_window_outer_zero
#print axioms anomaly_delta_zero_outside
#print axioms anomaly_delta_bounds
#print axioms sum_vec3_bound
#print axioms clamp_vec_bounds
#print axioms effective_gravity_disabled
#print axioms effective_gravity_q_zero_restores_base
#print axioms effective_gravity_bounds
#print axioms recovery_under_init
#print axioms recovery_under_envelope
#print axioms recovery_under_converges
#print axioms recovery_under_half_turn_value
#print axioms recovery_under_overshoot_exists
#print axioms recovery_crit_init
#print axioms recovery_crit_bounds
#print axioms recovery_crit_converges
#print axioms over_coeffs_sum_one
#print axioms recovery_over_init
#print axioms recovery_over_pos_and_env
#print axioms recovery_over_converges
#print axioms gravity_recovery_q_under_init
#print axioms gravity_recovery_q_crit_init
#print axioms gravity_recovery_q_over_init
#print axioms gravity_recovery_q_under_converges
#print axioms gravity_recovery_q_crit_converges
#print axioms gravity_recovery_q_over_converges
#print axioms over_initial_rate_zero
#print axioms under_initial_rate_coeff_zero
#print axioms buoyancy_restoring_direction
#print axioms brunt_n2_monotone_in_g
#print axioms stream_gravity_wave_div_free
#print axioms sample_shear_wave_nonzero_div_free
#print axioms explicit_euler_energy_blowup

theorem softGrav_kernel_peak_tight {u e : Rat} (hu : 2*u = e) :
    27 * e * e * u = 4 * ((u + e)*(u + e)*(u + e)) := by
  grind

#print axioms softGrav_kernel_peak_tight

end TritEngine.Gravity
