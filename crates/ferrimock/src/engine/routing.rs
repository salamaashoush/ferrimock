//! Wait-free compiled routing snapshot for sub-microsecond request matching.
//!
//! Replaces the legacy `SortedMocksCache` + `RwLock<ExactMatchIndex>` +
//! `Mutex<LruCache>` trio with a single immutable [`RoutingSnapshot`] published
//! through [`arc_swap::ArcSwap`].
//!
//! ## Lookup complexity & exact precedence
//!
//! Every enabled mock gets a dense `precedence: u32` index (`0..N`) matching
//! exact registry ordering (`priority` desc, `insertion_seq` asc, `id` asc).
//! Inside each method bucket (`[MethodBucket; 8]`):
//!
//! 1. **Tier 1 (`exact_path` / `exact_line`):** O(1) hash lookup keyed by
//!    `(normalized_host, exact_path)` (and `("", exact_path)` for host-agnostic
//!    mocks), storing candidate indices in precedence order. Conditional mocks
//!    (headers/query/body/GraphQL) live right inside Tier 1, so adding a
//!    conditional mock **never** disables O(1) routing for the registry.
//! 2. **Tier 2 (`radix_any_host` / `radix_by_host`):** O(path-len) `matchit`
//!    radix router for `:param` / `{param}` routes with single-pass parameter
//!    capture (zero regex execution on the hot path).
//! 3. **Tier 3 (`dynamic`):** Precedence-ordered fallback list for Regex, Glob,
//!    Prefix, Suffix, `HrefRegex`, and wildcard-host mocks, early-terminated the
//!    moment `candidate.precedence >= best_match_precedence`.
//!
//! Readers perform a single wait-free `ArcSwap::load()` with zero mutexes and
//! zero per-request allocations on the common path.

#![allow(clippy::rc_buffer)]

use crate::types::{
    BodyMatcher, HostMatcher, HostScope, LeanString, MockDefinition, UrlPattern, normalize_host,
};
use http::header::{HeaderName, HeaderValue};
use http::{HeaderMap, Method};
use nohash_hasher::BuildNoHashHasher;
use rustc_hash::{FxHashMap, FxHasher};
use smallvec::SmallVec;
#[allow(clippy::disallowed_types)]
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use std::sync::atomic::AtomicU64;

/// Number of method buckets: GET, POST, PUT, DELETE, PATCH, HEAD, OPTIONS, OTHER.
pub const METHOD_BUCKET_COUNT: usize = 8;

/// Map an HTTP method to its dense bucket index (`0..8`).
#[inline]
pub fn method_bucket_index(method: &Method) -> usize {
    match *method {
        Method::GET => 0,
        Method::POST => 1,
        Method::PUT => 2,
        Method::DELETE => 3,
        Method::PATCH => 4,
        Method::HEAD => 5,
        Method::OPTIONS => 6,
        _ => 7,
    }
}

/// Zero-allocation hash for `(host_key, path)` exact lookups.
/// `host_key` is `""` for host-agnostic mocks and normalized host for `HostMatcher::Exact`.
#[inline]
pub fn exact_path_hash(host_key: &str, path: &str) -> u64 {
    let mut hasher = FxHasher::default();
    host_key.hash(&mut hasher);
    0u8.hash(&mut hasher);
    path.hash(&mut hasher);
    hasher.finish()
}

/// Zero-allocation hash for `(host_key, path, query)` exact-line lookups.
#[inline]
pub fn exact_line_hash(host_key: &str, path: &str, query: &str) -> u64 {
    let mut hasher = FxHasher::default();
    host_key.hash(&mut hasher);
    0u8.hash(&mut hasher);
    path.hash(&mut hasher);
    1u8.hash(&mut hasher);
    query.hash(&mut hasher);
    hasher.finish()
}

/// One enabled mock pre-compiled inside a [`RoutingSnapshot`].
pub struct CompiledMock {
    /// Shared mock definition.
    pub mock: Arc<MockDefinition>,
    /// Shared monotonic match counter (avoids a `DashMap` lookup per hit).
    pub match_count: Arc<AtomicU64>,
    /// Pre-parsed static response headers including `x-mock-id`.
    pub compiled_headers: HeaderMap,
    /// True if matching depends on headers, query matchers, body, or GraphQL.
    pub is_conditional: bool,
}

