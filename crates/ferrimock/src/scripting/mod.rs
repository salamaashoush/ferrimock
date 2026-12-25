//! JS-scripted mock handlers on the ferrijs QuickJS runtime.
//!
//! Lets `.js`/`.mjs`/`.ts`/`.mts` files in a mocks directory define
//! MSW-style handlers (`http.get('/api/users/:id', handler)`) that run
//! without Node: the CLI server, the library, and any Rust embedder
//! execute them on an in-process realm.
//!
//! Matching never touches JS -- a scripted mock is a normal
//! [`crate::types::MockDefinition`] whose body is
//! [`crate::types::BodySource::Handler`]; only response generation for
//! an already-matched request crosses into the realm.

mod bindings;
mod bridge;
mod bridge_streaming;
mod engine;
mod host;
mod loader;
mod slots;

pub use engine::{FerrimockExtension, ScriptEngine, ScriptEngineConfig};
pub use host::ScriptHost;

use std::sync::Arc;

use ferrijs::js::{Ctx, Object};
use ferrijs::{VmHandle, vm_try};

use crate::engine::MockRegistry;
use crate::types::{HandlerFn, HostMatcher, MockDefinition, RequestContext, UrlPattern};
use crate::{FerrimockError, Result, handler};

use self::bridge::HandlerKind;
use self::slots::{
    HandlerSlots, ScriptAiFilter, ScriptGraphQLName, ScriptGraphQLOp, ScriptMcpTarget,
    ScriptMockKind, ScriptMockSpec, ScriptPath, with_slots,
};

/// Bind a specific [`crate::core::machine::Machines`] instance to an embedder's
/// QuickJS context so `machine.*` globals operate on that instance rather than
/// the process-global singleton.
pub fn bind_machines(ctx: &Ctx<'_>, machines: Arc<crate::core::machine::Machines>) {
    bindings::machine::bind_machines(ctx, machines);
}

/// Have the global `world` of an embedder's QuickJS context be `world` instead of
/// the one of the process. Bind it before a script runs.
pub fn bind_world(ctx: &Ctx<'_>, world: Arc<crate::core::World>) {
    bindings::world::bind_world(ctx, world);
}

/// A `world` object that reads and writes `world`, whatever the realm is bound to.
///
/// For an embedder with several worlds in one realm: put it on the object that
/// stands for one of them, such as a browser context.
pub fn world_object<'js>(
    ctx: &Ctx<'js>,
    world: Arc<crate::core::World>,
) -> ferrijs::js::Result<Object<'js>> {
    bindings::world::world_object(ctx, world)
}

/// A `machine` object that works on `machines`, whatever the realm is bound to.
///
/// The counterpart of [`world_object`]. Guards set on it are for these machines
/// only.
pub fn machine_object<'js>(
    ctx: &Ctx<'js>,
    machines: Arc<crate::core::machine::Machines>,
) -> ferrijs::js::Result<Object<'js>> {
    bindings::machine::machine_object(ctx, machines)
}

/// Drain every `http.*` / `graphql.*` handler registered in `ctx` (by a script
/// running in an embedder's own [`ferrijs::Runtime`] with [`FerrimockExtension`])
/// and install them as live [`MockDefinition`]s in `registry`.
///
/// Also binds `registry.machines()` to `ctx` so `machine.*` calls in that VM
/// share the registry's state machines, and `registry.world()` unless the realm
/// has a world already ([`bind_world`]).
///
/// Returns the number of mocks added to `registry`.
#[allow(clippy::needless_pass_by_value)]
pub fn drain_registered_mocks(
    ctx: &Ctx<'_>,
    vm: VmHandle,
    registry: &MockRegistry,
) -> Result<usize> {
    bind_machines(ctx, Arc::clone(registry.machines()));
    bindings::world::bind_registry_world(ctx, registry.world());
    let specs = with_slots(ctx, HandlerSlots::drain_specs);

    let mut count = 0usize;
    for spec in specs {
        let mock = build_embedded_mock(&vm, spec)?;
        registry.add_mock(mock);
        count += 1;
    }
    Ok(count)
}

/// Drop the pending mock specs and the JS handlers that [`FerrimockExtension`]
/// keeps in `ctx`.
///
/// Call it between tests that share a [`ferrijs::Runtime`], so that old handler
/// closures are released. The next registry that is filled then gives the realm
/// its world, unless [`bind_world`] chose one.
pub fn clear_registered_mocks(ctx: &Ctx<'_>) -> Result<()> {
    bindings::world::release_registry_world(ctx);
    with_slots(ctx, |slots| {
        *slots = HandlerSlots::default();
    });
    Ok(())
}

fn build_embedded_handler_fn(
    vm: VmHandle,
    slot: u64,
    kind: HandlerKind,
    is_generator: bool,
) -> HandlerFn {
    Arc::new(move |request: RequestContext| {
        let vm = vm.clone();
        Box::pin(async move {
            let outcome = vm_try!(vm => |ctx| {
                bridge::answer(ctx, slot, kind, is_generator, request).await
            })
            .await;
            outcome.map_err(FerrimockError::from)
        })
    })
}

fn compile_embedded_js_regex(source: &str, flags: &str) -> Result<regex::Regex> {
    let pattern = if flags.is_empty() {
        source.to_string()
    } else {
        format!("(?{flags}){source}")
    };
    regex::Regex::new(&pattern)
        .map_err(|e| FerrimockError::Script(format!("invalid RegExp /{source}/{flags}: {e}")))
}

