//! First-class MCP namespace bindings: `mcp.tool()`, `mcp.resource()`,
//! `mcp.prompt()`, `mcp.method()`, catalog contributor metadata, and
//! priority-10 `McpAutoLifecycle` installation.

use crate::handler_bridge::js_to_handler_bridge;
use crate::http_ns::{RequestHandler, as_regexp, compile_js_regex};
use crate::request_context::{HandlerKind, McpRequestInfo};
use crate::types::HandlerResponse;
use ferrimock::engine::MockRegistry;
use ferrimock::handler;
use ferrimock::mcp::http::{build_lifecycle_handler, extract_mcp_endpoint_key};
use ferrimock::mcp::modern::admit;
use ferrimock::mcp::{
    ERR_INVALID_REQUEST, ERR_SESSION_NOT_FOUND, McpCatalogContribution, McpCatalogContributor,
    McpDispatcher, McpEndpointKey, McpEndpointPolicy, McpPromptArgDef, McpPromptDef,
    McpResourceDef, McpResourceTemplateDef, McpToolDef, SUPPORTED_PROTOCOL_VERSIONS,
    json_rpc_error,
};
use ferrimock::types::{
    BodySource, DynamicResponse, DynamicStreamOutcome, HostMatcher, McpMatcher, McpPattern,
    MockDefinition, RequestContext, RequestMatcher, ResponseGenerator, StreamingResponse,
    UrlPattern,
};
use http::{Method, StatusCode};
use napi::bindgen_prelude::*;
use napi_derive::napi;
use serde_json::{Value, json};
use smallvec::SmallVec;
use std::collections::HashMap;
use std::sync::Arc;

/// Reserved `MockDefinition.vars` key storing optional MCP catalog metadata.
pub(crate) const MCP_META_VAR_KEY: &str = "__ferrimock_mcp_meta";

/// Prefix for auto-installed priority-10 standalone MCP lifecycle mocks.
pub(crate) const MCP_AUTO_LIFECYCLE_PREFIX: &str = "__ferrimock:mcp-auto-lifecycle:";

/// Priority of auto-installed standalone MCP lifecycle mocks (below `serve: mcp` at 49/50
/// and handler mocks at 100/200).
const MCP_AUTO_LIFECYCLE_PRIORITY: u32 = 10;

/// Options passed as the 3rd argument to `mcp.tool`, `mcp.resource`, `mcp.prompt`, `mcp.method`.
#[napi(object)]
#[derive(Default)]
pub struct McpHandlerOptions {
    /// Deactivate the handler after its first successful response.
    pub once: Option<bool>,
    /// Match at most `times` requests before deactivating.
    pub times: Option<u32>,
    /// Optional explicit mock ID (useful for `server.verify(id, ...)`).
    pub id: Option<String>,
    /// Optional capability description surfaced in `tools/list`, `resources/list`, `prompts/list`.
    pub description: Option<String>,
    /// Optional human-readable tool title surfaced in `tools/list`.
    pub title: Option<String>,
    /// Optional display name for resources/templates.
    pub name: Option<String>,
    /// Optional MIME type for resources/templates.
    pub mime_type: Option<String>,
    /// Optional JSON Schema `inputSchema` for tools.
    pub input_schema: Option<Value>,
    /// Optional JSON Schema `outputSchema` for tools.
    pub output_schema: Option<Value>,
    /// Optional prompt argument definitions (`[{ name, description?, required? }]`).
    pub arguments: Option<Value>,
}

#[derive(Debug, Clone, Default)]
struct McpCatalogMeta {
    description: Option<String>,
    title: Option<String>,
    name: Option<String>,
    mime_type: Option<String>,
    input_schema: Option<Value>,
    output_schema: Option<Value>,
    arguments: Option<Value>,
}

impl McpCatalogMeta {
    fn to_json(&self) -> Value {
        json!({
            "description": self.description,
            "title": self.title,
            "name": self.name,
            "mime_type": self.mime_type,
            "input_schema": self.input_schema,
            "output_schema": self.output_schema,
            "arguments": self.arguments,
        })
    }

