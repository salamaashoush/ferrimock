//! Where the state of a record leads, as the traffic shows it.
//!
//! That a paid order cannot be paid again shows only where a server refused it.
//! So there is a machine where one was seen to refuse something, and what it
//! allows is what was seen to work. Without a refusal nothing says that there
//! are any rules, and every change is allowed.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map as JsonMap, Value as JsonValue};

use super::entities::{Api, Operation, Role};
use super::traffic::{Exchange, Object};
use crate::core::world::store::values::key_text;

/// The states of a field.
#[derive(Debug, Clone, Default)]
pub(super) struct Machine {
    pub entity: String,
    pub field: String,
    /// The first is where a record starts.
    pub states: Vec<String>,
    /// Where an event leads from a state, with how often that was seen.
    pub edges: BTreeMap<(String, String), (String, usize)>,
    /// Events that were refused in a state.
    pub refused: BTreeSet<(String, String)>,
    /// Operations that a refusal is an answer of.
    pub operations: BTreeSet<usize>,
}

impl Machine {
    /// Whether the event `name` of it does the same as `sets`.
    pub fn is_only(&self, name: &str, sets: &Object) -> bool {
        let mut targets = self
            .edges
            .iter()
            .filter(|((_, event), _)| event == name)
            .map(|(_, (target, _))| target)
            .peekable();
        let set = sets.get(&self.field).and_then(JsonValue::as_str);
        sets.len() == 1
            && targets.peek().is_some()
            && targets.all(|target| set == Some(target.as_str()))
    }

    /// `{ open: { pay: paid }, paid: {} }`
    pub fn written(&self) -> JsonValue {
        let states = self.states.iter().map(|state| {
            let edges = self.edges.iter().filter(|((from, _), _)| from == state);
            let edges = edges.map(|((_, event), (to, _))| (event.clone(), to.clone().into()));
            (state.clone(), edges.collect::<JsonMap<_, _>>().into())
        });
        states.collect::<JsonMap<_, _>>().into()
    }

    /// Events in states that nobody has tried, which it refuses all the same.
    pub fn guessed(&self) -> Vec<(String, String)> {
        let events: BTreeSet<&String> = self.edges.keys().map(|(_, event)| event).collect();
        let mut guessed = Vec::new();
        for state in &self.states {
            for event in &events {
                let pair = (state.clone(), (*event).clone());
                if !self.edges.contains_key(&pair) && !self.refused.contains(&pair) {
                    guessed.push(pair);
                }
            }
        }
        guessed
    }
}

/// What a request does to the field, in one word.
fn event_of(operation: &Operation, exchange: &Exchange<'_>, field: &str) -> Option<String> {
    match &operation.role {
        Role::Action(sets) if sets.contains_key(field) => operation.resource().map(str::to_string),
        // Who sets a status gives no name to it but that of the status.
        Role::Update => {
            let sent = exchange.sent.as_ref()?.get(field)?.as_str()?;
            Some(sent.to_string())
        }
        _ => None,
    }
}

