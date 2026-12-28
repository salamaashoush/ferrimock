//! Routes for types that were defined, as one says them in a few words.
//!
//! `serve(Order, { at: "/v1/orders", list: { answer: { data: "Order[]" } } })` says
//! where the orders are and what is around them. It becomes the document that
//! would say so, and is bound like one: there is one way to answer from the
//! world, whoever asked for it.

use std::collections::BTreeMap;
use std::sync::Arc;

use serde_json::{Map, Value, json};

use super::bind::rest::RestBackend;
use super::define::{REFERENCE, Types, field_schema, key_of, request_schema, schemas_of};
use super::infer::openapi::document::{ALIASES, MERGES, RECORD, SETS, parse_openapi};
use crate::config::serve::{Behaviour, Does, OperationOptions, RouteOptions};
use crate::core::World;
use crate::core::world::model::ValueSpec;
use crate::profile::DefaultProfile;

impl World {
    /// The routes of a type that was defined: a list at the path `at`, and each
    /// record below it.
    ///
    /// # Errors
    ///
    /// Returns an error where there is no such type, or the options name one
    /// that there is not.
    pub fn backend_for(
        self: &Arc<Self>,
        name: &str,
        at: &str,
        options: &RouteOptions,
        behaviour: Behaviour,
    ) -> crate::Result<RestBackend> {
        let mut options = options.clone();
        for (action, said) in &mut options.actions.0 {
            if said.set.is_empty() {
                said.set = self.moved_by(name, action)?;
            }
        }
        let document = document(&self.all_types(), name, at, &options)?;
        let (table, _) = parse_openapi(&document.to_string())?;
        Ok(RestBackend::build_with(
            &Arc::new(table),
            self,
            &DefaultProfile,
            behaviour,
        ))
    }
}

impl World {
    /// What the event `action` does to the state of a record.
    fn moved_by(&self, name: &str, action: &str) -> crate::Result<Map<String, Value>> {
        let graph = self.graph();
        let mut fields = graph.get(name).into_iter().flat_map(|held| &held.fields);
        let found = fields.find_map(|field| {
            let ValueSpec::Lifecycle(machine) = &field.value else {
                return None;
            };
            let edges = machine.states().iter().flat_map(|state| &state.on);
            let mut targets: Vec<&str> = edges
                .chain(machine.global())
                .filter(|edge| edge.event == action)
                .map(|edge| edge.target.as_str())
                .collect();
            targets.sort_unstable();
            targets.dedup();
            (!targets.is_empty()).then_some((field.name.to_string(), targets.join(", ")))
        });
        match found {
            Some((field, target)) if !target.contains(", ") => {
                Ok(Map::from_iter([(field, target.into())]))
            }
            Some((field, targets)) => Err(crate::mp_err!(
                "action `{action}` leads `{name}.{field}` to {targets}: say which with `set`"
            )),
            None => Err(crate::mp_err!(
                "nothing says what action `{action}` does: add `set`, or an event of that name to \
                 the `states` of `{name}`"
            )),
        }
    }
}

