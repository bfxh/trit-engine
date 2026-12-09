namespace TritEngine

/-- Abstract nested-zone tree. The Rust `ZoneGraph` enforces parent existence
and stable IDs; this model captures the tree shape and depth invariant. -/
inductive Zone where
  | root (id : Nat)
  | child (id : Nat) (parent : Zone)
deriving Repr, DecidableEq

def Zone.depth : Zone → Nat
  | .root _ => 0
  | .child _ parent => parent.depth + 1

theorem Zone.child_depth_gt (id : Nat) (parent : Zone) :
    (Zone.child id parent).depth > parent.depth := by
  simp [Zone.depth]

end TritEngine
