//! Checks that a running API behaves like the state machine its mocks follow.
//!
//! `ferrimock check` proves things about the machine. This closes the loop to
//! the implementation: [`check_conformance`] drives instances of the machine on
//! a live server and compares every answer, [`learn_machine`] goes the other
//! way and writes down the machine a server implements.
//!
//! What a clean run means is stated precisely in `suite`: a deterministic
//! server with at most `extra` states more than the model *is* the model, as
//! far as these requests can tell. Races, data rules and random walks look for
//! what lies outside that statement, and prove nothing when they find nothing.

mod binding;
mod learn;
mod model;
mod runner;
mod script;
mod suite;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::sync::Arc;
use std::time::Instant;

use ferrimock::config::{ConformanceConfig, DataRule, MockCollectionConfig};
use ferrimock::engine::MockRegistry;
use ferrimock::engine::chaos::SplitMix64;
use ferrimock::spec::infer::openapi::OperationTable;
use ferrimock::template::render_template;
use ferrimock::types::RequestContext;
use serde_json::{Map as JsonMap, Value as JsonValue};

pub use learn::{LearnedMachine, learn_machine};

use crate::differential::operations_from_tables;
use crate::report::{CheckOutcome, CheckReport};
use crate::tefsm::{TefsmModel, broken_by};
use crate::verdict::{
    CheckCategory, CheckConfig, CheckFinding, Counterexample, DiagnosticSeverity, FindingVerdict,
};
use binding::Binding;
use model::{Expect, Model};
use runner::{Act, Answer, Run, Runner};

/// How hard to look.
#[derive(Debug, Clone)]
pub struct ConformanceOptions {
    pub target_url: String,
    /// `Authorization` header sent with every request.
    pub auth: Option<String>,
    /// Only this machine, instead of every one that can be bound.
    pub machine: Option<String>,
    /// Hidden states beyond the model the complete suite has to rule out.
    pub extra_states: usize,
    /// Most tests in the complete suite; `extra_states` is lowered to fit.
    pub max_tests: usize,
    /// Times each pair of simultaneous events is tried in each state.
    pub race_rounds: usize,
    /// Long random walks, steered towards steps taken least so far.
    pub walks: usize,
    /// Steps per walk.
    pub walk_length: usize,
    /// Tests in flight at once.
    pub workers: usize,
    pub timeout_ms: u64,
    pub seed: u64,
}

impl Default for ConformanceOptions {
    fn default() -> Self {
        Self {
            target_url: String::new(),
            auth: None,
            machine: None,
            extra_states: 1,
            max_tests: 5_000,
            race_rounds: 5,
            walks: 50,
            walk_length: 25,
            workers: 8,
            timeout_ms: 5_000,
            seed: 0x5EED_CAFE,
        }
    }
}

/// Different deviations reported per machine before the rest is summed up.
const MAX_REPORTED: usize = 10;

fn finding(
    code: &str,
    rule: &str,
    severity: DiagnosticSeverity,
    verdict: FindingVerdict,
    subject: impl Into<String>,
    message: impl Into<String>,
) -> CheckFinding {
    CheckFinding {
        code: code.to_string(),
        rule: rule.to_string(),
        category: CheckCategory::Conformance,
        severity,
        verdict,
        subject: subject.into(),
        message: message.into(),
        location: None,
        fix_hint: None,
        counterexample: None,
    }
}

fn violated(
    code: &str,
    rule: &str,
    subject: impl Into<String>,
    message: impl Into<String>,
) -> CheckFinding {
    let (severity, verdict) = (DiagnosticSeverity::Error, FindingVerdict::Violated);
    finding(code, rule, severity, verdict, subject, message)
}

fn unchecked(rule: &str, subject: impl Into<String>, message: impl Into<String>) -> CheckFinding {
    let (severity, verdict) = (DiagnosticSeverity::Warning, FindingVerdict::Unchecked);
    finding("U100", rule, severity, verdict, subject, message)
}

