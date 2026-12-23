//! MCP `2026-07-28`, where every request stands alone.
//!
//! There is no `initialize` and no session: version, identity and capabilities
//! ride in `_meta`, HTTP repeats some of them in headers, and a server that
//! needs an answer from the user returns `input_required` and is asked again.
//! An endpoint serves this revision and the ones before it side by side, unless
//! its `protocol_version` says which one it is a mock of.

use std::sync::Arc;

use base64::Engine as _;
use http::StatusCode;
use rustc_hash::FxHashMap;
use serde_json::{Map, Value, json};
use tokio::sync::mpsc;

use crate::ai::{build_json_response, header_get_ci};
use crate::config::mcp::McpResponseConfig;
use crate::mcp::protocol::{
    ERR_INVALID_PARAMS, ERR_METHOD_NOT_FOUND, ERR_RESOURCE_NOT_FOUND, json_rpc_error,
};
use crate::mcp::session::McpEndpointPolicy;
use crate::mcp::{MODERN_PROTOCOL_VERSION, SUPPORTED_PROTOCOL_VERSIONS};
use crate::types::mcp::MCP_WAITING_CALL_PREFIX;
use crate::types::{
    DynamicResponse, DynamicStreamFn, DynamicStreamOutcome, HandlerFn, RequestContext, SseSinkMsg,
};

pub const ERR_HEADER_MISMATCH: i64 = -32020;
pub const ERR_MISSING_CLIENT_CAPABILITY: i64 = -32021;
pub const ERR_UNSUPPORTED_PROTOCOL_VERSION: i64 = -32022;

pub const META_PROTOCOL_VERSION: &str = "io.modelcontextprotocol/protocolVersion";
pub const META_CLIENT_INFO: &str = "io.modelcontextprotocol/clientInfo";
pub const META_CLIENT_CAPABILITIES: &str = "io.modelcontextprotocol/clientCapabilities";
pub const META_LOG_LEVEL: &str = "io.modelcontextprotocol/logLevel";
pub const META_SERVER_INFO: &str = "io.modelcontextprotocol/serverInfo";
pub const META_SUBSCRIPTION_ID: &str = "io.modelcontextprotocol/subscriptionId";

/// Set by the `stdio` transport, which has no header layer to check.
pub(crate) const STDIO_HEADER: &str = "x-ferrimock-mcp-stdio";

/// Marks the `requestState` values that are ours. A mock may write its own.
const STATE_PREFIX: &str = "ferrimock-";

const LOG_LEVELS: [&str; 8] = [
    "debug",
    "info",
    "notice",
    "warning",
    "error",
    "critical",
    "alert",
    "emergency",
];

/// Results a client may cache. Each has to say for how long.
const CACHEABLE: [&str; 6] = [
    "server/discover",
    "tools/list",
    "prompts/list",
    "resources/list",
    "resources/templates/list",
    "resources/read",
];

/// Which revisions an endpoint answers to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Eras {
    Both,
    /// Only the revisions with an `initialize` handshake.
    Handshake,
    /// Only `2026-07-28`.
    Stateless,
}

impl Eras {
    #[must_use]
    pub fn of(policy: &McpEndpointPolicy) -> Self {
        match policy.protocol_version.as_deref() {
            None => Self::Both,
            Some(MODERN_PROTOCOL_VERSION) => Self::Stateless,
            Some(_) => Self::Handshake,
        }
    }

    #[must_use]
    pub fn versions(self) -> Vec<&'static str> {
        let mut out = Vec::new();
        if self != Self::Handshake {
            out.push(MODERN_PROTOCOL_VERSION);
        }
        if self != Self::Stateless {
            out.extend(SUPPORTED_PROTOCOL_VERSIONS);
        }
        out
    }
}

/// What a `2026-07-28` request said about itself.
#[derive(Debug, Clone)]
pub struct StatelessCall {
    server_info: Value,
    capabilities: Map<String, Value>,
    log_level: Option<usize>,
    pub(crate) state: Option<String>,
    pub(crate) answers: Map<String, Value>,
}

