//! Checks recorded HAR / MCP / AI traffic against specs, machines and `invariants:`.
//!
//! Everything here is a test on one recording: a clean result says that no
//! violation was observed, never that none is possible. An exchange occupies the
//! interval from its request to the end of its response, and two overlapping
//! exchanges are unordered.

mod invariants;
mod predicate;
mod track;

use std::collections::{BTreeMap, BTreeSet};
use std::str::FromStr;
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use ferrimock::config::invariants::InvariantConfig;
use ferrimock::core::world::Binding;
use ferrimock::core::world::model::ValueSpec;
use ferrimock::engine::MockRegistry;
use ferrimock::mcp::protocol::id_to_key;
use ferrimock::spec::infer::openapi::document::{Operation, OperationTable, Segment};
use ferrimock::spec::validate::{ContractValidator, ViolationLocation};
use ferrimock::streaming::SseFrameParser;
use ferrimock::types::RequestContext;
use http::{Method, StatusCode};
use regex::Regex;
use rustc_hash::{FxHashMap, FxHashSet};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::ai_oracle::{AiStreamProtocol, check_sse_exchange, check_sse_stream};
use crate::report::{CheckOutcome, CheckReport};
use crate::tefsm::TefsmModel;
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
    /// Time from the request to the end of the response.
    #[serde(default)]
    pub duration_ms: u64,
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

    /// When the response had arrived completely.
    #[must_use]
    pub const fn end_ms(&self) -> u64 {
        self.timestamp_ms.saturating_add(self.duration_ms)
    }

    fn req_header(&self, name: &str) -> Option<&str> {
        let dashed = name.replace('_', "-");
        self.req_headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(&dashed) || k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    fn query_param(&self, name: &str) -> Option<String> {
        url::form_urlencoded::parse(self.query.as_deref()?.as_bytes())
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.into_owned())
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
    read_har(har_json).map(|recording| recording.events)
}

struct Recording {
    events: Vec<TraceEvent>,
    /// Entries whose `startedDateTime` is not a timestamp.
    undated: usize,
    /// Entries whose base64 body does not decode to text.
    opaque_bodies: usize,
}

struct RawEntry {
    started: String,
    time: f64,
    method: String,
    url: String,
    status: i64,
    req_headers: Vec<(String, String)>,
    resp_headers: Vec<(String, String)>,
    req_body: Option<String>,
    resp_body: Option<String>,
    resp_encoding: Option<String>,
    resp_mime: Option<String>,
}

macro_rules! raw_entry {
    ($entry:expr) => {{
        let entry = $entry;
        RawEntry {
            started: entry.started_date_time,
            time: entry.time,
            method: entry.request.method,
            url: entry.request.url,
            status: entry.response.status,
            req_headers: entry
                .request
                .headers
                .into_iter()
                .map(|h| (h.name, h.value))
                .collect(),
            resp_headers: entry
                .response
                .headers
                .into_iter()
                .map(|h| (h.name, h.value))
                .collect(),
            req_body: entry.request.post_data.and_then(|pd| pd.text),
            resp_body: entry.response.content.text,
            resp_encoding: entry.response.content.encoding,
            resp_mime: entry.response.content.mime_type,
        }
    }};
}

fn read_har(har_json: &str) -> ferrimock::Result<Recording> {
    let entries: Vec<RawEntry> = match ferrimock::config::parse_har(har_json)?.log {
        har::Spec::V1_2(log) => log.entries.into_iter().map(|e| raw_entry!(e)).collect(),
        har::Spec::V1_3(log) => log.entries.into_iter().map(|e| raw_entry!(e)).collect(),
    };

    let mut undated = 0usize;
    let mut opaque_bodies = 0usize;
    let mut clock = 0u64;
    let mut events: Vec<TraceEvent> = Vec::with_capacity(entries.len());
    for entry in entries {
        // An undated entry keeps its place behind the one recorded before it.
        let dated = jiff::Timestamp::from_str(entry.started.trim())
            .ok()
            .and_then(|ts| u64::try_from(ts.as_millisecond()).ok());
        undated += usize::from(dated.is_none());
        clock = dated.unwrap_or(clock);
        let event = build_trace_event(clock, entry, &mut opaque_bodies);
        events.push(event);
    }
    events.sort_by_key(|ev| ev.timestamp_ms);
    for (index, event) in events.iter_mut().enumerate() {
        event.index = index;
    }
    Ok(Recording {
        events,
        undated,
        opaque_bodies,
    })
}

