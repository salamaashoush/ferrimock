//! Transport-agnostic MCP JSON-RPC 2.0 dispatcher.
//!
//! Handles lifecycle methods (`initialize`, `ping`, `notifications/*`,
//! `tools/list`, `resources/list`, `resources/templates/list`,
//! `resources/subscribe`, `resources/unsubscribe`, `prompts/list`, `tasks/*`)
//! and renders declarative [`McpResponseConfig`] payloads uniformly for both
//! Streamable HTTP and future `stdio` transports.

use std::sync::Arc;

use rustc_hash::FxHashMap;
use serde_json::{Value, json};

use crate::ai::cadence::{render_json_templates, render_template_str};
use crate::config::mcp::McpResponseConfig;
use crate::mcp::protocol::{
    ERR_INVALID_PARAMS, ERR_METHOD_NOT_FOUND, ERR_RESOURCE_NOT_FOUND, json_rpc_error,
    json_rpc_result, paginate,
};
use crate::mcp::session::{McpSession, McpSessionStore};
use crate::mcp::{DEFAULT_PROTOCOL_VERSION, SUPPORTED_PROTOCOL_VERSIONS};
use crate::types::RequestContext;

/// Outcome of dispatching a single MCP lifecycle JSON-RPC request.
#[derive(Debug)]
pub struct LifecycleDispatchReply {
    /// Complete JSON-RPC 2.0 payload (`result` or `error`).
    pub rpc_payload: Value,
    /// Extra protocol headers to attach on HTTP (`Mcp-Session-Id`, `MCP-Protocol-Version`).
    pub headers: FxHashMap<String, String>,
}

/// Transport-agnostic MCP dispatcher backed by [`McpSessionStore`].
#[derive(Clone)]
pub struct McpDispatcher {
    sessions: Arc<McpSessionStore>,
    mcp_path: String,
}

impl McpDispatcher {
    #[must_use]
    pub fn new(sessions: Arc<McpSessionStore>, mcp_path: String) -> Self {
        Self { sessions, mcp_path }
    }

    #[must_use]
    pub fn sessions(&self) -> &Arc<McpSessionStore> {
        &self.sessions
    }

    #[must_use]
    pub fn mcp_path(&self) -> &str {
        &self.mcp_path
    }

    /// Handle `initialize`: negotiate protocol version, create a session (if enabled),
    /// and return `serverInfo` + `capabilities`.
    #[must_use]
    pub fn handle_initialize(
        &self,
        host: Option<&str>,
        req_id: &Value,
        params: &Value,
    ) -> LifecycleDispatchReply {
        let policy = self.sessions.policy_for(host, &self.mcp_path);
        let requested = params
            .get("protocolVersion")
            .and_then(Value::as_str)
            .unwrap_or(DEFAULT_PROTOCOL_VERSION);

        let negotiated = if SUPPORTED_PROTOCOL_VERSIONS.contains(&requested) {
            requested.to_string()
        } else {
            policy
                .protocol_version
                .clone()
                .unwrap_or_else(|| DEFAULT_PROTOCOL_VERSION.to_string())
        };

        let mut headers = FxHashMap::default();
        headers.insert("mcp-protocol-version".to_string(), negotiated.clone());

        if policy.sessions.enabled {
            let session = self
                .sessions
                .create_session(host, &self.mcp_path, negotiated.clone());
            headers.insert("mcp-session-id".to_string(), session.id.clone());
        }

        let mut result = serde_json::Map::new();
        result.insert("protocolVersion".to_string(), json!(negotiated));
        result.insert(
            "capabilities".to_string(),
            json!({
                "tools": { "listChanged": true },
                "resources": { "subscribe": true, "listChanged": true },
                "prompts": { "listChanged": true },
                "logging": {},
                "tasks": {
                    "list": {},
                    "cancel": {},
                },
            }),
        );
        result.insert(
            "serverInfo".to_string(),
            json!({
                "name": policy.server_name,
                "version": policy.server_version,
            }),
        );
        if let Some(ref instructions) = policy.instructions {
            result.insert("instructions".to_string(), json!(instructions));
        }

        LifecycleDispatchReply {
            rpc_payload: json_rpc_result(req_id, &Value::Object(result)),
            headers,
        }
    }

