//! A record as an API shows it: with the records that it refers to, and not
//! only their keys.
//!
//! The store keeps an order with the key of its customer. Who reads the order,
//! over HTTP, in a template or in a handler, gets the customer.

use lean_string::LeanString;
use rustc_hash::FxHashSet;
use serde_json::{Map as JsonMap, Value as JsonValue};

use super::algebra::{Page, Selection};
use super::model::{
    Cardinality, Carrier, EntityGraph, EntityKey, EntityType, Relation, ScalarKind, ValueSpec,
};
use super::store::values::{self, key_text};
use super::store::{EntityStore, Record};

/// How many members of a to-many link are written into a payload.
///
/// A schema saying a folder has items means the payload carries some, not all
/// of them — and a mock that materialised every one would turn a 200-instance
/// world into a megabyte of JSON per request.
const EMBEDDED_LIST_LEN: usize = 3;

/// How deep links are followed when writing a payload.
///
/// One level is what a real payload does: a folder carries its parent, and the
/// parent carries a key rather than another folder. Without a cap, `parent`
/// pointing at `Folder` never stops.
const MAX_EXPAND_DEPTH: usize = 1;

/// How far past that a chain of links is written out because each schema
/// requires the next. A schema that requires itself has no finite instance.
const MAX_REQUIRED_DEPTH: usize = 6;

/// Writes out the records of a store.
#[derive(Clone, Copy)]
pub struct Show<'a>(pub &'a EntityStore);

impl Show<'_> {
    /// All of a record, or only the fields that are named.
    fn linked(self, entity: &str, record: Record, depth: usize) -> JsonValue {
        self.record(entity, JsonValue::Object(record.fields), depth, None)
    }

    pub fn record(
        self,
        entity: &str,
        record: JsonValue,
        depth: usize,
        only: Option<&FxHashSet<LeanString>>,
    ) -> JsonValue {
        let JsonValue::Object(mut fields) = record else {
            return record;
        };
        // The record holds every field the merged entity has; the response
        // carries what this document declared. Only the answer itself is
        // narrowed — an expansion below it answers to its own schema, which
        // this operation never described.
        let shown = only.filter(|_| depth == 0);
        let is_shown = |name: &str| shown.is_none_or(|shown| shown.contains(name));
        let graph = self.0.graph();
        let definition = graph.get(entity);
        // Read before the fields are narrowed, which may leave the key out.
        let key = definition.and_then(|definition| key_of(definition, &fields));
        fields.retain(|name, _| is_shown(name));
        let (Some(definition), Some(key)) = (definition, key) else {
            return JsonValue::Object(fields);
        };

        for (field, relation) in definition.relations() {
            if !is_shown(&field.name) {
                continue;
            }
            match &relation.carrier {
                // The field already holds the target's key, which is what the
                // schema said it holds. A carrier naming a *different* field is
                // the other case: the key lives on the sibling, and this field
                // is the object the document declared.
                Carrier::ForeignKey(_) if relation.carrier.is_inline_key(&field.name) => continue,
                // The sub-path serves these; they were never in the payload.
                Carrier::Subresource(_) => {
                    fields.remove(field.name.as_str());
                    continue;
                }
                Carrier::ForeignKey(_) | Carrier::Embedded | Carrier::Connection(_) => {}
            }

            if depth > MAX_EXPAND_DEPTH {
                if !field.required {
                    fields.remove(field.name.as_str());
                    continue;
                }
                if field.nullable {
                    fields.insert(field.name.to_string(), JsonValue::Null);
                    continue;
                }
            }
            if depth >= MAX_EXPAND_DEPTH {
                // The schema said this field holds an object, so it holds one
                // whatever the depth cap decides — carrying only the key, the
                // way real APIs return a mini representation. Leaving the raw
                // key here would make the field a string at one depth and an
                // object at another, which is worse than either.
                let carrier = relation.carrier.key_field(&field.name);
                let value = fields
                    .get(carrier.as_str())
                    .and_then(key_text)
                    .map(|key| relation.shown_of(self.brief(relation, &key, depth)));
                match (value, relation.cardinality) {
                    (Some(value), Cardinality::One) => {
                        fields.insert(field.name.to_string(), value);
                    }
                    (_, Cardinality::Many) => {
                        fields.insert(field.name.to_string(), JsonValue::Array(Vec::new()));
                    }
                    (None, Cardinality::One) => {}
                }
                continue;
            }

            let take = if relation.cardinality == Cardinality::One {
                1
            } else {
                EMBEDDED_LIST_LEN
            };
            let selection = Selection {
                page: Page::Offset { skip: 0, take },
                ..Selection::new()
            };
            let Ok(page) = self
                .0
                .related(entity, &key, field.name.as_str(), &selection)
            else {
                continue;
            };

            let mut linked: Vec<JsonValue> = page
                .records
                .into_iter()
                .map(|record| {
                    let target = record.entity.clone();
                    let linked = self.linked(target.as_str(), record, depth + 1);
                    relation.shown_of(linked)
                })
                .collect();

            let value = if relation.cardinality == Cardinality::One {
                linked.pop().unwrap_or(JsonValue::Null)
            } else {
                JsonValue::Array(linked)
            };
            fields.insert(field.name.to_string(), value);
        }

        let ordinal = path_ordinal(&key.to_string());
        for field in &definition.fields {
            if field.relation().is_none()
                && let Some(value) = fields.get_mut(field.name.as_str())
            {
                self.link(&field.value, value, ordinal, depth + 1);
            }
        }
        JsonValue::Object(fields)
    }

    /// A linked record where the expansion stops: its key, and what else its
    /// schema requires of it.
    fn brief(self, relation: &Relation, key: &str, depth: usize) -> JsonValue {
        let graph = self.0.graph();
        let target = relation.target.as_str();
        let definition = graph.get(target);
        let record = definition
            .filter(|held| depth < MAX_REQUIRED_DEPTH && held.fields.iter().any(|f| f.required))
            .and_then(|held| {
                let record = self.0.get(target, &self.0.entity_key_of(target, key))?;
                Some((held, record))
            });
        let Some((definition, mut record)) = record else {
            return mini_representation(graph, relation, key);
        };
        record.fields.retain(|name, _| {
            definition.key.iter().any(|part| part.field == *name)
                || definition.field(name).is_some_and(|field| field.required)
        });
        self.linked(target, record, depth.max(MAX_EXPAND_DEPTH) + 1)
    }

    /// Put records of the world where a generated value links to an entity.
    pub fn link(self, spec: &ValueSpec, value: &mut JsonValue, ordinal: u64, depth: usize) {
        match spec {
            ValueSpec::Relation(relation) => {
                let keys = self.0.keys(relation.target.as_str());
                let count = u64::try_from(keys.len()).unwrap_or(u64::MAX);
                let key = ordinal
                    .checked_rem(count)
                    .and_then(|at| keys.get(usize::try_from(at).ok()?));
                if depth > MAX_EXPAND_DEPTH {
                    if let Some(key) = key {
                        *value = self.brief(relation, &key.to_string(), depth);
                    }
                } else if let Some(record) =
                    key.and_then(|key| self.0.get(relation.target.as_str(), key))
                {
                    let entity = record.entity.clone();
                    *value = self.linked(entity.as_str(), record, depth);
                }
            }
            ValueSpec::List(inner) => {
                if let JsonValue::Array(items) = value {
                    for (at, item) in (ordinal..).zip(items) {
                        self.link(inner, item, at, depth);
                    }
                }
            }
            ValueSpec::Embedded(fields) => {
                let JsonValue::Object(object) = value else {
                    return;
                };
                for field in fields {
                    if let Some(held) = object.get_mut(field.name.as_str()) {
                        self.link(&field.value, held, ordinal, depth);
                    } else if field.relation().is_some() && field.required {
                        let mut held = match (field.value.is_list(), depth > MAX_EXPAND_DEPTH) {
                            (true, true) => JsonValue::Array(Vec::new()),
                            (true, false) => JsonValue::Array(vec![JsonValue::Null]),
                            (false, _) => JsonValue::Null,
                        };
                        self.link(&field.value, &mut held, ordinal, depth);
                        object.insert(field.name.to_string(), held);
                    }
                }
            }
            _ => {}
        }
    }
}

