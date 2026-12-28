//! The request path: match a mock, or forward to an upstream.

use axum::body::Body;
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use http::{HeaderMap, HeaderName, HeaderValue, Method, Request, StatusCode, Version, header};
use http_body_util::BodyExt;
use smallvec::smallvec;
use std::net::IpAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::client::UpstreamError;
use super::config::{RouteConfig, Target, VcrMode};
use super::headers;
use super::pending::PendingBody;
use super::route;
use super::state::ProxyState;
use super::tee::{SseTeeBody, TeeBody};
use crate::engine::{MockAction, MockRegistry};
use crate::recorder::{MockRecorder, RecordedSseEvent};
use crate::types::{
    BodySource, HostMatcher, MockDefinition, MockRequest, RequestMatcher, ResponseGenerator,
    SseData, SseEvent, SseRepeat, SseScript, StreamingResponse, UrlPattern,
};

/// Header attached to VCR `replay-strict` miss responses.
const VCR_HEADER: HeaderName = HeaderName::from_static("x-ferrimock-vcr");

/// Where a request came from, as far as the forwarding identity is concerned.
#[derive(Debug, Clone, Copy)]
pub struct ClientInfo {
    /// Peer address, for `X-Forwarded-For`.
    pub ip: Option<IpAddr>,
    /// Whether the client reached this listener over TLS.
    pub tls: bool,
}

/// Answer one request.
///
/// The order is load-bearing. A mock is consulted before a route is resolved,
/// so a mock can answer for a host no route forwards; a route is resolved
/// before the body is read, so a request nothing needs to inspect never has
/// its body touched.
pub async fn handle(
    state: &Arc<ProxyState>,
    request: Request<Body>,
    client: ClientInfo,
    forward_target: Option<Target>,
) -> Response {
    let (parts, body) = request.into_parts();
    let request_version = parts.version;
    let path = parts.uri.path().to_string();
    let query = parts.uri.query().map(str::to_string);
    let mut pending = PendingBody::new(body);

    let effective_host = parts
        .headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        .or_else(|| parts.uri.authority().map(http::uri::Authority::as_str))
        .or_else(|| forward_target.as_ref().map(|t| t.authority.as_str()))
        .map(str::to_string);

    let scheme = forward_target
        .as_ref()
        .map_or_else(|| headers::client_scheme(client.tls), |t| t.scheme.as_str());

    let action = if state.should_replay_mocks() {
        match_mock(
            state,
            &parts.method,
            &path,
            query.as_deref(),
            &parts.headers,
            effective_host.as_deref(),
            scheme,
            &mut pending,
        )
        .await
    } else {
        None
    };

    let mut response = match action {
        Some(MockAction::FullMock(response)) => {
            if state.config.verbose {
                tracing::info!(
                target: crate::REQUEST_LOG,
                                   method = %parts.method,
                                   path = %path,
                                   status = response.status().as_u16(),
                                   "mocked"
                               );
            }
            let (response_parts, bytes) = response.into_parts();
            let stream = response_parts.extensions.get();
            let body = crate::services::serve::streamed_body(stream);
            http::Response::from_parts(response_parts, body.unwrap_or_else(|| Body::from(bytes)))
        }
        Some(MockAction::Streaming { mock, captures }) => {
            if state.config.verbose {
                tracing::info!(
                target: crate::REQUEST_LOG,
                                   method = %parts.method,
                                   path = %path,
                                   mock_id = %mock.id,
                                   "mocked (streaming)"
                               );
            }
            drive_streaming_mock(
                state,
                mock,
                captures,
                &parts,
                &path,
                query.as_deref(),
                pending,
            )
            .await
        }
        Some(MockAction::PatchUpstream {
            response_patches,
            request_patches,
            pre_delay,
            post_delay,
            status_override,
            upstream_options,
            rewrite_path,
            mock_id,
            captures,
            vars,
        }) => {
            if state.config.vcr == VcrMode::ReplayStrict {
                return vcr_miss_response(
                    state,
                    &parts.method,
                    &path,
                    query.as_deref(),
                    &parts.headers,
                    effective_host.as_deref(),
                    &mut pending,
                )
                .await;
            }
            let patch = PatchPlan {
                response_patches,
                request_patches,
                pre_delay,
                post_delay,
                status_override,
                forward_to: upstream_options.forward_to,
                request_timeout: upstream_options.timeout,
                rewrite_path,
                mock_id: mock_id.to_string(),
                captures,
                vars,
            };
            patch_upstream(
                state,
                parts,
                path,
                query,
                effective_host,
                pending,
                patch,
                forward_target,
            )
            .await
        }
        Some(MockAction::NetworkError { mock_id }) => {
            crate::services::serve::network_error_response(mock_id.as_str())
        }
        None => {
            if state.config.vcr == VcrMode::ReplayStrict {
                vcr_miss_response(
                    state,
                    &parts.method,
                    &path,
                    query.as_deref(),
                    &parts.headers,
                    effective_host.as_deref(),
                    &mut pending,
                )
                .await
            } else {
                forward(
                    state,
                    parts,
                    path,
                    query,
                    effective_host,
                    pending,
                    client,
                    forward_target,
                )
                .await
            }
        }
    };

    // Hyper rejects HTTP/2 responses that carry HTTP/1.1 connection-specific
    // hop-by-hop headers (such as `Connection: keep-alive` emitted by SSE drivers).
    if request_version == Version::HTTP_2 {
        headers::strip_hop_by_hop(response.headers_mut());
    }

    response
}

