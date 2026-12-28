//! HAR (HTTP Archive) 1.2 export from mock definitions and recorded interactions.
//!
//! Supports full URL reconstruction (`HostMatcher` + path + `QueryMatcher::Exact`),
//! exact request headers (`HeaderMatcher::Exact`), real `mimeType` detection from
//! `Content-Type` headers or byte-level content sniffing, base64 encoding for binary
//! response payloads, optional Tera template rendering, and direct export from
//! [`RecordedInteraction`] slices.

use crate::Result;
use crate::recorder::RecordedInteraction;
use crate::types::{
    BodyMatcher, BodySource, DynamicResponse, HeaderMatchPattern, HostMatcher, MockDefinition,
    QueryMatchPattern, RequestContext, UrlPattern,
};
use base64::Engine as _;
use har::{Har, Spec, v1_2};
use rustc_hash::{FxHashMap, FxHashSet};
use std::sync::Arc;

/// Default base URL used when exporting relative-path mocks without a [`HostMatcher`].
pub const DEFAULT_EXPORT_BASE_URL: &str = "https://example.com";

/// Options controlling how [`MockDefinition`] entries are exported to HAR 1.2.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportHarOptions {
    /// Base origin prepended to relative mock paths when no [`HostMatcher`] is set
    /// (defaults to `"https://example.com"`).
    pub base_url: String,
    /// When `true`, render Tera template bodies using a synthetic [`RequestContext`]
    /// derived from the mock's request matchers and variables instead of writing
    /// `<template: ...>` placeholders.
    pub render_templates: bool,
    /// When `true`, include disabled mocks (`mock.enabled == false`) in the exported HAR.
    /// Defaults to `true` to remain backward-compatible with [`export_mocks_to_har`].
    pub include_disabled: bool,
}

impl Default for ExportHarOptions {
    fn default() -> Self {
        Self {
            base_url: DEFAULT_EXPORT_BASE_URL.to_string(),
            render_templates: false,
            include_disabled: true,
        }
    }
}

/// Export mocks to HAR 1.2 format with default options (100% backward-compatible).
pub fn export_mocks_to_har(mocks: &[Arc<MockDefinition>]) -> Result<Har> {
    export_mocks_to_har_with_options(mocks, &ExportHarOptions::default())
}

/// Export mocks to HAR 1.2 format using custom [`ExportHarOptions`].
pub fn export_mocks_to_har_with_options(
    mocks: &[Arc<MockDefinition>],
    options: &ExportHarOptions,
) -> Result<Har> {
    let mut entries = Vec::with_capacity(mocks.len());
    for (idx, mock) in mocks.iter().enumerate() {
        if !options.include_disabled && !mock.enabled {
            continue;
        }
        entries.push(mock_to_har_entry(mock, idx, options)?);
    }

    let comment = if options.render_templates {
        "Exported mock definitions with rendered template responses.".to_string()
    } else {
        "Static snapshot of mock responses. Templates/dynamic features not preserved.".to_string()
    };

    Ok(Har {
        log: Spec::V1_2(v1_2::Log {
            creator: v1_2::Creator {
                name: crate::core::app_name().to_string(),
                version: env!("CARGO_PKG_VERSION").to_string(),
                comment: Some(format!(
                    "Exported from {} mock definitions",
                    crate::core::app_name()
                )),
            },
            browser: None,
            pages: None,
            entries,
            comment: Some(comment),
        }),
    })
}

/// Export recorded HTTP interactions directly to a high-fidelity HAR 1.2 archive.
pub fn export_recordings_to_har(interactions: &[RecordedInteraction]) -> Result<Har> {
    let entries: Vec<v1_2::Entries> = interactions.iter().map(recording_to_har_entry).collect();

    Ok(Har {
        log: Spec::V1_2(v1_2::Log {
            creator: v1_2::Creator {
                name: crate::core::app_name().to_string(),
                version: env!("CARGO_PKG_VERSION").to_string(),
                comment: Some(format!(
                    "Exported from {} recorded interactions",
                    crate::core::app_name()
                )),
            },
            browser: None,
            pages: None,
            entries,
            comment: Some("Exported from recorded HTTP interactions.".to_string()),
        }),
    })
}

