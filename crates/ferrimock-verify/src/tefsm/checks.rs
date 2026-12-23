//! What is checked about every machine without anyone writing an invariant.

use std::collections::{BTreeMap, BTreeSet};

use ferrimock::config::invariants::InvariantConfig;
use rustc_hash::FxHashSet;

use super::TefsmOutput;
use super::guard::{GuardOracle, GuardStatus, witness_context};
use super::model::{BranchRoute, CompiledMachine, EventSource};
use super::property::Property;
use super::replay::{Lab, Move, counterexample};
use super::system::{Decision, Limits, System, Violation};
use crate::evidence::Proof;
use crate::verdict::{
    CheckCategory, CheckFinding, ConcreteRequest, DiagnosticSeverity, FindingVerdict,
};

pub(super) fn finding(
    code: &str,
    rule: &str,
    category: CheckCategory,
    severity: DiagnosticSeverity,
    verdict: FindingVerdict,
    subject: String,
    message: String,
) -> CheckFinding {
    CheckFinding {
        code: code.to_string(),
        rule: rule.to_string(),
        category,
        severity,
        verdict,
        subject,
        message,
        location: None,
        fix_hint: None,
        counterexample: None,
    }
}

fn machine_violation(
    code: &str,
    rule: &str,
    severity: DiagnosticSeverity,
    subject: String,
    message: String,
    hint: String,
) -> CheckFinding {
    CheckFinding {
        fix_hint: Some(hint),
        ..finding(
            code,
            rule,
            CheckCategory::Machine,
            severity,
            FindingVerdict::Violated,
            subject,
            message,
        )
    }
}

fn unchecked(rule: &str, subject: String, message: String) -> CheckFinding {
    finding(
        "U030",
        rule,
        CheckCategory::Machine,
        DiagnosticSeverity::Info,
        FindingVerdict::Unchecked,
        subject,
        message,
    )
}

/// What is known about one state of a machine.
enum Reach {
    /// The runtime was driven there.
    Reached(Box<Violation>),
    Unreachable,
    Undecided(String),
}

/// Reachability of every state of one machine, decided once and shared by the
/// checks that need it.
pub(super) struct Survey<'a> {
    machine: &'a CompiledMachine,
    system: System<'a>,
    reach: Vec<Reach>,
}

impl<'a> Survey<'a> {
    pub(super) fn of(machine: &'a CompiledMachine, lab: &mut Lab) -> Self {
        let reach = (0..machine.states.len())
            .map(|state| {
                let system = System::new(machine, Property::never_in(state));
                match system.decide(lab, Limits::unbounded()) {
                    Decision::Violated(trace) => Reach::Reached(trace),
                    Decision::Proved(states) => system
                        .prove(CheckCategory::Machine, "", String::new(), &states)
                        .map_or_else(
                            || Reach::Undecided("the closed set did not check".to_string()),
                            |_| Reach::Unreachable,
                        ),
                    Decision::Undecided(reason) => Reach::Undecided(reason),
                    Decision::Bounded { .. } | Decision::Vacuous | Decision::NeedsClient(_) => {
                        Reach::Undecided("the search did not finish".to_string())
                    }
                }
            })
            .collect();
        Self {
            machine,
            system: System::new(machine, Property::explore()),
            reach,
        }
    }

    fn trace_to(&self, state: usize) -> Option<&Violation> {
        match self.reach.get(state)? {
            Reach::Reached(violation) => Some(violation),
            _ => None,
        }
    }

    fn subject(&self, state: usize) -> String {
        format!("{}.{}", self.machine.name, self.machine.state_name(state))
    }
}

