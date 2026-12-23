//! Mock matching engine for finding the appropriate mock for a request

use super::registry::MockRegistry;
use super::routing::{
    CompiledMock, exact_line_hash, exact_path_hash, matches_host_and_scheme, method_bucket_index,
    normalize_opt_host, verify_exact_candidate,
};
use crate::engine::types::LeanString;
use crate::engine::types::{
    MockDefinition, MockRequest, PatchOperation, RequestPatch, ResponseGeneratorExt,
    UpstreamOptions,
};
use http::{HeaderMap, Method, StatusCode};
use rustc_hash::FxHashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// Result of a mock match, including the mock and any URL captures
#[derive(Debug, Clone)]
pub struct MockMatch {
    /// The matched mock definition (Arc'd for efficient cloning)
    pub mock: Arc<MockDefinition>,
    /// URL regex captures (name -> value)
    pub captures: FxHashMap<String, String>,
}

/// Action to take after mock matching
///
/// Non-exhaustive, so a new action does not break a host's build. It still
/// reaches the host's wildcard arm, and a mock claimed the request: fail it there
/// rather than forwarding it to an upstream the mock was standing in for.
#[derive(Debug)]
#[non_exhaustive]
pub enum MockAction {
    /// Return a complete mock response (no upstream call needed)
    FullMock(http::Response<bytes::Bytes>),
    /// Fetch from upstream with optional transforms, then patch response
    PatchUpstream {
        /// Response patches (jsonpath, regex, json_patch, headers)
        response_patches: Vec<PatchOperation>,
        /// Request patches (headers, query, body)
        request_patches: Vec<RequestPatch>,
        /// Delay before forwarding to upstream
        pre_delay: Option<std::time::Duration>,
        /// Delay after receiving upstream response
        post_delay: Option<std::time::Duration>,
        /// Override upstream status code (from response.status in patch mode)
        status_override: Option<http::StatusCode>,
        /// Upstream request options (timeout, forward_to)
        upstream_options: UpstreamOptions,
        /// Rewrite the request path (already template-rendered)
        rewrite_path: Option<String>,
        /// Mock ID for tracking
        mock_id: LeanString,
        /// URL captures from pattern matching (for template rendering in patches)
        captures: FxHashMap<String, String>,
        /// Mock-level variables (for template rendering in patches)
        vars: Option<serde_json::Map<String, serde_json::Value>>,
    },
    /// Fail the request at the transport, as `network_error: true` and
    /// `HttpResponse.error()` ask: the embedder tears the connection down
    /// instead of answering (see [`crate::services::serve::network_error_response`]).
    NetworkError {
        /// Mock ID for tracking
        mock_id: LeanString,
    },
    /// Matched a streaming mock (`sse:`, `SseHandler`, `ai:`, `mcp:`, `ws:`, `WsHandler`).
    /// Handed off without buffering so the proxy or server drives the live stream directly.
    Streaming {
        /// Matched streaming mock definition
        mock: Arc<MockDefinition>,
        /// URL captures extracted during routing
        captures: FxHashMap<String, String>,
    },
}

/// Outcome of [`MockMatcher::answer_for_host`].
#[allow(clippy::large_enum_variant)]
#[derive(Debug)]
pub enum HostAnswer {
    Action(MockAction),
    /// The mock wants the real network to answer.
    Passthrough,
    /// The embedder holds the function behind this mock and has to call it. If
    /// that declines, the embedder excludes the mock and asks again.
    Handler {
        mock: Arc<MockDefinition>,
        captures: FxHashMap<String, String>,
    },
}

/// Outcome of [`MockMatcher::try_match_request_sync`].
///
/// Lets synchronous embedders (browser route interceptors, NAPI sync fast path,
/// in-process egress proxies) avoid spawning a Tokio task for declarative
/// inline/template/patch/network-error mocks while cleanly handing off async
/// mocks (delays, file bodies, async handlers, streaming) to the async path.
#[allow(clippy::large_enum_variant)]
#[derive(Debug)]
pub enum SyncMatchResult {
    /// No mock matched the request.
    NoMatch,
    /// Matched and resolved completely without awaiting.
    Action(MockAction),
    /// Matched a mock that requires async resolution (delay, file I/O, handler, or streaming).
    NeedsAsync(MockMatch),
}

enum UrlMatchOutcome {
    NoMatch,
    Matched(Option<FxHashMap<String, String>>),
}

/// What one matched mock did with a request.
#[allow(
    clippy::large_enum_variant,
    reason = "returned once and matched at once; boxing the common answer costs an allocation per request"
)]
enum Resolution {
    Answer(MockAction),
    /// The handler returned nothing: the next matching mock gets the request.
    FallThrough,
    /// The handler called `passthrough()`: no mock answers.
    Passthrough,
}

/// Whether an exact pattern that carries a query string matches this request
/// line, comparing path and query separately so nothing is allocated.
///
/// A pattern with no query is not considered here: [`MockMatcher::matches_url`]
/// has already tested every pattern against the bare path.
fn exact_matches_line(pattern: &crate::types::UrlPattern, path: &str, query: &str) -> bool {
    match pattern {
        crate::types::UrlPattern::Exact(spelling) => {
            spelling
                .split_once('?')
                .is_some_and(|(pattern_path, pattern_query)| {
                    pattern_path == path && pattern_query == query
                })
        }
        _ => false,
    }
}

/// Mock matcher for finding matching mocks based on request criteria.
///
/// Backed by the registry's wait-free `ArcSwap<RoutingSnapshot>` (method-partitioned
/// exact hash tables + `matchit` radix routers + early-terminating dynamic fallback),
/// requiring zero locks on the request hot path.
#[derive(Clone)]
pub struct MockMatcher {
    registry: MockRegistry,
    /// Whether unmatched requests should carry a near-miss explanation.
    /// Off by default: it costs a full registry walk per miss, which an
    /// embedder that forwards misses upstream would pay on every request.
    explain_unmatched: Arc<AtomicBool>,
    /// Whether unmatched requests are accumulated into the registry's report.
    /// Separate from `explain_unmatched` because the costs differ by orders of
    /// magnitude — a few allocations per miss against a full registry walk — so
    /// a proxy can keep the run-level tally on in every mode and pay for
    /// explanations only where it refuses to fall through.
    track_unmatched: Arc<AtomicBool>,
}

