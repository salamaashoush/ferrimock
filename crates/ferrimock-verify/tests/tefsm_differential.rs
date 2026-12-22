//! The model checker against the engine it models.
//!
//! Random machines with guards and timers get random invariants. Each verdict
//! is then compared with a search that takes every transition by calling the
//! real `Machines`, and that states what an invariant means a second time,
//! over whole histories rather than as a monitor.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

use ferrimock::config::invariants::{
    EventuallyRule, ForbidUntilRule, InvariantConfig, PrecedesRule,
};
use ferrimock::core::machine::{Edge, Fired, Machine, Machines, State, Timer};
use ferrimock::engine::MockRegistry;
use ferrimock::types::RequestContext;
use ferrimock_verify::tefsm::{GuardStatus, analyze_guard_expr, check_machines_and_invariants};
use ferrimock_verify::verdict::{
    CheckCategory, CheckConfig, CheckFinding, Counterexample, FindingVerdict,
};
use http::HeaderMap;
use proptest::prelude::*;
use proptest::test_runner::TestRunner;
use serde_json::{Value, json};

const EVENTS: [&str; 3] = ["e0", "e1", "e2"];
const GUARDS: [&str; 3] = ["g0", "g1", "g2"];
const ORIGIN: u64 = 1_000_000;
/// More than five timers of five milliseconds add up to.
const ALL_TIMERS: u64 = 26;

// --- What is generated ---

#[derive(Debug, Clone)]
struct Spec {
    states: Vec<StateSpec>,
    global: Vec<Option<(usize, Option<usize>)>>,
    guards: Vec<String>,
}

#[derive(Debug, Clone)]
struct StateSpec {
    /// One slot per event: where it leads and what guards it.
    on: Vec<Option<(usize, Option<usize>)>>,
    after: Vec<(Duration, usize)>,
}

#[derive(Debug, Clone, PartialEq)]
enum Pred {
    State(usize),
    NotState(usize),
    Event(usize),
    /// `body_json.a == <value>`
    Body(i64),
}

#[derive(Debug, Clone)]
enum Claim {
    Never(Pred),
    NeverAfter(Pred, Pred),
    Always(Pred),
    Precedes(Pred, Pred, Option<u64>),
    ForbidUntil(Pred, usize, u64),
    Eventually(Pred, Pred, u64),
    Leads(Pred, Pred),
}

impl Pred {
    fn source(&self) -> String {
        match self {
            Self::State(s) => format!("state == 's{s}'"),
            Self::NotState(s) => format!("state != 's{s}'"),
            Self::Event(e) => EVENTS[*e].to_string(),
            Self::Body(v) => format!("body_json.a == {v}"),
        }
    }

    const fn is_about_arrival(&self) -> bool {
        matches!(self, Self::State(_) | Self::NotState(_))
    }
}

impl Claim {
    fn invariant(&self) -> InvariantConfig {
        let mut inv: InvariantConfig =
            serde_json::from_value(json!({ "id": "claim", "machine": "m" })).unwrap();
        let ms = |v: u64| format!("{v}ms").into();
        match self {
            Self::Never(p) => inv.never = Some(p.source().into()),
            Self::NeverAfter(p, anchor) => {
                inv.never = Some(format!("{} after {}", p.source(), anchor.source()).into());
            }
            Self::Always(p) => inv.always = Some(p.source().into()),
            Self::Precedes(before, target, within) => {
                inv.precedes = Some(PrecedesRule {
                    before: before.source().into(),
                    target: target.source().into(),
                    within: within.map(ms),
                });
            }
            Self::ForbidUntil(anchor, event, elapsed) => {
                inv.after = Some(anchor.source().into());
                inv.forbid_until = Some(ForbidUntilRule {
                    elapsed: ms(*elapsed),
                    event: EVENTS[*event].into(),
                });
            }
            Self::Leads(trigger, target) => {
                inv.eventually = Some(EventuallyRule {
                    trigger: trigger.source().into(),
                    target: target.source().into(),
                    within: None,
                });
            }
            Self::Eventually(trigger, target, within) => {
                inv.eventually = Some(EventuallyRule {
                    trigger: trigger.source().into(),
                    target: target.source().into(),
                    within: Some(ms(*within)),
                });
            }
        }
        inv
    }

