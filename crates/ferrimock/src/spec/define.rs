//! Entities that no specification describes.
//!
//! A test or a prototype knows what a user is before anyone has written an API
//! description. Its types are written down here as short as possible, or come
//! from a schema library as JSON Schema, and become an OpenAPI document. From
//! there on they are read, linked, seeded and served like any other.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::core::{World, WorldSettings};
use crate::profile::{ConsolidationProfile, SpecFieldContext, SpecRelation};

/// Types by name, as [`World::define_types`] takes them.
pub type Types = BTreeMap<String, Value>;

/// What there is to say about types besides the types.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Options {
    /// Instances by type.
    pub counts: BTreeMap<String, usize>,
    /// Which fields hold another type, for schema libraries that cannot say so:
    /// `Order.customerId` to `User`, `Order.products` to `Product[]`.
    pub relations: BTreeMap<String, String>,
}

/// Where a type says which of its fields identifies it, when that is not `id`.
const KEY: &str = "x-key";

/// Which type the key in a field is of.
const RELATION: &str = "x-relation";

const REFERENCE: &str = "#/components/schemas/";

impl World {
    /// Add the entity types of `origin`, in place of what it had before.
    ///
    /// Each is a JSON Schema of an object, or a mapping of field to type:
    ///
    /// ```yaml
    /// User: { id: string, email: email, nickname: string? }
    /// Order:
    ///   id: integer
    ///   customer: User
    ///   status: [draft, paid, shipped]
    ///   total: { type: number, minimum: 1 }
    /// ```
    pub fn define_types(self: &Arc<Self>, origin: &str, types: &Types) -> crate::Result<()> {
        self.redefine(|defined| {
            if types.is_empty() {
                return defined.remove(origin).is_some();
            }
            defined.insert(origin.to_string(), types.clone());
            true
        })
    }

    /// Add types from code. A type of the same name is replaced, the others stay.
    ///
    pub fn add_types(self: &Arc<Self>, mut types: Types, options: Options) -> crate::Result<()> {
        for (at, target) in &options.relations {
            let (name, field) = at
                .split_once('.')
                .ok_or_else(|| crate::mp_err!("relation `{at}`: write it as `Type.field`"))?;
            let written = types
                .get_mut(name)
                .and_then(Value::as_object_mut)
                .ok_or_else(|| crate::mp_err!("relation `{at}`: there is no type `{name}`"))?;
            let fields = if written.get("properties").is_some_and(Value::is_object) {
                written.get_mut("properties").and_then(Value::as_object_mut)
            } else {
                Some(written)
            };
            let held = fields
                .and_then(|fields| fields.get_mut(field))
                .ok_or_else(|| {
                    crate::mp_err!("relation `{at}`: `{name}` has no field `{field}`")
                })?;
            relate(held, target);
        }
        self.redefine(|defined| {
            defined.entry("code".to_string()).or_default().extend(types);
            true
        })?;
        if options.counts.is_empty() {
            return Ok(());
        }
        let settings = WorldSettings {
            counts: options
                .counts
                .into_iter()
                .map(|(name, count)| (name.as_str().into(), count))
                .collect(),
            ..WorldSettings::default()
        };
        self.configure(&settings, &source())
    }

    /// Change the types, and leave them as they were if that does not work out.
    fn redefine(
        self: &Arc<Self>,
        change: impl FnOnce(&mut BTreeMap<String, Types>) -> bool,
    ) -> crate::Result<()> {
        let mut defined = self.defined.write();
        let mut next = defined.clone();
        if !change(&mut next) {
            return Ok(());
        }
        let all: Types = next
            .values()
            .flatten()
            .map(|(n, s)| (n.clone(), s.clone()))
            .collect();
        if all.is_empty() {
            self.remove_schema(&source())?;
        } else {
            let document = document(&all)?;
            super::source::load_schema_with(
                &document.to_string(),
                &source(),
                self,
                false,
                &Relations,
            )?;
        }
        *defined = next;
        Ok(())
    }
}

