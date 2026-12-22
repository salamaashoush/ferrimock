//! Test suites that decide whether a black box equals a reference machine.
//!
//! The construction is the HSI method (Luo, Petrenko and v. Bochmann 1994), a
//! refinement of the W-method (Vasilevskii 1973, Chow 1978): reach every state,
//! follow it with every input sequence of up to `extra + 1` steps, and identify
//! the state reached. If the box is deterministic, resets reliably and has at
//! most `extra` states more than the reference, it passes every test exactly
//! when it is equivalent to the reference.
//!
//! [`tests::a_passing_box_is_equivalent`] checks that statement against random
//! machines, so a mistake in the construction does not go unnoticed.

use std::collections::{BTreeSet, VecDeque};

/// Index into [`Reference::letters`].
pub(super) type Letter = usize;

/// A complete deterministic Mealy machine: every state answers every letter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Reference<O> {
    /// `next[state][letter]` and `output[state][letter]`; state 0 is initial.
    pub(super) next: Vec<Vec<usize>>,
    pub(super) output: Vec<Vec<O>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Suite {
    /// None is a prefix of another; shorter ones come first.
    pub(super) words: Vec<Vec<Letter>>,
    /// How many states beyond the reference the guarantee covers. `None` when
    /// even the smallest suite was over the limit and was cut short.
    pub(super) extra: Option<usize>,
}

impl<O> Default for Reference<O> {
    fn default() -> Self {
        Self {
            next: Vec::new(),
            output: Vec::new(),
        }
    }
}

impl<O: Clone + PartialEq> Reference<O> {
    pub(super) fn states(&self) -> usize {
        self.next.len()
    }

    pub(super) fn letters(&self) -> usize {
        self.next.first().map_or(0, Vec::len)
    }

    /// State after `letter` in `state`, and what is answered.
    pub(super) fn step(&self, state: usize, letter: Letter) -> Option<(usize, &O)> {
        Some((
            *self.next.get(state)?.get(letter)?,
            self.output.get(state)?.get(letter)?,
        ))
    }

    /// State and outputs after `word` from the initial state.
    pub(super) fn run(&self, word: &[Letter]) -> (usize, Vec<O>) {
        let mut state = 0;
        let mut outputs = Vec::with_capacity(word.len());
        for &letter in word {
            let Some((next, output)) = self.step(state, letter) else {
                break;
            };
            outputs.push(output.clone());
            state = next;
        }
        (state, outputs)
    }

    /// The smallest equivalent machine, over reachable states only.
    pub(super) fn minimized(&self) -> Self {
        let mut order = vec![0usize];
        let mut seen = BTreeSet::from([0usize]);
        let mut at = 0;
        while let Some(&state) = order.get(at) {
            at += 1;
            for &next in self.next.get(state).into_iter().flatten() {
                if seen.insert(next) {
                    order.push(next);
                }
            }
        }
        // Moore refinement: `class[i]` belongs to `order[i]`.
        let position = |state: usize| order.iter().position(|&s| s == state).unwrap_or(0);
        let mut class = vec![0usize; order.len()];
        loop {
            let mut signatures: Vec<(usize, &[O], Vec<usize>)> = Vec::new();
            let refined: Vec<usize> = order
                .iter()
                .zip(&class)
                .map(|(&state, &own)| {
                    let outputs = self.output.get(state).map_or(&[][..], Vec::as_slice);
                    let successors: Vec<usize> = self
                        .next
                        .get(state)
                        .into_iter()
                        .flatten()
                        .map(|&next| class.get(position(next)).copied().unwrap_or(0))
                        .collect();
                    let signature = (own, outputs, successors);
                    signatures
                        .iter()
                        .position(|known| *known == signature)
                        .unwrap_or_else(|| {
                            signatures.push(signature);
                            signatures.len() - 1
                        })
                })
                .collect();
            if refined == class {
                break;
            }
            class = refined;
        }
        let classes = class.iter().max().map_or(0, |last| last + 1);
        let members: Vec<usize> = (0..classes)
            .filter_map(|wanted| {
                let at = class.iter().position(|&c| c == wanted)?;
                order.get(at).copied()
            })
            .collect();
        Self {
            next: members
                .iter()
                .map(|&state| {
                    self.next
                        .get(state)
                        .into_iter()
                        .flatten()
                        .map(|&next| class.get(position(next)).copied().unwrap_or(0))
                        .collect()
                })
                .collect(),
            output: members
                .iter()
                .filter_map(|&state| self.output.get(state).cloned())
                .collect(),
        }
    }

