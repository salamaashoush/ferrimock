//! Why a request matched — or didn't.
//!
//! [`MockMatcher::explain`] re-runs a request against every mock, criterion by
//! criterion, and reports which ones passed. Unmatched requests get a ranked
//! list of near misses: the mocks that came closest and the exact criterion
//! that rejected them.
//!
//! Every criterion is evaluated through the same predicates the matcher uses on
//! the hot path, so an explanation can never disagree with a real match.

use crate::types::{
    BodyMatcher, GraphQLMatcher, HeaderMatchPattern, MockDefinition, QueryMatchPattern, UrlPattern,
};
use http::{HeaderMap, Method};
use std::fmt;
use std::sync::Arc;

use super::matcher::MockMatcher;

/// Longest body/value excerpt quoted in an outcome before truncation.
const MAX_EXCERPT: usize = 120;

/// A single matching criterion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Criterion {
    /// HTTP method.
    Method,
    /// Host / authority matcher.
    Host,
    /// URL pattern.
    Url,
    /// One header matcher, by header name.
    Header(String),
    /// One query parameter matcher, by parameter name.
    Query(String),
    /// Request body matcher.
    Body,
    /// GraphQL operation matcher.
    GraphQl,
    /// MCP JSON-RPC matcher.
    Mcp,
    /// AI / LLM request matcher.
    Ai,
}

impl fmt::Display for Criterion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Method => f.write_str("method"),
            Self::Host => f.write_str("host"),
            Self::Url => f.write_str("url"),
            Self::Header(name) => write!(f, "header {name}"),
            Self::Query(name) => write!(f, "query {name}"),
            Self::Body => f.write_str("body"),
            Self::GraphQl => f.write_str("graphql"),
            Self::Mcp => f.write_str("mcp"),
            Self::Ai => f.write_str("ai"),
        }
    }
}

/// The verdict on one criterion, with both sides of the comparison so a reader
/// can see the difference without re-deriving it.
#[derive(Debug, Clone)]
pub struct CriterionOutcome {
    /// Which criterion this is.
    pub criterion: Criterion,
    /// Whether the request satisfied it.
    pub passed: bool,
    /// What the mock requires.
    pub expected: String,
    /// What the request carried.
    pub actual: String,
}

impl fmt::Display for CriterionOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.passed {
            write!(f, "{} matches {}", self.criterion, self.expected)
        } else {
            write!(
                f,
                "{} expected {}, got {}",
                self.criterion, self.expected, self.actual
            )
        }
    }
}

/// One mock evaluated against the request.
#[derive(Debug, Clone)]
pub struct MatchAttempt {
    /// Mock id.
    pub mock_id: String,
    /// Match priority (higher wins).
    pub priority: u32,
    /// Whether the mock is currently enabled. A disabled mock never matches,
    /// however well its criteria line up — a consumed `once` mock lands here.
    pub enabled: bool,
    /// Every criterion the mock declares, in evaluation order.
    pub outcomes: Vec<CriterionOutcome>,
    /// URL captures, populated only when every criterion passed.
    pub captures: rustc_hash::FxHashMap<String, String>,
    /// How many leading path segments this mock's URL shares with the request.
    ///
    /// Ranking near misses on failure counts alone leaves every mock in a real
    /// corpus tied — they all reject the request on its URL and nothing else —
    /// so the "closest" one would be whichever happened to be registered first.
    /// Naming an unrelated mock is worse than naming none.
    pub shared_path_segments: usize,
}

impl MatchAttempt {
    /// Whether this mock would serve the request.
    #[must_use]
    pub fn matched(&self) -> bool {
        self.enabled && self.outcomes.iter().all(|o| o.passed)
    }

    /// How many criteria the request satisfied.
    #[must_use]
    pub fn passed_count(&self) -> usize {
        self.outcomes.iter().filter(|o| o.passed).count()
    }

    /// The criteria that rejected the request.
    pub fn failures(&self) -> impl Iterator<Item = &CriterionOutcome> {
        self.outcomes.iter().filter(|o| !o.passed)
    }
}

impl fmt::Display for MatchAttempt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} (priority {})", self.mock_id, self.priority)?;
        if !self.enabled {
            f.write_str(" [disabled]")?;
        }
        let failures: Vec<String> = self.failures().map(ToString::to_string).collect();
        if failures.is_empty() {
            if self.enabled {
                f.write_str(": all criteria match")
            } else {
                f.write_str(": all criteria match but the mock is disabled")
            }
        } else {
            write!(f, ": {}", failures.join("; "))
        }
    }
}