/// Convert a single mock definition to a HAR 1.2 entry.
fn mock_to_har_entry(
    mock: &MockDefinition,
    _index: usize,
    options: &ExportHarOptions,
) -> Result<v1_2::Entries> {
    let method = mock
        .request
        .methods
        .first()
        .map_or_else(|| "GET".to_string(), std::string::ToString::to_string);

    let (full_url, path_only, query_pairs) = reconstruct_url_and_query(mock, &options.base_url);

    let query_string: Vec<v1_2::QueryString> = query_pairs
        .iter()
        .map(|(name, value)| v1_2::QueryString {
            name: name.clone(),
            value: value.clone(),
            comment: None,
        })
        .collect();

    let request_headers: Vec<v1_2::Headers> = mock
        .request
        .header_matchers
        .iter()
        .filter_map(|hm| match &hm.pattern {
            HeaderMatchPattern::Exact(value) => Some(v1_2::Headers {
                name: hm.name.as_str().to_string(),
                value: value.clone(),
                comment: None,
            }),
            HeaderMatchPattern::Regex(_)
            | HeaderMatchPattern::Present
            | HeaderMatchPattern::Absent => None,
        })
        .collect();

    let (post_data, request_body_size) =
        extract_request_post_data(mock.request.body_matcher.as_ref());

    // Resolve status, response headers, and body (rendering templates when requested).
    let mut status_code = mock.response.status.as_u16();
    let mut header_map = mock.response.headers.clone();

    let resolved_body = resolve_mock_body(
        mock,
        &method,
        &full_url,
        &path_only,
        &query_pairs,
        &request_headers,
        options.render_templates,
    )?;

    let body_payload = match resolved_body {
        ResolvedBody::Dynamic(dynamic) => {
            if let Some(status) = dynamic.status {
                status_code = status.as_u16();
            }
            if let Some(extra_headers) = dynamic.headers {
                header_map.extend(extra_headers);
            }
            BodyPayload::Bytes(dynamic.body.to_vec())
        }
        ResolvedBody::Bytes(bytes) => BodyPayload::Bytes(bytes),
        ResolvedBody::Placeholder(text) => BodyPayload::Placeholder(text),
    };

    let response_headers: Vec<v1_2::Headers> = header_map
        .iter()
        .map(|(name, value)| v1_2::Headers {
            name: name.clone(),
            value: value.clone(),
            comment: None,
        })
        .collect();

    let header_ct = find_content_type(&header_map);
    let (content, response_body_size) = build_har_content(body_payload, header_ct.as_deref());

    let delay_ms = mock
        .response
        .delay
        .as_ref()
        .map_or(0.0, |d| d.as_secs_f64() * 1000.0);

    Ok(v1_2::Entries {
        pageref: None,
        started_date_time: crate::rfc3339::with_utc_offset(jiff::Timestamp::now()),
        time: delay_ms,
        request: v1_2::Request {
            method,
            url: full_url,
            http_version: "HTTP/1.1".to_string(),
            cookies: vec![],
            headers: request_headers,
            query_string,
            post_data,
            headers_size: -1,
            body_size: request_body_size,
            comment: Some(format!("Mock ID: {}", mock.id)),
        },
        response: v1_2::Response {
            status: i64::from(status_code),
            status_text: status_code_to_text(status_code),
            http_version: "HTTP/1.1".to_string(),
            cookies: vec![],
            headers: response_headers,
            content,
            redirect_url: Some(String::new()),
            headers_size: -1,
            body_size: response_body_size,
            comment: Some(format!("Priority: {}", mock.priority)),
        },
        cache: v1_2::Cache {
            before_request: None,
            after_request: None,
        },
        timings: v1_2::Timings {
            blocked: None,
            dns: None,
            connect: None,
            send: 0.0,
            wait: delay_ms,
            receive: 0.0,
            ssl: None,
            comment: None,
        },
        server_ip_address: None,
        connection: None,
        comment: Some(format!("Mock: {} (enabled: {})", mock.id, mock.enabled)),
    })
}

