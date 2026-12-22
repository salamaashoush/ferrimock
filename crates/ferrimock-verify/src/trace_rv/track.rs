//! Reconstructs what each instance of a declared machine did during a trace.
//!
//! The recording is taken as complete: between two sightings of an instance at
//! most one declared move was taken, plus any `after:` timers that had time to
//! fire. Where several moves explain a sighting, the steps they disagree on are
//! kept as `maybe` rather than guessed.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use ferrimock::core::machine::{Machine, Move};
use ferrimock::engine::MockMatcher;
use ferrimock::types::RequestContext;

use super::{TraceEvent, extract_envelope_objects};
use crate::lattice::{build_reusable_matcher, run_on_matcher};
use crate::tefsm::CompiledMachine;
use crate::tefsm::guard::request_context;
use crate::tefsm::model::KeyExpr;

/// One entry of an instance into a state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Step {
    /// Trace event that revealed this step.
    pub event: usize,
    pub to: String,
    /// Events that may have caused it; `None` is a timer or an unnamed move.
    pub causes: BTreeSet<Option<String>>,
    /// Earliest and latest wall-clock time of the entry.
    pub earliest: u64,
    pub latest: u64,
    /// The exchange itself performed the move, so its request and response
    /// times are the times of the step.
    pub exact: bool,
    pub maybe: bool,
}

#[derive(Debug, Clone, Default)]
pub(super) struct Track {
    pub steps: Vec<Step>,
    /// Nothing happened to this instance before its first step.
    pub fresh: bool,
    /// Start of the last exchange that showed the state.
    pub last_seen: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum IssueKind {
    IllegalMove,
    UndeclaredState,
    /// Overlapping exchanges leave more than one order possible.
    Concurrent,
    /// The route names a machine but its key is not in the recording.
    NoKey,
}

#[derive(Debug, Clone)]
pub(super) struct Issue {
    pub kind: IssueKind,
    pub key: String,
    pub event: usize,
    pub previous: Option<usize>,
    pub detail: String,
}

#[derive(Debug, Default)]
pub(super) struct Tracks {
    pub by_key: BTreeMap<String, Track>,
    pub issues: Vec<Issue>,
    /// Moves and sightings compared against the declaration.
    pub checked: usize,
}

struct Route<'a> {
    matcher: MockMatcher,
    key: &'a KeyExpr,
    fires: Option<(&'a str, bool)>,
}

impl Route<'_> {
    /// What a template of this mock would see of the exchange, if it matches.
    fn context(&self, ev: &TraceEvent) -> Option<RequestContext> {
        let request = ev.to_concrete_request();
        let matched = run_on_matcher(&self.matcher, &request)?;
        let mut ctx = request_context(&request);
        ctx.captures = matched.captures;
        Some(ctx)
    }
}

