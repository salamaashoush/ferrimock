//! Running a trace on the engine itself, against a private copy of the mocks
//! and a clock the replay moves.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use ferrimock::core::machine::{Fired, GuardSource, Machine, Machines, WAITED};
use ferrimock::core::{PersistenceStore, World};
use ferrimock::engine::{MockAction, MockMatcher, MockRegistry, SyncMatchResult};
use ferrimock::types::{BodySource, MockDefinition, MockRequest, RequestContext};
use lean_string::LeanString;
use serde_json::Value as JsonValue;

use super::guard::{FieldPath, Operand, Witness, request_context};
use super::model::{BranchRoute, CompiledMachine, KeyExpr, Route, TefsmModel};
use super::property::{Monitor, Property, Truth, Truths};
use crate::verdict::{ConcreteRequest, Counterexample, TraceStep};

/// One planned step of an instance.
#[derive(Debug, Clone)]
pub(super) enum Move {
    Event {
        from: usize,
        to: usize,
        event: String,
        guard: Option<String>,
        from_global: bool,
        /// Request values the step relies on; `None` when none are known.
        witness: Option<Witness>,
        wait: u64,
    },
    Timer {
        from: usize,
        to: usize,
        delay: u64,
    },
    /// The client does nothing while the instance sits in `at`.
    Idle {
        at: usize,
        wait: u64,
    },
}

impl Move {
    pub(super) const fn target(&self) -> usize {
        match self {
            Self::Event { to, .. } | Self::Timer { to, .. } => *to,
            Self::Idle { at, .. } => *at,
        }
    }

    pub(super) const fn waited(&self) -> u64 {
        match self {
            Self::Event { wait, .. } | Self::Idle { wait, .. } => *wait,
            Self::Timer { delay, .. } => *delay,
        }
    }

    fn event(&self) -> Option<&str> {
        match self {
            Self::Event { event, .. } => Some(event),
            _ => None,
        }
    }
}

/// A trace the runtime reproduced step by step.
#[derive(Debug, Clone)]
pub(super) struct Replayed {
    pub(super) steps: Vec<TraceStep>,
    pub(super) key: String,
    param: String,
    /// Every step was a request a loaded mock answered.
    pub(super) over_http: bool,
    truths: Vec<Truths>,
    waits: Vec<u64>,
}

/// Which step the runtime disagreed on, and how.
#[derive(Debug, Clone)]
pub(super) struct Divergence {
    pub(super) step: usize,
    pub(super) reason: String,
}

struct Answer {
    mock_id: String,
    status: u16,
    ctx: RequestContext,
}

pub(super) struct Lab {
    mocks: Vec<MockDefinition>,
    vars: Option<serde_json::Map<String, JsonValue>>,
    declared: Vec<(LeanString, Machine)>,
    guards: Vec<(String, String, String)>,
    clock: Arc<AtomicU64>,
    machines: Arc<Machines>,
    matcher: MockMatcher,
    /// Matches like `matcher` and answers nothing, to read captures from
    /// without spending a use of a limited mock.
    captures: MockMatcher,
}

const EPOCH_MS: u64 = 1_700_000_000_000;

impl Lab {
    pub(super) fn new(model: &TefsmModel, registry: &MockRegistry) -> Self {
        let source = registry.machines();
        let mocks: Vec<MockDefinition> = registry
            .get_all_mocks_in_registration_order()
            .iter()
            .filter(|def| def.enabled)
            .map(|def| replayable(def))
            .collect();
        let mut guards = Vec::new();
        for machine in &model.machines {
            for guard in source.guard_names(&machine.name) {
                let expr = match source.guard_source(&machine.name, &guard) {
                    GuardSource::Expression(expr) => expr.to_string(),
                    // A callback may do anything, so it is never run here.
                    GuardSource::Callback => "false".to_string(),
                    GuardSource::Undefined => continue,
                };
                guards.push((machine.name.clone(), guard, expr));
            }
        }
        let declared = model
            .machines
            .iter()
            .map(|m| (LeanString::from(m.name.as_str()), m.declared.clone()))
            .collect();
        let vars = registry.global_vars();
        let clock = Arc::new(AtomicU64::new(EPOCH_MS));
        let machines = Arc::new(Machines::new([]));
        let matcher = MockMatcher::new(MockRegistry::isolated());
        let captures = {
            let bare = MockRegistry::isolated();
            for def in &mocks {
                let mut def = def.clone();
                def.once = false;
                def.times = None;
                bare.add_mock(def);
            }
            MockMatcher::new(bare)
        };
        Self {
            mocks,
            vars,
            declared,
            guards,
            clock,
            machines,
            matcher,
            captures,
        }
    }