impl MockMatcher {
    /// Create a new mock matcher with the given registry
    pub fn new(registry: MockRegistry) -> Self {
        Self {
            registry,
            explain_unmatched: Arc::new(AtomicBool::new(false)),
            track_unmatched: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Create a new mock matcher (retained for API compatibility; routing is
    /// now wait-free via the registry's compiled snapshot without an LRU mutex).
    pub fn with_cache_size(registry: MockRegistry, _cache_size: usize) -> Self {
        Self::new(registry)
    }

    /// Attach a near-miss explanation to unmatched requests.
    ///
    /// Costs a full registry walk per miss, so it is off by default and meant
    /// for developer-facing servers, not for embedders that forward misses to
    /// a real upstream.
    pub fn set_explain_unmatched(&self, enabled: bool) {
        self.explain_unmatched.store(enabled, Ordering::Relaxed);
    }

    /// Whether unmatched requests carry a near-miss explanation.
    #[must_use]
    pub fn explains_unmatched(&self) -> bool {
        self.explain_unmatched.load(Ordering::Relaxed)
    }

    /// Accumulate unmatched requests into [`MockRegistry::unmatched_requests`].
    ///
    /// Off by default. A proxy in a fall-through mode misses on every request
    /// bound upstream, and would otherwise pay an allocation for each.
    pub fn set_track_unmatched(&self, enabled: bool) {
        self.track_unmatched.store(enabled, Ordering::Relaxed);
    }

    /// Whether unmatched requests are accumulated.
    #[must_use]
    pub fn tracks_unmatched(&self) -> bool {
        self.track_unmatched.load(Ordering::Relaxed)
    }

    /// Clear any matcher cache (no-op: routing uses the registry's wait-free snapshot).
    #[allow(clippy::unused_self)]
    pub fn clear_cache(&self) {}

    /// The registry's live streaming-connection tracker (WS/SSE drivers
    /// register connections; registry removal paths tear them down).
    pub fn streaming_connections(&self) -> Arc<crate::streaming::StreamingConnections> {
        self.registry.streaming_connections()
    }

    /// Find a matching mock for the given request
    pub fn find_match(
        &self,
        method: &Method,
        path: &str,
        query: Option<&str>,
        headers: &HeaderMap,
        body: Option<&[u8]>,
    ) -> Option<MockMatch> {
        let req = MockRequest::new(method, path, query, headers, body);
        self.find_match_request(&req, &[])
    }

    /// [`Self::find_match`] with a set of mock IDs to skip.
    ///
    /// Used for MSW-style fall-through: when a handler returns
    /// `undefined`, the caller retries matching with that mock excluded so
    /// the next candidate (or the network) gets the request.
    pub fn find_match_excluding(
        &self,
        method: &Method,
        path: &str,
        query: Option<&str>,
        headers: &HeaderMap,
        body: Option<&[u8]>,
        exclude: &[String],
    ) -> Option<MockMatch> {
        let req = MockRequest::new(method, path, query, headers, body);
        self.find_match_request(&req, exclude)
    }

    /// Find a matching mock for a borrowed [`MockRequest`], optionally skipping
    /// mock IDs in `exclude`.
    ///
    /// Executes wait-free against the registry's compiled `RoutingSnapshot`:
    /// Tier 1 exact `(host, path)` / `(host, path, query)` hash tables, Tier 2
    /// `matchit` radix routers, and Tier 3 early-terminating dynamic fallback.
    pub fn find_match_request(
        &self,
        req: &MockRequest<'_>,
        exclude: &[String],
    ) -> Option<MockMatch> {
        self.find_match_request_with_headers(req, exclude)
            .map(|(m, _)| m)
    }

    /// Internal hot-path match returning the matched mock plus its pre-compiled
    /// static response headers (including `X-Mock-Id`).
    pub(crate) fn find_match_request_with_headers(
        &self,
        req: &MockRequest<'_>,
        exclude: &[String],
    ) -> Option<(MockMatch, HeaderMap)> {
        if !self.registry.is_enabled() {
            return None;
        }

        let snap = self.registry.snapshot();
        if snap.all_sorted.is_empty() {
            self.record_unmatched_if_needed(req.method, req.path, req.query);
            return None;
        }

        let slot = method_bucket_index(req.method);
        let Some(bucket) = snap.buckets.get(slot) else {
            self.record_unmatched_if_needed(req.method, req.path, req.query);
            return None;
        };

        let raw_host = req.effective_host();
        let norm_host_cow = normalize_opt_host(raw_host);
        let norm_host = norm_host_cow.as_deref();

        // Lazy query & JSON body parses: only run when a candidate actually needs them.
        let mut parsed_query: Option<FxHashMap<String, String>> = None;
        let mut parsed_body_json: Option<Option<serde_json::Value>> = None;
        // Indices whose `remaining_uses` CAS lost a concurrency race during this call.
        let mut race_exhausted: smallvec::SmallVec<[u32; 4]> = smallvec::SmallVec::new();

        loop {
            let mut best_idx: u32 = u32::MAX;
            let mut best_captures: Option<FxHashMap<String, String>> = None;
            let mut best_captures_resolved = false;

            // Evaluate conditional matchers and remaining-uses budget for one candidate entry.
            let mut check_conditions = |idx: u32, entry: &CompiledMock| -> bool {
                if !race_exhausted.is_empty() && race_exhausted.contains(&idx) {
                    return false;
                }
                if let Some(ref rem) = entry.remaining_uses
                    && rem.load(Ordering::Acquire) == 0
                {
                    return false;
                }
                if !exclude.is_empty() && exclude.iter().any(|id| id == entry.mock.id.as_str()) {
                    return false;
                }
                if slot == 7 && !self.matches_method(&entry.mock, req.method) {
                    return false;
                }
                if !entry.is_conditional {
                    return true;
                }
                if !self.matches_headers(&entry.mock, req.headers) {
                    return false;
                }
                if !entry.mock.request.query_matchers.is_empty() {
                    let pq = parsed_query
                        .get_or_insert_with(|| crate::types::QueryMatcher::parse_query(req.query));
                    if !self.matches_query(&entry.mock, req.query, Some(pq)) {
                        return false;
                    }
                }
                let needs_json = entry.mock.request.graphql_matcher.is_some()
                    || entry.mock.request.mcp_matcher.is_some()
                    || entry.mock.request.ai_matcher.is_some()
                    || entry
                        .mock
                        .request
                        .body_matcher
                        .as_ref()
                        .is_some_and(crate::types::BodyMatcher::needs_json);
                let json_ref = if needs_json {
                    parsed_body_json
                        .get_or_insert_with(|| {
                            req.body
                                .and_then(|b| serde_json::from_slice::<serde_json::Value>(b).ok())
                        })
                        .as_ref()
                } else {
                    None
                };
                self.matches_graphql_with_query(
                    &entry.mock,
                    req.method,
                    req.query,
                    req.body,
                    json_ref,
                ) && self.matches_mcp(&entry.mock, req.method, json_ref)
                    && self.matches_ai(&entry.mock, req.path, req.query, json_ref)
                    && self.matches_body(&entry.mock, req.body, json_ref)
            };

            // ---- Tier 1: O(1) exact_line (path?query) and exact_path ----
            if let Some(q) = req.query
                && !bucket.exact_line.is_empty()
            {
                if let Some(h) = norm_host
                    && let Some(indices) = bucket.exact_line.get(&exact_line_hash(h, req.path, q))
                {
                    for &idx in indices {
                        if idx >= best_idx {
                            break;
                        }
                        if let Some(entry) = snap.all_sorted.get(idx as usize)
                            && verify_exact_candidate(
                                &entry.mock,
                                raw_host,
                                req.scheme,
                                req.path,
                                req.query,
                            )
                            && check_conditions(idx, entry)
                        {
                            best_idx = idx;
                            best_captures = None;
                            best_captures_resolved = true;
                            break;
                        }
                    }
                }
                if let Some(indices) = bucket.exact_line.get(&exact_line_hash("", req.path, q)) {
                    for &idx in indices {
                        if idx >= best_idx {
                            break;
                        }
                        if let Some(entry) = snap.all_sorted.get(idx as usize)
                            && verify_exact_candidate(
                                &entry.mock,
                                raw_host,
                                req.scheme,
                                req.path,
                                req.query,
                            )
                            && check_conditions(idx, entry)
                        {
                            best_idx = idx;
                            best_captures = None;
                            best_captures_resolved = true;
                            break;
                        }
                    }
                }
            }

            if !bucket.exact_path.is_empty() {
                if let Some(h) = norm_host
                    && let Some(indices) = bucket.exact_path.get(&exact_path_hash(h, req.path))
                {
                    for &idx in indices {
                        if idx >= best_idx {
                            break;
                        }
                        if let Some(entry) = snap.all_sorted.get(idx as usize)
                            && verify_exact_candidate(
                                &entry.mock,
                                raw_host,
                                req.scheme,
                                req.path,
                                req.query,
                            )
                            && check_conditions(idx, entry)
                        {
                            best_idx = idx;
                            best_captures = None;
                            best_captures_resolved = true;
                            break;
                        }
                    }
                }
                if let Some(indices) = bucket.exact_path.get(&exact_path_hash("", req.path)) {
                    for &idx in indices {
                        if idx >= best_idx {
                            break;
                        }
                        if let Some(entry) = snap.all_sorted.get(idx as usize)
                            && verify_exact_candidate(
                                &entry.mock,
                                raw_host,
                                req.scheme,
                                req.path,
                                req.query,
                            )
                            && check_conditions(idx, entry)
                        {
                            best_idx = idx;
                            best_captures = None;
                            best_captures_resolved = true;
                            break;
                        }
                    }
                }
            }

            // ---- Tier 2: O(path_len) matchit radix routers ----
            if bucket.min_radix_precedence < best_idx {
                if let Some(h) = norm_host
                    && let Some(router) = bucket.radix_by_host.get(h)
                    && let Ok(matched) = router.at(req.path)
                {
                    for &idx in matched.value {
                        if idx >= best_idx {
                            break;
                        }
                        if let Some(entry) = snap.all_sorted.get(idx as usize)
                            && matches_host_and_scheme(&entry.mock, raw_host, req.scheme)
                            && check_conditions(idx, entry)
                        {
                            best_idx = idx;
                            let mut caps = FxHashMap::default();
                            for (k, v) in matched.params.iter() {
                                caps.insert(k.to_string(), v.to_string());
                            }
                            best_captures = Some(caps);
                            best_captures_resolved = true;
                            break;
                        }
                    }
                }

                if let Some(ref router) = bucket.radix_any_host
                    && bucket.min_radix_precedence < best_idx
                    && let Ok(matched) = router.at(req.path)
                {
                    for &idx in matched.value {
                        if idx >= best_idx {
                            break;
                        }
                        if let Some(entry) = snap.all_sorted.get(idx as usize)
                            && check_conditions(idx, entry)
                        {
                            best_idx = idx;
                            let mut caps = FxHashMap::default();
                            for (k, v) in matched.params.iter() {
                                caps.insert(k.to_string(), v.to_string());
                            }
                            best_captures = Some(caps);
                            best_captures_resolved = true;
                            break;
                        }
                    }
                }
            }

            // ---- Tier 3: Indexed RegexSet / GlobSet + early-terminating dynamic fallback ----
            if bucket.min_tier3_precedence < best_idx {
                let mut full_line: Option<String> = None;

                // Tier 3a: Compiled RegexSet (single DFA scan skips all non-matching regex mocks).
                if bucket.min_regex_precedence < best_idx
                    && let Some(ref regex_set) = bucket.regex_set
                {
                    let mut last_seen = u32::MAX;
                    for pat_idx in regex_set.matches(req.path) {
                        let Some(&idx) = bucket.regex_pattern_to_mock.get(pat_idx) else {
                            continue;
                        };
                        if idx >= best_idx {
                            break;
                        }
                        if idx == last_seen {
                            continue;
                        }
                        last_seen = idx;
                        let Some(entry) = snap.all_sorted.get(idx as usize) else {
                            continue;
                        };
                        if !matches_host_and_scheme(&entry.mock, raw_host, req.scheme) {
                            continue;
                        }
                        if check_conditions(idx, entry) {
                            best_idx = idx;
                            best_captures = None;
                            best_captures_resolved = false;
                            break;
                        }
                    }

                    if let Some(q) = req.query
                        && bucket.min_regex_precedence < best_idx
                    {
                        let line = full_line.get_or_insert_with(|| format!("{}?{q}", req.path));
                        let mut last_seen = u32::MAX;
                        for pat_idx in regex_set.matches(line.as_str()) {
                            if bucket.regex_path_only.get(pat_idx) == Some(&true) {
                                continue;
                            }
                            let Some(&idx) = bucket.regex_pattern_to_mock.get(pat_idx) else {
                                continue;
                            };
                            if idx >= best_idx {
                                break;
                            }
                            if idx == last_seen {
                                continue;
                            }
                            last_seen = idx;
                            let Some(entry) = snap.all_sorted.get(idx as usize) else {
                                continue;
                            };
                            if !matches_host_and_scheme(&entry.mock, raw_host, req.scheme) {
                                continue;
                            }
                            if check_conditions(idx, entry) {
                                best_idx = idx;
                                best_captures = None;
                                best_captures_resolved = false;
                                break;
                            }
                        }
                    }
                }

                // Tier 3b: Compiled GlobSet (single multi-glob scan skips all non-matching glob mocks).
                if bucket.min_glob_precedence < best_idx
                    && let Some(ref glob_set) = bucket.glob_set
                {
                    let mut last_seen = u32::MAX;
                    for pat_idx in glob_set.matches(req.path) {
                        let Some(&idx) = bucket.glob_pattern_to_mock.get(pat_idx) else {
                            continue;
                        };
                        if idx >= best_idx {
                            break;
                        }
                        if idx == last_seen {
                            continue;
                        }
                        last_seen = idx;
                        let Some(entry) = snap.all_sorted.get(idx as usize) else {
                            continue;
                        };
                        if !matches_host_and_scheme(&entry.mock, raw_host, req.scheme) {
                            continue;
                        }
                        if check_conditions(idx, entry) {
                            best_idx = idx;
                            best_captures = None;
                            best_captures_resolved = true;
                            break;
                        }
                    }

                    if let Some(q) = req.query
                        && bucket.min_glob_precedence < best_idx
                    {
                        let line = full_line.get_or_insert_with(|| format!("{}?{q}", req.path));
                        let mut last_seen = u32::MAX;
                        for pat_idx in glob_set.matches(line.as_str()) {
                            let Some(&idx) = bucket.glob_pattern_to_mock.get(pat_idx) else {
                                continue;
                            };
                            if idx >= best_idx {
                                break;
                            }
                            if idx == last_seen {
                                continue;
                            }
                            last_seen = idx;
                            let Some(entry) = snap.all_sorted.get(idx as usize) else {
                                continue;
                            };
                            if !matches_host_and_scheme(&entry.mock, raw_host, req.scheme) {
                                continue;
                            }
                            if check_conditions(idx, entry) {
                                best_idx = idx;
                                best_captures = None;
                                best_captures_resolved = true;
                                break;
                            }
                        }
                    }
                }

                // Tier 3c: Remaining dynamic mocks (Prefix, Suffix, HrefRegex, empty patterns, mixed).
                if bucket.min_dynamic_precedence < best_idx {
                    let try_href = snap.has_href_regex_mocks;
                    for &idx in &bucket.dynamic {
                        if idx >= best_idx {
                            break;
                        }
                        let Some(entry) = snap.all_sorted.get(idx as usize) else {
                            continue;
                        };
                        if !matches_host_and_scheme(&entry.mock, raw_host, req.scheme) {
                            continue;
                        }
                        let UrlMatchOutcome::Matched(caps) = Self::match_url_single_pass(
                            &entry.mock,
                            req.path,
                            req.query,
                            try_href.then_some(req.headers),
                            req.scheme,
                        ) else {
                            continue;
                        };
                        if check_conditions(idx, entry) {
                            best_idx = idx;
                            best_captures = caps;
                            best_captures_resolved = true;
                            break;
                        }
                    }
                }
            }

            let Some(entry) = snap.all_sorted.get(best_idx as usize) else {
                break;
            };

            // Wait-free atomic budget claim for `times` / `once` mocks.
            // If another thread claimed the last use concurrently, skip this
            // candidate and immediately pick the next matching mock.
            if let Some(ref rem) = entry.remaining_uses {
                if let Ok(prev) =
                    rem.try_update(Ordering::AcqRel, Ordering::Acquire, |v| v.checked_sub(1))
                {
                    if prev == 1 {
                        self.registry
                            .disable_if_exhausted(entry.mock.id.as_str(), rem);
                    }
                } else {
                    race_exhausted.push(best_idx);
                    continue;
                }
            }

            // Inline relaxed increment: zero DashMap lookup on the hot path.
            entry.match_count.fetch_add(1, Ordering::Relaxed);
            if self.registry.has_any_call_tracking() {
                self.record_tracked_call_only(
                    &entry.mock,
                    req.method,
                    req.path,
                    req.query,
                    req.headers,
                    req.body,
                );
            }
            let mut captures = if best_captures_resolved {
                best_captures.unwrap_or_default()
            } else {
                self.extract_url_captures(&entry.mock, req.path)
            };
            if let Some(ref mcp_matcher) = entry.mock.request.mcp_matcher {
                let json_ref = parsed_body_json
                    .get_or_insert_with(|| {
                        req.body
                            .and_then(|b| serde_json::from_slice::<serde_json::Value>(b).ok())
                    })
                    .as_ref();
                if let Some(mcp_caps) = mcp_matcher.matches_with_captures(req.method, json_ref) {
                    captures.extend(mcp_caps);
                }
            }
            let compiled_headers = entry.compiled_headers.clone();
            let mock = Arc::clone(&entry.mock);
            return Some((MockMatch { mock, captures }, compiled_headers));
        }

        self.record_unmatched_if_needed(req.method, req.path, req.query);
        None
    }

    /// Record a full `MockCall` only (match count already incremented inline).
    #[cold]
    fn record_tracked_call_only(
        &self,
        mock: &Arc<MockDefinition>,
        method: &Method,
        path: &str,
        query: Option<&str>,
        headers: &HeaderMap,
        body: Option<&[u8]>,
    ) {
        if self.registry.is_call_tracking_enabled(mock.id.as_str()) {
            const MAX_TRACKED_HEADERS: usize = 10;
            let headers_map: FxHashMap<String, String> = headers
                .iter()
                .take(MAX_TRACKED_HEADERS)
                .filter_map(|(k, v)| {
                    v.to_str()
                        .ok()
                        .map(|v_str| (k.as_str().to_string(), v_str.to_string()))
                })
                .collect();

            let call = super::registry::MockCall::new(
                method.to_string(),
                path.to_string(),
                query.map(std::string::ToString::to_string),
                headers_map,
                body,
            );

            self.registry.record_call(mock.id.as_str(), call);
        }
    }

    /// Record a request that matched nothing, if tracking is on.
    #[inline]
    fn record_unmatched_if_needed(&self, method: &Method, path: &str, query: Option<&str>) {
        if self.track_unmatched.load(Ordering::Relaxed) {
            self.registry.record_unmatched(method.as_str(), path, query);
        }
    }

    /// Undo a `times` / `once` consumption. MSW does not count a handler as used
    /// when its resolver falls through, so fall-through paths refund 1 use and
    /// re-enable the mock if it had been disabled on exhaustion.
    pub fn refund_use(&self, id: &str) {
        self.registry.refund_use(id);
    }

    /// Backwards-compatible alias for [`Self::refund_use`].
    pub fn reenable_mock(&self, id: &str) {
        self.registry.refund_use(id);
    }

    /// Extract URL captures from the mock's URL patterns
    #[allow(clippy::unused_self)]
    pub(crate) fn extract_url_captures(
        &self,
        mock: &MockDefinition,
        path: &str,
    ) -> FxHashMap<String, String> {
        // Try each URL pattern until we find one with captures
        for pattern in &mock.request.url_patterns {
            if let Some(captures) = pattern.extract_captures(path) {
                return captures;
            }
        }
        FxHashMap::default()
    }

    /// Check if the mock's method criteria matches the request method
    #[allow(clippy::unused_self)]
    pub(crate) fn matches_method(&self, mock: &MockDefinition, method: &Method) -> bool {
        // Empty methods list means match all methods
        if mock.request.methods.is_empty() {
            return true;
        }

        mock.request.methods.contains(method)
    }

    /// Single-pass URL match + capture extraction for Tier 3 dynamic fallback.
    ///
    /// Eliminates double regex execution (`is_match` followed by `captures`) and
    /// skips capture allocation entirely when `re.captures_len() == 1`.
    fn match_url_single_pass(
        mock: &MockDefinition,
        path: &str,
        query: Option<&str>,
        href_headers: Option<&HeaderMap>,
        scheme: Option<&str>,
    ) -> UrlMatchOutcome {
        if mock.request.url_patterns.is_empty() {
            return UrlMatchOutcome::Matched(None);
        }

        for pattern in &mock.request.url_patterns {
            match pattern {
                crate::types::UrlPattern::Regex(re) => {
                    if re.captures_len() <= 1 {
                        if re.is_match(path) {
                            return UrlMatchOutcome::Matched(None);
                        }
                    } else if let Some(caps) = re.captures(path) {
                        let mut map = FxHashMap::default();
                        for name in re.capture_names().flatten() {
                            if let Some(value) = caps.name(name) {
                                if value.as_str().is_empty()
                                    && crate::types::repeat_capture_name(name).is_some()
                                {
                                    continue;
                                }
                                map.insert(
                                    crate::types::capture_param_key(name).to_string(),
                                    value.as_str().to_string(),
                                );
                            }
                        }
                        return UrlMatchOutcome::Matched((!map.is_empty()).then_some(map));
                    }
                }
                other => {
                    if other.matches(path) {
                        return UrlMatchOutcome::Matched(None);
                    }
                }
            }
        }

        let Some(q) = query else {
            return if href_headers.is_some()
                && Self::matches_url_fallbacks(mock, path, query, href_headers, scheme)
            {
                UrlMatchOutcome::Matched(None)
            } else {
                UrlMatchOutcome::NoMatch
            };
        };

        if mock
            .request
            .url_patterns
            .iter()
            .any(|pattern| exact_matches_line(pattern, path, q))
        {
            return UrlMatchOutcome::Matched(None);
        }

        if href_headers.is_none()
            && mock
                .request
                .url_patterns
                .iter()
                .all(|pattern| matches!(pattern, crate::types::UrlPattern::Exact(_)))
        {
            return UrlMatchOutcome::NoMatch;
        }

        if Self::matches_url_fallbacks(mock, path, query, href_headers, scheme) {
            UrlMatchOutcome::Matched(None)
        } else {
            UrlMatchOutcome::NoMatch
        }
    }

    /// Check if the mock's URL patterns match the request path.
    ///
    /// `href_headers` enables the `HrefRegex` reconstruction fallback and
    /// is only passed when the registry holds at least one HrefRegex mock
    /// (skipping the per-candidate Host lookup otherwise). `scheme` is the
    /// connection's real scheme when the caller knows it (interceptor
    /// lane); `None` tests both `ws://` and `wss://`.
    #[allow(clippy::unused_self)]
    #[inline]
    pub(crate) fn matches_url(
        &self,
        mock: &MockDefinition,
        path: &str,
        query: Option<&str>,
        href_headers: Option<&HeaderMap>,
        scheme: Option<&str>,
    ) -> bool {
        // Empty URL patterns means match all URLs
        if mock.request.url_patterns.is_empty() {
            return true;
        }

        // Fast path: try matching just the path first (avoids allocation)
        // Most patterns match against path only.
        if mock
            .request
            .url_patterns
            .iter()
            .any(|pattern| pattern.matches(path))
        {
            return true;
        }

        let Some(q) = query else {
            return href_headers.is_some()
                && Self::matches_url_fallbacks(mock, path, query, href_headers, scheme);
        };

        // An exact pattern carrying the query it was recorded with is settled
        // by comparing the two halves, with nothing allocated. A converted
        // recording is almost entirely these, so leaving it to the fallback
        // below cost a request line per candidate mock — hundreds per request.
        if mock
            .request
            .url_patterns
            .iter()
            .any(|pattern| exact_matches_line(pattern, path, q))
        {
            return true;
        }

        // Every pattern was exact and none of them matched, so there is no
        // spelling of this request line left for the fallback to try.
        if href_headers.is_none()
            && mock
                .request
                .url_patterns
                .iter()
                .all(|pattern| matches!(pattern, crate::types::UrlPattern::Exact(_)))
        {
            return false;
        }
        Self::matches_url_fallbacks(mock, path, query, href_headers, scheme)
    }

    /// The rare continuations of [`Self::matches_url`], kept out of the
    /// per-candidate hot loop: `path?query` matching for the patterns that
    /// have to see a whole request line (glob, regex, prefix, suffix), and
    /// `HrefRegex` reconstructions built from the handshake's Host header.
    #[cold]
    fn matches_url_fallbacks(
        mock: &MockDefinition,
        path: &str,
        query: Option<&str>,
        href_headers: Option<&HeaderMap>,
        scheme: Option<&str>,
    ) -> bool {
        if let Some(q) = query {
            let line = format!("{path}?{q}");
            if mock
                .request
                .url_patterns
                .iter()
                .any(|pattern| pattern.matches_line(&line))
            {
                return true;
            }
        }

        if let Some(host) = href_headers
            .and_then(|headers| headers.get(http::header::HOST))
            .and_then(|value| value.to_str().ok())
        {
            return mock
                .request
                .url_patterns
                .iter()
                .any(|pattern| pattern.matches_href(scheme, host, path, query));
        }

        false
    }

    /// Every enabled WebSocket mock matching a connection handshake, in
    /// precedence order. Unlike [`Self::find_match`] this has no side
    /// effects (no `once` consumption, no call tracking, no caching):
    /// the Node interceptor lane dispatches a connection to ALL matching
    /// `ws` handlers (MSW semantics), not just the best one.
    ///
    /// `scheme` is the connection's real scheme (`ws`/`wss`) when the
    /// caller knows it; `None` makes HrefRegex patterns test both.
    pub fn find_ws_matches(
        &self,
        path: &str,
        query: Option<&str>,
        headers: &HeaderMap,
        scheme: Option<&str>,
    ) -> Vec<MockMatch> {
        if !self.registry.is_enabled() {
            return Vec::new();
        }
        let snap = self.registry.snapshot();
        let try_href = snap.has_href_regex_mocks;
        let raw_host = headers
            .get(http::header::HOST)
            .and_then(|v| v.to_str().ok());
        snap.all_sorted
            .iter()
            .filter(|entry| {
                let mock = &entry.mock;
                mock.streaming
                    .as_ref()
                    .is_some_and(crate::types::StreamingResponse::is_ws)
                    && self.matches_method(mock, &Method::GET)
                    && matches_host_and_scheme(mock, raw_host, scheme)
                    && self.matches_url(mock, path, query, try_href.then_some(headers), scheme)
                    && self.matches_headers(mock, headers)
            })
            .map(|entry| MockMatch {
                mock: Arc::clone(&entry.mock),
                captures: self.extract_url_captures(&entry.mock, path),
            })
            .collect()
    }

    /// Check if the mock's header matchers match the request headers
    #[allow(clippy::unused_self)]
    fn matches_headers(&self, mock: &MockDefinition, headers: &HeaderMap) -> bool {
        // Empty header matchers means match all
        if mock.request.header_matchers.is_empty() {
            return true;
        }

        // All header matchers must match
        mock.request
            .header_matchers
            .iter()
            .all(|matcher| matcher.matches(headers))
    }

    /// Find the highest-priority enabled GraphQL mock matching URL, host,
    /// headers, and (optionally) HTTP method — ignoring GraphQL body/query
    /// predicates. Used by the serve layer for `graphql-transport-ws` WebSocket
    /// upgrades, JSON array batching, GET mutation `405` checks, and APQ error
    /// routing.
    #[must_use]
    pub fn find_graphql_endpoint_match(
        &self,
        method: Option<&Method>,
        path: &str,
        query: Option<&str>,
        headers: &HeaderMap,
    ) -> Option<MockMatch> {
        if !self.registry.is_enabled() {
            return None;
        }
        let snap = self.registry.snapshot();
        let try_href = snap.has_href_regex_mocks;
        let raw_host = headers
            .get(http::header::HOST)
            .and_then(|v| v.to_str().ok());
        snap.all_sorted.iter().find_map(|entry| {
            let mock = &entry.mock;
            mock.request.graphql_matcher.as_ref()?;
            if let Some(m) = method
                && !self.matches_method(mock, m)
            {
                return None;
            }
            if !matches_host_and_scheme(mock, raw_host, None) {
                return None;
            }
            if !self.matches_url(mock, path, query, try_href.then_some(headers), None) {
                return None;
            }
            if !self.matches_headers(mock, headers) {
                return None;
            }
            Some(MockMatch {
                mock: Arc::clone(mock),
                captures: self.extract_url_captures(mock, path),
            })
        })
    }

    /// Extract a GraphQL request JSON envelope from a URL query string
    /// (`?query=...&operationName=...&variables=...&extensions=...`).
    #[must_use]
    pub(crate) fn extract_graphql_from_query(query: Option<&str>) -> Option<serde_json::Value> {
        let q = query.filter(|s| !s.is_empty())?;
        let mut map = serde_json::Map::new();
        for (key, value) in form_urlencoded::parse(q.as_bytes()) {
            match key.as_ref() {
                "query" => {
                    map.insert(
                        "query".to_string(),
                        serde_json::Value::String(value.into_owned()),
                    );
                }
                "operationName" if !value.is_empty() => {
                    map.insert(
                        "operationName".to_string(),
                        serde_json::Value::String(value.into_owned()),
                    );
                }
                "variables" if !value.is_empty() => {
                    if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&value) {
                        map.insert("variables".to_string(), parsed);
                    }
                }
                "extensions" if !value.is_empty() => {
                    if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&value) {
                        map.insert("extensions".to_string(), parsed);
                    }
                }
                _ => {}
            }
        }
        if map.contains_key("query")
            || map.contains_key("operationName")
            || map.contains_key("extensions")
        {
            Some(serde_json::Value::Object(map))
        } else {
            None
        }
    }

    /// Check if the mock's MCP matcher matches the request.
    #[allow(clippy::unused_self)]
    pub(crate) fn matches_mcp(
        &self,
        mock: &MockDefinition,
        method: &Method,
        parsed_json: Option<&serde_json::Value>,
    ) -> bool {
        let Some(ref mcp_matcher) = mock.request.mcp_matcher else {
            return true;
        };
        mcp_matcher.matches(method, parsed_json)
    }

    /// Check if the mock's AI matcher matches the request.
    #[allow(clippy::unused_self)]
    pub(crate) fn matches_ai(
        &self,
        mock: &MockDefinition,
        path: &str,
        query: Option<&str>,
        parsed_json: Option<&serde_json::Value>,
    ) -> bool {
        let Some(ref ai_matcher) = mock.request.ai_matcher else {
            return true;
        };
        ai_matcher.matches(path, query, parsed_json)
    }

    /// Check if the mock's GraphQL matcher matches the request.
    /// `parsed_json` is the request body parsed once per request (shared).
    pub(crate) fn matches_graphql(
        &self,
        mock: &MockDefinition,
        body: Option<&[u8]>,
        parsed_json: Option<&serde_json::Value>,
    ) -> bool {
        self.matches_graphql_with_query(mock, &Method::POST, None, body, parsed_json)
    }

    /// Check if the mock's GraphQL matcher matches the request, supporting
    /// POST JSON bodies, GraphQL-over-GET query parameters, AST parsing
    /// (`ParsedDocument`), and APQ hash resolution via `registry.apq_store()`.
    #[cfg_attr(not(feature = "graphql"), allow(clippy::unused_self))]
    pub(crate) fn matches_graphql_with_query(
        &self,
        mock: &MockDefinition,
        method: &Method,
        query_str: Option<&str>,
        body: Option<&[u8]>,
        parsed_json: Option<&serde_json::Value>,
    ) -> bool {
        // If no GraphQL matcher is specified, match all
        let Some(graphql_matcher) = &mock.request.graphql_matcher else {
            return true;
        };

        // Extract the GraphQL envelope from POST JSON body or GET query params.
        let owned;
        let json = if let Some(json) = parsed_json {
            json
        } else {
            let from_body = body.and_then(|b| serde_json::from_slice::<serde_json::Value>(b).ok());
            match from_body {
                Some(j) => {
                    owned = j;
                    &owned
                }
                None if *method == Method::GET || body.is_none() => {
                    let Some(j) = Self::extract_graphql_from_query(query_str) else {
                        return false;
                    };
                    owned = j;
                    &owned
                }
                None => return false,
            }
        };

        // Support JSON array batches for wildcard GraphQL mocks (e.g. `serve: graphql`).
        if let Some(items) = json.as_array() {
            return graphql_matcher.match_any
                && !items.is_empty()
                && items.iter().all(|item| {
                    item.is_object()
                        && (item.get("query").is_some()
                            || item.get("operationName").is_some()
                            || item.get("extensions").is_some())
                });
        }

        if !json.is_object() {
            return false;
        }

        // Resolve Automatic Persisted Queries (APQ) when the `graphql` feature is enabled.
        let resolved_query: Option<String> = {
            #[cfg(feature = "graphql")]
            {
                match self.registry.apq_store().resolve_json_request(json) {
                    Ok(q) => q,
                    Err(_) => return false,
                }
            }
            #[cfg(not(feature = "graphql"))]
            {
                json.get("query")
                    .and_then(serde_json::Value::as_str)
                    .map(ToString::to_string)
            }
        };

        let explicit_op_name = json
            .get("operationName")
            .and_then(serde_json::Value::as_str)
            .filter(|s| !s.is_empty());

        // Wildcard match - any GraphQL operation (including APQ-resolved ones)
        if graphql_matcher.match_any {
            return resolved_query.is_some() || explicit_op_name.is_some();
        }

        #[cfg(feature = "graphql")]
        let parsed_doc = resolved_query
            .as_deref()
            .and_then(|q| crate::graphql::document::ParsedDocument::parse(q).ok());

        // Check introspection matcher if specified
        if let Some(introspection_matcher) = &graphql_matcher.introspection_matcher {
            #[cfg(feature = "graphql")]
            let matched = parsed_doc.as_ref().is_some_and(|doc| {
                doc.matches_introspection(introspection_matcher, explicit_op_name)
            });
            #[cfg(not(feature = "graphql"))]
            let matched = resolved_query
                .as_deref()
                .is_some_and(|q| Self::matches_introspection_fallback(introspection_matcher, q));
            if !matched {
                return false;
            }
        }

        // Check operation name if specified. Clients often omit the
        // explicit operationName field, so fall back to the name declared
        // in the query document (MSW matches on the parsed document name).
        if graphql_matcher.operation_name.is_some()
            || graphql_matcher.operation_name_regex.is_some()
        {
            #[cfg(feature = "graphql")]
            let actual_name = parsed_doc
                .as_ref()
                .and_then(|doc| doc.operation_name(explicit_op_name))
                .or_else(|| {
                    if parsed_doc.is_none() {
                        explicit_op_name.or_else(|| {
                            resolved_query
                                .as_deref()
                                .and_then(Self::operation_name_from_query)
                        })
                    } else {
                        None
                    }
                });

            #[cfg(not(feature = "graphql"))]
            let actual_name = explicit_op_name.or_else(|| {
                resolved_query
                    .as_deref()
                    .and_then(Self::operation_name_from_query)
            });

            let Some(actual) = actual_name else {
                return false;
            };
            if let Some(expected) = &graphql_matcher.operation_name
                && actual != expected.as_str()
            {
                return false;
            }
            if let Some(re) = &graphql_matcher.operation_name_regex
                && !re.is_match(actual)
            {
                return false;
            }
        }

        // Check operation type if specified
        if let Some(expected_type) = graphql_matcher.operation_type {
            #[cfg(feature = "graphql")]
            let detected_type = parsed_doc
                .as_ref()
                .and_then(|doc| doc.operation_type(explicit_op_name));
            #[cfg(not(feature = "graphql"))]
            let detected_type = resolved_query
                .as_deref()
                .and_then(Self::detect_operation_type);

            match detected_type {
                Some(detected) if detected == expected_type => {}
                _ => return false,
            }
        }

        // Check variable matchers if specified
        if !graphql_matcher.variable_matchers.is_empty() {
            let variables = json.get("variables");

            for (path, expected_value) in &graphql_matcher.variable_matchers {
                // Parse path (supports nested like "input.role")
                let actual_value = Self::get_nested_json_value(variables, path);

                if actual_value != Some(expected_value) {
                    return false;
                }
            }
        }

        true
    }

    /// Fallback introspection check when the `graphql` feature is disabled.
    #[cfg(not(feature = "graphql"))]
    fn matches_introspection_fallback(
        matcher: &crate::types::IntrospectionMatcher,
        query: &str,
    ) -> bool {
        match matcher {
            crate::types::IntrospectionMatcher::Any => {
                query.contains("__schema")
                    || query.contains("__type")
                    || query.contains("__typename")
            }
            crate::types::IntrospectionMatcher::Schema => query.contains("__schema"),
            crate::types::IntrospectionMatcher::Type => {
                query.contains("__type") && !query.contains("__typename")
            }
            crate::types::IntrospectionMatcher::TypeName => query.contains("__typename"),
        }
    }

    /// Helper to get nested JSON value by path
    /// Supports paths like "id", "input.role", "user.address.city"
    fn get_nested_json_value<'a>(
        json: Option<&'a serde_json::Value>,
        path: &str,
    ) -> Option<&'a serde_json::Value> {
        let mut current = json?;

