//! Domain knowledge the engine cannot have.
//!
//! Consolidation makes judgement calls that only an API's own conventions can
//! settle. Is `/api/2/users/1` a versioned endpoint or a tenant id? Is
//! `continuation` a cursor or an ordinary string field? Is
//! `https://files.example.com/...` a download link? The engine ships defensible
//! defaults, but the answers belong to whoever owns the API -- and that
//! knowledge is frequently not something its owner can publish.
//!
//! A [`crate::profile::ConsolidationProfile`] carries it. Pass one on
//! [`crate::consolidator::ConsolidatorOptions`] and it is consulted ahead of the
//! built-in heuristics; pass none and the built-ins are all there is.
//!
//! ```rust
//! use ferrimock::profile::{ConsolidationProfile, Placeholder, SegmentContext};
//!
//! struct MyApi;
//!
//! impl ConsolidationProfile for MyApi {
//!     fn name(&self) -> &str {
//!         "my-api"
//!     }
//!
//!     fn normalize_segment(&self, ctx: &SegmentContext<'_>) -> Option<Placeholder> {
//!         // `/2.1/` opens every path and is numeric enough to be mistaken for
//!         // an id, which would merge two API versions into one mock.
//!         (ctx.index == 1 && ctx.segment == "2.1").then_some(Placeholder::Literal)
//!     }
//!
//!     fn is_download_url(&self, url: &str) -> bool {
//!         url.contains("files.example.com")
//!     }
//! }
//! ```

// `ConsolidationProfile::name` returns `&str`, not `&'static str`, so a profile
// composed at runtime can name itself after its members. Implementations that
// answer with a literal look needlessly bound as a result.
#![allow(clippy::unnecessary_literal_bound)]

use crate::type_detector::{BooleanSpelling, DateFormat, FieldType, TimestampFormat};
use regex::Regex;
use rustc_hash::{FxHashMap, FxHashSet};
use serde_json::Value as JsonValue;
use std::borrow::Cow;
use std::path::Path;
use std::sync::Arc;

/// One path segment, with everything known about where it sits.
///
/// `siblings` is what makes an informed answer possible: it holds the value seen
/// in this position for every recording in the group, so a profile can tell a
/// segment that varies from one that merely looks variable.
#[derive(Debug, Clone, Copy)]
pub struct SegmentContext<'a> {
    /// The segment being classified.
    pub segment: &'a str,
    /// Its position in the path, counting the empty segment before the leading
    /// slash as 0 -- so `/v2/files/1` has `v2` at index 1.
    pub index: usize,
    /// The segment before this one, if any. Usually the resource name.
    pub previous: Option<&'a str>,
    /// The segment after this one, if any.
    pub next: Option<&'a str>,
    /// The whole path the segment came from.
    pub path: &'a str,
    /// Every value seen in this position across the group being consolidated.
    /// A single distinct value means the segment did not vary.
    pub siblings: &'a [&'a str],
}

impl SegmentContext<'_> {
    /// How many different values this position took across the group.
    pub fn distinct_siblings(&self) -> usize {
        let mut seen: Vec<&str> = Vec::with_capacity(self.siblings.len());
        for sibling in self.siblings {
            if !seen.contains(sibling) {
                seen.push(sibling);
            }
        }
        seen.len()
    }

    /// Whether this position varied at all.
    pub fn varies(&self) -> bool {
        self.distinct_siblings() > 1
    }
}

/// The field names an API uses for paginating.
///
/// Consulted before the built-in names, so an API that calls its cursor
/// `continuation` is understood without the engine having to guess.
#[derive(Debug, Clone, Default)]
pub struct PaginationDialect {
    pub total: Vec<String>,
    pub offset: Vec<String>,
    pub limit: Vec<String>,
    pub next: Vec<String>,
    pub prev: Vec<String>,
    pub has_more: Vec<String>,
}

/// Domain knowledge consulted throughout consolidation.
///
/// Every method has a default that declines to answer, so a profile implements
/// only what it knows. Declining is not a failure -- it hands the decision back
/// to the built-in heuristics.
pub trait ConsolidationProfile: Send + Sync {
    /// Short identifier, used in diagnostics.
    fn name(&self) -> &str;

