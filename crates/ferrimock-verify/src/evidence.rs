//! Proof obligations and the evidence that discharges them.
//!
//! [`Proof`] has no public constructor: a check that wants to report `proved`
//! has to hand over evidence, and each constructor re-checks that evidence
//! before a value exists. Search code may be wrong; a wrong search then yields
//! no proof rather than a false one.

use serde::{Deserialize, Serialize};

use crate::sfa::{EmptinessCertificate, Sfa};
use crate::verdict::{CheckCategory, ConcreteRequest};

/// What was checked before a [`Proof`] was issued.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum Evidence {
    /// One concrete request was executed by the runtime and behaved as claimed.
    /// Sufficient for existential claims ("reachable") only.
    Replayed { request: ConcreteRequest },
    /// A set of automaton states that contains the start state, is closed under
    /// every transition and has no accepting member was re-validated.
    ClosedStateSet { automata: usize, states: usize },
    /// Every element of a finite set was evaluated individually.
    Exhaustive { cases: usize },
    /// A set of model states that contains the initial state, is closed under
    /// the transition relation and has no bad member was re-validated.
    InductiveInvariant { states: usize, transitions: usize },
    /// A chain of structural rules, each sound on its own.
    Derivation { rules: Vec<String> },
}

/// A discharged proof obligation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Proof {
    category: CheckCategory,
    subject: String,
    claim: String,
    evidence: Evidence,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    assumptions: Vec<String>,
}

impl Proof {
    /// Prove an existential claim by running `request` through `replay`.
    #[must_use]
    pub fn by_replay(
        category: CheckCategory,
        subject: impl Into<String>,
        claim: impl Into<String>,
        request: &ConcreteRequest,
        replay: impl FnOnce(&ConcreteRequest) -> bool,
    ) -> Option<Self> {
        replay(request).then(|| {
            Self::new(
                category,
                subject,
                claim,
                Evidence::Replayed {
                    request: request.clone(),
                },
            )
        })
    }

    /// Prove that every listed language is empty by re-validating a closed
    /// state set for each of them.
    #[must_use]
    pub fn by_empty_languages(
        category: CheckCategory,
        subject: impl Into<String>,
        claim: impl Into<String>,
        languages: &[(&Sfa, &EmptinessCertificate)],
    ) -> Option<Self> {
        let valid = languages.iter().all(|(sfa, cert)| cert.validates(sfa));
        valid.then(|| {
            Self::new(
                category,
                subject,
                claim,
                Evidence::ClosedStateSet {
                    automata: languages.len(),
                    states: languages.iter().map(|(_, c)| c.state_count()).sum(),
                },
            )
        })
    }

    /// Prove a claim over a finite, fully enumerated set. An empty set proves
    /// nothing: a vacuous obligation is not evidence.
    #[must_use]
    pub fn by_exhaustion<T>(
        category: CheckCategory,
        subject: impl Into<String>,
        claim: impl Into<String>,
        cases: impl IntoIterator<Item = T>,
        mut holds: impl FnMut(&T) -> bool,
    ) -> Option<Self> {
        let mut count = 0usize;
        for case in cases {
            if !holds(&case) {
                return None;
            }
            count += 1;
        }
        (count > 0).then(|| {
            Self::new(
                category,
                subject,
                claim,
                Evidence::Exhaustive { cases: count },
            )
        })
    }

    /// Prove a safety claim over a transition system from a candidate invariant.
    ///
    /// `successors` returns `None` when the successors of a state cannot all be
    /// determined, which refuses the proof.
    #[must_use]
    pub fn by_inductive_invariant<S: Eq + std::hash::Hash>(
        category: CheckCategory,
        subject: impl Into<String>,
        claim: impl Into<String>,
        initial: &S,
        invariant: &rustc_hash::FxHashSet<S>,
        mut successors: impl FnMut(&S) -> Option<Vec<S>>,
        mut is_bad: impl FnMut(&S) -> bool,
    ) -> Option<Self> {
        if !invariant.contains(initial) {
            return None;
        }
        let mut transitions = 0usize;
        for state in invariant {
            if is_bad(state) {
                return None;
            }
            for next in successors(state)? {
                transitions += 1;
                if !invariant.contains(&next) {
                    return None;
                }
            }
        }
        Some(Self::new(
            category,
            subject,
            claim,
            Evidence::InductiveInvariant {
                states: invariant.len(),
                transitions,
            },
        ))
    }