fn build_trace_event(timestamp_ms: u64, entry: RawEntry, opaque_bodies: &mut usize) -> TraceEvent {
    let RawEntry {
        time,
        method,
        url,
        status,
        req_headers,
        mut resp_headers,
        req_body,
        mut resp_body,
        resp_encoding,
        resp_mime,
        ..
    } = entry;
    if let Some(mime) = resp_mime
        && !mime.is_empty()
        && !resp_headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("content-type"))
    {
        resp_headers.push(("content-type".to_string(), mime));
    }
    if resp_encoding.is_some_and(|e| e.eq_ignore_ascii_case("base64")) {
        let decoded = resp_body
            .as_deref()
            .and_then(base64_decode)
            .and_then(|bytes| String::from_utf8(bytes).ok());
        *opaque_bodies += usize::from(resp_body.is_some() && decoded.is_none());
        resp_body = decoded;
    }
    let duration_ms = std::time::Duration::try_from_secs_f64(time / 1_000.0)
        .ok()
        .and_then(|d| u64::try_from(d.as_millis()).ok())
        .unwrap_or(0);

    let (origin, path, query) = split_url(&url);
    let json = |body: Option<&str>| body.and_then(|s| serde_json::from_str::<Value>(s.trim()).ok());
    let req_json = json(req_body.as_deref());
    let resp_json = json(resp_body.as_deref());
    let protocol = detect_protocol(
        &path,
        &req_headers,
        &resp_headers,
        req_json.as_ref(),
        resp_body.as_deref(),
        resp_json.as_ref(),
    );
    let rpc_method = req_json
        .as_ref()
        .and_then(|v| v.get("method"))
        .and_then(Value::as_str);
    let mcp_method = rpc_method
        .filter(|_| protocol == TraceProtocol::Mcp)
        .map(str::to_string);
    let tool_name = req_json
        .as_ref()
        .filter(|_| mcp_method.as_deref() == Some("tools/call"))
        .and_then(|v| v.get("params")?.get("name")?.as_str())
        .map(str::to_string);
    let session_id = req_headers
        .iter()
        .chain(resp_headers.iter())
        .find(|(k, _)| {
            k.eq_ignore_ascii_case("mcp-session-id") || k.eq_ignore_ascii_case("x-session-id")
        })
        .map(|(_, v)| v.trim().to_string())
        .filter(|s| !s.is_empty());

    TraceEvent {
        index: 0,
        timestamp_ms,
        duration_ms,
        origin,
        method: method.to_ascii_uppercase(),
        path,
        query,
        status: u16::try_from(status.clamp(0, 999)).unwrap_or(0),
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

fn base64_decode(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() / 4 * 3);
    let mut bits = 0u32;
    let mut held = 0u32;
    for byte in text.bytes().filter(|b| !b.is_ascii_whitespace()) {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' => break,
            _ => return None,
        };
        bits = (bits << 6) | u32::from(value);
        held += 6;
        if held >= 8 {
            held -= 8;
            out.push(u8::try_from((bits >> held) & 0xFF).ok()?);
            bits &= (1 << held) - 1;
        }
    }
    Some(out)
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

/// Check a HAR 1.2/1.3 recording with the built-in monitors (`V060..V065`) and
/// the declared invariants (`V066`).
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
    let mut sampled_ok = 0usize;
    let finish = |findings: Vec<CheckFinding>, sampled_ok: usize| {
        let mut report = CheckReport::from_outcome(
            CheckOutcome {
                findings,
                sampled_ok_count: sampled_ok,
                elapsed_ms: u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX),
                ..CheckOutcome::default()
            },
            config,
        );
        report.explain_undecided(
            "nothing in this recording could be checked",
            Some(
                "Say what it has to follow: an OpenAPI document, or a mock file with `machines:` or `invariants:` that the recording exercises.",
            ),
        );
        report
    };

    let recording = match read_har(har_json) {
        Ok(recording) => recording,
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
            return finish(findings, sampled_ok);
        }
    };
    if recording.undated > 0 {
        findings.push(trace_unchecked(
            "U060",
            "trace-har-timestamps",
            DiagnosticSeverity::Warning,
            format!(
                "{} entries have no readable `startedDateTime`; orders and delays that involve them are guesses",
                recording.undated
            ),
        ));
    }
    if recording.opaque_bodies > 0 {
        findings.push(trace_unchecked(
            "U060",
            "trace-har-opaque-body",
            DiagnosticSeverity::Info,
            format!(
                "{} base64 response bodies are not text and were not inspected",
                recording.opaque_bodies
            ),
        ));
    }
    let events = recording.events;

    let mut tables: Vec<Arc<OperationTable>> = openapi_tables.to_vec();
    let mut declared_tools: Option<BTreeSet<String>> = None;
    for loaded in registry.world().schemas() {
        match loaded.binding {
            Binding::OpenApi(table) if !tables.iter().any(|t| Arc::ptr_eq(t, &table)) => {
                tables.push(table);
            }
            Binding::Mcp(manifest) => declared_tools
                .get_or_insert_default()
                .extend(manifest.tools.iter().map(|t| t.name.clone())),
            _ => {}
        }
    }

    // The default static rule set also selects every trace monitor.
    let run_all_trace = config.rules.is_empty()
        || config.includes(CheckCategory::Trace)
        || config.rules == CheckCategory::DEFAULT_STATIC;

    if run_all_trace || config.includes(CheckCategory::Contract) {
        monitor_openapi_contracts(&events, &tables, &mut findings, &mut sampled_ok);
    }

    let model = TefsmModel::from_registry(registry, &[]);
    let tracks: BTreeMap<String, track::Tracks> = model
        .machines
        .iter()
        .filter_map(|compiled| {
            let machine = registry.machines().get(&compiled.name)?;
            Some((
                compiled.name.clone(),
                track::follow(&events, &machine, compiled),
            ))
        })
        .collect();
    if run_all_trace || config.includes(CheckCategory::Machine) {
        monitor_machine_trajectories(&events, registry, &tracks, &mut findings, &mut sampled_ok);
    }

    if run_all_trace {
        monitor_cross_origin_secret_leaks(&events, &mut findings, &mut sampled_ok);
        monitor_retry_backoff(&events, &mut findings, &mut sampled_ok);
    }

    let run_ai = run_all_trace || config.includes(CheckCategory::Ai);
    let run_mcp = run_all_trace || config.includes(CheckCategory::Mcp);
    if run_ai || run_mcp {
        monitor_embedded_ai_and_mcp(&events, run_ai, run_mcp, &mut findings, &mut sampled_ok);
    }

    if run_all_trace || config.includes(CheckCategory::World) {
        monitor_world_drift(&events, registry, &mut findings, &mut sampled_ok);
    }

    if run_all_trace || config.includes(CheckCategory::Invariant) {
        let context = invariants::Context {
            events: &events,
            model: &model,
            tracks: &tracks,
            vocabulary: &predicate::Vocabulary::new(&events, declared_tools),
            trace_end: events.iter().map(TraceEvent::end_ms).max().unwrap_or(0),
        };
        invariants::evaluate(extra_invariants, &context, &mut findings, &mut sampled_ok);
    }

    finish(findings, sampled_ok)
}

