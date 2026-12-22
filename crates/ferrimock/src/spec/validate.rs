//! Strict OpenAPI 3.0 / 3.1 & JSON Schema contract validation.
//!
//! Validates incoming HTTP requests (path, query, header, and cookie parameters,
//! `Content-Type`, and JSON request bodies) and outgoing HTTP responses (status
//! code resolution Exact -> Range `2XX` -> `Default`, `Content-Type`, and JSON
//! response bodies) against the parsed [`OperationTable`].
//!
//! Supports both OpenAPI 3.0 (`nullable: true`, boolean `exclusiveMinimum` /
//! `exclusiveMaximum`) and OpenAPI 3.1 (`type: ["string", "null"]`, numeric
//! `exclusiveMinimum` / `exclusiveMaximum`, `const`, `discriminator`,
//! `additionalProperties: false | { schema }`, `readOnly` / `writeOnly`,
//! `allOf` / `oneOf` / `anyOf` / `not`, and cycle-safe `$ref` traversal).

use std::net::{Ipv4Addr, Ipv6Addr};
use std::sync::{Arc, OnceLock, Weak};

use dashmap::DashMap;
use http::StatusCode;
use lean_string::LeanString;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Map as JsonMap, Number as JsonNumber, Value as JsonValue};

use crate::core::World;
use crate::spec::infer::openapi::document::{
    AdditionalProperties, Discriminator, JsonType, MediaTypeSpec, OpenApiVersion, Operation,
    OperationTable, ParamIn, Parameter, SchemaBook, SchemaKind, SchemaNode, SchemaRef,
    StatusPattern, ValidationRules,
};
use crate::types::RequestContext;

/// Response header attached in [`crate::config::serve::ValidationMode::Warn`]
/// mode summarising any detected contract violations.
pub const CONTRACT_WARNINGS_HEADER: &str = "X-Ferrimock-Contract-Warnings";

/// RFC 9457 Problem Details media type.
pub const PROBLEM_JSON_CONTENT_TYPE: &str = "application/problem+json";

/// RFC 9457 problem `type` URI for OpenAPI contract violations.
pub const CONTRACT_VIOLATION_TYPE_URI: &str = "https://ferrimock.dev/problems/contract-violation";

/// Maximum nesting depth during recursive schema validation to prevent stack
/// overflow on pathological recursive payloads or schemas.
const MAX_VALIDATION_DEPTH: usize = 64;

/// Maximum number of recorded violation events kept per [`World`].
const MAX_RECORDED_VIOLATIONS: usize = 1_000;

/// Maximum byte length of the `X-Ferrimock-Contract-Warnings` header value.
const MAX_WARNINGS_HEADER_LEN: usize = 4_096;

/// Which side of the HTTP exchange was being validated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ValidationDirection {
    Request,
    Response,
}

impl ValidationDirection {
    /// Lowercase label (`"request"` or `"response"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Request => "request",
            Self::Response => "response",
        }
    }
}

/// Where in the HTTP message a contract violation occurred.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ViolationLocation {
    Path,
    Query,
    Header,
    Cookie,
    Body,
    ContentType,
    Status,
}

impl ViolationLocation {
    /// Kebab-case label for summaries and logs.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Path => "path",
            Self::Query => "query",
            Self::Header => "header",
            Self::Cookie => "cookie",
            Self::Body => "body",
            Self::ContentType => "content-type",
            Self::Status => "status",
        }
    }
}

/// A single contract validation failure with an RFC 6901 JSON Pointer path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContractViolation {
    pub location: ViolationLocation,
    pub pointer: String,
    pub keyword: String,
    pub message: String,
    pub expected: String,
    pub actual: String,
}

/// One recorded validation failure event (request or response) for inspection
/// via `/__ferrimock/contract/violations`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContractViolationRecord {
    pub operation_id: String,
    pub method: String,
    pub path: String,
    pub direction: ValidationDirection,
    pub status: u16,
    pub timestamp: String,
    pub errors: Vec<ContractViolation>,
}

impl ContractViolationRecord {
    /// Construct a new violation record stamped with the current UTC timestamp.
    #[must_use]
    pub fn new(
        operation_id: impl Into<String>,
        method: impl Into<String>,
        path: impl Into<String>,
        direction: ValidationDirection,
        status: u16,
        errors: Vec<ContractViolation>,
    ) -> Self {
        Self {
            operation_id: operation_id.into(),
            method: method.into(),
            path: path.into(),
            direction,
            status,
            timestamp: jiff::Timestamp::now().to_string(),
            errors,
        }
    }

    /// Concise single-line descriptions suitable for the
    /// `X-Ferrimock-Contract-Warnings` header.
    #[must_use]
    pub fn summary_lines(&self) -> Vec<String> {
        let dir = self.direction.as_str();
        self.errors
            .iter()
            .map(|err| {
                let ptr = if err.pointer.is_empty() {
                    "/"
                } else {
                    err.pointer.as_str()
                };
                format!(
                    "{dir} {} {ptr} [{}]: {}",
                    err.location.as_str(),
                    err.keyword,
                    err.message
                )
            })
            .collect()
    }
}

/// Build an RFC 9457 `application/problem+json` payload for a contract violation.
#[must_use]
pub fn contract_problem_json(
    status: StatusCode,
    operation_id: &str,
    direction: ValidationDirection,
    errors: &[ContractViolation],
) -> JsonValue {
    let title = match direction {
        ValidationDirection::Request => "OpenAPI Request Contract Violation",
        ValidationDirection::Response => "OpenAPI Response Contract Violation",
    };
    let count = errors.len();
    let noun = if count == 1 { "error" } else { "errors" };
    let detail = match direction {
        ValidationDirection::Request => {
            format!(
                "Request violated OpenAPI contract for operation `{operation_id}` ({count} {noun})"
            )
        }
        ValidationDirection::Response => {
            format!(
                "Response violated OpenAPI contract for operation `{operation_id}` ({count} {noun})"
            )
        }
    };

    serde_json::json!({
        "type": CONTRACT_VIOLATION_TYPE_URI,
        "title": title,
        "status": status.as_u16(),
        "detail": detail,
        "operationId": operation_id,
        "direction": direction,
        "errors": errors,
    })
}

/// Format warning summaries into a safe single-line HTTP header value.
#[must_use]
pub fn format_warnings_header(lines: &[String]) -> String {
    let joined = lines.join("; ");
    let mut sanitized = String::with_capacity(joined.len().min(MAX_WARNINGS_HEADER_LEN));
    for ch in joined.chars() {
        let safe = if ch.is_ascii() && !ch.is_ascii_control() {
            ch
        } else {
            ' '
        };
        if sanitized.len() + safe.len_utf8() > MAX_WARNINGS_HEADER_LEN {
            break;
        }
        sanitized.push(safe);
    }
    sanitized
}

// ---------------------------------------------------------------------------
// World-scoped recorded violation log
// ---------------------------------------------------------------------------

struct WorldViolationBucket {
    owner: Weak<World>,
    records: Mutex<Vec<ContractViolationRecord>>,
}

fn violation_registry() -> &'static DashMap<usize, WorldViolationBucket> {
    static REGISTRY: OnceLock<DashMap<usize, WorldViolationBucket>> = OnceLock::new();
    REGISTRY.get_or_init(DashMap::new)
}

fn world_key(world: &Arc<World>) -> usize {
    Arc::as_ptr(world).addr()
}

