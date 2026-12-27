//! Response analysis and pagination detection for mock consolidation

use crate::Result;
use crate::codegen::EchoSource;
use crate::config::MockConfig;
use crate::config::matcher::HeaderMatchConfig;
use crate::consolidator::pattern::QueryParamAnalysis;
use crate::type_detector::{FieldType, TypeDetector};
use rustc_hash::{FxHashMap, FxHashSet};
use serde_json::Value as JsonValue;
use smallvec::SmallVec;
use std::sync::Arc;

use crate::profile::{ConsolidationProfile, PaginationDialect};

/// Query parameters that move a cursor through a collection rather than
/// describing what is being asked for. Dropped when a pagination URL's static
/// parameters are extracted, since the template regenerates them.
const PAGINATION_PARAMS: [&str; 8] = [
    "page",
    "limit",
    "offset",
    "per_page",
    "cursor",
    "marker",
    "skip",
    "page_size",
];

/// Pagination pattern detected in responses
#[derive(Debug, Clone)]
pub struct PaginationPattern {
    /// Total count field (e.g., "total_count", "total", "count")
    pub total_field: Option<String>,
    /// Offset field (e.g., "offset", "skip")
    pub offset_field: Option<String>,
    /// Limit field (e.g., "limit", "per_page", "page_size")
    pub limit_field: Option<String>,
    /// Next marker/cursor field (e.g., "next_marker", "next_cursor", "next_url")
    pub next_field: Option<String>,
    /// Previous marker/cursor field (e.g., "prev_marker", "prev_cursor", "prev_url")
    pub prev_field: Option<String>,
    /// Has more field (e.g., "has_more", "has_next")
    pub has_more_field: Option<String>,
    /// Detected total value from samples (for store_get_or_set default)
    pub sample_total: Option<i64>,
    /// Pagination type: offset-based, cursor-based, or page-based
    pub pagination_type: PaginationType,
    /// Static query parameters (non-pagination params that should be preserved in URLs)
    pub static_query_params: String,
    /// The query parameter the client sends a cursor back in, when the
    /// recordings showed one.
    pub cursor_param: Option<String>,
    /// The field that says which page this is.
    pub page_field: Option<String>,
    /// How the client spells the page, the size of one, and the offset.
    pub page_param: Option<String>,
    pub limit_param: Option<String>,
    pub offset_param: Option<String>,
    /// The largest page that was recorded, or asked for.
    pub page_size: usize,
    /// Where the collection was seen to end: the number or the offset of its last
    /// page, and how many elements that one had.
    pub end: Option<(i64, usize)>,
    /// Where the recording's own `next` and `previous` links pointed, without
    /// their query.
    ///
    /// A link the client is expected to follow has to lead somewhere. Inventing
    /// a host produces a different one on every render -- `next` and `previous`
    /// in the same answer disagree -- and nothing follows either of them.
    pub link_base: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PaginationType {
    Offset,
    Cursor,
    Page,
}

/// A response field that repeated something the request carried.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EchoedCapture {
    /// Where in the request the repeated value came from.
    pub source: EchoSource,
    /// The capture, query parameter, header or body path that carried it.
    pub name: String,
    /// Whether the recorded value was a JSON string, so the template knows
    /// whether to quote what it substitutes.
    pub quoted: bool,
    /// What the field wrote around the repeated value, if it wrapped it.
    pub prefix: String,
    pub suffix: String,
}

/// Analysis of response patterns in a group
#[derive(Debug)]
pub struct ResponseAnalysis {
    /// Fields that vary across responses
    pub varying_fields: Vec<(String, FieldType)>,
    /// Fields that are constant across all responses
    pub constant_fields: Vec<(String, JsonValue)>,
    /// Response fields that repeated a value the request carried, and which
    /// capture each repeated.
    ///
    /// This is what turns a group of recordings into a mock that answers *about
    /// the thing that was asked for*. Without it a merged `/v2/files/{id}`
    /// answers every request with the same invented id, and a client that reads
    /// the id back finds it does not match what it asked for.
    pub echoed_fields: FxHashMap<String, EchoedCapture>,
    /// Whether responses are JSON
    pub is_json: bool,
    /// Top-level type (object, array, etc.)
    pub top_level_type: String,
    /// Detected pagination pattern (if any)
    pub pagination_pattern: Option<PaginationPattern>,
    /// The least and the most elements of a list that is the whole response.
    pub list_length: (usize, usize),
}

/// Analysis of GraphQL variables across a group of mocks
#[derive(Debug, Clone)]
pub struct GraphQLVariableAnalysis {
    /// Variables that vary across mocks (e.g., `["id", "input.role"]`)
    pub varying_variables: Vec<String>,
    /// Variables that are constant across all mocks with their values
    pub constant_variables: Vec<(String, JsonValue)>,
    /// Whether any of the mocks have variables
    pub has_variables: bool,
    /// Whether there are variables that could be used for template generation
    pub has_varying_variables: bool,
}

impl GraphQLVariableAnalysis {
    /// Create an empty analysis (for non-GraphQL or no variables)
    pub fn empty() -> Self {
        Self {
            varying_variables: vec![],
            constant_variables: vec![],
            has_variables: false,
            has_varying_variables: false,
        }
    }
}

/// Analysis of MCP `tools/call` or `prompts/get` arguments across a group of mocks.
#[derive(Debug, Clone, Default)]
pub struct McpArgumentAnalysis {
    /// Argument keys whose values vary across mocks (e.g. `["target", "version"]`), sorted.
    pub varying_arguments: Vec<String>,
    /// Argument keys whose values are identical across every mock in the group, sorted.
    pub constant_arguments: Vec<(String, JsonValue)>,
    /// Whether any mock in the group carried arguments.
    pub has_arguments: bool,
    /// Whether at least one argument varied across the group.
    pub has_varying_arguments: bool,
}

impl McpArgumentAnalysis {
    /// Empty analysis when no MCP arguments are present.
    #[must_use]
    pub fn empty() -> Self {
        Self::default()
    }
}

// Type conversions to codegen types

impl From<&PaginationPattern> for crate::codegen::PaginationInfo {
    fn from(pattern: &PaginationPattern) -> Self {
        crate::codegen::PaginationInfo {
            total_field: pattern.total_field.clone(),
            offset_field: pattern.offset_field.clone(),
            limit_field: pattern.limit_field.clone(),
            next_field: pattern.next_field.clone(),
            prev_field: pattern.prev_field.clone(),
            has_more_field: pattern.has_more_field.clone(),
            sample_total: pattern.sample_total,
            pagination_type: match pattern.pagination_type {
                PaginationType::Offset => crate::codegen::PaginationType::Offset,
                PaginationType::Cursor => crate::codegen::PaginationType::Cursor,
                PaginationType::Page => crate::codegen::PaginationType::Page,
            },
            static_query_params: pattern.static_query_params.clone(),
            link_base: pattern.link_base.clone(),
            cursor_param: pattern.cursor_param.clone(),
            page_field: pattern.page_field.clone(),
            page_param: pattern.page_param.clone(),
            limit_param: pattern.limit_param.clone(),
            offset_param: pattern.offset_param.clone(),
            page_size: pattern.page_size,
            end: pattern.end,
        }
    }
}

impl From<&ResponseAnalysis> for crate::codegen::ResponseStructure {
    fn from(analysis: &ResponseAnalysis) -> Self {
        crate::codegen::ResponseStructure {
            varying_fields: analysis.varying_fields.clone(),
            constant_fields: analysis.constant_fields.clone(),
            echoed_fields: analysis
                .echoed_fields
                .iter()
                .map(|(field, echo)| {
                    (
                        field.clone(),
                        crate::codegen::EchoedField {
                            source: echo.source,
                            name: echo.name.clone(),
                            quoted: echo.quoted,
                            prefix: echo.prefix.clone(),
                            suffix: echo.suffix.clone(),
                        },
                    )
                })
                .collect(),
            is_json: analysis.is_json,
            top_level_type: analysis.top_level_type.clone(),
            list_length: analysis.list_length,
            pagination: analysis
                .pagination_pattern
                .as_ref()
                .map(std::convert::Into::into),
        }
    }
}

impl From<&GraphQLVariableAnalysis> for crate::codegen::GraphQLVariableInfo {
    fn from(analysis: &GraphQLVariableAnalysis) -> Self {
        crate::codegen::GraphQLVariableInfo {
            varying_variables: analysis.varying_variables.clone(),
            constant_variables: analysis.constant_variables.clone(),
            has_variables: analysis.has_variables,
            has_varying_variables: analysis.has_varying_variables,
        }
    }
}

/// The query parameters of each recorded request.
struct Asked(Vec<FxHashMap<String, String>>);

/// How the client spells what it asks for, where it does.
struct AskedNames {
    page: Option<String>,
    limit: Option<String>,
    offset: Option<String>,
}

/// One recorded answer of a paginated endpoint.
struct RecordedPage<'a> {
    object: &'a serde_json::Map<String, JsonValue>,
    page: Option<i64>,
    offset: i64,
    asked_for: Option<usize>,
    length: usize,
}

impl Asked {
    fn of(group: &[MockConfig]) -> Self {
        let query = |mock| {
            let carried = ResponseAnalyzer::request_values(mock, &[]);
            let query = carried
                .into_iter()
                .filter(|((source, _), _)| *source == EchoSource::Query);
            query.map(|((_, name), value)| (name, value)).collect()
        };
        Self(group.iter().map(query).collect())
    }

    fn names(&self) -> AskedNames {
        // Of one that is a number wherever it is given.
        let name = |known: &[&str]| {
            let is_one = |name: &&&str| {
                let mut given = self
                    .0
                    .iter()
                    .filter_map(|query| query.get(**name))
                    .peekable();
                given.peek().is_some() && given.all(|value| value.parse::<i64>().is_ok())
            };
            known.iter().find(is_one).map(|name| (*name).to_owned())
        };
        AskedNames {
            page: name(&["page", "page_number", "pageNumber", "p"]),
            limit: name(&[
                "limit",
                "per_page",
                "perPage",
                "page_size",
                "pageSize",
                "size",
                "count",
            ]),
            offset: name(&["offset", "skip", "start"]),
        }
    }
}

/// The part a field plays in a paginated response.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PaginationRole {
    Total,
    Offset,
    Limit,
    Next,
    Prev,
    HasMore,
}

impl PaginationRole {
    /// Field names that name this role outright, most specific first.
    fn exact_names(self) -> &'static [&'static str] {
        match self {
            Self::Total => &["total_count", "totalCount", "total_items", "total", "count"],
            Self::Offset => &["offset", "skip", "start"],
            Self::Limit => &["limit", "per_page", "perPage", "page_size", "pageSize"],
            Self::Next => &[
                "next_marker",
                "nextMarker",
                "next_cursor",
                "nextCursor",
                "next_url",
                "next",
            ],
            Self::Prev => &[
                "prev_marker",
                "prevMarker",
                "prev_cursor",
                "prevCursor",
                "prev_url",
                "previous",
                "prev",
            ],
            Self::HasMore => &["has_more", "hasMore", "has_next", "hasNext"],
        }
    }

    /// Substrings that hint at this role in a name the exact list does not cover.
    fn fuzzy_patterns(self) -> &'static [&'static str] {
        match self {
            Self::Total => &["total", "count"],
            Self::Offset => &["offset", "skip", "start"],
            // Not "page": that is which one, and not how large.
            Self::Limit => &["limit", "size"],
            Self::Next => &["next"],
            Self::Prev => &["prev", "previous"],
            // "next" is deliberately absent: it belongs to Next, and sharing it
            // would let one field fill both roles.
            Self::HasMore => &["more"],
        }
    }

    /// The names this API uses for the role, if the profile named any.
    fn dialect_names(self, dialect: &PaginationDialect) -> &[String] {
        match self {
            Self::Total => &dialect.total,
            Self::Offset => &dialect.offset,
            Self::Limit => &dialect.limit,
            Self::Next => &dialect.next,
            Self::Prev => &dialect.prev,
            Self::HasMore => &dialect.has_more,
        }
    }

    /// Whether a field name reads as this role.
    ///
    /// Matching runs against the name's word components rather than the raw
    /// string. `account_number` contains "count", and plain substring matching
    /// duly read a customer's account number as a total count.
    fn matches_name(self, key: &str) -> bool {
        let patterns = self.fuzzy_patterns();
        let components = name_components(key);
        // `total_pages` counts something else than the elements.
        if self == Self::Total
            && components
                .iter()
                .any(|component| component.starts_with("page"))
        {
            return false;
        }
        // `itemsPerPage`
        if self == Self::Limit && components.iter().any(|component| component == "per") {
            return true;
        }
        components.iter().any(|component| {
            patterns
                .iter()
                .any(|pattern| component.starts_with(pattern))
        })
    }

    /// Whether a sampled value could plausibly be this role.
    fn value_fits(self, value: &JsonValue) -> bool {
        match self {
            // A count, offset or page size is a non-negative whole number. A
            // string that merely looks numeric is an identifier, not a count.
            Self::Total | Self::Offset | Self::Limit => value.as_u64().is_some() || value.is_null(),
            // A cursor is a token or URL, a page number is a number, and the last
            // page's marker is null.
            Self::Next | Self::Prev => value.is_string() || value.is_number() || value.is_null(),
            Self::HasMore => value.is_boolean(),
        }
    }
}

