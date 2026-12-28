//! What a registry declares about its machines, and who can move them.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use ferrimock::config::invariants::InvariantConfig;
use ferrimock::config::{MockCollectionConfig, MockConfig, machine_of};
use ferrimock::core::machine::{Edge, GuardSource, Machine, Machines, TIMER_CHAIN_CAP, Timer};
use ferrimock::engine::MockRegistry;
use ferrimock::types::{BodySource, MockDefinition, RequestContext, StreamingResponse, UrlPattern};
use rustc_hash::{FxHashMap, FxHashSet};
use serde_json::Value as JsonValue;

use super::guard::{
    FieldPath, GuardAnalysis, GuardExpr, GuardStatus, analyze_guard_expr, field_text,
    parse_guard_expr,
};
use crate::lattice::{LowerResult, RequestDomain};
use crate::sfa::{ByteSet, Sfa, extract_named_capture_patterns};
use crate::verdict::ConcreteRequest;

const FIRE_FUNCTIONS: [&str; 2] = ["machine_try_fire", "machine_fire"];
const AUTOMATON_STATES: usize = 4096;
const DEFAULT_KEY: &str = "ord-1";

#[derive(Debug, Clone)]
pub struct CompiledEdge {
    pub event: String,
    pub target: usize,
    pub guard: Option<String>,
    pub from_global: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct CompiledTimer {
    pub delay_ms: u64,
    pub target: usize,
}

#[derive(Debug, Clone)]
pub struct CompiledState {
    pub name: String,
    pub edges: Vec<CompiledEdge>,
    /// The timer the runtime takes, when the state has any.
    pub timer: Option<CompiledTimer>,
    /// The ones it never does, because `timer` always gets there first.
    pub shadowed: Vec<CompiledTimer>,
}

/// Which instance a route addresses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum KeyExpr {
    Literal(String),
    Field(FieldPath),
    Computed,
}

impl KeyExpr {
    fn from_template(raw: Option<&str>) -> Self {
        let Some(raw) = raw.map(str::trim) else {
            return Self::Literal(String::new());
        };
        if let Some(text) = string_literal(raw) {
            return Self::Literal(text);
        }
        match parse_guard_expr(raw) {
            Ok(GuardExpr::Truthy(path)) => Self::Field(path),
            _ => Self::Computed,
        }
    }

    /// The key `ctx` addresses, or `None` when it cannot be told.
    pub(crate) fn resolve(&self, ctx: &RequestContext) -> Option<String> {
        match self {
            Self::Literal(key) => Some(key.clone()),
            Self::Field(path) => field_text(path, ctx),
            Self::Computed => None,
        }
    }

    fn from_config(raw: Option<&str>) -> Self {
        let Some(raw) = raw.map(str::trim) else {
            return Self::Literal(String::new());
        };
        raw.strip_prefix("{{")
            .and_then(|rest| rest.strip_suffix("}}"))
            .map_or_else(
                || Self::Literal(raw.to_string()),
                |expr| Self::from_template(Some(expr)),
            )
    }
}

/// A mock that reads or moves a machine, and a request that reaches it.
#[derive(Debug, Clone)]
pub(crate) struct Route {
    pub(super) mock_id: String,
    pub(crate) key: KeyExpr,
    /// Regex source of the URL, whose groups carry the captures.
    pub(super) url_regex: Option<String>,
    /// `None` when no request matching the mock could be built.
    pub(crate) base: Option<ConcreteRequest>,
    /// `None` for a mock that was declared but never loaded.
    pub(crate) mock: Option<Arc<MockDefinition>>,
}

#[derive(Debug, Clone)]
pub(crate) struct FireRoute {
    pub(crate) event: String,
    /// The template handles a refused event itself, so a 2xx does not show
    /// that the event was taken.
    pub(crate) handles_refusal: bool,
    pub(crate) route: Route,
}

