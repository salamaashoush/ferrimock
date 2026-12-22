//! One machine instance and one property as a transition system, and the
//! decision procedure over it.
//!
//! The system over-approximates the runtime: an edge whose guard could not be
//! decided is there, marked inexact. A closed set of its states without a bad
//! step therefore proves the property, while a violation counts only once the
//! runtime has reproduced it.

use std::collections::VecDeque;

use rustc_hash::{FxHashMap, FxHashSet};

use super::guard::{
    Goal, GuardExpr, GuardOracle, GuardStatus, Solved, Witness, holds_on, solve, witness_context,
};
use super::model::{CompiledEdge, CompiledMachine, EventSource};
use super::property::{Monitor, Property, Rule, Truth, Truths, Waits};
use super::replay::{Lab, Move, Replayed};
use crate::evidence::Proof;
use crate::verdict::{CheckCategory, CheckConfig};

/// How many different traces to offer the runtime before giving up on one.
const REPLAY_ATTEMPTS: usize = 16;
const MAX_UNROLLED_STEPS: usize = 4096;
/// Long enough that any timer would have fired.
const FOREVER_MS: u64 = 1000 * 60 * 60 * 24 * 365;

const MOVED_BY_MOCKS_ONLY: &str = "instances are moved only by the mocks in this registry: no admin API call, forced state or reset, and no world record that uses the machine as a lifecycle";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct Config {
    pub(super) state: usize,
    pub(super) monitor: Monitor,
}

#[derive(Debug, Clone)]
pub(super) struct Step {
    id: usize,
    pub(super) mv: Move,
    pub(super) truths: Truths,
    /// A concrete request is known to take it.
    pub(super) exact: bool,
}

struct Successor<'a> {
    step: Option<&'a Step>,
    mv: Move,
    next: Config,
    bad: bool,
    relevant: bool,
}

pub(super) struct System<'a> {
    pub(super) machine: &'a CompiledMachine,
    pub(super) property: Property,
    steps: Vec<Vec<Step>>,
    initial: Config,
    initial_bad: bool,
    initial_relevant: bool,
}

struct Node {
    config: Config,
    parent: Option<usize>,
    mv: Option<Move>,
    step: Option<usize>,
    depth: usize,
}

struct Found {
    trace: Vec<Move>,
    steps: Vec<Option<usize>>,
    /// Set when the last steps form a loop that adds time on every turn.
    loop_start: Option<usize>,
}

struct Search {
    nodes: Vec<Node>,
    bad: Option<Found>,
    truncated: bool,
    relevant: bool,
}

impl Search {
    fn path_to(&self, mut at: usize) -> Found {
        let mut trace = Vec::new();
        let mut steps = Vec::new();
        while let Some(node) = self.nodes.get(at) {
            let (Some(mv), Some(parent)) = (&node.mv, node.parent) else {
                break;
            };
            trace.push(mv.clone());
            steps.push(node.step);
            at = parent;
        }
        trace.reverse();
        steps.reverse();
        Found {
            trace,
            steps,
            loop_start: None,
        }
    }

    fn depth(&self) -> usize {
        self.nodes.iter().map(|n| n.depth).max().unwrap_or(0)
    }
}

#[derive(Clone, Copy)]
pub(super) struct Limits {
    pub(super) depth: usize,
    pub(super) states: usize,
}

impl Limits {
    pub(super) const fn of(config: &CheckConfig) -> Self {
        Self {
            depth: config.max_depth,
            states: config.max_states,
        }
    }

    /// For questions about locations alone, which are finitely many.
    pub(super) const fn unbounded() -> Self {
        Self {
            depth: usize::MAX,
            states: usize::MAX,
        }
    }
}

/// A violation the runtime reproduced.
pub(super) struct Violation {
    pub(super) trace: Vec<Move>,
    pub(super) replayed: Replayed,
    /// Steps worth showing; a loop is run more often than it is shown.
    pub(super) shown: usize,
    pub(super) loop_start: Option<usize>,
}