fn build_embedded_mock(vm: &VmHandle, spec: ScriptMockSpec) -> Result<MockDefinition> {
    let kind = match spec.kind {
        ScriptMockKind::Http { .. } => HandlerKind::Http,
        ScriptMockKind::GraphQL { .. } => HandlerKind::GraphQL,
        ScriptMockKind::Mcp { .. } => HandlerKind::Mcp,
        ScriptMockKind::Ai { .. } => HandlerKind::Ai,
        ScriptMockKind::Sse { .. } | ScriptMockKind::Ws { .. } => {
            return Err(FerrimockError::Script(
                "drain_registered_mocks currently supports http.*, graphql.*, mcp.*, and ai.* handlers"
                    .to_string(),
            ));
        }
    };

    let handler_fn = build_embedded_handler_fn(vm.clone(), spec.slot, kind, spec.is_generator);

    let mut mock = match spec.kind {
        ScriptMockKind::Http { method, path } => {
            let (pattern, regex) = match path {
                ScriptPath::Pattern(p) => (p, None),
                ScriptPath::Regex { source, flags } => (
                    "*".to_string(),
                    Some(compile_embedded_js_regex(&source, &flags)?),
                ),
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
                mock.request.url_patterns = smallvec::SmallVec::from_elem(UrlPattern::Regex(re), 1);
            }
            mock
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
                    let re = compile_embedded_js_regex(&source, &flags)?;
                    handler::graphql::query_regex(re, handler_fn)
                }
                (ScriptGraphQLOp::Mutation, Some(ScriptGraphQLName::Regex { source, flags })) => {
                    let re = compile_embedded_js_regex(&source, &flags)?;
                    handler::graphql::mutation_regex(re, handler_fn)
                }
                _ => handler::graphql::operation(handler_fn),
            };
            if let Some(endpoint) = endpoint {
                let (host, path) = match UrlPattern::split_absolute_url(&endpoint) {
                    Some((host, path)) => (Some(host), path),
                    None => (None, endpoint.as_str()),
                };
                mock.request.url_patterns =
                    smallvec::SmallVec::from_elem(UrlPattern::exact(path), 1);
                if let Some(host) = host {
                    mock.request.host = Some(HostMatcher::exact(host));
                }
            }
            mock
        }
        ScriptMockKind::Mcp {
            target,
            endpoint,
            meta,
            times,
            id,
        } => {
            let mut mock = match target {
                ScriptMcpTarget::Tool(ScriptGraphQLName::Exact(name)) => {
                    handler::mcp::tool(&name, handler_fn)
                }
                ScriptMcpTarget::Tool(ScriptGraphQLName::Regex { source, flags }) => {
                    let re = compile_embedded_js_regex(&source, &flags)?;
                    handler::mcp::tool_regex(re, handler_fn)
                }
                ScriptMcpTarget::Resource(uri) => handler::mcp::resource(&uri, handler_fn),
                ScriptMcpTarget::Prompt(ScriptGraphQLName::Exact(name)) => {
                    handler::mcp::prompt(&name, handler_fn)
                }
                ScriptMcpTarget::Prompt(ScriptGraphQLName::Regex { source, flags }) => {
                    let re = compile_embedded_js_regex(&source, &flags)?;
                    let mut m = handler::mcp::method("*", handler_fn);
                    m.request.mcp_matcher = Some(crate::types::McpMatcher {
                        prompt: Some(crate::types::McpPattern::Regex(re)),
                        ..crate::types::McpMatcher::default()
                    });
                    m
                }
                ScriptMcpTarget::Method(ScriptGraphQLName::Exact(m)) => {
                    handler::mcp::method(&m, handler_fn)
                }
                ScriptMcpTarget::Method(ScriptGraphQLName::Regex { source, flags }) => {
                    let re = compile_embedded_js_regex(&source, &flags)?;
                    let mut m = handler::mcp::method("*", handler_fn);
                    m.request.mcp_matcher = Some(crate::types::McpMatcher {
                        method: Some(crate::types::McpPattern::Regex(re)),
                        ..crate::types::McpMatcher::default()
                    });
                    m
                }
            };
            if let Some(endpoint) = endpoint {
                handler::apply_endpoint_scope(&mut mock, &endpoint);
            }
            if let Some(m) = meta
                && let Ok(val) = serde_json::to_value(m.as_ref())
            {
                mock.vars
                    .get_or_insert_with(serde_json::Map::new)
                    .insert("__ferrimock_mcp_meta".to_string(), val);
            }
            mock.times = times;
            if let Some(custom_id) = id {
                mock.id = custom_id.into();
            }
            mock
        }
        ScriptMockKind::Ai {
            protocol,
            filter,
            endpoint,
            times,
            id,
        } => {
            let matcher = build_embedded_ai_matcher(protocol, &filter)?;
            let mut mock = handler::ai::matching(protocol, matcher, handler_fn);
            if let Some(endpoint) = endpoint {
                handler::apply_endpoint_scope(&mut mock, &endpoint);
            }
            mock.times = times;
            if let Some(custom_id) = id {
                mock.id = custom_id.into();
            }
            mock
        }
        ScriptMockKind::Sse { .. } | ScriptMockKind::Ws { .. } => {
            return Err(FerrimockError::Script(
                "drain_registered_mocks currently supports http.*, graphql.*, mcp.*, and ai.* handlers"
                    .to_string(),
            ));
        }
    };
    mock.once = spec.once;
    Ok(mock)
}

fn build_embedded_ai_matcher(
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