        for segment in path.split('.') {
            current = current.get(segment)?;
        }

        Some(current)
    }

    /// Skip leading GraphQL whitespace and `# ...` line comments.
    fn skip_graphql_leading_trivia(mut s: &str) -> &str {
        loop {
            s = s.trim_start();
            if let Some(rest) = s.strip_prefix('#') {
                match rest.find('\n') {
                    Some(idx) => s = rest.get(idx + 1..).unwrap_or(""),
                    None => return "",
                }
            } else {
                return s;
            }
        }
    }

    /// Simple operation type detection fallback without full AST parsing.
    #[cfg(not(feature = "graphql"))]
    fn detect_operation_type(query: &str) -> Option<crate::types::GraphQLOperationType> {
        let trimmed = Self::skip_graphql_leading_trivia(query);

        if trimmed.starts_with("query ")
            || trimmed.starts_with("query{")
            || trimmed.starts_with("query(")
        {
            return Some(crate::types::GraphQLOperationType::Query);
        }

        if trimmed.starts_with("mutation ")
            || trimmed.starts_with("mutation{")
            || trimmed.starts_with("mutation(")
        {
            return Some(crate::types::GraphQLOperationType::Mutation);
        }

        if trimmed.starts_with("subscription ")
            || trimmed.starts_with("subscription{")
            || trimmed.starts_with("subscription(")
        {
            return Some(crate::types::GraphQLOperationType::Subscription);
        }

        // Unnamed operation starting with '{' is assumed to be a query
        if trimmed.starts_with('{') {
            return Some(crate::types::GraphQLOperationType::Query);
        }

        None
    }

    /// Extract the operation name declared in a GraphQL document
    /// (`query GetUser(...) {` -> `GetUser`). Anonymous operations return None.
    pub fn operation_name_from_query(query: &str) -> Option<&str> {
        let trimmed = Self::skip_graphql_leading_trivia(query);
        let rest = trimmed
            .strip_prefix("query")
            .or_else(|| trimmed.strip_prefix("mutation"))
            .or_else(|| trimmed.strip_prefix("subscription"))?;
        let rest = rest.trim_start();
        let end = rest
            .find(|c: char| !c.is_alphanumeric() && c != '_')
            .unwrap_or(rest.len());
        if end == 0 { None } else { rest.get(..end) }
    }

    /// Check if the mock's body matcher matches the request body
    #[allow(clippy::unused_self)]
    pub(crate) fn matches_body(
        &self,
        mock: &MockDefinition,
        body: Option<&[u8]>,
        parsed_json: Option<&serde_json::Value>,
    ) -> bool {
        // If no body matcher is specified, match all
        let Some(body_matcher) = &mock.request.body_matcher else {
            return true;
        };

        // If body matcher is specified but no body provided, no match
        let Some(body_bytes) = body else {
            return false;
        };

        // Check if body matches (reusing the shared JSON parse for json matchers)
        body_matcher.matches(body_bytes, parsed_json)
    }

    /// Check if the mock's query matchers match
    /// Uses pre-parsed query params to avoid re-parsing for each matcher
    #[allow(clippy::unused_self)]
    fn matches_query(
        &self,
        mock: &MockDefinition,
        query: Option<&str>,
        parsed_query: Option<&rustc_hash::FxHashMap<String, String>>,
    ) -> bool {
        // Empty query matchers means match all
        if mock.request.query_matchers.is_empty() {
            return true;
        }

        // Parse query once if not already parsed
        let owned_params;
        let query_params = if let Some(params) = parsed_query {
            params
        } else {
            owned_params = crate::types::QueryMatcher::parse_query(query);
            &owned_params
        };

        // All query matchers must match using pre-parsed params
        mock.request
            .query_matchers
            .iter()
            .all(|matcher| matcher.matches_parsed(query_params))
    }

    /// Get a reference to the registry
    pub fn registry(&self) -> &MockRegistry {
        &self.registry
    }

    /// Try to match a request and determine the appropriate action (optimized version)
    ///
    /// This is an optimized entry point that takes references instead of ownership,
    /// avoiding unnecessary clones in the proxy hot path. Use this when you already
    /// have the request parts decomposed.
    ///
    /// Returns None if no mock matches, or Some(MockAction) indicating what to do:
    /// - FullMock: Complete response ready to return (no upstream call needed)
    /// - PatchUpstream: Instructions to fetch from upstream and apply patches
    /// - NetworkError: Fail the request at the transport
    ///
    /// A handler's markers mean here what they mean to the standalone server
    /// ([`crate::services::serve::respond`]): one that falls through hands the
    /// request to the next matching mock, and `passthrough()` leaves it unmatched,
    /// so the embedder forwards it.
    ///
    /// Automatically adds X-Mock-Id header
    /// Synchronous match-and-resolve fast path for embedders (browser route
    /// handlers, NAPI sync bridge, in-process proxies).
    ///
    /// Resolves inline, cached-file, template, network-error, and patch-upstream
    /// mocks completely without touching a Tokio runtime. Returns
    /// [`SyncMatchResult::NeedsAsync`] if the matched mock requires async I/O,
    /// sleep delay, an async handler, or streaming.
    pub fn try_match_request_sync(&self, req: &MockRequest<'_>) -> SyncMatchResult {
        let Some((mock_match, compiled_headers)) = self.find_match_request_with_headers(req, &[])
        else {
            return SyncMatchResult::NoMatch;
        };

        let mock_def = &mock_match.mock;
        if mock_def.streaming.is_some()
            || mock_def.chaos.is_some()
            || self.registry.has_global_chaos()
        {
            return SyncMatchResult::NeedsAsync(mock_match);
        }

        // PatchUpstream is completely synchronous to construct.
        let has_request_transforms = mock_def.request_transforms.is_some();
        let has_response_patches = matches!(
            &mock_def.response.mode,
            crate::types::ResponseMode::Patch { .. }
        );
        if has_request_transforms || has_response_patches {
            return SyncMatchResult::Action(Self::build_patch_action(
                mock_def,
                mock_match.captures,
            ));
        }

        if !mock_def.can_generate_sync() {
            return SyncMatchResult::NeedsAsync(mock_match);
        }

        match mock_def.response.generate_dynamic_sync_with_runtime(
            req.method.as_str(),
            req.path,
            req.query,
            req.headers,
            req.body,
            mock_match.captures,
            mock_def.vars.as_ref(),
            Some(self.registry.template_runtime()),
        ) {
            Ok(dynamic_response) => {
                if dynamic_response.is_passthrough() {
                    return SyncMatchResult::NoMatch;
                }
                if dynamic_response.is_network_error() {
                    return SyncMatchResult::Action(MockAction::NetworkError {
                        mock_id: mock_def.id.clone(),
                    });
                }
                let final_response =
                    Self::assemble_response(mock_def, compiled_headers, dynamic_response);
                SyncMatchResult::Action(MockAction::FullMock(final_response))
            }
            Err(e) => SyncMatchResult::Action(MockAction::FullMock(Self::build_error_response(
                mock_def, &e,
            ))),
        }
    }

    /// Match a borrowed [`MockRequest`] and resolve its [`MockAction`] asynchronously.
    pub async fn try_match_request(&self, req: &MockRequest<'_>) -> Option<MockAction> {
        if !self.registry.is_enabled() {
            return None;
        }

        let mut exclude: Vec<String> = Vec::new();
        loop {
            let (mock_match, compiled_headers) =
                self.find_match_request_with_headers(req, &exclude)?;
            let mock = Arc::clone(&mock_match.mock);
            match self
                .resolve_match(
                    mock_match,
                    compiled_headers,
                    req.method,
                    req.path,
                    req.query,
                    req.headers,
                    req.body,
                )
                .await?
            {
                Resolution::Answer(action) => return Some(action),
                Resolution::Passthrough => return None,
                Resolution::FallThrough => {
                    if mock.effective_times().is_some() {
                        self.refund_use(mock.id.as_str());
                    }
                    exclude.push(mock.id.to_string());
                }
            }
        }
    }

    /// [`try_match_request`](Self::try_match_request) for an embedder that keeps
    /// its handlers on its own side, such as a page whose handlers are
    /// JavaScript. `exclude` gains every mock that declined.
    pub async fn answer_for_host(
        &self,
        req: &MockRequest<'_>,
        exclude: &mut Vec<String>,
    ) -> Option<HostAnswer> {
        if !self.registry.is_enabled() {
            return None;
        }
        loop {
            let (found, compiled_headers) = self.find_match_request_with_headers(req, exclude)?;
            let mock = Arc::clone(&found.mock);
            if matches!(
                mock.response.body,
                crate::types::BodySource::ForeignHandler(_)
            ) {
                return Some(HostAnswer::Handler {
                    mock,
                    captures: found.captures,
                });
            }
            match self
                .resolve_match(
                    found,
                    compiled_headers,
                    req.method,
                    req.path,
                    req.query,
                    req.headers,
                    req.body,
                )
                .await?
            {
                Resolution::Answer(action) => return Some(HostAnswer::Action(action)),
                Resolution::Passthrough => return Some(HostAnswer::Passthrough),
                Resolution::FallThrough => self.decline(&mock, exclude),
            }
        }
    }

    /// Take back the use of a mock that did not answer after all.
    pub fn decline(&self, mock: &MockDefinition, exclude: &mut Vec<String>) {
        if mock.effective_times().is_some() {
            self.refund_use(mock.id.as_str());
        }
        exclude.push(mock.id.to_string());
    }

    pub async fn try_match_parts(
        &self,
        method: &Method,
        path: &str,
        query: Option<&str>,
        headers: &HeaderMap,
        body: Option<&[u8]>,
    ) -> Option<MockAction> {
        let req = MockRequest::new(method, path, query, headers, body);
        self.try_match_request(&req).await
    }

    fn build_patch_action(
        mock_def: &MockDefinition,
        captures: FxHashMap<String, String>,
    ) -> MockAction {
        let response_patches = match &mock_def.response.mode {
            crate::types::ResponseMode::Patch { operations } => operations.clone(),
            _ => vec![],
        };

        let (request_patches, pre_delay, upstream_options, rewrite_path) =
            if let Some(rt) = &mock_def.request_transforms {
                (
                    rt.patches.clone(),
                    rt.pre_delay,
                    rt.upstream_options.clone(),
                    rt.rewrite_path.clone(),
                )
            } else {
                (vec![], None, UpstreamOptions::default(), None)
            };

        let post_delay = mock_def.response.delay;

        MockAction::PatchUpstream {
            response_patches,
            request_patches,
            pre_delay,
            post_delay,
            status_override: None,
            upstream_options,
            rewrite_path,
            mock_id: mock_def.id.clone(),
            captures,
            vars: mock_def.vars.clone(),
        }
    }

    fn build_error_response(
        mock_def: &MockDefinition,
        e: &crate::FerrimockError,
    ) -> http::Response<bytes::Bytes> {
        tracing::error!("Mock '{}' failed to generate response: {}", mock_def.id, e);

        let error_body = serde_json::json!({
            "error": "Mock Response Generation Failed",
            "mock_id": mock_def.id,
            "details": format!("{e}")
        });

        http::Response::builder()
            .status(StatusCode::INTERNAL_SERVER_ERROR)
            .header("Content-Type", "application/json")
            .header("X-Mock-Id", mock_def.id.as_str())
            .header("X-Mock-Error", "true")
            .body(bytes::Bytes::from(error_body.to_string()))
            .unwrap_or_else(|_| http::Response::new(bytes::Bytes::new()))
    }

    fn assemble_response(
        mock_def: &MockDefinition,
        mut compiled_headers: HeaderMap,
        dynamic_response: crate::types::DynamicResponse,
    ) -> http::Response<bytes::Bytes> {
        let final_status = dynamic_response.status.unwrap_or(mock_def.response.status);
        dynamic_response.append_to_header_map(&mut compiled_headers);
        let mut resp = http::Response::new(dynamic_response.body);
        *resp.status_mut() = final_status;
        *resp.headers_mut() = compiled_headers;
        resp
    }

    /// What one matched mock does with the request.
    #[allow(clippy::too_many_arguments)]
    async fn resolve_match(
        &self,
        mock_match: MockMatch,
        compiled_headers: HeaderMap,
        method: &Method,
        path: &str,
        query: Option<&str>,
        headers: &HeaderMap,
        body: Option<&[u8]>,
    ) -> Option<Resolution> {
        let mock_def = &mock_match.mock;
        let captures = mock_match.captures;

        // Deterministic chaos evaluation (zero overhead when no chaos is configured).
        let chaos = self.registry.evaluate_chaos_for_mock(mock_def);
        if let Some(ref decision) = chaos {
            let sleep = decision.pre_header_sleep();
            if !sleep.is_zero() {
                crate::task::sleep(sleep).await;
            }
            match &decision.fault {
                Some(super::chaos::ChaosFault::TcpReset) => {
                    return Some(Resolution::Answer(MockAction::NetworkError {
                        mock_id: mock_def.id.clone(),
                    }));
                }
                Some(super::chaos::ChaosFault::Status {
                    status,
                    headers: fault_headers,
                    body: fault_body,
                }) => {
                    let chaos_hdr = decision.chaos_header_value().unwrap_or_default();
                    let resp = super::chaos::build_status_fault_response(
                        mock_def.id.as_str(),
                        *status,
                        fault_headers,
                        fault_body.clone(),
                        &chaos_hdr,
                    );
                    return Some(Resolution::Answer(MockAction::FullMock(resp)));
                }
                _ => {}
            }
        }

        // Streaming mocks (`sse:`, `ws:`, `ai:`, `mcp:`, handlers) are handed off
        // unbuffered so both standalone server and proxy drive the live stream directly.
        if mock_def.streaming.is_some() {
            return Some(Resolution::Answer(MockAction::Streaming {
                mock: Arc::clone(mock_def),
                captures,
            }));
        }

        // Check if this is a passthrough mock (has request transforms or response patches)
        let has_request_transforms = mock_def.request_transforms.is_some();
        let has_response_patches = matches!(
            &mock_def.response.mode,
            crate::types::ResponseMode::Patch { .. }
        );

        if has_request_transforms || has_response_patches {
            return Some(Resolution::Answer(Self::build_patch_action(
                mock_def, captures,
            )));
        }

        // For non-patch mocks, generate a full response
        let response_generator = &mock_def.response;

        // Generate the response (may include dynamic status/headers from templates/handlers)
        let dynamic_result = if matches!(
            response_generator.body,
            crate::types::BodySource::Template { .. }
        ) || response_generator.body.is_handler()
        {
            response_generator
                .generate_dynamic_with_runtime(
                    method.as_str(),
                    path,
                    query,
                    headers,
                    body,
                    captures,
                    mock_def.vars.as_ref(),
                    Some(self.registry.template_runtime()),
                )
                .await
        } else {
            response_generator
                .generate()
                .await
                .map(crate::types::DynamicResponse::body_only)
        };

        // Handle response generation errors
        let dynamic_response = match dynamic_result {
            Ok(resp) => resp,
            Err(e) => {
                return Some(Resolution::Answer(MockAction::FullMock(
                    Self::build_error_response(mock_def, &e),
                )));
            }
        };

        if dynamic_response.is_fallthrough() {
            return Some(Resolution::FallThrough);
        }
        if dynamic_response.is_passthrough() {
            return Some(Resolution::Passthrough);
        }
        if dynamic_response.is_network_error() {
            return Some(Resolution::Answer(MockAction::NetworkError {
                mock_id: mock_def.id.clone(),
            }));
        }

        let mut final_response =
            Self::assemble_response(mock_def, compiled_headers, dynamic_response);
        if let Some(ref decision) = chaos
            && let Some(ref fault) = decision.fault
        {
            if let Some(chaos_hdr) = decision.chaos_header_value() {
                super::chaos::insert_chaos_header(final_response.headers_mut(), &chaos_hdr);
            }
            match fault {
                super::chaos::ChaosFault::TruncateBody {
                    after_bytes, ratio, ..
                } => {
                    let cut = super::chaos::truncated_len(
                        final_response.body().len(),
                        *after_bytes,
                        *ratio,
                    );
                    let truncated = final_response.body().slice(..cut);
                    *final_response.body_mut() = truncated;
                    final_response
                        .headers_mut()
                        .remove(http::header::CONTENT_LENGTH);
                }
                super::chaos::ChaosFault::CorruptBody { mode, seed } => {
                    let corrupted = super::chaos::corrupt_body(final_response.body(), *mode, *seed);
                    *final_response.body_mut() = corrupted;
                    final_response
                        .headers_mut()
                        .remove(http::header::CONTENT_LENGTH);
                }
                super::chaos::ChaosFault::Throttle { bytes_per_sec } => {
                    let dur = super::chaos::throttle_duration(
                        final_response.body().len(),
                        *bytes_per_sec,
                    );
                    if !dur.is_zero() {
                        crate::task::sleep(dur).await;
                    }
                }
                super::chaos::ChaosFault::Stall { .. }
                | super::chaos::ChaosFault::SseAbort { .. }
                | super::chaos::ChaosFault::TcpReset
                | super::chaos::ChaosFault::Status { .. } => {}
            }
        }
        Some(Resolution::Answer(MockAction::FullMock(final_response)))
    }

    /// Apply patches to an upstream response
    ///
    /// This is a convenience method that takes an upstream response and applies
    /// the provided patch operations, returning the patched response with the mock ID header.
    ///
    /// If `request_context` is provided, template expressions in patch values (e.g.
    /// `{{ captures.id }}`, `{{ response.body_json.name }}`) will be rendered with
    /// both request and upstream response data.
    pub fn apply_patches(
        patches: Vec<PatchOperation>,
        mock_id: impl AsRef<str>,
        upstream_response: http::Response<bytes::Bytes>,
        request_context: Option<crate::types::RequestContext>,
    ) -> Result<http::Response<bytes::Bytes>, crate::FerrimockError> {
        use http::Response;

        let (upstream_parts, upstream_bytes) = upstream_response.into_parts();

        // Build PatchContext if request_context is provided (for template rendering)
        let patch_context = request_context.map(|req_ctx| {
            let response_headers: FxHashMap<String, String> = upstream_parts
                .headers
                .iter()
                .filter_map(|(k, v)| {
                    v.to_str()
                        .ok()
                        .map(|v_str| (k.to_string(), v_str.to_string()))
                })
                .collect();
            let response_body_json = serde_json::from_slice(&upstream_bytes).ok();
            crate::types::PatchContext {
                request: req_ctx,
                response_status: upstream_parts.status.as_u16(),
                response_headers,
                response_body_json,
            }
        });

        let patchable_response = Response::from_parts(upstream_parts, upstream_bytes);

        // Apply patches to the upstream response
        let patcher = super::patcher::ResponsePatcher::new(patches);
        let patched_response = patcher.apply(patchable_response, patch_context.as_ref())?;

        // Extract patched components and add mock ID header
        let (patched_parts, patched_body) = patched_response.into_parts();

        let mut final_builder = Response::builder().status(patched_parts.status);
        // Copy headers but skip Content-Length (we'll set it correctly below)
        for (key, value) in &patched_parts.headers {
            if key != http::header::CONTENT_LENGTH {
                final_builder = final_builder.header(key, value);
            }
        }

        // Set correct Content-Length based on patched body
        final_builder = final_builder
            .header("X-Mock-Id", mock_id.as_ref())
            .header(http::header::CONTENT_LENGTH, patched_body.len());

        Ok(final_builder.body(patched_body)?)
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]
mod tests {
    use super::*;
    use crate::engine::types::{
        BodySource, HeaderMatcher, RequestMatcher, ResponseGenerator, UrlPattern,
    };
    use http::StatusCode;
    use http::header::{HeaderName, HeaderValue};
    use smallvec::smallvec;

