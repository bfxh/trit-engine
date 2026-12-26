import TritEngine.NsWind

/-!
# Field-kernel lemmas

Kernel-side facts for `crates/trit-physics/src/field.rs`, the force-field
sampler that sits next to the rigid-body solver (point gravity, stratified
buoyancy, wind with implicit drag, box interventions).

* **Wind drag** — `FieldKind::Wind` samples `a = k*(u - v)/(1 + k*dt)` and the
  solver integrates `v' = v + dt*a` in the same semi-implicit step.
  `drag_step_blend` shows one step is the convex blend
  `(1 - s)*v + s*u` with `s = dt*k/(1 + dt*k)`; `drag_weight_bounds` puts `s`
  in `[0, 1]`; `drag_step_bounds` therefore keeps every component inside the
  interval spanned by `v` and `u` (a body can never overshoot the wind);
  `drag_closes_gap` bounds the remaining speed gap by `1/(1 + k*dt)`.
  `drag_zero_coeff` (drag 0 is the identity) and `drag_no_change_at_wind`
  (a body already at wind speed stays there) are the degenerate cases.
* **Per-component clamp** — `clamp_accel` in `field.rs` is
  `clampR (-A) A` per component, the same clamp as `clampVec` in
  `Gravity.lean` (`clamp_vec_bounds`), used by `PointGravity` and `Buoyancy`.
-/

namespace TritEngine.FieldKernel

open TritEngine.NsWind (rat_div_nonneg div_le_of_le_mul div_mul_cancel')

/-- Implicit linear drag acceleration per component. -/
def dragAccel (k dt u v : Rat) : Rat := k * (u - v) / (1 + k * dt)

/-- One velocity step under `dragAccel`: `v' = v + dt * a`. -/
def dragStep (k dt u v : Rat) : Rat := v + dt * dragAccel k dt u v

/-- Blend weight `s = dt*k/(1 + dt*k)` toward the wind speed `u`. -/
def dragWeight (k dt : Rat) : Rat := dt * k / (1 + dt * k)

theorem denom_pos {k dt : Rat} (hk : 0 ≤ k) (hdt : 0 ≤ dt) : 0 < 1 + k * dt := by
  have h : 0 ≤ k * dt := Rat.mul_nonneg hk hdt
  grind

theorem drag_step_blend (k dt u v : Rat) (h : 1 + k * dt ≠ 0) :
    dragStep k dt u v = (1 - dragWeight k dt) * v + dragWeight k dt * u := by
  unfold dragStep dragAccel dragWeight
  rw [Rat.div_def, Rat.div_def]
  have hmul := Rat.mul_inv_cancel (1 + k * dt) h
  grind

theorem drag_weight_bounds {k dt : Rat} (hk : 0 ≤ k) (hdt : 0 ≤ dt) :
    0 ≤ dragWeight k dt ∧ dragWeight k dt ≤ 1 := by
  have hden : 0 < 1 + dt * k := by
    have h : 0 ≤ dt * k := Rat.mul_nonneg hdt hk
    grind
  unfold dragWeight
  constructor
  · exact rat_div_nonneg (Rat.mul_nonneg hdt hk) hden
  · exact div_le_of_le_mul hden (by grind)

theorem drag_step_bounds {k dt u v lo hi : Rat} (hk : 0 ≤ k) (hdt : 0 ≤ dt)
    (hv : lo ≤ v ∧ v ≤ hi) (hu : lo ≤ u ∧ u ≤ hi) :
    lo ≤ dragStep k dt u v ∧ dragStep k dt u v ≤ hi := by
  have hden := denom_pos hk hdt
  have hne : 1 + k * dt ≠ 0 := by grind
  rw [drag_step_blend k dt u v hne]
  have hs := drag_weight_bounds hk hdt
  have ha : 0 ≤ 1 - dragWeight k dt := by grind
  have hb : 0 ≤ dragWeight k dt := hs.1
  constructor
  · have h1 : 0 ≤ (1 - dragWeight k dt) * (v - lo) := Rat.mul_nonneg ha (by grind)
    have h2 : 0 ≤ dragWeight k dt * (u - lo) := Rat.mul_nonneg hb (by grind)
    have he : (1 - dragWeight k dt) * v + dragWeight k dt * u - lo =
        (1 - dragWeight k dt) * (v - lo) + dragWeight k dt * (u - lo) := by grind
    grind
  · have h1 : 0 ≤ (1 - dragWeight k dt) * (hi - v) := Rat.mul_nonneg ha (by grind)
    have h2 : 0 ≤ dragWeight k dt * (hi - u) := Rat.mul_nonneg hb (by grind)
    have he : hi - ((1 - dragWeight k dt) * v + dragWeight k dt * u) =
        (1 - dragWeight k dt) * (hi - v) + dragWeight k dt * (hi - u) := by grind
    grind

theorem drag_gap_factor (k dt u v : Rat) (h : 1 + k * dt ≠ 0) :
    dragStep k dt u v - u = (1 / (1 + k * dt)) * (v - u) := by
  unfold dragStep dragAccel
  rw [Rat.div_def, Rat.div_def]
  have hmul := Rat.mul_inv_cancel (1 + k * dt) h
  grind

theorem drag_gap_factor_bounds {k dt : Rat} (hk : 0 ≤ k) (hdt : 0 ≤ dt) :
    0 ≤ 1 / (1 + k * dt) ∧ 1 / (1 + k * dt) ≤ 1 := by
  have hden := denom_pos hk hdt
  have hprod : 0 ≤ k * dt := Rat.mul_nonneg hk hdt
  constructor
  · exact rat_div_nonneg (show 0 ≤ (1 : Rat) by grind) hden
  · exact div_le_of_le_mul hden (by grind)

/-- One step shrinks the speed gap `v - u` by the factor `1/(1 + k*dt)`,
    which lies in `[0, 1]` (`drag_gap_factor_bounds`): the gap never grows
    and a body never overshoots the wind speed. -/
theorem drag_closes_gap {k dt u v : Rat} (hk : 0 ≤ k) (hdt : 0 ≤ dt) :
    dragStep k dt u v - u = (1 / (1 + k * dt)) * (v - u) ∧
      0 ≤ 1 / (1 + k * dt) ∧ 1 / (1 + k * dt) ≤ 1 := by
  have hden := denom_pos hk hdt
  have hne : 1 + k * dt ≠ 0 := by grind
  exact ⟨drag_gap_factor k dt u v hne, drag_gap_factor_bounds hk hdt⟩

theorem drag_zero_coeff (dt u v : Rat) : dragStep 0 dt u v = v := by
  unfold dragStep dragAccel
  grind

theorem drag_no_change_at_wind (k dt u : Rat) :
    dragStep k dt u u = u := by
  unfold dragStep dragAccel
  grind

#print axioms drag_step_blend
#print axioms drag_weight_bounds
#print axioms drag_step_bounds
#print axioms drag_gap_factor
#print axioms drag_gap_factor_bounds
#print axioms drag_closes_gap
#print axioms drag_zero_coeff
#print axioms drag_no_change_at_wind

end TritEngine.FieldKernel