    /// Name the placeholder a path segment should collapse into, without braces
    /// -- returning `"file_id"` produces `{file_id}`.
    ///
    /// Return `None` to leave the segment to the built-in rules. Returning
    /// [`Placeholder::Literal`] keeps the segment as written, which is how a
    /// profile protects an API version from being read as an id.
    fn normalize_segment(&self, ctx: &SegmentContext<'_>) -> Option<Placeholder> {
        let _ = ctx;
        None
    }

    /// Type a field from domain knowledge, ahead of the built-in detector.
    ///
    /// The confidence is compared against the built-in detector's, so it has to
    /// mean the same thing: how likely this type is, not how strongly the
    /// profile would prefer it.
    fn classify_field(&self, field: &str, values: &[&JsonValue]) -> Option<(FieldType, f64)> {
        let _ = (field, values);
        None
    }

    /// Fallback field classifier consulted ONLY after the built-in detector
    /// fails to place a field (returns `FieldType::RandomString`).
    ///
    /// Learned ML classifiers implement this hook instead of `classify_field`
    /// so built-in heuristics never run twice on the same field.
    fn fallback_classify_field(
        &self,
        field: &str,
        values: &[&JsonValue],
    ) -> Option<(FieldType, f64)> {
        let _ = (field, values);
        None
    }

    /// Whether a URL serves file content.
    fn is_download_url(&self, url: &str) -> bool {
        let _ = url;
        false
    }

    /// The field names this API paginates with.
    fn pagination_dialect(&self) -> Option<&PaginationDialect> {
        None
    }

    /// A grouping discriminator drawn from the path, keeping unrelated resources
    /// apart even when their paths normalize alike.
    fn resource_key(&self, path: &str) -> Option<Cow<'_, str>> {
        let _ = path;
        None
    }

    /// Read a relation an API states in its own `x-` extensions.
    ///
    /// A spec's vendor extensions are the one place it can say what its schema
    /// language cannot -- that `parent` is a link to a `Folder`, or that
    /// `owned_by` carries a `User` key. Only the API's owner knows which
    /// extension means that, so the engine asks rather than pattern-matching
    /// `x-` keys it has never seen.
    fn spec_relation(&self, ctx: &SpecFieldContext<'_>) -> Option<SpecRelation> {
        let _ = ctx;
        None
    }

    /// Replace a value before it reaches a generated template or a report.
    ///
    /// Returning `Some` substitutes the value; returning `None` leaves it. This
    /// is how a recording of real traffic stops carrying credentials into a
    /// mock collection that gets committed.
    fn redact(&self, field: &str, value: &JsonValue) -> Option<JsonValue> {
        let _ = (field, value);
        None
    }
}

/// One field of one schema, with the vendor extensions written on it.
#[derive(Debug, Clone, Copy)]
pub struct SpecFieldContext<'a> {
    /// The schema the field belongs to.
    pub owner: &'a str,
    pub field: &'a str,
    /// The `x-` keys on the field's schema.
    pub extensions: &'a serde_json::Map<String, JsonValue>,
}

/// A link a profile read out of a vendor extension.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpecRelation {
    /// The schema linked to, by name.
    pub target: String,
    pub many: bool,
    /// The field carrying the target's key, when the link is not carried by
    /// the field itself.
    pub foreign_key: Option<String>,
}

/// What a profile decided about a path segment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Placeholder {
    /// Collapse the segment into `{name}`.
    Named(String),
    /// Keep the segment exactly as it is, whatever the built-in rules think.
    Literal,
}

impl Placeholder {
    /// Collapse into a named placeholder.
    pub fn named(name: impl Into<String>) -> Self {
        Self::Named(name.into())
    }
}

/// The built-in behaviour, declining every domain question.
#[derive(Debug, Clone, Copy, Default)]
pub struct DefaultProfile;

impl ConsolidationProfile for DefaultProfile {
    fn name(&self) -> &str {
        "default"
    }
}

/// Several profiles stacked, consulted in order.
///
/// The first profile to answer wins, so order encodes precedence -- a
/// domain profile ahead of a learned one keeps hand-written rules authoritative.
/// [`ConsolidationProfile::is_download_url`] is the exception: any profile
/// recognising the URL is enough.
pub struct CompositeProfile {
    name: String,
    profiles: Vec<Arc<dyn ConsolidationProfile>>,
}

