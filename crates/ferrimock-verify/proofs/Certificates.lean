/-!
Soundness of the certificate checks in `src/sfa.rs` and `src/evidence.rs`.

`EmptinessCertificate::validates` and `Proof::by_inductive_invariant` accept a
set of states that contains the start, is closed under transitions and avoids a
bad state. These theorems say that acceptance is enough, whatever produced the
set. They are about the checks, not about the Rust that performs them: the
property tests in `tests/certificate_checks.rs` compare the two.
-/

namespace Ferrimock

/-- A total deterministic automaton over an arbitrary alphabet. -/
structure Dfa (State Symbol : Type) where
  start : State
  step : State → Symbol → State
  accept : State → Bool

variable {State Symbol : Type}

def Dfa.run (d : Dfa State Symbol) : State → List Symbol → State
  | s, [] => s
  | s, a :: w => d.run (d.step s a) w

def Dfa.accepts (d : Dfa State Symbol) (w : List Symbol) : Bool :=
  d.accept (d.run d.start w)

/-- What `EmptinessCertificate::validates` checks. -/
structure ClosedWithoutAcceptance (d : Dfa State Symbol) (inSet : State → Prop) : Prop where
  start : inSet d.start
  closed : ∀ s a, inSet s → inSet (d.step s a)
  rejecting : ∀ s, inSet s → d.accept s = false

theorem run_stays_inside (d : Dfa State Symbol) (inSet : State → Prop)
    (h : ClosedWithoutAcceptance d inSet) :
    ∀ (w : List Symbol) (s : State), inSet s → inSet (d.run s w)
  | [], _, hs => hs
  | a :: w, s, hs => run_stays_inside d inSet h w (d.step s a) (h.closed s a hs)

/-- A validated certificate means the language is empty. -/
theorem certificate_sound (d : Dfa State Symbol) (inSet : State → Prop)
    (h : ClosedWithoutAcceptance d inSet) (w : List Symbol) :
    d.accepts w = false :=
  h.rejecting _ (run_stays_inside d inSet h w d.start h.start)

/-- Every language with no word has a certificate, so validation loses nothing. -/
theorem certificate_complete (d : Dfa State Symbol) (h : ∀ w, d.accepts w = false) :
    ∃ inSet, ClosedWithoutAcceptance d inSet := by
  have append : ∀ (w : List Symbol) (s : State) (a : Symbol),
      d.run s (w ++ [a]) = d.step (d.run s w) a := by
    intro w
    induction w with
    | nil => intro s a; rfl
    | cons b w ih => intro s a; exact ih (d.step s b) a
  refine ⟨fun s => ∃ w, d.run d.start w = s, ⟨[], rfl⟩, ?_, ?_⟩
  · intro s a hs
    obtain ⟨w, hw⟩ := hs
    exact ⟨w ++ [a], by rw [append, hw]⟩
  · intro s hs
    obtain ⟨w, hw⟩ := hs
    have := h w
    simpa [Dfa.accepts, hw] using this

/-- States a transition system can reach. -/
inductive Reachable (initial : State) (next : State → State → Prop) : State → Prop
  | start : Reachable initial next initial
  | step {s t} : Reachable initial next s → next s t → Reachable initial next t

/-- What `Proof::by_inductive_invariant` checks. -/
theorem invariant_sound (initial : State) (next : State → State → Prop)
    (bad : State → Prop) (inv : State → Prop)
    (contains : inv initial) (closed : ∀ s t, inv s → next s t → inv t)
    (avoids : ∀ s, inv s → ¬ bad s) :
    ∀ s, Reachable initial next s → ¬ bad s := by
  intro s hs
  apply avoids
  induction hs with
  | start => exact contains
  | step _ hnext ih => exact closed _ _ ih hnext

/-- Extra model transitions cannot break a safety proof: whatever holds of a
system that allows more also holds of the one that allows less. -/
theorem over_approximation_sound (initial : State)
    (real model : State → State → Prop) (bad : State → Prop)
    (covers : ∀ s t, real s t → model s t)
    (safe : ∀ s, Reachable initial model s → ¬ bad s) :
    ∀ s, Reachable initial real s → ¬ bad s := by
  intro s hs
  apply safe
  induction hs with
  | start => exact .start
  | step _ hnext ih => exact .step ih (covers _ _ hnext)

/-- Covering a target piece by piece, as shadowing does: if every fragment left
after subtracting the blockers is empty, every request of the target is
taken by some blocker. -/
theorem cover_sound {Request : Type} (target : Request → Prop)
    (blockers fragments : List (Request → Prop))
    (split : ∀ r, target r → (∃ b ∈ blockers, b r) ∨ (∃ f ∈ fragments, f r))
    (empty : ∀ f ∈ fragments, ∀ r, ¬ f r) :
    ∀ r, target r → ∃ b ∈ blockers, b r := by
  intro r hr
  cases split r hr with
  | inl h => exact h
  | inr h =>
    obtain ⟨f, hf, hfr⟩ := h
    exact absurd hfr (empty f hf r)

end Ferrimock

#print axioms Ferrimock.certificate_sound
#print axioms Ferrimock.certificate_complete
#print axioms Ferrimock.invariant_sound
#print axioms Ferrimock.over_approximation_sound
#print axioms Ferrimock.cover_sound