#[derive(Debug, Clone)]
pub(crate) struct BranchRoute {
    pub(crate) route: Route,
    pub(super) covered: BTreeSet<String>,
    /// Lowered from `responses`, which answers 501 for a state without an arm.
    pub(super) lowered: bool,
    /// The chain testing the state ends in an `else`.
    pub(super) has_else: bool,
}

#[derive(Debug, Clone)]
pub struct CompiledMachine {
    pub name: String,
    /// Whether it declares any move. One that does not is an ordering world
    /// records follow, and no request can move an instance of it.
    pub is_drawn: bool,
    pub states: Vec<CompiledState>,
    pub state_index: FxHashMap<String, usize>,
    pub guards: BTreeMap<String, GuardAnalysis>,
    /// Transitions to a state the machine does not have.
    pub undeclared_targets: Vec<String>,
    pub(super) declared: Machine,
    pub(crate) fire_routes: Vec<FireRoute>,
    pub(crate) branch_routes: Vec<BranchRoute>,
    /// Why events without a route of their own may still fire.
    pub(super) open_events: Option<String>,
    /// Why code outside the model may put an instance anywhere.
    pub(super) opaque: Option<String>,
    /// Captures the routes accept, narrowed to one shared instance key.
    pub(super) instance_key: String,
}

/// Who can fire an edge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum EventSource {
    Routed,
    /// No mock drives this machine, so whoever holds it may fire anything.
    Direct,
    /// Something that cannot be read statically may fire it.
    Open,
    Nobody,
}

impl CompiledMachine {
    #[must_use]
    pub fn has_event(&self, event: &str) -> bool {
        self.states
            .iter()
            .any(|st| st.edges.iter().any(|e| e.event == event))
    }

    #[must_use]
    pub fn state_name(&self, idx: usize) -> &str {
        self.states.get(idx).map_or("?", |st| st.name.as_str())
    }

    pub(super) fn source_of(&self, event: &str) -> EventSource {
        if self.fire_routes.iter().any(|r| r.event == event) {
            EventSource::Routed
        } else if self.fire_routes.is_empty() && self.open_events.is_none() {
            EventSource::Direct
        } else if self.open_events.is_some() || self.opaque.is_some() {
            EventSource::Open
        } else {
            EventSource::Nobody
        }
    }

    pub(crate) fn timer_of(&self, state: usize) -> Option<CompiledTimer> {
        self.states.get(state)?.timer
    }

    /// Where the runtime reports an instance that just arrived in `state`:
    /// timers of 0 ms are taken before anything can look.
    pub(crate) fn settled(&self, mut state: usize) -> usize {
        for _ in 0..TIMER_CHAIN_CAP {
            match self.timer_of(state) {
                Some(timer) if timer.delay_ms == 0 => state = timer.target,
                _ => break,
            }
        }
        state
    }

    /// Whether an event can still find an instance in `state`.
    ///
    /// A timer of 0 ms leaves first, unless the read ran out of timed moves
    /// exactly here.
    pub(super) fn accepts_events(&self, state: usize) -> bool {
        self.timer_of(state).is_none_or(|timer| timer.delay_ms > 0)
            || self.capped_reads().contains(&state)
    }

    /// States in which one read can stop because it hit the runtime's cap on
    /// timed moves, not because nothing was due.
    pub(super) fn capped_reads(&self) -> BTreeSet<usize> {
        (0..self.states.len())
            .filter_map(|start| {
                (0..TIMER_CHAIN_CAP)
                    .try_fold(start, |at, _| self.timer_of(at).map(|timer| timer.target))
            })
            .collect()
    }
}

/// Machines, invariants and routes of one registry.
#[derive(Debug, Clone)]
pub struct TefsmModel {
    pub machines: Vec<CompiledMachine>,
    pub invariants: Vec<InvariantConfig>,
}