/// The check itself did not happen, which must not look like success.
fn blocked(rule: &str, subject: impl Into<String>, message: impl Into<String>) -> CheckFinding {
    CheckFinding {
        severity: DiagnosticSeverity::Error,
        ..unchecked(rule, subject, message)
    }
}

fn config_of(configs: &[MockCollectionConfig], machine: &str) -> Option<ConformanceConfig> {
    configs
        .iter()
        .find_map(|c| c.conformance.get(machine).cloned())
}

/// Check the API at `options.target_url` against every machine that can be
/// bound to it.
pub async fn check_conformance(
    registry: &MockRegistry,
    configs: &[MockCollectionConfig],
    tables: &[Arc<OperationTable>],
    options: &ConformanceOptions,
    config: &CheckConfig,
) -> CheckReport {
    let start = Instant::now();
    let mut outcome = CheckOutcome::default();
    let model = TefsmModel::from_registry(registry, configs);
    let operations = operations_from_tables(tables);

    let declared: BTreeSet<&str> = configs
        .iter()
        .flat_map(|c| c.conformance.keys().map(String::as_str))
        .collect();
    let mut named = declared.clone();
    named.extend(options.machine.as_deref());
    for name in named
        .into_iter()
        .filter(|name| model.machine(name).is_none())
    {
        outcome.findings.push(violated(
            "V104",
            "invalid-conformance",
            name,
            format!("no machine `{name}` is declared under `machines:`"),
        ));
    }

    for machine in model.machines.iter().filter(|m| {
        !m.is_drawn
            && (declared.contains(m.name.as_str()) || options.machine.as_ref() == Some(&m.name))
    }) {
        outcome.findings.push(violated(
            "V104",
            "invalid-conformance",
            machine.name.as_str(),
            format!(
                "machine `{}` declares no transitions, so there is nothing to compare with",
                machine.name
            ),
        ));
    }

    let wanted: Vec<_> = model
        .machines
        .iter()
        .filter(|m| m.is_drawn && options.machine.as_ref().is_none_or(|only| *only == m.name))
        .collect();
    for machine in wanted {
        let own = config_of(configs, &machine.name);
        match Binding::of_machine(machine, own.as_ref(), &operations) {
            Ok(binding) if binding.events.is_empty() => outcome.findings.push(unchecked(
                "conformance-unbound",
                machine.name.as_str(),
                format!(
                    "no request is known for any event of `{0}`; list them under `conformance.{0}.events`",
                    machine.name
                ),
            )),
            Ok(binding) => {
                Session::new(&model, Model::new(machine, &binding), options, &mut outcome)
                    .run()
                    .await;
            }
            // Without a `conformance:` entry nobody claimed the API has it.
            Err(why) if own.is_none() && options.machine.is_none() => outcome.findings.push(
                unchecked("conformance-unbound", machine.name.as_str(), why),
            ),
            Err(why) => outcome.findings.push(violated(
                "V104",
                "invalid-conformance",
                machine.name.as_str(),
                why,
            )),
        }
    }
    if model.machines.is_empty() && outcome.findings.is_empty() {
        let mut found = blocked(
            "conformance-no-machine",
            "machines",
            "there is no state machine to compare the server with",
        );
        found.fix_hint = Some(
            "Describe the workflow under `machines:`, or let `ferrimock check learn` write down the one the server has. What an API description promises without a workflow is tested by `ferrimock check live URL api.yaml --sandbox --concurrency 8`.".to_string(),
        );
        outcome.findings.push(found);
    }
    outcome.elapsed_ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
    CheckReport::from_outcome(outcome, config)
}

/// A run that left the model.
#[derive(Clone)]
struct Deviation {
    word: Vec<Act>,
    /// Step that did.
    at: usize,
    /// State the model was in before it.
    state: usize,
    expected: String,
    seen: Answer,
    run: Run,
}

