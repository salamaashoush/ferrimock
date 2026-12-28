//! Template rendering API

use crate::core::PersistenceStore;
use crate::core::World;
use crate::core::machine::Machines;
use crate::types::RequestContext;
use rustc_hash::FxHashMap;
use std::cell::RefCell;
use std::sync::Arc;
use tera::Context;

use super::engine::{TEMPLATE_ENGINE, VALIDATION_ENGINE};
use super::error::TemplateError;

/// Registry-scoped state handles bound during template rendering.
///
/// Installed per-thread via [`ScopedTemplateRuntime::enter`] around synchronous
/// template evaluation so `entity_*`, `machine_*`, and `store_*` template
/// functions read and mutate the active registry's isolated state instead of
/// colliding on process-global singletons.
#[derive(Clone)]
pub struct TemplateRuntime {
    pub world: Arc<World>,
    pub machines: Arc<Machines>,
    pub persistence_store: Arc<PersistenceStore>,
}

thread_local! {
    static ACTIVE_RUNTIME: RefCell<Option<TemplateRuntime>> = const { RefCell::new(None) };
}

/// Thread-local RAII guard that binds a [`TemplateRuntime`] for the duration of
/// a synchronous template render and restores any outer binding on drop.
pub struct ScopedTemplateRuntime {
    previous: Option<TemplateRuntime>,
}

impl ScopedTemplateRuntime {
    /// Bind `runtime` as the active template runtime on the current thread.
    #[must_use]
    pub fn enter(runtime: TemplateRuntime) -> Self {
        let previous = ACTIVE_RUNTIME.with(|slot| slot.borrow_mut().replace(runtime));
        Self { previous }
    }
}

impl Drop for ScopedTemplateRuntime {
    fn drop(&mut self) {
        let previous = self.previous.take();
        ACTIVE_RUNTIME.with(|slot| {
            *slot.borrow_mut() = previous;
        });
    }
}

/// Active [`World`] for template functions: registry-scoped if bound, else process-global.
pub fn current_world() -> Arc<World> {
    ACTIVE_RUNTIME.with(|slot| {
        slot.borrow()
            .as_ref()
            .map_or_else(crate::core::global_world, |rt| Arc::clone(&rt.world))
    })
}

/// Active [`Machines`] for template functions: registry-scoped if bound, else process-global.
pub fn current_machines() -> Arc<Machines> {
    ACTIVE_RUNTIME.with(|slot| {
        slot.borrow()
            .as_ref()
            .map_or_else(super::get_global_machines, |rt| Arc::clone(&rt.machines))
    })
}

/// Active [`PersistenceStore`] for template functions: registry-scoped if bound, else process-global.
pub fn current_persistence_store() -> Arc<PersistenceStore> {
    ACTIVE_RUNTIME.with(|slot| {
        slot.borrow()
            .as_ref()
            .map_or_else(super::get_global_persistence_store, |rt| {
                Arc::clone(&rt.persistence_store)
            })
    })
}

/// Build a Tera context from a RequestContext, skipping empty/None fields.
fn build_tera_context(template: &str, context: &RequestContext) -> Context {
    let mut tera_context = Context::new();
    if !context.method.is_empty() {
        tera_context.insert("method", &context.method);
    }
    if !context.uri.is_empty() {
        tera_context.insert("uri", &context.uri);
    }
    if !context.path.is_empty() {
        tera_context.insert("path", &context.path);
    }
    // Always there, if only as empty maps, so that `query.page | default(...)`
    // works on a request without a query.
    tera_context.insert("captures", &context.decoded_captures());
    tera_context.insert("query", &context.decoded_query());
    tera_context.insert("headers", &context.headers);
    if let Some(body) = &context.body
        && template.contains("body")
    {
        tera_context.insert("body", body);
    }
    if ["form", "files"].iter().any(|name| template.contains(name)) {
        let body = context.body_as_bytes().unwrap_or_default();
        let (form, files) = crate::uploads::for_template(body);
        tera_context.insert_value("form", super::convert::to_tera(form));
        tera_context.insert_value("files", super::convert::to_tera(files));
    }
    if let Some(body_json) = &context.body_json {
        // JSON values go through the explicit converter, never serde: see
        // `super::convert`.
        tera_context.insert_value("body_json", super::convert::to_tera_ref(body_json));
    }
    if let Some(vars) = &context.vars {
        if let Some(mcp) = vars.get("mcp") {
            tera_context.insert_value("mcp", super::convert::to_tera_ref(mcp));
        }
        if let Some(args) = vars.get("args") {
            tera_context.insert_value("args", super::convert::to_tera_ref(args));
        }
        tera_context.insert_value(
            "vars",
            super::convert::to_tera(serde_json::Value::Object(vars.clone())),
        );
    }
    tera_context
}