/// The smallest honest object for a link the expansion stopped at: its key.
fn mini_representation(graph: &EntityGraph, relation: &Relation, key: &str) -> JsonValue {
    let target = graph.get(relation.target.as_str());
    let field = target
        .and_then(|entity| entity.key.as_single().cloned())
        .unwrap_or_else(|| LeanString::from("id"));
    let kind = target.and_then(key_kind_of).unwrap_or(ScalarKind::String);

    let mut object = JsonMap::new();
    object.insert(field.to_string(), values::key_json(&kind, key));
    JsonValue::Object(object)
}

/// The kind an entity's key field was declared as.
pub fn key_kind_of(entity: &EntityType) -> Option<ScalarKind> {
    let field = entity.key.as_single()?;
    match &entity.field(field.as_str())?.value {
        ValueSpec::Scalar(scalar) => Some(scalar.kind.clone()),
        _ => None,
    }
}

pub fn key_of(entity: &EntityType, fields: &JsonMap<String, JsonValue>) -> Option<EntityKey> {
    let parts = entity
        .key
        .iter()
        .map(|part| match fields.get(part.field.as_str())? {
            JsonValue::String(value) => Some(LeanString::from(value.as_str())),
            other => Some(LeanString::from(other.to_string())),
        })
        .collect::<Option<Vec<_>>>()?;
    Some(EntityKey::from_parts(parts))
}

/// A stable ordinal for a request path, so an unclassified operation answers
/// the same way for the same path and differently for a different one.
pub fn path_ordinal(path: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = rustc_hash::FxHasher::default();
    path.hash(&mut hasher);
    hasher.finish()
}