/// What the types are filed under, and what `serve: { schema: ... }` calls them.
#[must_use]
pub fn source() -> PathBuf {
    Path::new("types.openapi.json").to_path_buf()
}

/// Have a field hold the key of another type where it is a string or a number,
/// and the thing itself where it is an object.
fn relate(held: &mut Value, target: &str) {
    if let Some(one) = target.strip_suffix("[]") {
        *held = json!({ "type": "array", "items": { "$ref": format!("{REFERENCE}{one}") } });
        return;
    }
    let is_key = match &*held {
        Value::String(_) => true,
        schema => matches!(
            schema.get("type").and_then(Value::as_str),
            Some("string" | "integer" | "number")
        ),
    };
    if !is_key {
        *held = json!({ "$ref": format!("{REFERENCE}{target}") });
        return;
    }
    if held.is_string() {
        *held = json!({ "type": "string" });
    }
    if let Some(schema) = held.as_object_mut() {
        schema.insert(RELATION.to_string(), target.into());
    }
}

/// Reads [`RELATION`] back out of the document.
struct Relations;

impl ConsolidationProfile for Relations {
    fn name(&self) -> &'static str {
        "types"
    }

    fn spec_relation(&self, ctx: &SpecFieldContext<'_>) -> Option<SpecRelation> {
        Some(SpecRelation {
            target: ctx.extensions.get(RELATION)?.as_str()?.to_string(),
            many: false,
            foreign_key: Some(ctx.field.to_string()),
        })
    }
}

fn document(types: &Types) -> crate::Result<Value> {
    let mut schemas = Map::new();
    let mut paths = Map::new();
    for (name, written) in types {
        if !name.starts_with(|c: char| c.is_ascii_alphabetic())
            || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        {
            return Err(crate::mp_err!(
                "`{name}` is no name for a type: use letters, digits and `_`"
            ));
        }
        let schema = object_schema(name, written, types)?;
        let key = key_of(name, &schema)?;
        let key_type = schema
            .get("properties")
            .and_then(|p| p.get(&key))
            .cloned()
            .unwrap_or_else(|| json!({ "type": "string" }));
        let one = json!({ "$ref": format!("{REFERENCE}{name}") });
        let content = |schema: &Value| json!({ "application/json": { "schema": schema } });
        let answers = |status: &str, schema: &Value| json!({ status: { "description": "ok", "content": content(schema) } });
        let sent = json!({ "content": content(&request_schema(&schema)) });
        let collection = format!("/{}", collection_name(name));
        paths.insert(
            collection.clone(),
            json!({
                "get": {
                    "operationId": format!("list{name}"),
                    "responses": answers("200", &json!({ "type": "array", "items": one })),
                },
                "post": {
                    "operationId": format!("create{name}"),
                    "requestBody": sent,
                    "responses": answers("201", &one),
                },
            }),
        );
        paths.insert(
            format!("{collection}/{{{key}}}"),
            json!({
                "parameters": [{ "name": key, "in": "path", "required": true, "schema": key_type }],
                "get": { "operationId": format!("get{name}"), "responses": answers("200", &one) },
                "put": {
                    "operationId": format!("replace{name}"),
                    "requestBody": sent,
                    "responses": answers("200", &one),
                },
                "patch": {
                    "operationId": format!("update{name}"),
                    "requestBody": sent,
                    "responses": answers("200", &one),
                },
                "delete": {
                    "operationId": format!("delete{name}"),
                    "responses": { "204": { "description": "gone" } },
                },
            }),
        );
        schemas.insert(name.clone(), schema);
    }
    Ok(json!({
        "openapi": "3.1.0",
        "info": { "title": "Types", "version": "1" },
        "paths": paths,
        "components": { "schemas": schemas },
    }))
}

/// What a client may send: any part of a record, and for a link either the key
/// or the record itself, since a client is given both.
fn request_schema(schema: &Value) -> Value {
    fn is_link(field: &Value) -> bool {
        field.get("$ref").is_some() || field.get("items").is_some_and(is_link)
    }
    let mut schema = schema.clone();
    if let Some(schema) = schema.as_object_mut() {
        schema.remove("required");
        schema.remove(KEY);
        if let Some(fields) = schema.get_mut("properties").and_then(Value::as_object_mut) {
            for field in fields.values_mut().filter(|field| is_link(field)) {
                *field = json!({});
            }
        }
    }
    schema
}

