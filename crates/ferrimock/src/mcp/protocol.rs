//! Transport-agnostic JSON-RPC 2.0 and MCP `2025-11-25` wire types & helpers.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::config::mcp::{
    McpPromptArgConfig, McpPromptConfig, McpResourceConfig, McpResourceTemplateConfig,
    McpToolAnnotationsConfig, McpToolConfig, McpToolExecutionConfig,
};

// ---------------------------------------------------------------------------
// Standard JSON-RPC 2.0 & MCP error codes
// ---------------------------------------------------------------------------

pub const ERR_PARSE: i64 = -32700;
pub const ERR_INVALID_REQUEST: i64 = -32600;
pub const ERR_METHOD_NOT_FOUND: i64 = -32601;
pub const ERR_INVALID_PARAMS: i64 = -32602;
pub const ERR_INTERNAL: i64 = -32603;
pub const ERR_SERVER: i64 = -32000;
pub const ERR_SESSION_NOT_FOUND: i64 = -32001;
pub const ERR_RESOURCE_NOT_FOUND: i64 = -32002;

// ---------------------------------------------------------------------------
// JSON-RPC 2.0 envelope
// ---------------------------------------------------------------------------

/// Parsed JSON-RPC 2.0 message envelope.
#[derive(Debug, Clone)]
pub enum JsonRpcEnvelope {
    /// Client-to-server (or server-to-client) request expecting a response.
    Request {
        id: Value,
        method: String,
        params: Value,
    },
    /// Fire-and-forget notification (no `id` field).
    Notification { method: String, params: Value },
    /// Response to a previously initiated request (has `id` + `result` or `error`, no `method`).
    Response {
        id: Value,
        result: Option<Value>,
        error: Option<Value>,
    },
}

impl JsonRpcEnvelope {
    /// Parse a JSON value into a [`JsonRpcEnvelope`].
    ///
    /// On malformed structure returns `(id_or_null, error_code, message)`.
    pub fn parse(payload: &Value) -> Result<Self, (Value, i64, String)> {
        let Some(obj) = payload.as_object() else {
            return Err((
                Value::Null,
                ERR_INVALID_REQUEST,
                "Invalid Request: JSON-RPC payload must be an object".to_string(),
            ));
        };

        let method = obj.get("method").and_then(Value::as_str);
        let id = obj.get("id").cloned();
        let has_result_or_error = obj.contains_key("result") || obj.contains_key("error");

        if method.is_none() && has_result_or_error {
            return Ok(Self::Response {
                id: id.unwrap_or(Value::Null),
                result: obj.get("result").cloned(),
                error: obj.get("error").cloned(),
            });
        }

        let Some(method_name) = method else {
            return Err((
                id.unwrap_or(Value::Null),
                ERR_INVALID_REQUEST,
                "Invalid Request: missing 'method'".to_string(),
            ));
        };

        let params = obj.get("params").cloned().unwrap_or_else(|| json!({}));
        match id {
            Some(req_id) => Ok(Self::Request {
                id: req_id,
                method: method_name.to_string(),
                params,
            }),
            None => Ok(Self::Notification {
                method: method_name.to_string(),
                params,
            }),
        }
    }
}

/// Build a JSON-RPC 2.0 success response object.
#[must_use]
pub fn json_rpc_result(id: &Value, result: &Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result,
    })
}

/// Build a JSON-RPC 2.0 error response object.
#[must_use]
pub fn json_rpc_error(
    id: &Value,
    code: i64,
    message: impl Into<String>,
    data: Option<Value>,
) -> Value {
    let mut err = serde_json::Map::new();
    err.insert("code".to_string(), json!(code));
    err.insert("message".to_string(), json!(message.into()));
    if let Some(d) = data {
        err.insert("data".to_string(), d);
    }
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": Value::Object(err),
    })
}

