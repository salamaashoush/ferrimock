//! The engine, for a page.
//!
//! Matching, collections, schemas, entities and generators run here. Handlers
//! are JavaScript and stay in the page: `Engine::answer` says which one to
//! call. `packages/core/src/web/native.ts` puts the interface of the Node addon
//! on top, so that everything above it is the same code in both places.

#![cfg(target_family = "wasm")]
// A page has one thread and values of JavaScript cannot leave it, so there is
// nowhere to send a future to.
#![allow(clippy::future_not_send)]

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;

use ferrimock::core::{EntityQuery, global_world};
use ferrimock::engine::{Expected, HostAnswer, MockAction, MockMatcher, MockRegistry};
use ferrimock::handler;
use ferrimock::template::fake_data::{generator, registry as generators};
use ferrimock::types::{
    BodySource, DynamicResponse, DynamicStreamOutcome, HeaderMatcher, HostMatcher, MockDefinition,
    MockRequest, MswParamValue, RequestContext, SseSinkMsg, StreamingResponse, UrlPattern,
    msw_params,
};
use http::{HeaderMap, HeaderName, HeaderValue, Method};
use js_sys::{Array, Function, Object, Promise, Reflect, Uint8Array};
use serde::Deserialize;
use serde_json::{Value, json};
use smallvec::SmallVec;
use tokio::sync::mpsc::UnboundedReceiver;
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::JsFuture;

type Result<T> = std::result::Result<T, JsError>;

fn failure(error: impl std::fmt::Display) -> JsError {
    JsError::new(&error.to_string())
}

fn set(object: &Object, name: &str, value: &JsValue) {
    // Fails only on a frozen object, and these are new.
    let _ = Reflect::set(object, &name.into(), value);
}

fn to_js(value: &Value) -> Result<JsValue> {
    js_sys::JSON::parse(&value.to_string()).map_err(|_| failure("not JSON"))
}

fn from_js(value: &JsValue) -> Result<Value> {
    if value.is_undefined() || value.is_null() {
        return Ok(Value::Null);
    }
    let text = js_sys::JSON::stringify(value).map_err(|_| failure("not JSON"))?;
    serde_json::from_str(&String::from(text)).map_err(failure)
}

/// A handler as the page describes it.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HandlerSpec {
    id: String,
    kind: Kind,
    #[serde(default)]
    method: Option<String>,
    /// A path, a URL, or for `graphql` an operation name.
    #[serde(default)]
    target: Option<String>,
    #[serde(default)]
    regex: Option<RegexSpec>,
    /// Where a `graphql` operation is sent.
    #[serde(default)]
    endpoint: Option<String>,
    #[serde(default)]
    times: Option<u32>,
    /// What `serve` was called with.
    #[serde(default)]
    written: Value,
}

#[derive(Deserialize)]
struct Served {
    what: String,
    options: Value,
}

#[derive(Deserialize, Clone, Copy, PartialEq)]
#[serde(rename_all = "camelCase")]
enum Kind {
    Http,
    Sse,
    Query,
    Mutation,
    Operation,
    WebSocket,
    /// The routes of a type.
    Serve,
}

#[derive(Deserialize)]
struct RegexSpec {
    source: String,
    flags: String,
}

impl RegexSpec {
    /// Flags that change what matches. The others change how a script steps
    /// through matches, or are how this crate reads patterns anyway.
    fn compile(&self) -> Result<regex::Regex> {
        let flags: String = self.flags.chars().filter(|c| "ims".contains(*c)).collect();
        let source = if flags.is_empty() {
            self.source.clone()
        } else {
            format!("(?{flags}){}", self.source)
        };
        regex::Regex::new(&source).map_err(failure)
    }
}

/// Stands where the page's function would: it is called by the page itself.
fn elsewhere() -> ferrimock::types::HandlerFn {
    Arc::new(|_| Box::pin(async { Ok(DynamicResponse::fallthrough()) }))
}