impl TefsmModel {
    /// Compile what `registry` loaded, plus anything only `configs` declare.
    #[must_use]
    pub fn from_registry(registry: &MockRegistry, configs: &[MockCollectionConfig]) -> Self {
        let store = registry.machines();
        let mut declared: BTreeMap<String, Machine> = store
            .names()
            .into_iter()
            .filter_map(|name| {
                let machine = store.get(name.as_str())?;
                Some((name.to_string(), (*machine).clone()))
            })
            .collect();
        for (name, config) in configs.iter().filter_map(|c| c.machines.as_ref()).flatten() {
            if !declared.contains_key(name)
                && let Ok(machine) = machine_of(config)
            {
                declared.insert(name.clone(), machine);
            }
        }

        let drivers = Drivers::collect(registry, configs);
        let machines = declared
            .into_iter()
            .map(|(name, machine)| compile_machine(&name, machine, store, &drivers))
            .collect();

        let mut seen: FxHashSet<String> = FxHashSet::default();
        let invariants = registry
            .invariants()
            .into_iter()
            .chain(configs.iter().flat_map(|c| c.invariants.iter().cloned()))
            .filter(|inv| seen.insert(inv.id.to_string()))
            .collect();

        Self {
            machines,
            invariants,
        }
    }

    #[must_use]
    pub fn machine(&self, name: &str) -> Option<&CompiledMachine> {
        self.machines.iter().find(|m| m.name == name)
    }
}

fn compile_machine(
    name: &str,
    declared: Machine,
    store: &Machines,
    drivers: &Drivers,
) -> CompiledMachine {
    let state_index: FxHashMap<String, usize> = declared
        .states()
        .iter()
        .enumerate()
        .rev()
        .map(|(idx, st)| (st.name.to_string(), idx))
        .collect();

    let mut undeclared_targets = Vec::new();
    // The runtime reads an instance held in a state it does not know as one
    // that has not started.
    let mut target_of = |from: &str, target: &str| {
        state_index.get(target).copied().unwrap_or_else(|| {
            undeclared_targets.push(format!("{from} -> {target}"));
            0
        })
    };

    let mut states = Vec::with_capacity(declared.states().len());
    let mut guard_names: BTreeSet<String> =
        declared.guards().keys().map(ToString::to_string).collect();
    for st in declared.states() {
        let mut edges: Vec<CompiledEdge> = Vec::new();
        let own = st.on.iter().map(|e| (e, false));
        let global = declared.global().iter().map(|e| (e, true));
        for (edge, from_global) in own.chain(global) {
            // `Machine::edge` answers with the first edge an event names.
            if edges.iter().any(|e| e.event == edge.event.as_str()) {
                continue;
            }
            guard_names.extend(edge.guard.iter().map(ToString::to_string));
            edges.push(compile_edge(edge, from_global, &mut |to| {
                target_of(st.name.as_str(), to)
            }));
        }
        let next = st.next_timer();
        let mut compile_timer = |timer: &Timer| CompiledTimer {
            delay_ms: u64::try_from(timer.after.as_millis()).unwrap_or(u64::MAX),
            target: target_of(st.name.as_str(), timer.target.as_str()),
        };
        let timer = next.map(&mut compile_timer);
        let shadowed = st
            .after
            .iter()
            .filter(|t| next.is_some_and(|n| !std::ptr::eq(*t, n)))
            .map(compile_timer)
            .collect();
        states.push(CompiledState {
            name: st.name.to_string(),
            edges,
            timer,
            shadowed,
        });
    }

    let guards = guard_names
        .into_iter()
        .map(|guard| {
            let source = match store.guard_source(name, &guard) {
                GuardSource::Undefined => declared
                    .guard_expr(&guard)
                    .map_or(GuardSource::Undefined, |e| {
                        GuardSource::Expression(e.into())
                    }),
                known => known,
            };
            let analysis = match source {
                GuardSource::Expression(expr) => analyze_guard_expr(&guard, expr.as_str()),
                GuardSource::Callback => {
                    GuardAnalysis::opaque(&guard, "a registered callback decides it")
                }
                GuardSource::Undefined => GuardAnalysis {
                    name: guard.clone(),
                    source: None,
                    parsed: None,
                    status: GuardStatus::Unsatisfiable {
                        detail: "nothing defines it, and an undefined guard refuses every event"
                            .to_string(),
                    },
                },
            };
            (guard, analysis)
        })
        .collect();

    let fire_routes = drivers.fire.get(name).cloned().unwrap_or_default();
    let branch_routes = drivers.branch.get(name).cloned().unwrap_or_default();
    let instance_key = shared_instance_key(
        fire_routes
            .iter()
            .map(|r| &r.route)
            .chain(branch_routes.iter().map(|r| &r.route)),
    );
    CompiledMachine {
        name: name.to_string(),
        is_drawn: declared.is_drawn(),
        states,
        state_index,
        guards,
        undeclared_targets,
        declared,
        fire_routes,
        branch_routes,
        open_events: drivers
            .open_everywhere
            .clone()
            .or_else(|| drivers.open.get(name).cloned()),
        opaque: drivers.opaque.clone(),
        instance_key,
    }
}