fn trace_unchecked(
    code: &str,
    rule: &str,
    severity: DiagnosticSeverity,
    message: String,
) -> CheckFinding {
    CheckFinding {
        code: code.to_string(),
        rule: rule.to_string(),
        category: CheckCategory::Trace,
        severity,
        verdict: FindingVerdict::Unchecked,
        subject: "har-trace".to_string(),
        message,
        location: None,
        fix_hint: None,
        counterexample: None,
    }
}

/// `count` items with a few of them named.
fn sample_of(items: &[String]) -> String {
    let shown = items.iter().take(5).cloned().collect::<Vec<_>>().join(", ");
    if items.len() > 5 {
        format!("{shown}, and {} more", items.len() - 5)
    } else {
        shown
    }
}

// ============================================================================
// V060: OpenAPI Contract Trace Monitor
// ============================================================================

/// Path prefixes and origins a document says it is served from.
struct ServedAt {
    origin: Option<String>,
    base: Vec<String>,
}

fn served_at(table: &OperationTable) -> Vec<ServedAt> {
    let mut out: Vec<ServedAt> = table
        .servers
        .iter()
        .map(|server| {
            let parsed = url::Url::parse(server).ok();
            let path = parsed
                .as_ref()
                .map_or_else(|| server.to_string(), |u| u.path().to_string());
            ServedAt {
                origin: parsed.map(|u| u.origin().ascii_serialization()),
                base: path
                    .split('/')
                    .filter(|s| !s.is_empty())
                    .map(|s| s.replace("%7B", "{").replace("%7D", "}"))
                    .collect(),
            }
        })
        .collect();
    // A mock or a dev proxy serves the document without its base path.
    out.push(ServedAt {
        origin: None,
        base: Vec::new(),
    });
    out
}

type OperationMatch<'a> = (&'a Operation, FxHashMap<String, String>, bool);

fn match_served<'a>(
    table: &'a OperationTable,
    served: &[ServedAt],
    method: &Method,
    event: &TraceEvent,
) -> Option<OperationMatch<'a>> {
    let segments: Vec<&str> = event.path.split('/').filter(|s| !s.is_empty()).collect();
    let mut fallback = None;
    for server in served {
        let Some((base, rest)) = segments.split_at_checked(server.base.len()) else {
            continue;
        };
        let in_base = base
            .iter()
            .zip(&server.base)
            .all(|(got, want)| got == want || (want.starts_with('{') && want.ends_with('}')));
        if !in_base {
            continue;
        }
        let Some((op, captures)) = match_operation(table, method, &rest.join("/")) else {
            continue;
        };
        if server.origin.as_deref() == Some(event.origin.as_str()) {
            return Some((op, captures, true));
        }
        fallback.get_or_insert((op, captures, false));
    }
    fallback
}

