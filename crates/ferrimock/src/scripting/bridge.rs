//! Bridges a persisted JS handler into ferrimock's [`HandlerFn`] type.
//!
//! The closure is `Send + Sync` because it captures only a weak engine
//! reference and shared state; the JS function itself never leaves the
//! realm -- each call is one [`ferrijs::Runtime::run`] body that
//! restores the function by slot id, invokes it with a lazy request
//! object, awaits a returned promise, and converts the resolved value.
//! The run bracket is the whole guard: the interrupt deadline kills
//! runaway bytecode at the handler budget, the backstop frees a call
//! parked on a host await, and either outcome poisons the realm.

use std::sync::{Arc, Weak};

use ferrijs::host::Saved;
use ferrijs::js::{Class, Ctx, Function, IntoJs, Object, This, Value};
use ferrijs::value::settle;
use ferrijs::{JsResultExt, RunOptions, ScriptError};
use ferrijs_bundle::CompiledModule;

use crate::FerrimockError;
use crate::types::{DynamicResponse, HandlerFn, RequestContext};

use super::bindings::request::{AiRequestInfo, GraphQLRequestInfo, McpRequestInfo, RequestInfo};
use super::bindings::response::{ConvertedResponse, value_to_dynamic_response};
use super::engine::{ScriptEngine, poisoned_error, remap_error};
use super::slots::with_slots;

/// Which resolver info object the handler receives.
#[derive(Clone, Copy)]
pub enum HandlerKind {
    Http,
    GraphQL,
    Mcp,
    Ai,
}

/// The engine behind a mock, if its file is still loaded. Handlers hold
/// the engine weakly so unloading a file (or replacing it on reload)
/// tears its realm down even while stale mocks linger in a registry.
pub(super) fn live_engine(
    engine: &Weak<ScriptEngine>,
) -> Result<Arc<ScriptEngine>, FerrimockError> {
    let engine = engine.upgrade().ok_or_else(|| {
        FerrimockError::Script("script engine is gone; the script file was unloaded".to_string())
    })?;
    if engine.is_poisoned() {
        return Err(poisoned_error());
    }
    Ok(engine)
}

pub(super) fn restore_handler<'js>(
    ctx: &Ctx<'js>,
    slot: u64,
) -> Result<Function<'js>, ScriptError> {
    let persistent = with_slots(ctx, |slots| slots.get(slot))
        .ok_or_else(|| ScriptError::internal(format!("script handler slot {slot} is gone")))?;
    persistent
        .restore(ctx)
        .map_err(|e| ScriptError::internal(format!("restore handler: {e}")))
}

fn request_value<'js>(
    ctx: &Ctx<'js>,
    kind: HandlerKind,
    request: RequestContext,
) -> Result<Value<'js>, ScriptError> {
    let ctx = ctx.clone();
    let value = match kind {
        HandlerKind::Http => Class::instance(ctx.clone(), RequestInfo::new(request)).into_js(&ctx),
        HandlerKind::GraphQL => {
            Class::instance(ctx.clone(), GraphQLRequestInfo::new(request)).into_js(&ctx)
        }
        HandlerKind::Mcp => {
            Class::instance(ctx.clone(), McpRequestInfo::new(request)).into_js(&ctx)
        }
        HandlerKind::Ai => Class::instance(ctx.clone(), AiRequestInfo::new(request)).into_js(&ctx),
    };
    value.or_script_error(&ctx)
}

/// Kick off one step of a generator resolver: create the iterator on the
/// first request (calling the generator function with the resolver
/// info), then call `next()`. The returned value may be a promise
/// (async generators) -- the caller awaits it before
/// [`finish_generator_step`].
fn begin_generator_step<'js>(
    ctx: &Ctx<'js>,
    slot: u64,
    request: RequestContext,
    kind: HandlerKind,
) -> Result<Value<'js>, ScriptError> {
    let existing = with_slots(ctx, |slots| slots.iterator(slot));
    let iterator = if let Some(persistent) = existing {
        persistent
            .restore(ctx)
            .map_err(|e| ScriptError::internal(format!("restore iterator: {e}")))?
    } else {
        let func = restore_handler(ctx, slot)?;
        let req = request_value(ctx, kind, request)?;
        let iterator: Object<'js> = func.call((req,)).or_script_error(ctx)?;
        let persistent = Saved::save(ctx, iterator.clone());
        with_slots(ctx, |slots| slots.set_iterator(slot, persistent));
        iterator
    };

    let next: Function<'js> = iterator
        .get("next")
        .map_err(|e| ScriptError::internal(format!("generator iterator has no next(): {e}")))?;
    next.call((This(iterator.clone()),)).or_script_error(ctx)
}