/// Record a contract violation event scoped to `world`.
pub fn record_violation(world: &Arc<World>, record: ContractViolationRecord) {
    let registry = violation_registry();
    let key = world_key(world);
    let weak = Arc::downgrade(world);

    // Opportunistically drop buckets whose owning `World` has been deallocated.
    if registry.len() > 16 {
        registry.retain(|_, bucket| bucket.owner.strong_count() > 0);
    }

    let needs_replace = registry
        .get(&key)
        .is_none_or(|entry| !entry.owner.ptr_eq(&weak));

    if needs_replace {
        registry.insert(
            key,
            WorldViolationBucket {
                owner: weak,
                records: Mutex::new(vec![record]),
            },
        );
        return;
    }

    if let Some(entry) = registry.get(&key) {
        let mut guard = entry.records.lock();
        if guard.len() >= MAX_RECORDED_VIOLATIONS {
            let overflow = guard.len() + 1 - MAX_RECORDED_VIOLATIONS;
            guard.drain(0..overflow);
        }
        guard.push(record);
    }
}

/// Snapshot all contract violations recorded for `world`.
#[must_use]
pub fn violations_for_world(world: &Arc<World>) -> Vec<ContractViolationRecord> {
    let registry = violation_registry();
    let key = world_key(world);
    let weak = Arc::downgrade(world);

    match registry.get(&key) {
        Some(entry) if entry.owner.ptr_eq(&weak) => entry.records.lock().clone(),
        _ => Vec::new(),
    }
}

/// Clear all contract violations recorded for `world`, returning how many were
/// dropped.
pub fn clear_violations_for_world(world: &Arc<World>) -> usize {
    let registry = violation_registry();
    let key = world_key(world);
    let weak = Arc::downgrade(world);

    match registry.get(&key) {
        Some(entry) if entry.owner.ptr_eq(&weak) => {
            let mut guard = entry.records.lock();
            let count = guard.len();
            guard.clear();
            count
        }
        _ => 0,
    }
}

// ---------------------------------------------------------------------------
// Protocol-agnostic JSON Schema (Draft 2020-12 / OpenAPI 3.1) value validator
// ---------------------------------------------------------------------------

/// Validate a standalone JSON value against a raw JSON Schema (Draft 2020-12 /
/// OpenAPI 3.1) `serde_json::Value`.
///
/// Reuses [`ContractValidator`] and the OpenAPI 3.1 schema parser so `$defs` /
/// `definitions`, `type`, `required`, `properties`, `additionalProperties`,
/// `enum`, `const`, numeric/string/array/object bounds, `pattern`, `format`,
/// `allOf` / `oneOf` / `anyOf` / `not`, and `readOnly` / `writeOnly` behave
/// identically across REST and MCP.
#[must_use]
pub fn validate_value_against_json_schema(
    schema: &JsonValue,
    value: &JsonValue,
    direction: ValidationDirection,
) -> Vec<ContractViolation> {
    match schema {
        JsonValue::Bool(false) => {
            return vec![ContractViolation {
                location: ViolationLocation::Body,
                pointer: String::new(),
                keyword: "false".to_string(),
                message: "schema rejects all values".to_string(),
                expected: "never".to_string(),
                actual: value_preview(value),
            }];
        }
        JsonValue::Object(obj) if !obj.is_empty() => {}
        _ => return Vec::new(),
    }

    let mut component_schemas = JsonMap::new();
    if let Some(obj) = schema.as_object() {
        for defs_key in ["$defs", "definitions"] {
            if let Some(defs) = obj.get(defs_key).and_then(JsonValue::as_object) {
                for (name, def_schema) in defs {
                    component_schemas.insert(name.clone(), rewrite_local_schema_refs(def_schema));
                }
            }
        }
        let mut root_obj = obj.clone();
        root_obj.remove("$defs");
        root_obj.remove("definitions");
        component_schemas.insert(
            "__root__".to_string(),
            rewrite_local_schema_refs(&JsonValue::Object(root_obj)),
        );
    }

    let synthetic = serde_json::json!({
        "openapi": "3.1.0",
        "info": { "title": "json-schema" },
        "paths": {},
        "components": {
            "schemas": JsonValue::Object(component_schemas),
        },
    });

    let Ok((table, _)) = crate::spec::infer::openapi::parse_openapi(&synthetic.to_string()) else {
        return Vec::new();
    };
    let validator = ContractValidator::new(Arc::new(table));
    validator.validate_value(
        &SchemaRef::Named(LeanString::from("__root__")),
        value,
        direction,
    )
}

fn rewrite_local_schema_refs(value: &JsonValue) -> JsonValue {
    match value {
        JsonValue::Object(map) => {
            let mut out = JsonMap::with_capacity(map.len());
            for (k, v) in map {
                if k == "$ref"
                    && let Some(pointer) = v.as_str()
                {
                    let rewritten = if pointer == "#" {
                        "#/components/schemas/__root__".to_string()
                    } else if let Some(name) = pointer
                        .strip_prefix("#/$defs/")
                        .or_else(|| pointer.strip_prefix("#/definitions/"))
                    {
                        format!("#/components/schemas/{name}")
                    } else {
                        pointer.to_string()
                    };
                    out.insert(k.clone(), JsonValue::String(rewritten));
                } else {
                    out.insert(k.clone(), rewrite_local_schema_refs(v));
                }
            }
            JsonValue::Object(out)
        }
        JsonValue::Array(items) => {
            JsonValue::Array(items.iter().map(rewrite_local_schema_refs).collect())
        }
        other => other.clone(),
    }
}

// ---------------------------------------------------------------------------
// Contract validator
// ---------------------------------------------------------------------------

/// Strict OpenAPI 3.0 / 3.1 contract validator built over an [`OperationTable`].
pub struct ContractValidator {
    table: Arc<OperationTable>,
    regex_cache: DashMap<String, Option<regex::Regex>>,
}

impl std::fmt::Debug for ContractValidator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ContractValidator")
            .field("version", &self.table.version)
            .field("operations", &self.table.operations.len())
            .finish_non_exhaustive()
    }
}

impl ContractValidator {
    /// Create a validator backed by `table`.
    #[must_use]
    pub fn new(table: Arc<OperationTable>) -> Self {
        Self {
            table,
            regex_cache: DashMap::new(),
        }
    }

    /// Underlying parsed OpenAPI table.
    #[must_use]
    pub fn table(&self) -> &Arc<OperationTable> {
        &self.table
    }

    /// Validate a request against an operation looked up by `operationId`.
    #[must_use]
    pub fn validate_operation_request(
        &self,
        operation_id: &str,
        ctx: &RequestContext,
    ) -> Vec<ContractViolation> {
        let Some(operation) = self.table.operation(operation_id) else {
            return Vec::new();
        };
        self.validate_request(operation, ctx)
    }

    /// Validate a response against an operation looked up by `operationId`.
    #[must_use]
    pub fn validate_operation_response(
        &self,
        operation_id: &str,
        status: StatusCode,
        content_type: Option<&str>,
        body: &[u8],
    ) -> Vec<ContractViolation> {
        let Some(operation) = self.table.operation(operation_id) else {
            return Vec::new();
        };
        self.validate_response(operation, status, content_type, body)
    }

    /// Validate a standalone JSON value against a schema in the given direction.
    #[must_use]
    pub fn validate_value(
        &self,
        schema: &SchemaRef,
        value: &JsonValue,
        direction: ValidationDirection,
    ) -> Vec<ContractViolation> {
        let mut ctx = ValidateCtx {
            validator: self,
            book: &self.table.schemas,
            version: self.table.version,
            direction,
            location: ViolationLocation::Body,
            active_refs: Vec::new(),
            errors: Vec::new(),
        };
        ctx.validate_ref(schema, value, "", 0);
        ctx.errors
    }

    /// Validate an incoming request (parameters, `Content-Type`, and JSON body)
    /// against `operation`.
    #[must_use]
    pub fn validate_request(
        &self,
        operation: &Operation,
        ctx: &RequestContext,
    ) -> Vec<ContractViolation> {
        self.validate_request_assuming(operation, ctx, None)
    }

