import Std

namespace TritEngine.Ns3d

abbrev Cell (n : Nat) := Fin (n + 1) × Fin (n + 1) × Fin (n + 1)
abbrev Scalar (n : Nat) := Cell n → Rat
abbrev Velocity (n : Nat) := Cell n → Rat × Rat × Rat

def next {n : Nat} (i : Fin (n + 1)) : Fin (n + 1) :=
  if h : i.val + 1 < n + 1 then ⟨i.val + 1, h⟩ else ⟨0, by omega⟩

def prev {n : Nat} (i : Fin (n + 1)) : Fin (n + 1) :=
  if h : i.val = 0 then ⟨n, by omega⟩ else ⟨i.val - 1, by omega⟩

theorem next_prev {n : Nat} (i : Fin (n + 1)) : next (prev i) = i := by
  rcases i with ⟨v, hv⟩
  apply Fin.ext
  by_cases h0 : v = 0
  · subst v
    simp [prev, next]
  · have hprev : v - 1 + 1 = v := by omega
    simp [prev, next, h0, hprev, hv]

def right {n} (c : Cell n) : Cell n := (next c.1, c.2.1, c.2.2)
def left {n} (c : Cell n) : Cell n := (prev c.1, c.2.1, c.2.2)
def up {n} (c : Cell n) : Cell n := (c.1, next c.2.1, c.2.2)
def down {n} (c : Cell n) : Cell n := (c.1, prev c.2.1, c.2.2)
def front {n} (c : Cell n) : Cell n := (c.1, c.2.1, next c.2.2)
def back {n} (c : Cell n) : Cell n := (c.1, c.2.1, prev c.2.2)

def gradient {n} (p : Scalar n) (invDx : Rat) : Velocity n := fun c =>
  ((p (right c) - p c) * invDx,
   (p (up c) - p c) * invDx,
   (p (front c) - p c) * invDx)

def divergence {n} (u : Velocity n) (invDx : Rat) : Scalar n := fun c =>
  ((u c).1 - (u (left c)).1 + (u c).2.1 - (u (down c)).2.1
    + (u c).2.2 - (u (back c)).2.2) * invDx

def laplacian {n} (p : Scalar n) (invDx : Rat) : Scalar n := fun c =>
  (p (right c) + p (left c) + p (up c) + p (down c)
    + p (front c) + p (back c) - 6 * p c) * invDx * invDx

theorem divergence_gradient {n} (p : Scalar n) (invDx : Rat) (c : Cell n) :
    divergence (gradient p invDx) invDx c = laplacian p invDx c := by
  rcases c with ⟨x, y, z⟩
  simp [divergence, gradient, laplacian, right, left, up, down, front, back, next_prev]
  grind

def project {n} (u : Velocity n) (p : Scalar n) (invDx dt : Rat) : Velocity n :=
  fun c => let g := gradient p invDx c
           ((u c).1 - dt * g.1, (u c).2.1 - dt * g.2.1, (u c).2.2 - dt * g.2.2)

def residual {n} (u : Velocity n) (p : Scalar n) (invDx dt : Rat) : Scalar n :=
  fun c => divergence u invDx c / dt - laplacian p invDx c

theorem projection_divergence {n} (u : Velocity n) (p : Scalar n)
    (invDx dt : Rat) (c : Cell n) :
    divergence (project u p invDx dt) invDx c =
      divergence u invDx c - dt * laplacian p invDx c := by
  rcases c with ⟨x, y, z⟩
  simp [divergence, project, gradient, laplacian, right, left, up, down, front, back, next_prev]
  grind

theorem projection_residual {n} (u : Velocity n) (p : Scalar n)
    (invDx dt : Rat) (hdt : dt ≠ 0) (c : Cell n) :
    divergence (project u p invDx dt) invDx c = dt * residual u p invDx dt c := by
  rw [projection_divergence]
  simp only [residual]
  grind

def curl {n} (u : Velocity n) (invDx : Rat) : Velocity n := fun c =>
  (((u (up c)).2.2 - (u c).2.2 - (u (front c)).2.1 + (u c).2.1) * invDx,
   ((u (front c)).1 - (u c).1 - (u (right c)).2.2 + (u c).2.2) * invDx,
   ((u (right c)).2.1 - (u c).2.1 - (u (up c)).1 + (u c).1) * invDx)

theorem curl_gradient {n} (p : Scalar n) (invDx : Rat) (c : Cell n) :
    curl (gradient p invDx) invDx c = (0, 0, 0) := by
  rcases c with ⟨x, y, z⟩
  apply Prod.ext
  · simp [curl, gradient, right, up, front]
    grind
  · apply Prod.ext <;> simp [curl, gradient, right, up, front] <;> grind

def blend (a b t : Rat) : Rat := (1 - t) * a + t * b

theorem blend_bounds (a b t lo hi : Rat) (ha : lo ≤ a ∧ a ≤ hi)
    (hb : lo ≤ b ∧ b ≤ hi) (ht : 0 ≤ t ∧ t ≤ 1) :
    lo ≤ blend a b t ∧ blend a b t ≤ hi := by
  have ht0 : 0 ≤ 1 - t := by grind
  have h0 := Rat.mul_nonneg ht0 (show 0 ≤ a - lo by grind)
  have h1 := Rat.mul_nonneg ht.1 (show 0 ≤ b - lo by grind)
  have h2 := Rat.mul_nonneg ht0 (show 0 ≤ hi - a by grind)
  have h3 := Rat.mul_nonneg ht.1 (show 0 ≤ hi - b by grind)
  unfold blend
  grind