/// Per-HTTP-method routing tables inside a [`RoutingSnapshot`].
pub struct MethodBucket {
    /// Exact `(host_key, path)` -> candidate indices sorted by precedence.
    #[allow(clippy::disallowed_types)]
    pub exact_path: HashMap<u64, SmallVec<[u32; 2]>, BuildNoHashHasher<u64>>,
    /// Exact `(host_key, path, query)` -> candidate indices sorted by precedence.
    #[allow(clippy::disallowed_types)]
    pub exact_line: HashMap<u64, SmallVec<[u32; 2]>, BuildNoHashHasher<u64>>,
    /// Radix router for host-agnostic parameterized routes (`/users/{id}`).
    pub radix_any_host: Option<matchit::Router<SmallVec<[u32; 2]>>>,
    /// Radix routers partitioned by normalized exact host.
    pub radix_by_host: FxHashMap<LeanString, matchit::Router<SmallVec<[u32; 2]>>>,
    /// Lowest precedence rank present in either radix router (`u32::MAX` if empty).
    pub min_radix_precedence: u32,
    /// Remaining non-exact/non-radix mocks in ascending precedence order.
    pub dynamic: Vec<u32>,
    /// Lowest precedence rank in `dynamic` (`u32::MAX` if empty).
    pub min_dynamic_precedence: u32,
    /// True if any mock in this bucket has query matchers.
    pub any_query_matchers: bool,
    /// True if any mock in this bucket inspects JSON body (GraphQL or JsonPath/JsonEquals).
    pub any_json_body_matchers: bool,
}

impl Default for MethodBucket {
    fn default() -> Self {
        Self {
            #[allow(clippy::disallowed_types)]
            exact_path: HashMap::with_hasher(BuildNoHashHasher::default()),
            #[allow(clippy::disallowed_types)]
            exact_line: HashMap::with_hasher(BuildNoHashHasher::default()),
            radix_any_host: None,
            radix_by_host: FxHashMap::default(),
            min_radix_precedence: u32::MAX,
            dynamic: Vec::new(),
            min_dynamic_precedence: u32::MAX,
            any_query_matchers: false,
            any_json_body_matchers: false,
        }
    }
}

/// Immutable, lock-free routing snapshot published via `ArcSwap`.
pub struct RoutingSnapshot {
    /// Registry mutation epoch this snapshot reflects (`u64::MAX` for unbuilt sentinel).
    pub epoch: u64,
    /// Enabled mocks in exact precedence order.
    pub all_sorted: Vec<CompiledMock>,
    /// Pre-built `Arc<Vec<Arc<MockDefinition>>>` for zero-cost `get_enabled_mocks_arc()`.
    pub all_sorted_defs: Arc<Vec<Arc<MockDefinition>>>,
    /// Method-partitioned routing buckets (`[GET, POST, PUT, DELETE, PATCH, HEAD, OPTIONS, OTHER]`).
    pub buckets: [MethodBucket; METHOD_BUCKET_COUNT],
    /// True if any enabled mock has header/query/body/graphql matchers.
    pub has_conditional_mocks: bool,
    /// True if any enabled mock reads/matches the request body.
    pub has_body_dependent_mocks: bool,
    /// True if any enabled mock reads/matches request headers.
    pub has_header_dependent_mocks: bool,
    /// True if any enabled mock has a first-class host matcher.
    pub has_host_dependent_mocks: bool,
    /// True if any enabled mock has an `UrlPattern::HrefRegex`.
    pub has_href_regex_mocks: bool,
    /// Aggregate host scope for selective interception (browsers, MITM proxies).
    pub host_scope: HostScope,
}