    /// [`validate_request`](Self::validate_request), reading a body that says
    /// no `Content-Type` as `unsaid`.
    #[must_use]
    pub fn validate_request_assuming(
        &self,
        operation: &Operation,
        ctx: &RequestContext,
        unsaid: Option<&str>,
    ) -> Vec<ContractViolation> {
        let mut errors = Vec::new();

        // 1. Parameters: path, query, header, cookie
        let raw_query_pairs = parse_raw_query_pairs(&ctx.uri);
        let cookies = parse_cookies(header_ci(ctx, "cookie"));

        for param in &operation.parameters {
            self.validate_parameter(param, ctx, &raw_query_pairs, &cookies, &mut errors);
        }

        // 2. Request Content-Type and body
        let body_bytes = ctx.body_as_bytes().filter(|bytes| !bytes.is_empty());

        match body_bytes {
            None => {
                if operation.request_body_required {
                    errors.push(ContractViolation {
                        location: ViolationLocation::Body,
                        pointer: String::new(),
                        keyword: "required".to_string(),
                        message: "request body is required".to_string(),
                        expected: "non-empty request body".to_string(),
                        actual: "empty".to_string(),
                    });
                }
            }
            Some(bytes) => {
                let declared = &operation.request_content_types;
                if !declared.is_empty() {
                    let actual_ct = header_ci(ctx, "content-type").or(unsaid);
                    let matched_media = actual_ct.and_then(|ct| match_media_type(declared, ct));

                    let Some(media) = matched_media else {
                        let expected = declared
                            .iter()
                            .map(|m| m.media_type.as_str())
                            .collect::<Vec<_>>()
                            .join(", ");
                        let actual = actual_ct.unwrap_or("missing").to_string();
                        errors.push(ContractViolation {
                            location: ViolationLocation::ContentType,
                            pointer: "/content-type".to_string(),
                            keyword: "contentType".to_string(),
                            message: format!(
                                "request Content-Type `{actual}` does not match declared media types ({expected})"
                            ),
                            expected,
                            actual,
                        });
                        return errors;
                    };

                    if is_json_media_type(media.media_type.as_str()) {
                        match serde_json::from_slice::<JsonValue>(bytes) {
                            Ok(parsed) => {
                                if let Some(schema) = &media.schema {
                                    let mut vctx = ValidateCtx {
                                        validator: self,
                                        book: &self.table.schemas,
                                        version: self.table.version,
                                        direction: ValidationDirection::Request,
                                        location: ViolationLocation::Body,
                                        active_refs: Vec::new(),
                                        errors: Vec::new(),
                                    };
                                    vctx.validate_ref(schema, &parsed, "", 0);
                                    errors.extend(vctx.errors);
                                }
                            }
                            Err(err) => {
                                errors.push(ContractViolation {
                                    location: ViolationLocation::Body,
                                    pointer: String::new(),
                                    keyword: "body".to_string(),
                                    message: format!("malformed JSON request body: {err}"),
                                    expected: "valid JSON".to_string(),
                                    actual: "invalid JSON".to_string(),
                                });
                            }
                        }
                    }
                } else if let Some(schema) = &operation.request_body {
                    match serde_json::from_slice::<JsonValue>(bytes) {
                        Ok(parsed) => {
                            let mut vctx = ValidateCtx {
                                validator: self,
                                book: &self.table.schemas,
                                version: self.table.version,
                                direction: ValidationDirection::Request,
                                location: ViolationLocation::Body,
                                active_refs: Vec::new(),
                                errors: Vec::new(),
                            };
                            vctx.validate_ref(schema, &parsed, "", 0);
                            errors.extend(vctx.errors);
                        }
                        Err(err) => {
                            errors.push(ContractViolation {
                                location: ViolationLocation::Body,
                                pointer: String::new(),
                                keyword: "body".to_string(),
                                message: format!("malformed JSON request body: {err}"),
                                expected: "valid JSON".to_string(),
                                actual: "invalid JSON".to_string(),
                            });
                        }
                    }
                }
            }
        }

        errors
    }

    /// Validate an outgoing response (status code, `Content-Type`, and JSON
    /// body) against `operation`.
    #[must_use]
    pub fn validate_response(
        &self,
        operation: &Operation,
        status: StatusCode,
        content_type: Option<&str>,
        body: &[u8],
    ) -> Vec<ContractViolation> {
        let mut errors = Vec::new();
        if operation.responses.is_empty() {
            return errors;
        }

        let Some(spec) = operation.response_for_status(status.as_u16()) else {
            let expected = operation
                .responses
                .iter()
                .map(|r| format_status_pattern(r.status))
                .collect::<Vec<_>>()
                .join(", ");
            errors.push(ContractViolation {
                location: ViolationLocation::Status,
                pointer: String::new(),
                keyword: "status".to_string(),
                message: format!(
                    "response status {} is not declared by operation `{}`",
                    status.as_u16(),
                    operation.id
                ),
                expected,
                actual: status.as_u16().to_string(),
            });
            return errors;
        };

        if spec.content.is_empty() {
            return errors;
        }

        let matched_media = content_type.and_then(|ct| match_media_type(&spec.content, ct));
        let Some(media) = matched_media else {
            let expected = spec
                .content
                .iter()
                .map(|m| m.media_type.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            let actual = content_type.unwrap_or("missing").to_string();
            errors.push(ContractViolation {
                location: ViolationLocation::ContentType,
                pointer: "/content-type".to_string(),
                keyword: "contentType".to_string(),
                message: format!(
                    "response Content-Type `{actual}` does not match declared media types ({expected})"
                ),
                expected,
                actual,
            });
            return errors;
        };

        if is_json_media_type(media.media_type.as_str())
            && let Some(schema) = &media.schema
        {
            if body.is_empty() {
                errors.push(ContractViolation {
                    location: ViolationLocation::Body,
                    pointer: String::new(),
                    keyword: "body".to_string(),
                    message: "response body is empty but response schema is declared".to_string(),
                    expected: "JSON response body".to_string(),
                    actual: "empty".to_string(),
                });
                return errors;
            }
            match serde_json::from_slice::<JsonValue>(body) {
                Ok(parsed) => {
                    let mut vctx = ValidateCtx {
                        validator: self,
                        book: &self.table.schemas,
                        version: self.table.version,
                        direction: ValidationDirection::Response,
                        location: ViolationLocation::Body,
                        active_refs: Vec::new(),
                        errors: Vec::new(),
                    };
                    vctx.validate_ref(schema, &parsed, "", 0);
                    errors.extend(vctx.errors);
                }
                Err(err) => {
                    errors.push(ContractViolation {
                        location: ViolationLocation::Body,
                        pointer: String::new(),
                        keyword: "body".to_string(),
                        message: format!("malformed JSON response body: {err}"),
                        expected: "valid JSON".to_string(),
                        actual: "invalid JSON".to_string(),
                    });
                }
            }
        }

        errors
    }

    fn validate_parameter(
        &self,
        param: &Parameter,
        ctx: &RequestContext,
        raw_query_pairs: &[(String, String)],
        cookies: &[(String, String)],
        errors: &mut Vec<ContractViolation>,
    ) {
        let (location, raw_values) = match param.location {
            ParamIn::Path => {
                let val = ctx
                    .captures
                    .get(param.name.as_str())
                    .map(|v| vec![decode_percent(v)]);
                (ViolationLocation::Path, val)
            }
            ParamIn::Query => {
                let mut found: Vec<String> = raw_query_pairs
                    .iter()
                    .filter(|(k, _)| k == param.name.as_str())
                    .map(|(_, v)| v.clone())
                    .collect();
                if found.is_empty()
                    && let Some(v) = ctx.query.get(param.name.as_str())
                {
                    found.push(decode_query_component(v));
                }
                let val = (!found.is_empty()).then_some(found);
                (ViolationLocation::Query, val)
            }
            ParamIn::Header => {
                let val = header_ci(ctx, param.name.as_str()).map(|v| vec![v.to_string()]);
                (ViolationLocation::Header, val)
            }
            ParamIn::Cookie => {
                let val = cookies
                    .iter()
                    .find(|(k, _)| k == param.name.as_str())
                    .map(|(_, v)| vec![v.clone()]);
                (ViolationLocation::Cookie, val)
            }
        };

        let pointer = child_pointer("", param.name.as_str());
        let Some(values) = raw_values else {
            if param.required {
                errors.push(ContractViolation {
                    location,
                    pointer,
                    keyword: "required".to_string(),
                    message: format!(
                        "required {} parameter `{}` is missing",
                        location.as_str(),
                        param.name
                    ),
                    expected: format!("{} parameter `{}`", location.as_str(), param.name),
                    actual: "missing".to_string(),
                });
            }
            return;
        };

        let Some(schema) = &param.schema else {
            return;
        };

        let coerced = coerce_parameter_values(&self.table.schemas, schema, &values);
        let mut vctx = ValidateCtx {
            validator: self,
            book: &self.table.schemas,
            version: self.table.version,
            direction: ValidationDirection::Request,
            location,
            active_refs: Vec::new(),
            errors: Vec::new(),
        };
        vctx.validate_ref(schema, &coerced, &pointer, 0);
        errors.extend(vctx.errors);
    }

    fn regex_matches(&self, pattern: &str, value: &str) -> bool {
        if let Some(cached) = self.regex_cache.get(pattern) {
            return cached.as_ref().is_none_or(|re| re.is_match(value));
        }
        let compiled = regex::Regex::new(pattern).ok();
        let matched = compiled.as_ref().is_none_or(|re| re.is_match(value));
        self.regex_cache.insert(pattern.to_string(), compiled);
        matched
    }
}

// ---------------------------------------------------------------------------
// Recursive JSON Schema validator
// ---------------------------------------------------------------------------

struct ValidateCtx<'a> {
    validator: &'a ContractValidator,
    book: &'a SchemaBook,
    version: OpenApiVersion,
    direction: ValidationDirection,
    location: ViolationLocation,
    /// Cycle guard: `(named_schema, json_pointer)` currently on the stack.
    active_refs: Vec<(LeanString, String)>,
    errors: Vec<ContractViolation>,
}