/// `OrderLine` is served at `/order-lines`.
fn collection_name(name: &str) -> String {
    let mut words = String::new();
    let mut after_small = false;
    for c in name.chars() {
        if c.is_ascii_uppercase() && after_small || c == '_' {
            words.push('-');
        }
        if c != '_' {
            words.push(c.to_ascii_lowercase());
        }
        after_small = c.is_ascii_lowercase() || c.is_ascii_digit();
    }
    if let Some(stem) = words.strip_suffix('y')
        && !stem.ends_with(['a', 'e', 'i', 'o', 'u'])
    {
        return format!("{stem}ies");
    }
    if ["s", "x", "z", "ch", "sh"]
        .iter()
        .any(|end| words.ends_with(end))
    {
        return format!("{words}es");
    }
    words + "s"
}

fn key_of(name: &str, schema: &Value) -> crate::Result<String> {
    let fields = schema.get("properties").and_then(Value::as_object);
    let has = |field: &str| fields.is_some_and(|fields| fields.contains_key(field));
    match schema.get(KEY).and_then(Value::as_str) {
        Some(key) if has(key) => Ok(key.to_string()),
        Some(key) => Err(crate::mp_err!(
            "`{name}` has no field `{key}` to be its key"
        )),
        None if has("id") => Ok("id".to_string()),
        None => Err(crate::mp_err!(
            "nothing identifies a `{name}`: give it an `id`, or mark a field, as in `sku: string key`"
        )),
    }
}

/// A type as an object schema, whichever way it was written.
fn object_schema(name: &str, written: &Value, types: &Types) -> crate::Result<Value> {
    let Some(fields) = written.as_object() else {
        return Err(crate::mp_err!(
            "`{name}` has to be a mapping of field to type"
        ));
    };
    let mut schema = if fields.get("properties").is_some_and(Value::is_object) {
        written.clone()
    } else {
        shorthand(name, fields, types)?
    };
    inline_definitions(&mut schema);
    check_references(name, &schema, types)?;
    Ok(schema)
}

fn shorthand(owner: &str, fields: &Map<String, Value>, types: &Types) -> crate::Result<Value> {
    let mut properties = Map::new();
    let mut required = Vec::new();
    let mut key = None;
    for (field, written) in fields {
        let at = format!("{owner}.{field}");
        let (written, optional) = match written.as_str() {
            Some(text) => {
                let text = text.trim();
                let text = match text.strip_suffix(" key") {
                    Some(rest) => {
                        key = Some(field.clone());
                        rest.trim()
                    }
                    None => text,
                };
                let bare = text.strip_suffix('?');
                (Value::from(bare.unwrap_or(text)), bare.is_some())
            }
            None => (written.clone(), false),
        };
        properties.insert(field.clone(), field_schema(&at, &written, types)?);
        if !optional {
            required.push(field.clone());
        }
    }
    let mut schema = json!({ "type": "object", "required": required, "properties": properties });
    if let (Some(key), Some(schema)) = (key, schema.as_object_mut()) {
        schema.insert(KEY.to_string(), key.into());
    }
    Ok(schema)
}