    fn create_mock(
        id: &str,
        priority: u32,
        methods: Vec<Method>,
        url_patterns: Vec<UrlPattern>,
        header_matchers: Vec<HeaderMatcher>,
    ) -> MockDefinition {
        MockDefinition {
            id: id.into(),
            priority,
            enabled: true,
            once: false,
            times: None,
            chaos: None,
            scope: None,
            source_file: None,
            request_transforms: None,
            request: RequestMatcher {
                methods: methods.into(),
                host: None,
                url_patterns: url_patterns.into(),
                header_matchers: header_matchers.into(),
                query_matchers: smallvec![],
                body_matcher: None,
                graphql_matcher: None,
                mcp_matcher: None,
                ai_matcher: None,
            },
            response: ResponseGenerator::new(StatusCode::OK, BodySource::inline("{}")),
            vars: None,
            streaming: None,
        }
    }

    #[test]
    fn test_matcher_creation() {
        let registry = MockRegistry::new();
        let matcher = MockMatcher::new(registry);
        assert!(matcher.registry().is_enabled());
    }

    #[test]
    fn test_no_match_when_disabled() {
        let registry = MockRegistry::new();
        registry.add_mock(create_mock(
            "test",
            100,
            vec![],
            vec![UrlPattern::exact("/test")],
            vec![],
        ));

        registry.disable();

        let matcher = MockMatcher::new(registry);
        let result = matcher.find_match(&Method::GET, "/test", None, &HeaderMap::new(), None);

        assert!(result.is_none());
    }

