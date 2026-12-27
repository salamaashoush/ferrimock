//! Reading a recording as requests to an API.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map as JsonMap, Value as JsonValue};

use crate::core::world::store::values::key_text;
use crate::recorder::RecordedInteraction;

pub(super) type Object = JsonMap<String, JsonValue>;

/// One request and its answer, as far as they are JSON.
#[derive(Debug)]
pub(super) struct Exchange<'a> {
    /// Its place in the recording.
    pub at: usize,
    pub source: &'a RecordedInteraction,
    pub method: String,
    pub segments: Vec<String>,
    pub query: Vec<(String, String)>,
    pub sent: Option<JsonValue>,
    pub status: u16,
    /// `None` where the answer has no body.
    pub answer: Option<JsonValue>,
}

impl<'a> Exchange<'a> {
    /// `None` for what is no request for JSON over HTTP: a page, a picture, a
    /// stream, GraphQL and JSON-RPC, which ask one URL for everything.
    pub fn read(at: usize, source: &'a RecordedInteraction) -> Option<Self> {
        let method = source.request.method.to_ascii_uppercase();
        if !matches!(method.as_str(), "GET" | "POST" | "PUT" | "PATCH" | "DELETE")
            || source.sse_events.is_some()
            || source.request.base64
            || source.response.base64
        {
            return None;
        }
        let body = source.response.body.trim();
        let answer = if body.is_empty() {
            None
        } else {
            let value: JsonValue = serde_json::from_str(body).ok()?;
            Some(value).filter(|value| value.is_object() || value.is_array())
        };
        if answer.is_none() && !body.is_empty() {
            return None;
        }
        // What a page is made of has no body only when nothing changed.
        if answer.is_none() && method == "GET" && source.response.status < 400 {
            return None;
        }
        let sent = match source.request.body.as_deref().map(str::trim) {
            None | Some("") => None,
            Some(body) => Some(serde_json::from_str::<JsonValue>(body).ok()?),
        };
        let is_other_protocol = sent.as_ref().is_some_and(|sent| {
            sent.get("jsonrpc").is_some()
                || sent
                    .get("query")
                    .is_some_and(|query| query.as_str().is_some_and(|text| text.contains('{')))
        });
        if is_other_protocol {
            return None;
        }
        Some(Self {
            at,
            source,
            method,
            segments: source
                .request
                .uri
                .split('/')
                .filter(|segment| !segment.is_empty())
                .map(|segment| crate::types::decode_path_part(segment).into_owned())
                .collect(),
            query: pairs_of(source.request.query.as_deref().unwrap_or_default()),
            sent,
            status: source.response.status,
            answer,
        })
    }

    pub fn succeeded(&self) -> bool {
        (200..300).contains(&self.status)
    }

    pub fn last_segment(&self) -> &str {
        self.segments.last().map_or("", String::as_str)
    }
}

fn pairs_of(query: &str) -> Vec<(String, String)> {
    query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
            let text = |part: &str| crate::types::decode_query_part(part).into_owned();
            (text(name), text(value))
        })
        .collect()
}

/// A part of a path: a name of the API, or the key of something.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) enum Part {
    Literal(String),
    Key,
}

/// Fields that identify what they are in, the best of them first.
const IDENTITY: [&str; 16] = [
    "id", "_id", "uuid", "guid", "slug", "key", "sku", "code", "number", "login", "username",
    "handle", "isbn", "ean", "token", "name",
];

/// How many of them can be told without being asked for by their value.
const PLAIN_IDENTITY: usize = 7;

/// How many of them hold a word that a path may have.
const WORDS: usize = 12;

/// Whether a field of that name identifies an instance of `resource`.
fn identifies(field: &str, resource: Option<&str>) -> Option<usize> {
    let flat = flatten(field);
    if let Some(at) = IDENTITY.iter().position(|known| flat == flatten(known)) {
        return Some(at);
    }
    let singular = flatten(&singular_of(resource?));
    let rest = flat.strip_prefix(&singular)?;
    IDENTITY.iter().position(|known| rest == flatten(known))
}