impl RoutingSnapshot {
    /// Empty sentinel snapshot (epoch = `u64::MAX` so first read triggers build).
    pub fn unbuilt() -> Self {
        Self {
            epoch: u64::MAX,
            all_sorted: Vec::new(),
            all_sorted_defs: Arc::new(Vec::new()),
            buckets: std::array::from_fn(|_| MethodBucket::default()),
            has_conditional_mocks: false,
            has_body_dependent_mocks: false,
            has_header_dependent_mocks: false,
            has_host_dependent_mocks: false,
            has_href_regex_mocks: false,
            host_scope: HostScope::Empty,
        }
    }

    /// Compile a fresh immutable routing snapshot from already-sorted enabled mocks.
    pub fn build<F>(epoch: u64, sorted_mocks: Vec<Arc<MockDefinition>>, mut counter_for: F) -> Self
    where
        F: FnMut(&LeanString) -> Arc<AtomicU64>,
    {
        type RouteMap = FxHashMap<String, SmallVec<[u32; 2]>>;
        type HostRouteMap = FxHashMap<LeanString, RouteMap>;

        let mut buckets: [MethodBucket; METHOD_BUCKET_COUNT] =
            std::array::from_fn(|_| MethodBucket::default());

        // Temporary maps to collect radix routes per host before inserting into matchit::Router,
        // so multiple mocks sharing the exact same route string share a single radix entry.
        let mut radix_host_entries: [HostRouteMap; METHOD_BUCKET_COUNT] =
            std::array::from_fn(|_| FxHashMap::default());
        let mut radix_any_by_bucket: [RouteMap; METHOD_BUCKET_COUNT] =
            std::array::from_fn(|_| FxHashMap::default());

        let mut has_conditional = false;
        let mut has_body_dependent = false;
        let mut has_header_dependent = false;
        let mut has_host_dependent = false;
        let mut has_href_regex = false;

        let mut all_hosts_pinned = !sorted_mocks.is_empty();
        let mut pinned_hosts: Vec<HostMatcher> = Vec::new();

        let all_sorted_defs = Arc::new(sorted_mocks.clone());
        let mut all_sorted = Vec::with_capacity(sorted_mocks.len());

        for (idx_usize, mock) in sorted_mocks.into_iter().enumerate() {
            let Ok(precedence) = u32::try_from(idx_usize) else {
                break;
            };

            let matches_on_body =
                mock.request.body_matcher.is_some() || mock.request.graphql_matcher.is_some();
            let handler_reads_body = match &mock.response.body {
                crate::types::BodySource::Handler { needs, .. } => needs.body,
                crate::types::BodySource::ForeignHandler(_) => true,
                _ => false,
            };
            if matches_on_body || handler_reads_body {
                has_body_dependent = true;
            }
            if !mock.request.header_matchers.is_empty() || mock.response.context_uses_headers {
                has_header_dependent = true;
            }
            if let Some(ref hm) = mock.request.host {
                has_host_dependent = true;
                if all_hosts_pinned {
                    pinned_hosts.push(hm.clone());
                }
            } else {
                all_hosts_pinned = false;
            }

            let is_conditional = !mock.request.header_matchers.is_empty()
                || matches_on_body
                || !mock.request.query_matchers.is_empty();
            if is_conditional {
                has_conditional = true;
            }

            let mock_has_href_regex = mock
                .request
                .url_patterns
                .iter()
                .any(|p| matches!(p, UrlPattern::HrefRegex(_)));
            if mock_has_href_regex {
                has_href_regex = true;
            }

            let mock_has_query = !mock.request.query_matchers.is_empty();
            let mock_has_json_body = mock.request.graphql_matcher.is_some()
                || matches!(
                    mock.request.body_matcher,
                    Some(BodyMatcher::JsonPath { .. } | BodyMatcher::JsonEquals(_))
                );

            let compiled_headers = compile_static_headers(&mock);
            let match_count = counter_for(&mock.id);

            // Determine which method buckets this mock belongs to.
            let bucket_mask: u8 = if mock.request.methods.is_empty() {
                u8::MAX
            } else {
                let mut mask = 0u8;
                for m in &mock.request.methods {
                    mask |= 1u8 << method_bucket_index(m);
                }
                mask
            };

            {
                // Classify host key:
                // - None => host-agnostic (`""`)
                // - Some(HostMatcher::Exact(h)) => exact host key
                // - Some(Wildcard | Regex) => must go to dynamic list
                let host_key: Option<&str> = match &mock.request.host {
                    None => Some(""),
                    Some(HostMatcher::Exact(h)) => Some(h.as_str()),
                    Some(HostMatcher::Wildcard { .. } | HostMatcher::Regex(_)) => None,
                };

                // Classify URL patterns for routing placement.
                let placement = classify_url_placement(&mock, host_key);

                for (slot, bucket) in buckets.iter_mut().enumerate() {
                    if (bucket_mask & (1u8 << slot)) == 0 {
                        continue;
                    }
                    if mock_has_query {
                        bucket.any_query_matchers = true;
                    }
                    if mock_has_json_body {
                        bucket.any_json_body_matchers = true;
                    }

                    match &placement {
                        Placement::Exact { host, patterns } => {
                            for (path, query) in patterns {
                                if let Some(q) = query {
                                    let hash = exact_line_hash(host, path, q);
                                    bucket.exact_line.entry(hash).or_default().push(precedence);
                                } else {
                                    let hash = exact_path_hash(host, path);
                                    bucket.exact_path.entry(hash).or_default().push(precedence);
                                }
                            }
                        }
                        Placement::Radix { host, route } => {
                            if host.is_empty() {
                                if let Some(map) = radix_any_by_bucket.get_mut(slot) {
                                    map.entry(route.clone()).or_default().push(precedence);
                                }
                            } else if let Some(host_map) = radix_host_entries.get_mut(slot) {
                                host_map
                                    .entry(LeanString::from(*host))
                                    .or_default()
                                    .entry(route.clone())
                                    .or_default()
                                    .push(precedence);
                            }
                        }
                        Placement::Dynamic => {
                            if bucket.min_dynamic_precedence == u32::MAX {
                                bucket.min_dynamic_precedence = precedence;
                            }
                            bucket.dynamic.push(precedence);
                        }
                    }
                }
            }

            all_sorted.push(CompiledMock {
                mock,
                match_count,
                compiled_headers,
                is_conditional,
            });
        }

        // Build matchit::Router instances for each bucket; any conflicting route
        // gracefully falls back into `bucket.dynamic` (re-sorted by precedence).
        for (slot, bucket) in buckets.iter_mut().enumerate() {
            let mut overflow_dynamic = false;

            if let Some(any_map) = radix_any_by_bucket.get_mut(slot)
                && !any_map.is_empty()
            {
                let mut router = matchit::Router::new();
                let mut inserted_any = false;
                // Deterministic insertion order (lowest precedence first)
                let mut entries: Vec<(String, SmallVec<[u32; 2]>)> = any_map.drain().collect();
                entries.sort_by_key(|(_, idxs)| idxs.first().copied().unwrap_or(u32::MAX));
                for (route, idxs) in entries {
                    let first = idxs.first().copied().unwrap_or(u32::MAX);
                    if router.insert(route, idxs.clone()).is_ok() {
                        bucket.min_radix_precedence = bucket.min_radix_precedence.min(first);
                        inserted_any = true;
                    } else {
                        bucket.dynamic.extend(idxs);
                        overflow_dynamic = true;
                    }
                }
                if inserted_any {
                    bucket.radix_any_host = Some(router);
                }
            }

            if let Some(host_map) = radix_host_entries.get_mut(slot) {
                for (host, mut routes) in host_map.drain() {
                    let mut router = matchit::Router::new();
                    let mut inserted_any = false;
                    let mut entries: Vec<(String, SmallVec<[u32; 2]>)> = routes.drain().collect();
                    entries.sort_by_key(|(_, idxs)| idxs.first().copied().unwrap_or(u32::MAX));
                    for (route, idxs) in entries {
                        let first = idxs.first().copied().unwrap_or(u32::MAX);
                        if router.insert(route, idxs.clone()).is_ok() {
                            bucket.min_radix_precedence = bucket.min_radix_precedence.min(first);
                            inserted_any = true;
                        } else {
                            bucket.dynamic.extend(idxs);
                            overflow_dynamic = true;
                        }
                    }
                    if inserted_any {
                        bucket.radix_by_host.insert(host, router);
                    }
                }
            }

            if overflow_dynamic {
                bucket.dynamic.sort_unstable();
                bucket.dynamic.dedup();
                bucket.min_dynamic_precedence = bucket.dynamic.first().copied().unwrap_or(u32::MAX);
            }
        }

        let host_scope = if all_sorted.is_empty() {
            HostScope::Empty
        } else if all_hosts_pinned {
            HostScope::Hosts(pinned_hosts)
        } else {
            HostScope::AllHosts
        };

        Self {
            epoch,
            all_sorted,
            all_sorted_defs,
            buckets,
            has_conditional_mocks: has_conditional,
            has_body_dependent_mocks: has_body_dependent,
            has_header_dependent_mocks: has_header_dependent,
            has_host_dependent_mocks: has_host_dependent,
            has_href_regex_mocks: has_href_regex,
            host_scope,
        }
    }
}