/// Split a field name into lowercase word components.
///
/// Handles the three conventions an API mixes freely: `total_count`,
/// `total-count` and `totalCount` all yield `["total", "count"]`.
fn name_components(key: &str) -> Vec<String> {
    let mut components = Vec::new();
    let mut current = String::new();

    for ch in key.chars() {
        if !ch.is_alphanumeric() {
            if !current.is_empty() {
                components.push(std::mem::take(&mut current));
            }
            continue;
        }
        if ch.is_uppercase() && !current.is_empty() {
            components.push(std::mem::take(&mut current));
        }
        current.extend(ch.to_lowercase());
    }

    if !current.is_empty() {
        components.push(current);
    }
    components
}

/// A value a request carried, addressed by the part of the request it sat in.
type RequestKey = (EchoSource, String);

/// Everything one recording's request carried.
type RequestValues = FxHashMap<RequestKey, String>;

/// Every scalar one response carried, keyed by its path. A path that carried
/// more than one value -- array positions that disagree, or the same position
/// recorded once as a string and once as a number -- maps to `None`: there is no
/// single thing for it to have repeated.
type RecordedPaths = FxHashMap<String, Option<RecordedValue>>;

/// A scalar a response carried.
#[derive(Debug, Clone, PartialEq, Eq)]
struct RecordedValue {
    text: String,
    /// Whether it was a JSON string. A numeric string id and a count are the
    /// same digits, and only the quotes tell them apart.
    quoted: bool,
}

impl RecordedValue {
    /// What a field held that was null. No text has it, so only another null is the same.
    const NULL: &'static str = "\0null";

    fn is_null(&self) -> bool {
        self.text == Self::NULL
    }
}

/// How long a value must be before one recording alone can bind a field to it.
///
/// With several recordings agreeing there is no need for a floor: coincidence
/// does not repeat. With one, `0` in the path and `0` in the answer is as
/// likely to be an accident as a correspondence, and a real identifier is
/// longer than this.
const SHORTEST_LONE_ECHO: usize = 3;

/// How far into a response a repeated value is still worth looking for.
///
/// Deep enough for the wrappers real APIs use -- a GraphQL payload reaches its
/// nodes at `data.folder.items.edges[].node.id` -- without walking every leaf of
/// a large listing.
const MAX_ECHO_DEPTH: usize = 8;

/// Which source wins when one value appears in more than one of them.
///
/// The path is the most direct statement of what a request is about, and a
/// header the least: an id in the path is the resource, an id that happens to
/// match a header is more likely a coincidence.
fn source_rank(source: EchoSource) -> u8 {
    match source {
        EchoSource::Capture => 0,
        EchoSource::Body => 1,
        EchoSource::Query => 2,
        EchoSource::Header => 3,
    }
}

/// Note a value the request carried, or mark the name ambiguous if it already
/// carried a different one.
fn record_request_value(
    carried: &mut FxHashMap<RequestKey, Option<String>>,
    source: EchoSource,
    name: &str,
    value: String,
) {
    // A name that cannot be spelled inside a single-quoted subscript cannot be
    // read back by a template.
    if name.is_empty() || value.is_empty() || name.contains(['\'', '\\']) {
        return;
    }

    match carried.entry((source, name.to_string())) {
        std::collections::hash_map::Entry::Occupied(mut existing) => {
            if existing.get().as_ref() != Some(&value) {
                existing.insert(None);
            }
        }
        std::collections::hash_map::Entry::Vacant(slot) => {
            slot.insert(Some(value));
        }
    }
}

/// What a field wrote around a value the request carried, if it wrapped it.
///
/// Some APIs write a folder's typed id as `d_9848115997` and a file's as
/// `f_27977065362`: the id the URL named, wearing a prefix that says which kind
/// it is. The affix has to be short and the value it wraps long enough to be an
/// identifier, or every digit in a sentence starts looking like an echo.
fn affix_around<'a>(text: &'a str, carried: &str) -> Option<(&'a str, &'a str)> {
    /// A prefix like `d_` or a suffix like `.json`. Longer than this and what
    /// was found is a value that happens to contain the request's, not the
    /// request's value in a wrapper.
    const LONGEST_AFFIX: usize = 8;
    /// Short enough to appear inside unrelated text by chance.
    const SHORTEST_WRAPPED: usize = 4;

    if carried.len() < SHORTEST_WRAPPED || text.len() <= carried.len() {
        return None;
    }

    let start = text.find(carried)?;
    let end = start + carried.len();
    let (prefix, suffix) = (text.get(..start)?, text.get(end..)?);

    if prefix.len() + suffix.len() > LONGEST_AFFIX {
        return None;
    }
    // The affix is written straight into a JSON string in a template, so
    // anything that would have to be escaped there is refused rather than
    // escaped wrongly.
    if [prefix, suffix]
        .iter()
        .any(|part| part.contains(['"', '\'', '\\', '{', '}']) || !part.is_ascii())
    {
        return None;
    }

    Some((prefix, suffix))
}

/// The text of a scalar, as it would have to appear for a field to repeat it.
fn scalar_text(value: &JsonValue) -> Option<String> {
    match value {
        JsonValue::String(text) => Some(text.clone()),
        JsonValue::Number(number) => Some(number.to_string()),
        JsonValue::Bool(flag) => Some(flag.to_string()),
        _ => None,
    }
}

/// What makes two recordings the same request.
///
/// Everything a matcher would look at: the method and URL it answered, the
/// parameters pinned one by one, the body and the GraphQL operation. Two
/// recordings agreeing on all of it asked the same question, however many times
/// the page was loaded.
fn request_identity(mock: &MockConfig) -> String {
    let Some(match_config) = mock.match_config.as_ref() else {
        return String::new();
    };

    let mut query: Vec<String> = match_config
        .query
        .iter()
        .map(|(name, value)| format!("{name}={value}"))
        .collect();
    query.sort_unstable();

    let mut body: Vec<String> = match_config
        .body
        .iter()
        .map(|(name, value)| format!("{name}={value}"))
        .collect();
    body.sort_unstable();

    let graphql = match_config.graphql.as_ref().map_or_default(|graphql| {
        let mut variables: Vec<String> = ResponseAnalyzer::extract_graphql_variables(graphql)
            .into_iter()
            .map(|(name, value)| format!("{name}={value}"))
            .collect();
        variables.sort_unstable();
        variables.join("&")
    });

    format!(
        "{:?} {:?} {:?} {:?} {} {} {}",
        match_config.methods,
        match_config.method,
        match_config.urls,
        match_config.url,
        query.join("&"),
        body.join("&"),
        graphql
    )
}

/// Every scalar a response carried, keyed by its path.
fn recorded_values(response: &JsonValue) -> RecordedPaths {
    let mut values = RecordedPaths::default();
    let mut path = String::new();
    collect_recorded(response, &mut path, 0, &mut values);
    values
}

fn collect_recorded(value: &JsonValue, path: &mut String, depth: usize, out: &mut RecordedPaths) {
    match value {
        JsonValue::Object(fields) => {
            if depth >= MAX_ECHO_DEPTH {
                return;
            }
            for (name, nested) in fields {
                let parent = path.len();
                if !path.is_empty() {
                    path.push('.');
                }
                path.push_str(name);
                collect_recorded(nested, path, depth + 1, out);
                path.truncate(parent);
            }
        }
        JsonValue::Array(elements) => {
            if depth >= MAX_ECHO_DEPTH {
                return;
            }
            // Every element shares one path, so a value only survives when the
            // whole array repeats it.
            let parent = path.len();
            path.push_str("[]");
            for element in elements {
                collect_recorded(element, path, depth + 1, out);
            }
            path.truncate(parent);
        }
        JsonValue::String(_) | JsonValue::Number(_) | JsonValue::Null => {
            // A boolean says nothing about which request it answered, and a null only
            // where that sent one.
            let recorded = RecordedValue {
                text: scalar_text(value).unwrap_or_else(|| RecordedValue::NULL.to_owned()),
                quoted: value.is_string(),
            };
            match out.get_mut(path.as_str()) {
                Some(slot) => {
                    if slot.as_ref() != Some(&recorded) {
                        *slot = None;
                    }
                }
                None => {
                    out.insert(path.clone(), Some(recorded));
                }
            }
        }
        JsonValue::Bool(_) => {}
    }
}

/// Response analyzer for detecting patterns in mock responses
pub struct ResponseAnalyzer {
    type_detector: TypeDetector,
    profile: Arc<dyn ConsolidationProfile>,
    enable_stateful_pagination: bool,
}

impl ResponseAnalyzer {
    pub fn new(enable_stateful_pagination: bool) -> Self {
        Self::with_profile(
            enable_stateful_pagination,
            crate::profile::default_profile(),
        )
    }

    /// An analyzer that consults `profile` for pagination naming and field
    /// types before falling back to the built-in heuristics.
    pub fn with_profile(
        enable_stateful_pagination: bool,
        profile: Arc<dyn ConsolidationProfile>,
    ) -> Self {
        Self {
            type_detector: TypeDetector::with_profile(Arc::clone(&profile)),
            profile,
            enable_stateful_pagination,
        }
    }

    /// An analyzer that reads a field seen once as evidence of what it is.
    ///
    /// See [`TypeDetector::generalizing`]. Without it a group of one produces a
    /// copy of its own recording, since a value agrees with itself and is
    /// therefore taken to be constant.
    #[must_use]
    pub fn generalizing(mut self, generalize: bool) -> Self {
        self.type_detector = self.type_detector.generalizing(generalize);
        self
    }

