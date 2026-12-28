//! Binding a schema-derived backend onto an ordinary mock.
//!
//! There is no second serving path. A `serve:` mock is a normal
//! [`MockDefinition`] whose body happens to be a Rust closure over the world,
//! so matching, priority, scopes, call tracking, coverage, hot reload and both
//! host lanes keep working unchanged — and a mock written by hand at a higher
//! priority still wins, which is how you force one operation to fail without
//! giving up the rest of the backend.

use bytes::Bytes;
use dashmap::DashMap;
use http::StatusCode;
use smallvec::SmallVec;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Weak};

use super::super::bind::graphql::{
    GraphQLBackend, json_from_query_str, request_from_json, resolve_apq_json,
};
use crate::graphql::apq::ApqStore;
use crate::graphql::document::ParsedDocument;
use crate::types::{
    BodySource, ContextNeeds, DynamicResponse, GraphQLMatcher, HandlerFn, MockDefinition,
    ResponseGenerator,
};

/// Priority for schema-derived routes. Owned by the config layer, because
/// choosing a mock's priority is a config concern and there must be one.
pub use crate::config::serve::SERVED_PRIORITY as SPEC_PRIORITY;

/// Weak registry mapping `HandlerFn` data pointers back to their
/// [`GraphQLBackend`]. Entries are automatically removed when the handler
/// closure drops, so parallel tests and hot reloads never collide or leak.
static GRAPHQL_BACKENDS: LazyLock<DashMap<usize, Weak<GraphQLBackend>>> =
    LazyLock::new(DashMap::new);

struct BackendRegistrationGuard(Arc<AtomicUsize>);

impl Drop for BackendRegistrationGuard {
    fn drop(&mut self) {
        let key = self.0.load(Ordering::Acquire);
        if key != 0 {
            GRAPHQL_BACKENDS.remove(&key);
        }
    }
}

fn handler_ptr_key(handler: &HandlerFn) -> usize {
    Arc::as_ptr(handler).cast::<()>() as usize
}

/// Retrieve the [`GraphQLBackend`] bound to a `serve: graphql` mock, if any.
#[must_use]
pub fn graphql_backend_for(mock: &MockDefinition) -> Option<Arc<GraphQLBackend>> {
    let BodySource::Handler { handler, .. } = &mock.response.body else {
        return None;
    };
    let key = handler_ptr_key(handler);
    GRAPHQL_BACKENDS
        .get(&key)
        .and_then(|entry| entry.value().upgrade())
}

/// Turn a definition into the GraphQL endpoint for a backend.
///
/// The definition arrives with its URL, priority, scope, headers and delay
/// already read from the mock that declared it — this supplies only the
/// behavior, which is the half a schema file can actually specify.
///
/// Matching is on *any* GraphQL operation over `POST` or `GET`. Matching by
/// operation name would be finer grained, but the name is chosen by the client,
/// not by the schema: a schema-derived backend cannot know it in advance, and
/// pretending otherwise would leave real requests unmatched.
pub fn bind_graphql(mock: &mut MockDefinition, backend: Arc<GraphQLBackend>) {
    let reg_key = Arc::new(AtomicUsize::new(0));
    let guard = BackendRegistrationGuard(Arc::clone(&reg_key));
    let fallback_apq = Arc::new(ApqStore::new());
    let weak_backend = Arc::downgrade(&backend);

    let handler: HandlerFn = Arc::new(move |ctx: crate::types::RequestContext| {
        let _keep_registered = &guard;
        let backend = Arc::clone(&backend);
        let apq = Arc::clone(&fallback_apq);
        Box::pin(async move { answer_with_apq(&backend, &apq, ctx).await })
            as std::pin::Pin<Box<dyn Future<Output = _> + Send>>
    });

    let ptr_key = handler_ptr_key(&handler);
    reg_key.store(ptr_key, Ordering::Release);
    GRAPHQL_BACKENDS.insert(ptr_key, weak_backend);

    if mock.request.methods.is_empty() {
        mock.request.methods = SmallVec::from_buf([http::Method::POST, http::Method::GET]);
    }
    if mock.request.graphql_matcher.is_none() {
        mock.request.graphql_matcher = Some(GraphQLMatcher {
            match_any: true,
            ..GraphQLMatcher::default()
        });
    }

    let headers = std::mem::take(&mut mock.response.headers);
    let delay = mock.response.delay;
    let mut response = ResponseGenerator::new(
        StatusCode::OK,
        // The query is in the body (or URL query params for GET, which are
        // always populated) and nothing else is read, so the matching lanes
        // can skip marshalling headers entirely.
        BodySource::handler_with_needs(handler, ContextNeeds::body_only()),
    );
    response.headers = headers;
    response
        .headers
        .entry("content-type".to_string())
        .or_insert_with(|| "application/json".to_string());
    response.delay = delay;
    mock.response = response;
}