    fn events(&self) -> Vec<usize> {
        let of = |p: &Pred| match p {
            Pred::Event(e) => Some(*e),
            _ => None,
        };
        match self {
            Self::Never(p) | Self::Always(p) => of(p).into_iter().collect(),
            Self::NeverAfter(a, b)
            | Self::Precedes(a, b, _)
            | Self::Eventually(a, b, _)
            | Self::Leads(a, b) => [of(a), of(b)].into_iter().flatten().collect(),
            Self::ForbidUntil(a, e, _) => of(a).into_iter().chain([*e]).collect(),
        }
    }
}

fn literal() -> impl Strategy<Value = &'static str> {
    prop::sample::select(vec!["0", "1", "2", "'x'", "'y'", "true"])
}

fn field() -> impl Strategy<Value = &'static str> {
    prop::sample::select(vec!["body_json.a", "body_json.b"])
}

fn guard() -> impl Strategy<Value = String> {
    let op = prop::sample::select(vec!["==", "!=", "<", "<=", ">", ">="]);
    let leaf = prop_oneof![
        4 => (field(), op.clone(), literal()).prop_map(|(f, o, l)| format!("{f} {o} {l}")),
        2 => op.prop_map(|o| format!("body_json.a {o} body_json.b")),
        1 => (field(), literal(), literal()).prop_map(|(f, x, y)| format!("{f} in [{x}, {y}]")),
        1 => (field(), literal()).prop_map(|(f, x)| format!("{f} not in [{x}]")),
        1 => field().prop_map(|f| format!("{f} is defined")),
        1 => field().prop_map(|f| format!("{f} is undefined")),
        1 => field().prop_map(ToString::to_string),
    ];
    leaf.prop_recursive(2, 6, 2, |inner| {
        prop_oneof![
            (inner.clone(), inner.clone()).prop_map(|(a, b)| format!("({a}) and ({b})")),
            (inner.clone(), inner.clone()).prop_map(|(a, b)| format!("({a}) or ({b})")),
            inner.prop_map(|a| format!("not ({a})")),
        ]
    })
}

fn edges(
    states: usize,
    density: f64,
) -> impl Strategy<Value = Vec<Option<(usize, Option<usize>)>>> {
    let edge = (0..states, prop::option::weighted(0.4, 0..GUARDS.len()));
    prop::collection::vec(prop::option::weighted(density, edge), EVENTS.len())
}

fn spec() -> impl Strategy<Value = Spec> {
    (2usize..=5).prop_flat_map(|n| {
        let delay = prop::sample::select(vec![0u64, 100, 1000, 1000, 2000, 3000, 5000])
            .prop_map(Duration::from_micros);
        let after = prop_oneof![
            5 => Just(Vec::new()),
            4 => prop::collection::vec((delay.clone(), 0..n), 1),
            1 => prop::collection::vec((delay, 0..n), 2),
        ];
        let state = (edges(n, 0.45), after).prop_map(|(on, after)| StateSpec { on, after });
        (
            prop::collection::vec(state, n),
            edges(n, 0.1),
            prop::collection::vec(guard(), GUARDS.len()),
        )
            .prop_map(|(states, global, guards)| Spec {
                states,
                global,
                guards,
            })
    })
}

fn claim(states: usize) -> impl Strategy<Value = Claim> {
    let pred = move || {
        prop_oneof![
            5 => (0..states).prop_map(Pred::State),
            1 => (0..states).prop_map(Pred::NotState),
            2 => (0..EVENTS.len()).prop_map(Pred::Event),
            1 => (0i64..3).prop_map(Pred::Body),
        ]
    };
    let bound = 1u64..8;
    prop_oneof![
        pred().prop_map(Claim::Never),
        (pred(), pred()).prop_map(|(a, b)| Claim::NeverAfter(a, b)),
        pred().prop_map(Claim::Always),
        (pred(), pred(), prop::option::of(bound.clone()))
            .prop_map(|(a, b, w)| Claim::Precedes(a, b, w)),
        (pred(), 0..EVENTS.len(), bound.clone()).prop_map(|(a, e, w)| Claim::ForbidUntil(a, e, w)),
        (pred(), pred(), bound).prop_map(|(a, b, w)| Claim::Eventually(a, b, w)),
        (pred(), pred()).prop_map(|(a, b)| Claim::Leads(a, b)),
    ]
}

