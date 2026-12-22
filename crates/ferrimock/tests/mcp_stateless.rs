#![cfg(all(feature = "server", feature = "mcp"))]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]
//! MCP `2026-07-28` as a client sees it: no handshake, no session, and an
//! endpoint that still serves the clients that have both.

use std::time::Duration;

use ferrimock::engine::{Expected, MockMatcher, MockRegistry};
use ferrimock::mcp::modern::speaking_both_plain;
use ferrimock::mcp::stdio::{StdioServeOptions, serve_stdio};
use ferrimock::streaming::SseFrameParser;
use ferrimock::types::{DynamicResponse, RequestContext};
use reqwest::StatusCode;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

const VERSION: &str = "2026-07-28";

const SERVER: &str = r#"
mocks:
  - id: ops
    match: { url: /mcp }
    serve:
      protocol: mcp
      behaviour: { validate: strict }
      mcp:
        server_name: ops
        server_version: "3.1.0"
        instructions: Be careful.
        tools:
          - name: status
            input_schema:
              type: object
              properties:
                region: { type: string, x-mcp-header: Region }
                limit: { type: integer, x-mcp-header: Limit }
            logs:
              - { level: debug, data: looking }
              - { level: warning, data: slow }
            result: "ok {{ args.region }}"
          - name: deploy
            input_schema: { type: object, properties: { target: { type: string } } }
            elicitation:
              message: "Deploy {{ args.target }}?"
              requested_schema: { type: object, properties: { approved: { type: boolean } } }
            sampling:
              messages: [{ role: user, content: { type: text, text: "Why {{ args.target }}?" } }]
            result: "{{ vars.elicitation.content.approved }}: {{ vars.sampling.content.text }}"
        resources:
          - { name: runbook, uri: "docs://runbook", text: Stay calm. }
"#;

struct Server {
    url: String,
    registry: MockRegistry,
    client: reqwest::Client,
}