fn field_schema(at: &str, written: &Value, types: &Types) -> crate::Result<Value> {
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
    match written {
        Value::String(name) => {
            if let Some(element) = name.strip_suffix("[]") {
                let items = field_schema(at, &element.into(), types)?;
                return Ok(json!({ "type": "array", "items": items }));
            }
            if types.contains_key(name) {
                return Ok(json!({ "$ref": format!("{REFERENCE}{name}") }));
            }
            Ok(match name.as_str() {
                "string" | "boolean" | "integer" | "number" => json!({ "type": name }),
                "int" => json!({ "type": "integer" }),
                "bool" => json!({ "type": "boolean" }),
                "date" | "email" | "uuid" => json!({ "type": "string", "format": name }),
                "datetime" | "date-time" => json!({ "type": "string", "format": "date-time" }),
                "url" | "uri" => json!({ "type": "string", "format": "uri" }),
                _ => {
                    return Err(crate::mp_err!(
                        "`{at}`: `{name}` is neither a type of yours ({}) nor one of string, integer, number, boolean, date, datetime, email, url and uuid",
                        types.keys().cloned().collect::<Vec<_>>().join(", ")
                    ));
                }
            })
        }
        Value::Array(members) => Ok(json!({ "enum": members })),
        Value::Object(fields) if KEYWORDS.iter().any(|k| fields.contains_key(*k)) => {
            Ok(written.clone())
        }
        Value::Object(fields) => shorthand(at, fields, types),
        _ => Err(crate::mp_err!("`{at}`: expected the type of the field")),
    }
}

/// Put what `#/$defs/x` points at in its place. Schema libraries write shared
/// parts that way, relative to a document that this one is not.
fn inline_definitions(schema: &mut Value) {
    /// Deeper than this a definition contains itself.
    const DEPTH: usize = 6;

    fn walk(value: &mut Value, definitions: &Map<String, Value>, depth: usize) {
        let target = value
            .get("$ref")
            .and_then(Value::as_str)
            .and_then(|r| {
                r.strip_prefix("#/$defs/")
                    .or_else(|| r.strip_prefix("#/definitions/"))
            })
            .and_then(|name| definitions.get(name));
        if let Some(target) = target {
            *value = if depth < DEPTH {
                target.clone()
            } else {
                json!({})
            };
            walk(value, definitions, depth + 1);
            return;
        }
        match value {
            Value::Object(fields) => fields
                .values_mut()
                .for_each(|held| walk(held, definitions, depth)),
            Value::Array(items) => items
                .iter_mut()
                .for_each(|held| walk(held, definitions, depth)),
            _ => {}
        }
    }

    let Some(fields) = schema.as_object_mut() else {
        return;
    };
    fields.remove("$schema");
    let mut definitions = Map::new();
    for name in ["$defs", "definitions"] {
        if let Some(Value::Object(held)) = fields.remove(name) {
            definitions.extend(held);
        }
    }
    if !definitions.is_empty() {
        walk(schema, &definitions, 0);
    }
}

