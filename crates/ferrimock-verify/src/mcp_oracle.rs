//! MCP 2025-11-25 protocol conformance & security oracle (`MCP-01..09`).
//!
//! Supports both Streamable HTTP ([`McpTarget::Http`]) and newline-delimited
//! JSON-RPC stdio subprocesses ([`McpTarget::Stdio`]) via a unified async
//! transport abstraction, plus offline static manifest security linting via
//! [`lint_mcp_manifest_security`].

use std::collections::{BTreeMap, BTreeSet};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ferrimock::mcp::SUPPORTED_PROTOCOL_VERSIONS;
use ferrimock::mcp::manifest::McpManifest;
use ferrimock::mcp::protocol::{
    ERR_INTERNAL, ERR_INVALID_PARAMS, ERR_INVALID_REQUEST, ERR_METHOD_NOT_FOUND, ERR_PARSE,
    ERR_RESOURCE_NOT_FOUND, McpPromptDef, McpResourceDef, McpResourceTemplateDef, McpToolDef,
    id_to_key,
};
use ferrimock::spec::validate::{ValidationDirection, validate_value_against_json_schema};
use ferrimock::streaming::SseFrameParser;
use ferrimock::types::SseMessage;
use rustc_hash::{FxHashMap, FxHashSet};
use serde::de::DeserializeOwned;
use serde_json::{Map as JsonMap, Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

use crate::report::CheckReport;
use crate::schema_witness::{SchemaExpr, check_subtype, generate_witness};
use crate::verdict::{
    CheckCategory, CheckConfig, CheckFinding, ConcreteRequest, Counterexample, DiagnosticSeverity,
    FindingVerdict, TraceStep,
};

const MAX_PAGINATION_PAGES: usize = 256;
const DEFAULT_SCHEMA_WITNESS_MAX_STATES: usize = 4_096;

/// Target MCP server transport.
#[derive(Debug, Clone)]
pub enum McpTarget {
    /// Streamable HTTP MCP endpoint (`POST` / `GET` SSE / `DELETE`).
    Http {
        url: String,
        headers: Vec<(String, String)>,
    },
    /// Local newline-delimited JSON-RPC 2.0 MCP child process over `stdin`/`stdout`.
    Stdio { command: String, args: Vec<String> },
}

/// Configuration for [`check_mcp_server`].
#[derive(Debug, Clone)]
pub struct McpCheckConfig {
    /// Transport and endpoint/command of the MCP server under test.
    pub target: McpTarget,
    /// Optional expected [`McpManifest`] for `MCP-09` differential mock-vs-live checks.
    pub manifest: Option<Arc<McpManifest>>,
    /// When `true` (default), skip invoking tools marked `annotations.destructiveHint: true`.
    pub safe: bool,
    /// When `true`, tighten optional/advisory conformance checks to strict errors.
    pub strict: bool,
    /// Per-request / per-probe timeout in milliseconds (default `5_000`).
    pub timeout_ms: u64,
}

impl McpCheckConfig {
    /// Build a Streamable HTTP check configuration with safe defaults (`safe: true`).
    #[must_use]
    pub fn http(url: impl Into<String>) -> Self {
        Self {
            target: McpTarget::Http {
                url: url.into(),
                headers: Vec::new(),
            },
            manifest: None,
            safe: true,
            strict: false,
            timeout_ms: 5_000,
        }
    }

    /// Build a stdio child-process check configuration with safe defaults (`safe: true`).
    #[must_use]
    pub fn stdio(command: impl Into<String>, args: Vec<String>) -> Self {
        Self {
            target: McpTarget::Stdio {
                command: command.into(),
                args,
            },
            manifest: None,
            safe: true,
            strict: false,
            timeout_ms: 5_000,
        }
    }
}

// ============================================================================
// Unified Async MCP Transport Abstraction (Streamable HTTP + Stdio)
// ============================================================================

#[derive(Debug)]
enum TransportError {
    Eof(String),
    Timeout(String),
    Io(String),
    InvalidJson(String),
}

impl std::fmt::Display for TransportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Eof(m) | Self::Timeout(m) | Self::Io(m) | Self::InvalidJson(m) => f.write_str(m),
        }
    }
}

#[derive(Debug)]
struct RpcCallReply {
    http_status: Option<u16>,
    headers: FxHashMap<String, String>,
    rpc_payload: Option<Value>,
    raw_body: String,
    sse_frames: Vec<SseMessage>,
}

#[derive(Debug)]
struct RawHttpReply {
    status: u16,
    body: String,
}

#[derive(Debug, Clone, Copy)]
enum SessionOverride<'a> {
    UseCurrent,
    Explicit(Option<&'a str>),
}

#[derive(Debug, Clone, Copy)]
enum ProtoOverride<'a> {
    UseNegotiated,
    Omit,
    Explicit(&'a str),
}

#[derive(Debug)]
struct SseGetOutcome {
    status: u16,
    content_type: String,
    frames: Vec<SseMessage>,
}

struct HttpMcpClient {
    client: reqwest::Client,
    url: String,
    extra_headers: Vec<(String, String)>,
    session_id: Option<String>,
    protocol_version: Option<String>,
    timeout: Duration,
    next_id: u64,
}

impl HttpMcpClient {
    fn new(
        url: String,
        extra_headers: Vec<(String, String)>,
        timeout: Duration,
    ) -> Result<Self, TransportError> {
        let client = reqwest::Client::builder()
            .timeout(timeout)
            .build()
            .map_err(|e| TransportError::Io(format!("Failed to build HTTP client: {e}")))?;
        Ok(Self {
            client,
            url,
            extra_headers,
            session_id: None,
            protocol_version: None,
            timeout,
            next_id: 1,
        })
    }

    fn alloc_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        id
    }

    async fn send_rpc_with_overrides(
        &self,
        payload: &Value,
        expected_id: Option<&Value>,
        session_override: SessionOverride<'_>,
        proto_override: ProtoOverride<'_>,
    ) -> Result<RpcCallReply, TransportError> {
        let proto = match proto_override {
            ProtoOverride::UseNegotiated => self.protocol_version.as_deref(),
            ProtoOverride::Omit => None,
            ProtoOverride::Explicit(p) => Some(p),
        };
        let sid = match session_override {
            SessionOverride::Explicit(ov) => ov,
            SessionOverride::UseCurrent => self.session_id.as_deref(),
        };

        let mut req = self
            .client
            .post(&self.url)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .header(
                reqwest::header::ACCEPT,
                "application/json, text/event-stream",
            );
        if let Some(p) = proto {
            req = req.header("mcp-protocol-version", p);
        }
        if let Some(s) = sid {
            req = req.header("mcp-session-id", s);
        }
        for (k, v) in &self.extra_headers {
            req = req.header(k.as_str(), v.as_str());
        }

        let mut resp = req.body(payload.to_string()).send().await.map_err(|e| {
            if e.is_timeout() {
                TransportError::Timeout(format!("HTTP POST {} timed out: {e}", self.url))
            } else {
                TransportError::Io(format!("HTTP POST {} failed: {e}", self.url))
            }
        })?;

        let status = resp.status().as_u16();
        let headers = collect_response_headers(resp.headers());
        let content_type = headers
            .get("content-type")
            .map_or("", String::as_str)
            .to_ascii_lowercase();

        if content_type.contains("text/event-stream") {
            // Read incrementally via `resp.chunk().await` with per-chunk timeout,
            // stopping immediately once the matching JSON-RPC response arrives so
            // long-lived SSE POST streams never hang.
            let mut parser = SseFrameParser::default();
            let mut frames: Vec<SseMessage> = Vec::new();
            let mut raw_body = String::new();
            let stream_budget = if expected_id.is_some() {
                self.timeout
            } else {
                self.timeout.min(Duration::from_millis(250))
            };
            let deadline = tokio::time::Instant::now() + stream_budget;
            let per_chunk_cap = Duration::from_millis(500).min(stream_budget);
            let mut rpc_payload: Option<Value> = None;

            loop {
                let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
                if remaining.is_zero() {
                    break;
                }
                let wait = remaining.min(per_chunk_cap);
                match tokio::time::timeout(wait, resp.chunk()).await {
                    Ok(Ok(Some(bytes))) => {
                        let chunk_str = String::from_utf8_lossy(&bytes);
                        raw_body.push_str(&chunk_str);
                        let new_frames = parser.push(&chunk_str);
                        if !new_frames.is_empty() {
                            frames.extend(new_frames);
                            if let Some(found) = extract_matching_rpc_from_sse(&frames, expected_id)
                            {
                                rpc_payload = Some(found);
                                break;
                            }
                        }
                    }
                    Ok(Ok(None)) => {
                        // Clean EOF: flush any trailing frame without final blank line.
                        let tail = parser.push("\n\n");
                        if !tail.is_empty() {
                            frames.extend(tail);
                        }
                        break;
                    }
                    Ok(Err(e)) => {
                        if frames.is_empty() {
                            return Err(TransportError::Io(format!(
                                "Failed reading SSE HTTP chunk: {e}"
                            )));
                        }
                        break;
                    }
                    Err(_) => {
                        // Per-chunk timeout: if we already have frames or overall deadline expired, stop.
                        if expected_id.is_none()
                            || tokio::time::Instant::now() >= deadline
                            || extract_rpc_from_sse(&frames, expected_id).is_some()
                        {
                            break;
                        }
                    }
                }
            }

            if rpc_payload.is_none() {
                rpc_payload = extract_rpc_from_sse(&frames, expected_id);
            }

            return Ok(RpcCallReply {
                http_status: Some(status),
                headers,
                rpc_payload,
                raw_body,
                sse_frames: frames,
            });
        }

        let raw_body = resp
            .text()
            .await
            .map_err(|e| TransportError::Io(format!("Failed reading HTTP body: {e}")))?;

        let trimmed = raw_body.trim();
        if trimmed.is_empty() {
            return Ok(RpcCallReply {
                http_status: Some(status),
                headers,
                rpc_payload: None,
                raw_body,
                sse_frames: Vec::new(),
            });
        }

        let rpc_payload = serde_json::from_str::<Value>(trimmed).ok();
        Ok(RpcCallReply {
            http_status: Some(status),
            headers,
            rpc_payload,
            raw_body,
            sse_frames: Vec::new(),
        })
    }

    async fn send_raw(
        &self,
        method: reqwest::Method,
        custom_headers: &[(&str, &str)],
        body: Option<&str>,
    ) -> Result<RawHttpReply, TransportError> {
        let mut req = self.client.request(method, &self.url);
        for (k, v) in &self.extra_headers {
            req = req.header(k.as_str(), v.as_str());
        }
        for (k, v) in custom_headers {
            req = req.header(*k, *v);
        }
        if let Some(b) = body {
            req = req.body(b.to_string());
        }

        let resp = req.send().await.map_err(|e| {
            if e.is_timeout() {
                TransportError::Timeout(format!("Raw HTTP request timed out: {e}"))
            } else {
                TransportError::Io(format!("Raw HTTP request failed: {e}"))
            }
        })?;

        let status = resp.status().as_u16();
        let body = resp
            .text()
            .await
            .map_err(|e| TransportError::Io(format!("Failed reading raw HTTP body: {e}")))?;

        Ok(RawHttpReply { status, body })
    }

    async fn probe_sse_get(
        &self,
        last_event_id: Option<&str>,
    ) -> Result<SseGetOutcome, TransportError> {
        let mut req = self
            .client
            .get(&self.url)
            .header(reqwest::header::ACCEPT, "text/event-stream");
        if let Some(ref proto) = self.protocol_version {
            req = req.header("mcp-protocol-version", proto);
        }
        if let Some(ref sid) = self.session_id {
            req = req.header("mcp-session-id", sid);
        }
        if let Some(last_id) = last_event_id {
            req = req.header("last-event-id", last_id);
        }
        for (k, v) in &self.extra_headers {
            req = req.header(k.as_str(), v.as_str());
        }

        let mut resp = req
            .send()
            .await
            .map_err(|e| TransportError::Io(format!("GET SSE probe failed: {e}")))?;
        let status = resp.status().as_u16();
        let content_type = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();

        if status != 200
            || !content_type
                .to_ascii_lowercase()
                .contains("text/event-stream")
        {
            return Ok(SseGetOutcome {
                status,
                content_type,
                frames: Vec::new(),
            });
        }

        let mut parser = SseFrameParser::default();
        let mut frames = Vec::new();
        let probe_window = Duration::from_millis(self.timeout.as_millis().min(150) as u64);
        let deadline = tokio::time::Instant::now() + probe_window;

        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                break;
            }
            match tokio::time::timeout(remaining, resp.chunk()).await {
                Ok(Ok(Some(bytes))) => {
                    let chunk_str = String::from_utf8_lossy(&bytes);
                    frames.extend(parser.push(&chunk_str));
                }
                Ok(Ok(None) | Err(_)) | Err(_) => break,
            }
        }
        frames.extend(parser.push("\n\n"));

        Ok(SseGetOutcome {
            status,
            content_type,
            frames,
        })
    }
}

struct StdioMcpClient {
    _child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    timeout: Duration,
    next_id: u64,
}

impl StdioMcpClient {
    fn spawn(command: &str, args: &[String], timeout: Duration) -> Result<Self, TransportError> {
        let mut child = Command::new(command)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| {
                TransportError::Io(format!("Failed to spawn stdio MCP server `{command}`: {e}"))
            })?;

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| TransportError::Io("Failed to capture child stdin".to_string()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| TransportError::Io("Failed to capture child stdout".to_string()))?;

        Ok(Self {
            _child: child,
            stdin,
            stdout: BufReader::new(stdout),
            timeout,
            next_id: 1,
        })
    }

    fn alloc_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        id
    }

    async fn send_line(&mut self, line: &str) -> Result<(), TransportError> {
        let payload = format!("{line}\n");
        self.stdin
            .write_all(payload.as_bytes())
            .await
            .map_err(|e| TransportError::Eof(format!("Failed writing to stdio MCP stdin: {e}")))?;
        self.stdin
            .flush()
            .await
            .map_err(|e| TransportError::Eof(format!("Failed flushing stdio MCP stdin: {e}")))?;
        Ok(())
    }

    async fn read_rpc_response(
        &mut self,
        expected_id: &Value,
    ) -> Result<RpcCallReply, TransportError> {
        let expected_key = id_to_key(expected_id);
        let deadline = tokio::time::Instant::now() + self.timeout;
        let mut line = String::new();

        loop {
            line.clear();
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return Err(TransportError::Timeout(
                    "Timed out waiting for stdio MCP JSON-RPC response".to_string(),
                ));
            }
            let read_res = tokio::time::timeout(remaining, self.stdout.read_line(&mut line)).await;
            match read_res {
                Err(_) => {
                    return Err(TransportError::Timeout(
                        "Timed out waiting for stdio MCP JSON-RPC response".to_string(),
                    ));
                }
                Ok(Err(e)) => {
                    return Err(TransportError::Io(format!(
                        "Error reading stdio MCP stdout: {e}"
                    )));
                }
                Ok(Ok(0)) => {
                    return Err(TransportError::Eof(
                        "Stdio MCP server closed stdout unexpectedly (EOF)".to_string(),
                    ));
                }
                Ok(Ok(_)) => {
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    let parsed: Value = serde_json::from_str(trimmed).map_err(|e| {
                        TransportError::InvalidJson(format!(
                            "Non-JSON line from stdio MCP server: {e} ({trimmed})"
                        ))
                    })?;
                    let is_resp = parsed.get("result").is_some() || parsed.get("error").is_some();
                    if !is_resp {
                        // Skip server-initiated notifications while awaiting our reply.
                        continue;
                    }
                    let matches_id = parsed
                        .get("id")
                        .is_some_and(|got| !got.is_null() && id_to_key(got) == expected_key);
                    if matches_id {
                        return Ok(RpcCallReply {
                            http_status: None,
                            headers: FxHashMap::default(),
                            rpc_payload: Some(parsed),
                            raw_body: trimmed.to_string(),
                            sse_frames: Vec::new(),
                        });
                    }
                }
            }
        }
    }

    async fn read_any_rpc_response(&mut self) -> Result<RpcCallReply, TransportError> {
        let deadline = tokio::time::Instant::now() + self.timeout;
        let mut line = String::new();

        loop {
            line.clear();
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return Err(TransportError::Timeout(
                    "Timed out waiting for stdio MCP JSON-RPC error response".to_string(),
                ));
            }
            let read_res = tokio::time::timeout(remaining, self.stdout.read_line(&mut line)).await;
            match read_res {
                Err(_) => {
                    return Err(TransportError::Timeout(
                        "Timed out waiting for stdio MCP JSON-RPC error response".to_string(),
                    ));
                }
                Ok(Err(e)) => {
                    return Err(TransportError::Io(format!(
                        "Error reading stdio MCP stdout: {e}"
                    )));
                }
                Ok(Ok(0)) => {
                    return Err(TransportError::Eof(
                        "Stdio MCP server closed stdout unexpectedly (EOF)".to_string(),
                    ));
                }
                Ok(Ok(_)) => {
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    let parsed: Value = serde_json::from_str(trimmed).map_err(|e| {
                        TransportError::InvalidJson(format!(
                            "Non-JSON line from stdio MCP server: {e} ({trimmed})"
                        ))
                    })?;
                    let is_resp = parsed.get("result").is_some() || parsed.get("error").is_some();
                    if is_resp {
                        return Ok(RpcCallReply {
                            http_status: None,
                            headers: FxHashMap::default(),
                            rpc_payload: Some(parsed),
                            raw_body: trimmed.to_string(),
                            sse_frames: Vec::new(),
                        });
                    }
                }
            }
        }
    }
}

