//! First-class QuickJS MCP bindings: `mcp.{tool, resource, prompt, method, link}`
//! and `McpResponse.{text, json, content, error, rpcError, resourceText, resourceBlob, prompt, stream}`.

// rquickjs `Func` / method targets must take FromJs params owned and `Ctx` by value.
#![allow(clippy::needless_pass_by_value)]

use rquickjs::function::{Func, Opt, This};
use rquickjs::{
    Class, Ctx, Exception, Function, JsLifetime, Object, Persistent, Value, class::Trace,
};
use serde_json::{Value as JsonValue, json};
use tokio::sync::mpsc;

use crate::config::mcp::{McpResponseConfig, McpRpcErrorConfig};
use crate::handler::MCP_RESPONSE_MARKER_HEADER;
use crate::scripting::slots::{
    ScriptGraphQLName, ScriptMcpCatalogMeta, ScriptMcpTarget, ScriptMockKind, ScriptMockSpec,
    with_slots,
};
use crate::types::{SseMessage, SseSinkMsg};

fn throw(message: impl std::fmt::Display) -> rquickjs::Error {
    rquickjs::Error::new_from_js_message("ferrimock", "Error", message.to_string())
}

fn js_to_json(value: Value<'_>) -> rquickjs::Result<JsonValue> {
    ferrijs_serde::from_value(value).map_err(throw)
}

fn matching_flags(flags: &str) -> String {
    flags.chars().filter(|c| "ims".contains(*c)).collect()
}

fn as_regexp(value: &Value<'_>) -> rquickjs::Result<Option<(String, String)>> {
    let Some(obj) = value.as_object() else {
        return Ok(None);
    };
    let Ok(source) = obj.get::<_, String>("source") else {
        return Ok(None);
    };
    let flags: String = obj.get::<_, Option<String>>("flags")?.unwrap_or_default();
    Ok(Some((source, matching_flags(&flags))))
}

fn parse_name_or_regex(value: Value<'_>, label: &str) -> rquickjs::Result<ScriptGraphQLName> {
    if let Some(s) = value.as_string() {
        return Ok(ScriptGraphQLName::Exact(s.to_string()?));
    }
    if let Some((source, flags)) = as_regexp(&value)? {
        return Ok(ScriptGraphQLName::Regex { source, flags });
    }
    Err(rquickjs::Error::new_from_js_message(
        "ferrimock",
        "TypeError",
        format!("{label} must be a string or RegExp"),
    ))
}

fn is_generator_fn(handler: &Function<'_>) -> bool {
    handler.as_object().is_some_and(|obj| {
        obj.get::<_, Object<'_>>("constructor")
            .and_then(|ctor| ctor.get::<_, String>("name"))
            .is_ok_and(|name| name == "GeneratorFunction" || name == "AsyncGeneratorFunction")
    })
}

struct ParsedMcpOptions {
    once: bool,
    times: Option<u32>,
    id: Option<String>,
    meta: Option<Box<ScriptMcpCatalogMeta>>,
}

