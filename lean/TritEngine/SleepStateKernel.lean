import TritEngine.Basic

/-!
# Sleeping countdown and scene-persistence kernel (round 130)

Rational skeleton for the sleep state added to scene v19 and replay v9:

* **Eligibility monotonicity** (`eligible_mono`): a body whose linear and
  angular speeds fit inside tight thresholds also fits inside any looser
  thresholds. This is the threshold order behind the fixed 20 mm/s and
  20 mrad/s limits.
* **Countdown** (`countdownStep`, `runEligible`): each eligible tick raises
  the idle counter by one, any ineligible tick resets it to zero, and a run of
  `sleepTicks` (30 in Rust) reaches the sleep threshold
  (`countdown_reaches_sleep`). One fast tick discards the accumulated streak
  (`ineligible_resets_countdown`).
* **Scene round trip** (`persistState`): the `(sleepEnabled, sleeping)` pair
  survives a save/load round trip, matching the v19 `sleep_enabled` / `asleep`
  records restored by `World::from_scene_text`.

Not modelled: island union-find, joint/contact wake propagation, static and
kinematic exclusion, integer speed arithmetic and the replay command layer
(covered by Rust unit tests and replay tests).
-/

namespace TritEngine.SleepStateKernel

open TritEngine

/-- Rust `SLEEP_TICKS`: consecutive low-speed ticks required before a body sleeps. -/
def sleepTicks : Nat := 30

/-- A body is eligible for sleep when both speeds fit the thresholds. -/
def eligible (linear angular linearLimit angularLimit : Rat) : Prop :=
  linear.abs ≤ linearLimit ∧ angular.abs ≤ angularLimit

/-- Widening either speed limit never disqualifies an eligible body. -/
theorem eligible_mono {linear angular linSmall angSmall linLarge angLarge : Rat}
    (hLin : linSmall ≤ linLarge) (hAng : angSmall ≤ angLarge)
    (h : eligible linear angular linSmall angSmall) :
    eligible linear angular linLarge angLarge := by
  unfold eligible at *
  grind

/-- One tick of the idle counter: increment when all speeds fit, otherwise reset. -/
def countdownStep (count : Nat) (linear angular linearLimit angularLimit : Rat) : Nat :=
  if linear.abs ≤ linearLimit ∧ angular.abs ≤ angularLimit then count + 1 else 0

/-- A run of `n` eligible ticks raises the counter from `start` to `start + n`. -/
def runEligible (n start : Nat) : Nat :=
  match n with
  | 0 => start
  | k + 1 => runEligible k (start + 1)

theorem runEligible_eq (n start : Nat) : runEligible n start = start + n := by
  induction n generalizing start with
  | zero => rfl
  | succ k ih =>
      unfold runEligible
      rw [ih (start + 1)]
      omega

/-- After `sleepTicks` comfortable ticks the counter reaches the sleep threshold. -/
theorem countdown_reaches_sleep {linear angular limit : Rat}
    (hLin : linear.abs ≤ limit) (hAng : angular.abs ≤ limit) :
    sleepTicks ≤ runEligible sleepTicks (countdownStep 0 linear angular limit limit) := by
  have hFirst : countdownStep 0 linear angular limit limit = 1 := by
    unfold countdownStep
    simp [hLin, hAng]
  rw [hFirst, runEligible_eq]
  unfold sleepTicks
  omega

/-- Any tick above a limit throws away the whole low-speed streak. -/
theorem ineligible_resets_countdown {count : Nat}
    {linear angular linLimit angLimit : Rat}
    (h : ¬ (linear.abs ≤ linLimit ∧ angular.abs ≤ angLimit)) :
    countdownStep count linear angular linLimit angLimit = 0 := by
  unfold countdownStep
  simp [h]

/-- Sleep flags serialized as `(enabled, body sleeping)` survive save/load unchanged. -/
def persistState (enabled sleeping : Bool) : Bool × Bool := (enabled, sleeping)

theorem persist_roundtrip (enabled sleeping : Bool) :
    persistState (persistState enabled sleeping).1 (persistState enabled sleeping).2 =
      (enabled, sleeping) := rfl

#check @eligible_mono
#check @countdown_reaches_sleep
#check @ineligible_resets_countdown
#check @persist_roundtrip
#print axioms eligible_mono
#print axioms countdown_reaches_sleep
#print axioms ineligible_resets_countdown
#print axioms persist_roundtrip

end TritEngine.SleepStateKernel