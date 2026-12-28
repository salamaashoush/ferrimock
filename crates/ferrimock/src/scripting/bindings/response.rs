//! `HttpResponse`, the runtime's `Response` with MSW's other ways to make one, and what
//! a handler's answer becomes: a [`DynamicResponse`].

// A function of a script's takes its arguments and `Ctx` by value.
#![allow(clippy::needless_pass_by_value)]

use bytes::Bytes;
use ferrijs::ScriptError;
use ferrijs::js::{Ctx, Func, Object, Opt, OrThrow, Result as JsResult, Value};
use ferrijs::web::{
    Body, Content, ReadableStream, Response, extend_response, form_fields, redirect_status,
};
use http::StatusCode;
use rustc_hash::FxHashMap;
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::types::{DynamicResponse, NETWORK_ERROR_HEADER, PASSTHROUGH_HEADER};

const CLASS: &str = "HttpResponse";

type Init<'js> = Opt<Value<'js>>;

fn answer<'js>(
    ctx: &Ctx<'js>,
    init: Init<'js>,
    content_type: &str,
    body: Bytes,
) -> JsResult<Value<'js>> {
    let content = Some(Content::Bytes(body));
    Response::new(ctx, init.0, Some(content_type), content)?.into_js_as(ctx, CLASS)
}

/// One with no body, and what [`response_parts`] knows it by.
fn marked<'js>(ctx: &Ctx<'js>, status: u16, header: &str, value: String) -> JsResult<Value<'js>> {
    let response = Response {
        status,
        status_text: String::new(),
        headers: vec![(header.to_string(), value)],
        content: None,
    };
    response.into_js_as(ctx, CLASS)
}

/// An `HttpResponse` that says in `marker` that its body is `config`, for the protocol
/// that answers the request to write out: `AiResponse.*` and `McpResponse.*`.
pub fn configured<'js>(
    ctx: &Ctx<'js>,
    marker: &str,
    config: &impl Serialize,
) -> JsResult<Value<'js>> {
    let body = serde_json::to_vec(config).or_throw(ctx)?;
    let header = |name: &str, value: &str| (name.to_string(), value.to_string());
    let response = Response {
        status: 200,
        status_text: String::new(),
        headers: vec![
            header(marker, "1"),
            header("content-type", "application/json"),
        ],
        content: Some(Content::Bytes(body.into())),
    };
    response.into_js_as(ctx, CLASS)
}

/// What [`configured`] was given, if `value` is one it made with this `marker`.
pub fn config_of<T: DeserializeOwned>(value: &Value<'_>, marker: &str) -> Option<T> {
    let response = Response::share(value.ctx(), value).ok()??;
    let mut names = response.headers.iter().map(|(name, _)| name);
    if !names.any(|name| name.eq_ignore_ascii_case(marker)) {
        return None;
    }
    match response.content? {
        Content::Bytes(body) => serde_json::from_slice(&body).ok(),
        Content::Stream(_) => None,
    }
}

fn json<'js>(ctx: Ctx<'js>, data: Value<'js>, init: Init<'js>) -> JsResult<Value<'js>> {
    if data.is_undefined() {
        return answer(&ctx, init, "application/json", Bytes::from_static(b"null"));
    }
    Response::json(&ctx, data, init.0)?.into_js_as(&ctx, CLASS)
}

fn array_buffer<'js>(
    ctx: Ctx<'js>,
    data: ferrijs::js::Bytes,
    init: Init<'js>,
) -> JsResult<Value<'js>> {
    answer(&ctx, init, "application/octet-stream", data.0.into())
}

/// MSW's `HttpResponse.redirect`, which takes an address that is no whole URL.
fn redirect<'js>(ctx: Ctx<'js>, url: String, status: Opt<Value<'js>>) -> JsResult<Value<'js>> {
    let status = match &status.0 {
        Some(status) => redirect_status(&ctx, status)?,
        None => 302,
    };
    marked(&ctx, status, "location", url)
}

fn form_data<'js>(ctx: Ctx<'js>, data: Value<'js>, init: Init<'js>) -> JsResult<Value<'js>> {
    let body = form_fields(&data).and_then(|_| Body::of(&ctx, &data).transpose());
    let body = body
        .ok_or("HttpResponse.formData expects a FormData instance")
        .or_type_error(&ctx)??;
    Response::new(
        &ctx,
        init.0,
        body.content_type.as_deref(),
        Some(body.content),
    )?
    .into_js_as(&ctx, CLASS)
}