pub(super) enum Decision {
    Violated(Box<Violation>),
    /// The states of a closed set without a bad step.
    Proved(FxHashSet<Config>),
    Bounded {
        depth: usize,
        states: usize,
    },
    /// The property never had anything to say.
    Vacuous,
    /// Holds only as far as the client keeps acting; names the state it can
    /// stop in.
    NeedsClient(usize),
    Undecided(String),
}

impl<'a> System<'a> {
    pub(super) fn new(machine: &'a CompiledMachine, property: Property) -> Self {
        let mut truths = [Truth::Unseen; 2];
        for (slot, predicate) in truths.iter_mut().zip(&property.predicates) {
            *slot = predicate.observe(None, 0, machine.state_name(0), "", None);
        }
        let start = property.advance(Monitor::default(), 0, truths);
        let mut system = Self {
            machine,
            property,
            steps: Vec::new(),
            initial: Config {
                state: 0,
                monitor: start.monitor,
            },
            initial_bad: start.bad,
            initial_relevant: start.relevant,
        };
        let mut next_id = 0usize;
        system.steps = (0..machine.states.len())
            .map(|state| system.steps_from(state, &mut next_id))
            .collect();
        system
    }

    pub(super) const fn start(&self) -> Monitor {
        self.initial.monitor
    }

    pub(super) const fn starts_bad(&self) -> bool {
        self.initial_bad
    }

    /// How long an instance can sit in `state` and still take an event.
    pub(super) fn longest_wait(&self, state: usize) -> u64 {
        match (self.machine.timer_of(state), self.property.bound()) {
            (Some(timer), _) => timer.delay_ms.saturating_sub(1),
            (None, Some((_, cap))) => cap,
            (None, None) => 0,
        }
    }

    pub(super) fn steps_of(&self, state: usize) -> &[Step] {
        self.steps.get(state).map_or(&[], Vec::as_slice)
    }

    fn steps_from(&self, state: usize, next_id: &mut usize) -> Vec<Step> {
        let mut out = Vec::new();
        let mut push = |mv, truths, exact| {
            out.push(Step {
                id: *next_id,
                mv,
                truths,
                exact,
            });
            *next_id += 1;
        };
        let Some(compiled) = self.machine.states.get(state) else {
            return out;
        };
        if self.machine.accepts_events(state) {
            let pinned = compiled.timer.is_some_and(|timer| timer.delay_ms == 0);
            for edge in &compiled.edges {
                for (truths, witness) in self.ways_through(edge) {
                    let exact = witness.is_some() && !pinned;
                    push(
                        Move::Event {
                            from: state,
                            to: edge.target,
                            event: edge.event.clone(),
                            guard: edge.guard.clone(),
                            from_global: edge.from_global,
                            witness,
                            wait: 0,
                        },
                        truths,
                        exact,
                    );
                }
            }
        }
        if let Some(timer) = compiled.timer {
            let mut truths = [Truth::Unseen; 2];
            let name = self.machine.state_name(timer.target);
            for (slot, predicate) in truths.iter_mut().zip(&self.property.predicates) {
                *slot = predicate.observe(None, timer.target, name, "", None);
            }
            push(
                Move::Timer {
                    from: state,
                    to: timer.target,
                    delay: timer.delay_ms,
                },
                truths,
                true,
            );
        }
        out
    }

