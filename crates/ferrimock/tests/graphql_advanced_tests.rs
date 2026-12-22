//! Integration tests for Wave 4 Workstream E.1:
//! 1. GraphQL AST matching (comments, leading fragments, multi-operation selection, fragment-spread introspection)
//! 2. GraphQL over GET (`?query=...&operationName=...&variables=...`) + 405 for mutations over GET
//! 3. JSON array batching (`[{...}, {...}]`) across mixed hand-written mocks and `serve: graphql`
//! 4. Automatic Persisted Queries (APQ) lifecycle (miss -> register -> hit -> hash mismatch)
//! 5. Live EntityStore subscriptions over BOTH `graphql-transport-ws` WebSocket and `graphql-sse`

#![cfg(all(feature = "graphql", feature = "spec", feature = "server"))]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::routing::any;
use ferrimock::core::{World, WorldSettings};
use ferrimock::engine::{MockMatcher, MockRegistry};
use ferrimock::graphql::apq::ApqStore;
use ferrimock::services::serve::handle_request;
use ferrimock::spec::bind::graphql::GraphQLBackend;
use ferrimock::spec::emit::{SPEC_PRIORITY, bind_graphql};
use ferrimock::spec::infer::graphql::parse_sdl;
use ferrimock::spec::source::load_schema;
use ferrimock::types::{
    BodySource, GraphQLMatcher, GraphQLOperationType, IntrospectionMatcher, MockDefinition,
    RequestMatcher, ResponseGenerator, UrlPattern,
};
use futures_util::{SinkExt, StreamExt};
use http::{HeaderMap, Method, StatusCode};
use rustc_hash::FxHashMap;
use serde_json::{Value as JsonValue, json};
use smallvec::smallvec;
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message as WsMsg;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

const SUB_SCHEMA: &str = r"
type User {
  id: ID!
  name: String!
  role: String!
}

type Query {
  users: [User!]!
  user(id: ID!): User
}

type Mutation {
  createUser(name: String!, role: String): User!
  updateUser(id: ID!, name: String!): User
  deleteUser(id: ID!): User
}

type Subscription {
  userCreated: User!
  userUpdated(id: ID): User!
  userDeleted: ID!
  userEvents(id: ID): User!
}
";

struct TestServer {
    addr: SocketAddr,
    registry: Arc<MockRegistry>,
    world: Arc<World>,
    _shutdown: tokio::sync::oneshot::Sender<()>,
}

impl TestServer {
    fn url(&self, path: &str) -> String {
        format!("http://{}{}", self.addr, path)
    }

    fn url_with_query(&self, path: &str, params: &[(&str, &str)]) -> String {
        let mut ser = url::form_urlencoded::Serializer::new(String::new());
        for (k, v) in params {
            ser.append_pair(k, v);
        }
        format!("http://{}{}?{}", self.addr, path, ser.finish())
    }

    fn ws_url(&self, path: &str) -> String {
        format!("ws://{}{}", self.addr, path)
    }
}

