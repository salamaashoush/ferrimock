//! One [`ScriptEngine`] per script file.
//!
//! Per-file isolation makes hot reload and poison recovery trivial:
//! reloading (or recovering) a file drops its engine — the VM loop ends,
//! every `Persistent` handler frees with the runtime, and a fresh engine
//! re-evaluates just that file. No stale module cache, no cross-file
//! interference. Script state (`let counter = 0` at module scope) resets
//! on reload, matching dev-server restart semantics.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use dashmap::DashMap;

use ferrijs_bundle::CompiledModule;

use crate::template::TemplateRuntime;
use crate::types::MockDefinition;
use crate::{FerrimockError, Result, handler};

use super::bridge::{HandlerKind, build_handler_fn};
use super::engine::{ScriptEngine, ScriptEngineConfig};
use super::loader::evaluate_mock_module;
use super::slots::{
    ScriptAiFilter, ScriptGraphQLName, ScriptGraphQLOp, ScriptMcpTarget, ScriptMockKind,
    ScriptMockSpec, ScriptPath,
};

struct LoadedScript {
    /// Never read: the only strong reference, so the realm (and every
    /// `Persistent` handler in it) lives exactly as long as this file's
    /// entry; the mocks themselves hold it weakly.
    _engine: Arc<ScriptEngine>,
    root: PathBuf,
}

/// Owns the script engines behind a registry's `.js`/`.mjs` mocks.
#[derive(Default)]
pub struct ScriptHost {
    config: parking_lot::RwLock<ScriptEngineConfig>,
    /// The registry's state that `world` and `machine` work on; those of the
    /// process where there is none.
    runtime: Option<TemplateRuntime>,
    scripts: DashMap<PathBuf, LoadedScript>,
}

impl ScriptHost {
    pub fn new() -> Self {
        Self::default()
    }

    /// A host whose scripts work on `runtime`, as the templates of a registry do.
    #[must_use]
    pub fn with_runtime(runtime: TemplateRuntime) -> Self {
        Self {
            runtime: Some(runtime),
            ..Self::default()
        }
    }

    /// Replace the engine config used for subsequently (re)loaded files.
    pub fn set_config(&self, config: ScriptEngineConfig) {
        *self.config.write() = config;
    }

    /// Evaluate a script file on a fresh engine and return its mock
    /// definitions. Reloading an already-loaded path drops the previous
    /// engine first. `root` bounds what the file may import; pass the
    /// mocks directory (falls back to the file's parent for single-file
    /// loads).
    pub async fn load_file(&self, path: &Path, root: Option<&Path>) -> Result<Vec<MockDefinition>> {
        // dunce: Windows canonicalize returns \\?\-verbatim paths, which
        // module resolvers can fail to normalize as entry modules.
        let canonical = dunce::canonicalize(path)
            .map_err(|e| FerrimockError::Script(format!("{}: {e}", path.display())))?;
        let root = match root {
            Some(r) => dunce::canonicalize(r)
                .map_err(|e| FerrimockError::Script(format!("{}: {e}", r.display())))?,
            None => canonical.parent().map(Path::to_path_buf).ok_or_else(|| {
                FerrimockError::Script("script file has no parent dir".to_string())
            })?,
        };

        self.scripts.remove(&canonical);

        let config = self.config.read().clone();
        let engine = Arc::new(ScriptEngine::new(config).await?);
        if let Some(runtime) = &self.runtime {
            engine.bind(runtime.clone()).await?;
        }
        // An unchanged source tree skips both oxc transpilation and the QuickJS
        // compile through the bytecode disk cache.
        let module_name = canonical.to_string_lossy().into_owned();
        let bundle = engine
            .bundler()
            .compile(std::slice::from_ref(&canonical), &root, &module_name)
            .await?;
        let specs = evaluate_mock_module(&engine, &bundle).await?;
        let bundle = Arc::new(bundle);
        if specs.is_empty() {
            tracing::warn!(
                target: "ferrimock::script",
                "{} evaluated but registered no handlers (missing http.*/graphql.* calls?)",
                path.display()
            );
        }

        let source_file = path.to_string_lossy().into_owned();
        let defs = specs
            .into_iter()
            .map(|spec| build_mock(&engine, &bundle, spec, &source_file))
            .collect::<Result<Vec<_>>>()?;

        self.scripts.insert(
            canonical,
            LoadedScript {
                _engine: engine,
                root,
            },
        );
        Ok(defs)
    }

    /// Reload a previously loaded file with its recorded sandbox root.
    pub async fn reload_file(&self, path: &Path) -> Result<Vec<MockDefinition>> {
        let root = dunce::canonicalize(path)
            .ok()
            .and_then(|c| self.scripts.get(&c).map(|s| s.root.clone()));
        self.load_file(path, root.as_deref()).await
    }