fn parse_mcp_options(options: Option<Object<'_>>) -> rquickjs::Result<ParsedMcpOptions> {
    let Some(obj) = options else {
        return Ok(ParsedMcpOptions {
            once: false,
            times: None,
            id: None,
            meta: None,
        });
    };
    let once = obj.get::<_, Option<bool>>("once")?.unwrap_or(false);
    let times = obj.get::<_, Option<u32>>("times")?;
    let id = obj.get::<_, Option<String>>("id")?;

    let description = obj.get::<_, Option<String>>("description")?;
    let title = obj.get::<_, Option<String>>("title")?;
    let name = obj.get::<_, Option<String>>("name")?;
    let mime_type = obj
        .get::<_, Option<String>>("mimeType")?
        .or(obj.get::<_, Option<String>>("mime_type")?);
    let input_schema = obj
        .get::<_, Option<Value<'_>>>("inputSchema")?
        .or(obj.get::<_, Option<Value<'_>>>("input_schema")?)
        .filter(|v| !v.is_undefined() && !v.is_null())
        .map(js_to_json)
        .transpose()?;
    let output_schema = obj
        .get::<_, Option<Value<'_>>>("outputSchema")?
        .or(obj.get::<_, Option<Value<'_>>>("output_schema")?)
        .filter(|v| !v.is_undefined() && !v.is_null())
        .map(js_to_json)
        .transpose()?;
    let arguments = obj
        .get::<_, Option<Value<'_>>>("arguments")?
        .filter(|v| !v.is_undefined() && !v.is_null())
        .map(js_to_json)
        .transpose()?;

    let meta = if description.is_some()
        || title.is_some()
        || name.is_some()
        || mime_type.is_some()
        || input_schema.is_some()
        || output_schema.is_some()
        || arguments.is_some()
    {
        Some(Box::new(ScriptMcpCatalogMeta {
            description,
            title,
            name,
            mime_type,
            input_schema,
            output_schema,
            arguments,
        }))
    } else {
        None
    };

    Ok(ParsedMcpOptions {
        once,
        times,
        id,
        meta,
    })
}

fn register_mcp<'js>(
    ctx: &Ctx<'js>,
    target: ScriptMcpTarget,
    endpoint: Option<String>,
    handler: Function<'js>,
    options: Option<Object<'js>>,
) -> rquickjs::Result<()> {
    let parsed = parse_mcp_options(options)?;
    let is_generator = is_generator_fn(&handler);
    let persistent = Persistent::save(ctx, handler);
    with_slots(ctx, |slots| {
        let slot = slots.insert(persistent);
        slots.push_spec(ScriptMockSpec {
            kind: ScriptMockKind::Mcp {
                target,
                endpoint,
                meta: parsed.meta,
                times: parsed.times,
                id: parsed.id,
            },
            slot,
            once: parsed.once,
            is_generator,
        });
    })
}

fn mcp_tool<'js>(
    ctx: Ctx<'js>,
    name: Value<'js>,
    handler: Function<'js>,
    options: Opt<Object<'js>>,
) -> rquickjs::Result<()> {
    let pat = parse_name_or_regex(name, "MCP tool name")?;
    register_mcp(&ctx, ScriptMcpTarget::Tool(pat), None, handler, options.0)
}

fn mcp_resource<'js>(
    ctx: Ctx<'js>,
    uri: String,
    handler: Function<'js>,
    options: Opt<Object<'js>>,
) -> rquickjs::Result<()> {
    register_mcp(
        &ctx,
        ScriptMcpTarget::Resource(uri),
        None,
        handler,
        options.0,
    )
}

fn mcp_prompt<'js>(
    ctx: Ctx<'js>,
    name: Value<'js>,
    handler: Function<'js>,
    options: Opt<Object<'js>>,
) -> rquickjs::Result<()> {
    let pat = parse_name_or_regex(name, "MCP prompt name")?;
    register_mcp(&ctx, ScriptMcpTarget::Prompt(pat), None, handler, options.0)
}

fn mcp_method<'js>(
    ctx: Ctx<'js>,
    method: Value<'js>,
    handler: Function<'js>,
    options: Opt<Object<'js>>,
) -> rquickjs::Result<()> {
    let pat = parse_name_or_regex(method, "MCP method")?;
    register_mcp(&ctx, ScriptMcpTarget::Method(pat), None, handler, options.0)
}

fn link_endpoint(ctx: &Ctx<'_>, this: &Object<'_>) -> rquickjs::Result<String> {
    this.get::<_, Option<String>>("__ferrimockMcpEndpoint")?
        .ok_or_else(|| {
            Exception::throw_type(
                ctx,
                "mcp.link handlers must be called on the link object (ops.tool(...), not a detached reference)",
            )
        })
}

fn link_tool<'js>(
    ctx: Ctx<'js>,
    this: This<Object<'js>>,
    name: Value<'js>,
    handler: Function<'js>,
    options: Opt<Object<'js>>,
) -> rquickjs::Result<()> {
    let endpoint = link_endpoint(&ctx, &this.0)?;
    let pat = parse_name_or_regex(name, "MCP tool name")?;
    register_mcp(
        &ctx,
        ScriptMcpTarget::Tool(pat),
        Some(endpoint),
        handler,
        options.0,
    )
}

fn link_resource<'js>(
    ctx: Ctx<'js>,
    this: This<Object<'js>>,
    uri: String,
    handler: Function<'js>,
    options: Opt<Object<'js>>,
) -> rquickjs::Result<()> {
    let endpoint = link_endpoint(&ctx, &this.0)?;
    register_mcp(
        &ctx,
        ScriptMcpTarget::Resource(uri),
        Some(endpoint),
        handler,
        options.0,
    )
}

