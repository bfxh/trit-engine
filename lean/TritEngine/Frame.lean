import TritEngine.Basic

namespace TritEngine

/-- Translation-only frame transform model. Rotation is intentionally omitted
from the Lean model; M0 proves the integer-translation algebra, while the Rust
implementation tests quaternion composition and rounding. -/
structure Xform where
  t : Vec3
deriving Repr, DecidableEq

def Xform.zero : Xform := ⟨Vec3.zero⟩

def Xform.compose (a b : Xform) : Xform :=
  ⟨Vec3.add a.t b.t⟩

def Xform.inverse (a : Xform) : Xform :=
  ⟨Vec3.neg a.t⟩

theorem Xform.compose_assoc (a b c : Xform) :
    Xform.compose (Xform.compose a b) c = Xform.compose a (Xform.compose b c) := by
  cases a
  cases b
  cases c
  simp [Xform.compose, Vec3.add, Int.add_assoc]

theorem Xform.compose_inverse (a : Xform) :
    Xform.compose (Xform.compose a (Xform.inverse a)) Xform.zero = Xform.zero := by
  cases a
  simp [Xform.compose, Xform.inverse, Xform.zero, Vec3.add, Vec3.neg, Int.add_right_neg]

/-- `frame⁻¹ + (frame + b) = b` coordinate-wise. -/
theorem Vec3.neg_add_cancel (a b : Vec3) :
    Vec3.add (Vec3.neg a) (Vec3.add a b) = b := by
  rcases a with ⟨a₁, a₂, a₃⟩
  rcases b with ⟨b₁, b₂, b₃⟩
  simp only [Vec3.add, Vec3.neg, Vec3.mk.injEq]
  omega

/-- `rebase_origin` in the translation-only model: moving the frame origin by
`delta` and compensating the direct child by `-delta` leaves the child's
world translation unchanged. -/
theorem Xform.rebase_preserves_child (frame child delta : Xform) :
    Xform.compose ⟨Vec3.add frame.t delta.t⟩ ⟨Vec3.add child.t (Vec3.neg delta.t)⟩ =
      Xform.compose frame child := by
  rcases frame with ⟨f⟩
  rcases child with ⟨c⟩
  rcases delta with ⟨d⟩
  simp only [Xform.compose, Xform.mk.injEq, Vec3.add, Vec3.neg, Vec3.mk.injEq]
  omega

/-- Rebasing the origin keeps the whole subtree under the adjusted child in
place: any descendant suffix composed after the new child has the same world
transform as before. -/
theorem Xform.rebase_preserves_subtree (frame child delta rest : Xform) :
    Xform.compose ⟨Vec3.add frame.t delta.t⟩
        (Xform.compose ⟨Vec3.add child.t (Vec3.neg delta.t)⟩ rest) =
      Xform.compose frame (Xform.compose child rest) := by
  rw [← Xform.compose_assoc, ← Xform.compose_assoc, Xform.rebase_preserves_child]

/-- `reparent(keep_world = true)`: the new local transform is
`parent⁻¹ ∘ world`; composing it back under the new parent reproduces the old
world transform exactly. -/
theorem Xform.reparent_keep_world (parent world : Xform) :
    Xform.compose parent (Xform.compose (Xform.inverse parent) world) = world := by
  rcases parent with ⟨⟨p₁, p₂, p₃⟩⟩
  rcases world with ⟨⟨w₁, w₂, w₃⟩⟩
  simp only [Xform.compose, Xform.inverse, Xform.mk.injEq, Vec3.add, Vec3.neg, Vec3.mk.injEq]
  omega

#print axioms Xform.compose_assoc
#print axioms Xform.compose_inverse
#print axioms Vec3.neg_add_cancel
#print axioms Xform.rebase_preserves_child
#print axioms Xform.rebase_preserves_subtree
#print axioms Xform.reparent_keep_world

end TritEngine
