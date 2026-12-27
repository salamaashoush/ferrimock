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

use crate::core::prehashed::BuildPrehashed;
use crate::types::{
    BodyMatcher, HostMatcher, HostScope, LeanString, MockDefinition, UrlPattern, normalize_host,
};
use http::header::{HeaderName, HeaderValue};
use http::{HeaderMap, Method};
use rustc_hash::{FxHashMap, FxHasher};
use smallvec::SmallVec;
#[allow(clippy::disallowed_types)]
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64};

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
    /// Shared wait-free remaining-uses budget for `times` / `once` mocks (`None` = unlimited).
    pub remaining_uses: Option<Arc<AtomicU32>>,
    /// Pre-parsed static response headers including `x-mock-id`.
    pub compiled_headers: HeaderMap,
    /// True if matching depends on headers, query matchers, body, or GraphQL.
    pub is_conditional: bool,
}

/// Many globs that are looked up at once.
#[derive(Debug, Clone)]
pub struct GlobIndex {
    set: globset::GlobSet,
    globs: Vec<globset::GlobMatcher>,
}

impl GlobIndex {
    fn new(globs: Vec<globset::GlobMatcher>) -> Result<Self, globset::Error> {
        let mut builder = globset::GlobSetBuilder::new();
        for glob in &globs {
            builder.add(glob.glob().clone());
        }
        Ok(Self {
            set: builder.build()?,
            globs,
        })
    }

    /// The numbers of the globs that match, in ascending order.
    pub fn matches(&self, line: &str) -> Vec<usize> {
        // The set takes a line for the path of a file, and `..` is not the name
        // of one: `/*.` would not match `/..`, though the glob itself does.
        if line.ends_with("..") {
            return (0..)
                .zip(&self.globs)
                .filter_map(|(n, glob)| glob.is_match(line).then_some(n))
                .collect();
        }
        self.set.matches(line)
    }
}

/// Per-HTTP-method routing tables inside a [`RoutingSnapshot`].
pub struct MethodBucket {
    /// Exact `(host_key, path)` -> candidate indices sorted by precedence.
    #[allow(clippy::disallowed_types)]
    pub exact_path: HashMap<u64, SmallVec<[u32; 2]>, BuildPrehashed>,
    /// Exact `(host_key, path, query)` -> candidate indices sorted by precedence.
    #[allow(clippy::disallowed_types)]
    pub exact_line: HashMap<u64, SmallVec<[u32; 2]>, BuildPrehashed>,
    /// Radix router for host-agnostic parameterized routes (`/users/{id}`).
    pub radix_any_host: Option<matchit::Router<SmallVec<[u32; 2]>>>,
    /// Radix routers partitioned by normalized exact host.
    pub radix_by_host: FxHashMap<LeanString, matchit::Router<SmallVec<[u32; 2]>>>,
    /// Lowest precedence rank present in either radix router (`u32::MAX` if empty).
    pub min_radix_precedence: u32,
    /// Compiled `RegexSet` for pure-regex Tier 3 mocks (single DFA scan skips non-matches).
    pub regex_set: Option<regex::RegexSet>,
    /// Pattern index -> precedence index in `all_sorted` (ascending precedence order).
    pub regex_pattern_to_mock: Vec<u32>,
    /// Patterns of `regex_set` that must not be tried on `path?query`.
    pub regex_path_only: Vec<bool>,
    /// Lowest precedence rank in `regex_set` (`u32::MAX` if empty).
    pub min_regex_precedence: u32,
    /// The globs of pure-glob Tier 3 mocks.
    pub glob_set: Option<GlobIndex>,
    /// Pattern index -> precedence index in `all_sorted` (ascending precedence order).
    pub glob_pattern_to_mock: Vec<u32>,
    /// Lowest precedence rank in `glob_set` (`u32::MAX` if empty).
    pub min_glob_precedence: u32,
    /// Remaining non-exact/non-radix/non-set mocks in ascending precedence order.
    pub dynamic: Vec<u32>,
    /// Lowest precedence rank in `dynamic` (`u32::MAX` if empty).
    pub min_dynamic_precedence: u32,
    /// Lowest precedence rank across all Tier 3 structures (`regex_set`, `glob_set`, `dynamic`).
    pub min_tier3_precedence: u32,
    /// True if any mock in this bucket has query matchers.
    pub any_query_matchers: bool,
    /// True if any mock in this bucket inspects JSON body (GraphQL or JsonPath/JsonEquals).
    pub any_json_body_matchers: bool,
}