async fn serve(yaml: &str) -> Server {
    let registry = MockRegistry::isolated();
    registry.load_yaml_str(yaml).await.unwrap();
    let matcher = MockMatcher::new(registry.clone());
    let app =
        axum::Router::new().fallback(axum::routing::any(move |req: axum::extract::Request| {
            let matcher = matcher.clone();
            async move { ferrimock::services::serve::handle_request(&matcher, req).await }
        }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    Server {
        url,
        registry,
        client: reqwest::Client::new(),
    }
}

/// A request as a conforming client writes it.
fn request(method: &str, mut params: Value) -> Value {
    let meta = params
        .as_object_mut()
        .unwrap()
        .entry("_meta")
        .or_insert_with(|| json!({}));
    meta["io.modelcontextprotocol/protocolVersion"] = json!(VERSION);
    if meta
        .get("io.modelcontextprotocol/clientCapabilities")
        .is_none()
    {
        meta["io.modelcontextprotocol/clientCapabilities"] =
            json!({ "elicitation": {}, "sampling": {} });
    }
    json!({ "jsonrpc": "2.0", "id": 7, "method": method, "params": params })
}

impl Server {
    fn post(&self, body: &Value) -> reqwest::RequestBuilder {
        let params = &body["params"];
        let mut req = self
            .client
            .post(&self.url)
            .header("accept", "application/json, text/event-stream")
            .header("mcp-protocol-version", VERSION)
            .header("mcp-method", body["method"].as_str().unwrap())
            .json(body);
        if let Some(name) = params["name"].as_str().or_else(|| params["uri"].as_str()) {
            req = req.header("mcp-name", name);
        }
        req
    }

    async fn call(&self, method: &str, params: Value) -> (StatusCode, Value) {
        reply(self.post(&request(method, params))).await
    }
}

async fn reply(req: reqwest::RequestBuilder) -> (StatusCode, Value) {
    let res = req.send().await.unwrap();
    assert!(res.headers().get("mcp-session-id").is_none());
    let status = res.status();
    (status, res.json().await.unwrap_or(Value::Null))
}

async fn events(res: reqwest::Response) -> Vec<Value> {
    let text = tokio::time::timeout(Duration::from_secs(5), res.text())
        .await
        .unwrap()
        .unwrap();
    SseFrameParser::default()
        .push(&text)
        .iter()
        .map(|frame| serde_json::from_str(&frame.data).unwrap())
        .collect()
}

#[tokio::test]
async fn a_server_says_what_it_speaks_without_a_handshake() {
    let server = serve(SERVER).await;
    let (status, body) = server.call("server/discover", json!({})).await;
    assert_eq!(status, 200);
    let result = &body["result"];
    assert_eq!(
        result["supportedVersions"],
        json!([VERSION, "2025-11-25", "2025-06-18", "2025-03-26"])
    );
    assert_eq!(result["instructions"], "Be careful.");
    assert_eq!(result["resultType"], "complete");
    assert_eq!(result["ttlMs"], 0);
    assert_eq!(
        result["_meta"]["io.modelcontextprotocol/serverInfo"],
        json!({ "name": "ops", "version": "3.1.0" })
    );

    let (_, tools) = server.call("tools/list", json!({})).await;
    assert_eq!(tools["result"]["tools"].as_array().unwrap().len(), 2);
    assert_eq!(tools["result"]["cacheScope"], "private");

    let (_, read) = server
        .call("resources/read", json!({ "uri": "docs://runbook" }))
        .await;
    assert_eq!(read["result"]["contents"][0]["text"], "Stay calm.");
    assert_eq!(read["result"]["ttlMs"], 0);
}

#[tokio::test]
async fn errors_carry_the_codes_and_statuses_of_the_revision() {
    let server = serve(SERVER).await;
    for gone in ["ping", "resources/subscribe", "logging/setLevel", "nope"] {
        let (status, body) = server.call(gone, json!({})).await;
        assert_eq!(
            (status.as_u16(), &body["error"]["code"]),
            (404, &json!(-32601)),
            "{gone}"
        );
    }
    let (_, body) = server
        .call("resources/read", json!({ "uri": "docs://none" }))
        .await;
    assert_eq!(body["error"]["code"], -32602);

    // Version and capabilities are required of every request.
    let mut body = request("tools/list", json!({}));
    body["params"]["_meta"]
        .as_object_mut()
        .unwrap()
        .remove("io.modelcontextprotocol/clientCapabilities");
    let (status, body) = reply(server.post(&body)).await;
    assert_eq!(
        (status.as_u16(), &body["error"]["code"]),
        (400, &json!(-32602))
    );

    let mut body = request("tools/list", json!({}));
    body["params"]["_meta"]["io.modelcontextprotocol/protocolVersion"] = json!("1900-01-01");
    let (status, body) = reply(server.post(&body)).await;
    assert_eq!(status, 400);
    assert_eq!(body["error"]["code"], -32022);
    assert_eq!(body["error"]["data"]["requested"], "1900-01-01");
    assert_eq!(body["error"]["data"]["supported"][0], VERSION);
}

#[tokio::test]
async fn headers_have_to_repeat_the_body() {
    let server = serve(SERVER).await;
    let call = |args: Value| request("tools/call", json!({ "name": "status", "arguments": args }));
    let bare = |body: &Value| server.client.post(&server.url).json(body);
    let eu = call(json!({ "region": "Köln", "limit": 42 }));
    let full = |region: &str, limit: &str| {
        server
            .post(&eu)
            .header("accept", "application/json")
            .header("mcp-param-region", region)
            .header("mcp-param-limit", limit)
    };

    let refused = [
        bare(&eu),
        bare(&eu).header("mcp-protocol-version", VERSION),
        bare(&eu)
            .header("mcp-protocol-version", VERSION)
            .header("mcp-method", "tools/list"),
        bare(&eu)
            .header("mcp-protocol-version", VERSION)
            .header("mcp-method", "tools/call")
            .header("mcp-name", "deploy"),
        server.post(&eu),
        full("eu", "42"),
        full("=?base64?S8O2bG4=?=", "41"),
    ];
    for (at, req) in refused.into_iter().enumerate() {
        let (status, body) = reply(req).await;
        assert_eq!(
            (status.as_u16(), &body["error"]["code"]),
            (400, &json!(-32020)),
            "{at}: {body}"
        );
    }

    let (status, body) = reply(full("=?base64?S8O2bG4=?=", "42.0")).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["result"]["content"][0]["text"], "ok Köln");
    // An argument that is absent or null has no header.
    let (status, _) = reply(server.post(&call(json!({ "region": null })))).await;
    assert_eq!(status, 200);
}

#[tokio::test]
async fn logs_are_sent_only_to_who_asked_for_them() {
    let server = serve(SERVER).await;
    let ask = |level: Option<&str>| {
        let mut body = request("tools/call", json!({ "name": "status", "arguments": {} }));
        if let Some(level) = level {
            body["params"]["_meta"]["io.modelcontextprotocol/logLevel"] = json!(level);
        }
        server.post(&body).send()
    };
    let quiet = ask(None).await.unwrap();
    assert_eq!(quiet.headers()["content-type"], "application/json");

    let warned = ask(Some("warning")).await.unwrap();
    assert_eq!(warned.headers()["x-accel-buffering"], "no");
    let warned = events(warned).await;
    assert_eq!(warned.len(), 2, "{warned:?}");
    assert_eq!(warned[0]["params"]["level"], "warning");
    assert_eq!(warned[1]["result"]["resultType"], "complete");

    assert_eq!(events(ask(Some("debug")).await.unwrap()).await.len(), 3);
    assert_eq!(ask(Some("loud")).await.unwrap().status(), 400);
}

#[tokio::test]
async fn a_tool_asks_and_the_client_comes_back() {
    let server = serve(SERVER).await;
    let deploy = |extra: Value| {
        let mut params = json!({ "name": "deploy", "arguments": { "target": "prod" } });
        params
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        params
    };
    let (status, first) = server.call("tools/call", deploy(json!({}))).await;
    assert_eq!(status, 200);
    let result = &first["result"];
    assert_eq!(result["resultType"], "input_required");
    assert!(result.get("ttlMs").is_none());
    let asked = &result["inputRequests"]["elicitation"];
    assert_eq!(asked["method"], "elicitation/create");
    assert_eq!(asked["params"]["message"], "Deploy prod?");
    assert_eq!(asked["params"]["mode"], "form");
    let state = result["requestState"].clone();

    let approved =
        json!({ "elicitation": { "action": "accept", "content": { "approved": true } } });
    let (_, second) = server
        .call(
            "tools/call",
            deploy(json!({ "requestState": state, "inputResponses": approved })),
        )
        .await;
    let asked = &second["result"]["inputRequests"]["sampling"];
    assert_eq!(
        asked["params"]["messages"][0]["content"]["text"],
        "Why prod?"
    );
    let next = second["result"]["requestState"].clone();
    assert_ne!(next, state);

    let because = json!({ "sampling": { "role": "assistant", "content": { "type": "text", "text": "because" } } });
    let answer = json!({ "requestState": next, "inputResponses": because });
    let (_, last) = server.call("tools/call", deploy(answer.clone())).await;
    assert_eq!(last["result"]["content"][0]["text"], "true: because");
    assert_eq!(last["result"]["resultType"], "complete");

    // A state is good for one retry of the request it was given to.
    let (_, again) = server.call("tools/call", deploy(answer)).await;
    assert_eq!(again["error"]["code"], -32602);

    let mut unable = request("tools/call", deploy(json!({})));
    unable["params"]["_meta"]["io.modelcontextprotocol/clientCapabilities"] = json!({});
    let (status, body) = reply(server.post(&unable)).await;
    assert_eq!(status, 400);
    assert_eq!(body["error"]["code"], -32021);
    assert_eq!(
        body["error"]["data"]["requiredCapabilities"],
        json!({ "elicitation": {} })
    );
}

#[tokio::test]
async fn templates_read_the_call_by_name() {
    let server = serve(
        r#"
mocks:
  - id: tool
    match: { url: /mcp, mcp: { tool: "deploy_*" } }
    response: { mcp: { text: "{{ mcp.tool }} {{ mcp.arguments.service }} {{ args.service }}" } }
  - id: logs
    match: { url: /mcp, mcp: { resource: "logs://{name}" } }
    response: { mcp: { text: "{{ mcp.uri }} {{ mcp.uri_params.name }}" } }
"#,
    )
    .await;
    let call = json!({ "name": "deploy_eu", "arguments": { "service": "api" } });
    let (_, tool) = server.call("tools/call", call).await;
    assert_eq!(tool["result"]["content"][0]["text"], "deploy_eu api api");
    let (_, read) = server
        .call("resources/read", json!({ "uri": "logs://db" }))
        .await;
    assert_eq!(read["result"]["contents"][0]["text"], "logs://db db");
}

/// The retry of a mock that answers once must not land on the mock below it.
#[tokio::test]
async fn a_retry_is_not_a_second_call() {
    let server = serve(&format!(
        "{SERVER}
  - id: once
    priority: 200
    times: 1
    match: {{ url: /mcp, mcp: {{ tool: status }} }}
    response:
      mcp:
        elicitation: {{ message: Sure? }}
        text: \"once {{{{ vars.elicitation.action }}}}\"
"
    ))
    .await;
    let status = |extra: Value| {
        let mut params = json!({ "name": "status", "arguments": {} });
        params
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        params
    };
    let (_, first) = server.call("tools/call", status(json!({}))).await;
    let retry = json!({
        "requestState": first["result"]["requestState"],
        "inputResponses": { "elicitation": { "action": "accept" } },
    });
    let (_, second) = server.call("tools/call", status(retry)).await;
    assert_eq!(
        second["result"]["content"][0]["text"], "once accept",
        "{second}"
    );
    server
        .registry
        .verify("once", Expected::Exactly(1))
        .unwrap();
    server
        .registry
        .verify("ops#tool:status", Expected::Exactly(0))
        .unwrap();
}

#[tokio::test]
async fn clients_with_a_handshake_are_served_beside() {
    let server = serve(SERVER).await;
    let send = |body: Value| {
        server
            .client
            .post(&server.url)
            .header("accept", "application/json, text/event-stream")
            .json(&body)
    };
    let hello = send(json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": { "protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": { "name": "t", "version": "1" } }
    }))
    .send()
    .await
    .unwrap();
    let session = hello.headers()["mcp-session-id"].clone();
    let hello: Value = hello.json().await.unwrap();
    assert_eq!(hello["result"]["protocolVersion"], "2025-11-25");
    let pong = send(json!({ "jsonrpc": "2.0", "id": 2, "method": "ping" }))
        .header("mcp-session-id", session)
        .header("mcp-protocol-version", "2025-11-25")
        .send()
        .await
        .unwrap();
    assert_eq!(pong.json::<Value>().await.unwrap()["result"], json!({}));
}