/// Execute a GraphQL HTTP request (POST JSON, POST JSON array batch, or GET
/// query params) against `backend`.
async fn answer_with_apq(
    backend: &GraphQLBackend,
    apq: &ApqStore,
    ctx: crate::types::RequestContext,
) -> Result<DynamicResponse, crate::FerrimockError> {
    let is_get = ctx.method.eq_ignore_ascii_case("GET");
    let credential = crate::core::world::viewer::Credential::read(&ctx.headers);

    if is_get {
        let query_str = reconstruct_query_string(&ctx);
        let root = match json_from_query_str(&query_str) {
            Ok(json) => json,
            Err(error) => return Ok(error_response(&error.to_string())),
        };
        let resolved = match resolve_apq_json(&root, apq) {
            Ok(json) => json,
            Err(apq_err) => {
                let body = serde_json::to_vec(&apq_err.to_graphql_error_json())
                    .map_err(|e| crate::mp_err!("Could not serialise APQ error: {e}"))?;
                return Ok(DynamicResponse::body_only(Bytes::from(body)));
            }
        };

        // GraphQL-over-HTTP forbids mutations over GET (405 Method Not Allowed).
        if is_mutation_json(&resolved) {
            return Ok(method_not_allowed_response());
        }

        let request = match request_from_json(&resolved) {
            Ok(request) => request.data(credential),
            Err(error) => return Ok(error_response(&error.to_string())),
        };
        let response = backend.execute(request).await;
        let payload = serde_json::to_vec(&response)
            .map_err(|e| crate::mp_err!("Could not serialise the GraphQL response: {e}"))?;
        return Ok(DynamicResponse::body_only(Bytes::from(payload)));
    }

    let body = ctx
        .body
        .as_deref()
        .map(str::as_bytes)
        .or(ctx.body_bytes.as_deref())
        .unwrap_or_default();

    let root: serde_json::Value = match serde_json::from_slice(body) {
        Ok(value) => value,
        Err(error) => {
            return Ok(error_response(&format!(
                "GraphQL request is not valid JSON: {error}"
            )));
        }
    };

    // Support GraphQL JSON array batching: `[{...}, {...}]` -> `[{...}, {...}]`.
    if let serde_json::Value::Array(items) = root {
        let mut results = Vec::with_capacity(items.len());
        for item in &items {
            results.push(execute_one_json(backend, apq, item, credential.clone()).await?);
        }
        let payload = serde_json::to_vec(&results)
            .map_err(|e| crate::mp_err!("Could not serialise the GraphQL batch response: {e}"))?;
        return Ok(DynamicResponse::body_only(Bytes::from(payload)));
    }

    let resolved = match resolve_apq_json(&root, apq) {
        Ok(json) => json,
        Err(apq_err) => {
            let body = serde_json::to_vec(&apq_err.to_graphql_error_json())
                .map_err(|e| crate::mp_err!("Could not serialise APQ error: {e}"))?;
            return Ok(DynamicResponse::body_only(Bytes::from(body)));
        }
    };

    // A malformed request is a 400 with a GraphQL-shaped error body, not a
    // transport failure: a client parsing the envelope should still be able to.
    let request = match request_from_json(&resolved) {
        Ok(request) => request.data(credential),
        Err(error) => return Ok(error_response(&error.to_string())),
    };

    let response = backend.execute(request).await;
    let payload = serde_json::to_vec(&response)
        .map_err(|e| crate::mp_err!("Could not serialise the GraphQL response: {e}"))?;
    Ok(DynamicResponse::body_only(Bytes::from(payload)))
}

