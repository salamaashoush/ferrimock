//! What was learned in the words of a mock file: `types`, `states`, and what
//! `serve` says of each path.
//!
//! The document that the other half of this module writes has all there is to
//! say. Most of that is as usual, and is left out here.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map as JsonMap, Value as JsonValue, json};

use super::document;
use super::entities::{Api, Entity, Link, Role, key_value};
use super::states::Machine;
use super::traffic::Part;
use crate::config::ServeConfig;
use crate::config::serve::{
    ActionOptions, Actions, Does, OperationOptions, RouteOptions, ValidationMode,
};
use crate::spec::infer::openapi::document::PART_OF;

const REFERENCE: &str = "#/components/schemas/";

/// Types, how they belong together, and what is served where.
#[derive(Debug, Clone, Default)]
pub(super) struct Compact {
    pub types: BTreeMap<String, JsonValue>,
    pub relations: BTreeMap<String, String>,
    pub mounts: Vec<Mount>,
}

/// One `serve`, and the operations that it answers.
#[derive(Debug, Clone)]
pub(super) struct Mount {
    pub serve: ServeConfig,
    pub operations: BTreeSet<usize>,
}

/// The schemas of the document, to look up what a reference is of.
struct Schemas<'a> {
    all: &'a JsonMap<String, JsonValue>,
    entities: BTreeSet<&'a str>,
}

pub(super) fn write(api: &Api, document: &JsonValue, machines: &[Machine]) -> Compact {
    let none = JsonMap::new();
    let all = document
        .pointer("/components/schemas")
        .and_then(JsonValue::as_object)
        .unwrap_or(&none);
    let schemas = Schemas {
        all,
        entities: api
            .entities
            .iter()
            .map(|entity| entity.name.as_str())
            .collect(),
    };
    let mut compact = Compact::default();
    for entity in &api.entities {
        if let Some(schema) = all.get(&entity.name) {
            let written = type_of(entity, schema, &schemas);
            compact.types.insert(entity.name.clone(), written);
        }
        for (field, link) in &entity.links {
            if let Link::Key(target) = link
                && let Some(target) = api.entities.get(*target)
            {
                let at = format!("{}.{field}", entity.name);
                compact.relations.insert(at, target.name.clone());
            }
        }
    }
    for (at, operation) in api.operations.iter().enumerate() {
        let Some(entity) = api.entity(operation.entity) else {
            continue;
        };
        let path = document::path_in_document(api, operation);
        let method = operation.method.to_ascii_lowercase();
        let Some(written) = document["paths"]
            .get(&path)
            .and_then(|held| held.get(&method))
        else {
            continue;
        };
        let Some(place) = Place::of(operation) else {
            continue;
        };
        let base = path_without(&path, place.behind);
        let known = compact.mounts.iter_mut().find(|mount| {
            mount.serve.what == entity.name
                && mount.serve.at == base
                && mount.serve.routes.record.is_some() == place.is_single
        });
        let said = said_of(written, entity, place.does, &schemas);
        let errors = errors_of(written);
        if let Some(mount) = known {
            if mount.add(place.does, said, errors, operation, machines) {
                mount.operations.insert(at);
            }
            continue;
        }
        let record = match &operation.role {
            Role::Single(key) => Some(key_value(key)),
            _ => None,
        };
        let mut mount = Mount {
            serve: ServeConfig {
                what: entity.name.clone(),
                at: base,
                routes: RouteOptions {
                    only: Some(Vec::new()),
                    record,
                    ..RouteOptions::default()
                },
                ..ServeConfig::default()
            },
            operations: BTreeSet::from([at]),
        };
        mount.add(place.does, said, errors, operation, machines);
        compact.mounts.push(mount);
    }
    for mount in &mut compact.mounts {
        let routes = &mut mount.serve.routes;
        let writes = [Does::Create, Does::Update, Does::Replace];
        if routes
            .only
            .iter()
            .flatten()
            .any(|does| writes.contains(does))
        {
            // Nothing is refused for being other than a few examples.
            mount.serve.behaviour.validate = ValidationMode::Off;
        }
        if let Some(only) = &mut routes.only {
            only.sort();
            if only.len() == Does::ALL.len() {
                routes.only = None;
            }
        }
    }
    compact.mounts.sort_by(|one, other| {
        let length = |mount: &Mount| mount.serve.at.matches('/').count();
        (length(one), &one.serve.at).cmp(&(length(other), &other.serve.at))
    });
    compact
}

/// What an operation is to the mount that it is in.
struct Place {
    /// Nothing for an action.
    does: Option<Does>,
    /// How many parts of the path come after that of the mount.
    behind: usize,
    is_single: bool,
}