/// The full evaluation of one request against the registry.
#[derive(Debug, Clone)]
pub struct MatchReport {
    /// The request line, for rendering.
    pub request: String,
    /// Every mock considered, in the order the matcher would consider them.
    pub attempts: Vec<MatchAttempt>,
}

impl MatchReport {
    /// The mock that serves this request, if any.
    #[must_use]
    pub fn matched(&self) -> Option<&MatchAttempt> {
        self.attempts.iter().find(|a| a.matched())
    }

    /// The mocks that came closest, best first: fewest failed criteria, then
    /// most satisfied, then most path in common with the request, then highest
    /// priority. Only non-matching mocks appear.
    ///
    /// Path overlap decides before priority because in a real corpus every mock
    /// rejects a missed request on its URL alone, leaving the earlier keys tied
    /// across the whole registry.
    #[must_use]
    pub fn near_misses(&self, limit: usize) -> Vec<&MatchAttempt> {
        let mut candidates: Vec<&MatchAttempt> =
            self.attempts.iter().filter(|a| !a.matched()).collect();
        candidates.sort_by_key(|a| {
            (
                a.failures().count(),
                std::cmp::Reverse(a.passed_count()),
                std::cmp::Reverse(a.shared_path_segments),
                std::cmp::Reverse(a.priority),
            )
        });
        candidates.truncate(limit);
        candidates
    }

    /// A one-line explanation suitable for a log or a 404 body.
    #[must_use]
    pub fn summary(&self) -> String {
        if let Some(matched) = self.matched() {
            return format!("{} matched mock {}", self.request, matched.mock_id);
        }
        if self.attempts.is_empty() {
            return format!("{} matched no mock (registry is empty)", self.request);
        }
        match self.near_misses(1).first() {
            Some(closest) => format!("{} matched no mock; closest: {closest}", self.request),
            None => format!("{} matched no mock", self.request),
        }
    }
}

fn excerpt(value: &str) -> String {
    let trimmed: String = value.chars().take(MAX_EXCERPT).collect();
    if trimmed.len() < value.len() {
        format!("{trimmed}…")
    } else {
        trimmed
    }
}

fn quote(value: &str) -> String {
    format!("\"{}\"", excerpt(value))
}

fn describe_host_matcher(matcher: &crate::types::HostMatcher) -> String {
    match matcher {
        crate::types::HostMatcher::Exact(h) => quote(h.as_str()),
        crate::types::HostMatcher::ExactOrigin { scheme, authority } => match scheme {
            Some(s) => quote(&format!("{s}://{authority}")),
            None => quote(authority.as_str()),
        },
        crate::types::HostMatcher::AnyOf(list) => list
            .iter()
            .map(describe_host_matcher)
            .collect::<Vec<_>>()
            .join(" or "),
        crate::types::HostMatcher::Wildcard { suffix } => format!("*{suffix}"),
        crate::types::HostMatcher::Regex(re) => format!("~/{}/", re.as_str()),
    }
}

fn describe_header_pattern(pattern: &HeaderMatchPattern) -> String {
    match pattern {
        HeaderMatchPattern::Exact(value) => quote(value),
        HeaderMatchPattern::Regex(re) => format!("regex {}", quote(re.as_str())),
        HeaderMatchPattern::Present => "any value".to_string(),
        HeaderMatchPattern::Absent => "no value".to_string(),
    }
}

fn describe_query_pattern(pattern: &QueryMatchPattern) -> String {
    match pattern {
        QueryMatchPattern::Exact(value) => quote(value),
        QueryMatchPattern::Regex(re) => format!("regex {}", quote(re.as_str())),
        QueryMatchPattern::Present => "any value".to_string(),
        QueryMatchPattern::Absent => "no value".to_string(),
    }
}

fn describe_body_matcher(matcher: &BodyMatcher) -> String {
    match matcher {
        BodyMatcher::Contains(s) => format!("contains {}", quote(s)),
        BodyMatcher::Regex(re) => format!("regex {}", quote(re.as_str())),
        BodyMatcher::JsonPath { path, value } => {
            format!(
                "json path {} = {}",
                quote(path),
                excerpt(&value.to_string())
            )
        }
        BodyMatcher::JsonEquals(value) => format!("json equals {}", excerpt(&value.to_string())),
        BodyMatcher::Form(form) => form.to_string(),
        BodyMatcher::All(matchers) => matchers
            .iter()
            .map(describe_body_matcher)
            .collect::<Vec<_>>()
            .join(" AND "),
    }
}