fn monitor_openapi_contracts(
    events: &[TraceEvent],
    tables: &[Arc<OperationTable>],
    findings: &mut Vec<CheckFinding>,
    sampled_ok: &mut usize,
) {
    if tables.is_empty() {
        return;
    }
    let validators: Vec<(ContractValidator, Vec<ServedAt>)> = tables
        .iter()
        .map(|t| (ContractValidator::new(Arc::clone(t)), served_at(t)))
        .collect();
    let mut unmatched: Vec<String> = Vec::new();
    let mut bodiless: Vec<String> = Vec::new();

    for event in events {
        let Ok(method) = Method::from_str(&event.method) else {
            unmatched.push(format!("{} {}", event.method, event.path));
            continue;
        };
        let mut matches: Vec<(&ContractValidator, OperationMatch<'_>)> = validators
            .iter()
            .filter_map(|(validator, served)| {
                Some((
                    validator,
                    match_served(validator.table(), served, &method, event)?,
                ))
            })
            .collect();
        // A document that names this origin outranks one that merely has the path.
        if matches.iter().any(|(_, (_, _, exact))| *exact) {
            matches.retain(|(_, (_, _, exact))| *exact);
        }
        if matches.is_empty() {
            unmatched.push(format!("{} {}", event.method, event.path));
        }

        for (validator, (op, captures, _)) in matches {
            let ctx = trace_event_to_request_context(event, captures);
            let mut judge = |errors: Vec<ferrimock::spec::validate::ContractViolation>,
                             request: bool| {
                if errors.is_empty() {
                    *sampled_ok += 1;
                    return;
                }
                let detail = errors
                    .iter()
                    .map(|e| format!("{} [{}]: {}", e.pointer, e.keyword, e.message))
                    .collect::<Vec<_>>()
                    .join("; ");
                let (side, rule, hint) = if request {
                    (
                        "request",
                        "trace-openapi-request-violation",
                        "Align client requests with the declared OpenAPI schema.",
                    )
                } else {
                    (
                        "response",
                        "trace-openapi-response-violation",
                        "Fix server response or update the OpenAPI specification.",
                    )
                };
                let what = if request {
                    format!("request `{} {}`", event.method, event.path)
                } else {
                    format!(
                        "response HTTP {} for `{} {}`",
                        event.status, event.method, event.path
                    )
                };
                findings.push(CheckFinding {
                    code: "V060".to_string(),
                    rule: rule.to_string(),
                    category: CheckCategory::Trace,
                    severity: DiagnosticSeverity::Error,
                    verdict: FindingVerdict::Violated,
                    subject: format!("trace[{}]:{}", event.index, op.id),
                    message: format!(
                        "Recorded {what} violated OpenAPI operation `{}`: {detail}",
                        op.id
                    ),
                    location: None,
                    fix_hint: Some(hint.to_string()),
                    counterexample: Some(Counterexample::single(
                        format!(
                            "Trace step {} violated OpenAPI {side} contract",
                            event.index
                        ),
                        event.to_concrete_request(),
                        Some(format!("Valid {side} for OpenAPI `{}`", op.id)),
                        Some(detail),
                        true,
                    )),
                });
            };
            judge(validator.validate_request(op, &ctx), true);

            let Ok(status) = StatusCode::from_u16(event.status) else {
                continue;
            };
            let body = event.resp_body.as_deref();
            let mut errors = validator.validate_response(
                op,
                status,
                event.resp_header("content-type"),
                body.unwrap_or_default().as_bytes(),
            );
            // A HAR may leave out body text, which says nothing about the body.
            if body.is_none() && errors.iter().any(|e| e.location == ViolationLocation::Body) {
                errors.retain(|e| e.location != ViolationLocation::Body);
                bodiless.push(format!("{} {}", event.method, event.path));
                if errors.is_empty() {
                    continue;
                }
            }
            judge(errors, false);
        }
    }

    unmatched.dedup();
    if !unmatched.is_empty() {
        findings.push(trace_unchecked(
            "U060",
            "trace-openapi-unmatched",
            DiagnosticSeverity::Info,
            format!(
                "{} recorded requests match no operation of the loaded OpenAPI documents: {}",
                unmatched.len(),
                sample_of(&unmatched)
            ),
        ));
    }
    if !bodiless.is_empty() {
        findings.push(trace_unchecked(
            "U060",
            "trace-openapi-body-not-recorded",
            DiagnosticSeverity::Info,
            format!(
                "{} responses were recorded without their body: {}",
                bodiless.len(),
                sample_of(&bodiless)
            ),
        ));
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

fn monitor_machine_trajectories(
    events: &[TraceEvent],
    registry: &MockRegistry,
    tracks: &BTreeMap<String, track::Tracks>,
    findings: &mut Vec<CheckFinding>,
    sampled_ok: &mut usize,
) {
    for (machine_name, followed) in tracks {
        let Some(machine) = registry.machines().get(machine_name) else {
            continue;
        };
        let faults = followed
            .issues
            .iter()
            .filter(|i| i.kind != track::IssueKind::NoKey)
            .count();
        *sampled_ok += followed.checked.saturating_sub(faults);

        for event in events.iter().filter(|ev| (200..300).contains(&ev.status)) {
            let Some(payload) = &event.resp_json else {
                continue;
            };
            for obj in extract_envelope_objects(payload, machine_name) {
                if !track::relates(event, obj, machine_name) {
                    continue;
                }
                let Some(state) = track::declared_state(obj, &machine) else {
                    continue;
                };
                for field in machine.get(state).into_iter().flat_map(|s| &s.empty) {
                    let Some(value) = obj.get(field.as_str()).filter(|v| !v.is_null()) else {
                        continue;
                    };
                    findings.push(CheckFinding {
                        code: "V061".to_string(),
                        rule: "trace-machine-empty-field-violation".to_string(),
                        category: CheckCategory::Trace,
                        severity: DiagnosticSeverity::Error,
                        verdict: FindingVerdict::Violated,
                        subject: format!("trace[{}]:{machine_name}.{field}", event.index),
                        message: format!(
                            "Machine `{machine_name}` in state `{state}` carried `{field}` = {value}, which that state declares empty"
                        ),
                        location: None,
                        fix_hint: Some(format!(
                            "Omit `{field}` or leave it null while `{machine_name}` is `{state}`."
                        )),
                        counterexample: Some(Counterexample::single(
                            format!("Non-null `{field}` while `{machine_name}` is `{state}`"),
                            event.to_concrete_request(),
                            Some(format!("`{field}` null or absent in state `{state}`")),
                            Some(format!("`{field}` = {value}")),
                            true,
                        )),
                    });
                }
            }
        }

        let mut undecided: BTreeMap<&str, Vec<String>> = BTreeMap::new();
        for issue in &followed.issues {
            let Some(event) = events.get(issue.event) else {
                continue;
            };
            let (rule, message) = match issue.kind {
                track::IssueKind::Concurrent => {
                    undecided
                        .entry("overlapping requests leave the order of its moves open")
                        .or_default()
                        .push(format!("{}#{}", machine_name, issue.key));
                    continue;
                }
                track::IssueKind::NoKey => {
                    undecided
                        .entry("the recording does not show which instance the route addressed")
                        .or_default()
                        .push(format!("{} {}", event.method, event.path));
                    continue;
                }
                track::IssueKind::UndeclaredState => (
                    "trace-machine-undeclared-state",
                    format!(
                        "Machine `{machine_name}` instance `{}` is in state `{}`, which the machine does not declare",
                        issue.key, issue.detail
                    ),
                ),
                track::IssueKind::IllegalMove => (
                    "trace-machine-illegal-transition",
                    format!(
                        "Illegal move on machine `{machine_name}` instance `{}`: {}",
                        issue.key, issue.detail
                    ),
                ),
            };
            let previous = issue.previous.and_then(|i| events.get(i));
            let mut steps: Vec<TraceStep> = Vec::new();
            if let Some(previous) = previous {
                steps.push(TraceStep {
                    request: previous.to_concrete_request(),
                    advance_clock_ms: None,
                    expected_note: None,
                    actual_note: Some(format!("Step {}", previous.index)),
                });
            }
            steps.push(TraceStep {
                request: event.to_concrete_request(),
                advance_clock_ms: previous
                    .map(|p| event.timestamp_ms.saturating_sub(p.timestamp_ms)),
                expected_note: Some(format!("A move machine `{machine_name}` declares")),
                actual_note: Some(issue.detail.clone()),
            });
            findings.push(CheckFinding {
                code: "V061".to_string(),
                rule: rule.to_string(),
                category: CheckCategory::Trace,
                severity: DiagnosticSeverity::Error,
                verdict: FindingVerdict::Violated,
                subject: format!("{machine_name}#{}", issue.key),
                message: format!("{message} (trace step {})", issue.event),
                location: None,
                fix_hint: Some(format!(
                    "Fix the server, or declare the state or edge on machine `{machine_name}`."
                )),
                counterexample: Some(Counterexample {
                    summary: message,
                    steps,
                    loop_start: None,
                    self_verified: true,
                    timeline_ascii: None,
                    script: None,
                }),
            });
        }
        for (reason, subjects) in undecided {
            findings.push(trace_unchecked(
                "U061",
                "trace-machine-undecided",
                DiagnosticSeverity::Info,
                format!(
                    "Machine `{machine_name}`: {reason} ({})",
                    sample_of(&subjects)
                ),
            ));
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
            let own_id = ["id", "key"].into_iter().any(|k| map.contains_key(k))
                || map.contains_key(&format!("{lower_name}_id"));
            if !unwrapped_any || own_id {
                out.push(map);
            }
        }
        _ => {}
    }
    out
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
    /// Origins this secret is meant for.
    homes: BTreeSet<String>,
    purpose: Purpose,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Purpose {
    Private,
    /// Handed to the client by an authorization server, to be presented to an API.
    Issued,
    /// Handed to the client to be sent on to one other service.
    HandedOn,
}

/// As [`normalized_key`] writes them, so `accessToken` is `access_token`.
const SENSITIVE_JSON_KEYS: [&str; 10] = [
    "password",
    "passwd",
    "secret",
    "apikey",
    "refreshtoken",
    "privatekey",
    "ssn",
    "creditcard",
    "cardnumber",
    "clientsecret",
];

/// What a login answers with, to be presented to an API.
const ISSUED_TOKEN_KEYS: [&str; 6] = [
    "accesstoken",
    "idtoken",
    "authtoken",
    "sessiontoken",
    "bearertoken",
    "jwt",
];

fn normalized_key(key: &str) -> String {
    key.to_ascii_lowercase().replace(['_', '-'], "")
}

fn is_credential_header(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "authorization" | "cookie" | "x-api-key" | "api-key" | "x-auth-token"
    )
}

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
    sampled_ok: &mut usize,
) {
    let mut tainted: Vec<TaintedSecret> = Vec::new();
    let mut leaked_pairs: FxHashSet<(String, String)> = FxHashSet::default();
    let mut compared = false;
    let presented: Vec<&str> = events
        .iter()
        .flat_map(|event| &event.req_headers)
        .filter(|(name, _)| is_credential_header(name))
        .map(|(_, value)| value.as_str())
        .collect();

    for event in events.iter().filter(|e| !e.origin.is_empty()) {
        let everything = build_outbound_search_surface(event, |_| true);
        for secret in &mut tainted {
            if secret.homes.contains(&event.origin) {
                continue;
            }
            compared = true;
            let Some(encoding) = detect_secret_in_surface(secret, &everything) else {
                continue;
            };
            let elsewhere = build_outbound_search_surface(event, |header| {
                !matches!(header, "authorization" | "cookie")
            });
            let as_credential = detect_secret_in_surface(secret, &elsewhere).is_none();
            if is_intended_use(secret, event, as_credential) {
                secret.homes.insert(event.origin.clone());
                continue;
            }
            if !leaked_pairs.insert((secret.raw.clone(), event.origin.clone())) {
                continue;
            }
            let redacted = redact_secret(&secret.raw);
            findings.push(CheckFinding {
                code: "V062".to_string(),
                rule: "trace-cross-origin-secret-leak".to_string(),
                category: CheckCategory::Trace,
                severity: DiagnosticSeverity::Error,
                verdict: FindingVerdict::Violated,
                subject: format!("{} -> {}", secret.source_origin, event.origin),
                message: format!(
                    "Cross-origin secret/PII leak: {} (`{redacted}`) observed on `{}` (step {}) was sent ({encoding}) to `{}` in step {}",
                    secret.source_label,
                    secret.source_origin,
                    secret.source_index,
                    event.origin,
                    event.index
                ),
                location: None,
                fix_hint: Some(
                    "Scope credentials and PII to the origins they are for.".to_string(),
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
                                "Request to `{}` without secrets from `{}`",
                                event.origin, secret.source_origin
                            )),
                            actual_note: Some(format!("Detected secret ({encoding})")),
                        },
                    ],
                    loop_start: None,
                    self_verified: true,
                    timeline_ascii: None,
                    script: None,
                }),
            });
        }
        harvest_secrets_from_event(event, &presented, &mut tainted);
    }

    if leaked_pairs.is_empty() && compared {
        *sampled_ok += 1;
    }
}