/// Read a request of the stateless revision, or refuse it as the revision says.
///
/// `Ok(None)` is a request of an earlier revision, whose rules are elsewhere.
/// `input_schema` is asked for the schema of a called tool, whose `x-mcp-header`
/// properties have to be repeated in headers.
pub fn admit(
    policy: &McpEndpointPolicy,
    ctx: &RequestContext,
    input_schema: impl FnOnce(&str) -> Option<Value>,
) -> Result<Option<StatelessCall>, DynamicStreamOutcome> {
    let eras = Eras::of(policy);
    // Not every caller has parsed the body yet.
    let parsed = match &ctx.body_json {
        Some(_) => None,
        None => ctx
            .body
            .as_deref()
            .and_then(|b| serde_json::from_str(b).ok()),
    };
    let payload: Option<&Value> = ctx.body_json.as_ref().or(parsed.as_ref());
    let Some(payload) = payload.filter(|p| p.is_object()) else {
        return Ok(None);
    };
    if eras == Eras::Handshake {
        return Ok(None);
    }
    let id = payload.get("id").cloned().unwrap_or(Value::Null);
    let method = payload.get("method").and_then(Value::as_str).unwrap_or("");
    let params = payload.get("params").unwrap_or(&Value::Null);
    let meta = params.get("_meta").unwrap_or(&Value::Null);
    let said = meta.get(META_PROTOCOL_VERSION).and_then(Value::as_str);
    let header = header_get_ci(&ctx.headers, "mcp-protocol-version").map(str::trim);

    let refuse = |code: i64, message: String, data: Option<Value>| {
        build_json_response(
            StatusCode::BAD_REQUEST,
            FxHashMap::default(),
            &json_rpc_error(&id, code, message, data),
        )
    };
    let unsupported = |requested: Option<&str>| {
        refuse(
            ERR_UNSUPPORTED_PROTOCOL_VERSION,
            "Unsupported protocol version".to_string(),
            Some(json!({ "supported": eras.versions(), "requested": requested })),
        )
    };

    let Some(version) = said.or(header) else {
        return match eras {
            Eras::Stateless if method == "initialize" => Err(unsupported(
                params.get("protocolVersion").and_then(Value::as_str),
            )),
            Eras::Stateless => Err(refuse(
                ERR_HEADER_MISMATCH,
                "Missing required header: MCP-Protocol-Version".to_string(),
                None,
            )),
            _ => Ok(None),
        };
    };
    if version != MODERN_PROTOCOL_VERSION {
        return if eras.versions().contains(&version) {
            Ok(None)
        } else {
            Err(unsupported(Some(version)))
        };
    }

    // This revision defines no notification a client sends over HTTP, and
    // leaves open what headers one would carry.
    let is_request = payload.get("id").is_some();
    if is_request && header_get_ci(&ctx.headers, STDIO_HEADER).is_none() {
        check_headers(ctx, method, params, version, input_schema)
            .map_err(|message| refuse(ERR_HEADER_MISMATCH, message, None))?;
    }
    if is_request {
        for (key, present) in [
            (META_PROTOCOL_VERSION, said.is_some()),
            (
                META_CLIENT_CAPABILITIES,
                meta.get(META_CLIENT_CAPABILITIES)
                    .is_some_and(Value::is_object),
            ),
        ] {
            if !present {
                return Err(refuse(
                    ERR_INVALID_PARAMS,
                    format!("Missing required `_meta` field: {key}"),
                    None,
                ));
            }
        }
    }

    let log_level = match meta.get(META_LOG_LEVEL) {
        None => None,
        Some(level) => {
            let known = level
                .as_str()
                .and_then(|l| LOG_LEVELS.iter().position(|k| *k == l));
            if known.is_none() {
                return Err(refuse(
                    ERR_INVALID_PARAMS,
                    format!("Unknown log level: {level}"),
                    None,
                ));
            }
            known
        }
    };

    let object = |value: Option<&Value>| {
        value
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default()
    };
    Ok(Some(StatelessCall {
        server_info: json!({ "name": policy.server_name, "version": policy.server_version }),
        capabilities: object(meta.get(META_CLIENT_CAPABILITIES)),
        log_level,
        state: params
            .get("requestState")
            .and_then(Value::as_str)
            .filter(|s| s.starts_with(STATE_PREFIX))
            .map(str::to_string),
        answers: object(params.get("inputResponses")),
    }))
}