    /// Start over: no instances, no spent uses, the clock at its origin.
    fn reset(&mut self) {
        self.clock = Arc::new(AtomicU64::new(EPOCH_MS));
        let machines =
            Machines::new(self.declared.iter().cloned()).with_clock(Arc::clone(&self.clock));
        for (machine, guard, expr) in &self.guards {
            machines.register_expr_guard(machine.as_str(), guard.as_str(), expr.as_str());
        }
        self.machines = Arc::new(machines);
        let registry = MockRegistry::with_runtime(
            Arc::new(World::new()),
            Arc::clone(&self.machines),
            Arc::new(PersistenceStore::new()),
        );
        registry.set_global_vars(self.vars.clone());
        for def in &self.mocks {
            registry.add_mock(def.clone());
        }
        self.matcher = MockMatcher::new(registry);
    }

    fn wait(&self, ms: u64) {
        let now = self.clock.load(Ordering::SeqCst);
        self.clock.store(now.saturating_add(ms), Ordering::SeqCst);
    }

    fn send(&self, req: &ConcreteRequest) -> Option<Answer> {
        let method = req.http_method()?;
        let (path, query) = req.path_and_query();
        let headers = req.to_header_map();
        let body = req.body.as_deref().map(str::as_bytes);
        let mut request = MockRequest::new(&method, path, query, &headers, body);
        if let Some(host) = &req.host {
            request = request.with_host(host.as_str());
        }
        if let Some(scheme) = req.scheme() {
            request = request.with_scheme(scheme);
        }
        let matched = self.captures.find_match_request(&request, &[])?;
        let SyncMatchResult::Action(MockAction::FullMock(response)) =
            self.matcher.try_match_request_sync(&request)
        else {
            return None;
        };
        let mut ctx = request_context(req);
        ctx.captures = matched.captures;
        ctx.vars.clone_from(&matched.mock.vars);
        Some(Answer {
            mock_id: matched.mock.id.to_string(),
            status: response.status().as_u16(),
            ctx,
        })
    }

    /// The status `branch` answers with while the instance sits in `state`.
    pub(super) fn status_in(
        &mut self,
        machine: &CompiledMachine,
        branch: &BranchRoute,
        state: usize,
    ) -> Option<(TraceStep, u16)> {
        self.reset();
        let key = predicted_key(&branch.route, &machine.instance_key)?;
        self.machines
            .force_state(&machine.name, &key, machine.state_name(state))
            .ok()?;
        self.ask(branch, &machine.instance_key)
    }

    fn ask(&self, branch: &BranchRoute, param: &str) -> Option<(TraceStep, u16)> {
        let req = address(&branch.route, param, &Witness::default())?;
        let answer = self.send(&req)?;
        (answer.mock_id == branch.route.mock_id)
            .then(|| (step(req, None, String::new()), answer.status))
    }

    /// Run `trace`, then ask `branch` where the instance ended up.
    pub(super) fn run_then_ask(
        &mut self,
        machine: &CompiledMachine,
        trace: &[Move],
        branch: &BranchRoute,
    ) -> Option<(Replayed, TraceStep, u16)> {
        let replayed = self
            .run(machine, &Property::explore(), trace, &|run| {
                predicted_key(&branch.route, &run.param).as_deref() == Some(run.key.as_str())
            })
            .ok()?;
        let (step, status) = self.ask(branch, &replayed.param)?;
        Some((replayed, step, status))
    }

