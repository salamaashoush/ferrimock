//! Offline & proxy formal runtime verification over recorded HAR / MCP / AI traces.
//!
//! Implements zero-allocation Parametric Past-Time FO-LTL / Metric Temporal Logic
//! (MTL) runtime verification over HAR 1.2/1.3 traces, plus six automatic built-in
//! trace monitors (`V060..V065`) and a declarative [`InvariantConfig`] trace compiler.

use std::collections::BTreeMap;
use std::str::FromStr;
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use ferrimock::config::invariants::{InvariantConfig, InvariantScope, InvariantSeverity};
use ferrimock::core::machine::{Machine, Machines, Move};
use ferrimock::core::world::Binding;
use ferrimock::core::world::model::ValueSpec;
use ferrimock::engine::MockRegistry;
use ferrimock::mcp::protocol::id_to_key;
use ferrimock::spec::infer::openapi::document::{Operation, OperationTable, Segment};
use ferrimock::spec::validate::ContractValidator;
use ferrimock::streaming::SseFrameParser;
use ferrimock::types::RequestContext;
use http::{Method, StatusCode};
use regex::Regex;
use rustc_hash::{FxHashMap, FxHashSet};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::ai_oracle::{AiStreamProtocol, check_sse_stream};
use crate::report::CheckReport;
use crate::verdict::{
    CheckCategory, CheckConfig, CheckFinding, ConcreteRequest, Counterexample, DiagnosticSeverity,
    FindingVerdict, TraceStep,
};

/// Normalized wire protocol detected on a [`TraceEvent`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TraceProtocol {
    Http,
    Graphql,
    Mcp,
    OpenAiChat,
    OpenAiResponses,
    Anthropic,
    Gemini,
}

impl TraceProtocol {
    /// Convert to [`AiStreamProtocol`] when this event is an LLM protocol.
    #[must_use]
    pub const fn as_ai_protocol(self) -> Option<AiStreamProtocol> {
        match self {
            Self::OpenAiChat => Some(AiStreamProtocol::OpenAiChat),
            Self::OpenAiResponses => Some(AiStreamProtocol::OpenAiResponses),
            Self::Anthropic => Some(AiStreamProtocol::Anthropic),
            Self::Gemini => Some(AiStreamProtocol::Gemini),
            Self::Http | Self::Graphql | Self::Mcp => None,
        }
    }
}

/// Normalized single HTTP/MCP/AI trace event extracted from a HAR recording.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TraceEvent {
    pub index: usize,
    pub timestamp_ms: u64,
    pub origin: String,
    pub method: String,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    pub status: u16,
    pub protocol: TraceProtocol,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_method: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    pub req_headers: Vec<(String, String)>,
    pub resp_headers: Vec<(String, String)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub req_body: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resp_body: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub req_json: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resp_json: Option<Value>,
}

impl TraceEvent {
    fn to_concrete_request(&self) -> ConcreteRequest {
        let full_path = match &self.query {
            Some(q) if !q.is_empty() => format!("{}?{q}", self.path),
            _ => self.path.clone(),
        };
        let url = if self.origin.is_empty() {
            full_path
        } else {
            format!("{}{full_path}", self.origin.trim_end_matches('/'))
        };
        ConcreteRequest {
            method: self.method.clone(),
            url,
            host: None,
            headers: self.req_headers.clone(),
            body: self.req_body.clone(),
        }
    }

    fn resp_header(&self, name: &str) -> Option<&str> {
        self.resp_headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

// ============================================================================
// HAR 1.2 / 1.3 Normalizer (`parse_har_trace`)
// ============================================================================

/// Parse a HAR 1.2 (or 1.3) JSON recording into chronologically ordered
/// [`TraceEvent`]s normalized across HTTP, GraphQL, MCP, and AI protocols.
pub fn parse_har_trace(har_json: &str) -> ferrimock::Result<Vec<TraceEvent>> {
    let har_doc = ferrimock::config::parse_har(har_json)?;
    let mut raw_events: Vec<(usize, TraceEvent)> = Vec::new();

    match har_doc.log {
        har::Spec::V1_2(log) => {
            for (orig_idx, entry) in log.entries.into_iter().enumerate() {
                let ev = normalize_v12_entry(orig_idx, entry);
                raw_events.push((orig_idx, ev));
            }
        }
        har::Spec::V1_3(log) => {
            for (orig_idx, entry) in log.entries.into_iter().enumerate() {
                let ev = normalize_v13_entry(orig_idx, entry);
                raw_events.push((orig_idx, ev));
            }
        }
    }

    raw_events.sort_by_key(|(orig_idx, ev)| (ev.timestamp_ms, *orig_idx));
    let events = raw_events
        .into_iter()
        .enumerate()
        .map(|(sorted_idx, (_, mut ev))| {
            ev.index = sorted_idx;
            ev
        })
        .collect();
    Ok(events)
}

fn normalize_v12_entry(orig_idx: usize, entry: har::v1_2::Entries) -> TraceEvent {
    let timestamp_ms = parse_har_timestamp_ms(&entry.started_date_time, orig_idx);
    let req_headers: Vec<(String, String)> = entry
        .request
        .headers
        .into_iter()
        .map(|h| (h.name, h.value))
        .collect();
    let mut resp_headers: Vec<(String, String)> = entry
        .response
        .headers
        .into_iter()
        .map(|h| (h.name, h.value))
        .collect();
    if let Some(mime) = entry.response.content.mime_type
        && !mime.is_empty()
        && !resp_headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("content-type"))
    {
        resp_headers.push(("content-type".to_string(), mime));
    }

    let req_body = entry.request.post_data.and_then(|pd| pd.text);
    let resp_body = entry.response.content.text;
    let status = u16::try_from(entry.response.status.clamp(0, 999)).unwrap_or(0);

    build_trace_event(
        orig_idx,
        timestamp_ms,
        &entry.request.method,
        &entry.request.url,
        status,
        req_headers,
        resp_headers,
        req_body,
        resp_body,
    )
}

fn normalize_v13_entry(orig_idx: usize, entry: har::v1_3::Entries) -> TraceEvent {
    let timestamp_ms = parse_har_timestamp_ms(&entry.started_date_time, orig_idx);
    let req_headers: Vec<(String, String)> = entry
        .request
        .headers
        .into_iter()
        .map(|h| (h.name, h.value))
        .collect();
    let mut resp_headers: Vec<(String, String)> = entry
        .response
        .headers
        .into_iter()
        .map(|h| (h.name, h.value))
        .collect();
    if let Some(mime) = entry.response.content.mime_type
        && !mime.is_empty()
        && !resp_headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("content-type"))
    {
        resp_headers.push(("content-type".to_string(), mime));
    }

    let req_body = entry.request.post_data.and_then(|pd| pd.text);
    let resp_body = entry.response.content.text;
    let status = u16::try_from(entry.response.status.clamp(0, 999)).unwrap_or(0);

    build_trace_event(
        orig_idx,
        timestamp_ms,
        &entry.request.method,
        &entry.request.url,
        status,
        req_headers,
        resp_headers,
        req_body,
        resp_body,
    )
}

fn build_trace_event(
    index: usize,
    timestamp_ms: u64,
    method: &str,
    raw_url: &str,
    status: u16,
    req_headers: Vec<(String, String)>,
    resp_headers: Vec<(String, String)>,
    req_body: Option<String>,
    resp_body: Option<String>,
) -> TraceEvent {
    let (origin, path, query) = split_url(raw_url);
    let req_json = req_body
        .as_deref()
        .and_then(|s| serde_json::from_str::<Value>(s.trim()).ok());
    let resp_json = resp_body
        .as_deref()
        .and_then(|s| serde_json::from_str::<Value>(s.trim()).ok());

    let protocol = detect_protocol(
        &path,
        &req_headers,
        &resp_headers,
        req_json.as_ref(),
        resp_body.as_deref(),
        resp_json.as_ref(),
    );

    let mcp_method = if protocol == TraceProtocol::Mcp {
        req_json
            .as_ref()
            .and_then(|v| v.get("method"))
            .and_then(Value::as_str)
            .map(str::to_string)
    } else {
        None
    };

    let tool_name = if mcp_method.as_deref() == Some("tools/call") {
        req_json
            .as_ref()
            .and_then(|v| v.get("params"))
            .and_then(|p| p.get("name"))
            .and_then(Value::as_str)
            .map(str::to_string)
    } else {
        None
    };

    let session_id = req_headers
        .iter()
        .chain(resp_headers.iter())
        .find(|(k, _)| {
            k.eq_ignore_ascii_case("mcp-session-id") || k.eq_ignore_ascii_case("x-session-id")
        })
        .map(|(_, v)| v.trim().to_string())
        .filter(|s| !s.is_empty());

    TraceEvent {
        index,
        timestamp_ms,
        origin,
        method: method.to_ascii_uppercase(),
        path,
        query,
        status,
        protocol,
        mcp_method,
        tool_name,
        session_id,
        req_headers,
        resp_headers,
        req_body,
        resp_body,
        req_json,
        resp_json,
    }
}

fn parse_har_timestamp_ms(raw: &str, fallback_idx: usize) -> u64 {
    if let Ok(ts) = jiff::Timestamp::from_str(raw.trim()) {
        let ms = ts.as_millisecond();
        if ms >= 0 {
            return u64::try_from(ms).unwrap_or(0);
        }
    }
    u64::try_from(fallback_idx)
        .unwrap_or(0)
        .saturating_mul(1_000)
}

fn split_url(raw: &str) -> (String, String, Option<String>) {
    if let Ok(parsed) = url::Url::parse(raw) {
        let origin = parsed.origin().ascii_serialization();
        let origin_clean = if origin == "null" {
            parsed.host_str().unwrap_or("").to_string()
        } else {
            origin
        };
        let path = parsed.path().to_string();
        let query = parsed.query().map(str::to_string);
        return (origin_clean, path, query);
    }

    let (before_q, query) = match raw.split_once('?') {
        Some((p, q)) => (p, Some(q.to_string())),
        None => (raw, None),
    };
    let path = if before_q.is_empty() {
        "/".to_string()
    } else {
        before_q.to_string()
    };
    (String::new(), path, query)
}