fn definitions(spec: &HandlerSpec) -> Result<Vec<MockDefinition>> {
    let mut mocks = match spec.kind {
        Kind::Serve => {
            let served: Served = serde_json::from_value(spec.written.clone()).map_err(failure)?;
            ferrimock::config::served_from_code(&served.what, served.options, &global_world())
                .map_err(failure)?
        }
        _ => return Ok(vec![definition(spec)?]),
    };
    // The page removes them by the handler that they are of.
    for (at, mock) in mocks.iter_mut().enumerate() {
        mock.id = format!("{}#{at}", spec.id).into();
    }
    Ok(mocks)
}

fn definition(spec: &HandlerSpec) -> Result<MockDefinition> {
    let regex = spec.regex.as_ref().map(RegexSpec::compile).transpose()?;
    let target = spec.target.as_deref().unwrap_or("*");
    let mut mock = match spec.kind {
        Kind::Query => match regex {
            Some(regex) => handler::graphql::query_regex(regex, elsewhere()),
            None => handler::graphql::query(target, elsewhere()),
        },
        Kind::Mutation => match regex {
            Some(regex) => handler::graphql::mutation_regex(regex, elsewhere()),
            None => handler::graphql::mutation(target, elsewhere()),
        },
        Kind::Operation => handler::graphql::operation(elsewhere()),
        Kind::Http | Kind::Sse | Kind::WebSocket | Kind::Serve => {
            let path = if regex.is_some() { "*" } else { target };
            let path = path
                .strip_prefix("wss:")
                .map(|rest| format!("https:{rest}"))
                .or_else(|| path.strip_prefix("ws:").map(|rest| format!("http:{rest}")))
                .unwrap_or_else(|| path.to_string());
            let mut mock = handler::http::all(&path, elsewhere());
            if let Some(regex) = regex {
                mock.request.url_patterns =
                    SmallVec::from_elem(UrlPattern::HrefRegex(regex.into()), 1);
            }
            if let Some(method) = &spec.method {
                let method = method.parse::<Method>().map_err(failure)?;
                mock.request.methods = SmallVec::from_elem(method, 1);
            }
            mock
        }
    };
    if let Some(endpoint) = &spec.endpoint {
        let (host, path) = match UrlPattern::split_absolute_url(endpoint) {
            Some((host, path)) => (Some(host), path),
            None => (None, endpoint.as_str()),
        };
        mock.request.url_patterns = SmallVec::from_elem(UrlPattern::exact(path), 1);
        mock.request.host = host.map(HostMatcher::exact);
    }
    let accept = match spec.kind {
        Kind::Sse => Some(("accept", "text/event-stream")),
        Kind::WebSocket => Some(("upgrade", "(?i)websocket")),
        _ => None,
    };
    if let Some((name, value)) = accept {
        let matcher =
            HeaderMatcher::regex(HeaderName::from_static(name), value).map_err(failure)?;
        mock.request.header_matchers.push(matcher);
    }
    if let Some(function) = mock.response.body.as_handler().cloned() {
        mock.response
            .set_body(BodySource::foreign_handler(function));
    }
    mock.id = spec.id.as_str().into();
    if spec.times.is_some() {
        mock.times = spec.times;
    }
    Ok(mock)
}

type Stream = Rc<RefCell<Option<UnboundedReceiver<SseSinkMsg>>>>;

#[wasm_bindgen]
pub struct Engine {
    registry: Arc<MockRegistry>,
    matcher: MockMatcher,
    /// Ids of the mocks whose function the page holds.
    handlers: RefCell<Vec<String>>,
    streams: Rc<RefCell<HashMap<String, Stream>>>,
    next_stream: Cell<u32>,
}