impl Default for MethodBucket {
    fn default() -> Self {
        Self {
            #[allow(clippy::disallowed_types)]
            exact_path: HashMap::with_hasher(BuildPrehashed::default()),
            #[allow(clippy::disallowed_types)]
            exact_line: HashMap::with_hasher(BuildPrehashed::default()),
            radix_any_host: None,
            radix_by_host: FxHashMap::default(),
            min_radix_precedence: u32::MAX,
            regex_set: None,
            regex_pattern_to_mock: Vec::new(),
            regex_path_only: Vec::new(),
            min_regex_precedence: u32::MAX,
            glob_set: None,
            glob_pattern_to_mock: Vec::new(),
            min_glob_precedence: u32::MAX,
            dynamic: Vec::new(),
            min_dynamic_precedence: u32::MAX,
            min_tier3_precedence: u32::MAX,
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
    /// Those that are switched off, by priority: a report of what matched has them too.
    pub disabled_defs: Vec<Arc<MockDefinition>>,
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
            disabled_defs: Vec::new(),
            buckets: std::array::from_fn(|_| MethodBucket::default()),
            has_conditional_mocks: false,
            has_body_dependent_mocks: false,
            has_header_dependent_mocks: false,
            has_host_dependent_mocks: false,
            has_href_regex_mocks: false,
            host_scope: HostScope::Empty,
        }
    }

    /// Whether any enabled mock in this snapshot reads or matches the request body.
    #[must_use]
    #[inline]
    pub fn has_body_dependent_mocks(&self) -> bool {
        self.has_body_dependent_mocks
    }

    /// Compile a fresh immutable routing snapshot from already-sorted enabled mocks.
    pub fn build<F, R>(
        epoch: u64,
        sorted_mocks: Vec<Arc<MockDefinition>>,
        mut counter_for: F,
        mut remaining_for: R,
    ) -> Self
    where
        F: FnMut(&LeanString) -> Arc<AtomicU64>,
        R: FnMut(&MockDefinition) -> Option<Arc<AtomicU32>>,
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

            let matches_on_body = mock.request.body_matcher.is_some()
                || mock.request.graphql_matcher.is_some()
                || mock.request.mcp_matcher.is_some()
                || mock.request.ai_matcher.is_some();
            let response_reads_body = match &mock.response.body {
                crate::types::BodySource::Template { .. } => mock.response.context_uses_body,
                crate::types::BodySource::Handler { needs, .. } => needs.body,
                crate::types::BodySource::ForeignHandler(_) => true,
                _ => false,
            };
            let streaming_or_patch_reads_body = mock.streaming.is_some()
                || mock.request_transforms.is_some()
                || matches!(mock.response.mode, crate::types::ResponseMode::Patch { .. });
            if matches_on_body || response_reads_body || streaming_or_patch_reads_body {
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
                || mock.request.mcp_matcher.is_some()
                || mock.request.ai_matcher.is_some()
                || mock
                    .request
                    .body_matcher
                    .as_ref()
                    .is_some_and(BodyMatcher::needs_json);

            let compiled_headers = compile_static_headers(&mock);
            let match_count = counter_for(&mock.id);
            let remaining_uses = remaining_for(&mock);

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
                // Classify host keys:
                // - None => host-agnostic (`[""]`)
                // - Exact / ExactOrigin / AnyOf(exact/origin) => exact routing keys
                // - Wildcard / Regex (or AnyOf containing them) => dynamic list
                let host_keys: Option<SmallVec<[LeanString; 2]>> = match &mock.request.host {
                    None => Some(smallvec::smallvec![LeanString::from_static_str("")]),
                    Some(hm) => hm.exact_routing_keys(),
                };

                // Classify URL patterns for routing placement.
                let placement = classify_url_placement(&mock, host_keys);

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
                        Placement::Exact { hosts, patterns } => {
                            for host in hosts {
                                for (path, query) in patterns {
                                    if let Some(q) = query {
                                        let hash = exact_line_hash(host.as_str(), path, q);
                                        let entry = bucket.exact_line.entry(hash).or_default();
                                        if entry.last().copied() != Some(precedence) {
                                            entry.push(precedence);
                                        }
                                    } else {
                                        let hash = exact_path_hash(host.as_str(), path);
                                        let entry = bucket.exact_path.entry(hash).or_default();
                                        if entry.last().copied() != Some(precedence) {
                                            entry.push(precedence);
                                        }
                                    }
                                }
                            }
                        }
                        Placement::Radix { hosts, route } => {
                            for host in hosts {
                                if host.is_empty() {
                                    if let Some(map) = radix_any_by_bucket.get_mut(slot) {
                                        let entry = map.entry(route.clone()).or_default();
                                        if entry.last().copied() != Some(precedence) {
                                            entry.push(precedence);
                                        }
                                    }
                                } else if let Some(host_map) = radix_host_entries.get_mut(slot) {
                                    let entry = host_map
                                        .entry(host.clone())
                                        .or_default()
                                        .entry(route.clone())
                                        .or_default();
                                    if entry.last().copied() != Some(precedence) {
                                        entry.push(precedence);
                                    }
                                }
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
                remaining_uses,
                compiled_headers,
                is_conditional,
            });
        }