fn detect_protocol(
    path: &str,
    req_headers: &[(String, String)],
    resp_headers: &[(String, String)],
    req_json: Option<&Value>,
    resp_body: Option<&str>,
    resp_json: Option<&Value>,
) -> TraceProtocol {
    let lower_path = path.to_ascii_lowercase();
    let resp_text = resp_body.unwrap_or("");

    // 1. LLM / AI streaming & REST protocols
    if lower_path.contains("/responses")
        || resp_text.contains("event: response.created")
        || resp_text.contains("\"type\":\"response.created\"")
        || resp_text.contains("\"type\": \"response.created\"")
    {
        return TraceProtocol::OpenAiResponses;
    }
    if lower_path.contains("/chat/completions") || resp_text.contains("\"chat.completion.chunk\"") {
        return TraceProtocol::OpenAiChat;
    }
    if lower_path.contains("/v1/messages")
        || resp_headers
            .iter()
            .any(|(k, _)| k.to_ascii_lowercase().starts_with("anthropic-"))
        || resp_text.contains("event: message_start")
    {
        return TraceProtocol::Anthropic;
    }
    if lower_path.contains("generatecontent")
        || lower_path.contains("streamgeneratecontent")
        || (resp_text.contains("\"candidates\"") && resp_text.contains("\"modelVersion\""))
        || resp_json
            .is_some_and(|v| v.get("candidates").is_some() && v.get("modelVersion").is_some())
    {
        return TraceProtocol::Gemini;
    }

    // 2. MCP JSON-RPC 2.0
    let is_jsonrpc = req_json
        .and_then(|v| v.get("jsonrpc"))
        .and_then(Value::as_str)
        == Some("2.0");
    let has_mcp_header = req_headers.iter().chain(resp_headers.iter()).any(|(k, _)| {
        k.eq_ignore_ascii_case("mcp-session-id") || k.eq_ignore_ascii_case("mcp-protocol-version")
    });
    let req_method = req_json
        .and_then(|v| v.get("method"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let looks_like_mcp_method = matches!(req_method, "initialize" | "ping")
        || req_method.starts_with("tools/")
        || req_method.starts_with("resources/")
        || req_method.starts_with("prompts/")
        || req_method.starts_with("notifications/")
        || req_method.starts_with("elicitation/")
        || req_method.starts_with("sampling/")
        || req_method.starts_with("tasks/");

    if (is_jsonrpc && (has_mcp_header || lower_path.contains("/mcp") || looks_like_mcp_method))
        || (has_mcp_header && lower_path.contains("/mcp"))
    {
        return TraceProtocol::Mcp;
    }

    // 3. GraphQL
    if req_json.is_some_and(|v| v.get("query").and_then(Value::as_str).is_some())
        && (lower_path.contains("graphql")
            || req_json.is_some_and(|v| v.get("operationName").is_some()))
    {
        return TraceProtocol::Graphql;
    }

    TraceProtocol::Http
}

// ============================================================================
// Public Entry Point: `check_har_trace`
// ============================================================================

/// Run offline formal runtime verification over a HAR 1.2/1.3 trace, combining
/// automatic built-in monitors (`V060..V065`) and declarative [`InvariantConfig`]
/// MTL/FO-LTL rules.
#[must_use]
pub fn check_har_trace(
    har_json: &str,
    registry: &MockRegistry,
    openapi_tables: &[Arc<OperationTable>],
    extra_invariants: &[InvariantConfig],
    config: &CheckConfig,
) -> CheckReport {
    let start = Instant::now();
    let mut findings: Vec<CheckFinding> = Vec::new();
    let mut proved_count = 0usize;

    let events = match parse_har_trace(har_json) {
        Ok(e) => e,
        Err(err) => {
            findings.push(CheckFinding {
                code: "V060".to_string(),
                rule: "trace-har-parse-error".to_string(),
                category: CheckCategory::Trace,
                severity: DiagnosticSeverity::Error,
                verdict: FindingVerdict::Violated,
                subject: "har-trace".to_string(),
                message: format!("Failed to parse HAR trace: {err}"),
                location: None,
                fix_hint: Some("Provide a valid HAR 1.2/1.3 JSON file.".to_string()),
                counterexample: None,
            });
            let elapsed = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
            return CheckReport::from_parts(findings, proved_count, 0, elapsed, config);
        }
    };

    // Merge explicitly passed OpenAPI tables with any loaded in `registry.world()`
    let mut tables: Vec<Arc<OperationTable>> = openapi_tables.to_vec();
    for loaded in registry.world().schemas() {
        if let Binding::OpenApi(table) = loaded.binding
            && !tables.iter().any(|t| Arc::ptr_eq(t, &table))
        {
            tables.push(table);
        }
    }

    // Respect `config.rules`: run all trace monitors when `Trace` is included,
    // `rules` is empty, or `rules` is the default static set; otherwise only run
    // the monitors corresponding to the explicitly requested categories.
    let run_all_trace = config.rules.is_empty()
        || config.includes(CheckCategory::Trace)
        || config.rules == CheckCategory::DEFAULT_STATIC;

    // 1. V060: OpenAPI Contract Trace Monitor
    if run_all_trace || config.includes(CheckCategory::Contract) {
        monitor_openapi_contracts(&events, &tables, &mut findings, &mut proved_count);
    }

    // 2. V061: Machine Trajectory & State::empty Monitor
    if run_all_trace || config.includes(CheckCategory::Machine) {
        monitor_machine_trajectories(
            &events,
            registry.machines(),
            &mut findings,
            &mut proved_count,
        );
    }

    // 3. V062: Cross-Origin Secret / PII Taint Leak Monitor
    if run_all_trace {
        monitor_cross_origin_secret_leaks(&events, &mut findings, &mut proved_count);
    }

    // 4. V063: Retry & Rate-Limit Backoff Monitor
    if run_all_trace {
        monitor_retry_backoff(&events, &mut findings, &mut proved_count);
    }

    // 5. V064: Embedded AI SSE & MCP Stream Monitors
    let run_ai = run_all_trace || config.includes(CheckCategory::Ai);
    let run_mcp = run_all_trace || config.includes(CheckCategory::Mcp);
    if run_ai || run_mcp {
        monitor_embedded_ai_and_mcp(&events, run_ai, run_mcp, &mut findings, &mut proved_count);
    }

    // 6. V065: AGORA-Style World Drift Monitor
    if run_all_trace || config.includes(CheckCategory::World) {
        monitor_world_drift(&events, registry, &mut findings, &mut proved_count);
    }

    // 7. Declarative InvariantConfig Parametric FO-LTL / MTL Monitor
    if run_all_trace || config.includes(CheckCategory::Invariant) {
        evaluate_declarative_invariants(
            &events,
            extra_invariants,
            &mut findings,
            &mut proved_count,
        );
    }

    let elapsed = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
    CheckReport::from_parts(findings, proved_count, 0, elapsed, config)
}

// ============================================================================
// V060: OpenAPI Contract Trace Monitor
// ============================================================================

fn monitor_openapi_contracts(
    events: &[TraceEvent],
    tables: &[Arc<OperationTable>],
    findings: &mut Vec<CheckFinding>,
    proved_count: &mut usize,
) {
    if tables.is_empty() {
        return;
    }

    let validators: Vec<ContractValidator> = tables
        .iter()
        .map(|t| ContractValidator::new(Arc::clone(t)))
        .collect();

    for event in events {
        let Ok(method) = Method::from_str(&event.method) else {
            continue;
        };
        for validator in &validators {
            let Some((op, captures)) = match_operation(validator.table(), &method, &event.path)
            else {
                continue;
            };

            let ctx = trace_event_to_request_context(event, captures);
            let req_errors = validator.validate_request(op, &ctx);
            if req_errors.is_empty() {
                *proved_count += 1;
            } else {
                let detail = req_errors
                    .iter()
                    .map(|e| format!("{} [{}]: {}", e.pointer, e.keyword, e.message))
                    .collect::<Vec<_>>()
                    .join("; ");
                findings.push(CheckFinding {
                    code: "V060".to_string(),
                    rule: "trace-openapi-request-violation".to_string(),
                    category: CheckCategory::Trace,
                    severity: DiagnosticSeverity::Error,
                    verdict: FindingVerdict::Violated,
                    subject: format!("trace[{}]:{}", event.index, op.id),
                    message: format!(
                        "Recorded request `{} {}` violated OpenAPI operation `{}`: {detail}",
                        event.method, event.path, op.id
                    ),
                    location: None,
                    fix_hint: Some(
                        "Align client requests with the declared OpenAPI schema.".to_string(),
                    ),
                    counterexample: Some(Counterexample::single(
                        format!(
                            "Trace step {} violated OpenAPI request contract",
                            event.index
                        ),
                        event.to_concrete_request(),
                        Some(format!("Valid request for OpenAPI `{}`", op.id)),
                        Some(detail),
                        true,
                    )),
                });
            }

            if let Ok(status) = StatusCode::from_u16(event.status) {
                let resp_ct = event.resp_header("content-type");
                let resp_bytes = event.resp_body.as_deref().unwrap_or("").as_bytes();
                let resp_errors = validator.validate_response(op, status, resp_ct, resp_bytes);
                if resp_errors.is_empty() {
                    *proved_count += 1;
                } else {
                    let detail = resp_errors
                        .iter()
                        .map(|e| format!("{} [{}]: {}", e.pointer, e.keyword, e.message))
                        .collect::<Vec<_>>()
                        .join("; ");
                    findings.push(CheckFinding {
                        code: "V060".to_string(),
                        rule: "trace-openapi-response-violation".to_string(),
                        category: CheckCategory::Trace,
                        severity: DiagnosticSeverity::Error,
                        verdict: FindingVerdict::Violated,
                        subject: format!("trace[{}]:{}", event.index, op.id),
                        message: format!(
                            "Recorded response HTTP {} for `{} {}` violated OpenAPI operation `{}`: {detail}",
                            event.status, event.method, event.path, op.id
                        ),
                        location: None,
                        fix_hint: Some("Fix server response or update the OpenAPI specification.".to_string()),
                        counterexample: Some(Counterexample::single(
                            format!("Trace step {} violated OpenAPI response contract", event.index),
                            event.to_concrete_request(),
                            Some(format!("Valid response for OpenAPI `{}`", op.id)),
                            Some(detail),
                            true,
                        )),
                    });
                }
            }
        }
    }
}

fn match_operation<'a>(
    table: &'a OperationTable,
    method: &Method,
    path: &str,
) -> Option<(&'a Operation, FxHashMap<String, String>)> {
    let req_segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    for op in &table.operations {
        if op.method != *method || op.segments.len() != req_segs.len() {
            continue;
        }
        let mut captures = FxHashMap::default();
        let mut matched = true;
        for (seg, actual) in op.segments.iter().zip(req_segs.iter()) {
            match seg {
                Segment::Literal(lit) => {
                    if lit.as_str() != *actual {
                        matched = false;
                        break;
                    }
                }
                Segment::Param(name) => {
                    captures.insert(name.to_string(), (*actual).to_string());
                }
            }
        }
        if matched {
            return Some((op, captures));
        }
    }
    None
}

fn trace_event_to_request_context(
    event: &TraceEvent,
    captures: FxHashMap<String, String>,
) -> RequestContext {
    let mut headers = FxHashMap::default();
    for (k, v) in &event.req_headers {
        headers.insert(k.to_ascii_lowercase(), v.clone());
    }
    let mut query_map = FxHashMap::default();
    if let Some(ref q) = event.query {
        for pair in q.split('&').filter(|p| !p.is_empty()) {
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            query_map.insert(k.to_string(), v.to_string());
        }
    }
    let uri = match &event.query {
        Some(q) if !q.is_empty() => format!("{}?{q}", event.path),
        _ => event.path.clone(),
    };
    RequestContext {
        method: event.method.clone(),
        uri,
        path: event.path.clone(),
        headers,
        query: query_map,
        captures,
        body: event.req_body.clone(),
        body_bytes: None,
        body_json: event.req_json.clone(),
        vars: None,
    }
}

// ============================================================================
// V061: Machine Trajectory & State::empty Monitor
// ============================================================================

struct ObservedInstance {
    state: String,
    since_ms: u64,
    last_event_index: usize,
    last_request: ConcreteRequest,
}

fn monitor_machine_trajectories(
    events: &[TraceEvent],
    machines: &Machines,
    findings: &mut Vec<CheckFinding>,
    proved_count: &mut usize,
) {
    let names = machines.names();
    if names.is_empty() {
        return;
    }

    let declared_list: Vec<(lean_string::LeanString, Machine)> = names
        .iter()
        .filter_map(|name| {
            machines
                .get(name.as_str())
                .map(|m| (name.clone(), (*m).clone()))
        })
        .collect();

    for (machine_name, machine) in &declared_list {
        let mut tracked: FxHashMap<String, ObservedInstance> = FxHashMap::default();

        for event in events {
            // Only extract and verify state transitions from successful 2xx responses!
            // NEVER fall back to `req_json` on 4xx/5xx rejected requests.
            if !(200..300).contains(&event.status) {
                continue;
            }
            let Some(ref payload) = event.resp_json else {
                continue;
            };

            let items = extract_envelope_objects(payload, machine_name.as_str());

            for obj in items {
                let Some(observed_status) = extract_machine_state(obj, machine) else {
                    continue;
                };
                if !event_relates_to_machine(event, obj, machine_name.as_str()) {
                    continue;
                }
                let Some(key) = extract_instance_key(event, obj, machine_name.as_str()) else {
                    continue;
                };

                // Check `State::empty` invariant on observed payload
                if let Some(state_def) = machine.get(observed_status) {
                    for empty_field in &state_def.empty {
                        if let Some(val) = obj.get(empty_field.as_str())
                            && !val.is_null()
                        {
                            findings.push(CheckFinding {
                                code: "V061".to_string(),
                                rule: "trace-machine-empty-field-violation".to_string(),
                                category: CheckCategory::Trace,
                                severity: DiagnosticSeverity::Error,
                                verdict: FindingVerdict::Violated,
                                subject: format!("{machine_name}#{key}.{empty_field}"),
                                message: format!(
                                    "Machine `{machine_name}` instance `{key}` in state `{observed_status}` carried non-null field `{empty_field}` declared in `State::empty`"
                                ),
                                location: None,
                                fix_hint: Some(format!(
                                    "Ensure `{empty_field}` is omitted or null while `{machine_name}` is in state `{observed_status}`."
                                )),
                                counterexample: Some(Counterexample::single(
                                    format!(
                                        "Non-null `{empty_field}` while `{machine_name}#{key}` is `{observed_status}`"
                                    ),
                                    event.to_concrete_request(),
                                    Some(format!("`{empty_field}` must be null/absent in state `{observed_status}`")),
                                    Some(format!("`{empty_field}` = {val}")),
                                    true,
                                )),
                            });
                        }
                    }
                }

                // Check transition legality using pure timer advancement + `machine.allows`
                if let Some(prev) = tracked.get_mut(&key) {
                    let mut effective_prev = prev.state.clone();
                    advance_timers_pure(
                        machine,
                        &mut effective_prev,
                        &mut prev.since_ms,
                        event.timestamp_ms,
                    );

                    if observed_status != effective_prev {
                        let mv = machine.allows(Some(effective_prev.as_str()), observed_status);
                        match mv {
                            Move::Allowed => {
                                *proved_count += 1;
                                prev.state = observed_status.to_string();
                                prev.since_ms = event.timestamp_ms;
                                prev.last_event_index = event.index;
                                prev.last_request = event.to_concrete_request();
                            }
                            Move::Backward | Move::Undeclared | Move::NoSuchState => {
                                let kind_label = match mv {
                                    Move::Backward => "backward transition",
                                    Move::Undeclared => "undeclared transition",
                                    Move::NoSuchState => "unknown target state",
                                    Move::Allowed => "allowed",
                                };
                                findings.push(CheckFinding {
                                    code: "V061".to_string(),
                                    rule: "trace-machine-illegal-transition".to_string(),
                                    category: CheckCategory::Trace,
                                    severity: DiagnosticSeverity::Error,
                                    verdict: FindingVerdict::Violated,
                                    subject: format!("{machine_name}#{key}"),
                                    message: format!(
                                        "Illegal {kind_label} on machine `{machine_name}` instance `{key}`: `{effective_prev}` -> `{observed_status}` (between trace steps {} and {})",
                                        prev.last_event_index, event.index
                                    ),
                                    location: None,
                                    fix_hint: Some(format!(
                                        "Ensure `{machine_name}` transitions only along declared edges out of `{effective_prev}`."
                                    )),
                                    counterexample: Some(Counterexample {
                                        summary: format!(
                                            "`{machine_name}#{key}` jumped illegally from `{effective_prev}` to `{observed_status}`"
                                        ),
                                        steps: vec![
                                            TraceStep {
                                                request: prev.last_request.clone(),
                                                advance_clock_ms: None,
                                                expected_note: Some(format!(
                                                    "Observed state `{effective_prev}`"
                                                )),
                                                actual_note: Some(format!(
                                                    "state = `{effective_prev}`"
                                                )),
                                            },
                                            TraceStep {
                                                request: event.to_concrete_request(),
                                                advance_clock_ms: Some(
                                                    event
                                                        .timestamp_ms
                                                        .saturating_sub(prev.since_ms),
                                                ),
                                                expected_note: Some(format!(
                                                    "Allowed successor of `{effective_prev}`"
                                                )),
                                                actual_note: Some(format!(
                                                    "Illegal {kind_label} to `{observed_status}`"
                                                )),
                                            },
                                        ],
                                        loop_start: None,
                                        self_verified: true,
                                        timeline_ascii: None,
                                    }),
                                });
                                prev.state = observed_status.to_string();
                                prev.since_ms = event.timestamp_ms;
                                prev.last_event_index = event.index;
                                prev.last_request = event.to_concrete_request();
                            }
                        }
                    }
                } else {
                    *proved_count += 1;
                    tracked.insert(
                        key,
                        ObservedInstance {
                            state: observed_status.to_string(),
                            since_ms: event.timestamp_ms,
                            last_event_index: event.index,
                            last_request: event.to_concrete_request(),
                        },
                    );
                }
            }
        }
    }
}

/// Unwrap common REST response envelopes (`data`, `item`, `items`, `result`, `results`,
/// `record`, `records`, `{machine_name}`, `{machine_name}s`) while also checking the
/// top-level object/array.
fn extract_envelope_objects<'a>(
    payload: &'a Value,
    machine_name: &str,
) -> Vec<&'a serde_json::Map<String, Value>> {
    let mut out = Vec::new();
    match payload {
        Value::Array(arr) => {
            out.extend(arr.iter().filter_map(Value::as_object));
        }
        Value::Object(map) => {
            let lower_name = machine_name.to_ascii_lowercase();
            let plural = format!("{lower_name}s");
            let envelope_keys = [
                "data",
                "item",
                "items",
                "result",
                "results",
                "record",
                "records",
                lower_name.as_str(),
                plural.as_str(),
            ];
            let mut unwrapped_any = false;
            for key in envelope_keys {
                if let Some(child) = map.get(key) {
                    match child {
                        Value::Object(inner) => {
                            out.push(inner);
                            unwrapped_any = true;
                        }
                        Value::Array(arr) => {
                            out.extend(arr.iter().filter_map(Value::as_object));
                            unwrapped_any = true;
                        }
                        _ => {}
                    }
                }
            }
            if !unwrapped_any || map.contains_key("status") || map.contains_key("state") {
                out.push(map);
            }
        }
        _ => {}
    }
    out
}

