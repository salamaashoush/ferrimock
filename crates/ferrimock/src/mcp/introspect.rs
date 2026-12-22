//! Live MCP Streamable HTTP server introspection.
//!
//! Connects to a running MCP server over Streamable HTTP and lists what it has.
//! It asks `server/discover` first; a server that does not know it gets the
//! `initialize` -> `notifications/initialized` -> paginated `tools/list`,
//! `resources/list`, `resources/templates/list`, `prompts/list` -> `DELETE`
//! session teardown sequence, and returns a normalized [`McpManifest`].
//!
//! Handles both buffered `application/json` and `text/event-stream` (SSE)
//! responses emitted by real MCP servers.

use std::time::Duration;

use rustc_hash::FxHashSet;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::mcp::manifest::McpManifest;
use crate::mcp::modern::{META_SERVER_INFO, request_headers, stamp};
use crate::mcp::protocol::{
    ERR_METHOD_NOT_FOUND, McpPromptDef, McpResourceDef, McpResourceTemplateDef, McpToolDef,
    id_to_key,
};
use crate::mcp::{DEFAULT_PROTOCOL_VERSION, MODERN_PROTOCOL_VERSION};
use crate::streaming::SseFrameParser;

const MAX_PAGINATION_PAGES: usize = 256;

/// Configuration options for [`introspect_server`].
#[derive(Debug, Clone)]
pub struct IntrospectOptions {
    /// Full HTTP(S) URL of the target MCP Streamable HTTP endpoint (e.g. `http://localhost:3006/mcp`).
    pub url: String,
    /// Optional OAuth 2.1 / API Bearer token sent in `Authorization: Bearer <token>`.
    pub bearer_token: Option<String>,
    /// Extra HTTP request headers (`(name, value)` pairs).
    pub headers: Vec<(String, String)>,
    /// Newest MCP version to ask for (default `"2026-07-28"`). A server that does
    /// not speak it is asked with `initialize`.
    pub protocol_version: String,
    /// Per-request HTTP timeout (default 30s).
    pub timeout: Duration,
}

impl IntrospectOptions {
    /// Create introspection options targeting `url` with default protocol version and timeout.
    #[must_use]
    pub fn new(url: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            bearer_token: None,
            headers: Vec::new(),
            protocol_version: MODERN_PROTOCOL_VERSION.to_string(),
            timeout: Duration::from_secs(30),
        }
    }
}

