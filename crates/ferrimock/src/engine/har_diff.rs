//! Semantic HAR and MockCollection diff engine.
//!
//! Compares two API snapshots (HAR 1.2 archives and/or [`MockConfig`] collections)
//! endpoint-by-endpoint and reports:
//! - Added and removed endpoints
//! - HTTP status changes (flagging `2xx -> 4xx/5xx` transitions as breaking)
//! - Recursive JSON schema changes with RFC 6901 JSON Pointer paths (`/data/items/0/price`):
//!   removed fields, added fields, type changes, and nullability changes
//! - JSON & text value diffs, with optional suppression of volatile/dynamic values
//!   (UUIDs, timestamps, JWTs, ETags, request IDs, numeric IDs) powered by [`crate::type_detector`]
//! - Response header diffs (with configurable case-insensitive ignore set)
//! - Latency regressions above a configurable percentage threshold

use crate::Result;
use crate::config::{MockConfig, ResponseConfig, parse_har};
use crate::type_detector::{FieldType, TypeDetector, semantic};
use crate::types::normalize_host;
use base64::Engine as _;
use har::{Har, Spec, v1_2};
use rustc_hash::FxHashSet;
use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

/// Default percentage latency increase above which a regression is flagged.
pub const DEFAULT_LATENCY_REGRESSION_PCT: f64 = 50.0;

/// Default volatile/infrastructure response headers ignored during header diffing.
const DEFAULT_IGNORED_HEADERS: &[&str] = &[
    "date",
    "age",
    "etag",
    "expires",
    "last-modified",
    "server-timing",
    "x-request-id",
    "x-correlation-id",
    "x-trace-id",
    "x-amzn-requestid",
    "cf-ray",
    "content-length",
];

/// Canonical identity of an HTTP endpoint in a diff report.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct EndpointKey {
    /// Uppercase HTTP method (e.g. `GET`, `POST`).
    pub method: String,
    /// Optional normalized host/authority (e.g. `api.example.com`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// Normalized request path without query string (e.g. `/v1/users`).
    pub path: String,
}

impl EndpointKey {
    /// Construct a normalized [`EndpointKey`].
    #[must_use]
    pub fn new(method: impl Into<String>, host: Option<String>, path: impl Into<String>) -> Self {
        Self {
            method: method.into().to_ascii_uppercase(),
            host: host.map(|h| normalize_host(&h).into_owned()),
            path: path.into(),
        }
    }
}

impl fmt::Display for EndpointKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.host {
            Some(host) => write!(f, "{} {host}{}", self.method, self.path),
            None => write!(f, "{} {}", self.method, self.path),
        }
    }
}

/// Configuration options controlling semantic HAR / mock comparison.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiffOptions {
    /// Case-insensitive response header names to ignore when computing header diffs.
    pub ignore_headers: FxHashSet<String>,
    /// Suppress value diffs for fields detected as volatile/dynamic
    /// (UUIDs, ISO/Unix timestamps, JWTs/tokens, ETags, request IDs, numeric IDs)
    /// while still catching every schema and breaking change.
    pub ignore_volatile_values: bool,
    /// Percentage increase threshold above which latency regression is reported
    /// (e.g. `50.0` flags when candidate latency is >= 50% slower than baseline).
    pub latency_regression_pct: f64,
}

impl Default for DiffOptions {
    fn default() -> Self {
        let ignore_headers = DEFAULT_IGNORED_HEADERS
            .iter()
            .map(|h| (*h).to_string())
            .collect();
        Self {
            ignore_headers,
            ignore_volatile_values: false,
            latency_regression_pct: DEFAULT_LATENCY_REGRESSION_PCT,
        }
    }
}

/// Classification of a structural JSON schema difference.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SchemaChangeKind {
    /// Field existed in baseline response and was removed in candidate response (breaking).
    RemovedField,
    /// Field was added in candidate response (non-breaking).
    AddedField,
    /// JSON value type changed between baseline and candidate (breaking).
    TypeChanged { from: String, to: String },
    /// Field transitioned between nullable (`null`) and non-null
    /// (`false -> true` is breaking; `true -> false` is non-breaking).
    NullabilityChanged {
        was_nullable: bool,
        now_nullable: bool,
    },
}

/// A structural schema change at a specific RFC 6901 JSON Pointer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SchemaChange {
    /// RFC 6901 JSON Pointer (e.g. `"/data/items/0/price"`, or `""` for root).
    pub pointer: String,
    /// Specific kind of schema mutation.
    pub kind: SchemaChangeKind,
    /// Whether this schema change is backward-incompatible for API consumers.
    pub breaking: bool,
}

/// A same-type value change at a specific RFC 6901 JSON Pointer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValueDiff {
    /// RFC 6901 JSON Pointer (e.g. `"/data/items/0/price"`).
    pub pointer: String,
    /// Baseline value.
    pub left: JsonValue,
    /// Candidate value.
    pub right: JsonValue,
}

/// A response header difference between baseline and candidate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeaderDiff {
    /// Lowercased header name.
    pub name: String,
    /// Baseline header value (`None` if added).
    pub left: Option<String>,
    /// Candidate header value (`None` if removed).
    pub right: Option<String>,
}

/// Aggregated changes for a single matched endpoint.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EndpointDiff {
    /// Matched endpoint key.
    pub endpoint: EndpointKey,
    /// Status code transition `(left_status, right_status)` if changed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status_change: Option<(u16, u16)>,
    /// Structural JSON schema changes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub schema_changes: Vec<SchemaChange>,
    /// Non-structural value differences.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub value_diffs: Vec<ValueDiff>,
    /// Response header differences.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub header_diffs: Vec<HeaderDiff>,
    /// Latency regression `(left_ms, right_ms)` when increase exceeds `latency_regression_pct`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latency_delta_ms: Option<(f64, f64)>,
}

impl EndpointDiff {
    /// Returns `true` when no differences were recorded for this endpoint.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.status_change.is_none()
            && self.schema_changes.is_empty()
            && self.value_diffs.is_empty()
            && self.header_diffs.is_empty()
            && self.latency_delta_ms.is_none()
    }

    /// Number of breaking changes on this endpoint.
    #[must_use]
    pub fn breaking_count(&self) -> usize {
        let status_breaking = usize::from(
            self.status_change
                .is_some_and(|(l, r)| is_breaking_status_change(l, r)),
        );
        let schema_breaking = self.schema_changes.iter().filter(|c| c.breaking).count();
        status_breaking + schema_breaking
    }

    /// Returns `true` if this endpoint carries at least one breaking change.
    #[must_use]
    pub fn has_breaking_changes(&self) -> bool {
        self.breaking_count() > 0
    }
}