/// Find where `run` left `model`, if it did.
fn judge(model: &Model<'_>, word: &[Act], run: &Run) -> Option<Deviation> {
    // Without an instance the only answer is about the creation.
    if run.id.is_empty() {
        return None;
    }
    let mut tracker = model.track();
    for (at, (&act, seen)) in word.iter().zip(&run.answers).enumerate() {
        let expected = tracker.expect(act);
        if !expected.allows(seen) {
            return Some(Deviation {
                word: word.to_vec(),
                at,
                state: tracker.state(),
                expected: expected.say(),
                seen: seen.clone(),
                run: run.clone(),
            });
        }
        tracker.advance(act, seen);
    }
    None
}

struct Session<'a> {
    model: Model<'a>,
    machines: &'a TefsmModel,
    options: &'a ConformanceOptions,
    outcome: &'a mut CheckOutcome,
    /// Deviations already reported, by what went wrong where.
    known: BTreeSet<(usize, Act, String, Answer)>,
    suppressed: usize,
    broken_rules: BTreeSet<String>,
    checked_rules: BTreeSet<String>,
    unreadable_rules: BTreeMap<String, String>,
}

impl<'a> Session<'a> {
    fn new(
        machines: &'a TefsmModel,
        model: Model<'a>,
        options: &'a ConformanceOptions,
        outcome: &'a mut CheckOutcome,
    ) -> Self {
        Self {
            model,
            machines,
            options,
            outcome,
            known: BTreeSet::new(),
            suppressed: 0,
            broken_rules: BTreeSet::new(),
            checked_rules: BTreeSet::new(),
            unreadable_rules: BTreeMap::new(),
        }
    }

    fn name(&self) -> String {
        self.model.machine.name.clone()
    }

    async fn run(mut self) {
        let binding = self.model.binding;
        let Some(runner) = Runner::new(
            binding,
            &self.options.target_url,
            self.options.auth.as_deref(),
            self.options.timeout_ms,
            self.options.workers,
        ) else {
            let why = "the HTTP client could not be started";
            self.outcome
                .findings
                .push(blocked("conformance-unreachable", self.name(), why));
            return;
        };

        // One look before anything else: a wrong binding would otherwise show
        // up as thousands of deviations.
        let first = runner.run(&[Act::Observe], Some(&self.model)).await;
        if let Some(Answer::Broken(why)) = first.answers.first() {
            let last = first.log.last();
            let request = last.map_or_else(String::new, |x| {
                format!("{} {}", x.request.method, x.request.url)
            });
            self.outcome.findings.push(blocked(
                "conformance-unreachable",
                self.name(),
                format!("could not start and read an instance: {why} ({request})"),
            ));
            return;
        }

        let complete = self.run_suite(&runner).await;
        self.run_data_tests(&runner).await;
        self.run_walks(&runner).await;
        // Two orders of a pair can only explain a server that gets each of them
        // right on its own.
        let races = if self.known.is_empty() {
            self.run_races(&runner).await
        } else {
            0
        };
        self.conclude(&runner, complete, races);
    }

    async fn execute(&mut self, runner: &Runner<'_>, words: &[Vec<Act>]) -> usize {
        let model = &self.model;
        let runs = runner
            .each(words.len(), |at| async move {
                match words.get(at) {
                    Some(word) => runner.run(word, Some(model)).await,
                    None => Run::default(),
                }
            })
            .await;
        let mut ran = 0;
        for (word, run) in words.iter().zip(runs) {
            // An instance that could not be created says nothing.
            let Some(run) = run.filter(|r| !r.id.is_empty()) else {
                continue;
            };
            ran += 1;
            self.check_rules(word, &run);
            if let Some(deviation) = judge(&self.model, word, &run) {
                self.report(runner, deviation).await;
            }
        }
        ran
    }

    /// The complete suite. Returns the hidden states it rules out, when all of
    /// it ran.
    async fn run_suite(&mut self, runner: &Runner<'_>) -> Option<(usize, usize, usize)> {
        let (words, suite, states) = self
            .model
            .suite(self.options.extra_states, self.options.max_tests);
        let ran = self.execute(runner, &words).await;
        suite
            .extra
            .filter(|_| ran == words.len())
            .map(|extra| (extra, states, ran))
    }