impl ValidateCtx<'_> {
    fn validate_ref(&mut self, schema: &SchemaRef, value: &JsonValue, pointer: &str, depth: usize) {
        if depth >= MAX_VALIDATION_DEPTH {
            return;
        }
        match schema {
            SchemaRef::Named(name) => {
                if self
                    .active_refs
                    .iter()
                    .any(|(seen, seen_ptr)| seen == name && seen_ptr == pointer)
                {
                    return;
                }
                let Some(node) = self.book.get(name.as_str()).map(Arc::clone) else {
                    return;
                };
                self.active_refs.push((name.clone(), pointer.to_string()));
                self.validate_node(&node, value, pointer, depth + 1);
                self.active_refs.pop();
            }
            SchemaRef::Inline(node) => {
                self.validate_node(node, value, pointer, depth + 1);
            }
        }
    }

    fn validate_node(&mut self, node: &SchemaNode, value: &JsonValue, pointer: &str, depth: usize) {
        let rules = node.validation.as_deref();

        // 1. Type & nullability check
        if !self.check_type(node, rules, value, pointer) {
            return;
        }

        // `nullable: true` beside `anyOf: [X]` is how documents write "X or
        // null", whatever the branches say of null themselves.
        if value.is_null() && node.nullable && self.version == OpenApiVersion::V30 {
            return;
        }

        // 2. const & enum (apply to any JSON type, including null)
        if let Some(rules) = rules {
            if let Some(expected_const) = &rules.const_value
                && !json_values_equal(value, expected_const)
            {
                self.push_error(
                    pointer,
                    "const",
                    format!("value does not equal constant {expected_const}"),
                    expected_const.to_string(),
                    value_preview(value),
                );
            }

            if let Some(allowed) = &rules.enum_values {
                let allowed_null_30 =
                    value.is_null() && node.nullable && self.version == OpenApiVersion::V30;
                if !allowed_null_30 && !allowed.iter().any(|cand| json_values_equal(value, cand)) {
                    let expected = allowed
                        .iter()
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                        .join(", ");
                    self.push_error(
                        pointer,
                        "enum",
                        format!(
                            "value {} is not one of the allowed enum values",
                            value_preview(value)
                        ),
                        format!("[{expected}]"),
                        value_preview(value),
                    );
                }
            }
        } else if !node.enum_values.is_empty() && !value.is_null() {
            let as_text = match value {
                JsonValue::String(s) => s.clone(),
                other => other.to_string(),
            };
            if !node.enum_values.iter().any(|v| v.as_str() == as_text) {
                let expected = node
                    .enum_values
                    .iter()
                    .map(LeanString::as_str)
                    .collect::<Vec<_>>()
                    .join(", ");
                self.push_error(
                    pointer,
                    "enum",
                    format!("value `{as_text}` is not one of the allowed enum values"),
                    format!("[{expected}]"),
                    as_text,
                );
            }
        }

        // If the value is null (and already passed nullability + enum/const),
        // type-specific keywords do not apply.
        if value.is_null() {
            self.validate_compositions(node, rules, value, pointer, depth);
            return;
        }

        // 3. Type-specific keywords
        match value {
            JsonValue::Number(num) => self.validate_number(node, rules, num, pointer),
            JsonValue::String(text) => self.validate_string(node, rules, text, pointer),
            JsonValue::Array(items) => self.validate_array(node, rules, items, pointer, depth),
            JsonValue::Object(map) => self.validate_object(node, rules, map, pointer, depth),
            JsonValue::Bool(_) | JsonValue::Null => {}
        }

        // 4. Composition & polymorphism (allOf, discriminator, oneOf, anyOf, not)
        self.validate_compositions(node, rules, value, pointer, depth);
    }

    fn check_type(
        &mut self,
        node: &SchemaNode,
        rules: Option<&ValidationRules>,
        value: &JsonValue,
        pointer: &str,
    ) -> bool {
        let declared_types: &[JsonType] = rules.map_or(&[], |r| r.types.as_slice());

        if !declared_types.is_empty() {
            let allow_null = node.nullable || declared_types.contains(&JsonType::Null);
            let matches = if value.is_null() {
                allow_null
            } else {
                declared_types
                    .iter()
                    .any(|jt| value_matches_json_type(value, *jt))
            };
            if !matches {
                let mut labels: Vec<&'static str> = declared_types
                    .iter()
                    .map(|jt| json_type_label(*jt))
                    .collect();
                if allow_null && !labels.contains(&"null") {
                    labels.push("null");
                }
                let expected = labels.join(" | ");
                let actual = json_value_type_name(value).to_string();
                self.push_error(
                    pointer,
                    "type",
                    format!("expected type `{expected}`, got `{actual}`"),
                    expected,
                    actual,
                );
                return false;
            }
            return true;
        }

        if let Some(kind) = node.kind
            && kind != SchemaKind::Any
        {
            let matches = if value.is_null() {
                node.nullable
            } else {
                value_matches_schema_kind(value, kind)
            };
            if !matches {
                let expected = if node.nullable {
                    format!("{} | null", schema_kind_label(kind))
                } else {
                    schema_kind_label(kind).to_string()
                };
                let actual = json_value_type_name(value).to_string();
                self.push_error(
                    pointer,
                    "type",
                    format!("expected type `{expected}`, got `{actual}`"),
                    expected,
                    actual,
                );
                return false;
            }
        }

        true
    }

    fn validate_number(
        &mut self,
        node: &SchemaNode,
        rules: Option<&ValidationRules>,
        num: &JsonNumber,
        pointer: &str,
    ) {
        let Some(v) = num.as_f64() else {
            return;
        };

        let (minimum, exclusive_minimum, maximum, exclusive_maximum, multiple_of) =
            if let Some(r) = rules {
                (
                    r.minimum,
                    r.exclusive_minimum,
                    r.maximum,
                    r.exclusive_maximum,
                    r.multiple_of,
                )
            } else {
                (node.constraints.min, None, node.constraints.max, None, None)
            };

        if let Some(min) = minimum
            && v < min
        {
            self.push_error(
                pointer,
                "minimum",
                format!("value {num} is less than minimum {min}"),
                format!(">= {min}"),
                num.to_string(),
            );
        }

        if let Some(ex_min) = exclusive_minimum
            && v <= ex_min
        {
            self.push_error(
                pointer,
                "exclusiveMinimum",
                format!("value {num} must be strictly greater than {ex_min}"),
                format!("> {ex_min}"),
                num.to_string(),
            );
        }

        if let Some(max) = maximum
            && v > max
        {
            self.push_error(
                pointer,
                "maximum",
                format!("value {num} exceeds maximum {max}"),
                format!("<= {max}"),
                num.to_string(),
            );
        }

        if let Some(ex_max) = exclusive_maximum
            && v >= ex_max
        {
            self.push_error(
                pointer,
                "exclusiveMaximum",
                format!("value {num} must be strictly less than {ex_max}"),
                format!("< {ex_max}"),
                num.to_string(),
            );
        }

        if let Some(step) = multiple_of
            && step > 0.0
            && !is_multiple_of(v, step)
        {
            self.push_error(
                pointer,
                "multipleOf",
                format!("value {num} is not a multiple of {step}"),
                format!("multiple of {step}"),
                num.to_string(),
            );
        }
    }

    fn validate_string(
        &mut self,
        node: &SchemaNode,
        rules: Option<&ValidationRules>,
        text: &str,
        pointer: &str,
    ) {
        let char_len = text.chars().count();

        if let Some(min_len) = node.constraints.min_length
            && char_len < min_len
        {
            self.push_error(
                pointer,
                "minLength",
                format!("string length {char_len} is less than minLength {min_len}"),
                format!("length >= {min_len}"),
                char_len.to_string(),
            );
        }

        if let Some(max_len) = node.constraints.max_length
            && char_len > max_len
        {
            self.push_error(
                pointer,
                "maxLength",
                format!("string length {char_len} exceeds maxLength {max_len}"),
                format!("length <= {max_len}"),
                char_len.to_string(),
            );
        }

        let pattern = rules
            .and_then(|r| r.pattern.as_deref())
            .or(node.constraints.pattern.as_deref());
        if let Some(pat) = pattern
            && !self.validator.regex_matches(pat, text)
        {
            self.push_error(
                pointer,
                "pattern",
                format!("string `{text}` does not match pattern `{pat}`"),
                pat.to_string(),
                text.to_string(),
            );
        }

        let format = node
            .format
            .as_deref()
            .or(node.constraints.format.as_deref());
        if let Some(fmt_name) = format
            && !validate_format(fmt_name, text)
        {
            self.push_error(
                pointer,
                "format",
                format!("string `{text}` is not a valid `{fmt_name}`"),
                fmt_name.to_string(),
                text.to_string(),
            );
        }
    }

    fn validate_array(
        &mut self,
        node: &SchemaNode,
        rules: Option<&ValidationRules>,
        items: &[JsonValue],
        pointer: &str,
        depth: usize,
    ) {
        if let Some(rules) = rules {
            if let Some(min_items) = rules.min_items
                && items.len() < min_items
            {
                self.push_error(
                    pointer,
                    "minItems",
                    format!(
                        "array length {} is less than minItems {min_items}",
                        items.len()
                    ),
                    format!("length >= {min_items}"),
                    items.len().to_string(),
                );
            }

            if let Some(max_items) = rules.max_items
                && items.len() > max_items
            {
                self.push_error(
                    pointer,
                    "maxItems",
                    format!("array length {} exceeds maxItems {max_items}", items.len()),
                    format!("length <= {max_items}"),
                    items.len().to_string(),
                );
            }

            if rules.unique_items {
                'outer: for (i, item) in items.iter().enumerate() {
                    for (j, earlier) in items.iter().take(i).enumerate() {
                        if json_values_equal(item, earlier) {
                            self.push_error(
                                pointer,
                                "uniqueItems",
                                format!("array items at indices {j} and {i} are duplicates"),
                                "unique items".to_string(),
                                format!("duplicate at index {i}"),
                            );
                            break 'outer;
                        }
                    }
                }
            }
        }

        if let Some(item_schema) = &node.items {
            for (idx, item) in items.iter().enumerate() {
                let item_ptr = format!("{pointer}/{idx}");
                self.validate_ref(item_schema, item, &item_ptr, depth + 1);
            }
        }
    }

    fn validate_object(
        &mut self,
        node: &SchemaNode,
        rules: Option<&ValidationRules>,
        map: &JsonMap<String, JsonValue>,
        pointer: &str,
        depth: usize,
    ) {
        if let Some(rules) = rules {
            if let Some(min_props) = rules.min_properties
                && map.len() < min_props
            {
                self.push_error(
                    pointer,
                    "minProperties",
                    format!(
                        "object has {} properties, fewer than minProperties {min_props}",
                        map.len()
                    ),
                    format!("properties >= {min_props}"),
                    map.len().to_string(),
                );
            }

            if let Some(max_props) = rules.max_properties
                && map.len() > max_props
            {
                self.push_error(
                    pointer,
                    "maxProperties",
                    format!(
                        "object has {} properties, exceeding maxProperties {max_props}",
                        map.len()
                    ),
                    format!("properties <= {max_props}"),
                    map.len().to_string(),
                );
            }
        }

        // Required properties (respecting readOnly in requests and writeOnly in responses).
        let required_names: Vec<&str> = match rules {
            Some(r) if !r.required.is_empty() => {
                r.required.iter().map(LeanString::as_str).collect()
            }
            _ => node
                .properties
                .iter()
                .filter(|p| p.required)
                .map(|p| p.name.as_str())
                .collect(),
        };

        for req_name in required_names {
            if let Some(prop) = node.property(req_name) {
                let (is_ro, is_wo) = self.access_flags(&prop.schema, 0);
                if self.direction == ValidationDirection::Request && is_ro {
                    continue;
                }
                if self.direction == ValidationDirection::Response && is_wo {
                    continue;
                }
            }
            if !map.contains_key(req_name) {
                let field_ptr = child_pointer(pointer, req_name);
                self.push_error(
                    &field_ptr,
                    "required",
                    format!("required property `{req_name}` is missing"),
                    format!("property `{req_name}`"),
                    "missing".to_string(),
                );
            }
        }

        // Declared properties + readOnly/writeOnly enforcement.
        for (key, val) in map {
            if let Some(prop) = node.property(key.as_str()) {
                let field_ptr = child_pointer(pointer, key.as_str());
                let (is_ro, is_wo) = self.access_flags(&prop.schema, 0);
                if self.direction == ValidationDirection::Request && is_ro {
                    self.push_error(
                        &field_ptr,
                        "readOnly",
                        format!("readOnly property `{key}` must not be sent in request"),
                        "field omitted in request".to_string(),
                        value_preview(val),
                    );
                }
                if self.direction == ValidationDirection::Response && is_wo {
                    self.push_error(
                        &field_ptr,
                        "writeOnly",
                        format!("writeOnly property `{key}` must not appear in response"),
                        "field omitted in response".to_string(),
                        value_preview(val),
                    );
                }
                self.validate_ref(&prop.schema, val, &field_ptr, depth + 1);
            }
        }

        // additionalProperties: false | { schema }
        if let Some(addl) = rules.and_then(|r| r.additional_properties.as_ref()) {
            let mut declared_names: Vec<LeanString> =
                node.properties.iter().map(|p| p.name.clone()).collect();
            if !node.all_of.is_empty() {
                collect_all_of_property_names(self.book, &node.all_of, &mut declared_names, 0);
            }

            for (key, val) in map {
                if declared_names
                    .iter()
                    .any(|name| name.as_str() == key.as_str())
                {
                    continue;
                }
                let field_ptr = child_pointer(pointer, key.as_str());
                match addl {
                    AdditionalProperties::Bool(true) => {}
                    AdditionalProperties::Bool(false) => {
                        self.push_error(
                            &field_ptr,
                            "additionalProperties",
                            format!("additional property `{key}` is not allowed"),
                            "no additional properties".to_string(),
                            key.clone(),
                        );
                    }
                    AdditionalProperties::Schema(extra_schema) => {
                        self.validate_ref(extra_schema, val, &field_ptr, depth + 1);
                    }
                }
            }
        }
    }

    fn validate_compositions(
        &mut self,
        node: &SchemaNode,
        rules: Option<&ValidationRules>,
        value: &JsonValue,
        pointer: &str,
        depth: usize,
    ) {
        // allOf
        for member in &node.all_of {
            self.validate_ref(member, value, pointer, depth + 1);
        }

        let Some(rules) = rules else {
            // Fallback for manually constructed SchemaNodes without ValidationRules
            if !node.one_of.is_empty() {
                self.validate_one_of(&node.one_of, value, pointer, depth);
            }
            return;
        };

        // discriminator (takes precedence over blind oneOf/anyOf scanning so errors pinpoint fields)
        let discriminator_handled = if let Some(disc) = &rules.discriminator {
            self.validate_discriminator(disc, rules, value, pointer, depth)
        } else {
            false
        };

        if !discriminator_handled {
            if !rules.one_of.is_empty() {
                self.validate_one_of(&rules.one_of, value, pointer, depth);
            }
            if !rules.any_of.is_empty() {
                self.validate_any_of(&rules.any_of, value, pointer, depth);
            }
        }

        // not
        if let Some(not_schema) = &rules.not {
            let sub_errors = self.probe_branch(not_schema, value, pointer, depth + 1);
            if sub_errors.is_empty() {
                self.push_error(
                    pointer,
                    "not",
                    "value matched schema forbidden by `not`".to_string(),
                    "value not matching `not` schema".to_string(),
                    value_preview(value),
                );
            }
        }
    }

    fn validate_discriminator(
        &mut self,
        disc: &Discriminator,
        rules: &ValidationRules,
        value: &JsonValue,
        pointer: &str,
        depth: usize,
    ) -> bool {
        let Some(map) = value.as_object() else {
            return false;
        };

        let prop_name = disc.property_name.as_str();
        let field_ptr = child_pointer(pointer, prop_name);
        let Some(raw_disc) = map.get(prop_name) else {
            self.push_error(
                &field_ptr,
                "discriminator",
                format!("missing discriminator property `{prop_name}`"),
                format!("string discriminator `{prop_name}`"),
                "missing".to_string(),
            );
            return true;
        };

        let Some(disc_val) = raw_disc.as_str() else {
            self.push_error(
                &field_ptr,
                "discriminator",
                format!("discriminator property `{prop_name}` must be a string"),
                "string".to_string(),
                json_value_type_name(raw_disc).to_string(),
            );
            return true;
        };

        let target_name = resolve_discriminator_target(disc, rules, self.book, disc_val);
        if let Some(name) = target_name {
            let target_ref = SchemaRef::Named(name);
            self.validate_ref(&target_ref, value, pointer, depth + 1);
            return true;
        }

        // Without a mapping the value has to be a schema's name. Documents
        // write what their API sends instead, which the branches can judge.
        if disc.mapping.is_empty() {
            return false;
        }

        let expected = expected_discriminator_values(disc, rules);
        self.push_error(
            &field_ptr,
            "discriminator",
            format!("unknown discriminator value `{disc_val}` for `{prop_name}`"),
            expected,
            disc_val.to_string(),
        );
        true
    }

    fn validate_one_of(
        &mut self,
        branches: &[SchemaRef],
        value: &JsonValue,
        pointer: &str,
        depth: usize,
    ) {
        let mut matched = 0usize;
        for branch in branches {
            let sub_errors = self.probe_branch(branch, value, pointer, depth + 1);
            if sub_errors.is_empty() {
                matched += 1;
            }
        }
        if matched != 1 {
            self.push_error(
                pointer,
                "oneOf",
                format!(
                    "value matched {matched} schemas in `oneOf` (expected exactly 1 of {})",
                    branches.len()
                ),
                format!("exactly 1 of {} schemas", branches.len()),
                format!("matched {matched} schemas"),
            );
        }
    }

    fn validate_any_of(
        &mut self,
        branches: &[SchemaRef],
        value: &JsonValue,
        pointer: &str,
        depth: usize,
    ) {
        for branch in branches {
            let sub_errors = self.probe_branch(branch, value, pointer, depth + 1);
            if sub_errors.is_empty() {
                return;
            }
        }
        self.push_error(
            pointer,
            "anyOf",
            format!(
                "value matched 0 schemas in `anyOf` (expected at least 1 of {})",
                branches.len()
            ),
            format!("at least 1 of {} schemas", branches.len()),
            "matched 0 schemas".to_string(),
        );
    }

    fn probe_branch(
        &self,
        branch: &SchemaRef,
        value: &JsonValue,
        pointer: &str,
        depth: usize,
    ) -> Vec<ContractViolation> {
        let mut sub = ValidateCtx {
            validator: self.validator,
            book: self.book,
            version: self.version,
            direction: self.direction,
            location: self.location,
            active_refs: self.active_refs.clone(),
            errors: Vec::new(),
        };
        sub.validate_ref(branch, value, pointer, depth);
        sub.errors
    }

    /// Resolve `(read_only, write_only)` flags for a property schema, following
    /// `$ref` and single-level `allOf` wrappers (such as OpenAPI 3.1 `$ref`
    /// with siblings).
    fn access_flags(&self, schema: &SchemaRef, depth: usize) -> (bool, bool) {
        if depth >= 8 {
            return (false, false);
        }
        let Some(node) = self.book.resolve(schema) else {
            return (false, false);
        };
        let mut read_only = node.validation.as_deref().is_some_and(|r| r.read_only);
        let mut write_only = node.validation.as_deref().is_some_and(|r| r.write_only);
        for member in &node.all_of {
            let (ro, wo) = self.access_flags(member, depth + 1);
            read_only |= ro;
            write_only |= wo;
        }
        (read_only, write_only)
    }

    fn push_error(
        &mut self,
        pointer: &str,
        keyword: &str,
        message: String,
        expected: String,
        actual: String,
    ) {
        self.errors.push(ContractViolation {
            location: self.location,
            pointer: pointer.to_string(),
            keyword: keyword.to_string(),
            message,
            expected,
            actual,
        });
    }
}