impl CompositeProfile {
    pub fn new(profiles: Vec<Arc<dyn ConsolidationProfile>>) -> Self {
        let name = profiles
            .iter()
            .map(|profile| profile.name().to_string())
            .collect::<Vec<_>>()
            .join("+");
        Self { name, profiles }
    }
}

impl ConsolidationProfile for CompositeProfile {
    fn name(&self) -> &str {
        &self.name
    }

    fn normalize_segment(&self, ctx: &SegmentContext<'_>) -> Option<Placeholder> {
        self.profiles
            .iter()
            .find_map(|profile| profile.normalize_segment(ctx))
    }

    fn classify_field(&self, field: &str, values: &[&JsonValue]) -> Option<(FieldType, f64)> {
        self.profiles
            .iter()
            .find_map(|profile| profile.classify_field(field, values))
    }

    fn fallback_classify_field(
        &self,
        field: &str,
        values: &[&JsonValue],
    ) -> Option<(FieldType, f64)> {
        self.profiles
            .iter()
            .find_map(|profile| profile.fallback_classify_field(field, values))
    }

    fn is_download_url(&self, url: &str) -> bool {
        self.profiles
            .iter()
            .any(|profile| profile.is_download_url(url))
    }

    fn pagination_dialect(&self) -> Option<&PaginationDialect> {
        self.profiles
            .iter()
            .find_map(|profile| profile.pagination_dialect())
    }

    fn resource_key(&self, path: &str) -> Option<Cow<'_, str>> {
        // The borrow cannot outlive the inner profile's own `self`, so the key
        // is taken by value rather than threaded back out by reference.
        self.profiles.iter().find_map(|profile| {
            profile
                .resource_key(path)
                .map(|key| key.into_owned().into())
        })
    }

    fn redact(&self, field: &str, value: &JsonValue) -> Option<JsonValue> {
        self.profiles
            .iter()
            .find_map(|profile| profile.redact(field, value))
    }

    fn spec_relation(&self, ctx: &SpecFieldContext<'_>) -> Option<SpecRelation> {
        self.profiles
            .iter()
            .find_map(|profile| profile.spec_relation(ctx))
    }
}

/// The profile used when a caller supplies none.
pub fn default_profile() -> Arc<dyn ConsolidationProfile> {
    Arc::new(DefaultProfile)
}

/// Rule classifying a path segment following `after_segment` into a named placeholder.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaceholderRule {
    /// Preceding path segment (e.g. `"files"` matches `/files/<segment>`).
    #[serde(alias = "after_segment")]
    pub after_segment: String,
    /// Placeholder name without braces (e.g. `"file_id"` produces `{file_id}`).
    #[serde(alias = "placeholder_name")]
    pub placeholder_name: String,
    /// Optional regex that the segment must match to be classified by this rule.
    #[serde(default, alias = "id_pattern", skip_serializing_if = "Option::is_none")]
    pub id_pattern: Option<String>,
}

/// Serializable, data-driven [`ConsolidationProfile`] loadable from JSON or YAML.
///
/// Covers path literal protection, custom placeholder rules, field type overrides,
/// download host detection, pagination field naming, and sensitive field redaction
/// without requiring a compiled Rust plugin.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct DeclarativeProfile {
    /// Optional profile name reported in diagnostics (defaults to `"declarative"`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Path segments to keep literal (never treated as IDs), e.g. `["2.0", "v2"]`.
    #[serde(alias = "literal_segments")]
    pub literal_segments: Vec<String>,
    /// Segment-context rules naming placeholders that follow a specific segment.
    #[serde(alias = "placeholder_rules")]
    pub placeholder_rules: Vec<PlaceholderRule>,
    /// Field name or dot-separated path -> semantic type override
    /// (e.g. `"file_id": "numeric_string_id"`, `"user.email": "email"`).
    #[serde(alias = "field_type_overrides")]
    pub field_type_overrides: FxHashMap<String, String>,
    /// Hostnames whose URLs serve file downloads (matches exact host or subdomains).
    #[serde(alias = "download_hosts")]
    pub download_hosts: Vec<String>,
    /// Additional pagination field names (bare names or `role:name` such as `next:continuation`).
    #[serde(alias = "pagination_fields")]
    pub pagination_fields: Vec<String>,
    /// Field names or dot-separated paths whose values are redacted during consolidation.
    #[serde(alias = "redact_fields")]
    pub redact_fields: Vec<String>,
    /// Replacement value emitted for redacted fields (defaults to `"[REDACTED]"`).
    #[serde(alias = "redact_replacement", skip_serializing_if = "Option::is_none")]
    pub redact_replacement: Option<String>,
}

