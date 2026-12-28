//! Host bindings installed on every mock realm: the MSW-compatible
//! surface (`http`, `graphql`, `HttpResponse`, `fake`,
//! `delay`, `sse`, `ws`) plus `world` for the shared entity store.
//!
//! The web-standard globals (`Request`, `Response`, `Headers`, `URL`, `URLSearchParams`, `FormData`,
//! `File`, `Blob`, `ReadableStream`, `console`, the timers) are the
//! runtime's own; nothing here duplicates them.

pub mod ai;
mod asset;
mod delay;
mod fake;
pub mod handler;
pub mod machine;
pub mod mcp;
mod register;
pub mod request;
pub mod response;
mod serve;
pub mod sse;
pub mod world;
pub mod ws;

use ferrijs::js::{Ctx, Value};

pub fn install_all(ctx: &Ctx<'_>) -> ferrijs::js::Result<()> {
    // An embedder with `fetch` has these already, and they are the same ones.
    if ctx
        .globals()
        .get::<_, Value<'_>>("Response")?
        .is_undefined()
    {
        ferrijs::web::define_classes(ctx)?;
    }
    response::install(ctx)?;
    ferrijs::js::Class::<handler::Handler>::define(&ctx.globals())?;
    register::install(ctx)?;
    sse::install(ctx)?;
    ws::install(ctx)?;
    fake::install(ctx)?;
    world::install(ctx)?;
    machine::install(ctx)?;
    serve::install(ctx)?;
    delay::install(ctx)?;
    asset::install(ctx)?;
    mcp::install(ctx)?;
    ai::install(ctx)?;
    Ok(())
}
