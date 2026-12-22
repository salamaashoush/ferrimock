//! Finite-trace semantics for declarative `invariants:`.
//!
//! A safety rule is violated by an observed counterexample and otherwise only
//! "not violated in this recording". A response rule whose deadline lies beyond
//! the recording is undecided. Rules bound to a `machine:` are evaluated over
//! the reconstructed steps of each instance, the same objects the static
//! checker explores; every other rule is evaluated over the exchanges.

use std::collections::{BTreeMap, BTreeSet};

use ferrimock::config::invariants::{InvariantConfig, InvariantScope, InvariantSeverity};
use lean_string::LeanString;
use serde_json::Value;

use super::predicate::{self, NameCheck, TraceExpr, Vocabulary, lookup};
use super::track::{Step, Track, Tracks, names_of};
use super::{TraceEvent, TraceProtocol, matches_on_filter, parse_duration_ms, path_params};
use crate::tefsm::{
    CompiledMachine, GuardExpr, TefsmModel,
    guard::{FieldPath, GuardAtom, REQUEST_ROOTS, evaluate_on, request_context},
    parse_guard_expr,
};
use crate::verdict::{
    CheckCategory, CheckFinding, Counterexample, DiagnosticSeverity, FindingVerdict, TraceStep,
};

pub(super) struct Context<'a> {
    pub events: &'a [TraceEvent],
    pub model: &'a TefsmModel,
    pub tracks: &'a BTreeMap<String, Tracks>,
    pub vocabulary: &'a Vocabulary,
    pub trace_end: u64,
}

/// One thing that happened, in an order that may be partial.
struct Point {
    seq: usize,
    event: usize,
    sent: u64,
    answered: u64,
    earliest: u64,
    latest: u64,
    exact: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Order {
    Before,
    After,
    Same,
    Concurrent,
}

impl Point {
    fn order(&self, other: &Self) -> Order {
        let by_index = |a: usize, b: usize| {
            if a < b { Order::Before } else { Order::After }
        };
        if self.seq == other.seq {
            return Order::Same;
        }
        if self.event == other.event {
            return by_index(self.seq, other.seq);
        }
        match (self.answered <= other.sent, other.answered <= self.sent) {
            (true, true) => by_index(self.event, other.event),
            (true, false) => Order::Before,
            (false, true) => Order::After,
            (false, false) => Order::Concurrent,
        }
    }