/// Ask the matcher what to do with this request, reading the body only if
/// some registered mock actually matches on or reads one.
async fn match_mock(
    state: &Arc<ProxyState>,
    method: &Method,
    path: &str,
    query: Option<&str>,
    request_headers: &HeaderMap,
    host: Option<&str>,
    scheme: &str,
    pending: &mut PendingBody,
) -> Option<MockAction> {
    let matcher = state.matcher.as_ref()?;

    let body = if matcher.registry().needs_request_body() {
        pending.bytes(state.config.max_buffered_request).await
    } else {
        None
    };

    let mut req =
        MockRequest::new(method, path, query, request_headers, body.as_deref()).with_scheme(scheme);
    if let Some(h) = host {
        req = req.with_host(h);
    }

    matcher.try_match_open(&req, true).await
}

/// Drive a matched streaming mock (`sse:`, `SseHandler`, `ai:`, `mcp:`) live
/// without buffering its response body.
async fn drive_streaming_mock(
    state: &Arc<ProxyState>,
    mock: Arc<MockDefinition>,
    captures: rustc_hash::FxHashMap<String, String>,
    parts: &http::request::Parts,
    path: &str,
    query: Option<&str>,
    mut pending: PendingBody,
) -> Response {
    let Some(matcher) = state.matcher.as_ref() else {
        return error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "streaming mock matched without active matcher",
        );
    };

    let body_bytes = pending.bytes(state.config.max_buffered_request).await;
    let body_ref = body_bytes.as_deref().filter(|bytes| !bytes.is_empty());
    let tracker = matcher.streaming_connections();

    match mock.streaming.as_ref() {
        Some(StreamingResponse::Sse(script)) if script.upstream.is_some() => {
            crate::server::sse::upstream_response(&mock, Arc::clone(script), &tracker).await
        }
        Some(StreamingResponse::Sse(script)) => crate::server::sse::declarative_response(
            &mock,
            Arc::clone(script),
            &parts.method,
            path,
            query,
            &parts.headers,
            body_ref,
            captures,
            &tracker,
        ),
        Some(StreamingResponse::SseHandler(handler)) => crate::server::sse::handler_response(
            &mock,
            Arc::clone(handler),
            &parts.method,
            path,
            query,
            &parts.headers,
            body_ref,
            captures,
            &tracker,
        ),
        Some(StreamingResponse::DynamicStream(handler)) => {
            let compiled_headers = compile_mock_headers(&mock);
            crate::server::sse::dynamic_stream_response(
                &mock,
                Arc::clone(handler),
                compiled_headers,
                &parts.method,
                path,
                query,
                &parts.headers,
                body_ref,
                captures,
                &tracker,
            )
            .await
        }
        Some(StreamingResponse::Ws(_) | StreamingResponse::WsHandler(_)) => (
            StatusCode::UPGRADE_REQUIRED,
            [
                (header::UPGRADE, "websocket"),
                (HeaderName::from_static("x-mock-id"), mock.id.as_str()),
            ],
            "WebSocket upgrade required",
        )
            .into_response(),
        None => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "streaming mock has no streaming plan",
        ),
    }
}