def mean6 (a b c d e f : Rat) : Rat := (a+b+c+d+e+f) / 6

theorem mean6_bounds (a b c d e f lo hi : Rat)
    (ha : lo≤a ∧ a≤hi) (hb : lo≤b ∧ b≤hi) (hc : lo≤c ∧ c≤hi)
    (hd : lo≤d ∧ d≤hi) (he : lo≤e ∧ e≤hi) (hf : lo≤f ∧ f≤hi) :
    lo≤mean6 a b c d e f ∧ mean6 a b c d e f≤hi := by
  unfold mean6
  grind

def diffuseValue (center a b c d e f k : Rat) : Rat :=
  center + k * (a+b+c+d+e+f - 6*center)

theorem diffusion_bounds (center a b c d e f k lo hi : Rat)
    (h0 : lo≤center ∧ center≤hi) (ha : lo≤a ∧ a≤hi) (hb : lo≤b ∧ b≤hi)
    (hc : lo≤c ∧ c≤hi) (hd : lo≤d ∧ d≤hi) (he : lo≤e ∧ e≤hi)
    (hf : lo≤f ∧ f≤hi) (hk : 0≤k ∧ k≤1/6) :
    lo≤diffuseValue center a b c d e f k ∧ diffuseValue center a b c d e f k≤hi := by
  have hw : 0≤6*k ∧ 6*k≤1 := by grind
  have hm := mean6_bounds a b c d e f lo hi ha hb hc hd he hf
  have eq : diffuseValue center a b c d e f k = blend center (mean6 a b c d e f) (6*k) := by
    unfold diffuseValue blend mean6
    grind
  rw [eq]
  exact blend_bounds center (mean6 a b c d e f) (6*k) lo hi h0 hm hw

def jacobi {n} (p rhs : Scalar n) (dx : Rat) : Scalar n := fun c =>
  (p (right c) + p (left c) + p (up c) + p (down c)
    + p (front c) + p (back c) - rhs c * dx * dx) / 6

theorem jacobi_fixed_point {n} (p rhs : Scalar n) (dx : Rat) (c : Cell n)
    (h : p c = jacobi p rhs dx c) :
    p (right c) + p (left c) + p (up c) + p (down c)
      + p (front c) + p (back c) - 6 * p c = rhs c * dx * dx := by
  unfold jacobi at h
  grind

def maskedGradient {n} (p : Scalar n) (mask : Velocity n) (invDx : Rat) : Velocity n :=
  fun c => let g := gradient p invDx c
           (g.1 * (mask c).1, g.2.1 * (mask c).2.1, g.2.2 * (mask c).2.2)

def maskedLaplacian {n} (p : Scalar n) (mask : Velocity n) (invDx : Rat) : Scalar n := fun c =>
  ((mask c).1 * (p (right c) - p c) + (mask (left c)).1 * (p (left c) - p c)
    + (mask c).2.1 * (p (up c) - p c) + (mask (down c)).2.1 * (p (down c) - p c)
    + (mask c).2.2 * (p (front c) - p c) + (mask (back c)).2.2 * (p (back c) - p c)) * invDx * invDx

theorem masked_divergence_gradient {n} (p : Scalar n) (mask : Velocity n)
    (invDx : Rat) (c : Cell n) :
    divergence (maskedGradient p mask invDx) invDx c = maskedLaplacian p mask invDx c := by
  rcases c with ⟨x,y,z⟩
  simp [divergence, maskedGradient, gradient, maskedLaplacian, right, left, up, down, front, back, next_prev]
  grind

theorem weighted_jacobi_fixed (p nextValue weight : Rat) (hw : weight ≠ 0)
    (h : p = blend p nextValue weight) : p = nextValue := by
  unfold blend at h
  grind

inductive CellTag | solid | fluid | boundary deriving DecidableEq

def tagCode : CellTag → Nat | .solid => 3 | .fluid => 0 | .boundary => 1

def slotWord (t : CellTag) (s : Fin 16) : BitVec 32 :=
  BitVec.ofNat 32 (tagCode t) <<< (2 * s.val)

theorem slot_round_trip (t : CellTag) : ∀ s : Fin 16,
    ((slotWord t s >>> (2 * s.val)).toNat &&& 3) = tagCode t := by
  cases t <;> decide

theorem wrap64_next : ∀ i : Fin 64, ((i.val + 1) &&& 63) = (next i).val := by decide

theorem wrap64_prev : ∀ i : Fin 64, ((i.val + 64 - 1) &&& 63) = (prev i).val := by decide

theorem linear_index64_bounds (x y z : Fin 64) :
    x.val + 64 * (y.val + 64 * z.val) < 262144 := by omega

#print axioms mean6_bounds
#print axioms diffusion_bounds
#print axioms wrap64_next
#print axioms wrap64_prev
#print axioms linear_index64_bounds
#print axioms next_prev
#print axioms divergence_gradient
#print axioms projection_residual
#print axioms curl_gradient
#print axioms blend_bounds
#print axioms jacobi_fixed_point
#print axioms slot_round_trip
#print axioms masked_divergence_gradient
#print axioms weighted_jacobi_fixed

end TritEngine.Ns3d
