//! What `http.get()` and the others return: a handler, as MSW has it.
//!
//! A mock file only has to make its handlers, and all of them answer. A host
//! whose scripts pass handlers around, as `server.use(handler)` does, takes
//! those with [`take`] and leaves the rest.

use ferrijs::host::Saved;
use ferrijs::js::{Class, Ctx, Function, Object, Value};
use ferrijs::value::type_error;

use crate::scripting::slots::{
    ScriptGraphQLName, ScriptGraphQLOp, ScriptMockKind, ScriptMockSpec, ScriptPath, with_slots,
};

/// A handler that a script holds. It keeps its function, so that it can be
/// used again after the realm has let go of all that were registered.
#[ferrijs::class(rename = "RequestHandler")]
pub struct Handler {
    spec: ScriptMockSpec,
    /// `None` where the engine answers by itself.
    resolver: Option<Saved<Function<'static>>>,
}

impl Handler {
    pub(super) fn instance<'js>(
        ctx: &Ctx<'js>,
        spec: ScriptMockSpec,
        resolver: Saved<Function<'static>>,
    ) -> ferrijs::js::Result<Class<'js, Self>> {
        let resolver = Some(resolver);
        Class::instance(ctx.clone(), Self { spec, resolver })
    }
}

fn path_text(path: &ScriptPath) -> String {
    match path {
        ScriptPath::Pattern(path) => path.clone(),
        ScriptPath::Regex { source, flags } => format!("/{source}/{flags}"),
    }
}

fn name_text(name: &ScriptGraphQLName) -> String {
    match name {
        ScriptGraphQLName::Exact(name) => name.clone(),
        ScriptGraphQLName::Regex { source, flags } => format!("/{source}/{flags}"),
    }
}

#[ferrijs::methods]
impl Handler {
    /// MSW's `handler.info`: what a list of handlers shows of it.
    #[js(get)]
    pub fn info<'js>(&self, ctx: Ctx<'js>) -> ferrijs::js::Result<Object<'js>> {
        let info = Object::new(ctx)?;
        let header = match &self.spec.kind {
            ScriptMockKind::Http { method, path } => {
                // MSW shows a handler of every method as /.+/.
                let method = method.as_deref().unwrap_or("/.+/");
                let path = path_text(path);
                info.set("method", method)?;
                info.set("path", path.as_str())?;
                format!("{method} {path}")
            }
            ScriptMockKind::GraphQL {
                operation_type,
                operation_name,
                endpoint,
            } => {
                let operation = match operation_type {
                    ScriptGraphQLOp::Query => "query",
                    ScriptGraphQLOp::Mutation => "mutation",
                    ScriptGraphQLOp::Any => "all",
                };
                let endpoint = endpoint.as_deref().unwrap_or("*");
                info.set("operationType", operation)?;
                match operation_name.as_ref().map(name_text) {
                    Some(name) => {
                        info.set("operationName", name.as_str())?;
                        format!("{operation} {name} (origin: {endpoint})")
                    }
                    None => format!("{operation} (origin: {endpoint})"),
                }
            }
            ScriptMockKind::Sse { path } => {
                let path = path_text(path);
                info.set("method", "GET")?;
                info.set("path", path.as_str())?;
                format!("GET {path}")
            }
            ScriptMockKind::Ready(mock) => {
                let method = mock.request.methods.first();
                let method = method.map_or("/.+/", http::Method::as_str);
                let path = mock.request.url_patterns.first();
                let path = path.map_or_else(|| "*".to_string(), ToString::to_string);
                info.set("method", method)?;
                info.set("path", path.as_str())?;
                format!("{method} {path}")
            }
            ScriptMockKind::Ws { path } => path_text(path),
            ScriptMockKind::Mcp { .. } => "mcp".to_owned(),
            ScriptMockKind::Ai { .. } => "ai".to_owned(),
        };
        info.set("header", header)?;
        Ok(info)
    }

    /// `websocket` for one of `ws.link`, as in MSW.
    #[js(get)]
    pub fn kind(&self) -> &'static str {
        match &self.spec.kind {
            ScriptMockKind::Ws { .. } => "websocket",
            _ => "request",
        }
    }
}

/// Register `resolver` as the handler that `kind` describes, and return it.
pub(super) fn define<'js>(
    ctx: &Ctx<'js>,
    kind: ScriptMockKind,
    resolver: Function<'js>,
    times: Option<u32>,
) -> ferrijs::js::Result<Class<'js, Handler>> {
    let is_generator = super::register::is_generator_fn(&resolver);
    let resolver = Saved::save(ctx, resolver);
    let spec = with_slots(ctx, |slots| {
        let spec = ScriptMockSpec {
            kind,
            slot: slots.insert(resolver.clone()),
            times,
            is_generator,
        };
        slots.push_spec(spec.clone());
        spec
    });
    Handler::instance(ctx, spec, resolver)
}

/// Register mocks that the engine answers without a function, and return a
/// handler for each.
pub(super) fn ready<'js>(
    ctx: &Ctx<'js>,
    mocks: Vec<crate::types::MockDefinition>,
) -> ferrijs::js::Result<Vec<Class<'js, Handler>>> {
    mocks
        .into_iter()
        .map(|mock| {
            let times = mock.times;
            let kind = ScriptMockKind::Ready(std::sync::Arc::new(mock));
            let spec = with_slots(ctx, |slots| {
                let spec = ScriptMockSpec {
                    kind,
                    slot: slots.number(),
                    times,
                    is_generator: false,
                };
                slots.push_spec(spec.clone());
                spec
            });
            let resolver = None;
            Class::instance(ctx.clone(), Handler { spec, resolver })
        })
        .collect()
}

/// The specs of `handlers`, which are no longer among those that only were
/// registered.
///
/// Those of one WebSocket URL become one: every listener for a connection hears
/// it, where only one mock answers a request.
///
/// # Errors
///
/// Throws a `TypeError` where one of them is no handler.
pub(in crate::scripting) fn take<'js>(
    ctx: &Ctx<'js>,
    handlers: &[Value<'js>],
) -> ferrijs::js::Result<Vec<ScriptMockSpec>> {
    let mut specs: Vec<ScriptMockSpec> = Vec::with_capacity(handlers.len());
    let mut links: Vec<(String, u64)> = Vec::new();
    for (index, value) in handlers.iter().enumerate() {
        let handler = Class::<Handler>::from_value(value).map_err(|_| {
            type_error(
                ctx,
                format!("handler {index} is not one that http, graphql, ws or sse made"),
            )
        })?;
        let handler = handler.borrow();
        let ScriptMockKind::Ws { path } = &handler.spec.kind else {
            with_slots(ctx, |slots| {
                slots.forget_spec(handler.spec.slot);
                if let Some(resolver) = &handler.resolver {
                    slots.keep(handler.spec.slot, resolver);
                }
            });
            specs.push(handler.spec.clone());
            continue;
        };
        // A link outlives the handlers of one test, so these listeners get one
        // of their own.
        let url = path_text(path);
        let known = links.iter().find(|(held, _)| *held == url);
        let link = known.map(|(_, link)| *link);
        let link = with_slots(ctx, |slots| {
            slots.forget_spec(handler.spec.slot);
            let link =
                link.unwrap_or_else(|| slots.new_ws_link_of(path.clone(), handler.spec.slot));
            if let Some(resolver) = &handler.resolver {
                slots.add_ws_link_listener(link, resolver.clone());
            }
            link
        });
        if known.is_none() {
            links.push((url, link));
            specs.push(ScriptMockSpec {
                slot: link,
                ..handler.spec.clone()
            });
        }
    }
    Ok(specs)
}