/// Compile static response headers plus `x-mock-id` for a `DynamicStream` mock.
fn compile_mock_headers(mock: &MockDefinition) -> HeaderMap {
    let mut map = HeaderMap::with_capacity(mock.response.headers.len() + 1);
    for (k, v) in &mock.response.headers {
        let Ok(name) = HeaderName::from_bytes(k.as_bytes()) else {
            continue;
        };
        if name == header::SET_COOKIE && v.contains('\n') {
            for cookie in v.split('\n').filter(|c| !c.is_empty()) {
                if let Ok(val) = HeaderValue::from_str(cookie) {
                    map.append(name.clone(), val);
                }
            }
        } else if let Ok(val) = HeaderValue::from_str(v) {
            map.append(name, val);
        }
    }
    if let Ok(val) = HeaderValue::from_str(mock.id.as_str()) {
        map.insert(HeaderName::from_static("x-mock-id"), val);
    }
    map
}

/// Build the `501 Not Implemented` VCR miss response with `X-Ferrimock-Vcr: miss`
/// and `matcher.explain(...)` JSON diagnostics.
pub(super) async fn vcr_miss_response(
    state: &Arc<ProxyState>,
    method: &Method,
    path: &str,
    query: Option<&str>,
    request_headers: &HeaderMap,
    host: Option<&str>,
    pending: &mut PendingBody,
) -> Response {
    let mut body = serde_json::json!({
        "error": "VCR replay-strict miss: no matching mock found",
        "vcrMode": "replay-strict",
        "method": method.as_str(),
        "path": path,
        "query": query,
        "host": host,
    });

    if let Some(matcher) = state.matcher.as_ref() {
        let req_body = pending.bytes(state.config.max_buffered_request).await;
        let report =
            matcher.explain_closest(method, path, query, request_headers, req_body.as_deref(), 5);
        let near: Vec<serde_json::Value> = report
            .near_misses(5)
            .iter()
            .map(|attempt| {
                serde_json::json!({
                    "mockId": attempt.mock_id,
                    "priority": attempt.priority,
                    "enabled": attempt.enabled,
                    "failed": attempt.failures().map(ToString::to_string).collect::<Vec<_>>(),
                })
            })
            .collect();
        if let Some(map) = body.as_object_mut() {
            map.insert("explanation".to_string(), report.summary().into());
            map.insert("nearMisses".to_string(), near.into());
        }
    }

    let mut response = error_json(StatusCode::NOT_IMPLEMENTED, &body);
    response
        .headers_mut()
        .insert(VCR_HEADER, HeaderValue::from_static("miss"));
    response
}

/// Whether this response carries a `text/event-stream` SSE body.
fn is_sse_response(response_headers: &HeaderMap) -> bool {
    response_headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|ct| {
            ct.trim_start()
                .to_ascii_lowercase()
                .starts_with("text/event-stream")
        })
}

