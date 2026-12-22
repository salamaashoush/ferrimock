//! The machine as a black box would show it: what each request is answered with.

use std::collections::BTreeMap;

use super::binding::Binding;
use super::runner::{Act, Answer};
use super::suite::{Letter, Reference, Suite};
use crate::tefsm::CompiledMachine;

/// A state of the machine and how long an instance has been in it. The time is
/// only kept where a timer is running.
type Config = (usize, u64);

pub(super) struct Model<'a> {
    pub(super) machine: &'a CompiledMachine,
    pub(super) binding: &'a Binding,
    /// What each letter of `reference` stands for.
    pub(super) acts: Vec<Act>,
    /// One state per reachable [`Config`], not minimized.
    reference: Reference<Answer>,
    configs: Vec<Config>,
}

/// What a step may be answered with.
pub(super) enum Expect {
    Exactly(Answer),
    /// Another body for an event the state has: the server may judge it.
    Either,
}

impl Expect {
    pub(super) fn allows(&self, seen: &Answer) -> bool {
        match self {
            Self::Exactly(answer) => answer.allows(seen),
            Self::Either => matches!(seen, Answer::Accepted | Answer::Refused),
        }
    }

    pub(super) fn say(&self) -> String {
        match self {
            Self::Exactly(answer) => answer.say(),
            Self::Either => "accepted or refused".to_string(),
        }
    }
}

impl<'a> Model<'a> {
    pub(super) fn new(machine: &'a CompiledMachine, binding: &'a Binding) -> Self {
        let mut acts = vec![Act::Observe];
        acts.extend((0..binding.events.len()).map(Act::Event));
        let (mut configs, mut reference) = explore(machine, binding, &acts).unwrap_or_default();
        for wait in waits(machine, binding) {
            acts.push(wait);
            match explore(machine, binding, &acts) {
                Some(explored) => (configs, reference) = explored,
                None => {
                    acts.pop();
                }
            }
        }
        Self {
            machine,
            binding,
            acts,
            reference,
            configs,
        }
    }

    pub(super) fn suite(&self, extra: usize, limit: usize) -> (Vec<Vec<Act>>, Suite, usize) {
        let minimal = self.reference.minimized();
        let suite = minimal.suite(extra, limit);
        let words = suite.words.iter().map(|w| self.acts_of(w)).collect();
        (words, suite, minimal.states())
    }

    fn acts_of(&self, word: &[Letter]) -> Vec<Act> {
        word.iter()
            .filter_map(|&letter| self.acts.get(letter).copied())
            .collect()
    }

    /// A shortest way into every reachable state of the machine, one per state.
    pub(super) fn ways_in(&self) -> Vec<(usize, Vec<Act>)> {
        let mut out: Vec<(usize, Vec<Act>)> = Vec::new();
        for (config, word) in self.configs.iter().zip(self.reference.access_words()) {
            if let Some(word) = word
                && !out.iter().any(|(state, _)| *state == config.0)
            {
                out.push((config.0, self.acts_of(&word)));
            }
        }
        out
    }

    pub(super) fn track(&self) -> Tracker<'_> {
        Tracker {
            model: self,
            config: self.configs.first().copied().unwrap_or_default(),
        }
    }

    pub(super) fn label(&self, act: Act) -> String {
        match act {
            Act::Observe => "read".to_string(),
            Act::Event(at) => self
                .binding
                .events
                .get(at)
                .map_or_else(String::new, super::binding::EventBinding::label),
            Act::Vary(at, body) => self
                .binding
                .events
                .get(at)
                .map_or_else(String::new, |e| format!("{} (body {})", e.event, body + 1)),
            Act::Wait(ms) => format!("wait {ms}ms"),
        }
    }

    /// Whether every wait the timers need can be asked for.
    pub(super) fn has_untested_timers(&self) -> bool {
        self.binding.clock.is_none()
            && self
                .configs
                .iter()
                .any(|(state, _)| self.machine.timer_of(*state).is_some())
    }
}