fn advance_timers_pure(machine: &Machine, state: &mut String, since_ms: &mut u64, now_ms: u64) {
    for _ in 0..32 {
        let waited = now_ms.saturating_sub(*since_ms);
        let Some(timer) = machine.get(state.as_str()).and_then(|st| {
            st.after
                .iter()
                .filter(|t| u64::try_from(t.after.as_millis()).unwrap_or(u64::MAX) <= waited)
                .min_by_key(|t| t.after)
        }) else {
            break;
        };
        let dur_ms = u64::try_from(timer.after.as_millis()).unwrap_or(u64::MAX);
        *since_ms = since_ms.saturating_add(dur_ms);
        *state = timer.target.to_string();
    }
}

fn extract_machine_state<'a>(
    obj: &'a serde_json::Map<String, Value>,
    machine: &Machine,
) -> Option<&'a str> {
    for candidate_key in ["status", "state"] {
        if let Some(s) = obj.get(candidate_key).and_then(Value::as_str)
            && machine.get(s).is_some()
        {
            return Some(s);
        }
    }
    None
}

fn event_relates_to_machine(
    event: &TraceEvent,
    obj: &serde_json::Map<String, Value>,
    machine_name: &str,
) -> bool {
    let lower_path = event.path.to_ascii_lowercase();
    let lower_name = machine_name.to_ascii_lowercase();
    let plural = format!("{lower_name}s");
    let id_field = format!("{lower_name}_id");
    let path_mentions_machine = lower_path
        .split('/')
        .any(|seg| seg == lower_name || seg == plural || seg.contains(&lower_name));
    let has_entity_tag = obj
        .get("type")
        .or_else(|| obj.get("kind"))
        .or_else(|| obj.get("entity"))
        .and_then(Value::as_str)
        .is_some_and(|t| t.eq_ignore_ascii_case(machine_name));

    path_mentions_machine || obj.contains_key(&id_field) || has_entity_tag
}

fn extract_instance_key(
    event: &TraceEvent,
    obj: &serde_json::Map<String, Value>,
    machine_name: &str,
) -> Option<String> {
    let id_field = format!("{}_id", machine_name.to_ascii_lowercase());
    for k in [id_field.as_str(), "id", "key"] {
        if let Some(v) = obj.get(k) {
            if let Some(s) = v.as_str()
                && !s.is_empty()
            {
                return Some(s.to_string());
            }
            if v.is_i64() || v.is_u64() {
                return Some(v.to_string());
            }
        }
    }

    // Fallback: segment following `/{machine}s/` or `/{machine}/` in path
    let segs: Vec<&str> = event.path.split('/').filter(|s| !s.is_empty()).collect();
    let lower_name = machine_name.to_ascii_lowercase();
    let plural = format!("{lower_name}s");
    for (idx, seg) in segs.iter().enumerate() {
        let lower_seg = seg.to_ascii_lowercase();
        if (lower_seg == lower_name || lower_seg == plural)
            && let Some(next_seg) = segs.get(idx + 1)
        {
            return Some((*next_seg).to_string());
        }
    }
    None
}

// ============================================================================
// V062: Cross-Origin Secret / PII Taint Leak Monitor
// ============================================================================

#[derive(Debug, Clone)]
struct TaintedSecret {
    raw: String,
    url_encoded: Option<String>,
    b64_standard: String,
    b64_unpadded: String,
    b64_urlsafe: String,
    source_origin: String,
    source_label: String,
    source_index: usize,
    source_timestamp_ms: u64,
    source_request: ConcreteRequest,
}

const SENSITIVE_JSON_KEYS: [&str; 13] = [
    "password",
    "passwd",
    "secret",
    "api_key",
    "apikey",
    "access_token",
    "refresh_token",
    "private_key",
    "ssn",
    "credit_card",
    "card_number",
    "bearer_token",
    "client_secret",
];

