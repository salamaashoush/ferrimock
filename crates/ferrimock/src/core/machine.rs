//! What something is doing now, and what it is allowed to do next.
//!
//! A machine is named states and the edges between them. Nothing here knows
//! about entities, fields or requests: a record's `status` column, a mocked
//! order's progress across three routes, and a websocket session are the same
//! shape, and they were three separate mechanisms because this one had no name.
//!
//! Edges are optional, and their absence means something specific. A machine
//! that declares none is *monotone* — its states are in order and a move to an
//! earlier one is refused — which is what a lifecycle read off a `world.states`
//! block has always meant. A machine that declares them is a graph, and only
//! the moves it names are allowed. The distinction matters beyond enforcement:
//! a declared edge set can be counted, so "this transition was never taken" is
//! answerable, and an ordering cannot be, because its edges are implied rather
//! than written.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use lean_string::LeanString;
use parking_lot::{Mutex, MutexGuard, RwLock};
use rustc_hash::{FxHashMap, FxHashSet};
use serde_json::Value as JsonValue;

use crate::core::PersistenceStore;
use crate::fake_data::distribution;
use crate::types::RequestContext;

/// Callback guard evaluated when an edge names a guard.
///
/// Receives the machine instance key and the optional live HTTP [`RequestContext`].
pub type GuardFn = Arc<dyn Fn(&str, Option<&RequestContext>) -> bool + Send + Sync>;

/// Error returned when forcing a machine instance into an invalid state or
/// targeting an undeclared machine.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum MachineError {
    #[error("no machine `{0}` is declared")]
    NoSuchMachine(String),
    #[error("machine `{machine}` has no state `{state}`")]
    NoSuchState { machine: String, state: String },
}

/// Snapshot of a single live machine instance.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InstanceSnapshot {
    pub key: String,
    pub state: String,
    pub since_ms: u64,
    pub allowed_events: Vec<String>,
}

/// Summary of one declared machine for inspection APIs.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MachineSummary {
    pub name: String,
    pub initial: Option<String>,
    pub states: Vec<String>,
    pub instance_count: usize,
    pub guards: Vec<String>,
}

/// State and edge coverage across all declared machines.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MachineCoverage {
    pub reached_states: Vec<String>,
    pub unreached_states: Vec<String>,
    pub taken_edges: Vec<String>,
    pub untaken_edges: Vec<String>,
}

/// A set of named states, and the moves between them.
#[derive(Debug, Clone, PartialEq)]
pub struct Machine {
    states: Vec<State>,
    /// Moves available from every state, unless a state names the same event
    /// itself.
    ///
    /// This is what hierarchy is usually reached for: `cancel` working from
    /// anywhere active, without repeating the edge on every state. Nesting buys
    /// the same concision at the cost of transition resolution up a tree and
    /// entry/exit ordering, which is also what makes "which states were never
    /// reached" hard to answer — and answering that is the reason the edges are
    /// declared at all.
    on: Vec<Edge>,
    /// Declarative Tera boolean guard expressions authored alongside the
    /// machine (`guards: { has_stock: "body_json.qty <= 10" }`).
    guards: FxHashMap<LeanString, LeanString>,
}

/// One state, and what being in it means for everything else.
#[derive(Debug, Clone, PartialEq)]
pub struct State {
    pub name: LeanString,
    /// How much of a generated population sits here.
    ///
    /// Only a census reads this. A machine driving requests has one instance
    /// per key and no population to distribute.
    pub weight: f64,
    /// Fields that hold nothing while this is the state. An order that has not
    /// shipped has no `shipped_at`, and a payload carrying one is a
    /// contradiction rather than an unlikely value.
    pub empty: Vec<LeanString>,
    /// The moves this state names. Empty everywhere means the machine is
    /// ordered rather than drawn.
    pub on: Vec<Edge>,
    /// Moves that happen on their own once an instance has sat here long
    /// enough. A job that finishes after five seconds is closer to what a real
    /// one does than a job that finishes after three polls.
    pub after: Vec<Timer>,
}

impl State {
    /// The timer that ends this state if no event does.
    ///
    /// The soonest, because a state naming two means the earlier one already
    /// happened; the first declared when two are due together.
    #[must_use]
    pub fn next_timer(&self) -> Option<&Timer> {
        self.after.iter().min_by_key(|timer| timer.after)
    }
}

/// A move that needs no event, only time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Timer {
    pub after: std::time::Duration,
    pub target: LeanString,
}

/// One named move out of a state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Edge {
    pub event: LeanString,
    pub target: LeanString,
    /// A condition resolved outside this module, by name. A guard is opaque
    /// here on purpose: the *edge* stays visible to anything counting them
    /// even when whether it fires is someone else's question.
    pub guard: Option<LeanString>,
}

/// What a machine says about one attempted move.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Move {
    Allowed,
    /// The target names no state this machine has.
    NoSuchState,
    /// The move is backwards through an ordered machine.
    Backward,
    /// The move is not an edge this machine declares.
    Undeclared,
}

impl Machine {
    #[must_use]
    pub fn new(states: Vec<State>) -> Self {
        Self {
            states,
            on: Vec::new(),
            guards: FxHashMap::default(),
        }
    }

    /// The same machine, with moves available from anywhere.
    #[must_use]
    pub fn with_global(mut self, on: Vec<Edge>) -> Self {
        self.on = on;
        self
    }

    /// The same machine, with declarative Tera boolean guard expressions.
    #[must_use]
    pub fn with_guards(
        mut self,
        guards: impl IntoIterator<Item = (LeanString, LeanString)>,
    ) -> Self {
        self.guards = guards.into_iter().collect();
        self
    }

    #[must_use]
    pub fn guards(&self) -> &FxHashMap<LeanString, LeanString> {
        &self.guards
    }

    #[must_use]
    pub fn guard_expr(&self, name: &str) -> Option<&str> {
        self.guards.get(name).map(LeanString::as_str)
    }