fn check_headers(
    ctx: &RequestContext,
    method: &str,
    params: &Value,
    version: &str,
    input_schema: impl FnOnce(&str) -> Option<Value>,
) -> Result<(), String> {
    let mirrored = |name: &str, expected: &str, encodable: bool| {
        let Some(raw) = header_get_ci(&ctx.headers, name) else {
            return Err(format!("Missing required header: {name}"));
        };
        let decoded = if encodable { decode(raw) } else { None };
        let got = decoded.as_deref().unwrap_or(raw);
        if got == expected {
            Ok(())
        } else {
            Err(format!(
                "Header mismatch: {name} header value '{got}' does not match body value '{expected}'"
            ))
        }
    };
    mirrored("MCP-Protocol-Version", version, false)?;
    mirrored("Mcp-Method", method, false)?;
    let named = match method {
        "tools/call" | "prompts/get" => "name",
        "resources/read" => "uri",
        _ => return Ok(()),
    };
    let name = params.get(named).and_then(Value::as_str).unwrap_or("");
    mirrored("Mcp-Name", name, true)?;

    if method == "tools/call"
        && let Some(schema) = input_schema(name)
    {
        let arguments = params.get("arguments").unwrap_or(&Value::Null);
        for (header, value) in mirrored_arguments(&schema, arguments) {
            let header = format!("Mcp-Param-{header}");
            let expected = match value {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            let same_number = value.as_f64().is_some_and(|wanted| {
                header_get_ci(&ctx.headers, &header)
                    .and_then(|got| got.trim().parse::<f64>().ok())
                    .is_some_and(|got| got.total_cmp(&wanted).is_eq())
            });
            if !same_number {
                mirrored(&header, &expected, true)?;
            }
        }
    }
    Ok(())
}

/// Arguments the tool's schema marks with `x-mcp-header`, reached through
/// `properties` alone. One that is absent or null has no header.
fn mirrored_arguments<'a>(schema: &'a Value, arguments: &'a Value) -> Vec<(&'a str, &'a Value)> {
    let mut found = Vec::new();
    let Some(properties) = schema.get("properties").and_then(Value::as_object) else {
        return found;
    };
    for (key, property) in properties {
        let Some(value) = arguments.get(key).filter(|v| !v.is_null()) else {
            continue;
        };
        if let Some(header) = property.get("x-mcp-header").and_then(Value::as_str) {
            found.push((header, value));
        }
        found.extend(mirrored_arguments(property, value));
    }
    found
}

/// Say in `params._meta` what every request of this revision has to say, as a
/// client called `client` that can answer nothing on a user's behalf.
pub fn stamp(params: &mut Value, client: &str) {
    if !params.is_object() {
        *params = json!({});
    }
    let Some(meta) = params
        .as_object_mut()
        .map(|p| p.entry("_meta").or_insert_with(|| json!({})))
        .and_then(Value::as_object_mut)
    else {
        return;
    };
    meta.insert(
        META_PROTOCOL_VERSION.to_string(),
        json!(MODERN_PROTOCOL_VERSION),
    );
    meta.insert(
        META_CLIENT_INFO.to_string(),
        json!({ "name": client, "version": env!("CARGO_PKG_VERSION") }),
    );
    meta.insert(META_CLIENT_CAPABILITIES.to_string(), json!({}));
}