impl DeclarativeProfile {
    /// Parse a declarative profile from either JSON or YAML, auto-detecting the format.
    pub fn from_str_auto(content: &str) -> crate::Result<Self> {
        let trimmed = content.trim();
        if trimmed.is_empty() {
            return Ok(Self::default());
        }

        let profile: Self = if trimmed.starts_with('{') {
            serde_json::from_str(trimmed).or_else(|json_err| {
                crate::yaml::from_str(trimmed).map_err(|yaml_err| {
                    crate::mp_err!(
                        "Failed to parse declarative profile as JSON ({json_err}) or YAML ({yaml_err})"
                    )
                })
            })?
        } else {
            crate::yaml::from_str(trimmed).or_else(|yaml_err| {
                serde_json::from_str(trimmed).map_err(|json_err| {
                    crate::mp_err!(
                        "Failed to parse declarative profile as YAML ({yaml_err}) or JSON ({json_err})"
                    )
                })
            })?
        };

        profile.validate()?;
        Ok(profile)
    }

    /// Load and parse a declarative profile from a JSON or YAML file.
    pub async fn from_file(path: impl AsRef<Path>) -> crate::Result<Self> {
        let content = tokio::fs::read_to_string(path.as_ref()).await?;
        Self::from_str_auto(&content)
    }

    /// Validate regex patterns and field type override names.
    pub fn validate(&self) -> crate::Result<()> {
        for rule in &self.placeholder_rules {
            if let Some(ref pattern) = rule.id_pattern {
                Regex::new(pattern).map_err(|e| {
                    crate::mp_err!(
                        "Invalid id_pattern regex '{pattern}' for placeholder '{}': {e}",
                        rule.placeholder_name
                    )
                })?;
            }
        }
        for (field, type_name) in &self.field_type_overrides {
            if !is_valid_field_type_name(type_name) {
                return Err(crate::mp_err!(
                    "Unknown field type override '{type_name}' for field '{field}'"
                ));
            }
        }
        Ok(())
    }

    /// Compile this declarative profile into a [`ConsolidationProfile`] trait object.
    pub fn into_profile(self) -> Arc<dyn ConsolidationProfile> {
        Arc::new(self.into_compiled())
    }

    /// Compile this declarative profile into a concrete [`DeclarativeConsolidationProfile`].
    pub fn into_compiled(self) -> DeclarativeConsolidationProfile {
        let name = self.name.unwrap_or_else(|| "declarative".to_string());
        let literal_segments: FxHashSet<String> = self.literal_segments.into_iter().collect();

        let placeholder_rules: Vec<CompiledPlaceholderRule> = self
            .placeholder_rules
            .into_iter()
            .map(|rule| {
                let id_regex = rule.id_pattern.as_deref().and_then(|p| Regex::new(p).ok());
                CompiledPlaceholderRule {
                    after_segment: rule.after_segment,
                    placeholder_name: rule.placeholder_name,
                    id_regex,
                }
            })
            .collect();

        let mut field_type_overrides = FxHashMap::default();
        for (field, type_name) in self.field_type_overrides {
            if let Some(override_spec) = parse_field_type_override(&type_name) {
                field_type_overrides.insert(field.to_ascii_lowercase(), override_spec);
            }
        }

        let download_hosts: Vec<String> = self
            .download_hosts
            .into_iter()
            .map(|h| h.trim().to_ascii_lowercase())
            .filter(|h| !h.is_empty())
            .collect();

        let pagination_dialect = build_pagination_dialect(&self.pagination_fields);

        let redact_fields: FxHashSet<String> = self
            .redact_fields
            .into_iter()
            .map(|f| f.trim().to_ascii_lowercase())
            .filter(|f| !f.is_empty())
            .collect();

        let redact_replacement = JsonValue::String(
            self.redact_replacement
                .unwrap_or_else(|| "[REDACTED]".to_string()),
        );

        DeclarativeConsolidationProfile {
            name,
            literal_segments,
            placeholder_rules,
            field_type_overrides,
            download_hosts,
            pagination_dialect,
            redact_fields,
            redact_replacement,
        }
    }
}