    /// Execute `trace` on one instance, checking after every step that the
    /// runtime is where the plan says, until a run `accept` agrees with.
    pub(super) fn run(
        &mut self,
        machine: &CompiledMachine,
        property: &Property,
        trace: &[Move],
        accept: &dyn Fn(&Replayed) -> bool,
    ) -> Result<Replayed, Divergence> {
        let mut first: Option<Divergence> = None;
        for param in key_candidates(machine, trace) {
            let diverged = match self.run_as(machine, property, trace, &param) {
                Ok(replayed) if accept(&replayed) => return Ok(replayed),
                Ok(_) => Divergence {
                    step: trace.len().saturating_sub(1),
                    reason: "the runtime took every step and the property held".to_string(),
                },
                Err(diverged) => diverged,
            };
            first.get_or_insert(diverged);
        }
        Err(first.unwrap_or(Divergence {
            step: 0,
            reason: "no instance to run it on".to_string(),
        }))
    }

    /// `param` fills every path parameter the trace leaves open, and with it
    /// the instance key of every route that takes its key from the request.
    fn run_as(
        &mut self,
        machine: &CompiledMachine,
        property: &Property,
        trace: &[Move],
        param: &str,
    ) -> Result<Replayed, Divergence> {
        self.reset();
        let at = |step: usize, reason: String| Divergence { step, reason };
        let mut key = trace
            .iter()
            .find_map(|mv| mv.event())
            .and_then(|event| machine.fire_routes.iter().find(|r| r.event == event))
            .map(|r| &r.route)
            .or_else(|| machine.branch_routes.first().map(|b| &b.route))
            .map_or_else(
                || Some(param.to_string()),
                |route| predicted_key(route, param),
            );
        if let Some(key) = &key {
            // An instance starts its first timer when it is first looked at.
            self.expect_state(machine, key, 0)
                .map_err(|reason| at(0, reason))?;
        }
        let mut out = Replayed {
            steps: Vec::with_capacity(trace.len()),
            key: String::new(),
            param: param.to_string(),
            over_http: !trace.is_empty(),
            truths: vec![observe(property, machine, None, 0, "", None)],
            waits: vec![0],
        };
        for (idx, mv) in trace.iter().enumerate() {
            let fail = |reason: String| at(idx, reason);
            self.wait(mv.waited());
            let (step, http, ctx) = match mv {
                Move::Event { .. } => self.fire(machine, mv, param, &mut key).map_err(fail)?,
                Move::Timer { .. } | Move::Idle { .. } => {
                    let key = key
                        .as_deref()
                        .ok_or_else(|| fail("which instance to watch is not known".to_string()))?;
                    let (step, http) = self.watch(machine, mv, param, key).map_err(fail)?;
                    (step, http, None)
                }
            };
            out.over_http &= http;
            out.steps.push(step);
            out.waits.push(mv.waited());
            out.truths.push(observe(
                property,
                machine,
                mv.event(),
                mv.target(),
                key.as_deref().unwrap_or(""),
                ctx.as_ref(),
            ));
        }
        out.key = key.unwrap_or_default();
        Ok(out)
    }

    fn expect_state(
        &self,
        machine: &CompiledMachine,
        key: &str,
        planned: usize,
    ) -> Result<(), String> {
        let expected = machine.state_name(machine.settled(planned));
        match self.machines.state_of(&machine.name, key) {
            Some(found) if found == expected => Ok(()),
            found => Err(format!(
                "instance `{key}` is in `{}`, not in `{expected}`",
                found.as_deref().unwrap_or("nothing")
            )),
        }
    }

    fn took(&self, machine: &CompiledMachine, from: usize, event: &str) -> bool {
        let edge = (
            LeanString::from(machine.name.as_str()),
            LeanString::from(machine.state_name(from)),
            LeanString::from(event),
        );
        self.machines.seen().edges.contains(&edge)
    }