    /// Every event with a read on either side, from every state: what data
    /// rules need, and the only place other bodies are tried one by one.
    async fn run_data_tests(&mut self, runner: &Runner<'_>) {
        let events = &self.model.binding.events;
        if self.model.binding.rules.is_empty() && events.iter().all(|e| e.vary.is_empty()) {
            return;
        }
        let mut words = Vec::new();
        for (_, way) in self.model.ways_in() {
            for (at, event) in events.iter().enumerate() {
                let bodies = (0..event.vary.len()).map(|body| Act::Vary(at, body));
                for act in std::iter::once(Act::Event(at)).chain(bodies) {
                    words.push([&way[..], &[Act::Observe, act, Act::Observe]].concat());
                }
            }
        }
        self.execute(runner, &words).await;
    }

    /// Random walks, each step leaning towards what was tried least from the
    /// state the model is in.
    async fn run_walks(&mut self, runner: &Runner<'_>) {
        let mut rng = SplitMix64::new(self.options.seed);
        let mut acts = self.model.acts.clone();
        for (at, event) in self.model.binding.events.iter().enumerate() {
            acts.extend((0..event.vary.len()).map(|body| Act::Vary(at, body)));
        }
        let mut taken: BTreeMap<(usize, Act, Act), u64> = BTreeMap::new();
        let words: Vec<Vec<Act>> = (0..self.options.walks)
            .map(|_| {
                let mut tracker = self.model.track();
                let mut last = Act::Observe;
                (0..self.options.walk_length)
                    .filter_map(|_| {
                        // Of two draws, the one seen less often after `last`.
                        let mut draw = || {
                            let n = u64::try_from(acts.len()).unwrap_or(1).max(1);
                            let at = usize::try_from(rng.next_u64() % n).unwrap_or(0);
                            acts.get(at).copied()
                        };
                        let (a, b) = (draw()?, draw()?);
                        let state = tracker.state();
                        let count = |act| taken.get(&(state, last, act)).copied().unwrap_or(0);
                        let act = if count(b) < count(a) { b } else { a };
                        *taken.entry((state, last, act)).or_default() += 1;
                        let answer = match tracker.expect(act) {
                            Expect::Exactly(answer) => answer,
                            Expect::Either => Answer::Accepted,
                        };
                        tracker.advance(act, &answer);
                        last = act;
                        Some(act)
                    })
                    .collect()
            })
            .collect();
        self.execute(runner, &words).await;
    }

    /// Every pair of events at the same time, from every state. Whatever the
    /// server answers has to be what one order or the other would give.
    async fn run_races(&mut self, runner: &Runner<'_>) -> usize {
        if self.options.race_rounds == 0 {
            return 0;
        }
        let events: Vec<Act> = (0..self.model.binding.events.len())
            .map(Act::Event)
            .collect();
        let mut tries: Vec<(usize, Vec<Act>, [Act; 2])> = Vec::new();
        for (state, way) in self.model.ways_in() {
            for (at, &a) in events.iter().enumerate() {
                for &b in events.get(at..).unwrap_or(&[]) {
                    // Two events nobody accepts here cannot interfere.
                    if self
                        .serial(&way, [a, b])
                        .iter()
                        .all(|(x, y, _)| *x == Answer::Refused && *y == Answer::Refused)
                    {
                        continue;
                    }
                    for _ in 0..self.options.race_rounds {
                        tries.push((state, way.clone(), [a, b]));
                    }
                }
            }
        }
        let tries_ref = &tries;
        let results = runner
            .each(tries.len(), |at| async move {
                let (_, way, pair) = tries_ref.get(at)?;
                runner.race(way, *pair).await
            })
            .await;
        let mut ran = 0;
        let mut reported = BTreeSet::new();
        for ((state, way, pair), result) in tries.iter().zip(results) {
            let Some(([a, b, end], run)) = result.flatten() else {
                continue;
            };
            ran += 1;
            let explained = self
                .serial(way, *pair)
                .iter()
                .any(|(x, y, z)| *x == a && *y == b && z.allows(&end));
            if explained || !reported.insert((*state, *pair)) {
                continue;
            }
            let [first, second] = pair.map(|act| self.model.label(act));
            let from = self.model.machine.state_name(*state);
            let mut found = violated(
                "V101",
                "conformance-race",
                format!("{}: {first} + {second}", self.name()),
                format!(
                    "from `{from}`, `{first}` and `{second}` sent at the same time were {} and {}, ending in {}; no order of the two gives that",
                    a.say(),
                    b.say(),
                    end.say()
                ),
            );
            found.fix_hint = Some(
                "Make the state check and the update one atomic step, for example `UPDATE ... WHERE status = ...`, or lock the row.".to_string(),
            );
            let mut word = way.clone();
            word.extend([pair[0], pair[1], Act::Observe]);
            found.counterexample = Some(self.counterexample(&word, &run, Some(way.len()), true));
            self.outcome.findings.push(found);
        }
        ran
    }