    /// Drop the engine for a removed file (frees its handlers).
    pub fn unload_file(&self, path: &Path) {
        if let Ok(canonical) = dunce::canonicalize(path) {
            self.scripts.remove(&canonical);
        } else {
            // Deleted files can no longer canonicalize; match by suffix.
            self.scripts
                .retain(|loaded, _| !loaded.ends_with(path) && loaded != path);
        }
    }
}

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

fn build_mock(
    engine: &Arc<ScriptEngine>,
    bundle: &Arc<CompiledModule>,
    spec: ScriptMockSpec,
    source_file: &str,
) -> Result<MockDefinition> {
    match spec.kind {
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
                Arc::downgrade(engine),
                spec.slot,
                Arc::clone(bundle),
                upstream_url,
            );
            let (pattern, regex) = match path {
                ScriptPath::Pattern(p) => (p, None),
                ScriptPath::Regex { source, flags } => {
                    let re = compile_js_regex(&source, &flags).map_err(|e| {
                        FerrimockError::Script(format!(
                            "{source_file}: invalid RegExp path /{source}/{flags}: {e}"
                        ))
                    })?;
                    ("*".to_string(), Some(re))
                }
            };
            let mut mock = handler::http::get(&pattern, streaming_stub("sse"));
            if let Some(re) = regex {
                mock.request.url_patterns =
                    smallvec::SmallVec::from_elem(crate::types::UrlPattern::Regex(re), 1);
            }
            mock.streaming = Some(crate::types::StreamingResponse::SseHandler(handler));
            mock.once = spec.once;
            mock.source_file = Some(source_file.to_string());
            return Ok(mock);
        }
        ScriptMockKind::Ws { ref path } => {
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
                    let re = compile_js_regex(source, flags).map_err(|e| {
                        FerrimockError::Script(format!(
                            "{source_file}: invalid RegExp link /{source}/{flags}: {e}"
                        ))
                    })?;
                    ("*".to_string(), Some(re), None)
                }
            };
            let handler = super::bridge_streaming::build_ws_handler_fn(
                Arc::downgrade(engine),
                spec.slot,
                Arc::clone(bundle),
                upstream_url,
            );
            let mut mock = handler::http::get(&pattern, streaming_stub("ws"));
            if let Some(re) = href_regex {
                mock.request.url_patterns =
                    smallvec::SmallVec::from_elem(crate::types::UrlPattern::HrefRegex(re), 1);
            }
            let upgrade =
                crate::types::HeaderMatcher::regex(http::header::UPGRADE, "(?i)^websocket$")
                    .map_err(|e| FerrimockError::Script(format!("upgrade matcher: {e}")))?;
            mock.request.header_matchers.push(upgrade);
            mock.streaming = Some(crate::types::StreamingResponse::WsHandler(handler));
            mock.source_file = Some(source_file.to_string());
            return Ok(mock);
        }
        ScriptMockKind::Mcp {
            target,
            endpoint,
            meta,
            times,
            id,
        } => {
            let stream_fn = super::bridge_streaming::build_mcp_stream_handler_fn(
                Arc::downgrade(engine),
                spec.slot,
                Arc::clone(bundle),
            );
            let mut mock = build_mcp_mock_from_target(target, streaming_stub("mcp"), source_file)?;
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
            mock.once = spec.once;
            mock.times = times;
            if let Some(custom_id) = id {
                mock.id = custom_id.into();
            }
            mock.source_file = Some(source_file.to_string());
            return Ok(mock);
        }
        ScriptMockKind::Ai {
            protocol,
            filter,
            endpoint,
            times,
            id,
        } => {
            let stream_fn = super::bridge_streaming::build_ai_stream_handler_fn(
                Arc::downgrade(engine),
                spec.slot,
                Arc::clone(bundle),
                protocol,
            );
            let matcher = build_ai_matcher_from_filter(protocol, &filter)?;
            let mut mock = handler::http::post("*", streaming_stub("ai"));
            mock.request.ai_matcher = Some(matcher);
            if let Some(ep) = endpoint {
                apply_graphql_endpoint(&mut mock, &ep);
            }
            mock.streaming = Some(crate::types::StreamingResponse::DynamicStream(stream_fn));
            mock.once = spec.once;
            mock.times = times;
            if let Some(custom_id) = id {
                mock.id = custom_id.into();
            }
            mock.source_file = Some(source_file.to_string());
            return Ok(mock);
        }
        _ => {}
    }

    let kind = match spec.kind {
        ScriptMockKind::Http { .. } => HandlerKind::Http,
        ScriptMockKind::GraphQL { .. } => HandlerKind::GraphQL,
        ScriptMockKind::Mcp { .. }
        | ScriptMockKind::Ai { .. }
        | ScriptMockKind::Sse { .. }
        | ScriptMockKind::Ws { .. } => {
            return Err(FerrimockError::Script(
                "streaming spec in http/graphql path".to_string(),
            ));
        }
    };
    let handler_fn = build_handler_fn(
        Arc::downgrade(engine),
        spec.slot,
        Arc::clone(bundle),
        kind,
        spec.is_generator,
    );

    let mut mock = match spec.kind {
        ScriptMockKind::Http { method, path } => {
            let (pattern, regex) = match path {
                ScriptPath::Pattern(p) => (p, None),
                ScriptPath::Regex { source, flags } => {
                    let re = compile_js_regex(&source, &flags).map_err(|e| {
                        FerrimockError::Script(format!(
                            "{source_file}: invalid RegExp path /{source}/{flags}: {e}"
                        ))
                    })?;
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
                mock.request.url_patterns =
                    smallvec::SmallVec::from_elem(crate::types::UrlPattern::Regex(re), 1);
            }
            mock
        }
        ScriptMockKind::Mcp { .. }
        | ScriptMockKind::Ai { .. }
        | ScriptMockKind::Sse { .. }
        | ScriptMockKind::Ws { .. } => {
            return Err(FerrimockError::Script(
                "streaming spec in http/graphql path".to_string(),
            ));
        }
        ScriptMockKind::GraphQL {
            operation_type,
            operation_name,
            endpoint,
        } => {
            let mut mock = match (operation_type, operation_name) {
                (ScriptGraphQLOp::Query, Some(ScriptGraphQLName::Exact(name))) => {
                    handler::graphql::query(&name, handler_fn)
                }
                (ScriptGraphQLOp::Mutation, Some(ScriptGraphQLName::Exact(name))) => {
                    handler::graphql::mutation(&name, handler_fn)
                }
                (ScriptGraphQLOp::Query, Some(ScriptGraphQLName::Regex { source, flags })) => {
                    let re = compile_js_regex(&source, &flags).map_err(|e| {
                        FerrimockError::Script(format!(
                            "{source_file}: invalid RegExp operation name /{source}/{flags}: {e}"
                        ))
                    })?;
                    handler::graphql::query_regex(re, handler_fn)
                }
                (ScriptGraphQLOp::Mutation, Some(ScriptGraphQLName::Regex { source, flags })) => {
                    let re = compile_js_regex(&source, &flags).map_err(|e| {
                        FerrimockError::Script(format!(
                            "{source_file}: invalid RegExp operation name /{source}/{flags}: {e}"
                        ))
                    })?;
                    handler::graphql::mutation_regex(re, handler_fn)
                }
                _ => handler::graphql::operation(handler_fn),
            };
            if let Some(endpoint) = endpoint {
                apply_graphql_endpoint(&mut mock, &endpoint);
            }
            mock
        }
    };
    mock.once = spec.once;
    mock.source_file = Some(source_file.to_string());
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
/// `m`, `s`) mapped to the regex crate's inline flags.
fn compile_js_regex(source: &str, flags: &str) -> Result<regex::Regex, regex::Error> {
    if flags.is_empty() {
        regex::Regex::new(source)
    } else {
        regex::Regex::new(&format!("(?{flags}){source}"))
    }
}

fn build_mcp_mock_from_target(
    target: ScriptMcpTarget,
    stub: crate::types::HandlerFn,
    source_file: &str,
) -> Result<MockDefinition> {
    use crate::types::{McpMatcher, McpPattern};

    let matcher = match target {
        ScriptMcpTarget::Tool(ScriptGraphQLName::Exact(name)) => McpMatcher {
            tool: Some(McpPattern::parse(&name, false)?),
            ..McpMatcher::default()
        },
        ScriptMcpTarget::Tool(ScriptGraphQLName::Regex { source, flags }) => {
            let re = compile_js_regex(&source, &flags).map_err(|e| {
                FerrimockError::Script(format!(
                    "{source_file}: invalid RegExp MCP tool /{source}/{flags}: {e}"
                ))
            })?;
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
            let re = compile_js_regex(&source, &flags).map_err(|e| {
                FerrimockError::Script(format!(
                    "{source_file}: invalid RegExp MCP prompt /{source}/{flags}: {e}"
                ))
            })?;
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
            let re = compile_js_regex(&source, &flags).map_err(|e| {
                FerrimockError::Script(format!(
                    "{source_file}: invalid RegExp MCP method /{source}/{flags}: {e}"
                ))
            })?;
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