    fn fire(
        &self,
        machine: &CompiledMachine,
        mv: &Move,
        param: &str,
        key: &mut Option<String>,
    ) -> Result<(TraceStep, bool, Option<RequestContext>), String> {
        let Move::Event {
            from,
            to,
            event,
            guard,
            from_global,
            witness,
            wait,
        } = mv
        else {
            return Err("not an event".to_string());
        };
        let witness = witness
            .as_ref()
            .ok_or_else(|| format!("no request is known to open `{event}`"))?;
        let mut note = format!(
            "{}: {} --{event}--> {}",
            machine.name,
            machine.state_name(*from),
            machine.state_name(*to)
        );
        if *wait > 0 {
            let _ = write!(note, " (after waiting {wait}ms, resetting timer)");
        }
        if let Some(guard) = guard {
            let _ = write!(note, " [guard: {guard}]");
        }
        if *from_global {
            let _ = write!(note, " (via global on.{event})");
        }
        let waited = (*wait > 0).then_some(*wait);

        let routes: Vec<&Route> = machine
            .fire_routes
            .iter()
            .filter(|r| r.event == *event)
            .map(|r| &r.route)
            .collect();
        if routes.is_empty() {
            let instance = key.as_deref().unwrap_or(param);
            let mut req = ConcreteRequest::new(
                "POST",
                format!("/__machine/{}/{instance}/{event}", machine.name),
            );
            witness.apply_to_request(&mut req);
            let ctx = super::guard::witness_context(witness);
            return match self
                .machines
                .fire_with_context(&machine.name, instance, event, Some(&ctx))
            {
                Fired::Moved { to: landed, .. } if landed == machine.state_name(*to) => {
                    Ok((step(req, waited, note), false, Some(ctx)))
                }
                other => Err(format!("firing `{event}` gave {other:?}")),
            };
        }

        let mut reason = format!("no request reaches a mock that fires `{event}`");
        for route in routes {
            let Some(req) = address(route, param, witness) else {
                continue;
            };
            let Some(answer) = self.send(&req) else {
                continue;
            };
            if answer.mock_id != route.mock_id {
                reason = format!(
                    "`{} {}` is answered by mock `{}`, not by `{}`",
                    req.method, req.url, answer.mock_id, route.mock_id
                );
                continue;
            }
            if key.is_none() {
                let mut live = self.machines.instances_of(&machine.name);
                if live.len() == 1 {
                    *key = live.pop().map(|snapshot| snapshot.key);
                }
            }
            let Some(instance) = key.as_deref() else {
                continue;
            };
            if let Err(found) = self.expect_state(machine, instance, *to) {
                reason = format!("after `{} {}`, {found}", req.method, req.url);
                continue;
            }
            if !self.took(machine, *from, event) {
                reason = format!("`{} {}` did not take the transition", req.method, req.url);
                continue;
            }
            // A self-loop leaves no trace in the state, so the edge has to be
            // one this very request opens on this very instance.
            if from == to
                && (predicted_key(route, param).as_deref() != Some(instance)
                    || !self
                        .machines
                        .can_fire(&machine.name, instance, event, Some(&answer.ctx)))
            {
                reason = format!("`{event}` leaves no trace that it fired");
                continue;
            }
            return Ok((step(req, waited, note), true, Some(answer.ctx)));
        }
        Err(reason)
    }