/// Convert a [`RecordedInteraction`] into a HAR 1.2 entry with real MIME detection.
fn recording_to_har_entry(interaction: &RecordedInteraction) -> v1_2::Entries {
    let raw_uri = &interaction.request.uri;
    let base_uri = if has_scheme(raw_uri) {
        raw_uri.clone()
    } else if let Some(host) = find_header_in_slice(&interaction.request.headers, "host") {
        join_origin_and_path(&format!("https://{host}"), raw_uri)
    } else {
        raw_uri.clone()
    };

    let (url, query_pairs) = match &interaction.request.query {
        Some(q) if !q.is_empty() => {
            let full = if base_uri.contains('?') {
                format!("{base_uri}&{q}")
            } else {
                format!("{base_uri}?{q}")
            };
            let pairs = parse_query_pairs(full.split_once('?').map_or("", |(_, qs)| qs));
            (full, pairs)
        }
        _ => {
            let pairs = base_uri
                .split_once('?')
                .map_or_else(Vec::new, |(_, qs)| parse_query_pairs(qs));
            (base_uri, pairs)
        }
    };

    let request_headers: Vec<v1_2::Headers> = interaction
        .request
        .headers
        .iter()
        .map(|(name, value)| v1_2::Headers {
            name: name.clone(),
            value: value.clone(),
            comment: None,
        })
        .collect();

    let response_headers: Vec<v1_2::Headers> = interaction
        .response
        .headers
        .iter()
        .map(|(name, value)| v1_2::Headers {
            name: name.clone(),
            value: value.clone(),
            comment: None,
        })
        .collect();

    let query_string: Vec<v1_2::QueryString> = query_pairs
        .into_iter()
        .map(|(name, value)| v1_2::QueryString {
            name,
            value,
            comment: None,
        })
        .collect();

    let req_ct = find_header_in_slice(&interaction.request.headers, "content-type");
    let (post_data, request_body_size) = match &interaction.request.body {
        Some(body) => {
            let mime = req_ct.unwrap_or_else(|| sniff_mime_type(body.as_bytes()).to_string());
            let size = i64::try_from(body.len()).unwrap_or(i64::MAX);
            (
                Some(v1_2::PostData {
                    mime_type: mime,
                    params: None,
                    text: Some(body.clone()),
                    comment: None,
                }),
                size,
            )
        }
        None => (None, 0),
    };

    let resp_ct = find_header_in_slice(&interaction.response.headers, "content-type");
    let (content, response_body_size) = if interaction.response.body.starts_with("<binary data:") {
        let mime = resp_ct.unwrap_or_else(|| "application/octet-stream".to_string());
        (
            v1_2::Content {
                size: 0,
                compression: None,
                mime_type: Some(mime),
                text: Some(String::new()),
                encoding: Some("base64".to_string()),
                comment: Some(interaction.response.body.clone()),
            },
            0,
        )
    } else {
        build_har_content(
            BodyPayload::Bytes(interaction.response.body.as_bytes().to_vec()),
            resp_ct.as_deref(),
        )
    };

    let duration_ms = interaction.duration.as_secs_f64() * 1000.0;

    v1_2::Entries {
        pageref: None,
        started_date_time: crate::rfc3339::with_utc_offset(interaction.timestamp),
        time: duration_ms,
        request: v1_2::Request {
            method: interaction.request.method.clone(),
            url,
            http_version: "HTTP/1.1".to_string(),
            cookies: vec![],
            headers: request_headers,
            query_string,
            post_data,
            headers_size: -1,
            body_size: request_body_size,
            comment: Some(format!("Interaction ID: {}", interaction.id)),
        },
        response: v1_2::Response {
            status: i64::from(interaction.response.status),
            status_text: status_code_to_text(interaction.response.status),
            http_version: "HTTP/1.1".to_string(),
            cookies: vec![],
            headers: response_headers,
            content,
            redirect_url: Some(String::new()),
            headers_size: -1,
            body_size: response_body_size,
            comment: None,
        },
        cache: v1_2::Cache {
            before_request: None,
            after_request: None,
        },
        timings: v1_2::Timings {
            blocked: None,
            dns: None,
            connect: None,
            send: 0.0,
            wait: duration_ms,
            receive: 0.0,
            ssl: None,
            comment: None,
        },
        server_ip_address: None,
        connection: None,
        comment: Some(format!("Recorded interaction: {}", interaction.id)),
    }
}

enum ResolvedBody {
    Dynamic(DynamicResponse),
    Bytes(Vec<u8>),
    Placeholder(String),
}

enum BodyPayload {
    Bytes(Vec<u8>),
    Placeholder(String),
}

#[allow(clippy::too_many_arguments)]
fn resolve_mock_body(
    mock: &MockDefinition,
    method: &str,
    full_url: &str,
    path_only: &str,
    query_pairs: &[(String, String)],
    request_headers: &[v1_2::Headers],
    render_templates: bool,
) -> Result<ResolvedBody> {
    match &mock.response.body {
        BodySource::Inline(content) => Ok(ResolvedBody::Bytes(content.to_vec())),
        BodySource::FileCached(file) => Ok(ResolvedBody::Bytes(file.bytes.to_vec())),
        BodySource::Folder(folder) => Ok(ResolvedBody::Placeholder(format!(
            "<folder: {}>",
            folder.root.display()
        ))),
        BodySource::File(path) => Ok(ResolvedBody::Placeholder(format!(
            "<file: {}>",
            path.display()
        ))),
        BodySource::Template { source, hash } => {
            if !render_templates {
                return Ok(ResolvedBody::Placeholder(format!("<template: {source}>")));
            }
            let ctx = build_synthetic_request_context(
                mock,
                method,
                full_url,
                path_only,
                query_pairs,
                request_headers,
            );
            let rendered = crate::template::render_template_with_hash(
                source,
                *hash,
                &ctx,
                Some(mock.id.as_str()),
            )
            .map_err(|e| crate::mp_err!("Template rendering failed for mock '{}': {e}", mock.id))?;

            if mock.response.structured_response {
                Ok(ResolvedBody::Dynamic(
                    DynamicResponse::from_rendered_string(rendered),
                ))
            } else {
                Ok(ResolvedBody::Bytes(rendered.into_bytes()))
            }
        }
        BodySource::Handler { .. } | BodySource::ForeignHandler(_) => {
            Ok(ResolvedBody::Placeholder("<handler function>".to_string()))
        }
    }
}