fn case() -> impl Strategy<Value = (Spec, Vec<Claim>)> {
    spec().prop_flat_map(|spec| {
        let n = spec.states.len();
        (Just(spec), prop::collection::vec(claim(n), 6))
    })
}

impl Spec {
    fn machine(&self) -> Machine {
        let edges = |slots: &[Option<(usize, Option<usize>)>]| {
            slots
                .iter()
                .enumerate()
                .filter_map(|(event, slot)| {
                    let (target, guard) = (*slot)?;
                    Some(Edge {
                        event: EVENTS[event].into(),
                        target: format!("s{target}").into(),
                        guard: guard.map(|g| GUARDS[g].into()),
                    })
                })
                .collect::<Vec<_>>()
        };
        let states = self
            .states
            .iter()
            .enumerate()
            .map(|(idx, st)| State {
                name: format!("s{idx}").into(),
                weight: 1.0,
                empty: Vec::new(),
                on: edges(&st.on),
                after: st
                    .after
                    .iter()
                    .map(|(after, target)| Timer {
                        after: *after,
                        target: format!("s{target}").into(),
                    })
                    .collect(),
            })
            .collect();
        Machine::new(states)
            .with_global(edges(&self.global))
            .with_guards(
                GUARDS
                    .iter()
                    .zip(&self.guards)
                    .map(|(name, expr)| ((*name).into(), expr.as_str().into())),
            )
    }

    fn has_event(&self, event: usize) -> bool {
        self.global[event].is_some() || self.states.iter().any(|st| st.on[event].is_some())
    }
}

// --- The engine, driven one transition at a time ---

struct Engine {
    clock: Arc<AtomicU64>,
    machines: Machines,
    declared: Machine,
    instance: AtomicUsize,
}

fn index(state: &str) -> usize {
    state.strip_prefix('s').unwrap().parse().unwrap()
}

fn request(body: Option<&Value>) -> RequestContext {
    let text = body.map(ToString::to_string);
    RequestContext::from_request(
        "POST",
        "/",
        None,
        &HeaderMap::new(),
        text.as_deref().map(str::as_bytes),
    )
}

fn bodies() -> Vec<Option<Value>> {
    let values = [
        None,
        Some(json!(0)),
        Some(json!(1)),
        Some(json!(3)),
        Some(json!("x")),
        Some(json!("z")),
        Some(json!(true)),
    ];
    let mut out = vec![None];
    for a in &values {
        for b in &values {
            let mut body = serde_json::Map::new();
            if let Some(a) = a {
                body.insert("a".to_string(), a.clone());
            }
            if let Some(b) = b {
                body.insert("b".to_string(), b.clone());
            }
            out.push(Some(Value::Object(body)));
        }
    }
    out
}

impl Engine {
    fn new(spec: &Spec) -> Self {
        let clock = Arc::new(AtomicU64::new(ORIGIN));
        let declared = spec.machine();
        Self {
            machines: Machines::new([("m".into(), declared.clone())])
                .with_clock(Arc::clone(&clock)),
            clock,
            declared,
            instance: AtomicUsize::new(0),
        }
    }

    fn place(&self, state: usize) -> String {
        let key = format!("k{}", self.instance.fetch_add(1, Ordering::Relaxed));
        self.clock.store(ORIGIN, Ordering::SeqCst);
        self.machines
            .force_state("m", &key, &format!("s{state}"))
            .unwrap();
        key
    }