#[derive(Debug)]
struct CompiledPlaceholderRule {
    after_segment: String,
    placeholder_name: String,
    id_regex: Option<Regex>,
}

#[derive(Debug, Clone)]
enum FieldTypeOverride {
    Fixed(FieldType),
    Constant,
}

/// Compiled runtime [`ConsolidationProfile`] produced by [`DeclarativeProfile::into_compiled`].
#[derive(Debug)]
pub struct DeclarativeConsolidationProfile {
    name: String,
    literal_segments: FxHashSet<String>,
    placeholder_rules: Vec<CompiledPlaceholderRule>,
    field_type_overrides: FxHashMap<String, FieldTypeOverride>,
    download_hosts: Vec<String>,
    pagination_dialect: Option<PaginationDialect>,
    redact_fields: FxHashSet<String>,
    redact_replacement: JsonValue,
}

impl ConsolidationProfile for DeclarativeConsolidationProfile {
    fn name(&self) -> &str {
        &self.name
    }

    fn normalize_segment(&self, ctx: &SegmentContext<'_>) -> Option<Placeholder> {
        if self.literal_segments.contains(ctx.segment) {
            return Some(Placeholder::Literal);
        }

        for rule in &self.placeholder_rules {
            if ctx.previous == Some(rule.after_segment.as_str()) {
                let matches = rule
                    .id_regex
                    .as_ref()
                    .is_none_or(|re| re.is_match(ctx.segment));
                if matches {
                    return Some(Placeholder::Named(rule.placeholder_name.clone()));
                }
            }
        }

        None
    }

    fn classify_field(&self, field: &str, values: &[&JsonValue]) -> Option<(FieldType, f64)> {
        if self.field_type_overrides.is_empty() {
            return None;
        }
        let lower = field.to_ascii_lowercase();
        let leaf = lower.rsplit('.').next().unwrap_or(&lower);
        let spec = self
            .field_type_overrides
            .get(&lower)
            .or_else(|| self.field_type_overrides.get(leaf))?;

        match spec {
            FieldTypeOverride::Fixed(ft) => Some((ft.clone(), 1.0)),
            FieldTypeOverride::Constant => values
                .first()
                .map(|val| (FieldType::Constant((*val).clone()), 1.0)),
        }
    }

    fn is_download_url(&self, url: &str) -> bool {
        if self.download_hosts.is_empty() {
            return false;
        }
        let host = url
            .parse::<http::Uri>()
            .ok()
            .and_then(|uri| uri.host().map(str::to_ascii_lowercase));
        if let Some(host_lower) = host {
            return self.download_hosts.iter().any(|allowed| {
                host_lower == *allowed || host_lower.ends_with(&format!(".{allowed}"))
            });
        }
        let lower = url.to_ascii_lowercase();
        self.download_hosts
            .iter()
            .any(|allowed| lower.contains(allowed))
    }

    fn pagination_dialect(&self) -> Option<&PaginationDialect> {
        self.pagination_dialect.as_ref()
    }

    fn redact(&self, field: &str, _value: &JsonValue) -> Option<JsonValue> {
        if self.redact_fields.is_empty() {
            return None;
        }
        let lower = field.to_ascii_lowercase();
        let leaf = lower.rsplit('.').next().unwrap_or(&lower);
        if self.redact_fields.contains(&lower) || self.redact_fields.contains(leaf) {
            Some(self.redact_replacement.clone())
        } else {
            None
        }
    }
}

fn is_valid_field_type_name(name: &str) -> bool {
    parse_field_type_override(name).is_some()
}

