//! Compiling `invariants:` into properties and reporting what was decided.

use std::fmt::Write as _;

use ferrimock::config::invariants::{InvariantConfig, InvariantSeverity};

use super::TefsmOutput;
use super::checks::finding;
use super::model::{CompiledMachine, TefsmModel};
use super::property::{Monitor, Predicate, Property, Rejected, Rule, Truths};
use super::replay::Lab;
use super::system::{Decision, Limits, System};
use crate::trace_rv::parse_duration_ms;
use crate::verdict::{
    CheckCategory, CheckConfig, CheckFinding, DiagnosticSeverity, FindingVerdict,
};

/// One clause of an invariant, ready to check.
pub(super) struct Clause {
    pub(super) rule: &'static str,
    pub(super) property: Property,
    /// The clause as its author would say it.
    pub(super) says: String,
}

/// A clause, or why there is none.
pub(super) type Compiled = Result<Clause, Rejected>;

/// What an invariant is about.
pub(super) enum Target<'a> {
    Machine(&'a CompiledMachine),
    /// Malformed; the reason is an error in the file.
    Invalid(String),
    /// Well formed and not about a single machine's states.
    NotStatic {
        rule: &'static str,
        reason: String,
    },
}

pub(super) fn target_of<'a>(model: &'a TefsmModel, inv: &InvariantConfig) -> Target<'a> {
    if let Some(problem) = malformed(inv) {
        return Target::Invalid(problem.to_string());
    }
    if let Some(name) = &inv.machine
        && model.machine(name.as_str()).is_none()
    {
        return Target::Invalid(format!("machine `{name}` is not declared"));
    }
    if inv.on.is_some() || inv.mcp {
        return Target::NotStatic {
            rule: "trace-only-invariant",
            reason:
                "`on:` and `mcp:` invariants are about recorded traffic; check them with `check trace`"
                    .to_string(),
        };
    }
    if !inv.scope.is_default() {
        return Target::NotStatic {
            rule: "scoped-invariant-unchecked",
            reason: format!(
                "`scope: {:?}` spans instances, and the model follows one; check it with `check trace`",
                inv.scope
            ),
        };
    }
    let named = inv.machine.as_ref().and_then(|m| model.machine(m.as_str()));
    match (named, model.machines.as_slice()) {
        (Some(machine), _) => Target::Machine(machine),
        (None, [only]) => Target::Machine(only),
        (None, machines) => Target::NotStatic {
            rule: "ambiguous-invariant-machine",
            reason: format!("it names no `machine:` and {} are declared", machines.len()),
        },
    }
}

const fn malformed(inv: &InvariantConfig) -> Option<&'static str> {
    match (inv.after.is_some(), inv.forbid_until.is_some()) {
        (true, false) => return Some("`after:` needs a `forbid_until:`"),
        (false, true) => return Some("`forbid_until:` needs an `after:`"),
        _ => {}
    }
    let claims = inv.never.is_some()
        || inv.always.is_some()
        || inv.precedes.is_some()
        || inv.eventually.is_some()
        || inv.forbid_until.is_some()
        || !inv.terminal.is_empty();
    if claims {
        None
    } else {
        Some(
            "it states no property (`never`, `always`, `precedes`, `eventually`, `terminal`, or `after` with `forbid_until`)",
        )
    }
}

/// Every clause `inv` states about `machine`, except `terminal:`.
pub(super) fn clauses(machine: &CompiledMachine, inv: &InvariantConfig) -> Vec<Compiled> {
    let mut out = Vec::new();
    if let Some(raw) = &inv.never {
        out.push(never(machine, raw.as_str()));
    }
    if let Some(raw) = &inv.always {
        out.push(
            Predicate::parse(machine, raw.as_str()).map(|predicate| Clause {
                rule: "invariant-always",
                property: Property {
                    rule: Rule::Always,
                    predicates: vec![predicate],
                },
                says: format!("always `{raw}`"),
            }),
        );
    }
    if let Some(rule) = &inv.precedes {
        out.push(timed_pair(
            machine,
            (rule.before.as_str(), rule.target.as_str()),
            rule.within.as_deref(),
            "invariant-precedes",
            |within| Rule::Precedes { within },
            format!("`{}` precedes `{}`", rule.before, rule.target),
        ));
    }
    if let Some(rule) = &inv.eventually {
        out.push(timed_pair(
            machine,
            (rule.trigger.as_str(), rule.target.as_str()),
            rule.within.as_deref(),
            if rule.within.is_some() {
                "invariant-bounded-response"
            } else {
                "invariant-eventually"
            },
            |within| Rule::Eventually { within },
            format!("`{}` leads to `{}`", rule.trigger, rule.target),
        ));
    }
    if let (Some(anchor), Some(rule)) = (&inv.after, &inv.forbid_until) {
        out.push(forbid_until(
            machine,
            anchor.as_str(),
            rule.event.as_str(),
            rule.elapsed.as_str(),
        ));
    }
    out
}