    /// How long an instance sits in `state`, and where it goes, measured.
    fn timer(&self, state: usize) -> Option<(u64, usize)> {
        let timer = self.declared.state(state)?.next_timer()?;
        let delay = u64::try_from(timer.after.as_millis()).unwrap();
        let key = self.place(state);
        if delay > 0 {
            let early = self.machines.state_at("m", &key, ORIGIN + delay - 1);
            assert_eq!(early.as_deref(), Some(format!("s{state}").as_str()));
        }
        let before = self.machines.seen().edges;
        let landed = self.machines.state_at("m", &key, ORIGIN + delay).unwrap();
        let target = index(timer.target.as_str());
        let mut settled = target;
        for _ in 1..ferrimock::core::machine::TIMER_CHAIN_CAP {
            match self.declared.state(settled).and_then(State::next_timer) {
                Some(next) if next.after.as_millis() == 0 => {
                    settled = index(next.target.as_str());
                }
                _ => break,
            }
        }
        assert_eq!(index(landed.as_str()), settled);
        let took = ("m".into(), format!("s{state}").into(), "<after>".into());
        assert!(before.contains(&took) || self.machines.seen().edges.contains(&took));
        Some((delay, target))
    }

    /// Every event the engine lets through, by the state it left from.
    fn fires(&self, spec: &Spec) -> HashMap<usize, Vec<Fire>> {
        let mut out: HashMap<usize, Vec<Fire>> = HashMap::new();
        let requests: Vec<(Option<Value>, RequestContext)> = bodies()
            .into_iter()
            .map(|body| {
                let ctx = request(body.as_ref());
                (body, ctx)
            })
            .collect();
        for start in 0..spec.states.len() {
            for (event, name) in EVENTS.iter().enumerate() {
                for wait in [0, 60_000] {
                    for (body, ctx) in &requests {
                        let key = self.place(start);
                        self.clock.store(ORIGIN + wait, Ordering::SeqCst);
                        let fired = self.machines.fire_with_context("m", &key, name, Some(ctx));
                        let Fired::Moved { from, to } = fired else {
                            continue;
                        };
                        let fire = Fire {
                            event,
                            body: body.clone(),
                            to: index(to.as_str()),
                        };
                        let known = out.entry(index(from.as_str())).or_default();
                        if !known.contains(&fire) {
                            known.push(fire);
                        }
                    }
                    if wait == 0
                        && self
                            .declared
                            .state(start)
                            .is_some_and(|s| s.after.is_empty())
                    {
                        break;
                    }
                }
            }
        }
        out
    }
}

#[derive(Debug, Clone, PartialEq)]
struct Fire {
    event: usize,
    body: Option<Value>,
    to: usize,
}

// --- What an invariant means, over a whole history ---

/// One step an instance took, and when.
#[derive(Debug, Clone)]
struct Record {
    at: u64,
    fired: Option<Fire>,
    state: usize,
}

/// `None` where the predicate has no value: a request field without a request.
fn holds(pred: &Pred, record: &Record, arrival: bool) -> Option<bool> {
    if pred.is_about_arrival() != arrival {
        return None;
    }
    match pred {
        Pred::State(s) => Some(record.state == *s),
        Pred::NotState(s) => Some(record.state != *s),
        Pred::Event(e) => Some(record.fired.as_ref().is_some_and(|f| f.event == *e)),
        Pred::Body(v) => record.fired.as_ref().map(|f| {
            f.body
                .as_ref()
                .and_then(|b| b.get("a"))
                .is_some_and(|a| a.as_f64() == Some(f64::from(i32::try_from(*v).unwrap())))
        }),
    }
}