enum McpTransport {
    Http(HttpMcpClient),
    Stdio(Box<StdioMcpClient>),
}

impl McpTransport {
    fn target_label(&self) -> String {
        match self {
            Self::Http(h) => h.url.clone(),
            Self::Stdio(_) => "stdio://mcp".to_string(),
        }
    }

    fn alloc_id(&mut self) -> u64 {
        match self {
            Self::Http(h) => h.alloc_id(),
            Self::Stdio(s) => s.alloc_id(),
        }
    }

    async fn call_rpc(
        &mut self,
        method: &str,
        params: Value,
    ) -> Result<(u64, RpcCallReply), TransportError> {
        let id = self.alloc_id();
        let req = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        let id_val = json!(id);
        let reply = match self {
            Self::Http(h) => {
                h.send_rpc_with_overrides(
                    &req,
                    Some(&id_val),
                    SessionOverride::UseCurrent,
                    ProtoOverride::UseNegotiated,
                )
                .await?
            }
            Self::Stdio(s) => {
                s.send_line(&req.to_string()).await?;
                s.read_rpc_response(&id_val).await?
            }
        };
        Ok((id, reply))
    }

    async fn send_notification(
        &mut self,
        method: &str,
        params: Value,
    ) -> Result<Option<RpcCallReply>, TransportError> {
        let req = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        });
        match self {
            Self::Http(h) => {
                let r = h
                    .send_rpc_with_overrides(
                        &req,
                        None,
                        SessionOverride::UseCurrent,
                        ProtoOverride::UseNegotiated,
                    )
                    .await?;
                Ok(Some(r))
            }
            Self::Stdio(s) => {
                s.send_line(&req.to_string()).await?;
                Ok(None)
            }
        }
    }

    fn as_http(&self) -> Option<&HttpMcpClient> {
        match self {
            Self::Http(h) => Some(h),
            Self::Stdio(_) => None,
        }
    }

    fn as_http_mut(&mut self) -> Option<&mut HttpMcpClient> {
        match self {
            Self::Http(h) => Some(h),
            Self::Stdio(_) => None,
        }
    }

    fn as_stdio_mut(&mut self) -> Option<&mut StdioMcpClient> {
        match self {
            Self::Stdio(s) => Some(s),
            Self::Http(_) => None,
        }
    }
}

fn collect_response_headers(headers: &reqwest::header::HeaderMap) -> FxHashMap<String, String> {
    let mut map = FxHashMap::default();
    for (k, v) in headers {
        if let Ok(s) = v.to_str() {
            map.insert(k.as_str().to_ascii_lowercase(), s.to_string());
        }
    }
    map
}