/// Forward a request to its route's upstream (or forward-proxy target) and
/// stream the answer back.
#[allow(clippy::too_many_arguments)]
async fn forward(
    state: &Arc<ProxyState>,
    parts: http::request::Parts,
    path: String,
    query: Option<String>,
    effective_host: Option<String>,
    pending: PendingBody,
    client: ClientInfo,
    forward_target: Option<Target>,
) -> Response {
    let explicit_route = route::resolve(&state.config.routes, effective_host.as_deref(), &path);
    let adhoc_route;
    let route = if let Some(existing) = explicit_route {
        existing
    } else if let Some(ref target) = forward_target {
        adhoc_route = RouteConfig::new("/", target.clone());
        &adhoc_route
    } else {
        return unroutable(state, &parts.method, &path, effective_host.as_deref());
    };

    let uri = match route::upstream_uri(route, &path, query.as_deref()) {
        Ok(uri) => uri,
        Err(error) => {
            return error_response(StatusCode::BAD_REQUEST, &error.to_string());
        }
    };

    // Recording / VCR RecordNew has to decide before the request goes out,
    // because it forces an unencoded response and that is a request header.
    let recorder = state.recorder();
    let hot_insert_registry = (state.config.vcr == VcrMode::RecordNew)
        .then(|| state.matcher.as_ref().map(|m| m.registry().clone()))
        .flatten();
    let should_capture = recorder.is_some() || hot_insert_registry.is_some();

    // What was asked for is as much of a recording as the answer. One that is too large to
    // keep is forwarded all the same, and recorded without its body.
    let mut pending = pending;
    let request_body = if should_capture {
        let body = pending.bytes(state.config.max_buffered_request).await;
        if body.is_none() {
            tracing::warn!(
                "{} {path}: the request body is too large to record",
                parts.method
            );
        }
        body.filter(|body| !body.is_empty())
    } else {
        None
    };

    let mut upstream_headers = parts.headers;
    headers::strip_hop_by_hop(&mut upstream_headers);
    let client_host = upstream_headers.get(header::HOST).cloned();
    headers::apply_forwarding_identity(
        &mut upstream_headers,
        route,
        client_host.as_ref(),
        headers::client_scheme(client.tls),
        client.ip,
    );
    if should_capture {
        headers::request_identity_encoding(&mut upstream_headers);
        // An answer that nothing changed since has no body to record.
        upstream_headers.remove(header::IF_NONE_MATCH);
        upstream_headers.remove(header::IF_MODIFIED_SINCE);
    }

    let recorded_request_headers = should_capture.then(|| upstream_headers.clone());

    let mut request = Request::new(pending.into_request_body());
    *request.method_mut() = parts.method.clone();
    *request.uri_mut() = uri;
    *request.version_mut() = Version::HTTP_11;
    *request.headers_mut() = upstream_headers;

    let started = Instant::now();
    let response = match state.client.send(request, route.timeout).await {
        Ok(response) => response,
        Err(error) => return upstream_failure(state, &error, &path),
    };

    if state.config.verbose {
        tracing::info!(
        target: crate::REQUEST_LOG,
                   method = %parts.method,
                   path = %path,
                   status = response.status().as_u16(),
                   upstream = %route.target,
                   elapsed_ms = started.elapsed().as_millis(),
                   "forwarded"
               );
    }

    let (mut response_parts, body) = response.into_parts();
    headers::clean_response_headers(&mut response_parts.headers, false);

    let is_sse = is_sse_response(&response_parts.headers);
    let is_other_stream = !is_sse && headers::is_streaming_response(&response_parts.headers);

    let body = if should_capture && !is_other_stream {
        let hot_insert = hot_insert_registry.map(|registry| HotInsertPlan {
            registry,
            mock_id: state.next_vcr_mock_id(),
            pin_host: forward_target
                .as_ref()
                .map(|target| target.authority.as_str().to_string()),
        });
        let tap = RecordingTap {
            recorder,
            hot_insert,
            origin: format!(
                "{}://{}",
                route.target.scheme.as_str(),
                route.target.authority
            ),
            method: parts.method,
            path,
            query,
            request_headers: recorded_request_headers.unwrap_or_default(),
            request_body,
            status: response_parts.status,
            response_headers: response_parts.headers.clone(),
            started,
        };
        if is_sse {
            Body::new(SseTeeBody::new(
                Body::new(body),
                state.config.max_buffered_response,
                Box::new(move |events, raw| tap.commit_sse(events, raw)),
            ))
        } else {
            Body::new(TeeBody::new(
                Body::new(body),
                state.config.max_buffered_response,
                Box::new(move |bytes| tap.commit(bytes)),
            ))
        }
    } else {
        Body::new(body)
    };

    Response::from_parts(response_parts, body)
}

/// Instructions for VCR `record-new` synchronous hot-insertion into `MockRegistry`.
struct HotInsertPlan {
    registry: MockRegistry,
    mock_id: String,
    pin_host: Option<String>,
}

/// Everything a completed response needs in order to be recorded and/or hot-cached.
struct RecordingTap {
    recorder: Option<Arc<MockRecorder>>,
    hot_insert: Option<HotInsertPlan>,
    /// The server that was asked.
    origin: String,
    method: Method,
    path: String,
    query: Option<String>,
    request_headers: HeaderMap,
    request_body: Option<Bytes>,
    status: StatusCode,
    response_headers: HeaderMap,
    started: Instant,
}

impl RecordingTap {
    /// Hand the finished buffered interaction to the registry (synchronously,
    /// so immediate subsequent requests in VCR `record-new` hit the cache with
    /// zero race) and to the disk recorder (asynchronously off the response path).
    fn commit(self, response_body: Bytes) {
        let elapsed = self.started.elapsed();

        if let Some(plan) = &self.hot_insert {
            let mock_def = build_http_mock_definition(
                plan.mock_id.clone(),
                plan.pin_host.as_deref(),
                &self.method,
                &self.path,
                self.query.as_deref(),
                self.status,
                &self.response_headers,
                response_body.clone(),
            );
            plan.registry.add_mock(mock_def);
        }

        self.record(response_body, None, elapsed);
    }