    #[test]
    fn test_match_any_method() {
        let registry = MockRegistry::new();
        registry.add_mock(create_mock(
            "test",
            100,
            vec![], // Empty = match all methods
            vec![UrlPattern::exact("/test")],
            vec![],
        ));

        let matcher = MockMatcher::new(registry);

        // Should match any method
        assert!(
            matcher
                .find_match(&Method::GET, "/test", None, &HeaderMap::new(), None)
                .is_some()
        );
        assert!(
            matcher
                .find_match(&Method::POST, "/test", None, &HeaderMap::new(), None)
                .is_some()
        );
        assert!(
            matcher
                .find_match(&Method::PUT, "/test", None, &HeaderMap::new(), None)
                .is_some()
        );
    }

    #[test]
    fn test_match_specific_method() {
        let registry = MockRegistry::new();
        registry.add_mock(create_mock(
            "test",
            100,
            vec![Method::GET, Method::POST],
            vec![UrlPattern::exact("/test")],
            vec![],
        ));

        let matcher = MockMatcher::new(registry);

        // Should match GET and POST
        assert!(
            matcher
                .find_match(&Method::GET, "/test", None, &HeaderMap::new(), None)
                .is_some()
        );
        assert!(
            matcher
                .find_match(&Method::POST, "/test", None, &HeaderMap::new(), None)
                .is_some()
        );

        // Should not match PUT
        assert!(
            matcher
                .find_match(&Method::PUT, "/test", None, &HeaderMap::new(), None)
                .is_none()
        );
    }