    fn from_json(val: &Value) -> Self {
        Self {
            description: val
                .get("description")
                .and_then(Value::as_str)
                .map(str::to_string),
            title: val.get("title").and_then(Value::as_str).map(str::to_string),
            name: val.get("name").and_then(Value::as_str).map(str::to_string),
            mime_type: val
                .get("mime_type")
                .and_then(Value::as_str)
                .map(str::to_string),
            input_schema: val.get("input_schema").filter(|v| !v.is_null()).cloned(),
            output_schema: val.get("output_schema").filter(|v| !v.is_null()).cloned(),
            arguments: val.get("arguments").filter(|v| !v.is_null()).cloned(),
        }
    }
}

fn apply_endpoint(mock: &mut MockDefinition, endpoint: &str) {
    let (host, path) = match UrlPattern::split_absolute_url(endpoint) {
        Some((host, path)) => (Some(host), path),
        None => (None, endpoint),
    };
    mock.request.url_patterns = SmallVec::from_elem(UrlPattern::exact(path), 1);
    if let Some(host) = host {
        mock.request.host = Some(HostMatcher::exact(host));
    }
}

fn apply_mcp_options(
    mock: &mut MockDefinition,
    options: Option<McpHandlerOptions>,
    endpoint: Option<&str>,
) {
    if let Some(ep) = endpoint {
        apply_endpoint(mock, ep);
    }
    if let Some(opts) = options {
        mock.once = opts.once.unwrap_or(false);
        mock.times = opts.times;
        if let Some(custom_id) = opts.id {
            mock.id = custom_id.into();
        }
        let meta = McpCatalogMeta {
            description: opts.description,
            title: opts.title,
            name: opts.name,
            mime_type: opts.mime_type,
            input_schema: opts.input_schema,
            output_schema: opts.output_schema,
            arguments: opts.arguments,
        };
        mock.vars
            .get_or_insert_with(serde_json::Map::new)
            .insert(MCP_META_VAR_KEY.to_string(), meta.to_json());
    }
}

fn build_mcp_handler(
    matcher: McpMatcher,
    handler_fn: Function<'_, McpRequestInfo, Promise<Option<HandlerResponse>>>,
    options: Option<McpHandlerOptions>,
    endpoint: Option<String>,
    id_prefix: &str,
    display: String,
) -> Result<RequestHandler> {
    let bridge = js_to_handler_bridge(handler_fn, HandlerKind::Mcp)?;
    let mut mock_def = handler::http::post("*", bridge.handler_fn.clone());
    // Preserve `handler:` prefix for `reset_handlers()` compatibility unless user supplied `id`.
    let suffix = mock_def.id.rsplit(':').next().unwrap_or("0").to_string();
    mock_def.id = format!("handler:{id_prefix}:{suffix}").into();
    mock_def.request.mcp_matcher = Some(matcher);

    let origin = endpoint.as_deref().unwrap_or("*");
    let pattern = format!("{display} (origin: {origin})");
    apply_mcp_options(&mut mock_def, options, endpoint.as_deref());

    Ok(RequestHandler::host_resolved(
        mock_def,
        bridge.fn_ref,
        Some(pattern),
    ))
}

/// Register an MCP `tools/call` handler for a tool name (string, glob, or RegExp).
#[napi(namespace = "mcp")]
pub fn tool(
    env: &Env,
    name: Unknown,
    handler_fn: Function<'_, McpRequestInfo, Promise<Option<HandlerResponse>>>,
    options: Option<McpHandlerOptions>,
    endpoint: Option<String>,
) -> Result<RequestHandler> {
    let (pat, display) = match as_regexp(env, &name)? {
        Some((source, flags)) => {
            let regex = compile_js_regex(&source, &flags)?;
            (
                McpPattern::Regex(regex),
                format!("mcp tool /{source}/{flags}"),
            )
        }
        None => {
            #[allow(unsafe_code)]
            let name_str: String =
                unsafe { FromNapiValue::from_napi_value(env.raw(), name.raw())? };
            let pat = McpPattern::parse(&name_str, false)
                .map_err(|e| Error::from_reason(e.to_string()))?;
            (pat, format!("mcp tool {name_str}"))
        }
    };
    build_mcp_handler(
        McpMatcher {
            tool: Some(pat),
            ..McpMatcher::default()
        },
        handler_fn,
        options,
        endpoint,
        "MCP_TOOL",
        display,
    )
}