    /// Shortest word reaching each state.
    pub(super) fn access_words(&self) -> Vec<Option<Vec<Letter>>> {
        let mut words: Vec<Option<Vec<Letter>>> = vec![None; self.states()];
        if let Some(first) = words.first_mut() {
            *first = Some(Vec::new());
        }
        let mut queue = VecDeque::from([(0usize, Vec::new())]);
        while let Some((state, word)) = queue.pop_front() {
            for letter in 0..self.letters() {
                let Some((next, _)) = self.step(state, letter) else {
                    continue;
                };
                if let Some(slot) = words.get_mut(next)
                    && slot.is_none()
                {
                    let mut longer: Vec<Letter> = word.clone();
                    longer.push(letter);
                    *slot = Some(longer.clone());
                    queue.push_back((next, longer));
                }
            }
        }
        words
    }

    /// Shortest word that `a` and `b` answer differently.
    pub(super) fn separating_word(&self, a: usize, b: usize) -> Option<Vec<Letter>> {
        let mut seen = BTreeSet::from([(a.min(b), a.max(b))]);
        let mut queue = VecDeque::from([(a, b, Vec::new())]);
        while let Some((a, b, word)) = queue.pop_front() {
            for letter in 0..self.letters() {
                let ((next_a, out_a), (next_b, out_b)) =
                    (self.step(a, letter)?, self.step(b, letter)?);
                let mut longer: Vec<Letter> = word.clone();
                longer.push(letter);
                if out_a != out_b {
                    return Some(longer);
                }
                if next_a != next_b && seen.insert((next_a.min(next_b), next_a.max(next_b))) {
                    queue.push_back((next_a, next_b, longer));
                }
            }
        }
        None
    }

    /// Words telling each state from every other one.
    ///
    /// The word for a pair is the same from both sides, which is what makes
    /// the family harmonized.
    fn identifiers(&self) -> Vec<BTreeSet<Vec<Letter>>> {
        let mut out = vec![BTreeSet::new(); self.states()];
        for a in 0..self.states() {
            for b in a + 1..self.states() {
                let Some(word) = self.separating_word(a, b) else {
                    continue;
                };
                for state in [a, b] {
                    if let Some(own) = out.get_mut(state) {
                        own.insert(word.clone());
                    }
                }
            }
        }
        out
    }