/// The document that says what the options do.
pub(crate) fn document(
    types: &Types,
    name: &str,
    base: &str,
    options: &RouteOptions,
) -> crate::Result<Value> {
    let schemas = schemas_of(types)?;
    let Some(schema) = schemas.get(name) else {
        let known: Vec<&str> = types.keys().map(String::as_str).collect();
        return Err(crate::mp_err!(
            "`{name}` is none of {}, and no type of the world{}",
            crate::config::serve::KNOWN_PROTOCOLS.join(", "),
            if known.is_empty() {
                String::new()
            } else {
                format!(", which has {}", known.join(", "))
            }
        ));
    };
    let base: Vec<String> = base
        .split('/')
        .map(|segment| match segment.strip_prefix(':') {
            Some(parameter) => format!("{{{parameter}}}"),
            None => segment.to_string(),
        })
        .collect();
    let base = base.join("/");
    let base = base.trim_end_matches('/');

    let field = match &options.by {
        Some(field) => field.clone(),
        None => key_of(name, schema)?,
    };
    let kind = schema
        .get("properties")
        .and_then(|fields| fields.get(&field))
        .cloned()
        .ok_or_else(|| crate::mp_err!("`{name}` has no field `{field}`"))?;
    let parameter = if base.contains(&format!("{{{field}}}")) {
        format!("{}_{field}", name.to_ascii_lowercase())
    } else {
        field
    };
    // One that has another name as well is asked for by either.
    let kind = if schema.get(ALIASES).is_some() {
        json!({ "type": "string" })
    } else {
        kind
    };
    let of_one = json!([{ "name": parameter, "in": "path", "required": true, "schema": kind }]);

    let mut around: Vec<Value> = Vec::new();
    for segment in base.split('/') {
        if let Some(parameter) = segment
            .strip_prefix('{')
            .and_then(|segment| segment.strip_suffix('}'))
        {
            around.push(json!({
                "name": parameter, "in": "path", "required": true, "schema": { "type": "string" },
            }));
        }
    }

    let mut paths: Map<String, Value> = Map::new();
    for does in Does::ALL {
        if options
            .only
            .as_ref()
            .is_some_and(|only| !only.contains(&does))
        {
            continue;
        }
        if options.record.is_some() && !does.is_of_one() {
            continue;
        }
        let said = options.of(does);
        let mut operation = operation(types, name, schema, does, said, &options.errors)?;
        let mut parameters = around.clone();
        let path = if let Some(key) = &options.record {
            operation.insert(RECORD.to_string(), key.clone());
            base.to_string()
        } else if does.is_of_one() {
            parameters.extend(of_one.as_array().into_iter().flatten().cloned());
            format!("{base}/{{{parameter}}}")
        } else if base.is_empty() {
            "/".to_string()
        } else {
            base.to_string()
        };
        parameters.extend(
            operation
                .remove("parameters")
                .and_then(|held| held.as_array().cloned())
                .unwrap_or_default(),
        );
        operation.insert("parameters".to_string(), parameters.into());
        let method = said.method.as_deref().unwrap_or(does.method());
        let methods = paths.entry(path).or_insert_with(|| json!({}));
        if let Some(methods) = methods.as_object_mut() {
            methods.insert(method.to_ascii_lowercase(), operation.into());
        }
    }
    if let Some(key) = &options.record
        && (!around.is_empty() || !options.actions.0.is_empty())
    {
        return Err(crate::mp_err!(
            "`{name}`: with `record: {key}` the path is that of one record, so it has no \
             parameters and no `actions`"
        ));
    }
    for (action, said) in &options.actions.0 {
        let usual = OperationOptions {
            answer: said.answer.clone(),
            status: said.status,
            ..OperationOptions::default()
        };
        let mut operation = operation(types, name, schema, Does::Update, &usual, &options.errors)?;
        operation.insert("operationId".to_string(), format!("{action}{name}").into());
        operation.insert(SETS.to_string(), said.set.clone().into());
        let mut parameters = around.clone();
        parameters.extend(of_one.as_array().into_iter().flatten().cloned());
        operation.insert("parameters".to_string(), parameters.into());
        let path = format!("{base}/{{{parameter}}}/{}", action.trim_matches('/'));
        let method = said
            .method
            .as_deref()
            .unwrap_or("post")
            .to_ascii_lowercase();
        paths.insert(path, json!({ method: operation }));
    }
    Ok(json!({
        "openapi": "3.1.0",
        "info": { "title": name, "version": "1" },
        "paths": paths,
        "components": { "schemas": schemas },
    }))
}

fn operation(
    types: &Types,
    name: &str,
    schema: &Value,
    does: Does,
    said: &OperationOptions,
    errors: &BTreeMap<String, Value>,
) -> crate::Result<Map<String, Value>> {
    let at = |part: &str| format!("{name} {}.{part}", does.name());
    let content = |schema: &Value| json!({ "application/json": { "schema": schema } });
    let one = json!({ "$ref": format!("{REFERENCE}{name}") });
    let answer = match (&said.answer, does) {
        (Some(Value::Null), _) | (None, Does::Delete) => None,
        (Some(answer), _) => Some(field_schema(&at("answer"), answer, types)?),
        (None, Does::List) => Some(json!({ "type": "array", "items": one })),
        (None, _) => Some(one),
    };
    let status = said.status.unwrap_or(match (does, &answer) {
        (Does::Create, _) => 201,
        (Does::Delete, None) => 204,
        _ => 200,
    });

    let mut responses = Map::new();
    let mut worked = json!({ "description": "ok" });
    if let (Some(answer), Some(worked)) = (&answer, worked.as_object_mut()) {
        worked.insert("content".to_string(), content(answer));
    }
    responses.insert(status.to_string(), worked);
    for (status, example) in errors {
        let mut schema = schema_of(example);
        if let Some(schema) = schema.as_object_mut() {
            schema.insert("example".to_string(), example.clone());
        }
        responses.insert(
            status.clone(),
            json!({ "description": "error", "content": content(&schema) }),
        );
    }

    let mut written = Map::new();
    written.insert(
        "operationId".to_string(),
        format!("{}{name}", does.name()).into(),
    );
    if let Some(query) = &said.query {
        let mut parameters = Vec::new();
        for (field, held) in query {
            let schema = field_schema(&at(&format!("query.{field}")), held, types)?;
            parameters.push(json!({ "name": field, "in": "query", "schema": schema }));
        }
        written.insert("parameters".to_string(), parameters.into());
    }
    if matches!(does, Does::Create | Does::Update | Does::Replace) {
        let body = match &said.body {
            Some(body) => field_schema(&at("body"), body, types)?,
            None => request_schema(schema),
        };
        written.insert(
            "requestBody".to_string(),
            json!({ "content": content(&body) }),
        );
    }
    if said.merges {
        written.insert(MERGES.to_string(), true.into());
    }
    written.insert("responses".to_string(), responses.into());
    Ok(written)
}