/// The field that identifies an object, and its value as text.
///
/// `asked` is the key it was asked for by, which a field has to hold then.
pub(super) fn identity(
    object: &Object,
    resource: Option<&str>,
    asked: Option<&str>,
) -> Option<(String, String)> {
    object
        .iter()
        .filter_map(|(name, value)| {
            let rank = identifies(name, resource)?;
            let text = key_text(value).filter(|text| !text.is_empty())?;
            let fits = match asked {
                Some(asked) => asked == text,
                None => rank < PLAIN_IDENTITY,
            };
            fits.then_some((rank, name.clone(), text))
        })
        .min_by_key(|(rank, ..)| *rank)
        .map(|(_, name, text)| (name, text))
}

/// Where the records are in an answer.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Place {
    /// The field that holds them, when they are wrapped.
    pub field: Option<String>,
    pub is_list: bool,
}

/// The records of an answer. `None` where nothing in it has an identity.
pub(super) fn records_in<'v>(
    answer: &'v JsonValue,
    resource: Option<&str>,
    asked: Option<&str>,
    keys: &[String],
) -> Option<(Place, Vec<&'v Object>)> {
    let is_record = |object: &Object| {
        identity(object, resource, asked).is_some()
            || identity(object, resource, None).is_some()
            || keys.iter().any(|key| object.contains_key(key))
    };
    let listed = |value: &'v JsonValue| -> Option<Vec<&'v Object>> {
        let items = value.as_array().filter(|items| !items.is_empty())?;
        let records: Vec<&Object> = items.iter().filter_map(JsonValue::as_object).collect();
        (records.len() == items.len() && records.iter().all(|record| is_record(record)))
            .then_some(records)
    };
    let place = |field: Option<&String>, is_list| Place {
        field: field.cloned(),
        is_list,
    };
    if let Some(records) = listed(answer) {
        return Some((place(None, true), records));
    }
    let object = answer.as_object()?;
    if is_record(object) {
        return Some((place(None, false), vec![object]));
    }
    let mut lists = object
        .iter()
        .filter_map(|(name, value)| Some((name, listed(value)?)));
    if let Some((name, records)) = lists.next() {
        // Two lists are two answers in one, and neither is what was asked for.
        return lists
            .next()
            .is_none()
            .then(|| (place(Some(name), true), records));
    }
    let mut single = object.iter().filter_map(|(name, value)| {
        let held = value.as_object().filter(|held| is_record(held))?;
        Some((name, held))
    });
    let (name, record) = single.next()?;
    single
        .next()
        .is_none()
        .then(|| (place(Some(name), false), vec![record]))
}

