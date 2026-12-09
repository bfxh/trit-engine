namespace TritEngine

/-- Integer-millimetre vector, the authority-space model. -/
structure Vec3 where
  x : Int
  y : Int
  z : Int
deriving Repr, DecidableEq

def Vec3.zero : Vec3 := ⟨0, 0, 0⟩

def Vec3.add (a b : Vec3) : Vec3 :=
  ⟨a.x + b.x, a.y + b.y, a.z + b.z⟩

def Vec3.neg (a : Vec3) : Vec3 :=
  ⟨-a.x, -a.y, -a.z⟩

def Vec3.sub (a b : Vec3) : Vec3 :=
  Vec3.add a (Vec3.neg b)

instance : Add Vec3 := ⟨Vec3.add⟩
instance : Neg Vec3 := ⟨Vec3.neg⟩
instance : Sub Vec3 := ⟨Vec3.sub⟩

theorem Vec3.add_assoc (a b c : Vec3) :
    Vec3.add (Vec3.add a b) c = Vec3.add a (Vec3.add b c) := by
  rcases a with ⟨ax, ay, az⟩
  rcases b with ⟨bx, b1, b2⟩
  rcases c with ⟨cx, c1, c2⟩
  simp [Vec3.add, Int.add_assoc]

theorem Vec3.add_zero (a : Vec3) :
    Vec3.add a Vec3.zero = a := by
  rcases a with ⟨ax, ay, az⟩
  simp [Vec3.add, Vec3.zero]

end TritEngine