pub(super) fn check_guards(machine: &CompiledMachine, output: &mut TefsmOutput) {
    for (name, guard) in &machine.guards {
        let subject = format!("{}.{name}", machine.name);
        let source = guard
            .source
            .as_deref()
            .map_or_else(String::new, |e| format!(" (`{e}`)"));
        match &guard.status {
            GuardStatus::Unsatisfiable { detail } => {
                let blocked: Vec<String> = machine
                    .states
                    .iter()
                    .flat_map(|st| {
                        st.edges
                            .iter()
                            .filter(|e| e.guard.as_deref() == Some(name))
                            .map(|e| {
                                format!(
                                    "{} --{}--> {}",
                                    st.name,
                                    e.event,
                                    machine.state_name(e.target)
                                )
                            })
                    })
                    .collect();
                let blocked = if blocked.is_empty() {
                    String::new()
                } else {
                    format!("; disables transitions: {}", blocked.join(", "))
                };
                output.findings.push(machine_violation(
                    "V035",
                    "unsatisfiable-guard",
                    DiagnosticSeverity::Error,
                    subject,
                    format!(
                        "guard `{name}`{source} on machine `{}` can never open: {detail}{blocked}",
                        machine.name
                    ),
                    format!("fix or relax guard `{name}` so at least one request can satisfy it"),
                ));
            }
            GuardStatus::Tautology(_) => output.findings.push(machine_violation(
                "V036",
                "tautological-guard",
                DiagnosticSeverity::Info,
                subject,
                format!(
                    "guard `{name}`{source} on machine `{}` holds for every request whose body has the objects it reads from",
                    machine.name
                ),
                format!("simplify or remove guard `{name}` if that is unintentional"),
            )),
            GuardStatus::Opaque { reason } => output.findings.push(finding(
                "U035",
                "opaque-guard",
                CheckCategory::Machine,
                DiagnosticSeverity::Info,
                FindingVerdict::Unchecked,
                subject,
                format!(
                    "guard `{name}`{source} on machine `{}` could not be decided statically: {reason}",
                    machine.name
                ),
            )),
            GuardStatus::Satisfiable(witness) => {
                let Some(source) = guard.source.as_deref() else {
                    continue;
                };
                let mut request = ConcreteRequest::new("POST", "/");
                witness.apply_to_request(&mut request);
                let oracle = GuardOracle::new(source);
                output.proofs.extend(Proof::by_replay(
                    CheckCategory::Machine,
                    subject,
                    format!("some request opens guard `{source}`"),
                    &request,
                    |_| oracle.holds(witness.key().unwrap_or("k"), &witness_context(witness)),
                ));
            }
        }
    }
}

pub(super) fn check_reachability(survey: &Survey<'_>, lab: &mut Lab, output: &mut TefsmOutput) {
    let machine = survey.machine;
    for target in &machine.undeclared_targets {
        output.findings.push(machine_violation(
            "V030",
            "undeclared-target",
            DiagnosticSeverity::Error,
            machine.name.clone(),
            format!(
                "machine `{}` moves `{target}`, which is not one of its states; the runtime puts the instance back at the start",
                machine.name
            ),
            "declare the state or fix its name".to_string(),
        ));
    }
    if !machine.is_drawn {
        return;
    }
    output.findings.extend(unfired_events(machine));
    for (state, reach) in survey.reach.iter().enumerate().skip(1) {
        match reach {
            Reach::Reached(found) => {
                let Some(last) = found.replayed.steps.last() else {
                    continue;
                };
                let property = Property::never_in(state);
                output.proofs.extend(Proof::by_replay(
                    CheckCategory::Machine,
                    survey.subject(state),
                    format!("reachable from `{}`", machine.state_name(0)),
                    &last.request,
                    |_| {
                        lab.run(machine, &property, &found.trace, &|run| {
                            run.first_violation(&property).is_some()
                        })
                        .is_ok()
                    },
                ));
            }
            Reach::Unreachable => output.findings.push(machine_violation(
                "V030",
                "unreachable-state",
                DiagnosticSeverity::Error,
                survey.subject(state),
                format!(
                    "state `{}` cannot be reached from `{}` ({})",
                    survey.subject(state),
                    machine.state_name(0),
                    why_unreachable(survey, state)
                ),
                format!(
                    "add an active transition leading to `{}` or remove the dead state",
                    machine.state_name(state)
                ),
            )),
            Reach::Undecided(reason) => {
                let rule = if machine.opaque.is_some() {
                    "opaque-handler-machine-reachability"
                } else {
                    "reachability-unconfirmed"
                };
                output.findings.push(unchecked(
                    rule,
                    survey.subject(state),
                    format!(
                        "reachability of `{}` was not decided: {reason}",
                        survey.subject(state)
                    ),
                ));
            }
        }
    }
}

