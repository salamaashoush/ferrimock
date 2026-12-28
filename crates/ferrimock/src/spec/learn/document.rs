//! Writing down what was learned as an OpenAPI document.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map as JsonMap, Value as JsonValue, json};

use super::entities::{Api, Entity, Link, Operation, Role, is_time, key_value};
use super::traffic::{Exchange, Object, Part, flatten, records_in, singular_of, type_name};
use crate::core::world::store::values::key_text;
use crate::spec::bind::rest::paging::Pagination;
use crate::spec::infer::openapi::document::{ALIASES, KEY, MERGES, PART_OF, RECORD, SETS};

/// A field with more distinct values than this holds anything.
const CLOSED_SET: usize = 6;

/// How many times each of them has to be seen, on average, to be all there are.
const SEEN_EACH: usize = 3;

const REFERENCE: &str = "#/components/schemas/";

/// The names of path parameters, by the path that ends in each.
type Parameters = BTreeMap<Vec<Part>, String>;

pub(super) fn write(title: &str, api: &Api, exchanges: &[Exchange<'_>]) -> JsonValue {
    let parameters = name_parameters(api);
    let mut schemas = JsonMap::new();
    for entity in &api.entities {
        schemas.insert(
            entity.name.clone(),
            schema_of_entity(entity, api, exchanges),
        );
    }

    let mut paths: BTreeMap<String, JsonMap<String, JsonValue>> = BTreeMap::new();
    for operation in &api.operations {
        let path = path_of(&operation.template, &parameters);
        let written = write_operation(operation, api, exchanges, &parameters, &mut schemas);
        paths
            .entry(path)
            .or_default()
            .insert(operation.method.to_ascii_lowercase(), written);
    }
    // What an entity is shows where one is read. Where a client only wrote to
    // it, that is a path that nobody asked.
    for (at, entity) in api.entities.iter().enumerate() {
        let Some(item) = &entity.item else { continue };
        let is_read = api.operations.iter().any(|held| {
            held.entity == Some(at) && held.method == "GET" && !matches!(held.role, Role::Single(_))
        });
        if is_read && !paths.contains_key(&path_of(item, &parameters)) {
            continue;
        }
        let methods = paths.entry(path_of(item, &parameters)).or_default();
        if !methods.contains_key("get") {
            methods.insert(
                "get".to_string(),
                json!({
                    "operationId": format!("get{}", entity.name),
                    "parameters": path_parameters(item, api, &parameters),
                    "description": "Was not in the recording.",
                    "responses": { "200": answer_with(&whole_or_part(entity, None, &mut schemas)) },
                }),
            );
        }
    }

    let mut ordered = JsonMap::new();
    for (path, methods) in paths {
        ordered.insert(path, methods.into());
    }
    json!({
        "openapi": "3.1.0",
        "info": { "title": title, "version": "1.0.0" },
        "paths": ordered,
        "components": { "schemas": schemas },
    })
}

fn set(object: &mut JsonValue, name: &str, value: impl Into<JsonValue>) {
    if let Some(fields) = object.as_object_mut() {
        fields.insert(name.to_string(), value.into());
    }
}

/// The path of an operation as the document has it.
pub(super) fn path_in_document(api: &Api, operation: &Operation) -> String {
    path_of(&operation.template, &name_parameters(api))
}

fn path_of(template: &[Part], parameters: &Parameters) -> String {
    let mut path = String::new();
    for (at, part) in template.iter().enumerate() {
        path.push('/');
        match part {
            Part::Literal(name) => path.push_str(name),
            Part::Key => {
                let prefix = template.get(..=at).unwrap_or_default();
                let name = parameters.get(prefix).map_or("id", String::as_str);
                path.push('{');
                path.push_str(name);
                path.push('}');
            }
        }
    }
    if path.is_empty() {
        path.push('/');
    }
    path
}

/// `/orders/{order_id}`: which entity, and which field of it.
///
/// A parameter with the name of a field in another entity would be read as a
/// part of its key: `customer_id` in `/customers/{customer_id}/orders/{order_id}`,
/// where an order has a `customer_id` as well.
fn name_parameters(api: &Api) -> Parameters {
    let mut parameters = Parameters::new();
    let asked = api.operations.iter().map(|operation| &operation.template);
    let items = api
        .entities
        .iter()
        .filter_map(|entity| entity.item.as_ref());
    for template in asked.chain(items) {
        for (at, part) in template.iter().enumerate() {
            let prefix = template.get(..=at).unwrap_or_default();
            if *part != Part::Key || parameters.contains_key(prefix) {
                continue;
            }
            let resource = template.get(..at).unwrap_or_default();
            let resource = resource.iter().rev().find_map(|part| match part {
                Part::Literal(name) => Some(singular_of(name)),
                Part::Key => None,
            });
            let resource = resource.map_or_else(|| "item".to_string(), |name| words(&name));
            let entity = api
                .entities
                .iter()
                .find(|held| held.item.as_deref() == Some(prefix));
            let key = entity.map_or("id", |entity| entity.key.as_str());
            let is_taken = |name: &str| {
                let in_path = parameters
                    .iter()
                    .any(|(other, taken)| taken == name && prefix.starts_with(other));
                let is_field = api.entities.iter().any(|other| {
                    other
                        .fields
                        .iter()
                        .any(|field| field.eq_ignore_ascii_case(name))
                        && !(entity.is_some_and(|entity| entity.name == other.name)
                            && other.key.eq_ignore_ascii_case(name))
                });
                in_path || is_field
            };
            let key = match template.get(at + 1) {
                Some(Part::Key) => "owner",
                _ => key,
            };
            let whole = if flatten(key).starts_with(&flatten(&resource)) {
                key.to_string()
            } else {
                format!("{resource}_{key}")
            };
            let camel = lower_first(&type_name(&resource));
            let candidates = [
                whole,
                format!("{camel}{}", type_name(key)),
                format!("{resource}-{key}"),
            ];
            let name = candidates
                .iter()
                .find(|name| !is_taken(name))
                .or(candidates.last());
            if let Some(name) = name {
                parameters.insert(prefix.to_vec(), name.clone());
            }
        }
    }
    parameters
}

/// `orderLine` and `order-line` are `order_line`.
fn words(name: &str) -> String {
    let mut written = String::new();
    let mut after_small = false;
    for c in name.chars() {
        if !c.is_ascii_alphanumeric() {
            written.push('_');
            after_small = false;
            continue;
        }
        if c.is_ascii_uppercase() && after_small {
            written.push('_');
        }
        after_small = !c.is_ascii_uppercase();
        written.push(c.to_ascii_lowercase());
    }
    written
}

fn path_parameters(template: &[Part], api: &Api, parameters: &Parameters) -> Vec<JsonValue> {
    template
        .iter()
        .enumerate()
        .filter(|(_, part)| **part == Part::Key)
        .filter_map(|(at, _)| {
            let prefix = template.get(..=at)?;
            let entity = api
                .entities
                .iter()
                .find(|entity| entity.item.as_deref() == Some(prefix));
            let is_number = entity.is_some_and(|entity| {
                let mut keys = entity
                    .records
                    .values()
                    .filter_map(|record| record.get(&entity.key))
                    .peekable();
                keys.peek().is_some() && keys.all(JsonValue::is_i64)
            });
            let kind = if is_number { "integer" } else { "string" };
            Some(json!({
                "name": parameters.get(prefix)?,
                "in": "path",
                "required": true,
                "schema": { "type": kind },
            }))
        })
        .collect()
}

fn answer_with(schema: &JsonValue) -> JsonValue {
    json!({ "description": "OK", "content": { "application/json": { "schema": schema } } })
}

fn write_operation(
    operation: &Operation,
    api: &Api,
    exchanges: &[Exchange<'_>],
    parameters: &Parameters,
    schemas: &mut JsonMap<String, JsonValue>,
) -> JsonValue {
    let asked: Vec<&Exchange<'_>> = operation
        .asked
        .iter()
        .filter_map(|at| exchanges.get(*at))
        .collect();
    let entity = api.entity(operation.entity);

    let mut written = JsonMap::new();
    written.insert(
        "operationId".to_string(),
        id_of(operation, entity, api).into(),
    );
    if operation.merges {
        written.insert(MERGES.to_string(), true.into());
    }
    match &operation.role {
        Role::Action(sets) => {
            written.insert(SETS.to_string(), sets.clone().into());
        }
        Role::Single(key) => {
            written.insert(RECORD.to_string(), key_value(key));
        }
        _ => {}
    }

    let mut taken = path_parameters(&operation.template, api, parameters);
    taken.extend(query_parameters(
        operation,
        &asked,
        usual_page_of(api, exchanges),
    ));
    if !taken.is_empty() {
        written.insert("parameters".to_string(), taken.into());
    }

    let sent: Vec<&JsonValue> = asked
        .iter()
        .filter(|exchange| exchange.succeeded())
        .filter_map(|exchange| exchange.sent.as_ref())
        .collect();
    if !sent.is_empty() {
        let schema = schema_of(&sent, "body", false);
        written.insert(
            "requestBody".to_string(),
            json!({ "content": { "application/json": { "schema": schema } } }),
        );
    }

    let mut answers: BTreeMap<u16, Vec<&JsonValue>> = BTreeMap::new();
    for exchange in &asked {
        let held = answers.entry(exchange.status).or_default();
        held.extend(exchange.answer.as_ref());
    }
    let mut responses = JsonMap::new();
    for (status, bodies) in answers {
        let is_success = (200..300).contains(&status);
        let schema = if is_success && let Some(entity) = entity {
            Some(schema_of_answer(
                operation, entity, &asked, &bodies, schemas,
            ))
        } else if bodies.is_empty() {
            None
        } else {
            Some(schema_of_failure(&bodies, is_success))
        };
        let text = http::StatusCode::from_u16(status)
            .ok()
            .and_then(|status| status.canonical_reason())
            .unwrap_or("Answer");
        let mut response = match schema {
            Some(schema) if !bodies.is_empty() => answer_with(&schema),
            _ => json!({}),
        };
        set(&mut response, "description", text);
        responses.insert(status.to_string(), response);
    }
    // There is always an answer that means it worked.
    if !responses.keys().any(|status| status.starts_with('2')) {
        responses.insert(
            "200".to_string(),
            json!({ "description": "Was not in the recording." }),
        );
    }
    written.insert("responses".to_string(), responses.into());
    written.into()
}

fn id_of(operation: &Operation, entity: Option<&Entity>, api: &Api) -> String {
    let verb = match &operation.role {
        Role::List => "list",
        Role::Get => "get",
        Role::Create => "create",
        Role::Update if operation.method == "PUT" => "replace",
        Role::Update => "update",
        Role::Delete => "delete",
        Role::Action(_) | Role::Single(_) | Role::Other => "",
    };
    let template = operation.template.as_slice();
    let resource = operation.resource().unwrap_or_default();
    if let Some(entity) = entity {
        let item = entity.item.as_deref();
        let is_home = item == Some(template)
            || item.and_then(<[Part]>::split_last).map(|(_, list)| list) == Some(template);
        if is_home && !verb.is_empty() {
            return format!("{verb}{}", entity.name);
        }
        if matches!(operation.role, Role::Action(_)) {
            return format!("{}{}", lower_first(&pascal(resource)), entity.name);
        }
    }
    let owner = operation.owner().and_then(|owner| {
        api.entities
            .iter()
            .find(|held| held.item.as_deref() == Some(owner))
    });
    if let Some(owner) = owner
        && !verb.is_empty()
    {
        return format!("{verb}{}{}", owner.name, pascal(resource));
    }
    let mut id = operation.method.to_ascii_lowercase();
    for part in template {
        if let Part::Literal(name) = part
            && !is_prefix(name)
        {
            id.push_str(&pascal(name));
        }
    }
    let keys = template.iter().filter(|part| **part == Part::Key).count();
    if operation.asks_for_one() || keys > 1 {
        id.push_str("ByKey");
    }
    id
}

/// `v1` and `api` are in front of everything.
fn is_prefix(name: &str) -> bool {
    name.eq_ignore_ascii_case("api")
        || name
            .strip_prefix('v')
            .unwrap_or(name)
            .chars()
            .all(|c| c.is_ascii_digit() || c == '.')
}

fn pascal(name: &str) -> String {
    let mut written = String::new();
    let mut starts = true;
    for c in name.chars() {
        if !c.is_ascii_alphanumeric() {
            starts = true;
        } else if std::mem::take(&mut starts) {
            written.push(c.to_ascii_uppercase());
        } else {
            written.push(c);
        }
    }
    written
}

fn lower_first(name: &str) -> String {
    let mut name = name.to_string();
    if let Some(first) = name.get_mut(..1) {
        first.make_ascii_lowercase();
    }
    name
}

fn query_parameters(
    operation: &Operation,
    asked: &[&Exchange<'_>],
    usual: Option<usize>,
) -> Vec<JsonValue> {
    let mut seen: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for exchange in asked {
        for (name, value) in &exchange.query {
            seen.entry(name).or_default().push(value);
        }
    }
    let paging = Pagination::of(&crate::profile::DefaultProfile);
    let is_paged = seen.keys().any(|name| paging.pages_by(name));
    let has_limit = seen.keys().any(|name| paging.limits_by(name));
    // An API has one length for its pages, unless a list shows another.
    let usual = (operation.role == Role::List && asked.iter().any(|held| says_pages(held)))
        .then(|| usual_page(asked, &paging).or(usual))
        .flatten();
    let mut parameters: Vec<JsonValue> = seen
        .into_iter()
        .map(|(name, values)| {
            let mut schema = if values.iter().all(|value| value.parse::<i64>().is_ok()) {
                json!({ "type": "integer" })
            } else if values
                .iter()
                .all(|value| matches!(*value, "true" | "false"))
            {
                json!({ "type": "boolean" })
            } else {
                json!({ "type": "string" })
            };
            if paging.limits_by(name)
                && let Some(usual) = usual
            {
                set(&mut schema, "default", usual);
            }
            json!({ "name": name, "in": "query", "schema": schema })
        })
        .collect();
    let mut assumed = |name: &str, schema: JsonValue| {
        parameters.push(json!({
            "name": name,
            "in": "query",
            "description": "Was not in the recording.",
            "schema": schema,
        }));
    };
    if let Some(usual) = usual {
        if !has_limit {
            assumed("limit", json!({ "type": "integer", "default": usual }));
        }
        if !is_paged {
            assumed("page", json!({ "type": "integer" }));
        }
    }
    parameters
}

/// How many records are on a page of these lists, where one was full and nobody
/// asked for so many.
fn usual_page(asked: &[&Exchange<'_>], paging: &Pagination) -> Option<usize> {
    asked
        .iter()
        .filter(|exchange| {
            exchange.succeeded()
                && !exchange
                    .query
                    .iter()
                    .any(|(name, _)| paging.limits_by(name))
        })
        .filter_map(|exchange| {
            let answer = exchange.answer.as_ref()?;
            let (place, records) = records_in(answer, None, None, &[])?;
            let is_full = place.is_list && says_more(answer, records.len());
            is_full.then_some(records.len())
        })
        .max()
}

/// The length of a page in the API, as far as any list shows it.
fn usual_page_of(api: &Api, exchanges: &[Exchange<'_>]) -> Option<usize> {
    let paging = Pagination::of(&crate::profile::DefaultProfile);
    let lists = api.operations.iter().filter(|held| held.role == Role::List);
    lists
        .filter_map(|list| {
            let asked: Vec<&Exchange<'_>> = list
                .asked
                .iter()
                .filter_map(|at| exchanges.get(*at))
                .collect();
            usual_page(&asked, &paging)
        })
        .max()
}

/// What an answer says of its pages, by name, also in a `meta` or the like.
fn page_fields(answer: &JsonValue) -> impl Iterator<Item = (String, &JsonValue)> {
    let around = answer.as_object();
    let inner = around
        .into_iter()
        .flat_map(|fields| fields.values())
        .filter_map(JsonValue::as_object);
    around
        .into_iter()
        .chain(inner)
        .flatten()
        .filter(|(name, _)| says_something_of_a_page(name))
        .map(|(name, value)| (flatten(name), value))
}

fn says_pages(exchange: &Exchange<'_>) -> bool {
    exchange
        .answer
        .as_ref()
        .is_some_and(|answer| page_fields(answer).next().is_some())
}

/// Whether there are more records than an answer shows.
fn says_more(answer: &JsonValue, shown: usize) -> bool {
    page_fields(answer).any(|(name, value)| match value {
        JsonValue::Bool(more) => *more && (name.contains("more") || name.contains("next")),
        JsonValue::Number(number) if name.contains("total") && !name.contains("page") => {
            number.as_u64().is_some_and(|total| total > shown as u64)
        }
        JsonValue::Number(_) | JsonValue::String(_) => name.contains("next"),
        _ => false,
    })
}

/// An answer about an entity: it, a list, or one of these in a wrapper.
fn schema_of_answer(
    operation: &Operation,
    entity: &Entity,
    asked: &[&Exchange<'_>],
    bodies: &[&JsonValue],
    schemas: &mut JsonMap<String, JsonValue>,
) -> JsonValue {
    let Some(place) = &operation.place else {
        // It says that something was done, and always the same.
        return schema_of_failure(bodies, true);
    };
    // Which fields there are, and which there would be if they were shown.
    let mut shown: BTreeSet<&str> = BTreeSet::new();
    let mut known: BTreeSet<&str> = BTreeSet::new();
    for exchange in asked.iter().filter(|exchange| exchange.succeeded()) {
        for record in held_in(exchange.answer.as_ref(), place.field.as_deref()) {
            shown.extend(record.keys().map(String::as_str));
            let whole = record
                .get(&entity.key)
                .and_then(key_text)
                .and_then(|key| entity.records.get(&key));
            known.extend(
                whole
                    .into_iter()
                    .flat_map(|whole| whole.keys())
                    .map(String::as_str),
            );
        }
    }
    known.extend(entity.hidden.iter().map(String::as_str));
    // What was made while recording is in no record of its start. It is known
    // to lack what others always have.
    let always = schemas
        .get(&entity.name)
        .and_then(|schema| schema.get("required"))
        .and_then(JsonValue::as_array)
        .cloned()
        .unwrap_or_default();
    known.extend(always.iter().filter_map(JsonValue::as_str));
    let is_part = !shown.is_empty() && known.iter().any(|field| !shown.contains(field));
    let one = whole_or_part(entity, is_part.then_some(&shown), schemas);
    let records = if place.is_list {
        json!({ "type": "array", "items": one })
    } else {
        one
    };
    let Some(field) = &place.field else {
        return records;
    };

    let mut around = schema_of(bodies, "answer", true);
    if let Some(fields) = around
        .get_mut("properties")
        .and_then(JsonValue::as_object_mut)
    {
        fields.insert(field.clone(), records);
    }
    around
}

/// The records of an entity that an exchange shows.
pub(super) fn shown_in<'v>(exchange: &'v Exchange<'_>, operation: &Operation) -> Vec<&'v Object> {
    let field = operation.place.as_ref();
    match field {
        Some(place) if exchange.succeeded() => {
            held_in(exchange.answer.as_ref(), place.field.as_deref())
        }
        _ => Vec::new(),
    }
}

fn held_in<'v>(answer: Option<&'v JsonValue>, field: Option<&str>) -> Vec<&'v Object> {
    let held = match (answer, field) {
        (Some(answer), Some(field)) => answer.get(field),
        (answer, None) => answer,
        (None, _) => None,
    };
    match held {
        Some(JsonValue::Array(items)) => items.iter().filter_map(JsonValue::as_object).collect(),
        Some(JsonValue::Object(one)) => vec![one],
        _ => Vec::new(),
    }
}

/// The schema of an entity, or one with only these fields of it.
fn whole_or_part(
    entity: &Entity,
    shown: Option<&BTreeSet<&str>>,
    schemas: &mut JsonMap<String, JsonValue>,
) -> JsonValue {
    let hidden: BTreeSet<&str>;
    let shown = match shown {
        Some(shown) => shown,
        None if entity.hidden.is_empty() => {
            return json!({ "$ref": format!("{REFERENCE}{}", entity.name) });
        }
        None => {
            hidden = entity
                .fields
                .iter()
                .filter(|field| !entity.hidden.contains(*field))
                .map(String::as_str)
                .collect();
            &hidden
        }
    };
    let Some(whole) = schemas.get(&entity.name).cloned() else {
        return json!({});
    };
    let mut part = json!({ PART_OF: entity.name, "type": "object" });
    if let Some(required) = whole.get("required").and_then(JsonValue::as_array) {
        let kept: Vec<&JsonValue> = required
            .iter()
            .filter(|name| name.as_str().is_some_and(|name| shown.contains(name)))
            .collect();
        if !kept.is_empty() {
            set(&mut part, "required", json!(kept));
        }
    }
    let mut fields = JsonMap::new();
    for (name, schema) in whole
        .get("properties")
        .and_then(JsonValue::as_object)
        .into_iter()
        .flatten()
    {
        if shown.contains(name.as_str()) {
            fields.insert(name.clone(), schema.clone());
        }
    }
    set(&mut part, "properties", fields);

    // Two answers that show the same fields show the same thing.
    let mut number = 1;
    loop {
        let name = match number {
            1 => format!("{}Summary", entity.name),
            _ => format!("{}Summary{number}", entity.name),
        };
        match schemas.get(&name) {
            Some(known) if *known != part => number += 1,
            _ => {
                let reference = json!({ "$ref": format!("{REFERENCE}{name}") });
                schemas.insert(name, part);
                return reference;
            }
        }
    }
}

fn schema_of_entity(entity: &Entity, api: &Api, exchanges: &[Exchange<'_>]) -> JsonValue {
    // Each value once for a record, however often it was shown.
    let mut held: BTreeMap<&str, Vec<&JsonValue>> = BTreeMap::new();
    let mut seen: BTreeSet<(&str, String, String)> = BTreeSet::new();
    let mut missing: BTreeSet<&str> = BTreeSet::new();
    let mut shown_by_any: BTreeSet<&str> = BTreeSet::new();
    let mut add = |name, key: &str, value| {
        if seen.insert((name, key.to_string(), JsonValue::to_string(value))) {
            held.entry(name).or_default().push(value);
        }
    };
    for operation in &api.operations {
        let is_ours = api
            .entity(operation.entity)
            .is_some_and(|held| held.name == entity.name);
        let Some(place) = operation.place.as_ref().filter(|_| is_ours) else {
            continue;
        };
        let records: Vec<&Object> = operation
            .asked
            .iter()
            .filter_map(|at| exchanges.get(*at))
            .filter(|exchange| exchange.succeeded())
            .flat_map(|exchange| held_in(exchange.answer.as_ref(), place.field.as_deref()))
            .collect();
        let shown: BTreeSet<&str> = records
            .iter()
            .flat_map(|record| record.keys())
            .map(String::as_str)
            .collect();
        for record in &records {
            let key = record
                .get(&entity.key)
                .and_then(key_text)
                .unwrap_or_default();
            for (name, value) in *record {
                add(name, &key, value);
            }
            // A list that leaves a field out of every record says nothing of it.
            missing.extend(shown.iter().filter(|name| !record.contains_key(**name)));
        }
        shown_by_any.extend(shown);
    }
    for (key, record) in &entity.records {
        for (name, value) in record {
            // Where a record is linked, its key is all that is left of it here.
            if !matches!(entity.links.get(name), Some(Link::Record(..))) {
                add(name, key, value);
            }
        }
    }

    let mut fields = JsonMap::new();
    let mut required = vec![JsonValue::from(entity.key.clone())];
    for name in &entity.fields {
        let is_shown = shown_by_any.contains(name.as_str()) && !missing.contains(name.as_str());
        if *name != entity.key && (is_shown || entity.hidden.contains(name)) {
            required.push(name.clone().into());
        }
        let held = held.remove(name.as_str()).unwrap_or_default();
        let schema = match entity.links.get(name) {
            Some(Link::Key(target)) => {
                let mut schema = schema_of(&held, name, false);
                if let Some(target) = api.entities.get(*target) {
                    set(&mut schema, PART_OF, target.name.clone());
                }
                schema
            }
            Some(Link::Record(target, shown)) => match api.entities.get(*target) {
                Some(target) => {
                    let is_nullable = held.iter().any(|value| value.is_null());
                    linked(target, shown, is_nullable)
                }
                None => schema_of(&held, name, false),
            },
            None => schema_of(&held, name, false),
        };
        fields.insert(name.clone(), schema);
    }
    let mut schema = json!({ "type": "object", "required": required });
    if entity.key != "id" {
        set(&mut schema, KEY, entity.key.clone());
    }
    if !entity.aliases.is_empty() {
        set(&mut schema, ALIASES, entity.aliases.clone());
    }
    set(&mut schema, "properties", fields);
    schema
}

/// An embedded record: all of it, or the fields that are shown there.
fn linked(target: &Entity, shown: &[String], is_nullable: bool) -> JsonValue {
    let is_whole = target.fields.iter().all(|field| shown.contains(field));
    let schema = if is_whole {
        json!({ "$ref": format!("{REFERENCE}{}", target.name) })
    } else {
        let mut fields = JsonMap::new();
        for field in shown {
            let held: Vec<&JsonValue> = target
                .records
                .values()
                .filter_map(|record| record.get(field))
                .collect();
            fields.insert(field.clone(), schema_of(&held, field, false));
        }
        json!({ PART_OF: target.name, "type": "object", "properties": fields })
    };
    if is_nullable {
        json!({ "oneOf": [schema, { "type": "null" }] })
    } else {
        schema
    }
}

fn schema_of_failure(bodies: &[&JsonValue], is_success: bool) -> JsonValue {
    let mut schema = schema_of(bodies, "answer", true);
    if let Some(first) = bodies.first()
        && (is_success || bodies.iter().all(|body| body == first))
    {
        set(&mut schema, "example", (*first).clone());
    }
    schema
}

/// A schema that all of these fit.
///
/// `constant` says of a value that never changed that it does not. It is for
/// what is around the records, where a `"version": "v2"` always is that.
fn schema_of(values: &[&JsonValue], name: &str, constant: bool) -> JsonValue {
    let present: Vec<&JsonValue> = values
        .iter()
        .copied()
        .filter(|held| !held.is_null())
        .collect();
    let is_nullable = present.len() < values.len();
    let all =
        |is: fn(&JsonValue) -> bool| !present.is_empty() && present.iter().all(|held| is(held));

    let mut schema = if all(JsonValue::is_object) {
        let objects: Vec<&Object> = present.iter().filter_map(|held| held.as_object()).collect();
        let mut names: Vec<&String> = Vec::new();
        for field in objects.iter().flat_map(|object| object.keys()) {
            if !names.contains(&field) {
                names.push(field);
            }
        }
        let mut fields = JsonMap::new();
        let mut required: Vec<&String> = Vec::new();
        for field in names {
            let held: Vec<&JsonValue> = objects
                .iter()
                .filter_map(|object| object.get(field))
                .collect();
            if held.len() == objects.len() {
                required.push(field);
            }
            fields.insert(field.clone(), schema_of(&held, field, constant));
        }
        let mut schema = json!({ "type": "object" });
        if !required.is_empty() {
            set(&mut schema, "required", json!(required));
        }
        set(&mut schema, "properties", fields);
        schema
    } else if all(JsonValue::is_array) {
        let items: Vec<&JsonValue> = present
            .iter()
            .filter_map(|held| held.as_array())
            .flatten()
            .collect();
        json!({ "type": "array", "items": schema_of(&items, &singular_of(name), false) })
    } else if all(JsonValue::is_boolean) {
        json!({ "type": "boolean" })
    } else if all(|held| held.is_i64() || held.is_u64()) {
        json!({ "type": "integer" })
    } else if all(JsonValue::is_number) {
        json!({ "type": "number" })
    } else if all(JsonValue::is_string) {
        schema_of_texts(&present)
    } else {
        // Nothing but null, or one thing here and another there.
        return present
            .first()
            .map_or_else(|| json!({}), |first| json!({ "example": first }));
    };

    if constant
        && !is_nullable
        && present.len() > 1
        && let Some(first) = present.first()
        && (first.is_string() || first.is_number() || first.is_boolean())
        && present.iter().all(|held| held == first)
        && !says_something_of_a_page(name)
    {
        set(&mut schema, "enum", json!([first]));
    }
    if is_nullable && let Some(kind) = schema.get("type").cloned() {
        set(&mut schema, "type", json!([kind, "null"]));
    }
    schema
}

/// Fields that were the same each time by chance.
fn says_something_of_a_page(name: &str) -> bool {
    let flat = flatten(name);
    [
        "total", "count", "size", "limit", "page", "offset", "more", "next", "prev", "cursor",
    ]
    .iter()
    .any(|word| flat.contains(word))
}

fn schema_of_texts(present: &[&JsonValue]) -> JsonValue {
    let texts: Vec<&str> = present.iter().filter_map(|held| held.as_str()).collect();
    let all = |is: &dyn Fn(&str) -> bool| texts.iter().all(|text| is(text));
    let mut schema = json!({ "type": "string" });

    let format = if present.iter().all(|held| is_time(held)) {
        Some("date-time")
    } else if all(&|text| text.parse::<jiff::civil::Date>().is_ok() && text.len() == 10) {
        Some("date")
    } else if all(&|text| uuid::Uuid::parse_str(text).is_ok() && text.len() == 36) {
        Some("uuid")
    } else if all(&|text| text.starts_with("https://") || text.starts_with("http://")) {
        Some("uri")
    } else if all(&|text| {
        text.split_once('@')
            .is_some_and(|(who, host)| !who.is_empty() && host.contains('.') && !host.contains('@'))
            && !text.contains(char::is_whitespace)
    }) {
        Some("email")
    } else {
        None
    };
    if let Some(format) = format {
        set(&mut schema, "format", format);
        return schema;
    }

    let distinct: BTreeSet<&str> = texts.iter().copied().collect();
    // `in_transit` and `USD` are names that a program gives. `Portland` is one of
    // more than were seen.
    let is_word = |text: &&str| {
        let is_plain = text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'));
        let has = |is: fn(&char) -> bool| text.chars().any(|c| is(&c));
        is_plain
            && text.len() <= 32
            && has(char::is_ascii_lowercase) != has(char::is_ascii_uppercase)
    };
    if distinct.len() >= 2
        && distinct.len() <= CLOSED_SET
        && texts.len() >= distinct.len() * SEEN_EACH
        && distinct.iter().all(is_word)
    {
        set(&mut schema, "enum", json!(distinct));
    } else if let Some(first) = texts.first() {
        set(&mut schema, "example", *first);
    }
    schema
}