    /// Every combination of predicate values some request can take `edge` with,
    /// and that request where one is known.
    fn ways_through(&self, edge: &CompiledEdge) -> Vec<(Truths, Option<Witness>)> {
        let source = self.machine.source_of(&edge.event);
        if source == EventSource::Nobody {
            return Vec::new();
        }
        let guard = edge
            .guard
            .as_ref()
            .and_then(|name| self.machine.guards.get(name));
        let status = guard.map(|g| &g.status);
        if matches!(status, Some(GuardStatus::Unsatisfiable { .. })) {
            return Vec::new();
        }
        let guard_expr = guard
            .and_then(|g| g.parsed.as_ref().zip(g.source.as_deref()))
            // `state` is not in scope inside a guard, and is inside a predicate.
            .filter(|(expr, _)| !reads_state(expr));

        let to_name = self.machine.state_name(edge.target);
        let mut fixed = [Truth::Unseen; 2];
        let mut open: Vec<(usize, &GuardExpr)> = Vec::new();
        for (slot, predicate) in self.property.predicates.iter().enumerate() {
            if let Some(expr) = predicate.over_request() {
                open.push((slot, expr));
            } else if let Some(value) = fixed.get_mut(slot) {
                *value = predicate.observe(Some(&edge.event), edge.target, to_name, "", None);
            }
        }

        let replayable = source != EventSource::Open;
        if open.is_empty() {
            let witness = match status {
                None => Some(Witness::default()),
                Some(GuardStatus::Satisfiable(w) | GuardStatus::Tautology(w)) => Some(w.clone()),
                Some(_) => None,
            };
            return vec![(fixed, witness.filter(|_| replayable))];
        }

        let oracle = guard_expr.map(|(_, source)| GuardOracle::new(source));
        let mut out = Vec::new();
        for combination in 0..(1usize << open.len()) {
            let mut truths = fixed;
            let mut goals: Vec<Goal<'_>> = guard_expr
                .iter()
                .map(|(expr, _)| Goal::holds(expr))
                .collect();
            for (bit, (slot, expr)) in open.iter().enumerate() {
                let holds = combination & (1 << bit) == 0;
                goals.push(if holds {
                    Goal::holds(expr)
                } else {
                    Goal::fails(expr)
                });
                if let Some(value) = truths.get_mut(*slot) {
                    *value = Truth::of(holds);
                }
            }
            let accept = |witness: &Witness| {
                let ctx = witness_context(witness);
                let key = witness.key().unwrap_or(&self.machine.instance_key);
                oracle.as_ref().is_none_or(|o| o.holds(key, &ctx))
                    && open.iter().all(|(slot, expr)| {
                        let holds = holds_on(expr, to_name, key, Some(&ctx));
                        truths.get(*slot) == Some(&Truth::of(holds))
                    })
            };
            match solve(&goals, Some(to_name), &accept) {
                Solved::Unsat => {}
                Solved::Sat(witness) => {
                    let known = replayable && (guard.is_none() || guard_expr.is_some());
                    out.push((truths, known.then_some(witness)));
                }
                Solved::Rejected | Solved::Unknown(_) => out.push((truths, None)),
            }
        }
        out
    }