#[wasm_bindgen]
impl Engine {
    #[wasm_bindgen(constructor)]
    #[must_use]
    pub fn new() -> Self {
        let registry = Arc::new(MockRegistry::new());
        let matcher = MockMatcher::new((*registry).clone());
        matcher.set_track_unmatched(true);
        Self {
            registry,
            matcher,
            handlers: RefCell::default(),
            streams: Rc::default(),
            next_stream: Cell::new(1),
        }
    }

    /// Register an array of handlers, or add them while a test runs.
    #[wasm_bindgen(js_name = addHandlers)]
    pub fn add_handlers(&self, specs: &JsValue, at_run_time: bool) -> Result<()> {
        let specs: Vec<HandlerSpec> = serde_json::from_value(from_js(specs)?).map_err(failure)?;
        let mocks = specs
            .iter()
            .map(definitions)
            .collect::<Result<Vec<_>>>()?
            .concat();
        self.handlers
            .borrow_mut()
            .extend(mocks.iter().map(|mock| mock.id.to_string()));
        if at_run_time {
            self.registry.add_runtime_mocks(mocks);
        } else {
            for mock in mocks {
                self.registry.add_mock(mock);
            }
        }
        self.matcher.clear_cache();
        Ok(())
    }

    /// Add one mock, written as in a mock file.
    #[wasm_bindgen(js_name = addMock)]
    pub async fn add_mock(&self, config: JsValue) -> Result<String> {
        let config = ferrimock::config::mock_from_code(from_js(&config)?).map_err(failure)?;
        let id = self
            .registry
            .add_mock_config(config)
            .await
            .map_err(failure)?;
        self.matcher.clear_cache();
        Ok(id)
    }

    /// Load a mock file by its URL. Files it names are found beside it.
    #[wasm_bindgen(js_name = loadFile)]
    pub async fn load_file(&self, url: String) -> Result<u32> {
        let count = self
            .registry
            .load_collection_file(Path::new(&url))
            .await
            .map_err(failure)?;
        self.matcher.clear_cache();
        Ok(u32::try_from(count).unwrap_or(u32::MAX))
    }

    #[wasm_bindgen(js_name = removeMock)]
    pub fn remove_mock(&self, id: &str) -> bool {
        let removed = self.registry.remove_mock(id).is_some();
        self.matcher.clear_cache();
        removed
    }

    #[wasm_bindgen(getter, js_name = mockCount)]
    pub fn mock_count(&self) -> u32 {
        u32::try_from(self.registry.len()).unwrap_or(u32::MAX)
    }

    #[wasm_bindgen(getter, js_name = needsRequestBody)]
    pub fn needs_request_body(&self) -> bool {
        self.registry.needs_request_body()
    }

    /// Make mocks that were used up answer again.
    #[wasm_bindgen(js_name = restoreHandlers)]
    pub fn restore_handlers(&self) {
        self.registry.restore_handlers();
        self.matcher.clear_cache();
    }

    /// Remove what was added at run time, or every handler. Returns their ids.
    #[wasm_bindgen(js_name = removeHandlers)]
    pub fn remove_handlers(&self, only_runtime: bool) -> Vec<String> {
        let gone: Vec<String> = if only_runtime {
            let gone = self.registry.reset_runtime_mocks();
            gone.iter().map(ToString::to_string).collect()
        } else {
            let all = self.handlers.borrow().clone();
            all.into_iter()
                .filter(|id| self.registry.remove_mock(id).is_some())
                .collect()
        };
        self.handlers.borrow_mut().retain(|id| !gone.contains(id));
        self.restore_handlers();
        gone
    }

    #[wasm_bindgen(js_name = listMocks)]
    pub fn list_mocks(&self) -> Result<JsValue> {
        let mocks: Vec<Value> = self
            .registry
            .get_all_mocks_in_registration_order()
            .iter()
            .map(|mock| {
                let path = match mock.request.url_patterns.as_slice() {
                    [UrlPattern::Exact(path)] => Some(path.clone()),
                    _ => None,
                };
                json!({
                    "id": mock.id.as_str(),
                    "methods": mock.request.methods.iter().map(Method::as_str).collect::<Vec<_>>(),
                    "enabled": mock.enabled,
                    "path": path,
                    "matchCount": self.registry.match_count(mock.id.as_str()),
                })
            })
            .collect();
        to_js(&Value::Array(mocks))
    }