fn secret_token_regexes() -> &'static [(&'static str, Regex)] {
    static RE: OnceLock<Vec<(&'static str, Regex)>> = OnceLock::new();
    RE.get_or_init(|| {
        let specs = [
            ("API key (sk-)", r"sk-[A-Za-z0-9_\-]{8,}"),
            ("GitHub PAT (ghp_)", r"ghp_[A-Za-z0-9]{12,}"),
            ("AWS Access Key (AKIA)", r"AKIA[0-9A-Z]{16}"),
            (
                "JWT token",
                r"eyJ[A-Za-z0-9_\-]{6,}\.eyJ[A-Za-z0-9_\-]{6,}\.[A-Za-z0-9_\-]{6,}",
            ),
        ];
        specs
            .into_iter()
            .filter_map(|(label, pat)| Regex::new(pat).ok().map(|r| (label, r)))
            .collect()
    })
}

fn monitor_cross_origin_secret_leaks(
    events: &[TraceEvent],
    findings: &mut Vec<CheckFinding>,
    proved_count: &mut usize,
) {
    let mut tainted: Vec<TaintedSecret> = Vec::new();
    let mut seen_secrets: FxHashSet<(String, String)> = FxHashSet::default();
    let mut leaked_pairs: FxHashSet<(String, String)> = FxHashSet::default();

    for event in events {
        // 1. Check outbound request against all previously tainted secrets from OTHER origins
        if !event.origin.is_empty() {
            let outbound_haystack = build_outbound_search_surface(event);
            for secret in &tainted {
                if secret.source_origin.is_empty() || secret.source_origin == event.origin {
                    continue;
                }
                let matched_encoding = detect_secret_in_surface(secret, &outbound_haystack);
                if let Some(encoding) = matched_encoding {
                    let dedup_key = (secret.raw.clone(), event.origin.clone());
                    if leaked_pairs.insert(dedup_key) {
                        let redacted = redact_secret(&secret.raw);
                        findings.push(CheckFinding {
                            code: "V062".to_string(),
                            rule: "trace-cross-origin-secret-leak".to_string(),
                            category: CheckCategory::Trace,
                            severity: DiagnosticSeverity::Error,
                            verdict: FindingVerdict::Violated,
                            subject: format!("{} -> {}", secret.source_origin, event.origin),
                            message: format!(
                                "Cross-origin secret/PII leak: {} (`{redacted}`) observed on `{}` (step {}) was exfiltrated ({encoding}) to `{}` in step {}",
                                secret.source_label,
                                secret.source_origin,
                                secret.source_index,
                                event.origin,
                                event.index
                            ),
                            location: None,
                            fix_hint: Some(
                                "Scope credentials and PII strictly to their owning origin; never forward tokens or sensitive fields to third-party origins.".to_string(),
                            ),
                            counterexample: Some(Counterexample {
                                summary: format!(
                                    "Secret from {} leaked ({encoding}) to {}",
                                    secret.source_origin, event.origin
                                ),
                                steps: vec![
                                    TraceStep {
                                        request: secret.source_request.clone(),
                                        advance_clock_ms: None,
                                        expected_note: Some(format!(
                                            "Secret scoped to origin `{}`",
                                            secret.source_origin
                                        )),
                                        actual_note: Some(format!(
                                            "Observed {} `{redacted}`",
                                            secret.source_label
                                        )),
                                    },
                                    TraceStep {
                                        request: event.to_concrete_request(),
                                        advance_clock_ms: Some(
                                            event
                                                .timestamp_ms
                                                .saturating_sub(secret.source_timestamp_ms),
                                        ),
                                        expected_note: Some(format!(
                                            "Outbound request to `{}` must not contain secrets from `{}`",
                                            event.origin, secret.source_origin
                                        )),
                                        actual_note: Some(format!(
                                            "Detected secret ({encoding}) in outbound request to `{}`",
                                            event.origin
                                        )),
                                    },
                                ],
                                loop_start: None,
                                self_verified: true,
                                timeline_ascii: None,
                            }),
                        });
                    }
                }
            }
        }

        // 2. Harvest new tainted secrets from this event (scoped to `event.origin`)
        if !event.origin.is_empty() {
            harvest_secrets_from_event(event, &mut tainted, &mut seen_secrets);
        }
    }

    if leaked_pairs.is_empty() && !tainted.is_empty() {
        *proved_count += 1;
    }
}

fn build_outbound_search_surface(event: &TraceEvent) -> String {
    let mut buf = String::new();
    buf.push_str(&event.path);
    if let Some(ref q) = event.query {
        buf.push('?');
        buf.push_str(q);
    }
    buf.push('\n');
    for (k, v) in &event.req_headers {
        buf.push_str(k);
        buf.push(':');
        buf.push_str(v);
        buf.push('\n');
    }
    if let Some(ref body) = event.req_body {
        buf.push_str(body);
    }
    buf
}

fn detect_secret_in_surface(secret: &TaintedSecret, haystack: &str) -> Option<&'static str> {
    if haystack.contains(&secret.raw) {
        return Some("verbatim");
    }
    if let Some(ref url_enc) = secret.url_encoded
        && haystack.contains(url_enc)
    {
        return Some("URL-encoded");
    }
    if haystack.contains(&secret.b64_standard)
        || (!secret.b64_unpadded.is_empty() && haystack.contains(&secret.b64_unpadded))
        || (!secret.b64_urlsafe.is_empty() && haystack.contains(&secret.b64_urlsafe))
    {
        return Some("Base64-encoded");
    }
    None
}

fn harvest_secrets_from_event(
    event: &TraceEvent,
    out: &mut Vec<TaintedSecret>,
    seen: &mut FxHashSet<(String, String)>,
) {
    let mut add = |raw: &str, label: &str| {
        let trimmed = raw.trim();
        if trimmed.len() < 6 {
            return;
        }
        let key = (event.origin.clone(), trimmed.to_string());
        if !seen.insert(key) {
            return;
        }
        let encoded_url = urlencoding::encode(trimmed);
        let url_encoded = (encoded_url.as_ref() != trimmed).then(|| encoded_url.into_owned());
        let b64_standard = base64_encode(trimmed.as_bytes(), false);
        let b64_unpadded = b64_standard.trim_end_matches('=').to_string();
        let b64_urlsafe = base64_encode(trimmed.as_bytes(), true)
            .trim_end_matches('=')
            .to_string();
        out.push(TaintedSecret {
            raw: trimmed.to_string(),
            url_encoded,
            b64_standard,
            b64_unpadded,
            b64_urlsafe,
            source_origin: event.origin.clone(),
            source_label: label.to_string(),
            source_index: event.index,
            source_timestamp_ms: event.timestamp_ms,
            source_request: event.to_concrete_request(),
        });
    };

    // Auth & Cookie headers on request
    for (k, v) in &event.req_headers {
        let lower = k.to_ascii_lowercase();
        if lower == "authorization" {
            let token = v
                .strip_prefix("Bearer ")
                .or_else(|| v.strip_prefix("bearer "))
                .or_else(|| v.strip_prefix("Basic "))
                .unwrap_or(v);
            if token.len() >= 8 {
                add(token, "Authorization credential");
            }
        } else if matches!(lower.as_str(), "x-api-key" | "api-key" | "x-auth-token") && v.len() >= 8
        {
            add(v, "API key header");
        } else if lower == "cookie" {
            for pair in v.split(';') {
                if let Some((cname, cval)) = pair.trim().split_once('=') {
                    let cname_lower = cname.trim().to_ascii_lowercase();
                    let cval_trimmed = cval.trim();
                    let is_session_cookie = cname_lower.contains("sess")
                        || cname_lower.contains("tok")
                        || cname_lower.contains("auth")
                        || cname_lower.contains("sid")
                        || cname_lower.contains("jwt")
                        || cname_lower.contains("csrf");
                    if (is_session_cookie && cval_trimmed.len() >= 8) || cval_trimmed.len() >= 16 {
                        add(cval_trimmed, "Cookie session token");
                    }
                }
            }
        }
    }

    // Set-Cookie session tokens on response
    for (k, v) in &event.resp_headers {
        if k.eq_ignore_ascii_case("set-cookie")
            && let Some(first_part) = v.split(';').next()
            && let Some((_, cval)) = first_part.trim().split_once('=')
        {
            let cval_trimmed = cval.trim();
            if cval_trimmed.len() >= 8 {
                add(cval_trimmed, "Set-Cookie session token");
            }
        }
    }

    // Regex scan on request & response bodies + headers
    for (_, v) in event.req_headers.iter().chain(event.resp_headers.iter()) {
        for (label, re) in secret_token_regexes() {
            for m in re.find_iter(v) {
                add(m.as_str(), label);
            }
        }
    }
    for body in [&event.req_body, &event.resp_body].into_iter().flatten() {
        for (label, re) in secret_token_regexes() {
            for m in re.find_iter(body) {
                add(m.as_str(), label);
            }
        }
    }

    // Sensitive JSON fields in request & response JSON
    if let Some(ref rj) = event.req_json {
        collect_sensitive_json_fields(rj, &mut add, 0);
    }
    if let Some(ref rj) = event.resp_json {
        collect_sensitive_json_fields(rj, &mut add, 0);
    }
}

fn collect_sensitive_json_fields(val: &Value, add: &mut impl FnMut(&str, &str), depth: usize) {
    if depth > 16 {
        return;
    }
    match val {
        Value::Object(map) => {
            for (k, v) in map {
                let lower = k.to_ascii_lowercase();
                if SENSITIVE_JSON_KEYS.contains(&lower.as_str())
                    && let Some(s) = v.as_str()
                {
                    add(s, &format!("JSON field `{k}`"));
                }
                collect_sensitive_json_fields(v, add, depth + 1);
            }
        }
        Value::Array(arr) => {
            for item in arr {
                collect_sensitive_json_fields(item, add, depth + 1);
            }
        }
        _ => {}
    }
}

fn redact_secret(raw: &str) -> String {
    let chars: Vec<char> = raw.chars().collect();
    if chars.len() <= 6 {
        "***".to_string()
    } else {
        let prefix: String = chars.iter().take(4).collect();
        let suffix: String = chars.iter().skip(chars.len().saturating_sub(2)).collect();
        format!("{prefix}...{suffix}")
    }
}

/// Pure-Rust RFC 4648 Base64 encoder (standard or URL-safe) with zero `unsafe`
/// and zero panics.
fn base64_encode(input: &[u8], url_safe: bool) -> String {
    const STD: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    const URL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let table = if url_safe { URL } else { STD };
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);

    for chunk in input.chunks(3) {
        let b0 = u32::from(chunk.first().copied().unwrap_or(0));
        let b1 = u32::from(chunk.get(1).copied().unwrap_or(0));
        let b2 = u32::from(chunk.get(2).copied().unwrap_or(0));
        let triple = (b0 << 16) | (b1 << 8) | b2;

        let i0 = usize::try_from((triple >> 18) & 0x3F).unwrap_or(0);
        let i1 = usize::try_from((triple >> 12) & 0x3F).unwrap_or(0);
        let i2 = usize::try_from((triple >> 6) & 0x3F).unwrap_or(0);
        let i3 = usize::try_from(triple & 0x3F).unwrap_or(0);

        out.push(char::from(table.get(i0).copied().unwrap_or(b'A')));
        out.push(char::from(table.get(i1).copied().unwrap_or(b'A')));
        if chunk.len() > 1 {
            out.push(char::from(table.get(i2).copied().unwrap_or(b'A')));
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(char::from(table.get(i3).copied().unwrap_or(b'A')));
        } else {
            out.push('=');
        }
    }
    out
}

// ============================================================================
// V063: Retry & Rate-Limit Backoff Monitor
// ============================================================================

struct PendingBackoff {
    event_index: usize,
    timestamp_ms: u64,
    status: u16,
    required_wait_ms: u64,
    from_header: bool,
    request: ConcreteRequest,
}

const DEFAULT_MIN_BACKOFF_MS: u64 = 500;

fn monitor_retry_backoff(
    events: &[TraceEvent],
    findings: &mut Vec<CheckFinding>,
    proved_count: &mut usize,
) {
    let mut active_backoffs: FxHashMap<(String, String, String), PendingBackoff> =
        FxHashMap::default();

    for event in events {
        let key = (
            event.origin.clone(),
            event.method.clone(),
            event.path.clone(),
        );

        if let Some(pending) = active_backoffs.get(&key) {
            let elapsed_ms = event.timestamp_ms.saturating_sub(pending.timestamp_ms);
            if elapsed_ms < pending.required_wait_ms {
                let source_desc = if pending.from_header {
                    format!("`Retry-After` ({}ms)", pending.required_wait_ms)
                } else {
                    format!("minimum backoff ({}ms)", pending.required_wait_ms)
                };
                findings.push(CheckFinding {
                    code: "V063".to_string(),
                    rule: "trace-retry-backoff-violation".to_string(),
                    category: CheckCategory::Trace,
                    severity: DiagnosticSeverity::Error,
                    verdict: FindingVerdict::Violated,
                    subject: format!("{} {}{}", event.method, event.origin, event.path),
                    message: format!(
                        "Client ignored HTTP {} {source_desc} on `{} {}{}`: retried after only {elapsed_ms}ms (step {} -> step {})",
                        pending.status,
                        event.method,
                        event.origin,
                        event.path,
                        pending.event_index,
                        event.index
                    ),
                    location: None,
                    fix_hint: Some(
                        "Respect HTTP 429/529 `Retry-After` headers and apply exponential backoff before retrying.".to_string(),
                    ),
                    counterexample: Some(Counterexample {
                        summary: format!(
                            "Premature retry after {elapsed_ms}ms (required >= {}ms)",
                            pending.required_wait_ms
                        ),
                        steps: vec![
                            TraceStep {
                                request: pending.request.clone(),
                                advance_clock_ms: None,
                                expected_note: Some(format!(
                                    "Rate-limited HTTP {} requiring >= {}ms wait",
                                    pending.status, pending.required_wait_ms
                                )),
                                actual_note: Some(format!("HTTP {}", pending.status)),
                            },
                            TraceStep {
                                request: event.to_concrete_request(),
                                advance_clock_ms: Some(elapsed_ms),
                                expected_note: Some(format!(
                                    "Wait >= {}ms before retrying",
                                    pending.required_wait_ms
                                )),
                                actual_note: Some(format!("Retried after {elapsed_ms}ms")),
                            },
                        ],
                        loop_start: None,
                        self_verified: true,
                        timeline_ascii: None,
                    }),
                });
            } else {
                *proved_count += 1;
            }
        }

        if event.status == 429 || event.status == 529 {
            let parsed_retry = event
                .resp_header("retry-after")
                .and_then(|raw| parse_retry_after_ms(raw, event.timestamp_ms));
            let (required_wait_ms, from_header) = match parsed_retry {
                Some(ms) => (ms, true),
                None => (DEFAULT_MIN_BACKOFF_MS, false),
            };
            active_backoffs.insert(
                key,
                PendingBackoff {
                    event_index: event.index,
                    timestamp_ms: event.timestamp_ms,
                    status: event.status,
                    required_wait_ms,
                    from_header,
                    request: event.to_concrete_request(),
                },
            );
        } else if event.status < 400 {
            active_backoffs.remove(&key);
        }
    }
}