fn never(machine: &CompiledMachine, raw: &str) -> Compiled {
    let says = format!("never `{raw}`");
    let (rule, predicates) = match split_after(raw) {
        Some((forbidden, anchor)) => (
            Rule::NeverAfter,
            vec![
                Predicate::parse(machine, forbidden)?,
                Predicate::parse(machine, anchor)?,
            ],
        ),
        None => (Rule::Never, vec![Predicate::parse(machine, raw)?]),
    };
    Ok(Clause {
        rule: "invariant-never",
        property: Property { rule, predicates },
        says,
    })
}

fn timed_pair(
    machine: &CompiledMachine,
    (first, second): (&str, &str),
    within: Option<&str>,
    name: &'static str,
    rule: impl FnOnce(Option<u64>) -> Rule,
    mut says: String,
) -> Compiled {
    if let Some(within) = within {
        let _ = write!(says, " within `{within}`");
    }
    let limit = within.map(milliseconds).transpose()?;
    Ok(Clause {
        rule: name,
        property: Property {
            rule: rule(limit),
            predicates: vec![
                Predicate::parse(machine, first)?,
                Predicate::parse(machine, second)?,
            ],
        },
        says,
    })
}

fn forbid_until(machine: &CompiledMachine, anchor: &str, event: &str, elapsed: &str) -> Compiled {
    if !machine.has_event(event) {
        return Err(Rejected::Invalid(format!(
            "machine `{}` has no event `{event}`",
            machine.name
        )));
    }
    Ok(Clause {
        rule: "invariant-forbid-until",
        property: Property {
            rule: Rule::ForbidUntil {
                elapsed: milliseconds(elapsed)?,
            },
            predicates: vec![
                Predicate::parse(machine, anchor)?,
                Predicate::Event(event.to_string()),
            ],
        },
        says: format!("no `{event}` until `{elapsed}` after `{anchor}`"),
    })
}

fn milliseconds(raw: &str) -> Result<u64, Rejected> {
    parse_duration_ms(raw).ok_or_else(|| {
        Rejected::Invalid(format!(
            "`{raw}` is no duration: write a whole number and one of ms, s, m, h, d"
        ))
    })
}

/// Split `A after B` at the first `after` outside quotes and parentheses.
pub(super) fn split_after(expr: &str) -> Option<(&str, &str)> {
    let mut quote: Option<char> = None;
    let mut depth = 0usize;
    for (at, c) in expr.char_indices() {
        if let Some(open) = quote {
            if c == open {
                quote = None;
            }
            continue;
        }
        match c {
            '"' | '\'' => quote = Some(c),
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            _ if depth == 0 => {
                let (Some(before), Some(rest)) = (expr.get(..at), expr.get(at..)) else {
                    continue;
                };
                if before.ends_with(char::is_whitespace)
                    && let Some((word, anchor)) = rest.split_at_checked("after".len())
                    && word.eq_ignore_ascii_case("after")
                    && anchor.starts_with(char::is_whitespace)
                {
                    return Some((before.trim(), anchor.trim()));
                }
            }
            _ => {}
        }
    }
    None
}

pub(super) fn check_invariant(
    model: &TefsmModel,
    inv: &InvariantConfig,
    config: &CheckConfig,
    lab: &mut Lab,
    output: &mut TefsmOutput,
) {
    let machine = match target_of(model, inv) {
        Target::Machine(machine) => machine,
        Target::Invalid(reason) => {
            output.findings.push(invalid(inv, &reason));
            return;
        }
        Target::NotStatic { rule, reason } => {
            output.findings.push(CheckFinding {
                severity: DiagnosticSeverity::Info,
                ..undecided(inv, "U030", rule, &reason)
            });
            return;
        }
    };
    for name in &inv.terminal {
        if !machine.state_index.contains_key(name.as_str()) {
            output.findings.push(invalid(
                inv,
                &format!(
                    "`terminal:` names `{name}`, which is not a state of machine `{}`",
                    machine.name
                ),
            ));
        }
    }
    for clause in clauses(machine, inv) {
        match clause {
            Ok(clause) => check_clause(machine, inv, clause, config, lab, output),
            Err(Rejected::Invalid(reason)) => output.findings.push(invalid(inv, &reason)),
            Err(Rejected::Ambiguous(reason)) => {
                output
                    .findings
                    .push(undecided(inv, "U034", "ambiguous-name", &reason));
            }
        }
    }
}