/// Normalize a JSON-RPC request `id` to a stable map key.
#[must_use]
pub fn id_to_key(id: &Value) -> String {
    match id {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

// ---------------------------------------------------------------------------
// MCP 2025-11-25 wire capability definitions
// ---------------------------------------------------------------------------

/// MCP 2025-11-25 tool behavioral annotations.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpToolAnnotations {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_only_hint: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub destructive_hint: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotent_hint: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open_world_hint: Option<bool>,
}

impl From<&McpToolAnnotationsConfig> for McpToolAnnotations {
    fn from(cfg: &McpToolAnnotationsConfig) -> Self {
        Self {
            title: cfg.title.clone(),
            read_only_hint: cfg.read_only_hint,
            destructive_hint: cfg.destructive_hint,
            idempotent_hint: cfg.idempotent_hint,
            open_world_hint: cfg.open_world_hint,
        }
    }
}

/// MCP 2025-11-25 tool execution hints (e.g. `taskSupport: "optional" | "required" | "forbidden"`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpToolExecution {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_support: Option<String>,
}

impl From<&McpToolExecutionConfig> for McpToolExecution {
    fn from(cfg: &McpToolExecutionConfig) -> Self {
        Self {
            task_support: cfg.task_support.clone(),
        }
    }
}

/// MCP tool catalog entry returned by `tools/list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpToolDef {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default = "default_input_schema", alias = "input_schema")]
    pub input_schema: Value,
    #[serde(
        default,
        alias = "output_schema",
        skip_serializing_if = "Option::is_none"
    )]
    pub output_schema: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub annotations: Option<McpToolAnnotations>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution: Option<McpToolExecution>,
}

impl From<&McpToolConfig> for McpToolDef {
    fn from(cfg: &McpToolConfig) -> Self {
        Self {
            name: cfg.name.clone(),
            title: cfg.title.clone(),
            description: cfg.description.clone(),
            input_schema: cfg.input_schema.clone(),
            output_schema: cfg.output_schema.clone(),
            annotations: cfg.annotations.as_ref().map(McpToolAnnotations::from),
            execution: cfg.execution.as_ref().map(McpToolExecution::from),
        }
    }
}

/// MCP resource catalog entry returned by `resources/list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpResourceDef {
    pub uri: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, alias = "mime_type", skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
}

impl From<&McpResourceConfig> for McpResourceDef {
    fn from(cfg: &McpResourceConfig) -> Self {
        Self {
            uri: cfg.uri.clone(),
            name: cfg.name.clone(),
            description: cfg.description.clone(),
            mime_type: cfg.mime_type.clone(),
        }
    }
}

/// MCP resource template catalog entry returned by `resources/templates/list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpResourceTemplateDef {
    #[serde(alias = "uri_template")]
    pub uri_template: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, alias = "mime_type", skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
}

impl From<&McpResourceTemplateConfig> for McpResourceTemplateDef {
    fn from(cfg: &McpResourceTemplateConfig) -> Self {
        Self {
            uri_template: cfg.uri_template.clone(),
            name: cfg.name.clone(),
            description: cfg.description.clone(),
            mime_type: cfg.mime_type.clone(),
        }
    }
}

/// Prompt argument metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpPromptArgDef {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default)]
    pub required: bool,
}

impl From<&McpPromptArgConfig> for McpPromptArgDef {
    fn from(cfg: &McpPromptArgConfig) -> Self {
        Self {
            name: cfg.name.clone(),
            description: cfg.description.clone(),
            required: cfg.required,
        }
    }
}

/// MCP prompt catalog entry returned by `prompts/list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpPromptDef {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub arguments: Vec<McpPromptArgDef>,
}

impl From<&McpPromptConfig> for McpPromptDef {
    fn from(cfg: &McpPromptConfig) -> Self {
        Self {
            name: cfg.name.clone(),
            description: cfg.description.clone(),
            arguments: cfg.arguments.iter().map(McpPromptArgDef::from).collect(),
        }
    }
}

/// Structured MCP `tools/call` result envelope.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpToolResult {
    pub content: Vec<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub structured_content: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_error: Option<bool>,
}

/// Lifecycle state of an MCP 2025-11-25 asynchronous task (`tasks/*`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpTaskStatus {
    Working,
    InputRequired,
    Completed,
    Failed,
    Cancelled,
}

impl McpTaskStatus {
    /// Whether this task status is terminal and cannot transition further.
    #[must_use]
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Cancelled)
    }
}