/// Register an MCP `resources/read` handler for a literal URI or RFC 6570 URI template.
#[napi(namespace = "mcp")]
pub fn resource(
    uri: String,
    handler_fn: Function<'_, McpRequestInfo, Promise<Option<HandlerResponse>>>,
    options: Option<McpHandlerOptions>,
    endpoint: Option<String>,
) -> Result<RequestHandler> {
    let pat = McpPattern::parse(&uri, true).map_err(|e| Error::from_reason(e.to_string()))?;
    let display = format!("mcp resource {uri}");
    build_mcp_handler(
        McpMatcher {
            resource: Some(pat),
            ..McpMatcher::default()
        },
        handler_fn,
        options,
        endpoint,
        "MCP_RESOURCE",
        display,
    )
}

/// Register an MCP `prompts/get` handler for a prompt name (string, glob, or RegExp).
#[napi(namespace = "mcp")]
pub fn prompt(
    env: &Env,
    name: Unknown,
    handler_fn: Function<'_, McpRequestInfo, Promise<Option<HandlerResponse>>>,
    options: Option<McpHandlerOptions>,
    endpoint: Option<String>,
) -> Result<RequestHandler> {
    let (pat, display) = match as_regexp(env, &name)? {
        Some((source, flags)) => {
            let regex = compile_js_regex(&source, &flags)?;
            (
                McpPattern::Regex(regex),
                format!("mcp prompt /{source}/{flags}"),
            )
        }
        None => {
            #[allow(unsafe_code)]
            let name_str: String =
                unsafe { FromNapiValue::from_napi_value(env.raw(), name.raw())? };
            let pat = McpPattern::parse(&name_str, false)
                .map_err(|e| Error::from_reason(e.to_string()))?;
            (pat, format!("mcp prompt {name_str}"))
        }
    };
    build_mcp_handler(
        McpMatcher {
            prompt: Some(pat),
            ..McpMatcher::default()
        },
        handler_fn,
        options,
        endpoint,
        "MCP_PROMPT",
        display,
    )
}

/// Register an MCP handler matching a JSON-RPC method pattern (string, `"*"`, or RegExp).
#[napi(namespace = "mcp")]
pub fn method(
    env: &Env,
    rpc_method: Unknown,
    handler_fn: Function<'_, McpRequestInfo, Promise<Option<HandlerResponse>>>,
    options: Option<McpHandlerOptions>,
    endpoint: Option<String>,
) -> Result<RequestHandler> {
    let (matcher, display) = match as_regexp(env, &rpc_method)? {
        Some((source, flags)) => {
            let regex = compile_js_regex(&source, &flags)?;
            (
                McpMatcher {
                    method: Some(McpPattern::Regex(regex)),
                    ..McpMatcher::default()
                },
                format!("mcp method /{source}/{flags}"),
            )
        }
        None => {
            #[allow(unsafe_code)]
            let m_str: String =
                unsafe { FromNapiValue::from_napi_value(env.raw(), rpc_method.raw())? };
            let matcher = if m_str == "*" {
                McpMatcher::any()
            } else {
                let pat = McpPattern::parse(&m_str, false)
                    .map_err(|e| Error::from_reason(e.to_string()))?;
                McpMatcher {
                    method: Some(pat),
                    ..McpMatcher::default()
                }
            };
            (matcher, format!("mcp method {m_str}"))
        }
    };
    build_mcp_handler(
        matcher,
        handler_fn,
        options,
        endpoint,
        "MCP_METHOD",
        display,
    )
}

// ---------------------------------------------------------------------------
// Catalog contribution & Priority-10 McpAutoLifecycle
// ---------------------------------------------------------------------------