    fn watch(
        &self,
        machine: &CompiledMachine,
        mv: &Move,
        param: &str,
        key: &str,
    ) -> Result<(TraceStep, bool), String> {
        self.expect_state(machine, key, mv.target())?;
        let note = if let Move::Timer { from, to, delay } = mv {
            if !self.took(machine, *from, WAITED) {
                return Err(format!(
                    "the timer of `{}` did not fire",
                    machine.state_name(*from)
                ));
            }
            format!(
                "clock += {delay}ms; timer fired: {}: {} --after:{delay}ms--> {}",
                machine.name,
                machine.state_name(*from),
                machine.state_name(*to)
            )
        } else {
            format!(
                "clock += {}ms while `{}` stays in `{}`",
                mv.waited(),
                machine.name,
                machine.state_name(mv.target())
            )
        };
        let read = machine
            .branch_routes
            .iter()
            .filter(|b| predicted_key(&b.route, param).as_deref() == Some(key))
            .find_map(|b| self.ask(b, param));
        let http = read.is_some();
        let req = read.map_or_else(
            || ConcreteRequest::new("GET", format!("/__machine/{}/{key}", machine.name)),
            |(step, _)| step.request,
        );
        Ok((step(req, Some(mv.waited()), note), http))
    }
}

impl Replayed {
    /// After how many steps the property's monitor, run over what the runtime
    /// did, reports a violation.
    pub(super) fn first_violation(&self, property: &Property) -> Option<usize> {
        let mut monitor = Monitor::default();
        self.truths
            .iter()
            .zip(&self.waits)
            .position(|(truths, waited)| {
                let next = property.advance(monitor, *waited, *truths);
                monitor = next.monitor;
                next.bad
            })
    }

    /// Whether the obligation stays open from step `from` to the end.
    pub(super) fn stays_open(&self, property: &Property, from: usize) -> bool {
        let mut monitor = Monitor::default();
        let mut open = true;
        for (idx, (truths, waited)) in self.truths.iter().zip(&self.waits).enumerate() {
            monitor = property.advance(monitor, *waited, *truths).monitor;
            if idx >= from {
                open &= monitor.open;
            }
        }
        open
    }

    /// Present the first `shown` steps, which is the whole trace unless a loop
    /// was unrolled to run it.
    pub(super) fn counterexample(
        &self,
        machine: &CompiledMachine,
        summary: String,
        expected: &str,
        shown: usize,
        loop_start: Option<usize>,
    ) -> Counterexample {
        let mut steps: Vec<TraceStep> = self.steps.iter().take(shown).cloned().collect();
        if steps.is_empty() {
            steps.push(step(
                ConcreteRequest::new("GET", format!("/__machine/{}/{}", machine.name, self.key)),
                None,
                format!(
                    "initial state `{}.{}` already violates it",
                    machine.name,
                    machine.state_name(0)
                ),
            ));
        }
        if let Some(last) = steps.last_mut() {
            last.expected_note = Some(expected.to_string());
        }
        counterexample(summary, steps, loop_start, self.over_http)
    }
}

pub(super) fn counterexample(
    summary: String,
    steps: Vec<TraceStep>,
    loop_start: Option<usize>,
    self_verified: bool,
) -> Counterexample {
    let timeline_ascii = Some(timeline(&steps, loop_start));
    Counterexample {
        summary,
        steps,
        loop_start,
        self_verified,
        timeline_ascii,
        script: None,
    }
}

fn step(request: ConcreteRequest, waited: Option<u64>, note: String) -> TraceStep {
    TraceStep {
        request,
        advance_clock_ms: waited,
        expected_note: None,
        actual_note: Some(note),
    }
}

fn observe(
    property: &Property,
    machine: &CompiledMachine,
    event: Option<&str>,
    state: usize,
    key: &str,
    ctx: Option<&RequestContext>,
) -> Truths {
    let mut truths = [Truth::Unseen; 2];
    for (slot, predicate) in truths.iter_mut().zip(&property.predicates) {
        *slot = predicate.observe(event, state, machine.state_name(state), key, ctx);
    }
    truths
}

/// A copy that answers the same requests without running user code, sleeping
/// or failing at random.
fn replayable(def: &MockDefinition) -> MockDefinition {
    let mut def = def.clone();
    if def.response.body.is_handler() {
        def.response.body = BodySource::Inline(bytes::Bytes::new());
    }
    def.streaming = None;
    def.chaos = None;
    def.response.delay = None;
    def
}