fn parse_field_type_override(name: &str) -> Option<FieldTypeOverride> {
    let normalized = name.trim().to_ascii_lowercase().replace('-', "_");
    let ft = match normalized.as_str() {
        "constant" => return Some(FieldTypeOverride::Constant),
        "uuid" | "uuid_v4" => FieldType::Uuid,
        "email" => FieldType::Email,
        "username" => FieldType::Username,
        "name" | "full_name" => FieldType::Name,
        "sentence" => FieldType::Sentence,
        "paragraph" => FieldType::Paragraph,
        "url" => FieldType::Url,
        "image_url" => FieldType::ImageUrl,
        "ip" | "ip_address" | "ipv4" => FieldType::IpAddress,
        "phone" | "phone_number" => FieldType::PhoneNumber,
        "file_name" | "filename" => FieldType::FileName,
        "file_size" => FieldType::FileSize,
        "download_url" => FieldType::DownloadUrl { sample_url: None },
        "data_uri" => FieldType::DataUri { mime_type: None },
        "token" | "jwt" => FieldType::Token,
        "etag" => FieldType::ETag,
        "mime_type" => FieldType::MimeType,
        "string" | "random_string" => FieldType::RandomString,
        "boolean" | "bool" => FieldType::Boolean {
            spelling: BooleanSpelling::TrueFalse,
        },
        "numeric_string_id" | "numeric_id" => FieldType::NumericStringId,
        "number" | "integer" | "int" | "random_number" => FieldType::RandomNumber {
            min: None,
            max: None,
        },
        "sequential_number" | "sequence" => FieldType::SequentialNumber { start: 1, step: 1 },
        "float" | "decimal" | "random_float" => FieldType::RandomFloat {
            min: None,
            max: None,
        },
        "timestamp" | "datetime" | "rfc3339" => FieldType::Timestamp {
            format: TimestampFormat::Rfc3339Utc,
        },
        "iso_date" | "date" => FieldType::IsoDate {
            format: DateFormat::Iso,
        },
        "unix_timestamp" => FieldType::UnixTimestamp,
        "millisecond_timestamp" => FieldType::MillisecondTimestamp,
        "microsecond_timestamp" => FieldType::MicrosecondTimestamp,
        "semver" | "version" => FieldType::Semver,
        "hex" | "hex_string" => FieldType::HexString {
            length: None,
            upper: false,
        },
        "base64" => FieldType::Base64,
        "latitude" | "lat" => FieldType::Latitude,
        "longitude" | "lng" | "lon" => FieldType::Longitude,
        "country_code" => FieldType::CountryCode,
        "currency_code" => FieldType::CurrencyCode,
        "file_path" | "path" => FieldType::FilePath,
        "postal_code" | "zip" => FieldType::PostalCode,
        "locale" | "locale_code" => FieldType::LocaleCode,
        "timezone" => FieldType::Timezone,
        "api_endpoint" => FieldType::ApiEndpoint,
        _ => return None,
    };
    Some(FieldTypeOverride::Fixed(ft))
}