impl Place {
    fn of(operation: &super::entities::Operation) -> Option<Self> {
        let is_put = operation.method == "PUT";
        let of_one = |does| Self {
            does: Some(does),
            behind: 1,
            is_single: false,
        };
        let changes = if is_put { Does::Replace } else { Does::Update };
        let ends_in_key = matches!(operation.template.last(), Some(Part::Key));
        match &operation.role {
            Role::List | Role::Create if !ends_in_key => Some(Self {
                does: Some(if operation.role == Role::List {
                    Does::List
                } else {
                    Does::Create
                }),
                behind: 0,
                is_single: false,
            }),
            Role::Get if ends_in_key => Some(of_one(Does::Get)),
            Role::Update if ends_in_key => Some(of_one(changes)),
            Role::Delete if ends_in_key => Some(of_one(Does::Delete)),
            Role::Action(_) if operation.owner().is_some() => Some(Self {
                does: None,
                behind: 2,
                is_single: false,
            }),
            Role::Single(_) => Some(Self {
                does: Some(match operation.method.as_str() {
                    "GET" => Does::Get,
                    "DELETE" => Does::Delete,
                    _ => changes,
                }),
                behind: 0,
                is_single: true,
            }),
            _ => None,
        }
    }
}

/// `/a/{b}/c` without its last `behind` parts, and with `:b` for `{b}`.
fn path_without(path: &str, behind: usize) -> String {
    let mut parts: Vec<&str> = path.split('/').collect();
    parts.truncate(parts.len().saturating_sub(behind).max(1));
    let parts = parts.iter().map(|part| {
        let name = part
            .strip_prefix('{')
            .and_then(|part| part.strip_suffix('}'));
        name.map_or_else(|| (*part).to_string(), |name| format!(":{name}"))
    });
    let path = parts.collect::<Vec<_>>().join("/");
    if path.is_empty() { "/".into() } else { path }
}

impl Mount {
    /// It with these of its operations only, or nothing without any.
    pub fn serving(&self, kept: &BTreeSet<usize>, api: &Api) -> Option<ServeConfig> {
        if self.operations.is_disjoint(kept) {
            return None;
        }
        let mut serve = self.serve.clone();
        let routes = &mut serve.routes;
        for at in self.operations.difference(kept) {
            let operation = api.operations.get(*at)?;
            let Some(does) = Place::of(operation).and_then(|place| place.does) else {
                let name = operation.resource().unwrap_or_default();
                routes.actions.0.remove(name);
                continue;
            };
            let only = routes.only.get_or_insert_with(|| Does::ALL.to_vec());
            only.retain(|held| *held != does);
            *routes.of_mut(does) = OperationOptions::default();
        }
        Some(serve)
    }

    /// Have it answer one more operation. Not if it does another such thing
    /// already, as where both `PATCH` and `POST` change a record.
    fn add(
        &mut self,
        does: Option<Does>,
        said: OperationOptions,
        errors: BTreeMap<String, JsonValue>,
        operation: &super::entities::Operation,
        machines: &[Machine],
    ) -> bool {
        let routes = &mut self.serve.routes;
        let Some(does) = does else {
            let Role::Action(sets) = &operation.role else {
                return false;
            };
            let name = operation.resource().unwrap_or_default();
            let is_event = machines
                .iter()
                .any(|machine| machine.entity == self.serve.what && machine.is_only(name, sets));
            let action = ActionOptions {
                set: if is_event {
                    JsonMap::new()
                } else {
                    sets.clone()
                },
                answer: said.answer,
                status: said.status,
                method: (operation.method != "POST").then(|| operation.method.clone()),
            };
            let Actions(actions) = &mut routes.actions;
            if actions.contains_key(name) {
                return false;
            }
            actions.insert(name.to_string(), action);
            routes.errors.extend(errors);
            return true;
        };
        let only = routes.only.get_or_insert_with(Vec::new);
        if only.contains(&does) {
            return false;
        }
        only.push(does);
        for (status, example) in errors {
            routes.errors.entry(status).or_insert(example);
        }
        let said = OperationOptions {
            method: (operation.method != does.method()).then(|| operation.method.clone()),
            merges: operation.merges,
            ..said
        };
        *routes.of_mut(does) = said;
        true
    }
}