    /// Every value one recording's request carried, addressed by where it came
    /// from.
    ///
    /// `/v2/files/{id}` against `/v2/files/101` yields `capture id -> "101"`;
    /// the same request's `?fields=name` yields `query fields -> "name"`. Path
    /// alignment is positional, which is what the pattern generator produced, so
    /// a path with a different segment count simply contributes no captures.
    ///
    /// A name carrying two different values in one request -- a repeated query
    /// parameter -- is dropped. There is no single value for a field to repeat.
    fn request_values(mock: &MockConfig, pattern_segments: &[&str]) -> RequestValues {
        let mut carried: FxHashMap<RequestKey, Option<String>> = FxHashMap::default();

        let url = crate::consolidator::pattern::request_url(mock);
        let (path, query) = url.split_once('?').unwrap_or((url.as_str(), ""));

        let segments: SmallVec<[&str; 8]> = path.split('/').collect();
        if segments.len() == pattern_segments.len() {
            for (pattern, actual) in pattern_segments.iter().zip(segments.iter()) {
                if let Some(name) = pattern
                    .strip_prefix('{')
                    .and_then(|rest| rest.strip_suffix('}'))
                {
                    record_request_value(
                        &mut carried,
                        EchoSource::Capture,
                        name,
                        (*actual).to_string(),
                    );
                }
            }
        }

        for (name, value) in form_urlencoded::parse(query.as_bytes()) {
            record_request_value(&mut carried, EchoSource::Query, &name, value.into_owned());
        }

        if let Some(match_config) = mock.match_config.as_ref() {
            // A query the converter pinned parameter by parameter rather than
            // leaving in the URL.
            for (name, value) in &match_config.query {
                record_request_value(&mut carried, EchoSource::Query, name, value.clone());
            }

            for (name, matcher) in &match_config.headers {
                let HeaderMatchConfig::Exact(value) = matcher;
                // `~`, `?` and `!` spell a pattern, a presence check and an
                // absence check; none of them is a value to repeat.
                if !value.starts_with(['~', '?', '!']) {
                    record_request_value(
                        &mut carried,
                        EchoSource::Header,
                        &name.to_lowercase(),
                        value.clone(),
                    );
                }
            }

            for (key, value) in &match_config.body {
                // `$`, `~` and `@` prefix a JSONPath, a regex and a contains
                // check. A plain key names a field, and so does a JSONPath that
                // only goes down from the root: the pin that tells recordings of
                // one URL apart is written that way.
                let field = key.strip_prefix("$.").unwrap_or(key);
                if !field.starts_with(['$', '~', '@'])
                    && !field.contains(['[', '*', '?'])
                    && let Some(text) = scalar_text(value)
                {
                    record_request_value(&mut carried, EchoSource::Body, field, text);
                }
            }

            if let Some(graphql) = match_config.graphql.as_ref() {
                for (name, value) in Self::extract_graphql_variables(graphql) {
                    if let Some(text) = scalar_text(&value) {
                        record_request_value(
                            &mut carried,
                            EchoSource::Body,
                            &format!("variables.{name}"),
                            text,
                        );
                    }
                }
            }
        }

        if let Some(body) = mock.recorded_body.as_deref() {
            let mut fields = RecordedPaths::default();
            collect_recorded(body, &mut String::new(), 0, &mut fields);
            for (name, value) in fields {
                // The elements of a list have no name of their own.
                if let Some(value) = value.filter(|_| !name.contains('[')) {
                    record_request_value(&mut carried, EchoSource::Body, &name, value.text);
                }
            }
        }

        carried
            .into_iter()
            .filter_map(|(key, value)| value.map(|value| (key, value)))
            .collect()
    }

    /// Response fields that repeated something the request carried.
    ///
    /// A field qualifies only when *every* recording in the group repeated the
    /// same request value there. One member agreeing by chance is a coincidence;
    /// all of them agreeing is the endpoint answering about what was asked for.
    ///
    /// Fields are addressed by their path in the response, so a value repeated
    /// at `parent.id` or in every `entries[].parent.id` is found as readily as
    /// one at the top level.
    fn find_echoed_fields(
        &self,
        group: &[MockConfig],
        responses: &[&JsonValue],
        url_pattern: &str,
    ) -> FxHashMap<String, EchoedCapture> {
        let mut echoes = FxHashMap::default();
        if group.len() != responses.len() || group.is_empty() {
            return echoes;
        }

        // One recording still shows a request and the answer it got, and a
        // value appearing in both is evidence. It is weaker evidence than
        // several recordings agreeing, so short values are left alone: a `0` in
        // the path and a `0` in the response are as likely to be a coincidence
        // as a correspondence.
        let single = group.len() < 2;
        if single && !self.type_detector.generalizes() {
            return echoes;
        }
        let floor = if single { SHORTEST_LONE_ECHO } else { 0 };

        let pattern_path = url_pattern
            .split_once('?')
            .map_or(url_pattern, |(path, _)| path);
        let pattern_segments: SmallVec<[&str; 8]> = pattern_path.split('/').collect();

        let requests: Vec<RequestValues> = group
            .iter()
            .map(|mock| Self::request_values(mock, &pattern_segments))
            .collect();
        let recorded: Vec<RecordedPaths> = responses.iter().map(|r| recorded_values(r)).collect();

        let Some(first_recorded) = recorded.first() else {
            return echoes;
        };

        // Each field by the first recording that had something in it. Sorted so the same
        // recordings always produce the same template.
        let mut paths: Vec<(&String, &RecordedValue, &RequestValues)> = first_recorded
            .keys()
            .filter_map(|path| {
                recorded
                    .iter()
                    .zip(&requests)
                    .find_map(|(values, request)| {
                        let value = values.get(path)?.as_ref()?;
                        (!value.is_null()).then_some((path, value, request))
                    })
            })
            .collect();
        paths.sort_by_key(|(path, ..)| *path);

        for (path, value, request_of_value) in paths {
            if value.text.len() < floor {
                continue;
            }

            // A field repeating the value bare is the stronger reading, so every
            // exact candidate is tried before any wrapped one.
            let mut candidates: Vec<(&RequestKey, &str, &str)> = request_of_value
                .iter()
                .filter(|(_, carried)| **carried == value.text)
                .map(|(key, _)| (key, "", ""))
                .collect();
            candidates.extend(request_of_value.iter().filter_map(|(key, carried)| {
                affix_around(&value.text, carried).map(|(prefix, suffix)| (key, prefix, suffix))
            }));
            candidates.sort_by(|(one, one_prefix, _), (other, other_prefix, _)| {
                one_prefix
                    .len()
                    .cmp(&other_prefix.len())
                    .then_with(|| source_rank(one.0).cmp(&source_rank(other.0)))
                    .then_with(|| one.1.cmp(&other.1))
            });

            for (key, prefix, suffix) in candidates {
                let repeats_everywhere =
                    recorded
                        .iter()
                        .zip(requests.iter())
                        .all(|(values, request)| {
                            match (values.get(path.as_str()), request.get(key)) {
                                (Some(Some(recorded)), Some(carried)) if recorded.is_null() => {
                                    carried == RecordedValue::NULL
                                }
                                (Some(Some(recorded)), Some(carried)) => {
                                    recorded.quoted == value.quoted
                                        && recorded
                                            .text
                                            .strip_prefix(prefix)
                                            .and_then(|rest| rest.strip_suffix(suffix))
                                            == Some(carried.as_str())
                                }
                                _ => false,
                            }
                        });

                if repeats_everywhere {
                    echoes.insert(
                        path.clone(),
                        EchoedCapture {
                            source: key.0,
                            name: key.1.clone(),
                            quoted: value.quoted,
                            prefix: prefix.to_string(),
                            suffix: suffix.to_string(),
                        },
                    );
                    break;
                }
            }
        }

        echoes
    }

    /// Analyze response patterns across a group to detect field types
    pub fn analyze_response_patterns(
        &self,
        group: &[MockConfig],
        url_pattern: &str,
    ) -> Result<ResponseAnalysis> {
        let responses: Vec<JsonValue> = group
            .iter()
            .filter_map(|mock| {
                mock.response_config
                    .as_ref()
                    .and_then(|rc| rc.body())
                    .and_then(|body| serde_json::from_str(body).ok())
            })
            .collect();
        let refs: Vec<&JsonValue> = responses.iter().collect();
        Ok(self.analyze_parsed_responses(group, &refs, url_pattern))
    }

    /// Analyze response patterns reusing already-parsed JSON response bodies
    /// (avoiding redundant `serde_json::from_str` passes across the group).
    pub fn analyze_response_patterns_with_parsed(
        &self,
        group: &[MockConfig],
        parsed_bodies: &[Option<JsonValue>],
        url_pattern: &str,
    ) -> Result<ResponseAnalysis> {
        let refs: Vec<&JsonValue> = parsed_bodies.iter().filter_map(Option::as_ref).collect();
        Ok(self.analyze_parsed_responses(group, &refs, url_pattern))
    }

    #[allow(clippy::indexing_slicing)] // `responses[0]` guarded by `responses.is_empty()` check
    fn analyze_parsed_responses(
        &self,
        group: &[MockConfig],
        responses: &[&JsonValue],
        url_pattern: &str,
    ) -> ResponseAnalysis {
        if responses.is_empty() {
            return ResponseAnalysis {
                varying_fields: vec![],
                constant_fields: vec![],
                echoed_fields: FxHashMap::default(),
                is_json: false,
                top_level_type: "text".to_string(),
                pagination_pattern: None,
                list_length: (0, 0),
            };
        }

        let top_level_type = match responses[0] {
            JsonValue::Object(_) => "object",
            JsonValue::Array(_) => "array",
            _ => "primitive",
        }
        .to_string();

        if matches!(responses[0], JsonValue::Array(_)) {
            return self.analyze_top_level_array_responses(group, responses, url_pattern);
        }

        if !matches!(responses[0], JsonValue::Object(_)) {
            return ResponseAnalysis {
                varying_fields: vec![],
                constant_fields: vec![],
                echoed_fields: FxHashMap::default(),
                is_json: true,
                top_level_type,
                pagination_pattern: None,
                list_length: (0, 0),
            };
        }

        let evidence = self.distinct_request_responses(group, responses);
        let (varying_fields, constant_fields) = self.analyze_object_fields(&evidence);

        let echoed_fields = self.find_echoed_fields(group, responses, url_pattern);
        let pagination_pattern = self.detect_pagination_pattern_refs(responses, group);

        ResponseAnalysis {
            varying_fields,
            constant_fields,
            echoed_fields,
            is_json: true,
            top_level_type,
            pagination_pattern,
            list_length: (0, 0),
        }
    }

    /// One response per distinct request.
    ///
    /// Ten recordings of the same request are one observation, not ten. A field
    /// that held its value across them agreed with itself, which says nothing
    /// about whether it is fixed; only a field that held its value across
    /// *different* requests is evidence of a constant. Without this a page
    /// loaded twice produces a mock that repeats one folder's name forever.
    ///
    /// Alignment can be lost when a member has no JSON body, and a shorter
    /// response list than group is not safe to pair up; that case falls back to
    /// using every response, which is what the analyzer did before.
    fn distinct_request_responses<'a>(
        &self,
        group: &[MockConfig],
        responses: &[&'a JsonValue],
    ) -> Vec<&'a JsonValue> {
        if !self.type_detector.generalizes() || group.len() != responses.len() {
            return responses.to_vec();
        }