/// High-level summary counts for a [`DiffReport`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DiffSummary {
    pub left_endpoints: usize,
    pub right_endpoints: usize,
    pub added_endpoints: usize,
    pub removed_endpoints: usize,
    pub changed_endpoints: usize,
    pub unchanged_endpoints: usize,
    pub breaking_changes: usize,
    pub schema_changes: usize,
    pub value_diffs: usize,
    pub header_diffs: usize,
    pub latency_regressions: usize,
}

/// Complete semantic diff report comparing two API snapshots.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DiffReport {
    /// Endpoints present only in the candidate (right) snapshot.
    pub added: Vec<EndpointKey>,
    /// Endpoints present only in the baseline (left) snapshot (each counts as breaking).
    pub removed: Vec<EndpointKey>,
    /// Matched endpoints that changed between baseline and candidate.
    pub changed: Vec<EndpointDiff>,
    /// Total number of breaking changes across removed endpoints, breaking status
    /// transitions, and breaking schema changes.
    pub breaking_count: usize,
    /// Aggregate summary counts.
    pub summary: DiffSummary,
}

impl DiffReport {
    /// Returns `true` when both snapshots have zero differences.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.added.is_empty() && self.removed.is_empty() && self.changed.is_empty()
    }
}

/// Either a HAR 1.2 archive or a list of [`MockConfig`] definitions to diff.
#[derive(Debug, Clone)]
pub enum DiffSource {
    Har(Har),
    Mocks(Vec<MockConfig>),
}

/// Returns `true` when transitioning from `left` to `right` HTTP status is breaking
/// (a successful `2xx` endpoint regressing to a `4xx` or `5xx` error).
#[must_use]
pub fn is_breaking_status_change(left: u16, right: u16) -> bool {
    (200..300).contains(&left) && right >= 400
}

/// Parse two HAR JSON strings and compute their semantic [`DiffReport`].
pub fn diff_har_strs(left_har: &str, right_har: &str, options: &DiffOptions) -> Result<DiffReport> {
    let left = parse_har(left_har)?;
    let right = parse_har(right_har)?;
    diff_hars(&left, &right, options)
}

/// Compare two parsed [`Har`] archives and compute their semantic [`DiffReport`].
pub fn diff_hars(left: &Har, right: &Har, options: &DiffOptions) -> Result<DiffReport> {
    let left_map = snapshots_from_har(left)?;
    let right_map = snapshots_from_har(right)?;
    Ok(diff_snapshot_maps(left_map, right_map, options))
}

/// Compare two slices of [`MockConfig`] definitions (e.g. two mock collections).
#[must_use]
pub fn diff_mock_configs(
    left: &[MockConfig],
    right: &[MockConfig],
    options: &DiffOptions,
) -> DiffReport {
    let left_map = snapshots_from_mocks(left);
    let right_map = snapshots_from_mocks(right);
    diff_snapshot_maps(left_map, right_map, options)
}

/// Compare a baseline [`Har`] archive against a candidate [`MockConfig`] slice.
pub fn diff_har_vs_mocks(
    left_har: &Har,
    right_mocks: &[MockConfig],
    options: &DiffOptions,
) -> Result<DiffReport> {
    let left_map = snapshots_from_har(left_har)?;
    let right_map = snapshots_from_mocks(right_mocks);
    Ok(diff_snapshot_maps(left_map, right_map, options))
}

/// Compare a baseline [`MockConfig`] slice against a candidate [`Har`] archive.
pub fn diff_mocks_vs_har(
    left_mocks: &[MockConfig],
    right_har: &Har,
    options: &DiffOptions,
) -> Result<DiffReport> {
    let left_map = snapshots_from_mocks(left_mocks);
    let right_map = snapshots_from_har(right_har)?;
    Ok(diff_snapshot_maps(left_map, right_map, options))
}

/// Compare any combination of HAR archives and [`MockConfig`] collections.
pub fn diff_sources(
    left: &DiffSource,
    right: &DiffSource,
    options: &DiffOptions,
) -> Result<DiffReport> {
    let left_map = match left {
        DiffSource::Har(har) => snapshots_from_har(har)?,
        DiffSource::Mocks(mocks) => snapshots_from_mocks(mocks),
    };
    let right_map = match right {
        DiffSource::Har(har) => snapshots_from_har(har)?,
        DiffSource::Mocks(mocks) => snapshots_from_mocks(mocks),
    };
    Ok(diff_snapshot_maps(left_map, right_map, options))
}

// ---------------------------------------------------------------------------
// Internal snapshot representation & extraction
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum BodySnapshot {
    Json(JsonValue),
    Text(String),
    Binary(Vec<u8>),
    Empty,
}

#[derive(Debug, Clone)]
struct EndpointSnapshot {
    status: u16,
    headers: BTreeMap<String, String>,
    body: BodySnapshot,
    latency_ms: f64,
    sample_count: u32,
}

impl EndpointSnapshot {
    fn merge_sample(&mut self, next: Self) {
        let prev_n = f64::from(self.sample_count);
        let new_n = f64::from(self.sample_count.saturating_add(1));
        self.latency_ms = self.latency_ms.mul_add(prev_n, next.latency_ms) / new_n;
        self.sample_count = self.sample_count.saturating_add(1);
        self.status = next.status;
        self.headers = next.headers;
        self.body = next.body;
    }
}

fn snapshots_from_har(har: &Har) -> Result<BTreeMap<EndpointKey, EndpointSnapshot>> {
    let entries = match &har.log {
        Spec::V1_2(log) => &log.entries,
        Spec::V1_3(_) => return Err(crate::mp_err!("Unsupported HAR version (expected 1.2)")),
    };

    let mut map: BTreeMap<EndpointKey, EndpointSnapshot> = BTreeMap::new();
    for entry in entries {
        let Some(status) = u16::try_from(entry.response.status)
            .ok()
            .filter(|s| (100..=599).contains(s))
        else {
            continue;
        };
        if entry.request.url.starts_with("ws://") || entry.request.url.starts_with("wss://") {
            continue;
        }

        let key = endpoint_key_from_har_entry(entry);
        let snapshot = snapshot_from_har_entry(entry, status);
        match map.get_mut(&key) {
            Some(existing) => existing.merge_sample(snapshot),
            None => {
                map.insert(key, snapshot);
            }
        }
    }

    Ok(map)
}

fn endpoint_key_from_har_entry(entry: &v1_2::Entries) -> EndpointKey {
    let raw_url = &entry.request.url;
    let (host, path) = if let Ok(parsed) = url::Url::parse(raw_url)
        && let Some(host_str) = parsed.host_str()
    {
        let authority = match parsed.port() {
            Some(port) => format!("{host_str}:{port}"),
            None => host_str.to_string(),
        };
        (Some(authority), parsed.path().to_string())
    } else {
        let without_fragment = raw_url.split('#').next().unwrap_or(raw_url);
        let without_query = without_fragment
            .split('?')
            .next()
            .unwrap_or(without_fragment);
        (None, without_query.to_string())
    };

    EndpointKey::new(entry.request.method.as_str(), host, path)
}