// ---------------------------------------------------------------------------
// Built-in format validators
// ---------------------------------------------------------------------------

/// Validate a string against built-in OpenAPI / JSON Schema formats.
///
/// Supported formats: `uuid`, `email`, `date-time`, `date`, `uri`, `ipv4`, `ipv6`.
/// Unrecognised formats return `true` per JSON Schema / OpenAPI convention.
#[must_use]
pub fn validate_format(format: &str, value: &str) -> bool {
    match format {
        "uuid" => uuid::Uuid::parse_str(value).is_ok(),
        "email" => is_valid_email(value),
        "date-time" => value.parse::<jiff::Timestamp>().is_ok(),
        "date" => is_valid_iso_date(value),
        "uri" => url::Url::parse(value).is_ok(),
        "ipv4" => value.parse::<Ipv4Addr>().is_ok(),
        "ipv6" => value.parse::<Ipv6Addr>().is_ok(),
        _ => true,
    }
}

fn is_valid_iso_date(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() == 10
        && bytes.get(4) == Some(&b'-')
        && bytes.get(7) == Some(&b'-')
        && value.parse::<jiff::civil::Date>().is_ok()
}

fn is_valid_email(value: &str) -> bool {
    let Some((local, domain)) = value.split_once('@') else {
        return false;
    };
    if domain.contains('@')
        || local.is_empty()
        || local.len() > 64
        || domain.is_empty()
        || domain.len() > 253
    {
        return false;
    }
    if local.starts_with('.') || local.ends_with('.') || local.contains("..") {
        return false;
    }
    if !local.chars().all(|c| {
        c.is_ascii_alphanumeric()
            || matches!(
                c,
                '!' | '#'
                    | '$'
                    | '%'
                    | '&'
                    | '\''
                    | '*'
                    | '+'
                    | '-'
                    | '/'
                    | '='
                    | '?'
                    | '^'
                    | '_'
                    | '`'
                    | '{'
                    | '|'
                    | '}'
                    | '~'
                    | '.'
            )
    }) {
        return false;
    }

    let labels: Vec<&str> = domain.split('.').collect();
    if labels.len() < 2 {
        return false;
    }
    for label in &labels {
        if label.is_empty() || label.len() > 63 {
            return false;
        }
        let first_ok = label
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric());
        let last_ok = label
            .chars()
            .last()
            .is_some_and(|c| c.is_ascii_alphanumeric());
        if !first_ok || !last_ok || !label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
            return false;
        }
    }
    labels.last().is_some_and(|tld| {
        tld.len() >= 2 && (tld.chars().all(|c| c.is_ascii_alphabetic()) || tld.starts_with("xn--"))
    })
}