fn describe_graphql_matcher(matcher: &GraphQLMatcher) -> String {
    if matcher.match_any {
        return "any operation".to_string();
    }
    let mut parts = Vec::new();
    if let Some(name) = &matcher.operation_name {
        parts.push(format!("operation {}", quote(name)));
    }
    if let Some(re) = &matcher.operation_name_regex {
        parts.push(format!("operation regex {}", quote(re.as_str())));
    }
    if let Some(kind) = matcher.operation_type {
        parts.push(format!("type {kind:?}").to_lowercase());
    }
    if !matcher.variable_matchers.is_empty() {
        let mut names: Vec<&str> = matcher
            .variable_matchers
            .keys()
            .map(String::as_str)
            .collect();
        names.sort_unstable();
        parts.push(format!("variables {}", names.join(", ")));
    }
    if matcher.introspection_matcher.is_some() {
        parts.push("introspection".to_string());
    }
    if parts.is_empty() {
        "any operation".to_string()
    } else {
        parts.join(" + ")
    }
}

fn header_value(headers: &HeaderMap, name: &http::HeaderName) -> String {
    headers.get(name).map_or_else(
        || "(absent)".to_string(),
        |value| {
            value
                .to_str()
                .map_or_else(|_| "(non-utf8)".to_string(), quote)
        },
    )
}

fn body_excerpt(body: Option<&[u8]>) -> String {
    match body {
        None => "(no body)".to_string(),
        Some(bytes) => std::str::from_utf8(bytes)
            .map_or_else(|_| format!("({} bytes, non-utf8)", bytes.len()), quote),
    }
}

/// A request as every mock is asked about it.
struct Probe<'a> {
    method: &'a Method,
    path: &'a str,
    query: Option<&'a str>,
    headers: &'a HeaderMap,
    body: Option<&'a [u8]>,
    host: Option<&'a str>,
    parsed_query: rustc_hash::FxHashMap<String, String>,
    parsed_body_json: Option<serde_json::Value>,
}

impl<'a> Probe<'a> {
    fn new(
        method: &'a Method,
        path: &'a str,
        query: Option<&'a str>,
        headers: &'a HeaderMap,
        body: Option<&'a [u8]>,
    ) -> Self {
        Self {
            method,
            path,
            query,
            headers,
            body,
            host: headers
                .get(http::header::HOST)
                .and_then(|host| host.to_str().ok()),
            parsed_query: crate::types::QueryMatcher::parse_query(query),
            parsed_body_json: body.and_then(|body| serde_json::from_slice(body).ok()),
        }
    }

    fn line(&self) -> String {
        match self.query {
            Some(query) if !query.is_empty() => format!("{} {}?{query}", self.method, self.path),
            _ => format!("{} {}", self.method, self.path),
        }
    }
}