        let mut seen = FxHashSet::default();
        group
            .iter()
            .zip(responses.iter().copied())
            .filter(|(mock, _)| seen.insert(request_identity(mock)))
            .map(|(_, response)| response)
            .collect()
    }

    /// Analyze top-level array responses (e.g., GET /users -> [{...}, {...}])
    fn analyze_top_level_array_responses(
        &self,
        group: &[MockConfig],
        responses: &[&JsonValue],
        url_pattern: &str,
    ) -> ResponseAnalysis {
        let all_objects: Vec<&JsonValue> = responses
            .iter()
            .filter_map(|r| r.as_array())
            .flatten()
            .filter(|v| v.is_object())
            .collect();

        if all_objects.is_empty() {
            return ResponseAnalysis {
                varying_fields: vec![],
                constant_fields: vec![],
                echoed_fields: FxHashMap::default(),
                is_json: true,
                top_level_type: "array".to_string(),
                pagination_pattern: None,
                list_length: (0, 0),
            };
        }

        let (varying_fields, constant_fields) = self.analyze_object_fields(&all_objects);
        let lengths = || responses.iter().filter_map(|r| r.as_array()).map(Vec::len);
        let list_length = (lengths().min().unwrap_or(0), lengths().max().unwrap_or(0));

        ResponseAnalysis {
            varying_fields,
            constant_fields,
            echoed_fields: self.find_echoed_fields(group, responses, url_pattern),
            is_json: true,
            top_level_type: "array".to_string(),
            pagination_pattern: None,
            list_length,
        }
    }

    /// Extract common field analysis logic for objects
    #[allow(clippy::type_complexity, clippy::indexing_slicing)] // `.windows(2)` guarantees 2-element slices; values[0] guarded by non-empty check
    pub fn analyze_object_fields(
        &self,
        objects: &[&JsonValue],
    ) -> (Vec<(String, FieldType)>, Vec<(String, JsonValue)>) {
        let mut all_fields = FxHashSet::default();
        for obj in objects {
            if let JsonValue::Object(map) = obj {
                all_fields.extend(map.keys().cloned());
            }
        }

        let mut varying_fields = Vec::new();
        let mut constant_fields = Vec::new();

        for field in all_fields {
            let values: Vec<&JsonValue> = objects
                .iter()
                .filter_map(|obj| obj.as_object().and_then(|map| map.get(&field)))
                .collect();

            if values.is_empty() {
                continue;
            }

            // A field most of the responses did not carry is answered without
            // it, and one most of them left null is answered null. Both are the
            // same rule: reproduce the shape the recording usually had, since
            // that is the one a client will most often be checking against.
            if values.len() * 2 <= objects.len() {
                continue;
            }
            if values.iter().filter(|value| value.is_null()).count() * 2 > values.len() {
                constant_fields.push((field.clone(), JsonValue::Null));
                continue;
            }

            let total = values.len();
            let values: Vec<&JsonValue> = values
                .into_iter()
                .filter(|value| !value.is_null())
                .collect();
            let nulls = total - values.len();

            let all_same = values.windows(2).all(|w| w[0] == w[1]);
            // One sample is agreement with itself, not evidence that the field
            // is fixed.
            let single = values.len() == 1;
            let holds = all_same && !(single && self.type_detector.generalizes());
            let field_type = if holds {
                None
            } else if single {
                self.type_detector.classify_single(&field, values[0])
            } else {
                Some(self.type_detector.detect_type(&field, &values).0)
            };
            match field_type {
                Some(field_type) => {
                    let field_type = crate::type_detector::nullable(field_type, nulls, total);
                    varying_fields.push((field, field_type));
                }
                None => crate::type_detector::hold(
                    &mut varying_fields,
                    &mut constant_fields,
                    field,
                    values[0],
                    nulls,
                    total,
                ),
            }
        }

        (varying_fields, constant_fields)
    }

    /// Detect pagination patterns in responses with fuzzy field matching
    pub fn detect_pagination_pattern(
        &self,
        responses: &[JsonValue],
        group: &[MockConfig],
    ) -> Option<PaginationPattern> {
        let refs: Vec<&JsonValue> = responses.iter().collect();
        self.detect_pagination_pattern_refs(&refs, group)
    }

    #[allow(clippy::indexing_slicing)] // `objects[0]` guarded by `objects.is_empty()` check
    fn detect_pagination_pattern_refs(
        &self,
        responses: &[&JsonValue],
        group: &[MockConfig],
    ) -> Option<PaginationPattern> {
        if responses.is_empty() || !self.enable_stateful_pagination {
            return None;
        }

        let objects: Vec<&serde_json::Map<String, JsonValue>> =
            responses.iter().filter_map(|r| r.as_object()).collect();

        if objects.is_empty() {
            return None;
        }

        let dialect = self.profile.pagination_dialect();
        let total_field = Self::find_role_field(&objects, PaginationRole::Total, dialect);
        let offset_field = Self::find_role_field(&objects, PaginationRole::Offset, dialect);
        let limit_field = Self::find_role_field(&objects, PaginationRole::Limit, dialect);
        let next_field = Self::find_role_field(&objects, PaginationRole::Next, dialect);
        let prev_field = Self::find_role_field(&objects, PaginationRole::Prev, dialect);
        let has_more_field = Self::find_role_field(&objects, PaginationRole::HasMore, dialect);

        if total_field.is_none() && next_field.is_none() && prev_field.is_none() {
            return None;
        }

        // Determine pagination type based on fields and their values
        let pagination_type = if next_field.is_some() || prev_field.is_some() {
            // Check if next/prev contain URLs (page-based) vs cursors/tokens
            if let Some(ref next_f) = next_field {
                if let Some(val) = objects[0].get(next_f) {
                    if let Some(next_str) = val.as_str() {
                        // If next field contains a URL, it's page-based pagination
                        if next_str.starts_with("http://")
                            || next_str.starts_with("https://")
                            || next_str.contains("?page=")
                        {
                            PaginationType::Page
                        } else {
                            // Otherwise it's cursor-based (tokens, markers, etc.)
                            PaginationType::Cursor
                        }
                    } else if val.is_number() {
                        PaginationType::Page
                    } else {
                        PaginationType::Cursor
                    }
                } else {
                    PaginationType::Cursor
                }
            } else {
                PaginationType::Offset
            }
        } else if offset_field.is_some() {
            PaginationType::Offset
        } else {
            // Has limit but no offset/next/prev - assume offset-based
            PaginationType::Offset
        };

        // Calculate the maximum total seen across all responses (not just first)
        let sample_total = total_field.as_ref().and_then(|field| {
            objects
                .iter()
                .filter_map(|obj| obj.get(field).and_then(serde_json::Value::as_i64))
                .max()
        });

        let query_analysis =
            crate::consolidator::pattern::PatternDetector::analyze_query_param_variations(group);
        let has_pagination_query_params = Self::has_pagination_params(&query_analysis);

        if has_pagination_query_params
            || (total_field.is_some() && (offset_field.is_some() || next_field.is_some()))
        {
            // Extract static query params from next/previous URLs
            let static_query_params = Self::extract_static_query_params(
                &objects,
                next_field.as_ref(),
                prev_field.as_ref(),
                &query_analysis,
            );

            let link_base =
                Self::recorded_link_base(&objects, next_field.as_ref(), prev_field.as_ref());
            let cursor_param = Self::cursor_request_param(&query_analysis);
            let asked = Asked::of(group);
            let names = asked.names();
            let pages = Self::recorded_pages(&objects, &asked, &names);
            let fields = (next_field.as_deref(), has_more_field.as_deref());
            let end = Self::recorded_end(&pages, &pagination_type, fields);

            Some(PaginationPattern {
                page_field: Self::page_field(&pages),
                page_param: names.page,
                limit_param: names.limit,
                offset_param: names.offset,
                page_size: pages
                    .iter()
                    .map(|page| page.asked_for.unwrap_or(0).max(page.length))
                    .max()
                    .unwrap_or(0),
                end,
                total_field,
                offset_field,
                limit_field,
                next_field,
                prev_field,
                has_more_field,
                sample_total,
                pagination_type,
                static_query_params,
                cursor_param,
                link_base,
            })
        } else {
            None
        }
    }

    /// What each recording was asked for, and how much it answered with.
    fn recorded_pages<'a>(
        objects: &[&'a serde_json::Map<String, JsonValue>],
        asked: &Asked,
        names: &AskedNames,
    ) -> Vec<RecordedPage<'a>> {
        // Only then is it known which request an answer was for.
        let is_aligned = asked.0.len() == objects.len();
        let number = |at: usize, name: &Option<String>| {
            let name = name.as_ref().filter(|_| is_aligned)?;
            asked.0.get(at)?.get(name)?.parse::<i64>().ok()
        };
        objects
            .iter()
            .enumerate()
            .map(|(at, object)| RecordedPage {
                object,
                page: number(at, &names.page).or((is_aligned && names.page.is_some()).then_some(1)),
                offset: number(at, &names.offset).unwrap_or(0),
                asked_for: number(at, &names.limit).and_then(|limit| usize::try_from(limit).ok()),
                length: object
                    .values()
                    .filter_map(JsonValue::as_array)
                    .map(Vec::len)
                    .max()
                    .unwrap_or(0),
            })
            .collect()
    }

    /// Where the recording came to the end of the collection, if it did.
    fn recorded_end(
        pages: &[RecordedPage<'_>],
        kind: &PaginationType,
        (next, has_more): (Option<&str>, Option<&str>),
    ) -> Option<(i64, usize)> {
        let ends = |page: &&RecordedPage<'_>| match (has_more, next) {
            (Some(field), _) => page.object.get(field) == Some(&JsonValue::Bool(false)),
            (None, Some(field)) => page.object.get(field).is_none_or(JsonValue::is_null),
            (None, None) => false,
        };
        let last = pages.iter().find(ends)?;
        let at = match kind {
            PaginationType::Page => last.page?,
            PaginationType::Offset => last.offset,
            // A cursor does not say which page it stands for, but they were all recorded.
            PaginationType::Cursor => i64::try_from(pages.len()).ok()?,
        };
        Some((at, last.length))
    }

    /// The field that repeated the number of the page that was asked for.
    fn page_field(pages: &[RecordedPage<'_>]) -> Option<String> {
        const NAMES: [&str; 5] = [
            "page",
            "current_page",
            "currentPage",
            "page_number",
            "pageNumber",
        ];
        let repeats = |name: &&str| {
            pages.iter().all(|page| {
                page.page.is_some()
                    && page.object.get(*name).and_then(JsonValue::as_i64) == page.page
            })
        };
        NAMES.into_iter().find(repeats).map(str::to_owned)
    }

    /// The query parameter the client hands a cursor back in.
    ///
    /// A cursor endpoint is a loop: the answer names a marker and the next
    /// request carries it. Without knowing which parameter that is, a template
    /// cannot answer the page it was actually asked for.
    fn cursor_request_param(query_analysis: &QueryParamAnalysis) -> Option<String> {
        /// What clients call the parameter, beyond the ones the type detector
        /// already lists. `marker` is the common one here.
        const EXTRA_CURSOR_NAMES: [&str; 4] = ["marker", "page_token", "pageToken", "next_marker"];

        query_analysis
            .varying_params
            .iter()
            .find(|name| {
                let plain = name.to_lowercase();
                crate::type_detector::constants::CURSOR_KEYS.contains(&plain.as_str())
                    || EXTRA_CURSOR_NAMES.contains(&plain.as_str())
            })
            .cloned()
    }

    /// Where the recorded `next` or `previous` links pointed, query stripped.
    ///
    /// Both fields are consulted because the first page has no `previous` and
    /// the last has no `next`, and either one names the same endpoint.
    fn recorded_link_base(
        objects: &[&serde_json::Map<String, JsonValue>],
        next_field: Option<&String>,
        prev_field: Option<&String>,
    ) -> Option<String> {
        objects
            .iter()
            .flat_map(|object| {
                [next_field, prev_field]
                    .into_iter()
                    .flatten()
                    .filter_map(|field| object.get(field))
            })
            .filter_map(JsonValue::as_str)
            .filter(|link| link.starts_with("http://") || link.starts_with("https://"))
            .map(|link| {
                link.split_once('?')
                    .map_or(link, |(base, _)| base)
                    .to_string()
            })
            .next()
    }

    fn has_pagination_params(query_analysis: &QueryParamAnalysis) -> bool {
        query_analysis.varying_params.iter().any(|p| {
            p == "offset"
                || p == "limit"
                || p == "page"
                || p == "per_page"
                || p == "marker"
                || p == "cursor"
        })
    }

    /// Extract static (non-pagination) query parameters from next/previous URLs
    fn extract_static_query_params(
        objects: &[&serde_json::Map<String, JsonValue>],
        next_field: Option<&String>,
        prev_field: Option<&String>,
        _query_analysis: &crate::consolidator::pattern::QueryParamAnalysis,
    ) -> String {
        // Try to get a sample URL from next or previous field
        let sample_url = next_field
            .and_then(|field| {
                objects
                    .iter()
                    .find_map(|obj| obj.get(field).and_then(|v| v.as_str()))
            })
            .or_else(|| {
                prev_field.and_then(|field| {
                    objects
                        .iter()
                        .find_map(|obj| obj.get(field).and_then(|v| v.as_str()))
                })
            });

        let Some(url) = sample_url else {
            return String::new();
        };
        let Some((_, query_string)) = url.split_once('?') else {
            return String::new();
        };

        // Percent-decode before comparing names, and re-encode after, so a
        // parameter whose value contains `=` or `&` survives the round trip --
        // hand-splitting on those characters truncated it.
        let kept: Vec<(String, String)> = form_urlencoded::parse(query_string.as_bytes())
            .filter(|(name, _)| !PAGINATION_PARAMS.contains(&name.as_ref()))
            .map(|(name, value)| (name.into_owned(), value.into_owned()))
            .collect();

        if kept.is_empty() {
            return String::new();
        }

        form_urlencoded::Serializer::new(String::new())
            .extend_pairs(kept)
            .finish()
    }

    /// Find the field playing a pagination role, across every response in the group.
    ///
    /// Two things this does that plain substring matching did not. It looks at
    /// *all* the responses rather than the first, and requires the field in all
    /// of them -- a key that appears in one page and not the next cannot be
    /// driving pagination. And it checks the value fits the role: `account_number`
    /// contains "num" and used to be picked as a total count, which then drove
    /// the generated pagination template off a customer's account number.
    fn find_role_field(
        objects: &[&serde_json::Map<String, JsonValue>],
        role: PaginationRole,
        dialect: Option<&PaginationDialect>,
    ) -> Option<String> {
        let present_everywhere = |field: &str| {
            objects
                .iter()
                .all(|obj| obj.get(field).is_some_and(|value| role.value_fits(value)))
        };

        // The API's own naming wins outright: a profile that says its cursor is
        // called `continuation` is stating fact, not offering a hint.
        if let Some(dialect) = dialect {
            for field in role.dialect_names(dialect) {
                if present_everywhere(field) {
                    return Some(field.clone());
                }
            }
        }

        for &field in role.exact_names() {
            if present_everywhere(field) {
                return Some(field.to_string());
            }
        }

        let first = objects.first()?;
        let mut candidates: Vec<&String> = first
            .keys()
            .filter(|key| role.matches_name(key))
            .filter(|key| present_everywhere(key))
            .collect();

        // Shortest name first: the fewer extra characters around the pattern, the
        // likelier the key is about the role rather than merely containing the
        // word. Alphabetical breaks ties so the choice does not depend on map order.
        candidates.sort_by(|a, b| a.len().cmp(&b.len()).then_with(|| a.cmp(b)));
        candidates.first().map(|key| (*key).clone())
    }

    /// Analyze GraphQL variables across a group of mocks to detect varying vs constant variables
    ///
    /// This is used to determine which variables should be extracted for template generation.
    /// For example, if all mocks have the same GraphQL operation but different variable values,
    /// we can create a template that extracts those variables from the request.
    #[allow(clippy::indexing_slicing)] // `.windows(2)` guarantees 2-element slices; values[0] guarded by non-empty check
    pub fn analyze_graphql_variables(group: &[MockConfig]) -> GraphQLVariableAnalysis {
        use rustc_hash::FxHashMap;

        // Collect all variables from all mocks
        let mut all_variables: FxHashMap<String, Vec<JsonValue>> = FxHashMap::default();

        for mock in group {
            if let Some(ref match_config) = mock.match_config
                && let Some(ref graphql) = match_config.graphql
            {
                // Extract variables from the GraphQL config
                let variables = Self::extract_graphql_variables(graphql);

                for (key, value) in variables {
                    all_variables.entry(key).or_default().push(value);
                }
            }
        }

        if all_variables.is_empty() {
            return GraphQLVariableAnalysis::empty();
        }

        // Analyze which variables vary vs are constant
        let mut varying_variables = Vec::new();
        let mut constant_variables = Vec::new();

        for (key, values) in &all_variables {
            // Check if all values are the same
            if values.len() == 1 || values.windows(2).all(|w| w[0] == w[1]) {
                // Constant variable - all values are the same
                constant_variables.push((key.clone(), values[0].clone()));
            } else {
                // Varying variable - values differ
                varying_variables.push(key.clone());
            }
        }

        GraphQLVariableAnalysis {
            varying_variables: varying_variables.clone(),
            constant_variables,
            has_variables: true,
            has_varying_variables: !varying_variables.is_empty(),
        }
    }

    /// Extract variables from a GraphQL config
    fn extract_graphql_variables(
        graphql: &crate::config::matcher::GraphQLMatchConfig,
    ) -> FxHashMap<String, JsonValue> {
        use crate::config::matcher::GraphQLMatchConfig;

        match graphql {
            GraphQLMatchConfig::Structured { variables, .. } => variables.clone(),
            _ => FxHashMap::default(),
        }
    }

    /// Analyze MCP `tools/call` or `prompts/get` arguments across a group of mocks
    /// to detect varying vs constant argument keys for `{{ args.<key> }}` templating.
    #[must_use]
    pub fn analyze_mcp_arguments(group: &[MockConfig]) -> McpArgumentAnalysis {
        if group.is_empty() {
            return McpArgumentAnalysis::empty();
        }

        let per_mock: Vec<FxHashMap<String, JsonValue>> =
            group.iter().map(extract_mcp_arguments).collect();

        let mut all_keys: FxHashSet<String> = FxHashSet::default();
        for map in &per_mock {
            for k in map.keys() {
                all_keys.insert(k.clone());
            }
        }

        if all_keys.is_empty() {
            return McpArgumentAnalysis::empty();
        }

        let mut sorted_keys: Vec<String> = all_keys.into_iter().collect();
        sorted_keys.sort_unstable();

        let mut varying_arguments = Vec::new();
        let mut constant_arguments = Vec::new();

        for key in sorted_keys {
            let first_val = per_mock.first().and_then(|m| m.get(&key));
            let all_equal =
                first_val.is_some() && per_mock.iter().all(|m| m.get(&key) == first_val);
            if all_equal && let Some(val) = first_val {
                constant_arguments.push((key, val.clone()));
            } else {
                varying_arguments.push(key);
            }
        }

        let has_varying_arguments = !varying_arguments.is_empty();
        McpArgumentAnalysis {
            varying_arguments,
            constant_arguments,
            has_arguments: true,
            has_varying_arguments,
        }
    }
}