    #[test]
    fn test_match_exact_url() {
        let registry = MockRegistry::new();
        registry.add_mock(create_mock(
            "test",
            100,
            vec![],
            vec![UrlPattern::exact("/api/users")],
            vec![],
        ));

        let matcher = MockMatcher::new(registry);

        assert!(
            matcher
                .find_match(&Method::GET, "/api/users", None, &HeaderMap::new(), None)
                .is_some()
        );
        assert!(
            matcher
                .find_match(
                    &Method::GET,
                    "/api/users/123",
                    None,
                    &HeaderMap::new(),
                    None
                )
                .is_none()
        );
    }

    #[test]
    fn test_match_prefix_url() {
        let registry = MockRegistry::new();
        registry.add_mock(create_mock(
            "test",
            100,
            vec![],
            vec![UrlPattern::prefix("/api/")],
            vec![],
        ));

        let matcher = MockMatcher::new(registry);

        assert!(
            matcher
                .find_match(&Method::GET, "/api/users", None, &HeaderMap::new(), None)
                .is_some()
        );
        assert!(
            matcher
                .find_match(&Method::GET, "/api/files", None, &HeaderMap::new(), None)
                .is_some()
        );
        assert!(
            matcher
                .find_match(&Method::GET, "/v2/api/users", None, &HeaderMap::new(), None)
                .is_none()
        );
    }

    #[test]
    fn test_match_regex_url() {
        let registry = MockRegistry::new();
        registry.add_mock(create_mock(
            "test",
            100,
            vec![],
            vec![UrlPattern::regex(r"^/api/users/\d+$").unwrap()],
            vec![],
        ));

        let matcher = MockMatcher::new(registry);

        assert!(
            matcher
                .find_match(
                    &Method::GET,
                    "/api/users/123",
                    None,
                    &HeaderMap::new(),
                    None
                )
                .is_some()
        );
        assert!(
            matcher
                .find_match(
                    &Method::GET,
                    "/api/users/456",
                    None,
                    &HeaderMap::new(),
                    None
                )
                .is_some()
        );
        assert!(
            matcher
                .find_match(
                    &Method::GET,
                    "/api/users/abc",
                    None,
                    &HeaderMap::new(),
                    None
                )
                .is_none()
        );
    }

    #[test]
    fn test_match_multiple_url_patterns() {
        let registry = MockRegistry::new();
        registry.add_mock(create_mock(
            "test",
            100,
            vec![],
            vec![
                UrlPattern::exact("/api/users"),
                UrlPattern::exact("/api/files"),
            ],
            vec![],
        ));

        let matcher = MockMatcher::new(registry);

        assert!(
            matcher
                .find_match(&Method::GET, "/api/users", None, &HeaderMap::new(), None)
                .is_some()
        );
        assert!(
            matcher
                .find_match(&Method::GET, "/api/files", None, &HeaderMap::new(), None)
                .is_some()
        );
        assert!(
            matcher
                .find_match(&Method::GET, "/api/other", None, &HeaderMap::new(), None)
                .is_none()
        );
    }

    #[test]
    fn test_match_headers() {
        let registry = MockRegistry::new();
        registry.add_mock(create_mock(
            "test",
            100,
            vec![],
            vec![UrlPattern::exact("/test")],
            vec![HeaderMatcher::exact(
                HeaderName::from_static("content-type"),
                "application/json",
            )],
        ));

        let matcher = MockMatcher::new(registry);

        let mut headers = HeaderMap::new();
        headers.insert(
            HeaderName::from_static("content-type"),
            HeaderValue::from_static("application/json"),
        );

        assert!(
            matcher
                .find_match(&Method::GET, "/test", None, &headers, None)
                .is_some()
        );

        // Different content-type should not match
        let mut headers2 = HeaderMap::new();
        headers2.insert(
            HeaderName::from_static("content-type"),
            HeaderValue::from_static("text/plain"),
        );

        assert!(
            matcher
                .find_match(&Method::GET, "/test", None, &headers2, None)
                .is_none()
        );
    }

    #[test]
    fn test_match_header_presence() {
        let registry = MockRegistry::new();
        registry.add_mock(create_mock(
            "test",
            100,
            vec![],
            vec![UrlPattern::exact("/test")],
            vec![HeaderMatcher::present(HeaderName::from_static(
                "authorization",
            ))],
        ));

        let matcher = MockMatcher::new(registry);

        let mut headers = HeaderMap::new();
        headers.insert(
            HeaderName::from_static("authorization"),
            HeaderValue::from_static("Bearer token"),
        );

        assert!(
            matcher
                .find_match(&Method::GET, "/test", None, &headers, None)
                .is_some()
        );

        // Without authorization header should not match
        assert!(
            matcher
                .find_match(&Method::GET, "/test", None, &HeaderMap::new(), None)
                .is_none()
        );
    }

    #[test]
    fn test_priority_ordering() {
        let registry = MockRegistry::new();

        // Add mocks with different priorities
        registry.add_mock(create_mock(
            "low",
            10,
            vec![],
            vec![UrlPattern::prefix("/api/")],
            vec![],
        ));

        registry.add_mock(create_mock(
            "high",
            100,
            vec![],
            vec![UrlPattern::prefix("/api/")],
            vec![],
        ));

        registry.add_mock(create_mock(
            "medium",
            50,
            vec![],
            vec![UrlPattern::prefix("/api/")],
            vec![],
        ));

        let matcher = MockMatcher::new(registry);

        // Should return the highest priority match
        let result = matcher
            .find_match(&Method::GET, "/api/test", None, &HeaderMap::new(), None)
            .unwrap();
        assert_eq!(result.mock.id, "high");
        assert_eq!(result.mock.priority, 100);
    }

    #[test]
    fn test_combined_matching() {
        let registry = MockRegistry::new();

        // Add a mock with all criteria
        registry.add_mock(create_mock(
            "test",
            100,
            vec![Method::POST],
            vec![UrlPattern::exact("/api/users")],
            vec![HeaderMatcher::exact(
                HeaderName::from_static("content-type"),
                "application/json",
            )],
        ));

        let matcher = MockMatcher::new(registry);

        let mut headers = HeaderMap::new();
        headers.insert(
            HeaderName::from_static("content-type"),
            HeaderValue::from_static("application/json"),
        );

        // Should match when all criteria are met
        assert!(
            matcher
                .find_match(&Method::POST, "/api/users", None, &headers, None)
                .is_some()
        );

        // Should not match with wrong method
        assert!(
            matcher
                .find_match(&Method::GET, "/api/users", None, &headers, None)
                .is_none()
        );

        // Should not match with wrong path
        assert!(
            matcher
                .find_match(&Method::POST, "/api/files", None, &headers, None)
                .is_none()
        );

        // Should not match with wrong headers
        assert!(
            matcher
                .find_match(&Method::POST, "/api/users", None, &HeaderMap::new(), None)
                .is_none()
        );
    }

    #[test]
    fn test_empty_patterns_match_all() {
        let registry = MockRegistry::new();
        registry.add_mock(create_mock("test", 100, vec![], vec![], vec![]));

        let matcher = MockMatcher::new(registry);

        // Should match any request
        assert!(
            matcher
                .find_match(&Method::GET, "/any/path", None, &HeaderMap::new(), None)
                .is_some()
        );
        assert!(
            matcher
                .find_match(&Method::POST, "/other/path", None, &HeaderMap::new(), None)
                .is_some()
        );
    }

    #[test]
    fn test_disabled_mock_not_matched() {
        let registry = MockRegistry::new();
        let mut mock = create_mock(
            "test",
            100,
            vec![],
            vec![UrlPattern::exact("/test")],
            vec![],
        );
        mock.enabled = false;
        registry.add_mock(mock);

        let matcher = MockMatcher::new(registry);

        assert!(
            matcher
                .find_match(&Method::GET, "/test", None, &HeaderMap::new(), None)
                .is_none()
        );
    }

    #[test]
    fn test_multiple_header_matchers() {
        let registry = MockRegistry::new();
        registry.add_mock(create_mock(
            "test",
            100,
            vec![],
            vec![UrlPattern::exact("/test")],
            vec![
                HeaderMatcher::present(HeaderName::from_static("authorization")),
                HeaderMatcher::exact(HeaderName::from_static("content-type"), "application/json"),
            ],
        ));

        let matcher = MockMatcher::new(registry);

        let mut headers = HeaderMap::new();
        headers.insert(
            HeaderName::from_static("authorization"),
            HeaderValue::from_static("Bearer token"),
        );
        headers.insert(
            HeaderName::from_static("content-type"),
            HeaderValue::from_static("application/json"),
        );

        // Should match when all headers match
        assert!(
            matcher
                .find_match(&Method::GET, "/test", None, &headers, None)
                .is_some()
        );

        // Should not match when one header is missing
        let mut partial_headers = HeaderMap::new();
        partial_headers.insert(
            HeaderName::from_static("authorization"),
            HeaderValue::from_static("Bearer token"),
        );

        assert!(
            matcher
                .find_match(&Method::GET, "/test", None, &partial_headers, None)
                .is_none()
        );
    }

    // GraphQL matching tests
    #[test]
    fn test_graphql_query_by_operation_name() {
        let registry = MockRegistry::new();

        let mut mock = create_mock(
            "test",
            100,
            vec![Method::POST],
            vec![UrlPattern::exact("/graphql")],
            vec![],
        );
        mock.request.graphql_matcher = Some(crate::types::GraphQLMatcher {
            operation_name_regex: None,
            operation_name: Some("GetUser".to_string()),
            operation_type: None,
            match_any: false,
            variable_matchers: FxHashMap::default(),
            introspection_matcher: None,
        });
        registry.add_mock(mock);

        let matcher = MockMatcher::new(registry);

        // GraphQL request matching operation name
        let graphql_body = r#"{"query":"query GetUser($id: ID!) { user(id: $id) { name } }","operationName":"GetUser","variables":{"id":"123"}}"#;

        assert!(
            matcher
                .find_match(
                    &Method::POST,
                    "/graphql",
                    None,
                    &HeaderMap::new(),
                    Some(graphql_body.as_bytes())
                )
                .is_some()
        );

        // Different operation name should not match
        let other_body = r#"{"query":"query GetPosts { posts { title } }","operationName":"GetPosts","variables":{}}"#;

        assert!(
            matcher
                .find_match(
                    &Method::POST,
                    "/graphql",
                    None,
                    &HeaderMap::new(),
                    Some(other_body.as_bytes())
                )
                .is_none()
        );
    }