    #[must_use]
    pub fn global(&self) -> &[Edge] {
        &self.on
    }

    #[must_use]
    pub fn states(&self) -> &[State] {
        &self.states
    }

    #[must_use]
    pub fn position_of(&self, state: &str) -> Option<usize> {
        self.states.iter().position(|held| held.name == state)
    }

    #[must_use]
    pub fn state(&self, at: usize) -> Option<&State> {
        self.states.get(at)
    }

    #[must_use]
    pub fn get(&self, name: &str) -> Option<&State> {
        self.states.iter().find(|held| held.name == name)
    }

    /// Where an instance of this machine starts.
    ///
    /// The first state, because a machine is written in the order it happens.
    /// A population drawn for an entity does not use this — it draws by weight,
    /// since a census is a snapshot of things at every stage rather than a
    /// cohort that all began at once.
    #[must_use]
    pub fn initial(&self) -> Option<&State> {
        self.states.first()
    }

    /// The edge one event takes out of one state.
    ///
    /// A state's own edge wins over a machine-wide one of the same name, so a
    /// state that has to handle `cancel` differently just says so.
    #[must_use]
    pub fn edge(&self, from: &str, event: &str) -> Option<&Edge> {
        let state = self.get(from)?;
        state
            .on
            .iter()
            .find(|edge| edge.event == event)
            .or_else(|| self.on.iter().find(|edge| edge.event == event))
    }

    /// Every move out of a state: its own, plus the machine-wide ones it does
    /// not shadow. This is what coverage counts.
    pub fn edges_from<'a>(&'a self, from: &'a str) -> impl Iterator<Item = &'a Edge> + 'a {
        let own = self.get(from).map_or(&[][..], |state| state.on.as_slice());
        own.iter().chain(
            self.on
                .iter()
                .filter(move |wide| !own.iter().any(|edge| edge.event == wide.event)),
        )
    }

    /// Whether anything names an edge, which is what separates a graph from an
    /// ordering.
    #[must_use]
    pub fn is_drawn(&self) -> bool {
        !self.on.is_empty()
            || self
                .states
                .iter()
                .any(|state| !state.on.is_empty() || !state.after.is_empty())
    }

    /// Whether moving to `to` is allowed, from `from` or from nowhere.
    ///
    /// A record that holds no state yet can be written into any of them: it is
    /// arriving, not moving.
    #[must_use]
    pub fn allows(&self, from: Option<&str>, to: &str) -> Move {
        let Some(to_at) = self.position_of(to) else {
            return Move::NoSuchState;
        };
        let Some(from) = from else {
            return Move::Allowed;
        };
        let Some(from_at) = self.position_of(from) else {
            return Move::Allowed;
        };
        if self.is_drawn() {
            let declared = self
                .state(from_at)
                .map(|state| state.name.clone())
                .is_some_and(|name| {
                    self.edges_from(name.as_str()).any(|edge| edge.target == to)
                        || self
                            .get(name.as_str())
                            .is_some_and(|state| state.after.iter().any(|t| t.target == to))
                });
            return if declared {
                Move::Allowed
            } else {
                Move::Undeclared
            };
        }
        if to_at < from_at {
            Move::Backward
        } else {
            Move::Allowed
        }
    }

    /// Which state one draw lands in, given what each weighs.
    ///
    /// The weights are the caller's, not a prior: a lifecycle's shape is domain
    /// knowledge, and guessing at it from declaration order is the one thing
    /// that reliably gets it wrong.
    #[must_use]
    pub fn weighted(&self, derived: u64) -> Option<&State> {
        let total: f64 = self.states.iter().map(|state| state.weight.max(0.0)).sum();
        if total <= 0.0 {
            return self.states.first();
        }
        let target = distribution::unit(derived) * total;
        let mut carried = 0.0;
        for state in &self.states {
            carried += state.weight.max(0.0);
            if carried >= target {
                return Some(state);
            }
        }
        self.states.last()
    }
}

/// What firing an event did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fired {
    Moved {
        from: LeanString,
        to: LeanString,
    },
    /// Nothing leads out of here on that event.
    NoEdge {
        from: LeanString,
    },
    /// The edge is there and its guard said no.
    Refused {
        from: LeanString,
        guard: LeanString,
    },
    NoSuchMachine,
}

/// What a run has actually exercised.
///
/// Counted rather than derived, because the point of declaring edges is that
/// they can be counted: a state nothing reached and an edge nothing took are
/// answerable questions here and are not answerable at all when the edges are
/// implied by an ordering.
#[derive(Debug, Clone, Default)]
pub struct Seen {
    pub states: FxHashSet<(LeanString, LeanString)>,
    pub edges: FxHashSet<(LeanString, LeanString, LeanString)>,
}

/// Where a named guard gets its answer from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GuardSource {
    /// A registered [`GuardFn`]: nothing but calling it says what it decides.
    Callback,
    /// A Tera boolean expression.
    Expression(LeanString),
    /// Nothing defines it, so the edge never opens.
    Undefined,
}

/// How many timed moves one read of an instance takes at most, which is what
/// stops a cycle of timers from spinning.
pub const TIMER_CHAIN_CAP: usize = 32;

const INSTANCE_LOCK_STRIPES: usize = 64;

struct InstanceLockTable {
    stripes: [Mutex<()>; INSTANCE_LOCK_STRIPES],
    fallback: Mutex<()>,
}

impl Default for InstanceLockTable {
    fn default() -> Self {
        Self {
            stripes: std::array::from_fn(|_| Mutex::new(())),
            fallback: Mutex::new(()),
        }
    }
}

impl InstanceLockTable {
    fn lock(&self, machine: &str, key: &str) -> MutexGuard<'_, ()> {
        use std::hash::{Hash, Hasher};
        let mut hasher = rustc_hash::FxHasher::default();
        machine.hash(&mut hasher);
        key.hash(&mut hasher);
        let idx = usize::try_from(hasher.finish() % (INSTANCE_LOCK_STRIPES as u64)).unwrap_or(0);
        self.stripes.get(idx).unwrap_or(&self.fallback).lock()
    }
}