    /// Least and greatest time that can have passed from `self` to `later`.
    fn gap(&self, later: &Self) -> (u64, u64) {
        if self.exact && later.exact {
            let gap = later.sent.saturating_sub(self.answered);
            return (gap, gap);
        }
        (
            later.earliest.saturating_sub(self.latest),
            later.latest.saturating_sub(self.earliest),
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Hit {
    Yes,
    No,
    Maybe,
    /// The predicate talks about a field this point does not have.
    Undefined,
}

struct Slice {
    label: String,
    points: Vec<Point>,
    /// Nothing relevant can have happened before the first point.
    fresh: bool,
    /// Latest time at which the absence of an event is itself observed.
    horizon: u64,
}

struct Violation {
    message: String,
    summary: String,
    anchor: Option<usize>,
    at: usize,
}

#[derive(Default)]
struct Outcome {
    decided: usize,
    violations: Vec<(String, Violation)>,
    undecided: BTreeMap<String, (usize, usize)>,
}

impl Outcome {
    fn undecided(&mut self, reason: &str, event: usize) {
        self.undecided
            .entry(reason.to_string())
            .or_insert((0, event))
            .0 += 1;
    }
}

const CONCURRENT: &str = "overlapping requests leave the order open";
const PARTIAL: &str = "the recording starts after this instance already existed";
const PENDING: &str = "the recording ends before the deadline";
const UNSEEN: &str = "the recording does not show exactly when the state changed";

/// A rule clause with its predicates compiled for one domain.
struct Clauses<A> {
    never: Option<(A, Option<A>)>,
    always: Option<A>,
    precedes: Option<(A, A, Option<u64>)>,
    eventually: Option<(A, A, Option<u64>)>,
    cooldown: Option<(A, A, u64)>,
}

impl<A> Clauses<A> {
    fn atoms(&self) -> Vec<&A> {
        let mut out = Vec::new();
        if let Some((p, anchor)) = &self.never {
            out.push(p);
            out.extend(anchor);
        }
        out.extend(&self.always);
        for (a, b, _) in [&self.precedes, &self.eventually].into_iter().flatten() {
            out.extend([a, b]);
        }
        if let Some((a, b, _)) = &self.cooldown {
            out.extend([a, b]);
        }
        out
    }
}

fn compile<A>(
    inv: &InvariantConfig,
    mut parse: impl FnMut(&str) -> Result<A, String>,
) -> Result<Clauses<A>, String> {
    let mut atom = |src: &str| parse(src).map_err(|e| format!("`{src}`: {e}"));
    let window = |raw: Option<&str>| -> Result<Option<u64>, String> {
        raw.map(|r| {
            parse_duration_ms(r)
                .ok_or_else(|| format!("`{r}` is not a duration such as `500ms`, `5s` or `10m`"))
        })
        .transpose()
    };
    let clauses = Clauses {
        never: match &inv.never {
            Some(src) => Some(match split_after(src) {
                Some((forbidden, anchor)) => (atom(forbidden)?, Some(atom(anchor)?)),
                None => (atom(src)?, None),
            }),
            None => None,
        },
        always: inv.always.as_deref().map(&mut atom).transpose()?,
        precedes: match &inv.precedes {
            Some(r) => Some((
                atom(&r.before)?,
                atom(&r.target)?,
                window(r.within.as_deref())?,
            )),
            None => None,
        },
        eventually: match &inv.eventually {
            Some(r) => Some((
                atom(&r.trigger)?,
                atom(&r.target)?,
                window(r.within.as_deref())?,
            )),
            None => None,
        },
        cooldown: match (&inv.after, &inv.forbid_until) {
            (Some(after), Some(rule)) => Some((
                atom(after)?,
                atom(&rule.event)?,
                window(Some(&rule.elapsed))?.unwrap_or_default(),
            )),
            (Some(_), None) => return Err("`after:` needs a `forbid_until:`".to_string()),
            (None, Some(_)) => return Err("`forbid_until:` needs an `after:`".to_string()),
            (None, None) => None,
        },
    };
    if clauses.atoms().is_empty() && inv.terminal.is_empty() {
        return Err("the invariant declares nothing to check".to_string());
    }
    Ok(clauses)
}

/// Split `<forbidden> after <anchor>` outside quotes and parentheses.
fn split_after(expr: &str) -> Option<(&str, &str)> {
    let mut quote: Option<char> = None;
    let mut depth = 0usize;
    let mut escaped = false;
    let mut previous_space = false;
    for (at, ch) in expr.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if let Some(q) = quote {
            if ch == '\\' {
                escaped = true;
            } else if ch == q {
                quote = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' => quote = Some(ch),
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            _ => {}
        }
        if depth == 0 && previous_space {
            let word = expr.get(at..at + 5);
            let rest = expr.get(at + 5..);
            if let (Some(word), Some(rest)) = (word, rest)
                && word.eq_ignore_ascii_case("after")
                && rest.starts_with(char::is_whitespace)
            {
                return Some((expr.get(..at)?.trim(), rest.trim()));
            }
        }
        previous_space = ch.is_whitespace();
    }
    None
}

pub(super) fn evaluate(
    invariants: &[InvariantConfig],
    ctx: &Context<'_>,
    findings: &mut Vec<CheckFinding>,
    sampled_ok: &mut usize,
) {
    for inv in invariants {
        if !inv.terminal.is_empty() {
            findings.push(unchecked(
                inv,
                format!("{}[terminal]", inv.id),
                format!(
                    "Invariant `{}` declares `terminal` states ({:?}): a finite recording cannot show that no other state is a dead end; run the static check",
                    inv.id, inv.terminal
                ),
            ));
        }
        match evaluate_one(inv, ctx) {
            Ok(outcome) => {
                *sampled_ok += outcome.decided;
                report(inv, ctx, outcome, findings);
            }
            Err(Refusal::Invalid(detail)) => findings.push(CheckFinding {
                code: "V066".to_string(),
                rule: "invalid-invariant".to_string(),
                category: CheckCategory::Invariant,
                severity: DiagnosticSeverity::Error,
                verdict: FindingVerdict::Violated,
                subject: inv.id.to_string(),
                message: format!("Invariant `{}` cannot be evaluated: {detail}", inv.id),
                location: None,
                fix_hint: Some("Fix the invariant; as written it can never fail.".to_string()),
                counterexample: None,
            }),
            Err(Refusal::Undecidable(detail)) => findings.push(unchecked(
                inv,
                inv.id.to_string(),
                format!("Invariant `{}` was not checked: {detail}", inv.id),
            )),
        }
    }
}

enum Refusal {
    Invalid(String),
    Undecidable(String),
}

fn evaluate_one(inv: &InvariantConfig, ctx: &Context<'_>) -> Result<Outcome, Refusal> {
    if let Some(filter) = inv.on.as_deref() {
        check_route_filter(filter).map_err(Refusal::Invalid)?;
    }
    match bound_machine(inv, ctx)? {
        Some(machine) => evaluate_machine(inv, machine, ctx),
        None => evaluate_exchanges(inv, ctx),
    }
}

fn check_route_filter(filter: &str) -> Result<(), String> {
    let path = filter
        .trim()
        .split_once(' ')
        .map_or(filter.trim(), |(_, p)| p.trim());
    if path.starts_with('/') || path == "*" {
        Ok(())
    } else {
        Err(format!("`on: {filter}` is not a `METHOD /path` route"))
    }
}

// --- Machine-bound rules -------------------------------------------------------------------

enum MachineAtom {
    State(String),
    Event(String),
    Expr(GuardExpr),
}

fn has_event(machine: &CompiledMachine, name: &str) -> bool {
    machine
        .states
        .iter()
        .any(|s| s.edges.iter().any(|e| e.event == name))
}

fn parse_machine_atom(machine: &CompiledMachine, src: &str) -> Result<MachineAtom, String> {
    let src = src.trim();
    if machine.state_index.contains_key(src) {
        return Ok(MachineAtom::State(src.to_string()));
    }
    if has_event(machine, src) {
        return Ok(MachineAtom::Event(src.to_string()));
    }
    let expr = parse_guard_expr(src)?;
    let mut problem = None;
    visit_guard(&expr, &mut |node| {
        if problem.is_none() {
            problem = guard_problem(machine, node);
        }
    });
    problem.map_or(Ok(MachineAtom::Expr(expr)), Err)
}

fn visit_guard<'a>(expr: &'a GuardExpr, f: &mut impl FnMut(&'a GuardExpr)) {
    f(expr);
    match expr {
        GuardExpr::Not(inner) => visit_guard(inner, f),
        GuardExpr::And(a, b) | GuardExpr::Or(a, b) => {
            visit_guard(a, f);
            visit_guard(b, f);
        }
        GuardExpr::BoolLit(_)
        | GuardExpr::Compare { .. }
        | GuardExpr::In { .. }
        | GuardExpr::Defined { .. }
        | GuardExpr::Truthy(_) => {}
    }
}

fn guard_problem(machine: &CompiledMachine, node: &GuardExpr) -> Option<String> {
    let undeclared = |value: &Value| match value {
        Value::String(s) if !machine.state_index.contains_key(s) => {
            Some(format!("machine `{}` has no state `{s}`", machine.name))
        }
        _ => None,
    };
    let unknown_root = |path: &FieldPath| {
        let root = path.0.first().map_or("", String::as_str);
        (root != "state" && !REQUEST_ROOTS.contains(&root)).then(|| {
            format!(
                "`{}` is no state or event of machine `{}` and no request field",
                path.display_dotted(),
                machine.name
            )
        })
    };
    match node {
        GuardExpr::Compare { lhs, rhs, .. } => {
            for (side, other) in [(lhs, rhs), (rhs, lhs)] {
                if let GuardAtom::Field(path) = side {
                    if let Some(problem) = unknown_root(path) {
                        return Some(problem);
                    }
                    if path.is_state()
                        && let GuardAtom::Lit(value) = other
                        && let Some(problem) = undeclared(value)
                    {
                        return Some(problem);
                    }
                }
            }
            None
        }
        GuardExpr::In {
            lhs: GuardAtom::Field(path),
            items,
            ..
        } => unknown_root(path).or_else(|| {
            path.is_state()
                .then(|| items.iter().find_map(undeclared))
                .flatten()
        }),
        GuardExpr::Defined { path, .. } | GuardExpr::Truthy(path) => unknown_root(path),
        _ => None,
    }
}

fn rule_sources(inv: &InvariantConfig) -> Vec<&str> {
    let mut out: Vec<&str> = Vec::new();
    if let Some(never) = inv.never.as_deref() {
        match split_after(never) {
            Some((forbidden, anchor)) => {
                out.push(forbidden);
                out.push(anchor);
            }
            None => out.push(never),
        }
    }
    out.extend(inv.always.as_deref());
    out.extend(inv.after.as_deref());
    if let Some(r) = &inv.precedes {
        out.extend([r.before.as_str(), r.target.as_str()]);
    }
    if let Some(r) = &inv.eventually {
        out.extend([r.trigger.as_str(), r.target.as_str()]);
    }
    if let Some(r) = &inv.forbid_until {
        out.push(r.event.as_str());
    }
    out
}

/// The machine a rule is about: named, or the only one when the rule talks
/// about states, which is how the static checker binds it.
fn bound_machine<'a>(
    inv: &InvariantConfig,
    ctx: &Context<'a>,
) -> Result<Option<&'a CompiledMachine>, Refusal> {
    if let Some(name) = inv.machine.as_deref() {
        return ctx
            .model
            .machine(name)
            .map(Some)
            .ok_or_else(|| Refusal::Invalid(format!("no machine `{name}` is declared")));
    }
    if inv.mcp || inv.on.is_some() || ctx.model.machines.is_empty() {
        return Ok(None);
    }
    let sources = rule_sources(inv);
    let mut about_states = false;
    for src in &sources {
        let src = src.trim();
        if ctx
            .model
            .machines
            .iter()
            .any(|m| m.state_index.contains_key(src) || has_event(m, src))
        {
            about_states = true;
            continue;
        }
        let Ok(expr) = parse_guard_expr(src) else {
            return Ok(None);
        };
        about_states |= expr.fields().iter().any(FieldPath::is_state);
    }
    if !about_states {
        return Ok(None);
    }
    match ctx.model.machines.as_slice() {
        [only] => Ok(Some(only)),
        many => Err(Refusal::Undecidable(format!(
            "it omits `machine:` while {} machines are declared",
            many.len()
        ))),
    }
}

fn is_instance_scope(scope: &str, machine: &str) -> bool {
    let machine = machine.to_ascii_lowercase();
    matches!(scope, "id" | "key") || scope == machine || scope == format!("{machine}_id")
}

fn evaluate_machine(
    inv: &InvariantConfig,
    machine: &CompiledMachine,
    ctx: &Context<'_>,
) -> Result<Outcome, Refusal> {
    let clauses = compile(inv, |src| parse_machine_atom(machine, src)).map_err(Refusal::Invalid)?;
    if let Some((_, MachineAtom::State(_) | MachineAtom::Expr(_), _)) = clauses.cooldown {
        return Err(Refusal::Invalid(format!(
            "`forbid_until.event` must name an event of machine `{}`",
            machine.name
        )));
    }
    if let Some(unknown) = inv
        .terminal
        .iter()
        .find(|s| !machine.state_index.contains_key(s.as_str()))
    {
        return Err(Refusal::Invalid(format!(
            "machine `{}` has no state `{unknown}`",
            machine.name
        )));
    }
    let scopes: Vec<&str> = match &inv.scope {
        InvariantScope::Default => Vec::new(),
        InvariantScope::Key(k) => vec![k.as_str()],
        InvariantScope::Keys(keys) => keys.iter().map(LeanString::as_str).collect(),
    };
    if let Some(other) = scopes
        .into_iter()
        .find(|s| !is_instance_scope(s, &machine.name))
    {
        return Err(Refusal::Undecidable(format!(
            "a rule about machine `{}` is tracked per instance, not per `{other}`",
            machine.name
        )));
    }

    let mut outcome = Outcome::default();
    let Some(tracks) = ctx.tracks.get(&machine.name) else {
        return Ok(outcome);
    };
    for (key, track) in &tracks.by_key {
        let slice = machine_slice(machine, key, track, ctx);
        let hit = |atom: &MachineAtom, point: &Point| {
            track
                .steps
                .get(point.seq)
                .map_or(Hit::Undefined, |step| machine_hit(atom, step, ctx, key))
        };
        // The static checker lets the event that enters a state precede it.
        let inclusive = |atom: &MachineAtom| matches!(atom, MachineAtom::Event(_));
        run(inv, &clauses, &slice, &hit, &inclusive, ctx, &mut outcome);
    }
    Ok(outcome)
}

fn machine_slice(machine: &CompiledMachine, key: &str, track: &Track, ctx: &Context<'_>) -> Slice {
    let points = track
        .steps
        .iter()
        .enumerate()
        .filter_map(|(seq, step)| {
            let ev = ctx.events.get(step.event)?;
            Some(Point {
                seq,
                event: step.event,
                sent: ev.timestamp_ms,
                answered: ev.end_ms(),
                earliest: step.earliest,
                latest: step.latest,
                exact: step.exact,
            })
        })
        .collect();
    Slice {
        label: format!("{}#{key}", machine.name),
        points,
        fresh: track.fresh,
        horizon: track.last_seen,
    }
}

fn machine_hit(atom: &MachineAtom, step: &Step, ctx: &Context<'_>, key: &str) -> Hit {
    let holds = match atom {
        MachineAtom::State(name) => step.to == *name,
        MachineAtom::Event(name) => {
            let wanted = Some(name.clone());
            if !step.causes.contains(&wanted) {
                return Hit::No;
            }
            if step.causes.len() > 1 {
                return Hit::Maybe;
            }
            true
        }
        MachineAtom::Expr(expr) => {
            let Some(ev) = ctx.events.get(step.event) else {
                return Hit::Undefined;
            };
            let request = request_context(&ev.to_concrete_request());
            match evaluate_on(expr, &step.to, key, Some(&request)) {
                Some(b) => b,
                None => return Hit::Undefined,
            }
        }
    };
    match (holds, step.maybe) {
        (true, true) => Hit::Maybe,
        (true, false) => Hit::Yes,
        (false, _) => Hit::No,
    }
}

// --- Rules over exchanges ------------------------------------------------------------------

fn evaluate_exchanges(inv: &InvariantConfig, ctx: &Context<'_>) -> Result<Outcome, Refusal> {
    let clauses = compile(inv, predicate::parse).map_err(Refusal::Invalid)?;
    let mut unconfirmed = None;
    for atom in clauses.atoms() {
        match ctx.vocabulary.check(atom, ctx.events, inv.mcp) {
            NameCheck::Known => {}
            NameCheck::Unconfirmed(why) => unconfirmed = Some(why),
            NameCheck::Unknown(why) => return Err(Refusal::Invalid(why)),
        }
    }

    let mut outcome = Outcome::default();
    let patterns = route_patterns(inv, &clauses);
    let mut groups: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for ev in ctx.events {
        if inv.mcp && ev.protocol != TraceProtocol::Mcp {
            continue;
        }
        match scope_of(inv, ev, &patterns) {
            Ok(key) => groups.entry(key).or_default().push(ev.index),
            Err(missing) => {
                if clauses.atoms().iter().any(|a| a.eval(ev) == Some(true)) {
                    outcome.undecided(
                        &format!("events carry no `{missing}` to scope them by"),
                        ev.index,
                    );
                }
            }
        }
    }

    for (key, indices) in groups {
        let points = indices
            .iter()
            .filter_map(|i| ctx.events.get(*i))
            .map(|ev| Point {
                seq: ev.index,
                event: ev.index,
                sent: ev.timestamp_ms,
                answered: ev.end_ms(),
                earliest: ev.timestamp_ms,
                latest: ev.end_ms(),
                exact: true,
            })
            .collect();
        let slice = Slice {
            label: format!("scope={key}"),
            points,
            fresh: true,
            horizon: ctx.trace_end,
        };
        let hit = |atom: &TraceExpr, point: &Point| match ctx
            .events
            .get(point.event)
            .and_then(|ev| atom.eval(ev))
        {
            Some(true) => Hit::Yes,
            Some(false) => Hit::No,
            None => Hit::Undefined,
        };
        run(inv, &clauses, &slice, &hit, &|_| false, ctx, &mut outcome);
    }
    if outcome.violations.is_empty()
        && let Some(why) = unconfirmed
    {
        return Err(Refusal::Undecidable(why));
    }
    Ok(outcome)
}

fn route_patterns(inv: &InvariantConfig, clauses: &Clauses<TraceExpr>) -> Vec<String> {
    let mut patterns: Vec<String> = Vec::new();
    if let Some(on) = inv.on.as_deref() {
        let on = on.trim();
        patterns.push(on.split_once(' ').map_or(on, |(_, p)| p.trim()).to_string());
    }
    for atom in clauses.atoms() {
        atom.visit(&mut |node| {
            if let TraceExpr::Route { pattern, .. } = node {
                patterns.push(pattern.clone());
            }
        });
    }
    patterns
}

fn scope_of(inv: &InvariantConfig, ev: &TraceEvent, patterns: &[String]) -> Result<String, String> {
    match &inv.scope {
        InvariantScope::Default if inv.mcp => Ok(ev
            .session_id
            .clone()
            .unwrap_or_else(|| "sessionless".to_string())),
        InvariantScope::Default => Ok("global".to_string()),
        InvariantScope::Key(k) => scope_atom(k, ev, patterns).ok_or_else(|| k.to_string()),
        InvariantScope::Keys(keys) => keys
            .iter()
            .map(|k| scope_atom(k, ev, patterns).ok_or_else(|| k.to_string()))
            .collect::<Result<Vec<_>, _>>()
            .map(|parts| parts.join("|")),
    }
}

/// Resolve a scope key from the session, a path parameter, a field or a query
/// parameter. `order_id` also names the segment after `/orders/` and the `id`
/// of a body served by `/orders`.
fn scope_atom(key: &str, ev: &TraceEvent, patterns: &[String]) -> Option<String> {
    match key {
        "session" | "session_id" | "mcp_session_id" => return ev.session_id.clone(),
        "origin" => return Some(ev.origin.clone()),
        "path" => return Some(ev.path.clone()),
        "method" => return Some(ev.method.clone()),
        _ => {}
    }
    let from_pattern = patterns
        .iter()
        .filter(|p| super::path_matches_pattern(&ev.path, p))
        .flat_map(|p| path_params(&ev.path, p))
        .find(|(name, _)| name == key)
        .map(|(_, value)| value);
    if from_pattern.is_some() {
        return from_pattern;
    }

    let segments: Vec<&str> = ev.path.split('/').filter(|s| !s.is_empty()).collect();
    let collection = key.strip_suffix("_id").and_then(|entity| {
        let names = names_of(entity);
        segments
            .iter()
            .position(|s| names.contains(&s.to_ascii_lowercase()))
    });
    if let Some(at) = collection
        && let Some(value) = segments.get(at + 1)
    {
        return Some((*value).to_string());
    }

    let field = [ev.resp_json.as_ref(), ev.req_json.as_ref()]
        .into_iter()
        .find_map(|body| {
            lookup(body, key).or_else(|| {
                ["data", "result", "item"]
                    .into_iter()
                    .find_map(|envelope| lookup(body, &format!("{envelope}.{key}")))
            })
        })
        .or_else(|| collection.and_then(|_| lookup(ev.resp_json.as_ref(), "id")));
    match field {
        Some(Value::String(s)) => Some(s),
        Some(Value::Null) | None => ev.query_param(key),
        Some(other) => Some(other.to_string()),
    }
}

// --- The rules themselves ------------------------------------------------------------------

fn run<A>(
    inv: &InvariantConfig,
    clauses: &Clauses<A>,
    slice: &Slice,
    hit: &impl Fn(&A, &Point) -> Hit,
    inclusive: &impl Fn(&A) -> bool,
    ctx: &Context<'_>,
    out: &mut Outcome,
) {
    let constrained = |point: &Point| match inv.on.as_deref() {
        Some(filter) => ctx
            .events
            .get(point.event)
            .is_some_and(|ev| matches_on_filter(filter, ev)),
        None => true,
    };
    let fail = |out: &mut Outcome, violation: Violation| {
        out.violations.push((slice.label.clone(), violation));
    };

    if let Some((forbidden, anchor)) = &clauses.never {
        let shown = inv.never.as_deref().unwrap_or_default();
        for point in slice.points.iter().filter(|p| constrained(p)) {
            let verdict = hit(forbidden, point);
            if verdict == Hit::Undefined {
                continue;
            }
            let Some(anchor) = anchor else {
                match verdict {
                    Hit::Yes => fail(
                        out,
                        Violation {
                            message: format!(
                                "violated at trace step {}: forbidden predicate `{shown}` matched",
                                point.event
                            ),
                            summary: format!("Forbidden `{shown}` matched at step {}", point.event),
                            anchor: None,
                            at: point.event,
                        },
                    ),
                    Hit::Maybe => out.undecided(UNSEEN, point.event),
                    Hit::No | Hit::Undefined => out.decided += 1,
                }
                continue;
            };
            let seen = find_anchor(slice, point, |p| hit(anchor, p), false, |_| Fit::Yes);
            match (verdict, seen) {
                (Hit::Yes, Found::Certain(at)) => fail(
                    out,
                    Violation {
                        message: format!(
                            "violated: `{shown}` matched at step {} after its anchor at step {at}",
                            point.event
                        ),
                        summary: format!("`{shown}` occurred"),
                        anchor: Some(at),
                        at: point.event,
                    },
                ),
                (Hit::Yes | Hit::Maybe, Found::Possible(why)) => out.undecided(why, point.event),
                (Hit::Maybe, Found::Certain(_)) => out.undecided(UNSEEN, point.event),
                (Hit::Yes | Hit::Maybe, Found::None) if !slice.fresh => {
                    out.undecided(PARTIAL, point.event);
                }
                (Hit::No, Found::Certain(_)) => out.decided += 1,
                _ => {}
            }
        }
    }

    if let Some(always) = &clauses.always {
        let shown = inv.always.as_deref().unwrap_or_default();
        for point in slice.points.iter().filter(|p| constrained(p)) {
            match hit(always, point) {
                Hit::Yes => out.decided += 1,
                Hit::Maybe => out.undecided(UNSEEN, point.event),
                Hit::Undefined => {}
                Hit::No => fail(
                    out,
                    Violation {
                        message: format!(
                            "violated at step {}: `always` predicate `{shown}` evaluated to false",
                            point.event
                        ),
                        summary: format!("`always: {shown}` failed at step {}", point.event),
                        anchor: None,
                        at: point.event,
                    },
                ),
            }
        }
    }

    if let (Some((before, target, within)), Some(rule)) = (&clauses.precedes, &inv.precedes) {
        for point in slice.points.iter().filter(|p| constrained(p)) {
            let verdict = hit(target, point);
            if matches!(verdict, Hit::No | Hit::Undefined) {
                continue;
            }
            let fit =
                |p: &Point| within.map_or(Fit::Yes, |limit| Fit::at_most(p.gap(point), limit));
            let any = find_anchor(
                slice,
                point,
                |p| hit(before, p),
                inclusive(before),
                |_| Fit::Yes,
            );
            match find_anchor(slice, point, |p| hit(before, p), inclusive(before), fit) {
                Found::Certain(_) => out.decided += 1,
                Found::Possible(why) => out.undecided(why, point.event),
                Found::None if verdict == Hit::Maybe => out.undecided(UNSEEN, point.event),
                Found::None => match any {
                    Found::None if !slice.fresh => out.undecided(PARTIAL, point.event),
                    Found::Certain(at) => {
                        let anchor = slice.points.iter().find(|p| p.event == at);
                        let gap = anchor.map_or(0, |a| a.gap(point).0);
                        fail(
                            out,
                            Violation {
                                message: format!(
                                    "violated at step {}: `{}` occurred {gap}ms after `{}` (exceeds `within: {}`)",
                                    point.event,
                                    rule.target,
                                    rule.before,
                                    rule.within.as_deref().unwrap_or_default()
                                ),
                                summary: format!(
                                    "`{}` occurred {gap}ms after `{}`",
                                    rule.target, rule.before
                                ),
                                anchor: Some(at),
                                at: point.event,
                            },
                        );
                    }
                    Found::None | Found::Possible(_) => fail(
                        out,
                        Violation {
                            message: format!(
                                "violated at trace step {}: `{}` occurred without prior `{}`",
                                point.event, rule.target, rule.before
                            ),
                            summary: format!(
                                "`{}` fired at step {} without prior `{}`",
                                rule.target, point.event, rule.before
                            ),
                            anchor: None,
                            at: point.event,
                        },
                    ),
                },
            }
        }
    }

    if let (Some((after, event, required)), Some(rule)) = (&clauses.cooldown, &inv.forbid_until) {
        let shown = inv.after.as_deref().unwrap_or_default();
        let mut checked = false;
        for point in slice.points.iter().filter(|p| constrained(p)) {
            let anchored = !matches!(
                find_anchor(slice, point, |p| hit(after, p), false, |_| Fit::Yes),
                Found::None
            );
            let verdict = hit(event, point);
            if matches!(verdict, Hit::No | Hit::Undefined) {
                checked |= anchored;
                continue;
            }
            let fit = |p: &Point| Fit::below(p.gap(point), *required);
            match find_anchor(slice, point, |p| hit(after, p), false, fit) {
                Found::Certain(at) if verdict == Hit::Yes => {
                    let anchor = slice.points.iter().find(|p| p.event == at);
                    let gap = anchor.map_or(0, |a| a.gap(point).0);
                    fail(
                        out,
                        Violation {
                            message: format!(
                                "violated: `{}` occurred {gap}ms after `{shown}` (forbidden for `{}`)",
                                rule.event, rule.elapsed
                            ),
                            summary: format!("`{}` fired {gap}ms after `{shown}`", rule.event),
                            anchor: Some(at),
                            at: point.event,
                        },
                    );
                }
                Found::Certain(_) => out.undecided(UNSEEN, point.event),
                Found::Possible(why) => out.undecided(why, point.event),
                Found::None => checked |= anchored,
            }
        }
        out.decided += usize::from(checked);
    }

    if let (Some((trigger, target, within)), Some(rule)) = (&clauses.eventually, &inv.eventually) {
        for point in slice.points.iter().filter(|p| constrained(p)) {
            let verdict = hit(trigger, point);
            if matches!(verdict, Hit::No | Hit::Undefined) {
                continue;
            }
            let mut certain = false;
            let mut possible = None;
            for later in &slice.points {
                let reached = hit(target, later);
                if matches!(reached, Hit::No | Hit::Undefined) {
                    continue;
                }
                let order = point.order(later);
                let fits = match order {
                    Order::After => continue,
                    Order::Same => Fit::Yes,
                    Order::Before | Order::Concurrent => {
                        within.map_or(Fit::Yes, |limit| Fit::at_most(point.gap(later), limit))
                    }
                };
                match (reached, order, fits) {
                    (_, _, Fit::No) => {}
                    (Hit::Yes, Order::Before | Order::Same, Fit::Yes) => certain = true,
                    (_, Order::Concurrent, _) => possible = Some(CONCURRENT),
                    _ => possible = Some(UNSEEN),
                }
            }
            let expired =
                within.is_some_and(|limit| slice.horizon > point.latest.saturating_add(limit));
            if certain {
                out.decided += 1;
            } else if let Some(why) = possible {
                out.undecided(why, point.event);
            } else if verdict == Hit::Maybe {
                out.undecided(UNSEEN, point.event);
            } else if expired {
                fail(
                    out,
                    Violation {
                        message: format!(
                            "violated: `{}` at step {} was not followed by `{}` within `{}`",
                            rule.trigger,
                            point.event,
                            rule.target,
                            rule.within.as_deref().unwrap_or_default()
                        ),
                        summary: format!("Unfulfilled `{}` at step {}", rule.trigger, point.event),
                        anchor: None,
                        at: point.event,
                    },
                );
            } else {
                out.undecided(PENDING, point.event);
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Fit {
    Yes,
    No,
    Maybe,
}

impl Fit {
    const fn at_most((least, most): (u64, u64), limit: u64) -> Self {
        if most <= limit {
            Self::Yes
        } else if least > limit {
            Self::No
        } else {
            Self::Maybe
        }
    }

    const fn below((least, most): (u64, u64), limit: u64) -> Self {
        if most < limit {
            Self::Yes
        } else if least >= limit {
            Self::No
        } else {
            Self::Maybe
        }
    }
}

enum Found {
    /// Trace event of the latest anchor that certainly came first.
    Certain(usize),
    Possible(&'static str),
    None,
}

/// Look for an anchor before `point` whose distance is acceptable.
fn find_anchor(
    slice: &Slice,
    point: &Point,
    is_anchor: impl Fn(&Point) -> Hit,
    inclusive: bool,
    fit: impl Fn(&Point) -> Fit,
) -> Found {
    let mut possible = None;
    let mut certain = None;
    for candidate in &slice.points {
        let anchored = is_anchor(candidate);
        if matches!(anchored, Hit::No | Hit::Undefined) {
            continue;
        }
        let order = candidate.order(point);
        let fits = match order {
            Order::After => continue,
            Order::Same if !inclusive => continue,
            Order::Same => Fit::Yes,
            Order::Before | Order::Concurrent => fit(candidate),
        };
        match (anchored, order, fits) {
            (_, _, Fit::No) => {}
            (Hit::Yes, Order::Before | Order::Same, Fit::Yes) => certain = Some(candidate.event),
            (_, Order::Concurrent, _) => possible = Some(CONCURRENT),
            _ => possible = Some(UNSEEN),
        }
    }
    match (certain, possible) {
        (Some(at), _) => Found::Certain(at),
        (None, Some(why)) => Found::Possible(why),
        (None, None) => Found::None,
    }
}

// --- Reporting -----------------------------------------------------------------------------

fn unchecked(inv: &InvariantConfig, subject: String, message: String) -> CheckFinding {
    CheckFinding {
        code: "U066".to_string(),
        rule: inv.id.to_string(),
        category: CheckCategory::Invariant,
        severity: DiagnosticSeverity::Info,
        verdict: FindingVerdict::Unchecked,
        subject,
        message,
        location: None,
        fix_hint: inv.description.as_ref().map(ToString::to_string),
        counterexample: None,
    }
}

fn report(
    inv: &InvariantConfig,
    ctx: &Context<'_>,
    outcome: Outcome,
    findings: &mut Vec<CheckFinding>,
) {
    let severity = match inv.severity {
        InvariantSeverity::Error => DiagnosticSeverity::Error,
        InvariantSeverity::Warning => DiagnosticSeverity::Warning,
    };
    let silent = outcome.decided == 0
        && outcome.violations.is_empty()
        && outcome.undecided.is_empty()
        && !rule_sources(inv).is_empty();
    if silent {
        findings.push(unchecked(
            inv,
            inv.id.to_string(),
            format!(
                "Invariant `{}` was never exercised: nothing in the recording triggers it",
                inv.id
            ),
        ));
    }
    if !outcome.undecided.is_empty() {
        let reasons: Vec<String> = outcome
            .undecided
            .iter()
            .map(|(why, (count, first))| format!("{why} ({count}x, first at step {first})"))
            .collect();
        findings.push(unchecked(
            inv,
            inv.id.to_string(),
            format!(
                "Invariant `{}` is undecided: {}",
                inv.id,
                reasons.join("; ")
            ),
        ));
    }
    let mut seen: BTreeSet<(String, usize)> = BTreeSet::new();
    for (label, violation) in outcome.violations {
        if !seen.insert((violation.message.clone(), violation.at)) {
            continue;
        }
        let anchor = violation.anchor.and_then(|i| ctx.events.get(i));
        let Some(at) = ctx.events.get(violation.at) else {
            continue;
        };
        let mut steps: Vec<TraceStep> = Vec::new();
        if let Some(anchor) = anchor.filter(|a| a.index != at.index) {
            steps.push(TraceStep {
                request: anchor.to_concrete_request(),
                advance_clock_ms: None,
                expected_note: Some("Anchor".to_string()),
                actual_note: Some(format!("Step {}", anchor.index)),
            });
        }
        steps.push(TraceStep {
            request: at.to_concrete_request(),
            advance_clock_ms: anchor.map(|a| at.timestamp_ms.saturating_sub(a.end_ms())),
            expected_note: Some(format!("`{}` holds", inv.id)),
            actual_note: Some(violation.summary.clone()),
        });
        findings.push(CheckFinding {
            code: "V066".to_string(),
            rule: inv.id.to_string(),
            category: CheckCategory::Invariant,
            severity,
            verdict: FindingVerdict::Violated,
            subject: format!("{}[{label}]", inv.id),
            message: format!("Invariant `{}` {}", inv.id, violation.message),
            location: None,
            fix_hint: inv.description.as_ref().map(ToString::to_string),
            counterexample: Some(Counterexample {
                summary: violation.summary,
                steps,
                loop_start: None,
                self_verified: true,
                timeline_ascii: None,
                script: None,
            }),
        });
    }
}
