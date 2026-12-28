//! Asking what was learned for all that was recorded.
//!
//! What a reading of the traffic is worth shows here and nowhere else: each
//! recorded request is sent to the world that was learned, in order, so that
//! what one request changes is there for the next.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value as JsonValue;

use super::entities::{Api, Link, Operation, Role};
use super::traffic::{Exchange, Object, records_in};
use crate::consolidator::fidelity::{self, FidelityOptions};
use crate::core::world::store::values::key_text;
use crate::engine::MockMatcher;
use crate::recorder::RecordedRequest;
use crate::spec::bind::rest::paging::Pagination;

/// Requests that stand or fall together: those of one operation that name the
/// same query parameters, apart from the ones that turn pages.
pub(super) type Unit = (usize, BTreeSet<String>);

pub(super) fn unit_of(at: usize, exchange: &Exchange<'_>, paging: &Pagination) -> Unit {
    let named = exchange
        .query
        .iter()
        .filter(|(name, _)| !paging.pages_by(name))
        .map(|(name, _)| name.clone())
        .collect();
    (at, named)
}

/// How the requests of a unit went.
#[derive(Debug, Clone, Default)]
pub(super) struct Outcome {
    pub right: usize,
    pub wrong: usize,
    /// What the first that went wrong was about.
    pub reason: Option<String>,
    /// Values that were the same, of all that were compared.
    pub same: usize,
    pub compared: usize,
}

impl Outcome {
    /// One in ten may be odd. More of them mean that it works otherwise.
    pub fn holds(&self) -> bool {
        self.wrong * 10 <= self.right + self.wrong && self.right > 0
    }

    /// How it went in another recording.
    pub fn add(&mut self, other: Self) {
        self.right += other.right;
        self.wrong += other.wrong;
        self.same += other.same;
        self.compared += other.compared;
        self.reason = self.reason.take().or(other.reason);
    }

    fn fail(&mut self, reason: String) {
        self.wrong += 1;
        self.reason.get_or_insert(reason);
    }
}

/// Whether an answer is one that a world gives. What a server refuses for its
/// own reasons, or cannot do just now, says nothing about its records.
pub(super) fn is_answerable(exchange: &Exchange<'_>, is_refusing: bool) -> bool {
    exchange.succeeded() || exchange.status == 404 || is_refusing && exchange.status == 409
}

/// What of the traffic to replay.
pub(super) struct Replayed<'a> {
    pub turns: &'a [(usize, Unit)],
    pub left_out: &'a BTreeSet<Unit>,
    /// Operations that a machine refuses at times.
    pub refusing: &'a BTreeSet<usize>,
}

/// Names a world gives to what it makes, by the ones that were recorded.
#[derive(Debug, Default)]
struct Renamed {
    names: BTreeMap<String, JsonValue>,
}

impl Renamed {
    fn note(&mut self, recorded: Option<&JsonValue>, given: Option<&JsonValue>) {
        if let (Some(recorded), Some(given)) = (recorded, given)
            && recorded != given
            && let Some(name) = key_text(recorded)
        {
            self.names.insert(name, given.clone());
        }
    }

    fn text(&self, name: &str) -> String {
        self.names
            .get(name)
            .and_then(key_text)
            .unwrap_or_else(|| name.to_string())
    }

    /// A body with the new names in the fields that hold keys.
    fn body(&self, value: &mut JsonValue, fields: &BTreeSet<&str>, is_key: bool) {
        match value {
            JsonValue::Object(object) => {
                for (name, held) in object {
                    self.body(held, fields, fields.contains(name.as_str()));
                }
            }
            JsonValue::Array(items) => {
                for item in items {
                    self.body(item, fields, is_key);
                }
            }
            held if is_key => {
                if let Some(name) = key_text(held).and_then(|name| self.names.get(&name)) {
                    *held = name.clone();
                }
            }
            _ => {}
        }
    }
}