#[tokio::test]
async fn an_endpoint_can_be_a_mock_of_one_revision() {
    let pinned = |version: &str| {
        SERVER.replace(
            "server_name: ops",
            &format!("server_name: ops\n        protocol_version: \"{version}\""),
        )
    };
    let initialize = json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": { "protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": { "name": "t", "version": "1" } }
    });

    let modern = serve(&pinned(VERSION)).await;
    let (status, body) = reply(modern.client.post(&modern.url).json(&initialize)).await;
    assert_eq!(status, 400);
    assert_eq!(body["error"]["data"]["supported"], json!([VERSION]));
    let get = modern.client.get(&modern.url).send().await.unwrap();
    assert_eq!(get.status(), 405);

    // A client has to recognise the older server by an answer that is not one
    // of the newer revision's errors.
    let older = serve(&pinned("2025-11-25")).await;
    let (status, body) = older.call("server/discover", json!({})).await;
    assert_eq!(status, 400);
    assert_eq!(body["error"]["code"], -32600);
    let hello = older.client.post(&older.url).json(&initialize).send().await;
    assert_eq!(hello.unwrap().status(), 200);
}

#[tokio::test]
async fn a_subscription_says_when_the_tools_change() {
    let server = serve(SERVER).await;
    let mut listening = server
        .post(&request(
            "subscriptions/listen",
            json!({ "notifications": { "toolsListChanged": true, "resourceSubscriptions": ["docs://runbook"] } }),
        ))
        .send()
        .await
        .unwrap();
    let mut parser = SseFrameParser::default();
    let mut next = async || {
        loop {
            let chunk = tokio::time::timeout(Duration::from_secs(5), listening.chunk())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            if let Some(frame) = parser.push(std::str::from_utf8(&chunk).unwrap()).pop()
                && let Ok(message) = serde_json::from_str::<Value>(&frame.data)
            {
                return message;
            }
        }
    };
    let id = &json!({ "io.modelcontextprotocol/subscriptionId": 7 });
    let ack = next().await;
    assert_eq!(ack["method"], "notifications/subscriptions/acknowledged");
    assert_eq!(
        ack["params"]["notifications"],
        json!({ "toolsListChanged": true })
    );
    assert_eq!(&ack["params"]["_meta"], id);

    server
        .registry
        .load_yaml_str("mocks: [{ id: new, match: { url: /mcp, mcp: { tool: rollback } }, response: { mcp: { text: done } } }]")
        .await
        .unwrap();
    let changed = next().await;
    assert_eq!(changed["method"], "notifications/tools/list_changed");
    assert_eq!(&changed["params"]["_meta"], id);
}