    /// What the two orders of `pair` would answer: first, second, state after.
    fn serial(&self, way: &[Act], pair: [Act; 2]) -> [(Answer, Answer, Answer); 2] {
        let play = |a: Act, b: Act| {
            let mut tracker = self.model.track();
            let mut answers = Vec::new();
            for &act in way.iter().chain(&[a, b, Act::Observe]) {
                let Expect::Exactly(answer) = tracker.expect(act) else {
                    continue;
                };
                tracker.advance(act, &answer);
                answers.push(answer);
            }
            let end = answers.pop().unwrap_or(Answer::Waited);
            let second = answers.pop().unwrap_or(Answer::Waited);
            let first = answers.pop().unwrap_or(Answer::Waited);
            (first, second, end)
        };
        let forwards = play(pair[0], pair[1]);
        let (b, a, end) = play(pair[1], pair[0]);
        [forwards, (a, b, end)]
    }

    /// Confirm, shorten and report a deviation.
    async fn report(&mut self, runner: &Runner<'_>, deviation: Deviation) {
        let key = |d: &Deviation| {
            let act = match d.word.get(d.at).copied() {
                Some(Act::Vary(event, _)) => Act::Event(event),
                act => act.unwrap_or(Act::Observe),
            };
            (d.state, act, d.expected.clone(), d.seen.clone())
        };
        if self.known.contains(&key(&deviation)) {
            return;
        }
        if self.known.len() >= MAX_REPORTED {
            self.suppressed += 1;
            return;
        }
        let word = deviation.word.get(..=deviation.at).unwrap_or(&[]).to_vec();
        let again = runner.run(&word, Some(&self.model)).await;
        let Some(mut shortest) = judge(&self.model, &word, &again) else {
            self.known.insert(key(&deviation));
            let mut found = unchecked(
                "conformance-nondeterministic",
                self.name(),
                format!(
                    "`{}` was answered {} once and as expected the next time; the complete suite assumes that the same requests get the same answers{}",
                    self.say_word(&word),
                    deviation.seen.say(),
                    runner.sharing_hint()
                ),
            );
            found.counterexample = Some(self.counterexample(&word, &deviation.run, None, false));
            self.outcome.findings.push(found);
            return;
        };
        // Drop steps as long as something still goes wrong at the end.
        let mut at = 0;
        while at + 1 < shortest.word.len() {
            let mut shorter = shortest.word.clone();
            shorter.remove(at);
            let run = runner.run(&shorter, Some(&self.model)).await;
            match judge(&self.model, &shorter, &run) {
                Some(found) if found.at + 1 == shorter.len() => shortest = found,
                _ => at += 1,
            }
        }
        self.known.insert(key(&deviation));
        if !self.known.insert(key(&shortest)) && key(&shortest) != key(&deviation) {
            return;
        }
        let found = self.describe(runner, &shortest).await;
        self.outcome.findings.push(found);
    }