/// The machines something declared, and where each instance of them is.
///
/// Instances live in a [`PersistenceStore`] rather than in a census: a census
/// is a known population derived from a seed, and a machine instance does not
/// exist until a request asks for one, with no meaningful count and a key the
/// caller chose.
pub struct Machines {
    /// Behind a lock and merged rather than replaced, because a directory holds
    /// several collections and each may declare its own: installing one
    /// collection's machines by overwriting the map made whichever loaded last
    /// the only one that existed. Instances live beside this and outlive a
    /// redeclaration, so a hot reload does not put every order back at the
    /// start.
    declared: RwLock<FxHashMap<LeanString, Arc<Machine>>>,
    /// Those that code declared, which no file can take back.
    of_code: RwLock<rustc_hash::FxHashSet<LeanString>>,
    instances: PersistenceStore,
    /// Striped per-`(machine, key)` lock serializing state reads/timer
    /// advances, guard evaluation, and state writes so concurrent events on
    /// the same instance cannot both transition from the same source state.
    instance_locks: InstanceLockTable,
    seen: RwLock<Seen>,
    /// Programmatic callback guards keyed by `(machine, guard_name)`.
    guards: RwLock<FxHashMap<(LeanString, LeanString), GuardFn>>,
    /// Declarative Tera boolean expression guards keyed by `(machine, guard_name)`.
    expr_guards: RwLock<FxHashMap<(LeanString, LeanString), LeanString>>,
    /// Milliseconds to read instead of the wall clock.
    clock: Option<Arc<AtomicU64>>,
}

impl std::fmt::Debug for Machines {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Machines")
            .field("declared", &self.declared)
            .field("instances", &self.instances)
            .field("seen", &self.seen)
            .field("guards_count", &self.guards.read().len())
            .field("expr_guards_count", &self.expr_guards.read().len())
            .finish_non_exhaustive()
    }
}

impl Machines {
    #[must_use]
    pub fn new(declared: impl IntoIterator<Item = (LeanString, Machine)>) -> Self {
        Self {
            declared: RwLock::new(
                declared
                    .into_iter()
                    .map(|(name, machine)| (name, Arc::new(machine)))
                    .collect(),
            ),
            of_code: RwLock::default(),
            instances: PersistenceStore::new(),
            instance_locks: InstanceLockTable::default(),
            seen: RwLock::new(Seen::default()),
            guards: RwLock::new(FxHashMap::default()),
            expr_guards: RwLock::new(FxHashMap::default()),
            clock: None,
        }
    }

    /// The same machines on a clock the caller moves, in milliseconds.
    ///
    /// Every timer and every `since` reads it, so a timed run can be replayed
    /// exactly and without waiting.
    #[must_use]
    pub fn with_clock(mut self, clock: Arc<AtomicU64>) -> Self {
        self.clock = Some(clock);
        self
    }

    fn now(&self) -> u64 {
        self.clock
            .as_ref()
            .map_or_else(now_millis, |clock| clock.load(Ordering::SeqCst))
    }

    /// Register a programmatic callback guard for `(machine, name)`.
    ///
    /// Takes precedence over any declarative expression guard of the same name.
    pub fn register_guard(
        &self,
        machine: impl Into<LeanString>,
        name: impl Into<LeanString>,
        f: GuardFn,
    ) {
        self.guards.write().insert((machine.into(), name.into()), f);
    }

    /// Register a declarative Tera boolean expression guard for `(machine, name)`.
    ///
    /// Evaluated against the live [`RequestContext`] (`body_json`, `headers`,
    /// `captures`, `query`, `method`, `uri`, `path`, `body`, `vars`) plus `key`.
    pub fn register_expr_guard(
        &self,
        machine: impl Into<LeanString>,
        name: impl Into<LeanString>,
        expr: impl Into<LeanString>,
    ) {
        self.expr_guards
            .write()
            .insert((machine.into(), name.into()), expr.into());
    }

    /// What decides guard `name` on `machine`.
    ///
    /// Resolution order:
    /// 1. Programmatic [`GuardFn`] registered via [`Self::register_guard`].
    /// 2. Runtime declarative expression registered via [`Self::register_expr_guard`].
    /// 3. Declarative expression declared on the [`Machine`] itself (e.g. YAML `guards:`).
    #[must_use]
    pub fn guard_source(&self, machine: &str, name: &str) -> GuardSource {
        let lookup = (LeanString::from(machine), LeanString::from(name));
        if self.guards.read().contains_key(&lookup) {
            return GuardSource::Callback;
        }
        let registered = self.expr_guards.read().get(&lookup).cloned();
        registered
            .or_else(|| {
                self.declared
                    .read()
                    .get(machine)
                    .and_then(|m| m.guard_expr(name).map(LeanString::from))
            })
            .map_or(GuardSource::Undefined, GuardSource::Expression)
    }

    /// Evaluate a named guard on `machine` for instance `key`, resolved the way
    /// [`Self::guard_source`] says.
    ///
    /// Fails closed (`false`) if the guard is unregistered or if expression
    /// evaluation errors (for instance when `body_json` is missing).
    #[must_use]
    pub fn evaluate_guard(
        &self,
        machine: &str,
        name: &str,
        key: &str,
        ctx: Option<&RequestContext>,
    ) -> bool {
        let lookup = (LeanString::from(machine), LeanString::from(name));

        let callback = self.guards.read().get(&lookup).map(Arc::clone);
        if let Some(guard_fn) = callback {
            return guard_fn(key, ctx);
        }

        let GuardSource::Expression(expr) = self.guard_source(machine, name) else {
            return false;
        };

        evaluate_guard_expr(expr.as_str(), key, ctx)
    }