/// Replay every exchange of the units that are not left out.
pub(super) async fn replay(
    matcher: &MockMatcher,
    api: &Api,
    exchanges: &[Exchange<'_>],
    replayed: &Replayed<'_>,
) -> BTreeMap<Unit, Outcome> {
    let options = FidelityOptions {
        strict_null: false,
        strict_numbers: false,
        ..FidelityOptions::default()
    };
    let paging = Pagination::of(&crate::profile::DefaultProfile);
    let mut keys: BTreeSet<&str> = BTreeSet::new();
    for entity in &api.entities {
        keys.insert(&entity.key);
        for (field, link) in &entity.links {
            if matches!(link, Link::Key(_)) {
                keys.insert(field);
            }
        }
    }

    let mut renamed = Renamed::default();
    let mut outcomes: BTreeMap<Unit, Outcome> = BTreeMap::new();
    for (at, unit) in replayed.turns {
        let (Some(exchange), Some(operation)) = (exchanges.get(*at), api.operations.get(unit.0))
        else {
            continue;
        };
        let is_refusing = replayed.refusing.contains(&unit.0);
        if replayed.left_out.contains(unit) || !is_answerable(exchange, is_refusing) {
            continue;
        }
        let outcome = outcomes.entry(unit.clone()).or_default();
        let request = asked_again(exchange, &renamed, &keys);
        let Some(answered) = fidelity::replay_one(matcher, &request).await else {
            outcome.fail("nothing answers it".to_string());
            continue;
        };
        if answered.status != exchange.status {
            outcome.fail(format!(
                "answered {} and not {}",
                answered.status, exchange.status
            ));
            continue;
        }
        let given: Option<JsonValue> = serde_json::from_str(&answered.body).ok();
        let Some(recorded) = &exchange.answer else {
            if given.is_none() {
                outcome.right += 1;
            } else {
                outcome.fail("answered with a body and not without".to_string());
            }
            continue;
        };
        let Some(given) = given else {
            outcome.fail("answered without the body".to_string());
            continue;
        };
        if exchange.succeeded() {
            if let Some(entity) = api.entity(operation.entity)
                && operation.role == Role::Create
            {
                let place = operation
                    .place
                    .as_ref()
                    .and_then(|place| place.field.as_ref());
                let key = |answer: &JsonValue| {
                    place
                        .map_or(Some(answer), |field| answer.get(field))
                        .and_then(|record| record.get(&entity.key))
                        .cloned()
                };
                renamed.note(key(recorded).as_ref(), key(&given).as_ref());
            }
            note_cursors(&mut renamed, recorded, &given);
        }
        let wrong = fidelity::compare_shape(recorded, &given, &options);
        if let Some(first) = wrong.into_iter().next() {
            outcome.fail(first);
            continue;
        }
        if let Some(reason) = other_records(api, operation, exchange, &given, &renamed, &paging) {
            outcome.fail(reason);
            continue;
        }
        outcome.right += 1;
        compare_values(recorded, &given, outcome);
    }
    outcomes
}

fn asked_again(
    exchange: &Exchange<'_>,
    renamed: &Renamed,
    keys: &BTreeSet<&str>,
) -> RecordedRequest {
    let mut request = exchange.source.request.clone();
    if renamed.names.is_empty() {
        return request;
    }
    let segments: Vec<String> = exchange
        .segments
        .iter()
        .map(|segment| urlencoding::encode(&renamed.text(segment)).into_owned())
        .collect();
    request.uri = format!("/{}", segments.join("/"));
    if !exchange.query.is_empty() {
        let pairs: Vec<String> = exchange
            .query
            .iter()
            .map(|(name, value)| {
                let value = renamed.text(value);
                format!(
                    "{}={}",
                    urlencoding::encode(name),
                    urlencoding::encode(&value)
                )
            })
            .collect();
        request.query = Some(pairs.join("&"));
    }
    if let Some(sent) = &exchange.sent {
        let mut sent = sent.clone();
        renamed.body(&mut sent, keys, false);
        request.body = Some(sent.to_string());
    }
    request
}

/// Each server has cursors of its own, and a client sends back what it got.
fn note_cursors(renamed: &mut Renamed, recorded: &JsonValue, given: &JsonValue) {
    let (Some(recorded), Some(given)) = (recorded.as_object(), given.as_object()) else {
        return;
    };
    for (name, value) in recorded {
        let is_cursor = ["cursor", "token", "marker"]
            .iter()
            .any(|word| name.to_ascii_lowercase().contains(word));
        if is_cursor {
            renamed.note(Some(value), given.get(name));
        } else if value.is_object()
            && let Some(held) = given.get(name)
        {
            note_cursors(renamed, value, held);
        }
    }
}

/// Whether other records came than those that were recorded.
fn other_records(
    api: &Api,
    operation: &Operation,
    exchange: &Exchange<'_>,
    given: &JsonValue,
    renamed: &Renamed,
    paging: &Pagination,
) -> Option<String> {
    let entity = api.entity(operation.entity)?;
    let field = operation.place.as_ref()?.field.as_deref();
    if operation.role == Role::Create || !exchange.succeeded() {
        return None;
    }
    let keys_in = |answer: &JsonValue, rename: bool| -> BTreeSet<String> {
        let held = field.map_or(Some(answer), |field| answer.get(field));
        let records: Vec<&Object> = match held {
            Some(JsonValue::Array(items)) => {
                items.iter().filter_map(JsonValue::as_object).collect()
            }
            Some(JsonValue::Object(one)) => vec![one],
            _ => Vec::new(),
        };
        records
            .into_iter()
            .filter_map(|record| record.get(&entity.key).and_then(key_text))
            .map(|key| if rename { renamed.text(&key) } else { key })
            .collect()
    };
    let wanted = keys_in(exchange.answer.as_ref()?, true);
    let came = keys_in(given, false);
    if wanted == came {
        return None;
    }
    // Of a list that is longer than what was recorded of it, a later page is
    // one of made-up records.
    let is_later = exchange.query.iter().any(|(name, value)| {
        paging.pages_by(name) && !paging.limits_by(name) && value != "0" && value != "1"
    });
    if is_later && entity.total > entity.records.len() {
        return None;
    }
    let missing = wanted.difference(&came).count();
    let extra = came.difference(&wanted).count();
    Some(match (missing, extra) {
        (0, extra) => format!("{extra} more records came than it showed"),
        (missing, 0) => format!("{missing} of its records were missing"),
        (missing, _) => format!("{missing} of its records were others"),
    })
}

fn compare_values(recorded: &JsonValue, given: &JsonValue, outcome: &mut Outcome) {
    match (recorded, given) {
        (JsonValue::Object(recorded), JsonValue::Object(given)) => {
            for (name, value) in recorded {
                if let Some(given) = given.get(name) {
                    compare_values(value, given, outcome);
                }
            }
        }
        (JsonValue::Array(recorded), JsonValue::Array(given)) => {
            for (value, given) in recorded.iter().zip(given) {
                compare_values(value, given, outcome);
            }
        }
        (recorded, given) => {
            outcome.compared += 1;
            outcome.same += usize::from(recorded == given);
        }
    }
}

/// Whether an exchange shows records at all, for the report.
pub(super) fn shows_records(exchange: &Exchange<'_>) -> bool {
    exchange
        .answer
        .as_ref()
        .is_some_and(|answer| records_in(answer, None, None, &[]).is_some())
}
