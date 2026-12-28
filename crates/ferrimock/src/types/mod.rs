//! Core types for the mock engine

pub mod ai;
pub mod mcp;
pub mod streaming;
mod url_regex;

pub use ai::*;
pub use mcp::*;
pub use streaming::*;
pub use url_regex::UrlRegex;
pub(crate) use url_regex::params_of;

use bytes::Bytes;
use globset::{Glob, GlobMatcher};
use http::header::{HeaderName, HeaderValue};
use http::{HeaderMap, Method, StatusCode};
pub use lean_string::LeanString;
use regex::Regex;
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};
use serde_json::Value;
pub use smallvec::SmallVec;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

/// Marker header set by `HttpResponse.error()`: the transport layer
/// (interceptor or mock server) simulates a network failure instead of
/// delivering the response.
pub const NETWORK_ERROR_HEADER: &str = "x-ferrimock-network-error";

/// Marker header set by `passthrough()` in scripted handlers: the
/// request should be treated as unhandled (interceptor forwards to the
/// real network; the standalone server falls through to unmatched).
pub const PASSTHROUGH_HEADER: &str = "x-ferrimock-passthrough";

/// Marker header for a handler that returned `undefined`/`null`: the
/// request falls through to the next matching mock (MSW semantics),
/// unlike `passthrough()` which skips all remaining handlers.
pub const FALLTHROUGH_HEADER: &str = "x-ferrimock-fallthrough";

/// Diagnostic response header emitted whenever a chaos fault fires:
/// `<kind>;seq=<n>` (e.g. `status;seq=3`, `truncate_body;seq=7`).
pub const CHAOS_HEADER: &str = "x-ferrimock-chaos";

/// Type alias for async handler functions that receive request context and produce dynamic responses.
///
/// This is the function signature used by programmatic mock handlers (MSW-style API).
/// Handlers receive the full [`RequestContext`] (method, path, captures, headers, body, etc.)
/// and return a [`DynamicResponse`] which can set status, headers, and body.
pub type HandlerFn = Arc<
    dyn Fn(
            RequestContext,
        )
            -> Pin<Box<dyn Future<Output = Result<DynamicResponse, crate::FerrimockError>> + Send>>
        + Send
        + Sync,
>;

/// Unified request context for both scripts and templates
/// This context contains all HTTP request information plus custom variables
#[derive(Debug, Clone, Default)]
pub struct RequestContext {
    /// HTTP method (GET, POST, etc.)
    pub method: String,
    /// Full URI including query string
    pub uri: String,
    /// Request path (without query string)
    pub path: String,
    /// Query parameters
    pub query: FxHashMap<String, String>,
    /// URL regex captures from pattern matching
    pub captures: FxHashMap<String, String>,
    /// Request headers
    pub headers: FxHashMap<String, String>,
    /// Request body as string
    pub body: Option<String>,
    /// Raw body bytes, stored only when the body is not valid UTF-8
    /// (`body` is None then); use [`RequestContext::body_as_bytes`]
    pub body_bytes: Option<Bytes>,
    /// Request body parsed as JSON
    pub body_json: Option<Value>,
    /// Cascading variables (merged from global -> collection -> mock levels)
    pub vars: Option<serde_json::Map<String, Value>>,
}

impl RequestContext {
    /// Create a new empty request context
    pub fn new() -> Self {
        Self::default()
    }

    /// Create request context from HTTP components (materializes all fields).
    pub fn from_request(
        method: &str,
        uri: &str,
        query: Option<&str>,
        headers: &HeaderMap,
        body: Option<&[u8]>,
    ) -> Self {
        Self::from_request_selective(method, uri, query, headers, body, true, true)
    }

    /// Create request context for a handler invocation: full headers and
    /// body string, but no eager JSON parse — both handler runtimes
    /// (V8 and QuickJS) parse the body lazily on first `bodyJson` access.
    pub fn from_request_for_handler(
        method: &str,
        uri: &str,
        query: Option<&str>,
        headers: &HeaderMap,
        body: Option<&[u8]>,
    ) -> Self {
        Self::from_request_for_handler_selective(
            method,
            uri,
            query,
            headers,
            body,
            ContextNeeds::ALL,
        )
    }

    /// [`Self::from_request_for_handler`] restricted to what the handler declared
    /// it reads. A native handler that never looks at the body does not pay for
    /// copying it.
    pub fn from_request_for_handler_selective(
        method: &str,
        uri: &str,
        query: Option<&str>,
        headers: &HeaderMap,
        body: Option<&[u8]>,
        needs: ContextNeeds,
    ) -> Self {
        let mut ctx =
            Self::from_request_selective(method, uri, query, headers, body, needs.headers, false);
        if needs.body {
            match body.map(std::str::from_utf8) {
                Some(Ok(s)) => ctx.body = Some(s.to_string()),
                Some(Err(_)) => ctx.body_bytes = body.map(Bytes::copy_from_slice),
                None => {}
            }
        }
        ctx
    }

    /// Create request context, materializing only the fields the consumer needs.
    ///
    /// `want_headers` / `want_body` are computed once at load time from the
    /// template source (a template that never references `headers`/`body` does not
    /// pay for building the header map or parsing the body JSON per request).
    /// Handlers and non-template paths pass `true` for both (full context).
    pub fn from_request_selective(
        method: &str,
        uri: &str,
        query: Option<&str>,
        headers: &HeaderMap,
        body: Option<&[u8]>,
        want_headers: bool,
        want_body: bool,
    ) -> Self {
        // Parse query string
        let query_params = if let Some(q) = query {
            q.split('&')
                .filter_map(|pair| {
                    let mut parts = pair.splitn(2, '=');
                    let key = parts.next()?.to_string();
                    let value = parts.next().unwrap_or_default().to_string();
                    Some((key, value))
                })
                .collect()
        } else {
            FxHashMap::default()
        };

        // Extract path (uri without origin and query string)
        let target = uri.split_once("://").map_or(uri, |(_, rest)| {
            rest.find('/')
                .and_then(|start| rest.get(start..))
                .unwrap_or("/")
        });
        let path = target.split('?').next().unwrap_or_default().to_string();

        // Extract headers only when the consumer references them.
        let header_map: FxHashMap<_, _> = if want_headers {
            headers
                .iter()
                .filter_map(|(k, v)| v.to_str().ok().map(|val| (k.to_string(), val.to_string())))
                .collect()
        } else {
            FxHashMap::default()
        };

        // Validate UTF-8 in-place (no copy) and parse JSON only when referenced.
        let (body_str, body_bytes, body_json) = if want_body {
            match body.map(std::str::from_utf8) {
                Some(Ok(s)) => {
                    let json = serde_json::from_str(s).ok();
                    (Some(s.to_string()), None, json)
                }
                Some(Err(_)) => (None, body.map(Bytes::copy_from_slice), None),
                None => (None, None, None),
            }
        } else {
            (None, None, None)
        };

        Self {
            method: method.to_string(),
            uri: uri.to_string(),
            path,
            query: query_params,
            captures: FxHashMap::default(), // Will be populated by matcher
            headers: header_map,
            body: body_str,
            body_bytes,
            body_json,
            vars: None, // Will be populated from mock definition's cascaded vars
        }
    }

    /// Raw body bytes regardless of UTF-8 validity.
    pub fn body_as_bytes(&self) -> Option<&[u8]> {
        self.body_bytes
            .as_deref()
            .or_else(|| self.body.as_deref().map(str::as_bytes))
    }

    /// Add a capture variable (builder pattern)
    #[must_use]
    pub fn with_capture(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.captures.insert(key.into(), value.into());
        self
    }

    /// Add a query parameter (builder pattern)
    #[must_use]
    pub fn with_query(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.query.insert(key.into(), value.into());
        self
    }

    /// Add a header (builder pattern)
    #[must_use]
    pub fn with_header(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.insert(key.into(), value.into());
        self
    }

    /// Extract URL captures from a regex match
    pub fn extract_captures_from_path(
        pattern: &regex::Regex,
        path: &str,
    ) -> FxHashMap<String, String> {
        if pattern.captures_len() <= 1 {
            return FxHashMap::default();
        }
        let mut captures = FxHashMap::default();

        if let Some(caps) = pattern.captures(path) {
            // Get named captures
            for name in pattern.capture_names().flatten() {
                if let Some(value) = caps.name(name) {
                    // A zero-segment `:name*` participates with an empty
                    // match — MSW omits the param entirely.
                    if value.as_str().is_empty() && repeat_capture_name(name).is_some() {
                        continue;
                    }
                    captures.insert(
                        capture_param_key(name).to_string(),
                        value.as_str().to_string(),
                    );
                }
            }
        }

        captures
    }

    /// `captures` as a template reads them: percent-decoded, and under their
    /// plain name where the pattern repeats a segment.
    #[must_use]
    pub fn decoded_captures(&self) -> FxHashMap<String, String> {
        self.captures
            .iter()
            .map(|(name, value)| {
                (
                    repeat_capture_name(name).unwrap_or(name).to_string(),
                    decode_path_part(value).into_owned(),
                )
            })
            .collect()
    }

    /// `query` as a template reads it: percent-decoded, with `+` as a space.
    #[must_use]
    pub fn decoded_query(&self) -> FxHashMap<String, String> {
        self.query
            .iter()
            .map(|(name, value)| {
                (
                    decode_query_part(name).into_owned(),
                    decode_query_part(value).into_owned(),
                )
            })
            .collect()
    }

    /// Extract query parameters from a query string
    pub fn extract_query_params(query: Option<&str>) -> FxHashMap<String, String> {
        let mut params = FxHashMap::default();

        if let Some(q) = query {
            for pair in q.split('&') {
                if let Some((key, value)) = pair.split_once('=') {
                    params.insert(
                        decode_query_part(key).into_owned(),
                        decode_query_part(value).into_owned(),
                    );
                }
            }
        }

        params
    }
}

/// Context available to template expressions in patch operations.
///
/// Includes both request data (captures, vars, headers, body) and upstream
/// response data (status, headers, body_json). This enables dynamic patch
/// values like `{{ captures.id }}` or `{{ response.body_json.name }}`.
#[derive(Debug, Clone, Default)]
pub struct PatchContext {
    /// Request context (method, path, query, captures, headers, body, vars)
    pub request: RequestContext,
    /// Upstream response status code
    pub response_status: u16,
    /// Upstream response headers
    pub response_headers: FxHashMap<String, String>,
    /// Upstream response body parsed as JSON (None if not valid JSON)
    pub response_body_json: Option<serde_json::Value>,
}

/// A complete mock definition with request matching and response generation
#[derive(Debug, Clone)]
pub struct MockDefinition {
    /// Unique identifier for this mock
    pub id: LeanString,
    /// Priority for matching (higher = matched first)
    pub priority: u32,
    /// Request matching criteria
    pub request: RequestMatcher,
    /// Response generation configuration
    pub response: ResponseGenerator,
    /// Enabled flag
    pub enabled: bool,
    /// One-time handler: auto-disables after first match (MSW's `{ once: true }`)
    pub once: bool,
    /// Optional exact match budget: auto-disables after `n` matches (wait-free CAS).
    /// `once: true` lowers to `times: Some(1)` with `once == true` kept synced.
    pub times: Option<u32>,
    /// Optional deterministic chaos & fault-injection profile (inherited from collection
    /// unless overridden at mock level; overridden at runtime by global registry chaos).
    pub chaos: Option<ChaosProfile>,
    /// Optional scope for test isolation (mocks in a scope can be deleted together)
    pub scope: Option<LeanString>,
    /// Source file path (for hot reload tracking)
    pub source_file: Option<String>,
    /// Request transforms for passthrough mode (None for full mocks)
    pub request_transforms: Option<ResolvedRequestTransforms>,
    /// Cascading variables (merged from global -> collection -> mock levels)
    /// These are injected into the template context as {{ vars.key }}
    pub vars: Option<serde_json::Map<String, Value>>,
    /// Long-lived connection behavior (WebSocket/SSE); None for every
    /// plain HTTP mock
    pub streaming: Option<StreamingResponse>,
}

impl MockDefinition {
    /// Effective match budget for this mock.
    ///
    /// A mock with `once: true` and `times: None` is treated identically to `times: Some(1)`.
    #[must_use]
    pub const fn effective_times(&self) -> Option<u32> {
        match self.times {
            Some(n) => Some(n),
            None if self.once => Some(1),
            None => None,
        }
    }

    /// Returns `true` when this mock can be served synchronously without awaiting
    /// (no chaos profile, no streaming, no delay, no async file I/O or handler).
    #[must_use]
    pub fn can_generate_sync(&self) -> bool {
        self.chaos.is_none()
            && self.streaming.is_none()
            && self.response.delay.is_none()
            && !matches!(
                &self.response.body,
                BodySource::File(_) | BodySource::Folder(_)
            )
            && !self.response.body.is_handler()
    }
}