/// What there is to say of an operation, where it is not as usual.
fn said_of(
    written: &JsonValue,
    entity: &Entity,
    does: Option<Does>,
    schemas: &Schemas<'_>,
) -> OperationOptions {
    let content = |held: &JsonValue| held.pointer("/content/application~1json/schema").cloned();
    let responses = written.get("responses").and_then(JsonValue::as_object);
    let mut worked = responses
        .into_iter()
        .flatten()
        .filter(|(status, _)| status.starts_with('2'));
    let (status, answer) = match worked.next() {
        Some((status, response)) => (status.parse::<u16>().ok(), content(response)),
        None => (None, None),
    };
    let answer = answer.map(|schema| schemas.short(&schema));
    let usual = match does {
        Some(Does::List) => Some(JsonValue::from(format!("{}[]", entity.name))),
        Some(Does::Delete) => None,
        _ => Some(entity.name.clone().into()),
    };
    let usual_status = match (does, &answer) {
        (Some(Does::Create), _) => 201,
        (Some(Does::Delete), None) => 204,
        _ => 200,
    };
    let query = written
        .get("parameters")
        .and_then(JsonValue::as_array)
        .into_iter()
        .flatten()
        .filter(|parameter| parameter["in"] == "query")
        .filter_map(|parameter| {
            let name = parameter["name"].as_str()?.to_string();
            Some((name, schemas.short(&parameter["schema"])))
        })
        .collect::<JsonMap<_, _>>();
    let body = written.get("requestBody").and_then(content);
    let is_record = |schema: &JsonValue| {
        let fields = schema.get("properties").and_then(JsonValue::as_object);
        fields.is_none_or(|fields| fields.keys().all(|name| entity.fields.contains(name)))
    };
    let writes = matches!(does, Some(Does::Create | Does::Update | Does::Replace));
    OperationOptions {
        status: status.filter(|status| *status != usual_status),
        body: body
            .filter(|schema| writes && !is_record(schema))
            .map(|schema| schemas.short(&schema)),
        query: (!query.is_empty()).then_some(query),
        answer: if answer == usual {
            None
        } else {
            Some(answer.unwrap_or(JsonValue::Null))
        },
        ..OperationOptions::default()
    }
}

/// Errors that were the same each time, by status.
fn errors_of(written: &JsonValue) -> BTreeMap<String, JsonValue> {
    let responses = written.get("responses").and_then(JsonValue::as_object);
    responses
        .into_iter()
        .flatten()
        .filter(|(status, _)| !status.starts_with('2'))
        .filter_map(|(status, response)| {
            let example = response.pointer("/content/application~1json/schema/example")?;
            Some((status.clone(), example.clone()))
        })
        .collect()
}

/// The fields of an entity, each in as few words as there are for it.
fn type_of(entity: &Entity, schema: &JsonValue, schemas: &Schemas<'_>) -> JsonValue {
    let required = schema.get("required").and_then(JsonValue::as_array);
    let is_required =
        |name: &str| required.is_some_and(|names| names.iter().any(|held| held == name));
    let fields = schema.get("properties").and_then(JsonValue::as_object);
    let mut written = JsonMap::new();
    for (name, schema) in fields.into_iter().flatten() {
        let mut field = match entity.links.get(name) {
            // The keys that were seen are not all that there are.
            Some(Link::Key(_)) => schemas.kind(schema),
            _ => schemas.short(schema),
        };
        let mut mark = String::new();
        if !is_required(name) {
            mark.push('?');
        }
        if *name == entity.key && name != "id" {
            mark.push_str(" key");
        } else if entity.aliases.contains(name) {
            mark.push_str(" alias");
        }
        if !mark.is_empty() {
            match &field {
                JsonValue::String(text) => field = format!("{text}{mark}").into(),
                // Only text has room for that, and all of the type has it otherwise.
                _ => return whole_schema(entity, schemas, fields, required),
            }
        }
        written.insert(name.clone(), field);
    }
    if written.contains_key("properties") {
        return whole_schema(entity, schemas, fields, required);
    }
    written.into()
}

/// A type as a JSON Schema, for one that has fields nothing shorter is for.
fn whole_schema(
    entity: &Entity,
    schemas: &Schemas<'_>,
    fields: Option<&JsonMap<String, JsonValue>>,
    required: Option<&Vec<JsonValue>>,
) -> JsonValue {
    use crate::spec::infer::openapi::document::{ALIASES, KEY};

    let fields = fields.into_iter().flatten();
    let fields = fields.map(|(name, schema)| (name.clone(), schemas.plain(schema)));
    let mut schema = JsonMap::new();
    schema.insert("type".into(), "object".into());
    schema.insert("required".into(), json!(required));
    schema.insert(
        "properties".into(),
        fields.collect::<JsonMap<_, _>>().into(),
    );
    if entity.key != "id" {
        schema.insert(KEY.into(), entity.key.clone().into());
    }
    if !entity.aliases.is_empty() {
        schema.insert(ALIASES.into(), entity.aliases.clone().into());
    }
    schema.into()
}