    /// Answer a request, or say which of the page's handlers has to.
    #[allow(clippy::too_many_arguments)]
    pub async fn answer(
        &self,
        method: String,
        path: String,
        query: Option<String>,
        headers: JsValue,
        body: Option<Vec<u8>>,
        host: Option<String>,
        exclude: Vec<String>,
    ) -> Result<JsValue> {
        let method: Method = method.parse().map_err(failure)?;
        let headers = header_map(&headers);
        let mut req = MockRequest::new(&method, &path, query.as_deref(), &headers, body.as_deref());
        if let Some(host) = &host {
            req = req.with_host(host);
        }
        let mut exclude = exclude;
        let Some(answer) = self.matcher.answer_for_host(&req, &mut exclude).await else {
            return Ok(JsValue::NULL);
        };
        let out = Object::new();
        match answer {
            HostAnswer::Passthrough => set(&out, "kind", &"passthrough".into()),
            HostAnswer::Handler { mock, captures } => {
                set(&out, "kind", &"handler".into());
                set(&out, "mockId", &mock.id.as_str().into());
                let params = Object::new();
                for (name, value) in msw_params(&captures) {
                    let value = match value {
                        MswParamValue::Single(text) => JsValue::from(text),
                        MswParamValue::List(items) => items
                            .into_iter()
                            .map(JsValue::from)
                            .collect::<Array>()
                            .into(),
                    };
                    set(&params, &name, &value);
                }
                set(&out, "params", &params);
                set(
                    &out,
                    "exclude",
                    &exclude.into_iter().map(JsValue::from).collect::<Array>(),
                );
            }
            HostAnswer::Action(MockAction::NetworkError { mock_id }) => {
                set(&out, "kind", &"error".into());
                set(&out, "mockId", &mock_id.as_str().into());
            }
            HostAnswer::Action(MockAction::PatchUpstream { mock_id, .. }) => {
                return Err(failure(format!(
                    "mock `{mock_id}` changes the answer of the real server, which needs `ferrimock proxy`"
                )));
            }
            HostAnswer::Action(MockAction::FullMock(response)) => {
                let id = response
                    .headers()
                    .get("x-mock-id")
                    .and_then(|id| id.to_str().ok())
                    .unwrap_or_default()
                    .to_string();
                describe(
                    &out,
                    &id,
                    response.status(),
                    response.headers(),
                    response.body(),
                );
            }
            HostAnswer::Action(MockAction::Streaming { mock, captures }) => {
                let mut context = RequestContext::from_request(
                    method.as_str(),
                    &path,
                    query.as_deref(),
                    &headers,
                    body.as_deref(),
                );
                context.captures = captures;
                context.vars.clone_from(&mock.vars);
                self.stream(&out, &mock, context).await?;
            }
            HostAnswer::Action(_) => {
                return Err(failure("this mock needs `ferrimock serve`"));
            }
        }
        Ok(out.into())
    }

    /// Take back the use of a handler that did not answer.
    pub fn decline(&self, id: &str) {
        if self
            .registry
            .get_mock(id)
            .is_some_and(|mock| mock.times.is_some())
        {
            self.matcher.refund_use(id);
        }
    }