fn snapshot_from_har_entry(entry: &v1_2::Entries, status: u16) -> EndpointSnapshot {
    let mut headers = BTreeMap::new();
    for h in &entry.response.headers {
        headers.insert(h.name.to_ascii_lowercase(), h.value.clone());
    }

    let body = extract_har_body(&entry.response.content);

    let latency_ms = if entry.time.is_finite() && entry.time > 0.0 {
        entry.time
    } else if entry.timings.wait.is_finite() && entry.timings.wait > 0.0 {
        entry.timings.wait
    } else {
        0.0
    };

    EndpointSnapshot {
        status,
        headers,
        body,
        latency_ms,
        sample_count: 1,
    }
}

fn extract_har_body(content: &v1_2::Content) -> BodySnapshot {
    let Some(text) = content.text.as_deref() else {
        return BodySnapshot::Empty;
    };
    if text.is_empty() {
        return BodySnapshot::Empty;
    }

    if content
        .encoding
        .as_deref()
        .is_some_and(|e| e.eq_ignore_ascii_case("base64"))
        && let Ok(decoded) = base64::engine::general_purpose::STANDARD.decode(text.trim())
    {
        if let Ok(utf8) = std::str::from_utf8(&decoded) {
            if let Ok(json) = serde_json::from_str::<JsonValue>(utf8) {
                return BodySnapshot::Json(json);
            }
            return BodySnapshot::Text(utf8.to_string());
        }
        return BodySnapshot::Binary(decoded);
    }

    if let Ok(json) = serde_json::from_str::<JsonValue>(text) {
        BodySnapshot::Json(json)
    } else {
        BodySnapshot::Text(text.to_string())
    }
}

fn snapshots_from_mocks(mocks: &[MockConfig]) -> BTreeMap<EndpointKey, EndpointSnapshot> {
    let mut map: BTreeMap<EndpointKey, EndpointSnapshot> = BTreeMap::new();
    for mock in mocks {
        if !mock.enabled {
            continue;
        }
        let Some(key) = endpoint_key_from_mock(mock) else {
            continue;
        };
        let snapshot = snapshot_from_mock(mock);
        match map.get_mut(&key) {
            Some(existing) => existing.merge_sample(snapshot),
            None => {
                map.insert(key, snapshot);
            }
        }
    }
    map
}

fn endpoint_key_from_mock(mock: &MockConfig) -> Option<EndpointKey> {
    let mc = mock.match_config.as_ref()?;
    let method = mc
        .method
        .as_deref()
        .or_else(|| mc.methods.first().map(String::as_str))
        .unwrap_or("GET");

    let raw_url = mc
        .url
        .as_deref()
        .or_else(|| mc.urls.first().map(String::as_str))?;

    let stripped = strip_url_pattern_prefix(raw_url);
    let (parsed_host, path) = if let Ok(parsed) = url::Url::parse(stripped)
        && let Some(host_str) = parsed.host_str()
    {
        let authority = match parsed.port() {
            Some(port) => format!("{host_str}:{port}"),
            None => host_str.to_string(),
        };
        (Some(authority), parsed.path().to_string())
    } else {
        let without_fragment = stripped.split('#').next().unwrap_or(stripped);
        let without_query = without_fragment
            .split('?')
            .next()
            .unwrap_or(without_fragment);
        (None, without_query.to_string())
    };

    let host = mc.host.as_deref().map(extract_config_host).or(parsed_host);

    Some(EndpointKey::new(method, host, path))
}

fn strip_url_pattern_prefix(raw: &str) -> &str {
    raw.strip_prefix("exact:")
        .or_else(|| raw.strip_prefix("prefix:"))
        .or_else(|| raw.strip_prefix("suffix:"))
        .or_else(|| raw.strip_prefix("glob:"))
        .or_else(|| raw.strip_prefix("regex:"))
        .unwrap_or(raw)
}

fn extract_config_host(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some((_, rest)) = trimmed.split_once("://") {
        rest.split('/').next().unwrap_or(rest).to_string()
    } else if let Some(authority) = trimmed.strip_prefix("origin:") {
        authority.to_string()
    } else {
        trimmed.to_string()
    }
}

fn snapshot_from_mock(mock: &MockConfig) -> EndpointSnapshot {
    let (status, headers, body) = match mock.response_config.as_ref() {
        Some(ResponseConfig::Structured {
            status,
            headers,
            body,
            template,
            json,
            ..
        }) => {
            let hdrs: BTreeMap<String, String> = headers
                .iter()
                .map(|(k, v)| (k.to_ascii_lowercase(), v.clone()))
                .collect();
            let body_snap = if !json.is_null() {
                BodySnapshot::Json(json.as_ref().clone())
            } else if let Some(b) = body {
                parse_body_string(b)
            } else if let Some(t) = template {
                parse_body_string(t)
            } else {
                BodySnapshot::Empty
            };
            (status.unwrap_or(200), hdrs, body_snap)
        }
        Some(ResponseConfig::Template(text)) => (200, BTreeMap::new(), parse_body_string(text)),
        Some(ResponseConfig::StatusShortcuts(shortcuts)) => {
            if let Some((&code, body)) = shortcuts.iter().min_by_key(|(k, _)| *k) {
                (code, BTreeMap::new(), parse_body_string(body))
            } else {
                (200, BTreeMap::new(), BodySnapshot::Empty)
            }
        }
        None => (200, BTreeMap::new(), BodySnapshot::Empty),
    };

    let latency_ms = mock
        .delay
        .as_deref()
        .and_then(|d| crate::config::response::parse_duration(d).ok())
        .map_or(0.0, |dur| dur.as_secs_f64() * 1000.0);

    EndpointSnapshot {
        status,
        headers,
        body,
        latency_ms,
        sample_count: 1,
    }
}

fn parse_body_string(text: &str) -> BodySnapshot {
    if text.is_empty() {
        return BodySnapshot::Empty;
    }
    if let Ok(json) = serde_json::from_str::<JsonValue>(text) {
        BodySnapshot::Json(json)
    } else {
        BodySnapshot::Text(text.to_string())
    }
}

// ---------------------------------------------------------------------------
// Core diffing algorithm
// ---------------------------------------------------------------------------

