//! Bridges a persisted JS handler into ferrimock's [`HandlerFn`] type.
//!
//! The closure is `Send + Sync` because it captures only the [`Realm`]
//! and shared state; the JS function itself never leaves the realm --
//! each call is one [`ferrijs::Runtime::run`] body, or one job of an
//! embedder's realm, that restores the function by slot id, invokes it with a lazy request
//! object, awaits a returned promise, and converts the resolved value.
//! The run bracket is the whole guard: the interrupt deadline kills
//! runaway bytecode at the handler budget, the backstop frees a call
//! parked on a host await, and either outcome poisons the realm.

use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use ferrijs::host::Saved;
use ferrijs::js::{Class, Ctx, FromJs, Function, IntoJs, Object, This, Value};
use ferrijs::value::settle;
use ferrijs::web::ReadableStream;
use ferrijs::{JsResultExt, RunOptions, ScriptError, VmHandle, vm_try};
use tokio::sync::mpsc;

use crate::types::{BodyStream, DynamicResponse, HandlerFn, RequestContext};

use super::bindings::request::{GraphQLRequestInfo, RequestInfo};
use super::bindings::response::{ConvertedResponse, value_to_dynamic_response};
use super::realm::{LiveRealm, Realm};
use super::slots::with_slots;

/// Which resolver info object the handler receives.
#[derive(Clone, Copy)]
pub enum HandlerKind {
    Http,
    GraphQL,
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

/// Most that a streamed body may come to where a host needs all of it.
const MAX_BODY: usize = 64 << 20;
/// And how long it may take in a realm of an embedder, which has no limit of ours.
const DEFAULT_LIMIT: Duration = Duration::from_secs(10);

/// What a handler answered: the response, and the number of the stream that its body
/// is yet to be read from.
type Answered = (DynamicResponse, Option<u64>);

/// Call the handler in `slot` with a request, and make a response of what it answers.
///
/// A streamed body is not read here: it may go on for longer than a handler may run.
// Polled on the realm's own loop, which is where a value of a script can be.
#[allow(clippy::future_not_send)]
async fn answer(
    ctx: Ctx<'_>,
    slot: u64,
    kind: HandlerKind,
    is_generator: bool,
    request: RequestContext,
) -> Result<Answered, ScriptError> {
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
        ConvertedResponse::Ready(response) => Ok((response, None)),
        ConvertedResponse::Streaming { meta, stream } => {
            let stream = Saved::save(&ctx, stream.as_value().clone());
            let id = with_slots(&ctx, |slots| slots.keep_stream(stream));
            Ok((meta, Some(id)))
        }
    }
}

/// Hand on what a stream of a script gives, until it ends or nobody reads it.
///
/// This runs outside the bracket of a run, as `sse()` and WebSocket handlers do, for
/// a client may listen for as long as it likes.
#[allow(clippy::future_not_send)]
async fn pump(
    ctx: Ctx<'_>,
    stream: u64,
    pieces: mpsc::Sender<std::io::Result<Bytes>>,
) -> Result<(), ScriptError> {
    let stream = with_slots(&ctx, |slots| slots.take_stream(stream))
        .ok_or_else(|| ScriptError::internal("the stream of a response is gone"))?;
    let stream = stream.restore(&ctx).or_script_error(&ctx)?;
    let stream = ReadableStream::from_js(&ctx, stream).or_script_error(&ctx)?;
    let reader = stream.reader().or_script_error(&ctx)?;
    loop {
        let chunk = tokio::select! {
            chunk = reader.next() => chunk,
            // The producer hears of it, and may stop as well.
            () = pieces.closed() => return stream.end().or_script_error(&ctx),
        };
        let chunk = match chunk {
            Ok(None) => return Ok(()),
            Ok(Some(chunk)) => match chunk.as_string() {
                Some(text) => text.to_string().map(String::into_bytes),
                None => ferrijs::value::buffer_source_bytes(&ctx, &chunk),
            },
            Err(e) => Err(e),
        };
        match chunk.or_script_error(&ctx) {
            Ok(bytes) => {
                let _ = pieces.send(Ok(bytes.into())).await;
            }
            Err(e) => {
                let why = format!("response stream errored: {}", e.message);
                let _ = pieces.send(Err(std::io::Error::other(why))).await;
                return stream.end().or_script_error(&ctx);
            }
        }
    }
}

/// The response with the stream of its body, which `vm` reads from now on.
fn opened(vm: &VmHandle, limit: Duration, answered: Answered) -> DynamicResponse {
    let (mut response, stream) = answered;
    if let Some(stream) = stream {
        let (pieces, body) = BodyStream::new(Some((limit, MAX_BODY)));
        response.stream = Some(body);
        let vm = vm.clone();
        tokio::spawn(async move {
            let done: Result<(), ScriptError> =
                vm_try!(vm => |ctx| { pump(ctx, stream, pieces).await }).await;
            if let Err(e) = done {
                tracing::warn!("a streamed response ended early: {}", e.message);
            }
        });
    }
    response
}

/// Build a [`HandlerFn`] dispatching to the JS handler stored in `slot`.
pub(super) fn build_handler_fn(
    realm: Realm,
    slot: u64,
    kind: HandlerKind,
    is_generator: bool,
) -> HandlerFn {
    Arc::new(move |request: RequestContext| {
        let realm = realm.clone();
        Box::pin(async move {
            let LiveRealm { vm, engine } = realm.live()?;
            let Some(engine) = engine else {
                let answered = vm_try!(vm => |ctx| {
                    answer(ctx, slot, kind, is_generator, request).await
                });
                let answered = answered.await.map_err(|e| realm.explain(e))?;
                return Ok(opened(&vm, DEFAULT_LIMIT, answered));
            };
            let options = RunOptions {
                timeout: Some(engine.config().handler_timeout),
                ..RunOptions::default()
            };
            // A client that hangs up drops this future, and the run finishes inside its
            // timeout all the same.
            let body: ferrijs::RunBody<Answered> =
                Box::new(move |ctx| Box::pin(answer(ctx, slot, kind, is_generator, request)));
            let run = Arc::clone(engine.runtime()).run_to_end(options, body).await;
            let answered = run.result.map_err(|e| realm.explain(e))?;
            Ok(opened(&vm, engine.config().handler_timeout, answered))
        })
    })
}