/// Whether this secret is where it is meant to go: in a credential header, a
/// token at the first API it is presented to, and anything within one site.
fn is_intended_use(secret: &TaintedSecret, event: &TraceEvent, as_credential: bool) -> bool {
    let same_site = secret
        .homes
        .iter()
        .any(|home| same_site(home, &event.origin));
    let first_use = secret.homes.len() == 1;
    match secret.purpose {
        Purpose::Private => as_credential && same_site,
        Purpose::Issued => as_credential && (same_site || first_use),
        Purpose::HandedOn => same_site || first_use,
    }
}

/// Approximates a registrable domain by the last two labels, or three under a
/// registry such as `co.uk`.
fn same_site(a: &str, b: &str) -> bool {
    let site = |origin: &str| -> Option<String> {
        let host = url::Url::parse(origin).ok()?.host_str()?.to_string();
        if host.parse::<std::net::Ipv4Addr>().is_ok() || host.starts_with('[') {
            return Some(host);
        }
        let registry = matches!(
            host.rsplit('.').nth(1),
            Some("ac" | "co" | "com" | "edu" | "gov" | "ne" | "net" | "or" | "org")
        );
        let labels: Vec<&str> = host
            .rsplit('.')
            .take(if registry { 3 } else { 2 })
            .collect();
        Some(labels.join("."))
    };
    site(a).is_some_and(|left| Some(left) == site(b))
}