async fn execute_one_json(
    backend: &GraphQLBackend,
    apq: &ApqStore,
    item: &serde_json::Value,
    credential: crate::core::world::viewer::Credential,
) -> Result<serde_json::Value, crate::FerrimockError> {
    let resolved = match resolve_apq_json(item, apq) {
        Ok(json) => json,
        Err(apq_err) => return Ok(apq_err.to_graphql_error_json()),
    };
    let request = match request_from_json(&resolved) {
        Ok(req) => req.data(credential),
        Err(error) => {
            return Ok(serde_json::json!({
                "errors": [{ "message": error.to_string() }]
            }));
        }
    };
    let response = backend.execute(request).await;
    serde_json::to_value(&response)
        .map_err(|e| crate::mp_err!("Could not serialise GraphQL response: {e}"))
}

fn reconstruct_query_string(ctx: &crate::types::RequestContext) -> String {
    if let Some((_, raw_query)) = ctx.uri.split_once('?')
        && !raw_query.is_empty()
    {
        return raw_query.to_string();
    }
    ctx.query
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("&")
}

fn is_mutation_json(root: &serde_json::Value) -> bool {
    let Some(query) = root.get("query").and_then(serde_json::Value::as_str) else {
        return false;
    };
    let op_name = root
        .get("operationName")
        .and_then(serde_json::Value::as_str);
    ParsedDocument::parse(query).is_ok_and(|doc| doc.is_mutation(op_name))
}

fn method_not_allowed_response() -> DynamicResponse {
    let body = serde_json::json!({
        "errors": [{ "message": "Mutations are not allowed over HTTP GET" }]
    });
    let mut headers = rustc_hash::FxHashMap::default();
    headers.insert("allow".to_string(), "POST".to_string());
    headers.insert("content-type".to_string(), "application/json".to_string());
    DynamicResponse {
        status: Some(StatusCode::METHOD_NOT_ALLOWED),
        status_text: None,
        headers: Some(headers),
        body: Bytes::from(body.to_string()),
        stream: None,
    }
}

fn error_response(message: &str) -> DynamicResponse {
    let body = serde_json::json!({ "errors": [{ "message": message }] });
    let mut response = DynamicResponse::body_only(Bytes::from(body.to_string()));
    response.status = Some(StatusCode::BAD_REQUEST);
    response
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]
mod tests {
    use super::*;
    use crate::core::{World, WorldSettings};
    use crate::spec::infer::graphql::parse_sdl;
    use crate::spec::source::load_schema;
    use crate::types::{RequestContext, RequestMatcher};
    use std::path::Path;

    const SCHEMA: &str = "type User { id: ID!, name: String! } type Query { users: [User!]! } type Mutation { createUser(name: String!): User }";

    fn backend() -> (Arc<World>, Arc<GraphQLBackend>) {
        let world = Arc::new(World::new());
        world
            .configure(
                &WorldSettings {
                    seed: Some(1),
                    counts: std::iter::once((lean_string::LeanString::from("User"), 3)).collect(),
                    ..WorldSettings::default()
                },
                Path::new("test"),
            )
            .unwrap();
        load_schema(SCHEMA, Path::new("s.graphql"), &world, false).unwrap();

        let parsed = parse_sdl(SCHEMA).unwrap();
        let backend = Arc::new(GraphQLBackend::build(&parsed, Arc::clone(&world)).unwrap());
        (world, backend)
    }

    fn bare(id: &str) -> MockDefinition {
        MockDefinition {
            id: id.into(),
            priority: SPEC_PRIORITY,
            request: RequestMatcher::default(),
            response: ResponseGenerator::new(StatusCode::OK, BodySource::inline("")),
            enabled: true,
            once: false,
            scope: None,
            source_file: None,
            request_transforms: None,
            vars: None,
            streaming: None,
            times: None,
            chaos: None,
        }
    }

    fn post(body: &str) -> RequestContext {
        let mut ctx = RequestContext::new();
        ctx.method = "POST".to_string();
        ctx.body = Some(body.to_string());
        ctx
    }

    #[test]
    fn the_binding_leaves_an_ordinary_mock() {
        let (_world, backend) = backend();
        let mut mock = bare("filestore-graphql");
        bind_graphql(&mut mock, backend);

        assert_eq!(
            mock.request.methods.as_slice(),
            [http::Method::POST, http::Method::GET]
        );
        assert!(mock.request.graphql_matcher.is_some());
        assert!(mock.response.body.is_handler());
        assert!(graphql_backend_for(&mock).is_some());
        assert!(
            mock.priority < 100,
            "a hand-written mock must outrank the backend"
        );
    }

