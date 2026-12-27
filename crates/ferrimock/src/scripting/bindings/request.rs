//! Resolver info objects passed to scripted handlers (MSW shapes).
//!
//! [`RequestInfo`] is the HTTP resolver info: `{ request, params,
//! cookies, requestId }`. [`GraphQLRequestInfo`] is the GraphQL resolver
//! info: `{ query, variables, operationName, cookies, request,
//! requestId }`. `request` is the runtime's own Fetch `Request`. Everything
//! materializes lazily: most handlers only touch `params`.

use std::sync::atomic::{AtomicU64, Ordering};

use bytes::Bytes;
use ferrijs::js::{Array, Ctx, IntoJs, Object, Result, String as JsString, Value};
use ferrijs::web;
use rustc_hash::FxHashMap;

use crate::types::{MswParamValue, RequestContext, msw_params};

static REQUEST_COUNTER: AtomicU64 = AtomicU64::new(0);

fn next_id() -> u64 {
    REQUEST_COUNTER.fetch_add(1, Ordering::Relaxed)
}

/// Take the body out of a request, whichever way it was kept.
fn take_body(context: &mut RequestContext) -> Bytes {
    match context.body.take() {
        Some(text) => text.into(),
        None => context.body_bytes.take().unwrap_or_default(),
    }
}

fn cookies_object<'js>(ctx: &Ctx<'js>, headers: &FxHashMap<String, String>) -> Result<Object<'js>> {
    let cookies = Object::new(ctx.clone())?;
    for pair in headers
        .get("cookie")
        .into_iter()
        .flat_map(|all| all.split(';'))
    {
        let Some((name, value)) = pair.split_once('=') else {
            continue;
        };
        let (name, value) = (name.trim(), value.trim());
        if !name.is_empty() {
            cookies.set(name, urlencoding::decode(value).as_deref().unwrap_or(value))?;
        }
    }
    Ok(cookies)
}

/// Path parameters captured from the URL pattern. Repeatable ones (`:name+`,
/// `:name*`) are arrays, as in MSW.
pub fn params_object<'js>(
    ctx: &Ctx<'js>,
    captures: &FxHashMap<String, String>,
) -> Result<Object<'js>> {
    let params = Object::new(ctx.clone())?;
    for (name, value) in msw_params(captures) {
        match value {
            MswParamValue::Single(one) => params.set(name, one)?,
            MswParamValue::List(all) => params.set(name, all)?,
        }
    }
    Ok(params)
}

/// The absolute URL, from the Host header, path and query. A request has no scheme
/// by the time it reaches the engine, so it is taken to be http.
fn absolute_url(context: &RequestContext) -> String {
    if context.uri.contains("://") {
        return context.uri.clone();
    }
    let host = context
        .headers
        .get("host")
        .map_or("localhost", String::as_str);
    // The query as it was sent, where it is known.
    if context.uri.contains('?') {
        return format!("http://{host}{}", context.uri);
    }
    let mut url = format!("http://{host}{}", context.path);
    let mut separator = '?';
    for (name, value) in &context.query {
        url.push(separator);
        separator = '&';
        url.push_str(name);
        if !value.is_empty() {
            url.push('=');
            url.push_str(value);
        }
    }
    url
}

/// The Fetch `Request` of what reached the engine.
fn fetch_request(context: &RequestContext, body: Bytes) -> web::Request {
    let split = |(name, value): (&String, &String)| {
        // Several `set-cookie` are one value here, a line for each.
        let lines = value
            .split('\n')
            .map(|line| (name.clone(), line.to_string()));
        lines.collect::<Vec<_>>()
    };
    web::Request {
        method: context.method.clone(),
        url: absolute_url(context),
        headers: context.headers.iter().flat_map(split).collect(),
        body: Some(body),
    }
}

/// What every resolver is told of its request.
#[ferrijs::mixin]
impl Received {
    #[js(get)]
    pub fn request_id(&self) -> String {
        format!("req:{:x}", self.id)
    }