fn violated(claim: &Claim, history: &[Record], now: u64) -> bool {
    let moments: Vec<(u64, &Record, bool)> = history
        .iter()
        .flat_map(|r| [(r.at, r, false), (r.at, r, true)])
        .collect();
    let when = |pred: &Pred| -> Vec<(usize, u64)> {
        moments
            .iter()
            .enumerate()
            .filter(|(_, (_, r, arrival))| holds(pred, r, *arrival) == Some(true))
            .map(|(i, (at, _, _))| (i, *at))
            .collect()
    };
    match claim {
        Claim::Never(p) => !when(p).is_empty(),
        Claim::Always(p) => moments
            .iter()
            .any(|(_, r, arrival)| holds(p, r, *arrival) == Some(false)),
        Claim::NeverAfter(p, anchor) => {
            let anchors = when(anchor);
            when(p)
                .iter()
                .any(|(i, _)| anchors.iter().any(|(a, _)| a < i))
        }
        Claim::Precedes(before, target, within) => {
            let earlier = when(before);
            when(target).iter().any(|(i, at)| {
                !earlier
                    .iter()
                    .any(|(b, seen)| b < i && within.is_none_or(|w| at - seen <= w))
            })
        }
        Claim::ForbidUntil(anchor, event, elapsed) => {
            let anchors = when(anchor);
            when(&Pred::Event(*event)).iter().any(|(i, at)| {
                anchors
                    .iter()
                    .any(|(a, since)| a < i && at - since < *elapsed)
            })
        }
        // Timers alone get anywhere they lead within this.
        Claim::Leads(trigger, target) => violated(
            &Claim::Eventually(trigger.clone(), target.clone(), ALL_TIMERS),
            history,
            now,
        ),
        Claim::Eventually(trigger, target, within) => {
            let targets = when(target);
            when(trigger).iter().any(|(i, opened)| {
                now - opened > *within
                    && !targets
                        .iter()
                        .any(|(t, at)| t >= i && at - opened <= *within)
            })
        }
    }
}

/// Search the engine for a violation. Histories are merged when they agree on
/// the state and on everything the claim can still ask about the past.
fn find_violation(
    spec: &Spec,
    claim: &Claim,
    timers: &[Option<(u64, usize)>],
    fires: &HashMap<usize, Vec<Fire>>,
) -> Option<Vec<Record>> {
    const STEPS: usize = 14;
    let horizon = if matches!(claim, Claim::Leads(..)) {
        ALL_TIMERS + 1
    } else {
        9
    };
    let last = |pred: &Pred, history: &[Record], now: u64| {
        history
            .iter()
            .rev()
            .find(|r| {
                [false, true]
                    .iter()
                    .any(|a| holds(pred, r, *a) == Some(true))
            })
            .map(|r| (now - r.at).min(horizon))
    };
    let memory = |history: &[Record], now: u64| -> (Option<u64>, Option<u64>) {
        match claim {
            Claim::Never(_) | Claim::Always(_) => (None, None),
            Claim::NeverAfter(_, a) => (last(a, history, now).map(|_| 0), None),
            Claim::Precedes(b, _, within) => {
                (last(b, history, now).map(|e| within.map_or(0, |_| e)), None)
            }
            Claim::ForbidUntil(a, _, _) => (last(a, history, now), None),
            Claim::Eventually(trigger, target, _) | Claim::Leads(trigger, target) => {
                let open = history.iter().enumerate().find(|(i, _)| {
                    [false, true].iter().any(|arrival| {
                        holds(trigger, &history[*i], *arrival) == Some(true)
                            && !(history[*i + 1..].iter().any(|r| {
                                [false, true]
                                    .iter()
                                    .any(|a| holds(target, r, *a) == Some(true))
                            }) || holds(target, &history[*i], *arrival) == Some(true)
                                || (!arrival && holds(target, &history[*i], true) == Some(true)))
                    })
                });
                (open.map(|(_, r)| (now - r.at).min(horizon)), None)
            }
        }
    };
    let start = vec![Record {
        at: 0,
        fired: None,
        state: 0,
    }];
    if violated(claim, &start, 0) {
        return Some(start);
    }
    let mut seen = HashSet::from([(0usize, memory(&start, 0))]);
    let mut queue = VecDeque::from([start]);
    while let Some(history) = queue.pop_front() {
        let here = history.last().unwrap().clone();
        let timer = timers[here.state];
        let stay = timer.map_or(horizon, |(delay, _)| delay.saturating_sub(1));
        if violated(claim, &history, here.at + stay) {
            return Some(history);
        }
        if history.len() > STEPS {
            continue;
        }
        let waits: Vec<u64> = (0..=stay).collect();
        let mut next: Vec<Record> = Vec::new();
        for fire in fires.get(&here.state).into_iter().flatten() {
            for wait in &waits {
                next.push(Record {
                    at: here.at + wait,
                    fired: Some(fire.clone()),
                    state: fire.to,
                });
            }
        }
        if let Some((delay, target)) = timer {
            next.push(Record {
                at: here.at + delay,
                fired: None,
                state: target,
            });
        }
        for record in next {
            let mut longer = history.clone();
            let now = record.at;
            let state = record.state;
            longer.push(record);
            if violated(claim, &longer, now) {
                return Some(longer);
            }
            if seen.insert((state, memory(&longer, now))) {
                queue.push_back(longer);
            }
        }
    }
    assert!(spec.states.len() < 6);
    None
}