fn scalar(value: &Value) -> Option<String> {
    match value {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// What one exchange says about one instance.
struct Sighting {
    key: String,
    fired: Option<(String, bool)>,
    state: Option<String>,
}

struct Current {
    state: String,
    since: (u64, u64),
}

#[derive(Default)]
struct Cursor {
    current: Option<Current>,
    seen: bool,
    last: Option<(usize, u64, u64)>,
    /// Latest end of any exchange on this instance, and the states it held
    /// while the exchanges that may still overlap the next one were open.
    open_until: u64,
    recent: Vec<(u64, String)>,
}

pub(super) fn follow(events: &[TraceEvent], machine: &Machine, model: &CompiledMachine) -> Tracks {
    let routes = bound_routes(model);
    let mut out = Tracks::default();
    let mut cursors: BTreeMap<String, Cursor> = BTreeMap::new();

    for ev in events {
        for sighting in sightings(ev, machine, model, &routes, &mut out) {
            let cursor = cursors.entry(sighting.key.clone()).or_default();
            advance(ev, machine, &sighting, cursor, &mut out);
        }
    }
    out
}

fn bound_routes(model: &CompiledMachine) -> Vec<Route<'_>> {
    let fires = model.fire_routes.iter().map(|fire| {
        (
            &fire.route,
            Some((fire.event.as_str(), fire.handles_refusal)),
        )
    });
    let branches = model
        .branch_routes
        .iter()
        .map(|branch| (&branch.route, None));
    fires
        .chain(branches)
        .filter_map(|(route, fires)| {
            Some(Route {
                matcher: build_reusable_matcher(std::slice::from_ref(route.mock.as_ref()?)),
                key: &route.key,
                fires,
            })
        })
        .collect()
}

fn sightings(
    ev: &TraceEvent,
    machine: &Machine,
    model: &CompiledMachine,
    routes: &[Route<'_>],
    out: &mut Tracks,
) -> Vec<Sighting> {
    if !(200..300).contains(&ev.status) {
        return Vec::new();
    }
    let name = model.name.as_str();
    let objects = ev
        .resp_json
        .as_ref()
        .map_or_default(|payload| extract_envelope_objects(payload, name));

    let bound = routes.iter().find_map(|route| {
        let ctx = route.context(ev)?;
        Some((route, route.key.resolve(&ctx)))
    });
    if let Some((route, key)) = bound {
        let Some(key) = key else {
            out.issues.push(Issue {
                kind: IssueKind::NoKey,
                key: String::new(),
                event: ev.index,
                previous: None,
                detail: format!("cannot evaluate key {:?}", route.key),
            });
            return Vec::new();
        };
        let state = objects.iter().find_map(|obj| declared_state(obj, machine));
        return vec![Sighting {
            key,
            fired: route
                .fires
                .map(|(event, conflict)| (event.to_string(), conflict)),
            state: state.map(str::to_string),
        }];
    }

    let mut found = Vec::new();
    for obj in objects {
        let own_key = own_key(obj, name);
        let addressed = addressed_key(&ev.path, name);
        if !relates(ev, obj, name) {
            continue;
        }
        let Some(key) = own_key.clone().or(addressed.clone()) else {
            continue;
        };
        if let Some(state) = declared_state(obj, machine) {
            found.push(Sighting {
                key,
                fired: None,
                state: Some(state.to_string()),
            });
        } else if own_key.is_some()
            && (addressed.is_some() || collection_of(&ev.path, name) || tagged(obj, name))
            && let Some(unknown) = ["status", "state"]
                .into_iter()
                .find_map(|k| obj.get(k).and_then(Value::as_str))
        {
            out.checked += 1;
            out.issues.push(Issue {
                kind: IssueKind::UndeclaredState,
                key,
                event: ev.index,
                previous: None,
                detail: unknown.to_string(),
            });
        }
    }
    found
}

pub(super) fn declared_state<'a>(
    obj: &'a serde_json::Map<String, Value>,
    machine: &Machine,
) -> Option<&'a str> {
    ["status", "state"]
        .into_iter()
        .filter_map(|k| obj.get(k).and_then(Value::as_str))
        .find(|s| machine.get(s).is_some())
}

pub(super) fn names_of(entity: &str) -> [String; 4] {
    let lower = entity.to_ascii_lowercase();
    let stem = lower.strip_suffix('y').unwrap_or(&lower);
    [
        format!("{lower}s"),
        format!("{lower}es"),
        format!("{stem}ies"),
        lower.clone(),
    ]
}

/// The path segment that follows the entity's collection, when it ends there.
fn addressed_key(path: &str, entity: &str) -> Option<String> {
    let names = names_of(entity);
    let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    let at = segs
        .iter()
        .rposition(|seg| names.contains(&seg.to_ascii_lowercase()))?;
    (segs.len() == at + 2)
        .then(|| segs.get(at + 1).map(ToString::to_string))
        .flatten()
}

fn collection_of(path: &str, entity: &str) -> bool {
    path.rsplit('/')
        .find(|s| !s.is_empty())
        .is_some_and(|last| names_of(entity).contains(&last.to_ascii_lowercase()))
}

fn mentions(path: &str, entity: &str) -> bool {
    let names = names_of(entity);
    path.split('/')
        .any(|seg| names.contains(&seg.to_ascii_lowercase()))
}

fn tagged(obj: &serde_json::Map<String, Value>, entity: &str) -> bool {
    ["type", "kind", "entity"]
        .into_iter()
        .filter_map(|k| obj.get(k).and_then(Value::as_str))
        .any(|t| t.eq_ignore_ascii_case(entity))
        || obj.contains_key(&format!("{}_id", entity.to_ascii_lowercase()))
}

pub(super) fn relates(ev: &TraceEvent, obj: &serde_json::Map<String, Value>, entity: &str) -> bool {
    mentions(&ev.path, entity) || tagged(obj, entity)
}

fn own_key(obj: &serde_json::Map<String, Value>, entity: &str) -> Option<String> {
    let id_field = format!("{}_id", entity.to_ascii_lowercase());
    [id_field.as_str(), "id", "key"]
        .into_iter()
        .find_map(|k| obj.get(k).and_then(scalar))
}