    /// The Fetch `Request`: the same one for the rest of the call.
    #[js(get)]
    pub fn request(&mut self, ctx: Ctx<'js>) -> Result<Value<'js>> {
        if let Some(request) = &self.request {
            return Ok(request.clone());
        }
        let request = fetch_request(&self.context, self.body.clone()).into_js(&ctx)?;
        self.request = Some(request.clone());
        Ok(request)
    }

    #[js(get)]
    pub fn cookies(&self, ctx: Ctx<'js>) -> Result<Object<'js>> {
        cookies_object(&ctx, &self.context.headers)
    }
}

/// What the resolvers of the protocols over JSON have beside that.
macro_rules! json_body {
    ($name:ident) => {
        impl<'js> $name<'js> {
            /// A field of the body, which is parsed once.
            fn field(&mut self, ctx: &Ctx<'js>, name: &str) -> Result<Value<'js>> {
                if self.json.is_none() {
                    self.json = Some(ctx.json_parse(&self.body[..]).unwrap_or_else(|_| {
                        ctx.catch();
                        Value::new_null(ctx.clone())
                    }));
                }
                match self.json.as_ref().and_then(Value::as_object) {
                    Some(body) => body.get(name),
                    None => Ok(Value::new_undefined(ctx.clone())),
                }
            }
        }
    };
}

/// HTTP resolver info: MSW's `{ request, params, cookies, requestId }`.
#[ferrijs::class(rename = "RequestInfo")]
pub struct RequestInfo<'js> {
    context: RequestContext,
    body: Bytes,
    id: u64,
    request: Option<Value<'js>>,
}

impl RequestInfo<'_> {
    pub fn new(mut context: RequestContext) -> Self {
        Self {
            body: take_body(&mut context),
            context,
            id: next_id(),
            request: None,
        }
    }
}

#[ferrijs::methods(with(Received))]
impl<'js> RequestInfo<'js> {
    /// Path parameters captured from the URL pattern. Repeatable params
    /// (`:name+` / `:name*`) surface as arrays (MSW semantics).
    #[js(get)]
    pub fn params(&self, ctx: Ctx<'js>) -> Result<Object<'js>> {
        params_object(&ctx, &self.context.captures)
    }
}

/// GraphQL resolver info: MSW's `{ query, variables, operationName,
/// cookies, request, requestId }`.
#[ferrijs::class(rename = "GraphQLRequestInfo")]
pub struct GraphQLRequestInfo<'js> {
    context: RequestContext,
    body: Bytes,
    id: u64,
    request: Option<Value<'js>>,
    json: Option<Value<'js>>,
}

impl GraphQLRequestInfo<'_> {
    pub fn new(mut context: RequestContext) -> Self {
        Self {
            body: take_body(&mut context),
            context,
            id: next_id(),
            request: None,
            json: None,
        }
    }
}

json_body!(GraphQLRequestInfo);