    #[test]
    fn test_graphql_query_by_type() {
        let registry = MockRegistry::new();

        let mut mock = create_mock(
            "test",
            100,
            vec![Method::POST],
            vec![UrlPattern::exact("/graphql")],
            vec![],
        );
        mock.request.graphql_matcher = Some(crate::types::GraphQLMatcher {
            operation_name_regex: None,
            operation_name: None,
            operation_type: Some(crate::types::GraphQLOperationType::Query),
            match_any: false,
            variable_matchers: FxHashMap::default(),
            introspection_matcher: None,
        });
        registry.add_mock(mock);

        let matcher = MockMatcher::new(registry);

        // Query should match
        let query_body = r#"{"query":"query GetUser { user { name } }","operationName":"GetUser"}"#;
        assert!(
            matcher
                .find_match(
                    &Method::POST,
                    "/graphql",
                    None,
                    &HeaderMap::new(),
                    Some(query_body.as_bytes())
                )
                .is_some()
        );

        // Mutation should not match
        let mutation_body = r#"{"query":"mutation CreateUser { createUser(name: \"John\") { id } }","operationName":"CreateUser"}"#;
        assert!(
            matcher
                .find_match(
                    &Method::POST,
                    "/graphql",
                    None,
                    &HeaderMap::new(),
                    Some(mutation_body.as_bytes())
                )
                .is_none()
        );
    }

    #[test]
    fn test_graphql_mutation_matching() {
        let registry = MockRegistry::new();

        let mut mock = create_mock(
            "test",
            100,
            vec![Method::POST],
            vec![UrlPattern::exact("/graphql")],
            vec![],
        );
        mock.request.graphql_matcher = Some(crate::types::GraphQLMatcher {
            operation_name_regex: None,
            operation_name: Some("CreateUser".to_string()),
            operation_type: Some(crate::types::GraphQLOperationType::Mutation),
            match_any: false,
            variable_matchers: FxHashMap::default(),
            introspection_matcher: None,
        });
        registry.add_mock(mock);

        let matcher = MockMatcher::new(registry);

        let mutation_body = r#"{"query":"mutation CreateUser($name: String!) { createUser(name: $name) { id } }","operationName":"CreateUser","variables":{"name":"John"}}"#;

        assert!(
            matcher
                .find_match(
                    &Method::POST,
                    "/graphql",
                    None,
                    &HeaderMap::new(),
                    Some(mutation_body.as_bytes())
                )
                .is_some()
        );
    }

    #[test]
    fn test_graphql_variable_matching() {
        let registry = MockRegistry::new();

        let mut variables = FxHashMap::default();
        variables.insert("id".to_string(), serde_json::json!("123"));

        let mut mock = create_mock(
            "test",
            100,
            vec![Method::POST],
            vec![UrlPattern::exact("/graphql")],
            vec![],
        );
        mock.request.graphql_matcher = Some(crate::types::GraphQLMatcher {
            operation_name_regex: None,
            operation_name: Some("GetUser".to_string()),
            operation_type: None,
            match_any: false,
            variable_matchers: variables,
            introspection_matcher: None,
        });
        registry.add_mock(mock);

        let matcher = MockMatcher::new(registry);

        // Matching variable value
        let body_match = r#"{"query":"query GetUser($id: ID!) { user(id: $id) { name } }","operationName":"GetUser","variables":{"id":"123"}}"#;
        assert!(
            matcher
                .find_match(
                    &Method::POST,
                    "/graphql",
                    None,
                    &HeaderMap::new(),
                    Some(body_match.as_bytes())
                )
                .is_some()
        );

        // Non-matching variable value
        let body_no_match = r#"{"query":"query GetUser($id: ID!) { user(id: $id) { name } }","operationName":"GetUser","variables":{"id":"456"}}"#;
        assert!(
            matcher
                .find_match(
                    &Method::POST,
                    "/graphql",
                    None,
                    &HeaderMap::new(),
                    Some(body_no_match.as_bytes())
                )
                .is_none()
        );
    }

    #[test]
    fn test_graphql_nested_variable_matching() {
        let registry = MockRegistry::new();

        let mut variables = FxHashMap::default();
        variables.insert("input.role".to_string(), serde_json::json!("admin"));

        let mut mock = create_mock(
            "test",
            100,
            vec![Method::POST],
            vec![UrlPattern::exact("/graphql")],
            vec![],
        );
        mock.request.graphql_matcher = Some(crate::types::GraphQLMatcher {
            operation_name_regex: None,
            operation_name: Some("CreateUser".to_string()),
            operation_type: Some(crate::types::GraphQLOperationType::Mutation),
            match_any: false,
            variable_matchers: variables,
            introspection_matcher: None,
        });
        registry.add_mock(mock);

        let matcher = MockMatcher::new(registry);

        // Matching nested variable
        let body_match = r#"{"query":"mutation CreateUser($input: UserInput!) { createUser(input: $input) { id } }","operationName":"CreateUser","variables":{"input":{"name":"John","role":"admin"}}}"#;
        assert!(
            matcher
                .find_match(
                    &Method::POST,
                    "/graphql",
                    None,
                    &HeaderMap::new(),
                    Some(body_match.as_bytes())
                )
                .is_some()
        );

        // Non-matching nested variable
        let body_no_match = r#"{"query":"mutation CreateUser($input: UserInput!) { createUser(input: $input) { id } }","operationName":"CreateUser","variables":{"input":{"name":"John","role":"user"}}}"#;
        assert!(
            matcher
                .find_match(
                    &Method::POST,
                    "/graphql",
                    None,
                    &HeaderMap::new(),
                    Some(body_no_match.as_bytes())
                )
                .is_none()
        );
    }

    #[test]
    fn test_graphql_introspection_any() {
        let registry = MockRegistry::new();

        let mut mock = create_mock(
            "test",
            100,
            vec![Method::POST],
            vec![UrlPattern::exact("/graphql")],
            vec![],
        );
        mock.request.graphql_matcher = Some(crate::types::GraphQLMatcher {
            operation_name_regex: None,
            operation_name: None,
            operation_type: None,
            match_any: false,
            variable_matchers: FxHashMap::default(),
            introspection_matcher: Some(crate::types::IntrospectionMatcher::Any),
        });
        registry.add_mock(mock);

        let matcher = MockMatcher::new(registry);

        // __schema introspection
        let schema_body = r#"{"query":"query IntrospectionQuery { __schema { types { name } } }","operationName":"IntrospectionQuery"}"#;
        assert!(
            matcher
                .find_match(
                    &Method::POST,
                    "/graphql",
                    None,
                    &HeaderMap::new(),
                    Some(schema_body.as_bytes())
                )
                .is_some()
        );

        // __type introspection
        let type_body = r#"{"query":"query { __type(name: \"User\") { name fields { name } } }"}"#;
        assert!(
            matcher
                .find_match(
                    &Method::POST,
                    "/graphql",
                    None,
                    &HeaderMap::new(),
                    Some(type_body.as_bytes())
                )
                .is_some()
        );

        // Regular query should not match
        let regular_body =
            r#"{"query":"query GetUser { user { name } }","operationName":"GetUser"}"#;
        assert!(
            matcher
                .find_match(
                    &Method::POST,
                    "/graphql",
                    None,
                    &HeaderMap::new(),
                    Some(regular_body.as_bytes())
                )
                .is_none()
        );
    }

    #[test]
    fn test_graphql_introspection_schema_only() {
        let registry = MockRegistry::new();

        let mut mock = create_mock(
            "test",
            100,
            vec![Method::POST],
            vec![UrlPattern::exact("/graphql")],
            vec![],
        );
        mock.request.graphql_matcher = Some(crate::types::GraphQLMatcher {
            operation_name_regex: None,
            operation_name: None,
            operation_type: None,
            match_any: false,
            variable_matchers: FxHashMap::default(),
            introspection_matcher: Some(crate::types::IntrospectionMatcher::Schema),
        });
        registry.add_mock(mock);

        let matcher = MockMatcher::new(registry);

        // __schema should match
        let schema_body = r#"{"query":"query { __schema { types { name } } }"}"#;
        assert!(
            matcher
                .find_match(
                    &Method::POST,
                    "/graphql",
                    None,
                    &HeaderMap::new(),
                    Some(schema_body.as_bytes())
                )
                .is_some()
        );

        // __type should not match
        let type_body = r#"{"query":"query { __type(name: \"User\") { name } }"}"#;
        assert!(
            matcher
                .find_match(
                    &Method::POST,
                    "/graphql",
                    None,
                    &HeaderMap::new(),
                    Some(type_body.as_bytes())
                )
                .is_none()
        );
    }

    #[test]
    fn test_graphql_wildcard_match() {
        let registry = MockRegistry::new();

        let mut mock = create_mock(
            "test",
            100,
            vec![Method::POST],
            vec![UrlPattern::exact("/graphql")],
            vec![],
        );
        mock.request.graphql_matcher = Some(crate::types::GraphQLMatcher {
            operation_name_regex: None,
            operation_name: None,
            operation_type: None,
            match_any: true,
            variable_matchers: FxHashMap::default(),
            introspection_matcher: None,
        });
        registry.add_mock(mock);

        let matcher = MockMatcher::new(registry);

        // Any GraphQL query should match
        let query_body = r#"{"query":"query GetUser { user { name } }","operationName":"GetUser"}"#;
        assert!(
            matcher
                .find_match(
                    &Method::POST,
                    "/graphql",
                    None,
                    &HeaderMap::new(),
                    Some(query_body.as_bytes())
                )
                .is_some()
        );

        let mutation_body =
            r#"{"query":"mutation CreateUser { createUser { id } }","operationName":"CreateUser"}"#;
        assert!(
            matcher
                .find_match(
                    &Method::POST,
                    "/graphql",
                    None,
                    &HeaderMap::new(),
                    Some(mutation_body.as_bytes())
                )
                .is_some()
        );
    }

    #[test]
    fn test_graphql_priority_matching() {
        let registry = MockRegistry::new();

        // High priority mock for specific user ID
        let mut high_priority = create_mock(
            "high",
            200,
            vec![Method::POST],
            vec![UrlPattern::exact("/graphql")],
            vec![],
        );
        let mut variables_high = FxHashMap::default();
        variables_high.insert("id".to_string(), serde_json::json!("999"));
        high_priority.request.graphql_matcher = Some(crate::types::GraphQLMatcher {
            operation_name_regex: None,
            operation_name: Some("GetUser".to_string()),
            operation_type: None,
            match_any: false,
            variable_matchers: variables_high,
            introspection_matcher: None,
        });
        registry.add_mock(high_priority);

        // Low priority mock for any GetUser
        let mut low_priority = create_mock(
            "low",
            100,
            vec![Method::POST],
            vec![UrlPattern::exact("/graphql")],
            vec![],
        );
        low_priority.request.graphql_matcher = Some(crate::types::GraphQLMatcher {
            operation_name_regex: None,
            operation_name: Some("GetUser".to_string()),
            operation_type: None,
            match_any: false,
            variable_matchers: FxHashMap::default(),
            introspection_matcher: None,
        });
        registry.add_mock(low_priority);

        let matcher = MockMatcher::new(registry);

        // Request with id=999 should match high priority mock
        let high_priority_body = r#"{"query":"query GetUser($id: ID!) { user(id: $id) { name } }","operationName":"GetUser","variables":{"id":"999"}}"#;
        let result = matcher
            .find_match(
                &Method::POST,
                "/graphql",
                None,
                &HeaderMap::new(),
                Some(high_priority_body.as_bytes()),
            )
            .unwrap();
        assert_eq!(result.mock.id, "high");

        // Request with different id should match low priority mock
        let low_priority_body = r#"{"query":"query GetUser($id: ID!) { user(id: $id) { name } }","operationName":"GetUser","variables":{"id":"123"}}"#;
        let result = matcher
            .find_match(
                &Method::POST,
                "/graphql",
                None,
                &HeaderMap::new(),
                Some(low_priority_body.as_bytes()),
            )
            .unwrap();
        assert_eq!(result.mock.id, "low");
    }

    #[tokio::test]
    async fn test_multi_host_urls_preserve_hosts_and_host_scope() {
        let yaml = r#"
mocks:
  - id: multi-origin
    match:
      methods: ["GET"]
      urls:
        - "https://alpha.test/v1/data"
        - "https://beta.test/v1/data"
    response:
      status: 200
      body: "ok"
"#;
        let registry = MockRegistry::isolated();
        assert_eq!(registry.load_yaml_str(yaml).await.unwrap(), 1);

        assert!(registry.should_intercept_host("alpha.test"));
        assert!(registry.should_intercept_host("beta.test"));
        assert!(!registry.should_intercept_host("gamma.test"));

        let matcher = MockMatcher::new(registry);
        let headers = HeaderMap::new();

        let req_a =
            MockRequest::from_url(&Method::GET, "https://alpha.test/v1/data", &headers, None);
        let req_b =
            MockRequest::from_url(&Method::GET, "https://beta.test/v1/data", &headers, None);
        let req_c =
            MockRequest::from_url(&Method::GET, "https://gamma.test/v1/data", &headers, None);

        assert_eq!(
            matcher.find_match_request(&req_a, &[]).unwrap().mock.id,
            "multi-origin"
        );
        assert_eq!(
            matcher.find_match_request(&req_b, &[]).unwrap().mock.id,
            "multi-origin"
        );
        assert!(matcher.find_match_request(&req_c, &[]).is_none());
    }