/// Install the seeded stream a render draws its fake data from. Each mock gets
/// its own stream so responses stay reproducible however requests interleave;
/// unnamed templates share one. No-op unless a global seed is set.
fn seed_scope(mock_id: Option<&str>) -> crate::fake_data::rng::SeedScope {
    crate::fake_data::rng::scope(mock_id.unwrap_or("<anonymous>"))
}

/// Render a template that makes up part of a URL.
///
/// What it takes from the request's own URL goes in as it was sent. Decoded, an
/// id with a `%2F` in it would become two segments.
pub fn render_url_template(template: &str, context: &RequestContext) -> crate::Result<String> {
    let keep = |values: &FxHashMap<String, String>| {
        values
            .iter()
            .map(|(name, value)| {
                let value = value.replace('%', "%25").replace('+', "%2B");
                (name.clone(), value)
            })
            .collect()
    };
    let context = RequestContext {
        captures: keep(&context.captures),
        query: keep(&context.query),
        ..context.clone()
    };
    render_template(template, &context)
}

/// Render a template string with the given request context (uses thread-local engine)
pub fn render_template(template: &str, context: &RequestContext) -> crate::Result<String> {
    render_template_with_id(template, context, None)
}

/// Render a template with an optional mock ID for better error messages
pub fn render_template_with_id(
    template: &str,
    context: &RequestContext,
    mock_id: Option<&str>,
) -> crate::Result<String> {
    let _seeded = seed_scope(mock_id);
    TEMPLATE_ENGINE.with(|engine| {
        let mut engine = engine.borrow_mut();
        let tera_context = build_tera_context(template, context);

        engine
            .render(template, &tera_context)
            .map_err(|e| match mock_id {
                Some(id) => crate::FerrimockError::Template(format!("[Mock: {id}] {e}")),
                None => e,
            })
    })
}

/// Render a template with a pre-computed hash (skips hashing the template string)
pub fn render_template_with_hash(
    template: &str,
    hash: u64,
    context: &RequestContext,
    mock_id: Option<&str>,
) -> crate::Result<String> {
    let _seeded = seed_scope(mock_id);
    TEMPLATE_ENGINE.with(|engine| {
        let mut engine = engine.borrow_mut();
        let tera_context = build_tera_context(template, context);

        engine
            .render_with_hash(template, hash, &tera_context)
            .map_err(|e| match mock_id {
                Some(id) => crate::FerrimockError::Template(format!("[Mock: {id}] {e}")),
                None => e,
            })
    })
}

/// Render a template string with patch context (request + upstream response data).
///
/// Used for dynamic patch values like `{{ captures.id }}` or `{{ response.body_json.name }}`.
/// In addition to all request context variables, provides:
/// - `response.status` - upstream response status code
/// - `response.headers` - upstream response headers
/// - `response.body_json` - upstream response body as JSON
pub fn render_patch_template(
    template: &str,
    context: &crate::types::PatchContext,
    mock_id: Option<&str>,
) -> crate::Result<String> {
    let _seeded = seed_scope(mock_id);
    TEMPLATE_ENGINE.with(|engine| {
        let mut engine = engine.borrow_mut();
        let mut tera_context = build_tera_context(template, &context.request);

        // Add upstream response context under "response" namespace
        let mut response_map = serde_json::Map::new();
        response_map.insert(
            "status".to_string(),
            serde_json::json!(context.response_status),
        );
        response_map.insert(
            "headers".to_string(),
            serde_json::json!(context.response_headers),
        );
        if let Some(ref body_json) = context.response_body_json {
            response_map.insert("body_json".to_string(), body_json.clone());
        }
        tera_context.insert_value(
            "response",
            super::convert::to_tera(serde_json::Value::Object(response_map)),
        );

        engine
            .render(template, &tera_context)
            .map_err(|e| match mock_id {
                Some(id) => crate::FerrimockError::Template(format!("[Mock: {id}] {e}")),
                None => e,
            })
    })
}

/// Validate a template without rendering it.
/// Uses a separate validation engine to avoid polluting the render cache.
/// This checks for syntax errors and returns detailed error information.
#[allow(clippy::result_large_err)]
pub fn validate_template(template: &str) -> Result<(), TemplateError> {
    VALIDATION_ENGINE.with(|engine| engine.borrow().validate(template))
}