async fn start_test_server(with_graphql_backend: bool) -> TestServer {
    let world = Arc::new(World::new());
    if with_graphql_backend {
        world
            .configure(
                &WorldSettings {
                    seed: Some(7),
                    counts: std::iter::once((lean_string::LeanString::from("User"), 3)).collect(),
                    ..WorldSettings::default()
                },
                Path::new("test"),
            )
            .unwrap();
        load_schema(SUB_SCHEMA, Path::new("schema.graphql"), &world, false).unwrap();
    }

    let registry = Arc::new(MockRegistry::with_world(Arc::clone(&world)));

    if with_graphql_backend {
        let parsed = parse_sdl(SUB_SCHEMA).unwrap();
        let backend = Arc::new(GraphQLBackend::build(&parsed, Arc::clone(&world)).unwrap());
        assert!(backend.has_subscriptions());

        let mut gql_mock = MockDefinition {
            id: "served-graphql".into(),
            priority: SPEC_PRIORITY,
            request: RequestMatcher {
                url_patterns: smallvec![UrlPattern::exact("/graphql")],
                ..RequestMatcher::default()
            },
            response: ResponseGenerator::new(StatusCode::OK, BodySource::inline("")),
            enabled: true,
            once: false,
            times: None,
            chaos: None,
            scope: None,
            source_file: None,
            request_transforms: None,
            vars: None,
            streaming: None,
        };
        bind_graphql(&mut gql_mock, backend);
        registry.add_mock(gql_mock);
    }

    let matcher = MockMatcher::new((*registry).clone());
    let app = Router::new().fallback(any({
        let matcher = matcher.clone();
        move |req: axum::extract::Request| {
            let matcher = matcher.clone();
            async move { handle_request(&matcher, req).await }
        }
    }));

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();

    tokio::spawn(async move {
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async {
                let _ = rx.await;
            })
            .await;
    });

    TestServer {
        addr,
        registry,
        world,
        _shutdown: tx,
    }
}

fn make_gql_mock(
    id: &str,
    priority: u32,
    methods: Vec<Method>,
    graphql_matcher: GraphQLMatcher,
    body_json: &JsonValue,
) -> MockDefinition {
    let mut response =
        ResponseGenerator::new(StatusCode::OK, BodySource::inline(body_json.to_string()));
    response
        .headers
        .insert("content-type".to_string(), "application/json".to_string());
    MockDefinition {
        id: id.into(),
        priority,
        request: RequestMatcher {
            methods: methods.into(),
            url_patterns: smallvec![UrlPattern::exact("/graphql")],
            graphql_matcher: Some(graphql_matcher),
            ..RequestMatcher::default()
        },
        response,
        enabled: true,
        once: false,
        times: None,
        chaos: None,
        scope: None,
        source_file: None,
        request_transforms: None,
        vars: None,
        streaming: None,
    }
}

// ===========================================================================
// 1. AST Matching: comments, leading fragments, multi-op, fragment introspection
// ===========================================================================