/// One thing that a mock asks of a request.
enum Check<'m> {
    Method,
    Host(&'m crate::types::HostMatcher),
    Url,
    Header(&'m crate::types::HeaderMatcher),
    Query(&'m crate::types::QueryMatcher),
    GraphQl(&'m GraphQLMatcher),
    Mcp(&'m crate::types::McpMatcher),
    Ai(&'m crate::types::AiMatcher),
    Body(&'m BodyMatcher),
}

/// Whether, and in how much, a mock failed to match. The least is the closest.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct Distance {
    failed: usize,
    passed: std::cmp::Reverse<usize>,
    shared_path_segments: std::cmp::Reverse<usize>,
    priority: std::cmp::Reverse<u32>,
}

/// Every check a mock declares, in evaluation order.
fn checks(mock: &MockDefinition) -> impl Iterator<Item = Check<'_>> {
    let request = &mock.request;
    std::iter::once(Check::Method)
        .chain(request.host.as_ref().map(Check::Host))
        .chain(std::iter::once(Check::Url))
        .chain(request.header_matchers.iter().map(Check::Header))
        .chain(request.query_matchers.iter().map(Check::Query))
        .chain(request.graphql_matcher.as_ref().map(Check::GraphQl))
        .chain(request.mcp_matcher.as_ref().map(Check::Mcp))
        .chain(request.ai_matcher.as_ref().map(Check::Ai))
        .chain(request.body_matcher.as_ref().map(Check::Body))
}

impl MockMatcher {
    /// Evaluate a request against every mock and report criterion by criterion.
    ///
    /// Diagnostics only: unlike [`MockMatcher::find_match`] this never consumes
    /// a `once` mock, records a call, or touches the match cache.
    #[must_use]
    pub fn explain(
        &self,
        method: &Method,
        path: &str,
        query: Option<&str>,
        headers: &HeaderMap,
        body: Option<&[u8]>,
    ) -> MatchReport {
        let probe = Probe::new(method, path, query, headers, body);
        let snapshot = self.registry().snapshot();
        let mocks = snapshot
            .all_sorted_defs
            .iter()
            .chain(&snapshot.disabled_defs);
        MatchReport {
            request: probe.line(),
            attempts: mocks.map(|mock| self.explain_mock(mock, &probe)).collect(),
        }
    }

    /// [`Self::explain`] with the mock that matches, if one does, and only the `limit`
    /// that came closest, best first. The others are looked at and not written about, so
    /// that a server can say it of every request that nothing answers.
    #[must_use]
    pub fn explain_closest(
        &self,
        method: &Method,
        path: &str,
        query: Option<&str>,
        headers: &HeaderMap,
        body: Option<&[u8]>,
        limit: usize,
    ) -> MatchReport {
        let probe = Probe::new(method, path, query, headers, body);
        let snapshot = self.registry().snapshot();
        let mut matched = None;
        let mut closest: Vec<(Distance, &Arc<MockDefinition>)> = Vec::with_capacity(limit + 1);
        for mock in snapshot
            .all_sorted_defs
            .iter()
            .chain(&snapshot.disabled_defs)
        {
            let farthest = (closest.len() >= limit)
                .then(|| closest.last().map_or(0, |(distance, _)| distance.failed));
            let (mut passed, mut failed) = (0, 0);
            for check in checks(mock) {
                if self.passes(mock, &check, &probe) {
                    passed += 1;
                } else {
                    failed += 1;
                    if farthest.is_some_and(|most| failed > most) {
                        break;
                    }
                }
            }
            if failed == 0 && mock.enabled {
                matched.get_or_insert(mock);
                continue;
            }
            if farthest.is_some_and(|most| failed > most) {
                continue;
            }
            let distance = Distance {
                failed,
                passed: std::cmp::Reverse(passed),
                shared_path_segments: std::cmp::Reverse(shared_path_segments(mock, path)),
                priority: std::cmp::Reverse(mock.priority),
            };
            // Behind those that are as close, which come first in the registry.
            let place = closest.partition_point(|(other, _)| *other <= distance);
            if place < limit {
                closest.insert(place, (distance, mock));
                closest.truncate(limit);
            }
        }
        let mocks = matched
            .into_iter()
            .chain(closest.iter().map(|(_, mock)| *mock));
        MatchReport {
            request: probe.line(),
            attempts: mocks.map(|mock| self.explain_mock(mock, &probe)).collect(),
        }
    }

    fn passes(&self, mock: &MockDefinition, check: &Check<'_>, probe: &Probe<'_>) -> bool {
        let json = probe.parsed_body_json.as_ref();
        match check {
            Check::Method => self.matches_method(mock, probe.method),
            Check::Host(matcher) => probe.host.is_some_and(|host| matcher.matches(host)),
            Check::Url => self.matches_url(mock, probe.path, probe.query, probe.host, None),
            Check::Header(matcher) => matcher.matches(probe.headers),
            Check::Query(matcher) => matcher.matches_parsed(&probe.parsed_query),
            Check::GraphQl(_) => self.matches_graphql(mock, probe.body, json),
            Check::Mcp(matcher) => matcher.matches(probe.method, json),
            Check::Ai(matcher) => matcher.matches(probe.path, probe.query, json),
            Check::Body(_) => self.matches_body(mock, probe.body, json),
        }
    }

    /// The criterion, what the mock requires and what the request carried.
    fn describe(
        mock: &MockDefinition,
        check: &Check<'_>,
        probe: &Probe<'_>,
    ) -> (Criterion, String, String) {
        let json = probe.parsed_body_json.as_ref();
        let absent = || "(absent)".to_string();
        let any_or = |parts: Vec<String>, any: &str, between: &str| {
            if parts.is_empty() {
                any.to_string()
            } else {
                parts.join(between)
            }
        };
        match check {
            Check::Method => {
                let methods = mock.request.methods.iter().map(ToString::to_string);
                (
                    Criterion::Method,
                    any_or(methods.collect(), "any method", ", "),
                    probe.method.to_string(),
                )
            }
            Check::Host(matcher) => (
                Criterion::Host,
                describe_host_matcher(matcher),
                probe.host.map_or_else(absent, quote),
            ),
            Check::Url => {
                let patterns = mock.request.url_patterns.iter().map(ToString::to_string);
                (
                    Criterion::Url,
                    any_or(patterns.collect(), "any url", " or "),
                    quote(probe.path),
                )
            }
            Check::Header(matcher) => (
                Criterion::Header(matcher.name.to_string()),
                describe_header_pattern(&matcher.pattern),
                header_value(probe.headers, &matcher.name),
            ),
            Check::Query(matcher) => (
                Criterion::Query(matcher.name.clone()),
                describe_query_pattern(&matcher.pattern),
                probe
                    .parsed_query
                    .get(&matcher.name)
                    .map_or_else(absent, |value| quote(value)),
            ),
            Check::GraphQl(matcher) => (
                Criterion::GraphQl,
                describe_graphql_matcher(matcher),
                json.and_then(|json| json.get("query"))
                    .and_then(serde_json::Value::as_str)
                    .and_then(Self::operation_name_from_query)
                    .map_or_else(|| "(no operation)".to_string(), quote),
            ),
            Check::Mcp(matcher) => (
                Criterion::Mcp,
                matcher.describe(),
                crate::types::McpMatcher::describe_actual(probe.method, json),
            ),
            Check::Ai(matcher) => (
                Criterion::Ai,
                matcher.describe(),
                crate::types::AiMatcher::describe_actual(probe.path, probe.query, json),
            ),
            Check::Body(matcher) => (
                Criterion::Body,
                describe_body_matcher(matcher),
                body_excerpt(probe.body),
            ),
        }
    }

    fn explain_mock(&self, mock: &MockDefinition, probe: &Probe<'_>) -> MatchAttempt {
        let outcomes: Vec<CriterionOutcome> = checks(mock)
            .map(|check| {
                let (criterion, expected, actual) = Self::describe(mock, &check, probe);
                CriterionOutcome {
                    criterion,
                    passed: self.passes(mock, &check, probe),
                    expected,
                    actual,
                }
            })
            .collect();

        let mut captures = rustc_hash::FxHashMap::default();
        if outcomes.iter().all(|outcome| outcome.passed) {
            captures = self.extract_url_captures(mock, probe.path);
            let matcher = mock.request.mcp_matcher.as_ref();
            captures.extend(
                matcher
                    .and_then(|matcher| {
                        matcher.matches_with_captures(probe.method, probe.parsed_body_json.as_ref())
                    })
                    .into_iter()
                    .flatten(),
            );
        }

        MatchAttempt {
            mock_id: mock.id.to_string(),
            priority: mock.priority,
            enabled: mock.enabled,
            outcomes,
            captures,
            shared_path_segments: shared_path_segments(mock, probe.path),
        }
    }
}

/// The most leading path segments any of a mock's URL patterns shares with the
/// request. Patterns are compared on their literal text, which is what makes
/// `/api/activity` rank above `/api/app-version`
/// for a request to `/api/activity?cursor=…`.
fn shared_path_segments(mock: &MockDefinition, path: &str) -> usize {
    mock.request
        .url_patterns
        .iter()
        .map(|pattern| {
            let literal = match pattern {
                UrlPattern::Exact(s) | UrlPattern::Prefix(s) | UrlPattern::Suffix(s) => s.as_str(),
                UrlPattern::Regex(re) | UrlPattern::HrefRegex(re) => {
                    return re.shared_segments(path);
                }
                UrlPattern::Glob(g) => g.glob().glob(),
            };
            // A recorded pattern may carry the query it was captured with; only
            // the path takes part in the comparison.
            let literal_path = literal.split('?').next().unwrap_or(literal);
            common_segments(literal_path, path)
        })
        .max()
        .unwrap_or(0)
}

fn common_segments(a: &str, b: &str) -> usize {
    a.trim_start_matches('/')
        .split('/')
        .zip(b.trim_start_matches('/').split('/'))
        .take_while(|(x, y)| x == y)
        .count()
}