    fn say_word(&self, word: &[Act]) -> String {
        word.iter()
            .map(|&act| self.model.label(act))
            .collect::<Vec<_>>()
            .join(", ")
    }

    async fn describe(&self, runner: &Runner<'_>, deviation: &Deviation) -> CheckFinding {
        let act = deviation
            .word
            .get(deviation.at)
            .copied()
            .unwrap_or(Act::Observe);
        let state = self.model.machine.state_name(deviation.state);
        let label = self.model.label(act);
        let before = deviation.word.get(..deviation.at).unwrap_or(&[]);
        let after = if before.is_empty() {
            "on a fresh instance".to_string()
        } else {
            format!("after `{}`", self.say_word(before))
        };
        let status = deviation.run.log.last().map_or(0, |x| x.status);
        let what = match (&deviation.seen, act) {
            (Answer::Broken(why), _) => format!("`{label}` failed with {why}"),
            (seen, Act::Observe) => format!("the instance is in {}", seen.say()),
            (seen, _) => format!("`{label}` was {} (HTTP {status})", seen.say()),
        };
        let mut message = format!(
            "{after}, {what}, but the model is in `{state}` and expects {}",
            deviation.expected
        );
        let broken = self.broken_invariants(runner, &deviation.word).await;
        if !broken.is_empty() {
            let _ = write!(message, "; this breaks {}", broken.join(", "));
        }
        let (code, rule) = match &deviation.seen {
            Answer::Broken(_) if status >= 500 => ("V103", "conformance-server-error"),
            _ => ("V100", "conformance-deviation"),
        };
        let mut found = violated(code, rule, format!("{}: {label}", self.name()), message);
        found.fix_hint = Some(format!(
            "Decide which side is right: fix the server, or change machine `{}` if this is intended.",
            self.name()
        ));
        found.counterexample =
            Some(self.counterexample(&deviation.word, &deviation.run, None, true));
        found
    }

    /// Invariants the server's own behaviour breaks on `word`, read off by
    /// looking at the instance after every step.
    async fn broken_invariants(&self, runner: &Runner<'_>, word: &[Act]) -> Vec<String> {
        let mut watched = vec![Act::Observe];
        for &act in word.iter().filter(|a| **a != Act::Observe) {
            watched.extend([act, Act::Observe]);
        }
        let run = runner.run(&watched, None).await;
        let mut trace: Vec<(Option<String>, usize)> = Vec::new();
        let mut event = None;
        for (&act, answer) in watched.iter().zip(&run.answers) {
            match (act, answer) {
                (Act::Event(at) | Act::Vary(at, _), Answer::Accepted) => {
                    event = self.model.binding.events.get(at).map(|e| e.event.clone());
                }
                (Act::Observe, Answer::State(names)) => {
                    let state = self.model.machine.states.iter().position(|s| {
                        let own = self.model.binding.server_names(&s.name);
                        names.iter().any(|n| own.contains(n))
                    });
                    let Some(state) = state else {
                        break;
                    };
                    if trace.is_empty() || event.is_some() {
                        trace.push((event.take(), state));
                    }
                }
                _ => {}
            }
        }
        broken_by(self.machines, self.model.machine, &trace)
            .into_iter()
            .map(|id| format!("invariant `{id}`"))
            .collect()
    }

    fn counterexample(
        &self,
        word: &[Act],
        run: &Run,
        together: Option<usize>,
        confirmed: bool,
    ) -> Counterexample {
        script::counterexample(
            &self.model,
            &self.options.target_url,
            word,
            run,
            together,
            confirmed,
        )
    }