// ---------------------------------------------------------------------------
// Parameter coercion & HTTP helpers
// ---------------------------------------------------------------------------

fn coerce_parameter_values(book: &SchemaBook, schema: &SchemaRef, values: &[String]) -> JsonValue {
    let resolved = book.resolve(schema);
    let is_array = resolved.as_ref().is_some_and(|node| {
        node.kind == Some(SchemaKind::Array)
            || node
                .validation
                .as_deref()
                .is_some_and(|r| r.types.contains(&JsonType::Array))
    });

    if is_array {
        let item_schema = resolved.as_ref().and_then(|n| n.items.as_ref());
        let raw_items: Vec<&str> = if values.len() > 1 {
            values.iter().map(String::as_str).collect()
        } else if let Some(single) = values.first() {
            if single.is_empty() {
                Vec::new()
            } else {
                single.split(',').collect()
            }
        } else {
            Vec::new()
        };
        let coerced_items = raw_items
            .into_iter()
            .map(|raw| match item_schema {
                Some(item_ref) => coerce_scalar(book, item_ref, raw),
                None => JsonValue::String(raw.to_string()),
            })
            .collect();
        return JsonValue::Array(coerced_items);
    }

    let raw = values.first().map_or("", String::as_str);
    coerce_scalar(book, schema, raw)
}