enum Placement<'a> {
    Exact {
        host: &'a str,
        patterns: SmallVec<[(&'a str, Option<&'a str>); 1]>,
    },
    Radix {
        host: &'a str,
        route: String,
    },
    Dynamic,
}

fn classify_url_placement<'a>(
    mock: &'a MockDefinition,
    host_key: Option<&'a str>,
) -> Placement<'a> {
    let Some(host) = host_key else {
        return Placement::Dynamic;
    };
    if mock.request.url_patterns.is_empty() {
        return Placement::Dynamic;
    }

    // All patterns are Exact => Tier 1 hash table!
    if mock
        .request
        .url_patterns
        .iter()
        .all(|p| matches!(p, UrlPattern::Exact(_)))
    {
        let mut patterns = SmallVec::new();
        for p in &mock.request.url_patterns {
            if let UrlPattern::Exact(s) = p {
                match s.split_once('?') {
                    Some((path, query)) => patterns.push((path, Some(query))),
                    None => patterns.push((s.as_str(), None)),
                }
            }
        }
        return Placement::Exact { host, patterns };
    }

    // Single parameterized regex convertible to a matchit radix route => Tier 2!
    if mock.request.url_patterns.len() == 1
        && let Some(UrlPattern::Regex(re)) = mock.request.url_patterns.first()
        && let Some(route) = regex_to_matchit_route(re.as_str())
    {
        return Placement::Radix { host, route };
    }

    Placement::Dynamic
}