#[ferrijs::methods(with(Received))]
impl<'js> GraphQLRequestInfo<'js> {
    /// The GraphQL document string.
    #[js(get)]
    pub fn query(&mut self, ctx: Ctx<'js>) -> Result<Value<'js>> {
        self.field(&ctx, "query")
    }

    #[js(get)]
    pub fn variables(&mut self, ctx: Ctx<'js>) -> Result<Value<'js>> {
        let value = self.field(&ctx, "variables")?;
        if value.is_undefined() || value.is_null() {
            return Ok(Object::new(ctx)?.into_value());
        }
        Ok(value)
    }

    /// Explicit operationName field, falling back to the name declared in
    /// the query document.
    #[js(get)]
    pub fn operation_name(&mut self, ctx: Ctx<'js>) -> Result<Value<'js>> {
        let explicit = self.field(&ctx, "operationName")?;
        if !explicit.is_undefined() && !explicit.is_null() {
            return Ok(explicit);
        }
        let doc = self.field(&ctx, "query")?;
        let name = doc.as_string().and_then(|s| {
            let doc = s.to_string().ok()?;
            crate::engine::MockMatcher::operation_name_from_query(&doc).map(str::to_string)
        });
        match name {
            Some(name) => Ok(JsString::from_str(ctx, &name)?.into_value()),
            None => Ok(Value::new_undefined(ctx)),
        }
    }
}

/// MCP resolver info passed to `mcp.tool`, `mcp.resource`, `mcp.prompt`, `mcp.method`
/// handlers: `{ id, method, tool, name, uri, prompt, arguments, params, rpcParams,
/// progressToken, sessionId, protocolVersion, cookies, request, requestId }`.
#[ferrijs::class(rename = "McpRequestInfo")]
pub struct McpRequestInfo<'js> {
    context: RequestContext,
    body: Bytes,
    id: u64,
    request: Option<Value<'js>>,
    json: Option<Value<'js>>,
}

impl McpRequestInfo<'_> {
    pub fn new(mut context: RequestContext) -> Self {
        Self {
            body: take_body(&mut context),
            context,
            id: next_id(),
            request: None,
            json: None,
        }
    }
}

json_body!(McpRequestInfo);

impl<'js> McpRequestInfo<'js> {
    fn rpc_params_object(&mut self, ctx: &Ctx<'js>) -> Result<Option<Object<'js>>> {
        Ok(self.field(ctx, "params")?.into_object())
    }

    fn header(&self, name: &str) -> Option<String> {
        let mut headers = self.context.headers.iter();
        let (_, value) = headers.find(|(known, _)| known.eq_ignore_ascii_case(name))?;
        Some(value.clone())
    }
}

#[ferrijs::methods(with(Received))]
impl<'js> McpRequestInfo<'js> {
    #[js(get)]
    pub fn id(&mut self, ctx: Ctx<'js>) -> Result<Value<'js>> {
        self.field(&ctx, "id")
    }

    #[js(get)]
    pub fn method(&mut self, ctx: Ctx<'js>) -> Result<Value<'js>> {
        self.field(&ctx, "method")
    }

    #[js(get)]
    pub fn tool(&mut self, ctx: Ctx<'js>) -> Result<Value<'js>> {
        let m = self.field(&ctx, "method")?;
        if m.as_string().and_then(|s| s.to_string().ok()).as_deref() != Some("tools/call") {
            return Ok(Value::new_undefined(ctx));
        }
        match self.rpc_params_object(&ctx)? {
            Some(p) => p.get("name"),
            None => Ok(Value::new_undefined(ctx)),
        }
    }

    #[js(get)]
    pub fn name(&mut self, ctx: Ctx<'js>) -> Result<Value<'js>> {
        match self.rpc_params_object(&ctx)? {
            Some(p) => p.get("name"),
            None => Ok(Value::new_undefined(ctx)),
        }
    }

    #[js(get)]
    pub fn uri(&mut self, ctx: Ctx<'js>) -> Result<Value<'js>> {
        match self.rpc_params_object(&ctx)? {
            Some(p) => p.get("uri"),
            None => Ok(Value::new_undefined(ctx)),
        }
    }

    #[js(get)]
    pub fn prompt(&mut self, ctx: Ctx<'js>) -> Result<Value<'js>> {
        let m = self.field(&ctx, "method")?;
        if m.as_string().and_then(|s| s.to_string().ok()).as_deref() != Some("prompts/get") {
            return Ok(Value::new_undefined(ctx));
        }
        match self.rpc_params_object(&ctx)? {
            Some(p) => p.get("name"),
            None => Ok(Value::new_undefined(ctx)),
        }
    }

    #[js(get)]
    pub fn arguments(&mut self, ctx: Ctx<'js>) -> Result<Value<'js>> {
        if let Some(p) = self.rpc_params_object(&ctx)? {
            let val: Value<'js> = p.get("arguments")?;
            if !val.is_undefined() && !val.is_null() {
                return Ok(val);
            }
        }
        Ok(Object::new(ctx)?.into_value())
    }

    /// URI template / URL path captures (`logs://service/{name}` -> `{ name }`).
    #[js(get)]
    pub fn params(&self, ctx: Ctx<'js>) -> Result<Object<'js>> {
        params_object(&ctx, &self.context.captures)
    }

    #[js(get)]
    pub fn rpc_params(&mut self, ctx: Ctx<'js>) -> Result<Value<'js>> {
        let val = self.field(&ctx, "params")?;
        if val.is_undefined() || val.is_null() {
            return Ok(Object::new(ctx)?.into_value());
        }
        Ok(val)
    }

    #[js(get)]
    pub fn progress_token(&mut self, ctx: Ctx<'js>) -> Result<Value<'js>> {
        if let Some(p) = self.rpc_params_object(&ctx)? {
            let meta: Value<'js> = p.get("_meta")?;
            if let Some(meta_obj) = meta.into_object() {
                return meta_obj.get("progressToken");
            }
        }
        Ok(Value::new_undefined(ctx))
    }

    #[js(get)]
    pub fn session_id(&self) -> Option<String> {
        self.header("mcp-session-id")
    }

    #[js(get)]
    pub fn protocol_version(&self) -> Option<String> {
        self.header("mcp-protocol-version")
    }
}

/// AI / LLM resolver info passed to `ai.openai.*`, `ai.anthropic.messages`,
/// and `ai.gemini.generate` handlers: `{ protocol, model, prompt, system,
/// toolResults, hasToolResult, stream, messageCount, cookies, request, requestId }`.
#[ferrijs::class(rename = "AiRequestInfo")]
pub struct AiRequestInfo<'js> {
    context: RequestContext,
    body: Bytes,
    id: u64,
    request: Option<Value<'js>>,
    info: crate::ai::request::AiRequestInfo,
}

impl AiRequestInfo<'_> {
    pub fn new(mut context: RequestContext) -> Self {
        let query_str = context.uri.split_once('?').map(|(_, q)| q);
        let parsed = context.body_json.clone().or_else(|| {
            context
                .body
                .as_deref()
                .and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok())
        });
        let info =
            crate::ai::request::AiRequestInfo::extract(&context.path, query_str, parsed.as_ref());
        Self {
            body: take_body(&mut context),
            context,
            info,
            id: next_id(),
            request: None,
        }
    }
}

#[ferrijs::methods(with(Received))]
impl<'js> AiRequestInfo<'js> {
    #[js(get)]
    pub fn protocol(&self) -> Option<&'static str> {
        self.info.inferred_protocol.map(|p| match p {
            crate::config::ai::AiProtocol::OpenaiChat => "openai_chat",
            crate::config::ai::AiProtocol::OpenaiResponses => "openai_responses",
            crate::config::ai::AiProtocol::Anthropic => "anthropic",
            crate::config::ai::AiProtocol::Gemini => "gemini",
        })
    }

    #[js(get)]
    pub fn model(&self) -> Option<String> {
        self.info.model.clone()
    }

    #[js(get)]
    pub fn prompt(&self) -> Option<String> {
        self.info.prompt.clone()
    }

    #[js(get)]
    pub fn system(&self) -> Option<String> {
        self.info.system.clone()
    }

    #[js(get)]
    pub fn tool_results(&self, ctx: Ctx<'js>) -> Result<Value<'js>> {
        let arr = Array::new(ctx.clone())?;
        for (idx, tr) in self.info.tool_results.iter().enumerate() {
            let item = Object::new(ctx.clone())?;
            item.set("name", tr.name.clone())?;
            item.set("callId", tr.call_id.clone())?;
            item.set("content", tr.content.clone())?;
            arr.set(idx, item)?;
        }
        Ok(arr.into_value())
    }

    #[js(get)]
    pub fn has_tool_result(&self) -> bool {
        self.info.has_tool_result
    }

    #[js(get)]
    pub fn stream(&self) -> bool {
        self.info.stream
    }

    #[js(get)]
    pub fn message_count(&self) -> usize {
        self.info.message_count
    }
}