fn diff_snapshot_maps(
    mut left: BTreeMap<EndpointKey, EndpointSnapshot>,
    mut right: BTreeMap<EndpointKey, EndpointSnapshot>,
    options: &DiffOptions,
) -> DiffReport {
    let left_endpoints = left.len();
    let right_endpoints = right.len();

    let ignored_headers: FxHashSet<String> = options
        .ignore_headers
        .iter()
        .map(|h| h.to_ascii_lowercase())
        .collect();
    let detector = TypeDetector::new();

    // Match exact (method, host, path) pairs first.
    let mut matched_pairs: Vec<(EndpointKey, EndpointSnapshot, EndpointSnapshot)> = Vec::new();
    let exact_common: Vec<EndpointKey> = left
        .keys()
        .filter(|k| right.contains_key(*k))
        .cloned()
        .collect();
    for key in exact_common {
        if let (Some(l), Some(r)) = (left.remove(&key), right.remove(&key)) {
            matched_pairs.push((key, l, r));
        }
    }

    // Host-agnostic fallback: when diffing a host-scoped HAR against a path-only
    // MockCollection (where one side has `host: None`), pair unambiguous (method, path) matches.
    let left_remaining_keys: Vec<EndpointKey> = left.keys().cloned().collect();
    for l_key in left_remaining_keys {
        let candidate_right = if l_key.host.is_some() {
            let agnostic = EndpointKey {
                method: l_key.method.clone(),
                host: None,
                path: l_key.path.clone(),
            };
            right.contains_key(&agnostic).then_some(agnostic)
        } else {
            let matching_hosted: Vec<EndpointKey> = right
                .keys()
                .filter(|rk| {
                    rk.host.is_some() && rk.method == l_key.method && rk.path == l_key.path
                })
                .cloned()
                .collect();
            if matching_hosted.len() == 1 {
                matching_hosted.into_iter().next()
            } else {
                None
            }
        };

        if let Some(r_key) = candidate_right
            && let (Some(l_snap), Some(r_snap)) = (left.remove(&l_key), right.remove(&r_key))
        {
            let display_key = if l_key.host.is_some() { l_key } else { r_key };
            matched_pairs.push((display_key, l_snap, r_snap));
        }
    }

    // Sort matched pairs deterministically by EndpointKey.
    matched_pairs.sort_by(|(a, _, _), (b, _, _)| a.cmp(b));

    let removed: Vec<EndpointKey> = left.into_keys().collect();
    let added: Vec<EndpointKey> = right.into_keys().collect();

    let mut changed = Vec::new();
    let mut unchanged_endpoints = 0usize;

    for (endpoint, l_snap, r_snap) in matched_pairs {
        let diff = compare_endpoint(
            endpoint,
            &l_snap,
            &r_snap,
            options,
            &ignored_headers,
            &detector,
        );
        if diff.is_empty() {
            unchanged_endpoints += 1;
        } else {
            changed.push(diff);
        }
    }

    let endpoint_breaking: usize = changed.iter().map(EndpointDiff::breaking_count).sum();
    let breaking_count = removed.len() + endpoint_breaking;

    let schema_changes: usize = changed.iter().map(|c| c.schema_changes.len()).sum();
    let value_diffs: usize = changed.iter().map(|c| c.value_diffs.len()).sum();
    let header_diffs: usize = changed.iter().map(|c| c.header_diffs.len()).sum();
    let latency_regressions = changed
        .iter()
        .filter(|c| c.latency_delta_ms.is_some())
        .count();

    let summary = DiffSummary {
        left_endpoints,
        right_endpoints,
        added_endpoints: added.len(),
        removed_endpoints: removed.len(),
        changed_endpoints: changed.len(),
        unchanged_endpoints,
        breaking_changes: breaking_count,
        schema_changes,
        value_diffs,
        header_diffs,
        latency_regressions,
    };

    DiffReport {
        added,
        removed,
        changed,
        breaking_count,
        summary,
    }
}

fn compare_endpoint(
    endpoint: EndpointKey,
    left: &EndpointSnapshot,
    right: &EndpointSnapshot,
    options: &DiffOptions,
    ignored_headers: &FxHashSet<String>,
    detector: &TypeDetector,
) -> EndpointDiff {
    let status_change = (left.status != right.status).then_some((left.status, right.status));

    let mut schema_changes = Vec::new();
    let mut value_diffs = Vec::new();
    compare_bodies(
        &left.body,
        &right.body,
        options,
        detector,
        &mut schema_changes,
        &mut value_diffs,
    );

    let header_diffs = compare_headers(&left.headers, &right.headers, ignored_headers);

    let latency_delta_ms = check_latency_regression(
        left.latency_ms,
        right.latency_ms,
        options.latency_regression_pct,
    );

    EndpointDiff {
        endpoint,
        status_change,
        schema_changes,
        value_diffs,
        header_diffs,
        latency_delta_ms,
    }
}

fn compare_headers(
    left: &BTreeMap<String, String>,
    right: &BTreeMap<String, String>,
    ignored: &FxHashSet<String>,
) -> Vec<HeaderDiff> {
    let all_names: BTreeSet<&String> = left.keys().chain(right.keys()).collect();
    let mut diffs = Vec::new();
    for name in all_names {
        if ignored.contains(name.as_str()) {
            continue;
        }
        let l_val = left.get(name);
        let r_val = right.get(name);
        if l_val != r_val {
            diffs.push(HeaderDiff {
                name: name.clone(),
                left: l_val.cloned(),
                right: r_val.cloned(),
            });
        }
    }
    diffs
}

fn check_latency_regression(left_ms: f64, right_ms: f64, threshold_pct: f64) -> Option<(f64, f64)> {
    if !left_ms.is_finite() || !right_ms.is_finite() || right_ms <= left_ms {
        return None;
    }
    if left_ms <= 0.0 {
        return (threshold_pct <= 0.0 && right_ms > 0.0).then_some((left_ms, right_ms));
    }
    let increase_pct = ((right_ms - left_ms) / left_ms) * 100.0;
    (increase_pct >= threshold_pct).then_some((left_ms, right_ms))
}