fn build_outbound_search_surface(event: &TraceEvent, include: impl Fn(&str) -> bool) -> String {
    let mut buf = event.path.clone();
    if let Some(ref q) = event.query {
        buf.push('?');
        buf.push_str(q);
    }
    buf.push('\n');
    for (k, v) in &event.req_headers {
        let name = k.to_ascii_lowercase();
        if include(&name) {
            buf.push_str(&name);
            buf.push(':');
            buf.push_str(v);
            buf.push('\n');
        }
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
    presented: &[&str],
    out: &mut Vec<TaintedSecret>,
) {
    let mut add = |raw: &str, label: &str, purpose: Purpose| {
        let trimmed = raw.trim();
        if trimmed.len() < 6 || out.iter().any(|s| s.raw == trimmed) {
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
            homes: std::iter::once(event.origin.clone()).collect(),
            purpose,
        });
    };

    let logged_in = sends_a_password(event);
    if let Some(json) = &event.resp_json {
        let is_credential = |object: &serde_json::Map<String, Value>, token: &str| {
            logged_in
                || describes_a_token(object)
                || (token.len() >= 8 && presented.iter().any(|value| value.contains(token)))
        };
        collect_sensitive_json_fields(json, &is_credential, &mut add, 0);
    }

    for (k, v) in &event.req_headers {
        let lower = k.to_ascii_lowercase();
        if lower == "authorization" {
            let token = v
                .strip_prefix("Bearer ")
                .or_else(|| v.strip_prefix("bearer "))
                .or_else(|| v.strip_prefix("Basic "))
                .unwrap_or(v);
            if token.len() >= 8 {
                add(token, "Authorization credential", Purpose::Private);
            }
        } else if matches!(lower.as_str(), "x-api-key" | "api-key" | "x-auth-token") && v.len() >= 8
        {
            add(v, "API key header", Purpose::Private);
        } else if lower == "cookie" {
            for pair in v.split(';') {
                if let Some((cname, cval)) = pair.trim().split_once('=') {
                    let cname_lower = cname.trim().to_ascii_lowercase();
                    let cval_trimmed = cval.trim();
                    let is_session_cookie = ["sess", "tok", "auth", "sid", "jwt", "csrf"]
                        .into_iter()
                        .any(|mark| cname_lower.contains(mark));
                    if (is_session_cookie && cval_trimmed.len() >= 8) || cval_trimmed.len() >= 16 {
                        add(cval_trimmed, "Cookie session token", Purpose::Private);
                    }
                }
            }
        }
    }

    for (k, v) in &event.resp_headers {
        if k.eq_ignore_ascii_case("set-cookie")
            && let Some(first_part) = v.split(';').next()
            && let Some((_, cval)) = first_part.trim().split_once('=')
            && cval.trim().len() >= 8
        {
            add(cval.trim(), "Set-Cookie session token", Purpose::Private);
        }
    }

    let headers = event.req_headers.iter().chain(event.resp_headers.iter());
    let bodies = [&event.req_body, &event.resp_body].into_iter().flatten();
    for text in headers.map(|(_, v)| v).chain(bodies) {
        for (label, re) in secret_token_regexes() {
            for m in re.find_iter(text) {
                add(m.as_str(), label, Purpose::Private);
            }
        }
    }

    if let Some(json) = &event.req_json {
        let mut keep = |raw: &str, label: &str, _: Purpose| add(raw, label, Purpose::Private);
        let is_credential = |_: &serde_json::Map<String, Value>, token: &str| {
            token.len() >= 8 && presented.iter().any(|value| value.contains(token))
        };
        collect_sensitive_json_fields(json, &is_credential, &mut keep, 0);
    }
}