fn link_prompt<'js>(
    ctx: Ctx<'js>,
    this: This<Object<'js>>,
    name: Value<'js>,
    handler: Function<'js>,
    options: Opt<Object<'js>>,
) -> rquickjs::Result<()> {
    let endpoint = link_endpoint(&ctx, &this.0)?;
    let pat = parse_name_or_regex(name, "MCP prompt name")?;
    register_mcp(
        &ctx,
        ScriptMcpTarget::Prompt(pat),
        Some(endpoint),
        handler,
        options.0,
    )
}

fn link_method<'js>(
    ctx: Ctx<'js>,
    this: This<Object<'js>>,
    method: Value<'js>,
    handler: Function<'js>,
    options: Opt<Object<'js>>,
) -> rquickjs::Result<()> {
    let endpoint = link_endpoint(&ctx, &this.0)?;
    let pat = parse_name_or_regex(method, "MCP method")?;
    register_mcp(
        &ctx,
        ScriptMcpTarget::Method(pat),
        Some(endpoint),
        handler,
        options.0,
    )
}

fn mcp_link(ctx: Ctx<'_>, url: String) -> rquickjs::Result<Object<'_>> {
    let scoped = Object::new(ctx)?;
    scoped.set("__ferrimockMcpEndpoint", url)?;
    scoped.set("tool", Func::from(link_tool))?;
    scoped.set("resource", Func::from(link_resource))?;
    scoped.set("prompt", Func::from(link_prompt))?;
    scoped.set("method", Func::from(link_method))?;
    Ok(scoped)
}

// ---------------------------------------------------------------------------
// McpResponse builders & McpStreamWriter
// ---------------------------------------------------------------------------

/// Build an object representing a marked MCP response payload.
fn make_mcp_response_obj<'js>(
    ctx: &Ctx<'js>,
    config: &McpResponseConfig,
) -> rquickjs::Result<Object<'js>> {
    let obj = Object::new(ctx.clone())?;
    let json_str = serde_json::to_string(config).map_err(throw)?;
    obj.set("__ferrimockMcpResponse", true)?;
    obj.set("status", 200u16)?;
    let headers = Object::new(ctx.clone())?;
    headers.set(MCP_RESPONSE_MARKER_HEADER, "1")?;
    headers.set("content-type", "application/json")?;
    obj.set("headers", headers)?;
    obj.set("body", json_str)?;
    Ok(obj)
}

fn mcp_resp_text(ctx: Ctx<'_>, text: String) -> rquickjs::Result<Object<'_>> {
    make_mcp_response_obj(
        &ctx,
        &McpResponseConfig {
            text: Some(text),
            ..McpResponseConfig::default()
        },
    )
}

fn mcp_resp_json<'js>(ctx: Ctx<'js>, data: Value<'js>) -> rquickjs::Result<Object<'js>> {
    let val = js_to_json(data)?;
    make_mcp_response_obj(
        &ctx,
        &McpResponseConfig {
            structured_content: Some(val),
            ..McpResponseConfig::default()
        },
    )
}

fn mcp_resp_content<'js>(ctx: Ctx<'js>, blocks: Value<'js>) -> rquickjs::Result<Object<'js>> {
    let val = js_to_json(blocks)?;
    let arr = match val {
        JsonValue::Array(a) => a,
        other => vec![other],
    };
    make_mcp_response_obj(
        &ctx,
        &McpResponseConfig {
            content: Some(arr),
            ..McpResponseConfig::default()
        },
    )
}

fn mcp_resp_error(ctx: Ctx<'_>, message: String) -> rquickjs::Result<Object<'_>> {
    make_mcp_response_obj(
        &ctx,
        &McpResponseConfig {
            text: Some(message),
            is_error: true,
            ..McpResponseConfig::default()
        },
    )
}

fn mcp_resp_rpc_error<'js>(
    ctx: Ctx<'js>,
    code: i64,
    message: String,
    data: Opt<Value<'js>>,
) -> rquickjs::Result<Object<'js>> {
    let data = data
        .0
        .filter(|v| !v.is_undefined() && !v.is_null())
        .map(js_to_json)
        .transpose()?;
    make_mcp_response_obj(
        &ctx,
        &McpResponseConfig {
            error: Some(McpRpcErrorConfig {
                code,
                message,
                data,
            }),
            ..McpResponseConfig::default()
        },
    )
}