/// Events that no mock fires. The search never takes them, so a proof about the
/// machine would read as if it covered them.
fn unfired_events(machine: &CompiledMachine) -> Vec<CheckFinding> {
    let mut moves: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    for from in &machine.states {
        for edge in &from.edges {
            if machine.source_of(&edge.event) == EventSource::Nobody {
                moves.entry(&edge.event).or_default().push(format!(
                    "{} --{}--> {}",
                    from.name,
                    edge.event,
                    machine.state_name(edge.target)
                ));
            }
        }
    }
    moves
        .into_iter()
        .map(|(event, moves)| {
            let mut found = finding(
                "U030",
                "unfired-event",
                CheckCategory::Machine,
                DiagnosticSeverity::Warning,
                FindingVerdict::Unchecked,
                format!("{}.{event}", machine.name),
                format!(
                    "no mock fires `{event}` ({}), so nothing proved about machine `{}` covers it",
                    moves.join(", "),
                    machine.name
                ),
            );
            found.fix_hint = Some(format!(
                "add a mock with `fire: {{ machine: {}, event: {event} }}`, or remove the event",
                machine.name
            ));
            found
        })
        .collect()
}

fn why_unreachable(survey: &Survey<'_>, state: usize) -> String {
    let machine = survey.machine;
    let mut guards = BTreeSet::new();
    let mut unrouted = BTreeSet::new();
    let mut shadowed = false;
    let mut entered = false;
    for from in &machine.states {
        for edge in from.edges.iter().filter(|e| e.target == state) {
            entered = true;
            if let Some(guard) = edge.guard.as_ref().and_then(|g| machine.guards.get(g))
                && guard.is_unsatisfiable()
            {
                guards.insert(guard.name.clone());
            } else if machine.source_of(&edge.event) == EventSource::Nobody {
                unrouted.insert(edge.event.clone());
            }
        }
        entered |= from.timer.is_some_and(|t| t.target == state);
        shadowed |= from.shadowed.iter().any(|t| t.target == state);
    }
    let list = |names: &BTreeSet<String>| names.iter().cloned().collect::<Vec<_>>().join(", ");
    if !guards.is_empty() {
        format!("blocked by unsatisfiable guard(s): {}", list(&guards))
    } else if !unrouted.is_empty() {
        format!("no `fire:` route triggers event(s): {}", list(&unrouted))
    } else if shadowed {
        "only a shadowed timer leads to it".to_string()
    } else if entered {
        "only unreachable states, or states a 0ms timer leaves first, lead to it".to_string()
    } else {
        "no transition leads to it".to_string()
    }
}

/// States an invariant names as `terminal:`, per machine.
pub(super) fn declared_terminals(
    machine: &CompiledMachine,
    invariants: &[InvariantConfig],
    only_machine: bool,
) -> Option<BTreeSet<String>> {
    let mut names = invariants
        .iter()
        .filter(|inv| !inv.terminal.is_empty())
        .filter(|inv| {
            inv.machine
                .as_ref()
                .map_or(only_machine, |m| m.as_str() == machine.name)
        })
        .flat_map(|inv| inv.terminal.iter().map(ToString::to_string))
        .peekable();
    names.peek().is_some().then(|| names.collect())
}