/// Convert a simple anchored single-segment parameter regex into a `matchit` route.
///
/// Recognizes patterns like `^/users/(?P<id>[^/]+)/posts/(?P<postId>[^/]+)$`
/// (including literal segments escaped by `regex::escape`). Rejects any pattern
/// with wildcards, repeatable groups (`__rp`), positional wildcards (`__wc`),
/// query separators (`?`), or arbitrary regex operators so those stay on the
/// exact regex fallback.
pub fn regex_to_matchit_route(regex_str: &str) -> Option<String> {
    let mut rest = regex_str.strip_prefix("^/")?.strip_suffix('$')?;
    if rest.is_empty() {
        return None;
    }

    let mut route = String::with_capacity(rest.len() + 1);
    let mut param_count = 0usize;
    let mut seen_params: SmallVec<[&str; 4]> = SmallVec::new();

    loop {
        route.push('/');
        if let Some(after_open) = rest.strip_prefix("(?P<") {
            let (name, after_param) = after_open.split_once(">[^/]+)")?;
            if name.is_empty()
                || name.starts_with(crate::types::REPEAT_CAPTURE_PREFIX)
                || name.starts_with(crate::types::WILDCARD_CAPTURE_PREFIX)
                || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                || seen_params.contains(&name)
            {
                return None;
            }
            seen_params.push(name);
            param_count += 1;
            route.push('{');
            route.push_str(name);
            route.push('}');

            if after_param.is_empty() {
                break;
            }
            rest = after_param.strip_prefix('/')?;
        } else {
            let (segment, next_rest) = match rest.split_once('/') {
                Some((seg, tail)) => (seg, Some(tail)),
                None => (rest, None),
            };
            // Literal segment: unescape regex::escape sequences and reject
            // anything that is not a plain path literal.
            let mut chars = segment.chars();
            while let Some(ch) = chars.next() {
                match ch {
                    '\\' => {
                        let escaped = chars.next()?;
                        // Reject regex character classes (\d, \w, \s, \b, etc.) and \? (query)
                        if escaped.is_ascii_alphanumeric() || escaped == '?' {
                            return None;
                        }
                        if escaped == '{' || escaped == '}' {
                            return None;
                        }
                        route.push(escaped);
                    }
                    // Unescaped regex metacharacters or matchit delimiters
                    '.' | '+' | '*' | '?' | '(' | ')' | '[' | ']' | '{' | '}' | '|' | '^' | '$' => {
                        return None;
                    }
                    _ => route.push(ch),
                }
            }

            match next_rest {
                Some(tail) => rest = tail,
                None => break,
            }
        }
    }

    (param_count > 0).then_some(route)
}