/// Normalize a hostname / authority for canonical comparison:
/// - trims surrounding whitespace
/// - lowercases ASCII characters
/// - strips a trailing FQDN dot (`api.example.com.` -> `api.example.com`)
/// - elides default HTTP/HTTPS ports (`:80`, `:443`) while preserving
///   non-default ports (`localhost:3000`, `[::1]:8080`).
#[must_use]
pub fn normalize_host(raw: &str) -> std::borrow::Cow<'_, str> {
    let trimmed = raw.trim();
    // Strip default ports `:80` or `:443` when not inside an IPv6 bracketed literal
    let without_default_port = if let Some(stripped) = trimmed.strip_suffix(":443") {
        stripped
    } else if let Some(stripped) = trimmed.strip_suffix(":80") {
        stripped
    } else {
        trimmed
    };
    let without_dot = without_default_port
        .strip_suffix('.')
        .unwrap_or(without_default_port);

    if without_dot.bytes().all(|b| !b.is_ascii_uppercase()) {
        std::borrow::Cow::Borrowed(without_dot)
    } else {
        std::borrow::Cow::Owned(without_dot.to_ascii_lowercase())
    }
}

/// Normalize a hostname / authority while preserving explicit ports verbatim
/// (including default `:80` and `:443`, used for `UrlMatchingMode::FullOrigin`).
/// - trims surrounding whitespace
/// - strips a trailing FQDN dot on the host portion (`api.example.com.:80` -> `api.example.com:80`)
/// - lowercases ASCII characters
#[must_use]
pub fn normalize_host_preserving_port(raw: &str) -> std::borrow::Cow<'_, str> {
    let trimmed = raw.trim();
    let dot_stripped: std::borrow::Cow<'_, str> = if !trimmed.starts_with('[')
        && let Some((host, port)) = trimmed.rsplit_once(':')
        && !host.contains(':')
        && let Some(clean_host) = host.strip_suffix('.')
    {
        std::borrow::Cow::Owned(format!("{clean_host}:{port}"))
    } else if let Some(clean) = trimmed.strip_suffix('.') {
        std::borrow::Cow::Borrowed(clean)
    } else {
        std::borrow::Cow::Borrowed(trimmed)
    };

    if dot_stripped.bytes().all(|b| !b.is_ascii_uppercase()) {
        dot_stripped
    } else {
        std::borrow::Cow::Owned(dot_stripped.to_ascii_lowercase())
    }
}

/// First-class hostname / authority matcher on [`RequestMatcher`].
///
/// Keeping host matching separate from arbitrary [`HeaderMatcher`]s lets the
/// routing snapshot partition exact matches by `(normalized_host, path)` in
/// O(1) without tripping the conditional-matcher slow path on every
/// absolute-URL mock.
#[derive(Debug, Clone)]
pub enum HostMatcher {
    /// Exact normalized host match (e.g. `api.stripe.com`, `localhost:3000`;
    /// normalizes case, trailing dot, and default `:80`/`:443`).
    Exact(LeanString),
    /// Full-origin match preserving optional scheme (`http`/`https`/`ws`/`wss`)
    /// and explicit port verbatim (e.g. `http://api.test:80` vs `https://api.test:443`).
    ExactOrigin {
        scheme: Option<LeanString>,
        authority: LeanString,
    },
    /// Matches if any of the contained host matchers match (used when a mock
    /// specifies multiple absolute URLs with distinct hosts).
    AnyOf(Vec<HostMatcher>),
    /// Subdomain wildcard match (e.g. `*.stripe.com` matches `api.stripe.com`
    /// and `v2.api.stripe.com`, stored as normalized suffix `.stripe.com`).
    Wildcard { suffix: LeanString },
    /// Regular expression matched against the normalized host.
    Regex(Regex),
}

impl HostMatcher {
    /// Create an exact host matcher (normalizes case, trailing dot, default ports).
    #[must_use]
    pub fn exact(host: &str) -> Self {
        Self::Exact(LeanString::from(normalize_host(host).as_ref()))
    }

    /// Create a full-origin matcher preserving scheme and explicit ports verbatim.
    #[must_use]
    pub fn exact_origin(scheme: Option<&str>, authority: &str) -> Self {
        Self::ExactOrigin {
            scheme: scheme.map(|s| LeanString::from(s.trim().to_ascii_lowercase())),
            authority: LeanString::from(normalize_host_preserving_port(authority).as_ref()),
        }
    }

    /// Combine multiple host matchers into a single matcher (flattening nested `AnyOf`
    /// and deduplicating identical exact/origin entries).
    #[must_use]
    pub fn any_of(matchers: impl IntoIterator<Item = HostMatcher>) -> Option<Self> {
        let mut flat: Vec<HostMatcher> = Vec::new();
        for matcher in matchers {
            match matcher {
                Self::AnyOf(inner) => {
                    for item in inner {
                        Self::push_dedup(&mut flat, item);
                    }
                }
                other => Self::push_dedup(&mut flat, other),
            }
        }
        match flat.len() {
            0 => None,
            1 => flat.into_iter().next(),
            _ => Some(Self::AnyOf(flat)),
        }
    }

    fn push_dedup(out: &mut Vec<HostMatcher>, candidate: HostMatcher) {
        let duplicate = out.iter().any(|existing| match (existing, &candidate) {
            (
                Self::ExactOrigin {
                    scheme: sa,
                    authority: aa,
                },
                Self::ExactOrigin {
                    scheme: sb,
                    authority: ab,
                },
            ) => sa == sb && aa == ab,
            (Self::Exact(a), Self::Exact(b))
            | (Self::Wildcard { suffix: a }, Self::Wildcard { suffix: b }) => a == b,
            _ => false,
        });
        if !duplicate {
            out.push(candidate);
        }
    }

    /// Create a wildcard subdomain matcher from `*.example.com` or `.example.com`
    /// or `example.com`.
    #[must_use]
    pub fn wildcard(domain: &str) -> Self {
        let stripped = domain
            .trim()
            .strip_prefix("*.")
            .or_else(|| domain.trim().strip_prefix('.'))
            .unwrap_or(domain.trim());
        let normalized = normalize_host(stripped);
        let mut suffix = String::with_capacity(normalized.len() + 1);
        suffix.push('.');
        suffix.push_str(&normalized);
        Self::Wildcard {
            suffix: LeanString::from(suffix),
        }
    }

    /// Create a regex host matcher.
    pub fn regex(pattern: &str) -> Result<Self, regex::Error> {
        Ok(Self::Regex(Regex::new(pattern)?))
    }

    /// Parse a config string into a [`HostMatcher`]:
    /// - `~<regex>` or `regex:<regex>` -> [`HostMatcher::Regex`]
    /// - `http(s)://<authority>` / `ws(s)://<authority>` -> [`HostMatcher::ExactOrigin`]
    /// - `origin:<authority>` -> [`HostMatcher::ExactOrigin`] (scheme-agnostic, port-preserving)
    /// - `*.example.com` -> [`HostMatcher::Wildcard`]
    /// - anything else -> [`HostMatcher::Exact`]
    pub fn parse(pattern: &str) -> Result<Self, regex::Error> {
        let trimmed = pattern.trim();
        if let Some(re) = trimmed
            .strip_prefix('~')
            .or_else(|| trimmed.strip_prefix("regex:"))
        {
            Self::regex(re)
        } else if let Some((scheme, rest)) = trimmed.split_once("://")
            && matches!(
                scheme.to_ascii_lowercase().as_str(),
                "http" | "https" | "ws" | "wss"
            )
        {
            let authority = rest.split('/').next().unwrap_or(rest);
            Ok(Self::exact_origin(Some(scheme), authority))
        } else if let Some(authority) = trimmed.strip_prefix("origin:") {
            Ok(Self::exact_origin(None, authority))
        } else if trimmed.starts_with("*.") {
            Ok(Self::wildcard(trimmed))
        } else {
            Ok(Self::exact(trimmed))
        }
    }

    /// Return the normalized exact host if this is a single [`HostMatcher::Exact`].
    #[must_use]
    pub fn exact_host(&self) -> Option<&str> {
        match self {
            Self::Exact(h) => Some(h.as_str()),
            _ => None,
        }
    }

    /// Return all normalized host routing keys if every branch can be indexed in
    /// Tier 1 / Tier 2 (`Exact`, `ExactOrigin`, or `AnyOf` of those). Returns `None`
    /// if any branch requires Tier 3 fallback (`Wildcard` or `Regex`).
    #[must_use]
    pub fn exact_routing_keys(&self) -> Option<SmallVec<[LeanString; 2]>> {
        match self {
            Self::Exact(h) => Some(smallvec::smallvec![h.clone()]),
            Self::ExactOrigin { authority, .. } => Some(smallvec::smallvec![LeanString::from(
                normalize_host(authority.as_str()).as_ref()
            )]),
            Self::AnyOf(list) => {
                let mut keys: SmallVec<[LeanString; 2]> = SmallVec::new();
                for item in list {
                    let sub = item.exact_routing_keys()?;
                    for k in sub {
                        if !keys.contains(&k) {
                            keys.push(k);
                        }
                    }
                }
                (!keys.is_empty()).then_some(keys)
            }
            Self::Wildcard { .. } | Self::Regex(_) => None,
        }
    }

    /// Match against a raw host string (normalizing according to matcher mode).
    #[must_use]
    pub fn matches(&self, host: &str) -> bool {
        match self {
            Self::Exact(expected) => normalize_host(host) == expected.as_str(),
            Self::ExactOrigin { authority, .. } => {
                normalize_host_preserving_port(host) == authority.as_str()
            }
            Self::AnyOf(list) => list.iter().any(|m| m.matches(host)),
            Self::Wildcard { suffix } => {
                let norm = normalize_host(host);
                norm.len() > suffix.len() && norm.ends_with(suffix.as_str())
            }
            Self::Regex(re) => re.is_match(&normalize_host(host)),
        }
    }

    /// Match against a request's raw host/authority and optional scheme.
    #[must_use]
    #[inline]
    pub fn matches_request(&self, raw_host: Option<&str>, scheme: Option<&str>) -> bool {
        let Some(raw) = raw_host else {
            return false;
        };
        match self {
            Self::Exact(expected) => normalize_host(raw) == expected.as_str(),
            Self::ExactOrigin {
                scheme: expected_scheme,
                authority,
            } => {
                if let Some(exp_s) = expected_scheme {
                    match scheme {
                        Some(req_s) if req_s.eq_ignore_ascii_case(exp_s.as_str()) => {}
                        _ => return false,
                    }
                }
                normalize_host_preserving_port(raw) == authority.as_str()
            }
            Self::AnyOf(list) => list.iter().any(|m| m.matches_request(raw_host, scheme)),
            Self::Wildcard { suffix } => {
                let norm = normalize_host(raw);
                norm.len() > suffix.len() && norm.ends_with(suffix.as_str())
            }
            Self::Regex(re) => re.is_match(&normalize_host(raw)),
        }
    }

    /// Match against an already-normalized host string (zero allocation).
    /// Used by [`HostScope::matches_host`] for selective interception checks.
    #[must_use]
    #[inline]
    pub fn matches_normalized(&self, normalized_host: &str) -> bool {
        match self {
            Self::Exact(expected) => normalized_host == expected.as_str(),
            Self::ExactOrigin { authority, .. } => {
                normalized_host == normalize_host(authority.as_str()).as_ref()
            }
            Self::AnyOf(list) => list.iter().any(|m| m.matches_normalized(normalized_host)),
            Self::Wildcard { suffix } => {
                normalized_host.len() > suffix.len() && normalized_host.ends_with(suffix.as_str())
            }
            Self::Regex(re) => re.is_match(normalized_host),
        }
    }
}

/// Which hosts the currently loaded mocks could ever match.
///
/// Embedders such as browsers (CDP `Fetch.enable`) and selective-MITM egress
/// proxies query [`crate::engine::MockRegistry::intercept_scope`] to avoid
/// intercepting or TLS-terminating traffic for unrelated hosts.
#[derive(Debug, Clone)]
pub enum HostScope {
    /// No enabled mocks exist — nothing needs interception.
    Empty,
    /// Every enabled mock pins a host matcher — only matching hosts need
    /// interception.
    Hosts(Vec<HostMatcher>),
    /// At least one enabled mock is host-agnostic (matches any host).
    AllHosts,
}

impl HostScope {
    /// Returns true if a request to `host` could match at least one mock.
    #[must_use]
    pub fn matches_host(&self, host: &str) -> bool {
        match self {
            Self::Empty => false,
            Self::AllHosts => true,
            Self::Hosts(matchers) => {
                let normalized = normalize_host(host);
                matchers.iter().any(|m| m.matches_normalized(&normalized))
            }
        }
    }
}