    /// Move one instance along the edge an event names, evaluating any guard on
    /// that edge via [`Self::evaluate_guard`] with the live request context.
    pub fn fire_with_context(
        &self,
        machine: &str,
        key: &str,
        event: &str,
        ctx: Option<&RequestContext>,
    ) -> Fired {
        self.fire(machine, key, event, |guard| {
            self.evaluate_guard(machine, guard, key, ctx)
        })
    }

    /// Whether `event` can currently fire on `(machine, key)` under `ctx`,
    /// checking both edge existence and any guard on that edge.
    #[must_use]
    pub fn can_fire(
        &self,
        machine: &str,
        key: &str,
        event: &str,
        ctx: Option<&RequestContext>,
    ) -> bool {
        self.can(machine, key, event, |guard| {
            self.evaluate_guard(machine, guard, key, ctx)
        })
    }

    /// Whether [`Self::fire`] would move, without moving.
    #[must_use]
    pub fn can(
        &self,
        machine: &str,
        key: &str,
        event: &str,
        allows: impl Fn(&str) -> bool,
    ) -> bool {
        let Some(at) = self.state_of(machine, key) else {
            return false;
        };
        self.get(machine)
            .and_then(|declared| declared.edge(at.as_str(), event).cloned())
            .is_some_and(|edge| edge.guard.as_deref().is_none_or(allows))
    }

    /// What `machine.fire()` of a script gives back.
    ///
    /// # Errors
    ///
    /// Returns an error where there is no such machine.
    pub fn told(
        &self,
        machine: &str,
        key: &str,
        fired: &Fired,
    ) -> crate::Result<serde_json::Value> {
        Ok(match fired {
            Fired::Moved { from, to } => serde_json::json!({
                "ok": true, "status": "moved", "from": from.as_str(), "to": to.as_str(),
            }),
            Fired::NoEdge { from } => serde_json::json!({
                "ok": false, "status": "no_edge", "from": from.as_str(),
                "allowed": self.allowed_events(machine, key),
            }),
            Fired::Refused { from, guard } => serde_json::json!({
                "ok": false, "status": "refused", "from": from.as_str(), "guard": guard.as_str(),
            }),
            Fired::NoSuchMachine => {
                return Err(crate::mp_err!("no machine `{machine}` is declared"));
            }
        })
    }

    /// Every event declared out of the instance's current state.
    #[must_use]
    pub fn allowed_events(&self, machine: &str, key: &str) -> Vec<String> {
        let Some(declared) = self.get(machine) else {
            return Vec::new();
        };
        let Some(at) = self.state_of(machine, key) else {
            return Vec::new();
        };
        declared
            .edges_from(at.as_str())
            .map(|edge| edge.event.to_string())
            .collect()
    }

    /// Snapshot of one instance, initializing it at the machine's initial state
    /// if unobserved. Returns `None` if `machine` is not declared.
    #[must_use]
    pub fn instance_snapshot(&self, machine: &str, key: &str) -> Option<InstanceSnapshot> {
        let declared = self.get(machine)?;
        let _guard = self.instance_locks.lock(machine, key);
        let state = self.state_at_locked(&declared, machine, key, self.now())?;
        let (_, since) = self.held(machine, key);
        let allowed_events = declared
            .edges_from(state.as_str())
            .map(|edge| edge.event.to_string())
            .collect();
        Some(InstanceSnapshot {
            key: key.to_string(),
            state: state.to_string(),
            since_ms: since.unwrap_or(0),
            allowed_events,
        })
    }

    /// Snapshots of every live instance currently tracked for `machine`, sorted
    /// by instance key.
    #[must_use]
    pub fn instances_of(&self, machine: &str) -> Vec<InstanceSnapshot> {
        let Some(declared) = self.get(machine) else {
            return Vec::new();
        };
        let prefix = format!("{machine}#");
        let mut snapshots = Vec::new();
        for slot in self.instances.keys() {
            let Some(key) = slot.strip_prefix(&prefix) else {
                continue;
            };
            let Some(state) = self.state_of(machine, key) else {
                continue;
            };
            let (_, since) = self.held(machine, key);
            let allowed_events = declared
                .edges_from(state.as_str())
                .map(|edge| edge.event.to_string())
                .collect();
            snapshots.push(InstanceSnapshot {
                key: key.to_string(),
                state: state.to_string(),
                since_ms: since.unwrap_or(0),
                allowed_events,
            });
        }
        snapshots.sort_by(|a, b| a.key.cmp(&b.key));
        snapshots
    }

    /// Force an instance directly into a declared state, bypassing edges and
    /// guards. Useful for test setup and inspection APIs.
    pub fn force_state(&self, machine: &str, key: &str, state: &str) -> Result<(), MachineError> {
        let declared = self
            .get(machine)
            .ok_or_else(|| MachineError::NoSuchMachine(machine.to_string()))?;
        let target = declared
            .get(state)
            .ok_or_else(|| MachineError::NoSuchState {
                machine: machine.to_string(),
                state: state.to_string(),
            })?;
        let _guard = self.instance_locks.lock(machine, key);
        self.remember(machine, key, &target.name, self.now());
        self.saw_state(machine, &target.name);
        Ok(())
    }

    /// All guard names known for `machine` (declarative + runtime registered),
    /// sorted and deduplicated.
    #[must_use]
    pub fn guard_names(&self, machine: &str) -> Vec<String> {
        let mut names = BTreeSet::new();
        if let Some(declared) = self.get(machine) {
            for name in declared.guards().keys() {
                names.insert(name.to_string());
            }
        }
        for (m, name) in self.expr_guards.read().keys() {
            if m.as_str() == machine {
                names.insert(name.to_string());
            }
        }
        for (m, name) in self.guards.read().keys() {
            if m.as_str() == machine {
                names.insert(name.to_string());
            }
        }
        names.into_iter().collect()
    }