pub(super) fn check_deadlocks(
    survey: &Survey<'_>,
    terminals: Option<&BTreeSet<String>>,
    lab: &mut Lab,
    output: &mut TefsmOutput,
) {
    let machine = survey.machine;
    if !machine.is_drawn {
        return;
    }
    let category = if terminals.is_some() {
        CheckCategory::Invariant
    } else {
        CheckCategory::Machine
    };
    let occupied = survey.system.occupied();
    let is_terminal = |state: usize| {
        terminals.map_or_else(
            || {
                state != 0
                    && machine
                        .states
                        .get(state)
                        .is_some_and(|st| st.edges.is_empty() && st.timer.is_none())
            },
            |names| names.contains(machine.state_name(state)),
        )
    };
    let mut ways_out: BTreeMap<usize, bool> = BTreeMap::new();
    for state in (0..machine.states.len()).filter(|s| occupied.contains(s) && !is_terminal(*s)) {
        let subject = survey.subject(state);
        let steps = survey.system.steps_of(state);
        let Some(reached) = survey.trace_to(state) else {
            // Already reported as undecided by the reachability check.
            ways_out.insert(state, false);
            continue;
        };
        if steps.is_empty() && machine.opaque.is_none() {
            ways_out.insert(state, false);
            let declares = machine
                .states
                .get(state)
                .is_some_and(|st| !st.edges.is_empty());
            let reason = if declares {
                "every transition it declares is disabled by its guard or fired by no mock"
            } else {
                "it declares no transition"
            };
            output.findings.push(CheckFinding {
                category,
                counterexample: Some(reached.replayed.counterexample(
                    machine,
                    format!("nothing leaves `{subject}`"),
                    &format!("a transition out of `{subject}`"),
                    reached.shown,
                    None,
                )),
                ..machine_violation(
                    "V031",
                    "non-terminal-deadlock",
                    DiagnosticSeverity::Error,
                    subject.clone(),
                    format!("non-terminal deadlock at `{subject}`: {reason}"),
                    format!(
                        "add an event or `after:` timer to `{0}`, or declare `{0}` under `terminal:`",
                        machine.state_name(state)
                    ),
                )
            });
            continue;
        }
        let leaves = steps.iter().filter(|step| step.exact).any(|step| {
            matches!(step.mv, Move::Timer { .. }) || {
                let mut trace = reached.trace.clone();
                trace.push(step.mv.clone());
                lab.run(machine, &Property::explore(), &trace, &|_| true)
                    .is_ok()
            }
        });
        ways_out.insert(state, leaves);
        if !leaves {
            output.findings.push(CheckFinding {
                category,
                ..unchecked(
                    if machine.opaque.is_some() {
                        "opaque-handler-machine-deadlock"
                    } else {
                        "deadlock-unconfirmed"
                    },
                    subject.clone(),
                    format!(
                        "no transition out of `{subject}` could be run, and none could be ruled out"
                    ),
                )
            });
        }
    }
    // A handler can put an instance anywhere, so only a verdict on every state
    // survives one.
    let covers = machine.opaque.is_none() || occupied.len() == machine.states.len();
    if covers {
        output.proofs.extend(
            Proof::by_exhaustion(
                category,
                machine.name.clone(),
                "every reachable state that is not terminal has a transition some request or timer takes",
                ways_out,
                |(_, leaves)| *leaves,
            )
            .map(|proof| {
                if terminals.is_some() {
                    proof
                } else {
                    proof.assuming("a state that declares no transition is meant to be final")
                }
            }),
        );
    }
}