/// The instance `route` addresses when open path parameters are `param`.
fn predicted_key(route: &Route, param: &str) -> Option<String> {
    match &route.key {
        KeyExpr::Literal(key) => Some(key.clone()),
        KeyExpr::Field(_) => Some(param.to_string()),
        KeyExpr::Computed => None,
    }
}

/// Keys worth trying: the one every route accepts, then the ones guards along
/// the trace ask for.
fn key_candidates(machine: &CompiledMachine, trace: &[Move]) -> Vec<String> {
    let mut out = vec![machine.instance_key.clone()];
    for mv in trace {
        let Move::Event {
            event,
            witness: Some(witness),
            ..
        } = mv
        else {
            continue;
        };
        let keyed_by = machine
            .fire_routes
            .iter()
            .filter(|r| r.event == *event)
            .filter_map(|r| match &r.route.key {
                KeyExpr::Field(path) => Some(path.clone()),
                _ => None,
            })
            .chain(std::iter::once(FieldPath(vec!["key".to_string()])));
        for path in keyed_by {
            if let Some(Operand::Json(JsonValue::String(key))) = witness.assignments.get(&path)
                && !key.is_empty()
                && !out.contains(key)
            {
                out.push(key.clone());
            }
        }
    }
    out
}

/// A request for `route` with its key and open path parameters set to `param`
/// and the rest of what `witness` fixes.
fn address(route: &Route, param: &str, witness: &Witness) -> Option<ConcreteRequest> {
    let mut req = route.base.clone()?;
    let mut witness = witness.clone();
    if let KeyExpr::Field(path) = &route.key {
        witness.assignments.insert(
            path.clone(),
            Operand::Json(JsonValue::String(param.to_string())),
        );
    }
    if let Some(regex) = &route.url_regex {
        let path = fill_regex(regex, &witness.captures(), param);
        let query = req.path_and_query().1.map(ToString::to_string);
        req.url = query.map_or_else(|| path.clone(), |query| format!("{path}?{query}"));
    }
    witness.apply_to_request(&mut req);
    Some(req)
}

/// The path a route regex describes, with each group replaced by its capture.
fn fill_regex(regex: &str, captures: &BTreeMap<String, String>, default: &str) -> String {
    let body = regex.strip_prefix('^').unwrap_or(regex);
    let body = body.strip_suffix('$').unwrap_or(body);
    let mut out = String::with_capacity(body.len());
    let mut chars = body.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => out.extend(chars.next()),
            '(' => {
                let mut group = String::new();
                let mut depth = 1usize;
                while let Some(inner) = chars.next() {
                    match inner {
                        '\\' => {
                            chars.next();
                            continue;
                        }
                        '(' => depth += 1,
                        ')' => depth -= 1,
                        _ => {}
                    }
                    if depth == 0 {
                        break;
                    }
                    group.push(inner);
                }
                let name = group
                    .strip_prefix("?P<")
                    .or_else(|| group.strip_prefix("?<"))
                    .and_then(|rest| rest.split('>').next());
                let value = name
                    .and_then(|n| captures.get(n))
                    .map_or(default, String::as_str);
                out.push_str(&urlencoding::encode(value));
            }
            other => out.push(other),
        }
    }
    if out.starts_with('/') {
        out
    } else {
        format!("/{out}")
    }
}

fn timeline(steps: &[TraceStep], loop_start: Option<usize>) -> String {
    let mut out = String::new();
    for (i, step) in steps.iter().enumerate() {
        let marker = if loop_start == Some(i) {
            "╔═[LOOP] "
        } else if loop_start.is_some_and(|ls| i > ls) {
            "║        "
        } else {
            "         "
        };
        let clock = step
            .advance_clock_ms
            .map_or_else(String::new, |ms| format!("[+{ms}ms] "));
        let note = step.actual_note.as_deref().unwrap_or("");
        let _ = writeln!(
            out,
            "{marker}#{i}: {clock}{} {}  // {note}",
            step.request.method, step.request.url
        );
    }
    if let Some(start) = loop_start {
        let _ = writeln!(out, "╚═══════════> repeats from step #{start}");
    }
    out
}