impl Schemas<'_> {
    /// The schema that a reference is of, unless that is one of an entity.
    fn resolved<'s>(&'s self, schema: &'s JsonValue) -> &'s JsonValue {
        let name = schema.get("$ref").and_then(JsonValue::as_str);
        let name = name.and_then(|name| name.strip_prefix(REFERENCE));
        match name {
            Some(name) if !self.entities.contains(name) => self.all.get(name).unwrap_or(schema),
            _ => schema,
        }
    }

    /// A schema that needs nothing beside it, and without what is only told.
    fn plain(&self, schema: &JsonValue) -> JsonValue {
        match self.resolved(schema) {
            JsonValue::Object(fields) => {
                let kept = fields
                    .iter()
                    .filter(|(name, held)| name.as_str() != "example" || held.is_object());
                kept.map(|(name, held)| (name.clone(), self.plain(held)))
                    .collect::<JsonMap<_, _>>()
                    .into()
            }
            JsonValue::Array(items) => items.iter().map(|item| self.plain(item)).collect(),
            other => other.clone(),
        }
    }

    /// A schema as a field is written: `email`, `Order(id, total)[]`, `[a, b]`.
    fn short(&self, schema: &JsonValue) -> JsonValue {
        let schema = self.resolved(schema);
        self.word(schema)
            .or_else(|| self.fields(schema))
            .unwrap_or_else(|| self.plain(schema))
    }

    /// What a key is, whatever values it was seen with.
    fn kind(&self, schema: &JsonValue) -> JsonValue {
        let mut schema = self.resolved(schema).clone();
        if let Some(fields) = schema.as_object_mut() {
            fields.shift_remove("enum");
            fields.shift_remove("format");
        }
        self.short(&schema)
    }

    fn word(&self, schema: &JsonValue) -> Option<JsonValue> {
        let schema = schema.as_object()?;
        let text = |name: &str| schema.get(name).and_then(JsonValue::as_str);
        if let Some(name) = text("$ref") {
            return Some(name.strip_prefix(REFERENCE)?.into());
        }
        if schema.keys().all(|name| name == "example") {
            return Some("any".into());
        }
        if let Some(either) = schema.get("oneOf").and_then(JsonValue::as_array) {
            let [one, null] = either.as_slice() else {
                return None;
            };
            let one = self.short(one);
            let is_null = *null == json!({ "type": "null" });
            return Some(format!("{} | null", one.as_str().filter(|_| is_null)?).into());
        }
        if let Some(target) = text(PART_OF)
            && let Some(fields) = schema.get("properties").and_then(JsonValue::as_object)
        {
            let names = fields.keys().cloned().collect::<Vec<_>>();
            return Some(format!("{target}({})", names.join(", ")).into());
        }
        let known = |name: &str| {
            matches!(name, "type" | "format" | "example" | "enum" | "items") || name == PART_OF
        };
        if !schema.keys().all(|name| known(name)) {
            return None;
        }
        let (kind, is_nullable) = match schema.get("type")? {
            JsonValue::String(kind) => (kind.as_str(), false),
            JsonValue::Array(kinds) => match kinds.as_slice() {
                [JsonValue::String(kind), null] if null == "null" => (kind.as_str(), true),
                _ => return None,
            },
            _ => return None,
        };
        if let Some(members) = schema.get("enum") {
            return (!is_nullable).then(|| members.clone());
        }
        let word = match (kind, text("format")) {
            ("array", None) => {
                let one = self.short(schema.get("items")?);
                format!("{}[]", one.as_str().filter(|one| !one.contains('|'))?)
            }
            ("string", Some("date-time")) => "datetime".to_string(),
            ("string", Some("uri")) => "url".to_string(),
            ("string", Some(format @ ("date" | "email" | "uuid"))) => format.to_string(),
            ("string" | "integer" | "number" | "boolean", None) => kind.to_string(),
            _ => return None,
        };
        Some(if is_nullable {
            format!("{word} | null").into()
        } else {
            word.into()
        })
    }

    /// An object that is part of something, field by field.
    fn fields(&self, schema: &JsonValue) -> Option<JsonValue> {
        // One with a field of such a name would be read as a schema.
        const KEYWORDS: [&str; 8] = [
            "type",
            "$ref",
            "enum",
            "const",
            "properties",
            "anyOf",
            "oneOf",
            "allOf",
        ];
        let known = |name: &String| ["type", "required", "properties"].contains(&name.as_str());
        let schema = schema.as_object()?;
        if schema.get("type")? != "object" || !schema.keys().all(known) {
            return None;
        }
        let fields = schema.get("properties")?.as_object()?;
        let required = schema.get("required").and_then(JsonValue::as_array);
        if fields.is_empty() || fields.keys().any(|name| KEYWORDS.contains(&name.as_str())) {
            return None;
        }
        let mut written = JsonMap::new();
        for (name, schema) in fields {
            let is_required =
                required.is_some_and(|names| names.iter().any(|held| held == name.as_str()));
            let field = self.short(schema);
            let field = match &field {
                JsonValue::String(text) if !is_required => format!("{text}?").into(),
                _ if is_required => field,
                _ => return None,
            };
            written.insert(name.clone(), field);
        }
        Some(written.into())
    }
}