fn compare_bodies(
    left: &BodySnapshot,
    right: &BodySnapshot,
    options: &DiffOptions,
    detector: &TypeDetector,
    schema_changes: &mut Vec<SchemaChange>,
    value_diffs: &mut Vec<ValueDiff>,
) {
    match (left, right) {
        (BodySnapshot::Empty, BodySnapshot::Empty) => {}
        (BodySnapshot::Json(l), BodySnapshot::Json(r)) => {
            diff_json(
                "",
                "",
                l,
                r,
                options.ignore_volatile_values,
                detector,
                schema_changes,
                value_diffs,
            );
        }
        (BodySnapshot::Json(l), BodySnapshot::Empty) => {
            schema_changes.push(SchemaChange {
                pointer: String::new(),
                kind: SchemaChangeKind::NullabilityChanged {
                    was_nullable: false,
                    now_nullable: true,
                },
                breaking: !l.is_null(),
            });
        }
        (BodySnapshot::Empty, BodySnapshot::Json(r)) => {
            if !r.is_null() {
                schema_changes.push(SchemaChange {
                    pointer: String::new(),
                    kind: SchemaChangeKind::NullabilityChanged {
                        was_nullable: true,
                        now_nullable: false,
                    },
                    breaking: false,
                });
            }
        }
        (BodySnapshot::Json(l), BodySnapshot::Text(_)) => {
            schema_changes.push(SchemaChange {
                pointer: String::new(),
                kind: SchemaChangeKind::TypeChanged {
                    from: json_type_name(l).to_string(),
                    to: "string".to_string(),
                },
                breaking: true,
            });
        }
        (BodySnapshot::Text(_), BodySnapshot::Json(r)) => {
            schema_changes.push(SchemaChange {
                pointer: String::new(),
                kind: SchemaChangeKind::TypeChanged {
                    from: "string".to_string(),
                    to: json_type_name(r).to_string(),
                },
                breaking: true,
            });
        }
        (BodySnapshot::Json(l), BodySnapshot::Binary(_)) => {
            schema_changes.push(SchemaChange {
                pointer: String::new(),
                kind: SchemaChangeKind::TypeChanged {
                    from: json_type_name(l).to_string(),
                    to: "binary".to_string(),
                },
                breaking: true,
            });
        }
        (BodySnapshot::Binary(_), BodySnapshot::Json(r)) => {
            schema_changes.push(SchemaChange {
                pointer: String::new(),
                kind: SchemaChangeKind::TypeChanged {
                    from: "binary".to_string(),
                    to: json_type_name(r).to_string(),
                },
                breaking: true,
            });
        }
        (BodySnapshot::Text(l), BodySnapshot::Text(r)) => {
            if l != r {
                value_diffs.push(ValueDiff {
                    pointer: String::new(),
                    left: JsonValue::String(l.clone()),
                    right: JsonValue::String(r.clone()),
                });
            }
        }
        (BodySnapshot::Binary(l), BodySnapshot::Binary(r)) => {
            if l != r {
                value_diffs.push(ValueDiff {
                    pointer: String::new(),
                    left: JsonValue::String(format!("<binary: {} bytes>", l.len())),
                    right: JsonValue::String(format!("<binary: {} bytes>", r.len())),
                });
            }
        }
        (BodySnapshot::Text(l), BodySnapshot::Empty) => {
            value_diffs.push(ValueDiff {
                pointer: String::new(),
                left: JsonValue::String(l.clone()),
                right: JsonValue::Null,
            });
        }
        (BodySnapshot::Empty, BodySnapshot::Text(r)) => {
            value_diffs.push(ValueDiff {
                pointer: String::new(),
                left: JsonValue::Null,
                right: JsonValue::String(r.clone()),
            });
        }
        (BodySnapshot::Binary(l), BodySnapshot::Empty | BodySnapshot::Text(_)) => {
            schema_changes.push(SchemaChange {
                pointer: String::new(),
                kind: SchemaChangeKind::TypeChanged {
                    from: format!("binary({} bytes)", l.len()),
                    to: "text/empty".to_string(),
                },
                breaking: true,
            });
        }
        (BodySnapshot::Empty | BodySnapshot::Text(_), BodySnapshot::Binary(r)) => {
            schema_changes.push(SchemaChange {
                pointer: String::new(),
                kind: SchemaChangeKind::TypeChanged {
                    from: "text/empty".to_string(),
                    to: format!("binary({} bytes)", r.len()),
                },
                breaking: true,
            });
        }
    }
}

/// Recursively diff two JSON values, tracking RFC 6901 JSON Pointer paths and
/// distinguishing structural schema changes from value diffs.
#[allow(clippy::too_many_arguments)]
fn diff_json(
    pointer: &str,
    field_name: &str,
    left: &JsonValue,
    right: &JsonValue,
    ignore_volatile: bool,
    detector: &TypeDetector,
    schema_changes: &mut Vec<SchemaChange>,
    value_diffs: &mut Vec<ValueDiff>,
) {
    if left == right {
        return;
    }

    match (left, right) {
        // Nullability transitions
        (JsonValue::Null, _) => {
            schema_changes.push(SchemaChange {
                pointer: pointer.to_string(),
                kind: SchemaChangeKind::NullabilityChanged {
                    was_nullable: true,
                    now_nullable: false,
                },
                breaking: false,
            });
        }
        (_, JsonValue::Null) => {
            schema_changes.push(SchemaChange {
                pointer: pointer.to_string(),
                kind: SchemaChangeKind::NullabilityChanged {
                    was_nullable: false,
                    now_nullable: true,
                },
                breaking: true,
            });
        }
        // Recursive object comparison
        (JsonValue::Object(l_map), JsonValue::Object(r_map)) => {
            let all_keys: BTreeSet<&String> = l_map.keys().chain(r_map.keys()).collect();
            for key in all_keys {
                let child_ptr = join_json_pointer(pointer, key);
                match (l_map.get(key), r_map.get(key)) {
                    (Some(_), None) => {
                        schema_changes.push(SchemaChange {
                            pointer: child_ptr,
                            kind: SchemaChangeKind::RemovedField,
                            breaking: true,
                        });
                    }
                    (None, Some(_)) => {
                        schema_changes.push(SchemaChange {
                            pointer: child_ptr,
                            kind: SchemaChangeKind::AddedField,
                            breaking: false,
                        });
                    }
                    (Some(lv), Some(rv)) => {
                        diff_json(
                            &child_ptr,
                            key,
                            lv,
                            rv,
                            ignore_volatile,
                            detector,
                            schema_changes,
                            value_diffs,
                        );
                    }
                    (None, None) => {}
                }
            }
        }
        // Recursive array comparison by element index
        (JsonValue::Array(l_arr), JsonValue::Array(r_arr)) => {
            let shared_len = l_arr.len().min(r_arr.len());
            for (idx, (lv, rv)) in l_arr.iter().zip(r_arr.iter()).take(shared_len).enumerate() {
                let child_ptr = join_json_pointer(pointer, &idx.to_string());
                diff_json(
                    &child_ptr,
                    field_name,
                    lv,
                    rv,
                    ignore_volatile,
                    detector,
                    schema_changes,
                    value_diffs,
                );
            }
            for (idx, lv) in l_arr.iter().enumerate().skip(shared_len) {
                value_diffs.push(ValueDiff {
                    pointer: join_json_pointer(pointer, &idx.to_string()),
                    left: lv.clone(),
                    right: JsonValue::Null,
                });
            }
            for (idx, rv) in r_arr.iter().enumerate().skip(shared_len) {
                value_diffs.push(ValueDiff {
                    pointer: join_json_pointer(pointer, &idx.to_string()),
                    left: JsonValue::Null,
                    right: rv.clone(),
                });
            }
        }
        // Same primitive type with differing values
        (JsonValue::String(_), JsonValue::String(_))
        | (JsonValue::Number(_), JsonValue::Number(_))
        | (JsonValue::Bool(_), JsonValue::Bool(_)) => {
            if ignore_volatile && is_volatile_value_pair(detector, field_name, left, right) {
                return;
            }
            value_diffs.push(ValueDiff {
                pointer: pointer.to_string(),
                left: left.clone(),
                right: right.clone(),
            });
        }
        // Different JSON types -> breaking TypeChanged
        _ => {
            schema_changes.push(SchemaChange {
                pointer: pointer.to_string(),
                kind: SchemaChangeKind::TypeChanged {
                    from: json_type_name(left).to_string(),
                    to: json_type_name(right).to_string(),
                },
                breaking: true,
            });
        }
    }
}