    fn record(
        self,
        response_body: Bytes,
        sse_events: Option<Vec<RecordedSseEvent>>,
        duration: std::time::Duration,
    ) {
        let Some(recorder) = self.recorder else {
            return;
        };
        recorder.record_soon(crate::recorder::Exchange {
            method: self.method,
            origin: Some(self.origin),
            path: self.path,
            query: self.query,
            request_headers: self.request_headers,
            request_body: self.request_body,
            status: self.status,
            response_headers: self.response_headers,
            response_body,
            sse_events,
            duration,
        });
    }

    /// Hand a completed (or interrupted-with-events) SSE stream to the
    /// registry (synchronously in `record-new`) and to the disk recorder.
    fn commit_sse(self, events: Vec<RecordedSseEvent>, raw: Bytes) {
        if events.is_empty() {
            return;
        }
        let elapsed = self.started.elapsed();

        if let Some(plan) = &self.hot_insert {
            let mock_def = build_sse_mock_definition(
                plan.mock_id.clone(),
                plan.pin_host.as_deref(),
                &self.method,
                &self.path,
                self.query.as_deref(),
                self.status,
                &self.response_headers,
                &events,
            );
            plan.registry.add_mock(mock_def);
        }

        self.record(raw, Some(events), elapsed);
    }
}

/// Build an in-memory HTTP [`MockDefinition`] for VCR `record-new` hot-caching.
#[allow(clippy::too_many_arguments)]
fn build_http_mock_definition(
    mock_id: String,
    pin_host: Option<&str>,
    method: &Method,
    path: &str,
    query: Option<&str>,
    status: StatusCode,
    response_headers: &HeaderMap,
    response_body: Bytes,
) -> MockDefinition {
    let full_url = match query {
        Some(q) if !q.is_empty() => format!("{path}?{q}"),
        _ => path.to_string(),
    };

    let mut generator = ResponseGenerator::new(status, BodySource::Inline(response_body));
    for (k, v) in response_headers {
        let lower = k.as_str();
        if matches!(
            lower,
            "content-length" | "transfer-encoding" | "connection" | "keep-alive"
        ) {
            continue;
        }
        if let Ok(val) = v.to_str() {
            generator.headers.insert(lower.to_string(), val.to_string());
        }
    }

    MockDefinition {
        id: mock_id.into(),
        priority: 500,
        enabled: true,
        once: false,
        times: None,
        chaos: None,
        scope: None,
        source_file: None,
        request_transforms: None,
        request: RequestMatcher {
            methods: smallvec![method.clone()],
            host: pin_host.map(HostMatcher::exact),
            url_patterns: smallvec![UrlPattern::exact(full_url)],
            header_matchers: smallvec![],
            query_matchers: smallvec![],
            body_matcher: None,
            graphql_matcher: None,
            mcp_matcher: None,
            ai_matcher: None,
        },
        response: generator,
        vars: None,
        streaming: None,
    }
}

/// Build an in-memory declarative SSE [`MockDefinition`] for VCR `record-new` hot-caching.
#[allow(clippy::too_many_arguments)]
fn build_sse_mock_definition(
    mock_id: String,
    pin_host: Option<&str>,
    method: &Method,
    path: &str,
    query: Option<&str>,
    status: StatusCode,
    response_headers: &HeaderMap,
    events: &[RecordedSseEvent],
) -> MockDefinition {
    let full_url = match query {
        Some(q) if !q.is_empty() => format!("{path}?{q}"),
        _ => path.to_string(),
    };

    let sse_events = events
        .iter()
        .map(|ev| SseEvent {
            event: ev.event.clone(),
            id: ev.id.clone(),
            retry: ev.retry,
            delay: (ev.delay_ms > 0).then(|| Duration::from_millis(ev.delay_ms)),
            data: SseData::Static(ev.data.clone()),
        })
        .collect();

    let mut generator = ResponseGenerator::new(status, BodySource::Inline(Bytes::new()));
    for (k, v) in response_headers {
        let lower = k.as_str();
        if matches!(
            lower,
            "content-type"
                | "content-length"
                | "transfer-encoding"
                | "connection"
                | "cache-control"
                | "keep-alive"
        ) {
            continue;
        }
        if let Ok(val) = v.to_str() {
            generator.headers.insert(lower.to_string(), val.to_string());
        }
    }

    MockDefinition {
        id: mock_id.into(),
        priority: 500,
        enabled: true,
        once: false,
        times: None,
        chaos: None,
        scope: None,
        source_file: None,
        request_transforms: None,
        request: RequestMatcher {
            methods: smallvec![method.clone()],
            host: pin_host.map(HostMatcher::exact),
            url_patterns: smallvec![UrlPattern::exact(full_url)],
            header_matchers: smallvec![],
            query_matchers: smallvec![],
            body_matcher: None,
            graphql_matcher: None,
            mcp_matcher: None,
            ai_matcher: None,
        },
        response: generator,
        vars: None,
        streaming: Some(StreamingResponse::Sse(Arc::new(SseScript {
            retry: None,
            keep_alive: None,
            repeat: SseRepeat::Count(1),
            close_after: true,
            upstream: None,
            events: sse_events,
        }))),
    }
}