    /// A suite of at most `limit` words, for as many extra states up to
    /// `extra` as fit. The machine has to be [`Self::minimized`].
    pub(super) fn suite(&self, extra: usize, limit: usize) -> Suite {
        let access: Vec<Vec<Letter>> = self.access_words().into_iter().flatten().collect();
        let identifiers = self.identifiers();
        let widest = identifiers
            .iter()
            .map(BTreeSet::len)
            .max()
            .unwrap_or(0)
            .max(1);
        let size = |extra: usize| {
            u32::try_from(extra + 1)
                .ok()
                .and_then(|power| self.letters().checked_pow(power))
                .and_then(|n| n.checked_mul(access.len()))
                .and_then(|n| n.checked_mul(widest))
                .unwrap_or(usize::MAX)
        };
        let fitting = (0..=extra).rev().find(|&extra| size(extra) <= limit);

        let mut words: BTreeSet<Vec<Letter>> = BTreeSet::new();
        let mut layer = access;
        for length in 0..=fitting.unwrap_or(0) + 1 {
            for word in &layer {
                let (state, _) = self.run(word);
                let own = identifiers.get(state).filter(|own| !own.is_empty());
                match own {
                    Some(own) => words.extend(own.iter().map(|tail| [&word[..], tail].concat())),
                    None => {
                        words.insert(word.clone());
                    }
                }
            }
            if length <= fitting.unwrap_or(0) {
                layer = layer
                    .iter()
                    .flat_map(|word| {
                        (0..self.letters()).map(move |letter| [&word[..], &[letter]].concat())
                    })
                    .collect();
            }
        }
        // In lexicographic order a prefix comes right before a word it starts.
        let ordered: Vec<Vec<Letter>> = words.into_iter().collect();
        let mut words: Vec<Vec<Letter>> = ordered
            .iter()
            .enumerate()
            .filter(|(at, word)| {
                !ordered
                    .get(at + 1)
                    .is_some_and(|next| next.starts_with(word))
            })
            .map(|(_, word)| word.clone())
            .collect();
        words.sort_by_key(Vec::len);
        let complete = fitting.is_some();
        if !complete {
            words.truncate(limit);
        }
        Suite {
            words,
            extra: fitting.filter(|_| complete),
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn arb_machine(most: usize, letters: usize) -> impl Strategy<Value = Reference<u8>> {
        (1..=most).prop_flat_map(move |states| {
            let row = |top: usize| prop::collection::vec(0..top, letters);
            (
                prop::collection::vec(row(states), states),
                prop::collection::vec(prop::collection::vec(0u8..2, letters), states),
            )
                .prop_map(|(next, output)| Reference { next, output })
        })
    }

    fn equivalent(a: &Reference<u8>, b: &Reference<u8>) -> bool {
        let mut seen = BTreeSet::from([(0, 0)]);
        let mut stack = vec![(0, 0)];
        while let Some((x, y)) = stack.pop() {
            for letter in 0..a.letters() {
                let ((nx, ox), (ny, oy)) = (a.step(x, letter).unwrap(), b.step(y, letter).unwrap());
                if ox != oy {
                    return false;
                }
                if seen.insert((nx, ny)) {
                    stack.push((nx, ny));
                }
            }
        }
        true
    }

    proptest! {
        #![proptest_config(ProptestConfig {
            cases: ProptestConfig::default().cases.max(4_000),
            ..ProptestConfig::default()
        })]

        /// The completeness theorem, for boxes within the bound.
        #[test]
        fn a_passing_box_is_equivalent(
            reference in arb_machine(4, 3),
            box_ in arb_machine(5, 3),
        ) {
            let reference = reference.minimized();
            let n = reference.states();
            let extra = box_.minimized().states().saturating_sub(n);
            let suite = reference.suite(extra, usize::MAX);
            prop_assert_eq!(suite.extra, Some(extra));
            let passes = suite.words.iter().all(|w| reference.run(w).1 == box_.run(w).1);
            prop_assert_eq!(passes, equivalent(&reference, &box_));
        }

        /// The same for boxes one redirected transition or flipped output away,
        /// which random pairs almost never are.
        #[test]
        fn a_single_fault_is_always_found(
            reference in arb_machine(5, 3),
            state in 0usize..5, letter in 0usize..3, target in 0usize..5, flips in any::<bool>(),
        ) {
            let reference = reference.minimized();
            let n = reference.states();
            let mut faulty = reference.clone();
            let (state, target) = (state % n, target % n);
            if flips {
                faulty.output[state][letter] ^= 1;
            } else {
                faulty.next[state][letter] = target;
            }
            let suite = reference.suite(0, usize::MAX);
            let passes = suite.words.iter().all(|w| reference.run(w).1 == faulty.run(w).1);
            prop_assert_eq!(passes, equivalent(&reference, &faulty));
        }

        #[test]
        fn minimizing_keeps_behaviour(machine in arb_machine(6, 3)) {
            let small = machine.minimized();
            prop_assert!(equivalent(&machine, &small));
            for a in 0..small.states() {
                for b in a + 1..small.states() {
                    prop_assert!(small.separating_word(a, b).is_some());
                }
            }
        }
    }

    #[test]
    fn a_suite_over_the_limit_says_so() {
        let toggle = Reference {
            next: vec![vec![1, 0], vec![0, 1]],
            output: vec![vec![0, 0], vec![0, 1]],
        };
        assert_eq!(toggle.suite(2, 1_000).extra, Some(2));
        assert_eq!(toggle.suite(9, 100).extra, Some(4));
        let cut = toggle.suite(0, 2);
        assert_eq!((cut.extra, cut.words.len()), (None, 2));
    }
}