/// Build an RFC 6901 JSON Pointer by escaping `~` and `/` in `token`.
fn join_json_pointer(parent: &str, token: &str) -> String {
    let escaped = token.replace('~', "~0").replace('/', "~1");
    format!("{parent}/{escaped}")
}

fn json_type_name(value: &JsonValue) -> &'static str {
    match value {
        JsonValue::Null => "null",
        JsonValue::Bool(_) => "boolean",
        JsonValue::Number(_) => "number",
        JsonValue::String(_) => "string",
        JsonValue::Array(_) => "array",
        JsonValue::Object(_) => "object",
    }
}

/// Determine whether a pair of differing same-type primitive JSON values represents
/// volatile/dynamic runtime churn (UUIDs, timestamps, JWTs, ETags, request IDs, numeric IDs)
/// using [`TypeDetector`].
fn is_volatile_value_pair(
    detector: &TypeDetector,
    field_name: &str,
    left: &JsonValue,
    right: &JsonValue,
) -> bool {
    // Booleans represent meaningful state flags, never volatile noise.
    if left.is_boolean() || right.is_boolean() {
        return false;
    }

    // Explicit JWT check (3 dot-separated base64url segments starting with `eyJ`).
    if let (Some(ls), Some(rs)) = (left.as_str(), right.as_str())
        && looks_like_jwt(ls)
        && looks_like_jwt(rs)
    {
        return true;
    }

    // Explicitly volatile tracing / request / session identifier field names.
    if !field_name.is_empty() && is_always_volatile_field_name(field_name) {
        return true;
    }

    // Delegate semantic & pattern analysis to Ferrimock's TypeDetector.
    let (detected_type, _confidence) = detector.detect_type(field_name, &[left, right]);
    if is_volatile_field_type(field_name, &detected_type) {
        return true;
    }

    // Numeric IDs on `id` / `*_id` fields (even when TypeDetector sees a small number pair).
    if left.is_number() && right.is_number() && is_id_field_name(field_name) {
        return true;
    }

    // Opaque string IDs on `id` / `*_id` fields (e.g. `req_123` / `usr_9f8a2b`).
    if let (Some(ls), Some(rs)) = (left.as_str(), right.as_str())
        && is_id_field_name(field_name)
        && looks_like_opaque_id(ls)
        && looks_like_opaque_id(rs)
    {
        return true;
    }

    false
}

fn is_volatile_field_type(field_name: &str, field_type: &FieldType) -> bool {
    match field_type {
        FieldType::Uuid
        | FieldType::Timestamp { .. }
        | FieldType::UnixTimestamp
        | FieldType::MillisecondTimestamp
        | FieldType::MicrosecondTimestamp
        | FieldType::Token
        | FieldType::ETag
        | FieldType::NumericStringId => true,
        FieldType::HexString { length, .. } => {
            length.is_none_or(|len| len >= 16) || is_id_field_name(field_name)
        }
        FieldType::SequentialNumber { .. } | FieldType::RandomNumber { .. } => {
            is_id_field_name(field_name) || is_timestamp_field_name(field_name)
        }
        FieldType::Stringified(inner) => is_volatile_field_type(field_name, inner),
        _ => false,
    }
}

fn is_always_volatile_field_name(field_name: &str) -> bool {
    semantic::matches_any_field_name(
        field_name,
        &[
            "request_id",
            "trace_id",
            "span_id",
            "correlation_id",
            "session_id",
            "nonce",
            "etag",
            "x_request_id",
            "x_trace_id",
            "x_correlation_id",
        ],
    )
}

fn is_id_field_name(field_name: &str) -> bool {
    if field_name.is_empty() {
        return false;
    }
    semantic::matches_field_name(field_name, "id")
        || semantic::ends_with_field_pattern(field_name, "id")
}

fn is_timestamp_field_name(field_name: &str) -> bool {
    if field_name.is_empty() {
        return false;
    }
    semantic::contains_any_field_pattern(
        field_name,
        &[
            "timestamp",
            "created_at",
            "updated_at",
            "expires_at",
            "issued_at",
        ],
    ) || semantic::matches_any_field_name(field_name, &["iat", "exp", "nbf", "ts"])
}

fn looks_like_jwt(s: &str) -> bool {
    if !s.starts_with("eyJ") {
        return false;
    }
    let mut parts = s.split('.');
    match (parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some(h), Some(p), Some(sig), None) => {
            !h.is_empty()
                && !p.is_empty()
                && !sig.is_empty()
                && [h, p, sig].iter().all(|seg| {
                    seg.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'=')
                })
        }
        _ => false,
    }
}

fn looks_like_opaque_id(s: &str) -> bool {
    if s.len() < 4 || s.contains(char::is_whitespace) {
        return false;
    }
    let has_digit = s.bytes().any(|b| b.is_ascii_digit());
    let valid_chars = s
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    has_digit && valid_chars
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]
mod tests {
    use super::*;
    use crate::config::MockCollectionConfig;

    fn har_with_entries(entries_json: &serde_json::Value) -> String {
        serde_json::json!({
            "log": {
                "version": "1.2",
                "creator": { "name": "test", "version": "1.0" },
                "entries": entries_json
            }
        })
        .to_string()
    }

    fn har_entry(
        method: &str,
        url: &str,
        status: i64,
        body: &str,
        headers: &[(&str, &str)],
        time_ms: f64,
    ) -> serde_json::Value {
        let hdrs: Vec<serde_json::Value> = headers
            .iter()
            .map(|(n, v)| serde_json::json!({ "name": n, "value": v }))
            .collect();
        serde_json::json!({
            "startedDateTime": "2026-01-01T00:00:00Z",
            "time": time_ms,
            "request": {
                "method": method,
                "url": url,
                "httpVersion": "HTTP/1.1",
                "cookies": [],
                "headers": [],
                "queryString": [],
                "headersSize": -1,
                "bodySize": 0
            },
            "response": {
                "status": status,
                "statusText": "OK",
                "httpVersion": "HTTP/1.1",
                "cookies": [],
                "headers": hdrs,
                "content": {
                    "size": body.len(),
                    "mimeType": "application/json",
                    "text": body
                },
                "redirectURL": "",
                "headersSize": -1,
                "bodySize": body.len()
            },
            "cache": {},
            "timings": { "send": 0.0, "wait": time_ms, "receive": 0.0 }
        })
    }