fn build_synthetic_request_context(
    mock: &MockDefinition,
    method: &str,
    full_url: &str,
    path_only: &str,
    query_pairs: &[(String, String)],
    request_headers: &[v1_2::Headers],
) -> RequestContext {
    let mut query = FxHashMap::default();
    for (k, v) in query_pairs {
        query.insert(k.clone(), v.clone());
    }

    let mut headers = FxHashMap::default();
    for h in request_headers {
        headers.insert(h.name.clone(), h.value.clone());
    }

    // Seed named regex capture groups with a deterministic placeholder so
    // templates referencing `captures.<name>` can still render cleanly.
    let mut captures = FxHashMap::default();
    for pattern in &mock.request.url_patterns {
        if let UrlPattern::Regex(re) | UrlPattern::HrefRegex(re) = pattern {
            for name in re.names() {
                captures
                    .entry(name.to_string())
                    .or_insert_with(|| "sample".to_string());
            }
        }
    }

    let (body, body_json) = match &mock.request.body_matcher {
        Some(BodyMatcher::JsonEquals(val)) => (serde_json::to_string(val).ok(), Some(val.clone())),
        _ => (None, None),
    };

    RequestContext {
        method: method.to_string(),
        uri: full_url.to_string(),
        path: path_only.to_string(),
        query,
        captures,
        headers,
        body,
        body_bytes: None,
        body_json,
        vars: mock.vars.clone(),
    }
}

/// Reconstruct the full URL (`scheme://host/path?query`), path-only string, and
/// decoded query pairs from a mock's `HostMatcher`, `UrlPattern`, and `QueryMatcher::Exact`.
fn reconstruct_url_and_query(
    mock: &MockDefinition,
    base_url: &str,
) -> (String, String, Vec<(String, String)>) {
    let raw_pattern = mock
        .request
        .url_patterns
        .iter()
        .find_map(|p| match p {
            UrlPattern::Exact(url) | UrlPattern::Prefix(url) => Some(url.clone()),
            _ => None,
        })
        .or_else(|| {
            mock.request.url_patterns.first().map(|p| match p {
                UrlPattern::Exact(s) | UrlPattern::Prefix(s) | UrlPattern::Suffix(s) => s.clone(),
                UrlPattern::Regex(r) | UrlPattern::HrefRegex(r) => format!("/{}/", r.as_str()),
                UrlPattern::Glob(_) => "/mock".to_string(),
            })
        })
        .unwrap_or_else(|| "/mock".to_string());

    let with_origin = if has_scheme(&raw_pattern) {
        raw_pattern
    } else {
        let origin = mock
            .request
            .host
            .as_ref()
            .and_then(host_matcher_to_origin)
            .unwrap_or_else(|| normalize_base_url(base_url));
        join_origin_and_path(&origin, &raw_pattern)
    };

    let (before_query, existing_query) = match with_origin.split_once('?') {
        Some((base, qs)) => (base.to_string(), Some(qs.to_string())),
        None => (with_origin, None),
    };

    let path_only = url::Url::parse(&before_query)
        .map_or_else(|_| before_query.clone(), |u| u.path().to_string());

    let mut query_pairs = existing_query
        .as_deref()
        .map_or_else(Vec::new, parse_query_pairs);
    let mut seen_keys: FxHashSet<String> = query_pairs.iter().map(|(k, _)| k.clone()).collect();

    let mut extra_encoded = Vec::new();
    for qm in &mock.request.query_matchers {
        if let QueryMatchPattern::Exact(val) = &qm.pattern
            && seen_keys.insert(qm.name.clone())
        {
            query_pairs.push((qm.name.clone(), val.clone()));
            extra_encoded.push(format!(
                "{}={}",
                urlencoding::encode(&qm.name),
                urlencoding::encode(val)
            ));
        }
    }

    let full_url = match (existing_query.as_deref(), extra_encoded.is_empty()) {
        (Some(existing), true) if !existing.is_empty() => format!("{before_query}?{existing}"),
        (Some(existing), false) if !existing.is_empty() => {
            format!("{before_query}?{existing}&{}", extra_encoded.join("&"))
        }
        (_, false) => format!("{before_query}?{}", extra_encoded.join("&")),
        _ => before_query,
    };

    (full_url, path_only, query_pairs)
}

fn host_matcher_to_origin(host: &HostMatcher) -> Option<String> {
    match host {
        HostMatcher::Exact(h) => Some(format!("https://{h}")),
        HostMatcher::ExactOrigin { scheme, authority } => {
            let scheme_str = scheme.as_deref().unwrap_or("https");
            Some(format!("{scheme_str}://{authority}"))
        }
        HostMatcher::AnyOf(list) => list.iter().find_map(host_matcher_to_origin),
        HostMatcher::Wildcard { suffix } => Some(format!("https://sub{suffix}")),
        HostMatcher::Regex(_) => None,
    }
}