fn mcp_resp_resource_text(
    ctx: Ctx<'_>,
    uri: String,
    text: String,
    mime_type: Opt<String>,
) -> rquickjs::Result<Object<'_>> {
    make_mcp_response_obj(
        &ctx,
        &McpResponseConfig {
            uri: Some(uri),
            resource_text: Some(text),
            mime_type: mime_type.0,
            ..McpResponseConfig::default()
        },
    )
}

fn mcp_resp_resource_blob(
    ctx: Ctx<'_>,
    uri: String,
    blob: String,
    mime_type: Opt<String>,
) -> rquickjs::Result<Object<'_>> {
    make_mcp_response_obj(
        &ctx,
        &McpResponseConfig {
            uri: Some(uri),
            resource_blob: Some(blob),
            mime_type: mime_type.0,
            ..McpResponseConfig::default()
        },
    )
}

fn mcp_resp_prompt<'js>(
    ctx: Ctx<'js>,
    messages: Value<'js>,
    description: Opt<String>,
) -> rquickjs::Result<Object<'js>> {
    let val = js_to_json(messages)?;
    let msgs = match val {
        JsonValue::Array(a) => a,
        other => vec![other],
    };
    make_mcp_response_obj(
        &ctx,
        &McpResponseConfig {
            messages: Some(msgs),
            description: description.0,
            ..McpResponseConfig::default()
        },
    )
}

fn mcp_resp_raw_result<'js>(ctx: Ctx<'js>, result: Value<'js>) -> rquickjs::Result<Object<'js>> {
    make_mcp_response_obj(
        &ctx,
        &McpResponseConfig {
            raw_result: Some(js_to_json(result)?),
            ..McpResponseConfig::default()
        },
    )
}

fn mcp_resp_input_required<'js>(
    ctx: Ctx<'js>,
    requests: Value<'js>,
    state: Opt<String>,
) -> rquickjs::Result<Object<'js>> {
    let mut result = serde_json::Map::new();
    result.insert("resultType".to_string(), json!("input_required"));
    result.insert("inputRequests".to_string(), js_to_json(requests)?);
    if let Some(state) = state.0 {
        result.insert("requestState".to_string(), json!(state));
    }
    make_mcp_response_obj(
        &ctx,
        &McpResponseConfig {
            raw_result: Some(JsonValue::Object(result)),
            ..McpResponseConfig::default()
        },
    )
}

fn mcp_resp_stream<'js>(ctx: Ctx<'js>, callback: Function<'js>) -> rquickjs::Result<Object<'js>> {
    let obj = Object::new(ctx)?;
    obj.set("__ferrimockMcpStream", callback)?;
    Ok(obj)
}

/// Live stream writer passed to `McpResponse.stream((stream) => ...)` in QuickJS.
#[derive(Trace, JsLifetime)]
#[rquickjs::class(rename = "McpStreamWriter")]
pub struct McpStreamWriter {
    #[qjs(skip_trace)]
    tx: mpsc::UnboundedSender<SseSinkMsg>,
    #[qjs(skip_trace)]
    progress_token: Option<JsonValue>,
}

impl McpStreamWriter {
    pub fn new(tx: mpsc::UnboundedSender<SseSinkMsg>, progress_token: Option<JsonValue>) -> Self {
        Self { tx, progress_token }
    }

    fn emit(&self, payload: &JsonValue) {
        let _ = self.tx.send(SseSinkMsg::Message(SseMessage {
            id: None,
            event: Some("message".to_string()),
            data: payload.to_string(),
            retry: None,
        }));
    }
}

#[rquickjs::methods]
impl McpStreamWriter {
    /// Emit an MCP `notifications/message` log notification.
    pub fn log(&self, level: String, data: Value<'_>, logger: Opt<String>) -> rquickjs::Result<()> {
        let data_json = js_to_json(data)?;
        let mut p = serde_json::Map::new();
        p.insert("level".to_string(), json!(level));
        if let Some(l) = logger.0 {
            p.insert("logger".to_string(), json!(l));
        }
        p.insert("data".to_string(), data_json);
        self.emit(&json!({
            "jsonrpc": "2.0",
            "method": "notifications/message",
            "params": JsonValue::Object(p),
        }));
        Ok(())
    }