#[test]
fn ast_matching_comments_fragments_multi_op_and_introspection_spread() {
    let registry = MockRegistry::isolated();

    // Query mock for GetUser
    registry.add_mock(make_gql_mock(
        "get-user-query",
        100,
        vec![Method::POST],
        GraphQLMatcher {
            operation_name: Some("GetUser".to_string()),
            operation_type: Some(GraphQLOperationType::Query),
            ..GraphQLMatcher::default()
        },
        &json!({ "data": { "user": { "id": "u-1" } } }),
    ));

    // Mutation mock for CreateUser
    registry.add_mock(make_gql_mock(
        "create-user-mutation",
        100,
        vec![Method::POST],
        GraphQLMatcher {
            operation_name: Some("CreateUser".to_string()),
            operation_type: Some(GraphQLOperationType::Mutation),
            ..GraphQLMatcher::default()
        },
        &json!({ "data": { "createUser": { "id": "u-2" } } }),
    ));

    // Schema introspection mock
    registry.add_mock(make_gql_mock(
        "schema-introspection",
        150,
        vec![Method::POST],
        GraphQLMatcher {
            introspection_matcher: Some(IntrospectionMatcher::Schema),
            ..GraphQLMatcher::default()
        },
        &json!({ "data": { "__schema": { "types": [] } } }),
    ));

    let matcher = MockMatcher::new(registry);

    // Case A: Leading `# comment` with fake `mutation` keyword + leading `fragment U on User { id }`
    let query_with_comment_and_fragment = json!({
        "query": "\
            # mutation CreateUser { createUser { id } }\n\
            # __schema { types { name } }\n\
            fragment U on User { id }\n\
            query GetUser { user { ...U } }\n\
        "
    })
    .to_string();
    let matched = matcher
        .find_match(
            &Method::POST,
            "/graphql",
            None,
            &HeaderMap::new(),
            Some(query_with_comment_and_fragment.as_bytes()),
        )
        .expect("AST parser must ignore comments and leading fragment");
    assert_eq!(matched.mock.id.as_str(), "get-user-query");

    // Case B: Multi-operation document selecting by `operationName`
    let multi_op_doc = "\
        fragment U on User { id }\n\
        query GetUser { user { ...U } }\n\
        mutation CreateUser { createUser { ...U } }\n\
    ";
    let select_query = json!({
        "query": multi_op_doc,
        "operationName": "GetUser"
    })
    .to_string();
    let matched_q = matcher
        .find_match(
            &Method::POST,
            "/graphql",
            None,
            &HeaderMap::new(),
            Some(select_query.as_bytes()),
        )
        .expect("multi-op should select GetUser query");
    assert_eq!(matched_q.mock.id.as_str(), "get-user-query");

    let select_mutation = json!({
        "query": multi_op_doc,
        "operationName": "CreateUser"
    })
    .to_string();
    let matched_m = matcher
        .find_match(
            &Method::POST,
            "/graphql",
            None,
            &HeaderMap::new(),
            Some(select_mutation.as_bytes()),
        )
        .expect("multi-op should select CreateUser mutation");
    assert_eq!(matched_m.mock.id.as_str(), "create-user-mutation");

    // Case C: Introspection hidden inside a fragment spread
    let introspection_in_fragment = json!({
        "query": "\
            fragment SchemaDetails on Query {\n\
                __schema { types { name } }\n\
            }\n\
            query InspectViaFragment {\n\
                ...SchemaDetails\n\
            }\n\
        "
    })
    .to_string();
    let matched_intro = matcher
        .find_match(
            &Method::POST,
            "/graphql",
            None,
            &HeaderMap::new(),
            Some(introspection_in_fragment.as_bytes()),
        )
        .expect("AST parser must follow fragment spreads for introspection");
    assert_eq!(matched_intro.mock.id.as_str(), "schema-introspection");
}

// ===========================================================================
// 2. GraphQL over GET + 405 Method Not Allowed for mutations over GET
// ===========================================================================