fn parse_retry_after_ms(raw: &str, event_timestamp_ms: u64) -> Option<u64> {
    let trimmed = raw.trim();
    if let Ok(secs) = trimmed.parse::<u64>() {
        return Some(secs.saturating_mul(1_000));
    }
    if let Ok(secs_f) = trimmed.parse::<f64>()
        && secs_f >= 0.0
    {
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        return Some((secs_f * 1_000.0) as u64);
    }
    // RFC 9110 HTTP-date (IMF-fixdate / RFC 2822), e.g. `Wed, 21 Oct 2026 07:28:00 GMT`
    if let Ok(zoned) = jiff::fmt::rfc2822::parse(trimmed) {
        let target_ms = zoned.timestamp().as_millisecond();
        if let Ok(target_u64) = u64::try_from(target_ms) {
            return Some(target_u64.saturating_sub(event_timestamp_ms));
        }
    }
    if let Ok(ts) = jiff::Timestamp::from_str(trimmed) {
        let target_ms = ts.as_millisecond();
        if let Ok(target_u64) = u64::try_from(target_ms) {
            return Some(target_u64.saturating_sub(event_timestamp_ms));
        }
    }
    None
}

// ============================================================================
// V064: Embedded AI SSE & MCP Stream Monitors
// ============================================================================

fn monitor_embedded_ai_and_mcp(
    events: &[TraceEvent],
    run_ai: bool,
    run_mcp: bool,
    findings: &mut Vec<CheckFinding>,
    proved_count: &mut usize,
) {
    let mut deleted_sessions: FxHashMap<String, (usize, ConcreteRequest)> = FxHashMap::default();
    let empty_schemas = FxHashMap::default();

    for event in events {
        // 1. Embedded AI SSE stream check
        if run_ai
            && let Some(ai_proto) = event.protocol.as_ai_protocol()
            && let Some(ref body) = event.resp_body
        {
            let is_sse = event
                .resp_header("content-type")
                .is_some_and(|ct| ct.to_ascii_lowercase().contains("text/event-stream"))
                || body.trim_start().starts_with("data:")
                || body.trim_start().starts_with("event:");

            if is_sse && (200..300).contains(&event.status) {
                let res = check_sse_stream(ai_proto, body.as_bytes(), &empty_schemas);
                *proved_count += res.proved_count;
                for mut f in res.findings {
                    f.code = "V064".to_string();
                    f.category = CheckCategory::Trace;
                    f.subject = format!("trace[{}]:{}", event.index, f.subject);
                    if f.counterexample.is_none() {
                        f.counterexample = Some(Counterexample::single(
                            format!(
                                "Embedded {} SSE stream violation at trace step {}",
                                ai_proto.as_str(),
                                event.index
                            ),
                            event.to_concrete_request(),
                            Some(format!("Valid {} SSE stream", ai_proto.as_str())),
                            Some(f.message.clone()),
                            true,
                        ));
                    }
                    findings.push(f);
                }
            }
        }

        // 2. MCP JSON-RPC `id` bijection & session lifecycle monitor
        if run_mcp && event.protocol == TraceProtocol::Mcp {
            if event.method == "DELETE"
                && (200..300).contains(&event.status)
                && let Some(ref sid) = event.session_id
            {
                deleted_sessions.insert(sid.clone(), (event.index, event.to_concrete_request()));
                *proved_count += 1;
                continue;
            }

            if let Some(ref sid) = event.session_id
                && let Some((del_idx, del_req)) = deleted_sessions.get(sid)
                && (200..300).contains(&event.status)
            {
                findings.push(CheckFinding {
                    code: "V064".to_string(),
                    rule: "trace-mcp-session-use-after-free".to_string(),
                    category: CheckCategory::Trace,
                    severity: DiagnosticSeverity::Error,
                    verdict: FindingVerdict::Violated,
                    subject: format!("trace[{}]:mcp-session:{sid}", event.index),
                    message: format!(
                        "MCP session `{sid}` deleted at step {del_idx} still returned HTTP {} at step {}",
                        event.status, event.index
                    ),
                    location: None,
                    fix_hint: Some("Terminated MCP sessions must return HTTP 404 on subsequent calls.".to_string()),
                    counterexample: Some(Counterexample {
                        summary: format!("MCP session `{sid}` accepted traffic after DELETE"),
                        steps: vec![
                            TraceStep {
                                request: del_req.clone(),
                                advance_clock_ms: None,
                                expected_note: Some("Session terminated".to_string()),
                                actual_note: Some("DELETE 2xx".to_string()),
                            },
                            TraceStep {
                                request: event.to_concrete_request(),
                                advance_clock_ms: None,
                                expected_note: Some("HTTP 404 Not Found".to_string()),
                                actual_note: Some(format!("HTTP {}", event.status)),
                            },
                        ],
                        loop_start: None,
                        self_verified: true,
                        timeline_ascii: None,
                    }),
                });
            }

            // JSON-RPC request/response `id` bijection (supporting both JSON and `text/event-stream` SSE responses!)
            if let Some(ref req_j) = event.req_json
                && let Some(req_id) = req_j.get("id")
                && (200..300).contains(&event.status)
            {
                let is_sse_resp = event
                    .resp_header("content-type")
                    .is_some_and(|ct| ct.to_ascii_lowercase().contains("text/event-stream"));

                if let Some(ref resp_j) = event.resp_json {
                    check_mcp_rpc_id_match(event, req_id, resp_j.get("id"), findings, proved_count);
                } else if is_sse_resp && let Some(ref raw_sse) = event.resp_body {
                    let mut parser = SseFrameParser::default();
                    let mut frames = parser.push(raw_sse);
                    frames.extend(parser.push("\n\n"));
                    let mut rpc_responses: Vec<Value> = Vec::new();
                    for frame in &frames {
                        let data = frame.data.trim();
                        if data.is_empty() {
                            continue;
                        }
                        if let Ok(val) = serde_json::from_str::<Value>(data)
                            && (val.get("result").is_some() || val.get("error").is_some())
                        {
                            rpc_responses.push(val);
                        }
                    }
                    if !rpc_responses.is_empty() {
                        let req_key = id_to_key(req_id);
                        let matched = rpc_responses
                            .iter()
                            .any(|r| r.get("id").is_some_and(|rid| id_to_key(rid) == req_key));
                        if matched {
                            *proved_count += 1;
                        } else {
                            let first_other = rpc_responses.first().and_then(|r| r.get("id"));
                            check_mcp_rpc_id_match(
                                event,
                                req_id,
                                first_other,
                                findings,
                                proved_count,
                            );
                        }
                    }
                }
            }
        }
    }
}

fn check_mcp_rpc_id_match(
    event: &TraceEvent,
    req_id: &Value,
    resp_id_opt: Option<&Value>,
    findings: &mut Vec<CheckFinding>,
    proved_count: &mut usize,
) {
    match resp_id_opt {
        Some(resp_id) if id_to_key(req_id) == id_to_key(resp_id) => {
            *proved_count += 1;
        }
        other => {
            findings.push(CheckFinding {
                code: "V064".to_string(),
                rule: "trace-mcp-rpc-id-mismatch".to_string(),
                category: CheckCategory::Trace,
                severity: DiagnosticSeverity::Error,
                verdict: FindingVerdict::Violated,
                subject: format!("trace[{}]:mcp-rpc-id", event.index),
                message: format!(
                    "MCP JSON-RPC `id` mismatch at step {}: request id `{req_id}` != response id `{other:?}`",
                    event.index
                ),
                location: None,
                fix_hint: Some("Echo the exact JSON-RPC request `id` on every MCP response.".to_string()),
                counterexample: Some(Counterexample::single(
                    format!("MCP JSON-RPC id mismatch at step {}", event.index),
                    event.to_concrete_request(),
                    Some(format!("response.id == {req_id}")),
                    Some(format!("response.id == {other:?}")),
                    true,
                )),
            });
        }
    }
}

// ============================================================================
// V065: AGORA-Style `spec::fit` World Drift Monitor
// ============================================================================