/// Zero-copy borrowed HTTP request view for matching.
///
/// Prefer [`MockRequest::from_url`] for browser/proxy embedders that receive
/// a full URL (`https://api.example.com/v1/users?page=2`), avoiding String
/// allocations and keeping `host` explicit alongside `headers`.
#[derive(Debug, Clone, Copy)]
pub struct MockRequest<'a> {
    pub method: &'a Method,
    /// Optional explicit host/authority (falls back to `Host` header if `None`).
    pub host: Option<&'a str>,
    pub path: &'a str,
    pub query: Option<&'a str>,
    pub headers: &'a HeaderMap,
    pub body: Option<&'a [u8]>,
    /// Optional scheme (`http`, `https`, `ws`, `wss`).
    pub scheme: Option<&'a str>,
}

impl<'a> MockRequest<'a> {
    /// Build a [`MockRequest`] from explicit components.
    #[must_use]
    pub fn new(
        method: &'a Method,
        path: &'a str,
        query: Option<&'a str>,
        headers: &'a HeaderMap,
        body: Option<&'a [u8]>,
    ) -> Self {
        Self {
            method,
            host: None,
            path,
            query,
            headers,
            body,
            scheme: None,
        }
    }

    /// Zero-allocation constructor from a full URL or relative request target.
    #[must_use]
    pub fn from_url(
        method: &'a Method,
        url: &'a str,
        headers: &'a HeaderMap,
        body: Option<&'a [u8]>,
    ) -> Self {
        let without_fragment = url.split('#').next().unwrap_or(url);
        let (before_query, query) = match without_fragment.split_once('?') {
            Some((b, q)) => (b, (!q.is_empty()).then_some(q)),
            None => (without_fragment, None),
        };

        let (scheme, host, path) = if let Some((s, rest)) = before_query.split_once("://") {
            match rest.find('/') {
                Some(idx) => {
                    let (h, p) = rest.split_at(idx);
                    (Some(s), Some(h), p)
                }
                None => (Some(s), Some(rest), "/"),
            }
        } else {
            (None, None, before_query)
        };

        Self {
            method,
            host,
            path,
            query,
            headers,
            body,
            scheme,
        }
    }

    /// Attach an explicit host override.
    #[must_use]
    pub fn with_host(mut self, host: &'a str) -> Self {
        self.host = Some(host);
        self
    }

    /// Attach an explicit scheme (`http`, `https`, `ws`, `wss`).
    #[must_use]
    pub fn with_scheme(mut self, scheme: &'a str) -> Self {
        self.scheme = Some(scheme);
        self
    }

    /// The whole URL, or the path and the query where there is no more to know.
    #[must_use]
    pub fn url(&self) -> String {
        let mut url = match (self.scheme, self.effective_host()) {
            (Some(scheme), Some(host)) => format!("{scheme}://{host}{}", self.path),
            _ => self.path.to_string(),
        };
        if let Some(query) = self.query {
            url.push('?');
            url.push_str(query);
        }
        url
    }

    /// Effective host: explicit `host` field, falling back to the `Host` header.
    #[must_use]
    #[inline]
    pub fn effective_host(&self) -> Option<&'a str> {
        self.host.or_else(|| {
            self.headers
                .get(http::header::HOST)
                .and_then(|v| v.to_str().ok())
        })
    }
}

/// Request matching criteria.
///
/// Uses `SmallVec` with per-field inline capacities tuned to real usage data:
/// - `methods`: capacity 2 — ~95% of mocks have 1 method, ~4% have 2 (e.g. GET+POST)
/// - `url_patterns`: capacity 1 — ~99% of mocks have exactly 1 URL pattern (UrlPattern is 96 bytes,
///   so [UrlPattern; 2] would waste 96 bytes in the common case)
/// - `header_matchers`: capacity 2 — ~70% have 0, ~25% have 1, ~4% have 2
/// - `query_matchers`: capacity 2 — ~85% have 0, ~10% have 1, ~4% have 2
#[derive(Debug, Clone, Default)]
pub struct RequestMatcher {
    /// HTTP methods to match (empty = match all)
    pub methods: SmallVec<[Method; 2]>,
    /// Optional first-class host / authority matcher (multi-origin routing)
    pub host: Option<HostMatcher>,
    /// URL patterns to match (almost always exactly 1)
    pub url_patterns: SmallVec<[UrlPattern; 1]>,
    /// Header matchers
    pub header_matchers: SmallVec<[HeaderMatcher; 2]>,
    /// Query parameter matchers
    pub query_matchers: SmallVec<[QueryMatcher; 2]>,
    /// Body matcher
    pub body_matcher: Option<BodyMatcher>,
    /// GraphQL operation matcher (first-class!)
    pub graphql_matcher: Option<GraphQLMatcher>,
    /// MCP JSON-RPC matcher (first-class!)
    pub mcp_matcher: Option<McpMatcher>,
    /// AI / LLM request matcher (first-class!)
    pub ai_matcher: Option<AiMatcher>,
}

/// URL pattern matching strategies
#[derive(Debug, Clone)]
pub enum UrlPattern {
    /// Exact string match
    Exact(String),
    /// Prefix match
    Prefix(String),
    /// Suffix match
    Suffix(String),
    /// Regular expression match
    Regex(UrlRegex),
    /// Regular expression tested against the bare path AND against
    /// the whole URL of the request. Backs the RegExp predicates of MSW
    /// (`http.get(RegExp)`, `ws.link(RegExp)`), which match the full href.
    HrefRegex(UrlRegex),
    /// Glob pattern match
    Glob(GlobMatcher),
}

/// The way one would write it in a mock.
impl std::fmt::Display for UrlPattern {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Exact(text) => f.write_str(text),
            Self::Prefix(text) => write!(f, "prefix:{text}"),
            Self::Suffix(text) => write!(f, "suffix:{text}"),
            Self::Glob(glob) => f.write_str(glob.glob().glob()),
            Self::HrefRegex(regex) => write!(f, "~{regex}"),
            Self::Regex(regex) => match route_of(regex.as_str()) {
                Some(route) => f.write_str(&route),
                None => write!(f, "~{regex}"),
            },
        }
    }
}

/// `/users/:id` out of the expression it was compiled to.
fn route_of(expression: &str) -> Option<String> {
    let mut rest = expression.strip_prefix('^')?.strip_suffix('$')?;
    let mut out = String::new();
    while let Some((before, after)) = rest.split_once("(?P<") {
        let (name, after) = after.split_once(">[^/]+)")?;
        out.push_str(before);
        out.push(':');
        out.push_str(name);
        rest = after;
    }
    out.push_str(rest);
    let out = out.replace("\\.", ".").replace("\\-", "-");
    let plain = |c: char| c.is_ascii_alphanumeric() || "/:._-~@%".contains(c);
    out.chars().all(plain).then_some(out)
}

/// Regex group names must be identifiers, so positional `*` wildcards are
/// compiled as `__wcN` and mapped back to MSW's numeric params keys
/// (`"0"`, `"1"`, …) at extraction time.
pub(crate) const WILDCARD_CAPTURE_PREFIX: &str = "__wc";

/// Repeatable params (`:name+` / `:name*`) are compiled as `__rp{name}`.
/// The marker survives into the captures map so the JS-facing lanes can
/// return them as arrays (MSW splits the matched segments on `/`), while
/// the template context sees the plain name with the joined value.
pub(crate) const REPEAT_CAPTURE_PREFIX: &str = "__rp";

pub(crate) fn capture_param_key(name: &str) -> &str {
    name.strip_prefix(WILDCARD_CAPTURE_PREFIX)
        .filter(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
        .unwrap_or(name)
}

/// The param name behind a repeatable-capture key (`__rp{name}`), or
/// `None` for ordinary captures. MSW returns repeatable params as
/// `string[]` — consumers split the value on `/`.
pub fn repeat_capture_name(name: &str) -> Option<&str> {
    name.strip_prefix(REPEAT_CAPTURE_PREFIX)
        .filter(|rest| !rest.is_empty())
}

/// An MSW-shaped path param value: repeatable captures surface as the
/// matched segments (`string[]`), everything percent-decoded (MSW runs
/// `decodeURIComponent` on every captured value).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MswParamValue {
    Single(String),
    List(Vec<String>),
}

fn decode_param(value: &str) -> String {
    decode_path_part(value).into_owned()
}

/// Undo percent-encoding. Text that is not UTF-8 once decoded stays as it was
/// sent.
pub(crate) fn decode_path_part(raw: &str) -> std::borrow::Cow<'_, str> {
    urlencoding::decode(raw).unwrap_or(std::borrow::Cow::Borrowed(raw))
}

/// The same for a query, where `+` is a space as well.
pub(crate) fn decode_query_part(raw: &str) -> std::borrow::Cow<'_, str> {
    if raw.contains('+') {
        let spaced = raw.replace('+', " ");
        let decoded = decode_path_part(&spaced).into_owned();
        decoded.into()
    } else {
        decode_path_part(raw)
    }
}

/// Convert raw URL captures to MSW-shaped params for the JS lanes:
/// `__rp` marker keys become `name -> [segments]`, other keys stay
/// single-valued; all values percent-decoded.
#[allow(clippy::implicit_hasher)]
pub fn msw_params(captures: &FxHashMap<String, String>) -> Vec<(String, MswParamValue)> {
    captures
        .iter()
        .map(|(key, value)| match repeat_capture_name(key) {
            Some(name) => (
                name.to_string(),
                MswParamValue::List(value.split('/').map(decode_param).collect()),
            ),
            None => (key.clone(), MswParamValue::Single(decode_param(value))),
        })
        .collect()
}

impl UrlPattern {
    /// Check if the pattern matches the given path
    pub fn matches(&self, path: &str) -> bool {
        match self {
            UrlPattern::Exact(s) => path == s,
            UrlPattern::Prefix(s) => path.starts_with(s),
            UrlPattern::Suffix(s) => path.ends_with(s),
            UrlPattern::Regex(re) | UrlPattern::HrefRegex(re) => re.is_match(path),
            UrlPattern::Glob(g) => g.is_match(path),
        }
    }

    /// Whether the pattern is only ever tested against the path.
    ///
    /// Other patterns are tried on `path?query` as well. Captures are always
    /// read from the path, so a regex that names some and says nothing about a
    /// query describes a path: letting `[^/]+` run into the query would match
    /// `/users/a?next=/profile` for `/users/:id/profile`, with no captures.
    #[must_use]
    pub fn matches_path_only(&self) -> bool {
        match self {
            UrlPattern::Regex(re) => re.names().next().is_some() && !re.as_str().contains(r"\?"),
            _ => false,
        }
    }

    /// Check if the pattern matches a whole `path?query` request line.
    #[must_use]
    pub fn matches_line(&self, line: &str) -> bool {
        self.matches(line) && !self.matches_path_only()
    }

    /// Test an [`UrlPattern::HrefRegex`] against reconstructed hrefs.
    /// When the caller knows the connection's real scheme (the Node
    /// interceptor lane sees the full `ws://`/`wss://` URL) it passes it
    /// and only that variant is tested. On the TCP lane the scheme is
    /// unknowable server-side (plain-HTTP servers can sit behind TLS
    /// termination), so every scheme is tried.
    pub fn matches_href(
        &self,
        scheme: Option<&str>,
        host: &str,
        path: &str,
        query: Option<&str>,
    ) -> bool {
        let UrlPattern::HrefRegex(re) = self else {
            return false;
        };
        let suffix = match query {
            Some(q) => format!("{path}?{q}"),
            None => path.to_string(),
        };
        match scheme {
            Some(scheme) => re.is_match(&format!("{scheme}://{host}{suffix}")),
            None => ["ws", "wss", "http", "https"]
                .iter()
                .any(|scheme| re.is_match(&format!("{scheme}://{host}{suffix}"))),
        }
    }

    /// Extract named captures from a regex pattern match
    /// Returns None if the pattern doesn't match or doesn't have named captures
    pub fn extract_captures(&self, path: &str) -> Option<FxHashMap<String, String>> {
        match self {
            UrlPattern::Regex(re) | UrlPattern::HrefRegex(re) => {
                let captures = params_of(re.named(path)?);
                (!captures.is_empty()).then_some(captures)
            }
            // Other pattern types don't support captures
            UrlPattern::Exact(_)
            | UrlPattern::Prefix(_)
            | UrlPattern::Suffix(_)
            | UrlPattern::Glob(_) => None,
        }
    }

    /// Create an exact match pattern
    pub fn exact(s: impl Into<String>) -> Self {
        UrlPattern::Exact(s.into())
    }