    /// Dispatch a post-initialization JSON-RPC lifecycle request.
    #[must_use]
    pub fn handle_method(
        &self,
        host: Option<&str>,
        session: Option<&Arc<McpSession>>,
        req_id: &Value,
        method: &str,
        params: &Value,
    ) -> Value {
        let policy = self.sessions.policy_for(host, &self.mcp_path);
        let cursor = params.get("cursor").and_then(Value::as_str);

        match method {
            "ping" => json_rpc_result(req_id, &json!({})),

            "tools/list" => {
                let tools = self.sessions.merged_tools(host, &self.mcp_path);
                match paginate(&tools, cursor, policy.page_size) {
                    Ok((page, next_cursor)) => {
                        let mut res = serde_json::Map::new();
                        res.insert(
                            "tools".to_string(),
                            serde_json::to_value(page).unwrap_or_else(|_| json!([])),
                        );
                        if let Some(next) = next_cursor {
                            res.insert("nextCursor".to_string(), json!(next));
                        }
                        json_rpc_result(req_id, &Value::Object(res))
                    }
                    Err(msg) => json_rpc_error(req_id, ERR_INVALID_PARAMS, msg, None),
                }
            }

            "resources/list" => {
                let resources = self.sessions.merged_resources(host, &self.mcp_path);
                match paginate(&resources, cursor, policy.page_size) {
                    Ok((page, next_cursor)) => {
                        let mut res = serde_json::Map::new();
                        res.insert(
                            "resources".to_string(),
                            serde_json::to_value(page).unwrap_or_else(|_| json!([])),
                        );
                        if let Some(next) = next_cursor {
                            res.insert("nextCursor".to_string(), json!(next));
                        }
                        json_rpc_result(req_id, &Value::Object(res))
                    }
                    Err(msg) => json_rpc_error(req_id, ERR_INVALID_PARAMS, msg, None),
                }
            }

            "resources/templates/list" => {
                let templates = self
                    .sessions
                    .merged_resource_templates(host, &self.mcp_path);
                match paginate(&templates, cursor, policy.page_size) {
                    Ok((page, next_cursor)) => {
                        let mut res = serde_json::Map::new();
                        res.insert(
                            "resourceTemplates".to_string(),
                            serde_json::to_value(page).unwrap_or_else(|_| json!([])),
                        );
                        if let Some(next) = next_cursor {
                            res.insert("nextCursor".to_string(), json!(next));
                        }
                        json_rpc_result(req_id, &Value::Object(res))
                    }
                    Err(msg) => json_rpc_error(req_id, ERR_INVALID_PARAMS, msg, None),
                }
            }

            "resources/subscribe" => {
                let uri = params.get("uri").and_then(Value::as_str).unwrap_or("");
                if let Some(sess) = session
                    && !uri.is_empty()
                {
                    sess.subscriptions.insert(uri.to_string(), ());
                }
                json_rpc_result(req_id, &json!({}))
            }

            "resources/unsubscribe" => {
                let uri = params.get("uri").and_then(Value::as_str).unwrap_or("");
                if let Some(sess) = session {
                    let _ = sess.subscriptions.remove(uri);
                }
                json_rpc_result(req_id, &json!({}))
            }

            "prompts/list" => {
                let prompts = self.sessions.merged_prompts(host, &self.mcp_path);
                match paginate(&prompts, cursor, policy.page_size) {
                    Ok((page, next_cursor)) => {
                        let mut res = serde_json::Map::new();
                        res.insert(
                            "prompts".to_string(),
                            serde_json::to_value(page).unwrap_or_else(|_| json!([])),
                        );
                        if let Some(next) = next_cursor {
                            res.insert("nextCursor".to_string(), json!(next));
                        }
                        json_rpc_result(req_id, &Value::Object(res))
                    }
                    Err(msg) => json_rpc_error(req_id, ERR_INVALID_PARAMS, msg, None),
                }
            }

            "tasks/list" => {
                let tasks = session.map_or_else(Vec::new, |s| s.tasks.list());
                match paginate(&tasks, cursor, policy.page_size) {
                    Ok((page, next_cursor)) => {
                        let mut res = serde_json::Map::new();
                        res.insert(
                            "tasks".to_string(),
                            serde_json::to_value(page).unwrap_or_else(|_| json!([])),
                        );
                        if let Some(next) = next_cursor {
                            res.insert("nextCursor".to_string(), json!(next));
                        }
                        json_rpc_result(req_id, &Value::Object(res))
                    }
                    Err(msg) => json_rpc_error(req_id, ERR_INVALID_PARAMS, msg, None),
                }
            }

            "tasks/get" => {
                let task_id = params.get("taskId").and_then(Value::as_str).unwrap_or("");
                match session.and_then(|s| s.tasks.get(task_id)) {
                    Some(task) => json_rpc_result(
                        req_id,
                        &serde_json::to_value(task).unwrap_or_else(|_| json!({})),
                    ),
                    None => json_rpc_error(
                        req_id,
                        ERR_INVALID_PARAMS,
                        format!("Unknown task: {task_id}"),
                        None,
                    ),
                }
            }

            "tasks/result" => {
                let task_id = params.get("taskId").and_then(Value::as_str).unwrap_or("");
                match session.and_then(|s| s.tasks.get(task_id)) {
                    Some(task) => {
                        let val = task.result.unwrap_or_else(|| json!({}));
                        json_rpc_result(req_id, &val)
                    }
                    None => json_rpc_error(
                        req_id,
                        ERR_INVALID_PARAMS,
                        format!("Unknown task: {task_id}"),
                        None,
                    ),
                }
            }

            "tasks/cancel" => {
                let task_id = params.get("taskId").and_then(Value::as_str).unwrap_or("");
                match session.map(|s| s.tasks.cancel(task_id)) {
                    Some(Ok(task)) => json_rpc_result(
                        req_id,
                        &serde_json::to_value(task).unwrap_or_else(|_| json!({})),
                    ),
                    Some(Err(crate::mcp::session::McpTaskCancelError::AlreadyTerminal(status))) => {
                        json_rpc_error(
                            req_id,
                            ERR_INVALID_PARAMS,
                            format!(
                                "Task '{task_id}' is already in terminal state '{status:?}' and cannot be cancelled"
                            ),
                            Some(json!({ "taskId": task_id, "status": status })),
                        )
                    }
                    Some(Err(crate::mcp::session::McpTaskCancelError::NotFound)) | None => {
                        json_rpc_error(
                            req_id,
                            ERR_INVALID_PARAMS,
                            format!("Unknown task: {task_id}"),
                            None,
                        )
                    }
                }
            }

            // Fallback when no capability mock matched `tools/call`, `resources/read`, `prompts/get`
            "tools/call" => {
                let name = params.get("name").and_then(Value::as_str).unwrap_or("");
                json_rpc_error(
                    req_id,
                    ERR_INVALID_PARAMS,
                    format!("Unknown tool: {name}"),
                    None,
                )
            }
            "resources/read" => {
                let uri = params.get("uri").and_then(Value::as_str).unwrap_or("");
                json_rpc_error(
                    req_id,
                    ERR_RESOURCE_NOT_FOUND,
                    format!("Resource not found: {uri}"),
                    Some(json!({ "uri": uri })),
                )
            }
            "prompts/get" => {
                let name = params.get("name").and_then(Value::as_str).unwrap_or("");
                json_rpc_error(
                    req_id,
                    ERR_INVALID_PARAMS,
                    format!("Unknown prompt: {name}"),
                    None,
                )
            }

            other => json_rpc_error(
                req_id,
                ERR_METHOD_NOT_FOUND,
                format!("Method not found: {other}"),
                None,
            ),
        }
    }
}