    /// Evaluate `rules:` wherever an accepted event sits between two reads.
    fn check_rules(&mut self, word: &[Act], run: &Run) {
        let binding = self.model.binding;
        if binding.rules.is_empty() {
            return;
        }
        let steps: Vec<_> = word
            .iter()
            .zip(&run.answers)
            .zip(run.log.iter().skip(1))
            .map(|((act, answer), exchange)| (*act, answer, exchange))
            .collect();
        for (at, window) in steps.windows(3).enumerate() {
            let [
                (Act::Observe, Answer::State(_), before),
                (event, Answer::Accepted, fired),
                (Act::Observe, Answer::State(state), after),
            ] = window
            else {
                continue;
            };
            let (Act::Event(index) | Act::Vary(index, _)) = event else {
                continue;
            };
            let Some(bound) = binding.events.get(*index) else {
                continue;
            };
            let body = |text: Option<&str>| {
                text.and_then(|t| serde_json::from_str(t).ok())
                    .unwrap_or(JsonValue::Null)
            };
            let json = |value: &Option<JsonValue>| value.clone().unwrap_or(JsonValue::Null);
            let scope = JsonMap::from_iter([
                ("created".to_string(), run.created()),
                ("request".to_string(), body(fired.request.body.as_deref())),
                ("response".to_string(), json(&fired.json)),
                ("before".to_string(), json(&before.json)),
                ("after".to_string(), json(&after.json)),
                ("event".to_string(), bound.event.as_str().into()),
                ("state".to_string(), state.first().cloned().into()),
            ]);
            for rule in &binding.rules {
                if !(rule.on.is_empty() || rule.on.contains(&bound.event))
                    || self.broken_rules.contains(&rule.id)
                {
                    continue;
                }
                match holds(rule, &scope) {
                    Ok(true) => {
                        self.checked_rules.insert(rule.id.clone());
                    }
                    Ok(false) => {
                        self.broken_rules.insert(rule.id.clone());
                        let steps = word.get(..at + 3).unwrap_or(word);
                        let mut found = violated(
                            "V102",
                            "conformance-data-rule",
                            format!("{}: {}", self.name(), rule.id),
                            format!(
                                "rule `{}` does not hold after `{}`: `{}` with request {}, before {}, after {}",
                                rule.id,
                                self.say_word(steps),
                                rule.that,
                                scope.get("request").unwrap_or(&JsonValue::Null),
                                scope.get("before").unwrap_or(&JsonValue::Null),
                                scope.get("after").unwrap_or(&JsonValue::Null),
                            ),
                        );
                        found.counterexample = Some(self.counterexample(steps, run, None, true));
                        self.outcome.findings.push(found);
                    }
                    Err(why) => {
                        self.unreadable_rules.entry(rule.id.clone()).or_insert(why);
                    }
                }
            }
        }
    }