/// Interpret an awaited generator step: unwrap `{ value, done }`, keep
/// the last yielded value, and repeat it after exhaustion (MSW
/// generator-resolver semantics).
fn finish_generator_step<'js>(
    ctx: &Ctx<'js>,
    slot: u64,
    step: Value<'js>,
) -> Result<Value<'js>, ScriptError> {
    let step_obj = step
        .into_object()
        .ok_or_else(|| ScriptError::internal("generator step is not an object"))?;
    let done: bool = step_obj.get("done").unwrap_or(false);
    let value: Value<'js> = step_obj
        .get("value")
        .map_err(|e| ScriptError::internal(format!("generator step value: {e}")))?;

    if value.is_undefined() && done {
        // Exhausted: repeat the last yielded value.
        if let Some(last) = with_slots(ctx, |slots| slots.last_value(slot)) {
            return last
                .restore(ctx)
                .map_err(|e| ScriptError::internal(format!("restore generator value: {e}")));
        }
        return Ok(value);
    }

    if !value.is_undefined() {
        let persistent = Saved::save(ctx, value.clone());
        with_slots(ctx, |slots| slots.set_last_value(slot, persistent));
    }
    Ok(value)
}

/// Most that a streamed body may come to, which is kept whole.
const MAX_BODY: usize = 64 << 20;

/// Call the handler in `slot` with a request, and make a response of what it answers.
///
/// A streamed body is read whole. An async producer keeps running while it is, and the
/// deadline of the run bounds one that never closes.
// Polled on the realm's own loop, which is where a value of a script can be.
#[allow(clippy::future_not_send)]
pub(super) async fn answer(
    ctx: Ctx<'_>,
    slot: u64,
    kind: HandlerKind,
    is_generator: bool,
    request: RequestContext,
) -> Result<DynamicResponse, ScriptError> {
    let pending = if is_generator {
        begin_generator_step(&ctx, slot, request, kind)?
    } else {
        let request = request_value(&ctx, kind, request)?;
        restore_handler(&ctx, slot)?
            .call((request,))
            .or_script_error(&ctx)?
    };
    let mut answer = settle(&ctx, pending).await?;
    if is_generator {
        answer = finish_generator_step(&ctx, slot, answer)?;
    }
    match value_to_dynamic_response(&ctx, answer)? {
        ConvertedResponse::Ready(response) => Ok(response),
        ConvertedResponse::Streaming { mut meta, stream } => {
            let body = stream.read_to_end(MAX_BODY).await;
            let body = body.or_script_error(&ctx).map_err(|mut error| {
                error.message = format!("response stream errored: {}", error.message);
                error
            })?;
            meta.body = body.into();
            Ok(meta)
        }
    }
}

/// Build a [`HandlerFn`] dispatching to the JS handler stored in `slot`.
pub fn build_handler_fn(
    engine: Weak<ScriptEngine>,
    slot: u64,
    bundle: Arc<CompiledModule>,
    kind: HandlerKind,
    is_generator: bool,
) -> HandlerFn {
    Arc::new(move |request: RequestContext| {
        let engine = Weak::clone(&engine);
        let bundle = Arc::clone(&bundle);
        Box::pin(async move {
            let engine = live_engine(&engine)?;
            let options = RunOptions {
                timeout: Some(engine.config().handler_timeout),
                ..RunOptions::default()
            };
            // ferrijs poisons a realm whose armed run is dropped, and a client that hangs
            // up drops this future; on its own task the run finishes inside its timeout.
            let running = Arc::clone(&engine);
            let body: ferrijs::RunBody<DynamicResponse> =
                Box::new(move |ctx| Box::pin(answer(ctx, slot, kind, is_generator, request)));
            let run = tokio::spawn(async move { running.runtime().run(options, body).await })
                .await
                .map_err(|e| FerrimockError::Script(format!("script handler task failed: {e}")))?;
            run.result.map_err(|e| remap_error(e, &bundle))
        })
    })
}