    #[test]
    fn detects_breaking_schema_status_and_removed_endpoints() {
        let left = har_with_entries(&serde_json::json!([
            har_entry(
                "GET",
                "https://api.example.com/v1/orders",
                200,
                r#"{"data":{"items":[{"price":19.99,"currency":"USD","notes":"fast"}]}}"#,
                &[("content-type", "application/json"), ("x-version", "1")],
                40.0,
            ),
            har_entry(
                "DELETE",
                "https://api.example.com/v1/legacy",
                204,
                "",
                &[],
                10.0,
            ),
            har_entry(
                "POST",
                "https://api.example.com/v1/checkout",
                200,
                r#"{"ok":true}"#,
                &[],
                50.0,
            ),
        ]));

        let right = har_with_entries(&serde_json::json!([
            har_entry(
                "GET",
                "https://api.example.com/v1/orders",
                200,
                r#"{"data":{"items":[{"price":"19.99","notes":null,"discount":5}]}}"#,
                &[("content-type", "application/json"), ("x-version", "2")],
                100.0,
            ),
            har_entry(
                "POST",
                "https://api.example.com/v1/checkout",
                500,
                r#"{"error":"boom"}"#,
                &[],
                50.0,
            ),
            har_entry(
                "GET",
                "https://api.example.com/v1/health",
                200,
                r#"{"status":"up"}"#,
                &[],
                5.0,
            ),
        ]));

        let report = diff_har_strs(&left, &right, &DiffOptions::default()).expect("diff HARs");

        // Added & removed endpoints
        assert_eq!(report.added.len(), 1);
        assert_eq!(report.added[0].path, "/v1/health");
        assert_eq!(report.removed.len(), 1);
        assert_eq!(report.removed[0].path, "/v1/legacy");

        // Orders endpoint: price type changed, currency removed, notes became null, discount added,
        // header x-version changed, latency regressed 40 -> 100 (+150% >= 50%)
        let orders_diff = report
            .changed
            .iter()
            .find(|c| c.endpoint.path == "/v1/orders")
            .expect("orders diff");

        assert!(orders_diff.schema_changes.contains(&SchemaChange {
            pointer: "/data/items/0/price".to_string(),
            kind: SchemaChangeKind::TypeChanged {
                from: "number".to_string(),
                to: "string".to_string(),
            },
            breaking: true,
        }));
        assert!(orders_diff.schema_changes.contains(&SchemaChange {
            pointer: "/data/items/0/currency".to_string(),
            kind: SchemaChangeKind::RemovedField,
            breaking: true,
        }));
        assert!(orders_diff.schema_changes.contains(&SchemaChange {
            pointer: "/data/items/0/notes".to_string(),
            kind: SchemaChangeKind::NullabilityChanged {
                was_nullable: false,
                now_nullable: true,
            },
            breaking: true,
        }));
        assert!(orders_diff.schema_changes.contains(&SchemaChange {
            pointer: "/data/items/0/discount".to_string(),
            kind: SchemaChangeKind::AddedField,
            breaking: false,
        }));
        assert_eq!(orders_diff.header_diffs.len(), 1);
        assert_eq!(orders_diff.header_diffs[0].name, "x-version");
        assert_eq!(orders_diff.latency_delta_ms, Some((40.0, 100.0)));

        // Checkout endpoint: 200 -> 500 breaking status + removed ok + added error
        let checkout_diff = report
            .changed
            .iter()
            .find(|c| c.endpoint.path == "/v1/checkout")
            .expect("checkout diff");
        assert_eq!(checkout_diff.status_change, Some((200, 500)));

        // Breaking count:
        // 1 removed endpoint (/v1/legacy)
        // + 3 breaking schema changes on /v1/orders (price type, currency removed, notes non-null->null)
        // + 1 breaking status change on /v1/checkout (200 -> 500)
        // + 1 breaking schema change on /v1/checkout (removed /ok)
        assert_eq!(report.breaking_count, 6);
        assert_eq!(report.summary.breaking_changes, 6);
        assert_eq!(report.summary.latency_regressions, 1);
    }

    #[test]
    fn ignore_volatile_values_suppresses_dynamic_churn_but_catches_real_and_breaking_changes() {
        let left = har_with_entries(&serde_json::json!([har_entry(
            "GET",
            "https://api.example.com/v1/session",
            200,
            r#"{
                "id": 1001,
                "uuid": "550e8400-e29b-41d4-a716-446655440000",
                "created_at": "2025-01-01T10:00:00Z",
                "token": "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxIn0.sig_alpha",
                "request_id": "req_987654321",
                "user_id": "123456789012",
                "plan": "pro",
                "price": 29.0
            }"#,
            &[
                ("date", "Mon, 01 Jan 2025 00:00:00 GMT"),
                ("x-request-id", "aaa")
            ],
            20.0,
        )]));