/// What a matched `patch:` mock asked for.
struct PatchPlan {
    response_patches: Vec<crate::types::PatchOperation>,
    request_patches: Vec<crate::types::RequestPatch>,
    pre_delay: Option<Duration>,
    post_delay: Option<Duration>,
    status_override: Option<StatusCode>,
    forward_to: Option<String>,
    request_timeout: Option<Duration>,
    rewrite_path: Option<String>,
    mock_id: String,
    captures: rustc_hash::FxHashMap<String, String>,
    vars: Option<serde_json::Map<String, serde_json::Value>>,
}

/// Fetch from upstream, then rewrite the answer the way the mock asked.
///
/// This is the one path that must collect the response: a JSONPath patch
/// cannot be applied to a stream. It is also the one path that forces an
/// unencoded upstream response, since a patch operates on JSON and gzip is
/// not JSON.
#[allow(clippy::too_many_arguments)]
async fn patch_upstream(
    state: &Arc<ProxyState>,
    parts: http::request::Parts,
    path: String,
    query: Option<String>,
    effective_host: Option<String>,
    mut pending: PendingBody,
    plan: PatchPlan,
    forward_target: Option<Target>,
) -> Response {
    // `forward_to` retargets one mock without touching the route table, which
    // is how a single endpoint gets pointed at staging while everything else
    // stays local.
    let override_target = match plan.forward_to.as_deref().map(Target::parse).transpose() {
        Ok(target) => target,
        Err(error) => return error_response(StatusCode::BAD_GATEWAY, &error.to_string()),
    };

    let matched = route::resolve(&state.config.routes, effective_host.as_deref(), &path);
    let owned_route;
    let route = if let Some(target) = override_target {
        // Keep whatever the matching route said about prefixes and host
        // handling; only the destination changes. With no matching route
        // there is nothing to keep, and the mock's own target is the whole
        // rule.
        owned_route = match matched.cloned() {
            Some(route) => RouteConfig { target, ..route },
            None => RouteConfig::new("/", target),
        };
        &owned_route
    } else if let Some(existing) = matched {
        existing
    } else if let Some(target) = forward_target {
        owned_route = RouteConfig::new("/", target);
        &owned_route
    } else {
        return unroutable(state, &parts.method, &path, effective_host.as_deref());
    };

    let mut upstream_headers = parts.headers.clone();
    headers::strip_hop_by_hop(&mut upstream_headers);

    let body_for_context = pending.bytes(state.config.max_buffered_request).await;
    let rewritten = match &plan.rewrite_path {
        Some(template) if template.contains("{{") || template.contains("{%") => {
            let mut context = crate::types::RequestContext::from_request(
                parts.method.as_str(),
                &path,
                query.as_deref(),
                &parts.headers,
                body_for_context.as_deref(),
            );
            context.captures.clone_from(&plan.captures);
            context.vars.clone_from(&plan.vars);
            match crate::template::render_url_template(template, &context) {
                Ok(rendered) => Some(rendered),
                Err(error) => {
                    return error_response(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        &format!("rewrite_path of mock '{}' failed: {error}", plan.mock_id),
                    );
                }
            }
        }
        other => other.clone(),
    };
    let forwarded_path = rewritten.as_deref().unwrap_or(&path);
    let (mut upstream_headers, patched_body, patched_query) =
        match crate::engine::RequestPatcher::new(plan.request_patches).apply(
            upstream_headers,
            body_for_context.clone(),
            query.as_deref(),
        ) {
            Ok(applied) => applied,
            Err(error) => {
                return error_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    &format!("request patch for mock '{}' failed: {error}", plan.mock_id),
                );
            }
        };

    if let Some(body) = patched_body {
        pending.replace(body);
    }
    let effective_query = patched_query.or(query.clone());

    let uri = match route::upstream_uri(route, forwarded_path, effective_query.as_deref()) {
        Ok(uri) => uri,
        Err(error) => return error_response(StatusCode::BAD_REQUEST, &error.to_string()),
    };

    let client_host = upstream_headers.get(header::HOST).cloned();
    headers::apply_forwarding_identity(
        &mut upstream_headers,
        route,
        client_host.as_ref(),
        headers::client_scheme(false),
        None,
    );
    headers::request_identity_encoding(&mut upstream_headers);

    if let Some(delay) = plan.pre_delay {
        tokio::time::sleep(delay).await;
    }

    let mut request = Request::new(pending.into_request_body());
    *request.method_mut() = parts.method.clone();
    *request.uri_mut() = uri;
    *request.headers_mut() = upstream_headers;

    let response = match state
        .client
        .send(request, plan.request_timeout.or(route.timeout))
        .await
    {
        Ok(response) => response,
        Err(error) => return upstream_failure(state, &error, &path),
    };

    let (mut response_parts, body) = response.into_parts();
    let collected = match body.collect().await {
        Ok(collected) => collected.to_bytes(),
        Err(error) => {
            return error_response(
                StatusCode::BAD_GATEWAY,
                &format!("reading the upstream body failed: {error}"),
            );
        }
    };

    if let Some(delay) = plan.post_delay {
        tokio::time::sleep(delay).await;
    }

    if let Some(status) = plan.status_override {
        response_parts.status = status;
    }
    headers::clean_response_headers(&mut response_parts.headers, true);

    let mut request_context = crate::types::RequestContext::from_request(
        parts.method.as_str(),
        &path,
        effective_query.as_deref(),
        &parts.headers,
        body_for_context.as_deref(),
    );
    request_context.captures = plan.captures;
    request_context.vars = plan.vars;

    let upstream = http::Response::from_parts(response_parts, collected);
    match crate::engine::MockMatcher::apply_patches(
        plan.response_patches,
        &plan.mock_id,
        upstream,
        Some(request_context),
    ) {
        Ok(patched) => {
            let (patched_parts, bytes) = patched.into_parts();
            http::Response::from_parts(patched_parts, Body::from(bytes))
        }
        Err(error) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            &format!("response patch for mock '{}' failed: {error}", plan.mock_id),
        ),
    }
}