fn normalize_base_url(base_url: &str) -> String {
    let trimmed = base_url.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        DEFAULT_EXPORT_BASE_URL.to_string()
    } else if has_scheme(trimmed) {
        trimmed.to_string()
    } else {
        format!("https://{trimmed}")
    }
}

fn has_scheme(url: &str) -> bool {
    url.starts_with("http://")
        || url.starts_with("https://")
        || url.starts_with("ws://")
        || url.starts_with("wss://")
}

fn join_origin_and_path(origin: &str, path: &str) -> String {
    let origin = origin.trim_end_matches('/');
    if path.starts_with('/') {
        format!("{origin}{path}")
    } else {
        format!("{origin}/{path}")
    }
}

fn parse_query_pairs(raw_query: &str) -> Vec<(String, String)> {
    raw_query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (raw_k, raw_v) = pair.split_once('=').unwrap_or((pair, ""));
            let k = urlencoding::decode(raw_k)
                .map_or_else(|_| raw_k.to_string(), std::borrow::Cow::into_owned);
            let v = urlencoding::decode(raw_v)
                .map_or_else(|_| raw_v.to_string(), std::borrow::Cow::into_owned);
            (k, v)
        })
        .collect()
}

fn extract_request_post_data(matcher: Option<&BodyMatcher>) -> (Option<v1_2::PostData>, i64) {
    match matcher {
        Some(BodyMatcher::JsonEquals(value)) => {
            if let Ok(text) = serde_json::to_string(value) {
                let size = i64::try_from(text.len()).unwrap_or(i64::MAX);
                return (
                    Some(v1_2::PostData {
                        mime_type: "application/json".to_string(),
                        params: None,
                        text: Some(text),
                        comment: None,
                    }),
                    size,
                );
            }
            (None, 0)
        }
        _ => (None, 0),
    }
}

fn find_content_type(headers: &FxHashMap<String, String>) -> Option<String> {
    headers.iter().find_map(|(name, value)| {
        if name.eq_ignore_ascii_case("content-type") {
            let trimmed = value.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        } else {
            None
        }
    })
}

fn find_header_in_slice(headers: &[(String, String)], target: &str) -> Option<String> {
    headers.iter().find_map(|(name, value)| {
        if name.eq_ignore_ascii_case(target) {
            let trimmed = value.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        } else {
            None
        }
    })
}

/// Build HAR 1.2 `Content` with accurate `mimeType`, byte size, and base64 encoding
/// for binary payloads.
fn build_har_content(
    payload: BodyPayload,
    header_content_type: Option<&str>,
) -> (v1_2::Content, i64) {
    match payload {
        BodyPayload::Placeholder(text) => {
            let size = i64::try_from(text.len()).unwrap_or(i64::MAX);
            let mime = header_content_type.map_or_else(|| "text/plain".to_string(), str::to_string);
            (
                v1_2::Content {
                    size,
                    compression: None,
                    mime_type: Some(mime),
                    text: Some(text),
                    encoding: None,
                    comment: None,
                },
                size,
            )
        }
        BodyPayload::Bytes(bytes) => {
            let size = i64::try_from(bytes.len()).unwrap_or(i64::MAX);
            let mime = header_content_type
                .map_or_else(|| sniff_mime_type(&bytes).to_string(), str::to_string);

            if is_binary_payload(&bytes, &mime) {
                let encoded = base64::engine::general_purpose::STANDARD.encode(&bytes);
                (
                    v1_2::Content {
                        size,
                        compression: None,
                        mime_type: Some(mime),
                        text: Some(encoded),
                        encoding: Some("base64".to_string()),
                        comment: None,
                    },
                    size,
                )
            } else {
                let text = String::from_utf8(bytes).unwrap_or_else(|err| {
                    base64::engine::general_purpose::STANDARD.encode(err.into_bytes())
                });
                (
                    v1_2::Content {
                        size,
                        compression: None,
                        mime_type: Some(mime),
                        text: Some(text),
                        encoding: None,
                        comment: None,
                    },
                    size,
                )
            }
        }
    }
}