    /// Summaries of every declared machine, sorted by name.
    #[must_use]
    pub fn list_machines(&self) -> Vec<MachineSummary> {
        let mut instance_counts: FxHashMap<String, usize> = FxHashMap::default();
        for slot in self.instances.keys() {
            if let Some((machine, _)) = slot.split_once('#') {
                *instance_counts.entry(machine.to_string()).or_insert(0) += 1;
            }
        }

        let declared_entries: Vec<(LeanString, Arc<Machine>)> = {
            let guard = self.declared.read();
            let mut entries: Vec<(LeanString, Arc<Machine>)> = guard
                .iter()
                .map(|(k, v)| (k.clone(), Arc::clone(v)))
                .collect();
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            entries
        };

        declared_entries
            .into_iter()
            .map(|(name, machine)| {
                let name_str = name.to_string();
                let instance_count = instance_counts.get(&name_str).copied().unwrap_or(0);
                let guards = self.guard_names(name.as_str());
                MachineSummary {
                    name: name_str,
                    initial: machine.initial().map(|s| s.name.to_string()),
                    states: machine
                        .states()
                        .iter()
                        .map(|s| s.name.to_string())
                        .collect(),
                    instance_count,
                    guards,
                }
            })
            .collect()
    }

    /// State and transition coverage report across all declared machines.
    #[must_use]
    pub fn coverage(&self) -> MachineCoverage {
        let seen = self.seen.read();
        let missing = self.unreached();

        let mut reached_states: Vec<String> = seen
            .states
            .iter()
            .map(|(machine, state)| format!("{machine}.{state}"))
            .collect();
        let mut unreached_states: Vec<String> = missing
            .states
            .iter()
            .map(|(machine, state)| format!("{machine}.{state}"))
            .collect();
        let mut taken_edges: Vec<String> = seen
            .edges
            .iter()
            .map(|(machine, state, event)| format!("{machine}.{state} --{event}->"))
            .collect();
        let mut untaken_edges: Vec<String> = missing
            .edges
            .iter()
            .map(|(machine, state, event)| format!("{machine}.{state} --{event}->"))
            .collect();

        reached_states.sort_unstable();
        unreached_states.sort_unstable();
        taken_edges.sort_unstable();
        untaken_edges.sort_unstable();

        MachineCoverage {
            reached_states,
            unreached_states,
            taken_edges,
            untaken_edges,
        }
    }

    /// Add one machine, replacing any of the same name. Instances are untouched.
    pub fn declare(&self, name: impl Into<LeanString>, machine: Machine) {
        self.declared.write().insert(name.into(), Arc::new(machine));
    }

    /// Add one that a file does not have, as `machine.define()` does.
    pub fn declare_in_code(&self, name: impl Into<LeanString>, machine: Machine) {
        let name = name.into();
        self.of_code.write().insert(name.clone());
        self.declare(name, machine);
    }

    /// Drop every declaration of a file, keeping instances. What a reload does before it
    /// reads the collections again, so a machine deleted from a file stops
    /// existing.
    pub fn forget_declarations(&self) {
        let of_code = self.of_code.read();
        self.declared
            .write()
            .retain(|name, _| of_code.contains(name));
    }

    #[must_use]
    pub fn get(&self, machine: &str) -> Option<Arc<Machine>> {
        self.declared.read().get(machine).map(Arc::clone)
    }

    #[must_use]
    pub fn names(&self) -> Vec<LeanString> {
        let mut names: Vec<LeanString> = self.declared.read().keys().cloned().collect();
        names.sort_unstable();
        names
    }

    /// A machine name is barred from holding the separator, so splitting an
    /// instance key at the first one is unambiguous.
    fn slot(machine: &str, key: &str) -> String {
        format!("{machine}#{key}")
    }

    /// Where one instance is, which is its initial state until it moves.
    ///
    /// A stored value the machine no longer has — a state renamed under a
    /// running world — reads as unstarted rather than as an error, because the
    /// declaration is the truth and the store is a cache of where things got to.
    #[must_use]
    pub fn state_of(&self, machine: &str, key: &str) -> Option<LeanString> {
        self.state_at(machine, key, self.now())
    }

    /// [`Self::state_of`] against a stated clock.
    ///
    /// Public because a timer that only fires against wall-clock time is a
    /// timer nothing can test, and because replaying a recording wants the
    /// recording's clock rather than this one.
    #[must_use]
    pub fn state_at(&self, machine: &str, key: &str, now: u64) -> Option<LeanString> {
        let declared = self.get(machine)?;
        let _guard = self.instance_locks.lock(machine, key);
        self.state_at_locked(&declared, machine, key, now)
    }

    fn state_at_locked(
        &self,
        declared: &Machine,
        machine: &str,
        key: &str,
        now: u64,
    ) -> Option<LeanString> {
        let (held, arrived) = self.held(machine, key);
        let mut at = held
            .filter(|held| declared.get(held.as_str()).is_some())
            .or_else(|| declared.initial().map(|state| state.name.clone()))?;
        // An instance that has never been observed starts its clock now, and
        // that has to be written down: a timer measured from a fresh `now` on
        // every read is a timer that never elapses.
        let mut since = arrived.unwrap_or_else(|| {
            self.remember(machine, key, &at, now);
            now
        });

        for _ in 0..TIMER_CHAIN_CAP {
            let waited = now.saturating_sub(since);
            let Some(timer) = declared
                .get(at.as_str())
                .and_then(State::next_timer)
                .filter(|timer| millis_of(timer.after) <= waited)
            else {
                break;
            };
            let to = timer.target.clone();
            since = since.saturating_add(millis_of(timer.after));
            self.remember(machine, key, &to, since);
            self.took(machine, &at, &LeanString::from(WAITED));
            at = to;
        }

        self.saw_state(machine, &at);
        Some(at)
    }

    fn held(&self, machine: &str, key: &str) -> (Option<LeanString>, Option<u64>) {
        match self.instances.get(&Self::slot(machine, key)) {
            // A bare string is an instance stored before timers existed.
            Some(JsonValue::String(state)) => (Some(LeanString::from(state.as_str())), None),
            Some(JsonValue::Object(held)) => (
                held.get("state")
                    .and_then(JsonValue::as_str)
                    .map(LeanString::from),
                held.get("since").and_then(JsonValue::as_u64),
            ),
            _ => (None, None),
        }
    }