fn compile_edge(
    edge: &Edge,
    from_global: bool,
    target_of: &mut dyn FnMut(&str) -> usize,
) -> CompiledEdge {
    CompiledEdge {
        event: edge.event.to_string(),
        target: target_of(edge.target.as_str()),
        guard: edge.guard.as_ref().map(ToString::to_string),
        from_global,
    }
}

// --- Who moves the machines ---

#[derive(Debug, Default)]
struct Drivers {
    fire: BTreeMap<String, Vec<FireRoute>>,
    branch: BTreeMap<String, Vec<BranchRoute>>,
    /// Machines an event computed at request time is fired on.
    open: BTreeMap<String, String>,
    /// The same, when not even the machine is known.
    open_everywhere: Option<String>,
    opaque: Option<String>,
}

impl Drivers {
    fn collect(registry: &MockRegistry, configs: &[MockCollectionConfig]) -> Self {
        let mut out = Self::default();
        let by_id: FxHashMap<&str, &MockConfig> = configs
            .iter()
            .flat_map(|c| &c.mocks)
            .map(|m| (m.id.as_str(), m))
            .collect();

        let mut mocks = registry.get_all_mocks_in_registration_order();
        mocks.retain(|def| def.enabled);
        mocks.sort_by(|a, b| a.id.cmp(&b.id));
        let loaded: FxHashSet<String> = mocks.iter().map(|def| def.id.to_string()).collect();
        for def in &mocks {
            out.read_definition(def, &by_id);
        }

        for collection in configs.iter().filter(|c| c.enabled) {
            if mentions_fire(&format!("{:?}", collection.world)) {
                out.open_everywhere
                    .get_or_insert_with(|| "a `world:` template fires machine events".to_string());
            }
            for mock in &collection.mocks {
                if mock.enabled && !loaded.contains(mock.id.as_str()) {
                    out.read_unloaded_config(mock);
                }
            }
        }
        out
    }