fn any_value() -> impl Strategy<Value = Value> {
    let scalar = prop_oneof![
        Just(json!(null)),
        any::<bool>().prop_map(|b| json!(b)),
        (-3i64..4).prop_map(|n| json!(n)),
        (-3.0f64..3.0).prop_map(|n| json!(n)),
        "[a-z]{0,2}".prop_map(|s| json!(s)),
    ];
    prop_oneof![
        8 => scalar.clone(),
        1 => prop::collection::vec(scalar.clone(), 0..3).prop_map(|v| json!(v)),
        1 => scalar.prop_map(|v| json!({ "k": v })),
    ]
}

/// Run a reported counterexample on a fresh engine and judge it here.
fn counterexample_holds(spec: &Spec, claim: &Claim, cx: &Counterexample) -> bool {
    let engine = Engine::new(spec);
    let key = "cx";
    let mut now = 0u64;
    let mut state = 0usize;
    let mut history = vec![Record {
        at: 0,
        fired: None,
        state,
    }];
    let read = |now: u64| {
        engine.clock.store(ORIGIN + now, Ordering::SeqCst);
        index(engine.machines.state_of("m", key).unwrap().as_str())
    };
    read(0);
    let turns = if cx.loop_start.is_some() { 64 } else { 1 };
    for turn in 0..turns {
        let from = if turn == 0 { 0 } else { cx.loop_start.unwrap() };
        for step in &cx.steps[from..] {
            let event = step.request.url.rsplit('/').next().unwrap();
            let event = EVENTS.iter().position(|e| event.starts_with(e));
            now += step.advance_clock_ms.unwrap_or(0);
            let Some(event) = event else {
                if step.advance_clock_ms.is_none() {
                    continue;
                }
                let timer = engine.declared.state(state).and_then(State::next_timer);
                let due = timer.is_some_and(|t| {
                    u64::try_from(t.after.as_millis()).unwrap() == step.advance_clock_ms.unwrap()
                });
                read(now);
                if due {
                    state = index(timer.unwrap().target.as_str());
                    history.push(Record {
                        at: now,
                        fired: None,
                        state,
                    });
                }
                continue;
            };
            let body: Option<Value> = step
                .request
                .body
                .as_deref()
                .map(|b| serde_json::from_str(b).unwrap());
            engine.clock.store(ORIGIN + now, Ordering::SeqCst);
            let ctx = request(body.as_ref());
            match engine
                .machines
                .fire_with_context("m", key, EVENTS[event], Some(&ctx))
            {
                Fired::Moved { from, to } if index(from.as_str()) == state => {
                    state = index(to.as_str());
                    history.push(Record {
                        at: now,
                        fired: Some(Fire {
                            event,
                            body,
                            to: state,
                        }),
                        state,
                    });
                }
                _ => return false,
            }
        }
        let now = match claim {
            Claim::Leads(..) if cx.loop_start.is_none() || turn > 0 => u64::MAX,
            _ => now,
        };
        if violated(claim, &history, now) {
            return true;
        }
    }
    false
}

fn verdict(findings: &[CheckFinding]) -> Option<&CheckFinding> {
    findings.iter().find(|f| f.subject == "claim")
}

#[derive(Debug, Default)]
struct Tally {
    proved: AtomicUsize,
    violated: AtomicUsize,
    unchecked: AtomicUsize,
    vacuous: AtomicUsize,
    bounded: AtomicUsize,
    /// Unchecked although the engine does violate the claim.
    missed: AtomicUsize,
}