    fn successors(&self, from: Config) -> Vec<Successor<'_>> {
        let timer = self.machine.timer_of(from.state);
        let waits = self.property.waits();
        if let (
            Rule::Eventually {
                within: Some(limit),
            },
            None,
            true,
        ) = (self.property.rule, timer, from.monitor.open)
        {
            // Nothing forces a move, so the client can sit the deadline out.
            let wait = limit.saturating_sub(from.monitor.elapsed).saturating_add(1);
            return vec![Successor {
                step: None,
                mv: Move::Idle {
                    at: from.state,
                    wait,
                },
                next: from,
                bad: true,
                relevant: true,
            }];
        }
        let longest = self.longest_wait(from.state);
        self.steps_of(from.state)
            .iter()
            .map(|step| {
                let mut mv = step.mv.clone();
                if let Move::Event { wait, .. } = &mut mv
                    && waits == Waits::Longest
                    && from.monitor.open
                {
                    *wait = longest;
                }
                let advance = self
                    .property
                    .advance(from.monitor, mv.waited(), step.truths);
                Successor {
                    step: Some(step),
                    next: Config {
                        state: mv.target(),
                        monitor: advance.monitor,
                    },
                    mv,
                    bad: advance.bad,
                    relevant: advance.relevant,
                }
            })
            .collect()
    }

    fn search(&self, exact_only: bool, banned: &FxHashSet<usize>, limits: Limits) -> Search {
        let mut out = Search {
            nodes: vec![Node {
                config: self.initial,
                parent: None,
                mv: None,
                step: None,
                depth: 0,
            }],
            bad: None,
            truncated: false,
            relevant: self.initial_relevant,
        };
        if self.initial_bad {
            out.bad = Some(out.path_to(0));
            return out;
        }
        let bounded = matches!(self.property.rule, Rule::Eventually { within: Some(_) });
        let mut index: FxHashMap<Config, usize> = FxHashMap::default();
        index.insert(self.initial, 0);
        let mut queue: VecDeque<usize> = VecDeque::from([0]);
        while let Some(at) = queue.pop_front() {
            let Some((config, depth)) = out.nodes.get(at).map(|n| (n.config, n.depth)) else {
                continue;
            };
            for successor in self.successors(config) {
                if let Some(step) = successor.step
                    && (exact_only && !step.exact || banned.contains(&step.id))
                {
                    continue;
                }
                out.relevant |= successor.relevant;
                let step = successor.step.map(|s| s.id);
                let gains = bounded && successor.next.monitor.open;
                let loop_start = gains
                    .then(|| Self::gaining_loop(&out.nodes, at, successor.next))
                    .flatten();
                if successor.bad || loop_start.is_some() {
                    let mut found = out.path_to(at);
                    found.trace.push(successor.mv);
                    found.steps.push(step);
                    found.loop_start = if successor.bad { None } else { loop_start };
                    out.bad = Some(found);
                    return out;
                }
                if index.contains_key(&successor.next) {
                    continue;
                }
                if depth >= limits.depth || out.nodes.len() >= limits.states {
                    out.truncated = true;
                    continue;
                }
                index.insert(successor.next, out.nodes.len());
                queue.push_back(out.nodes.len());
                out.nodes.push(Node {
                    config: successor.next,
                    parent: Some(at),
                    mv: Some(successor.mv),
                    step,
                    depth: depth + 1,
                });
            }
        }
        out
    }

    /// Depth of an ancestor in the same place with less time on the clock:
    /// going round again adds the difference every time.
    fn gaining_loop(nodes: &[Node], mut at: usize, next: Config) -> Option<usize> {
        while let Some(node) = nodes.get(at) {
            if !node.config.monitor.open {
                return None;
            }
            if node.config.state == next.state && node.config.monitor.elapsed < next.monitor.elapsed
            {
                return Some(node.depth);
            }
            at = node.parent?;
        }
        None
    }

    /// Repeat the loop at the end of `found` until the property breaks.
    fn unroll(&self, found: &Found) -> Option<Vec<Move>> {
        let Some(start) = found.loop_start else {
            return Some(found.trace.clone());
        };
        let turn = found.trace.get(start..)?;
        let (limit, _) = self.property.bound()?;
        let gained: u64 = turn.iter().map(Move::waited).fold(0, u64::saturating_add);
        let turns = usize::try_from(limit.checked_div(gained)?)
            .ok()?
            .checked_add(2)?;
        if turns.checked_mul(turn.len())? > MAX_UNROLLED_STEPS {
            return None;
        }
        let mut trace = found.trace.clone();
        for _ in 0..turns {
            trace.extend_from_slice(turn);
        }
        Some(trace)
    }

    pub(super) fn decide(&self, lab: &mut Lab, limits: Limits) -> Decision {
        if matches!(self.property.rule, Rule::Eventually { within: None }) {
            return self.decide_liveness(lab, limits);
        }
        let mut banned = FxHashSet::default();
        let mut diverged: Option<String> = None;
        for _ in 0..REPLAY_ATTEMPTS {
            let Some(found) = self.search(true, &banned, limits).bad else {
                break;
            };
            match self.reproduce(lab, &found) {
                Ok(violation) => return Decision::Violated(Box::new(violation)),
                Err((step, reason)) => {
                    diverged.get_or_insert(reason);
                    let Some(id) = found.steps.get(step).copied().flatten() else {
                        break;
                    };
                    banned.insert(id);
                }
            }
        }
        let all = self.search(false, &FxHashSet::default(), limits);
        if all.bad.is_some() {
            return Decision::Undecided(diverged.map_or_else(
                || "a violation is possible, but only through a guard, an event source or a loop of 0ms timers that cannot be decided statically".to_string(),
                |reason| format!("the model finds a violation that the runtime does not reproduce: {reason}"),
            ));
        }
        self.conclude(&all)
    }

    fn reproduce(&self, lab: &mut Lab, found: &Found) -> Result<Violation, (usize, String)> {
        let last = found.trace.len().saturating_sub(1);
        let unrolled = self
            .unroll(found)
            .ok_or_else(|| (last, "too many turns of a loop to run".to_string()))?;
        let breaks = |run: &Replayed| run.first_violation(&self.property).is_some();
        let replayed = lab
            .run(self.machine, &self.property, &unrolled, &breaks)
            .map_err(|d| (d.step.min(last), d.reason))?;
        let mut trace = unrolled;
        if let Some(end) = replayed.first_violation(&self.property) {
            trace.truncate(end);
        }
        Ok(Violation {
            shown: if found.loop_start.is_some() {
                found.trace.len()
            } else {
                trace.len()
            },
            trace,
            replayed,
            loop_start: found.loop_start,
        })
    }

    /// What a search without a bad step amounts to.
    fn conclude(&self, all: &Search) -> Decision {
        if let Some(reason) = &self.machine.opaque {
            return Decision::Undecided(format!("{reason}, which may move an instance anywhere"));
        }
        if all.truncated {
            return Decision::Bounded {
                depth: all.depth(),
                states: all.nodes.len(),
            };
        }
        if !all.relevant {
            return Decision::Vacuous;
        }
        if self.property.waits() != Waits::Irrelevant && !self.machine.capped_reads().is_empty() {
            return Decision::Undecided(
                "its timers chain past the number of moves one read takes, so elapsed time is not what the timers add up to"
                    .to_string(),
            );
        }
        Decision::Proved(all.nodes.iter().map(|n| n.config).collect())
    }

    /// States an instance may be in, over-approximated.
    pub(super) fn occupied(&self) -> FxHashSet<usize> {
        self.search(false, &FxHashSet::default(), Limits::unbounded())
            .nodes
            .iter()
            .map(|n| n.config.state)
            .collect()
    }

    fn decide_liveness(&self, lab: &mut Lab, limits: Limits) -> Decision {
        let exact = self.search(true, &FxHashSet::default(), limits);
        let mut diverged: Option<String> = None;
        for (at, _) in exact
            .nodes
            .iter()
            .enumerate()
            .filter(|(_, n)| n.config.monitor.open && self.steps_of(n.config.state).is_empty())
            // A handler outside the model could still move it.
            .filter(|_| self.machine.opaque.is_none())
            .take(REPLAY_ATTEMPTS)
        {
            let mut trace = exact.path_to(at).trace;
            let shown = trace.len();
            trace.push(Move::Idle {
                at: exact.nodes.get(at).map_or(0, |n| n.config.state),
                wait: FOREVER_MS,
            });
            let stuck = |run: &Replayed| run.stays_open(&self.property, shown);
            match lab.run(self.machine, &self.property, &trace, &stuck) {
                Ok(replayed) => {
                    return Decision::Violated(Box::new(Violation {
                        trace,
                        replayed,
                        shown: shown + 1,
                        loop_start: None,
                    }));
                }
                Err(d) => {
                    diverged.get_or_insert(d.reason);
                }
            }
        }

        for (stem, turn) in self
            .open_loops(&exact, true)
            .into_iter()
            .take(REPLAY_ATTEMPTS)
        {
            let loop_start = stem.len();
            let shown = loop_start + turn.len();
            let mut trace = stem;
            trace.extend(turn.iter().cloned());
            trace.extend(turn);
            let circles = |run: &Replayed| run.stays_open(&self.property, loop_start);
            match lab.run(self.machine, &self.property, &trace, &circles) {
                Ok(replayed) => {
                    return Decision::Violated(Box::new(Violation {
                        trace,
                        replayed,
                        shown,
                        loop_start: Some(loop_start),
                    }));
                }
                Err(d) => {
                    diverged.get_or_insert(d.reason);
                }
            }
        }

        let all = self.search(false, &FxHashSet::default(), limits);
        let open: Vec<usize> = (0..all.nodes.len())
            .filter(|&at| all.nodes.get(at).is_some_and(|n| n.config.monitor.open))
            .collect();
        let stuck = open.iter().any(|&at| {
            all.nodes
                .get(at)
                .is_some_and(|n| self.steps_of(n.config.state).is_empty())
        });
        if !all.truncated && (stuck || !self.open_loops(&all, false).is_empty()) {
            return Decision::Undecided(diverged.map_or_else(
                || "an instance may never get there, but only through a guard, an event source or a loop of 0ms timers that cannot be decided statically".to_string(),
                |reason| format!("the model finds a run that never gets there and the runtime does not reproduce it: {reason}"),
            ));
        }
        let idle = open.iter().find_map(|&at| {
            let state = all.nodes.get(at)?.config.state;
            self.machine.timer_of(state).is_none().then_some(state)
        });
        match self.conclude(&all) {
            Decision::Proved(states) => {
                idle.map_or(Decision::Proved(states), Decision::NeedsClient)
            }
            other => other,
        }
    }

    /// Loops that keep the obligation open, each with a shortest way in.
    fn open_loops(&self, search: &Search, exact_only: bool) -> Vec<(Vec<Move>, Vec<Move>)> {
        let index: FxHashMap<Config, usize> = search
            .nodes
            .iter()
            .enumerate()
            .map(|(at, n)| (n.config, at))
            .collect();
        let adjacency: Vec<Vec<(usize, Move)>> = search
            .nodes
            .iter()
            .map(|node| {
                if !node.config.monitor.open {
                    return Vec::new();
                }
                self.successors(node.config)
                    .into_iter()
                    .filter(|s| s.next.monitor.open)
                    .filter(|s| !exact_only || s.step.is_none_or(|step| step.exact))
                    .filter_map(|s| Some((*index.get(&s.next)?, s.mv)))
                    .collect()
            })
            .collect();
        let edges: Vec<Vec<usize>> = adjacency
            .iter()
            .map(|out| out.iter().map(|(to, _)| *to).collect())
            .collect();
        let mut loops: Vec<(Vec<Move>, Vec<Move>)> = strongly_connected(&edges)
            .into_iter()
            .filter_map(|component| {
                let entry = component
                    .iter()
                    .copied()
                    .min_by_key(|&at| search.nodes.get(at).map_or(usize::MAX, |n| n.depth))?;
                let turn = shortest_loop(&adjacency, entry)?;
                Some((search.path_to(entry).trace, turn))
            })
            .collect();
        loops.sort_by_key(|(stem, turn)| stem.len() + turn.len());
        loops
    }

    /// Turn a closed set into a proof by checking it again, step by step.
    pub(super) fn prove(
        &self,
        category: CheckCategory,
        subject: &str,
        claim: String,
        states: &FxHashSet<Config>,
    ) -> Option<Proof> {
        let ranks = matches!(self.property.rule, Rule::Eventually { within: None })
            .then(|| self.ranks(states))
            .unwrap_or_default();
        let must_progress = |config: &Config, successors: &[Successor<'_>]| {
            if !matches!(self.property.rule, Rule::Eventually { within: None })
                || !config.monitor.open
            {
                return true;
            }
            let rank = ranks.get(config);
            rank.is_some()
                && self.machine.timer_of(config.state).is_some()
                && successors
                    .iter()
                    .filter(|s| s.next.monitor.open)
                    .all(|s| ranks.get(&s.next).is_some_and(|next| Some(next) < rank))
        };
        Proof::by_inductive_invariant(
            category,
            subject,
            claim,
            &self.initial,
            states,
            |config| {
                Some(
                    self.successors(*config)
                        .into_iter()
                        .map(|s| s.next)
                        .collect(),
                )
            },
            |config| {
                let successors = self.successors(*config);
                (self.initial_bad && *config == self.initial)
                    || successors.iter().any(|s| s.bad)
                    || !must_progress(config, &successors)
            },
        )
        .map(|proof| proof.assuming(MOVED_BY_MOCKS_ONLY))
    }

    /// Steps left before the obligation closes, for every configuration from
    /// which it closes on every path.
    fn ranks(&self, states: &FxHashSet<Config>) -> FxHashMap<Config, usize> {
        let mut ranks: FxHashMap<Config, usize> = FxHashMap::default();
        for _ in 0..=states.len() {
            let before = ranks.len();
            for config in states.iter().filter(|c| c.monitor.open) {
                if ranks.contains_key(config) {
                    continue;
                }
                let rank = self
                    .successors(*config)
                    .iter()
                    .filter(|s| s.next.monitor.open)
                    .try_fold(0usize, |rank, s| Some(rank.max(ranks.get(&s.next)? + 1)));
                if let Some(rank) = rank {
                    ranks.insert(*config, rank);
                }
            }
            if ranks.len() == before {
                break;
            }
        }
        ranks
    }
}