/// Extract flattened scalar/value argument entries from a mock's `match.mcp`.
#[must_use]
pub fn extract_mcp_arguments(mock: &MockConfig) -> FxHashMap<String, JsonValue> {
    use crate::config::mcp::McpMatchConfig;

    let mut out = FxHashMap::default();
    let Some(McpMatchConfig::Structured(structured)) =
        mock.match_config.as_ref().and_then(|m| m.mcp.as_ref())
    else {
        return out;
    };

    for (key, val) in &structured.arguments {
        flatten_mcp_arg(key, val, 0, &mut out);
    }
    out
}

fn flatten_mcp_arg(
    prefix: &str,
    value: &JsonValue,
    depth: usize,
    out: &mut FxHashMap<String, JsonValue>,
) {
    if depth >= 4 {
        out.insert(prefix.to_string(), value.clone());
        return;
    }
    if let Some(obj) = value.as_object() {
        for (k, v) in obj {
            let path = format!("{prefix}.{k}");
            flatten_mcp_arg(&path, v, depth + 1, out);
        }
    } else {
        out.insert(prefix.to_string(), value.clone());
    }
}

fn is_valid_tera_path(key: &str) -> bool {
    !key.is_empty()
        && key.split('.').all(|seg| {
            !seg.is_empty() && seg.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        })
}

/// Synthesize a Tera template string (using `{{ <var_prefix>.<key> }}`) that
/// reproduces every recorded sample string from its corresponding request arguments
/// or URI template captures.
///
/// Returns `Some(template)` when at least one placeholder was substituted AND
/// the resulting template reproduces every sample verbatim.
#[must_use]
#[allow(clippy::implicit_hasher)]
pub fn template_mcp_string_with_args(
    samples: &[(&str, &FxHashMap<String, JsonValue>)],
    varying_keys: &[String],
    var_prefix: &str,
) -> Option<String> {
    let (first_text, first_args) = *samples.first()?;
    if samples.len() < 2 || varying_keys.is_empty() {
        return None;
    }
    // If every sample already has the exact same literal string, keep it constant.
    if samples.iter().all(|(text, _)| *text == first_text) {
        return None;
    }

    // 1. Direct whole-string match against a single varying key.
    for key in varying_keys {
        if !is_valid_tera_path(key) {
            continue;
        }
        let all_match = samples.iter().all(|(text, args)| {
            args.get(key)
                .and_then(scalar_text)
                .is_some_and(|val| val == *text)
        });
        if all_match {
            return Some(format!("{{{{ {var_prefix}.{key} }}}}"));
        }
    }

    // 2. Multi-argument substring interpolation: replace non-overlapping occurrences
    //    in sample[0] (longest argument value first), then verify against all samples.
    let mut key_vals: Vec<(&String, String)> = varying_keys
        .iter()
        .filter(|k| is_valid_tera_path(k))
        .filter_map(|k| {
            let text = first_args.get(k).and_then(scalar_text)?;
            (!text.is_empty()).then_some((k, text))
        })
        .collect();
    // Longest first prevents a short arg value from eating part of a longer one.
    key_vals.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then_with(|| a.0.cmp(b.0)));

    // Find non-overlapping byte spans in `first_text` to substitute.
    let mut occupied = vec![false; first_text.len()];
    let mut replacements: Vec<(usize, usize, String)> = Vec::new();

    for (key, val) in &key_vals {
        let mut search_from = 0usize;
        while let Some(slice) = first_text.get(search_from..) {
            let Some(rel_pos) = slice.find(val.as_str()) else {
                break;
            };
            let start = search_from + rel_pos;
            let end = start + val.len();
            let overlaps = occupied
                .get(start..end)
                .is_none_or(|span| span.iter().any(|&used| used));
            if !overlaps {
                if let Some(span) = occupied.get_mut(start..end) {
                    span.fill(true);
                }
                replacements.push((start, end, (*key).clone()));
            }
            search_from = end.max(search_from + 1);
        }
    }

    if replacements.is_empty() {
        return None;
    }

    replacements.sort_by_key(|(start, _, _)| *start);

    // Build literal/placeholder segments and verify every sample reproduces verbatim.
    let mut segments: Vec<(&str, Option<&str>)> = Vec::with_capacity(replacements.len() + 1);
    let mut cursor = 0usize;
    for (start, end, key) in &replacements {
        let lit = first_text.get(cursor..*start)?;
        segments.push((lit, Some(key.as_str())));
        cursor = *end;
    }
    let tail = first_text.get(cursor..)?;
    segments.push((tail, None));

    let verified = samples.iter().all(|(expected_text, args)| {
        let mut rendered = String::with_capacity(expected_text.len());
        for (lit, key_opt) in &segments {
            rendered.push_str(lit);
            if let Some(key) = key_opt {
                let Some(val) = args.get(*key).and_then(scalar_text) else {
                    return false;
                };
                rendered.push_str(&val);
            }
        }
        rendered == *expected_text
    });

    if !verified {
        return None;
    }

    let mut template = String::new();
    for (lit, key_opt) in &segments {
        template.push_str(lit);
        if let Some(key) = key_opt {
            template.push_str("{{ ");
            template.push_str(var_prefix);
            template.push('.');
            template.push_str(key);
            template.push_str(" }}");
        }
    }
    Some(template)
}