fn coerce_scalar(book: &SchemaBook, schema: &SchemaRef, raw: &str) -> JsonValue {
    let Some(node) = book.resolve(schema) else {
        return JsonValue::String(raw.to_string());
    };
    let types: &[JsonType] = node
        .validation
        .as_deref()
        .map_or(&[], |r| r.types.as_slice());

    let allows =
        |jt: JsonType, sk: SchemaKind| -> bool { types.contains(&jt) || node.kind == Some(sk) };

    if raw == "null" && (node.nullable || types.contains(&JsonType::Null)) {
        return JsonValue::Null;
    }
    if allows(JsonType::Integer, SchemaKind::Integer)
        && let Ok(n) = raw.parse::<i64>()
    {
        return JsonValue::from(n);
    }
    if allows(JsonType::Number, SchemaKind::Number)
        && let Ok(n) = raw.parse::<f64>()
        && let Some(num) = JsonNumber::from_f64(n)
    {
        return JsonValue::Number(num);
    }
    if allows(JsonType::Boolean, SchemaKind::Boolean) {
        if raw == "true" {
            return JsonValue::Bool(true);
        }
        if raw == "false" {
            return JsonValue::Bool(false);
        }
    }
    if allows(JsonType::Object, SchemaKind::Object)
        && let Ok(parsed @ JsonValue::Object(_)) = serde_json::from_str::<JsonValue>(raw)
    {
        return parsed;
    }
    JsonValue::String(raw.to_string())
}

fn header_ci<'a>(ctx: &'a RequestContext, name: &str) -> Option<&'a str> {
    ctx.headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.trim())
        .filter(|v| !v.is_empty())
}

fn parse_raw_query_pairs(uri: &str) -> Vec<(String, String)> {
    let Some((_, query)) = uri.split_once('?') else {
        return Vec::new();
    };
    query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| match pair.split_once('=') {
            Some((k, v)) => (decode_query_component(k), decode_query_component(v)),
            None => (decode_query_component(pair), String::new()),
        })
        .collect()
}

fn decode_query_component(raw: &str) -> String {
    let spaced = raw.replace('+', " ");
    decode_percent(&spaced)
}

fn decode_percent(raw: &str) -> String {
    match urlencoding::decode(raw) {
        Ok(decoded) => decoded.into_owned(),
        Err(_) => raw.to_string(),
    }
}

fn parse_cookies(header: Option<&str>) -> Vec<(String, String)> {
    let Some(header) = header else {
        return Vec::new();
    };
    header
        .split(';')
        .filter_map(|part| {
            let (name, val) = part.trim().split_once('=')?;
            let name = name.trim();
            if name.is_empty() {
                return None;
            }
            let val = val.trim();
            let unquoted = val
                .strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
                .unwrap_or(val);
            Some((name.to_string(), unquoted.to_string()))
        })
        .collect()
}

fn media_type_essence(raw: &str) -> String {
    raw.split(';')
        .next()
        .unwrap_or(raw)
        .trim()
        .to_ascii_lowercase()
}

fn match_media_type<'a>(declared: &'a [MediaTypeSpec], actual: &str) -> Option<&'a MediaTypeSpec> {
    let actual_essence = media_type_essence(actual);
    // Exact match first, then subtype wildcard (`application/*`), then `*/*`.
    declared
        .iter()
        .find(|spec| media_type_essence(spec.media_type.as_str()) == actual_essence)
        .or_else(|| {
            let (actual_type, _) = actual_essence.split_once('/')?;
            declared.iter().find(|spec| {
                let decl = media_type_essence(spec.media_type.as_str());
                decl.strip_suffix("/*") == Some(actual_type)
            })
        })
        .or_else(|| {
            declared
                .iter()
                .find(|spec| media_type_essence(spec.media_type.as_str()) == "*/*")
        })
}

fn is_json_media_type(media_type: &str) -> bool {
    let essence = media_type_essence(media_type);
    essence == "application/json"
        || essence == "text/json"
        || essence.ends_with("+json")
        || essence == "*/*"
}