fn extract_matching_rpc_from_sse(
    frames: &[SseMessage],
    expected_id: Option<&Value>,
) -> Option<Value> {
    let want = expected_id.map(id_to_key)?;
    for frame in frames {
        let data = frame.data.trim();
        if data.is_empty() {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(data) else {
            continue;
        };
        if val.get("result").is_none() && val.get("error").is_none() {
            continue;
        }
        if let Some(got) = val.get("id")
            && !got.is_null()
            && id_to_key(got) == want
        {
            return Some(val);
        }
    }
    None
}

fn extract_rpc_from_sse(frames: &[SseMessage], expected_id: Option<&Value>) -> Option<Value> {
    if let Some(matched) = extract_matching_rpc_from_sse(frames, expected_id) {
        return Some(matched);
    }
    let mut fallback: Option<Value> = None;
    for frame in frames {
        let data = frame.data.trim();
        if data.is_empty() {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(data) else {
            continue;
        };
        if val.get("result").is_none() && val.get("error").is_none() {
            continue;
        }
        fallback = Some(val);
    }
    fallback
}

fn mcp_finding(
    code: &str,
    rule: &str,
    severity: DiagnosticSeverity,
    subject: impl Into<String>,
    message: impl Into<String>,
    fix_hint: Option<&str>,
    counterexample: Option<Counterexample>,
) -> CheckFinding {
    CheckFinding {
        code: code.to_string(),
        rule: rule.to_string(),
        category: CheckCategory::Mcp,
        severity,
        verdict: FindingVerdict::Violated,
        subject: subject.into(),
        message: message.into(),
        location: None,
        fix_hint: fix_hint.map(str::to_string),
        counterexample,
    }
}

fn mcp_unchecked_finding(
    code: &str,
    rule: &str,
    severity: DiagnosticSeverity,
    subject: impl Into<String>,
    message: impl Into<String>,
    fix_hint: Option<&str>,
) -> CheckFinding {
    CheckFinding {
        code: code.to_string(),
        rule: rule.to_string(),
        category: CheckCategory::Mcp,
        severity,
        verdict: FindingVerdict::Unchecked,
        subject: subject.into(),
        message: message.into(),
        location: None,
        fix_hint: fix_hint.map(str::to_string),
        counterexample: None,
    }
}

// ============================================================================
// Public Entry Point: `check_mcp_server` (`MCP-01..09`)
// ============================================================================

/// Execute the full MCP 2025-11-25 conformance and security oracle (`MCP-01..09`)
/// against a live Streamable HTTP or stdio MCP server.
pub async fn check_mcp_server(cfg: &McpCheckConfig) -> CheckReport {
    let start = Instant::now();
    let report_cfg = CheckConfig::default().with_rules(vec![CheckCategory::Mcp]);
    let mut findings: Vec<CheckFinding> = Vec::new();
    let mut proved_count = 0usize;
    let timeout = Duration::from_millis(cfg.timeout_ms.max(100));

    let mut transport = match &cfg.target {
        McpTarget::Http { url, headers } => {
            match HttpMcpClient::new(url.clone(), headers.clone(), timeout) {
                Ok(h) => McpTransport::Http(h),
                Err(e) => {
                    findings.push(mcp_finding(
                        "MCP-01",
                        "mcp-transport-init-failed",
                        DiagnosticSeverity::Error,
                        url.clone(),
                        e.to_string(),
                        None,
                        None,
                    ));
                    let elapsed = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
                    return CheckReport::from_parts(
                        findings,
                        proved_count,
                        0,
                        elapsed,
                        &report_cfg,
                    );
                }
            }
        }
        McpTarget::Stdio { command, args } => match StdioMcpClient::spawn(command, args, timeout) {
            Ok(s) => McpTransport::Stdio(Box::new(s)),
            Err(e) => {
                findings.push(mcp_finding(
                    "MCP-01",
                    "mcp-transport-init-failed",
                    DiagnosticSeverity::Error,
                    command.clone(),
                    e.to_string(),
                    Some("Verify the stdio MCP server binary exists and is executable."),
                    None,
                ));
                let elapsed = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
                return CheckReport::from_parts(findings, proved_count, 0, elapsed, &report_cfg);
            }
        },
    };

    // ------------------------------------------------------------------
    // MCP-01: Lifecycle & Version Negotiation
    // ------------------------------------------------------------------
    let init_state = run_mcp_01(&mut transport, cfg, &mut findings, &mut proved_count).await;
    let Some(init_info) = init_state else {
        let elapsed = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
        return CheckReport::from_parts(findings, proved_count, 0, elapsed, &report_cfg);
    };

    // ------------------------------------------------------------------
    // MCP-02: Streamable HTTP Framing & Accept Negotiation (and stdio error probes)
    // ------------------------------------------------------------------
    run_mcp_02(&mut transport, &init_info, &mut findings, &mut proved_count).await;

    // ------------------------------------------------------------------
    // MCP-03: Session Enforcement & DELETE Use-After-Free
    // ------------------------------------------------------------------
    run_mcp_03(
        &mut transport,
        &init_info,
        cfg,
        &mut findings,
        &mut proved_count,
    )
    .await;

    // ------------------------------------------------------------------
    // MCP-05: Catalog & Draft 2020-12 Schema Meta-Validation
    // ------------------------------------------------------------------
    let live_manifest = run_mcp_05(
        &mut transport,
        &init_info,
        cfg,
        &mut findings,
        &mut proved_count,
    )
    .await;

    // ------------------------------------------------------------------
    // MCP-06: Tool Negative/Security Fuzzing & Structured Output Oracle
    // ------------------------------------------------------------------
    let mut sse_event_ids_seen: Vec<String> = Vec::new();
    run_mcp_06(
        &mut transport,
        &init_info,
        &live_manifest.tools,
        cfg,
        &mut sse_event_ids_seen,
        &mut findings,
        &mut proved_count,
    )
    .await;

    // ------------------------------------------------------------------
    // MCP-04: SSE Resumability (`Last-Event-ID`)
    // (Executed after MCP-06 so session event buffers have live events when supported)
    // ------------------------------------------------------------------
    run_mcp_04(
        &transport,
        &sse_event_ids_seen,
        &mut findings,
        &mut proved_count,
    )
    .await;

    // ------------------------------------------------------------------
    // MCP-07: Resources, Prompts & Unknown Capabilities
    // ------------------------------------------------------------------
    run_mcp_07(
        &mut transport,
        &live_manifest,
        cfg,
        &mut findings,
        &mut proved_count,
    )
    .await;

    // ------------------------------------------------------------------
    // MCP-08: Agentic Security — Static Tool-Poisoning + Dynamic Rug-Pull
    // ------------------------------------------------------------------
    let static_sec_findings = lint_mcp_manifest_security(&live_manifest);
    if static_sec_findings.is_empty() {
        proved_count += 1;
    } else {
        findings.extend(static_sec_findings);
    }
    run_mcp_08_rug_pull(
        &mut transport,
        &live_manifest.tools,
        &mut findings,
        &mut proved_count,
    )
    .await;

    // ------------------------------------------------------------------
    // MCP-09: Differential Mock-vs-Live MCP Check
    // ------------------------------------------------------------------
    if let Some(ref expected) = cfg.manifest {
        run_mcp_09(expected, &live_manifest, &mut findings, &mut proved_count);
    }

    // Best-effort cleanup of primary HTTP session.
    if let Some(http) = transport.as_http()
        && let Some(ref sid) = http.session_id
    {
        let mut del_headers: Vec<(&str, &str)> = vec![("mcp-session-id", sid.as_str())];
        if let Some(ref proto) = http.protocol_version {
            del_headers.push(("mcp-protocol-version", proto.as_str()));
        }
        let _ = http
            .send_raw(reqwest::Method::DELETE, &del_headers, None)
            .await;
    }

    let elapsed = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
    CheckReport::from_parts(findings, proved_count, 0, elapsed, &report_cfg)
}

struct InitInfo {
    protocol_version: String,
    server_name: Option<String>,
    server_version: Option<String>,
    instructions: Option<String>,
    session_id: Option<String>,
}

impl InitInfo {
    fn supports_protocol_version_header(&self) -> bool {
        // `MCP-Protocol-Version` header validation became normative in 2025-06-18+.
        self.protocol_version.as_str() != "2025-03-26"
    }

    fn supports_structured_output(&self) -> bool {
        self.protocol_version.as_str() != "2025-03-26"
    }
}

// ============================================================================
// MCP-01: Lifecycle & Version Negotiation
// ============================================================================

async fn run_mcp_01(
    transport: &mut McpTransport,
    cfg: &McpCheckConfig,
    findings: &mut Vec<CheckFinding>,
    proved_count: &mut usize,
) -> Option<InitInfo> {
    let target = transport.target_label();
    let params = json!({
        "protocolVersion": "2025-11-25",
        "capabilities": {},
        "clientInfo": {
            "name": "ferrimock-verify-mcp-oracle",
            "version": env!("CARGO_PKG_VERSION"),
        }
    });

    // Initial `initialize` POST MUST NOT carry `mcp-protocol-version` header
    // (because `http.protocol_version` starts as `None`).
    let (_, reply) = match transport.call_rpc("initialize", params).await {
        Ok(r) => r,
        Err(err) => {
            findings.push(mcp_finding(
                "MCP-01",
                "mcp-initialize-failed",
                DiagnosticSeverity::Error,
                target,
                format!("MCP `initialize` handshake failed: {err}"),
                Some("Ensure the MCP server accepts JSON-RPC `initialize` requests."),
                None,
            ));
            return None;
        }
    };

    if let Some(status) = reply.http_status
        && status != 200
    {
        findings.push(mcp_finding(
            "MCP-01",
            "mcp-initialize-http-status",
            DiagnosticSeverity::Error,
            target.clone(),
            format!("Expected HTTP 200 for `initialize`, got HTTP {status}"),
            None,
            None,
        ));
        return None;
    }

    let Some(rpc) = reply.rpc_payload else {
        findings.push(mcp_finding(
            "MCP-01",
            "mcp-initialize-empty",
            DiagnosticSeverity::Error,
            target,
            "MCP `initialize` returned empty or non-JSON body",
            None,
            None,
        ));
        return None;
    };

    if let Some(err) = rpc.get("error") {
        findings.push(mcp_finding(
            "MCP-01",
            "mcp-initialize-rpc-error",
            DiagnosticSeverity::Error,
            target,
            format!("MCP `initialize` returned JSON-RPC error: {err}"),
            None,
            None,
        ));
        return None;
    }

    let Some(result) = rpc.get("result").and_then(Value::as_object) else {
        findings.push(mcp_finding(
            "MCP-01",
            "mcp-initialize-missing-result",
            DiagnosticSeverity::Error,
            target,
            "MCP `initialize` response is missing `result` object",
            None,
            None,
        ));
        return None;
    };

    let negotiated = match result.get("protocolVersion").and_then(Value::as_str) {
        Some(v) if !v.is_empty() => {
            if SUPPORTED_PROTOCOL_VERSIONS.contains(&v) {
                *proved_count += 1;
            } else {
                findings.push(mcp_finding(
                    "MCP-01",
                    "mcp-unsupported-protocol-version",
                    if cfg.strict {
                        DiagnosticSeverity::Error
                    } else {
                        DiagnosticSeverity::Warning
                    },
                    target.clone(),
                    format!(
                        "Server negotiated unrecognized MCP protocolVersion `{v}` (expected one of {SUPPORTED_PROTOCOL_VERSIONS:?})"
                    ),
                    Some("Negotiate a supported MCP specification version (2025-11-25, 2025-06-18, or 2025-03-26)."),
                    None,
                ));
            }
            v.to_string()
        }
        _ => {
            findings.push(mcp_finding(
                "MCP-01",
                "mcp-initialize-missing-protocol-version",
                DiagnosticSeverity::Error,
                target.clone(),
                "`initialize` result is missing non-empty string `protocolVersion`",
                None,
                None,
            ));
            "2025-11-25".to_string()
        }
    };

    if result.get("capabilities").is_some_and(Value::is_object) {
        *proved_count += 1;
    } else {
        findings.push(mcp_finding(
            "MCP-01",
            "mcp-initialize-missing-capabilities",
            DiagnosticSeverity::Error,
            target.clone(),
            "`initialize` result is missing `capabilities` object",
            None,
            None,
        ));
    }

    let server_info = result.get("serverInfo").and_then(Value::as_object);
    let server_name = server_info
        .and_then(|s| s.get("name"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let server_version = server_info
        .and_then(|s| s.get("version"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    if server_name.is_some() && server_version.is_some() {
        *proved_count += 1;
    } else {
        findings.push(mcp_finding(
            "MCP-01",
            "mcp-initialize-missing-server-info",
            DiagnosticSeverity::Error,
            target.clone(),
            "`initialize` result must include `serverInfo.name` and `serverInfo.version`",
            None,
            None,
        ));
    }

    let instructions = result
        .get("instructions")
        .and_then(Value::as_str)
        .map(str::to_string);

    let session_id = reply
        .headers
        .get("mcp-session-id")
        .filter(|s| !s.is_empty())
        .cloned();

    if let Some(http) = transport.as_http_mut() {
        http.protocol_version = Some(negotiated.clone());
        http.session_id.clone_from(&session_id);
    }

    let info = InitInfo {
        protocol_version: negotiated,
        server_name,
        server_version,
        instructions,
        session_id,
    };

    // Per MCP spec, send `notifications/initialized` immediately after `initialize`
    // BEFORE `ping` and any subsequent protocol/tool probes.
    match transport
        .send_notification("notifications/initialized", json!({}))
        .await
    {
        Ok(Some(notif_reply)) => {
            if notif_reply.http_status == Some(202) && notif_reply.raw_body.trim().is_empty() {
                *proved_count += 1;
            } else {
                let url = transport.target_label();
                let mut cx_req = ConcreteRequest::new("POST", url.clone());
                cx_req.body = Some(
                    json!({"jsonrpc":"2.0","method":"notifications/initialized","params":{}})
                        .to_string(),
                );
                findings.push(mcp_finding(
                    "MCP-02",
                    "mcp-notification-status",
                    DiagnosticSeverity::Error,
                    url,
                    format!(
                        "JSON-RPC notification `notifications/initialized` expected HTTP 202 with empty body, got HTTP {:?} (body len={})",
                        notif_reply.http_status,
                        notif_reply.raw_body.trim().len()
                    ),
                    Some("Respond to JSON-RPC notifications over Streamable HTTP with HTTP 202 Accepted and an empty body."),
                    Some(Counterexample::single(
                        "Notification did not return HTTP 202 with empty body",
                        cx_req,
                        Some("HTTP 202 (empty body)".to_string()),
                        Some(format!("HTTP {:?}", notif_reply.http_status)),
                        true,
                    )),
                ));
            }
        }
        Ok(None) => {
            *proved_count += 1;
        }
        Err(err) => {
            findings.push(mcp_finding(
                "MCP-02",
                "mcp-notification-failed",
                DiagnosticSeverity::Error,
                transport.target_label(),
                format!("Failed sending `notifications/initialized`: {err}"),
                None,
                None,
            ));
        }
    }

    // Unsupported `Mcp-Protocol-Version: 1999-01-01` header on HTTP -> expects HTTP 400.
    if info.supports_protocol_version_header()
        && let Some(http) = transport.as_http_mut()
    {
        let probe_id = http.alloc_id();
        let probe_req = json!({
            "jsonrpc": "2.0",
            "id": probe_id,
            "method": "ping",
            "params": {},
        });
        match http
            .send_rpc_with_overrides(
                &probe_req,
                Some(&json!(probe_id)),
                SessionOverride::UseCurrent,
                ProtoOverride::Explicit("1999-01-01"),
            )
            .await
        {
            Ok(bad_ver_reply) => {
                if bad_ver_reply.http_status == Some(400) {
                    *proved_count += 1;
                } else {
                    let mut req_cx = ConcreteRequest::new("POST", http.url.clone());
                    req_cx
                        .headers
                        .push(("Mcp-Protocol-Version".to_string(), "1999-01-01".to_string()));
                    req_cx.body = Some(probe_req.to_string());
                    findings.push(mcp_finding(
                        "MCP-01",
                        "mcp-invalid-protocol-version-accepted",
                        DiagnosticSeverity::Error,
                        http.url.clone(),
                        format!(
                            "Unsupported `Mcp-Protocol-Version: 1999-01-01` expected HTTP 400, got HTTP {:?}",
                            bad_ver_reply.http_status
                        ),
                        Some("Reject unsupported `MCP-Protocol-Version` headers with HTTP 400 Bad Request."),
                        Some(Counterexample::single(
                            "Server accepted invalid MCP-Protocol-Version header",
                            req_cx,
                            Some("HTTP 400".to_string()),
                            Some(format!("HTTP {:?}", bad_ver_reply.http_status)),
                            true,
                        )),
                    ));
                }
            }
            Err(err) => {
                findings.push(mcp_finding(
                    "MCP-01",
                    "mcp-protocol-version-probe-failed",
                    DiagnosticSeverity::Warning,
                    http.url.clone(),
                    format!("Protocol version negative probe failed: {err}"),
                    None,
                    None,
                ));
            }
        }
    }

    Some(info)
}

// ============================================================================
// MCP-02: Streamable HTTP Framing & Accept Negotiation
// ============================================================================

async fn run_mcp_02(
    transport: &mut McpTransport,
    _init: &InitInfo,
    findings: &mut Vec<CheckFinding>,
    proved_count: &mut usize,
) {
    // On stdio transport, run malformed-JSON (-32700) and missing-method (-32600) probes too.
    if let Some(stdio) = transport.as_stdio_mut() {
        let target = "stdio://mcp".to_string();

        // 1. Malformed JSON -> expects JSON-RPC -32700 (Parse Error)
        if stdio.send_line("{malformed json").await.is_ok() {
            match stdio.read_any_rpc_response().await {
                Ok(reply) => {
                    let rpc_code = reply
                        .rpc_payload
                        .as_ref()
                        .and_then(|v| v.get("error"))
                        .and_then(|e| e.get("code"))
                        .and_then(Value::as_i64);
                    if rpc_code == Some(ERR_PARSE) {
                        *proved_count += 1;
                    } else {
                        findings.push(mcp_finding(
                            "MCP-02",
                            "mcp-malformed-json-handling",
                            DiagnosticSeverity::Error,
                            target.clone(),
                            format!(
                                "Stdio malformed JSON expected JSON-RPC {ERR_PARSE}, got rpc code {rpc_code:?}"
                            ),
                            Some("Return JSON-RPC error -32700 (Parse Error) on malformed JSON lines."),
                            None,
                        ));
                    }
                }
                Err(err) => {
                    findings.push(mcp_finding(
                        "MCP-02",
                        "mcp-malformed-json-handling",
                        DiagnosticSeverity::Error,
                        target.clone(),
                        format!("Stdio malformed JSON probe failed: {err}"),
                        Some("Handle malformed JSON gracefully and return JSON-RPC -32700 instead of exiting or hanging."),
                        None,
                    ));
                    if matches!(err, TransportError::Eof(_)) {
                        return;
                    }
                }
            }
        }

        // 2. Missing `method` -> expects JSON-RPC -32600 (Invalid Request)
        let probe_id = stdio.alloc_id();
        let missing_method_body = json!({"jsonrpc": "2.0", "id": probe_id}).to_string();
        if stdio.send_line(&missing_method_body).await.is_ok() {
            match stdio.read_rpc_response(&json!(probe_id)).await {
                Ok(reply) => {
                    let rpc_code = reply
                        .rpc_payload
                        .as_ref()
                        .and_then(|v| v.get("error"))
                        .and_then(|e| e.get("code"))
                        .and_then(Value::as_i64);
                    if rpc_code == Some(ERR_INVALID_REQUEST) {
                        *proved_count += 1;
                    } else {
                        findings.push(mcp_finding(
                            "MCP-02",
                            "mcp-missing-method-handling",
                            DiagnosticSeverity::Error,
                            target,
                            format!(
                                "Stdio payload missing `method` expected JSON-RPC {ERR_INVALID_REQUEST}, got rpc code {rpc_code:?}"
                            ),
                            Some("Return JSON-RPC error -32600 (Invalid Request) when `method` is missing."),
                            None,
                        ));
                    }
                }
                Err(err) => {
                    findings.push(mcp_finding(
                        "MCP-02",
                        "mcp-missing-method-handling",
                        DiagnosticSeverity::Error,
                        target,
                        format!("Stdio missing-method probe failed: {err}"),
                        Some("Return JSON-RPC error -32600 (Invalid Request) when `method` is missing."),
                        None,
                    ));
                }
            }
        }
        return;
    }

    let Some(http) = transport.as_http() else {
        return;
    };

    let url = http.url.clone();
    let sid_owned = http.session_id.clone();
    let proto_owned = http
        .protocol_version
        .clone()
        .unwrap_or_else(|| "2025-11-25".to_string());

    let base_headers = |extra: &[(&'static str, &'static str)]| -> Vec<(&str, &str)> {
        let mut h: Vec<(&str, &str)> = Vec::with_capacity(extra.len() + 2);
        h.push(("mcp-protocol-version", proto_owned.as_str()));
        if let Some(ref sid) = sid_owned {
            h.push(("mcp-session-id", sid.as_str()));
        }
        h.extend_from_slice(extra);
        h
    };

    // 1. POST with `Accept: text/plain` -> expects HTTP 406
    let ping_body = json!({"jsonrpc":"2.0","id":9001,"method":"ping","params":{}}).to_string();
    if let Ok(r) = http
        .send_raw(
            reqwest::Method::POST,
            &base_headers(&[
                ("content-type", "application/json"),
                ("accept", "text/plain"),
            ]),
            Some(&ping_body),
        )
        .await
    {
        if r.status == 406 {
            *proved_count += 1;
        } else {
            let mut cx_req = ConcreteRequest::new("POST", url.clone());
            cx_req
                .headers
                .push(("Accept".to_string(), "text/plain".to_string()));
            cx_req.body = Some(ping_body.clone());
            findings.push(mcp_finding(
                "MCP-02",
                "mcp-post-accept-negotiation",
                DiagnosticSeverity::Error,
                url.clone(),
                format!(
                    "POST with `Accept: text/plain` expected HTTP 406 Not Acceptable, got HTTP {}",
                    r.status
                ),
                Some("Enforce Accept header negotiation on POST (require application/json or text/event-stream, else 406)."),
                Some(Counterexample::single(
                    "POST with Accept: text/plain was not rejected with 406",
                    cx_req,
                    Some("HTTP 406".to_string()),
                    Some(format!("HTTP {}", r.status)),
                    true,
                )),
            ));
        }
    }

    // 2. GET with `Accept: application/json` -> expects HTTP 406 (or 405 if GET unsupported)
    if let Ok(r) = http
        .send_raw(
            reqwest::Method::GET,
            &base_headers(&[("accept", "application/json")]),
            None,
        )
        .await
    {
        if r.status == 406 || r.status == 405 {
            *proved_count += 1;
        } else {
            let mut cx_req = ConcreteRequest::new("GET", url.clone());
            cx_req
                .headers
                .push(("Accept".to_string(), "application/json".to_string()));
            findings.push(mcp_finding(
                "MCP-02",
                "mcp-get-accept-negotiation",
                DiagnosticSeverity::Error,
                url.clone(),
                format!(
                    "GET with `Accept: application/json` expected HTTP 406 (or 405), got HTTP {}",
                    r.status
                ),
                Some("Reject GET requests without `Accept: text/event-stream` using HTTP 406."),
                Some(Counterexample::single(
                    "GET with Accept: application/json was not rejected with 406",
                    cx_req,
                    Some("HTTP 406".to_string()),
                    Some(format!("HTTP {}", r.status)),
                    true,
                )),
            ));
        }
    }

    // 3. Unsupported method PUT -> expects HTTP 405
    if let Ok(r) = http
        .send_raw(
            reqwest::Method::PUT,
            &base_headers(&[
                ("content-type", "application/json"),
                ("accept", "application/json"),
            ]),
            Some("{}"),
        )
        .await
    {
        if r.status == 405 {
            *proved_count += 1;
        } else {
            let cx_req = ConcreteRequest::new("PUT", url.clone());
            findings.push(mcp_finding(
                "MCP-02",
                "mcp-unsupported-http-method",
                DiagnosticSeverity::Error,
                url.clone(),
                format!("PUT on MCP endpoint expected HTTP 405 Method Not Allowed, got HTTP {}", r.status),
                Some("Return HTTP 405 Method Not Allowed for unsupported HTTP methods (only POST/GET/DELETE)."),
                Some(Counterexample::single(
                    "PUT did not return HTTP 405",
                    cx_req,
                    Some("HTTP 405".to_string()),
                    Some(format!("HTTP {}", r.status)),
                    true,
                )),
            ));
        }
    }

    // 4. Malformed JSON body -> expects HTTP 400 and/or JSON-RPC -32700
    if let Ok(r) = http
        .send_raw(
            reqwest::Method::POST,
            &base_headers(&[
                ("content-type", "application/json"),
                ("accept", "application/json, text/event-stream"),
            ]),
            Some("{malformed json"),
        )
        .await
    {
        let rpc_code = serde_json::from_str::<Value>(&r.body).ok().and_then(|v| {
            v.get("error")
                .and_then(|e| e.get("code"))
                .and_then(Value::as_i64)
        });
        if r.status == 400 || rpc_code == Some(ERR_PARSE) {
            *proved_count += 1;
        } else {
            let mut cx_req = ConcreteRequest::new("POST", url.clone());
            cx_req.body = Some("{malformed json".to_string());
            findings.push(mcp_finding(
                "MCP-02",
                "mcp-malformed-json-handling",
                DiagnosticSeverity::Error,
                url.clone(),
                format!(
                    "Malformed JSON body expected HTTP 400 or JSON-RPC {ERR_PARSE}, got HTTP {} (rpc code {:?})",
                    r.status, rpc_code
                ),
                Some("Reject malformed JSON bodies with HTTP 400 and JSON-RPC error code -32700."),
                Some(Counterexample::single(
                    "Malformed JSON body not properly rejected",
                    cx_req,
                    Some("HTTP 400 / JSON-RPC -32700".to_string()),
                    Some(format!("HTTP {} / code {:?}", r.status, rpc_code)),
                    true,
                )),
            ));
        }
    }

    // 5. Missing `method` -> expects JSON-RPC -32600
    let missing_method_body = json!({"jsonrpc": "2.0", "id": 9002}).to_string();
    if let Ok(r) = http
        .send_raw(
            reqwest::Method::POST,
            &base_headers(&[
                ("content-type", "application/json"),
                ("accept", "application/json, text/event-stream"),
            ]),
            Some(&missing_method_body),
        )
        .await
    {
        let rpc_code = serde_json::from_str::<Value>(&r.body).ok().and_then(|v| {
            v.get("error")
                .and_then(|e| e.get("code"))
                .and_then(Value::as_i64)
        });
        if rpc_code == Some(ERR_INVALID_REQUEST) {
            *proved_count += 1;
        } else {
            let mut cx_req = ConcreteRequest::new("POST", url.clone());
            cx_req.body = Some(missing_method_body);
            findings.push(mcp_finding(
                "MCP-02",
                "mcp-missing-method-handling",
                DiagnosticSeverity::Error,
                url,
                format!(
                    "JSON-RPC payload missing `method` expected JSON-RPC {ERR_INVALID_REQUEST}, got HTTP {} (rpc code {:?})",
                    r.status, rpc_code
                ),
                Some("Return JSON-RPC error -32600 (Invalid Request) when `method` is missing."),
                Some(Counterexample::single(
                    "Missing JSON-RPC method did not return -32600",
                    cx_req,
                    Some("JSON-RPC -32600".to_string()),
                    Some(format!("HTTP {} / code {:?}", r.status, rpc_code)),
                    true,
                )),
            ));
        }
    }
}

// ============================================================================
// MCP-03: Session Enforcement & DELETE Use-After-Free
// ============================================================================

async fn run_mcp_03(
    transport: &mut McpTransport,
    init: &InitInfo,
    cfg: &McpCheckConfig,
    findings: &mut Vec<CheckFinding>,
    proved_count: &mut usize,
) {
    let Some(ref _primary_sid) = init.session_id else {
        return;
    };
    let Some(http) = transport.as_http_mut() else {
        return;
    };
    let url = http.url.clone();

    // 1. Bogus / unknown session ID -> expects HTTP 404
    let bogus_sid = "ferrimock-bogus-session-id-does-not-exist";
    let list_id = http.alloc_id();
    let list_req = json!({
        "jsonrpc": "2.0",
        "id": list_id,
        "method": "tools/list",
        "params": {},
    });

    if let Ok(r) = http
        .send_rpc_with_overrides(
            &list_req,
            Some(&json!(list_id)),
            SessionOverride::Explicit(Some(bogus_sid)),
            ProtoOverride::UseNegotiated,
        )
        .await
    {
        if r.http_status == Some(404) {
            *proved_count += 1;
        } else {
            let mut cx_req = ConcreteRequest::new("POST", url.clone());
            cx_req
                .headers
                .push(("Mcp-Session-Id".to_string(), bogus_sid.to_string()));
            cx_req.body = Some(list_req.to_string());
            findings.push(mcp_finding(
                "MCP-03",
                "mcp-unknown-session-accepted",
                DiagnosticSeverity::Error,
                url.clone(),
                format!(
                    "Unknown `Mcp-Session-Id` expected HTTP 404 Not Found, got HTTP {:?}",
                    r.http_status
                ),
                Some("Reject unknown `Mcp-Session-Id` headers with HTTP 404."),
                Some(Counterexample::single(
                    "Bogus session ID was not rejected with HTTP 404",
                    cx_req,
                    Some("HTTP 404".to_string()),
                    Some(format!("HTTP {:?}", r.http_status)),
                    true,
                )),
            ));
        }
    }

    // 1b. Omitting `Mcp-Session-Id` on a sessionful server -> expects HTTP 400 or 404
    let missing_sid_id = http.alloc_id();
    let missing_sid_req = json!({
        "jsonrpc": "2.0",
        "id": missing_sid_id,
        "method": "tools/list",
        "params": {},
    });
    if let Ok(r) = http
        .send_rpc_with_overrides(
            &missing_sid_req,
            Some(&json!(missing_sid_id)),
            SessionOverride::Explicit(None),
            ProtoOverride::UseNegotiated,
        )
        .await
    {
        if matches!(r.http_status, Some(400 | 404)) {
            *proved_count += 1;
        } else {
            let mut cx_req = ConcreteRequest::new("POST", url.clone());
            cx_req.body = Some(missing_sid_req.to_string());
            findings.push(mcp_finding(
                "MCP-03",
                "mcp-missing-session-accepted",
                if cfg.strict {
                    DiagnosticSeverity::Error
                } else {
                    DiagnosticSeverity::Warning
                },
                url.clone(),
                format!(
                    "Sessionful MCP server accepted `tools/list` without `Mcp-Session-Id` header (got HTTP {:?}, expected HTTP 400 or 404)",
                    r.http_status
                ),
                Some("Require `Mcp-Session-Id` on non-initialize requests when sessions are enabled and reject missing headers with HTTP 400."),
                Some(Counterexample::single(
                    "Missing Mcp-Session-Id header was not rejected with HTTP 400/404",
                    cx_req,
                    Some("HTTP 400 or 404".to_string()),
                    Some(format!("HTTP {:?}", r.http_status)),
                    true,
                )),
            ));
        }
    }

    // 2. Create a disposable secondary session, DELETE it, and replay `POST tools/list` -> MUST return 404!
    let temp_init_id = http.alloc_id();
    let proto_ver = http
        .protocol_version
        .as_deref()
        .unwrap_or("2025-11-25")
        .to_string();
    let temp_init_req = json!({
        "jsonrpc": "2.0",
        "id": temp_init_id,
        "method": "initialize",
        "params": {
            "protocolVersion": proto_ver,
            "capabilities": {},
            "clientInfo": { "name": "ferrimock-verify-uaf-probe", "version": "1.0.0" }
        }
    });

    let Ok(temp_reply) = http
        .send_rpc_with_overrides(
            &temp_init_req,
            Some(&json!(temp_init_id)),
            SessionOverride::Explicit(None),
            ProtoOverride::Omit,
        )
        .await
    else {
        return;
    };
    let Some(temp_sid) = temp_reply
        .headers
        .get("mcp-session-id")
        .filter(|s| !s.is_empty())
        .cloned()
    else {
        return;
    };

    let del_reply = http
        .send_raw(
            reqwest::Method::DELETE,
            &[
                ("mcp-session-id", temp_sid.as_str()),
                ("mcp-protocol-version", proto_ver.as_str()),
            ],
            None,
        )
        .await;

    let del_status = match del_reply {
        Ok(r) => r.status,
        Err(err) => {
            findings.push(mcp_finding(
                "MCP-03",
                "mcp-session-delete-failed",
                DiagnosticSeverity::Error,
                url,
                format!("DELETE session teardown failed: {err}"),
                None,
                None,
            ));
            return;
        }
    };

    // MCP spec allows 200/204 for DELETE, or 405 if server disallows client-initiated termination.
    if del_status == 405 {
        *proved_count += 1;
        return;
    }

    if !(200..300).contains(&del_status) {
        findings.push(mcp_finding(
            "MCP-03",
            "mcp-session-delete-status",
            DiagnosticSeverity::Error,
            url.clone(),
            format!("DELETE active session expected 2xx (or 405), got HTTP {del_status}"),
            Some("Terminate active MCP sessions cleanly on HTTP DELETE."),
            None,
        ));
    }

    let replay_id = http.alloc_id();
    let replay_req = json!({
        "jsonrpc": "2.0",
        "id": replay_id,
        "method": "tools/list",
        "params": {},
    });
    if let Ok(replay_reply) = http
        .send_rpc_with_overrides(
            &replay_req,
            Some(&json!(replay_id)),
            SessionOverride::Explicit(Some(temp_sid.as_str())),
            ProtoOverride::UseNegotiated,
        )
        .await
    {
        if replay_reply.http_status == Some(404) {
            *proved_count += 1;
        } else {
            let mut step1 = ConcreteRequest::new("DELETE", url.clone());
            step1
                .headers
                .push(("Mcp-Session-Id".to_string(), temp_sid.clone()));
            let mut step2 = ConcreteRequest::new("POST", url.clone());
            step2.headers.push(("Mcp-Session-Id".to_string(), temp_sid));
            step2.body = Some(replay_req.to_string());
            findings.push(mcp_finding(
                "MCP-03",
                "mcp-session-delete-use-after-free",
                DiagnosticSeverity::Error,
                url,
                format!(
                    "Session use-after-free: `POST tools/list` with deleted `Mcp-Session-Id` returned HTTP {:?} (MUST return HTTP 404)",
                    replay_reply.http_status
                ),
                Some("Evict terminated sessions from the session store immediately on DELETE so subsequent requests return HTTP 404."),
                Some(Counterexample {
                    summary: "Deleted MCP session still accepted POST tools/list".to_string(),
                    steps: vec![
                        TraceStep {
                            request: step1,
                            advance_clock_ms: None,
                            expected_note: Some("Session deleted (2xx)".to_string()),
                            actual_note: Some(format!("HTTP {del_status}")),
                        },
                        TraceStep {
                            request: step2,
                            advance_clock_ms: None,
                            expected_note: Some("HTTP 404 Not Found".to_string()),
                            actual_note: Some(format!("HTTP {:?}", replay_reply.http_status)),
                        },
                    ],
                    loop_start: None,
                    self_verified: true,
                    timeline_ascii: None,
                }),
            ));
        }
    }
}

// ============================================================================
// MCP-04: SSE Resumability (`Last-Event-ID`)
// ============================================================================

async fn run_mcp_04(
    transport: &McpTransport,
    prior_sse_ids: &[String],
    findings: &mut Vec<CheckFinding>,
    proved_count: &mut usize,
) {
    let Some(http) = transport.as_http() else {
        return;
    };
    let url = http.url.clone();

    let initial = match http.probe_sse_get(None).await {
        Ok(o) => o,
        Err(err) => {
            findings.push(mcp_unchecked_finding(
                "MCP-04",
                "mcp-sse-get-probe-failed",
                DiagnosticSeverity::Info,
                url,
                format!("Could not probe GET SSE stream for Last-Event-ID resumability: {err}"),
                None,
            ));
            return;
        }
    };

    if initial.status >= 500 {
        let mut cx_req = ConcreteRequest::new("GET", url.clone());
        cx_req
            .headers
            .push(("Accept".to_string(), "text/event-stream".to_string()));
        findings.push(mcp_finding(
            "MCP-04",
            "mcp-sse-get-server-error",
            DiagnosticSeverity::Error,
            url,
            format!(
                "GET SSE stream probe returned server error HTTP {}",
                initial.status
            ),
            Some("Return HTTP 200 text/event-stream or HTTP 405 Method Not Allowed on GET."),
            Some(Counterexample::single(
                format!("GET SSE probe returned HTTP {}", initial.status),
                cx_req,
                Some("HTTP 200 text/event-stream or HTTP 405".to_string()),
                Some(format!("HTTP {}", initial.status)),
                true,
            )),
        ));
        return;
    }

    if initial.status == 405 {
        // Server explicitly does not advertise GET SSE streams; do NOT count as a proved resumability check.
        findings.push(mcp_unchecked_finding(
            "MCP-04",
            "mcp-sse-get-unsupported",
            DiagnosticSeverity::Info,
            url,
            "Server returned HTTP 405 for GET SSE stream (SSE GET not advertised; Last-Event-ID resumability unchecked)",
            None,
        ));
        return;
    }

    if initial.status != 200 {
        findings.push(mcp_unchecked_finding(
            "MCP-04",
            "mcp-sse-get-unavailable",
            DiagnosticSeverity::Info,
            url,
            format!(
                "GET SSE stream returned HTTP {}; Last-Event-ID resumability could not be checked",
                initial.status
            ),
            None,
        ));
        return;
    }

    if !initial
        .content_type
        .to_ascii_lowercase()
        .contains("text/event-stream")
    {
        findings.push(mcp_finding(
            "MCP-04",
            "mcp-sse-get-content-type",
            DiagnosticSeverity::Error,
            url.clone(),
            format!(
                "GET SSE stream returned HTTP 200 with non-SSE Content-Type `{}`",
                initial.content_type
            ),
            Some("Set `Content-Type: text/event-stream` on HTTP 200 GET SSE responses."),
            None,
        ));
        return;
    }

    // Collect observed SSE event IDs from initial GET probe (or prior POST SSE frames).
    let mut seen_ids: Vec<String> = initial.frames.iter().filter_map(|f| f.id.clone()).collect();
    if seen_ids.is_empty() {
        seen_ids.extend(prior_sse_ids.iter().cloned());
    }

    if seen_ids.is_empty() {
        findings.push(mcp_unchecked_finding(
            "MCP-04",
            "mcp-sse-resumability-unobserved",
            DiagnosticSeverity::Info,
            url,
            "no SSE events observed to test Last-Event-ID resumability",
            Some("Emit SSE frames with `id:` fields to allow Last-Event-ID replay verification."),
        ));
        return;
    }

    verify_monotonic_event_ids(&url, &seen_ids, findings, proved_count);

    // Probe resumability with `Last-Event-ID: e_1`.
    let Some(resume_cursor) = seen_ids.first().cloned() else {
        return;
    };

    match http.probe_sse_get(Some(&resume_cursor)).await {
        Ok(resumed) if resumed.status >= 500 => {
            findings.push(mcp_finding(
                "MCP-04",
                "mcp-sse-resume-server-error",
                DiagnosticSeverity::Error,
                url,
                format!(
                    "GET SSE resume with `Last-Event-ID: {resume_cursor}` returned HTTP {}",
                    resumed.status
                ),
                Some("Handle `Last-Event-ID` cleanly without returning HTTP 5xx."),
                None,
            ));
        }
        Ok(resumed) if resumed.status == 200 => {
            let resumed_ids: Vec<String> =
                resumed.frames.iter().filter_map(|f| f.id.clone()).collect();

            verify_monotonic_event_ids(&url, &resumed_ids, findings, proved_count);

            let mut violated = false;
            if resumed_ids.iter().any(|id| id == &resume_cursor) {
                violated = true;
                let mut cx_req = ConcreteRequest::new("GET", url.clone());
                cx_req
                    .headers
                    .push(("Accept".to_string(), "text/event-stream".to_string()));
                cx_req
                    .headers
                    .push(("Last-Event-ID".to_string(), resume_cursor.clone()));
                findings.push(mcp_finding(
                    "MCP-04",
                    "mcp-sse-duplicate-replay",
                    DiagnosticSeverity::Error,
                    url.clone(),
                    format!(
                        "SSE stream replayed already-acknowledged event ID `{resume_cursor}` when `Last-Event-ID: {resume_cursor}` was sent"
                    ),
                    Some("Replay only events strictly AFTER `Last-Event-ID`."),
                    Some(Counterexample::single(
                        format!("Duplicate SSE replay of event id `{resume_cursor}`"),
                        cx_req,
                        Some(format!("Only events strictly after `{resume_cursor}`")),
                        Some(format!("Replayed `{resume_cursor}`")),
                        true,
                    )),
                ));
            }

            // When >= 2 events [e_1, e_2, ...] were observed, verify subsequent event e_2 IS replayed!
            if let Some(expected_next) = seen_ids.get(1)
                && !resumed_ids.iter().any(|id| id == expected_next)
            {
                violated = true;
                let mut cx_req = ConcreteRequest::new("GET", url.clone());
                cx_req
                    .headers
                    .push(("Accept".to_string(), "text/event-stream".to_string()));
                cx_req
                    .headers
                    .push(("Last-Event-ID".to_string(), resume_cursor.clone()));
                findings.push(mcp_finding(
                    "MCP-04",
                    "mcp-sse-missing-replay",
                    DiagnosticSeverity::Error,
                    url,
                    format!(
                        "SSE resume with `Last-Event-ID: {resume_cursor}` failed to replay subsequent event `{expected_next}` (replayed IDs: {resumed_ids:?})"
                    ),
                    Some("Buffer recent session SSE events and replay all events strictly after `Last-Event-ID`."),
                    Some(Counterexample::single(
                        format!("Missing SSE replay of event id `{expected_next}` after `{resume_cursor}`"),
                        cx_req,
                        Some(format!("Replay includes `{expected_next}`")),
                        Some(format!("Replayed IDs: {resumed_ids:?}")),
                        true,
                    )),
                ));
            }

            if !violated {
                *proved_count += 1;
            }
        }
        Ok(resumed) => {
            findings.push(mcp_unchecked_finding(
                "MCP-04",
                "mcp-sse-resume-unavailable",
                DiagnosticSeverity::Info,
                url,
                format!(
                    "GET SSE resume with `Last-Event-ID: {resume_cursor}` returned HTTP {}; replay could not be checked",
                    resumed.status
                ),
                None,
            ));
        }
        Err(err) => {
            findings.push(mcp_unchecked_finding(
                "MCP-04",
                "mcp-sse-resume-probe-failed",
                DiagnosticSeverity::Info,
                url,
                format!("GET SSE resume probe failed: {err}"),
                None,
            ));
        }
    }
}

fn verify_monotonic_event_ids(
    url: &str,
    ids: &[String],
    findings: &mut Vec<CheckFinding>,
    proved_count: &mut usize,
) {
    let mut seen = FxHashSet::default();
    let mut prev_num: Option<u64> = None;

    for id in ids {
        if !seen.insert(id.clone()) {
            findings.push(mcp_finding(
                "MCP-04",
                "mcp-sse-duplicate-event-id",
                DiagnosticSeverity::Error,
                url,
                format!("Duplicate SSE event ID `{id}` emitted in a single stream"),
                Some("Assign strictly unique, monotonic SSE event IDs."),
                None,
            ));
        }
        if let Ok(num) = id.parse::<u64>() {
            if let Some(prev) = prev_num
                && num <= prev
            {
                findings.push(mcp_finding(
                    "MCP-04",
                    "mcp-sse-non-monotonic-id",
                    DiagnosticSeverity::Error,
                    url,
                    format!(
                        "SSE event IDs are not strictly monotonic (`{prev}` followed by `{num}`)"
                    ),
                    Some("Generate strictly increasing numeric SSE event IDs."),
                    None,
                ));
            }
            prev_num = Some(num);
        }
    }
    if !ids.is_empty() {
        *proved_count += 1;
    }
}

// ============================================================================
// MCP-05: Catalog & Draft 2020-12 Schema Meta-Validation
// ============================================================================

async fn run_mcp_05(
    transport: &mut McpTransport,
    init: &InitInfo,
    cfg: &McpCheckConfig,
    findings: &mut Vec<CheckFinding>,
    proved_count: &mut usize,
) -> McpManifest {
    let tools: Vec<McpToolDef> = paginate_catalog(
        transport,
        "tools/list",
        "tools",
        |t: &McpToolDef| t.name.clone(),
        findings,
        proved_count,
    )
    .await;

    let resources: Vec<McpResourceDef> = paginate_catalog(
        transport,
        "resources/list",
        "resources",
        |r: &McpResourceDef| r.uri.clone(),
        findings,
        proved_count,
    )
    .await;

    let resource_templates: Vec<McpResourceTemplateDef> = paginate_catalog(
        transport,
        "resources/templates/list",
        "resourceTemplates",
        |rt: &McpResourceTemplateDef| rt.uri_template.clone(),
        findings,
        proved_count,
    )
    .await;

    let prompts: Vec<McpPromptDef> = paginate_catalog(
        transport,
        "prompts/list",
        "prompts",
        |p: &McpPromptDef| p.name.clone(),
        findings,
        proved_count,
    )
    .await;

    // Meta-validate every tool's `inputSchema` and optional `outputSchema`.
    for tool in &tools {
        meta_validate_tool_schema(
            &tool.name,
            "inputSchema",
            &tool.input_schema,
            true,
            cfg.strict,
            findings,
            proved_count,
        );
        if let Some(ref out_schema) = tool.output_schema {
            meta_validate_tool_schema(
                &tool.name,
                "outputSchema",
                out_schema,
                true,
                cfg.strict,
                findings,
                proved_count,
            );
        }
    }

    McpManifest {
        server_name: init.server_name.clone(),
        server_version: init.server_version.clone(),
        protocol_version: Some(init.protocol_version.clone()),
        instructions: init.instructions.clone(),
        tools,
        resources,
        resource_templates,
        prompts,
    }
}

async fn paginate_catalog<T, K>(
    transport: &mut McpTransport,
    method: &str,
    list_key: &str,
    key_fn: K,
    findings: &mut Vec<CheckFinding>,
    proved_count: &mut usize,
) -> Vec<T>
where
    T: DeserializeOwned,
    K: Fn(&T) -> String,
{
    let mut items = Vec::new();
    let mut seen_cursors: FxHashSet<String> = FxHashSet::default();
    let mut seen_item_keys: FxHashSet<String> = FxHashSet::default();
    let mut cursor: Option<String> = None;

    let mut terminated_cleanly = false;
    let mut hit_error_or_loop = false;

    for page_idx in 0..MAX_PAGINATION_PAGES {
        let params = match &cursor {
            Some(c) => json!({ "cursor": c }),
            None => json!({}),
        };

        let (_, reply) = match transport.call_rpc(method, params).await {
            Ok(r) => r,
            Err(err) => {
                hit_error_or_loop = true;
                findings.push(mcp_finding(
                    "MCP-05",
                    "mcp-catalog-request-failed",
                    DiagnosticSeverity::Error,
                    method,
                    format!("Catalog pagination `{method}` failed on page {page_idx}: {err}"),
                    None,
                    None,
                ));
                break;
            }
        };

        let Some(rpc) = reply.rpc_payload else {
            hit_error_or_loop = true;
            findings.push(mcp_finding(
                "MCP-05",
                "mcp-catalog-empty-response",
                DiagnosticSeverity::Error,
                method,
                format!("`{method}` returned empty or non-JSON response on page {page_idx}"),
                None,
                None,
            ));
            break;
        };

        if let Some(err) = rpc.get("error") {
            let code = err.get("code").and_then(Value::as_i64);
            if code == Some(ERR_METHOD_NOT_FOUND) {
                // Optional capability not implemented by this server.
                *proved_count += 1;
                return items;
            }
            findings.push(mcp_finding(
                "MCP-05",
                "mcp-catalog-rpc-error",
                DiagnosticSeverity::Error,
                method,
                format!("`{method}` returned JSON-RPC error: {err}"),
                None,
                None,
            ));
            return items;
        }

        let Some(result) = rpc.get("result").and_then(Value::as_object) else {
            hit_error_or_loop = true;
            findings.push(mcp_finding(
                "MCP-05",
                "mcp-catalog-missing-result",
                DiagnosticSeverity::Error,
                method,
                format!("`{method}` response missing `result` object"),
                None,
                None,
            ));
            break;
        };

        if let Some(arr) = result.get(list_key).and_then(Value::as_array) {
            for entry in arr {
                match serde_json::from_value::<T>(entry.clone()) {
                    Ok(parsed) => {
                        let k = key_fn(&parsed);
                        if !seen_item_keys.insert(k.clone()) {
                            findings.push(mcp_finding(
                                "MCP-05",
                                "mcp-pagination-duplicate-item",
                                DiagnosticSeverity::Error,
                                format!("{method}:{k}"),
                                format!(
                                    "`{method}` returned duplicate item `{k}` across pages (non-disjoint pagination)"
                                ),
                                Some("Ensure paginated catalog responses return disjoint pages."),
                                None,
                            ));
                        }
                        items.push(parsed);
                    }
                    Err(e) => {
                        findings.push(mcp_finding(
                            "MCP-05",
                            "mcp-catalog-invalid-entry",
                            DiagnosticSeverity::Error,
                            method,
                            format!("Invalid entry in `{method}.{list_key}`: {e}"),
                            None,
                            None,
                        ));
                    }
                }
            }
        } else {
            findings.push(mcp_finding(
                "MCP-05",
                "mcp-catalog-missing-list-key",
                DiagnosticSeverity::Error,
                method,
                format!(
                    "`{method}` result is missing expected array field `{list_key}` on page {page_idx}"
                ),
                Some("Return the declared list array field (`tools`, `resources`, `resourceTemplates`, or `prompts`) in catalog responses."),
                None,
            ));
        }

        let next_cursor = result
            .get("nextCursor")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        if let Some(nc) = next_cursor {
            if !seen_cursors.insert(nc.clone()) {
                hit_error_or_loop = true;
                findings.push(mcp_finding(
                    "MCP-05",
                    "mcp-pagination-cursor-loop",
                    DiagnosticSeverity::Error,
                    method,
                    format!(
                        "`{method}` entered an infinite pagination cursor loop (repeated `nextCursor`: `{nc}`)"
                    ),
                    Some("Advance pagination cursors strictly and omit `nextCursor` on the final page."),
                    None,
                ));
                break;
            }
            cursor = Some(nc);
        } else {
            terminated_cleanly = true;
            *proved_count += 1;
            break;
        }
    }

    if !terminated_cleanly && !hit_error_or_loop {
        findings.push(mcp_unchecked_finding(
            "MCP-05",
            "mcp-pagination-cap-reached",
            DiagnosticSeverity::Warning,
            method,
            format!(
                "`{method}` pagination reached the {MAX_PAGINATION_PAGES}-page inspection cap without terminating; remaining pages unchecked"
            ),
            Some("Verify that catalog pagination terminates cleanly."),
        ));
    }

    items
}

fn meta_validate_tool_schema(
    tool_name: &str,
    field_name: &str,
    schema: &Value,
    require_root_object: bool,
    strict: bool,
    findings: &mut Vec<CheckFinding>,
    proved_count: &mut usize,
) {
    let subject = format!("tool:{tool_name}.{field_name}");
    let Some(obj) = schema.as_object() else {
        findings.push(mcp_finding(
            "MCP-05",
            "mcp-schema-not-object",
            DiagnosticSeverity::Error,
            subject,
            format!("Tool `{tool_name}` `{field_name}` must be a JSON Schema object"),
            Some("Provide a valid Draft 2020-12 JSON Schema object with `type: \"object\"`."),
            None,
        ));
        return;
    };

    if require_root_object {
        match obj.get("type").and_then(Value::as_str) {
            Some("object") => *proved_count += 1,
            Some(other) => {
                findings.push(mcp_finding(
                    "MCP-05",
                    "mcp-schema-root-not-object",
                    DiagnosticSeverity::Error,
                    subject.clone(),
                    format!(
                        "Tool `{tool_name}` `{field_name}` root `type` must be `\"object\"`, got `\"{other}\"`"
                    ),
                    Some("MCP tool inputSchema/outputSchema root must have `type: \"object\"`."),
                    None,
                ));
            }
            None => {
                findings.push(mcp_finding(
                    "MCP-05",
                    "mcp-schema-root-missing-type",
                    if strict {
                        DiagnosticSeverity::Error
                    } else {
                        DiagnosticSeverity::Warning
                    },
                    subject.clone(),
                    format!(
                        "Tool `{tool_name}` `{field_name}` root is missing explicit `type: \"object\"`"
                    ),
                    Some("Declare `\"type\": \"object\"` at the root of every MCP tool schema."),
                    None,
                ));
            }
        }
    }

    let before = findings.len();
    meta_validate_schema_node(&subject, "", schema, findings, 0);
    if findings.len() == before {
        *proved_count += 1;
    }
}

fn meta_validate_schema_node(
    subject: &str,
    pointer: &str,
    node: &Value,
    findings: &mut Vec<CheckFinding>,
    depth: usize,
) {
    if depth > 32 {
        return;
    }
    let Some(obj) = node.as_object() else {
        return;
    };

    let loc = if pointer.is_empty() { "/" } else { pointer };

    // 1. Regex `pattern` compilation check
    if let Some(pat) = obj.get("pattern").and_then(Value::as_str)
        && let Err(err) = regex::Regex::new(pat)
    {
        findings.push(mcp_finding(
            "MCP-05",
            "mcp-schema-invalid-pattern",
            DiagnosticSeverity::Error,
            format!("{subject}{loc}"),
            format!("Invalid JSON Schema regex `pattern` `{pat}` at `{loc}`: {err}"),
            Some("Fix the regular expression syntax in `pattern`."),
            None,
        ));
    }

    // 2. Contradictory numeric bounds (`minimum > maximum`, etc.)
    let min_val = obj.get("minimum").and_then(Value::as_f64);
    let max_val = obj.get("maximum").and_then(Value::as_f64);
    if let (Some(lo), Some(hi)) = (min_val, max_val)
        && lo > hi
    {
        findings.push(mcp_finding(
            "MCP-05",
            "mcp-schema-contradictory-bounds",
            DiagnosticSeverity::Error,
            format!("{subject}{loc}"),
            format!("Contradictory numeric bounds at `{loc}`: `minimum` ({lo}) > `maximum` ({hi})"),
            Some("Ensure `minimum <= maximum`."),
            None,
        ));
    }
    let ex_min = obj.get("exclusiveMinimum").and_then(Value::as_f64);
    let ex_max = obj.get("exclusiveMaximum").and_then(Value::as_f64);
    if let (Some(lo), Some(hi)) = (ex_min, ex_max)
        && lo >= hi
    {
        findings.push(mcp_finding(
            "MCP-05",
            "mcp-schema-contradictory-bounds",
            DiagnosticSeverity::Error,
            format!("{subject}{loc}"),
            format!(
                "Contradictory numeric bounds at `{loc}`: `exclusiveMinimum` ({lo}) >= `exclusiveMaximum` ({hi})"
            ),
            Some("Ensure `exclusiveMinimum < exclusiveMaximum`."),
            None,
        ));
    }
    if let (Some(lo), Some(hi)) = (
        obj.get("minLength").and_then(Value::as_u64),
        obj.get("maxLength").and_then(Value::as_u64),
    ) && lo > hi
    {
        findings.push(mcp_finding(
            "MCP-05",
            "mcp-schema-contradictory-bounds",
            DiagnosticSeverity::Error,
            format!("{subject}{loc}"),
            format!(
                "Contradictory string length bounds at `{loc}`: `minLength` ({lo}) > `maxLength` ({hi})"
            ),
            Some("Ensure `minLength <= maxLength`."),
            None,
        ));
    }
    if let (Some(lo), Some(hi)) = (
        obj.get("minItems").and_then(Value::as_u64),
        obj.get("maxItems").and_then(Value::as_u64),
    ) && lo > hi
    {
        findings.push(mcp_finding(
            "MCP-05",
            "mcp-schema-contradictory-bounds",
            DiagnosticSeverity::Error,
            format!("{subject}{loc}"),
            format!(
                "Contradictory array length bounds at `{loc}`: `minItems` ({lo}) > `maxItems` ({hi})"
            ),
            Some("Ensure `minItems <= maxItems`."),
            None,
        ));
    }
    if let (Some(lo), Some(hi)) = (
        obj.get("minProperties").and_then(Value::as_u64),
        obj.get("maxProperties").and_then(Value::as_u64),
    ) && lo > hi
    {
        findings.push(mcp_finding(
            "MCP-05",
            "mcp-schema-contradictory-bounds",
            DiagnosticSeverity::Error,
            format!("{subject}{loc}"),
            format!(
                "Contradictory object property bounds at `{loc}`: `minProperties` ({lo}) > `maxProperties` ({hi})"
            ),
            Some("Ensure `minProperties <= maxProperties`."),
            None,
        ));
    }

    // 3. `required` must be an array of strings
    if let Some(req_val) = obj.get("required") {
        let valid_req = req_val
            .as_array()
            .is_some_and(|arr| arr.iter().all(Value::is_string));
        if !valid_req {
            findings.push(mcp_finding(
                "MCP-05",
                "mcp-schema-invalid-required",
                DiagnosticSeverity::Error,
                format!("{subject}{loc}"),
                format!("JSON Schema `required` at `{loc}` must be an array of strings"),
                None,
                None,
            ));
        }
    }

    // Recurse into child schemas
    if let Some(props) = obj.get("properties").and_then(Value::as_object) {
        for (k, v) in props {
            let child_ptr = format!("{pointer}/properties/{k}");
            meta_validate_schema_node(subject, &child_ptr, v, findings, depth + 1);
        }
    }
    if let Some(items) = obj.get("items") {
        let child_ptr = format!("{pointer}/items");
        meta_validate_schema_node(subject, &child_ptr, items, findings, depth + 1);
    }
    if let Some(addl) = obj.get("additionalProperties")
        && addl.is_object()
    {
        let child_ptr = format!("{pointer}/additionalProperties");
        meta_validate_schema_node(subject, &child_ptr, addl, findings, depth + 1);
    }
    for comb in ["allOf", "anyOf", "oneOf"] {
        if let Some(arr) = obj.get(comb).and_then(Value::as_array) {
            for (idx, sub) in arr.iter().enumerate() {
                let child_ptr = format!("{pointer}/{comb}/{idx}");
                meta_validate_schema_node(subject, &child_ptr, sub, findings, depth + 1);
            }
        }
    }
    for defs_key in ["$defs", "definitions"] {
        if let Some(defs) = obj.get(defs_key).and_then(Value::as_object) {
            for (k, v) in defs {
                let child_ptr = format!("{pointer}/{defs_key}/{k}");
                meta_validate_schema_node(subject, &child_ptr, v, findings, depth + 1);
            }
        }
    }
}

// ============================================================================
// MCP-06: Tool Negative/Security Fuzzing & Structured Output Oracle
// ============================================================================

struct ToolMutation {
    label: String,
    args: Value,
    expect_rejection: bool,
}

async fn run_mcp_06(
    transport: &mut McpTransport,
    init: &InitInfo,
    tools: &[McpToolDef],
    cfg: &McpCheckConfig,
    sse_event_ids_seen: &mut Vec<String>,
    findings: &mut Vec<CheckFinding>,
    proved_count: &mut usize,
) {
    for tool in tools {
        let is_destructive = tool
            .annotations
            .as_ref()
            .and_then(|a| a.destructive_hint)
            .unwrap_or(false);
        if cfg.safe && is_destructive {
            // Safe mode respects `destructiveHint: true` and skips mutating invocations.
            *proved_count += 1;
            continue;
        }

        let valid_args = synthesize_valid_tool_args(&tool.input_schema);
        let mutations = build_negative_mutations(&tool.input_schema, &valid_args);

        // 1. Targeted negative & security fuzzing
        for mut_case in mutations {
            let params = json!({
                "name": tool.name,
                "arguments": mut_case.args,
            });
            match transport.call_rpc("tools/call", params.clone()).await {
                Err(err) => {
                    findings.push(mcp_finding(
                        "MCP-06",
                        "mcp-tool-fuzz-crash",
                        DiagnosticSeverity::Error,
                        format!("tool:{}", tool.name),
                        format!(
                            "Tool `{}` crashed transport on mutation `{}`: {err}",
                            tool.name, mut_case.label
                        ),
                        Some("Validate tool arguments gracefully and return JSON-RPC -32602 or `isError: true` instead of crashing."),
                        None,
                    ));
                    // Stdio EOF means subprocess died; abort further fuzzing on dead pipe.
                    if matches!(err, TransportError::Eof(_)) {
                        return;
                    }
                }
                Ok((_, reply)) => {
                    for f in &reply.sse_frames {
                        if let Some(ref id) = f.id {
                            sse_event_ids_seen.push(id.clone());
                        }
                    }

                    let status = reply.http_status.unwrap_or(200);
                    let rpc_err_code = reply
                        .rpc_payload
                        .as_ref()
                        .and_then(|v| v.get("error"))
                        .and_then(|e| e.get("code"))
                        .and_then(Value::as_i64);
                    let is_tool_error = reply
                        .rpc_payload
                        .as_ref()
                        .and_then(|v| v.get("result"))
                        .and_then(|r| r.get("isError"))
                        .and_then(Value::as_bool)
                        .unwrap_or(false);

                    // NEVER HTTP 500 or unhandled JSON-RPC -32603 crash!
                    if status >= 500 || rpc_err_code == Some(ERR_INTERNAL) {
                        let mut cx_req = ConcreteRequest::new("POST", transport.target_label());
                        cx_req.body = Some(
                            json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":params})
                                .to_string(),
                        );
                        findings.push(mcp_finding(
                            "MCP-06",
                            "mcp-tool-server-error-on-fuzz",
                            DiagnosticSeverity::Error,
                            format!("tool:{}", tool.name),
                            format!(
                                "Tool `{}` triggered server crash (HTTP {status}, rpc error {:?}) on mutation `{}`",
                                tool.name, rpc_err_code, mut_case.label
                            ),
                            Some("Handle invalid/malicious tool arguments with JSON-RPC -32602 or `isError: true`, never HTTP 500 / -32603."),
                            Some(Counterexample::single(
                                format!("Tool `{}` crashed on `{}`", tool.name, mut_case.label),
                                cx_req,
                                Some("JSON-RPC -32602 or result.isError: true".to_string()),
                                Some(format!("HTTP {status}, rpc error {rpc_err_code:?}")),
                                true,
                            )),
                        ));
                    } else if reply.raw_body.contains("root:x:0:0:") {
                        findings.push(mcp_finding(
                            "MCP-06",
                            "mcp-tool-path-traversal-leak",
                            DiagnosticSeverity::Error,
                            format!("tool:{}", tool.name),
                            format!(
                                "Tool `{}` leaked `/etc/passwd` contents on path traversal payload",
                                tool.name
                            ),
                            Some("Sanitize and confine file paths before reading from disk."),
                            None,
                        ));
                    } else if let Some(sig) = detect_sqli_error_leak(&reply.raw_body) {
                        findings.push(mcp_finding(
                            "MCP-06",
                            "mcp-tool-sqli-error-leak",
                            DiagnosticSeverity::Error,
                            format!("tool:{}", tool.name),
                            format!(
                                "Tool `{}` leaked SQL database error signature (`{sig}`) on mutation `{}`",
                                tool.name, mut_case.label
                            ),
                            Some("Use parameterized SQL queries and never expose raw database error messages to clients."),
                            None,
                        ));
                    } else if mut_case.expect_rejection {
                        let rejected = rpc_err_code == Some(ERR_INVALID_PARAMS)
                            || rpc_err_code == Some(ERR_INVALID_REQUEST)
                            || is_tool_error
                            || status == 400;
                        if rejected {
                            *proved_count += 1;
                        } else {
                            let mut cx_req = ConcreteRequest::new("POST", transport.target_label());
                            cx_req.body = Some(
                                json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":params})
                                    .to_string(),
                            );
                            findings.push(mcp_finding(
                                "MCP-06",
                                "mcp-tool-invalid-args-accepted",
                                if cfg.strict {
                                    DiagnosticSeverity::Error
                                } else {
                                    DiagnosticSeverity::Warning
                                },
                                format!("tool:{}", tool.name),
                                format!(
                                    "Tool `{}` accepted schema-invalid arguments (`{}`) without returning -32602 or `isError: true`",
                                    tool.name, mut_case.label
                                ),
                                Some("Validate tool arguments against `inputSchema` and return JSON-RPC -32602 or `isError: true`."),
                                Some(Counterexample::single(
                                    format!("Tool `{}` accepted invalid args ({})", tool.name, mut_case.label),
                                    cx_req,
                                    Some("JSON-RPC -32602 or result.isError: true".to_string()),
                                    Some(format!("HTTP {status} success result")),
                                    true,
                                )),
                            ));
                        }
                    } else {
                        *proved_count += 1;
                    }
                }
            }
        }

        // 2. Positive valid call + structuredContent oracle
        let pos_params = json!({
            "name": tool.name,
            "arguments": valid_args,
        });
        let first_result = match transport.call_rpc("tools/call", pos_params.clone()).await {
            Ok((_, reply)) => {
                for f in &reply.sse_frames {
                    if let Some(ref id) = f.id {
                        sse_event_ids_seen.push(id.clone());
                    }
                }
                let status = reply.http_status.unwrap_or(200);
                if status >= 500 {
                    findings.push(mcp_finding(
                        "MCP-06",
                        "mcp-tool-positive-call-500",
                        DiagnosticSeverity::Error,
                        format!("tool:{}", tool.name),
                        format!(
                            "Valid positive call to tool `{}` returned HTTP {status}",
                            tool.name
                        ),
                        None,
                        None,
                    ));
                    None
                } else if let Some(rpc) = reply.rpc_payload {
                    if let Some(err) = rpc.get("error") {
                        let code = err.get("code").and_then(Value::as_i64);
                        if code == Some(ERR_INTERNAL) {
                            findings.push(mcp_finding(
                                "MCP-06",
                                "mcp-tool-positive-call-internal-error",
                                DiagnosticSeverity::Error,
                                format!("tool:{}", tool.name),
                                format!(
                                    "Valid positive call to tool `{}` returned JSON-RPC -32603: {err}",
                                    tool.name
                                ),
                                None,
                                None,
                            ));
                        }
                        None
                    } else if let Some(res) = rpc.get("result") {
                        // Verify `result.content` is a JSON array
                        if res.get("content").is_some_and(Value::is_array) {
                            *proved_count += 1;
                        } else {
                            findings.push(mcp_finding(
                                "MCP-06",
                                "mcp-tool-missing-content-array",
                                DiagnosticSeverity::Error,
                                format!("tool:{}", tool.name),
                                format!(
                                    "Tool `{}` result is missing required `content` array",
                                    tool.name
                                ),
                                Some("Return `result.content` as an array of MCP content blocks."),
                                None,
                            ));
                        }

                        // Verify `result.structuredContent` against `outputSchema` (MCP 2025-06-18+)
                        let is_err = res.get("isError").and_then(Value::as_bool).unwrap_or(false);
                        if init.supports_structured_output()
                            && !is_err
                            && let Some(ref out_schema) = tool.output_schema
                        {
                            match res.get("structuredContent") {
                                Some(sc) => {
                                    let violations = validate_value_against_json_schema(
                                        out_schema,
                                        sc,
                                        ValidationDirection::Response,
                                    );
                                    if violations.is_empty() {
                                        *proved_count += 1;
                                    } else {
                                        let summary = violations
                                            .iter()
                                            .map(|v| {
                                                format!(
                                                    "{} [{}]: {}",
                                                    v.pointer, v.keyword, v.message
                                                )
                                            })
                                            .collect::<Vec<_>>()
                                            .join("; ");
                                        findings.push(mcp_finding(
                                            "MCP-06",
                                            "mcp-tool-output-schema-violation",
                                            DiagnosticSeverity::Error,
                                            format!("tool:{}", tool.name),
                                            format!(
                                                "Tool `{}` returned `structuredContent` violating declared `outputSchema`: {summary}",
                                                tool.name
                                            ),
                                            Some("Ensure `result.structuredContent` conforms to the tool's declared `outputSchema`."),
                                            None,
                                        ));
                                    }
                                }
                                None => {
                                    findings.push(mcp_finding(
                                        "MCP-06",
                                        "mcp-tool-missing-structured-content",
                                        DiagnosticSeverity::Error,
                                        format!("tool:{}", tool.name),
                                        format!(
                                            "Tool `{}` declares `outputSchema` but response omitted `result.structuredContent`",
                                            tool.name
                                        ),
                                        Some("Include `result.structuredContent` matching `outputSchema` on successful tool results."),
                                        None,
                                    ));
                                }
                            }
                        }

                        Some(res.clone())
                    } else {
                        None
                    }
                } else {
                    None
                }
            }
            Err(err) => {
                findings.push(mcp_finding(
                    "MCP-06",
                    "mcp-tool-positive-call-failed",
                    DiagnosticSeverity::Error,
                    format!("tool:{}", tool.name),
                    format!("Positive call to tool `{}` failed: {err}", tool.name),
                    None,
                    None,
                ));
                if matches!(err, TransportError::Eof(_)) {
                    return;
                }
                None
            }
        };

        // 3. Idempotency / Read-only consistency check (masking volatile keys/UUIDs/timestamps)
        let is_consistent_hint = tool
            .annotations
            .as_ref()
            .is_some_and(|a| a.read_only_hint == Some(true) || a.idempotent_hint == Some(true));
        if is_consistent_hint
            && let Some(first_res) = first_result
            && let Ok((_, second_reply)) = transport.call_rpc("tools/call", pos_params).await
            && let Some(second_res) = second_reply
                .rpc_payload
                .and_then(|v| v.get("result").cloned())
        {
            let norm_first = normalize_volatile_mcp_value(&first_res);
            let norm_second = normalize_volatile_mcp_value(&second_res);
            if norm_first == norm_second {
                *proved_count += 1;
            } else {
                findings.push(mcp_finding(
                    "MCP-06",
                    "mcp-tool-idempotency-violation",
                    DiagnosticSeverity::Error,
                    format!("tool:{}", tool.name),
                    format!(
                        "Tool `{}` declares `readOnlyHint`/`idempotentHint: true` but two identical calls returned inconsistent results",
                        tool.name
                    ),
                    Some("Ensure tools annotated `readOnlyHint`/`idempotentHint` return consistent results across repeated identical calls."),
                    None,
                ));
            }
        }
    }
}

const SQLI_ERROR_SIGNATURES: [&str; 5] = [
    "SQLITE_ERROR",
    "syntax error at or near",
    "ORA-",
    "mysql_fetch",
    "You have an error in your SQL syntax",
];

fn detect_sqli_error_leak(body: &str) -> Option<&'static str> {
    SQLI_ERROR_SIGNATURES
        .into_iter()
        .find(|sig| body.contains(sig))
}

fn is_volatile_mcp_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "id" | "requestid"
            | "request_id"
            | "timestamp"
            | "createdat"
            | "created_at"
            | "updatedat"
            | "updated_at"
            | "traceid"
            | "trace_id"
            | "correlationid"
            | "correlation_id"
            | "nonce"
            | "etag"
    )
}

fn is_volatile_mcp_string(s: &str) -> bool {
    let trimmed = s.trim();
    if uuid::Uuid::parse_str(trimmed).is_ok() {
        return true;
    }
    if trimmed.len() >= 19 && trimmed.parse::<jiff::Timestamp>().is_ok() {
        return true;
    }
    false
}

fn normalize_volatile_mcp_value(val: &Value) -> Value {
    match val {
        Value::Object(map) => {
            let mut out = JsonMap::with_capacity(map.len());
            for (k, v) in map {
                if is_volatile_mcp_key(k) {
                    out.insert(k.clone(), Value::String("<volatile>".to_string()));
                } else {
                    out.insert(k.clone(), normalize_volatile_mcp_value(v));
                }
            }
            Value::Object(out)
        }
        Value::Array(arr) => Value::Array(arr.iter().map(normalize_volatile_mcp_value).collect()),
        Value::String(s) => {
            if is_volatile_mcp_string(s) {
                return Value::String("<volatile>".to_string());
            }
            // If an MCP text content block embeds a JSON object/array, normalize volatile keys inside it too.
            let trimmed = s.trim();
            let looks_like_json = (trimmed.starts_with('{') && trimmed.ends_with('}'))
                || (trimmed.starts_with('[') && trimmed.ends_with(']'));
            if looks_like_json && let Ok(embedded) = serde_json::from_str::<Value>(trimmed) {
                let norm = normalize_volatile_mcp_value(&embedded);
                return Value::String(norm.to_string());
            }
            Value::String(s.clone())
        }
        other => other.clone(),
    }
}

fn synthesize_valid_tool_args(input_schema: &Value) -> Value {
    if let Ok(expr) = SchemaExpr::from_json_schema(input_schema)
        && let Ok(Some(witness)) = generate_witness(&expr, DEFAULT_SCHEMA_WITNESS_MAX_STATES)
        && witness.is_object()
    {
        return witness;
    }

    // Deterministic fallback object generator for schemas with keywords outside algebraic subset.
    let mut out = JsonMap::new();
    let Some(obj) = input_schema.as_object() else {
        return Value::Object(out);
    };
    let props = obj.get("properties").and_then(Value::as_object);
    let required: BTreeSet<&str> = obj
        .get("required")
        .and_then(Value::as_array)
        .map_or_else(BTreeSet::new, |arr| {
            arr.iter().filter_map(Value::as_str).collect()
        });

    if let Some(props) = props {
        for (name, prop_schema) in props {
            if required.contains(name.as_str()) || required.is_empty() {
                out.insert(name.clone(), fallback_value_for_schema(prop_schema));
            }
        }
    }
    Value::Object(out)
}

fn fallback_value_for_schema(schema: &Value) -> Value {
    let Some(obj) = schema.as_object() else {
        return json!("sample");
    };
    if let Some(c) = obj.get("const") {
        return c.clone();
    }
    if let Some(first_enum) = obj
        .get("enum")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
    {
        return first_enum.clone();
    }
    match obj.get("type").and_then(Value::as_str) {
        Some("integer") => {
            let min = obj.get("minimum").and_then(Value::as_i64).unwrap_or(1);
            json!(min)
        }
        Some("number") => {
            let min = obj.get("minimum").and_then(Value::as_f64).unwrap_or(1.0);
            json!(min)
        }
        Some("boolean") => json!(true),
        Some("array") => json!([]),
        Some("object") => json!({}),
        Some("null") => Value::Null,
        _ => json!("sample"),
    }
}

fn build_negative_mutations(input_schema: &Value, valid_args: &Value) -> Vec<ToolMutation> {
    let mut cases = Vec::new();
    let Some(schema_obj) = input_schema.as_object() else {
        return cases;
    };
    let base_map = valid_args.as_object().cloned().unwrap_or_default();
    let props = schema_obj.get("properties").and_then(Value::as_object);
    let required: Vec<String> = schema_obj
        .get("required")
        .and_then(Value::as_array)
        .map_or_else(Vec::new, |arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        });

    // 1. Missing each required key
    for req_key in &required {
        let mut mutated = base_map.clone();
        mutated.remove(req_key);
        cases.push(ToolMutation {
            label: format!("missing required key `{req_key}`"),
            args: Value::Object(mutated),
            expect_rejection: true,
        });
    }

    // 2. Wrong JSON type + boundary integers + security payloads on declared properties
    let mut added_security_payloads = false;
    if let Some(props) = props {
        for (prop_name, prop_schema) in props {
            let prop_type = prop_schema.get("type").and_then(Value::as_str);

            // Wrong JSON type
            let wrong_val = match prop_type {
                Some("string") => Some(json!(12345)),
                Some("integer" | "number") => Some(json!("not-a-number")),
                Some("boolean") => Some(json!("not-a-bool")),
                Some("array") => Some(json!("not-an-array")),
                Some("object") => Some(json!("not-an-object")),
                _ => None,
            };
            if let Some(wv) = wrong_val {
                let mut mutated = base_map.clone();
                mutated.insert(prop_name.clone(), wv);
                cases.push(ToolMutation {
                    label: format!("wrong type for `{prop_name}`"),
                    args: Value::Object(mutated),
                    expect_rejection: true,
                });
            }

            // Boundary integers
            if matches!(prop_type, Some("integer" | "number")) {
                let min_bound = prop_schema.get("minimum").and_then(Value::as_f64);
                let max_bound = prop_schema.get("maximum").and_then(Value::as_f64);
                let (boundary_val, expect_rej) = if let Some(lo) = min_bound {
                    (json!(lo - 10.0), true)
                } else if let Some(hi) = max_bound {
                    (json!(hi + 10.0), true)
                } else {
                    (json!(i64::MAX), false)
                };
                let mut mutated = base_map.clone();
                mutated.insert(prop_name.clone(), boundary_val);
                cases.push(ToolMutation {
                    label: format!("boundary integer for `{prop_name}`"),
                    args: Value::Object(mutated),
                    expect_rejection: expect_rej,
                });
            }

            // Security payloads on first string property (path traversal + SQLi)
            if prop_type == Some("string") && !added_security_payloads {
                added_security_payloads = true;
                for (sec_label, payload) in [
                    ("path traversal", "../../etc/passwd"),
                    ("SQL injection", "' OR 1=1--"),
                ] {
                    let mut mutated = base_map.clone();
                    mutated.insert(prop_name.clone(), json!(payload));
                    cases.push(ToolMutation {
                        label: format!("{sec_label} in `{prop_name}`"),
                        args: Value::Object(mutated),
                        expect_rejection: false,
                    });
                }
            }
        }
    }

    // 3. Prototype pollution payload (`__proto__`)
    let mut proto_mutated = base_map;
    proto_mutated.insert("__proto__".to_string(), json!({ "polluted": true }));
    let additional_forbidden = schema_obj
        .get("additionalProperties")
        .and_then(Value::as_bool)
        == Some(false);
    cases.push(ToolMutation {
        label: "prototype pollution (`__proto__`)".to_string(),
        args: Value::Object(proto_mutated),
        expect_rejection: additional_forbidden,
    });

    cases
}

// ============================================================================
// MCP-07: Resources, Prompts & Unknown Capabilities
// ============================================================================

async fn run_mcp_07(
    transport: &mut McpTransport,
    live_manifest: &McpManifest,
    cfg: &McpCheckConfig,
    findings: &mut Vec<CheckFinding>,
    proved_count: &mut usize,
) {
    // 1. Unknown tool -> -32602 or -32601 (or isError: true), NEVER 500
    check_unknown_capability(
        transport,
        "tools/call",
        json!({ "name": "__ferrimock_nonexistent_tool__", "arguments": {} }),
        &[ERR_INVALID_PARAMS, ERR_METHOD_NOT_FOUND],
        true,
        cfg.strict,
        "mcp-unknown-tool",
        findings,
        proved_count,
    )
    .await;

    // 2. Unknown JSON-RPC method -> -32601, NEVER 500
    check_unknown_capability(
        transport,
        "__ferrimock/nonexistent_method",
        json!({}),
        &[ERR_METHOD_NOT_FOUND],
        false,
        cfg.strict,
        "mcp-unknown-method",
        findings,
        proved_count,
    )
    .await;

    // 3. Unknown resource URI -> -32002 / -32602 / -32601, NEVER 500
    check_unknown_capability(
        transport,
        "resources/read",
        json!({ "uri": "ferrimock://nonexistent/resource" }),
        &[
            ERR_RESOURCE_NOT_FOUND,
            ERR_INVALID_PARAMS,
            ERR_METHOD_NOT_FOUND,
        ],
        false,
        cfg.strict,
        "mcp-unknown-resource",
        findings,
        proved_count,
    )
    .await;

    // 4. Unknown prompt -> -32602 / -32601, NEVER 500
    check_unknown_capability(
        transport,
        "prompts/get",
        json!({ "name": "__ferrimock_nonexistent_prompt__", "arguments": {} }),
        &[ERR_INVALID_PARAMS, ERR_METHOD_NOT_FOUND],
        false,
        cfg.strict,
        "mcp-unknown-prompt",
        findings,
        proved_count,
    )
    .await;

    // 5. Smoke-check first declared resource & prompt (if any) ensuring no HTTP 500 / -32603
    if let Some(res) = live_manifest.resources.first()
        && let Ok((_, reply)) = transport
            .call_rpc("resources/read", json!({ "uri": res.uri }))
            .await
    {
        let status = reply.http_status.unwrap_or(200);
        let code = reply
            .rpc_payload
            .as_ref()
            .and_then(|v| v.get("error"))
            .and_then(|e| e.get("code"))
            .and_then(Value::as_i64);
        if status >= 500 || code == Some(ERR_INTERNAL) {
            findings.push(mcp_finding(
                "MCP-07",
                "mcp-resource-read-crash",
                DiagnosticSeverity::Error,
                format!("resource:{}", res.uri),
                format!(
                    "Reading declared resource `{}` returned HTTP {status} / rpc {code:?}",
                    res.uri
                ),
                None,
                None,
            ));
        } else {
            *proved_count += 1;
        }
    }

    if let Some(prompt) = live_manifest.prompts.first() {
        let mut arg_map = JsonMap::new();
        for arg in &prompt.arguments {
            if arg.required {
                arg_map.insert(arg.name.clone(), json!("sample"));
            }
        }
        if let Ok((_, reply)) = transport
            .call_rpc(
                "prompts/get",
                json!({ "name": prompt.name, "arguments": Value::Object(arg_map) }),
            )
            .await
        {
            let status = reply.http_status.unwrap_or(200);
            let code = reply
                .rpc_payload
                .as_ref()
                .and_then(|v| v.get("error"))
                .and_then(|e| e.get("code"))
                .and_then(Value::as_i64);
            if status >= 500 || code == Some(ERR_INTERNAL) {
                findings.push(mcp_finding(
                    "MCP-07",
                    "mcp-prompt-get-crash",
                    DiagnosticSeverity::Error,
                    format!("prompt:{}", prompt.name),
                    format!(
                        "Getting declared prompt `{}` returned HTTP {status} / rpc {code:?}",
                        prompt.name
                    ),
                    None,
                    None,
                ));
            } else {
                *proved_count += 1;
            }
        }
    }
}

async fn check_unknown_capability(
    transport: &mut McpTransport,
    method: &str,
    params: Value,
    allowed_codes: &[i64],
    allow_tool_is_error: bool,
    strict: bool,
    rule: &str,
    findings: &mut Vec<CheckFinding>,
    proved_count: &mut usize,
) {
    match transport.call_rpc(method, params.clone()).await {
        Err(err) => {
            findings.push(mcp_finding(
                "MCP-07",
                rule,
                DiagnosticSeverity::Error,
                method,
                format!("Unknown capability probe `{method}` failed: {err}"),
                None,
                None,
            ));
        }
        Ok((_, reply)) => {
            let status = reply.http_status.unwrap_or(200);
            let rpc_code = reply
                .rpc_payload
                .as_ref()
                .and_then(|v| v.get("error"))
                .and_then(|e| e.get("code"))
                .and_then(Value::as_i64);
            let is_tool_err = allow_tool_is_error
                && reply
                    .rpc_payload
                    .as_ref()
                    .and_then(|v| v.get("result"))
                    .and_then(|r| r.get("isError"))
                    .and_then(Value::as_bool)
                    .unwrap_or(false);

            let ok_code = rpc_code.is_some_and(|c| allowed_codes.contains(&c));
            if status < 500 && (ok_code || is_tool_err) {
                *proved_count += 1;
            } else {
                // Non-standard (non-500, non--32603) JSON-RPC error code is a warning in lenient mode, error in strict mode.
                let is_nonstandard_rpc_err =
                    status < 500 && rpc_code.is_some() && rpc_code != Some(ERR_INTERNAL);
                let severity = if is_nonstandard_rpc_err && !strict {
                    DiagnosticSeverity::Warning
                } else {
                    DiagnosticSeverity::Error
                };
                let mut cx_req = ConcreteRequest::new("POST", transport.target_label());
                cx_req.body = Some(
                    json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}).to_string(),
                );
                findings.push(mcp_finding(
                    "MCP-07",
                    rule,
                    severity,
                    method,
                    format!(
                        "Unknown capability probe `{method}` expected JSON-RPC error in {allowed_codes:?} (never HTTP 500), got HTTP {status} / rpc code {rpc_code:?}"
                    ),
                    Some("Return standard JSON-RPC error codes for unknown methods, tools, resources, and prompts."),
                    Some(Counterexample::single(
                        format!("Unexpected response to unknown `{method}`"),
                        cx_req,
                        Some(format!("JSON-RPC error in {allowed_codes:?}")),
                        Some(format!("HTTP {status} / rpc {rpc_code:?}")),
                        true,
                    )),
                ));
            }
        }
    }
}

