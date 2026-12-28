//! The mock that a call of `http.*`, `graphql.*`, `mcp.*`, `ai.*`, `sse` or
//! `ws.link` in a script stands for.

use std::sync::Arc;

use crate::types::MockDefinition;
use crate::{FerrimockError, Result, handler};

use super::bridge::{HandlerKind, build_handler_fn};
use super::realm::Realm;
use super::slots::{
    ScriptAiFilter, ScriptGraphQLName, ScriptGraphQLOp, ScriptMcpTarget, ScriptMockKind,
    ScriptMockSpec, ScriptPath,
};

/// Placeholder body for streaming mocks: the serve layer branches on
/// `streaming` before response generation, so this only runs if a
/// streaming mock is invoked through a non-streaming code path.
fn streaming_stub(kind: &'static str) -> crate::types::HandlerFn {
    Arc::new(move |_ctx| {
        Box::pin(async move {
            Err(FerrimockError::Script(format!(
                "{kind} mock invoked as a plain HTTP handler"
            )))
        })
    })
}

/// The mock that `spec` describes, whose handler runs in `realm`.
pub(super) fn build_mock(realm: &Realm, spec: ScriptMockSpec) -> Result<MockDefinition> {
    let mut mock = match spec.kind {
        ScriptMockKind::Http { method, path } => {
            let handler_fn = build_handler_fn(
                realm.clone(),
                spec.slot,
                HandlerKind::Http,
                spec.is_generator,
            );
            let (pattern, regex) = match path {
                ScriptPath::Pattern(p) => (p, None),
                ScriptPath::Regex { source, flags } => {
                    let re = compile_js_regex(&source, &flags, "path")?;
                    ("*".to_string(), Some(re))
                }
            };
            let mut mock = match method.as_deref() {
                Some("GET") => handler::http::get(&pattern, handler_fn),
                Some("POST") => handler::http::post(&pattern, handler_fn),
                Some("PUT") => handler::http::put(&pattern, handler_fn),
                Some("DELETE") => handler::http::delete(&pattern, handler_fn),
                Some("PATCH") => handler::http::patch(&pattern, handler_fn),
                Some("HEAD") => handler::http::head(&pattern, handler_fn),
                Some("OPTIONS") => handler::http::options(&pattern, handler_fn),
                _ => handler::http::all(&pattern, handler_fn),
            };
            if let Some(re) = regex {
                mock.request.url_patterns = smallvec::SmallVec::from_elem(
                    crate::types::UrlPattern::HrefRegex(re.into()),
                    1,
                );
            }
            mock
        }
        ScriptMockKind::GraphQL {
            operation_type,
            operation_name,
            endpoint,
        } => {
            let handler_fn = build_handler_fn(
                realm.clone(),
                spec.slot,
                HandlerKind::GraphQL,
                spec.is_generator,
            );
            let mut mock = match (operation_type, operation_name) {
                (ScriptGraphQLOp::Query, Some(ScriptGraphQLName::Exact(name))) => {
                    handler::graphql::query(&name, handler_fn)
                }
                (ScriptGraphQLOp::Mutation, Some(ScriptGraphQLName::Exact(name))) => {
                    handler::graphql::mutation(&name, handler_fn)
                }
                (ScriptGraphQLOp::Query, Some(ScriptGraphQLName::Regex { source, flags })) => {
                    let re = compile_js_regex(&source, &flags, "operation name")?;
                    handler::graphql::query_regex(re, handler_fn)
                }
                (ScriptGraphQLOp::Mutation, Some(ScriptGraphQLName::Regex { source, flags })) => {
                    let re = compile_js_regex(&source, &flags, "operation name")?;
                    handler::graphql::mutation_regex(re, handler_fn)
                }
                _ => handler::graphql::operation(handler_fn),
            };
            if let Some(endpoint) = endpoint {
                apply_graphql_endpoint(&mut mock, &endpoint);
            }
            mock
        }
        ScriptMockKind::Ready(mock) => {
            let mut mock = Arc::unwrap_or_clone(mock);
            mock.source_file = realm.source_file().map(str::to_string);
            return Ok(mock);
        }
        ScriptMockKind::Sse { path } => {
            // Absolute http(s) paths double as the real endpoint
            // `server.connect()` dials for passthrough.
            let upstream_url = match &path {
                ScriptPath::Pattern(p) if p.starts_with("http://") || p.starts_with("https://") => {
                    Some(p.clone())
                }
                _ => None,
            };
            let handler = super::bridge_streaming::build_sse_handler_fn(
                realm.clone(),
                spec.slot,
                upstream_url,
            );
            let (pattern, regex) = match path {
                ScriptPath::Pattern(p) => (p, None),
                ScriptPath::Regex { source, flags } => {
                    let re = compile_js_regex(&source, &flags, "path")?;
                    ("*".to_string(), Some(re))
                }
            };
            let mut mock = handler::http::get(&pattern, streaming_stub("sse"));
            if let Some(re) = regex {
                mock.request.url_patterns = smallvec::SmallVec::from_elem(
                    crate::types::UrlPattern::HrefRegex(re.into()),
                    1,
                );
            }
            mock.streaming = Some(crate::types::StreamingResponse::SseHandler(handler));
            mock
        }
        ScriptMockKind::Ws { path } => {
            // Absolute ws:// URLs get a Host matcher via the http handler
            // builder's absolute-URL splitting; the link URL is kept for
            // server.connect() passthrough. RegExp links match the bare
            // path plus ws(s)://host/path reconstructions (MSW's href
            // idiom) and have no dialable upstream.
            let (pattern, href_regex, upstream_url) = match path {
                ScriptPath::Pattern(url) => {
                    let absolute = url.starts_with("ws://") || url.starts_with("wss://");
                    let pattern = url
                        .replacen("ws://", "http://", 1)
                        .replacen("wss://", "https://", 1);
                    (pattern, None, absolute.then(|| url.clone()))
                }
                ScriptPath::Regex { source, flags } => {
                    let re = compile_js_regex(&source, &flags, "link")?;
                    ("*".to_string(), Some(re), None)
                }
            };
            let handler = super::bridge_streaming::build_ws_handler_fn(
                realm.clone(),
                spec.slot,
                upstream_url,
            );
            let mut mock = handler::http::get(&pattern, streaming_stub("ws"));
            if let Some(re) = href_regex {
                mock.request.url_patterns = smallvec::SmallVec::from_elem(
                    crate::types::UrlPattern::HrefRegex(re.into()),
                    1,
                );
            }
            let upgrade =
                crate::types::HeaderMatcher::regex(http::header::UPGRADE, "(?i)^websocket$")
                    .map_err(|e| FerrimockError::Script(format!("upgrade matcher: {e}")))?;
            mock.request.header_matchers.push(upgrade);
            mock.streaming = Some(crate::types::StreamingResponse::WsHandler(handler));
            mock
        }
        ScriptMockKind::Mcp {
            target,
            endpoint,
            meta,
            id,
        } => {
            let stream_fn =
                super::bridge_streaming::build_mcp_stream_handler_fn(realm.clone(), spec.slot);
            let mut mock = build_mcp_mock_from_target(target, streaming_stub("mcp"))?;
            if let Some(ep) = endpoint {
                apply_graphql_endpoint(&mut mock, &ep);
            }
            if let Some(m) = meta
                && let Ok(val) = serde_json::to_value(m.as_ref())
            {
                mock.vars
                    .get_or_insert_with(serde_json::Map::new)
                    .insert("__ferrimock_mcp_meta".to_string(), val);
            }
            mock.streaming = Some(crate::types::StreamingResponse::DynamicStream(stream_fn));
            if let Some(custom_id) = id {
                mock.id = custom_id.into();
            }
            mock
        }
        ScriptMockKind::Ai {
            protocol,
            filter,
            endpoint,
            id,
        } => {
            let stream_fn = super::bridge_streaming::build_ai_stream_handler_fn(
                realm.clone(),
                spec.slot,
                protocol,
            );
            let matcher = build_ai_matcher_from_filter(protocol, &filter)?;
            let mut mock = handler::http::post("*", streaming_stub("ai"));
            mock.request.ai_matcher = Some(matcher);
            if let Some(ep) = endpoint {
                apply_graphql_endpoint(&mut mock, &ep);
            }
            mock.streaming = Some(crate::types::StreamingResponse::DynamicStream(stream_fn));
            if let Some(custom_id) = id {
                mock.id = custom_id.into();
            }
            mock
        }
    };
    if spec.times.is_some() {
        mock.times = spec.times;
    }
    mock.source_file = realm.source_file().map(str::to_string);
    Ok(mock)
}