fn format_status_pattern(pattern: StatusPattern) -> String {
    match pattern {
        StatusPattern::Exact(code) => code.to_string(),
        StatusPattern::Range(class) => format!("{class}XX"),
        StatusPattern::Default => "default".to_string(),
    }
}

// ---------------------------------------------------------------------------
// Schema & value helpers
// ---------------------------------------------------------------------------

fn collect_all_of_property_names(
    book: &SchemaBook,
    members: &[SchemaRef],
    out: &mut Vec<LeanString>,
    depth: usize,
) {
    if depth >= 8 {
        return;
    }
    for member in members {
        let node = match member {
            SchemaRef::Named(name) => book.get(name.as_str()).map(Arc::as_ref),
            SchemaRef::Inline(inline) => Some(inline.as_ref()),
        };
        let Some(node) = node else {
            continue;
        };
        for prop in &node.properties {
            if !out.contains(&prop.name) {
                out.push(prop.name.clone());
            }
        }
        if !node.all_of.is_empty() {
            collect_all_of_property_names(book, &node.all_of, out, depth + 1);
        }
    }
}

fn resolve_discriminator_target(
    disc: &Discriminator,
    rules: &ValidationRules,
    book: &SchemaBook,
    disc_val: &str,
) -> Option<LeanString> {
    if let Some((_, mapped)) = disc
        .mapping
        .iter()
        .find(|(key, _)| key.as_str() == disc_val)
    {
        let name = mapped
            .as_str()
            .strip_prefix("#/components/schemas/")
            .unwrap_or(mapped.as_str());
        if book.contains(name) {
            return Some(LeanString::from(name));
        }
    }

    // Implicit mapping: match a named schema in `oneOf` or `anyOf` branches.
    for branch in rules.one_of.iter().chain(rules.any_of.iter()) {
        if let SchemaRef::Named(name) = branch
            && name.as_str() == disc_val
        {
            return Some(name.clone());
        }
    }

    // Inheritance discriminator without `oneOf`/`anyOf`: match directly by component name.
    if rules.one_of.is_empty() && rules.any_of.is_empty() && book.contains(disc_val) {
        return Some(LeanString::from(disc_val));
    }

    None
}

fn expected_discriminator_values(disc: &Discriminator, rules: &ValidationRules) -> String {
    let mut values: Vec<&str> = disc.mapping.iter().map(|(k, _)| k.as_str()).collect();
    for branch in rules.one_of.iter().chain(rules.any_of.iter()) {
        if let SchemaRef::Named(name) = branch
            && !values.contains(&name.as_str())
        {
            values.push(name.as_str());
        }
    }
    if values.is_empty() {
        "declared discriminator value".to_string()
    } else {
        values.join(" | ")
    }
}

fn child_pointer(parent: &str, token: &str) -> String {
    let mut out = String::with_capacity(parent.len() + token.len() + 1);
    out.push_str(parent);
    out.push('/');
    for ch in token.chars() {
        match ch {
            '~' => out.push_str("~0"),
            '/' => out.push_str("~1"),
            other => out.push(other),
        }
    }
    out
}

fn is_json_integer(num: &JsonNumber) -> bool {
    num.is_i64()
        || num.is_u64()
        || num
            .as_f64()
            .is_some_and(|f| f.is_finite() && f.fract().abs().to_bits() == 0)
}

fn value_matches_json_type(value: &JsonValue, jt: JsonType) -> bool {
    match jt {
        JsonType::Null => value.is_null(),
        JsonType::Boolean => value.is_boolean(),
        JsonType::Integer => value.as_number().is_some_and(is_json_integer),
        JsonType::Number => value.is_number(),
        JsonType::String => value.is_string(),
        JsonType::Array => value.is_array(),
        JsonType::Object => value.is_object(),
    }
}

fn value_matches_schema_kind(value: &JsonValue, kind: SchemaKind) -> bool {
    match kind {
        SchemaKind::Object => value.is_object(),
        SchemaKind::Array => value.is_array(),
        SchemaKind::String => value.is_string(),
        SchemaKind::Integer => value.as_number().is_some_and(is_json_integer),
        SchemaKind::Number => value.is_number(),
        SchemaKind::Boolean => value.is_boolean(),
        SchemaKind::Any => true,
    }
}

const fn json_type_label(jt: JsonType) -> &'static str {
    match jt {
        JsonType::Null => "null",
        JsonType::Boolean => "boolean",
        JsonType::Integer => "integer",
        JsonType::Number => "number",
        JsonType::String => "string",
        JsonType::Array => "array",
        JsonType::Object => "object",
    }
}

const fn schema_kind_label(kind: SchemaKind) -> &'static str {
    match kind {
        SchemaKind::Object => "object",
        SchemaKind::Array => "array",
        SchemaKind::String => "string",
        SchemaKind::Integer => "integer",
        SchemaKind::Number => "number",
        SchemaKind::Boolean => "boolean",
        SchemaKind::Any => "any",
    }
}

fn json_value_type_name(value: &JsonValue) -> &'static str {
    match value {
        JsonValue::Null => "null",
        JsonValue::Bool(_) => "boolean",
        JsonValue::Number(n) if is_json_integer(n) => "integer",
        JsonValue::Number(_) => "number",
        JsonValue::String(_) => "string",
        JsonValue::Array(_) => "array",
        JsonValue::Object(_) => "object",
    }
}

fn value_preview(value: &JsonValue) -> String {
    let rendered = value.to_string();
    if rendered.len() <= 120 {
        rendered
    } else {
        let mut truncated = String::with_capacity(123);
        for ch in rendered.chars() {
            if truncated.len() + ch.len_utf8() > 120 {
                break;
            }
            truncated.push(ch);
        }
        truncated.push_str("...");
        truncated
    }
}

/// JSON Schema equality (numbers compare mathematically so `1 == 1.0`).
fn json_values_equal(a: &JsonValue, b: &JsonValue) -> bool {
    match (a, b) {
        (JsonValue::Null, JsonValue::Null) => true,
        (JsonValue::Bool(x), JsonValue::Bool(y)) => x == y,
        (JsonValue::String(x), JsonValue::String(y)) => x == y,
        (JsonValue::Number(x), JsonValue::Number(y)) => match (x.as_f64(), y.as_f64()) {
            (Some(xf), Some(yf)) => (xf - yf).abs().to_bits() == 0,
            _ => x == y,
        },
        (JsonValue::Array(xs), JsonValue::Array(ys)) => {
            xs.len() == ys.len()
                && xs
                    .iter()
                    .zip(ys.iter())
                    .all(|(x, y)| json_values_equal(x, y))
        }
        (JsonValue::Object(xm), JsonValue::Object(ym)) => {
            xm.len() == ym.len()
                && xm
                    .iter()
                    .all(|(k, xv)| ym.get(k).is_some_and(|yv| json_values_equal(xv, yv)))
        }
        _ => false,
    }
}

fn is_multiple_of(value: f64, step: f64) -> bool {
    if !value.is_finite() || !step.is_finite() || step <= 0.0 {
        return true;
    }
    // Exact integer check when both operands are exact f64 integers within 2^53.
    if value.fract().abs().to_bits() == 0
        && step.fract().abs().to_bits() == 0
        && value.abs() < 9_007_199_254_740_992.0
        && step.abs() < 9_007_199_254_740_992.0
    {
        #[allow(clippy::cast_possible_truncation)]
        let iv = value as i64;
        #[allow(clippy::cast_possible_truncation)]
        let is = step as i64;
        if is != 0 {
            return iv % is == 0;
        }
    }
    let quotient = value / step;
    let nearest = quotient.round();
    let remainder = nearest.mul_add(-step, value).abs();
    remainder <= 1e-9 * value.abs().max(step.abs())
}