    /// The next piece of an event stream, or `null` at its end.
    #[wasm_bindgen(js_name = readStream)]
    pub async fn read_stream(&self, id: String) -> Result<Option<Vec<u8>>> {
        let Some(stream) = self.streams.borrow().get(&id).cloned() else {
            return Ok(None);
        };
        // Out of its place while it is waited for, since that place is shared.
        let Some(mut receiver) = stream.borrow_mut().take() else {
            return Ok(None);
        };
        let message = receiver.recv().await;
        match message {
            Some(SseSinkMsg::Message(event)) => {
                *stream.borrow_mut() = Some(receiver);
                Ok(Some(handler::format_sse_wire(&event).into_bytes()))
            }
            Some(SseSinkMsg::Error) => {
                self.streams.borrow_mut().remove(&id);
                Err(failure("the mock ended the stream with an error"))
            }
            Some(SseSinkMsg::Close) | None => {
                self.streams.borrow_mut().remove(&id);
                Ok(None)
            }
        }
    }

    #[wasm_bindgen(js_name = closeStream)]
    pub fn close_stream(&self, id: &str) {
        self.streams.borrow_mut().remove(id);
    }

    /// Handlers for a WebSocket connection to `url`, with their parameters.
    #[wasm_bindgen(js_name = matchSockets)]
    pub fn match_sockets(&self, url: &str) -> Result<JsValue> {
        let uri: http::Uri = url.parse().map_err(failure)?;
        let mut headers = HeaderMap::new();
        headers.insert(http::header::UPGRADE, HeaderValue::from_static("websocket"));
        if let Some(host) = uri.authority().and_then(|a| a.as_str().parse().ok()) {
            headers.insert(http::header::HOST, host);
        }
        let mut exclude = Vec::new();
        let mut found = Vec::new();
        let get = Method::GET;
        let req = MockRequest::new(&get, uri.path(), uri.query(), &headers, None);
        while let Some(hit) = self.matcher.find_match_request(&req, &exclude) {
            exclude.push(hit.mock.id.to_string());
            if !self.handlers.borrow().iter().any(|id| *id == hit.mock.id) {
                continue;
            }
            let params: serde_json::Map<String, Value> = msw_params(&hit.captures)
                .into_iter()
                .map(|(name, value)| {
                    let value = match value {
                        MswParamValue::Single(text) => json!(text),
                        MswParamValue::List(items) => json!(items),
                    };
                    (name, value)
                })
                .collect();
            found.push(json!({ "mockId": hit.mock.id.as_str(), "params": params }));
        }
        to_js(&Value::Array(found))
    }

    #[wasm_bindgen(js_name = matchCount)]
    pub fn match_count(&self, id: &str) -> u32 {
        u32::try_from(self.registry.match_count(id)).unwrap_or(u32::MAX)
    }

    #[wasm_bindgen(js_name = matchCounts)]
    pub fn match_counts(&self) -> Result<JsValue> {
        let counts: Vec<Value> = self
            .registry
            .match_counts()
            .into_iter()
            .map(|(id, count)| json!({ "mockId": id, "count": count }))
            .collect();
        to_js(&Value::Array(counts))
    }

    #[wasm_bindgen(js_name = resetMatchCounts)]
    pub fn reset_match_counts(&self) {
        self.registry.reset_match_counts();
    }

    pub fn verify(&self, id: &str, at_least: u32, at_most: Option<u32>) -> Result<u32> {
        let mut count = self
            .registry
            .verify(id, Expected::AtLeast(at_least.into()))
            .map_err(failure)?;
        if let Some(most) = at_most {
            count = self
                .registry
                .verify(id, Expected::AtMost(most.into()))
                .map_err(failure)?;
        }
        Ok(u32::try_from(count).unwrap_or(u32::MAX))
    }

    pub fn coverage(&self) -> Result<JsValue> {
        to_js(&serde_json::to_value(self.registry.coverage()).map_err(failure)?)
    }

    pub fn unmatched(&self) -> Result<JsValue> {
        to_js(&serde_json::to_value(self.registry.unmatched_requests()).map_err(failure)?)
    }

    #[wasm_bindgen(js_name = resetUnmatched)]
    pub fn reset_unmatched(&self) {
        self.registry.reset_unmatched();
    }