    /// Emit an MCP `notifications/progress` notification.
    pub fn progress(&self, progress: f64, total: Opt<f64>, message: Opt<String>) {
        let token = self
            .progress_token
            .clone()
            .unwrap_or_else(|| json!("default"));
        let mut p = serde_json::Map::new();
        p.insert("progressToken".to_string(), token);
        p.insert("progress".to_string(), json!(progress));
        if let Some(t) = total.0 {
            p.insert("total".to_string(), json!(t));
        }
        if let Some(m) = message.0 {
            p.insert("message".to_string(), json!(m));
        }
        self.emit(&json!({
            "jsonrpc": "2.0",
            "method": "notifications/progress",
            "params": JsonValue::Object(p),
        }));
    }

    /// Emit an arbitrary JSON-RPC 2.0 notification over the MCP SSE stream.
    pub fn notify(&self, method: String, params: Opt<Value<'_>>) -> rquickjs::Result<()> {
        let params_json = params
            .0
            .filter(|v| !v.is_undefined() && !v.is_null())
            .map(js_to_json)
            .transpose()?;
        let mut msg = serde_json::Map::new();
        msg.insert("jsonrpc".to_string(), json!("2.0"));
        msg.insert("method".to_string(), json!(method));
        if let Some(p) = params_json {
            msg.insert("params".to_string(), p);
        }
        self.emit(&JsonValue::Object(msg));
        Ok(())
    }
}

/// Extract an [`McpResponseConfig`] if `value` was created by `McpResponse.*`.
pub fn extract_mcp_response_config(value: &Value<'_>) -> Option<McpResponseConfig> {
    let obj = value.as_object()?;
    let is_mcp = obj
        .get::<_, bool>("__ferrimockMcpResponse")
        .unwrap_or(false);
    if !is_mcp {
        return None;
    }
    let body: String = obj.get("body").ok()?;
    serde_json::from_str::<McpResponseConfig>(&body).ok()
}

/// Extract the stream callback if `value` was created by `McpResponse.stream(fn)`.
pub fn extract_mcp_stream_callback<'js>(value: &Value<'js>) -> Option<Function<'js>> {
    let obj = value.as_object()?;
    obj.get::<_, Function<'js>>("__ferrimockMcpStream").ok()
}

pub fn install(ctx: &Ctx<'_>) -> rquickjs::Result<()> {
    Class::<McpStreamWriter>::define(&ctx.globals())?;

    let mcp = Object::new(ctx.clone())?;
    mcp.set("tool", Func::from(mcp_tool))?;
    mcp.set("resource", Func::from(mcp_resource))?;
    mcp.set("prompt", Func::from(mcp_prompt))?;
    mcp.set("method", Func::from(mcp_method))?;
    mcp.set("link", Func::from(mcp_link))?;
    ctx.globals().set("mcp", mcp)?;

    let resp = Object::new(ctx.clone())?;
    resp.set("text", Func::from(mcp_resp_text))?;
    resp.set("json", Func::from(mcp_resp_json))?;
    resp.set("content", Func::from(mcp_resp_content))?;
    resp.set("error", Func::from(mcp_resp_error))?;
    resp.set("rpcError", Func::from(mcp_resp_rpc_error))?;
    resp.set("resourceText", Func::from(mcp_resp_resource_text))?;
    resp.set("resourceBlob", Func::from(mcp_resp_resource_blob))?;
    resp.set("prompt", Func::from(mcp_resp_prompt))?;
    resp.set("rawResult", Func::from(mcp_resp_raw_result))?;
    resp.set("inputRequired", Func::from(mcp_resp_input_required))?;
    resp.set("stream", Func::from(mcp_resp_stream))?;
    ctx.globals().set("McpResponse", resp)?;

    Ok(())
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]
mod tests {
    use crate::engine::{MockMatcher, MockRegistry};
    use crate::scripting::ScriptHost;
    use crate::types::{DynamicStreamOutcome, RequestContext, SseSinkMsg, StreamingResponse};
    use serde_json::{Value, json};
    use tempfile::TempDir;

