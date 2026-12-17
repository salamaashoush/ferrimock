//! Host bindings installed on every mock realm: the MSW-compatible
//! surface (`http`, `graphql`, `HttpResponse`, `Headers`, `fake`,
//! `delay`, `sse`, `ws`) plus `world` for the shared entity store.
//!
//! The web-standard globals (`URL`, `URLSearchParams`, `FormData`,
//! `File`, `Blob`, `ReadableStream`, `console`, the timers) are the
//! runtime's own; nothing here duplicates them.

pub mod ai;
mod delay;
mod fake;
pub mod machine;
pub mod mcp;
mod register;
pub mod request;
pub mod response;
pub mod sse;
pub mod world;
pub mod ws;

use rquickjs::atom::PredefinedAtom;
use rquickjs::function::{Func, This};
use rquickjs::{Class, Ctx, Exception, JsLifetime, Object, Value, class::Trace};

/// `[Symbol.iterator]` for entry-list classes (`Headers`): delegates to
/// `this.entries()` and hands back the array's own iterator, so
/// `for...of` and spread work without a native iterator protocol
/// implementation.
// rquickjs Func targets take FromJs params owned and Ctx by value.
#[allow(clippy::needless_pass_by_value)]
fn entries_iterator<'js>(ctx: Ctx<'js>, this: This<Object<'js>>) -> rquickjs::Result<Value<'js>> {
    let entries_fn: rquickjs::Function<'js> = this.get("entries")?;
    let entries: Value<'js> = entries_fn.call((This(this.0.clone()),))?;
    let Some(arr) = entries.as_object() else {
        return Err(Exception::throw_type(
            &ctx,
            "entries() did not return an array",
        ));
    };
    let values_fn: rquickjs::Function<'js> = arr.get("values")?;
    values_fn.call((This(entries.clone()),))
}

fn set_entries_iterator<'js, C>(ctx: &Ctx<'js>) -> rquickjs::Result<()>
where
    C: rquickjs::class::JsClass<'js> + Trace<'js> + JsLifetime<'js>,
{
    if let Some(proto) = Class::<C>::prototype(ctx)? {
        proto.set(PredefinedAtom::SymbolIterator, Func::from(entries_iterator))?;
    }
    Ok(())
}

pub fn install_all(ctx: &Ctx<'_>) -> rquickjs::Result<()> {
    let globals = ctx.globals();
    // Preserve host-provided Fetch API Request/Headers constructors when
    // FerrimockExtension is mounted inside an embedder runtime (e.g.
    // ferridriver-script with ferrijs-fetch). `Class::define` still registers
    // the internal rquickjs class prototypes needed by handler dispatch.
    let existing_request = globals
        .get::<_, Value<'_>>("Request")
        .ok()
        .filter(|v| !v.is_undefined());
    let existing_headers = globals
        .get::<_, Value<'_>>("Headers")
        .ok()
        .filter(|v| !v.is_undefined());

    Class::<request::RequestInfo>::define(&globals)?;
    Class::<request::Request>::define(&globals)?;
    Class::<request::Headers>::define(&globals)?;
    Class::<request::GraphQLRequestInfo>::define(&globals)?;
    Class::<request::McpRequestInfo>::define(&globals)?;
    Class::<request::AiRequestInfo>::define(&globals)?;
    set_entries_iterator::<request::Headers>(ctx)?;

    if let Some(prev) = existing_request {
        globals.set("Request", prev)?;
    }
    if let Some(prev) = existing_headers {
        globals.set("Headers", prev)?;
    }

    response::install(ctx)?;
    register::install(ctx)?;
    sse::install(ctx)?;
    ws::install(ctx)?;
    fake::install(ctx)?;
    world::install(ctx)?;
    machine::install(ctx)?;
    delay::install(ctx)?;
    mcp::install(ctx)?;
    ai::install(ctx)?;
    Ok(())
}