fn build_pagination_dialect(fields: &[String]) -> Option<PaginationDialect> {
    if fields.is_empty() {
        return None;
    }
    let mut dialect = PaginationDialect::default();
    for raw in fields {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some((role, name)) = trimmed.split_once(':') {
            let name = name.trim().to_string();
            if name.is_empty() {
                continue;
            }
            match role.trim().to_ascii_lowercase().as_str() {
                "total" => dialect.total.push(name),
                "offset" => dialect.offset.push(name),
                "limit" => dialect.limit.push(name),
                "prev" | "previous" => dialect.prev.push(name),
                "has_more" | "hasmore" => dialect.has_more.push(name),
                _ => dialect.next.push(name),
            }
        } else {
            let lower = trimmed.to_ascii_lowercase();
            let name = trimmed.to_string();
            if lower.contains("total") || lower.contains("count") {
                dialect.total.push(name);
            } else if lower.contains("offset") || lower.contains("skip") || lower.contains("start")
            {
                dialect.offset.push(name);
            } else if lower.contains("limit")
                || lower.contains("size")
                || lower.contains("per_page")
            {
                dialect.limit.push(name);
            } else if lower.contains("prev") || lower.contains("before") {
                dialect.prev.push(name);
            } else if lower.contains("has_more") || lower.contains("more") {
                dialect.has_more.push(name);
            } else {
                dialect.next.push(name);
            }
        }
    }
    Some(dialect)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    struct Versions;
    impl ConsolidationProfile for Versions {
        fn name(&self) -> &str {
            "versions"
        }
        fn normalize_segment(&self, ctx: &SegmentContext<'_>) -> Option<Placeholder> {
            (ctx.segment == "2.0").then_some(Placeholder::Literal)
        }
        fn is_download_url(&self, url: &str) -> bool {
            url.contains("dl.example.com")
        }
    }

    struct Ids;
    impl ConsolidationProfile for Ids {
        fn name(&self) -> &str {
            "ids"
        }
        fn normalize_segment(&self, ctx: &SegmentContext<'_>) -> Option<Placeholder> {
            (ctx.segment.len() == 11).then(|| Placeholder::named("file_id"))
        }
        fn is_download_url(&self, url: &str) -> bool {
            url.contains("cdn.example.com")
        }
    }

    fn ctx<'a>(segment: &'a str, siblings: &'a [&'a str]) -> SegmentContext<'a> {
        SegmentContext {
            segment,
            index: 1,
            previous: None,
            next: None,
            path: "/",
            siblings,
        }
    }

    #[test]
    fn the_default_profile_declines_everything() {
        let profile = DefaultProfile;
        assert_eq!(profile.name(), "default");
        assert!(profile.normalize_segment(&ctx("2.0", &["2.0"])).is_none());
        assert!(profile.classify_field("id", &[]).is_none());
        assert!(!profile.is_download_url("https://dl.example.com/x"));
        assert!(profile.pagination_dialect().is_none());
        assert!(profile.resource_key("/x").is_none());
        assert!(profile.redact("token", &JsonValue::Null).is_none());

        let extensions = serde_json::Map::new();
        assert!(
            profile
                .spec_relation(&SpecFieldContext {
                    owner: "Folder",
                    field: "parent",
                    extensions: &extensions,
                })
                .is_none()
        );
    }

    #[test]
    fn a_composite_forwards_a_spec_relation() {
        struct Links;
        impl ConsolidationProfile for Links {
            fn name(&self) -> &str {
                "links"
            }
            fn spec_relation(&self, ctx: &SpecFieldContext<'_>) -> Option<SpecRelation> {
                ctx.extensions
                    .get("x-links-to")
                    .and_then(JsonValue::as_str)
                    .map(|target| SpecRelation {
                        target: target.to_string(),
                        many: false,
                        foreign_key: Some(ctx.field.to_string()),
                    })
            }
        }

        let composite = CompositeProfile::new(vec![Arc::new(Versions), Arc::new(Links)]);
        let mut extensions = serde_json::Map::new();
        extensions.insert("x-links-to".to_string(), JsonValue::String("User".into()));

        let relation = composite
            .spec_relation(&SpecFieldContext {
                owner: "Folder",
                field: "owner_id",
                extensions: &extensions,
            })
            .expect("the member that knows the extension should answer");
        assert_eq!(relation.target, "User");
        assert_eq!(relation.foreign_key.as_deref(), Some("owner_id"));
    }

    #[test]
    fn a_composite_asks_its_members_in_order() {
        let composite = CompositeProfile::new(vec![Arc::new(Versions), Arc::new(Ids)]);
        assert_eq!(composite.name(), "versions+ids");

        assert_eq!(
            composite.normalize_segment(&ctx("2.0", &["2.0"])),
            Some(Placeholder::Literal),
            "the first profile to answer wins"
        );
        assert_eq!(
            composite.normalize_segment(&ctx("12345678901", &["12345678901"])),
            Some(Placeholder::named("file_id")),
            "a question the first profile declines falls through"
        );
        assert!(
            composite
                .normalize_segment(&ctx("files", &["files"]))
                .is_none(),
            "a question nobody answers stays unanswered"
        );
    }

    #[test]
    fn any_member_recognising_a_download_url_is_enough() {
        let composite = CompositeProfile::new(vec![Arc::new(Versions), Arc::new(Ids)]);
        assert!(composite.is_download_url("https://dl.example.com/a"));
        assert!(composite.is_download_url("https://cdn.example.com/b"));
        assert!(!composite.is_download_url("https://api.example.com/c"));
    }

    #[test]
    fn sibling_values_say_whether_a_position_varied() {
        let varying = ctx("1", &["1", "2", "3"]);
        assert_eq!(varying.distinct_siblings(), 3);
        assert!(varying.varies());

        let constant = ctx("2.0", &["2.0", "2.0", "2.0"]);
        assert_eq!(constant.distinct_siblings(), 1);
        assert!(!constant.varies());

        let alone = ctx("files", &["files"]);
        assert!(!alone.varies());
    }

    #[test]
    fn declarative_profile_parses_yaml_and_json_and_applies_hooks() {
        let yaml = r#"
name: acme-api
literal_segments:
  - "2.0"
  - search
placeholder_rules:
  - after_segment: files
    placeholder_name: file_id
    id_pattern: "^[0-9]{4,}$"
  - after_segment: tenants
    placeholder_name: tenant_slug
field_type_overrides:
  document_code: uuid
  owner.secret_id: numeric_string_id
download_hosts:
  - files.acme.test
pagination_fields:
  - continuation
  - total:total_items
redact_fields:
  - access_token
  - auth.secret
"#;
        let parsed_yaml = DeclarativeProfile::from_str_auto(yaml).expect("parses YAML");
        let json = serde_json::to_string(&parsed_yaml).expect("serializes to JSON");
        let parsed_json = DeclarativeProfile::from_str_auto(&json).expect("parses JSON");
        assert_eq!(parsed_yaml, parsed_json);

        let profile = parsed_yaml.into_profile();
        assert_eq!(profile.name(), "acme-api");

        // Literal segment wins over placeholder rule even after `files`.
        let search_ctx = SegmentContext {
            segment: "search",
            index: 3,
            previous: Some("files"),
            next: None,
            path: "/2.0/files/search",
            siblings: &["search"],
        };
        assert_eq!(
            profile.normalize_segment(&search_ctx),
            Some(Placeholder::Literal)
        );
        assert_eq!(
            profile.normalize_segment(&ctx("2.0", &["2.0"])),
            Some(Placeholder::Literal)
        );

        // Regex-guarded placeholder rule matches digits >= 4, declines short tokens.
        let file_id_ctx = SegmentContext {
            segment: "123456",
            index: 3,
            previous: Some("files"),
            next: None,
            path: "/2.0/files/123456",
            siblings: &["123456", "999999"],
        };
        assert_eq!(
            profile.normalize_segment(&file_id_ctx),
            Some(Placeholder::named("file_id"))
        );
        let short_ctx = SegmentContext {
            segment: "ab",
            index: 3,
            previous: Some("files"),
            next: None,
            path: "/2.0/files/ab",
            siblings: &["ab"],
        };
        assert!(profile.normalize_segment(&short_ctx).is_none());

        // Unconstrained placeholder rule matches any segment after `tenants`.
        let tenant_ctx = SegmentContext {
            segment: "acme",
            index: 2,
            previous: Some("tenants"),
            next: None,
            path: "/tenants/acme",
            siblings: &["acme", "globex"],
        };
        assert_eq!(
            profile.normalize_segment(&tenant_ctx),
            Some(Placeholder::named("tenant_slug"))
        );

        // Field type overrides match both leaf and dotted path.
        assert_eq!(
            profile.classify_field("document_code", &[]),
            Some((FieldType::Uuid, 1.0))
        );
        assert_eq!(
            profile.classify_field("owner.secret_id", &[]),
            Some((FieldType::NumericStringId, 1.0))
        );

        // Download hosts match exact and subdomain.
        assert!(profile.is_download_url("https://files.acme.test/doc.pdf"));
        assert!(profile.is_download_url("https://eu.files.acme.test/doc.pdf"));
        assert!(!profile.is_download_url("https://api.acme.test/doc.pdf"));

        // Pagination dialect routes bare and explicit role:name fields.
        let dialect = profile.pagination_dialect().expect("pagination dialect");
        assert_eq!(dialect.next, vec!["continuation".to_string()]);
        assert_eq!(dialect.total, vec!["total_items".to_string()]);

        // Redaction replaces matching leaf or nested path.
        assert_eq!(
            profile.redact("access_token", &JsonValue::String("topsecret".into())),
            Some(JsonValue::String("[REDACTED]".into()))
        );
        assert_eq!(
            profile.redact("auth.secret", &JsonValue::String("shh".into())),
            Some(JsonValue::String("[REDACTED]".into()))
        );
        assert!(
            profile
                .redact("public_name", &JsonValue::String("ok".into()))
                .is_none()
        );
    }

    #[test]
    fn declarative_profile_rejects_invalid_regex_and_unknown_field_type() {
        let bad_regex = r#"
placeholder_rules:
  - after_segment: files
    placeholder_name: file_id
    id_pattern: "[unclosed"
"#;
        assert!(DeclarativeProfile::from_str_auto(bad_regex).is_err());

        let bad_type = r"
field_type_overrides:
  foo: nonexistent_magic_type
";
        assert!(DeclarativeProfile::from_str_auto(bad_type).is_err());
    }
}