/// Nothing matched and nothing forwards: say which of the two it was.
///
/// A bare 404 here is the single most confusing thing a dev proxy can answer,
/// because it looks like the upstream's own 404. Naming the host and listing
/// the routes that exist is the difference between a typo found in seconds and
/// one found in an hour.
fn unroutable(
    state: &Arc<ProxyState>,
    method: &Method,
    path: &str,
    host: Option<&str>,
) -> Response {
    let routes: Vec<String> = state
        .config
        .routes
        .iter()
        .map(|route| format!("{} -> {}", route.prefix, route.target))
        .collect();

    let body = serde_json::json!({
        "error": "no mock matched and no route forwards this request",
        "method": method.as_str(),
        "path": path,
        "host": host,
        "routes": routes,
    });

    error_json(StatusCode::NOT_FOUND, &body)
}

/// The upstream was reachable in configuration but not in fact.
fn upstream_failure(state: &Arc<ProxyState>, error: &UpstreamError, path: &str) -> Response {
    if state.config.verbose {
        tracing::info!(
 target: crate::REQUEST_LOG,path = %path, "{error}");
    }
    let body = serde_json::json!({
        "error": error.to_string(),
        "path": path,
    });
    error_json(error.status(), &body)
}

/// A JSON error response.
pub(super) fn error_json(status: StatusCode, body: &serde_json::Value) -> Response {
    (
        status,
        [(header::CONTENT_TYPE, "application/json")],
        body.to_string(),
    )
        .into_response()
}

/// A plain-text error response, for failures that have nothing structured to say.
fn error_response(status: StatusCode, message: &str) -> Response {
    error_json(status, &serde_json::json!({ "error": message }))
}