#[tokio::test]
async fn stdio_has_no_headers_and_closes_with_its_subscriptions() {
    let registry = MockRegistry::isolated();
    registry.load_yaml_str(SERVER).await.unwrap();
    let (client, transport) = tokio::io::duplex(1 << 16);
    let (from_client, to_client) = tokio::io::split(transport);
    let served = tokio::spawn(serve_stdio(
        MockMatcher::new(registry),
        BufReader::new(from_client),
        to_client,
        StdioServeOptions::default(),
    ));
    let (read, mut write) = tokio::io::split(client);
    let mut lines = BufReader::new(read).lines();
    let mut ask = async |body: Value| {
        write
            .write_all(format!("{body}\n").as_bytes())
            .await
            .unwrap();
        let line = tokio::time::timeout(Duration::from_secs(5), lines.next_line());
        serde_json::from_str::<Value>(&line.await.unwrap().unwrap().unwrap()).unwrap()
    };

    let found = ask(request("server/discover", json!({}))).await;
    assert_eq!(found["result"]["supportedVersions"][0], VERSION);
    let called = ask(request(
        "tools/call",
        json!({ "name": "status", "arguments": { "region": "eu" } }),
    ))
    .await;
    assert_eq!(called["result"]["content"][0]["text"], "ok eu");
    let listening = ask(request(
        "subscriptions/listen",
        json!({ "notifications": { "toolsListChanged": true } }),
    ))
    .await;
    assert_eq!(
        listening["method"],
        "notifications/subscriptions/acknowledged"
    );

    write.shutdown().await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), served)
        .await
        .expect("an open subscription does not keep the server alive")
        .unwrap()
        .unwrap();
}