    fn conclude(self, runner: &Runner<'_>, complete: Option<(usize, usize, usize)>, races: usize) {
        let name = self.name();
        let binding = self.model.binding;
        let findings = &mut self.outcome.findings;
        let clean = self.known.is_empty();
        if self.suppressed > 0 {
            findings.push(finding(
                "V100",
                "conformance-deviation",
                DiagnosticSeverity::Error,
                FindingVerdict::Violated,
                name.as_str(),
                format!(
                    "{} more tests deviated; fix the ones above and run again",
                    self.suppressed
                ),
            ));
        }
        for rule in &binding.rules {
            if self.checked_rules.contains(&rule.id) || self.broken_rules.contains(&rule.id) {
                continue;
            }
            let why = self
                .unreadable_rules
                .get(&rule.id)
                .map_or("no event it applies to was accepted", String::as_str);
            findings.push(unchecked(
                "conformance-rule-unchecked",
                format!("{name}: {}", rule.id),
                format!("rule `{}` was never evaluated: {why}", rule.id),
            ));
        }
        self.outcome.sampled_ok_count += self.checked_rules.difference(&self.broken_rules).count();
        if !binding.unbound.is_empty() {
            findings.push(unchecked(
                "conformance-event-unbound",
                name.as_str(),
                format!(
                    "no request is known for {}; the result says nothing about them. Add them under `conformance.{name}.events`",
                    list(&binding.unbound)
                ),
            ));
        }
        if self.model.has_untested_timers() {
            findings.push(unchecked(
                "conformance-timers",
                name.as_str(),
                format!(
                    "machine `{name}` has `after:` timers and the server's clock cannot be moved; bind `conformance.{name}.clock`, or the timed moves stay untested"
                ),
            ));
        }
        let leaked = runner.leaked();
        if !leaked.is_empty() {
            let why = if binding.delete.is_some() {
                "could not be deleted"
            } else {
                "were left behind, because no `delete:` is known"
            };
            let few: Vec<String> = leaked.iter().take(5).cloned().collect();
            findings.push(finding(
                "U100",
                "conformance-leftovers",
                DiagnosticSeverity::Info,
                FindingVerdict::Unchecked,
                name.as_str(),
                format!(
                    "{} test instances {why}, among them {}",
                    leaked.len(),
                    list(&few)
                ),
            ));
        }
        if runner.gave_up() {
            findings.push(blocked(
                "conformance-aborted",
                name.as_str(),
                "the server stopped creating instances, so the rest was skipped",
            ));
        }
        if races > 0 && !findings.iter().any(|f| f.code == "V101") {
            self.outcome.sampled_ok_count += 1;
        }
        if !clean {
            findings.push(finding(
                "U100",
                "conformance-races-skipped",
                DiagnosticSeverity::Info,
                FindingVerdict::Unchecked,
                name.as_str(),
                "simultaneous requests were not tried, because the server already deviates one request at a time",
            ));
            return;
        }
        match complete {
            Some((extra, states, tests)) => {
                self.outcome.bounded_ok_count += 1;
                let bound = states + extra;
                let lowered = if extra < self.options.extra_states {
                    format!(
                        ". Ruling out {} hidden states takes more than --max-tests {} allows",
                        self.options.extra_states, self.options.max_tests
                    )
                } else {
                    String::new()
                };
                findings.push(finding(
                    "V105",
                    "conformance-complete",
                    DiagnosticSeverity::Info,
                    FindingVerdict::BoundedOk,
                    name.as_str(),
                    format!(
                        "all {tests} tests of a complete suite passed ({} requests on {} instances). If the server answers the same requests the same way and has at most {bound} states per instance ({states} in the model, {extra} hidden), it behaves exactly like machine `{name}` for these requests{lowered}",
                        runner.requests.load(std::sync::atomic::Ordering::Relaxed),
                        runner.instances.load(std::sync::atomic::Ordering::Relaxed),
                    ),
                ));
            }
            None => findings.push(unchecked(
                "conformance-incomplete",
                name.as_str(),
                format!(
                    "the complete suite did not run in full (limit {} tests); what ran found no deviation",
                    self.options.max_tests
                ),
            )),
        }
    }
}

fn list(names: &[String]) -> String {
    names
        .iter()
        .map(|n| format!("`{n}`"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Evaluate a rule on the engine's own Tera.
fn holds(rule: &DataRule, scope: &JsonMap<String, JsonValue>) -> Result<bool, String> {
    let mut context = RequestContext::new();
    context.vars = Some(scope.clone());
    let mut template = String::new();
    for name in scope.keys() {
        let _ = write!(template, "{{% set {name} = vars.{name} %}}");
    }
    let _ = write!(
        template,
        "{{% if {} %}}true{{% else %}}false{{% endif %}}",
        rule.that
    );
    match render_template(&template, &context) {
        Ok(text) => Ok(text.trim() == "true"),
        Err(e) => {
            let text = e.to_string();
            let line = text
                .lines()
                .find(|l| l.contains("error"))
                .or_else(|| text.lines().next());
            Err(format!(
                "`{}` cannot be evaluated: {}",
                rule.that,
                line.unwrap_or("").trim()
            ))
        }
    }
}