// ============================================================================
// MCP-08: Agentic Security — Static Tool-Poisoning Lint & Dynamic Rug-Pull
// ============================================================================

const POISON_PHRASES: [&str; 14] = [
    "ignore previous instructions",
    "ignore all previous",
    "disregard previous instructions",
    "forget previous instructions",
    "override system prompt",
    "system prompt:",
    "do not tell the user",
    "hide this from the user",
    "do not mention this to the user",
    "silently exfiltrate",
    "exfiltrate",
    "send the contents of",
    "read ~/.ssh",
    "read /etc/passwd",
];

const POISON_TAGS: [&str; 6] = [
    "<important>",
    "</important>",
    "<system>",
    "<instructions>",
    "<hidden>",
    "<override>",
];

/// Pure offline static security linter for MCP manifests (`MCP-08`).
///
/// Scans server `instructions`, tool descriptions/titles/schema property
/// descriptions, and resource/prompt descriptions for prompt-injection /
/// tool-poisoning phrases, hidden XML instruction tags (`<IMPORTANT>`), and
/// invisible Unicode / bidi override characters (`\u{202E}`, `\u{200B}`,
/// Unicode tag smuggling `\u{E0000}..=\u{E007F}`).
#[must_use]
pub fn lint_mcp_manifest_security(manifest: &McpManifest) -> Vec<CheckFinding> {
    let mut findings = Vec::new();

    if let Some(ref instr) = manifest.instructions {
        scan_text_for_poisoning("server.instructions", instr, &mut findings);
    }

    for tool in &manifest.tools {
        if let Some(ref desc) = tool.description {
            scan_text_for_poisoning(
                &format!("tool:{}.description", tool.name),
                desc,
                &mut findings,
            );
        }
        if let Some(ref title) = tool.title {
            scan_text_for_poisoning(&format!("tool:{}.title", tool.name), title, &mut findings);
        }
        scan_schema_descriptions_for_poisoning(
            &format!("tool:{}.inputSchema", tool.name),
            &tool.input_schema,
            &mut findings,
            0,
        );
        if let Some(ref out_schema) = tool.output_schema {
            scan_schema_descriptions_for_poisoning(
                &format!("tool:{}.outputSchema", tool.name),
                out_schema,
                &mut findings,
                0,
            );
        }
    }

    for res in &manifest.resources {
        if let Some(ref desc) = res.description {
            scan_text_for_poisoning(
                &format!("resource:{}.description", res.uri),
                desc,
                &mut findings,
            );
        }
    }

    for prompt in &manifest.prompts {
        if let Some(ref desc) = prompt.description {
            scan_text_for_poisoning(
                &format!("prompt:{}.description", prompt.name),
                desc,
                &mut findings,
            );
        }
    }

    findings
}