    #[wasm_bindgen(js_name = setTrackUnmatched)]
    pub fn set_track_unmatched(&self, enabled: bool) {
        self.matcher.set_track_unmatched(enabled);
    }
}

impl Default for Engine {
    fn default() -> Self {
        Self::new()
    }
}

impl Engine {
    async fn stream(
        &self,
        out: &Object,
        mock: &MockDefinition,
        context: RequestContext,
    ) -> Result<()> {
        let outcome = match &mock.streaming {
            Some(StreamingResponse::DynamicStream(run)) => run(context).await.map_err(failure)?,
            Some(StreamingResponse::Sse(script)) if script.upstream.is_none() => {
                DynamicStreamOutcome::Sse {
                    status: mock.response.status,
                    headers: mock.response.headers.clone(),
                    rx: handler::play_sse(Arc::clone(script), context),
                }
            }
            _ => {
                return Err(failure(format!(
                    "mock `{}` streams in a way that needs `ferrimock serve`",
                    mock.id
                )));
            }
        };
        match outcome {
            DynamicStreamOutcome::Buffered(answer) => {
                let status = answer.status.unwrap_or(mock.response.status);
                let mut headers = HeaderMap::new();
                answer.append_to_header_map(&mut headers);
                describe(out, mock.id.as_str(), status, &headers, &answer.body);
            }
            DynamicStreamOutcome::Sse {
                status,
                headers,
                rx,
            } => {
                let mut sent = HeaderMap::new();
                sent.insert(
                    http::header::CONTENT_TYPE,
                    HeaderValue::from_static("text/event-stream"),
                );
                for (name, value) in &headers {
                    if let (Ok(name), Ok(value)) = (
                        HeaderName::from_bytes(name.as_bytes()),
                        HeaderValue::from_str(value),
                    ) {
                        sent.insert(name, value);
                    }
                }
                let id = self.next_stream.get().to_string();
                self.next_stream.set(self.next_stream.get().wrapping_add(1));
                self.streams
                    .borrow_mut()
                    .insert(id.clone(), Rc::new(RefCell::new(Some(rx))));
                describe(out, mock.id.as_str(), status, &sent, &[]);
                set(out, "streamId", &id.into());
            }
        }
        Ok(())
    }
}

fn describe(
    out: &Object,
    mock_id: &str,
    status: http::StatusCode,
    headers: &HeaderMap,
    body: &[u8],
) {
    set(out, "kind", &"response".into());
    set(out, "mockId", &mock_id.into());
    set(out, "status", &status.as_u16().into());
    let named = Object::new();
    for name in headers.keys() {
        let values: Vec<&str> = headers
            .get_all(name)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .collect();
        // Cookies may not be joined with a comma, so each gets a line.
        let joined = values.join(if name == http::header::SET_COOKIE {
            "\n"
        } else {
            ", "
        });
        set(&named, name.as_str(), &joined.into());
    }
    set(out, "headers", &named);
    set(out, "body", &Uint8Array::from(body));
}

fn header_map(headers: &JsValue) -> HeaderMap {
    let mut out = HeaderMap::new();
    let Some(headers) = headers.dyn_ref::<Object>() else {
        return out;
    };
    for entry in Object::entries(headers).iter() {
        let entry = Array::from(&entry);
        let (Some(name), Some(value)) = (entry.get(0).as_string(), entry.get(1).as_string()) else {
            continue;
        };
        if let (Ok(name), Ok(value)) = (
            HeaderName::from_bytes(name.as_bytes()),
            HeaderValue::from_str(&value),
        ) {
            out.append(name, value);
        }
    }
    out
}

/// Read files with `reader`, which takes a path and resolves to its bytes.
#[wasm_bindgen(js_name = readFilesWith)]
pub fn read_files_with(reader: Function) {
    ferrimock::fs::read_with(Rc::new(move |path| {
        let reading = reader.call1(&JsValue::NULL, &path.into());
        Box::pin(async move {
            let why = |error: JsValue| {
                error.dyn_ref::<js_sys::Error>().map_or_else(
                    || format!("{error:?}"),
                    |error| String::from(error.message()),
                )
            };
            let bytes = JsFuture::from(Promise::resolve(&reading.map_err(why)?))
                .await
                .map_err(why)?;
            Ok(Uint8Array::new(&bytes).to_vec())
        })
    }));
}