/// One way an instance can have got from where it was to where it was seen.
struct Path {
    moves: Vec<Hop>,
}

struct Hop {
    to: String,
    /// The event taken, or `None` for a timer or an unnamed move.
    cause: Option<String>,
    /// When a timer fired; an event happens when it is seen.
    window: Option<(u64, u64)>,
}

impl Hop {
    fn by_timer(entered: &Current) -> Self {
        Self {
            to: entered.state.clone(),
            cause: None,
            window: Some(entered.since),
        }
    }
}

const MAX_TIMER_CHAIN: usize = 32;

/// States reachable from `state` by waiting, with the entry window of each.
/// The second value is the first of them it can still be in: every earlier one
/// has certainly been left.
fn timer_chain(machine: &Machine, start: &Current, from: u64, until: u64) -> (Vec<Current>, usize) {
    let mut chain = vec![Current {
        state: start.state.clone(),
        since: start.since,
    }];
    let mut forced = 0usize;
    while chain.len() <= MAX_TIMER_CHAIN {
        let Some(last) = chain.last() else {
            break;
        };
        let Some(timer) = machine
            .get(&last.state)
            .and_then(|s| s.after.iter().min_by_key(|t| t.after))
        else {
            break;
        };
        let delay = u64::try_from(timer.after.as_millis()).unwrap_or(u64::MAX);
        let window = (
            last.since.0.saturating_add(delay),
            last.since.1.saturating_add(delay),
        );
        if window.0 > until {
            break;
        }
        if window.1 <= from && forced + 1 == chain.len() {
            forced = chain.len();
        }
        chain.push(Current {
            state: timer.target.to_string(),
            since: (window.0, window.1.min(until)),
        });
    }
    (chain, forced)
}

fn explanations(
    machine: &Machine,
    current: &Current,
    ev: &TraceEvent,
    fired: Option<&str>,
    seen: Option<&str>,
) -> Vec<Path> {
    let (chain, forced) = timer_chain(machine, current, ev.timestamp_ms, ev.end_ms());
    let mut found = Vec::new();
    let timers_to = |k: usize| -> Vec<Hop> {
        chain
            .iter()
            .take(k + 1)
            .skip(1)
            .map(Hop::by_timer)
            .collect()
    };

    for (k, at) in chain.iter().enumerate() {
        // An exchange that fires an event moves at that moment, so a timer that
        // must have fired by then already did.
        if fired.is_some() && k < forced {
            continue;
        }
        if fired.is_none() && seen == Some(at.state.as_str()) && k >= forced {
            found.push(Path {
                moves: timers_to(k),
            });
        }
        let edges: Vec<(Option<String>, String)> = if machine.is_drawn() {
            machine
                .edges_from(&at.state)
                .filter(|e| fired.is_none_or(|f| e.event == f))
                .map(|e| (Some(e.event.to_string()), e.target.to_string()))
                .collect()
        } else if fired.is_none() {
            machine
                .states()
                .iter()
                .filter(|s| s.name != at.state.as_str())
                .filter(|s| machine.allows(Some(&at.state), &s.name) == Move::Allowed)
                .map(|s| (None, s.name.to_string()))
                .collect()
        } else {
            Vec::new()
        };
        for (cause, target) in edges {
            let entered = Current {
                state: target.clone(),
                since: (current.since.0.max(at.since.0), ev.end_ms()),
            };
            let (after, _) = timer_chain(machine, &entered, 0, ev.end_ms());
            let landing = after
                .iter()
                .position(|landed| seen.is_none_or(|s| s == landed.state));
            if let Some(m) = landing {
                let mut moves = timers_to(k);
                moves.push(Hop {
                    to: target,
                    cause,
                    window: None,
                });
                moves.extend(after.iter().take(m + 1).skip(1).map(Hop::by_timer));
                found.push(Path { moves });
            }
        }
    }
    // A sighting that needs no move is explained by no move.
    if found.iter().any(|p| p.moves.is_empty()) {
        found.retain(|p| p.moves.is_empty());
    }
    found
}