    fn read_definition(&mut self, def: &MockDefinition, configs: &FxHashMap<&str, &MockConfig>) {
        let id = def.id.to_string();
        let runs_code = def.response.body.is_handler()
            || matches!(
                def.streaming,
                Some(
                    StreamingResponse::SseHandler(_)
                        | StreamingResponse::DynamicStream(_)
                        | StreamingResponse::WsHandler(_)
                )
            );
        if runs_code {
            // Closures the engine builds from a config (`serve:`, `ai:`, `mcp:`)
            // can only do what the config says; anything else is user code.
            let mount = id.split('#').next().unwrap_or(&id);
            match configs.get(id.as_str()).or_else(|| configs.get(mount)) {
                Some(config) if !mentions_fire(&format!("{config:?}")) => {}
                Some(_) => {
                    self.open_everywhere.get_or_insert_with(|| {
                        format!("a template inside mock `{id}` fires machine events")
                    });
                }
                None => {
                    self.opaque
                        .get_or_insert_with(|| format!("mock `{id}` runs a handler"));
                }
            }
        }

        let mut rest = def.clone();
        let body = std::mem::replace(
            &mut rest.response.body,
            BodySource::Inline(bytes::Bytes::new()),
        );
        if mentions_fire(&format!("{rest:?}")) {
            self.open_everywhere.get_or_insert_with(|| {
                format!("mock `{id}` fires machine events outside its response body")
            });
        }
        if let BodySource::Template { source, .. } = &body {
            let route = |key| route_of(def, key);
            self.read_template(&id, source, &route);
        }
    }

    fn read_template(&mut self, id: &str, source: &str, route: &dyn Fn(KeyExpr) -> Route) {
        for call in fire_calls(source) {
            match (call.machine, call.event) {
                (Some(machine), Some(event)) => {
                    self.fire.entry(machine).or_default().push(FireRoute {
                        event,
                        handles_refusal: source.contains("_fire_result"),
                        route: route(call.key),
                    });
                }
                (Some(machine), None) => {
                    self.open.entry(machine).or_insert_with(|| {
                        format!("mock `{id}` fires an event computed at request time")
                    });
                }
                (None, _) => {
                    self.open_everywhere.get_or_insert_with(|| {
                        format!("mock `{id}` fires a machine computed at request time")
                    });
                }
            }
        }
        for (machine, branch) in state_branches(source) {
            self.branch.entry(machine).or_default().push(BranchRoute {
                route: route(branch.key),
                covered: branch.covered,
                lowered: branch.lowered,
                has_else: branch.has_else,
            });
        }
    }

    fn read_unloaded_config(&mut self, mock: &MockConfig) {
        let route = |key| Route {
            mock_id: mock.id.to_string(),
            key,
            url_regex: None,
            base: None,
            mock: None,
        };
        if let Some(machine) = &mock.machine {
            let key = || KeyExpr::from_config(machine.key.as_deref());
            if let Some(event) = &machine.fire {
                self.fire
                    .entry(machine.name.clone())
                    .or_default()
                    .push(FireRoute {
                        event: event.clone(),
                        handles_refusal: true,
                        route: route(key()),
                    });
            }
            if let Some(responses) = &mock.responses {
                self.branch
                    .entry(machine.name.clone())
                    .or_default()
                    .push(BranchRoute {
                        route: route(key()),
                        covered: responses.keys().cloned().collect(),
                        lowered: true,
                        has_else: false,
                    });
            }
        }
        if mentions_fire(&format!("{mock:?}")) {
            self.open_everywhere.get_or_insert_with(|| {
                format!("mock `{}` was not loaded and fires machine events", mock.id)
            });
        }
    }
}

fn mentions_fire(text: &str) -> bool {
    FIRE_FUNCTIONS.iter().any(|name| text.contains(name))
}

fn route_of(def: &MockDefinition, key: KeyExpr) -> Route {
    let base = match RequestDomain::from_mock(def, AUTOMATON_STATES) {
        LowerResult::Domain(domain) => domain.synthesize_witness(),
        LowerResult::Unsat(_) | LowerResult::Unchecked(_) => None,
    };
    let url_regex = match def.request.url_patterns.first() {
        Some(UrlPattern::Regex(re)) => Some(re.as_str().to_string()),
        _ => None,
    };
    Route {
        mock_id: def.id.to_string(),
        key,
        url_regex,
        base,
        mock: Some(Arc::new(def.clone())),
    }
}

