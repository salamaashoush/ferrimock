//! Infers the state machine an API implements by talking to it.
//!
//! Angluin's L* for Mealy machines (Angluin 1987, Shahbaz and Groz 2009). The
//! question "is this the machine?" is answered with the same complete suite
//! that conformance checking uses, so the result carries the same guarantee:
//! exact, if the server is deterministic and has at most `extra_states` states
//! more than were found.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::Arc;

use ferrimock::config::MockCollectionConfig;
use ferrimock::spec::infer::openapi::OperationTable;

use super::binding::Binding;
use super::runner::{Act, Answer, Run, Runner};
use super::suite::{Letter, Reference};
use super::{ConformanceOptions, config_of};
use crate::differential::operations_from_tables;

/// Rounds of finding out that a guess was wrong before giving up.
const MAX_ROUNDS: usize = 32;
const MAX_STATES: usize = 64;

/// A machine read off a running server.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LearnedMachine {
    pub name: String,
    /// `machines:` and `conformance:`, ready to be saved and checked again.
    pub yaml: String,
    pub states: usize,
    pub transitions: usize,
    /// Hidden states the final suite ruled out.
    pub extra_states: Option<usize>,
    pub requests: u64,
    pub tests: usize,
    /// Things worth knowing before trusting the result.
    pub notes: Vec<String>,
}

/// Learn the machine called `options.machine` from the API at
/// `options.target_url`.
pub async fn learn_machine(
    configs: &[MockCollectionConfig],
    tables: &[Arc<OperationTable>],
    options: &ConformanceOptions,
) -> Result<LearnedMachine, String> {
    let operations = operations_from_tables(tables);
    let declared: Vec<&String> = configs.iter().flat_map(|c| c.conformance.keys()).collect();
    let name = match (&options.machine, declared.as_slice()) {
        (Some(name), _) => name.clone(),
        (None, [only]) => (*only).clone(),
        _ => return Err("name the machine to learn".to_string()),
    };
    let config = config_of(configs, &name);
    let binding = Binding::of_unknown(&name, config.as_ref(), &operations)?;
    let runner = Runner::new(
        &binding,
        &options.target_url,
        options.auth.as_deref(),
        options.timeout_ms,
        options.workers,
    )
    .ok_or("the HTTP client could not be started")?;

    let mut learner = Learner {
        acts: std::iter::once(Act::Observe)
            .chain((0..binding.events.len()).map(Act::Event))
            .collect(),
        runner: &runner,
        known: BTreeMap::new(),
        tests: 0,
    };
    let (machine, extra) = learner.learn(options).await?;
    if machine.states() < 2 {
        return Err(
            "only one state was found: no event changed what the API answers. Check that the requests of the events are right and that `observe` reads the state"
                .to_string(),
        );
    }
    let mut notes = Vec::new();
    let yaml = write_yaml(&binding, &machine, &mut notes);
    let leaked = runner.leaked().len();
    if leaked > 0 {
        notes.push(format!("{leaked} test instances were left on the server"));
    }
    Ok(LearnedMachine {
        name,
        yaml,
        states: machine.states(),
        transitions: transitions(&machine).count(),
        extra_states: extra,
        requests: runner.requests.load(std::sync::atomic::Ordering::Relaxed),
        tests: learner.tests,
        notes,
    })
}

struct Learner<'a> {
    runner: &'a Runner<'a>,
    acts: Vec<Act>,
    /// Answers to every word asked so far, and to its prefixes.
    known: BTreeMap<Vec<Letter>, Answer>,
    tests: usize,
}