fn advance(
    ev: &TraceEvent,
    machine: &Machine,
    sighting: &Sighting,
    cursor: &mut Cursor,
    out: &mut Tracks,
) {
    let overlapping = cursor.seen && ev.timestamp_ms < cursor.open_until;
    let previous = cursor.last;
    if cursor.current.is_none() {
        first_sighting(ev, machine, sighting, cursor, out);
    } else {
        next_sighting(ev, machine, sighting, cursor, overlapping, out);
    }
    if sighting.state.is_some() || sighting.fired.is_some() {
        let track = out.by_key.entry(sighting.key.clone()).or_default();
        if cursor.current.is_some() {
            track.last_seen = track.last_seen.max(ev.timestamp_ms);
        }
    }
    cursor.seen = true;
    cursor.last = match previous {
        Some((_, start, _)) if start > ev.timestamp_ms => previous,
        _ => Some((ev.index, ev.timestamp_ms, ev.end_ms())),
    };
    cursor.open_until = cursor.open_until.max(ev.end_ms());
    if let Some(ref current) = cursor.current {
        cursor.recent.push((ev.end_ms(), current.state.clone()));
    }
}

fn first_sighting(
    ev: &TraceEvent,
    machine: &Machine,
    sighting: &Sighting,
    cursor: &mut Cursor,
    out: &mut Tracks,
) {
    let initial = machine.initial().map(|s| s.name.to_string());
    let window = (ev.timestamp_ms, ev.end_ms());
    let track = out.by_key.entry(sighting.key.clone()).or_default();
    let step = |to: &str, causes: BTreeSet<Option<String>>, exact: bool| Step {
        event: ev.index,
        to: to.to_string(),
        causes,
        earliest: if exact { window.0 } else { 0 },
        latest: window.1,
        exact,
        maybe: false,
    };

    if let Some((event, conflict)) = &sighting.fired {
        let sources: Vec<(&str, &str)> = machine
            .states()
            .iter()
            .filter_map(|s| {
                let edge = machine.edge(&s.name, event)?;
                sighting
                    .state
                    .as_deref()
                    .is_none_or(|seen| seen == edge.target)
                    .then_some((s.name.as_str(), edge.target.as_str()))
            })
            .collect();
        let targets: BTreeSet<&str> = sources.iter().map(|(_, to)| *to).collect();
        let sole = targets.first().filter(|_| targets.len() == 1).copied();
        if let Some(target) = sole {
            out.checked += 1;
            let from_start = initial
                .as_deref()
                .is_some_and(|i| sources.iter().all(|(from, _)| *from == i));
            if from_start && !cursor.seen {
                track.fresh = true;
                if let Some(ref initial) = initial {
                    track
                        .steps
                        .push(step(initial, std::iter::once(None).collect(), true));
                }
            }
            track.steps.push(step(
                target,
                std::iter::once(Some(event.clone())).collect(),
                true,
            ));
            cursor.current = Some(Current {
                state: target.to_string(),
                since: window,
            });
            return;
        }
        if targets.is_empty() && !conflict {
            out.checked += 1;
            out.issues.push(Issue {
                kind: IssueKind::IllegalMove,
                key: sighting.key.clone(),
                event: ev.index,
                previous: None,
                detail: match &sighting.state {
                    Some(seen) => {
                        format!("`{event}` succeeded but no `{event}` edge leads to `{seen}`")
                    }
                    None => format!("`{event}` succeeded but no state has a `{event}` edge"),
                },
            });
        }
        if sighting.state.is_none() {
            track.fresh = false;
            track.steps.extend(targets.into_iter().map(|target| Step {
                maybe: true,
                ..step(target, std::iter::once(Some(event.clone())).collect(), true)
            }));
            return;
        }
    }

    if let Some(ref seen) = sighting.state {
        out.checked += 1;
        if !cursor.seen {
            track.fresh = initial.as_deref() == Some(seen.as_str()) || ev.status == 201;
        }
        track
            .steps
            .push(step(seen, std::iter::once(None).collect(), false));
        cursor.current = Some(Current {
            state: seen.clone(),
            since: (0, window.1),
        });
    }
}