/// `passthrough()`: hand the request back as unhandled (MSW parity). A response with a
/// marker header where the Node package has a Symbol; the serve layer maps it to the
/// unmatched path.
pub fn passthrough(ctx: Ctx<'_>) -> JsResult<Value<'_>> {
    marked(&ctx, 200, PASSTHROUGH_HEADER, "1".to_string())
}

/// `bypass(input)`: in Node the interceptor marks the request to skip interception; a
/// scripted handler runs outside any, so there is nothing to bypass.
fn bypass(input: Opt<Value<'_>>) -> Option<Value<'_>> {
    input.0
}

pub fn install(ctx: &Ctx<'_>) -> JsResult<()> {
    let class = extend_response(ctx, CLASS)?;
    class.set("json", Func::from(json))?;
    for (name, content_type) in [
        ("text", "text/plain"),
        ("html", "text/html"),
        ("xml", "text/xml"),
    ] {
        let make = move |ctx, body: String, init| answer(&ctx, init, content_type, body.into());
        class.set(name, Func::from(make))?;
    }
    class.set("arrayBuffer", Func::from(array_buffer))?;
    class.set("formData", Func::from(form_data))?;
    class.set("redirect", Func::from(redirect))?;
    class.set(
        "error",
        Func::from(|ctx| marked(&ctx, 0, NETWORK_ERROR_HEADER, "1".to_string())),
    )?;

    let globals: Object<'_> = ctx.globals();
    globals.set(CLASS, class)?;
    globals.set("passthrough", Func::from(passthrough))?;
    globals.set("bypass", Func::from(bypass))
}

/// A handler's answer: a whole response, or one whose body the bridge has yet to read.
pub enum ConvertedResponse<'js> {
    Ready(DynamicResponse),
    Streaming {
        meta: DynamicResponse,
        stream: ReadableStream<'js>,
    },
}

/// The engine has one value for each header: several `set-cookie` are a line each, as the
/// boundaries split them again.
fn header_map(pairs: Vec<(String, String)>) -> FxHashMap<String, String> {
    let mut map = FxHashMap::default();
    for (name, value) in pairs {
        match map.entry(name) {
            std::collections::hash_map::Entry::Vacant(place) => {
                place.insert(value);
            }
            std::collections::hash_map::Entry::Occupied(mut known) => {
                let known: &mut String = known.get_mut();
                known.push('\n');
                known.push_str(&value);
            }
        }
    }
    map
}

fn response_parts(response: Response<'_>) -> ConvertedResponse<'_> {
    let mut headers = header_map(response.headers);
    if response.status == 0 {
        // `Response.error()`, which has no header of ours.
        headers.insert(NETWORK_ERROR_HEADER.to_string(), "1".to_string());
    }
    let is_passthrough = headers.contains_key(PASSTHROUGH_HEADER);
    let mut meta = DynamicResponse {
        status: StatusCode::from_u16(response.status)
            .ok()
            .filter(|_| !is_passthrough),
        status_text: Some(response.status_text).filter(|text| !text.is_empty()),
        headers: Some(headers).filter(|headers| !headers.is_empty()),
        body: Bytes::new(),
        stream: None,
    };
    match response.content {
        Some(Content::Stream(stream)) => return ConvertedResponse::Streaming { meta, stream },
        Some(Content::Bytes(bytes)) => meta.body = bytes,
        None => {}
    }
    ConvertedResponse::Ready(meta)
}

/// Convert a handler's resolved return value.
///
/// Accepted shapes, in precedence order:
/// - a `Response`, so also an `HttpResponse` and what `fetch` answered with. One whose
///   body is in memory can be answered with again, as a generator's last value is
/// - `undefined`/`null`: fall-through marker, for which the caller retries matching with
///   this mock excluded (MSW semantics)
/// - string: [`DynamicResponse::from_rendered_string`]
/// - any other value, as JSON, then [`DynamicResponse::from_rendered_string`]'s
///   structured form (parsed at most once; non-structured JSON passes through as it is)
pub fn value_to_dynamic_response<'js>(
    ctx: &Ctx<'js>,
    value: Value<'js>,
) -> Result<ConvertedResponse<'js>, ScriptError> {
    use ferrijs::JsResultExt as _;

    if value.is_undefined() || value.is_null() {
        return Ok(ConvertedResponse::Ready(DynamicResponse::fallthrough()));
    }
    if let Some(response) = Response::share(ctx, &value).or_script_error(ctx)? {
        return Ok(response_parts(response));
    }
    let text = match value.as_string() {
        Some(text) => Some(text.clone()),
        None => ctx.json_stringify(value).or_script_error(ctx)?,
    };
    let text = text.map(|text| text.to_string()).transpose();
    let text = text
        .or_script_error(ctx)?
        .unwrap_or_else(|| "null".to_string());
    Ok(ConvertedResponse::Ready(
        DynamicResponse::from_rendered_string(text),
    ))
}