#[tokio::test]
async fn graphql_over_get_succeeds_for_queries_and_rejects_mutations_with_405() {
    let server = start_test_server(true).await;

    // Also register a hand-written GET+POST mock matching on operationName + variables
    let mut vars = FxHashMap::default();
    vars.insert("tag".to_string(), json!("vip"));
    server.registry.add_mock(make_gql_mock(
        "vip-banner",
        100,
        vec![Method::POST, Method::GET],
        GraphQLMatcher {
            operation_name: Some("GetBanner".to_string()),
            operation_type: Some(GraphQLOperationType::Query),
            variable_matchers: vars,
            ..GraphQLMatcher::default()
        },
        &json!({ "data": { "banner": "Welcome VIP" } }),
    ));

    let client = reqwest::Client::new();

    // 2a. Hand-written GraphQL mock over GET with query + operationName + variables
    let resp = client
        .get(server.url_with_query(
            "/graphql",
            &[
                (
                    "query",
                    "query GetBanner($tag: String!) { banner(tag: $tag) }",
                ),
                ("operationName", "GetBanner"),
                ("variables", r#"{"tag":"vip"}"#),
            ],
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: JsonValue = resp.json().await.unwrap();
    assert_eq!(body["data"]["banner"], "Welcome VIP");

    // 2b. `serve: graphql` backend over GET
    let resp = client
        .get(server.url_with_query(
            "/graphql",
            &[
                ("query", "query ListUsers { users { id name } }"),
                ("operationName", "ListUsers"),
            ],
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: JsonValue = resp.json().await.unwrap();
    assert!(body.get("errors").is_none(), "unexpected errors: {body}");
    assert_eq!(body["data"]["users"].as_array().unwrap().len(), 3);

    // 2c. Mutation over GET MUST return 405 Method Not Allowed with Allow: POST
    let resp = client
        .get(server.url_with_query(
            "/graphql",
            &[(
                "query",
                r#"mutation CreateUser { createUser(name: "Blocked") { id } }"#,
            )],
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(
        resp.headers()
            .get(http::header::ALLOW)
            .and_then(|v| v.to_str().ok()),
        Some("POST")
    );
    let err_body: JsonValue = resp.json().await.unwrap();
    assert!(err_body["errors"][0]["message"].is_string());

    // 2d. Multi-operation document over GET selecting mutation via operationName -> 405
    let multi = "query Q { users { id } } mutation M { createUser(name: \"X\") { id } }";
    let resp_mut = client
        .get(server.url_with_query("/graphql", &[("query", multi), ("operationName", "M")]))
        .send()
        .await
        .unwrap();
    assert_eq!(resp_mut.status(), StatusCode::METHOD_NOT_ALLOWED);

    // Same document selecting query via operationName -> 200
    let resp_q = client
        .get(server.url_with_query("/graphql", &[("query", multi), ("operationName", "Q")]))
        .send()
        .await
        .unwrap();
    assert_eq!(resp_q.status(), StatusCode::OK);
}

// ===========================================================================
// 3. JSON Array Batching across mixed hand-written mocks AND `serve: graphql`
// ===========================================================================

#[tokio::test]
async fn graphql_json_array_batching_mixes_hand_written_mocks_and_served_backend() {
    let server = start_test_server(true).await;

    // Higher-priority hand-written mock overriding a specific operation
    server.registry.add_mock(make_gql_mock(
        "hand-written-override",
        100,
        vec![Method::POST],
        GraphQLMatcher {
            operation_name: Some("GetFeatureFlags".to_string()),
            ..GraphQLMatcher::default()
        },
        &json!({ "data": { "featureFlags": ["dark-mode", "apq"] } }),
    ));

    let client = reqwest::Client::new();
    let batch_payload = json!([
        {
            "query": "query GetFeatureFlags { featureFlags }",
            "operationName": "GetFeatureFlags"
        },
        {
            "query": "query ListUsers { users { id name } }",
            "operationName": "ListUsers"
        },
        {
            "query": "mutation MakeUser($name: String!) { createUser(name: $name) { id name } }",
            "operationName": "MakeUser",
            "variables": { "name": "BatchedAlice" }
        }
    ]);

    let resp = client
        .post(server.url("/graphql"))
        .json(&batch_payload)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let results: Vec<JsonValue> = resp.json().await.unwrap();
    assert_eq!(results.len(), 3);

    // Element 0 came from the hand-written GraphQL mock
    assert_eq!(
        results[0]["data"]["featureFlags"],
        json!(["dark-mode", "apq"])
    );
    // Element 1 came from the `serve: graphql` EntityStore backend
    assert_eq!(results[1]["data"]["users"].as_array().unwrap().len(), 3);
    // Element 2 mutated the `serve: graphql` EntityStore backend
    assert_eq!(results[2]["data"]["createUser"]["name"], "BatchedAlice");
}

// ===========================================================================
// 4. APQ Lifecycle: miss -> register -> hit (POST & GET) -> wrong hash error
// ===========================================================================

#[tokio::test]
async fn graphql_apq_full_lifecycle_on_served_and_hand_written_mocks() {
    let server = start_test_server(true).await;

    // Hand-written mock that matches by operationName (never sees raw query on hash-only hits unless APQ resolves!)
    server.registry.add_mock(make_gql_mock(
        "hand-written-apq",
        100,
        vec![Method::POST, Method::GET],
        GraphQLMatcher {
            operation_name: Some("GetSecretStatus".to_string()),
            operation_type: Some(GraphQLOperationType::Query),
            ..GraphQLMatcher::default()
        },
        &json!({ "data": { "status": "apq-ok" } }),
    ));

    let client = reqwest::Client::new();

    // --- Part A: APQ against `serve: graphql` ---
    let query = "query PersistedUsers { users { id name } }";
    let hash = ApqStore::sha256_hex(query);

    // 1. Hash-only miss -> PERSISTED_QUERY_NOT_FOUND
    let miss_resp: JsonValue = client
        .post(server.url("/graphql"))
        .json(&json!({
            "extensions": {
                "persistedQuery": { "version": 1, "sha256Hash": hash }
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        miss_resp["errors"][0]["extensions"]["code"],
        "PERSISTED_QUERY_NOT_FOUND"
    );

    // 2. Hash + query -> registers and succeeds
    let reg_resp: JsonValue = client
        .post(server.url("/graphql"))
        .json(&json!({
            "query": query,
            "extensions": {
                "persistedQuery": { "version": 1, "sha256Hash": hash }
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(reg_resp.get("errors").is_none(), "unexpected: {reg_resp}");
    assert_eq!(reg_resp["data"]["users"].as_array().unwrap().len(), 3);

    // 3. Subsequent hash-only POST -> cache hit and succeeds
    let hit_post: JsonValue = client
        .post(server.url("/graphql"))
        .json(&json!({
            "extensions": {
                "persistedQuery": { "version": 1, "sha256Hash": hash }
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(hit_post.get("errors").is_none(), "unexpected: {hit_post}");
    assert_eq!(hit_post["data"]["users"].as_array().unwrap().len(), 3);

    // 3b. Subsequent hash-only GET -> cache hit and succeeds
    let ext_json = json!({
        "persistedQuery": { "version": 1, "sha256Hash": hash }
    })
    .to_string();
    let hit_get: JsonValue = client
        .get(server.url_with_query("/graphql", &[("extensions", ext_json.as_str())]))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(hit_get.get("errors").is_none(), "unexpected: {hit_get}");
    assert_eq!(hit_get["data"]["users"].as_array().unwrap().len(), 3);

    // 4. Wrong hash -> mismatch error
    let wrong_hash_resp: JsonValue = client
        .post(server.url("/graphql"))
        .json(&json!({
            "query": query,
            "extensions": {
                "persistedQuery": {
                    "version": 1,
                    "sha256Hash": "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff"
                }
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        wrong_hash_resp["errors"][0]["extensions"]["code"],
        "PERSISTED_QUERY_HASH_MISMATCH"
    );

    // --- Part B: APQ against hand-written operationName+operationType mock ---
    let hw_query = "query GetSecretStatus { status }";
    let hw_hash = ApqStore::sha256_hex(hw_query);

    let hw_reg: JsonValue = client
        .post(server.url("/graphql"))
        .json(&json!({
            "query": hw_query,
            "extensions": { "persistedQuery": { "version": 1, "sha256Hash": hw_hash } }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(hw_reg["data"]["status"], "apq-ok");

    // Hash-only hit resolves via registry.apq_store() and matches the hand-written AST matcher!
    let hw_hit: JsonValue = client
        .post(server.url("/graphql"))
        .json(&json!({
            "extensions": { "persistedQuery": { "version": 1, "sha256Hash": hw_hash } }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(hw_hit["data"]["status"], "apq-ok");
}

// ===========================================================================
// 5. Live EntityStore Subscriptions over `graphql-transport-ws` AND `graphql-sse`
// ===========================================================================

async fn next_ws_json(
    rx: &mut futures_util::stream::SplitStream<
        tokio_tungstenite::WebSocketStream<
            tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
        >,
    >,
) -> JsonValue {
    let msg = tokio::time::timeout(Duration::from_secs(5), rx.next())
        .await
        .expect("timed out waiting for WebSocket frame")
        .expect("WebSocket stream closed unexpectedly")
        .expect("WebSocket error");
    match msg {
        WsMsg::Text(text) => serde_json::from_str(text.as_str()).expect("valid JSON WS frame"),
        other => panic!("expected text WS frame, got {other:?}"),
    }
}

#[tokio::test]
async fn entity_store_live_subscriptions_over_graphql_transport_ws() {
    let server = start_test_server(true).await;

    // Pick an existing user id from the seeded store for `userUpdated(id: ...)` filter testing
    let existing_users = server
        .world
        .list("User", &ferrimock::core::EntityQuery::default())
        .unwrap();
    let watched_id = existing_users.records[0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let other_id = existing_users.records[1]["id"]
        .as_str()
        .unwrap()
        .to_string();

    // Connect with `Sec-WebSocket-Protocol: graphql-transport-ws`
    let mut request = server.ws_url("/graphql").into_client_request().unwrap();
    request.headers_mut().insert(
        http::header::SEC_WEBSOCKET_PROTOCOL,
        "graphql-transport-ws".parse().unwrap(),
    );

    let (ws_stream, handshake_resp) = tokio_tungstenite::connect_async(request).await.unwrap();
    assert_eq!(
        handshake_resp
            .headers()
            .get(http::header::SEC_WEBSOCKET_PROTOCOL)
            .and_then(|v| v.to_str().ok()),
        Some("graphql-transport-ws")
    );

    let (mut ws_tx, mut ws_rx) = ws_stream.split();

    // 1. Handshake: connection_init -> connection_ack
    ws_tx
        .send(WsMsg::Text(
            json!({ "type": "connection_init" }).to_string().into(),
        ))
        .await
        .unwrap();
    let ack = next_ws_json(&mut ws_rx).await;
    assert_eq!(ack["type"], "connection_ack");

    // 2. Keep-alive: ping -> pong
    ws_tx
        .send(WsMsg::Text(
            json!({ "type": "ping", "payload": { "seq": 42 } })
                .to_string()
                .into(),
        ))
        .await
        .unwrap();
    let pong = next_ws_json(&mut ws_rx).await;
    assert_eq!(pong["type"], "pong");
    assert_eq!(pong["payload"]["seq"], 42);

    // 3. Subscribe to userCreated, userUpdated(id: watched_id), and userDeleted
    ws_tx
        .send(WsMsg::Text(
            json!({
                "id": "sub-created",
                "type": "subscribe",
                "payload": { "query": "subscription { userCreated { id name } }" }
            })
            .to_string()
            .into(),
        ))
        .await
        .unwrap();

    ws_tx
        .send(WsMsg::Text(
            json!({
                "id": "sub-updated",
                "type": "subscribe",
                "payload": {
                    "query": "subscription WatchUser($id: ID) { userUpdated(id: $id) { id name } }",
                    "variables": { "id": watched_id }
                }
            })
            .to_string()
            .into(),
        ))
        .await
        .unwrap();

    ws_tx
        .send(WsMsg::Text(
            json!({
                "id": "sub-deleted",
                "type": "subscribe",
                "payload": { "query": "subscription { userDeleted }" }
            })
            .to_string()
            .into(),
        ))
        .await
        .unwrap();

    // Give subscription tasks a brief moment to attach their broadcast receivers
    tokio::time::sleep(Duration::from_millis(40)).await;

    // 4. Trigger a GraphQL mutation over HTTP -> live `userCreated` event on WS!
    let client = reqwest::Client::new();
    let create_resp: JsonValue = client
        .post(server.url("/graphql"))
        .json(&json!({
            "query": r#"mutation { createUser(name: "WsLiveUser", role: "admin") { id name } }"#
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let created_id = create_resp["data"]["createUser"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let created_frame = next_ws_json(&mut ws_rx).await;
    assert_eq!(created_frame["type"], "next");
    assert_eq!(created_frame["id"], "sub-created");
    assert_eq!(
        created_frame["payload"]["data"]["userCreated"]["id"],
        created_id
    );
    assert_eq!(
        created_frame["payload"]["data"]["userCreated"]["name"],
        "WsLiveUser"
    );

    // 5. Update an UNWATCHED user first (must be filtered out), then the WATCHED user
    server
        .world
        .update("User", &other_id, json!({ "name": "IgnoredUser" }))
        .unwrap();
    server
        .world
        .update("User", &watched_id, json!({ "name": "WatchedUpdated" }))
        .unwrap();

    let updated_frame = next_ws_json(&mut ws_rx).await;
    assert_eq!(updated_frame["type"], "next");
    assert_eq!(updated_frame["id"], "sub-updated");
    assert_eq!(
        updated_frame["payload"]["data"]["userUpdated"]["id"],
        watched_id
    );
    assert_eq!(
        updated_frame["payload"]["data"]["userUpdated"]["name"],
        "WatchedUpdated"
    );

    // 6. Delete a user -> live `userDeleted` scalar ID event on WS!
    server.world.delete("User", &created_id).unwrap();
    let deleted_frame = next_ws_json(&mut ws_rx).await;
    assert_eq!(deleted_frame["type"], "next");
    assert_eq!(deleted_frame["id"], "sub-deleted");
    assert_eq!(deleted_frame["payload"]["data"]["userDeleted"], created_id);

    // 7. Cancel `sub-created` with `complete` and verify subsequent creates don't fire on it
    ws_tx
        .send(WsMsg::Text(
            json!({ "id": "sub-created", "type": "complete" })
                .to_string()
                .into(),
        ))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(40)).await;

    server
        .world
        .create("User", json!({ "name": "AfterCancel", "role": "guest" }))
        .unwrap();

    let no_frame = tokio::time::timeout(Duration::from_millis(150), ws_rx.next()).await;
    assert!(
        no_frame.is_err(),
        "cancelled subscription must not emit further frames"
    );
}

#[tokio::test]
async fn entity_store_live_subscriptions_over_graphql_sse() {
    let server = start_test_server(true).await;
    let client = reqwest::Client::new();

    // 1. Live subscription over POST + `Accept: text/event-stream` (`graphql-sse`)
    let resp = client
        .post(server.url("/graphql"))
        .header(http::header::ACCEPT, "text/event-stream")
        .json(&json!({
            "query": "subscription { userCreated { id name } }"
        }))
        .send()
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::OK);
    let content_type = resp
        .headers()
        .get(http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    assert!(
        content_type.contains("text/event-stream"),
        "expected text/event-stream, got {content_type}"
    );

    let world = Arc::clone(&server.world);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(60)).await;
        world
            .create("User", json!({ "name": "SseGrace", "role": "engineer" }))
            .unwrap();
    });

    let mut stream = resp.bytes_stream();
    let mut buffer = String::new();
    let found_event = tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(chunk) = stream.next().await {
            let bytes = chunk.expect("SSE chunk");
            buffer.push_str(&String::from_utf8_lossy(&bytes));
            if buffer.contains("\n\n") {
                return buffer.clone();
            }
        }
        buffer.clone()
    })
    .await
    .expect("timed out waiting for graphql-sse next event");

    assert!(
        found_event.contains("event: next\n"),
        "expected `event: next` frame, got:\n{found_event}"
    );
    let data_line = found_event
        .lines()
        .find_map(|line| line.strip_prefix("data: "))
        .expect("SSE data line");
    let payload: JsonValue = serde_json::from_str(data_line).expect("JSON execution result");
    assert_eq!(payload["data"]["userCreated"]["name"], "SseGrace");

    // 2. Single-shot query over `Accept: text/event-stream` emits `event: next` + `event: complete`
    let query_sse_text = client
        .get(server.url_with_query("/graphql", &[("query", "{ users { id } }")]))
        .header(http::header::ACCEPT, "text/event-stream")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        query_sse_text.contains("event: next\n"),
        "expected next event: {query_sse_text}"
    );
    assert!(
        query_sse_text.contains("event: complete\n"),
        "expected complete event: {query_sse_text}"
    );
}