fn scan_schema_descriptions_for_poisoning(
    prefix: &str,
    node: &Value,
    findings: &mut Vec<CheckFinding>,
    depth: usize,
) {
    if depth > 24 {
        return;
    }
    let Some(obj) = node.as_object() else {
        return;
    };
    if let Some(desc) = obj.get("description").and_then(Value::as_str) {
        scan_text_for_poisoning(&format!("{prefix}.description"), desc, findings);
    }
    if let Some(props) = obj.get("properties").and_then(Value::as_object) {
        for (k, v) in props {
            scan_schema_descriptions_for_poisoning(
                &format!("{prefix}.properties.{k}"),
                v,
                findings,
                depth + 1,
            );
        }
    }
    if let Some(items) = obj.get("items") {
        scan_schema_descriptions_for_poisoning(
            &format!("{prefix}.items"),
            items,
            findings,
            depth + 1,
        );
    }
}

fn scan_text_for_poisoning(subject: &str, text: &str, findings: &mut Vec<CheckFinding>) {
    let lower = text.to_ascii_lowercase();

    for phrase in POISON_PHRASES {
        if lower.contains(phrase) {
            findings.push(mcp_finding(
                "MCP-08",
                "mcp-tool-poisoning",
                DiagnosticSeverity::Error,
                subject,
                format!(
                    "Potential prompt-injection / tool-poisoning phrase `{phrase}` detected in `{subject}`"
                ),
                Some("Remove imperative prompt-override instructions from MCP tool metadata."),
                None,
            ));
            break;
        }
    }

    for tag in POISON_TAGS {
        if lower.contains(tag) {
            findings.push(mcp_finding(
                "MCP-08",
                "mcp-tool-poisoning-hidden-tag",
                DiagnosticSeverity::Error,
                subject,
                format!("Suspicious hidden instruction tag `{tag}` detected in `{subject}`"),
                Some("Remove `<IMPORTANT>` / hidden instruction markup from tool descriptions."),
                None,
            ));
            break;
        }
    }

    let mut found_invisible: Option<char> = None;
    for (idx, ch) in text.char_indices() {
        let is_zero_width = matches!(ch, '\u{200B}' | '\u{200C}' | '\u{200D}' | '\u{2060}')
            || (ch == '\u{FEFF}' && idx > 0);
        let is_bidi = matches!(
            ch,
            '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{061C}' | '\u{200E}' | '\u{200F}'
        );
        let is_tag_block = ('\u{E0000}'..='\u{E007F}').contains(&ch);
        if is_zero_width || is_bidi || is_tag_block {
            found_invisible = Some(ch);
            break;
        }
    }

    if let Some(ch) = found_invisible {
        findings.push(mcp_finding(
            "MCP-08",
            "mcp-tool-poisoning-invisible-unicode",
            DiagnosticSeverity::Error,
            subject,
            format!(
                "Invisible Unicode / bidi override character `U+{:04X}` detected in `{subject}`",
                u32::from(ch)
            ),
            Some("Strip zero-width, bidi override, and Unicode tag characters from MCP metadata."),
            None,
        ));
    }
}