/// One key every route's capture pattern accepts, so a trace can address the
/// same instance through all of them.
fn shared_instance_key<'a>(routes: impl Iterator<Item = &'a Route>) -> String {
    let mut accepted: Option<Sfa> = None;
    for route in routes {
        let (KeyExpr::Field(path), Some(regex)) = (&route.key, &route.url_regex) else {
            continue;
        };
        let [root, name] = path.0.as_slice() else {
            continue;
        };
        if root != "captures" {
            continue;
        }
        let Some(pattern) = extract_named_capture_patterns(regex).remove(name) else {
            continue;
        };
        if let Ok(sfa) = Sfa::from_regex(&pattern, AUTOMATON_STATES) {
            accepted = Some(match accepted.take() {
                None => sfa,
                Some(held) => held.intersect(&sfa, AUTOMATON_STATES).unwrap_or(held),
            });
        }
    }
    let Some(sfa) = accepted else {
        return DEFAULT_KEY.to_string();
    };
    if let Some(plain) = [DEFAULT_KEY, "1"].into_iter().find(|key| sfa.accepts(key)) {
        return plain.to_string();
    }
    let mut avoid = ByteSet::range(0x00, 0x20);
    for byte in *b"/?#" {
        avoid.insert(byte);
    }
    sfa.shortest_witness_avoiding(avoid)
        .filter(|key| !key.is_empty())
        .unwrap_or_else(|| DEFAULT_KEY.to_string())
}

// --- Reading templates ---

struct FireCall {
    machine: Option<String>,
    event: Option<String>,
    key: KeyExpr,
}

fn fire_calls(template: &str) -> Vec<FireCall> {
    FIRE_FUNCTIONS
        .iter()
        .flat_map(|name| calls_of(template, name))
        .map(|(_, args)| {
            let args = args.map_or_default(named_args);
            let literal = |name: &str| args.get(name).and_then(|raw| string_literal(raw));
            FireCall {
                machine: literal("machine"),
                event: literal("event"),
                key: KeyExpr::from_template(args.get("key").copied()),
            }
        })
        .collect()
}

/// Every mention of `name` as a whole word, with its argument list when it is
/// followed by a balanced one.
fn calls_of<'a>(template: &'a str, name: &str) -> Vec<(usize, Option<&'a str>)> {
    let word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    template
        .match_indices(name)
        .filter_map(|(at, _)| {
            let before = template.get(..at)?;
            let after = template.get(at + name.len()..)?;
            if before.chars().next_back().is_some_and(word)
                || after.chars().next().is_some_and(word)
            {
                return None;
            }
            let args = after
                .trim_start()
                .strip_prefix('(')
                .and_then(balanced_prefix);
            Some((at, args))
        })
        .collect()
}

/// Walk `text` outside string literals, handing each character its nesting depth.
fn scan_code(text: &str, mut visit: impl FnMut(usize, char, usize) -> bool) {
    let mut depth = 0usize;
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for (at, c) in text.char_indices() {
        if let Some(open) = quote {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == open {
                quote = None;
            }
            continue;
        }
        match c {
            '"' | '\'' => quote = Some(c),
            ')' | ']' | '}' => {
                if !visit(at, c, depth) {
                    return;
                }
                depth = depth.saturating_sub(1);
                continue;
            }
            _ => {}
        }
        if !visit(at, c, depth) {
            return;
        }
        if matches!(c, '(' | '[' | '{') {
            depth += 1;
        }
    }
}

fn balanced_prefix(text: &str) -> Option<&str> {
    let mut end = None;
    scan_code(text, |at, c, depth| {
        if c == ')' && depth == 0 {
            end = Some(at);
            return false;
        }
        true
    });
    text.get(..end?)
}

fn named_args(args: &str) -> BTreeMap<&str, &str> {
    let mut commas = Vec::new();
    scan_code(args, |at, c, depth| {
        if c == ',' && depth == 0 {
            commas.push(at);
        }
        true
    });
    commas.push(args.len());
    let mut start = 0usize;
    let mut out = BTreeMap::new();
    for end in commas {
        if let Some((name, value)) = args.get(start..end).and_then(|arg| arg.split_once('=')) {
            out.insert(name.trim(), value.trim());
        }
        start = end + 1;
    }
    out
}