/// Sniff a reasonable MIME type from raw payload bytes when no `Content-Type` header is set.
fn sniff_mime_type(bytes: &[u8]) -> &'static str {
    if bytes.is_empty() {
        return "application/octet-stream";
    }
    // Binary magic headers
    if bytes.starts_with(&[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]) {
        return "image/png";
    }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return "image/jpeg";
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return "image/gif";
    }
    if bytes.len() >= 12
        && bytes.starts_with(b"RIFF")
        && bytes.get(8..12) == Some(b"WEBP".as_slice())
    {
        return "image/webp";
    }
    if bytes.starts_with(b"%PDF-") {
        return "application/pdf";
    }
    if bytes.starts_with(&[0x50, 0x4B, 0x03, 0x04]) {
        return "application/zip";
    }
    if bytes.starts_with(&[0x1F, 0x8B]) {
        return "application/gzip";
    }

    if let Ok(text) = std::str::from_utf8(bytes) {
        if bytes.contains(&0) {
            return "application/octet-stream";
        }
        let trimmed = text.trim_start();
        if (trimmed.starts_with('{') || trimmed.starts_with('['))
            && serde_json::from_str::<serde_json::Value>(trimmed).is_ok()
        {
            return "application/json";
        }
        let lower_prefix: String = trimmed
            .chars()
            .take(32)
            .collect::<String>()
            .to_ascii_lowercase();
        if lower_prefix.starts_with("<!doctype html") || lower_prefix.starts_with("<html") {
            return "text/html";
        }
        if lower_prefix.starts_with("<svg") {
            return "image/svg+xml";
        }
        if lower_prefix.starts_with("<?xml") {
            return "application/xml";
        }
        return "text/plain";
    }

    "application/octet-stream"
}

fn is_binary_payload(bytes: &[u8], mime_type: &str) -> bool {
    if bytes.is_empty() {
        return false;
    }
    if std::str::from_utf8(bytes).is_err() || bytes.contains(&0) {
        return true;
    }
    let media_type = mime_type
        .split(';')
        .next()
        .unwrap_or(mime_type)
        .trim()
        .to_ascii_lowercase();

    (media_type.starts_with("image/") && media_type != "image/svg+xml")
        || media_type.starts_with("audio/")
        || media_type.starts_with("video/")
        || media_type.starts_with("font/")
        || matches!(
            media_type.as_str(),
            "application/octet-stream"
                | "application/pdf"
                | "application/zip"
                | "application/gzip"
                | "application/wasm"
                | "application/protobuf"
        )
}