        // Build matchit::Router instances for each bucket. A route that conflicts
        // with another, or shares paths with one of a different shape, goes into
        // `bucket.dynamic` instead (re-sorted by precedence).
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
                let overlaps = overlapping_routes(entries.iter().map(|(route, _)| route.as_str()));
                for ((route, idxs), overlaps) in entries.into_iter().zip(overlaps) {
                    let first = idxs.first().copied().unwrap_or(u32::MAX);
                    if !overlaps && router.insert(route, idxs.clone()).is_ok() {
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
                    let overlaps =
                        overlapping_routes(entries.iter().map(|(route, _)| route.as_str()));
                    for ((route, idxs), overlaps) in entries.into_iter().zip(overlaps) {
                        let first = idxs.first().copied().unwrap_or(u32::MAX);
                        if !overlaps && router.insert(route, idxs.clone()).is_ok() {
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
            }

            // Compile Tier 3 RegexSet + GlobSet for fast multi-pattern rejection.
            if !bucket.dynamic.is_empty() {
                let raw_dynamic = std::mem::take(&mut bucket.dynamic);
                let mut regex_sources: Vec<&str> = Vec::new();
                let mut regex_to_mock: Vec<u32> = Vec::new();
                let mut regex_path_only: Vec<bool> = Vec::new();
                let mut globs: Vec<globset::GlobMatcher> = Vec::new();
                let mut glob_to_mock: Vec<u32> = Vec::new();
                let mut other_dynamic: Vec<u32> = Vec::new();

                for idx in raw_dynamic {
                    let Some(compiled) = all_sorted.get(idx as usize) else {
                        continue;
                    };
                    let patterns = &compiled.mock.request.url_patterns;
                    if !patterns.is_empty()
                        && patterns.iter().all(|p| matches!(p, UrlPattern::Regex(_)))
                    {
                        for p in patterns {
                            if let UrlPattern::Regex(re) = p {
                                regex_sources.push(re.as_str());
                                regex_to_mock.push(idx);
                                regex_path_only.push(p.matches_path_only());
                            }
                        }
                    } else if !patterns.is_empty()
                        && patterns.iter().all(|p| matches!(p, UrlPattern::Glob(_)))
                    {
                        for p in patterns {
                            if let UrlPattern::Glob(g) = p {
                                globs.push(g.clone());
                                glob_to_mock.push(idx);
                            }
                        }
                    } else {
                        other_dynamic.push(idx);
                    }
                }

                if !regex_sources.is_empty() {
                    if let Ok(set) = regex::RegexSet::new(&regex_sources) {
                        bucket.min_regex_precedence =
                            regex_to_mock.first().copied().unwrap_or(u32::MAX);
                        bucket.regex_pattern_to_mock = regex_to_mock;
                        bucket.regex_path_only = regex_path_only;
                        bucket.regex_set = Some(set);
                    } else {
                        other_dynamic.extend(regex_to_mock);
                    }
                }

                if !glob_to_mock.is_empty() {
                    if let Ok(set) = GlobIndex::new(globs) {
                        bucket.min_glob_precedence =
                            glob_to_mock.first().copied().unwrap_or(u32::MAX);
                        bucket.glob_pattern_to_mock = glob_to_mock;
                        bucket.glob_set = Some(set);
                    } else {
                        other_dynamic.extend(glob_to_mock);
                    }
                }

                other_dynamic.sort_unstable();
                other_dynamic.dedup();
                bucket.min_dynamic_precedence = other_dynamic.first().copied().unwrap_or(u32::MAX);
                bucket.dynamic = other_dynamic;
                bucket.min_tier3_precedence = bucket
                    .min_regex_precedence
                    .min(bucket.min_glob_precedence)
                    .min(bucket.min_dynamic_precedence);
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
            disabled_defs: Vec::new(),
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
        hosts: SmallVec<[LeanString; 2]>,
        patterns: SmallVec<[(&'a str, Option<&'a str>); 1]>,
    },
    Radix {
        hosts: SmallVec<[LeanString; 2]>,
        route: String,
    },
    Dynamic,
}

fn classify_url_placement(
    mock: &MockDefinition,
    host_keys: Option<SmallVec<[LeanString; 2]>>,
) -> Placement<'_> {
    let Some(hosts) = host_keys else {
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
        return Placement::Exact { hosts, patterns };
    }

    // Single parameterized regex convertible to a matchit radix route => Tier 2!
    if mock.request.url_patterns.len() == 1
        && let Some(UrlPattern::Regex(re)) = mock.request.url_patterns.first()
        && let Some(route) = regex_to_matchit_route(re.as_str())
    {
        return Placement::Radix { hosts, route };
    }

    Placement::Dynamic
}

#[derive(Default)]
struct ShapeNode<'a> {
    literals: FxHashMap<&'a str, usize>,
    param: Option<usize>,
    ends_route: bool,
}

/// For each `matchit` route, whether some path also matches a route of another
/// shape in the list (`/a/{x}/c` and `/a/b/{y}` share `/a/b/c`).
///
/// `matchit` answers with one route, the one with the earlier literal. Which
/// mock wins is decided by priority, so such routes cannot live in a router.
fn overlapping_routes<'a>(routes: impl Iterator<Item = &'a str>) -> Vec<bool> {
    let shapes: Vec<Vec<Option<&str>>> = routes
        .map(|route| {
            route
                .split('/')
                .map(|segment| (!segment.starts_with('{')).then_some(segment))
                .collect()
        })
        .collect();
    let mut nodes = vec![ShapeNode::default()];
    for shape in &shapes {
        let mut at = 0usize;
        for segment in shape {
            let fresh = nodes.len();
            let Some(node) = nodes.get_mut(at) else {
                break;
            };
            at = match segment {
                Some(literal) => *node.literals.entry(literal).or_insert(fresh),
                None => *node.param.get_or_insert(fresh),
            };
            if at == fresh {
                nodes.push(ShapeNode::default());
            }
        }
        if let Some(node) = nodes.get_mut(at) {
            node.ends_route = true;
        }
    }
    shapes
        .iter()
        .map(|shape| {
            let mut stack = vec![(0usize, shape.as_slice(), false)];
            while let Some((at, rest, differs)) = stack.pop() {
                let Some(node) = nodes.get(at) else {
                    continue;
                };
                let Some((segment, rest)) = rest.split_first() else {
                    if node.ends_route && differs {
                        return true;
                    }
                    continue;
                };
                if let Some(literal) = segment {
                    stack.extend(node.param.map(|next| (next, rest, true)));
                    stack.extend(node.literals.get(literal).map(|&n| (n, rest, differs)));
                } else {
                    stack.extend(node.param.map(|next| (next, rest, differs)));
                    stack.extend(node.literals.values().map(|&next| (next, rest, true)));
                }
            }
            false
        })
        .collect()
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

/// Verify that a Tier 1 candidate actually matches the requested host/scheme and
/// exact path/line (guards against 64-bit hash collisions and verifies `ExactOrigin`
/// scheme + verbatim port).
#[inline]
pub fn verify_exact_candidate(
    mock: &MockDefinition,
    raw_host: Option<&str>,
    scheme: Option<&str>,
    path: &str,
    query: Option<&str>,
) -> bool {
    if !matches_host_and_scheme(mock, raw_host, scheme) {
        return false;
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

/// Verify host (and scheme for `ExactOrigin`) match for a mock against raw request host/scheme.
#[inline]
pub fn matches_host_and_scheme(
    mock: &MockDefinition,
    raw_host: Option<&str>,
    scheme: Option<&str>,
) -> bool {
    match &mock.request.host {
        None => true,
        Some(hm) => hm.matches_request(raw_host, scheme),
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