/// Introspect a live MCP Streamable HTTP server and build a complete [`McpManifest`].
pub async fn introspect_server(opts: &IntrospectOptions) -> crate::Result<McpManifest> {
    let client = reqwest::Client::builder()
        .timeout(opts.timeout)
        .build()
        .map_err(|e| crate::mp_err!("Failed to build HTTP client for MCP introspection: {e}"))?;

    let mut next_id: u64 = 1;
    let mut handshake = opts.protocol_version.as_str();
    if handshake == MODERN_PROTOCOL_VERSION {
        if let Some(found) = discover(&client, opts, &mut next_id).await? {
            return Ok(found);
        }
        handshake = DEFAULT_PROTOCOL_VERSION;
    }
    let init_id = next_id;
    next_id += 1;

    // 1. `initialize` handshake
    let init_req = json!({
        "jsonrpc": "2.0",
        "id": init_id,
        "method": "initialize",
        "params": {
            "protocolVersion": handshake,
            "capabilities": {},
            "clientInfo": {
                "name": "ferrimock-introspect",
                "version": env!("CARGO_PKG_VERSION"),
            }
        }
    });

    let init_reply = send_rpc_post(
        &client,
        opts,
        None,
        handshake,
        &init_req,
        Some(&json!(init_id)),
    )
    .await?;

    let session_id = init_reply.session_id;
    let init_payload = init_reply
        .rpc_payload
        .ok_or_else(|| crate::mp_err!("MCP server returned empty body for initialize request"))?;

    if let Some(err) = init_payload.get("error") {
        return Err(crate::mp_err!("MCP initialize failed: {err}"));
    }

    let init_result = init_payload
        .get("result")
        .ok_or_else(|| crate::mp_err!("MCP initialize response missing 'result' object"))?;

    let negotiated_version = init_result
        .get("protocolVersion")
        .and_then(Value::as_str)
        .or(init_reply.protocol_version.as_deref())
        .unwrap_or(handshake)
        .to_string();

    let server_info = init_result.get("serverInfo").and_then(Value::as_object);
    let server_name = server_info
        .and_then(|si| si.get("name"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let server_version = server_info
        .and_then(|si| si.get("version"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let instructions = init_result
        .get("instructions")
        .and_then(Value::as_str)
        .map(str::to_string);

    // 2. `notifications/initialized`
    let initialized_notif = json!({
        "jsonrpc": "2.0",
        "method": "notifications/initialized",
    });
    let _ = send_rpc_post(
        &client,
        opts,
        session_id.as_deref(),
        &negotiated_version,
        &initialized_notif,
        None,
    )
    .await?;

    // 3. Paginated capability discovery
    let tools: Vec<McpToolDef> = fetch_paginated(
        &client,
        opts,
        session_id.as_deref(),
        &negotiated_version,
        "tools/list",
        "tools",
        &mut next_id,
    )
    .await?;

    let resources: Vec<McpResourceDef> = fetch_paginated(
        &client,
        opts,
        session_id.as_deref(),
        &negotiated_version,
        "resources/list",
        "resources",
        &mut next_id,
    )
    .await?;

    let resource_templates: Vec<McpResourceTemplateDef> = fetch_paginated(
        &client,
        opts,
        session_id.as_deref(),
        &negotiated_version,
        "resources/templates/list",
        "resourceTemplates",
        &mut next_id,
    )
    .await?;

    let prompts: Vec<McpPromptDef> = fetch_paginated(
        &client,
        opts,
        session_id.as_deref(),
        &negotiated_version,
        "prompts/list",
        "prompts",
        &mut next_id,
    )
    .await?;

    // 4. Graceful session teardown (`DELETE`) — best effort
    if let Some(ref sid) = session_id {
        let mut del_req = client
            .delete(&opts.url)
            .header("mcp-session-id", sid)
            .header("mcp-protocol-version", &negotiated_version);
        if let Some(ref token) = opts.bearer_token {
            del_req = del_req.bearer_auth(token);
        }
        for (k, v) in &opts.headers {
            del_req = del_req.header(k.as_str(), v.as_str());
        }
        let _ = del_req.send().await;
    }

    Ok(McpManifest {
        server_name,
        server_version,
        protocol_version: Some(negotiated_version),
        instructions,
        tools,
        resources,
        resource_templates,
        prompts,
    })
}

/// The manifest of a server that speaks `2026-07-28`, or `None` for one that
/// has to be asked with `initialize`.
async fn discover(
    client: &reqwest::Client,
    opts: &IntrospectOptions,
    next_id: &mut u64,
) -> crate::Result<Option<McpManifest>> {
    const VERSION: &str = MODERN_PROTOCOL_VERSION;
    let id = *next_id;
    *next_id += 1;
    let mut params = json!({});
    stamp(&mut params, "ferrimock-introspect");
    let request = json!({
        "jsonrpc": "2.0", "id": id, "method": "server/discover", "params": params,
    });
    // An older server may answer anything at all, or nothing that parses.
    let Ok(reply) = send_rpc_post(client, opts, None, VERSION, &request, Some(&json!(id))).await
    else {
        return Ok(None);
    };
    let Some(result) = reply.rpc_payload.as_ref().and_then(|rpc| rpc.get("result")) else {
        return Ok(None);
    };
    let Some(versions) = result.get("supportedVersions").and_then(Value::as_array) else {
        return Ok(None);
    };
    if !versions.iter().any(|v| v == VERSION) {
        return Ok(None);
    }
    let text = |value: Option<&Value>| value.and_then(Value::as_str).map(str::to_string);
    let info = result.get("_meta").and_then(|m| m.get(META_SERVER_INFO));
    Ok(Some(McpManifest {
        server_name: text(info.and_then(|i| i.get("name"))),
        server_version: text(info.and_then(|i| i.get("version"))),
        // A server that speaks earlier versions too is mocked with both.
        protocol_version: (versions.len() == 1).then(|| VERSION.to_string()),
        instructions: text(result.get("instructions")),
        tools: fetch_paginated(client, opts, None, VERSION, "tools/list", "tools", next_id).await?,
        resources: fetch_paginated(
            client,
            opts,
            None,
            VERSION,
            "resources/list",
            "resources",
            next_id,
        )
        .await?,
        resource_templates: fetch_paginated(
            client,
            opts,
            None,
            VERSION,
            "resources/templates/list",
            "resourceTemplates",
            next_id,
        )
        .await?,
        prompts: fetch_paginated(
            client,
            opts,
            None,
            VERSION,
            "prompts/list",
            "prompts",
            next_id,
        )
        .await?,
    }))
}

struct RpcHttpReply {
    session_id: Option<String>,
    protocol_version: Option<String>,
    rpc_payload: Option<Value>,
}

async fn send_rpc_post(
    client: &reqwest::Client,
    opts: &IntrospectOptions,
    session_id: Option<&str>,
    protocol_version: &str,
    payload: &Value,
    expected_id: Option<&Value>,
) -> crate::Result<RpcHttpReply> {
    let mut req = client
        .post(&opts.url)
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .header("mcp-protocol-version", protocol_version);

    let stateless = protocol_version == MODERN_PROTOCOL_VERSION;
    if stateless {
        for (name, value) in request_headers(payload, None) {
            req = req.header(name, value);
        }
    }
    if let Some(sid) = session_id {
        req = req.header("mcp-session-id", sid);
    }
    if let Some(ref token) = opts.bearer_token {
        req = req.bearer_auth(token);
    }
    for (k, v) in &opts.headers {
        req = req.header(k.as_str(), v.as_str());
    }

    let resp =
        req.json(payload).send().await.map_err(|e| {
            crate::mp_err!("HTTP request to MCP endpoint '{}' failed: {e}", opts.url)
        })?;

    let status = resp.status();
    let resp_sid = resp
        .headers()
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let resp_proto = resp
        .headers()
        .get("mcp-protocol-version")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let content_type = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();

    let body_text = resp
        .text()
        .await
        .map_err(|e| crate::mp_err!("Failed to read MCP response body: {e}"))?;

    if stateless
        && let Ok(rpc) = serde_json::from_str::<Value>(&body_text)
        && rpc.get("error").is_some()
    {
        return Ok(RpcHttpReply {
            session_id: None,
            protocol_version: None,
            rpc_payload: Some(rpc),
        });
    }
    if !status.is_success() {
        let snippet: String = body_text.chars().take(256).collect();
        return Err(crate::mp_err!(
            "MCP server '{}' returned HTTP {}: {}",
            opts.url,
            status.as_u16(),
            snippet
        ));
    }

    let trimmed = body_text.trim();
    if status == reqwest::StatusCode::ACCEPTED
        || status == reqwest::StatusCode::NO_CONTENT
        || trimmed.is_empty()
    {
        return Ok(RpcHttpReply {
            session_id: resp_sid,
            protocol_version: resp_proto,
            rpc_payload: None,
        });
    }

    let rpc_payload = if content_type.contains("text/event-stream") {
        parse_sse_rpc_response(&body_text, expected_id)?
    } else {
        let parsed: Value = serde_json::from_str(trimmed)
            .map_err(|e| crate::mp_err!("Invalid JSON-RPC response from MCP server: {e}"))?;
        Some(parsed)
    };

    Ok(RpcHttpReply {
        session_id: resp_sid,
        protocol_version: resp_proto,
        rpc_payload,
    })
}

fn parse_sse_rpc_response(
    sse_body: &str,
    expected_id: Option<&Value>,
) -> crate::Result<Option<Value>> {
    let mut parser = SseFrameParser::default();
    let mut frames = parser.push(sse_body);
    // Flush any final frame lacking a trailing blank line.
    frames.extend(parser.push("\n\n"));

    let expected_key = expected_id.map(id_to_key);
    let mut fallback_response: Option<Value> = None;

    for frame in frames {
        let data = frame.data.trim();
        if data.is_empty() {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(data) else {
            continue;
        };
        let has_result_or_error = val.get("result").is_some() || val.get("error").is_some();
        if !has_result_or_error {
            continue;
        }
        if let Some(ref want_key) = expected_key
            && let Some(got_id) = val.get("id")
            && id_to_key(got_id) == *want_key
        {
            return Ok(Some(val));
        }
        fallback_response = Some(val);
    }

    if fallback_response.is_some() || expected_id.is_none() {
        Ok(fallback_response)
    } else {
        Err(crate::mp_err!(
            "MCP SSE response stream did not contain a JSON-RPC result or error frame"
        ))
    }
}

async fn fetch_paginated<T: DeserializeOwned>(
    client: &reqwest::Client,
    opts: &IntrospectOptions,
    session_id: Option<&str>,
    protocol_version: &str,
    method: &str,
    list_key: &str,
    next_id: &mut u64,
) -> crate::Result<Vec<T>> {
    let mut items = Vec::new();
    let mut cursor: Option<String> = None;
    let mut seen_cursors = FxHashSet::default();

    for _ in 0..MAX_PAGINATION_PAGES {
        let req_id = *next_id;
        *next_id += 1;

        let mut params = match &cursor {
            Some(c) => json!({ "cursor": c }),
            None => json!({}),
        };
        if protocol_version == MODERN_PROTOCOL_VERSION {
            stamp(&mut params, "ferrimock-introspect");
        }
        let payload = json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "method": method,
            "params": params,
        });

        let reply = send_rpc_post(
            client,
            opts,
            session_id,
            protocol_version,
            &payload,
            Some(&json!(req_id)),
        )
        .await?;

        let Some(rpc) = reply.rpc_payload else {
            break;
        };

        if let Some(err) = rpc.get("error") {
            let code = err.get("code").and_then(Value::as_i64);
            // Tolerate servers that do not implement optional capability list methods.
            if code == Some(ERR_METHOD_NOT_FOUND) {
                return Ok(items);
            }
            return Err(crate::mp_err!("MCP {method} returned error: {err}"));
        }

        let Some(result) = rpc.get("result") else {
            break;
        };

        if let Some(arr) = result.get(list_key).and_then(Value::as_array) {
            for entry in arr {
                let parsed: T = serde_json::from_value(entry.clone()).map_err(|e| {
                    crate::mp_err!("Failed to parse MCP {method} entry in '{list_key}': {e}")
                })?;
                items.push(parsed);
            }
        }

        let next_cursor = result
            .get("nextCursor")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        match next_cursor {
            Some(nc) if seen_cursors.insert(nc.clone()) => {
                cursor = Some(nc);
            }
            _ => break,
        }
    }

    Ok(items)
}