/// Recursively template a JSON value (e.g. MCP `structuredContent`, `content`,
/// or `messages`) across multiple samples using `{{ <var_prefix>.<key> }}`.
#[must_use]
#[allow(clippy::implicit_hasher)]
pub fn template_mcp_value_with_args(
    samples: &[(&JsonValue, &FxHashMap<String, JsonValue>)],
    varying_keys: &[String],
    var_prefix: &str,
) -> JsonValue {
    let Some((first_val, _)) = samples.first() else {
        return JsonValue::Null;
    };

    if samples.iter().all(|(v, _)| *v == *first_val) {
        return (*first_val).clone();
    }

    match first_val {
        JsonValue::Object(first_map) => {
            if samples.iter().all(|(v, _)| v.is_object()) {
                let mut out = serde_json::Map::new();
                for (k, _) in first_map {
                    let child_samples: Vec<(&JsonValue, &FxHashMap<String, JsonValue>)> = samples
                        .iter()
                        .filter_map(|(v, args)| v.get(k).map(|child| (child, *args)))
                        .collect();
                    if child_samples.len() == samples.len() {
                        out.insert(
                            k.clone(),
                            template_mcp_value_with_args(&child_samples, varying_keys, var_prefix),
                        );
                    } else if let Some(first_child) = first_map.get(k) {
                        out.insert(k.clone(), first_child.clone());
                    }
                }
                return JsonValue::Object(out);
            }
            (*first_val).clone()
        }
        JsonValue::Array(first_arr) => {
            let same_len = samples
                .iter()
                .all(|(v, _)| v.as_array().is_some_and(|a| a.len() == first_arr.len()));
            if same_len {
                let mut out = Vec::with_capacity(first_arr.len());
                for idx in 0..first_arr.len() {
                    let elem_samples: Vec<(&JsonValue, &FxHashMap<String, JsonValue>)> = samples
                        .iter()
                        .filter_map(|(v, args)| {
                            v.as_array()
                                .and_then(|arr| arr.get(idx))
                                .map(|el| (el, *args))
                        })
                        .collect();
                    out.push(template_mcp_value_with_args(
                        &elem_samples,
                        varying_keys,
                        var_prefix,
                    ));
                }
                return JsonValue::Array(out);
            }
            (*first_val).clone()
        }
        JsonValue::String(_) => {
            let str_samples: Vec<(&str, &FxHashMap<String, JsonValue>)> = samples
                .iter()
                .filter_map(|(v, args)| v.as_str().map(|s| (s, *args)))
                .collect();
            if str_samples.len() == samples.len()
                && let Some(tmpl) =
                    template_mcp_string_with_args(&str_samples, varying_keys, var_prefix)
            {
                return JsonValue::String(tmpl);
            }
            (*first_val).clone()
        }
        JsonValue::Number(_) | JsonValue::Bool(_) => {
            for key in varying_keys {
                if !is_valid_tera_path(key) {
                    continue;
                }
                let all_match = samples.iter().all(|(v, args)| args.get(key) == Some(*v));
                if all_match {
                    return JsonValue::String(format!("{{{{ {var_prefix}.{key} }}}}"));
                }
            }
            (*first_val).clone()
        }
        JsonValue::Null => JsonValue::Null,
    }
}

/// Infer an RFC 6570 URI template (such as `logs://service/{name}`) from a group
/// of recorded MCP `resources/read` URIs.
///
/// Returns `Some((template, capture_names))` when at least two distinct URIs share
/// a scheme and segment structure with at least one constant segment and one varying segment.
#[must_use]
pub fn infer_mcp_uri_template(uris: &[&str]) -> Option<(String, Vec<String>)> {
    if uris.len() < 2 {
        return None;
    }

    let first = *uris.first()?;
    let (scheme, _) = first.split_once("://")?;
    let prefix = format!("{scheme}://");

    let mut split_segments: Vec<Vec<&str>> = Vec::with_capacity(uris.len());
    let mut distinct_uris: FxHashSet<&str> = FxHashSet::default();
    for uri in uris {
        let rest = uri.strip_prefix(&prefix)?;
        distinct_uris.insert(*uri);
        split_segments.push(rest.split('/').collect());
    }

    if distinct_uris.len() < 2 {
        return None;
    }

    let seg_count = split_segments.first()?.len();
    if seg_count == 0 || !split_segments.iter().all(|s| s.len() == seg_count) {
        return None;
    }

    let mut template_segments: Vec<String> = Vec::with_capacity(seg_count);
    let mut capture_names: Vec<String> = Vec::new();
    let mut used_names: FxHashSet<String> = FxHashSet::default();
    let mut constant_count = 0usize;

    for pos in 0..seg_count {
        let first_seg = *split_segments.first()?.get(pos)?;
        let all_same = split_segments
            .iter()
            .all(|segs| segs.get(pos) == Some(&first_seg));
        if all_same {
            constant_count += 1;
            template_segments.push(first_seg.to_string());
        } else {
            let values: Vec<&str> = split_segments
                .iter()
                .filter_map(|segs| segs.get(pos).copied())
                .collect();
            let prev_literal = pos
                .checked_sub(1)
                .and_then(|p| template_segments.get(p))
                .filter(|s| !s.is_empty() && !s.starts_with('{'))
                .map(String::as_str);

            let base_name = choose_uri_param_name(&values, prev_literal);
            let mut param_name = base_name.clone();
            let mut suffix = 2usize;
            while !used_names.insert(param_name.clone()) {
                param_name = format!("{base_name}{suffix}");
                suffix += 1;
            }
            capture_names.push(param_name.clone());
            template_segments.push(format!("{{{param_name}}}"));
        }
    }

    if capture_names.is_empty() || (constant_count == 0 && seg_count > 1) {
        return None;
    }

    let template = format!("{prefix}{}", template_segments.join("/"));
    Some((template, capture_names))
}

fn choose_uri_param_name(values: &[&str], prev_literal: Option<&str>) -> String {
    let all_numeric = !values.is_empty()
        && values
            .iter()
            .all(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()));
    if all_numeric {
        return "id".to_string();
    }
    let all_uuid = !values.is_empty()
        && values
            .iter()
            .all(|v| v.len() == 36 && v.bytes().filter(|&b| b == b'-').count() == 4);
    if all_uuid {
        return "id".to_string();
    }

    if let Some(prev) = prev_literal {
        let lower = prev.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "service" | "services" | "app" | "apps" | "file" | "files" | "env" | "cluster"
        ) {
            return "name".to_string();
        }
        let cleaned: String = lower
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
            .collect();
        if let Some(singular) = cleaned.strip_suffix('s')
            && singular.len() >= 2
        {
            return singular.to_string();
        }
        if !cleaned.is_empty() {
            return "name".to_string();
        }
    }

    "name".to_string()
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::string_slice
)]
mod tests {
    use super::*;
    use crate::config::{MatchConfig, ReturnConfig};
    use rustc_hash::FxHashMap;

    fn mock_answering(id: &str, url: &str, body: &str) -> MockConfig {
        MockConfig {
            id: id.into(),
            match_config: Some(MatchConfig {
                methods: vec!["GET".to_string()],
                urls: vec![url.to_string()],
                ..Default::default()
            }),
            response_config: Some(ReturnConfig::Structured {
                status: Some(200),
                headers: FxHashMap::default(),
                body: Some(body.to_string()),
                template: None,
                file: None,
                template_file: None,
                json: Box::new(serde_json::Value::Null),
                mcp: None,
                ai: None,
            }),
            ..MockConfig::default()
        }
    }