/// The machines of fields that hold one of a few words.
///
/// `sessions` are the records as they were when each recording began.
pub(super) fn read(
    api: &Api,
    sessions: &[Api],
    document: &JsonValue,
    exchanges: &[Exchange<'_>],
) -> Vec<Machine> {
    let mut machines = Vec::new();
    for (at, entity) in api.entities.iter().enumerate() {
        let fields = document
            .pointer(&format!("/components/schemas/{}/properties", entity.name))
            .and_then(JsonValue::as_object);
        for (field, schema) in fields.into_iter().flatten() {
            let mut known: BTreeSet<String> = BTreeSet::new();
            let members = schema.get("enum").and_then(JsonValue::as_array);
            known.extend(
                members
                    .into_iter()
                    .flatten()
                    .filter_map(|held| Some(held.as_str()?.to_string())),
            );
            if let Some(machine) = read_field(api, sessions, at, field, known, exchanges) {
                machines.push(machine);
            }
        }
    }
    machines
}

fn read_field(
    api: &Api,
    sessions: &[Api],
    at: usize,
    field: &str,
    mut known: BTreeSet<String>,
    exchanges: &[Exchange<'_>],
) -> Option<Machine> {
    let entity = api.entities.get(at)?;
    let mut machine = Machine {
        entity: entity.name.clone(),
        field: field.to_string(),
        ..Machine::default()
    };
    let state_in = |record: &Object| Some(record.get(field)?.as_str()?.to_string());
    // Where each record is, as far as anybody was told.
    let mut current: BTreeMap<String, String> = BTreeMap::new();
    let mut session = None;
    let mut first: BTreeMap<String, usize> = BTreeMap::new();

    let mut turns: Vec<(usize, usize)> = Vec::new();
    for (number, operation) in api.operations.iter().enumerate() {
        if operation.entity == Some(at) {
            turns.extend(operation.asked.iter().map(|place| (*place, number)));
        }
    }
    turns.sort_unstable();
    for (place, number) in turns {
        let exchange = exchanges.get(place)?;
        let operation = api.operations.get(number)?;
        if session.replace(exchange.session) != Some(exchange.session) {
            let then = sessions.get(exchange.session)?.entities.get(at)?;
            let records = then.records.iter();
            current = records
                .filter_map(|(key, record)| Some((key.clone(), state_in(record)?)))
                .collect();
        }
        let shown = super::document::shown_in(exchange, operation);
        let asked = match operation.role {
            Role::Action(_) => exchange.segments.iter().rev().nth(1),
            Role::Update => exchange.segments.last(),
            _ => None,
        };
        if let Some(event) = event_of(operation, exchange, field)
            && let Some(key) = asked
            && let Some(from) = current.get(key).cloned()
        {
            if exchange.succeeded() {
                let sent = || match &operation.role {
                    Role::Action(sets) => state_in(sets),
                    _ => state_in(exchange.sent.as_ref()?.as_object()?),
                };
                let to = shown.first().and_then(|record| state_in(record));
                let to = to.or_else(sent)?;
                known.extend([from.clone(), to.clone()]);
                if to != from {
                    let edge = machine
                        .edges
                        .entry((from, event))
                        .or_insert((to.clone(), 0));
                    if edge.0 != to {
                        // The same step led elsewhere, so something else decides.
                        return None;
                    }
                    edge.1 += 1;
                }
            } else if exchange.status == http::StatusCode::CONFLICT.as_u16() {
                known.insert(from.clone());
                machine.refused.insert((from, event));
                machine.operations.insert(number);
            }
        }
        if !exchange.succeeded() {
            continue;
        }
        for record in shown {
            let Some(key) = record.get(&entity.key).and_then(key_text) else {
                continue;
            };
            let Some(state) = state_in(record) else {
                continue;
            };
            if operation.role == Role::Create {
                *first.entry(state.clone()).or_default() += 1;
            }
            current.insert(key, state);
        }
    }
    let is_enforced = !machine.refused.is_empty()
        && !machine.edges.is_empty()
        && machine
            .refused
            .iter()
            .all(|pair| !machine.edges.contains_key(pair));
    if !is_enforced {
        return None;
    }
    // One starts where most of those did that somebody made, or else where
    // nothing leads to.
    let leads_to: BTreeSet<&String> = machine.edges.values().map(|(to, _)| to).collect();
    let start = first
        .into_iter()
        .max_by_key(|(_, times)| *times)
        .map(|(state, _)| state)
        .or_else(|| {
            known
                .iter()
                .find(|state| !leads_to.contains(state))
                .cloned()
        })
        .or_else(|| known.first().cloned())?;
    machine.states = vec![start];
    let mut next = 0;
    while let Some(state) = machine.states.get(next).cloned() {
        next += 1;
        for ((from, _), (to, _)) in &machine.edges {
            if *from == state && !machine.states.contains(to) {
                machine.states.push(to.clone());
            }
        }
    }
    let rest = known
        .into_iter()
        .filter(|state| !machine.states.contains(state));
    let rest = rest.collect::<Vec<_>>();
    machine.states.extend(rest);
    Some(machine)
}