    #[tokio::test]
    async fn quickjs_mcp_dsl_end_to_end() {
        let dir = TempDir::new().unwrap();
        let file = dir.path().join("mcp.ts");
        std::fs::write(
            &file,
            r#"
            import { mcp, McpResponse } from "ferrimock";

            const ops = mcp.link("https://mcp.ops.test/mcp");

            ops.tool("deploy_service", ({ arguments: args }) =>
                McpResponse.json({ target: args.target, ok: true }),
                { description: "Deploy a service" }
            );

            ops.tool("stream_deploy", ({ arguments: args }) =>
                McpResponse.stream(async (stream) => {
                    stream.log("info", `Deploying ${args.target}`, "ops");
                    stream.progress(1, 2, "Building");
                    return McpResponse.text(`Done ${args.target}`);
                })
            );

            ops.resource("logs://service/{name}", ({ params }) =>
                McpResponse.resourceText(`logs://service/${params.name}`, `healthy ${params.name}`, "text/plain")
            );

            ops.prompt("incident_brief", ({ arguments: args }) =>
                McpResponse.prompt([{ role: "user", content: { type: "text", text: `Triage ${args.service}` } }], "Brief")
            );
            "#,
        )
        .unwrap();

        let host = ScriptHost::new();
        let defs = host.load_file(&file, Some(dir.path())).await.unwrap();
        assert_eq!(defs.len(), 4);

        let registry = MockRegistry::new();
        for d in defs {
            registry.add_mock(d);
        }
        let matcher = MockMatcher::new(registry);

        let mut headers = ::http::HeaderMap::new();
        headers.insert(::http::header::HOST, "mcp.ops.test".parse().unwrap());

        // 1. JSON tool call
        let body = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": { "name": "deploy_service", "arguments": { "target": "prod" } }
        })
        .to_string();
        let m = matcher
            .find_match(
                &::http::Method::POST,
                "/mcp",
                None,
                &headers,
                Some(body.as_bytes()),
            )
            .expect("deploy_service matched");
        let Some(StreamingResponse::DynamicStream(stream_fn)) = &m.mock.streaming else {
            panic!("expected DynamicStream");
        };
        let mut ctx =
            RequestContext::from_request("POST", "/mcp", None, &headers, Some(body.as_bytes()));
        ctx.captures = m.captures;
        match stream_fn(ctx).await.unwrap() {
            DynamicStreamOutcome::Buffered(resp) => {
                let v: Value = serde_json::from_slice(&resp.body).unwrap();
                assert_eq!(v["result"]["structuredContent"]["target"], "prod");
                assert_eq!(v["result"]["structuredContent"]["ok"], true);
            }
            DynamicStreamOutcome::Sse { .. } => panic!("expected buffered JSON"),
        }

        // 2. Streaming tool call with log + progress + final result
        let stream_body = json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "stream_deploy",
                "arguments": { "target": "staging" },
                "_meta": { "progressToken": "tok-1" }
            }
        })
        .to_string();
        let m2 = matcher
            .find_match(
                &::http::Method::POST,
                "/mcp",
                None,
                &headers,
                Some(stream_body.as_bytes()),
            )
            .expect("stream_deploy matched");
        let Some(StreamingResponse::DynamicStream(stream_fn2)) = &m2.mock.streaming else {
            panic!("expected DynamicStream");
        };
        let mut ctx2 = RequestContext::from_request(
            "POST",
            "/mcp",
            None,
            &headers,
            Some(stream_body.as_bytes()),
        );
        ctx2.captures = m2.captures;
        match stream_fn2(ctx2).await.unwrap() {
            DynamicStreamOutcome::Sse { mut rx, .. } => {
                let mut frames = Vec::new();
                while let Some(msg) = rx.recv().await {
                    match msg {
                        SseSinkMsg::Message(m) => {
                            frames.push(serde_json::from_str::<Value>(&m.data).unwrap());
                        }
                        SseSinkMsg::Close => break,
                        SseSinkMsg::Error => panic!("unexpected error"),
                    }
                }
                assert_eq!(frames.len(), 3);
                assert_eq!(frames[0]["method"], "notifications/message");
                assert_eq!(frames[0]["params"]["logger"], "ops");
                assert_eq!(frames[1]["method"], "notifications/progress");
                assert_eq!(frames[1]["params"]["progressToken"], "tok-1");
                assert_eq!(frames[2]["id"], 2);
                assert_eq!(frames[2]["result"]["content"][0]["text"], "Done staging");
            }
            DynamicStreamOutcome::Buffered(_) => panic!("expected SSE stream"),
        }

        // 3. Resource URI template capture
        let res_body = json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "resources/read",
            "params": { "uri": "logs://service/auth" }
        })
        .to_string();
        let m3 = matcher
            .find_match(
                &::http::Method::POST,
                "/mcp",
                None,
                &headers,
                Some(res_body.as_bytes()),
            )
            .expect("resource matched");
        let Some(StreamingResponse::DynamicStream(stream_fn3)) = &m3.mock.streaming else {
            panic!("expected DynamicStream");
        };
        let mut ctx3 =
            RequestContext::from_request("POST", "/mcp", None, &headers, Some(res_body.as_bytes()));
        ctx3.captures = m3.captures;
        match stream_fn3(ctx3).await.unwrap() {
            DynamicStreamOutcome::Buffered(resp) => {
                let v: Value = serde_json::from_slice(&resp.body).unwrap();
                assert_eq!(v["result"]["contents"][0]["text"], "healthy auth");
            }
            DynamicStreamOutcome::Sse { .. } => panic!("expected buffered"),
        }

        // 4. Prompt
        let prompt_body = json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "prompts/get",
            "params": { "name": "incident_brief", "arguments": { "service": "checkout" } }
        })
        .to_string();
        let m4 = matcher
            .find_match(
                &::http::Method::POST,
                "/mcp",
                None,
                &headers,
                Some(prompt_body.as_bytes()),
            )
            .expect("prompt matched");
        let Some(StreamingResponse::DynamicStream(stream_fn4)) = &m4.mock.streaming else {
            panic!("expected DynamicStream");
        };
        let mut ctx4 = RequestContext::from_request(
            "POST",
            "/mcp",
            None,
            &headers,
            Some(prompt_body.as_bytes()),
        );
        ctx4.captures = m4.captures;
        match stream_fn4(ctx4).await.unwrap() {
            DynamicStreamOutcome::Buffered(resp) => {
                let v: Value = serde_json::from_slice(&resp.body).unwrap();
                assert_eq!(
                    v["result"]["messages"][0]["content"]["text"],
                    "Triage checkout"
                );
            }
            DynamicStreamOutcome::Sse { .. } => panic!("expected buffered"),
        }
    }

    #[cfg(feature = "mcp")]
    #[tokio::test]
    async fn a_script_serves_the_revision_without_sessions() {
        let dir = TempDir::new().unwrap();
        let file = dir.path().join("mcp.ts");
        std::fs::write(
            &file,
            r#"
            import { mcp, McpResponse } from "ferrimock";
            mcp.tool("wipe", ({ rpcParams }) =>
                rpcParams.inputResponses
                    ? McpResponse.text(rpcParams.inputResponses.sure.action)
                    : McpResponse.inputRequired({ sure: { method: "elicitation/create" } }, "s1"));
            "#,
        )
        .unwrap();
        let host = ScriptHost::new();
        let mut defs = host.load_file(&file, Some(dir.path())).await.unwrap();
        let Some(StreamingResponse::DynamicStream(handler)) = defs.remove(0).streaming else {
            panic!("expected DynamicStream");
        };
        let ask = async |extra: Value| {
            let mut params = json!({
                "name": "wipe",
                "_meta": {
                    "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                    "io.modelcontextprotocol/clientCapabilities": {},
                },
            });
            params
                .as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            let mut ctx = RequestContext::new();
            for (name, value) in [
                ("mcp-protocol-version", "2026-07-28"),
                ("mcp-method", "tools/call"),
                ("mcp-name", "wipe"),
            ] {
                ctx.headers.insert(name.to_string(), value.to_string());
            }
            let body =
                json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": params });
            ctx.body = Some(body.to_string());
            ctx.body_json = Some(body);
            match handler(ctx).await.unwrap() {
                DynamicStreamOutcome::Buffered(resp) => {
                    serde_json::from_slice::<Value>(&resp.body).unwrap()["result"].clone()
                }
                DynamicStreamOutcome::Sse { .. } => panic!("expected buffered JSON"),
            }
        };
        let asked = ask(json!({})).await;
        assert_eq!(asked["resultType"], "input_required");
        assert_eq!(asked["requestState"], "s1");
        let done = ask(json!({ "inputResponses": { "sure": { "action": "accept" } } })).await;
        assert_eq!(done["resultType"], "complete");
        assert_eq!(done["content"][0]["text"], "accept");
    }
}