    #[test]
    fn the_binding_declares_that_it_reads_only_the_body() {
        let (_world, backend) = backend();
        let mut mock = bare("filestore-graphql");
        bind_graphql(&mut mock, backend);

        assert!(mock.response.context_uses_body);
        assert!(
            !mock.response.context_uses_headers,
            "a GraphQL query is in the body; headers need not be marshalled"
        );
    }

    #[test]
    fn headers_declared_on_the_mock_survive_the_binding() {
        let (_world, backend) = backend();
        let mut mock = bare("filestore-graphql");
        mock.response
            .headers
            .insert("x-served-by".to_string(), "mock".to_string());
        bind_graphql(&mut mock, backend);

        assert_eq!(
            mock.response.headers.get("x-served-by").map(String::as_str),
            Some("mock")
        );
        assert_eq!(
            mock.response
                .headers
                .get("content-type")
                .map(String::as_str),
            Some("application/json")
        );
    }

    #[tokio::test]
    async fn it_answers_a_query() {
        let (_world, backend) = backend();
        let apq = ApqStore::new();
        let response =
            answer_with_apq(&backend, &apq, post(r#"{"query":"{ users { id name } }"}"#))
                .await
                .unwrap();

        let payload: serde_json::Value = serde_json::from_slice(&response.body).unwrap();
        assert!(payload.get("errors").is_none(), "unexpected: {payload}");
        assert_eq!(payload["data"]["users"].as_array().unwrap().len(), 3);
    }

    #[tokio::test]
    async fn it_answers_get_and_rejects_mutation_over_get() {
        let (_world, backend) = backend();
        let apq = ApqStore::new();

        let mut get_ctx = RequestContext::new();
        get_ctx.method = "GET".to_string();
        get_ctx.uri = "/graphql?query=%7B%20users%20%7B%20id%20%7D%20%7D".to_string();
        let ok = answer_with_apq(&backend, &apq, get_ctx).await.unwrap();
        assert_eq!(ok.status, None);
        let payload: serde_json::Value = serde_json::from_slice(&ok.body).unwrap();
        assert_eq!(payload["data"]["users"].as_array().unwrap().len(), 3);

        let mut mut_ctx = RequestContext::new();
        mut_ctx.method = "GET".to_string();
        mut_ctx.uri =
            "/graphql?query=mutation%20%7B%20createUser%28name%3A%20%22Ada%22%29%20%7B%20id%20%7D%20%7D"
                .to_string();
        let rejected = answer_with_apq(&backend, &apq, mut_ctx).await.unwrap();
        assert_eq!(rejected.status, Some(StatusCode::METHOD_NOT_ALLOWED));
    }

    #[tokio::test]
    async fn a_malformed_body_is_a_graphql_error_not_a_crash() {
        let (_world, backend) = backend();
        let apq = ApqStore::new();
        let response = answer_with_apq(&backend, &apq, post("not json"))
            .await
            .unwrap();
        assert_eq!(response.status, Some(StatusCode::BAD_REQUEST));

        let payload: serde_json::Value = serde_json::from_slice(&response.body).unwrap();
        assert!(payload["errors"][0]["message"].is_string());
    }

    #[tokio::test]
    async fn a_query_error_still_comes_back_as_a_graphql_envelope() {
        let (_world, backend) = backend();
        let apq = ApqStore::new();
        let response = answer_with_apq(&backend, &apq, post(r#"{"query":"{ nope }"}"#))
            .await
            .unwrap();
        let payload: serde_json::Value = serde_json::from_slice(&response.body).unwrap();
        assert!(
            !payload["errors"].as_array().unwrap().is_empty(),
            "a validation failure belongs in the envelope"
        );
    }

    /// The point of the whole design: a write through the world is visible to
    /// a schema-derived route, because they are the same store.
    #[tokio::test]
    async fn a_write_through_the_world_is_visible_to_the_backend() {
        let (world, backend) = backend();
        let apq = ApqStore::new();
        world
            .create("User", serde_json::json!({ "name": "Ada" }))
            .unwrap();

        let response = answer_with_apq(&backend, &apq, post(r#"{"query":"{ users { name } }"}"#))
            .await
            .unwrap();
        let payload: serde_json::Value = serde_json::from_slice(&response.body).unwrap();
        let names: Vec<&str> = payload["data"]["users"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|u| u["name"].as_str())
            .collect();

        assert!(names.contains(&"Ada"), "unexpected: {names:?}");
    }
}