/// What the parts of each path are.
///
/// A name of the API and the key of a record look alike in a path. What tells
/// them apart is what a key looks like, and that an answer holds it: a request
/// for `/products/red-shoe` that is answered with `"slug": "red-shoe"`.
pub(super) fn templates(exchanges: &[Exchange<'_>]) -> Vec<Vec<Part>> {
    let known = known_keys(exchanges);
    let mut found: Vec<Vec<Part>> = vec![Vec::new(); exchanges.len()];
    let longest = exchanges.iter().map(|e| e.segments.len()).max();

    for depth in 0..longest.unwrap_or(0) {
        // Everything that was asked for under one path, by what follows it.
        let mut below: BTreeMap<Vec<Part>, BTreeMap<&str, Vec<usize>>> = BTreeMap::new();
        for (at, exchange) in exchanges.iter().enumerate() {
            if let Some(segment) = exchange.segments.get(depth) {
                let prefix = found.get(at).cloned().unwrap_or_default();
                let asked = below.entry(prefix).or_default();
                asked.entry(segment).or_default().push(at);
            }
        }
        for (prefix, asked) in below {
            let follows_name = matches!(prefix.last(), Some(Part::Literal(_)));
            let resource = match prefix.last() {
                Some(Part::Literal(name)) => Some(name.as_str()),
                _ => None,
            };
            let is_key = |segment: &str, at: &[usize]| {
                if looks_like_version(segment) || depth == 0 {
                    return false;
                }
                (follows_name && (looks_like_key(segment) || known.contains(segment)))
                    || at
                        .iter()
                        .filter_map(|at| exchanges.get(*at))
                        .any(|exchange| {
                            exchange.segments.len() == depth + 1
                                && exchange.succeeded()
                                && answers_for(exchange, resource)
                        })
            };
            let mut keys: BTreeSet<&str> = asked
                .iter()
                .filter(|(segment, at)| is_key(segment, at))
                .map(|(segment, _)| *segment)
                .collect();
            if !keys.is_empty() {
                // What is not there says nothing. It was asked for beside keys.
                keys.extend(asked.iter().filter_map(|(segment, at)| {
                    let missing = at
                        .iter()
                        .filter_map(|at| exchanges.get(*at))
                        .all(|exchange| exchange.status == 404);
                    missing.then_some(*segment)
                }));
                // Beside keys that are words, one that was never asked for by
                // itself is such a key too: `/repos/acme/log/issues`.
                let words = keys.iter().filter(|key| !looks_like_key(key)).count();
                if words * 2 > keys.len() {
                    keys.extend(asked.iter().filter_map(|(segment, at)| {
                        let goes_on = at
                            .iter()
                            .filter_map(|at| exchanges.get(*at))
                            .all(|exchange| exchange.segments.len() > depth + 1);
                        (goes_on && !looks_like_version(segment)).then_some(*segment)
                    }));
                }
            }
            for (segment, at) in asked {
                let part = if keys.contains(segment) {
                    Part::Key
                } else {
                    Part::Literal(segment.to_string())
                };
                for at in at {
                    if let Some(template) = found.get_mut(at) {
                        template.push(part.clone());
                    }
                }
            }
        }
    }
    found
}

/// Whether an answer is the record whose key ends the path.
fn answers_for(exchange: &Exchange<'_>, resource: Option<&str>) -> bool {
    let asked = exchange.last_segment();
    let Some(answer) = exchange.answer.as_ref().and_then(JsonValue::as_object) else {
        return false;
    };
    identity(answer, resource, Some(asked)).is_some()
        || answer
            .values()
            .filter_map(JsonValue::as_object)
            .any(|held| identity(held, resource, Some(asked)).is_some())
}

/// The keys in the answers that are words, which a path may have.
fn known_keys(exchanges: &[Exchange<'_>]) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    for exchange in exchanges {
        let mut pending: Vec<&JsonValue> = exchange.answer.iter().collect();
        while let Some(value) = pending.pop() {
            match value {
                JsonValue::Object(object) => {
                    for (field, value) in object {
                        if identifies(field, None).is_some_and(|rank| rank < WORDS)
                            && object.len() > 1
                            && let Some(text) = value.as_str().filter(|text| !text.is_empty())
                        {
                            found.insert(text.to_string());
                        }
                    }
                    pending.extend(object.values());
                }
                JsonValue::Array(items) => pending.extend(items),
                _ => {}
            }
        }
    }
    found
}

fn looks_like_version(segment: &str) -> bool {
    let digits = segment.strip_prefix(['v', 'V']).unwrap_or(segment);
    let is_number = !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit() || c == '.');
    is_number && (digits.len() < segment.len() || digits.contains('.'))
}

/// Whether nobody would call a part of an API that.
pub(super) fn looks_like_key(segment: &str) -> bool {
    let digits = segment.chars().filter(char::is_ascii_digit).count();
    if digits == segment.len() && digits > 0 {
        return true;
    }
    let is_plain = segment
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ':' | '='));
    if !is_plain {
        return false;
    }
    let is_hex = segment.chars().all(|c| c.is_ascii_hexdigit() || c == '-');
    (is_hex && segment.len() >= 16)
        || (digits >= 2 && segment.len() >= 8)
        // `usr_8Kq2Lm`: what it is of, and what nobody can read.
        || segment.rsplit_once('_').is_some_and(|(_, tail)| {
            tail.len() >= 5
                && tail.chars().any(|c| c.is_ascii_digit())
                && tail.chars().any(|c| c.is_ascii_alphabetic())
        })
}

pub(super) fn flatten(name: &str) -> String {
    name.chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// `categories` are of `category`.
pub(super) fn singular_of(name: &str) -> String {
    crate::spec::infer::openapi::entities::singular_of(name)
}

/// `order-lines` holds one `OrderLine` for each.
pub(super) fn type_name(resource: &str) -> String {
    let singular = singular_of(resource);
    let mut name = String::new();
    let mut starts = true;
    for c in singular.chars() {
        if !c.is_ascii_alphanumeric() {
            starts = true;
        } else if starts {
            name.push(c.to_ascii_uppercase());
            starts = false;
        } else {
            name.push(c);
        }
    }
    if name.starts_with(|c: char| c.is_ascii_alphabetic()) {
        name
    } else {
        format!("Item{name}")
    }
}