fn check_references(name: &str, schema: &Value, types: &Types) -> crate::Result<()> {
    let text = |key: &str| schema.get(key).and_then(Value::as_str);
    if let Some(target) = text("$ref")
        .and_then(|reference| reference.strip_prefix(REFERENCE))
        .or_else(|| text(RELATION))
        && !types.contains_key(target)
    {
        return Err(crate::mp_err!(
            "`{name}` refers to `{target}`, which is no type here"
        ));
    }
    match schema {
        Value::Object(fields) => fields
            .values()
            .try_for_each(|held| check_references(name, held, types)),
        Value::Array(items) => items
            .iter()
            .try_for_each(|held| check_references(name, held, types)),
        _ => Ok(()),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use super::*;
    use crate::core::EntityQuery;

    fn world(yaml: &str) -> Arc<World> {
        let world = Arc::new(World::new());
        let types: Types = crate::yaml::from_str(yaml).unwrap();
        world.define_types("test", &types).unwrap();
        world
    }

    const SHOP: &str = "
User: { id: string, email: email, nickname: string? }
Product: { sku: string key, price: { type: number, minimum: 1, maximum: 9 } }
Order:
  id: integer
  customer: User
  products: 'Product[]'
  status: [draft, paid]
  address: { city: string, zip: string }
  placed: datetime
";

    #[test]
    fn types_are_linked_and_seeded_like_those_of_a_description() {
        let world = world(SHOP);
        let orders = world.list("Order", &EntityQuery::default()).unwrap();
        assert!(orders.total > 0);
        let order = &orders.records[0];
        assert!(order["id"].is_i64(), "{order}");
        assert!(["draft", "paid"].contains(&order["status"].as_str().unwrap()));
        assert!(order["address"]["city"].is_string(), "{order}");
        let customer = order["customer"].as_str().unwrap();
        let customer = world.get("User", customer).unwrap();
        assert!(customer["email"].as_str().unwrap().contains('@'));
        let product = &world
            .list("Product", &EntityQuery::default())
            .unwrap()
            .records[0];
        let sku = product["sku"].as_str().unwrap();
        assert_eq!(world.get("Product", sku).as_ref(), Some(product));
    }

    #[test]
    fn a_reload_replaces_what_its_file_had() {
        let world = world(SHOP);
        let types: Types = crate::yaml::from_str("Pet: { id: string }").unwrap();
        world.define_types("test", &types).unwrap();
        assert_eq!(world.entities(), ["Pet"]);
    }

    #[test]
    fn shared_parts_of_a_library_schema_are_put_in_place() {
        let world = Arc::new(World::new());
        let schema = json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "required": ["id", "home"],
            "properties": { "id": { "type": "string" }, "home": { "$ref": "#/$defs/Address" } },
            "$defs": { "Address": { "type": "object", "required": ["city"], "properties": { "city": { "type": "string" } } } },
        });
        world
            .define_types("test", &Types::from([("User".to_string(), schema)]))
            .unwrap();
        let user = &world.list("User", &EntityQuery::default()).unwrap().records[0];
        assert!(user["home"]["city"].is_string(), "{user}");
    }

    #[test]
    fn code_adds_types_and_says_how_they_relate() {
        let world = world("User: { id: string }");
        let order = json!({
            "type": "object",
            "required": ["id", "boughtBy", "buyer"],
            "properties": {
                "id": { "type": "string" },
                "boughtBy": { "type": "string" },
                "buyer": { "type": "object" },
            },
        });
        let relate = |at: &str, target: &str| {
            let options = Options {
                counts: BTreeMap::from([("Order".to_string(), 7)]),
                relations: BTreeMap::from([
                    ("Order.buyer".to_string(), "User".to_string()),
                    (at.to_string(), target.to_string()),
                ]),
            };
            world.add_types(Types::from([("Order".to_string(), order.clone())]), options)
        };
        let said = relate("Order.boughtBy", "Nobody").unwrap_err().to_string();
        assert!(said.contains("`Nobody`"), "{said}");
        let said = relate("Order.by", "User").unwrap_err().to_string();
        assert!(said.contains("no field `by`"), "{said}");
        assert_eq!(world.entities(), ["User"], "a mistake changes nothing");

        relate("Order.boughtBy", "User").unwrap();
        assert_eq!(world.count("Order"), 7);
        let order = &world
            .list("Order", &EntityQuery::default())
            .unwrap()
            .records[0];
        for field in ["buyer", "boughtBy"] {
            let user = world.get("User", order[field].as_str().unwrap());
            assert!(user.is_some(), "{field} of {order}");
        }
        assert!(
            world.define_types("test", &Types::new()).is_err(),
            "an order still refers to a user"
        );
    }

    #[test]
    fn types_that_are_gone_take_their_backend_with_them() {
        let world = world(SHOP);
        world.define_types("test", &Types::new()).unwrap();
        assert!(world.entities().is_empty());
        assert!(world.schemas().is_empty());
    }

    #[test]
    fn mistakes_name_the_field_and_the_way_out() {
        let said = |yaml: &str| {
            let types: Types = crate::yaml::from_str(yaml).unwrap();
            Arc::new(World::new())
                .define_types("test", &types)
                .unwrap_err()
                .to_string()
        };
        assert!(said("A: { id: text }").contains("`A.id`: `text`"));
        assert!(said("A: { name: string }").contains("nothing identifies a `A`"));
        assert!(said("'a b': { id: string }").contains("no name for a type"));
    }

    #[test]
    fn collections_are_named_the_way_people_do() {
        for (name, path) in [
            ("User", "users"),
            ("OrderLine", "order-lines"),
            ("Category", "categories"),
            ("Box", "boxes"),
            ("Day", "days"),
        ] {
            assert_eq!(collection_name(name), path);
        }
    }
}