pub(super) fn check_timers(survey: &Survey<'_>, lab: &mut Lab, output: &mut TefsmOutput) {
    let machine = survey.machine;
    let mut clean = true;
    for (state, compiled) in machine.states.iter().enumerate() {
        let Some(first) = compiled.timer else {
            continue;
        };
        for timer in &compiled.shadowed {
            clean = false;
            let why = if timer.delay_ms == first.delay_ms {
                "is declared after a timer of the same length"
            } else {
                "comes after an earlier timer"
            };
            output.findings.push(machine_violation(
                "V032",
                "shadowed-timer",
                DiagnosticSeverity::Warning,
                survey.subject(state),
                format!(
                    "`after:` timer `{}ms -> {}` on `{}` never fires: it {why}, `{}ms -> {}`",
                    timer.delay_ms,
                    machine.state_name(timer.target),
                    survey.subject(state),
                    first.delay_ms,
                    machine.state_name(first.target)
                ),
                format!(
                    "remove the {}ms timer or split it into a state of its own",
                    timer.delay_ms
                ),
            ));
        }
    }

    let loops = timer_loops(machine);
    clean &= loops.is_empty();
    let occupied = survey.system.occupied();
    for turn in loops {
        let entry = turn
            .iter()
            .position(|state| survey.trace_to(*state).is_some());
        let mut turn = turn;
        turn.rotate_left(entry.unwrap_or(0));
        let Some(&first) = turn.first() else {
            continue;
        };
        if !turn.iter().any(|state| occupied.contains(state)) {
            continue;
        }
        let moves: Vec<Move> = turn
            .iter()
            .filter_map(|&from| {
                let timer = machine.timer_of(from)?;
                Some(Move::Timer {
                    from,
                    to: timer.target,
                    delay: timer.delay_ms,
                })
            })
            .collect();
        let names: Vec<&str> = turn.iter().map(|&s| machine.state_name(s)).collect();
        let zeno = moves.iter().all(|mv| mv.waited() == 0);
        let (rule, what) = if zeno {
            ("timer-zeno-loop", "a loop of 0ms timers")
        } else {
            (
                "timer-cycle",
                "a loop of timers that no event ever ends, which one read follows for at most 32 moves",
            )
        };
        let shown = survey
            .trace_to(first)
            .map_or(0, |reached| reached.trace.len());
        let replayed = survey.trace_to(first).and_then(|reached| {
            let mut trace = reached.trace.clone();
            trace.extend(moves);
            lab.run(machine, &Property::explore(), &trace, &|_| true)
                .ok()
        });
        let subject = survey.subject(first);
        let message = format!(
            "{what} in machine `{}` across [{}]",
            machine.name,
            names.join(" -> ")
        );
        let violation = machine_violation(
            "V032",
            rule,
            DiagnosticSeverity::Error,
            subject,
            message,
            "end the loop with a state that has no timer".to_string(),
        );
        output.findings.push(match replayed {
            Some(run) => CheckFinding {
                counterexample: Some(run.counterexample(
                    machine,
                    format!("timers of `{}` never settle", machine.name),
                    "timers should reach a state without one",
                    shown + turn.len(),
                    Some(shown),
                )),
                ..violation
            },
            None => CheckFinding {
                verdict: FindingVerdict::Unchecked,
                severity: DiagnosticSeverity::Warning,
                message: format!("{}, not reproduced on the runtime", violation.message),
                ..violation
            },
        });
    }

    if clean {
        let timed: Vec<usize> = (0..machine.states.len())
            .filter(|&s| machine.timer_of(s).is_some())
            .collect();
        output.proofs.extend(Proof::by_exhaustion(
            CheckCategory::Machine,
            machine.name.clone(),
            "every `after:` timer is the first of its state and leads to a state without one",
            timed,
            |&start| {
                let settles = (0..machine.states.len())
                    .try_fold(start, |at, _| {
                        machine.timer_of(at).map(|timer| timer.target)
                    })
                    .is_none();
                settles
                    && machine
                        .states
                        .get(start)
                        .is_some_and(|st| st.shadowed.is_empty())
            },
        ));
    }
}

/// Each state has at most one timer that fires, so following them finds every
/// loop.
fn timer_loops(machine: &CompiledMachine) -> Vec<Vec<usize>> {
    let mut seen: FxHashSet<usize> = FxHashSet::default();
    let mut out = Vec::new();
    for start in 0..machine.states.len() {
        let mut path: Vec<usize> = Vec::new();
        let mut at = Some(start);
        while let Some(state) = at {
            if let Some(entry) = path.iter().position(|&s| s == state) {
                out.push(path.split_off(entry));
                break;
            }
            if seen.contains(&state) {
                break;
            }
            path.push(state);
            at = machine.timer_of(state).map(|timer| timer.target);
        }
        seen.extend(path);
        seen.extend(out.iter().flatten());
    }
    out
}