/// The schema that an example has.
fn schema_of(example: &Value) -> Value {
    match example {
        Value::Null => json!({}),
        Value::Bool(_) => json!({ "type": "boolean" }),
        Value::Number(number) if number.is_i64() || number.is_u64() => {
            json!({ "type": "integer" })
        }
        Value::Number(_) => json!({ "type": "number" }),
        Value::String(_) => json!({ "type": "string" }),
        Value::Array(items) => json!({
            "type": "array",
            "items": items.first().map_or_else(|| json!({}), schema_of),
        }),
        Value::Object(fields) => {
            let names: Vec<&String> = fields.keys().collect();
            let fields: Map<String, Value> = fields
                .iter()
                .map(|(name, held)| (name.clone(), schema_of(held)))
                .collect();
            json!({ "type": "object", "required": names, "properties": fields })
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use super::*;
    use crate::engine::{MockAction, MockMatcher, MockRegistry};
    use crate::types::MockRequest;

    fn block(types: Value, mut rest: Value) -> crate::config::WorldConfig {
        rest["types"] = types;
        serde_json::from_value(rest).unwrap()
    }

    fn shop(world: &Arc<World>) {
        let types = json!({
            "Customer": { "id": "integer", "name": "string", "email": "email" },
            "Order": {
                "id": "integer",
                "slug": "string alias",
                "status": ["open", "paid", "shipped"],
                "note": "string | null",
                "customer": "Customer(id, name)",
            },
        });
        let options = json!({
            "records": {
                "Customer": [{ "id": 7, "name": "Ada", "email": "ada@example.com" }],
                "Order": [
                    { "id": 1, "slug": "a", "status": "open", "note": null, "customer": 7 },
                    { "id": 2, "slug": "b", "status": "paid", "note": "hi", "customer": 7 },
                ],
            },
            "states": { "Order.status": { "open": { "pay": "paid" }, "paid": { "ship": "shipped" }, "shipped": {} } },
        });
        world.define(&block(types, options)).unwrap();
    }

    async fn ask(
        matcher: &MockMatcher,
        method: &str,
        url: &str,
        body: Option<Value>,
    ) -> (u16, Value) {
        let (path, query) = url
            .split_once('?')
            .map_or((url, None), |(path, query)| (path, Some(query)));
        let method: http::Method = method.parse().unwrap();
        let headers = http::HeaderMap::from_iter([(
            http::header::CONTENT_TYPE,
            http::HeaderValue::from_static("application/json"),
        )]);
        let body = body.map(|body| body.to_string().into_bytes());
        let asked = MockRequest::new(&method, path, query, &headers, body.as_deref());
        let Some(MockAction::FullMock(answer)) = matcher.try_match_request(&asked).await else {
            return (0, Value::Null);
        };
        let body = serde_json::from_slice(answer.body()).unwrap_or(Value::Null);
        (answer.status().as_u16(), body)
    }

    #[tokio::test]
    async fn a_type_is_served_as_the_options_say() {
        let registry = MockRegistry::isolated();
        shop(registry.world());
        let options = json!({
            "at": "/v1/orders",
            "only": ["list", "get", "create", "update"],
            "list": { "answer": { "data": "Order(id, status)[]", "total": "integer" },
                      "query": { "status": "string", "page": "integer", "limit": { "type": "integer", "default": 1 } } },
            "errors": { "404": { "error": "not_found" } },
        });
        let served = crate::config::served_from_code("Order", options, registry.world());
        for mock in served.unwrap() {
            registry.add_mock(mock);
        }
        let api = MockMatcher::new(registry);

        let (status, page) = ask(&api, "GET", "/v1/orders?page=2", None).await;
        assert_eq!(
            (status, page),
            (
                200,
                json!({ "data": [{ "id": 2, "status": "paid" }], "total": 2 })
            )
        );
        let (_, open) = ask(&api, "GET", "/v1/orders?status=open", None).await;
        assert_eq!(open["total"], 1);
        let (_, one) = ask(&api, "GET", "/v1/orders/1", None).await;
        assert_eq!(
            one,
            json!({ "id": 1, "slug": "a", "status": "open", "note": null, "customer": { "id": 7, "name": "Ada" } })
        );
        assert_eq!(
            ask(&api, "GET", "/v1/orders/9", None).await,
            (404, json!({ "error": "not_found" }))
        );
        let sent = json!({ "status": "open", "customer": 7 });
        let (status, made) = ask(&api, "POST", "/v1/orders", Some(sent)).await;
        assert_eq!((status, &made["customer"]["name"]), (201, &json!("Ada")));
        // A machine says where a status leads.
        let (status, _) = ask(
            &api,
            "PATCH",
            "/v1/orders/1",
            Some(json!({ "status": "shipped" })),
        )
        .await;
        assert_eq!(status, 409);
        let (status, _) = ask(
            &api,
            "PATCH",
            "/v1/orders/1",
            Some(json!({ "status": "paid" })),
        )
        .await;
        assert_eq!(status, 200);
        assert_eq!(ask(&api, "DELETE", "/v1/orders/1", None).await.0, 0);
    }

    #[tokio::test]
    async fn an_action_leads_where_its_event_does_and_one_record_has_a_path() {
        let registry = MockRegistry::isolated();
        let world = registry.world();
        shop(world);
        let options = json!({
            "at": "/orders", "only": ["get"],
            "actions": {
                "pay": null,
                "note": { "set": { "note": "seen" }, "method": "PUT", "answer": { "done": "Order(id, note)" } },
            },
            "errors": { "409": { "error": "not_now" } },
        });
        let me = json!({ "at": "/me", "record": 7, "only": ["get", "update"] });
        for (name, options) in [("Order", options), ("Customer", me)] {
            for mock in crate::config::served_from_code(name, options, world).unwrap() {
                registry.add_mock(mock);
            }
        }
        let serve = |options: Value| {
            let failed = crate::config::served_from_code("Order", options, world);
            failed.unwrap_err().to_string()
        };
        let unknown = serve(json!({ "at": "/x", "actions": ["fly"] }));
        assert!(unknown.contains("add `set`"), "{unknown}");
        let one = serve(json!({ "at": "/x", "record": 1, "actions": ["pay"] }));
        assert!(one.contains("no `actions`"), "{one}");

        let api = MockMatcher::new(registry);
        let (status, paid) = ask(&api, "POST", "/orders/1/pay", None).await;
        assert_eq!((status, &paid["status"]), (200, &json!("paid")));
        assert_eq!(
            ask(&api, "POST", "/orders/1/pay", None).await,
            (409, json!({ "error": "not_now" }))
        );
        assert_eq!(ask(&api, "POST", "/orders/9/pay", None).await.0, 404);
        assert_eq!(
            ask(&api, "PUT", "/orders/2/note", None).await,
            (200, json!({ "done": { "id": 2, "note": "seen" } }))
        );
        ask(&api, "PATCH", "/me", Some(json!({ "name": "Ida" }))).await;
        assert_eq!(ask(&api, "GET", "/me", None).await.1["name"], "Ida");
    }

    #[test]
    fn a_record_is_read_as_it_is_shown() {
        let world = Arc::new(World::new());
        shop(&world);
        let order = world.get("Order", "2").unwrap();
        assert_eq!(order["customer"], json!({ "id": 7, "name": "Ada" }));
        let kept = world.update(
            "Order",
            "2",
            json!({ "note": "x", "customer": order["customer"] }),
        );
        assert_eq!(kept.unwrap()["customer"]["id"], 7);
    }

    #[tokio::test]
    async fn what_belongs_to_another_is_served_below_it() {
        let registry = MockRegistry::isolated();
        let types = json!({
            "User": { "id": "integer", "name": "string" },
            "Post": { "id": "integer", "userId": "integer", "title": "string" },
        });
        let options = json!({ "records": {
            "User": [{ "id": 1, "name": "Ada" }, { "id": 2, "name": "Alan" }],
            "Post": [{ "id": 10, "userId": 1, "title": "a" }, { "id": 11, "userId": 2, "title": "b" }],
        } });
        let world = registry.world();
        world.define(&block(types, options)).unwrap();
        for at in [
            "https://api.example.com/users/:id/posts",
            "/users/:id/posts",
        ] {
            let options = json!({ "at": at, "only": ["list", "create"] });
            for mock in crate::config::served_from_code("Post", options, world).unwrap() {
                assert_eq!(mock.request.host.is_some(), at.starts_with("https"));
                registry.add_mock(mock);
            }
        }
        let api = MockMatcher::new(registry);
        let (_, posts) = ask(&api, "GET", "/users/2/posts", None).await;
        assert_eq!(posts, json!([{ "id": 11, "userId": 2, "title": "b" }]));
        let (_, made) = ask(
            &api,
            "POST",
            "/users/2/posts",
            Some(json!({ "title": "c" })),
        )
        .await;
        assert_eq!(made["userId"], 2);
    }
}