    #[test]
    fn a_response_that_wraps_its_resource_still_echoes_the_path_id() {
        let analyzer = ResponseAnalyzer::new(true);

        // The id is one level down, which is how most APIs answer. The theme's
        // id is one too, and it is not the one the URL named.
        let wrapped = vec![
            mock_answering(
                "a",
                "exact:/v2/folder/9848115997/extras",
                r#"{"theme": {"id": 1}, "folder": {"id": 9848115997, "name": "One"}}"#,
            ),
            mock_answering(
                "b",
                "exact:/v2/folder/9850347912/extras",
                r#"{"theme": {"id": 1}, "folder": {"id": 9850347912, "name": "Two"}}"#,
            ),
        ];
        let analysis = analyzer
            .analyze_response_patterns(&wrapped, "/v2/folder/{id}/extras")
            .unwrap();
        assert_eq!(
            analysis.echoed_fields.get("folder.id").map(|e| &e.name),
            Some(&"id".to_string()),
            "a merged mock must echo the id it matched on, not invent one"
        );
        assert!(
            !analysis.echoed_fields.contains_key("theme.id"),
            "the theme's id is not the folder the URL named"
        );

        // Unwrapped is the case that already worked, and must keep working.
        let flat = vec![
            mock_answering("a", "exact:/v2/folder/1", r#"{"id": 1, "name": "One"}"#),
            mock_answering("b", "exact:/v2/folder/2", r#"{"id": 2, "name": "Two"}"#),
        ];
        assert!(
            analyzer
                .analyze_response_patterns(&flat, "/v2/folder/{id}")
                .unwrap()
                .echoed_fields
                .contains_key("id")
        );
    }

    #[test]
    fn a_listing_does_not_identify_itself_by_the_ids_it_contains() {
        let analyzer = ResponseAnalyzer::new(true);

        // `/v2/folder/1/items` answering with an entry whose id is 1 says
        // nothing about the collection. Binding on it would give every item the
        // folder's id.
        let listing = vec![
            mock_answering(
                "a",
                "exact:/v2/folder/1/items",
                r#"{"entries": [{"id": 1, "name": "a"}, {"id": 7, "name": "b"}]}"#,
            ),
            mock_answering(
                "b",
                "exact:/v2/folder/2/items",
                r#"{"entries": [{"id": 2, "name": "c"}, {"id": 9, "name": "d"}]}"#,
            ),
        ];
        assert!(
            analyzer
                .analyze_response_patterns(&listing, "/v2/folder/{id}/items")
                .unwrap()
                .echoed_fields
                .is_empty(),
            "an id found inside a list is an item's, not the collection's"
        );
    }

    #[test]
    fn test_pagination_pattern_detection_offset_based() {
        let analyzer = ResponseAnalyzer::new(true);

        let mocks = vec![
            MockConfig {
                recorded_body: None,
                id: "test-1".into(),
                description: None,
                priority: 100,
                enabled: true,
                once: false,
                times: None,
                chaos: None,
                scope: None,
                vars: None,
                match_config: Some(MatchConfig {
                    methods: vec!["GET".to_string()],
                    urls: vec!["exact:/api/items?offset=0&limit=10".to_string()],
                    ..Default::default()
                }),
                request: None,
                response_config: Some(ReturnConfig::Structured {
                    status: Some(200),
                    headers: FxHashMap::default(),
                    body: Some(
                        r#"{"total_count": 100, "offset": 0, "limit": 10, "items": []}"#
                            .to_string(),
                    ),
                    template: None,
                    file: None,
                    template_file: None,
                    json: Box::new(serde_json::Value::Null),
                    mcp: None,
                    ai: None,
                }),
                patch: None,
                delay: None,
                network_error: None,
                sse: None,
                ws: None,
                serve: None,
                when: None,
                states: None,
                fire: None,
                on_conflict: None,
            },
            MockConfig {
                recorded_body: None,
                id: "test-2".into(),
                description: None,
                priority: 100,
                enabled: true,
                once: false,
                times: None,
                chaos: None,
                scope: None,
                vars: None,
                match_config: Some(MatchConfig {
                    methods: vec!["GET".to_string()],
                    urls: vec!["exact:/api/items?offset=10&limit=10".to_string()],
                    ..Default::default()
                }),
                request: None,
                response_config: Some(ReturnConfig::Structured {
                    status: Some(200),
                    headers: FxHashMap::default(),
                    body: Some(
                        r#"{"total_count": 100, "offset": 10, "limit": 10, "items": []}"#
                            .to_string(),
                    ),
                    template: None,
                    file: None,
                    template_file: None,
                    json: Box::new(serde_json::Value::Null),
                    mcp: None,
                    ai: None,
                }),
                patch: None,
                delay: None,
                network_error: None,
                sse: None,
                ws: None,
                serve: None,
                when: None,
                states: None,
                fire: None,
                on_conflict: None,
            },
        ];

        let responses: Vec<JsonValue> = mocks
            .iter()
            .filter_map(|m| {
                m.response_config
                    .as_ref()
                    .and_then(|rc| rc.body())
                    .and_then(|b| serde_json::from_str(b).ok())
            })
            .collect();

        let pattern = analyzer.detect_pagination_pattern(&responses, &mocks);
        assert!(pattern.is_some(), "Should detect pagination pattern");

        let pattern = pattern.unwrap();
        assert_eq!(pattern.pagination_type, PaginationType::Offset);
        assert!(pattern.total_field.is_some());
        assert!(pattern.offset_field.is_some());
        assert!(pattern.limit_field.is_some());
        assert_eq!(pattern.sample_total, Some(100));
    }

    #[test]
    fn test_extract_static_query_params_from_next_url() {
        let json_val = serde_json::json!({
          "count": 80,
          "next": "https://api.example.com/docs?status=active&sort=desc&page=2&limit=10",
          "previous": null,
          "results": []
        });
        let objects = vec![json_val.as_object().unwrap()];

        let next_field = Some("next".to_string());
        let prev_field = Some("previous".to_string());
        let query_analysis = crate::consolidator::pattern::QueryParamAnalysis {
            has_variations: true,
            has_common_base_path: true,
            varying_params: vec![],
            constant_params: vec![],
            variation_count: 1,
        };

        let static_params = ResponseAnalyzer::extract_static_query_params(
            &objects,
            next_field.as_ref(),
            prev_field.as_ref(),
            &query_analysis,
        );

        assert_eq!(static_params, "status=active&sort=desc");
    }

    #[test]
    fn test_extract_static_query_params_filters_pagination_params() {
        let json_val = serde_json::json!({
          "total": 100,
          "next": "https://api.example.com/items?filter=enabled&offset=20&limit=10&include=meta",
          "results": []
        });
        let objects = vec![json_val.as_object().unwrap()];

        let next_field = Some("next".to_string());
        let prev_field = None;
        let query_analysis = crate::consolidator::pattern::QueryParamAnalysis {
            has_variations: false,
            has_common_base_path: true,
            varying_params: vec![],
            constant_params: vec![],
            variation_count: 1,
        };

        let static_params = ResponseAnalyzer::extract_static_query_params(
            &objects,
            next_field.as_ref(),
            prev_field.as_ref(),
            &query_analysis,
        );

        // Should include filter and include, but NOT offset or limit
        assert_eq!(static_params, "filter=enabled&include=meta");
    }

    #[test]
    fn test_extract_static_query_params_from_previous_url() {
        let json_val = serde_json::json!({
          "count": 50,
          "next": null,
          "previous": "https://api.example.com/data?q=test&category=docs&page=1&limit=20",
          "results": []
        });
        let objects = vec![json_val.as_object().unwrap()];

        let next_field = Some("next".to_string());
        let prev_field = Some("previous".to_string());
        let query_analysis = crate::consolidator::pattern::QueryParamAnalysis {
            has_variations: false,
            has_common_base_path: true,
            varying_params: vec![],
            constant_params: vec![],
            variation_count: 1,
        };

        let static_params = ResponseAnalyzer::extract_static_query_params(
            &objects,
            next_field.as_ref(),
            prev_field.as_ref(),
            &query_analysis,
        );

        // Should extract from previous URL when next is null
        assert_eq!(static_params, "q=test&category=docs");
    }

    #[test]
    fn test_extract_static_query_params_no_urls() {
        let json_val = serde_json::json!({
          "total": 10,
          "results": []
        });
        let objects = vec![json_val.as_object().unwrap()];

        let next_field = None;
        let prev_field = None;
        let query_analysis = crate::consolidator::pattern::QueryParamAnalysis {
            has_variations: false,
            has_common_base_path: true,
            varying_params: vec![],
            constant_params: vec![],
            variation_count: 1,
        };

        let static_params = ResponseAnalyzer::extract_static_query_params(
            &objects,
            next_field.as_ref(),
            prev_field.as_ref(),
            &query_analysis,
        );

        // Should return empty string when no URLs available
        assert_eq!(static_params, "");
    }

    #[test]
    fn test_pagination_pattern_has_static_query_params() {
        let analyzer = ResponseAnalyzer::new(true);

        let mocks = vec![
            MockConfig {
                recorded_body: None,
                id: "test-1".into(),
                description: None,
                priority: 100,
                enabled: true,
                once: false,
                times: None,
                chaos: None,
                scope: None,
                vars: None,
                match_config: Some(MatchConfig {
                    methods: vec!["GET".to_string()],
                    urls: vec![
                        "exact:/api/search?q=test&status=active&page=1&limit=10".to_string(),
                    ],
                    ..Default::default()
                }),
                request: None,
                response_config: Some(ReturnConfig::Structured {
                    status: Some(200),
                    headers: FxHashMap::default(),
                    body: Some(
                        r#"{
              "count": 100,
              "next": "https://api.example.com/search?q=test&status=active&page=2&limit=10",
              "previous": null,
              "results": [{"id": 1}]
            }"#
                        .to_string(),
                    ),
                    template: None,
                    file: None,
                    template_file: None,
                    json: Box::new(serde_json::Value::Null),
                    mcp: None,
                    ai: None,
                }),
                patch: None,
                delay: None,
                network_error: None,
                sse: None,
                ws: None,
                serve: None,
                when: None,
                states: None,
                fire: None,
                on_conflict: None,
            },
            MockConfig {
                recorded_body: None,
                id: "test-2".into(),
                description: None,
                priority: 99,
                enabled: true,
                once: false,
                times: None,
                chaos: None,
                scope: None,
                vars: None,
                match_config: Some(MatchConfig {
                    methods: vec!["GET".to_string()],
                    urls: vec![
                        "exact:/api/search?q=test&status=active&page=2&limit=10".to_string(),
                    ],
                    ..Default::default()
                }),
                request: None,
                response_config: Some(ReturnConfig::Structured {
                    status: Some(200),
                    headers: FxHashMap::default(),
                    body: Some(
                        r#"{
              "count": 100,
              "next": "https://api.example.com/search?q=test&status=active&page=3&limit=10",
              "previous": "https://api.example.com/search?q=test&status=active&page=1&limit=10",
              "results": [{"id": 2}]
            }"#
                        .to_string(),
                    ),
                    template: None,
                    file: None,
                    template_file: None,
                    json: Box::new(serde_json::Value::Null),
                    mcp: None,
                    ai: None,
                }),
                patch: None,
                delay: None,
                network_error: None,
                sse: None,
                ws: None,
                serve: None,
                when: None,
                states: None,
                fire: None,
                on_conflict: None,
            },
        ];

        let responses: Vec<serde_json::Value> = mocks
            .iter()
            .filter_map(|m| {
                m.response_config
                    .as_ref()
                    .and_then(|rc| rc.body())
                    .and_then(|b| serde_json::from_str(b).ok())
            })
            .collect();

        let pattern = analyzer.detect_pagination_pattern(&responses, &mocks);
        assert!(pattern.is_some(), "Should detect pagination pattern");

        let pattern = pattern.unwrap();
        assert_eq!(pattern.pagination_type, PaginationType::Page);
        assert_eq!(pattern.static_query_params, "q=test&status=active");
    }

    #[test]
    fn test_no_duplicate_next_field_fuzzy_matching() {
        // This test verifies that "next" is NOT matched as has_more_field
        let analyzer = ResponseAnalyzer::new(true);

        let mocks = vec![MockConfig {
            recorded_body: None,
            id: "test-1".into(),
            description: None,
            priority: 100,
            enabled: true,
            once: false,
            times: None,
            chaos: None,
            scope: None,
            vars: None,
            match_config: Some(MatchConfig {
                methods: vec!["GET".to_string()],
                urls: vec!["exact:/api/docs?page=1&limit=10".to_string()],
                ..Default::default()
            }),
            request: None,
            response_config: Some(ReturnConfig::Structured {
                status: Some(200),
                headers: FxHashMap::default(),
                body: Some(
                    r#"{
            "count": 80,
            "next": "https://api.example.com/docs?page=2&limit=10",
            "previous": null,
            "results": []
          }"#
                    .to_string(),
                ),
                template: None,
                file: None,
                template_file: None,
                json: Box::new(serde_json::Value::Null),
                mcp: None,
                ai: None,
            }),
            patch: None,
            delay: None,
            network_error: None,
            sse: None,
            ws: None,
            serve: None,
            when: None,
            states: None,
            fire: None,
            on_conflict: None,
        }];

        let responses: Vec<serde_json::Value> = mocks
            .iter()
            .filter_map(|m| {
                m.response_config
                    .as_ref()
                    .and_then(|rc| rc.body())
                    .and_then(|b| serde_json::from_str(b).ok())
            })
            .collect();

        let pattern = analyzer.detect_pagination_pattern(&responses, &mocks);
        assert!(pattern.is_some());