/// Pre-compile static response headers plus `x-mock-id` once at snapshot build time.
fn compile_static_headers(mock: &MockDefinition) -> HeaderMap {
    let mut map = HeaderMap::with_capacity(mock.response.headers.len() + 1);
    for (k, v) in &mock.response.headers {
        let Ok(name) = HeaderName::from_bytes(k.as_bytes()) else {
            continue;
        };
        if name == http::header::SET_COOKIE && v.contains('\n') {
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

/// Verify that a Tier 1 candidate actually matches the requested host and
/// exact path/line (guards against 64-bit hash collisions).
#[inline]
pub fn verify_exact_candidate(
    mock: &MockDefinition,
    norm_host: Option<&str>,
    path: &str,
    query: Option<&str>,
) -> bool {
    // Check host first
    match (&mock.request.host, norm_host) {
        (None, _) => {}
        (Some(hm), Some(h)) => {
            if !hm.matches_normalized(h) {
                return false;
            }
        }
        (Some(_), None) => return false,
    }

    // Check exact path or exact path?query
    mock.request.url_patterns.iter().any(|p| match p {
        UrlPattern::Exact(spelling) => {
            if spelling == path {
                return true;
            }
            if let Some(q) = query
                && let Some((pp, pq)) = spelling.split_once('?')
            {
                return pp == path && pq == q;
            }
            false
        }
        _ => false,
    })
}

/// Verify host match for a mock against a pre-normalized optional host.
#[inline]
pub fn matches_host(mock: &MockDefinition, norm_host: Option<&str>) -> bool {
    match (&mock.request.host, norm_host) {
        (None, _) => true,
        (Some(hm), Some(h)) => hm.matches_normalized(h),
        (Some(_), None) => false,
    }
}

/// Convenience helper for normalizing an optional raw host.
#[inline]
pub fn normalize_opt_host(raw: Option<&str>) -> Option<std::borrow::Cow<'_, str>> {
    raw.map(normalize_host)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_simple_param_regex_to_matchit() {
        assert_eq!(
            regex_to_matchit_route(r"^/api/v1/users/(?P<id>[^/]+)/posts/(?P<postId>[^/]+)$"),
            Some("/api/v1/users/{id}/posts/{postId}".to_string())
        );
        assert_eq!(
            regex_to_matchit_route(r"^/v1\.0/items\-list/(?P<sku>[^/]+)$"),
            Some("/v1.0/items-list/{sku}".to_string())
        );
    }

    #[test]
    fn rejects_non_radix_regexes() {
        // Pure literal (no params)
        assert_eq!(regex_to_matchit_route("^/api/users$"), None);
        // Repeatable / wildcard captures
        assert_eq!(regex_to_matchit_route(r"^/files/(?P<__rppath>.+)$"), None);
        assert_eq!(regex_to_matchit_route(r"^/files/(?P<__wc0>.*)$"), None);
        // Arbitrary regex class
        assert_eq!(regex_to_matchit_route(r"^/users/\d+$"), None);
        // Query separator
        assert_eq!(
            regex_to_matchit_route(r"^/users/(?P<id>[^/]+)\?active=1$"),
            None
        );
    }
}