/// Convert HTTP status code to status text.
fn status_code_to_text(code: u16) -> String {
    match code {
        200 => "OK",
        201 => "Created",
        202 => "Accepted",
        204 => "No Content",
        301 => "Moved Permanently",
        302 => "Found",
        304 => "Not Modified",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        422 => "Unprocessable Entity",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => "Unknown",
    }
    .to_string()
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
    use crate::config::{HarLoadOptions, HarLoader, ResponseConfig, UrlMatchingMode, parse_har};
    use crate::recorder::{RecordedInteraction, RecordedRequest, RecordedResponse};
    use crate::types::{HeaderMatcher, QueryMatcher, RequestMatcher, ResponseGenerator};
    use http::{Method, StatusCode, header::HeaderName};
    use smallvec::smallvec;
    use std::time::Duration;

    fn make_mock(
        id: &str,
        method: Method,
        host: Option<HostMatcher>,
        path: &str,
        response: ResponseGenerator,
    ) -> MockDefinition {
        MockDefinition {
            id: id.into(),
            priority: 100,
            enabled: true,
            once: false,
            times: None,
            chaos: None,
            scope: None,
            source_file: None,
            request_transforms: None,
            request: RequestMatcher {
                methods: smallvec![method],
                host,
                url_patterns: smallvec![UrlPattern::exact(path)],
                header_matchers: smallvec![],
                query_matchers: smallvec![],
                body_matcher: None,
                graphql_matcher: None,
                mcp_matcher: None,
                ai_matcher: None,
            },
            response,
            vars: None,
            streaming: None,
        }
    }

    #[tokio::test]
    async fn round_trip_export_with_hosts_query_headers_binary_png_and_template() {
        // Minimal valid 1x1 PNG header + IHDR bytes (non-UTF-8 binary payload)
        let png_bytes: Vec<u8> = vec![
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48,
            0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0xFF, 0xFE, 0xAA, 0xBB,
        ];

        // 1. Mock with HostMatcher, QueryMatcher::Exact, HeaderMatcher::Exact, and JSON response
        let mut users_mock = make_mock(
            "users-list",
            Method::GET,
            Some(HostMatcher::exact("api.acme.dev")),
            "/v1/users",
            ResponseGenerator::new(
                StatusCode::OK,
                BodySource::inline(r#"{"users":[{"id":1,"name":"Ada"}]}"#),
            )
            .with_header("content-type", "application/json")
            .with_header("x-service", "users-v1"),
        );
        users_mock
            .request
            .query_matchers
            .push(QueryMatcher::exact("role", "admin"));
        users_mock
            .request
            .query_matchers
            .push(QueryMatcher::exact("page", "2"));
        users_mock
            .request
            .header_matchers
            .push(HeaderMatcher::exact(
                HeaderName::from_static("x-client-id"),
                "web-app",
            ));

        // 2. Mock with binary PNG payload (no content-type header -> must sniff image/png + base64)
        let png_mock = make_mock(
            "logo-png",
            Method::GET,
            Some(HostMatcher::exact("cdn.acme.dev")),
            "/assets/logo.png",
            ResponseGenerator::new(
                StatusCode::OK,
                BodySource::Inline(bytes::Bytes::from(png_bytes.clone())),
            )
            .with_header("x-asset", "logo"),
        );

        // 3. Mock with Tera template body + vars, rendered when render_templates: true
        let mut template_mock = make_mock(
            "greeting-template",
            Method::POST,
            Some(HostMatcher::exact_origin(
                Some("http"),
                "render.acme.dev:8080",
            )),
            "/v1/greet",
            ResponseGenerator::new(
                StatusCode::CREATED,
                BodySource::template(
                    r#"{"greeting":"hello {{ vars.who }}","method":"{{ method }}"}"#,
                ),
            )
            .with_header("content-type", "application/json"),
        );
        let mut vars = serde_json::Map::new();
        vars.insert("who".to_string(), serde_json::json!("world"));
        template_mock.vars = Some(vars);

        // 4. Disabled mock that should be excluded when include_disabled: false
        let mut disabled_mock = make_mock(
            "disabled-route",
            Method::DELETE,
            None,
            "/v1/legacy",
            ResponseGenerator::new(StatusCode::NO_CONTENT, BodySource::inline("")),
        );
        disabled_mock.enabled = false;

        let mocks = vec![
            Arc::new(users_mock),
            Arc::new(png_mock),
            Arc::new(template_mock),
            Arc::new(disabled_mock),
        ];

        let options = ExportHarOptions {
            base_url: "https://fallback.acme.dev".to_string(),
            render_templates: true,
            include_disabled: false,
        };

        let har = export_mocks_to_har_with_options(&mocks, &options).expect("export HAR");
        let serialized = serde_json::to_string_pretty(&har).expect("serialize HAR JSON");

        // Verify raw HAR fidelity first
        let reparsed = parse_har(&serialized).expect("reparse HAR JSON");
        let entries = match &reparsed.log {
            Spec::V1_2(log) => &log.entries,
            Spec::V1_3(_) => panic!("expected HAR 1.2"),
        };
        assert_eq!(entries.len(), 3, "disabled mock must be excluded");

        // Entry 0: users mock
        assert_eq!(entries[0].request.method, "GET");
        assert_eq!(
            entries[0].request.url,
            "https://api.acme.dev/v1/users?role=admin&page=2"
        );
        assert_eq!(entries[0].request.query_string.len(), 2);
        assert_eq!(entries[0].request.query_string[0].name, "role");
        assert_eq!(entries[0].request.query_string[0].value, "admin");
        assert_eq!(entries[0].request.headers.len(), 1);
        assert_eq!(entries[0].request.headers[0].name, "x-client-id");
        assert_eq!(entries[0].request.headers[0].value, "web-app");
        assert_eq!(
            entries[0].response.content.mime_type.as_deref(),
            Some("application/json")
        );

        // Entry 1: binary PNG mock
        assert_eq!(
            entries[1].response.content.mime_type.as_deref(),
            Some("image/png")
        );
        assert_eq!(
            entries[1].response.content.encoding.as_deref(),
            Some("base64")
        );
        assert_eq!(
            entries[1].response.content.size,
            i64::try_from(png_bytes.len()).unwrap()
        );

        // Entry 2: rendered template mock
        assert_eq!(entries[2].request.method, "POST");
        assert_eq!(
            entries[2].request.url,
            "http://render.acme.dev:8080/v1/greet"
        );
        assert_eq!(entries[2].response.status, 201);
        assert_eq!(
            entries[2].response.content.mime_type.as_deref(),
            Some("application/json")
        );

        // Reload serialized HAR JSON with HarLoader and verify round-trip fidelity
        let loader = HarLoader::with_options(HarLoadOptions {
            url_matching: Some(UrlMatchingMode::HostScoped),
            exclude_static_assets: false,
            strip_browser_headers: false,
            strip_infrastructure_headers: false,
            strip_sensitive_headers: false,
            ..HarLoadOptions::default()
        });
        let reloaded = loader
            .load_from_str(&serialized)
            .await
            .expect("HarLoader should reload exported HAR");
        assert_eq!(reloaded.len(), 3);

        // Reloaded 0: method, host, path + query, response headers
        let m0 = reloaded[0].match_config.as_ref().expect("match_config");
        assert_eq!(m0.methods, vec!["GET"]);
        assert_eq!(m0.host.as_deref(), Some("api.acme.dev"));
        assert_eq!(m0.urls, vec!["exact:/v1/users?role=admin&page=2"]);
        match reloaded[0]
            .response_config
            .as_ref()
            .expect("response_config")
        {
            ResponseConfig::Structured { headers, body, .. } => {
                assert_eq!(
                    headers.get("x-service").map(String::as_str),
                    Some("users-v1")
                );
                assert_eq!(
                    headers.get("content-type").map(String::as_str),
                    Some("application/json")
                );
                let parsed: serde_json::Value =
                    serde_json::from_str(body.as_deref().unwrap()).expect("valid JSON");
                assert_eq!(parsed["users"][0]["name"], "Ada");
            }
            other => panic!("expected Structured response, got {other:?}"),
        }

        // Reloaded 1: binary PNG decoded bytes match original byte-for-byte
        let m1 = reloaded[1].match_config.as_ref().expect("match_config");
        assert_eq!(m1.host.as_deref(), Some("cdn.acme.dev"));
        assert_eq!(m1.urls, vec!["exact:/assets/logo.png"]);
        match reloaded[1]
            .response_config
            .as_ref()
            .expect("response_config")
        {
            ResponseConfig::Structured { headers, file, .. } => {
                assert_eq!(headers.get("x-asset").map(String::as_str), Some("logo"));
                // As a file and not as text, or a client would be given the base64.
                let content = file.as_deref().and_then(|file| file.split_once(";base64,"));
                let decoded = base64::engine::general_purpose::STANDARD
                    .decode(content.unwrap().1)
                    .expect("decode base64 PNG");
                assert_eq!(decoded, png_bytes);
            }
            other => panic!("expected Structured response, got {other:?}"),
        }

        // Reloaded 2: rendered Tera template JSON intact
        let m2 = reloaded[2].match_config.as_ref().expect("match_config");
        assert_eq!(m2.methods, vec!["POST"]);
        assert_eq!(m2.host.as_deref(), Some("render.acme.dev:8080"));
        assert_eq!(m2.urls, vec!["exact:/v1/greet"]);
        match reloaded[2]
            .response_config
            .as_ref()
            .expect("response_config")
        {
            ResponseConfig::Structured { status, body, .. } => {
                assert_eq!(*status, Some(201));
                let rendered_json: serde_json::Value =
                    serde_json::from_str(body.as_deref().unwrap()).expect("rendered JSON");
                assert_eq!(rendered_json["greeting"], "hello world");
                assert_eq!(rendered_json["method"], "POST");
            }
            other => panic!("expected Structured response, got {other:?}"),
        }
    }

    #[test]
    fn export_recordings_to_har_preserves_metadata_headers_and_mime_types() {
        let interaction = RecordedInteraction {
            id: "rec-1".to_string(),
            timestamp: "2026-01-15T10:30:00Z".parse().expect("timestamp"),
            request: RecordedRequest {
                origin: None,
                base64: false,
                method: "POST".to_string(),
                uri: "/v1/orders".to_string(),
                query: Some("dry_run=true".to_string()),
                headers: vec![
                    ("Host".to_string(), "shop.example.com".to_string()),
                    ("Content-Type".to_string(), "application/json".to_string()),
                ],
                body: Some(r#"{"sku":"abc"}"#.to_string()),
            },
            response: RecordedResponse {
                base64: false,
                status: 201,
                headers: vec![("X-Order-Id".to_string(), "ord_123".to_string())],
                body: r#"{"id":"ord_123","status":"created"}"#.to_string(),
            },
            duration: Duration::from_millis(42),
            sse_events: None,
        };

        let har = export_recordings_to_har(&[interaction]).expect("export recordings");
        let entries = match &har.log {
            Spec::V1_2(log) => &log.entries,
            Spec::V1_3(_) => panic!("expected HAR 1.2"),
        };
        assert_eq!(entries.len(), 1);
        let e = &entries[0];
        assert_eq!(e.request.method, "POST");
        assert_eq!(
            e.request.url,
            "https://shop.example.com/v1/orders?dry_run=true"
        );
        assert_eq!(e.request.query_string.len(), 1);
        assert_eq!(e.request.query_string[0].name, "dry_run");
        assert_eq!(e.request.query_string[0].value, "true");
        assert_eq!(
            e.request.post_data.as_ref().map(|p| p.mime_type.as_str()),
            Some("application/json")
        );
        assert_eq!(e.response.status, 201);
        assert_eq!(
            e.response.content.mime_type.as_deref(),
            Some("application/json")
        );
        assert!((e.time - 42.0).abs() < f64::EPSILON);
    }

    #[test]
    fn sniff_mime_type_identifies_common_formats() {
        assert_eq!(sniff_mime_type(br#"{"ok":true}"#), "application/json");
        assert_eq!(
            sniff_mime_type(b"<!DOCTYPE html><html></html>"),
            "text/html"
        );
        assert_eq!(sniff_mime_type(b"<svg xmlns='x'></svg>"), "image/svg+xml");
        assert_eq!(sniff_mime_type(b"%PDF-1.7\n"), "application/pdf");
        assert_eq!(sniff_mime_type(&[0xFF, 0xD8, 0xFF, 0xE0]), "image/jpeg");
        assert_eq!(sniff_mime_type(b"plain hello"), "text/plain");
    }
}