fn compare(spec: &Spec, claims: &[Claim], tally: &Tally) -> Result<(), TestCaseError> {
    let engine = Engine::new(spec);
    let timers: Vec<_> = (0..spec.states.len()).map(|s| engine.timer(s)).collect();
    let fires = engine.fires(spec);
    let config = CheckConfig::default().with_rules(vec![CheckCategory::Invariant]);
    let bump = |n: &AtomicUsize| n.fetch_add(1, Ordering::Relaxed);

    for claim in claims {
        if !claim.events().into_iter().all(|e| spec.has_event(e)) {
            continue;
        }
        let registry = MockRegistry::isolated();
        registry.machines().declare("m", spec.machine());
        if !registry.machines().get("m").unwrap().is_drawn() {
            continue;
        }
        registry.add_invariants([claim.invariant()]);
        let out = check_machines_and_invariants(&registry, &[], &config);
        let real = find_violation(spec, claim, &timers, &fires);
        let found = verdict(&out.findings);
        let proved = out.proofs.iter().any(|p| p.subject() == "claim");

        if proved {
            bump(&tally.proved);
            prop_assert!(found.is_none(), "proved and reported: {found:?}");
            prop_assert!(
                real.is_none(),
                "PROVED {claim:?}\nbut the engine does {real:#?}\n{spec:#?}"
            );
            continue;
        }
        let Some(found) = found else {
            return Err(TestCaseError::fail(format!("no verdict on {claim:?}")));
        };
        match found.verdict {
            FindingVerdict::Violated => {
                bump(&tally.violated);
                prop_assert_ne!(&found.rule, "invalid-invariant", "{}", found.message);
                let cx = found.counterexample.as_ref().unwrap();
                prop_assert!(
                    counterexample_holds(spec, claim, cx),
                    "VIOLATED {claim:?}\nby a trace the engine does not confirm: {cx:#?}\n{spec:#?}"
                );
            }
            FindingVerdict::BoundedOk => {
                bump(&tally.bounded);
            }
            _ => {
                if found.rule == "vacuous-invariant" {
                    bump(&tally.vacuous);
                    prop_assert!(real.is_none(), "VACUOUS {claim:?} but {real:#?}\n{spec:#?}");
                } else {
                    bump(&tally.unchecked);
                    if real.is_some() {
                        bump(&tally.missed);
                    }
                }
            }
        }
    }
    Ok(())
}

fn config() -> ProptestConfig {
    ProptestConfig {
        max_shrink_iters: 2_000,
        failure_persistence: None,
        ..ProptestConfig::default()
    }
}

#[test]
fn verdicts_agree_with_the_engine() {
    let tally = Tally::default();
    TestRunner::new(config())
        .run(&case(), |(spec, claims)| compare(&spec, &claims, &tally))
        .unwrap_or_else(|failure| panic!("{failure}\n{tally:?}"));
    println!("{tally:?}");
    let count = |n: &AtomicUsize| n.load(Ordering::Relaxed);
    assert!(
        count(&tally.proved) > 0 && count(&tally.violated) > 0,
        "nothing was decided, so nothing was compared: {tally:?}"
    );
}

proptest! {
    #![proptest_config(config())]

    #[test]
    fn a_guard_is_never_called_impossible_when_a_request_opens_it(
        source in guard(),
        requests in prop::collection::vec((prop::option::of(any_value()), prop::option::of(any_value())), 40),
    ) {
        let analysis = analyze_guard_expr("g", &source);
        let machines = Machines::new([]);
        machines.register_expr_guard("m", "g", source.as_str());
        for (a, b) in requests {
            let mut body = serde_json::Map::new();
            body.extend(a.map(|a| ("a".to_string(), a)));
            body.extend(b.map(|b| ("b".to_string(), b)));
            let body = Value::Object(body);
            let opens = machines.evaluate_guard("m", "g", "k", Some(&request(Some(&body))));
            match &analysis.status {
                GuardStatus::Unsatisfiable { .. } => prop_assert!(!opens, "`{source}` opens for {body}"),
                GuardStatus::Tautology(_) => prop_assert!(opens, "`{source}` refuses {body}"),
                GuardStatus::Satisfiable(_) | GuardStatus::Opaque { .. } => {}
            }
        }
    }
}