    /// Create a prefix match pattern
    pub fn prefix(s: impl Into<String>) -> Self {
        UrlPattern::Prefix(s.into())
    }

    /// Create a suffix match pattern
    pub fn suffix(s: impl Into<String>) -> Self {
        UrlPattern::Suffix(s.into())
    }

    /// Create a regex match pattern
    pub fn regex(pattern: &str) -> Result<Self, regex::Error> {
        Ok(UrlPattern::Regex(UrlRegex::new(pattern)?))
    }

    /// Create a glob match pattern
    pub fn glob(pattern: &str) -> Result<Self, globset::Error> {
        let glob = Glob::new(pattern)?;
        Ok(UrlPattern::Glob(glob.compile_matcher()))
    }

    /// Compile an MSW-style path pattern with `:param` placeholders to a regex.
    ///
    /// Converts patterns like `/users/:id/posts/:postId` into
    /// `^/users/(?P<id>[^/]+)/posts/(?P<postId>[^/]+)$` with named captures.
    ///
    /// Supports:
    /// - `:param` — named path parameter (matches one segment)
    /// - `:param+` / `:param*` — repeatable parameter (one-or-more /
    ///   zero-or-more segments, path-to-regexp modifiers); captured as
    ///   `__rp{param}` so the JS lanes return the segments as `string[]`
    /// - `*` as a full segment — greedy wildcard (crosses `/`, like
    ///   path-to-regexp); captured positionally as params `"0"`, `"1"`, …
    /// - Literal segments — escaped for regex safety
    ///
    /// # Examples
    /// ```
    /// # use ferrimock::types::UrlPattern;
    /// let pattern = UrlPattern::path_pattern("/users/:id").unwrap();
    /// assert!(pattern.matches("/users/123"));
    /// assert!(!pattern.matches("/users/123/extra"));
    ///
    /// let repeat = UrlPattern::path_pattern("/files/:path+").unwrap();
    /// assert!(repeat.matches("/files/a/b/c"));
    /// assert!(!repeat.matches("/files"));
    ///
    /// let optional = UrlPattern::path_pattern("/files/:path*").unwrap();
    /// assert!(optional.matches("/files/a/b"));
    /// assert!(optional.matches("/files"));
    /// ```
    pub fn path_pattern(pattern: &str) -> Result<Self, regex::Error> {
        use std::fmt::Write;

        let mut wildcard_index = 0usize;
        let mut regex_str = String::from("^");
        for (index, segment) in pattern.split('/').enumerate() {
            let sep = if index == 0 { "" } else { "/" };
            if let Some(param) = segment.strip_prefix(':') {
                if let Some(name) = param.strip_suffix('+') {
                    let _ = write!(regex_str, "{sep}(?P<{REPEAT_CAPTURE_PREFIX}{name}>.+)");
                } else if let Some(name) = param.strip_suffix('*') {
                    // Zero segments must also match the path without the
                    // separator, so the group swallows its own slash.
                    let _ = write!(regex_str, "(?:{sep}(?P<{REPEAT_CAPTURE_PREFIX}{name}>.*))?");
                } else {
                    let _ = write!(regex_str, "{sep}(?P<{param}>[^/]+)");
                }
            } else if segment == "*" {
                let _ = write!(
                    regex_str,
                    "{sep}(?P<{WILDCARD_CAPTURE_PREFIX}{wildcard_index}>.*)"
                );
                wildcard_index += 1;
            } else {
                regex_str.push_str(sep);
                regex_str.push_str(&regex::escape(segment));
            }
        }
        regex_str.push('$');

        UrlPattern::regex(&regex_str)
    }

    /// Split an absolute-URL predicate (`https://api.example.com/users/:id`)
    /// into its host (`api.example.com`, including any port) and path
    /// (`/users/:id`). Returns None for path-only predicates. Matching is
    /// scheme-agnostic: the host becomes a Host-header matcher and the path
    /// goes through [`UrlPattern::path_pattern`].
    pub fn split_absolute_url(pattern: &str) -> Option<(&str, &str)> {
        let rest = pattern
            .strip_prefix("https://")
            .or_else(|| pattern.strip_prefix("http://"))?;
        match rest.find('/') {
            Some(idx) => Some(rest.split_at(idx)),
            None => Some((rest, "/")),
        }
    }
}

/// Header matching criteria
#[derive(Debug, Clone)]
pub struct HeaderMatcher {
    /// Header name to match
    pub name: HeaderName,
    /// Expected value (can be a regex pattern)
    pub pattern: HeaderMatchPattern,
}

impl HeaderMatcher {
    /// Create a new header matcher with exact value match
    pub fn exact(name: HeaderName, value: impl Into<String>) -> Self {
        Self {
            name,
            pattern: HeaderMatchPattern::Exact(value.into()),
        }
    }

    /// Create a new header matcher with regex pattern
    pub fn regex(name: HeaderName, pattern: &str) -> Result<Self, regex::Error> {
        Ok(Self {
            name,
            pattern: HeaderMatchPattern::Regex(Regex::new(pattern)?),
        })
    }

    /// Create a matcher that checks for header presence
    pub fn present(name: HeaderName) -> Self {
        Self {
            name,
            pattern: HeaderMatchPattern::Present,
        }
    }

    /// Create a matcher that checks for header absence
    pub fn absent(name: HeaderName) -> Self {
        Self {
            name,
            pattern: HeaderMatchPattern::Absent,
        }
    }

    /// Check if the matcher matches the given headers
    pub fn matches(&self, headers: &HeaderMap) -> bool {
        match &self.pattern {
            HeaderMatchPattern::Exact(expected) => headers
                .get(&self.name)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v == expected),
            HeaderMatchPattern::Regex(re) => headers
                .get(&self.name)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| re.is_match(v)),
            HeaderMatchPattern::Present => headers.contains_key(&self.name),
            HeaderMatchPattern::Absent => !headers.contains_key(&self.name),
        }
    }
}

/// Header matching pattern
#[derive(Debug, Clone)]
pub enum HeaderMatchPattern {
    /// Exact value match
    Exact(String),
    /// Regex pattern match
    Regex(Regex),
    /// Header must be present
    Present,
    /// Header must be absent
    Absent,
}

/// Query parameter matching criteria
#[derive(Debug, Clone)]
pub struct QueryMatcher {
    /// Query parameter name to match
    pub name: String,
    /// Expected value pattern
    pub pattern: QueryMatchPattern,
}

impl QueryMatcher {
    /// Create a new query matcher with exact value match
    pub fn exact(name: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            pattern: QueryMatchPattern::Exact(value.into()),
        }
    }

    /// Create a new query matcher with regex pattern
    pub fn regex(name: impl Into<String>, pattern: &str) -> Result<Self, regex::Error> {
        Ok(Self {
            name: name.into(),
            pattern: QueryMatchPattern::Regex(Regex::new(pattern)?),
        })
    }

    /// Create a matcher that checks for query parameter presence
    pub fn present(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            pattern: QueryMatchPattern::Present,
        }
    }

    /// Create a matcher that checks for query parameter absence
    pub fn absent(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            pattern: QueryMatchPattern::Absent,
        }
    }

    /// Check if the matcher matches the given query string
    pub fn matches(&self, query: Option<&str>) -> bool {
        // Parse query parameters with URL decoding
        let query_params = Self::parse_query(query);
        self.matches_parsed(&query_params)
    }

    /// Check if the matcher matches pre-parsed query parameters
    /// Use this method when you have multiple matchers to check against the same query string
    /// to avoid re-parsing the query string for each matcher
    #[inline]
    pub fn matches_parsed(&self, query_params: &FxHashMap<String, String>) -> bool {
        match &self.pattern {
            QueryMatchPattern::Exact(expected) => {
                query_params.get(&self.name).is_some_and(|v| v == expected)
            }
            QueryMatchPattern::Regex(re) => {
                query_params.get(&self.name).is_some_and(|v| re.is_match(v))
            }
            QueryMatchPattern::Present => query_params.contains_key(&self.name),
            QueryMatchPattern::Absent => !query_params.contains_key(&self.name),
        }
    }

    /// Parse a query string into a hashmap
    /// Returns an empty map if query is None or empty
    pub fn parse_query(query: Option<&str>) -> FxHashMap<String, String> {
        if let Some(q) = query {
            let mut params = FxHashMap::default();
            for pair in q.split('&') {
                if let Some((key, value)) = pair.split_once('=') {
                    params.insert(
                        decode_query_part(key).into_owned(),
                        decode_query_part(value).into_owned(),
                    );
                }
            }
            params
        } else {
            FxHashMap::default()
        }
    }
}

/// Query parameter matching pattern
#[derive(Debug, Clone)]
pub enum QueryMatchPattern {
    /// Exact value match
    Exact(String),
    /// Regex pattern match
    Regex(Regex),
    /// Parameter must be present (any value)
    Present,
    /// Parameter must be absent
    Absent,
}

/// Body matching strategies
#[derive(Debug, Clone)]
pub enum BodyMatcher {
    /// Body contains substring
    Contains(String),
    /// Body matches regex
    Regex(Regex),
    /// JSON body matches using JSONPath
    JsonPath {
        path: String,
        value: serde_json::Value,
    },
    /// Exact JSON match
    JsonEquals(serde_json::Value),
    /// Fields and files of a form
    Form(crate::uploads::FormMatcher),
    /// Logical AND of multiple body predicates (every sub-matcher must match).
    All(Vec<BodyMatcher>),
}

/// Deterministic latency distribution for chaos & resilience modeling.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LatencyModel {
    /// Fixed deterministic delay.
    Fixed(Duration),
    /// Uniform delay in `[min, max]`.
    Uniform { min: Duration, max: Duration },
    /// Normal (Gaussian) delay `N(mean, stddev^2)` clamped to `[0, max]`.
    Normal {
        mean: Duration,
        stddev: Duration,
        max: Option<Duration>,
    },
    /// Log-normal delay with target mean `mean` and standard deviation `stddev`,
    /// clamped to `[0, max]` if `max` is provided.
    LogNormal {
        mean: Duration,
        stddev: Duration,
        max: Option<Duration>,
    },
}

/// Strategy for deterministic response body corruption.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum CorruptMode {
    /// Deterministically corrupt the payload into invalid JSON.
    InvalidJson,
    /// Deterministically XOR-flip the specified number of bytes in the payload.
    FlipBytes(usize),
}

/// Declarative transport & payload fault kinds for deterministic chaos injection.
#[derive(Debug, Clone, PartialEq)]
pub enum FaultKind {
    /// Drop the TCP connection before sending response headers.
    TcpReset,
    /// Short-circuit with a deterministic HTTP error status chosen from `codes`.
    Status {
        codes: Vec<u16>,
        headers: FxHashMap<String, String>,
        body: Option<String>,
    },
    /// Emit only a prefix of the response body, optionally aborting the stream mid-body.
    TruncateBody {
        after_bytes: Option<usize>,
        ratio: Option<f64>,
        reset_after: bool,
    },
    /// Deterministically corrupt the response body.
    CorruptBody { mode: CorruptMode },
    /// Stream the response body paced asynchronously to `bytes_per_sec`.
    Throttle { bytes_per_sec: u64 },
    /// Sleep `duration` before sending response headers.
    Stall { duration: Duration },
    /// Abort an SSE stream cleanly after `after_events` events, optionally emitting an error event.
    SseAbort {
        after_events: usize,
        error_payload: Option<String>,
    },
}

impl FaultKind {
    /// Stable snake_case label emitted in the `X-Ferrimock-Chaos: <kind>;seq=<n>` header.
    #[must_use]
    pub const fn label(&self) -> &'static str {
        match self {
            Self::TcpReset => "tcp_reset",
            Self::Status { .. } => "status",
            Self::TruncateBody { .. } => "truncate_body",
            Self::CorruptBody { .. } => "corrupt_body",
            Self::Throttle { .. } => "throttle",
            Self::Stall { .. } => "stall",
            Self::SseAbort { .. } => "sse_abort",
        }
    }
}

/// A single probabilistic fault rule evaluated deterministically against a seeded PRNG.
#[derive(Debug, Clone, PartialEq)]
pub struct FaultRule {
    /// Trigger probability in `0.0..=1.0` evaluated against a uniform draw in `[0.0, 1.0)`.
    pub rate: f64,
    /// Fault behavior when triggered.
    pub kind: FaultKind,
}

/// Deterministic seeded chaos & fault-injection profile.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ChaosProfile {
    /// Seed for the wait-free per-hit `SplitMix64` stream.
    pub seed: u64,
    /// Optional latency distribution applied before sending response headers.
    pub latency: Option<LatencyModel>,
    /// Ordered list of fault rules evaluated sequentially (first matching rule fires).
    pub faults: Vec<FaultRule>,
}