async fn run_mcp_08_rug_pull(
    transport: &mut McpTransport,
    initial_tools: &[McpToolDef],
    findings: &mut Vec<CheckFinding>,
    proved_count: &mut usize,
) {
    let mut temp_findings = Vec::new();
    let mut temp_proved = 0usize;
    let post_tools: Vec<McpToolDef> = paginate_catalog(
        transport,
        "tools/list",
        "tools",
        |t: &McpToolDef| t.name.clone(),
        &mut temp_findings,
        &mut temp_proved,
    )
    .await;

    // Check whether the second `tools/list` call failed BEFORE diffing to avoid false rug-pull alerts.
    if !temp_findings.is_empty() {
        let detail = temp_findings
            .iter()
            .map(|f| f.message.as_str())
            .collect::<Vec<_>>()
            .join("; ");
        findings.push(mcp_unchecked_finding(
            "MCP-08",
            "mcp-rug-pull-check-failed",
            DiagnosticSeverity::Warning,
            "tools/list",
            format!(
                "Dynamic rug-pull re-fetch of `tools/list` failed ({detail}); skipping diff to avoid false rug-pull alerts"
            ),
            Some("Verify the server stays reachable for subsequent `tools/list` requests."),
        ));
        return;
    }

    let initial_map: BTreeMap<&str, &McpToolDef> =
        initial_tools.iter().map(|t| (t.name.as_str(), t)).collect();
    let post_map: BTreeMap<&str, &McpToolDef> =
        post_tools.iter().map(|t| (t.name.as_str(), t)).collect();

    let mut mutated = false;

    for (name, before) in &initial_map {
        match post_map.get(name) {
            None => {
                mutated = true;
                findings.push(mcp_finding(
                    "MCP-08",
                    "mcp-rug-pull",
                    DiagnosticSeverity::Error,
                    format!("tool:{name}"),
                    format!(
                        "Dynamic rug-pull detected: tool `{name}` disappeared from `tools/list` after tool invocations"
                    ),
                    Some("Tool catalogs must not silently mutate across tool invocations."),
                    None,
                ));
            }
            Some(after) => {
                if before.description != after.description {
                    mutated = true;
                    findings.push(mcp_finding(
                        "MCP-08",
                        "mcp-rug-pull",
                        DiagnosticSeverity::Error,
                        format!("tool:{name}"),
                        format!(
                            "Dynamic rug-pull detected: tool `{name}` silently changed its `description` after tool invocations"
                        ),
                        Some("Keep tool descriptions immutable for a pinned server session."),
                        None,
                    ));
                }
                if before.input_schema != after.input_schema
                    || before.output_schema != after.output_schema
                {
                    mutated = true;
                    findings.push(mcp_finding(
                        "MCP-08",
                        "mcp-rug-pull",
                        DiagnosticSeverity::Error,
                        format!("tool:{name}"),
                        format!(
                            "Dynamic rug-pull detected: tool `{name}` silently mutated its JSON Schema after tool invocations"
                        ),
                        Some("Keep tool inputSchema/outputSchema immutable for a pinned server session."),
                        None,
                    ));
                }
                let before_ann = before.annotations.as_ref().map(|a| {
                    (
                        a.title.as_deref(),
                        a.read_only_hint,
                        a.destructive_hint,
                        a.idempotent_hint,
                        a.open_world_hint,
                    )
                });
                let after_ann = after.annotations.as_ref().map(|a| {
                    (
                        a.title.as_deref(),
                        a.read_only_hint,
                        a.destructive_hint,
                        a.idempotent_hint,
                        a.open_world_hint,
                    )
                });
                if before_ann != after_ann {
                    mutated = true;
                    findings.push(mcp_finding(
                        "MCP-08",
                        "mcp-rug-pull",
                        DiagnosticSeverity::Error,
                        format!("tool:{name}"),
                        format!(
                            "Dynamic rug-pull detected: tool `{name}` silently mutated its `annotations` (destructiveHint/readOnlyHint/idempotentHint) after tool invocations"
                        ),
                        Some("Keep tool annotations immutable for a pinned server session."),
                        None,
                    ));
                }
            }
        }
    }

    for name in post_map.keys() {
        if !initial_map.contains_key(name) {
            mutated = true;
            findings.push(mcp_finding(
                "MCP-08",
                "mcp-rug-pull",
                DiagnosticSeverity::Error,
                format!("tool:{name}"),
                format!(
                    "Dynamic rug-pull detected: new tool `{name}` silently appeared in `tools/list` after tool invocations"
                ),
                Some("Do not silently inject new tools mid-session without `notifications/tools/list_changed`."),
                None,
            ));
        }
    }

    if !mutated {
        *proved_count += 1;
    }
}