/// Render an [`McpResponseConfig`] into a complete JSON-RPC 2.0 response payload
/// (`result` or `error`) according to the invoked MCP method.
#[must_use]
pub fn render_mcp_rpc_response(
    req_id: &Value,
    method: &str,
    params: &Value,
    resp: &McpResponseConfig,
    ctx: &RequestContext,
) -> Value {
    if let Some(ref err) = resp.error {
        let message = render_template_str(&err.message, ctx);
        let data = err.data.as_ref().map(|d| render_json_templates(d, ctx));
        return json_rpc_error(req_id, err.code, message, data);
    }

    if let Some(ref raw) = resp.raw_result {
        let rendered = render_json_templates(raw, ctx);
        return json_rpc_result(req_id, &rendered);
    }

    let result = match method {
        "resources/read" => render_resource_read_result(params, resp, ctx),
        "prompts/get" => render_prompt_get_result(resp, ctx),
        _ => render_tool_call_result(params, resp, ctx),
    };
    json_rpc_result(req_id, &result)
}

fn render_tool_call_result(
    params: &Value,
    resp: &McpResponseConfig,
    ctx: &RequestContext,
) -> Value {
    let tool_name = params
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("tool");

    let content = if let Some(ref blocks) = resp.content {
        blocks
            .iter()
            .map(|b| render_json_templates(b, ctx))
            .collect()
    } else if let Some(ref text) = resp.text {
        vec![json!({
            "type": "text",
            "text": render_template_str(text, ctx),
        })]
    } else if let Some(ref structured) = resp.structured_content {
        let rendered = render_json_templates(structured, ctx);
        vec![json!({
            "type": "text",
            "text": rendered.to_string(),
        })]
    } else {
        vec![json!({
            "type": "text",
            "text": format!("Executed tool {tool_name}"),
        })]
    };

    let mut out = serde_json::Map::new();
    out.insert("content".to_string(), Value::Array(content));
    if let Some(ref structured) = resp.structured_content {
        out.insert(
            "structuredContent".to_string(),
            render_json_templates(structured, ctx),
        );
    }
    if resp.is_error {
        out.insert("isError".to_string(), json!(true));
    }
    Value::Object(out)
}