impl ChaosProfile {
    /// Returns `true` when this profile configures neither latency nor any fault rules.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.latency.is_none() && self.faults.is_empty()
    }
}

impl BodyMatcher {
    /// Create a contains matcher
    pub fn contains(s: impl Into<String>) -> Self {
        BodyMatcher::Contains(s.into())
    }

    /// Create a regex matcher
    pub fn regex(pattern: &str) -> Result<Self, regex::Error> {
        Ok(BodyMatcher::Regex(Regex::new(pattern)?))
    }

    /// Create a JSON path matcher
    pub fn json_path(path: impl Into<String>, value: serde_json::Value) -> Self {
        BodyMatcher::JsonPath {
            path: path.into(),
            value,
        }
    }

    /// Create a JSON equals matcher
    pub fn json_equals(value: serde_json::Value) -> Self {
        BodyMatcher::JsonEquals(value)
    }

    /// Create a logical-AND composite body matcher.
    pub fn all(matchers: Vec<BodyMatcher>) -> Self {
        BodyMatcher::All(matchers)
    }

    /// Returns true if this matcher (or any nested sub-matcher) requires a parsed JSON body.
    #[must_use]
    pub fn needs_json(&self) -> bool {
        match self {
            BodyMatcher::JsonPath { .. } | BodyMatcher::JsonEquals(_) => true,
            BodyMatcher::Contains(_) | BodyMatcher::Regex(_) | BodyMatcher::Form(_) => false,
            BodyMatcher::All(items) => items.iter().any(Self::needs_json),
        }
    }

    /// Check if the matcher matches the given body.
    ///
    /// `parsed_json` is an optional request-body JSON parsed once per request and
    /// shared across all matchers; JSON matchers reuse it instead of re-parsing.
    /// Pass `None` to have JSON matchers parse the body themselves.
    pub fn matches(&self, body: &[u8], parsed_json: Option<&serde_json::Value>) -> bool {
        match self {
            BodyMatcher::Contains(substr) => {
                if let Ok(body_str) = std::str::from_utf8(body) {
                    body_str.contains(substr)
                } else {
                    false
                }
            }
            BodyMatcher::Regex(re) => {
                if let Ok(body_str) = std::str::from_utf8(body) {
                    re.is_match(body_str)
                } else {
                    false
                }
            }
            BodyMatcher::JsonPath { path, value } => Self::with_json(body, parsed_json, |json| {
                Self::json_path_match(json, path, value)
            }),
            BodyMatcher::JsonEquals(expected) => {
                Self::with_json(body, parsed_json, |json| json == expected)
            }
            BodyMatcher::Form(form) => form.matches(body),
            BodyMatcher::All(matchers) => matchers.iter().all(|m| m.matches(body, parsed_json)),
        }
    }

    /// Resolve request-body JSON: use the shared pre-parsed value when present,
    /// otherwise parse from bytes. Returns false if no valid JSON is available.
    #[inline]
    fn with_json<F: FnOnce(&serde_json::Value) -> bool>(
        body: &[u8],
        parsed_json: Option<&serde_json::Value>,
        f: F,
    ) -> bool {
        match parsed_json {
            Some(json) => f(json),
            None => serde_json::from_slice::<serde_json::Value>(body).is_ok_and(|json| f(&json)),
        }
    }

    /// JSONPath matching with array index support
    ///
    /// Supports:
    /// - Object access: `$.user.name` or `user.name`
    /// - Array indexing: `$.users[0].name`
    /// - Nested arrays: `$.data.items[1].subitems[0].id`
    /// - Mixed: `$.response.users[2].addresses[0].city`
    fn json_path_match(json: &serde_json::Value, path: &str, expected: &serde_json::Value) -> bool {
        json_path_lookup(json, path).is_some_and(|found| found == expected)
    }

    /// Parse JSONPath segments handling both object keys and array indices
    ///
    /// Examples:
    /// - `"user.name"` -> `[Key("user"), Key("name")]`
    /// - `"users[0].name"` -> `[Key("users"), Index(0), Key("name")]`
    /// - `"data[1][2].value"` -> `[Key("data"), Index(1), Index(2), Key("value")]`
    #[cfg(test)]
    pub(crate) fn parse_jsonpath_segments(path: &str) -> Vec<PathSegment> {
        let mut segments = Vec::new();
        let mut current_key = String::new();
        let mut chars = path.chars();

        while let Some(ch) = chars.next() {
            match ch {
                '.' => {
                    // Dot separator - finish current key if any
                    if !current_key.is_empty() {
                        segments.push(PathSegment::Key(current_key.clone()));
                        current_key.clear();
                    }
                }
                '[' => {
                    // Array index start - finish current key if any
                    if !current_key.is_empty() {
                        segments.push(PathSegment::Key(current_key.clone()));
                        current_key.clear();
                    }

                    // Parse array index
                    let mut index_str = String::new();
                    for next_ch in chars.by_ref() {
                        if next_ch == ']' {
                            break;
                        }
                        index_str.push(next_ch);
                    }

                    // Parse index as number
                    if let Ok(index) = index_str.parse::<usize>() {
                        segments.push(PathSegment::Index(index));
                    }
                    // If parsing fails, we just skip this segment
                }
                _ => {
                    // Regular character - add to current key
                    current_key.push(ch);
                }
            }
        }

        // Add final key if any
        if !current_key.is_empty() {
            segments.push(PathSegment::Key(current_key));
        }

        segments
    }
}

/// Path segment for JSONPath traversal
#[cfg(test)]
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum PathSegment {
    /// Object key access
    Key(String),
    /// Array index access
    Index(usize),
}

/// Resolve a simple JSONPath (`$.a.b[0].c`) against a JSON value without
/// allocating intermediate `Vec<PathSegment>` or key `String`s.
///
/// Shared by body matchers and WebSocket message rules.
pub fn json_path_lookup<'a>(
    json: &'a serde_json::Value,
    path: &str,
) -> Option<&'a serde_json::Value> {
    let path = path.strip_prefix("$.").unwrap_or(path);
    let mut rest = path.strip_prefix('$').unwrap_or(path);
    let mut current = json;

    while !rest.is_empty() {
        if let Some(after_dot) = rest.strip_prefix('.') {
            rest = after_dot;
            continue;
        }
        if let Some(after_bracket) = rest.strip_prefix('[') {
            let (idx_str, tail) = match after_bracket.split_once(']') {
                Some((idx, t)) => (idx, t),
                None => (after_bracket, ""),
            };
            if let Ok(idx) = idx_str.parse::<usize>() {
                current = current.as_array()?.get(idx)?;
            }
            rest = tail;
            continue;
        }
        let end = rest.find(['.', '[']).unwrap_or(rest.len());
        let key = rest.get(..end)?;
        if !key.is_empty() {
            current = current.get(key)?;
        }
        rest = rest.get(end..).unwrap_or("");
    }
    Some(current)
}

/// GraphQL operation matcher
#[derive(Debug, Clone, Default)]
pub struct GraphQLMatcher {
    /// Operation name (e.g., "GetUser")
    pub operation_name: Option<String>,
    /// Operation name as a regex (MSW accepts RegExp operation predicates)
    pub operation_name_regex: Option<Regex>,
    /// Operation type (query, mutation, subscription)
    pub operation_type: Option<GraphQLOperationType>,
    /// Match any operation (wildcard)
    pub match_any: bool,
    /// Variable constraints (e.g., id = "123", input.role = "admin")
    pub variable_matchers: FxHashMap<String, serde_json::Value>,
    /// Introspection matcher
    pub introspection_matcher: Option<IntrospectionMatcher>,
}

/// GraphQL operation type
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GraphQLOperationType {
    Query,
    Mutation,
    Subscription,
}

/// Introspection query matcher
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IntrospectionMatcher {
    /// Match any introspection query (__schema, __type, __typename)
    Any,
    /// Match only __schema queries (full schema introspection)
    Schema,
    /// Match only __type queries (specific type introspection)
    Type,
    /// Match only __typename queries (typename resolution)
    TypeName,
}

/// Response generation mode
#[derive(Debug, Clone, Default)]
pub enum ResponseMode {
    /// Static response (default)
    #[default]
    Static,
    /// Template-based response
    Template,
    /// Patch an upstream response
    Patch { operations: Vec<PatchOperation> },
}

/// JSON patch operations
#[derive(Debug, Clone)]
pub enum PatchOperation {
    /// RFC 6902 JSON Patch
    JsonPatch(json_patch::Patch),
    /// JSONPath-style patch
    JsonPath {
        path: String,
        value: serde_json::Value,
    },
    /// Regex replace in body
    RegexReplace {
        pattern: regex::Regex,
        replacement: String,
    },
    /// Add header
    HeaderAdd { name: String, value: String },
    /// Remove header
    HeaderRemove { name: String },
}

impl PatchOperation {}

/// Request modification operations (applied before forwarding to upstream)
#[derive(Debug, Clone)]
pub enum RequestPatch {
    /// Add or replace a request header
    HeaderAdd { name: String, value: String },
    /// Remove a request header
    HeaderRemove { name: String },
    /// Add or replace a query parameter
    QueryAdd { name: String, value: String },
    /// Remove a query parameter
    QueryRemove { name: String },
    /// JSONPath-style body patch
    JsonPath {
        path: String,
        value: serde_json::Value,
    },
    /// RFC 6902 JSON Patch for body
    JsonPatch(json_patch::Patch),
    /// Regex replacement in body
    RegexReplace {
        pattern: regex::Regex,
        replacement: String,
    },
}

/// Optional overrides for upstream request behavior
#[derive(Debug, Clone, Default)]
pub struct UpstreamOptions {
    /// Custom timeout for this specific upstream request
    pub timeout: Option<std::time::Duration>,
    /// Override the upstream host/URL (e.g., forward to staging)
    pub forward_to: Option<String>,
}

/// Resolved request transforms (parsed from config, ready for engine use)
#[derive(Debug, Clone)]
pub struct ResolvedRequestTransforms {
    /// Request patch operations (headers, query, body)
    pub patches: Vec<RequestPatch>,
    /// Delay before forwarding to upstream
    pub pre_delay: Option<std::time::Duration>,
    /// Upstream request options (timeout, forward_to)
    pub upstream_options: UpstreamOptions,
    /// Rewrite path template string (rendered at match time with RequestContext)
    pub rewrite_path: Option<String>,
}

/// Dynamic response metadata that can be returned by scripts/templates
/// This allows runtime control of status codes and headers
#[derive(Debug, Clone, Default)]
pub struct DynamicResponse {
    /// HTTP status code (overrides mock definition if present)
    pub status: Option<StatusCode>,
    /// Custom status text. HTTP/2 dropped reason phrases, so this never
    /// reaches the wire on the standalone server; the Node interceptor
    /// applies it when reconstructing the JS `Response`.
    pub status_text: Option<String>,
    /// Additional response headers (merged with mock definition headers)
    pub headers: Option<FxHashMap<String, String>>,
    /// Response body bytes
    pub body: bytes::Bytes,
    /// The body instead of `body`, where it comes in pieces
    pub stream: Option<BodyStream>,
}

impl DynamicResponse {
    /// With all of its body in `body`, for a host that has nothing to stream with.
    pub async fn whole(mut self) -> std::io::Result<Self> {
        if let Some(stream) = self.stream.take() {
            self.body = stream.read().await?;
        }
        Ok(self)
    }

    /// Create a new dynamic response with just a body (uses mock defaults for status/headers)
    pub fn body_only(body: bytes::Bytes) -> Self {
        Self {
            body,
            ..Self::default()
        }
    }

    /// A response that signals MSW-style fall-through: the caller should
    /// retry matching with this mock excluded.
    pub fn fallthrough() -> Self {
        let mut headers = FxHashMap::default();
        headers.insert(FALLTHROUGH_HEADER.to_string(), "1".to_string());
        Self {
            headers: Some(headers),
            ..Self::default()
        }
    }

    /// Whether this response carries the fall-through marker.
    pub fn is_fallthrough(&self) -> bool {
        self.marks(FALLTHROUGH_HEADER)
    }

    /// Whether this response carries the passthrough marker.
    pub fn is_passthrough(&self) -> bool {
        self.marks(PASSTHROUGH_HEADER)
    }

    /// Whether this response carries the network-error marker.
    pub fn is_network_error(&self) -> bool {
        self.marks(NETWORK_ERROR_HEADER)
    }

    fn marks(&self, marker: &str) -> bool {
        self.headers
            .as_ref()
            .is_some_and(|h| h.get(marker).is_some_and(|v| v == "1"))
    }