    #[tokio::test]
    async fn test_full_origin_distinguishes_scheme_and_explicit_ports() {
        let har = r#"{
  "log": {
    "version": "1.2",
    "creator": { "name": "test", "version": "1.0" },
    "entries": [
      {
        "startedDateTime": "2026-01-01T00:00:00Z",
        "time": 1.0,
        "request": {
          "method": "GET",
          "url": "http://api.test:80/v1",
          "httpVersion": "HTTP/1.1",
          "cookies": [],
          "headers": [],
          "queryString": [],
          "headersSize": -1,
          "bodySize": -1
        },
        "response": {
          "status": 200,
          "statusText": "OK",
          "httpVersion": "HTTP/1.1",
          "cookies": [],
          "headers": [],
          "content": { "size": 7, "mimeType": "text/plain", "text": "http-80" },
          "redirectURL": "",
          "headersSize": -1,
          "bodySize": 7
        },
        "cache": {},
        "timings": { "send": 0, "wait": 0, "receive": 0 }
      },
      {
        "startedDateTime": "2026-01-01T00:00:01Z",
        "time": 1.0,
        "request": {
          "method": "GET",
          "url": "https://api.test:443/v1",
          "httpVersion": "HTTP/1.1",
          "cookies": [],
          "headers": [],
          "queryString": [],
          "headersSize": -1,
          "bodySize": -1
        },
        "response": {
          "status": 200,
          "statusText": "OK",
          "httpVersion": "HTTP/1.1",
          "cookies": [],
          "headers": [],
          "content": { "size": 9, "mimeType": "text/plain", "text": "https-443" },
          "redirectURL": "",
          "headersSize": -1,
          "bodySize": 9
        },
        "cache": {},
        "timings": { "send": 0, "wait": 0, "receive": 0 }
      }
    ]
  }
}"#;

        let full_origin_registry = MockRegistry::isolated();
        let full_opts = crate::config::HarLoadOptions {
            url_matching: Some(crate::config::UrlMatchingMode::FullOrigin),
            preserve_latency: false,
            ..Default::default()
        };
        assert_eq!(
            full_origin_registry
                .load_har_str(har, full_opts)
                .await
                .unwrap(),
            2
        );
        assert!(full_origin_registry.should_intercept_host("api.test"));
        assert!(full_origin_registry.should_intercept_host("api.test:80"));
        assert!(full_origin_registry.should_intercept_host("api.test:443"));
        assert!(!full_origin_registry.should_intercept_host("other.test"));

        let matcher = MockMatcher::new(full_origin_registry);
        let headers = HeaderMap::new();

        let http_80 = MockRequest::from_url(&Method::GET, "http://api.test:80/v1", &headers, None);
        let https_443 =
            MockRequest::from_url(&Method::GET, "https://api.test:443/v1", &headers, None);
        let http_443 =
            MockRequest::from_url(&Method::GET, "http://api.test:443/v1", &headers, None);
        let http_implicit =
            MockRequest::from_url(&Method::GET, "http://api.test/v1", &headers, None);

        let SyncMatchResult::Action(MockAction::FullMock(resp_http)) =
            matcher.try_match_request_sync(&http_80)
        else {
            panic!("expected FullMock for http://api.test:80/v1");
        };
        assert_eq!(resp_http.body().as_ref(), b"http-80");

        let SyncMatchResult::Action(MockAction::FullMock(resp_https)) =
            matcher.try_match_request_sync(&https_443)
        else {
            panic!("expected FullMock for https://api.test:443/v1");
        };
        assert_eq!(resp_https.body().as_ref(), b"https-443");

        // Wrong scheme or omitted explicit port must not collide under FullOrigin
        assert!(matches!(
            matcher.try_match_request_sync(&http_443),
            SyncMatchResult::NoMatch
        ));
        assert!(matches!(
            matcher.try_match_request_sync(&http_implicit),
            SyncMatchResult::NoMatch
        ));

        // Meanwhile HostScoped still normalizes case / trailing dot / default port
        let host_scoped_registry = MockRegistry::isolated();
        let scoped_opts = crate::config::HarLoadOptions {
            url_matching: Some(crate::config::UrlMatchingMode::HostScoped),
            preserve_latency: false,
            ..Default::default()
        };
        host_scoped_registry
            .load_har_str(har, scoped_opts)
            .await
            .unwrap();
        let scoped_matcher = MockMatcher::new(host_scoped_registry);
        let upper_dot =
            MockRequest::from_url(&Method::GET, "https://API.TEST.:443/v1", &headers, None);
        assert!(scoped_matcher.find_match_request(&upper_dot, &[]).is_some());
    }

    #[test]
    fn a_glob_matches_a_path_that_ends_in_two_dots() {
        for (glob, path) in [("/*.", "/.."), ("/a/**", "/a/.."), ("*.", "/a/b..")] {
            let registry = MockRegistry::isolated();
            let pattern = UrlPattern::glob(glob).unwrap();
            assert!(pattern.matches(path));
            registry.add_mock(create_mock(
                "g",
                100,
                vec![Method::GET],
                vec![pattern],
                vec![],
            ));
            let found = MockMatcher::new(registry).find_match(
                &Method::GET,
                path,
                None,
                &HeaderMap::new(),
                None,
            );
            assert!(found.is_some(), "{glob} on {path}");
        }
    }

    #[test]
    fn test_tier3_regex_set_glob_set_and_remove_scope_call_tracking() {
        let registry = MockRegistry::isolated();

        let mut scoped_regex = create_mock(
            "re-scoped",
            200,
            vec![Method::GET],
            vec![UrlPattern::regex(r"^/orders/(?P<oid>\d+)/items$").unwrap()],
            vec![],
        );
        scoped_regex.scope = Some("temp-scope".into());
        registry.add_mock(scoped_regex);
        registry.enable_call_tracking("re-scoped", Some(10));

        let glob_mock = create_mock(
            "glob-docs",
            150,
            vec![Method::GET],
            vec![UrlPattern::glob("/docs/**/*.md").unwrap()],
            vec![],
        );
        registry.add_mock(glob_mock);

        let matcher = MockMatcher::new(registry.clone());
        let headers = HeaderMap::new();

        // RegexSet hit with single-pass capture extraction
        let hit = matcher
            .find_match(&Method::GET, "/orders/42/items", None, &headers, None)
            .unwrap();
        assert_eq!(hit.mock.id, "re-scoped");
        assert_eq!(hit.captures.get("oid").map(String::as_str), Some("42"));
        assert!(registry.has_any_call_tracking());

        // GlobSet hit
        let ghit = matcher
            .find_match(&Method::GET, "/docs/api/v1/readme.md", None, &headers, None)
            .unwrap();
        assert_eq!(ghit.mock.id, "glob-docs");

        // Non-match skips all Tier 3 scans cleanly
        assert!(
            matcher
                .find_match(&Method::GET, "/no/match/here", None, &headers, None)
                .is_none()
        );

        // Removing the scope must clean up call_tracking and decrement tracked_mock_count!
        assert_eq!(registry.remove_mocks_by_scope("temp-scope"), 1);
        assert!(!registry.has_any_call_tracking());
        assert!(registry.get_calls("re-scoped").is_none());
    }

    #[test]
    fn test_has_body_dependent_mocks_accuracy() {
        let registry = MockRegistry::isolated();
        assert!(!registry.has_body_dependent_mocks());

        // Plain static GET mock does not need request body
        registry.add_mock(create_mock(
            "plain",
            100,
            vec![Method::GET],
            vec![UrlPattern::exact("/health")],
            vec![],
        ));
        assert!(!registry.has_body_dependent_mocks());

        // Template referencing `body` makes the registry body-dependent
        let mut tpl_mock = create_mock(
            "echo",
            100,
            vec![Method::POST],
            vec![UrlPattern::exact("/echo")],
            vec![],
        );
        tpl_mock.response = ResponseGenerator::new(
            StatusCode::OK,
            BodySource::template(r#"{"got": "{{ body }}"}"#),
        );
        registry.add_mock(tpl_mock);
        assert!(registry.has_body_dependent_mocks());
    }

    #[test]
    fn test_registry_scoped_runtime_isolation_concurrent() {
        use crate::core::machine::{Edge, Machine, State as MachineState};
        use crate::core::world::model::{CompositeKey, EntityGraph, EntityType, Provenance, Rule};

        let make_machine = |initial: &str, next: &str| {
            Machine::new(vec![
                MachineState {
                    name: LeanString::from(initial),
                    weight: 1.0,
                    empty: Vec::new(),
                    on: vec![Edge {
                        event: LeanString::from("advance"),
                        target: LeanString::from(next),
                        guard: None,
                    }],
                    after: Vec::new(),
                },
                MachineState {
                    name: LeanString::from(next),
                    weight: 1.0,
                    empty: Vec::new(),
                    on: Vec::new(),
                    after: Vec::new(),
                },
            ])
        };

        let make_graph = |entity_name: &str, seed_count: usize| {
            let mut graph = EntityGraph::new();
            let mut entity = EntityType::new(
                entity_name,
                CompositeKey::single("id"),
                Provenance::new(Rule::Explicit, "isolation-test"),
            );
            entity.seed_count = Some(seed_count);
            graph.insert(entity);
            graph
        };

        let reg_a = MockRegistry::isolated();
        reg_a
            .world()
            .add_entities(&make_graph("AlphaEntity", 2))
            .unwrap();
        reg_a
            .persistence_store()
            .set("tenant".to_string(), serde_json::json!("alpha"));
        reg_a
            .machines()
            .declare("flow", make_machine("alpha_start", "alpha_done"));
        let mut mock_a = create_mock(
            "a",
            100,
            vec![Method::GET],
            vec![UrlPattern::exact("/state")],
            vec![],
        );
        mock_a.response = ResponseGenerator::new(
            StatusCode::OK,
            BodySource::template(
                r#"{{ store_get(key="tenant") }}:{{ machine_state(machine="flow") }}:{{ entity_types()[0] }}:{{ entity_count(type="AlphaEntity") }}"#,
            ),
        );
        reg_a.add_mock(mock_a);

        let reg_b = MockRegistry::isolated();
        reg_b
            .world()
            .add_entities(&make_graph("BetaEntity", 5))
            .unwrap();
        reg_b
            .persistence_store()
            .set("tenant".to_string(), serde_json::json!("beta"));
        reg_b
            .machines()
            .declare("flow", make_machine("beta_start", "beta_done"));
        // Fire machine in reg_b only; reg_a must stay at alpha_start
        reg_b.machines().fire("flow", "", "advance", |_| true);
        let mut mock_b = create_mock(
            "b",
            100,
            vec![Method::GET],
            vec![UrlPattern::exact("/state")],
            vec![],
        );
        mock_b.response = ResponseGenerator::new(
            StatusCode::OK,
            BodySource::template(
                r#"{{ store_get(key="tenant") }}:{{ machine_state(machine="flow") }}:{{ entity_types()[0] }}:{{ entity_count(type="BetaEntity") }}"#,
            ),
        );
        reg_b.add_mock(mock_b);

        let matcher_a = MockMatcher::new(reg_a);
        let matcher_b = MockMatcher::new(reg_b);

        std::thread::scope(|s| {
            let ha = s.spawn(|| {
                let headers = HeaderMap::new();
                let req = MockRequest::new(&Method::GET, "/state", None, &headers, None);
                for _ in 0..200 {
                    let SyncMatchResult::Action(MockAction::FullMock(resp)) =
                        matcher_a.try_match_request_sync(&req)
                    else {
                        panic!("expected FullMock from reg_a");
                    };
                    assert_eq!(resp.body().as_ref(), b"alpha:alpha_start:AlphaEntity:2");
                }
            });
            let hb = s.spawn(|| {
                let headers = HeaderMap::new();
                let req = MockRequest::new(&Method::GET, "/state", None, &headers, None);
                for _ in 0..200 {
                    let SyncMatchResult::Action(MockAction::FullMock(resp)) =
                        matcher_b.try_match_request_sync(&req)
                    else {
                        panic!("expected FullMock from reg_b");
                    };
                    assert_eq!(resp.body().as_ref(), b"beta:beta_done:BetaEntity:5");
                }
            });
            ha.join().unwrap();
            hb.join().unwrap();
        });
    }
}