    fn remember(&self, machine: &str, key: &str, state: &LeanString, since: u64) {
        self.instances.set(
            Self::slot(machine, key),
            serde_json::json!({ "state": state.as_str(), "since": since }),
        );
    }

    /// Move one instance along the edge an event names.
    ///
    /// Whether a guard holds is answered by the caller: a guard is a name here
    /// and resolving it is somebody else's job, which is what keeps the edge
    /// countable even when the condition is opaque.
    pub fn fire(
        &self,
        machine: &str,
        key: &str,
        event: &str,
        allows: impl Fn(&str) -> bool,
    ) -> Fired {
        let Some(declared) = self.get(machine) else {
            return Fired::NoSuchMachine;
        };
        let _guard = self.instance_locks.lock(machine, key);
        let now = self.now();
        let Some(from) = self.state_at_locked(&declared, machine, key, now) else {
            return Fired::NoSuchMachine;
        };
        let Some(edge) = declared.edge(from.as_str(), event) else {
            return Fired::NoEdge { from };
        };
        if let Some(guard) = &edge.guard
            && !allows(guard.as_str())
        {
            return Fired::Refused {
                from,
                guard: guard.clone(),
            };
        }
        let to = edge.target.clone();
        self.remember(machine, key, &to, self.now());
        self.took(machine, &from, &edge.event);
        self.saw_state(machine, &to);
        Fired::Moved { from, to }
    }

    /// Put every instance back where it started. Instances are shared, so they
    /// leak between tests exactly the way world writes do.
    pub fn reset(&self) {
        self.instances.clear();
        *self.seen.write() = Seen::default();
    }

    #[must_use]
    pub fn seen(&self) -> Seen {
        self.seen.read().clone()
    }

    /// States and edges a run declared and never exercised.
    #[must_use]
    pub fn unreached(&self) -> Seen {
        let seen = self.seen.read();
        let mut missing = Seen::default();
        for (name, machine) in self.declared.read().iter() {
            for state in machine.states() {
                if !seen.states.contains(&(name.clone(), state.name.clone())) {
                    missing.states.insert((name.clone(), state.name.clone()));
                }
                for edge in machine.edges_from(state.name.as_str()) {
                    let taken = (name.clone(), state.name.clone(), edge.event.clone());
                    if !seen.edges.contains(&taken) {
                        missing.edges.insert(taken);
                    }
                }
                if !state.after.is_empty() {
                    let waited = (name.clone(), state.name.clone(), LeanString::from(WAITED));
                    if !seen.edges.contains(&waited) {
                        missing.edges.insert(waited);
                    }
                }
            }
        }
        missing
    }

    fn took(&self, machine: &str, from: &LeanString, event: &LeanString) {
        self.seen
            .write()
            .edges
            .insert((LeanString::from(machine), from.clone(), event.clone()));
    }

    fn saw_state(&self, machine: &str, state: &LeanString) {
        self.seen
            .write()
            .states
            .insert((LeanString::from(machine), state.clone()));
    }
}

/// The event name a timed move is counted under, so waiting is coverable the
/// same way an event is.
pub const WAITED: &str = "<after>";

fn millis_of(span: std::time::Duration) -> u64 {
    u64::try_from(span.as_millis()).unwrap_or(u64::MAX)
}

/// Wall-clock milliseconds, or zero before the epoch, which cannot happen.
fn now_millis() -> u64 {
    web_time::SystemTime::now()
        .duration_since(web_time::UNIX_EPOCH)
        .map_or(0, |since| {
            u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
        })
}

const GUARD_CACHE_CAPACITY: usize = 256;
const GUARD_TEMPLATE_NAME: &str = "guard";

thread_local! {
    static GUARD_TERA_CACHE: RefCell<FxHashMap<LeanString, tera::Tera>> =
        RefCell::new(FxHashMap::default());
}

/// Convert `serde_json::Value` to `tera::Value` directly without going through
/// serde (which would emit `$serde_json::private::Number` markers when
/// `serde_json/arbitrary_precision` is unified across the workspace).
fn json_to_tera(value: &JsonValue) -> tera::Value {
    match value {
        JsonValue::Null => tera::Value::none(),
        JsonValue::Bool(b) => tera::Value::from(*b),
        JsonValue::Number(n) => n.as_i64().map_or_else(
            || {
                n.as_u64().map_or_else(
                    || n.as_f64().map_or_else(tera::Value::none, tera::Value::from),
                    tera::Value::from,
                )
            },
            tera::Value::from,
        ),
        JsonValue::String(s) => tera::Value::from(s.as_str()),
        JsonValue::Array(items) => {
            let converted: Vec<tera::Value> = items.iter().map(json_to_tera).collect();
            tera::Value::from(converted.as_slice())
        }
        JsonValue::Object(fields) => {
            let mut out = tera::value::Map::new();
            for (k, v) in fields {
                out.insert(k.clone().into(), json_to_tera(v));
            }
            tera::Value::from(out)
        }
    }
}

fn build_guard_context(key: &str, ctx: Option<&RequestContext>) -> tera::Context {
    let mut tera_ctx = tera::Context::new();
    tera_ctx.insert("key", key);

    let Some(req) = ctx else {
        let empty: FxHashMap<String, String> = FxHashMap::default();
        tera_ctx.insert("headers", &empty);
        tera_ctx.insert("query", &empty);
        tera_ctx.insert("captures", &empty);
        return tera_ctx;
    };

    if !req.method.is_empty() {
        tera_ctx.insert("method", &req.method);
    }
    if !req.uri.is_empty() {
        tera_ctx.insert("uri", &req.uri);
    }
    if !req.path.is_empty() {
        tera_ctx.insert("path", &req.path);
    }
    tera_ctx.insert("captures", &req.decoded_captures());
    tera_ctx.insert("query", &req.decoded_query());
    tera_ctx.insert("headers", &req.headers);
    if let Some(body) = &req.body {
        tera_ctx.insert("body", body);
    }
    if let Some(body_json) = &req.body_json {
        tera_ctx.insert_value("body_json", json_to_tera(body_json));
    }
    if let Some(vars) = &req.vars {
        tera_ctx.insert_value("vars", json_to_tera(&JsonValue::Object(vars.clone())));
    }
    tera_ctx
}