    /// Append these headers to `builder`, after the mock definition's own.
    ///
    /// Several Set-Cookie values arrive newline-joined, since the map holds one
    /// value per name, and each goes out as its own header. A name or value that
    /// is not a valid header is dropped with a warning rather than failing the
    /// whole response.
    pub fn append_headers(&self, mut builder: http::response::Builder) -> http::response::Builder {
        if let Some(map) = builder.headers_mut() {
            self.append_to_header_map(map);
        }
        builder
    }

    /// Append dynamic response headers directly into an existing [`HeaderMap`],
    /// splitting newline-joined `set-cookie` values into separate headers.
    pub fn append_to_header_map(&self, map: &mut HeaderMap) {
        let Some(headers) = &self.headers else {
            return;
        };
        for (key, value) in headers {
            let Ok(name) = HeaderName::from_bytes(key.as_bytes()) else {
                tracing::warn!(header = %key, "dropping a response header with an invalid name");
                continue;
            };
            let values: SmallVec<[&str; 2]> = if name == http::header::SET_COOKIE {
                value
                    .split('\n')
                    .filter(|cookie| !cookie.is_empty())
                    .collect()
            } else {
                smallvec::smallvec![value.as_str()]
            };
            for value in values {
                match HeaderValue::from_str(value) {
                    Ok(value) => {
                        map.append(name.clone(), value);
                    }
                    Err(_) => {
                        tracing::warn!(header = %key, "dropping a response header with an invalid value");
                    }
                }
            }
        }
    }

    /// Parse a JSON value into a DynamicResponse
    ///
    /// This is the unified parsing logic used by both templates and scripts.
    /// It checks for structured response format: { status?, headers?, body }
    /// - If the response has status/headers/body fields, parse them
    /// - If not, use the entire JSON as the body
    pub fn from_json(json: &serde_json::Value) -> Result<Self, crate::FerrimockError> {
        if let Some(obj) = json.as_object()
            && is_response_envelope(obj)
        {
            let status = obj
                .get("status")
                .and_then(serde_json::Value::as_u64)
                .and_then(|code| u16::try_from(code).ok())
                .and_then(|code| StatusCode::from_u16(code).ok());

            let headers = obj
                .get("headers")
                .and_then(|v| v.as_object())
                .map(|header_obj| {
                    header_obj
                        .iter()
                        .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                        .collect::<FxHashMap<String, String>>()
                });

            // Use "body" field if present, otherwise use the whole result
            let body_value = obj.get("body").unwrap_or(json);

            let body_str = serde_json::to_string(body_value)?;
            let body_bytes = bytes::Bytes::from(body_str);

            return Ok(DynamicResponse {
                status,
                headers,
                body: body_bytes,
                ..Self::default()
            });
        }

        // Not a structured response - just return body
        let body_str = serde_json::to_string(json)?;
        Ok(DynamicResponse::body_only(bytes::Bytes::from(body_str)))
    }

    /// Parse a rendered string (potentially JSON) into a DynamicResponse.
    ///
    /// Performs a zero-allocation streaming prefix/key check first so normal JSON
    /// payloads (even those containing `"status"` or `"body"` alongside other
    /// keys like `{"id": 1, "status": "ok"}`) pay zero full-JSON parse cost.
    /// Only genuine response envelopes (objects whose top-level keys are solely
    /// a subset of `status`, `headers`, `body`) are deserialized.
    pub fn from_rendered_string(rendered: String) -> Self {
        // Trim before the shape check: a template whose `{% if %}` blocks leave
        // a leading newline still renders a structured response, and silently
        // serving it as a plain body would drop the status and headers.
        let trimmed = rendered.trim();

        if looks_like_response_envelope(trimmed)
            && let Ok(json_value) = serde_json::from_str::<serde_json::Value>(trimmed)
            && let Ok(dynamic_response) = Self::from_json(&json_value)
        {
            return dynamic_response;
        }

        // Not a structured response envelope — return original string directly
        Self::body_only(bytes::Bytes::from(rendered))
    }
}

/// Keys that make a rendered JSON object a response envelope rather than a body.
const ENVELOPE_KEYS: [&str; 3] = ["status", "headers", "body"];

struct EnvelopeKeyCheck(bool);

impl<'de> serde::Deserialize<'de> for EnvelopeKeyCheck {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct Visitor;
        impl serde::de::Visitor<'_> for Visitor {
            type Value = EnvelopeKeyCheck;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a JSON object key")
            }
            fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Self::Value, E> {
                Ok(EnvelopeKeyCheck(ENVELOPE_KEYS.contains(&v)))
            }
        }
        deserializer.deserialize_str(Visitor)
    }
}

struct EnvelopeProbe;

impl<'de> serde::de::Visitor<'de> for EnvelopeProbe {
    type Value = bool;
    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a JSON object")
    }
    fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<bool, A::Error> {
        let mut count = 0usize;
        while let Some(EnvelopeKeyCheck(allowed)) = map.next_key::<EnvelopeKeyCheck>()? {
            if !allowed {
                return Ok(false);
            }
            count += 1;
            let _ = map.next_value::<serde::de::IgnoredAny>()?;
        }
        Ok(count > 0)
    }
}

/// Zero-allocation streaming check for whether `raw` is a JSON response envelope
/// (a non-empty JSON object whose top-level keys are solely drawn from
/// `["status", "headers", "body"]`).
///
/// Rejects in O(1) on the first non-envelope key without allocating a
/// `serde_json::Value` or parsing the rest of the payload.
#[doc(hidden)]
pub fn looks_like_response_envelope(raw: &str) -> bool {
    let trimmed = raw.trim();
    if !trimmed.starts_with('{') || !trimmed.ends_with('}') {
        return false;
    }

    // Fast O(1) first-key prefix scan: skip `{` and ASCII whitespace.
    let bytes = trimmed.as_bytes();
    let mut i = 1usize;
    while bytes.get(i).is_some_and(u8::is_ascii_whitespace) {
        i += 1;
    }
    if bytes.get(i) != Some(&b'"') {
        return false;
    }
    let key_start = i + 1;
    // Scan unescaped ASCII key fast; if we hit `\` fall through to the streaming visitor.
    let mut j = key_start;
    let mut has_escape = false;
    while let Some(&b) = bytes.get(j) {
        if b == b'"' {
            break;
        }
        if b == b'\\' {
            has_escape = true;
            break;
        }
        j += 1;
    }
    if !has_escape {
        let Some(first_key) = trimmed.get(key_start..j) else {
            return false;
        };
        if !ENVELOPE_KEYS.contains(&first_key) {
            return false;
        }
    }

    // Zero-alloc streaming top-level key probe: skips values via IgnoredAny and
    // bails immediately on the first unknown top-level key.
    let mut de = serde_json::Deserializer::from_str(trimmed);
    matches!(
        serde::Deserializer::deserialize_map(&mut de, EnvelopeProbe),
        Ok(true)
    ) && de.end().is_ok()
}

/// Whether a rendered JSON object describes the response itself rather than
/// being the response.
///
/// Merely *containing* a `status` key is not enough: real payloads carry one.
/// An error body shaped like `{"type":"error","status":404,"code":"not_found"}`
/// is entirely ordinary, and reading it as an envelope hijacks the mock's status
/// code and can swallow the body. An envelope is an object built solely out of
/// the envelope keys, so a payload that happens to have a `status` field
/// alongside its own data stays a payload.
fn is_response_envelope(obj: &serde_json::Map<String, serde_json::Value>) -> bool {
    !obj.is_empty() && obj.keys().all(|key| ENVELOPE_KEYS.contains(&key.as_str()))
}

/// Response generation configuration
#[derive(Debug, Clone)]
pub struct ResponseGenerator {
    /// HTTP status code (default, can be overridden by scripts/templates)
    pub status: StatusCode,
    /// Response headers (default, can be extended/overridden by scripts/templates)
    pub headers: FxHashMap<String, String>,
    /// Response body source
    pub body: BodySource,
    /// Optional delay before responding
    pub delay: Option<Duration>,
    /// Response generation mode
    pub mode: ResponseMode,
    /// Whether the template may produce a structured response (`{ "status": ..., "headers": ..., "body": ... }`).
    /// When false, the rendered output is used directly as the body (skips JSON parse).
    pub structured_response: bool,
    /// Whether the template body references request headers (computed at load time).
    /// When false, the per-request context skips building the header map.
    pub context_uses_headers: bool,
    /// Whether the template body references the request body (computed at load time).
    /// When false, the per-request context skips the body string + JSON parse.
    pub context_uses_body: bool,
}

impl ResponseGenerator {
    /// Create a new response generator with the given status and body
    pub fn new(status: StatusCode, body: BodySource) -> Self {
        let structured_response = body.may_produce_structured_response();
        let needs = body.context_needs();
        let (context_uses_headers, context_uses_body) = (needs.headers, needs.body);
        Self {
            status,
            headers: FxHashMap::default(),
            body,
            delay: None,
            mode: ResponseMode::default(),
            structured_response,
            context_uses_headers,
            context_uses_body,
        }
    }

    /// Add a header to the response
    #[must_use]
    pub fn with_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.insert(name.into(), value.into());
        self
    }

    /// Set the response delay
    #[must_use]
    pub fn with_delay(mut self, delay: Duration) -> Self {
        self.delay = Some(delay);
        self
    }

    /// Set the response mode
    #[must_use]
    pub fn with_mode(mut self, mode: ResponseMode) -> Self {
        self.mode = mode;
        self
    }

    /// Replace the body source and recalculate the structured response flag
    pub fn set_body(&mut self, body: BodySource) {
        self.structured_response = body.may_produce_structured_response();
        let needs = body.context_needs();
        self.context_uses_headers = needs.headers;
        self.context_uses_body = needs.body;
        self.body = body;
    }

    /// Generate the response body for non-template sources only
    ///
    /// Note: Template rendering is not available here. Use the engine's
    /// `ResponseGeneratorExt` for template support.
    pub async fn generate_static(&self) -> Result<bytes::Bytes, crate::FerrimockError> {
        // Apply delay if configured
        if let Some(delay) = self.delay {
            crate::task::sleep(delay).await;
        }

        match &self.body {
            BodySource::Inline(cached_bytes) => {
                // Zero-copy inline content via Bytes (internally ref-counted)
                Ok(cached_bytes.clone())
            }
            BodySource::File(path) => {
                let content = crate::fs::read(path).await?;
                Ok(bytes::Bytes::from(content))
            }
            BodySource::FileCached(file) => Ok(file.bytes.clone()),
            BodySource::Folder(folder) => Err(crate::mp_err!(
                "which file of {} it is depends on the request",
                folder.root.display()
            )),
            BodySource::Template { .. } => Err(crate::mp_err!(
                "Template rendering not available here. Use the engine's ResponseGeneratorExt."
            )),
            BodySource::Handler { .. } | BodySource::ForeignHandler(_) => Err(crate::mp_err!(
                "Handler-based responses require generate_dynamic(). Use the engine's ResponseGeneratorExt."
            )),
        }
    }

    /// Build header map from the configured headers
    pub fn build_headers(&self) -> Result<HeaderMap, crate::FerrimockError> {
        let mut header_map = HeaderMap::new();
        for (name, value) in &self.headers {
            let header_name = HeaderName::try_from(name.as_str())?;
            let header_value = HeaderValue::try_from(value.as_str())?;
            header_map.insert(header_name, header_value);
        }
        Ok(header_map)
    }
}

/// Which request-context fields a response body reads.
///
/// Bodies that read nothing let the matching lanes skip marshalling entirely,
/// so a handler that only needs the URL costs no more than a static one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContextNeeds {
    pub headers: bool,
    pub body: bool,
}

impl ContextNeeds {
    pub const ALL: Self = Self {
        headers: true,
        body: true,
    };
    pub const NONE: Self = Self {
        headers: false,
        body: false,
    };

    #[must_use]
    pub const fn headers_only() -> Self {
        Self {
            headers: true,
            body: false,
        }
    }

    #[must_use]
    pub const fn body_only() -> Self {
        Self {
            headers: false,
            body: true,
        }
    }
}

/// Source for response body content
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BodySource {
    /// Inline string content - uses `Bytes` directly for zero-copy cloning
    #[serde(
        serialize_with = "serialize_inline",
        deserialize_with = "deserialize_inline"
    )]
    Inline(bytes::Bytes),
    /// A file that is read when somebody asks for it
    File(PathBuf),
    /// A file that is in memory already
    #[serde(skip)]
    FileCached(std::sync::Arc<crate::files::StoredFile>),
    /// Every file in a folder, by the path that is asked for
    Folder(crate::files::Folder),
    /// Template string with pre-computed hash for cache lookup
    Template {
        source: String,
        /// Pre-computed FxHash of the template source (avoids re-hashing on every render)
        #[serde(skip)]
        hash: u64,
    },
    /// Response produced by a Rust closure, resolved in Rust on every lane.
    ///
    /// Receives a [`RequestContext`] built to `needs` and returns a
    /// [`DynamicResponse`]. Only created programmatically, never from config files.
    #[serde(skip)]
    Handler {
        handler: HandlerFn,
        needs: ContextNeeds,
    },
    /// Response produced by a host-language function (the JS resolvers behind
    /// `http.get(path, fn)`).
    ///
    /// The closure works on every lane, but a host that registered a faster
    /// direct call path keys on this variant to take it: the NAPI interceptor
    /// resolves these through its `FunctionRef` map rather than the closure.
    /// Its needs are opaque, so it always gets the full context.
    #[serde(skip)]
    ForeignHandler(HandlerFn),
}