/// The headers a client sends with `body`, besides the version. `input_schema`
/// is that of the tool being called.
#[must_use]
pub fn request_headers(body: &Value, input_schema: Option<&Value>) -> Vec<(String, String)> {
    let text = |value: &Value| match value {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    let mut headers = Vec::new();
    let Some(method) = body.get("method").and_then(Value::as_str) else {
        return headers;
    };
    headers.push(("mcp-method".to_string(), method.to_string()));
    let params = body.get("params").unwrap_or(&Value::Null);
    let named = match method {
        "tools/call" | "prompts/get" => params.get("name"),
        "resources/read" => params.get("uri"),
        _ => None,
    };
    if let Some(name) = named {
        headers.push(("mcp-name".to_string(), encode(&text(name))));
    }
    if let (Some(schema), Some(arguments)) = (input_schema, params.get("arguments")) {
        for (name, value) in mirrored_arguments(schema, arguments) {
            headers.push((format!("mcp-param-{name}"), encode(&text(value))));
        }
    }
    headers
}

/// `text` as a header value: itself where that is safe, base64 where it is not.
fn encode(text: &str) -> String {
    let plain = text
        .bytes()
        .all(|b| b == b'\t' || (0x20..=0x7E).contains(&b))
        && text.trim() == text
        && !(text.starts_with("=?base64?") && text.ends_with("?="));
    if plain {
        return text.to_string();
    }
    let encoded = base64::engine::general_purpose::STANDARD.encode(text);
    format!("=?base64?{encoded}?=")
}

/// The text inside `=?base64?...?=`, which carries what a header cannot.
fn decode(raw: &str) -> Option<String> {
    let encoded = raw.strip_prefix("=?base64?")?.strip_suffix("?=")?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .ok()?;
    String::from_utf8(bytes).ok()
}

impl StatelessCall {
    /// Whether a log message of `level` was asked for. A request that names no
    /// level gets none.
    #[must_use]
    pub fn wants_log(&self, level: &str) -> bool {
        self.log_level.is_some_and(|least| {
            LOG_LEVELS
                .iter()
                .position(|known| *known == level)
                .is_none_or(|at| at >= least)
        })
    }

    /// Complete an answer with what this revision requires of it, and give the
    /// HTTP status it travels with.
    #[must_use]
    pub fn finish(&self, method: &str, mut rpc: Value) -> (StatusCode, Value) {
        if let Some(result) = rpc.get_mut("result").and_then(Value::as_object_mut) {
            let kind = result
                .entry("resultType")
                .or_insert_with(|| json!("complete"));
            let complete = kind == "complete";
            if complete && CACHEABLE.contains(&method) {
                // A mock changes under its client whenever its file is saved.
                result.entry("ttlMs").or_insert_with(|| json!(0));
                result
                    .entry("cacheScope")
                    .or_insert_with(|| json!("private"));
            }
            if let Some(meta) = result
                .entry("_meta")
                .or_insert_with(|| json!({}))
                .as_object_mut()
            {
                meta.entry(META_SERVER_INFO)
                    .or_insert_with(|| self.server_info.clone());
            }
            return (StatusCode::OK, rpc);
        }
        let Some(code) = rpc.get_mut("error").and_then(|e| e.get_mut("code")) else {
            return (StatusCode::OK, rpc);
        };
        if *code == ERR_RESOURCE_NOT_FOUND {
            *code = json!(ERR_INVALID_PARAMS);
        }
        let status = match code.as_i64() {
            Some(ERR_METHOD_NOT_FOUND) => StatusCode::NOT_FOUND,
            Some(
                ERR_HEADER_MISMATCH
                | ERR_MISSING_CLIENT_CAPABILITY
                | ERR_UNSUPPORTED_PROTOCOL_VERSION,
            ) => StatusCode::BAD_REQUEST,
            _ => StatusCode::OK,
        };
        (status, rpc)
    }

    fn complete(&self, method: &str, mut answer: DynamicResponse) -> DynamicResponse {
        if answer.is_fallthrough() || answer.is_passthrough() || answer.is_network_error() {
            return answer;
        }
        if let Ok(rpc) = serde_json::from_slice::<Value>(&answer.body)
            && rpc.get("jsonrpc").is_some()
        {
            let (status, rpc) = self.finish(method, rpc);
            if answer.status.is_none_or(|s| s == StatusCode::OK) {
                answer.status = Some(status);
            }
            answer.body = rpc.to_string().into();
        }
        answer
    }

    fn complete_stream(
        self,
        method: String,
        mut from: mpsc::UnboundedReceiver<SseSinkMsg>,
    ) -> mpsc::UnboundedReceiver<SseSinkMsg> {
        let (tx, rx) = mpsc::unbounded_channel();
        crate::task::spawn(async move {
            while let Some(mut message) = from.recv().await {
                if let SseSinkMsg::Message(event) = &mut message
                    && let Ok(rpc) = serde_json::from_str::<Value>(&event.data)
                {
                    let level = rpc
                        .get("params")
                        .and_then(|p| p.get("level"))
                        .and_then(Value::as_str);
                    if rpc.get("method").and_then(Value::as_str) == Some("notifications/message")
                        && !self.wants_log(level.unwrap_or("info"))
                    {
                        continue;
                    }
                    if rpc.get("result").is_some() || rpc.get("error").is_some() {
                        event.data = self.finish(&method, rpc).1.to_string();
                    }
                }
                if tx.send(message).is_err() {
                    return;
                }
            }
        });
        rx
    }

    /// `server/discover`.
    #[must_use]
    pub fn discover(&self, policy: &McpEndpointPolicy, id: &Value) -> Value {
        let mut result = json!({
            "supportedVersions": Eras::of(policy).versions(),
            "capabilities": {
                "tools": { "listChanged": true },
                "resources": { "listChanged": true },
                "prompts": { "listChanged": true },
                "logging": {},
            },
        });
        if let (Some(object), Some(instructions)) =
            (result.as_object_mut(), policy.instructions.as_ref())
        {
            object.insert("instructions".to_string(), json!(instructions));
        }
        crate::mcp::protocol::json_rpc_result(id, &result)
    }

    /// The error for a mock that asks for something this client cannot answer.
    pub(crate) fn lacks(&self, id: &Value, capability: &str) -> Option<Value> {
        if self.capabilities.contains_key(capability) {
            return None;
        }
        Some(json_rpc_error(
            id,
            ERR_MISSING_CLIENT_CAPABILITY,
            format!("This request needs the client capability `{capability}`"),
            Some(json!({ "requiredCapabilities": { capability: {} } })),
        ))
    }
}

/// Let a handler that knows nothing of revisions answer both kinds of client.
#[must_use]
pub fn speaking_both(inner: DynamicStreamFn) -> DynamicStreamFn {
    Arc::new(move |ctx: RequestContext| {
        let inner = Arc::clone(&inner);
        Box::pin(async move {
            let call = match admit(&McpEndpointPolicy::default(), &ctx, |_| None) {
                Ok(None) => return inner(ctx).await,
                Ok(Some(call)) => call,
                Err(refused) => return Ok(refused),
            };
            let method = method_of(&ctx);
            Ok(match inner(ctx).await? {
                DynamicStreamOutcome::Buffered(answer) => {
                    DynamicStreamOutcome::Buffered(call.complete(&method, answer))
                }
                DynamicStreamOutcome::Sse {
                    status,
                    headers,
                    rx,
                } => DynamicStreamOutcome::Sse {
                    status,
                    headers,
                    rx: call.complete_stream(method, rx),
                },
            })
        })
    })
}

/// [`speaking_both`] for a handler with a single answer.
#[must_use]
pub fn speaking_both_plain(inner: HandlerFn) -> HandlerFn {
    Arc::new(move |ctx: RequestContext| {
        let inner = Arc::clone(&inner);
        Box::pin(async move {
            match admit(&McpEndpointPolicy::default(), &ctx, |_| None) {
                Ok(None) => inner(ctx).await,
                Ok(Some(call)) => {
                    let method = method_of(&ctx);
                    Ok(call.complete(&method, inner(ctx).await?))
                }
                Err(DynamicStreamOutcome::Buffered(refused)) => Ok(refused),
                Err(DynamicStreamOutcome::Sse { .. }) => {
                    Err(crate::mp_err!("an MCP request was refused with a stream"))
                }
            }
        })
    })
}

fn method_of(ctx: &RequestContext) -> String {
    ctx.body_json
        .as_ref()
        .and_then(|body| body.get("method"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

/// A call that is waiting for its client to come back with an answer.
///
/// The response was chosen when the call first came in. It is kept, and not
/// chosen again on the retry: that would spend a `times:` and fire a state
/// machine twice for one call.
#[derive(Clone)]
pub(crate) struct WaitingCall {
    pub method: String,
    pub target: Value,
    pub response: McpResponseConfig,
    pub ctx: RequestContext,
    pub runtime: Option<crate::template::TemplateRuntime>,
}

/// What the client is asking for: a tool or prompt by name, a resource by URI.
pub(crate) fn target_of(params: &Value) -> Value {
    params
        .get("name")
        .or_else(|| params.get("uri"))
        .cloned()
        .unwrap_or(Value::Null)
}

/// `mounted` says whether the endpoint has a handler to continue the call. A
/// mock without one has to match the retry and continue it itself.
pub(crate) fn new_state(mounted: bool) -> String {
    let prefix = if mounted {
        MCP_WAITING_CALL_PREFIX
    } else {
        STATE_PREFIX
    };
    format!("{prefix}{}", uuid::Uuid::new_v4())
}