/// Steps of the clock worth taking: one that outlasts every timer, and for the
/// first few timers one that needs three laps, which shows when a timer fires
/// too early.
fn waits(machine: &CompiledMachine, binding: &Binding) -> Vec<Act> {
    const TIMERS: usize = 3;
    if binding.clock.is_none() {
        return Vec::new();
    }
    let mut delays: Vec<u64> = (0..machine.states.len())
        .filter_map(|s| machine.timer_of(s))
        .map(|t| t.delay_ms)
        .filter(|ms| *ms > 0)
        .collect();
    delays.sort_unstable();
    delays.dedup();
    let longest = delays.last().copied().map(Act::Wait);
    let partial = delays.iter().take(TIMERS).map(|ms| Act::Wait(ms * 2 / 5));
    longest.into_iter().chain(partial).collect()
}

/// Every configuration `acts` can reach. `None` when there are too many, or
/// when one is about to be ended by its timer: real time passes during a test
/// as well, and must not decide it.
fn explore(
    machine: &CompiledMachine,
    binding: &Binding,
    acts: &[Act],
) -> Option<(Vec<Config>, Reference<Answer>)> {
    const MAX_CONFIGS: usize = 1_000;
    let start = (machine.settled(0), 0);
    let mut configs = vec![start];
    let mut known = BTreeMap::from([(start, 0usize)]);
    let mut reference = Reference {
        next: Vec::new(),
        output: Vec::new(),
    };
    let mut at = 0;
    while let Some(&config) = configs.get(at) {
        at += 1;
        let (mut next, mut output) = (Vec::new(), Vec::new());
        for &act in acts {
            let (target, answer) = step(machine, binding, config, act);
            if let (Act::Wait(_), Some(timer)) = (act, machine.timer_of(target.0))
                && timer.delay_ms.saturating_sub(target.1) < (timer.delay_ms / 20).max(500)
            {
                return None;
            }
            let fresh = configs.len();
            let id = *known.entry(target).or_insert(fresh);
            if id == fresh {
                configs.push(target);
            }
            next.push(id);
            output.push(answer);
        }
        reference.next.push(next);
        reference.output.push(output);
        if configs.len() > MAX_CONFIGS {
            return None;
        }
    }
    Some((configs, reference))
}

fn step(machine: &CompiledMachine, binding: &Binding, from: Config, act: Act) -> (Config, Answer) {
    let (state, elapsed) = from;
    match act {
        Act::Observe => {
            let names = binding.server_names(machine.state_name(state));
            (from, Answer::State(names))
        }
        Act::Event(at) | Act::Vary(at, _) => {
            let target = binding.events.get(at).and_then(|bound| {
                let edge = machine
                    .states
                    .get(state)?
                    .edges
                    .iter()
                    .find(|e| e.event == bound.event)?;
                let open = edge
                    .guard
                    .as_ref()
                    .is_none_or(|g| bound.guards.get(g) == Some(&true));
                (open || matches!(act, Act::Vary(..))).then_some(edge.target)
            });
            match target {
                Some(target) => ((machine.settled(target), 0), Answer::Accepted),
                None => (from, Answer::Refused),
            }
        }
        Act::Wait(ms) => {
            let (mut state, mut left) = (state, elapsed + ms);
            // Each lap spends at least a millisecond of `left`.
            while let Some(timer) = machine.timer_of(state)
                && timer.delay_ms <= left
                && timer.delay_ms > 0
            {
                left -= timer.delay_ms;
                state = machine.settled(timer.target);
            }
            let running = machine.timer_of(state).is_some();
            ((state, if running { left } else { 0 }), Answer::Waited)
        }
    }
}

/// Follows one run through the model.
#[derive(Clone)]
pub(super) struct Tracker<'a> {
    model: &'a Model<'a>,
    config: Config,
}

impl Tracker<'_> {
    pub(super) fn state(&self) -> usize {
        self.config.0
    }

    pub(super) fn expect(&self, act: Act) -> Expect {
        let (_, answer) = step(self.model.machine, self.model.binding, self.config, act);
        match (act, &answer) {
            (Act::Vary(..), Answer::Accepted) => Expect::Either,
            _ => Expect::Exactly(answer),
        }
    }

    /// Take the step, which was answered with `seen`.
    pub(super) fn advance(&mut self, act: Act, seen: &Answer) {
        if matches!(act, Act::Vary(..)) && *seen == Answer::Refused {
            return;
        }
        self.config = step(self.model.machine, self.model.binding, self.config, act).0;
    }
}