/// Build an [`McpCatalogContribution`] for a standalone `mcp.*` mock definition.
fn build_catalog_contribution(mock_def: &MockDefinition) -> Option<McpCatalogContribution> {
    let matcher = mock_def.request.mcp_matcher.as_ref()?;
    let meta: McpCatalogMeta = mock_def
        .vars
        .as_ref()
        .and_then(|v| v.get(MCP_META_VAR_KEY))
        .map(McpCatalogMeta::from_json)
        .unwrap_or_default();

    let mut contrib = McpCatalogContribution {
        mock_id: mock_def.id.clone(),
        ..McpCatalogContribution::default()
    };

    if let Some(tool_name) = matcher.tool.as_ref().and_then(McpPattern::as_exact) {
        contrib.tools.push(McpToolDef {
            name: tool_name.to_string(),
            title: meta.title.clone(),
            description: meta.description.clone(),
            input_schema: meta
                .input_schema
                .clone()
                .unwrap_or_else(|| json!({ "type": "object", "properties": {} })),
            output_schema: meta.output_schema.clone(),
            annotations: None,
            execution: None,
        });
    }

    if let Some(res_pat) = matcher.resource.as_ref() {
        let display_name = meta.name.clone().unwrap_or_else(|| mock_def.id.to_string());
        if let Some(uri) = res_pat.as_exact() {
            contrib.resources.push(McpResourceDef {
                uri: uri.to_string(),
                name: display_name,
                description: meta.description.clone(),
                mime_type: meta.mime_type.clone(),
            });
        } else if let Some(tmpl) = res_pat.as_uri_template() {
            contrib.resource_templates.push(McpResourceTemplateDef {
                uri_template: tmpl.to_string(),
                name: display_name,
                description: meta.description.clone(),
                mime_type: meta.mime_type.clone(),
            });
        }
    }

    if let Some(prompt_name) = matcher.prompt.as_ref().and_then(McpPattern::as_exact) {
        let arguments = meta
            .arguments
            .as_ref()
            .and_then(Value::as_array)
            .map_or_default(|arr| {
                arr.iter()
                    .filter_map(|item| {
                        let name = item.get("name")?.as_str()?.to_string();
                        let description = item
                            .get("description")
                            .and_then(Value::as_str)
                            .map(str::to_string);
                        let required = item
                            .get("required")
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
                        Some(McpPromptArgDef {
                            name,
                            description,
                            required,
                        })
                    })
                    .collect()
            });
        contrib.prompts.push(McpPromptDef {
            name: prompt_name.to_string(),
            description: meta.description.clone(),
            arguments,
        });
    }

    (!contrib.is_empty()).then_some(contrib)
}