fn next_sighting(
    ev: &TraceEvent,
    machine: &Machine,
    sighting: &Sighting,
    cursor: &mut Cursor,
    overlapping: bool,
    out: &mut Tracks,
) {
    let Some(current) = cursor.current.take() else {
        return;
    };
    let previous = cursor.last;
    let fired = sighting.fired.as_ref().map(|(event, _)| event.as_str());
    let seen = sighting.state.as_deref();
    if fired.is_none() && seen.is_none() {
        cursor.current = Some(current);
        return;
    }
    out.checked += 1;

    let stale = fired.is_none()
        && overlapping
        && cursor
            .recent
            .iter()
            .rev()
            .zip(cursor.recent.iter().rev().skip(1))
            .any(|((ended, _), (_, before))| {
                *ended > ev.timestamp_ms && Some(before.as_str()) == seen
            });
    let paths = explanations(machine, &current, ev, fired, seen);
    if paths.is_empty() {
        let conflict_kept_state = sighting
            .fired
            .as_ref()
            .is_some_and(|(_, conflict)| *conflict)
            && seen.is_none_or(|s| s == current.state);
        if conflict_kept_state || stale {
            cursor.current = Some(current);
            return;
        }
        let landed = seen.map_or_else(
            || format!("`{}` has no edge for it", current.state),
            |s| format!("`{}` -> `{s}`", current.state),
        );
        let kind = if overlapping {
            IssueKind::Concurrent
        } else {
            IssueKind::IllegalMove
        };
        out.issues.push(Issue {
            kind,
            key: sighting.key.clone(),
            event: ev.index,
            previous: previous.map(|(idx, _, _)| idx),
            detail: if let Some(event) = fired {
                format!("`{event}` succeeded: {landed}")
            } else {
                let label = seen.map_or("", |s| {
                    if s == current.state {
                        "overdue timer "
                    } else {
                        match machine.allows(Some(&current.state), s) {
                            Move::Backward => "backward transition ",
                            Move::NoSuchState => "unknown state ",
                            Move::Undeclared | Move::Allowed => "undeclared transition ",
                        }
                    }
                });
                format!("{label}{landed}")
            },
        });
        let track = out.by_key.entry(sighting.key.clone()).or_default();
        cursor.current = if let Some(s) = seen {
            track.steps.push(Step {
                event: ev.index,
                to: s.to_string(),
                causes: std::iter::once(fired.map(str::to_string)).collect(),
                earliest: previous.map_or(0, |(_, start, _)| start),
                latest: ev.end_ms(),
                exact: fired.is_some(),
                maybe: overlapping,
            });
            Some(Current {
                state: s.to_string(),
                since: (ev.timestamp_ms, ev.end_ms()),
            })
        } else {
            Some(current)
        };
        return;
    }
    if paths.iter().any(|p| p.moves.is_empty()) {
        cursor.current = Some(current);
        return;
    }

    let since = previous.map_or(0, |(_, start, _)| start);
    let track = out.by_key.entry(sighting.key.clone()).or_default();
    let landed: BTreeSet<&str> = paths
        .iter()
        .filter_map(|p| p.moves.last().map(|hop| hop.to.as_str()))
        .collect();
    let same_shape = paths.iter().all(|p| {
        paths.first().is_some_and(|q| {
            p.moves.len() == q.moves.len()
                && p.moves.iter().zip(&q.moves).all(|(a, b)| a.to == b.to)
        })
    });

    let mut steps: Vec<Step> = Vec::new();
    for path in &paths {
        let last = path.moves.len().saturating_sub(1);
        for (at, Hop { to, cause, window }) in path.moves.iter().enumerate() {
            let by_exchange = fired.is_some() && cause.is_some();
            let (earliest, latest) = match (window, by_exchange) {
                (Some(w), _) => *w,
                (None, true) => (ev.timestamp_ms, ev.end_ms()),
                (None, false) => (since, ev.end_ms()),
            };
            let candidate = Step {
                event: ev.index,
                to: to.clone(),
                causes: std::iter::once(cause.clone()).collect(),
                earliest,
                latest,
                exact: by_exchange,
                maybe: !same_shape && (at != last || landed.len() != 1),
            };
            let twin = steps.iter_mut().enumerate().find(|(slot, s)| {
                s.to == candidate.to && s.maybe == candidate.maybe && (!same_shape || *slot == at)
            });
            if let Some((_, twin)) = twin {
                twin.causes.extend(candidate.causes);
                twin.earliest = twin.earliest.min(candidate.earliest);
                twin.latest = twin.latest.max(candidate.latest);
                twin.exact &= candidate.exact;
            } else {
                steps.push(candidate);
            }
        }
    }
    steps.sort_by_key(|s| !s.maybe);
    let end = steps.last().map(|s| (s.to.clone(), s.earliest, s.latest));
    track.steps.extend(steps);
    if landed.len() == 1
        && let Some((state, earliest, latest)) = end
    {
        cursor.current = Some(Current {
            state,
            since: (earliest, latest),
        });
    } else {
        track.fresh = false;
    }
}