impl std::fmt::Debug for BodySource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BodySource::Inline(b) => f.debug_tuple("Inline").field(b).finish(),
            BodySource::File(p) => f.debug_tuple("File").field(p).finish(),
            BodySource::FileCached(b) => f.debug_tuple("FileCached").field(b).finish(),
            BodySource::Folder(p) => f.debug_tuple("Folder").field(p).finish(),
            BodySource::Template { source, hash } => f
                .debug_struct("Template")
                .field("source", source)
                .field("hash", hash)
                .finish(),
            BodySource::Handler { needs, .. } => f
                .debug_struct("Handler")
                .field("handler", &"<fn>")
                .field("needs", needs)
                .finish(),
            BodySource::ForeignHandler(_) => {
                f.debug_tuple("ForeignHandler").field(&"<fn>").finish()
            }
        }
    }
}

// Custom serialization for Inline to maintain serde compatibility
fn serialize_inline<S>(bytes: &bytes::Bytes, serializer: S) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    let s = std::str::from_utf8(bytes).map_err(serde::ser::Error::custom)?;
    serializer.serialize_str(s)
}

fn deserialize_inline<'de, D>(deserializer: D) -> Result<bytes::Bytes, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let s = String::deserialize(deserializer)?;
    Ok(bytes::Bytes::from(s))
}

impl BodySource {
    /// Create an inline body source (zero-copy via `Bytes`)
    pub fn inline(content: impl Into<String>) -> Self {
        BodySource::Inline(bytes::Bytes::from(content.into()))
    }

    /// Create a file body source
    pub fn file(path: impl Into<PathBuf>) -> Self {
        BodySource::File(path.into())
    }

    /// Create a template body source with pre-computed hash.
    ///
    /// Pure literal templates (containing no `{{`, `{%`, `{#` and not structured
    /// response envelopes) are automatically demoted to [`BodySource::Inline`]
    /// at construction time so they take the zero-render static fast path.
    pub fn template(content: impl Into<String>) -> Self {
        let source = content.into();
        if !source.contains("{{")
            && !source.contains("{%")
            && !source.contains("{#")
            && !looks_like_response_envelope(&source)
        {
            return BodySource::Inline(bytes::Bytes::from(source));
        }
        let hash = template_hash(&source);
        BodySource::Template { source, hash }
    }

    /// Create a handler body source that reads the whole request context
    pub fn handler(f: HandlerFn) -> Self {
        BodySource::Handler {
            handler: f,
            needs: ContextNeeds::ALL,
        }
    }

    /// Create a handler body source that reads only the declared parts of the
    /// request context
    pub fn handler_with_needs(f: HandlerFn, needs: ContextNeeds) -> Self {
        BodySource::Handler { handler: f, needs }
    }

    /// Create a host-resolved handler body source from a function
    pub fn foreign_handler(f: HandlerFn) -> Self {
        BodySource::ForeignHandler(f)
    }

    /// The closure behind either handler variant
    pub fn as_handler(&self) -> Option<&HandlerFn> {
        match self {
            BodySource::Handler { handler, .. } | BodySource::ForeignHandler(handler) => {
                Some(handler)
            }
            _ => None,
        }
    }

    /// Whether this may leave a request that it matches to the next mock: a handler
    /// that answers nothing, or a folder that has no such file.
    #[must_use]
    pub fn may_decline(&self) -> bool {
        self.is_handler() || matches!(self, BodySource::Folder(_))
    }

    /// Whether this body is produced by a closure rather than by content
    pub fn is_handler(&self) -> bool {
        matches!(
            self,
            BodySource::Handler { .. } | BodySource::ForeignHandler(_)
        )
    }

    /// Which request-context fields this body may reference.
    ///
    /// For templates this is a substring scan of the source — template *functions*
    /// (fake/store) never read the request context, so the only access path to
    /// headers/body is the `{{ headers }}` / `{{ body }}` / `{{ body_json }}`
    /// variables, both of which contain "header"/"body". A false positive only
    /// costs a little extra work; there is no false-negative path. A native
    /// handler declares its own; everything else gets the full context.
    /// The bytes that every request gets, if they are the same for all and here.
    #[must_use]
    pub fn fixed(&self) -> Option<&bytes::Bytes> {
        match self {
            BodySource::Inline(bytes) => Some(bytes),
            BodySource::FileCached(file) => Some(&file.bytes),
            _ => None,
        }
    }

    fn context_needs(&self) -> ContextNeeds {
        match self {
            BodySource::Template { source, .. } => ContextNeeds {
                headers: source.contains("header"),
                body: ["body", "form", "files"]
                    .iter()
                    .any(|name| source.contains(name)),
            },
            BodySource::Handler { needs, .. } => *needs,
            _ => ContextNeeds::ALL,
        }
    }

    /// Whether this body source may produce a structured response with status/headers/body fields.
    /// Used to skip expensive JSON parsing when the template just returns a plain body.
    pub fn may_produce_structured_response(&self) -> bool {
        match self {
            BodySource::Template { source, .. } => {
                source.contains("\"status\"")
                    || source.contains("\"headers\"")
                    || source.contains("\"body\"")
            }
            // Handlers return DynamicResponse directly, which already has structured fields
            BodySource::Handler { .. } | BodySource::ForeignHandler(_) => true,
            _ => false,
        }
    }
}

/// FxHash of a template source — the key into the shared render cache
/// (used by response bodies and streaming SSE/WS payload templates).
pub fn template_hash(template: &str) -> u64 {
    use rustc_hash::FxHasher;
    use std::hash::{Hash, Hasher};
    let mut hasher = FxHasher::default();
    template.hash(&mut hasher);
    hasher.finish()
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::get_unwrap
)]
mod tests {
    use super::*;

    #[test]
    fn test_url_pattern_exact_match() {
        let pattern = UrlPattern::exact("/api/users");
        assert!(pattern.matches("/api/users"));
        assert!(!pattern.matches("/api/users/123"));
        assert!(!pattern.matches("/api/user"));
    }

    #[test]
    fn test_url_pattern_prefix_match() {
        let pattern = UrlPattern::prefix("/api/");
        assert!(pattern.matches("/api/users"));
        assert!(pattern.matches("/api/files"));
        assert!(!pattern.matches("/v2/api/users"));
    }

    #[test]
    fn test_url_pattern_suffix_match() {
        let pattern = UrlPattern::suffix(".json");
        assert!(pattern.matches("/api/users.json"));
        assert!(pattern.matches("/data.json"));
        assert!(!pattern.matches("/api/users.xml"));
    }

    #[test]
    fn test_url_pattern_regex_match() {
        let pattern = UrlPattern::regex(r"^/api/users/\d+$").unwrap();
        assert!(pattern.matches("/api/users/123"));
        assert!(pattern.matches("/api/users/456"));
        assert!(!pattern.matches("/api/users/abc"));
        assert!(!pattern.matches("/api/users/123/posts"));
    }

    #[test]
    fn test_url_pattern_glob_match() {
        let pattern = UrlPattern::glob("/api/**/*.json").unwrap();
        assert!(pattern.matches("/api/users/123.json"));
        assert!(pattern.matches("/api/v2/files/data.json"));
        assert!(!pattern.matches("/api/users/123.xml"));
    }

    #[test]
    fn test_header_matcher_exact() {
        let matcher =
            HeaderMatcher::exact(HeaderName::from_static("content-type"), "application/json");

        let mut headers = HeaderMap::new();
        headers.insert(
            HeaderName::from_static("content-type"),
            HeaderValue::from_static("application/json"),
        );

        assert!(matcher.matches(&headers));

        headers.insert(
            HeaderName::from_static("content-type"),
            HeaderValue::from_static("text/plain"),
        );

        assert!(!matcher.matches(&headers));
    }

    #[test]
    fn test_header_matcher_regex() {
        let matcher = HeaderMatcher::regex(
            HeaderName::from_static("content-type"),
            r"^application/(json|xml)$",
        )
        .unwrap();

        let mut headers = HeaderMap::new();
        headers.insert(
            HeaderName::from_static("content-type"),
            HeaderValue::from_static("application/json"),
        );
        assert!(matcher.matches(&headers));

        headers.insert(
            HeaderName::from_static("content-type"),
            HeaderValue::from_static("application/xml"),
        );
        assert!(matcher.matches(&headers));

        headers.insert(
            HeaderName::from_static("content-type"),
            HeaderValue::from_static("text/plain"),
        );
        assert!(!matcher.matches(&headers));
    }

    #[test]
    fn test_header_matcher_present() {
        let matcher = HeaderMatcher::present(HeaderName::from_static("authorization"));

        let mut headers = HeaderMap::new();
        assert!(!matcher.matches(&headers));

        headers.insert(
            HeaderName::from_static("authorization"),
            HeaderValue::from_static("Bearer token"),
        );
        assert!(matcher.matches(&headers));
    }

    #[test]
    fn test_header_matcher_absent() {
        let matcher = HeaderMatcher::absent(HeaderName::from_static("x-api-key"));

        let mut headers = HeaderMap::new();
        assert!(matcher.matches(&headers));

        headers.insert(
            HeaderName::from_static("x-api-key"),
            HeaderValue::from_static("secret"),
        );
        assert!(!matcher.matches(&headers));
    }

    #[test]
    fn test_body_source_inline() {
        let body = BodySource::inline("test content");
        match body {
            BodySource::Inline(content) => assert_eq!(content.as_ref(), b"test content"),
            _ => panic!("Expected inline body source"),
        }
    }

    #[test]
    fn test_body_source_file() {
        let body = BodySource::file("/path/to/file.json");
        match body {
            BodySource::File(path) => assert_eq!(path.to_str().unwrap(), "/path/to/file.json"),
            _ => panic!("Expected file body source"),
        }
    }

    #[test]
    fn test_response_generator_with_header() {
        let response = ResponseGenerator::new(StatusCode::OK, BodySource::inline("{}"))
            .with_header("content-type", "application/json");

        assert_eq!(response.status, StatusCode::OK);
        assert_eq!(
            response.headers.get("content-type").unwrap(),
            "application/json"
        );
    }

    #[test]
    fn test_response_generator_with_delay() {
        let response = ResponseGenerator::new(StatusCode::OK, BodySource::inline("{}"))
            .with_delay(Duration::from_millis(100));

        assert_eq!(response.delay, Some(Duration::from_millis(100)));
    }

    #[tokio::test]
    async fn test_response_generator_generate_inline() {
        let response = ResponseGenerator::new(StatusCode::OK, BodySource::inline("test response"));

        let body = response.generate_static().await.unwrap();
        assert_eq!(body.as_ref(), b"test response");
    }

    #[test]
    fn test_response_generator_build_headers() {
        let response = ResponseGenerator::new(StatusCode::OK, BodySource::inline("{}"))
            .with_header("content-type", "application/json")
            .with_header("x-custom", "value");

        let headers = response.build_headers().unwrap();
        assert_eq!(headers.len(), 2);
        assert_eq!(
            headers.get("content-type").unwrap(),
            HeaderValue::from_static("application/json")
        );
        assert_eq!(
            headers.get("x-custom").unwrap(),
            HeaderValue::from_static("value")
        );
    }

    #[test]
    fn test_request_matcher_default() {
        let matcher = RequestMatcher::default();
        assert!(matcher.methods.is_empty());
        assert!(matcher.url_patterns.is_empty());
        assert!(matcher.header_matchers.is_empty());
    }

    #[test]
    fn test_mock_definition_creation() {
        let mock = MockDefinition {
            id: "test-mock".into(),
            priority: 100,
            enabled: true,
            once: false,
            times: None,
            chaos: None,
            scope: None,
            source_file: None,
            request_transforms: None,
            request: RequestMatcher {
                host: None,
                methods: SmallVec::from_vec(vec![Method::GET]),
                url_patterns: SmallVec::from_vec(vec![UrlPattern::exact("/test")]),
                header_matchers: SmallVec::new(),
                query_matchers: SmallVec::new(),
                body_matcher: None,
                graphql_matcher: None,
                mcp_matcher: None,
                ai_matcher: None,
            },
            response: ResponseGenerator::new(StatusCode::OK, BodySource::inline("{}")),
            vars: None,
            streaming: None,
        };

        assert_eq!(mock.id, "test-mock");
        assert_eq!(mock.priority, 100);
        assert!(mock.enabled);
        assert_eq!(mock.request.methods.len(), 1);
    }