impl Learner<'_> {
    async fn learn(
        &mut self,
        options: &ConformanceOptions,
    ) -> Result<(Reference<Answer>, Option<usize>), String> {
        let letters = self.acts.len();
        let mut states: Vec<Vec<Letter>> = vec![Vec::new()];
        let mut suffixes: Vec<Vec<Letter>> = (0..letters).map(|l| vec![l]).collect();
        for _ in 0..MAX_ROUNDS {
            let guess = self.close(&mut states, &suffixes).await?;
            let minimal = guess.minimized();
            let suite = minimal.suite(options.extra_states, options.max_tests);
            self.ask(&suite.words).await?;
            let refuted = suite.words.iter().find_map(|word| {
                let expected = minimal.run(word).1;
                let wrong = (0..word.len()).find(|&at| {
                    self.known.get(word.get(..=at).unwrap_or(&[])) != expected.get(at)
                })?;
                word.get(..=wrong).map(<[Letter]>::to_vec)
            });
            let Some(word) = refuted else {
                return Ok((minimal, suite.extra));
            };
            // Every suffix of a counterexample tells some pair of states apart.
            for from in 0..word.len() {
                let suffix = word.get(from..).unwrap_or(&[]).to_vec();
                if !suffixes.contains(&suffix) {
                    suffixes.push(suffix);
                }
            }
        }
        Err(format!("no machine was found within {MAX_ROUNDS} attempts"))
    }

    /// Extend `states` until every step leads to one of them, and read the
    /// machine off the table.
    async fn close(
        &mut self,
        states: &mut Vec<Vec<Letter>>,
        suffixes: &[Vec<Letter>],
    ) -> Result<Reference<Answer>, String> {
        loop {
            let rows: Vec<Vec<Letter>> = states
                .iter()
                .flat_map(|s| {
                    let steps = (0..self.acts.len()).map(move |l| [&s[..], &[l]].concat());
                    std::iter::once(s.clone()).chain(steps)
                })
                .collect();
            let words: Vec<Vec<Letter>> = rows
                .iter()
                .flat_map(|row| suffixes.iter().map(move |s| [&row[..], s].concat()))
                .collect();
            self.ask(&words).await?;
            let signature = |row: &[Letter]| -> Vec<Vec<Option<&Answer>>> {
                suffixes
                    .iter()
                    .map(|suffix| {
                        let word = [row, suffix].concat();
                        (row.len() + 1..=word.len())
                            .map(|end| self.known.get(word.get(..end).unwrap_or(&[])))
                            .collect()
                    })
                    .collect()
            };
            let known: Vec<_> = states.iter().map(|s| signature(s)).collect();
            let missing = rows.iter().find(|row| !known.contains(&signature(row)));
            if let Some(row) = missing {
                states.push(row.clone());
                if states.len() > MAX_STATES {
                    return Err(format!(
                        "more than {MAX_STATES} states were found; an event probably changes something that keeps counting, such as a version or a balance shown as the state"
                    ));
                }
                continue;
            }
            let mut machine = Reference::default();
            for state in &*states {
                let (mut next, mut output) = (Vec::new(), Vec::new());
                for letter in 0..self.acts.len() {
                    let word = [&state[..], &[letter]].concat();
                    let row = signature(&word);
                    next.push(known.iter().position(|k| *k == row).unwrap_or(0));
                    output.push(
                        self.known
                            .get(&word)
                            .cloned()
                            .ok_or("an answer went missing")?,
                    );
                }
                machine.next.push(next);
                machine.output.push(output);
            }
            return Ok(machine);
        }
    }

    fn label(&self, act: Act) -> String {
        match act {
            Act::Event(at) | Act::Vary(at, _) => self
                .runner
                .binding
                .events
                .get(at)
                .map_or_else(String::new, |e| e.event.clone()),
            Act::Observe | Act::Wait(_) => "read".to_string(),
        }
    }

    /// Put `words` to the server, unless their answers are known.
    async fn ask(&mut self, words: &[Vec<Letter>]) -> Result<(), String> {
        let mut open: Vec<&Vec<Letter>> = words
            .iter()
            .filter(|w| !w.is_empty() && !self.known.contains_key(*w))
            .collect();
        open.sort();
        open.dedup();
        let open: Vec<Vec<Act>> = open
            .iter()
            .enumerate()
            .filter(|(at, word)| !open.get(at + 1).is_some_and(|next| next.starts_with(word)))
            .map(|(_, word)| {
                word.iter()
                    .filter_map(|&l| self.acts.get(l).copied())
                    .collect()
            })
            .collect();
        self.tests += open.len();
        let runner = self.runner;
        let open_ref = &open;
        let runs = runner
            .each(open.len(), |at| async move {
                match open_ref.get(at) {
                    Some(word) => runner.run(word, None).await,
                    None => Run::default(),
                }
            })
            .await;
        for (word, run) in open.iter().zip(runs) {
            let run = run.ok_or("the server stopped creating instances")?;
            if run.id.is_empty() {
                let why = run.answers.first().map_or_else(String::new, Answer::say);
                return Err(format!("an instance could not be created: {why}"));
            }
            let mut prefix: Vec<Letter> = Vec::new();
            for (at, (act, answer)) in word.iter().zip(run.answers).enumerate() {
                let steps = || {
                    let said: Vec<String> = word
                        .iter()
                        .take(at + 1)
                        .map(|act| self.label(*act))
                        .collect();
                    said.join(", ")
                };
                if let Answer::Broken(why) = &answer {
                    return Err(format!(
                        "`{}` ended in {why}, which no state machine can describe; fix that, or leave the event out",
                        steps()
                    ));
                }
                prefix.extend(self.acts.iter().position(|a| a == act));
                match self.known.get(&prefix) {
                    Some(before) if *before != answer => {
                        return Err(format!(
                            "the server is not deterministic: `{}` ended {} once and {} another time{}",
                            steps(),
                            before.say(),
                            answer.say(),
                            runner.sharing_hint()
                        ));
                    }
                    Some(_) => {}
                    None => {
                        self.known.insert(prefix.clone(), answer);
                    }
                }
            }
        }
        Ok(())
    }
}

/// Accepted events: from, letter, to.
fn transitions(machine: &Reference<Answer>) -> impl Iterator<Item = (usize, Letter, usize)> + '_ {
    (0..machine.states()).flat_map(move |state| {
        (1..machine.letters()).filter_map(move |letter| {
            let (next, answer) = machine.step(state, letter)?;
            (*answer == Answer::Accepted).then_some((state, letter, next))
        })
    })
}