        let right = har_with_entries(&serde_json::json!([har_entry(
            "GET",
            "https://api.example.com/v1/session",
            200,
            r#"{
                "id": 2002,
                "uuid": "6ba7b810-9dad-11d1-80b4-00c04fd430c8",
                "created_at": "2026-06-15T14:30:00Z",
                "token": "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiJiZXRhIn0.sig_beta",
                "request_id": "req_111222333",
                "user_id": "987654321098",
                "plan": "pro",
                "price": 29.0
            }"#,
            &[
                ("date", "Tue, 15 Jun 2026 00:00:00 GMT"),
                ("x-request-id", "bbb")
            ],
            22.0,
        )]));

        // Without ignore_volatile_values -> reports all 6 value diffs
        let strict = diff_har_strs(&left, &right, &DiffOptions::default()).expect("strict diff");
        assert_eq!(strict.changed.len(), 1);
        assert_eq!(strict.changed[0].value_diffs.len(), 6);
        assert_eq!(strict.breaking_count, 0);

        // With ignore_volatile_values -> 0 diffs!
        let relaxed_opts = DiffOptions {
            ignore_volatile_values: true,
            ..DiffOptions::default()
        };
        let relaxed = diff_har_strs(&left, &right, &relaxed_opts).expect("relaxed diff");
        assert!(
            relaxed.is_empty(),
            "expected no diffs when only volatile fields changed, got: {relaxed:?}"
        );

        // Real business value change (price) + breaking change (uuid becomes null) are still caught!
        let right_broken = har_with_entries(&serde_json::json!([har_entry(
            "GET",
            "https://api.example.com/v1/session",
            200,
            r#"{
                "id": 3003,
                "uuid": null,
                "created_at": "2026-06-15T14:30:00Z",
                "token": "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiJnYW1tYSJ9.sig_gamma",
                "request_id": "req_555666777",
                "user_id": "555555555555",
                "plan": "enterprise",
                "price": 99.0
            }"#,
            &[],
            20.0,
        )]));

        let broken_report =
            diff_har_strs(&left, &right_broken, &relaxed_opts).expect("broken diff");
        assert_eq!(broken_report.breaking_count, 1);
        assert_eq!(broken_report.changed.len(), 1);
        let diff = &broken_report.changed[0];
        assert_eq!(diff.schema_changes.len(), 1);
        assert_eq!(diff.schema_changes[0].pointer, "/uuid");
        assert!(diff.schema_changes[0].breaking);
        // Only non-volatile business fields `plan` and `price` appear in value_diffs
        let diff_ptrs: Vec<&str> = diff
            .value_diffs
            .iter()
            .map(|v| v.pointer.as_str())
            .collect();
        assert_eq!(diff_ptrs, vec!["/plan", "/price"]);
    }

    #[test]
    fn diff_mock_configs_and_cross_format_har_vs_mocks() {
        let left_yaml = r#"
mocks:
  - id: get-user
    match:
      methods: ["GET"]
      url: "exact:/v1/users"
    response:
      status: 200
      headers:
        content-type: application/json
      json:
        id: 1
        name: Alice
        email: alice@example.com
"#;
        let right_yaml = r#"
mocks:
  - id: get-user
    match:
      methods: ["GET"]
      url: "exact:/v1/users"
    response:
      status: 200
      headers:
        content-type: application/json
      json:
        id: 2
        name: Alice
"#;
        let left_col = MockCollectionConfig::from_yaml(left_yaml).expect("left yaml");
        let right_col = MockCollectionConfig::from_yaml(right_yaml).expect("right yaml");

        let opts = DiffOptions {
            ignore_volatile_values: true,
            ..DiffOptions::default()
        };
        let report = diff_mock_configs(&left_col.mocks, &right_col.mocks, &opts);
        assert_eq!(report.breaking_count, 1);
        assert_eq!(report.changed.len(), 1);
        assert_eq!(report.changed[0].schema_changes.len(), 1);
        assert_eq!(report.changed[0].schema_changes[0].pointer, "/email");
        assert_eq!(
            report.changed[0].schema_changes[0].kind,
            SchemaChangeKind::RemovedField
        );
        assert!(
            report.changed[0].value_diffs.is_empty(),
            "volatile numeric `id` should be ignored"
        );

        // Cross-format: HAR (with host) vs path-only MockCollection (host: None)
        let har_json = har_with_entries(&serde_json::json!([har_entry(
            "GET",
            "https://api.example.com/v1/users",
            200,
            r#"{"id":1,"name":"Alice","email":"alice@example.com"}"#,
            &[("content-type", "application/json")],
            15.0,
        )]));
        let parsed_har = parse_har(&har_json).expect("parse HAR");
        let cross = diff_har_vs_mocks(&parsed_har, &right_col.mocks, &opts).expect("cross diff");
        assert!(cross.added.is_empty());
        assert!(cross.removed.is_empty());
        assert_eq!(cross.breaking_count, 1);
        assert_eq!(
            cross.changed[0].endpoint.host.as_deref(),
            Some("api.example.com")
        );
        assert_eq!(cross.changed[0].schema_changes[0].pointer, "/email");
    }

    #[test]
    fn null_to_non_null_is_non_breaking() {
        let left = har_with_entries(&serde_json::json!([har_entry(
            "GET",
            "https://api.example.com/v1/profile",
            200,
            r#"{"bio":null}"#,
            &[],
            10.0,
        )]));
        let right = har_with_entries(&serde_json::json!([har_entry(
            "GET",
            "https://api.example.com/v1/profile",
            200,
            r#"{"bio":"Rustacean"}"#,
            &[],
            10.0,
        )]));

        let report = diff_har_strs(&left, &right, &DiffOptions::default()).expect("diff");
        assert_eq!(report.breaking_count, 0);
        assert_eq!(report.changed.len(), 1);
        assert_eq!(
            report.changed[0].schema_changes[0],
            SchemaChange {
                pointer: "/bio".to_string(),
                kind: SchemaChangeKind::NullabilityChanged {
                    was_nullable: true,
                    now_nullable: false,
                },
                breaking: false,
            }
        );
    }

    #[test]
    fn json_pointer_escaping_custom_ignored_headers_and_latency_threshold() {
        let left = har_with_entries(&serde_json::json!([har_entry(
            "GET",
            "https://api.example.com/v1/metrics",
            200,
            r#"{"a/b":{"c~d":1}}"#,
            &[("x-trace-custom", "abc"), ("x-stable", "1")],
            100.0,
        )]));
        let right = har_with_entries(&serde_json::json!([har_entry(
            "GET",
            "https://api.example.com/v1/metrics",
            200,
            r#"{"a/b":{"c~d":"one"}}"#,
            &[("x-trace-custom", "xyz"), ("x-stable", "1")],
            149.0,
        )]));

        let mut opts = DiffOptions {
            latency_regression_pct: 50.0,
            ..DiffOptions::default()
        };
        opts.ignore_headers.insert("X-Trace-Custom".to_string());

        let report = diff_har_strs(&left, &right, &opts).expect("diff");
        assert_eq!(report.changed.len(), 1);
        let diff = &report.changed[0];
        assert!(
            diff.header_diffs.is_empty(),
            "case-insensitive ignore_headers must suppress x-trace-custom"
        );
        assert!(
            diff.latency_delta_ms.is_none(),
            "+49% should not exceed 50% latency threshold"
        );
        assert_eq!(diff.schema_changes[0].pointer, "/a~1b/c~0d");
        assert!(diff.schema_changes[0].breaking);
    }

    #[test]
    fn base64_encoded_har_json_body_is_decoded_and_structurally_diffed() {
        let left_b64 =
            base64::engine::general_purpose::STANDARD.encode(br#"{"status":"ok","count":5}"#);
        let right_b64 = base64::engine::general_purpose::STANDARD.encode(br#"{"status":"ok"}"#);

        let make_b64_har = |b64: &str| {
            serde_json::json!({
                "log": {
                    "version": "1.2",
                    "creator": { "name": "test", "version": "1.0" },
                    "entries": [{
                        "startedDateTime": "2026-01-01T00:00:00Z",
                        "time": 10.0,
                        "request": {
                            "method": "GET",
                            "url": "https://api.example.com/v1/stats",
                            "httpVersion": "HTTP/1.1",
                            "cookies": [],
                            "headers": [],
                            "queryString": [],
                            "headersSize": -1,
                            "bodySize": 0
                        },
                        "response": {
                            "status": 200,
                            "statusText": "OK",
                            "httpVersion": "HTTP/1.1",
                            "cookies": [],
                            "headers": [],
                            "content": {
                                "size": b64.len(),
                                "mimeType": "application/json",
                                "text": b64,
                                "encoding": "base64"
                            },
                            "redirectURL": "",
                            "headersSize": -1,
                            "bodySize": b64.len()
                        },
                        "cache": {},
                        "timings": { "send": 0.0, "wait": 10.0, "receive": 0.0 }
                    }]
                }
            })
            .to_string()
        };

        let report = diff_har_strs(
            &make_b64_har(&left_b64),
            &make_b64_har(&right_b64),
            &DiffOptions::default(),
        )
        .expect("diff base64 HAR");

        assert_eq!(report.breaking_count, 1);
        assert_eq!(report.changed[0].schema_changes[0].pointer, "/count");
        assert_eq!(
            report.changed[0].schema_changes[0].kind,
            SchemaChangeKind::RemovedField
        );
    }
}