fn evaluate_guard_expr(expr: &str, key: &str, ctx: Option<&RequestContext>) -> bool {
    let tera_ctx = build_guard_context(key, ctx);
    GUARD_TERA_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        if !cache.contains_key(expr) {
            if cache.len() >= GUARD_CACHE_CAPACITY {
                cache.clear();
            }
            let mut tera = tera::Tera::default();
            let tpl = format!("{{%- if {expr} -%}}true{{%- else -%}}false{{%- endif -%}}");
            if let Err(err) = tera.add_raw_template(GUARD_TEMPLATE_NAME, &tpl) {
                tracing::debug!(expr = %expr, error = %err, "guard expression failed to compile");
                return false;
            }
            cache.insert(LeanString::from(expr), tera);
        }

        let Some(tera) = cache.get(expr) else {
            return false;
        };
        match tera.render(GUARD_TEMPLATE_NAME, &tera_ctx) {
            Ok(rendered) => rendered.trim() == "true",
            Err(err) => {
                tracing::debug!(expr = %expr, error = %err, "guard expression evaluation failed closed");
                false
            }
        }
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::panic, clippy::indexing_slicing)]
mod tests {
    use super::*;

    fn ordered() -> Machine {
        Machine::new(
            ["draft", "paid", "shipped", "delivered"]
                .into_iter()
                .map(|name| State {
                    name: name.into(),
                    weight: 1.0,
                    empty: Vec::new(),
                    on: Vec::new(),
                    after: Vec::new(),
                })
                .collect(),
        )
    }

    fn edge(event: &str, target: &str) -> Edge {
        Edge {
            event: event.into(),
            target: target.into(),
            guard: None,
        }
    }

    /// A machine that names no edge is the ordering it is written in, which is
    /// what every `world.states` block written so far means.
    #[test]
    fn an_ordered_machine_refuses_only_the_moves_that_go_back() {
        let machine = ordered();
        assert!(!machine.is_drawn());
        assert_eq!(machine.allows(Some("draft"), "shipped"), Move::Allowed);
        assert_eq!(machine.allows(Some("paid"), "paid"), Move::Allowed);
        assert_eq!(machine.allows(Some("shipped"), "draft"), Move::Backward);
        assert_eq!(machine.allows(Some("draft"), "refunded"), Move::NoSuchState);
        // Arriving is not moving.
        assert_eq!(machine.allows(None, "delivered"), Move::Allowed);
    }

    /// One declared edge makes the whole machine a graph, and the ordering
    /// stops meaning anything — which is the point, because an order cannot
    /// express `paid → refunded` beside `paid → shipped`.
    #[test]
    fn a_drawn_machine_allows_what_it_names_and_nothing_else() {
        let mut machine = ordered();
        machine.states[1].on = vec![edge("ship", "shipped"), edge("refund", "draft")];
        assert!(machine.is_drawn());

        assert_eq!(machine.allows(Some("paid"), "shipped"), Move::Allowed);
        // Backwards, and allowed, because it was declared. A refund is a real
        // move that an ordering cannot describe.
        assert_eq!(machine.allows(Some("paid"), "draft"), Move::Allowed);
        // Forwards, and refused, because nothing names it.
        assert_eq!(machine.allows(Some("paid"), "delivered"), Move::Undeclared);
    }

    fn order() -> Machines {
        let state = |name: &str, on: &[(&str, &str)]| State {
            name: name.into(),
            weight: 1.0,
            empty: Vec::new(),
            on: on.iter().map(|(e, t)| edge(e, t)).collect(),
            after: Vec::new(),
        };
        Machines::new([(
            "order".into(),
            Machine::new(vec![
                state("created", &[("pay", "paid"), ("cancel", "cancelled")]),
                state("paid", &[("ship", "shipped"), ("refund", "created")]),
                state("shipped", &[("deliver", "delivered")]),
                state("delivered", &[]),
                state("cancelled", &[]),
            ]),
        )])
    }

    /// An instance does not exist until something asks for it, and it starts
    /// where the machine is written to start.
    #[test]
    fn an_instance_starts_at_the_first_state_and_moves_on_its_edges() {
        let machines = order();
        assert_eq!(machines.state_of("order", "42").as_deref(), Some("created"));

        assert_eq!(
            machines.fire("order", "42", "pay", |_| true),
            Fired::Moved {
                from: "created".into(),
                to: "paid".into()
            }
        );
        assert_eq!(machines.state_of("order", "42").as_deref(), Some("paid"));

        // Keys are separate instances of one machine, which is the whole point
        // of keying them.
        assert_eq!(machines.state_of("order", "43").as_deref(), Some("created"));

        // An event nothing leads out on is refused rather than ignored.
        assert_eq!(
            machines.fire("order", "42", "deliver", |_| true),
            Fired::NoEdge {
                from: "paid".into()
            }
        );

        machines.reset();
        assert_eq!(machines.state_of("order", "42").as_deref(), Some("created"));
    }

    /// A guard is a name, and whether it holds is the caller's answer. The edge
    /// stays declared either way, which is what keeps it countable.
    #[test]
    fn a_guard_is_answered_by_the_caller_and_the_edge_survives_a_no() {
        let machines = Machines::new([(
            "gate".into(),
            Machine::new(vec![
                State {
                    name: "shut".into(),
                    weight: 1.0,
                    empty: Vec::new(),
                    on: vec![Edge {
                        event: "open".into(),
                        target: "wide".into(),
                        guard: Some("has_key".into()),
                    }],
                    after: Vec::new(),
                },
                State {
                    name: "wide".into(),
                    weight: 1.0,
                    empty: Vec::new(),
                    on: Vec::new(),
                    after: Vec::new(),
                },
            ]),
        )]);

        assert_eq!(
            machines.fire("gate", "1", "open", |_| false),
            Fired::Refused {
                from: "shut".into(),
                guard: "has_key".into()
            }
        );
        assert_eq!(machines.state_of("gate", "1").as_deref(), Some("shut"));
        assert!(matches!(
            machines.fire("gate", "1", "open", |guard| guard == "has_key"),
            Fired::Moved { .. }
        ));
    }