fn reads_state(expr: &GuardExpr) -> bool {
    expr.fields().iter().any(super::guard::FieldPath::is_state)
}

fn shortest_loop(adjacency: &[Vec<(usize, Move)>], start: usize) -> Option<Vec<Move>> {
    let mut came_from: FxHashMap<usize, (usize, Move)> = FxHashMap::default();
    let mut queue = VecDeque::from([start]);
    while let Some(at) = queue.pop_front() {
        for (to, mv) in adjacency.get(at)? {
            if *to == start {
                let mut turn = vec![mv.clone()];
                let mut cursor = at;
                while cursor != start {
                    let (parent, mv) = came_from.get(&cursor)?;
                    turn.push(mv.clone());
                    cursor = *parent;
                }
                turn.reverse();
                return Some(turn);
            }
            if !came_from.contains_key(to) {
                came_from.insert(*to, (at, mv.clone()));
                queue.push_back(*to);
            }
        }
    }
    None
}

/// Tarjan's algorithm with an explicit stack.
fn strongly_connected(adjacency: &[Vec<usize>]) -> Vec<Vec<usize>> {
    #[derive(Clone, Copy, Default)]
    struct Mark {
        index: Option<usize>,
        low: usize,
        on_stack: bool,
    }
    let mut marks = vec![Mark::default(); adjacency.len()];
    let mut stack: Vec<usize> = Vec::new();
    let mut out = Vec::new();
    let mut counter = 0usize;
    for root in 0..adjacency.len() {
        if marks.get(root).is_none_or(|m| m.index.is_some()) {
            continue;
        }
        let mut calls = vec![(root, 0usize)];
        while let Some((at, edge)) = calls.pop() {
            if edge == 0
                && let Some(mark) = marks.get_mut(at)
            {
                *mark = Mark {
                    index: Some(counter),
                    low: counter,
                    on_stack: true,
                };
                counter += 1;
                stack.push(at);
            }
            if let Some(&to) = adjacency.get(at).and_then(|out| out.get(edge)) {
                calls.push((at, edge + 1));
                let seen = marks.get(to).copied().unwrap_or_default();
                if seen.index.is_none() {
                    calls.push((to, 0));
                } else if seen.on_stack
                    && let (Some(index), Some(mark)) = (seen.index, marks.get_mut(at))
                {
                    mark.low = mark.low.min(index);
                }
                continue;
            }
            let done = marks.get(at).copied().unwrap_or_default();
            if done.index == Some(done.low) {
                let mut component = Vec::new();
                while let Some(member) = stack.pop() {
                    if let Some(mark) = marks.get_mut(member) {
                        mark.on_stack = false;
                    }
                    component.push(member);
                    if member == at {
                        break;
                    }
                }
                out.push(component);
            }
            if let Some(&(parent, _)) = calls.last()
                && let Some(mark) = marks.get_mut(parent)
            {
                mark.low = mark.low.min(done.low);
            }
        }
    }
    out
}