/// Register dynamic catalog entries + priority-10 `McpAutoLifecycle` mock for a
/// standalone `mcp.*` handler so `initialize`, `ping`, `notifications/initialized`,
/// `tools/list`, `resources/list`, `resources/templates/list`, `prompts/list`,
/// `GET` SSE, and `DELETE` work out of the box with zero YAML!
pub(crate) fn register_mcp_catalog_and_lifecycle(
    registry: &MockRegistry,
    mock_def: &MockDefinition,
    catalog_guards: &mut HashMap<String, Arc<McpCatalogContributor>>,
    auto_lifecycles: &mut HashMap<McpEndpointKey, String>,
) {
    if mock_def.request.mcp_matcher.is_none() {
        return;
    }

    let (endpoint_key, mcp_path) = extract_mcp_endpoint_key(&mock_def.request);
    let sessions = registry.mcp_sessions();

    // 1. Register RAII catalog contributor for `*/list` discovery
    if let Some(contrib) = build_catalog_contribution(mock_def) {
        let guard = Arc::new(sessions.register_catalog(endpoint_key.clone(), contrib));
        catalog_guards.insert(mock_def.id.to_string(), guard);
    }

    // 2. Auto-install priority-10 `McpAutoLifecycle` if no lifecycle mock exists for this endpoint
    if auto_lifecycles.contains_key(&endpoint_key) {
        return;
    }
    let has_serve_lifecycle = registry.get_all_mocks().iter().any(|m| {
        m.id.ends_with("#lifecycle") && {
            let (k, _) = extract_mcp_endpoint_key(&m.request);
            k == endpoint_key
        }
    });
    if has_serve_lifecycle {
        return;
    }

    let policy_guard =
        Arc::new(sessions.register_policy(endpoint_key.clone(), McpEndpointPolicy::default()));
    let dispatcher = McpDispatcher::new(Arc::clone(sessions), mcp_path.clone());
    let lifecycle_handler = build_lifecycle_handler(dispatcher, policy_guard);

    let host_label = endpoint_key.host.as_deref().unwrap_or("*");
    let lifecycle_id = format!("{MCP_AUTO_LIFECYCLE_PREFIX}{host_label}:{mcp_path}");

    let mut methods = SmallVec::new();
    methods.push(Method::POST);
    methods.push(Method::GET);
    methods.push(Method::DELETE);

    let lifecycle_mock = MockDefinition {
        id: lifecycle_id.as_str().into(),
        priority: MCP_AUTO_LIFECYCLE_PRIORITY,
        request: RequestMatcher {
            methods,
            host: endpoint_key.host.as_deref().map(HostMatcher::exact),
            url_patterns: SmallVec::from_elem(UrlPattern::exact(&mcp_path), 1),
            mcp_matcher: Some(McpMatcher::any()),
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
        streaming: Some(StreamingResponse::DynamicStream(lifecycle_handler)),
    };

    registry.add_mock(lifecycle_mock);
    auto_lifecycles.insert(endpoint_key, lifecycle_id);
}

/// Validate `MCP-Protocol-Version` and `Mcp-Session-Id` headers against the
/// registry's shared [`McpSessionStore`] before invoking a standalone JS `mcp.*`
/// handler, returning session headers to attach or an immediate error response.
pub(crate) fn validate_mcp_request_session(
    registry: &MockRegistry,
    mock_def: &MockDefinition,
    ctx: &RequestContext,
) -> std::result::Result<HashMap<String, String>, DynamicResponse> {
    let header_ci = |name: &str| -> Option<&str> {
        if let Some(v) = ctx.headers.get(name) {
            return Some(v.as_str());
        }
        ctx.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    };

    let (_, mcp_path) = extract_mcp_endpoint_key(&mock_def.request);
    let host = header_ci("host");
    let sessions = registry.mcp_sessions();
    let policy = sessions.policy_for(host, &mcp_path);

    let tool_schema = |name: &str| sessions.tool_input_schema(host, &mcp_path, name);
    match admit(&policy, ctx, tool_schema) {
        Ok(None) => {}
        Ok(Some(_)) => return Ok(HashMap::new()),
        Err(DynamicStreamOutcome::Buffered(refused)) => return Err(refused),
        Err(DynamicStreamOutcome::Sse { .. }) => return Ok(HashMap::new()),
    }
    if let Some(version) = header_ci("mcp-protocol-version").map(str::trim)
        && !SUPPORTED_PROTOCOL_VERSIONS.contains(&version)
    {
        let err = json_rpc_error(
            &Value::Null,
            ERR_INVALID_REQUEST,
            format!("Unsupported MCP-Protocol-Version: {version}"),
            Some(json!({ "supported": SUPPORTED_PROTOCOL_VERSIONS })),
        );
        return Err(json_error_dynamic(StatusCode::BAD_REQUEST, &err));
    }

    let mut out_headers = HashMap::new();
    if policy.sessions.enabled
        && let Some(sid) = header_ci("mcp-session-id")
            .map(str::trim)
            .filter(|s| !s.is_empty())
    {
        if let Some(sess) = sessions.get_session(host, &mcp_path, sid) {
            out_headers.insert("mcp-session-id".to_string(), sess.id.clone());
            out_headers.insert(
                "mcp-protocol-version".to_string(),
                sess.protocol_version.read().clone(),
            );
        } else {
            let err = json_rpc_error(
                &Value::Null,
                ERR_SESSION_NOT_FOUND,
                format!("Unknown or terminated MCP session: {sid}"),
                None,
            );
            return Err(json_error_dynamic(StatusCode::NOT_FOUND, &err));
        }
    }

    Ok(out_headers)
}

fn json_error_dynamic(status: StatusCode, body: &Value) -> DynamicResponse {
    let mut headers = rustc_hash::FxHashMap::default();
    headers.insert("content-type".to_string(), "application/json".to_string());
    DynamicResponse {
        status: Some(status),
        headers: Some(headers),
        body: bytes::Bytes::from(body.to_string()),
        ..DynamicResponse::default()
    }
}