        let pattern = pattern.unwrap();
        // "next" should be detected as next_field, NOT as has_more_field
        assert_eq!(pattern.next_field, Some("next".to_string()));
        assert_eq!(pattern.has_more_field, None);
    }

    // GraphQL Variable Analysis Tests

    #[test]
    fn test_graphql_variable_analysis_varying_variables() {
        use crate::config::matcher::{GraphQLMatchConfig, MatchConfig};

        let mocks = vec![
            MockConfig {
                recorded_body: None,
                id: "get-user-1".into(),
                description: None,
                priority: 100,
                enabled: true,
                once: false,
                times: None,
                chaos: None,
                scope: None,
                vars: None,
                match_config: Some(MatchConfig {
                    methods: vec!["POST".to_string()],
                    urls: vec!["/graphql".to_string()],
                    graphql: Some(GraphQLMatchConfig::Structured {
                        query: Some("GetUser".to_string()),
                        mutation: None,
                        subscription: None,
                        introspection: None,
                        operation: None,
                        variables: {
                            let mut vars = FxHashMap::default();
                            vars.insert("id".to_string(), serde_json::json!("123"));
                            vars
                        },
                    }),
                    ..Default::default()
                }),
                request: None,
                response_config: None,
                patch: None,
                delay: None,
                network_error: None,
                sse: None,
                ws: None,
                serve: None,
                when: None,
                states: None,
                fire: None,
                on_conflict: None,
            },
            MockConfig {
                recorded_body: None,
                id: "get-user-2".into(),
                description: None,
                priority: 100,
                enabled: true,
                once: false,
                times: None,
                chaos: None,
                scope: None,
                vars: None,
                match_config: Some(MatchConfig {
                    methods: vec!["POST".to_string()],
                    urls: vec!["/graphql".to_string()],
                    graphql: Some(GraphQLMatchConfig::Structured {
                        query: Some("GetUser".to_string()),
                        mutation: None,
                        subscription: None,
                        introspection: None,
                        operation: None,
                        variables: {
                            let mut vars = FxHashMap::default();
                            vars.insert("id".to_string(), serde_json::json!("456"));
                            vars
                        },
                    }),
                    ..Default::default()
                }),
                request: None,
                response_config: None,
                patch: None,
                delay: None,
                network_error: None,
                sse: None,
                ws: None,
                serve: None,
                when: None,
                states: None,
                fire: None,
                on_conflict: None,
            },
        ];

        let analysis = ResponseAnalyzer::analyze_graphql_variables(&mocks);

        assert!(analysis.has_variables);
        assert!(analysis.has_varying_variables);
        assert_eq!(analysis.varying_variables.len(), 1);
        assert!(analysis.varying_variables.iter().any(|value| value == "id"));
        assert_eq!(analysis.constant_variables.len(), 0);
    }

    #[test]
    fn test_graphql_variable_analysis_constant_variables() {
        use crate::config::matcher::{GraphQLMatchConfig, MatchConfig};

        let mocks = vec![
            MockConfig {
                recorded_body: None,
                id: "get-user-1".into(),
                description: None,
                priority: 100,
                enabled: true,
                once: false,
                times: None,
                chaos: None,
                scope: None,
                vars: None,
                match_config: Some(MatchConfig {
                    methods: vec!["POST".to_string()],
                    urls: vec!["/graphql".to_string()],
                    graphql: Some(GraphQLMatchConfig::Structured {
                        query: Some("GetUser".to_string()),
                        mutation: None,
                        subscription: None,
                        introspection: None,
                        operation: None,
                        variables: {
                            let mut vars = FxHashMap::default();
                            vars.insert("status".to_string(), serde_json::json!("active"));
                            vars
                        },
                    }),
                    ..Default::default()
                }),
                request: None,
                response_config: None,
                patch: None,
                delay: None,
                network_error: None,
                sse: None,
                ws: None,
                serve: None,
                when: None,
                states: None,
                fire: None,
                on_conflict: None,
            },
            MockConfig {
                recorded_body: None,
                id: "get-user-2".into(),
                description: None,
                priority: 100,
                enabled: true,
                once: false,
                times: None,
                chaos: None,
                scope: None,
                vars: None,
                match_config: Some(MatchConfig {
                    methods: vec!["POST".to_string()],
                    urls: vec!["/graphql".to_string()],
                    graphql: Some(GraphQLMatchConfig::Structured {
                        query: Some("GetUser".to_string()),
                        mutation: None,
                        subscription: None,
                        introspection: None,
                        operation: None,
                        variables: {
                            let mut vars = FxHashMap::default();
                            vars.insert("status".to_string(), serde_json::json!("active"));
                            vars
                        },
                    }),
                    ..Default::default()
                }),
                request: None,
                response_config: None,
                patch: None,
                delay: None,
                network_error: None,
                sse: None,
                ws: None,
                serve: None,
                when: None,
                states: None,
                fire: None,
                on_conflict: None,
            },
        ];

        let analysis = ResponseAnalyzer::analyze_graphql_variables(&mocks);

        assert!(analysis.has_variables);
        assert!(!analysis.has_varying_variables);
        assert_eq!(analysis.varying_variables.len(), 0);
        assert_eq!(analysis.constant_variables.len(), 1);
        assert_eq!(
            analysis.constant_variables[0],
            ("status".to_string(), serde_json::json!("active"))
        );
    }

    #[test]
    fn test_graphql_variable_analysis_mixed_variables() {
        use crate::config::matcher::{GraphQLMatchConfig, MatchConfig};

        let mocks = vec![
            MockConfig {
                recorded_body: None,
                id: "get-user-1".into(),
                description: None,
                priority: 100,
                enabled: true,
                once: false,
                times: None,
                chaos: None,
                scope: None,
                vars: None,
                match_config: Some(MatchConfig {
                    methods: vec!["POST".to_string()],
                    urls: vec!["/graphql".to_string()],
                    graphql: Some(GraphQLMatchConfig::Structured {
                        query: Some("GetUser".to_string()),
                        mutation: None,
                        subscription: None,
                        introspection: None,
                        operation: None,
                        variables: {
                            let mut vars = FxHashMap::default();
                            vars.insert("id".to_string(), serde_json::json!("123"));
                            vars.insert("includeDetails".to_string(), serde_json::json!(true));
                            vars
                        },
                    }),
                    ..Default::default()
                }),
                request: None,
                response_config: None,
                patch: None,
                delay: None,
                network_error: None,
                sse: None,
                ws: None,
                serve: None,
                when: None,
                states: None,
                fire: None,
                on_conflict: None,
            },
            MockConfig {
                recorded_body: None,
                id: "get-user-2".into(),
                description: None,
                priority: 100,
                enabled: true,
                once: false,
                times: None,
                chaos: None,
                scope: None,
                vars: None,
                match_config: Some(MatchConfig {
                    methods: vec!["POST".to_string()],
                    urls: vec!["/graphql".to_string()],
                    graphql: Some(GraphQLMatchConfig::Structured {
                        query: Some("GetUser".to_string()),
                        mutation: None,
                        subscription: None,
                        introspection: None,
                        operation: None,
                        variables: {
                            let mut vars = FxHashMap::default();
                            vars.insert("id".to_string(), serde_json::json!("456"));
                            vars.insert("includeDetails".to_string(), serde_json::json!(true));
                            vars
                        },
                    }),
                    ..Default::default()
                }),
                request: None,
                response_config: None,
                patch: None,
                delay: None,
                network_error: None,
                sse: None,
                ws: None,
                serve: None,
                when: None,
                states: None,
                fire: None,
                on_conflict: None,
            },
        ];

        let analysis = ResponseAnalyzer::analyze_graphql_variables(&mocks);

        assert!(analysis.has_variables);
        assert!(analysis.has_varying_variables);
        assert_eq!(analysis.varying_variables.len(), 1);
        assert!(analysis.varying_variables.iter().any(|value| value == "id"));
        assert_eq!(analysis.constant_variables.len(), 1);
        assert_eq!(
            analysis.constant_variables[0],
            ("includeDetails".to_string(), serde_json::json!(true))
        );
    }

    #[test]
    fn test_graphql_variable_analysis_no_variables() {
        use crate::config::matcher::{GraphQLMatchConfig, MatchConfig};

        let mocks = vec![MockConfig {
            recorded_body: None,
            id: "get-schema".into(),
            description: None,
            priority: 100,
            enabled: true,
            once: false,
            times: None,
            chaos: None,
            scope: None,
            vars: None,
            match_config: Some(MatchConfig {
                methods: vec!["POST".to_string()],
                urls: vec!["/graphql".to_string()],
                graphql: Some(GraphQLMatchConfig::Simple("query".to_string())),
                ..Default::default()
            }),
            request: None,
            response_config: None,
            patch: None,
            delay: None,
            network_error: None,
            sse: None,
            ws: None,
            serve: None,
            when: None,
            states: None,
            fire: None,
            on_conflict: None,
        }];

        let analysis = ResponseAnalyzer::analyze_graphql_variables(&mocks);

        assert!(!analysis.has_variables);
        assert!(!analysis.has_varying_variables);
        assert_eq!(analysis.varying_variables.len(), 0);
        assert_eq!(analysis.constant_variables.len(), 0);
    }

    #[test]
    fn test_graphql_variable_analysis_non_graphql_mocks() {
        use crate::config::MatchConfig;

        let mocks = vec![MockConfig {
            recorded_body: None,
            id: "rest-endpoint".into(),
            description: None,
            priority: 100,
            enabled: true,
            once: false,
            times: None,
            chaos: None,
            scope: None,
            vars: None,
            match_config: Some(MatchConfig {
                methods: vec!["GET".to_string()],
                urls: vec!["/api/users".to_string()],
                graphql: None,
                ..Default::default()
            }),
            request: None,
            response_config: None,
            patch: None,
            delay: None,
            network_error: None,
            sse: None,
            ws: None,
            serve: None,
            when: None,
            states: None,
            fire: None,
            on_conflict: None,
        }];

        let analysis = ResponseAnalyzer::analyze_graphql_variables(&mocks);

        assert!(!analysis.has_variables);
        assert!(!analysis.has_varying_variables);
        assert_eq!(analysis.varying_variables.len(), 0);
        assert_eq!(analysis.constant_variables.len(), 0);
    }

    // -- Pagination role detection --

    fn objects(bodies: &[&str]) -> Vec<serde_json::Map<String, JsonValue>> {
        bodies
            .iter()
            .map(|body| {
                serde_json::from_str::<JsonValue>(body)
                    .expect("test body parses")
                    .as_object()
                    .expect("test body is an object")
                    .clone()
            })
            .collect()
    }

    fn role_field(bodies: &[&str], role: PaginationRole) -> Option<String> {
        let owned = objects(bodies);
        let refs: Vec<&serde_json::Map<String, JsonValue>> = owned.iter().collect();
        ResponseAnalyzer::find_role_field(&refs, role, None)
    }

    #[test]
    fn an_exact_name_beats_a_field_that_merely_contains_the_word() {
        let bodies = [r#"{"record_count": 3, "total_count": 90}"#];
        assert_eq!(
            role_field(&bodies, PaginationRole::Total),
            Some("total_count".to_string())
        );
    }

    #[test]
    fn an_account_number_is_not_a_total_count() {
        // "account" contains "count"; substring matching duly picked this as the
        // total and drove the generated pagination template off a customer's
        // account number.
        let bodies = [r#"{"account_number": 84021, "items": []}"#];
        assert_eq!(role_field(&bodies, PaginationRole::Total), None);
    }

    #[test]
    fn a_name_splits_into_words_however_it_is_cased() {
        assert_eq!(name_components("total_count"), ["total", "count"]);
        assert_eq!(name_components("totalCount"), ["total", "count"]);
        assert_eq!(name_components("total-count"), ["total", "count"]);
        assert_eq!(
            name_components("HTTPStatus"),
            ["h", "t", "t", "p", "status"]
        );
        assert!(name_components("").is_empty());
    }

    #[test]
    fn a_total_must_be_a_non_negative_whole_number() {
        assert_eq!(
            role_field(&[r#"{"total": "many"}"#], PaginationRole::Total),
            None,
            "a string is an identifier, not a count"
        );
        assert_eq!(
            role_field(&[r#"{"total": -1}"#], PaginationRole::Total),
            None
        );
        assert_eq!(
            role_field(&[r#"{"total": 0}"#], PaginationRole::Total),
            Some("total".to_string())
        );
    }

    #[test]
    fn a_field_missing_from_a_later_page_cannot_drive_pagination() {
        let bodies = [
            r#"{"total_count": 9, "offset": 0}"#,
            r#"{"offset": 10}"#, // second page dropped the total
        ];
        assert_eq!(role_field(&bodies, PaginationRole::Total), None);
        assert_eq!(
            role_field(&bodies, PaginationRole::Offset),
            Some("offset".to_string())
        );
    }

    #[test]
    fn a_null_marker_on_the_last_page_still_counts() {
        let bodies = [
            r#"{"next_marker": "abc", "total_count": 9}"#,
            r#"{"next_marker": null, "total_count": 9}"#,
        ];
        assert_eq!(
            role_field(&bodies, PaginationRole::Next),
            Some("next_marker".to_string())
        );
    }

    #[test]
    fn has_more_must_actually_be_a_boolean() {
        assert_eq!(
            role_field(&[r#"{"more_info": "see docs"}"#], PaginationRole::HasMore),
            None
        );
        assert_eq!(
            role_field(&[r#"{"has_more": true}"#], PaginationRole::HasMore),
            Some("has_more".to_string())
        );
    }

    #[test]
    fn the_shortest_fuzzy_candidate_wins_regardless_of_map_order() {
        let bodies = [r#"{"grand_total_of_items": 5, "totals": 7}"#];
        assert_eq!(
            role_field(&bodies, PaginationRole::Total),
            Some("totals".to_string())
        );
    }

    // -- Static query parameter extraction --

    fn static_params(next_url: &str) -> String {
        let owned = objects(&[&format!(r#"{{"next": "{next_url}"}}"#)]);
        let refs: Vec<&serde_json::Map<String, JsonValue>> = owned.iter().collect();
        let analysis =
            crate::consolidator::pattern::PatternDetector::analyze_query_param_variations(&[]);
        ResponseAnalyzer::extract_static_query_params(
            &refs,
            Some(&"next".to_string()),
            None,
            &analysis,
        )
    }

    #[test]
    fn a_value_containing_an_equals_sign_survives_extraction() {
        // Splitting on '=' by hand truncated this to "filter".
        let params = static_params("https://api.example.com/items?filter=a%3Db&limit=10");
        assert_eq!(params, "filter=a%3Db");
    }

    #[test]
    fn pagination_parameters_are_dropped_and_the_rest_kept() {
        let params = static_params("https://api.example.com/items?fields=name&offset=20&limit=10");
        assert_eq!(params, "fields=name");
    }

    #[test]
    fn a_url_of_only_pagination_parameters_yields_nothing() {
        let params = static_params("https://api.example.com/items?offset=20&limit=10");
        assert_eq!(params, "");
    }
}