/// A login, whose answer holds a credential whatever it is called.
fn sends_a_password(event: &TraceEvent) -> bool {
    let is_password = |key: &str| {
        matches!(
            normalized_key(key).as_str(),
            "password" | "passwd" | "clientsecret"
        )
    };
    match (&event.req_json, &event.req_body) {
        (Some(json), _) => json
            .as_object()
            .is_some_and(|map| map.keys().any(|key| is_password(key))),
        (None, Some(form)) => {
            url::form_urlencoded::parse(form.as_bytes()).any(|(key, _)| is_password(&key))
        }
        (None, None) => false,
    }
}

fn describes_a_token(object: &serde_json::Map<String, Value>) -> bool {
    object.keys().any(|key| {
        matches!(
            normalized_key(key).as_str(),
            "tokentype" | "expiresin" | "refreshtoken"
        )
    })
}

/// `is_credential` decides about a field that is only called `token`: it may as
/// well be a push registration or a cursor, which are sent on by design.
fn collect_sensitive_json_fields(
    val: &Value,
    is_credential: &dyn Fn(&serde_json::Map<String, Value>, &str) -> bool,
    add: &mut dyn FnMut(&str, &str, Purpose),
    depth: usize,
) {
    if depth > 16 {
        return;
    }
    match val {
        Value::Object(map) => {
            for (k, v) in map {
                if let Some(raw) = v.as_str() {
                    let key = normalized_key(k);
                    let purpose = match key.as_str() {
                        "token" => is_credential(map, raw).then_some(Purpose::Issued),
                        // `pi_1_secret_2`: a payment page gets it to send it to
                        // the provider.
                        "clientsecret" if raw.contains("_secret_") => Some(Purpose::HandedOn),
                        key if ISSUED_TOKEN_KEYS.contains(&key) => Some(Purpose::Issued),
                        key if SENSITIVE_JSON_KEYS.contains(&key) => Some(Purpose::Private),
                        _ => None,
                    };
                    if let Some(purpose) = purpose {
                        add(raw, &format!("JSON field `{k}`"), purpose);
                    }
                }
                collect_sensitive_json_fields(v, is_credential, add, depth + 1);
            }
        }
        Value::Array(arr) => {
            for item in arr {
                collect_sensitive_json_fields(item, is_credential, add, depth + 1);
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
    answered_ms: u64,
    status: u16,
    required_wait_ms: u64,
    from_header: bool,
    request: ConcreteRequest,
}

const DEFAULT_MIN_BACKOFF_MS: u64 = 500;

/// Identity of a request: a retry repeats all of it, while another page of the
/// same collection does not.
type RequestIdentity = (String, String, String, Option<String>, Option<String>);

fn monitor_retry_backoff(
    events: &[TraceEvent],
    findings: &mut Vec<CheckFinding>,
    sampled_ok: &mut usize,
) {
    let mut limits: FxHashMap<RequestIdentity, PendingBackoff> = FxHashMap::default();
    let last_start = events.iter().map(|e| e.timestamp_ms).max().unwrap_or(0);

    for event in events {
        let key = (
            event.origin.clone(),
            event.method.clone(),
            event.path.clone(),
            event.query.clone(),
            event.req_body.clone(),
        );

        // A request already under way when the refusal arrived is no retry.
        let retried = limits
            .get(&key)
            .filter(|pending| event.timestamp_ms >= pending.answered_ms);
        if let Some(pending) = retried {
            let elapsed_ms = event.timestamp_ms.saturating_sub(pending.answered_ms);
            if elapsed_ms < pending.required_wait_ms {
                let (source, severity) = if pending.from_header {
                    ("`Retry-After`", DiagnosticSeverity::Error)
                } else {
                    ("minimum backoff", DiagnosticSeverity::Warning)
                };
                findings.push(CheckFinding {
                    code: "V063".to_string(),
                    rule: "trace-retry-backoff-violation".to_string(),
                    category: CheckCategory::Trace,
                    severity,
                    verdict: FindingVerdict::Violated,
                    subject: format!("{} {}{}", event.method, event.origin, event.path),
                    message: format!(
                        "Client ignored HTTP {} {source} ({}ms) on `{} {}{}`: retried {elapsed_ms}ms after the response (step {} -> step {})",
                        pending.status,
                        pending.required_wait_ms,
                        event.method,
                        event.origin,
                        event.path,
                        pending.event_index,
                        event.index
                    ),
                    location: None,
                    fix_hint: Some(
                        "Wait for `Retry-After` and back off exponentially before retrying."
                            .to_string(),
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
                                expected_note: None,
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
                        script: None,
                    }),
                });
            } else {
                *sampled_ok += 1;
            }
            limits.remove(&key);
        }

        let header_wait = event
            .resp_header("retry-after")
            .filter(|_| matches!(event.status, 429 | 503 | 529))
            .and_then(|raw| parse_retry_after_ms(raw, event.end_ms()));
        let wait = match (header_wait, event.status) {
            (Some(ms), _) => Some((ms, true)),
            (None, 429 | 529) => Some((DEFAULT_MIN_BACKOFF_MS, false)),
            _ => None,
        };
        if let Some((required_wait_ms, from_header)) = wait {
            limits.insert(
                key,
                PendingBackoff {
                    event_index: event.index,
                    answered_ms: event.end_ms(),
                    status: event.status,
                    required_wait_ms,
                    from_header,
                    request: event.to_concrete_request(),
                },
            );
        }
    }
    *sampled_ok += limits
        .values()
        .filter(|pending| last_start >= pending.answered_ms)
        .count();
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
    sampled_ok: &mut usize,
) {
    let mut deleted_sessions: FxHashMap<String, (usize, u64, ConcreteRequest)> =
        FxHashMap::default();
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
                let res = match &event.req_json {
                    Some(request) => check_sse_exchange(ai_proto, body.as_bytes(), request),
                    None => check_sse_stream(ai_proto, body.as_bytes(), &empty_schemas),
                };
                *sampled_ok += res.sampled_ok;
                for mut f in res.findings {
                    f.code = "V064".to_string();
                    f.category = CheckCategory::Trace;
                    f.subject = format!("trace[{}]:{}", event.index, f.subject);
                    if f.counterexample.is_none() && f.verdict == FindingVerdict::Violated {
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
                deleted_sessions
                    .entry(sid.clone())
                    .or_insert_with(|| (event.index, event.end_ms(), event.to_concrete_request()));
                continue;
            }

            let deleted = event
                .session_id
                .as_ref()
                .and_then(|sid| Some((sid, deleted_sessions.get(sid)?)))
                .filter(|(_, (_, ended, _))| event.timestamp_ms >= *ended);
            if deleted.is_some() && event.status == 404 {
                *sampled_ok += 1;
            }
            if let Some((sid, (del_idx, _, del_req))) = deleted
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
                        script: None,
                    }),
                });
            }

            // JSON-RPC request/response `id` bijection (supporting both JSON and `text/event-stream` SSE responses!)
            if let Some(ref req_j) = event.req_json
                && let Some(req_id) = req_j.get("id")
                && req_j.get("method").is_some()
                && (200..300).contains(&event.status)
            {
                let is_sse_resp = event
                    .resp_header("content-type")
                    .is_some_and(|ct| ct.to_ascii_lowercase().contains("text/event-stream"));

                if let Some(ref resp_j) = event.resp_json {
                    check_mcp_rpc_id_match(event, req_id, resp_j.get("id"), findings, sampled_ok);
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
                            *sampled_ok += 1;
                        } else {
                            let first_other = rpc_responses.first().and_then(|r| r.get("id"));
                            check_mcp_rpc_id_match(
                                event,
                                req_id,
                                first_other,
                                findings,
                                sampled_ok,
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
    sampled_ok: &mut usize,
) {
    match resp_id_opt {
        Some(resp_id) if id_to_key(req_id) == id_to_key(resp_id) => {
            *sampled_ok += 1;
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
    sampled_ok: &mut usize,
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

        for entity in &entities {
            for obj in extract_envelope_objects(resp_json, entity.name.as_str()) {
                if !track::relates(event, obj, entity.name.as_str()) {
                    continue;
                }
                for field in &entity.fields {
                    let Some(val) = obj.get(field.name.as_str()) else {
                        continue;
                    };
                    if val.is_null() {
                        if field.nullable {
                            *sampled_ok += 1;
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
                                    *sampled_ok += 1;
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
                                    *sampled_ok += 1;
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
    let segments = |s: &str| -> Vec<String> {
        s.split('/')
            .filter(|p| !p.is_empty())
            .map(str::to_string)
            .collect()
    };
    let (actual, pattern) = (segments(actual), segments(pattern));
    actual.len() == pattern.len()
        && actual
            .iter()
            .zip(&pattern)
            .all(|(a, p)| param_name(p).is_some() || p == "*" || a == p)
}

fn param_name(segment: &str) -> Option<&str> {
    segment
        .strip_prefix(':')
        .or_else(|| segment.strip_prefix('{')?.strip_suffix('}'))
}

/// Path parameters of a path that matches `pattern`.
fn path_params(actual: &str, pattern: &str) -> Vec<(String, String)> {
    let split = |s: &str| -> Vec<String> {
        s.split('/')
            .filter(|p| !p.is_empty())
            .map(str::to_string)
            .collect()
    };
    split(pattern)
        .iter()
        .zip(split(actual))
        .filter_map(|(p, value)| Some((param_name(p)?.to_string(), value)))
        .collect()
}

/// Parse a duration (`"500us"`, `"500ms"`, `"5s"`, `"5m"`, `"1h"`, `"2d"`) into milliseconds.
#[must_use]
pub fn parse_duration_ms(raw: &str) -> Option<u64> {
    let raw = raw.trim();
    if let Ok(duration) = ferrimock::config::response::parse_duration(raw) {
        return u64::try_from(duration.as_millis()).ok();
    }
    [('m', 60_000u64), ('h', 3_600_000), ('d', 86_400_000)]
        .into_iter()
        .find_map(|(unit, factor)| {
            raw.strip_suffix(unit)?
                .trim()
                .parse::<u64>()
                .ok()?
                .checked_mul(factor)
        })
}

/// Evaluate a trace predicate (`&&`/`and`, `||`/`or`, `!`/`not`, parentheses,
/// comparisons, `in [...]`, `is defined`, `METHOD /path`, tool and MCP method
/// names) against one [`TraceEvent`].
///
/// `false` when the predicate does not parse or talks about a field the event
/// does not have.
#[must_use]
pub fn matches_trace_predicate(expr: &str, ev: &TraceEvent) -> bool {
    predicate::parse(expr).is_ok_and(|parsed| parsed.eval(ev) == Some(true))
}