    /// The reason to declare edges at all: what a run never exercised is a
    /// question with an answer.
    #[test]
    fn what_a_run_never_reached_is_answerable() {
        let machines = order();
        machines.fire("order", "1", "pay", |_| true);
        machines.fire("order", "1", "ship", |_| true);

        let missing = machines.unreached();
        let state = |name: &str| (LeanString::from("order"), LeanString::from(name));
        assert!(
            !missing.states.contains(&state("shipped")),
            "it was reached"
        );
        assert!(
            missing.states.contains(&state("cancelled")),
            "nothing cancelled anything: {missing:?}"
        );
        assert!(
            missing
                .edges
                .contains(&("order".into(), "created".into(), "cancel".into()))
        );
        assert!(
            !missing
                .edges
                .contains(&("order".into(), "created".into(), "pay".into()))
        );
    }

    /// The concision hierarchy is usually reached for, without the hierarchy:
    /// `cancel` works from anywhere, and a state that needs it to mean
    /// something else just says so.
    #[test]
    fn a_machine_wide_edge_works_from_anywhere_and_a_state_can_shadow_it() {
        let plain = |name: &str, on: &[(&str, &str)]| State {
            name: name.into(),
            weight: 1.0,
            empty: Vec::new(),
            on: on.iter().map(|(e, t)| edge(e, t)).collect(),
            after: Vec::new(),
        };
        let machine = Machine::new(vec![
            plain("created", &[("pay", "paid")]),
            plain("paid", &[("ship", "shipped")]),
            // Shipping is past the point of a plain cancel.
            plain("shipped", &[("cancel", "returned")]),
            plain("cancelled", &[]),
            plain("returned", &[]),
        ])
        .with_global(vec![edge("cancel", "cancelled")]);

        assert_eq!(
            machine.edge("created", "cancel").map(|e| e.target.as_str()),
            Some("cancelled")
        );
        assert_eq!(
            machine.edge("paid", "cancel").map(|e| e.target.as_str()),
            Some("cancelled")
        );
        assert_eq!(
            machine.edge("shipped", "cancel").map(|e| e.target.as_str()),
            Some("returned"),
            "a state's own edge wins"
        );
        // And coverage counts a state's own edges plus the wide ones it does
        // not shadow, never both spellings of the same event.
        let from_shipped: Vec<&str> = machine
            .edges_from("shipped")
            .map(|e| e.event.as_str())
            .collect();
        assert_eq!(from_shipped, vec!["cancel"]);
        let from_paid: Vec<&str> = machine
            .edges_from("paid")
            .map(|e| e.event.as_str())
            .collect();
        assert_eq!(from_paid, vec!["ship", "cancel"]);
    }

    /// A job that finishes after five seconds, rather than after three polls.
    #[test]
    fn a_timer_moves_an_instance_without_anything_asking_it_to() {
        let timed = |name: &str, after: &[(u64, &str)]| State {
            name: name.into(),
            weight: 1.0,
            empty: Vec::new(),
            on: Vec::new(),
            after: after
                .iter()
                .map(|(secs, target)| Timer {
                    after: std::time::Duration::from_secs(*secs),
                    target: (*target).into(),
                })
                .collect(),
        };
        let machines = Machines::new([(
            "job".into(),
            Machine::new(vec![
                timed("queued", &[(5, "running")]),
                timed("running", &[(10, "done")]),
                timed("done", &[]),
            ]),
        )]);

        // The first read starts the clock; nothing has elapsed yet.
        assert_eq!(machines.state_at("job", "1", 0).as_deref(), Some("queued"));
        assert_eq!(
            machines.state_at("job", "1", 4_999).as_deref(),
            Some("queued"),
            "a second short is still queued"
        );
        assert_eq!(
            machines.state_at("job", "1", 5_000).as_deref(),
            Some("running")
        );
        assert_eq!(
            machines.state_at("job", "1", 9_000).as_deref(),
            Some("running"),
            "the second timer runs from when it arrived, not from zero"
        );
        assert_eq!(
            machines.state_at("job", "1", 15_000).as_deref(),
            Some("done")
        );

        // A read long after everything walks the whole chain at once.
        assert_eq!(machines.state_at("job", "2", 0).as_deref(), Some("queued"));
        assert_eq!(
            machines.state_at("job", "2", 1_000_000).as_deref(),
            Some("done")
        );

        // Waiting is counted like any other move, so a timer nothing waited for
        // is a gap coverage can report.
        let missing = machines.unreached();
        assert!(
            !missing
                .edges
                .contains(&("job".into(), "queued".into(), WAITED.into())),
            "that timer fired: {missing:?}"
        );
    }

    #[test]
    fn weights_decide_where_a_draw_lands() {
        let machine = Machine::new(vec![
            State {
                name: "rare".into(),
                weight: 1.0,
                empty: Vec::new(),
                on: Vec::new(),
                after: Vec::new(),
            },
            State {
                name: "common".into(),
                weight: 99.0,
                empty: Vec::new(),
                on: Vec::new(),
                after: Vec::new(),
            },
        ]);
        let common = (0..1000_u64)
            .filter(|draw| {
                machine
                    .weighted(draw.wrapping_mul(0x9E37_79B9_7F4A_7C15))
                    .is_some_and(|state| state.name == "common")
            })
            .count();
        assert!(common > 900, "99 against 1 landed common {common} times");
    }
}