fn check_clause(
    machine: &CompiledMachine,
    inv: &InvariantConfig,
    clause: Clause,
    config: &CheckConfig,
    lab: &mut Lab,
    output: &mut TefsmOutput,
) {
    if !machine.is_drawn {
        output.findings.push(undecided(
            inv,
            "U034",
            "undecided-invariant",
            &format!(
                "machine `{}` declares no transitions: it is an ordering for world records, and no request moves an instance of it",
                machine.name
            ),
        ));
        return;
    }
    let says = clause.says;
    let system = System::new(machine, clause.property);
    match system.decide(lab, Limits::of(config)) {
        Decision::Violated(found) => {
            let severity = match inv.severity {
                InvariantSeverity::Error => DiagnosticSeverity::Error,
                InvariantSeverity::Warning => DiagnosticSeverity::Warning,
            };
            let message = format!(
                "invariant `{}` violated on `{}`: {says}",
                inv.id, machine.name
            );
            output.findings.push(CheckFinding {
                fix_hint: Some(format!(
                    "restrict or guard the transitions shown on machine `{}`",
                    machine.name
                )),
                counterexample: Some(found.replayed.counterexample(
                    machine,
                    message.clone(),
                    &says,
                    found.shown,
                    found.loop_start,
                )),
                ..finding(
                    "V034",
                    clause.rule,
                    CheckCategory::Invariant,
                    severity,
                    FindingVerdict::Violated,
                    inv.id.to_string(),
                    message,
                )
            });
        }
        Decision::Proved(states) => {
            let proof = system.prove(
                CheckCategory::Invariant,
                inv.id.as_str(),
                format!("{says}, for every instance of `{}`", machine.name),
                &states,
            );
            match proof {
                Some(proof) => output.proofs.push(proof),
                None => output.findings.push(undecided(
                    inv,
                    "U034",
                    "undecided-invariant",
                    "the search found nothing wrong and its result did not check",
                )),
            }
        }
        Decision::Bounded { depth, states } => {
            output.bounded_ok_count += 1;
            output.findings.push(finding(
                "V034",
                "invariant-bounded-ok",
                CheckCategory::Invariant,
                DiagnosticSeverity::Info,
                FindingVerdict::BoundedOk,
                inv.id.to_string(),
                format!(
                    "invariant `{}` held up to depth {depth} ({states} states explored); there is more to explore",
                    inv.id
                ),
            ));
        }
        Decision::Vacuous => output.findings.push(undecided(
            inv,
            "U034",
            "vacuous-invariant",
            &format!(
                "nothing on machine `{}` ever puts it to the test: {says}",
                machine.name
            ),
        )),
        Decision::NeedsClient(state) => output.findings.push(undecided(
            inv,
            "U034",
            "client-dependent-liveness",
            &format!(
                "`{}` has no `after:` timer, so {says} holds only if a client keeps sending events",
                machine.state_name(state)
            ),
        )),
        Decision::Undecided(reason) => {
            output
                .findings
                .push(undecided(inv, "U034", "undecided-invariant", &reason));
        }
    }
}

fn invalid(inv: &InvariantConfig, reason: &str) -> CheckFinding {
    CheckFinding {
        fix_hint: Some("fix the invariant; as written it checks nothing".to_string()),
        ..finding(
            "V034",
            "invalid-invariant",
            CheckCategory::Invariant,
            DiagnosticSeverity::Error,
            FindingVerdict::Violated,
            inv.id.to_string(),
            format!(
                "invariant `{}` cannot be checked as written: {reason}",
                inv.id
            ),
        )
    }
}

fn undecided(inv: &InvariantConfig, code: &str, rule: &str, reason: &str) -> CheckFinding {
    finding(
        code,
        rule,
        CheckCategory::Invariant,
        DiagnosticSeverity::Warning,
        FindingVerdict::Unchecked,
        inv.id.to_string(),
        format!("invariant `{}` was not decided: {reason}", inv.id),
    )
}

/// Invariants that an observed run of one instance breaks.
///
/// `trace` starts in the initial state and lists each event taken with the
/// state it led to. Clauses about time or request contents are left out, since
/// a run says nothing about them here.
pub fn broken_by(
    model: &TefsmModel,
    machine: &CompiledMachine,
    trace: &[(Option<String>, usize)],
) -> Vec<String> {
    let mut out = Vec::new();
    for inv in &model.invariants {
        let Target::Machine(target) = target_of(model, inv) else {
            continue;
        };
        if target.name != machine.name {
            continue;
        }
        for clause in clauses(machine, inv).into_iter().flatten() {
            if clause.property.bound().is_some() {
                continue;
            }
            let mut monitor = Monitor::default();
            for (event, state) in trace {
                let name = machine.state_name(*state);
                let mut truths = Truths::default();
                for (slot, predicate) in truths.iter_mut().zip(&clause.property.predicates) {
                    *slot = predicate.observe(event.as_deref(), *state, name, "", None);
                }
                let step = clause.property.advance(monitor, 0, truths);
                if step.bad {
                    out.push(inv.id.to_string());
                    break;
                }
                monitor = step.monitor;
            }
        }
    }
    out.dedup();
    out
}