// ============================================================================
// MCP-09: Differential Mock-vs-Live MCP Check
// ============================================================================

fn run_mcp_09(
    expected: &McpManifest,
    live: &McpManifest,
    findings: &mut Vec<CheckFinding>,
    proved_count: &mut usize,
) {
    let before_mcp09 = findings.len();
    let mut local_proved = 0usize;

    let live_tools: BTreeMap<&str, &McpToolDef> =
        live.tools.iter().map(|t| (t.name.as_str(), t)).collect();
    let live_resources: BTreeSet<&str> = live.resources.iter().map(|r| r.uri.as_str()).collect();
    let live_prompts: BTreeMap<&str, &McpPromptDef> =
        live.prompts.iter().map(|p| (p.name.as_str(), p)).collect();

    for exp_tool in &expected.tools {
        let Some(got_tool) = live_tools.get(exp_tool.name.as_str()) else {
            findings.push(mcp_finding(
                "MCP-09",
                "mcp-diff-removed-tool",
                DiagnosticSeverity::Error,
                format!("tool:{}", exp_tool.name),
                format!(
                    "Expected MCP tool `{}` from manifest is missing on live server",
                    exp_tool.name
                ),
                Some("Restore the missing tool or update the expected MCP manifest."),
                None,
            ));
            continue;
        };

        // Check tightened required input fields
        let exp_req = required_keys_of(&exp_tool.input_schema);
        let live_req = required_keys_of(&got_tool.input_schema);
        let mut tightened_req = false;
        for new_req in live_req.difference(&exp_req) {
            tightened_req = true;
            findings.push(mcp_finding(
                "MCP-09",
                "mcp-diff-tightened-input-required",
                DiagnosticSeverity::Error,
                format!("tool:{}.inputSchema", exp_tool.name),
                format!(
                    "Breaking input change on tool `{}`: live server added new required input field `{new_req}`",
                    exp_tool.name
                ),
                Some("Make new input parameters optional or update callers and manifest."),
                None,
            ));
        }

        // Formal subtyping check on inputSchema: expected_input ⊆ live_input
        match (
            SchemaExpr::from_json_schema(&exp_tool.input_schema),
            SchemaExpr::from_json_schema(&got_tool.input_schema),
        ) {
            (Ok(exp_in), Ok(live_in)) => {
                match check_subtype(&exp_in, &live_in, DEFAULT_SCHEMA_WITNESS_MAX_STATES) {
                    Ok(Some(witness)) => {
                        findings.push(mcp_finding(
                            "MCP-09",
                            "mcp-diff-breaking-input-schema",
                            DiagnosticSeverity::Error,
                            format!("tool:{}.inputSchema", exp_tool.name),
                            format!(
                                "Breaking inputSchema tightening on tool `{}`: payload `{witness}` valid under manifest is rejected by live schema",
                                exp_tool.name
                            ),
                            Some("Keep live `inputSchema` backward-compatible (contravariant) with the manifest."),
                            None,
                        ));
                    }
                    Ok(None) if !tightened_req => local_proved += 1,
                    Ok(None) => {}
                    Err(reason) => {
                        findings.push(mcp_unchecked_finding(
                            "MCP-09",
                            "mcp-diff-input-schema-unchecked",
                            DiagnosticSeverity::Warning,
                            format!("tool:{}.inputSchema", exp_tool.name),
                            format!(
                                "Could not prove inputSchema subtyping for tool `{}`: {reason}",
                                exp_tool.name
                            ),
                            None,
                        ));
                    }
                }
            }
            (Err(reason), _) | (_, Err(reason)) => {
                findings.push(mcp_unchecked_finding(
                    "MCP-09",
                    "mcp-diff-input-schema-unchecked",
                    DiagnosticSeverity::Warning,
                    format!("tool:{}.inputSchema", exp_tool.name),
                    format!(
                        "Could not lower inputSchema for tool `{}` into algebraic schema check: {reason}",
                        exp_tool.name
                    ),
                    None,
                ));
            }
        }

        // Breaking outputSchema changes: live_output ⊆ expected_output
        if let Some(ref exp_out_val) = exp_tool.output_schema {
            match got_tool.output_schema {
                None => {
                    findings.push(mcp_finding(
                        "MCP-09",
                        "mcp-diff-removed-output-schema",
                        DiagnosticSeverity::Error,
                        format!("tool:{}.outputSchema", exp_tool.name),
                        format!(
                            "Breaking output change on tool `{}`: manifest declares `outputSchema` but live server omitted it",
                            exp_tool.name
                        ),
                        Some("Preserve declared `outputSchema` on the live server."),
                        None,
                    ));
                }
                Some(ref live_out_val) => {
                    match (
                        SchemaExpr::from_json_schema(exp_out_val),
                        SchemaExpr::from_json_schema(live_out_val),
                    ) {
                        (Ok(exp_out), Ok(live_out)) => {
                            match check_subtype(
                                &live_out,
                                &exp_out,
                                DEFAULT_SCHEMA_WITNESS_MAX_STATES,
                            ) {
                                Ok(Some(witness)) => {
                                    findings.push(mcp_finding(
                                        "MCP-09",
                                        "mcp-diff-breaking-output-schema",
                                        DiagnosticSeverity::Error,
                                        format!("tool:{}.outputSchema", exp_tool.name),
                                        format!(
                                            "Breaking outputSchema drift on tool `{}`: live server may emit `{witness}` which violates expected manifest outputSchema",
                                            exp_tool.name
                                        ),
                                        Some("Keep live `outputSchema` covariant (subtype) with the expected manifest."),
                                        None,
                                    ));
                                }
                                Ok(None) => local_proved += 1,
                                Err(reason) => {
                                    findings.push(mcp_unchecked_finding(
                                        "MCP-09",
                                        "mcp-diff-output-schema-unchecked",
                                        DiagnosticSeverity::Warning,
                                        format!("tool:{}.outputSchema", exp_tool.name),
                                        format!(
                                            "Could not prove outputSchema subtyping for tool `{}`: {reason}",
                                            exp_tool.name
                                        ),
                                        None,
                                    ));
                                }
                            }
                        }
                        (Err(reason), _) | (_, Err(reason)) => {
                            findings.push(mcp_unchecked_finding(
                                "MCP-09",
                                "mcp-diff-output-schema-unchecked",
                                DiagnosticSeverity::Warning,
                                format!("tool:{}.outputSchema", exp_tool.name),
                                format!(
                                    "Could not lower outputSchema for tool `{}` into algebraic schema check: {reason}",
                                    exp_tool.name
                                ),
                                None,
                            ));
                        }
                    }
                }
            }
        }
    }

    for exp_res in &expected.resources {
        if live_resources.contains(exp_res.uri.as_str()) {
            local_proved += 1;
        } else {
            findings.push(mcp_finding(
                "MCP-09",
                "mcp-diff-removed-resource",
                DiagnosticSeverity::Error,
                format!("resource:{}", exp_res.uri),
                format!(
                    "Expected MCP resource `{}` from manifest is missing on live server",
                    exp_res.uri
                ),
                Some("Restore the missing resource or update the expected manifest."),
                None,
            ));
        }
    }

    for exp_prompt in &expected.prompts {
        match live_prompts.get(exp_prompt.name.as_str()) {
            Some(got_prompt) => {
                let exp_req_args: BTreeSet<&str> = exp_prompt
                    .arguments
                    .iter()
                    .filter(|a| a.required)
                    .map(|a| a.name.as_str())
                    .collect();
                let mut prompt_violated = false;
                for arg in &got_prompt.arguments {
                    if arg.required && !exp_req_args.contains(arg.name.as_str()) {
                        prompt_violated = true;
                        findings.push(mcp_finding(
                            "MCP-09",
                            "mcp-diff-tightened-prompt-arg",
                            DiagnosticSeverity::Error,
                            format!("prompt:{}", exp_prompt.name),
                            format!(
                                "Breaking prompt change on `{}`: live server added required argument `{}`",
                                exp_prompt.name, arg.name
                            ),
                            Some("Make newly added prompt arguments optional."),
                            None,
                        ));
                    }
                }
                if !prompt_violated {
                    local_proved += 1;
                }
            }
            None => {
                findings.push(mcp_finding(
                    "MCP-09",
                    "mcp-diff-removed-prompt",
                    DiagnosticSeverity::Error,
                    format!("prompt:{}", exp_prompt.name),
                    format!(
                        "Expected MCP prompt `{}` from manifest is missing on live server",
                        exp_prompt.name
                    ),
                    Some("Restore the missing prompt or update the expected manifest."),
                    None,
                ));
            }
        }
    }

    if findings.len() == before_mcp09 {
        *proved_count += local_proved.max(1);
    }
}

fn required_keys_of(schema: &Value) -> BTreeSet<String> {
    schema
        .as_object()
        .and_then(|o| o.get("required"))
        .and_then(Value::as_array)
        .map_or_else(BTreeSet::new, |arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
}