/// Call a generator by its name, with or without the `fake_`.
#[wasm_bindgen]
pub fn fake(name: &str, args: &JsValue) -> Result<JsValue> {
    let args = match from_js(args)? {
        Value::Object(args) => args.into_iter().collect(),
        _ => HashMap::new(),
    };
    let made = generator(&format!("fake_{name}"))
        .or_else(|| generator(name))
        .ok_or_else(|| failure(format!("there is no generator `{name}`")))?;
    to_js(&made(&args).map_err(failure)?)
}

#[wasm_bindgen(js_name = fakeNames)]
#[must_use]
pub fn fake_names() -> Vec<String> {
    generators()
        .keys()
        .map(|name| name.strip_prefix("fake_").unwrap_or(name).to_string())
        .collect()
}

#[derive(Deserialize, Default)]
struct Query {
    #[serde(default)]
    filter: serde_json::Map<String, Value>,
    #[serde(default)]
    sort: Option<Sort>,
    #[serde(default)]
    skip: usize,
    #[serde(default)]
    limit: Option<usize>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Sort {
    One(String),
    Many(Vec<String>),
}

fn query(options: &JsValue) -> Result<EntityQuery> {
    let options = match from_js(options)? {
        Value::Null => Query::default(),
        options => serde_json::from_value(options).map_err(failure)?,
    };
    Ok(EntityQuery {
        filter: options.filter,
        sort: match options.sort {
            None => Vec::new(),
            Some(Sort::One(field)) => vec![field],
            Some(Sort::Many(fields)) => fields,
        },
        skip: options.skip,
        limit: options.limit,
    })
}

fn page(page: &ferrimock::core::EntityPage) -> Result<JsValue> {
    to_js(&json!({
        "records": page.records,
        "total": page.total,
        "hasNext": page.has_next,
        "hasPrevious": page.has_previous,
    }))
}

fn values(given: &JsValue) -> Result<Value> {
    match from_js(given)? {
        Value::Null => Ok(json!({})),
        object @ Value::Object(_) => Ok(object),
        _ => Err(failure("values have to be an object")),
    }
}

/// The state machines, which handlers and mock files share.
#[wasm_bindgen]
pub struct StateMachines;

/// Whether a guard holds: `asked` says so of one that is a function.
fn holds(name: &str, key: &str, guard: &str, asked: &Function) -> bool {
    match asked.call1(&JsValue::NULL, &guard.into()) {
        Ok(said) => said.as_bool().unwrap_or_else(|| {
            ferrimock::template::get_global_machines().evaluate_guard(name, guard, key, None)
        }),
        Err(_) => false,
    }
}

#[wasm_bindgen]
impl StateMachines {
    pub fn define(name: &str, states: &JsValue) -> Result<()> {
        let machine = ferrimock::config::machine_from_code(from_js(states)?).map_err(failure)?;
        ferrimock::template::get_global_machines().declare_in_code(name, machine);
        Ok(())
    }

    #[must_use]
    pub fn state(name: &str, key: &str) -> Option<String> {
        let state = ferrimock::template::get_global_machines().state_of(name, key);
        state.map(|state| state.to_string())
    }

    #[must_use]
    pub fn can(name: &str, event: &str, key: &str, guard: &Function) -> bool {
        ferrimock::template::get_global_machines()
            .can(name, key, event, |asked| holds(name, key, asked, guard))
    }

    pub fn fire(name: &str, event: &str, key: &str, guard: &Function) -> Result<JsValue> {
        let machines = ferrimock::template::get_global_machines();
        let fired = machines.fire(name, key, event, |asked| holds(name, key, asked, guard));
        to_js(&machines.told(name, key, &fired).map_err(failure)?)
    }