fn write_yaml(binding: &Binding, machine: &Reference<Answer>, notes: &mut Vec<String>) -> String {
    // The server's name of each state, made unique where it hides something.
    let shown: Vec<String> = (0..machine.states())
        .map(|state| match machine.step(state, 0) {
            Some((_, Answer::State(names))) => names.first().cloned().unwrap_or_default(),
            _ => format!("state_{state}"),
        })
        .collect();
    let names: Vec<String> = shown
        .iter()
        .enumerate()
        .map(|(at, name)| {
            let earlier = shown.iter().take(at).filter(|n| *n == name).count();
            if earlier == 0 {
                name.clone()
            } else {
                format!("{name}_{}", earlier + 1)
            }
        })
        .collect();
    let hidden: Vec<(&String, &String)> =
        names.iter().zip(&shown).filter(|(a, b)| a != b).collect();
    for (name, shown) in &hidden {
        notes.push(format!(
            "`{name}` is a hidden state: the API shows `{shown}`, but reacts differently from the other `{shown}`"
        ));
    }

    for state in 0..machine.states() {
        for letter in 0..machine.letters() {
            let Some((next, answer)) = machine.step(state, letter) else {
                continue;
            };
            if next == state || *answer == Answer::Accepted {
                continue;
            }
            let (Some(from), Some(to)) = (names.get(state), names.get(next)) else {
                continue;
            };
            let what = match letter.checked_sub(1).and_then(|at| binding.events.get(at)) {
                Some(event) => format!("a refused `{}`", event.event),
                None => "reading the instance".to_string(),
            };
            notes.push(format!(
                "{what} moves `{from}` to `{to}`. The machine below leaves that out, because it should not happen, and `check conform` will report it"
            ));
        }
    }

    let text = |value: &str| serde_json::Value::from(value).to_string();
    let mut out = String::from("machines:\n");
    let _ = writeln!(out, "  {}:", binding.name);
    out.push_str("    states:\n");
    for (state, name) in names.iter().enumerate() {
        let edges: Vec<String> = transitions(machine)
            .filter(|(from, _, _)| *from == state)
            .filter_map(|(_, letter, to)| {
                let event = &binding.events.get(letter - 1)?.event;
                Some(format!("{}: {}", text(event), text(names.get(to)?)))
            })
            .collect();
        if edges.is_empty() {
            let _ = writeln!(out, "      - {{ name: {} }}", text(name));
        } else {
            let _ = writeln!(
                out,
                "      - {{ name: {}, on: {{ {} }} }}",
                text(name),
                edges.join(", ")
            );
        }
    }

    let _ = writeln!(out, "\nconformance:\n  {}:", binding.name);
    let request = |t: &super::binding::Template| {
        let json = t
            .json
            .as_ref()
            .map_or_else(String::new, |j| format!(", json: {j}"));
        let headers: Vec<String> = t
            .headers
            .iter()
            .map(|(name, value)| format!("{}: {}", text(name), text(value)))
            .collect();
        let headers = if headers.is_empty() {
            String::new()
        } else {
            format!(", headers: {{ {} }}", headers.join(", "))
        };
        format!(
            "request: {}{json}{headers}",
            text(&format!("{} {}", t.method, t.path))
        )
    };
    let option = |name: &str, value: Option<&str>| {
        value.map_or_else(String::new, |v| format!(", {name}: {}", text(v)))
    };
    let id = option("id", binding.id_at.as_deref());
    let _ = writeln!(out, "    create: {{ {}{id} }}", request(&binding.create));
    let state = option("state", binding.state_at.as_deref());
    let aliases: Vec<String> = hidden
        .iter()
        .map(|(name, shown)| format!("{}: {}", text(name), text(shown)))
        .collect();
    let aliases = if aliases.is_empty() {
        String::new()
    } else {
        format!(", states: {{ {} }}", aliases.join(", "))
    };
    let _ = writeln!(
        out,
        "    observe: {{ {}{state}{aliases} }}",
        request(&binding.observe)
    );
    if !binding.refusal.is_empty() {
        let _ = writeln!(out, "    refusal: {:?}", binding.refusal);
    }
    if binding.settle_ms > 0 {
        let _ = writeln!(out, "    settle: {}ms", binding.settle_ms);
    }
    out.push_str("    events:\n");
    for (at, event) in binding.events.iter().enumerate() {
        if !transitions(machine).any(|(_, letter, _)| letter == at + 1) {
            notes.push(format!(
                "`{}` was refused in every state, so the machine does not have it. Check that its request is right",
                event.event
            ));
            continue;
        }
        let _ = writeln!(
            out,
            "      {}: {{ {} }}",
            text(&event.event),
            request(&event.request)
        );
    }
    if let Some(delete) = &binding.delete {
        let _ = writeln!(out, "    delete: {{ {} }}", request(delete));
    }
    out
}