    #[test]
    fn test_jsonpath_array_index() {
        let json = serde_json::json!({
          "users": [
            {"name": "Alice", "role": "admin"},
            {"name": "Bob", "role": "user"}
          ]
        });

        // Array index access
        let matcher = BodyMatcher::json_path("$.users[0].name", serde_json::json!("Alice"));
        assert!(matcher.matches(serde_json::to_string(&json).unwrap().as_bytes(), None));

        let matcher = BodyMatcher::json_path("$.users[1].role", serde_json::json!("user"));
        assert!(matcher.matches(serde_json::to_string(&json).unwrap().as_bytes(), None));

        // Wrong value
        let matcher = BodyMatcher::json_path("$.users[0].name", serde_json::json!("Bob"));
        assert!(!matcher.matches(serde_json::to_string(&json).unwrap().as_bytes(), None));

        // Out of bounds
        let matcher = BodyMatcher::json_path("$.users[2].name", serde_json::json!("Charlie"));
        assert!(!matcher.matches(serde_json::to_string(&json).unwrap().as_bytes(), None));
    }

    #[test]
    fn test_jsonpath_nested_arrays() {
        let json = serde_json::json!({
          "data": {
            "items": [
              {
                "id": 1,
                "tags": ["rust", "programming"]
              },
              {
                "id": 2,
                "tags": ["javascript", "web"]
              }
            ]
          }
        });

        // Nested array access
        let matcher = BodyMatcher::json_path("$.data.items[0].tags[0]", serde_json::json!("rust"));
        assert!(matcher.matches(serde_json::to_string(&json).unwrap().as_bytes(), None));

        let matcher = BodyMatcher::json_path("$.data.items[1].tags[1]", serde_json::json!("web"));
        assert!(matcher.matches(serde_json::to_string(&json).unwrap().as_bytes(), None));

        // Access nested object in array
        let matcher = BodyMatcher::json_path("$.data.items[0].id", serde_json::json!(1));
        assert!(matcher.matches(serde_json::to_string(&json).unwrap().as_bytes(), None));
    }

    #[test]
    fn test_jsonpath_deep_nesting() {
        let json = serde_json::json!({
          "response": {
            "users": [
              {
                "name": "Alice",
                "addresses": [
                  {"city": "New York", "zip": "10001"},
                  {"city": "Boston", "zip": "02101"}
                ]
              }
            ]
          }
        });

        // Deep nested path with multiple array indices
        let matcher = BodyMatcher::json_path(
            "$.response.users[0].addresses[0].city",
            serde_json::json!("New York"),
        );
        assert!(matcher.matches(serde_json::to_string(&json).unwrap().as_bytes(), None));

        let matcher = BodyMatcher::json_path(
            "$.response.users[0].addresses[1].zip",
            serde_json::json!("02101"),
        );
        assert!(matcher.matches(serde_json::to_string(&json).unwrap().as_bytes(), None));
    }

    #[test]
    fn test_jsonpath_without_dollar_prefix() {
        let json = serde_json::json!({
          "users": [
            {"name": "Alice"}
          ]
        });

        // Without $ prefix
        let matcher = BodyMatcher::json_path("users[0].name", serde_json::json!("Alice"));
        assert!(matcher.matches(serde_json::to_string(&json).unwrap().as_bytes(), None));

        // Without $. prefix
        let matcher = BodyMatcher::json_path("users[0].name", serde_json::json!("Alice"));
        assert!(matcher.matches(serde_json::to_string(&json).unwrap().as_bytes(), None));
    }

    #[test]
    fn test_jsonpath_array_of_primitives() {
        let json = serde_json::json!({
          "tags": ["rust", "mock", "testing"]
        });

        // Direct array access
        let matcher = BodyMatcher::json_path("$.tags[0]", serde_json::json!("rust"));
        assert!(matcher.matches(serde_json::to_string(&json).unwrap().as_bytes(), None));

        let matcher = BodyMatcher::json_path("$.tags[2]", serde_json::json!("testing"));
        assert!(matcher.matches(serde_json::to_string(&json).unwrap().as_bytes(), None));
    }

    #[test]
    fn test_jsonpath_consecutive_array_indices() {
        let json = serde_json::json!({
          "matrix": [
            [1, 2, 3],
            [4, 5, 6],
            [7, 8, 9]
          ]
        });

        // Consecutive array indices (2D array)
        let matcher = BodyMatcher::json_path("$.matrix[0][0]", serde_json::json!(1));
        assert!(matcher.matches(serde_json::to_string(&json).unwrap().as_bytes(), None));

        let matcher = BodyMatcher::json_path("$.matrix[1][2]", serde_json::json!(6));
        assert!(matcher.matches(serde_json::to_string(&json).unwrap().as_bytes(), None));

        let matcher = BodyMatcher::json_path("$.matrix[2][1]", serde_json::json!(8));
        assert!(matcher.matches(serde_json::to_string(&json).unwrap().as_bytes(), None));
    }

    #[test]
    fn test_jsonpath_parse_segments() {
        // Test the segment parsing directly
        let segments = BodyMatcher::parse_jsonpath_segments("user.name");
        assert_eq!(
            segments,
            vec![
                PathSegment::Key("user".to_string()),
                PathSegment::Key("name".to_string())
            ]
        );

        let segments = BodyMatcher::parse_jsonpath_segments("users[0].name");
        assert_eq!(
            segments,
            vec![
                PathSegment::Key("users".to_string()),
                PathSegment::Index(0),
                PathSegment::Key("name".to_string())
            ]
        );

        let segments = BodyMatcher::parse_jsonpath_segments("data[1][2].value");
        assert_eq!(
            segments,
            vec![
                PathSegment::Key("data".to_string()),
                PathSegment::Index(1),
                PathSegment::Index(2),
                PathSegment::Key("value".to_string())
            ]
        );

        let segments = BodyMatcher::parse_jsonpath_segments("items[0]");
        assert_eq!(
            segments,
            vec![PathSegment::Key("items".to_string()), PathSegment::Index(0)]
        );
    }
    #[test]
    fn structured_response_survives_template_whitespace() {
        // `{% if %}` blocks leave a leading newline; the status and headers
        // must still apply instead of the JSON being served as a plain body.
        let rendered = "\n  {\"status\": 201, \"headers\": {\"x-state\": \"created\"}, \"body\": {\"ok\": true}}\n";
        let response = DynamicResponse::from_rendered_string(rendered.to_string());

        assert_eq!(response.status, Some(http::StatusCode::CREATED));
        assert_eq!(
            response
                .headers
                .as_ref()
                .and_then(|h| h.get("x-state"))
                .map(String::as_str),
            Some("created")
        );
    }

    #[test]
    fn plain_body_keeps_its_original_bytes() {
        let rendered = "  hello  ";
        let response = DynamicResponse::from_rendered_string(rendered.to_string());

        assert!(response.status.is_none());
        assert_eq!(response.body.as_ref(), rendered.as_bytes());
    }

    #[test]
    fn unstructured_json_body_is_not_reserialized() {
        let rendered = "\n{\"name\": \"John\"}\n";
        let response = DynamicResponse::from_rendered_string(rendered.to_string());

        assert!(response.status.is_none());
        assert_eq!(response.body.as_ref(), rendered.as_bytes());
    }

    #[test]
    fn a_payload_with_its_own_status_field_is_not_an_envelope() {
        // Error bodies commonly carry a top-level `status`. Reading that as an
        // envelope hijacks the mock's status code and serves the payload under
        // the wrong one.
        let rendered = r#"{"type":"error","status":404,"code":"not_found"}"#;
        let response = DynamicResponse::from_rendered_string(rendered.to_string());

        assert!(
            response.status.is_none(),
            "a payload must not dictate the HTTP status"
        );
        assert_eq!(response.body.as_ref(), rendered.as_bytes());
    }

    #[test]
    fn a_payload_named_body_or_headers_is_still_a_payload() {
        for rendered in [
            r#"{"body":"the email body","subject":"hi"}"#,
            r#"{"headers":{"x":"1"},"received_at":"2026-01-01"}"#,
        ] {
            let response = DynamicResponse::from_rendered_string(rendered.to_string());
            assert!(response.status.is_none());
            assert!(response.headers.is_none());
            assert_eq!(response.body.as_ref(), rendered.as_bytes());
        }
    }

    #[test]
    fn an_object_built_only_from_envelope_keys_is_an_envelope() {
        let rendered = r#"{"status":201,"headers":{"x-state":"created"},"body":{"id":1}}"#;
        let response = DynamicResponse::from_rendered_string(rendered.to_string());

        assert_eq!(response.status, Some(http::StatusCode::CREATED));
        assert_eq!(
            response
                .headers
                .as_ref()
                .and_then(|h| h.get("x-state"))
                .map(String::as_str),
            Some("created")
        );
        assert_eq!(response.body.as_ref(), br#"{"id":1}"#);
    }

    #[test]
    fn a_status_only_envelope_still_works() {
        let response = DynamicResponse::from_rendered_string(r#"{"status":204}"#.to_string());
        assert_eq!(response.status, Some(http::StatusCode::NO_CONTENT));
    }

    #[test]
    fn literal_templates_demote_to_inline_while_envelopes_stay_template() {
        let plain = BodySource::template("hello world");
        assert!(matches!(plain, BodySource::Inline(ref b) if b.as_ref() == b"hello world"));

        let normal_json = BodySource::template(r#"{"id": 1, "status": "ok"}"#);
        assert!(matches!(normal_json, BodySource::Inline(_)));

        let dynamic = BodySource::template(r#"{"id": "{{ captures.id }}"}"#);
        assert!(matches!(dynamic, BodySource::Template { .. }));

        let literal_envelope = BodySource::template(
            r#"{"status": 201, "headers": {"x-a": "1"}, "body": {"ok": true}}"#,
        );
        assert!(matches!(literal_envelope, BodySource::Template { .. }));
    }

    #[test]
    fn streaming_envelope_guard_handles_normal_json_and_edge_cases() {
        for raw in [
            r#"{"id": 1, "status": "ok"}"#,
            r#"{"status": "ok", "id": 1, "nested": {"status": 200}}"#,
            "{}",
            r#"{"status": 200} trailing"#,
            r#"[{"status": 200}]"#,
        ] {
            let resp = DynamicResponse::from_rendered_string(raw.to_string());
            assert!(resp.status.is_none(), "should not treat as envelope: {raw}");
            assert!(resp.headers.is_none());
            assert_eq!(resp.body.as_ref(), raw.as_bytes());
        }
    }
}

/// What a page loads to show itself, rather than data: MSW's
/// `isCommonAssetRequest`, which hosts use to leave such requests alone.
pub fn is_common_asset_url(url: &str) -> bool {
    /// As in MSW.
    const EXTENSIONS: &[&str] = &[
        "css", "scss", "less", "js", "mjs", "jsx", "mjsx", "ts", "mts", "tsx", "mtsx", "html",
        "ttf", "otf", "woff", "woff2", "eot", "gif", "jpg", "jpeg", "png", "avif", "webp", "ico",
        "svg", "mp4", "webm", "ogg", "mov", "mp3", "wav", "flac", "aac", "pdf", "txt", "csv",
        "json", "xml", "md", "zip", "tar", "gz", "rar", "7z",
    ];
    if url.starts_with("file:") {
        return true;
    }
    let after_scheme = url.split_once("://").map_or(url, |(_, rest)| rest);
    let without_query = after_scheme
        .split(['?', '#'])
        .next()
        .unwrap_or(after_scheme);
    let (host, path) = without_query.split_once('/').unwrap_or((without_query, ""));
    host.contains("fonts.googleapis.com")
        || path.contains("node_modules")
        || path.contains("@vite")
        || path.rsplit_once('.').is_some_and(|(_, extension)| {
            EXTENSIONS
                .iter()
                .any(|known| known.eq_ignore_ascii_case(extension))
        })
}

#[cfg(test)]
mod asset_tests {
    use super::is_common_asset_url;

    #[test]
    fn assets_are_told_from_data() {
        for asset in [
            "http://localhost:5173/src/main.TSX?t=1",
            "https://fonts.googleapis.com/css2?family=Inter",
            "http://localhost:5173/@vite/client",
            "file:///tmp/page",
        ] {
            assert!(is_common_asset_url(asset), "{asset}");
        }
        for data in [
            "https://api.test/users",
            "https://api.test/v1.2/users",
            "https://a.js/",
        ] {
            assert!(!is_common_asset_url(data), "{data}");
        }
    }
}