/// The text of `raw` when it is one string literal and nothing else.
fn string_literal(raw: &str) -> Option<String> {
    match parse_guard_expr(&format!("x == {}", raw.trim())).ok()? {
        GuardExpr::Compare {
            rhs: super::guard::GuardAtom::Lit(JsonValue::String(text)),
            ..
        } => Some(text),
        _ => None,
    }
}

struct StateBranch {
    key: KeyExpr,
    covered: BTreeSet<String>,
    lowered: bool,
    has_else: bool,
}

fn state_branches(template: &str) -> Vec<(String, StateBranch)> {
    let mut out: BTreeMap<String, StateBranch> = BTreeMap::new();
    for (at, args) in calls_of(template, "machine_state") {
        let args = args.map_or_default(named_args);
        let Some(machine) = args.get("machine").and_then(|raw| string_literal(raw)) else {
            continue;
        };
        let bound = template.get(..at).and_then(assigned_name);
        let chains = IfChains::testing(template, bound.unwrap_or("machine_state"));
        if !chains.found {
            continue;
        }
        out.entry(machine).or_insert_with(|| StateBranch {
            key: KeyExpr::from_template(args.get("key").copied()),
            covered: chains.compared,
            lowered: template.contains("has no response for this state"),
            has_else: chains.has_else,
        });
    }
    out.into_iter().collect()
}

/// `at` in `{% set at = `, given everything before the value.
fn assigned_name(before: &str) -> Option<&str> {
    let name = before.trim_end().strip_suffix('=')?.trim_end();
    let word = name.split_whitespace().next_back()?;
    word.chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_')
        .then_some(word)
}

/// The `if` chains of a template whose conditions read one name.
#[derive(Default)]
struct IfChains {
    found: bool,
    has_else: bool,
    compared: BTreeSet<String>,
}

impl IfChains {
    fn testing(template: &str, name: &str) -> Self {
        struct Block {
            tests: bool,
            has_else: bool,
        }
        let mut out = Self::default();
        let mut open: Vec<Block> = Vec::new();
        for tag in template.split("{%").skip(1) {
            let Some(tag) = tag.split("%}").next() else {
                continue;
            };
            let tag = tag.trim_matches(|c: char| c == '-' || c.is_whitespace());
            let (word, condition) = tag.split_once(char::is_whitespace).unwrap_or((tag, ""));
            let tests = !calls_of(condition, name).is_empty();
            match word {
                "if" => open.push(Block {
                    tests,
                    has_else: false,
                }),
                "for" => open.push(Block {
                    tests: false,
                    has_else: false,
                }),
                "elif" => {
                    if let Some(block) = open.last_mut() {
                        block.tests |= tests;
                    }
                }
                "else" => {
                    if let Some(block) = open.last_mut() {
                        block.has_else = true;
                    }
                }
                "endif" | "endfor" => {
                    if let Some(block) = open.pop()
                        && block.tests
                    {
                        out.found = true;
                        out.has_else |= block.has_else;
                    }
                }
                _ => {}
            }
            if tests && matches!(word, "if" | "elif") {
                out.compared.extend(string_literals(condition));
            }
        }
        out
    }
}

fn string_literals(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find(['"', '\'']) {
        let Some(quoted) = rest.get(start..) else {
            break;
        };
        let quote = if quoted.starts_with('"') { '"' } else { '\'' };
        let Some(end) = quoted.get(1..).and_then(|inner| inner.find(quote)) else {
            break;
        };
        out.extend(quoted.get(1..=end).map(ToString::to_string));
        rest = quoted.get(end + 2..).unwrap_or("");
    }
    out
}