    /// Prove a claim from a non-empty chain of named structural rules.
    ///
    /// Crate-private because nothing re-checks the rules: each caller has to
    /// apply only rules that are sound on their own.
    #[must_use]
    pub(crate) fn by_derivation(
        category: CheckCategory,
        subject: impl Into<String>,
        claim: impl Into<String>,
        rules: Vec<String>,
    ) -> Option<Self> {
        (!rules.is_empty())
            .then(|| Self::new(category, subject, claim, Evidence::Derivation { rules }))
    }

    /// Record something the claim depends on that was not itself verified.
    #[must_use]
    pub fn assuming(mut self, assumption: impl Into<String>) -> Self {
        self.assumptions.push(assumption.into());
        self
    }

    fn new(
        category: CheckCategory,
        subject: impl Into<String>,
        claim: impl Into<String>,
        evidence: Evidence,
    ) -> Self {
        Self {
            category,
            subject: subject.into(),
            claim: claim.into(),
            evidence,
            assumptions: Vec::new(),
        }
    }

    #[must_use]
    pub const fn category(&self) -> CheckCategory {
        self.category
    }

    #[must_use]
    pub fn subject(&self) -> &str {
        &self.subject
    }

    #[must_use]
    pub fn claim(&self) -> &str {
        &self.claim
    }

    #[must_use]
    pub const fn evidence(&self) -> &Evidence {
        &self.evidence
    }

    #[must_use]
    pub fn assumptions(&self) -> &[String] {
        &self.assumptions
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use rustc_hash::FxHashSet;

    const CAT: CheckCategory = CheckCategory::Machine;

    #[test]
    fn invariant_must_contain_the_start_be_closed_and_avoid_bad_states() {
        let full: FxHashSet<u8> = [0, 1, 2].into_iter().collect();
        let open: FxHashSet<u8> = [0, 1].into_iter().collect();
        let no_start: FxHashSet<u8> = [1, 2].into_iter().collect();
        let prove = |set: &FxHashSet<u8>, bad: u8| {
            Proof::by_inductive_invariant(
                CAT,
                "m",
                "c",
                &0u8,
                set,
                |s| Some(vec![(s + 1) % 3]),
                |s| *s == bad,
            )
        };
        assert!(prove(&full, 9).is_some());
        assert!(prove(&full, 2).is_none(), "bad state inside");
        assert!(prove(&open, 9).is_none(), "not closed");
        assert!(prove(&no_start, 9).is_none(), "start missing");
        assert!(
            Proof::by_inductive_invariant(CAT, "m", "c", &0u8, &full, |_| None, |_| false)
                .is_none(),
            "unknown successors"
        );
    }

    #[test]
    fn vacuous_and_failing_evidence_proves_nothing() {
        assert!(Proof::by_exhaustion(CAT, "s", "c", Vec::<u8>::new(), |_| true).is_none());
        assert!(Proof::by_exhaustion(CAT, "s", "c", [1, 2], |n| *n < 2).is_none());
        assert!(Proof::by_exhaustion(CAT, "s", "c", [1, 2], |n| *n < 3).is_some());
        assert!(Proof::by_derivation(CAT, "s", "c", Vec::new()).is_none());
        let request = ConcreteRequest::new("GET", "/a");
        assert!(Proof::by_replay(CAT, "s", "c", &request, |_| false).is_none());
    }
}