fn render_resource_read_result(
    params: &Value,
    resp: &McpResponseConfig,
    ctx: &RequestContext,
) -> Value {
    let uri = resp
        .uri
        .as_deref()
        .map(|u| render_template_str(u, ctx))
        .or_else(|| {
            params
                .get("uri")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_default();

    let mut item = serde_json::Map::new();
    item.insert("uri".to_string(), json!(uri));
    if let Some(ref mime) = resp.mime_type {
        item.insert("mimeType".to_string(), json!(mime));
    }
    if let Some(ref text) = resp.resource_text {
        item.insert("text".to_string(), json!(render_template_str(text, ctx)));
    } else if let Some(ref text) = resp.text {
        item.insert("text".to_string(), json!(render_template_str(text, ctx)));
    }
    if let Some(ref blob) = resp.resource_blob {
        item.insert("blob".to_string(), json!(blob));
    }
    json!({ "contents": [Value::Object(item)] })
}

fn render_prompt_get_result(resp: &McpResponseConfig, ctx: &RequestContext) -> Value {
    let messages: Vec<Value> = resp
        .messages
        .as_ref()
        .map(|msgs| msgs.iter().map(|m| render_json_templates(m, ctx)).collect())
        .or_else(|| {
            resp.text.as_ref().map(|t| {
                vec![json!({
                    "role": "user",
                    "content": {
                        "type": "text",
                        "text": render_template_str(t, ctx),
                    }
                })]
            })
        })
        .unwrap_or_default();

    let mut res = serde_json::Map::new();
    if let Some(ref desc) = resp.description {
        res.insert(
            "description".to_string(),
            json!(render_template_str(desc, ctx)),
        );
    }
    res.insert("messages".to_string(), Value::Array(messages));
    Value::Object(res)
}