pub(super) fn check_state_handlers(survey: &Survey<'_>, lab: &mut Lab, output: &mut TefsmOutput) {
    let machine = survey.machine;
    if !machine.is_drawn {
        return;
    }
    let mut states: Vec<usize> = survey
        .system
        .occupied()
        .into_iter()
        .filter(|&state| machine.settled(state) == state)
        .collect();
    states.sort_unstable();
    for branch in &machine.branch_routes {
        if branch.lowered {
            check_lowered_branch(survey, branch, &states, lab, output);
        } else if !branch.has_else {
            check_written_branch(survey, branch, &states, output);
        }
    }
}

const NOT_HANDLED: u16 = 501;

fn check_lowered_branch(
    survey: &Survey<'_>,
    branch: &BranchRoute,
    states: &[usize],
    lab: &mut Lab,
    output: &mut TefsmOutput,
) {
    let machine = survey.machine;
    let mock = &branch.route.mock_id;
    let mut answers: Vec<(usize, u16)> = Vec::new();
    for &state in states {
        let subject = format!("{mock}:{}", survey.subject(state));
        let Some((_, status)) = lab.status_in(machine, branch, state) else {
            output.findings.push(unchecked(
                "state-handler-unconfirmed",
                subject,
                format!(
                    "no request to mock `{mock}` could be built, so what it answers in `{}` is unknown",
                    survey.subject(state)
                ),
            ));
            return;
        };
        answers.push((state, status));
        if status != NOT_HANDLED {
            continue;
        }
        let message = format!(
            "mock `{mock}` has no `states:` arm for reachable state `{}` and answers 501",
            survey.subject(state)
        );
        let shown = survey
            .trace_to(state)
            .and_then(|reached| lab.run_then_ask(machine, &reached.trace, branch))
            .filter(|(_, _, status)| *status == NOT_HANDLED);
        output.findings.push(match shown {
            Some((run, mut read, _)) => {
                read.expected_note = Some(format!("a response for `{}`", survey.subject(state)));
                read.actual_note = Some(format!(
                    "HTTP 501: mock `{mock}` has no `states:` arm for `{}`",
                    machine.state_name(state)
                ));
                let verified = run.steps.is_empty() || run.over_http;
                let mut steps = run.steps;
                steps.push(read);
                CheckFinding {
                    counterexample: Some(counterexample(message.clone(), steps, None, verified)),
                    ..machine_violation(
                        "V033",
                        "missing-state-handler",
                        DiagnosticSeverity::Error,
                        subject,
                        message,
                        format!(
                            "add a `{}:` arm under `states:` on mock `{mock}`",
                            machine.state_name(state)
                        ),
                    )
                }
            }
            None => unchecked(
                "missing-state-handler",
                subject,
                format!("{message}, but the state itself was not reached on the runtime"),
            ),
        });
    }
    output.proofs.extend(Proof::by_exhaustion(
        CheckCategory::Machine,
        format!("{mock}:{}", machine.name),
        "answers every state an instance can be in with an arm of its own",
        answers,
        |(_, status)| *status != NOT_HANDLED,
    ));
}

fn check_written_branch(
    survey: &Survey<'_>,
    branch: &BranchRoute,
    states: &[usize],
    output: &mut TefsmOutput,
) {
    let machine = survey.machine;
    let mock = &branch.route.mock_id;
    for &state in states {
        if !branch.covered.contains(machine.state_name(state)) {
            output.findings.push(unchecked(
                "missing-state-handler",
                format!("{mock}:{}", survey.subject(state)),
                format!(
                    "the template of mock `{mock}` tests the state of `{}` and has neither an arm for `{}` nor an `else`",
                    machine.name,
                    machine.state_name(state)
                ),
            ));
        }
    }
}