#[cfg(feature = "upstream-relay")]
#[tokio::test]
async fn introspection_reads_either_kind_of_server() {
    use ferrimock::mcp::introspect::{IntrospectOptions, introspect_server};
    for (pin, expected) in [
        ("", None),
        (VERSION, Some(VERSION)),
        ("2025-06-18", Some("2025-11-25")),
    ] {
        let yaml = match pin {
            "" => SERVER.to_string(),
            pin => SERVER.replace(
                "server_name: ops",
                &format!("server_name: ops\n        protocol_version: \"{pin}\""),
            ),
        };
        let server = serve(&yaml).await;
        let found = introspect_server(&IntrospectOptions::new(server.url.clone()))
            .await
            .unwrap();
        assert_eq!(found.protocol_version.as_deref(), expected, "{pin}");
        assert_eq!(found.server_name.as_deref(), Some("ops"), "{pin}");
        assert_eq!(found.instructions.as_deref(), Some("Be careful."), "{pin}");
        assert_eq!((found.tools.len(), found.resources.len()), (2, 1), "{pin}");
    }
}

#[tokio::test]
async fn a_handler_in_code_answers_both() {
    let handler = speaking_both_plain(std::sync::Arc::new(|_| {
        Box::pin(async {
            Ok(DynamicResponse {
                body: json!({ "jsonrpc": "2.0", "id": 7, "result": { "content": [] } })
                    .to_string()
                    .into(),
                ..DynamicResponse::default()
            })
        })
    }));
    let mut ctx = RequestContext::new();
    ctx.body_json = Some(request("tools/call", json!({ "name": "x" })));
    let refused = handler(ctx.clone()).await.unwrap();
    assert_eq!(refused.status.unwrap(), 400);
    for (name, value) in [
        ("mcp-protocol-version", VERSION),
        ("mcp-method", "tools/call"),
        ("mcp-name", "x"),
    ] {
        ctx.headers.insert(name.to_string(), value.to_string());
    }
    let answer: Value = serde_json::from_slice(&handler(ctx.clone()).await.unwrap().body).unwrap();
    assert_eq!(answer["result"]["resultType"], "complete");

    ctx.headers.clear();
    ctx.body_json = Some(
        json!({ "jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": { "name": "x" } }),
    );
    let answer: Value = serde_json::from_slice(&handler(ctx).await.unwrap().body).unwrap();
    assert_eq!(answer["result"], json!({ "content": [] }));
}