fn monitor_world_drift(
    events: &[TraceEvent],
    registry: &MockRegistry,
    findings: &mut Vec<CheckFinding>,
    proved_count: &mut usize,
) {
    let graph = registry.world().graph();
    let entities: Vec<_> = graph.entities().collect();
    if entities.is_empty() {
        return;
    }

    for event in events {
        if !(200..300).contains(&event.status) {
            continue;
        }
        let Some(ref resp_json) = event.resp_json else {
            continue;
        };

        let lower_path = event.path.to_ascii_lowercase();
        for entity in &entities {
            let ename = entity.name.as_str().to_ascii_lowercase();
            let eplural = format!("{ename}s");
            if !lower_path.contains(&ename) && !lower_path.contains(&eplural) {
                continue;
            }

            let objs: Vec<&serde_json::Map<String, Value>> = match resp_json {
                Value::Object(m) => vec![m],
                Value::Array(arr) => arr.iter().filter_map(Value::as_object).collect(),
                _ => Vec::new(),
            };

            for obj in objs {
                for field in &entity.fields {
                    let Some(val) = obj.get(field.name.as_str()) else {
                        continue;
                    };
                    if val.is_null() {
                        if field.nullable {
                            *proved_count += 1;
                        } else {
                            findings.push(CheckFinding {
                                code: "V065".to_string(),
                                rule: "trace-world-nullability-drift".to_string(),
                                category: CheckCategory::Trace,
                                severity: DiagnosticSeverity::Warning,
                                verdict: FindingVerdict::Violated,
                                subject: format!("{}.{}", entity.name, field.name),
                                message: format!(
                                    "Observed `null` for non-nullable World field `{}.{}` at trace step {}",
                                    entity.name, field.name, event.index
                                ),
                                location: None,
                                fix_hint: Some(format!(
                                    "Mark `{}.{}` nullable or fix upstream response nullability.",
                                    entity.name, field.name
                                )),
                                counterexample: Some(Counterexample::single(
                                    format!(
                                        "Nullability drift on `{}.{}` at step {}",
                                        entity.name, field.name, event.index
                                    ),
                                    event.to_concrete_request(),
                                    Some("non-null value".to_string()),
                                    Some("null".to_string()),
                                    true,
                                )),
                            });
                        }
                        continue;
                    }

                    match &field.value {
                        ValueSpec::Enum(variants) => {
                            if let Some(s) = val.as_str() {
                                if variants.iter().any(|v| v.as_str() == s) {
                                    *proved_count += 1;
                                } else {
                                    findings.push(CheckFinding {
                                        code: "V065".to_string(),
                                        rule: "trace-world-enum-drift".to_string(),
                                        category: CheckCategory::Trace,
                                        severity: DiagnosticSeverity::Warning,
                                        verdict: FindingVerdict::Violated,
                                        subject: format!("{}.{}", entity.name, field.name),
                                        message: format!(
                                            "Observed undeclared enum value `{s}` for `{}.{}` at trace step {} (declared: {variants:?})",
                                            entity.name, field.name, event.index
                                        ),
                                        location: None,
                                        fix_hint: Some(format!(
                                            "Add `{s}` to `{}.{}` enum variants or fix server response.",
                                            entity.name, field.name
                                        )),
                                        counterexample: Some(Counterexample::single(
                                            format!(
                                                "Enum drift `{s}` on `{}.{}`",
                                                entity.name, field.name
                                            ),
                                            event.to_concrete_request(),
                                            Some(format!("one of {variants:?}")),
                                            Some(format!("\"{s}\"")),
                                            true,
                                        )),
                                    });
                                }
                            }
                        }
                        ValueSpec::Lifecycle(machine) => {
                            if let Some(s) = val.as_str() {
                                if machine.get(s).is_some() {
                                    *proved_count += 1;
                                } else {
                                    findings.push(CheckFinding {
                                        code: "V065".to_string(),
                                        rule: "trace-world-lifecycle-drift".to_string(),
                                        category: CheckCategory::Trace,
                                        severity: DiagnosticSeverity::Warning,
                                        verdict: FindingVerdict::Violated,
                                        subject: format!("{}.{}", entity.name, field.name),
                                        message: format!(
                                            "Observed undeclared lifecycle state `{s}` for `{}.{}` at trace step {}",
                                            entity.name, field.name, event.index
                                        ),
                                        location: None,
                                        fix_hint: None,
                                        counterexample: None,
                                    });
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
    }
}

// ============================================================================
// Declarative `InvariantConfig` Parametric Past-Time FO-LTL / MTL Compiler
// ============================================================================

fn evaluate_declarative_invariants(
    events: &[TraceEvent],
    invariants: &[InvariantConfig],
    findings: &mut Vec<CheckFinding>,
    proved_count: &mut usize,
) {
    for inv in invariants {
        let severity = match inv.severity {
            InvariantSeverity::Error => DiagnosticSeverity::Error,
            InvariantSeverity::Warning => DiagnosticSeverity::Warning,
        };

        // Emit explicit `Unchecked` when `InvariantConfig.terminal` is declared in `--trace` mode
        // (deadlock-freedom / reachability of terminal states requires static TEFSM analysis).
        if !inv.terminal.is_empty() {
            findings.push(CheckFinding {
                code: "U066".to_string(),
                rule: inv.id.to_string(),
                category: CheckCategory::Invariant,
                severity: DiagnosticSeverity::Info,
                verdict: FindingVerdict::Unchecked,
                subject: format!("{}[terminal]", inv.id),
                message: format!(
                    "Invariant `{}` declares `terminal` states ({:?}) which cannot be checked on a finite offline trace; run static TEFSM verification for deadlock-freedom checks",
                    inv.id, inv.terminal
                ),
                location: None,
                fix_hint: inv.description.as_ref().map(ToString::to_string),
                counterexample: None,
            });
        }

        // Partition events into parametric slices by `inv.scope`
        let mut slices: BTreeMap<String, Vec<&TraceEvent>> = BTreeMap::new();
        for ev in events {
            if inv.mcp && ev.protocol != TraceProtocol::Mcp {
                continue;
            }
            if let Some(ref on_filter) = inv.on
                && !matches_on_filter(on_filter.as_str(), ev)
            {
                continue;
            }
            let slice_key = extract_scope_key(inv, ev);
            slices.entry(slice_key).or_default().push(ev);
        }

        if slices.is_empty() {
            continue;
        }

        for (slice_key, slice_events) in slices {
            // 1. `precedes` with optional `within` MTL time window
            if let Some(ref prec) = inv.precedes {
                let window_ms = prec.within.as_deref().and_then(parse_duration_ms);
                let mut last_before: Option<&TraceEvent> = None;
                let mut slice_violated = false;

                for ev in &slice_events {
                    // Evaluate `target` against strictly earlier `last_before` FIRST so a single
                    // event cannot trivially satisfy both `before` and `target` simultaneously.
                    if matches_trace_predicate(prec.target.as_str(), ev) {
                        match last_before {
                            None => {
                                slice_violated = true;
                                findings.push(CheckFinding {
                                    code: "V066".to_string(),
                                    rule: inv.id.to_string(),
                                    category: CheckCategory::Invariant,
                                    severity,
                                    verdict: FindingVerdict::Violated,
                                    subject: format!("{}[scope={slice_key}]", inv.id),
                                    message: format!(
                                        "Invariant `{}` violated at trace step {}: `{}` occurred without prior `{}`",
                                        inv.id, ev.index, prec.target, prec.before
                                    ),
                                    location: None,
                                    fix_hint: inv.description.as_ref().map(ToString::to_string),
                                    counterexample: Some(Counterexample::single(
                                        format!(
                                            "`{}` fired at step {} without prior `{}`",
                                            prec.target, ev.index, prec.before
                                        ),
                                        ev.to_concrete_request(),
                                        Some(format!("Prior `{}` before `{}`", prec.before, prec.target)),
                                        Some(format!("No prior `{}` in scope `{slice_key}`", prec.before)),
                                        true,
                                    )),
                                });
                            }
                            Some(prev_ev) => {
                                let delta_ms = ev.timestamp_ms.saturating_sub(prev_ev.timestamp_ms);
                                if let Some(limit_ms) = window_ms
                                    && delta_ms > limit_ms
                                {
                                    slice_violated = true;
                                    findings.push(CheckFinding {
                                        code: "V066".to_string(),
                                        rule: inv.id.to_string(),
                                        category: CheckCategory::Invariant,
                                        severity,
                                        verdict: FindingVerdict::Violated,
                                        subject: format!("{}[scope={slice_key}]", inv.id),
                                        message: format!(
                                            "MTL invariant `{}` violated at step {}: `{}` occurred {delta_ms}ms after `{}` (exceeds `within: {}` = {limit_ms}ms)",
                                            inv.id,
                                            ev.index,
                                            prec.target,
                                            prec.before,
                                            prec.within.as_deref().unwrap_or("")
                                        ),
                                        location: None,
                                        fix_hint: inv.description.as_ref().map(ToString::to_string),
                                        counterexample: Some(Counterexample {
                                            summary: format!(
                                                "`{}` occurred {delta_ms}ms after `{}` (> {limit_ms}ms window)",
                                                prec.target, prec.before
                                            ),
                                            steps: vec![
                                                TraceStep {
                                                    request: prev_ev.to_concrete_request(),
                                                    advance_clock_ms: None,
                                                    expected_note: Some(format!("Prior `{}`", prec.before)),
                                                    actual_note: Some(format!("Step {}", prev_ev.index)),
                                                },
                                                TraceStep {
                                                    request: ev.to_concrete_request(),
                                                    advance_clock_ms: Some(delta_ms),
                                                    expected_note: Some(format!(
                                                        "`{}` within {limit_ms}ms",
                                                        prec.target
                                                    )),
                                                    actual_note: Some(format!("Arrived after {delta_ms}ms")),
                                                },
                                            ],
                                            loop_start: None,
                                            self_verified: true,
                                            timeline_ascii: None,
                                        }),
                                    });
                                }
                            }
                        }
                    }
                    if matches_trace_predicate(prec.before.as_str(), ev) {
                        last_before = Some(*ev);
                    }
                }
                if !slice_violated {
                    *proved_count += 1;
                }
            }

            // 2. `never` (supports both single-event `never: P` and temporal `never: A after B`)
            if let Some(ref never_expr) = inv.never {
                let mut slice_violated = false;
                if let Some((forbidden_after, anchor)) = split_after_clause(never_expr.as_str()) {
                    let mut seen_anchor: Option<&TraceEvent> = None;
                    for ev in &slice_events {
                        if let Some(anchor_ev) = seen_anchor
                            && matches_trace_predicate(forbidden_after, ev)
                        {
                            slice_violated = true;
                            findings.push(CheckFinding {
                                code: "V066".to_string(),
                                rule: inv.id.to_string(),
                                category: CheckCategory::Invariant,
                                severity,
                                verdict: FindingVerdict::Violated,
                                subject: format!("{}[scope={slice_key}]", inv.id),
                                message: format!(
                                    "Invariant `{}` violated: `{forbidden_after}` occurred at step {} after `{anchor}` at step {}",
                                    inv.id, ev.index, anchor_ev.index
                                ),
                                location: None,
                                fix_hint: inv.description.as_ref().map(ToString::to_string),
                                counterexample: Some(Counterexample {
                                    summary: format!(
                                        "`{forbidden_after}` occurred after `{anchor}`"
                                    ),
                                    steps: vec![
                                        TraceStep {
                                            request: anchor_ev.to_concrete_request(),
                                            advance_clock_ms: None,
                                            expected_note: Some(format!("Anchor `{anchor}`")),
                                            actual_note: Some(format!("Step {}", anchor_ev.index)),
                                        },
                                        TraceStep {
                                            request: ev.to_concrete_request(),
                                            advance_clock_ms: Some(
                                                ev.timestamp_ms
                                                    .saturating_sub(anchor_ev.timestamp_ms),
                                            ),
                                            expected_note: Some(format!(
                                                "`{forbidden_after}` forbidden"
                                            )),
                                            actual_note: Some(format!(
                                                "Matched `{forbidden_after}` at step {}",
                                                ev.index
                                            )),
                                        },
                                    ],
                                    loop_start: None,
                                    self_verified: true,
                                    timeline_ascii: None,
                                }),
                            });
                        }
                        if matches_trace_predicate(anchor, ev) {
                            seen_anchor = Some(*ev);
                        }
                    }
                } else {
                    for ev in &slice_events {
                        if matches_trace_predicate(never_expr.as_str(), ev) {
                            slice_violated = true;
                            findings.push(CheckFinding {
                                code: "V066".to_string(),
                                rule: inv.id.to_string(),
                                category: CheckCategory::Invariant,
                                severity,
                                verdict: FindingVerdict::Violated,
                                subject: format!("{}[scope={slice_key}]", inv.id),
                                message: format!(
                                    "Invariant `{}` violated at step {}: forbidden predicate `{never_expr}` matched",
                                    inv.id, ev.index
                                ),
                                location: None,
                                fix_hint: inv.description.as_ref().map(ToString::to_string),
                                counterexample: Some(Counterexample::single(
                                    format!("Forbidden `{never_expr}` matched at step {}", ev.index),
                                    ev.to_concrete_request(),
                                    Some(format!("never `{never_expr}`")),
                                    Some("predicate held".to_string()),
                                    true,
                                )),
                            });
                        }
                    }
                }
                if !slice_violated {
                    *proved_count += 1;
                }
            }

            // 3. `always`
            if let Some(ref always_expr) = inv.always {
                let mut slice_violated = false;
                for ev in &slice_events {
                    if !matches_trace_predicate(always_expr.as_str(), ev) {
                        slice_violated = true;
                        findings.push(CheckFinding {
                            code: "V066".to_string(),
                            rule: inv.id.to_string(),
                            category: CheckCategory::Invariant,
                            severity,
                            verdict: FindingVerdict::Violated,
                            subject: format!("{}[scope={slice_key}]", inv.id),
                            message: format!(
                                "Invariant `{}` violated at step {}: `always` predicate `{always_expr}` evaluated to false",
                                inv.id, ev.index
                            ),
                            location: None,
                            fix_hint: inv.description.as_ref().map(ToString::to_string),
                            counterexample: Some(Counterexample::single(
                                format!("`always: {always_expr}` failed at step {}", ev.index),
                                ev.to_concrete_request(),
                                Some(format!("`{always_expr}` == true")),
                                Some("evaluated false".to_string()),
                                true,
                            )),
                        });
                    }
                }
                if !slice_violated {
                    *proved_count += 1;
                }
            }

            // 4. `after` + `forbid_until` MTL backoff
            if let (Some(anchor_expr), Some(forbid)) = (&inv.after, &inv.forbid_until) {
                let required_ms = parse_duration_ms(forbid.elapsed.as_str()).unwrap_or(0);
                let mut last_anchor: Option<&TraceEvent> = None;
                let mut slice_violated = false;

                for ev in &slice_events {
                    if let Some(anchor_ev) = last_anchor
                        && matches_trace_predicate(forbid.event.as_str(), ev)
                    {
                        let elapsed_ms = ev.timestamp_ms.saturating_sub(anchor_ev.timestamp_ms);
                        if elapsed_ms < required_ms {
                            slice_violated = true;
                            findings.push(CheckFinding {
                                code: "V066".to_string(),
                                rule: inv.id.to_string(),
                                category: CheckCategory::Invariant,
                                severity,
                                verdict: FindingVerdict::Violated,
                                subject: format!("{}[scope={slice_key}]", inv.id),
                                message: format!(
                                    "MTL cooldown invariant `{}` violated: `{}` occurred {elapsed_ms}ms after `{anchor_expr}` (forbidden for `{}` = {required_ms}ms)",
                                    inv.id, forbid.event, forbid.elapsed
                                ),
                                location: None,
                                fix_hint: inv.description.as_ref().map(ToString::to_string),
                                counterexample: Some(Counterexample {
                                    summary: format!(
                                        "`{}` fired {elapsed_ms}ms after `{anchor_expr}` (< {required_ms}ms)",
                                        forbid.event
                                    ),
                                    steps: vec![
                                        TraceStep {
                                            request: anchor_ev.to_concrete_request(),
                                            advance_clock_ms: None,
                                            expected_note: Some(format!("Anchor `{anchor_expr}`")),
                                            actual_note: Some(format!("Step {}", anchor_ev.index)),
                                        },
                                        TraceStep {
                                            request: ev.to_concrete_request(),
                                            advance_clock_ms: Some(elapsed_ms),
                                            expected_note: Some(format!(
                                                "Forbid `{}` for {required_ms}ms",
                                                forbid.event
                                            )),
                                            actual_note: Some(format!("Fired after {elapsed_ms}ms")),
                                        },
                                    ],
                                    loop_start: None,
                                    self_verified: true,
                                    timeline_ascii: None,
                                }),
                            });
                        }
                    }
                    if matches_trace_predicate(anchor_expr.as_str(), ev) {
                        last_anchor = Some(*ev);
                    }
                }
                if !slice_violated {
                    *proved_count += 1;
                }
            }

            // 5. `eventually` (`trigger` -> `target`, optionally within `within`)
            if let Some(ref ev_rule) = inv.eventually {
                let window_ms = ev_rule.within.as_deref().and_then(parse_duration_ms);
                let mut pending_triggers: Vec<&TraceEvent> = Vec::new();
                let mut slice_violated = false;

                for ev in &slice_events {
                    if matches_trace_predicate(ev_rule.target.as_str(), ev) {
                        pending_triggers.retain(|trig| {
                            if let Some(limit_ms) = window_ms {
                                let delta = ev.timestamp_ms.saturating_sub(trig.timestamp_ms);
                                if delta > limit_ms {
                                    slice_violated = true;
                                    findings.push(CheckFinding {
                                        code: "V066".to_string(),
                                        rule: inv.id.to_string(),
                                        category: CheckCategory::Invariant,
                                        severity,
                                        verdict: FindingVerdict::Violated,
                                        subject: format!("{}[scope={slice_key}]", inv.id),
                                        message: format!(
                                            "MTL liveness invariant `{}` violated: `{}` arrived {delta}ms after `{}` (exceeds {limit_ms}ms)",
                                            inv.id, ev_rule.target, ev_rule.trigger
                                        ),
                                        location: None,
                                        fix_hint: inv.description.as_ref().map(ToString::to_string),
                                        counterexample: Some(Counterexample::single(
                                            format!("Late `{}` after `{}`", ev_rule.target, ev_rule.trigger),
                                            ev.to_concrete_request(),
                                            Some(format!("Within {limit_ms}ms")),
                                            Some(format!("Arrived after {delta}ms")),
                                            true,
                                        )),
                                    });
                                }
                            }
                            false
                        });
                    }
                    if matches_trace_predicate(ev_rule.trigger.as_str(), ev) {
                        pending_triggers.push(*ev);
                    }
                }
                for unfulfilled in pending_triggers {
                    slice_violated = true;
                    findings.push(CheckFinding {
                        code: "V066".to_string(),
                        rule: inv.id.to_string(),
                        category: CheckCategory::Invariant,
                        severity,
                        verdict: FindingVerdict::Violated,
                        subject: format!("{}[scope={slice_key}]", inv.id),
                        message: format!(
                            "Liveness invariant `{}` violated: `{}` at step {} was never followed by `{}`",
                            inv.id, ev_rule.trigger, unfulfilled.index, ev_rule.target
                        ),
                        location: None,
                        fix_hint: inv.description.as_ref().map(ToString::to_string),
                        counterexample: Some(Counterexample::single(
                            format!("Unfulfilled `{}` at step {}", ev_rule.trigger, unfulfilled.index),
                            unfulfilled.to_concrete_request(),
                            Some(format!("Eventually `{}`", ev_rule.target)),
                            Some("Trace ended without target".to_string()),
                            true,
                        )),
                    });
                }
                if !slice_violated {
                    *proved_count += 1;
                }
            }
        }
    }
}

fn extract_scope_key(inv: &InvariantConfig, ev: &TraceEvent) -> String {
    match &inv.scope {
        InvariantScope::Default => {
            if inv.mcp {
                ev.session_id
                    .clone()
                    .unwrap_or_else(|| "default-mcp".to_string())
            } else {
                "global".to_string()
            }
        }
        InvariantScope::Key(k) => resolve_scope_atom(k.as_str(), ev),
        InvariantScope::Keys(keys) => keys
            .iter()
            .map(|k| resolve_scope_atom(k.as_str(), ev))
            .collect::<Vec<_>>()
            .join("|"),
    }
}

fn resolve_scope_atom(key: &str, ev: &TraceEvent) -> String {
    match key {
        "session" | "session_id" | "mcp_session_id" => {
            ev.session_id.clone().unwrap_or_else(|| "none".to_string())
        }
        "origin" => ev.origin.clone(),
        "path" => ev.path.clone(),
        "method" => ev.method.clone(),
        other => {
            if let Some(v) = ev
                .resp_json
                .as_ref()
                .and_then(|j| j.get(other))
                .or_else(|| ev.req_json.as_ref().and_then(|j| j.get(other)))
            {
                return value_to_plain_string(v);
            }
            "none".to_string()
        }
    }
}

fn matches_on_filter(filter: &str, ev: &TraceEvent) -> bool {
    let trimmed = filter.trim();
    if let Some((method, pattern)) = trimmed.split_once(' ') {
        if !ev.method.eq_ignore_ascii_case(method.trim()) {
            return false;
        }
        return path_matches_pattern(&ev.path, pattern.trim());
    }
    path_matches_pattern(&ev.path, trimmed)
}

fn path_matches_pattern(actual: &str, pattern: &str) -> bool {
    let actual_segs: Vec<&str> = actual.split('/').filter(|s| !s.is_empty()).collect();
    let pat_segs: Vec<&str> = pattern.split('/').filter(|s| !s.is_empty()).collect();
    if actual_segs.len() != pat_segs.len() {
        return false;
    }
    for (a, p) in actual_segs.iter().zip(pat_segs.iter()) {
        if p.starts_with(':') || (p.starts_with('{') && p.ends_with('}')) || *p == "*" {
            continue;
        }
        if a != p {
            return false;
        }
    }
    true
}

fn split_after_clause(expr: &str) -> Option<(&str, &str)> {
    let bytes = expr.as_bytes();
    let needle = b" after ";
    let mut in_single = false;
    let mut in_double = false;
    let mut paren_depth = 0usize;
    let mut i = 0usize;

    while i < bytes.len() {
        let b = bytes.get(i).copied().unwrap_or(0);
        if b == b'\\' && (in_single || in_double) {
            i += 2;
            continue;
        }
        if b == b'\'' && !in_double {
            in_single = !in_single;
            i += 1;
            continue;
        }
        if b == b'"' && !in_single {
            in_double = !in_double;
            i += 1;
            continue;
        }
        if !in_single && !in_double {
            if b == b'(' {
                paren_depth += 1;
            } else if b == b')' {
                paren_depth = paren_depth.saturating_sub(1);
            } else if paren_depth == 0
                && bytes.get(i..i.saturating_add(needle.len())) == Some(needle)
            {
                let left = expr.get(..i)?.trim();
                let right = expr.get(i + needle.len()..)?.trim();
                return Some((left, right));
            }
        }
        i += 1;
    }
    None
}

/// Parse human-friendly duration strings (`"500ms"`, `"5s"`, `"5m"`, `"1h"`, `"2d"`)
/// into milliseconds.
#[must_use]
pub fn parse_duration_ms(raw: &str) -> Option<u64> {
    let s = raw.trim();
    if let Some(v) = s.strip_suffix("ms") {
        return v.trim().parse::<u64>().ok();
    }
    if let Some(v) = s.strip_suffix('s') {
        return v
            .trim()
            .parse::<u64>()
            .ok()
            .map(|n| n.saturating_mul(1_000));
    }
    if let Some(v) = s.strip_suffix('m') {
        return v
            .trim()
            .parse::<u64>()
            .ok()
            .map(|n| n.saturating_mul(60_000));
    }
    if let Some(v) = s.strip_suffix('h') {
        return v
            .trim()
            .parse::<u64>()
            .ok()
            .map(|n| n.saturating_mul(3_600_000));
    }
    if let Some(v) = s.strip_suffix('d') {
        return v
            .trim()
            .parse::<u64>()
            .ok()
            .map(|n| n.saturating_mul(86_400_000));
    }
    s.parse::<u64>().ok()
}

// ============================================================================
// Quote-Aware Recursive-Descent Predicate Parser
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CmpOp {
    Eq,
    Ne,
    Ge,
    Le,
    Gt,
    Lt,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ParsedLiteral {
    Quoted(String),
    Bare(String),
}

impl ParsedLiteral {
    fn as_str(&self) -> &str {
        match self {
            Self::Quoted(s) | Self::Bare(s) => s.as_str(),
        }
    }

    fn is_bare_null(&self) -> bool {
        matches!(self, Self::Bare(s) if s == "null")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PredToken {
    LParen,
    RParen,
    LBracket,
    RBracket,
    Comma,
    Or,
    And,
    Not,
    Op(CmpOp),
    In,
    StringLit(String),
    Word(String),
}

fn tokenize_predicate(input: &str) -> Vec<PredToken> {
    let mut tokens = Vec::new();
    let chars: Vec<char> = input.chars().collect();
    let len = chars.len();
    let mut i = 0usize;

    while i < len {
        let Some(&ch) = chars.get(i) else {
            break;
        };
        if ch.is_whitespace() {
            i += 1;
            continue;
        }
        match ch {
            '(' => {
                tokens.push(PredToken::LParen);
                i += 1;
            }
            ')' => {
                tokens.push(PredToken::RParen);
                i += 1;
            }
            '[' => {
                tokens.push(PredToken::LBracket);
                i += 1;
            }
            ']' => {
                tokens.push(PredToken::RBracket);
                i += 1;
            }
            ',' => {
                tokens.push(PredToken::Comma);
                i += 1;
            }
            '|' if chars.get(i + 1) == Some(&'|') => {
                tokens.push(PredToken::Or);
                i += 2;
            }
            '&' if chars.get(i + 1) == Some(&'&') => {
                tokens.push(PredToken::And);
                i += 2;
            }
            '=' if chars.get(i + 1) == Some(&'=') => {
                tokens.push(PredToken::Op(CmpOp::Eq));
                i += 2;
            }
            '!' if chars.get(i + 1) == Some(&'=') => {
                tokens.push(PredToken::Op(CmpOp::Ne));
                i += 2;
            }
            '!' => {
                tokens.push(PredToken::Not);
                i += 1;
            }
            '>' if chars.get(i + 1) == Some(&'=') => {
                tokens.push(PredToken::Op(CmpOp::Ge));
                i += 2;
            }
            '<' if chars.get(i + 1) == Some(&'=') => {
                tokens.push(PredToken::Op(CmpOp::Le));
                i += 2;
            }
            '>' => {
                tokens.push(PredToken::Op(CmpOp::Gt));
                i += 1;
            }
            '<' => {
                tokens.push(PredToken::Op(CmpOp::Lt));
                i += 1;
            }
            '"' | '\'' => {
                let quote = ch;
                i += 1;
                let mut buf = String::new();
                while let Some(&c) = chars.get(i) {
                    if c == '\\'
                        && let Some(&esc) = chars.get(i + 1)
                    {
                        match esc {
                            'n' => buf.push('\n'),
                            't' => buf.push('\t'),
                            'r' => buf.push('\r'),
                            other => buf.push(other),
                        }
                        i += 2;
                        continue;
                    }
                    if c == quote {
                        i += 1;
                        break;
                    }
                    buf.push(c);
                    i += 1;
                }
                tokens.push(PredToken::StringLit(buf));
            }
            _ => {
                let mut word = String::new();
                while let Some(&c) = chars.get(i) {
                    if c.is_whitespace()
                        || matches!(
                            c,
                            '(' | ')' | '[' | ']' | ',' | '"' | '\'' | '!' | '>' | '<'
                        )
                        || (c == '|' && chars.get(i + 1) == Some(&'|'))
                        || (c == '&' && chars.get(i + 1) == Some(&'&'))
                        || (c == '=' && chars.get(i + 1) == Some(&'='))
                    {
                        break;
                    }
                    word.push(c);
                    i += 1;
                }
                if word == "in" {
                    tokens.push(PredToken::In);
                } else if !word.is_empty() {
                    tokens.push(PredToken::Word(word));
                }
            }
        }
    }

    tokens
}

struct PredParser<'a> {
    tokens: &'a [PredToken],
    pos: usize,
    ev: &'a TraceEvent,
}

impl<'a> PredParser<'a> {
    fn peek(&self) -> Option<&'a PredToken> {
        self.tokens.get(self.pos)
    }

    fn peek_at(&self, offset: usize) -> Option<&'a PredToken> {
        self.tokens.get(self.pos.saturating_add(offset))
    }

    fn advance(&mut self) -> Option<&'a PredToken> {
        let tok = self.tokens.get(self.pos)?;
        self.pos += 1;
        Some(tok)
    }

    fn parse_or(&mut self) -> bool {
        let mut lhs = self.parse_and();
        while matches!(self.peek(), Some(PredToken::Or)) {
            self.advance();
            let rhs = self.parse_and();
            lhs = lhs || rhs;
        }
        lhs
    }

    fn parse_and(&mut self) -> bool {
        let mut lhs = self.parse_unary();
        while matches!(self.peek(), Some(PredToken::And)) {
            self.advance();
            let rhs = self.parse_unary();
            lhs = lhs && rhs;
        }
        lhs
    }

    fn parse_unary(&mut self) -> bool {
        if matches!(self.peek(), Some(PredToken::Not)) {
            self.advance();
            return !self.parse_unary();
        }
        self.parse_primary()
    }

    fn parse_literal(&mut self) -> Option<ParsedLiteral> {
        match self.advance()? {
            PredToken::StringLit(s) => Some(ParsedLiteral::Quoted(s.clone())),
            PredToken::Word(w) => Some(ParsedLiteral::Bare(w.clone())),
            _ => None,
        }
    }

    fn parse_primary(&mut self) -> bool {
        match self.peek() {
            Some(PredToken::LParen) => {
                self.advance();
                let val = self.parse_or();
                if matches!(self.peek(), Some(PredToken::RParen)) {
                    self.advance();
                }
                val
            }
            Some(PredToken::Word(lhs)) => {
                // Comparison: `lhs OP rhs`
                if let Some(PredToken::Op(cmp)) = self.peek_at(1) {
                    let cmp = *cmp;
                    let lhs_str = lhs.as_str();
                    self.advance(); // lhs
                    self.advance(); // op
                    let Some(rhs) = self.parse_literal() else {
                        return false;
                    };
                    return eval_comparison(lhs_str, cmp, &rhs, self.ev);
                }

                // Membership: `lhs in [v1, v2, ...]`
                if matches!(self.peek_at(1), Some(PredToken::In)) {
                    let lhs_str = lhs.as_str();
                    self.advance(); // lhs
                    self.advance(); // `in`
                    if !matches!(self.peek(), Some(PredToken::LBracket)) {
                        return false;
                    }
                    self.advance(); // `[`
                    let mut list = Vec::new();
                    while let Some(tok) = self.peek() {
                        if matches!(tok, PredToken::RBracket) {
                            self.advance();
                            break;
                        }
                        if matches!(tok, PredToken::Comma) {
                            self.advance();
                            continue;
                        }
                        if let Some(lit) = self.parse_literal() {
                            list.push(lit);
                        } else {
                            self.advance();
                        }
                    }
                    return eval_in_list(lhs_str, &list, self.ev);
                }

                // HTTP route shorthand: `GET /orders/:id`
                if matches!(
                    lhs.to_ascii_uppercase().as_str(),
                    "GET" | "POST" | "PUT" | "PATCH" | "DELETE" | "HEAD" | "OPTIONS"
                ) && let Some(PredToken::Word(path_pat)) = self.peek_at(1)
                {
                    let method_str = lhs.as_str();
                    let pat_str = path_pat.as_str();
                    self.advance();
                    self.advance();
                    return self.ev.method.eq_ignore_ascii_case(method_str)
                        && path_matches_pattern(&self.ev.path, pat_str);
                }

                // Bare atom: MCP shorthand (`tools/call:foo`), tool/method name, status code, wildcard
                let atom = lhs.as_str();
                self.advance();
                eval_bare_atom(atom, self.ev)
            }
            Some(PredToken::StringLit(s)) => {
                let atom = s.as_str();
                self.advance();
                eval_bare_atom(atom, self.ev)
            }
            _ => {
                self.advance();
                false
            }
        }
    }
}

/// Evaluate a declarative trace predicate (`&&`, `||`, `!`, `( ... )`,
/// `==`, `!=`, `>=`, `<=`, `>`, `<`, `in [...]`, MCP shorthand, or HTTP route
/// shorthand) against a single [`TraceEvent`].
#[must_use]
pub fn matches_trace_predicate(expr: &str, ev: &TraceEvent) -> bool {
    let trimmed = expr.trim();
    if trimmed.is_empty() {
        return false;
    }
    let tokens = tokenize_predicate(trimmed);
    if tokens.is_empty() {
        return false;
    }
    let mut parser = PredParser {
        tokens: &tokens,
        pos: 0,
        ev,
    };
    parser.parse_or()
}

fn eval_bare_atom(atom: &str, ev: &TraceEvent) -> bool {
    if let Some((left, right)) = atom.split_once(':') {
        let left_t = left.trim();
        let right_t = right.trim();
        if left_t == "tools/call" || left_t == "tool" {
            return ev.tool_name.as_deref() == Some(right_t);
        }
        if ev.mcp_method.as_deref() == Some(left_t) {
            let action_matches = ev
                .resp_json
                .as_ref()
                .and_then(|v| {
                    v.get("result")
                        .and_then(|r| r.get("action"))
                        .or_else(|| v.get("action"))
                })
                .and_then(Value::as_str)
                == Some(right_t)
                || ev
                    .req_json
                    .as_ref()
                    .and_then(|v| v.get("params").and_then(|p| p.get("action")))
                    .and_then(Value::as_str)
                    == Some(right_t);
            return action_matches || ev.tool_name.as_deref() == Some(right_t);
        }
        return false;
    }

    if ev.tool_name.as_deref() == Some(atom) || ev.mcp_method.as_deref() == Some(atom) {
        return true;
    }

    if let Ok(code) = atom.parse::<u16>() {
        return ev.status == code;
    }

    if atom == "*" || atom.eq_ignore_ascii_case("any") {
        return true;
    }

    matches!(resolve_trace_field(atom, ev), Some(Value::Bool(true)))
}

fn eval_comparison(lhs: &str, op: CmpOp, rhs: &ParsedLiteral, ev: &TraceEvent) -> bool {
    let Some(lhs_val) = resolve_trace_field(lhs, ev) else {
        // Missing-field semantics: `missing == null` is `true`, while
        // `missing != "foo"` is `false` (prevents silent typo bugs!).
        return op == CmpOp::Eq && rhs.is_bare_null();
    };

    match op {
        CmpOp::Eq => value_matches_literal(&lhs_val, rhs),
        CmpOp::Ne => !value_matches_literal(&lhs_val, rhs),
        CmpOp::Ge | CmpOp::Le | CmpOp::Gt | CmpOp::Lt => {
            let Some(lnum) = value_to_f64(&lhs_val) else {
                return false;
            };
            let Ok(rnum) = rhs.as_str().parse::<f64>() else {
                return false;
            };
            match op {
                CmpOp::Ge => lnum >= rnum,
                CmpOp::Le => lnum <= rnum,
                CmpOp::Gt => lnum > rnum,
                CmpOp::Lt => lnum < rnum,
                CmpOp::Eq | CmpOp::Ne => false,
            }
        }
    }
}

fn eval_in_list(lhs: &str, list: &[ParsedLiteral], ev: &TraceEvent) -> bool {
    let Some(lhs_val) = resolve_trace_field(lhs, ev) else {
        return list.iter().any(ParsedLiteral::is_bare_null);
    };
    list.iter().any(|lit| value_matches_literal(&lhs_val, lit))
}

fn resolve_trace_field(path: &str, ev: &TraceEvent) -> Option<Value> {
    match path {
        "status" | "http.status" => return Some(Value::from(ev.status)),
        "method" | "http.method" => return Some(Value::String(ev.method.clone())),
        "path" | "http.path" => return Some(Value::String(ev.path.clone())),
        "origin" => return Some(Value::String(ev.origin.clone())),
        "session" | "session_id" => return ev.session_id.clone().map(Value::String),
        "mcp.method" | "mcp_method" => return ev.mcp_method.clone().map(Value::String),
        "mcp.tool" | "tool" | "tool_name" => return ev.tool_name.clone().map(Value::String),
        "state" => {
            return lookup_dot_path(ev.resp_json.as_ref(), "state")
                .or_else(|| lookup_dot_path(ev.resp_json.as_ref(), "status"))
                .or_else(|| lookup_dot_path(ev.req_json.as_ref(), "state"))
                .or_else(|| lookup_dot_path(ev.req_json.as_ref(), "status"));
        }
        _ => {}
    }

    if let Some(rest) = path.strip_prefix("req.") {
        return lookup_dot_path(ev.req_json.as_ref(), rest);
    }
    if let Some(rest) = path.strip_prefix("resp.") {
        return lookup_dot_path(ev.resp_json.as_ref(), rest);
    }
    if let Some(rest) = path.strip_prefix("body.") {
        return lookup_dot_path(ev.resp_json.as_ref(), rest)
            .or_else(|| lookup_dot_path(ev.req_json.as_ref(), rest));
    }
    lookup_dot_path(ev.resp_json.as_ref(), path)
        .or_else(|| lookup_dot_path(ev.req_json.as_ref(), path))
}

fn lookup_dot_path(root: Option<&Value>, dot_path: &str) -> Option<Value> {
    let mut cur = root?;
    for part in dot_path.split('.') {
        if let Some(obj) = cur.as_object() {
            cur = obj.get(part)?;
        } else {
            let arr = cur.as_array()?;
            let idx = part.parse::<usize>().ok()?;
            cur = arr.get(idx)?;
        }
    }
    Some(cur.clone())
}

fn value_matches_literal(val: &Value, lit: &ParsedLiteral) -> bool {
    let lit_str = lit.as_str();
    match val {
        Value::String(s) => s == lit_str,
        Value::Bool(b) => {
            matches!(lit, ParsedLiteral::Bare(_))
                && ((*b && lit_str == "true") || (!*b && lit_str == "false"))
        }
        Value::Null => lit.is_bare_null(),
        Value::Number(n) => {
            if let (Some(li), Ok(ri)) = (n.as_i64(), lit_str.parse::<i64>()) {
                return li == ri;
            }
            if let (Some(lu), Ok(ru)) = (n.as_u64(), lit_str.parse::<u64>()) {
                return lu == ru;
            }
            if let (Some(lf), Ok(rf)) = (n.as_f64(), lit_str.parse::<f64>()) {
                return (lf - rf).abs() <= f64::EPSILON;
            }
            n.to_string() == lit_str
        }
        other => other.to_string().as_str() == lit_str,
    }
}

fn value_to_f64(val: &Value) -> Option<f64> {
    match val {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.parse::<f64>().ok(),
        _ => None,
    }
}

fn value_to_plain_string(val: &Value) -> String {
    match val {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}