/// Scope a `graphql.link` mock to its endpoint: exact path pattern plus a
/// first-class host matcher for absolute URLs.
fn apply_graphql_endpoint(mock: &mut MockDefinition, endpoint: &str) {
    use crate::types::{HostMatcher, UrlPattern};

    let (host, path) = match UrlPattern::split_absolute_url(endpoint) {
        Some((host, path)) => (Some(host), path),
        None => (None, endpoint),
    };
    mock.request.url_patterns = smallvec::SmallVec::from_elem(UrlPattern::exact(path), 1);
    if let Some(host) = host {
        mock.request.host = Some(HostMatcher::exact(host));
    }
}

/// Compile a JS RegExp source with its matching-relevant flags (`i`,
/// `m`, `s`) mapped to the regex crate's inline flags. `what` is what it
/// matches, for the error.
fn compile_js_regex(source: &str, flags: &str, what: &str) -> Result<regex::Regex> {
    let pattern = if flags.is_empty() {
        std::borrow::Cow::Borrowed(source)
    } else {
        format!("(?{flags}){source}").into()
    };
    regex::Regex::new(&pattern).map_err(|e| {
        FerrimockError::Script(format!("invalid RegExp {what} /{source}/{flags}: {e}"))
    })
}

fn build_mcp_mock_from_target(
    target: ScriptMcpTarget,
    stub: crate::types::HandlerFn,
) -> Result<MockDefinition> {
    use crate::types::{McpMatcher, McpPattern};

    let matcher = match target {
        ScriptMcpTarget::Tool(ScriptGraphQLName::Exact(name)) => McpMatcher {
            tool: Some(McpPattern::parse(&name, false)?),
            ..McpMatcher::default()
        },
        ScriptMcpTarget::Tool(ScriptGraphQLName::Regex { source, flags }) => {
            let re = compile_js_regex(&source, &flags, "MCP tool")?;
            McpMatcher {
                tool: Some(McpPattern::Regex(re)),
                ..McpMatcher::default()
            }
        }
        ScriptMcpTarget::Resource(uri) => McpMatcher {
            resource: Some(McpPattern::parse(&uri, true)?),
            ..McpMatcher::default()
        },
        ScriptMcpTarget::Prompt(ScriptGraphQLName::Exact(name)) => McpMatcher {
            prompt: Some(McpPattern::parse(&name, false)?),
            ..McpMatcher::default()
        },
        ScriptMcpTarget::Prompt(ScriptGraphQLName::Regex { source, flags }) => {
            let re = compile_js_regex(&source, &flags, "MCP prompt")?;
            McpMatcher {
                prompt: Some(McpPattern::Regex(re)),
                ..McpMatcher::default()
            }
        }
        ScriptMcpTarget::Method(ScriptGraphQLName::Exact(m)) => {
            if m == "*" {
                McpMatcher::any()
            } else {
                McpMatcher {
                    method: Some(McpPattern::parse(&m, false)?),
                    ..McpMatcher::default()
                }
            }
        }
        ScriptMcpTarget::Method(ScriptGraphQLName::Regex { source, flags }) => {
            let re = compile_js_regex(&source, &flags, "MCP method")?;
            McpMatcher {
                method: Some(McpPattern::Regex(re)),
                ..McpMatcher::default()
            }
        }
    };

    let mut mock = handler::http::post("*", stub);
    mock.request.mcp_matcher = Some(matcher);
    Ok(mock)
}

fn build_ai_matcher_from_filter(
    protocol: crate::config::ai::AiProtocol,
    filter: &ScriptAiFilter,
) -> Result<crate::types::AiMatcher> {
    use crate::types::{AiMatcher, AiStringPattern, AiTextPattern};

    Ok(AiMatcher {
        protocol: Some(protocol),
        model: filter
            .model
            .as_deref()
            .map(AiStringPattern::parse)
            .transpose()?,
        prompt: filter
            .prompt
            .as_deref()
            .map(AiTextPattern::parse)
            .transpose()?,
        system: filter
            .system
            .as_deref()
            .map(AiTextPattern::parse)
            .transpose()?,
        tool_result: filter
            .tool_result
            .as_deref()
            .map(AiStringPattern::parse)
            .transpose()?,
        has_tool_result: filter.has_tool_result,
        stream: filter.stream,
    })
}
