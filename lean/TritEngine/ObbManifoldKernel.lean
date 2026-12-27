import TritEngine.SweptObbKernel

/-!
# OBB contact manifold clipping kernel (round 128)

Rational skeleton for the reference-face clipping added in
`crates/trit-world/src/obb.rs::box_box_obb_manifold`:

* **Segment/plane intersection parameter** (`clipT`): for signed plane
  distances `da = n·a − c` and `db = n·b − c`, the parameter
  `t = da / (da − db)` is the unique point on `a + t·(b − a)` whose signed
  projection is zero (`clip_segment_on_plane`, `clip_segment_unique`). This
  is the continuous form of Rust's integer interpolation
  `a + (b − a) · da / (da − db)`.
* **Crossing stays inside the edge** (`clip_t_bounds`): when `a` is outside
  (`da > 0`) and `b` is inside (`db ≤ 0`), `0 ≤ t ≤ 1`; the clipped point is
  a convex combination of the incident-face endpoints, so clipping cannot
  invent a point beyond the edge. Repeated side-plane clipping therefore
  keeps the face polygon inside the incident rectangle.
* **Plane membership** (`clip_segment_on_plane`): the clipped point projects
  exactly onto the reference side plane before Rust rounds coordinates to
  whole millimetres.

Not modelled: integer rounding of the clipped point, half-space comparison
scaling by `10^12`, ordering/deduplication and the four-point cap (covered by
Rust unit tests and `trit-bridge` parity).
-/

namespace TritEngine.ObbManifoldKernel

open TritEngine
open TritEngine.ObbQueryKernel
open TritEngine.SweptObbKernel

/-- Parameter where the segment from signed distance `da` to `db` crosses 0. -/
def clipT (da db : Rat) : Rat :=
  da / (da - db)

/-- Clipped point on `a + t·(b − a)` for plane `n·x = c`. -/
def clipSegment (a b n : V3Q) (c : Rat) : V3Q :=
  let da := dotQ n a - c
  let db := dotQ n b - c
  qadd a (qsmul (clipT da db) (qsub b a))

theorem dotQ_qsmul (n : V3Q) (t : Rat) (v : V3Q) :
    dotQ n (qsmul t v) = t * dotQ n v := by
  unfold dotQ qsmul
  grind

/-- A segment crossing from the outside (`da > 0`) to the inside (`db ≤ 0`)
intersects the plane at a parameter inside `[0, 1]`. -/
theorem clip_t_bounds {da db : Rat} (hout : 0 < da) (hin : db ≤ 0) :
    0 ≤ clipT da db ∧ clipT da db ≤ 1 := by
  unfold clipT
  have hpos : 0 < da - db := by grind
  constructor
  · apply (rat_le_div_iff_mul_le (a := 0) (b := da - db) (c := da) hpos).2
    rw [Rat.zero_mul]
    exact Rat.le_of_lt hout
  · have h : da ≤ (1 : Rat) * (da - db) := by grind
    exact (rat_div_le_iff_le_mul (a := da) (b := da - db) (c := 1) hpos).2 h

/-- The clipped point lies exactly on the plane `n·x = c` whenever the two
endpoints have distinct signed distances (the denominator is non-zero). -/
theorem clip_segment_on_plane (a b n : V3Q) (c : Rat)
    (hden : dotQ n a - c - (dotQ n b - c) ≠ 0) :
    dotQ n (clipSegment a b n c) = c := by
  unfold clipSegment clipT
  rw [dotQ_qadd, dotQ_qsmul, dotQ_qsub]
  let da := dotQ n a - c
  let db := dotQ n b - c
  have hd : da - db ≠ 0 := hden
  have hda : da = db + (da - db) := by grind
  have hdb : db - da = -(da - db) := by grind
  calc
    dotQ n a + da / (da - db) * (dotQ n b - dotQ n a)
        = da + c + da / (da - db) * (db - da) := by
          have h1 : dotQ n a = da + c := by grind
          have h2 : dotQ n b = db + c := by grind
          rw [h1, h2]
          grind
    _ = da + c + da / (da - db) * (-(da - db)) := by rw [hdb]
    _ = da + c + -(da / (da - db) * (da - db)) := by grind
    _ = da + c + -da := by
          have hmul : (da / (da - db)) * (da - db) = da := by
            rw [Rat.div_def, Rat.mul_assoc, Rat.mul_comm (da - db)⁻¹ (da - db),
              Rat.mul_inv_cancel (da - db) hd, Rat.mul_one]
          rw [hmul]
    _ = c := by grind

/-- Unique interpolation parameter: any convex-combination parameter `t`
putting `qadd a (qsmul t (qsub b a))` on the plane equals `clipT da db`. -/
theorem clip_segment_unique (a b n : V3Q) (c t : Rat)
    (hden : dotQ n a - dotQ n b ≠ 0)
    (hon : dotQ n (qadd a (qsmul t (qsub b a))) = c) :
    t = clipT (dotQ n a - c) (dotQ n b - c) := by
  unfold clipT
  rw [dotQ_qadd, dotQ_qsmul, dotQ_qsub] at hon
  have hd : dotQ n a - c - (dotQ n b - c) = dotQ n a - dotQ n b := by grind
  rw [hd]
  have hmul : t * (dotQ n b - dotQ n a) = c - dotQ n a := by grind
  have hstep : t * (dotQ n a - dotQ n b) = dotQ n a - c := by grind
  rw [Rat.div_def]
  rw [← hstep]
  rw [Rat.mul_assoc]
  have hinv : (dotQ n a - dotQ n b) * (dotQ n a - dotQ n b)⁻¹ = 1 :=
    Rat.mul_inv_cancel _ hden
  rw [hinv, Rat.mul_one]

#check @clip_t_bounds
#print axioms clip_t_bounds
#print axioms clip_segment_on_plane
#print axioms clip_segment_unique
#print axioms dotQ_qsmul

end TritEngine.ObbManifoldKernel