    pub fn set(name: &str, key: &str, state: &str) -> Result<()> {
        ferrimock::template::get_global_machines()
            .force_state(name, key, state)
            .map_err(failure)
    }

    pub fn guard(name: &str, guard: &str, expression: &str) {
        ferrimock::template::get_global_machines().register_expr_guard(name, guard, expression);
    }

    pub fn coverage() -> Result<JsValue> {
        let coverage = ferrimock::template::get_global_machines().coverage();
        to_js(&serde_json::to_value(coverage).map_err(failure)?)
    }

    pub fn reset() {
        ferrimock::template::get_global_machines().reset();
    }
}

/// Sign a URL that a client is to send or fetch a file with.
#[wasm_bindgen]
pub fn presign(url: &str, options: &JsValue) -> Result<String> {
    let wanted = ferrimock::config::from_code(from_js(options)?, &[]).map_err(failure)?;
    ferrimock::storage::sign::presign(url, &wanted).map_err(failure)
}

/// Sign a form that a page is to send a file with.
#[wasm_bindgen(js_name = presignForm)]
pub fn presign_form(url: &str, options: &JsValue) -> Result<JsValue> {
    let wanted = ferrimock::config::from_code(from_js(options)?, &[]).map_err(failure)?;
    to_js(&ferrimock::storage::sign::presign_form(url, &wanted).map_err(failure)?)
}

/// The entities, which handlers, mock files and served schemas share.
#[wasm_bindgen]
pub struct Entities;

#[wasm_bindgen]
impl Entities {
    pub fn define(block: &JsValue) -> Result<()> {
        let block = ferrimock::config::from_code(from_js(block)?, &[]).map_err(failure)?;
        global_world().define(&block).map_err(failure)
    }

    pub fn types() -> Vec<String> {
        global_world()
            .entities()
            .into_iter()
            .map(|name| name.to_string())
            .collect()
    }

    pub fn count(entity: &str) -> u32 {
        u32::try_from(global_world().count(entity)).unwrap_or(u32::MAX)
    }

    pub fn get(entity: &str, key: &str) -> Result<JsValue> {
        global_world()
            .get(entity, key)
            .map_or(Ok(JsValue::UNDEFINED), |record| to_js(&record))
    }

    pub fn list(entity: &str, options: &JsValue) -> Result<JsValue> {
        page(
            &global_world()
                .list(entity, &query(options)?)
                .map_err(failure)?,
        )
    }

    pub fn related(entity: &str, key: &str, field: &str, options: &JsValue) -> Result<JsValue> {
        let found = global_world()
            .related(entity, key, field, &query(options)?)
            .map_err(failure)?;
        page(&found)
    }

    pub fn create(entity: &str, given: &JsValue) -> Result<JsValue> {
        to_js(
            &global_world()
                .create(entity, values(given)?)
                .map_err(failure)?,
        )
    }

    pub fn update(entity: &str, key: &str, given: &JsValue) -> Result<JsValue> {
        let updated = global_world()
            .update(entity, key, values(given)?)
            .map_err(failure)?;
        to_js(&updated)
    }

    pub fn replace(entity: &str, key: &str, given: &JsValue) -> Result<JsValue> {
        let replaced = global_world()
            .replace(entity, key, values(given)?)
            .map_err(failure)?;
        to_js(&replaced)
    }

    #[wasm_bindgen(js_name = remove)]
    pub fn remove(entity: &str, key: &str) -> Result<()> {
        global_world().delete(entity, key).map_err(failure)
    }

    pub fn reset() {
        global_world().reset();
    }

    #[wasm_bindgen(js_name = pendingWrites)]
    pub fn pending_writes() -> u32 {
        u32::try_from(global_world().pending_writes()).unwrap_or(u32::MAX)
    }
}
