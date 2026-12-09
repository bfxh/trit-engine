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

end TritEngine