/// MCP 2025-11-25 task descriptor tracked per session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpTaskState {
    pub task_id: String,
    pub status: McpTaskStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_message: Option<String>,
    pub created_at: String,
    pub last_updated_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub poll_interval: Option<u64>,
    #[serde(skip_serializing)]
    pub result: Option<Value>,
}

/// Slice a list using an opaque offset cursor (`"0"`, `"10"`, ...) and optional page size.
pub fn paginate<T: Clone>(
    items: &[T],
    cursor: Option<&str>,
    page_size: Option<usize>,
) -> Result<(Vec<T>, Option<String>), String> {
    let offset = match cursor.map(str::trim).filter(|s| !s.is_empty()) {
        None => 0usize,
        Some(raw) => raw
            .parse::<usize>()
            .map_err(|_| format!("Invalid pagination cursor: '{raw}'"))?,
    };
    if offset >= items.len() {
        return Ok((Vec::new(), None));
    }
    let slice = items.get(offset..).unwrap_or(&[]);
    match page_size.filter(|&n| n > 0) {
        Some(limit) if slice.len() > limit => {
            let page = slice.get(..limit).unwrap_or(slice).to_vec();
            let next = offset.saturating_add(limit).to_string();
            Ok((page, Some(next)))
        }
        _ => Ok((slice.to_vec(), None)),
    }
}

/// Lightweight JSON Schema validator for MCP `inputSchema` strict validation.
///
/// Returns RFC 6901 JSON Pointer violation messages (empty when valid).
#[must_use]
pub fn validate_against_input_schema(schema: &Value, instance: &Value) -> Vec<Value> {
    let mut violations = Vec::new();
    validate_node(schema, instance, "", &mut violations);
    violations
}

fn validate_node(schema: &Value, instance: &Value, pointer: &str, out: &mut Vec<Value>) {
    let Some(schema_obj) = schema.as_object() else {
        return;
    };

    if let Some(expected_type) = schema_obj.get("type").and_then(Value::as_str)
        && !json_matches_type(instance, expected_type)
    {
        out.push(json!({
            "pointer": if pointer.is_empty() { "/" } else { pointer },
            "message": format!("expected type '{expected_type}'"),
        }));
        return;
    }

    if let Some(enum_vals) = schema_obj.get("enum").and_then(Value::as_array)
        && !enum_vals.contains(instance)
    {
        out.push(json!({
            "pointer": if pointer.is_empty() { "/" } else { pointer },
            "message": "value is not one of the allowed enum variants",
        }));
    }

    if let Some(obj) = instance.as_object() {
        if let Some(required) = schema_obj.get("required").and_then(Value::as_array) {
            for req in required.iter().filter_map(Value::as_str) {
                if !obj.contains_key(req) {
                    out.push(json!({
                        "pointer": format!("{pointer}/{}", escape_json_pointer(req)),
                        "message": format!("missing required property '{req}'"),
                    }));
                }
            }
        }
        if let Some(props) = schema_obj.get("properties").and_then(Value::as_object) {
            for (k, prop_schema) in props {
                if let Some(val) = obj.get(k) {
                    let child_ptr = format!("{pointer}/{}", escape_json_pointer(k));
                    validate_node(prop_schema, val, &child_ptr, out);
                }
            }
        }
    }

    if let Some(arr) = instance.as_array()
        && let Some(item_schema) = schema_obj.get("items")
    {
        for (idx, item) in arr.iter().enumerate() {
            let child_ptr = format!("{pointer}/{idx}");
            validate_node(item_schema, item, &child_ptr, out);
        }
    }
}

fn json_matches_type(val: &Value, expected: &str) -> bool {
    match expected {
        "object" => val.is_object(),
        "array" => val.is_array(),
        "string" => val.is_string(),
        "boolean" => val.is_boolean(),
        "null" => val.is_null(),
        "integer" => val.is_i64() || val.is_u64(),
        "number" => val.is_number(),
        _ => true,
    }
}

fn escape_json_pointer(segment: &str) -> String {
    segment.replace('~', "~0").replace('/', "~1")
}

fn default_input_schema() -> Value {
    json!({
        "type": "object",
        "properties": {}
    })
}
