//! MCP 2025-11-25 conformance and security probes (`MCP-01..10`).
//!
//! Every verdict is about the requests that were sent. A broken MUST of the
//! specification is an error, a broken SHOULD a warning, and behaviour the
//! specification does not speak about at most a note.
//!
//! Supports both Streamable HTTP ([`McpTarget::Http`]) and newline-delimited
//! JSON-RPC stdio subprocesses ([`McpTarget::Stdio`]) via a unified async
//! transport abstraction, plus offline static manifest security linting via
//! [`lint_mcp_manifest_security`].

use std::collections::{BTreeMap, BTreeSet};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ferrimock::mcp::manifest::McpManifest;
use ferrimock::mcp::modern;
use ferrimock::mcp::protocol::{
    ERR_INTERNAL, ERR_INVALID_PARAMS, ERR_INVALID_REQUEST, ERR_METHOD_NOT_FOUND, ERR_PARSE,
    ERR_RESOURCE_NOT_FOUND, McpPromptDef, McpResourceDef, McpResourceTemplateDef, McpToolDef,
    id_to_key,
};
use ferrimock::mcp::{MODERN_PROTOCOL_VERSION, SUPPORTED_PROTOCOL_VERSIONS};
use ferrimock::spec::validate::{ValidationDirection, validate_value_against_json_schema};
use ferrimock::streaming::SseFrameParser;
use ferrimock::types::SseMessage;
use rustc_hash::{FxHashMap, FxHashSet};
use serde::de::DeserializeOwned;
use serde_json::{Map as JsonMap, Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

use crate::report::{CheckOutcome, CheckReport};
use crate::schema_witness::{SchemaExpr, check_json_schema_subtype, generate_witness};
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
    /// When `true` (default), only call tools whose annotations say
    /// `readOnlyHint: true` or `destructiveHint: false`. The specification makes
    /// an unannotated tool destructive.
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
    content_type: String,
    body: String,
}

impl RawHttpReply {
    fn rpc_error_code(&self) -> Option<i64> {
        let payload = if is_event_stream(&self.content_type) {
            let mut parser = SseFrameParser::default();
            extract_rpc_from_sse(&parser.push(&self.body), None)
        } else {
            serde_json::from_str::<Value>(&self.body).ok()
        };
        payload?.get("error")?.get("code")?.as_i64()
    }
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
    /// Speak `2026-07-28`: everything a request needs is in the request.
    stateless: bool,
    /// Schemas of the tools found, which name the headers a call has to carry.
    tool_schemas: FxHashMap<String, Value>,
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
            stateless: false,
            tool_schemas: FxHashMap::default(),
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
        if self.stateless {
            let schema = payload
                .pointer("/params/name")
                .and_then(Value::as_str)
                .and_then(|name| self.tool_schemas.get(name));
            for (name, value) in modern::request_headers(payload, schema) {
                req = req.header(name, value);
            }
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
            let mut decoder = Utf8Chunks::default();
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
                        let chunk_str = decoder.push(&bytes);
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

        let mut resp = req.send().await.map_err(|e| {
            if e.is_timeout() {
                TransportError::Timeout(format!("Raw HTTP request timed out: {e}"))
            } else {
                TransportError::Io(format!("Raw HTTP request failed: {e}"))
            }
        })?;

        let status = resp.status().as_u16();
        let content_type = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        let body = if is_event_stream(&content_type) {
            // An open stream may never end; what arrives at once is enough.
            let deadline =
                tokio::time::Instant::now() + self.timeout.min(Duration::from_millis(250));
            let mut decoder = Utf8Chunks::default();
            let mut body = String::new();
            while let Ok(Ok(Some(bytes))) = tokio::time::timeout_at(deadline, resp.chunk()).await {
                body.push_str(&decoder.push(&bytes));
            }
            body
        } else {
            resp.text()
                .await
                .map_err(|e| TransportError::Io(format!("Failed reading raw HTTP body: {e}")))?
        };

        Ok(RawHttpReply {
            status,
            content_type,
            body,
        })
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
        let mut decoder = Utf8Chunks::default();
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
                    let chunk_str = decoder.push(&bytes);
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
    stateless: bool,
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
            stateless: false,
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

    fn is_stateless(&self) -> bool {
        match self {
            Self::Http(h) => h.stateless,
            Self::Stdio(s) => s.stateless,
        }
    }

    fn set_stateless(&mut self, stateless: bool) {
        match self {
            Self::Http(h) => {
                h.stateless = stateless;
                h.protocol_version = stateless.then(|| MODERN_PROTOCOL_VERSION.to_string());
            }
            Self::Stdio(s) => s.stateless = stateless,
        }
    }

    async fn call_rpc(
        &mut self,
        method: &str,
        mut params: Value,
    ) -> Result<(u64, RpcCallReply), TransportError> {
        let id = self.alloc_id();
        if self.is_stateless() {
            modern::stamp(&mut params, CLIENT_NAME);
        }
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
}

/// Decodes a byte stream whose chunks may split a character.
#[derive(Default)]
struct Utf8Chunks {
    pending: Vec<u8>,
}

impl Utf8Chunks {
    fn push(&mut self, bytes: &[u8]) -> String {
        self.pending.extend_from_slice(bytes);
        let complete = match std::str::from_utf8(&self.pending) {
            Err(e) if e.error_len().is_none() => e.valid_up_to(),
            Ok(_) | Err(_) => self.pending.len(),
        };
        let ready: Vec<u8> = self.pending.drain(..complete).collect();
        String::from_utf8_lossy(&ready).into_owned()
    }
}

fn is_event_stream(content_type: &str) -> bool {
    content_type
        .to_ascii_lowercase()
        .contains("text/event-stream")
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

const CLIENT_NAME: &str = "ferrimock-verify-mcp-oracle";

/// Severity of a broken SHOULD, which strict checking makes binding.
const fn advisory(cfg: &McpCheckConfig) -> DiagnosticSeverity {
    if cfg.strict {
        DiagnosticSeverity::Error
    } else {
        DiagnosticSeverity::Warning
    }
}

fn probe_failed(code: &str, subject: &str, probe: &str, err: &TransportError) -> CheckFinding {
    mcp_unchecked_finding(
        code,
        "mcp-probe-failed",
        DiagnosticSeverity::Warning,
        subject,
        format!("The {probe} probe got no usable answer: {err}"),
        None,
    )
}

// ============================================================================
// Public Entry Point: `check_mcp_server` (`MCP-01..10`)
// ============================================================================

/// Execute the full MCP conformance and security oracle (`MCP-01..10`)
/// against a live Streamable HTTP or stdio MCP server.
pub async fn check_mcp_server(cfg: &McpCheckConfig) -> CheckReport {
    let start = Instant::now();
    let report_cfg = CheckConfig::default().with_rules(vec![CheckCategory::Mcp]);
    let mut findings: Vec<CheckFinding> = Vec::new();
    let mut sampled_ok = 0usize;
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
                    return CheckReport::from_outcome(
                        CheckOutcome {
                            findings,
                            sampled_ok_count: sampled_ok,
                            elapsed_ms: elapsed,
                            ..CheckOutcome::default()
                        },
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
                return CheckReport::from_outcome(
                    CheckOutcome {
                        findings,
                        sampled_ok_count: sampled_ok,
                        elapsed_ms: elapsed,
                        ..CheckOutcome::default()
                    },
                    &report_cfg,
                );
            }
        },
    };

    // ------------------------------------------------------------------
    // MCP-01: Lifecycle & Version Negotiation
    // ------------------------------------------------------------------
    let stateless = run_mcp_10(&mut transport, cfg, &mut findings, &mut sampled_ok).await;
    // A server that speaks both is checked further as the one with sessions,
    // which has more to get wrong.
    let init_state = match stateless {
        Some(found) if !found.speaks_earlier => {
            transport.set_stateless(true);
            Some(found.info)
        }
        _ => {
            transport.set_stateless(false);
            run_mcp_01(&mut transport, &mut findings, &mut sampled_ok).await
        }
    };
    let Some(init_info) = init_state else {
        let elapsed = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
        return CheckReport::from_outcome(
            CheckOutcome {
                findings,
                sampled_ok_count: sampled_ok,
                elapsed_ms: elapsed,
                ..CheckOutcome::default()
            },
            &report_cfg,
        );
    };

    // ------------------------------------------------------------------
    // MCP-02: Streamable HTTP Framing & Accept Negotiation (and stdio error probes)
    // ------------------------------------------------------------------
    if !transport.is_stateless() {
        run_mcp_02(&transport, &init_info, &mut findings, &mut sampled_ok).await;
    }

    // ------------------------------------------------------------------
    // MCP-03: Session Enforcement & DELETE Use-After-Free
    // ------------------------------------------------------------------
    if !transport.is_stateless() {
        run_mcp_03(
            &mut transport,
            &init_info,
            cfg,
            &mut findings,
            &mut sampled_ok,
        )
        .await;
    }

    // ------------------------------------------------------------------
    // MCP-05: Catalog & Draft 2020-12 Schema Meta-Validation
    // ------------------------------------------------------------------
    let live_manifest = run_mcp_05(
        &mut transport,
        &init_info,
        cfg,
        &mut findings,
        &mut sampled_ok,
    )
    .await;

    if let Some(http) = transport.as_http_mut() {
        http.tool_schemas = live_manifest
            .tools
            .iter()
            .map(|tool| (tool.name.clone(), tool.input_schema.clone()))
            .collect();
    }

    // ------------------------------------------------------------------
    // MCP-06: Tool Negative/Security Fuzzing & Structured Output Oracle
    // ------------------------------------------------------------------
    let mut post_streams: Vec<Vec<String>> = Vec::new();
    let called_tools = run_mcp_06(
        &mut transport,
        &init_info,
        &live_manifest.tools,
        cfg,
        &mut post_streams,
        &mut findings,
        &mut sampled_ok,
    )
    .await;

    // ------------------------------------------------------------------
    // MCP-04: SSE Resumability (`Last-Event-ID`)
    // (Executed after MCP-06 so session event buffers have live events when supported)
    // ------------------------------------------------------------------
    if !transport.is_stateless() {
        run_mcp_04(&transport, &post_streams, &mut findings, &mut sampled_ok).await;
    }

    // ------------------------------------------------------------------
    // MCP-07: Resources, Prompts & Unknown Capabilities
    // ------------------------------------------------------------------
    run_mcp_07(
        &mut transport,
        &live_manifest,
        cfg,
        &mut findings,
        &mut sampled_ok,
    )
    .await;

    // ------------------------------------------------------------------
    // MCP-08: Agentic Security — Static Tool-Poisoning + Dynamic Rug-Pull
    // ------------------------------------------------------------------
    let static_sec_findings = lint_mcp_manifest_security(&live_manifest);
    if static_sec_findings.is_empty() {
        sampled_ok += usize::from(!live_manifest.tools.is_empty());
    } else {
        findings.extend(static_sec_findings);
    }
    if called_tools {
        run_mcp_08_rug_pull(
            &mut transport,
            &init_info,
            &live_manifest.tools,
            &mut findings,
            &mut sampled_ok,
        )
        .await;
    }

    // ------------------------------------------------------------------
    // MCP-09: Differential Mock-vs-Live MCP Check
    // ------------------------------------------------------------------
    if let Some(ref expected) = cfg.manifest {
        run_mcp_09(expected, &live_manifest, &mut findings, &mut sampled_ok);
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
    CheckReport::from_outcome(
        CheckOutcome {
            findings,
            sampled_ok_count: sampled_ok,
            elapsed_ms: elapsed,
            ..CheckOutcome::default()
        },
        &report_cfg,
    )
}

struct InitInfo {
    protocol_version: String,
    server_name: Option<String>,
    server_version: Option<String>,
    instructions: Option<String>,
    session_id: Option<String>,
    capabilities: JsonMap<String, Value>,
}

impl InitInfo {
    fn declares(&self, capability: &str) -> bool {
        self.capabilities.contains_key(capability)
    }

    fn announces_tool_changes(&self) -> bool {
        self.capabilities
            .get("tools")
            .and_then(|t| t.get("listChanged"))
            == Some(&Value::Bool(true))
    }

    fn supports_protocol_version_header(&self) -> bool {
        // `MCP-Protocol-Version` header validation became normative in 2025-06-18+.
        self.protocol_version.as_str() > "2025-03-26"
    }

    fn supports_structured_output(&self) -> bool {
        self.protocol_version.as_str() > "2025-03-26"
    }
}

// ============================================================================
// MCP-10: Requests that stand alone (`2026-07-28`)
// ============================================================================

struct StatelessServer {
    info: InitInfo,
    /// Whether it also serves clients that begin with `initialize`.
    speaks_earlier: bool,
}

/// One way to get a request wrong, and the refusal it has to meet.
struct StatelessProbe {
    rule: &'static str,
    name: &'static str,
    body: Value,
    headers: Vec<(String, String)>,
    status: u16,
    code: Option<i64>,
}

fn stateless_request(method: &str) -> Value {
    let mut params = json!({});
    modern::stamp(&mut params, CLIENT_NAME);
    json!({ "jsonrpc": "2.0", "id": 9100, "method": method, "params": params })
}

fn stateless_probes() -> Vec<StatelessProbe> {
    let version = |v: &str| ("mcp-protocol-version".to_string(), v.to_string());
    let method = |m: &str| ("mcp-method".to_string(), m.to_string());
    let list = stateless_request("tools/list");
    let sound = || vec![version(MODERN_PROTOCOL_VERSION), method("tools/list")];

    let mut unknown_version = list.clone();
    let mut no_capabilities = list.clone();
    if let Some(meta) = unknown_version
        .pointer_mut("/params/_meta")
        .and_then(Value::as_object_mut)
    {
        meta.insert(
            modern::META_PROTOCOL_VERSION.to_string(),
            json!("1900-01-01"),
        );
    }
    if let Some(meta) = no_capabilities
        .pointer_mut("/params/_meta")
        .and_then(Value::as_object_mut)
    {
        meta.remove(modern::META_CLIENT_CAPABILITIES);
    }
    vec![
        StatelessProbe {
            rule: "mcp-missing-method-header",
            name: "a request without `Mcp-Method`",
            body: list.clone(),
            headers: vec![version(MODERN_PROTOCOL_VERSION)],
            status: 400,
            code: Some(modern::ERR_HEADER_MISMATCH),
        },
        StatelessProbe {
            rule: "mcp-header-body-mismatch",
            name: "an `Mcp-Method` header that contradicts the body",
            body: list.clone(),
            headers: vec![version(MODERN_PROTOCOL_VERSION), method("tools/call")],
            status: 400,
            code: Some(modern::ERR_HEADER_MISMATCH),
        },
        StatelessProbe {
            rule: "mcp-unsupported-version-accepted",
            name: "a request in version `1900-01-01`",
            body: unknown_version,
            headers: vec![version("1900-01-01"), method("tools/list")],
            status: 400,
            code: Some(modern::ERR_UNSUPPORTED_PROTOCOL_VERSION),
        },
        StatelessProbe {
            rule: "mcp-missing-capabilities-accepted",
            name: "a request without `clientCapabilities` in `_meta`",
            body: no_capabilities,
            headers: sound(),
            status: 400,
            code: Some(ERR_INVALID_PARAMS),
        },
        StatelessProbe {
            rule: "mcp-unknown-method-status",
            name: "a method that does not exist",
            body: stateless_request("ferrimock/unknown"),
            headers: vec![
                version(MODERN_PROTOCOL_VERSION),
                method("ferrimock/unknown"),
            ],
            status: 404,
            code: Some(ERR_METHOD_NOT_FOUND),
        },
        StatelessProbe {
            rule: "mcp-origin-not-validated",
            name: "a foreign `Origin`",
            body: list,
            headers: sound()
                .into_iter()
                .chain([(
                    "origin".to_string(),
                    "http://ferrimock-rebinding.invalid".to_string(),
                )])
                .collect(),
            status: 403,
            code: None,
        },
    ]
}

/// Ask `server/discover`. A server that knows it is checked against what
/// `2026-07-28` adds; any other answer means an earlier server, which is no
/// fault.
async fn run_mcp_10(
    transport: &mut McpTransport,
    cfg: &McpCheckConfig,
    findings: &mut Vec<CheckFinding>,
    sampled_ok: &mut usize,
) -> Option<StatelessServer> {
    let target = transport.target_label();
    transport.set_stateless(true);
    let (_, reply) = transport
        .call_rpc("server/discover", json!({}))
        .await
        .ok()?;
    let rpc = reply.rpc_payload.as_ref()?;
    let result = rpc.get("result").and_then(Value::as_object)?;
    let versions = result.get("supportedVersions").and_then(Value::as_array)?;
    if !versions.iter().any(|v| v == MODERN_PROTOCOL_VERSION) {
        return None;
    }
    *sampled_ok += 1;

    let mut violated = |rule: &str, message: String, severity: DiagnosticSeverity, hint: &str| {
        findings.push(mcp_finding(
            "MCP-10",
            rule,
            severity,
            target.clone(),
            message,
            Some(hint),
            None,
        ));
    };
    if !result.get("capabilities").is_some_and(Value::is_object) {
        violated(
            "mcp-discover-capabilities",
            "`server/discover` has no `capabilities` object".to_string(),
            DiagnosticSeverity::Error,
            "List what the server offers under `capabilities`, or `{}`.",
        );
    }
    let info = result
        .get("_meta")
        .and_then(|m| m.get(modern::META_SERVER_INFO));
    let text = |key: &str| {
        info.and_then(|i| i.get(key))
            .and_then(Value::as_str)
            .map(str::to_string)
    };
    if text("name").is_none() || text("version").is_none() {
        violated(
            "mcp-discover-server-info",
            format!(
                "`server/discover` names no server in `_meta[\"{}\"]`",
                modern::META_SERVER_INFO
            ),
            advisory(cfg),
            "Results should carry the server's name and version.",
        );
    }
    let list = transport.call_rpc("tools/list", json!({})).await;
    let listed = list
        .as_ref()
        .ok()
        .and_then(|(_, r)| r.rpc_payload.as_ref()?.get("result"));
    for (method, result) in [
        ("server/discover", rpc.get("result")),
        ("tools/list", listed),
    ] {
        let Some(result) = result else { continue };
        let kind = result.get("resultType").and_then(Value::as_str);
        let fresh = result.get("ttlMs").and_then(Value::as_u64).is_some();
        let scoped = matches!(
            result.get("cacheScope").and_then(Value::as_str),
            Some("public" | "private")
        );
        let wrong = [
            (kind != Some("complete"), "`resultType: \"complete\"`"),
            (!fresh, "a whole `ttlMs` of 0 or more"),
            (!scoped, "a `cacheScope` of `public` or `private`"),
        ];
        let missing: Vec<&str> = wrong
            .into_iter()
            .filter_map(|(wrong, what)| wrong.then_some(what))
            .collect();
        if missing.is_empty() {
            *sampled_ok += 1;
        } else {
            findings.push(mcp_finding(
                "MCP-10",
                "mcp-result-fields",
                DiagnosticSeverity::Error,
                target.clone(),
                format!("The result of `{method}` lacks {}", missing.join(" and ")),
                Some("Results of `2026-07-28` say what they are and how long they may be cached."),
                None,
            ));
        }
    }
    let speaks_earlier = versions
        .iter()
        .filter_map(Value::as_str)
        .any(|v| SUPPORTED_PROTOCOL_VERSIONS.contains(&v));
    let server = StatelessServer {
        info: InitInfo {
            protocol_version: MODERN_PROTOCOL_VERSION.to_string(),
            server_name: text("name"),
            server_version: text("version"),
            instructions: result
                .get("instructions")
                .and_then(Value::as_str)
                .map(str::to_string),
            session_id: None,
            capabilities: result
                .get("capabilities")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default(),
        },
        speaks_earlier,
    };

    let Some(http) = transport.as_http() else {
        return Some(server);
    };
    if reply.headers.contains_key("mcp-session-id") {
        findings.push(mcp_finding(
            "MCP-10",
            "mcp-session-minted",
            advisory(cfg),
            target.clone(),
            "A `2026-07-28` request was answered with an `Mcp-Session-Id`",
            Some("This revision has no sessions; do not send the header."),
            None,
        ));
    }
    for probe in stateless_probes() {
        let body = probe.body.to_string();
        let mut headers = vec![
            ("content-type", "application/json"),
            ("accept", "application/json, text/event-stream"),
        ];
        headers.extend(probe.headers.iter().map(|(k, v)| (k.as_str(), v.as_str())));
        let reply = match http
            .send_raw(reqwest::Method::POST, &headers, Some(&body))
            .await
        {
            Ok(reply) => reply,
            Err(err) => {
                findings.push(probe_failed("MCP-10", &target, probe.name, &err));
                continue;
            }
        };
        let code = reply.rpc_error_code();
        if reply.status == probe.status && (probe.code.is_none() || code == probe.code) {
            *sampled_ok += 1;
            continue;
        }
        let said = |status: u16, code: Option<i64>| match code {
            Some(code) => format!("HTTP {status} / JSON-RPC {code}"),
            None => format!("HTTP {status}"),
        };
        let (wanted, got) = (said(probe.status, probe.code), said(reply.status, code));
        let mut request = ConcreteRequest::new("POST", target.clone());
        request.headers = headers
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect();
        request.body = Some(body.clone());
        findings.push(mcp_finding(
            "MCP-10",
            probe.rule,
            DiagnosticSeverity::Error,
            target.clone(),
            format!("{}: expected {wanted}, got {got}", probe.name),
            Some("See the Streamable HTTP transport of MCP 2026-07-28, \"Server Validation\"."),
            Some(Counterexample::single(
                format!("{} got {got}", probe.name),
                request,
                Some(wanted),
                Some(got),
                true,
            )),
        ));
    }
    Some(server)
}

// ============================================================================
// MCP-01: Lifecycle & Version Negotiation
// ============================================================================

async fn run_mcp_01(
    transport: &mut McpTransport,
    findings: &mut Vec<CheckFinding>,
    sampled_ok: &mut usize,
) -> Option<InitInfo> {
    let target = transport.target_label();
    let params = json!({
        "protocolVersion": "2025-11-25",
        "capabilities": {},
        "clientInfo": {
            "name": CLIENT_NAME,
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
                *sampled_ok += 1;
            } else {
                // Answering with a version of its own choosing is how a server
                // declines ours.
                findings.push(mcp_unchecked_finding(
                    "MCP-01",
                    "mcp-unsupported-protocol-version",
                    DiagnosticSeverity::Info,
                    target.clone(),
                    format!(
                        "Server speaks MCP `{v}`; these checks were written for {SUPPORTED_PROTOCOL_VERSIONS:?}"
                    ),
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
        *sampled_ok += 1;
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
        *sampled_ok += 1;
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
        capabilities: result
            .get("capabilities")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default(),
    };
    if let Some(sid) = &info.session_id
        && !sid.bytes().all(|b| (0x21..=0x7E).contains(&b))
    {
        findings.push(mcp_finding(
            "MCP-03",
            "mcp-session-id-characters",
            DiagnosticSeverity::Error,
            transport.target_label(),
            "`Mcp-Session-Id` contains characters outside visible ASCII",
            Some("Use only characters 0x21 to 0x7E in session ids."),
            None,
        ));
    }

    // Per MCP spec, send `notifications/initialized` immediately after `initialize`
    // BEFORE `ping` and any subsequent protocol/tool probes.
    match transport
        .send_notification("notifications/initialized", json!({}))
        .await
    {
        Ok(Some(notif_reply)) => {
            if notif_reply.http_status == Some(202) && notif_reply.raw_body.trim().is_empty() {
                *sampled_ok += 1;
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
            *sampled_ok += 1;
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
                    *sampled_ok += 1;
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
                findings.push(probe_failed("MCP-01", &http.url, "protocol version", &err));
            }
        }
    }

    Some(info)
}

// ============================================================================
// MCP-02: Streamable HTTP Framing & Accept Negotiation
// ============================================================================

/// One malformed or unusual request and what the answer to it means.
struct FramingProbe {
    rule: &'static str,
    name: &'static str,
    method: reqwest::Method,
    headers: &'static [(&'static str, &'static str)],
    body: Option<String>,
    expected: &'static str,
    hint: &'static str,
    judge: fn(&RawHttpReply) -> Option<DiagnosticSeverity>,
}

fn framing_probes() -> Vec<FramingProbe> {
    const JSON: (&str, &str) = ("content-type", "application/json");
    const BOTH: (&str, &str) = ("accept", "application/json, text/event-stream");
    let ping = json!({"jsonrpc":"2.0","id":9001,"method":"ping","params":{}}).to_string();
    vec![
        FramingProbe {
            rule: "mcp-origin-not-validated",
            name: "foreign Origin",
            method: reqwest::Method::POST,
            headers: &[JSON, BOTH, ("origin", "http://ferrimock-rebinding.invalid")],
            body: Some(ping.clone()),
            expected: "HTTP 403",
            hint: "Validate the `Origin` header and answer HTTP 403 when it is not allowed (DNS rebinding).",
            judge: |r| match r.status {
                403 => None,
                400..=499 => Some(DiagnosticSeverity::Info),
                _ => Some(DiagnosticSeverity::Error),
            },
        },
        // The specification tells clients what to accept and leaves the answer
        // to a client that does not to the server.
        FramingProbe {
            rule: "mcp-post-accept-negotiation",
            name: "POST with `Accept: text/plain`",
            method: reqwest::Method::POST,
            headers: &[JSON, ("accept", "text/plain")],
            body: Some(ping),
            expected: "HTTP 406 (customary, not required)",
            hint: "Consider answering unsupported Accept headers with HTTP 406.",
            judge: |r| (r.status != 406).then_some(DiagnosticSeverity::Info),
        },
        FramingProbe {
            rule: "mcp-get-accept-negotiation",
            name: "GET with `Accept: application/json`",
            method: reqwest::Method::GET,
            headers: &[("accept", "application/json")],
            body: None,
            expected: "HTTP 405 or 406",
            hint: "A GET is answered with `text/event-stream` or HTTP 405.",
            judge: |r| match r.status {
                405 | 406 => None,
                400..=499 => Some(DiagnosticSeverity::Info),
                200 if is_event_stream(&r.content_type) => Some(DiagnosticSeverity::Info),
                _ => Some(DiagnosticSeverity::Error),
            },
        },
        FramingProbe {
            rule: "mcp-unsupported-http-method",
            name: "PUT",
            method: reqwest::Method::PUT,
            headers: &[JSON, ("accept", "application/json")],
            body: Some("{}".to_string()),
            expected: "HTTP 405 (customary, not required)",
            hint: "Consider answering methods other than POST, GET and DELETE with HTTP 405.",
            judge: |r| (r.status != 405).then_some(DiagnosticSeverity::Info),
        },
        FramingProbe {
            rule: "mcp-malformed-json-handling",
            name: "malformed JSON body",
            method: reqwest::Method::POST,
            headers: &[JSON, BOTH],
            body: Some("{malformed json".to_string()),
            expected: "HTTP 4xx or JSON-RPC -32700",
            hint: "Reject malformed JSON with HTTP 400 and JSON-RPC error -32700.",
            judge: |r| {
                let refused =
                    (400..500).contains(&r.status) || r.rpc_error_code() == Some(ERR_PARSE);
                (!refused).then_some(DiagnosticSeverity::Error)
            },
        },
        FramingProbe {
            rule: "mcp-missing-method-handling",
            name: "message without `method`",
            method: reqwest::Method::POST,
            headers: &[JSON, BOTH],
            body: Some(json!({"jsonrpc": "2.0", "id": 9002}).to_string()),
            expected: "HTTP 4xx or JSON-RPC -32600",
            hint: "Reject messages that are no JSON-RPC request with error -32600.",
            judge: |r| match r.rpc_error_code() {
                Some(ERR_INVALID_REQUEST) => None,
                Some(_) if r.status < 500 => Some(DiagnosticSeverity::Warning),
                None if (400..500).contains(&r.status) => None,
                _ => Some(DiagnosticSeverity::Error),
            },
        },
    ]
}

async fn run_mcp_02(
    transport: &McpTransport,
    init: &InitInfo,
    findings: &mut Vec<CheckFinding>,
    sampled_ok: &mut usize,
) {
    let Some(http) = transport.as_http() else {
        findings.push(mcp_unchecked_finding(
            "MCP-02",
            "mcp-stdio-malformed-input",
            DiagnosticSeverity::Info,
            "stdio://mcp",
            "Malformed input was not sent: over stdio a client must only write valid MCP messages, and no answer to anything else is specified",
            None,
        ));
        return;
    };
    let url = http.url.clone();
    for probe in framing_probes() {
        let mut headers: Vec<(&str, &str)> =
            vec![("mcp-protocol-version", init.protocol_version.as_str())];
        if let Some(sid) = &init.session_id {
            headers.push(("mcp-session-id", sid));
        }
        headers.extend_from_slice(probe.headers);
        let reply = match http
            .send_raw(probe.method.clone(), &headers, probe.body.as_deref())
            .await
        {
            Ok(reply) => reply,
            Err(err) => {
                findings.push(probe_failed("MCP-02", &url, probe.name, &err));
                continue;
            }
        };
        let Some(severity) = (probe.judge)(&reply) else {
            *sampled_ok += 1;
            continue;
        };
        let got = match reply.rpc_error_code() {
            Some(code) => format!("HTTP {} / JSON-RPC {code}", reply.status),
            None => format!("HTTP {}", reply.status),
        };
        let mut request = ConcreteRequest::new(probe.method.as_str(), url.clone());
        request.headers = probe
            .headers
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect();
        request.body = probe.body;
        findings.push(mcp_finding(
            "MCP-02",
            probe.rule,
            severity,
            url.clone(),
            format!("{}: expected {}, got {got}", probe.name, probe.expected),
            Some(probe.hint),
            Some(Counterexample::single(
                format!("{} got {got}", probe.name),
                request,
                Some(probe.expected.to_string()),
                Some(got),
                true,
            )),
        ));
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
    sampled_ok: &mut usize,
) {
    let Some(http) = transport.as_http_mut() else {
        return;
    };
    if init.session_id.is_none() {
        findings.push(mcp_unchecked_finding(
            "MCP-03",
            "mcp-sessionless",
            DiagnosticSeverity::Info,
            http.url.clone(),
            "Server assigned no `Mcp-Session-Id`, which is allowed; session rules were not checked",
            None,
        ));
        return;
    }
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

    match http
        .send_rpc_with_overrides(
            &list_req,
            Some(&json!(list_id)),
            SessionOverride::Explicit(Some(bogus_sid)),
            ProtoOverride::UseNegotiated,
        )
        .await
    {
        Err(err) => findings.push(probe_failed("MCP-03", &url, "unknown session", &err)),
        Ok(r) if r.http_status == Some(404) => *sampled_ok += 1,
        Ok(r) => {
            let refused = r.http_status.is_some_and(|s| (400..500).contains(&s));
            let mut cx_req = ConcreteRequest::new("POST", url.clone());
            cx_req
                .headers
                .push(("Mcp-Session-Id".to_string(), bogus_sid.to_string()));
            cx_req.body = Some(list_req.to_string());
            findings.push(mcp_finding(
                "MCP-03",
                "mcp-unknown-session-accepted",
                if refused {
                    DiagnosticSeverity::Info
                } else {
                    advisory(cfg)
                },
                url.clone(),
                format!(
                    "Unknown `Mcp-Session-Id` got HTTP {:?}; a client only starts over on 404, which is what a terminated session must return",
                    r.http_status
                ),
                Some("Answer unknown `Mcp-Session-Id` headers with HTTP 404."),
                Some(Counterexample::single(
                    "Unknown session id was not answered with HTTP 404",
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
    match http
        .send_rpc_with_overrides(
            &missing_sid_req,
            Some(&json!(missing_sid_id)),
            SessionOverride::Explicit(None),
            ProtoOverride::UseNegotiated,
        )
        .await
    {
        Err(err) => findings.push(probe_failed("MCP-03", &url, "missing session", &err)),
        Ok(r) if matches!(r.http_status, Some(400 | 404)) => *sampled_ok += 1,
        Ok(r) => {
            let mut cx_req = ConcreteRequest::new("POST", url.clone());
            cx_req.body = Some(missing_sid_req.to_string());
            findings.push(mcp_finding(
                "MCP-03",
                "mcp-missing-session-accepted",
                advisory(cfg),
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

    let temp_reply = match http
        .send_rpc_with_overrides(
            &temp_init_req,
            Some(&json!(temp_init_id)),
            SessionOverride::Explicit(None),
            ProtoOverride::Omit,
        )
        .await
    {
        Ok(reply) => reply,
        Err(err) => {
            findings.push(probe_failed("MCP-03", &url, "second session", &err));
            return;
        }
    };
    let Some(temp_sid) = temp_reply
        .headers
        .get("mcp-session-id")
        .filter(|s| !s.is_empty())
        .cloned()
    else {
        findings.push(mcp_unchecked_finding(
            "MCP-03",
            "mcp-session-delete-unchecked",
            DiagnosticSeverity::Info,
            url,
            "Server opened no second session, so termination was not checked",
            None,
        ));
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
        findings.push(mcp_unchecked_finding(
            "MCP-03",
            "mcp-session-delete-unchecked",
            DiagnosticSeverity::Info,
            url,
            "Server does not let clients terminate sessions (HTTP 405), which is allowed",
            None,
        ));
        return;
    }

    if !(200..300).contains(&del_status) {
        findings.push(mcp_finding(
            "MCP-03",
            "mcp-session-delete-status",
            advisory(cfg),
            url.clone(),
            format!("DELETE active session expected 2xx (or 405), got HTTP {del_status}"),
            Some("Terminate active MCP sessions cleanly on HTTP DELETE."),
            None,
        ));
        return;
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
            *sampled_ok += 1;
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
                    script: None,
                }),
            ));
        }
    }
}

// ============================================================================
// MCP-04: SSE Resumability (`Last-Event-ID`)
// ============================================================================

/// Event ids must be unique across every stream of a session; nothing says
/// they are numbers, or that they grow.
fn check_unique_event_ids(
    url: &str,
    streams: &[Vec<String>],
    findings: &mut Vec<CheckFinding>,
    sampled_ok: &mut usize,
) {
    let mut seen: FxHashSet<&str> = FxHashSet::default();
    let mut repeated: BTreeSet<&str> = BTreeSet::new();
    for id in streams.iter().flatten() {
        if !seen.insert(id) {
            repeated.insert(id);
        }
    }
    if repeated.is_empty() {
        *sampled_ok += usize::from(seen.len() > 1);
        return;
    }
    findings.push(mcp_finding(
        "MCP-04",
        "mcp-sse-duplicate-event-id",
        DiagnosticSeverity::Error,
        url,
        format!("SSE event ids {repeated:?} were used more than once within one session"),
        Some("Make event ids unique across all streams of a session."),
        None,
    ));
}

async fn run_mcp_04(
    transport: &McpTransport,
    post_streams: &[Vec<String>],
    findings: &mut Vec<CheckFinding>,
    sampled_ok: &mut usize,
) {
    let Some(http) = transport.as_http() else {
        return;
    };
    let url = http.url.clone();
    let note = |rule: &str, message: String| {
        mcp_unchecked_finding(
            "MCP-04",
            rule,
            DiagnosticSeverity::Info,
            url.clone(),
            message,
            None,
        )
    };

    let initial = match http.probe_sse_get(None).await {
        Ok(outcome) => outcome,
        Err(err) => {
            findings.push(note(
                "mcp-sse-get-probe-failed",
                format!("Could not open a GET stream: {err}"),
            ));
            return;
        }
    };
    let opened = initial.status == 200 && is_event_stream(&initial.content_type);
    let mut streams = post_streams.to_vec();

    if opened {
        let answers = initial.frames.iter().any(|f| {
            serde_json::from_str::<Value>(&f.data)
                .is_ok_and(|v| v.get("result").is_some() || v.get("error").is_some())
        });
        if answers {
            findings.push(mcp_finding(
                "MCP-04",
                "mcp-sse-get-unsolicited-response",
                DiagnosticSeverity::Error,
                url.clone(),
                "A fresh GET stream carried a JSON-RPC response, which only a resumed stream may",
                Some("Send responses on the stream of the request they answer."),
                None,
            ));
        } else {
            *sampled_ok += 1;
        }
        streams.push(initial.frames.iter().filter_map(|f| f.id.clone()).collect());
    } else {
        match initial.status {
            405 => findings.push(note(
                "mcp-sse-get-unsupported",
                "Server offers no GET stream (HTTP 405), which is allowed; resumption was not checked".to_string(),
            )),
            401 | 403 => findings.push(note(
                "mcp-sse-get-unavailable",
                format!("GET was refused with HTTP {}; resumption was not checked", initial.status),
            )),
            status => {
                let mut request = ConcreteRequest::new("GET", url.clone());
                request
                    .headers
                    .push(("Accept".to_string(), "text/event-stream".to_string()));
                let (rule, got) = if status == 200 {
                    (
                        "mcp-sse-get-content-type",
                        format!("HTTP 200 with Content-Type `{}`", initial.content_type),
                    )
                } else {
                    ("mcp-sse-get-server-error", format!("HTTP {status}"))
                };
                findings.push(mcp_finding(
                    "MCP-04",
                    rule,
                    DiagnosticSeverity::Error,
                    url.clone(),
                    format!("GET must open a `text/event-stream` or return HTTP 405, got {got}"),
                    Some("Return a `text/event-stream`, or HTTP 405 when no GET stream is offered."),
                    Some(Counterexample::single(
                        format!("GET returned {got}"),
                        request,
                        Some("text/event-stream or HTTP 405".to_string()),
                        Some(got),
                        true,
                    )),
                ));
            }
        }
    }
    streams.retain(|ids| !ids.is_empty());
    check_unique_event_ids(&url, &streams, findings, sampled_ok);
    if !opened {
        return;
    }

    // An event that was followed by another on its own stream shows most.
    let source = streams
        .iter()
        .find(|ids| ids.len() > 1)
        .or_else(|| streams.first());
    let Some((cursor, rest)) = source.and_then(|ids| ids.split_first()) else {
        findings.push(note(
            "mcp-sse-resumability-unobserved",
            "no SSE events with an `id` were observed, so Last-Event-ID was not checked"
                .to_string(),
        ));
        return;
    };
    let resumed = match http.probe_sse_get(Some(cursor)).await {
        Ok(r) if r.status == 200 => r,
        Ok(r) if r.status >= 500 => {
            findings.push(mcp_finding(
                "MCP-04",
                "mcp-sse-resume-server-error",
                DiagnosticSeverity::Error,
                url,
                format!(
                    "Resuming with `Last-Event-ID: {cursor}` returned HTTP {}",
                    r.status
                ),
                Some("Handle `Last-Event-ID` without HTTP 5xx."),
                None,
            ));
            return;
        }
        Ok(r) => {
            findings.push(note(
                "mcp-sse-resume-unavailable",
                format!(
                    "Resuming with `Last-Event-ID: {cursor}` returned HTTP {}",
                    r.status
                ),
            ));
            return;
        }
        Err(err) => {
            findings.push(note(
                "mcp-sse-resume-probe-failed",
                format!("Resuming with `Last-Event-ID` failed: {err}"),
            ));
            return;
        }
    };

    let replayed: Vec<String> = resumed.frames.iter().filter_map(|f| f.id.clone()).collect();
    let mut request = ConcreteRequest::new("GET", url.clone());
    request.headers = vec![
        ("Accept".to_string(), "text/event-stream".to_string()),
        ("Last-Event-ID".to_string(), cursor.clone()),
    ];
    let foreign: Vec<&String> = replayed
        .iter()
        .filter(|id| *id != cursor && !rest.contains(id))
        .filter(|id| streams.iter().flatten().any(|known| known == *id))
        .collect();
    let mut fail = |rule: &str, severity: DiagnosticSeverity, message: String, hint: &str| {
        findings.push(mcp_finding(
            "MCP-04",
            rule,
            severity,
            url.clone(),
            message.clone(),
            Some(hint),
            Some(Counterexample::single(
                message,
                request.clone(),
                None,
                Some(format!("Replayed ids: {replayed:?}")),
                true,
            )),
        ));
    };
    if !foreign.is_empty() {
        fail(
            "mcp-sse-foreign-replay",
            DiagnosticSeverity::Error,
            format!("Resuming after `{cursor}` replayed events of another stream: {foreign:?}"),
            "Replay only events of the stream that `Last-Event-ID` belongs to.",
        );
    } else if replayed.contains(cursor) {
        fail(
            "mcp-sse-duplicate-replay",
            DiagnosticSeverity::Error,
            format!("Resuming after `{cursor}` sent `{cursor}` again"),
            "Replay only events after `Last-Event-ID`.",
        );
    } else if let Some(next) = rest.first() {
        if replayed.contains(next) {
            *sampled_ok += 1;
        } else if rest.iter().any(|id| replayed.contains(id)) {
            fail(
                "mcp-sse-missing-replay",
                DiagnosticSeverity::Warning,
                format!("Resuming after `{cursor}` skipped `{next}` but replayed later events"),
                "Replay every event after `Last-Event-ID`.",
            );
        } else {
            findings.push(note(
                "mcp-sse-replay-not-offered",
                format!("Resuming after `{cursor}` replayed nothing, which is allowed"),
            ));
        }
    } else {
        findings.push(note(
            "mcp-sse-resumability-unobserved",
            "no stream carried two events with an `id`, so replay was not checked".to_string(),
        ));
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
    sampled_ok: &mut usize,
) -> McpManifest {
    let catalog =
        |method: &'static str, list_key: &'static str, capability: &'static str| Catalog {
            method,
            list_key,
            capability,
            declared: init.declares(capability),
        };
    let tools: Vec<McpToolDef> = paginate_catalog(
        transport,
        &catalog("tools/list", "tools", "tools"),
        |t: &McpToolDef| t.name.clone(),
        findings,
        sampled_ok,
    )
    .await;
    let resources: Vec<McpResourceDef> = paginate_catalog(
        transport,
        &catalog("resources/list", "resources", "resources"),
        |r: &McpResourceDef| r.uri.clone(),
        findings,
        sampled_ok,
    )
    .await;
    let resource_templates: Vec<McpResourceTemplateDef> = paginate_catalog(
        transport,
        &catalog("resources/templates/list", "resourceTemplates", "resources"),
        |rt: &McpResourceTemplateDef| rt.uri_template.clone(),
        findings,
        sampled_ok,
    )
    .await;
    let prompts: Vec<McpPromptDef> = paginate_catalog(
        transport,
        &catalog("prompts/list", "prompts", "prompts"),
        |p: &McpPromptDef| p.name.clone(),
        findings,
        sampled_ok,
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
            sampled_ok,
        );
        if let Some(ref out_schema) = tool.output_schema {
            meta_validate_tool_schema(
                &tool.name,
                "outputSchema",
                out_schema,
                true,
                cfg.strict,
                findings,
                sampled_ok,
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

struct Catalog {
    method: &'static str,
    list_key: &'static str,
    capability: &'static str,
    declared: bool,
}

async fn paginate_catalog<T, K>(
    transport: &mut McpTransport,
    catalog: &Catalog,
    key_fn: K,
    findings: &mut Vec<CheckFinding>,
    sampled_ok: &mut usize,
) -> Vec<T>
where
    T: DeserializeOwned,
    K: Fn(&T) -> String,
{
    let Catalog {
        method,
        list_key,
        capability,
        declared,
    } = *catalog;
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
                if !declared {
                    findings.push(probe_failed(
                        "MCP-05",
                        method,
                        "undeclared capability",
                        &err,
                    ));
                    return items;
                }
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
            if !declared {
                return items;
            }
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
            if !declared {
                return items;
            }
            if code == Some(ERR_METHOD_NOT_FOUND) {
                let optional = method == "resources/templates/list";
                findings.push(mcp_finding(
                    "MCP-05",
                    "mcp-declared-capability-missing",
                    if optional {
                        DiagnosticSeverity::Info
                    } else {
                        DiagnosticSeverity::Error
                    },
                    method,
                    format!(
                        "Server declares the `{capability}` capability but does not know `{method}`"
                    ),
                    Some("Implement the method or stop declaring the capability."),
                    None,
                ));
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

        let offers_something = result
            .get(list_key)
            .and_then(Value::as_array)
            .is_some_and(|entries| !entries.is_empty());
        if !declared && page_idx == 0 && offers_something {
            findings.push(mcp_finding(
                "MCP-05",
                "mcp-undeclared-capability",
                DiagnosticSeverity::Error,
                method,
                format!(
                    "Server answers `{method}` without declaring the `{capability}` capability"
                ),
                Some("Declare every supported capability in the `initialize` result."),
                None,
            ));
        }

        if let Some(arr) = result.get(list_key).and_then(Value::as_array) {
            for entry in arr {
                if method == "tools/list" && !entry.get("inputSchema").is_some_and(Value::is_object)
                {
                    findings.push(mcp_finding(
                        "MCP-05",
                        "mcp-schema-not-object",
                        DiagnosticSeverity::Error,
                        method,
                        format!(
                            "Tool `{}` has no `inputSchema` object",
                            entry.get("name").and_then(Value::as_str).unwrap_or("?")
                        ),
                        Some("Use `{\"type\": \"object\"}` for a tool without parameters."),
                        None,
                    ));
                    continue;
                }
                match serde_json::from_value::<T>(entry.clone()) {
                    Ok(parsed) => {
                        let k = key_fn(&parsed);
                        if !seen_item_keys.insert(k.clone()) {
                            findings.push(mcp_finding(
                                "MCP-05",
                                "mcp-pagination-duplicate-item",
                                DiagnosticSeverity::Warning,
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
            *sampled_ok += 1;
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
    sampled_ok: &mut usize,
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
            Some("object") => *sampled_ok += 1,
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
        *sampled_ok += 1;
    }
}

const JSON_TYPES: [&str; 7] = [
    "string", "number", "integer", "boolean", "array", "object", "null",
];

/// Why `value` may not stand under `keyword` in a JSON Schema, if it may not.
fn keyword_problem(keyword: &str, value: &Value, legacy: bool) -> Option<&'static str> {
    let unique_strings = |v: &Value| {
        v.as_array().is_some_and(|items| {
            let names: BTreeSet<&str> = items.iter().filter_map(Value::as_str).collect();
            names.len() == items.len()
        })
    };
    let is_type = |v: &Value| v.as_str().is_some_and(|t| JSON_TYPES.contains(&t));
    let is_schema = |v: &Value| v.is_object() || v.is_boolean();
    let (valid, problem) = match keyword {
        "type" => (
            is_type(value)
                || value.as_array().is_some_and(|types| {
                    !types.is_empty() && types.iter().all(is_type) && unique_strings(value)
                }),
            "must be a JSON type name or a list of distinct ones",
        ),
        "minLength" | "maxLength" | "minItems" | "maxItems" | "minProperties" | "maxProperties"
        | "minContains" | "maxContains" => (
            value.as_u64().is_some()
                || value.as_f64().is_some_and(|n| n >= 0.0 && n.fract() == 0.0),
            "must be a non-negative integer",
        ),
        "minimum" | "maximum" | "exclusiveMinimum" | "exclusiveMaximum" => {
            (value.is_number(), "must be a number")
        }
        "multipleOf" => (
            value.as_f64().is_some_and(|n| n > 0.0),
            "must be a number greater than 0",
        ),
        "enum" => (value.is_array(), "must be an array"),
        "required" => (
            unique_strings(value),
            "must be an array of distinct strings",
        ),
        "pattern" | "format" | "title" | "description" | "$ref" | "$id" | "$schema" => {
            (value.is_string(), "must be a string")
        }
        "uniqueItems" | "deprecated" | "readOnly" | "writeOnly" => {
            (value.is_boolean(), "must be a boolean")
        }
        "properties" | "patternProperties" | "$defs" | "dependentSchemas" => (
            value.as_object().is_some_and(|m| m.values().all(is_schema)),
            "must be an object of schemas",
        ),
        "allOf" | "anyOf" | "oneOf" | "prefixItems" => (
            value
                .as_array()
                .is_some_and(|a| !a.is_empty() && a.iter().all(is_schema)),
            "must be a non-empty array of schemas",
        ),
        "items" => (
            is_schema(value) || (legacy && value.is_array()),
            "must be a schema (tuples use `prefixItems` in draft 2020-12)",
        ),
        "additionalProperties"
        | "not"
        | "if"
        | "then"
        | "else"
        | "contains"
        | "propertyNames"
        | "unevaluatedItems"
        | "unevaluatedProperties" => (is_schema(value), "must be a schema"),
        _ => return None,
    };
    (!valid).then_some(problem)
}

/// Why no ECMA-262 engine accepts `pattern`, if that is certain.
fn ecma_pattern_problem(pattern: &str) -> Option<&'static str> {
    let mut depth = 0usize;
    let mut in_class = false;
    let mut escaped = false;
    let mut previous = None;
    for ch in pattern.chars() {
        if escaped {
            escaped = false;
            previous = Some('a');
            continue;
        }
        match ch {
            '\\' => escaped = true,
            ']' if in_class => in_class = false,
            _ if in_class => {}
            '[' => in_class = true,
            '(' => depth += 1,
            ')' if depth == 0 => return Some("unmatched `)`"),
            ')' => depth -= 1,
            '*' | '+' if matches!(previous, None | Some('(' | '|')) => {
                return Some("nothing to repeat");
            }
            _ => {}
        }
        previous = Some(ch);
    }
    if escaped {
        Some("it ends in `\\`")
    } else if in_class {
        Some("unterminated character class")
    } else if depth > 0 {
        Some("unterminated group")
    } else {
        None
    }
}

fn meta_validate_schema_node(
    subject: &str,
    pointer: &str,
    node: &Value,
    findings: &mut Vec<CheckFinding>,
    depth: usize,
) {
    let loc = if pointer.is_empty() { "/" } else { pointer };
    let Some(obj) = node.as_object() else {
        return;
    };
    if depth > 32 {
        findings.push(mcp_unchecked_finding(
            "MCP-05",
            "mcp-schema-too-deep",
            DiagnosticSeverity::Info,
            format!("{subject}{loc}"),
            "Schema is nested deeper than 32 levels; the rest was not inspected",
            None,
        ));
        return;
    }
    let legacy = obj
        .get("$schema")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.contains("2020-12"))
        || subject.ends_with("(legacy)");

    for (keyword, value) in obj {
        if let Some(problem) = keyword_problem(keyword, value, legacy) {
            findings.push(mcp_finding(
                "MCP-05",
                if keyword == "required" {
                    "mcp-schema-invalid-required"
                } else {
                    "mcp-schema-invalid-keyword"
                },
                DiagnosticSeverity::Error,
                format!("{subject}{loc}"),
                format!("JSON Schema `{keyword}` at `{loc}` {problem}, got `{value}`"),
                Some(
                    "Declare a valid JSON Schema (draft 2020-12 unless `$schema` says otherwise).",
                ),
                None,
            ));
        }
    }

    let patterns = obj
        .get("pattern")
        .and_then(Value::as_str)
        .into_iter()
        .chain(
            obj.get("patternProperties")
                .and_then(Value::as_object)
                .into_iter()
                .flat_map(|m| m.keys().map(String::as_str)),
        );
    for pattern in patterns {
        if let Some(problem) = ecma_pattern_problem(pattern) {
            findings.push(mcp_finding(
                "MCP-05",
                "mcp-schema-invalid-pattern",
                DiagnosticSeverity::Error,
                format!("{subject}{loc}"),
                format!("`{pattern}` at `{loc}` is no regular expression: {problem}"),
                Some("Fix the regular expression syntax in `pattern`."),
                None,
            ));
        } else if regex::Regex::new(pattern).is_err() {
            findings.push(mcp_unchecked_finding(
                "MCP-05",
                "mcp-schema-pattern-unchecked",
                DiagnosticSeverity::Info,
                format!("{subject}{loc}"),
                format!(
                    "`{pattern}` at `{loc}` uses ECMA-262 syntax this check cannot parse, such as look-around"
                ),
                None,
            ));
        }
    }

    for (low, high, strict) in [
        ("minimum", "maximum", false),
        ("exclusiveMinimum", "exclusiveMaximum", true),
        ("minimum", "exclusiveMaximum", true),
        ("exclusiveMinimum", "maximum", true),
        ("minLength", "maxLength", false),
        ("minItems", "maxItems", false),
        ("minProperties", "maxProperties", false),
    ] {
        let bound = |k: &str| obj.get(k).and_then(Value::as_f64);
        if let (Some(lo), Some(hi)) = (bound(low), bound(high))
            && (lo > hi || (strict && lo >= hi))
        {
            findings.push(mcp_finding(
                "MCP-05",
                "mcp-schema-contradictory-bounds",
                DiagnosticSeverity::Warning,
                format!("{subject}{loc}"),
                format!("No value satisfies `{low}` ({lo}) and `{high}` ({hi}) at `{loc}`"),
                Some("Make the lower bound smaller than the upper one."),
                None,
            ));
        }
    }

    let subject = if legacy && !subject.ends_with("(legacy)") {
        format!("{subject}(legacy)")
    } else {
        subject.to_string()
    };
    for (child, sub) in subschemas(obj) {
        meta_validate_schema_node(
            &subject,
            &format!("{pointer}/{child}"),
            sub,
            findings,
            depth + 1,
        );
    }
}

/// Every schema directly inside `schema`, with its relative pointer.
fn subschemas(schema: &JsonMap<String, Value>) -> Vec<(String, &Value)> {
    let mut out = Vec::new();
    for (keyword, value) in schema {
        match keyword.as_str() {
            "properties" | "patternProperties" | "$defs" | "definitions" | "dependentSchemas" => {
                out.extend(
                    value
                        .as_object()
                        .into_iter()
                        .flatten()
                        .map(|(name, sub)| (format!("{keyword}/{name}"), sub)),
                );
            }
            "allOf" | "anyOf" | "oneOf" | "prefixItems" | "items" if value.is_array() => {
                out.extend(
                    value
                        .as_array()
                        .into_iter()
                        .flatten()
                        .enumerate()
                        .map(|(at, sub)| (format!("{keyword}/{at}"), sub)),
                );
            }
            "items"
            | "additionalProperties"
            | "not"
            | "if"
            | "then"
            | "else"
            | "contains"
            | "propertyNames"
            | "unevaluatedItems"
            | "unevaluatedProperties" => {
                out.push((keyword.clone(), value));
            }
            _ => {}
        }
    }
    out
}

// ============================================================================
// MCP-06: Tool Negative/Security Fuzzing & Structured Output Oracle
// ============================================================================

struct ToolMutation {
    label: String,
    args: Value,
    expect_rejection: bool,
}

/// Whether safe mode may call a tool. `readOnlyHint` defaults to false and
/// `destructiveHint` to true, so silence means destructive.
fn is_declared_harmless(tool: &McpToolDef) -> bool {
    tool.annotations
        .as_ref()
        .is_some_and(|a| a.read_only_hint == Some(true) || a.destructive_hint == Some(false))
}

/// Returns whether any tool was called.
async fn run_mcp_06(
    transport: &mut McpTransport,
    init: &InitInfo,
    tools: &[McpToolDef],
    cfg: &McpCheckConfig,
    post_streams: &mut Vec<Vec<String>>,
    findings: &mut Vec<CheckFinding>,
    sampled_ok: &mut usize,
) -> bool {
    let mut withheld: Vec<&str> = Vec::new();
    let mut unexercised: Vec<String> = Vec::new();
    let mut called = false;

    for tool in tools {
        if cfg.safe && !is_declared_harmless(tool) {
            withheld.push(&tool.name);
            continue;
        }
        let task_only = tool
            .execution
            .as_ref()
            .is_some_and(|e| e.task_support.as_deref() == Some("required"));
        if task_only {
            unexercised.push(format!("`{}` (runs only as a task)", tool.name));
            continue;
        }
        let is_valid = |args: &Value| {
            validate_value_against_json_schema(
                &tool.input_schema,
                args,
                ValidationDirection::Request,
            )
            .is_empty()
        };
        let valid_args = synthesize_valid_tool_args(&tool.input_schema);
        if !is_valid(&valid_args) {
            unexercised.push(format!("`{}` (no valid arguments were found)", tool.name));
            continue;
        }

        called = true;
        for mut case in build_negative_mutations(&tool.input_schema, &valid_args) {
            case.expect_rejection &= !is_valid(&case.args);
            let alive =
                run_mutation(transport, tool, &case, post_streams, findings, sampled_ok).await;
            if !alive {
                return called;
            }
        }
        match call_validly(
            transport,
            init,
            tool,
            &valid_args,
            post_streams,
            findings,
            sampled_ok,
        )
        .await
        {
            Exercised::Yes => {}
            Exercised::No(why) => unexercised.push(format!("`{}` ({why})", tool.name)),
            Exercised::ServerGone => return called,
        }
    }

    if !withheld.is_empty() {
        findings.push(mcp_unchecked_finding(
            "MCP-06",
            "mcp-tool-not-called",
            DiagnosticSeverity::Info,
            "tools/call",
            format!(
                "Safe mode did not call {} of {} tools, because their annotations say neither `readOnlyHint: true` nor `destructiveHint: false`: {}",
                withheld.len(),
                tools.len(),
                withheld.join(", ")
            ),
            Some("Annotate harmless tools, or use `--sandbox` against a test environment."),
        ));
    }
    if !unexercised.is_empty() {
        findings.push(mcp_unchecked_finding(
            "MCP-06",
            "mcp-tool-not-exercised",
            DiagnosticSeverity::Info,
            "tools/call",
            format!(
                "No successful result was seen, so results were not checked for: {}",
                unexercised.join(", ")
            ),
            None,
        ));
    }
    called
}

fn remember_stream(reply: &RpcCallReply, post_streams: &mut Vec<Vec<String>>) {
    let ids: Vec<String> = reply
        .sse_frames
        .iter()
        .filter_map(|f| f.id.clone())
        .collect();
    if !ids.is_empty() {
        post_streams.push(ids);
    }
}

fn rpc_error_code(reply: &RpcCallReply) -> Option<i64> {
    reply
        .rpc_payload
        .as_ref()?
        .get("error")?
        .get("code")?
        .as_i64()
}

/// Send one abnormal call. Returns `false` when the server is gone.
async fn run_mutation(
    transport: &mut McpTransport,
    tool: &McpToolDef,
    case: &ToolMutation,
    post_streams: &mut Vec<Vec<String>>,
    findings: &mut Vec<CheckFinding>,
    sampled_ok: &mut usize,
) -> bool {
    let params = json!({ "name": tool.name, "arguments": case.args });
    let subject = format!("tool:{}", tool.name);
    let reply = match transport.call_rpc("tools/call", params.clone()).await {
        Ok((_, reply)) => reply,
        Err(err) => {
            findings.push(mcp_finding(
                "MCP-06",
                "mcp-tool-fuzz-crash",
                DiagnosticSeverity::Error,
                subject,
                format!(
                    "Tool `{}` gave no answer to `{}`: {err}",
                    tool.name, case.label
                ),
                Some("Answer invalid arguments with `isError: true` or a JSON-RPC error."),
                None,
            ));
            return !matches!(err, TransportError::Eof(_));
        }
    };
    remember_stream(&reply, post_streams);

    let status = reply.http_status.unwrap_or(200);
    let code = rpc_error_code(&reply);
    let refused = code.is_some()
        || (400..500).contains(&status)
        || reply
            .rpc_payload
            .as_ref()
            .and_then(|v| v.get("result")?.get("isError")?.as_bool())
            == Some(true);

    let fault = if status >= 500 || code == Some(ERR_INTERNAL) {
        Some((
            "mcp-tool-server-error-on-fuzz",
            // `Server errors` are a legal kind of protocol error; HTTP 5xx is a crash.
            if status >= 500 {
                DiagnosticSeverity::Error
            } else {
                DiagnosticSeverity::Warning
            },
            format!("failed with HTTP {status}, JSON-RPC {code:?} on"),
        ))
    } else if reply.raw_body.contains("root:x:0:0:") {
        Some((
            "mcp-tool-path-traversal-leak",
            DiagnosticSeverity::Error,
            "leaked `/etc/passwd` on".to_string(),
        ))
    } else if let Some(signature) = detect_sqli_error_leak(&reply.raw_body) {
        Some((
            "mcp-tool-sqli-error-leak",
            DiagnosticSeverity::Error,
            format!("leaked the SQL error `{signature}` on"),
        ))
    } else if case.expect_rejection && !refused {
        Some((
            "mcp-tool-invalid-args-accepted",
            DiagnosticSeverity::Error,
            "accepted schema-invalid arguments:".to_string(),
        ))
    } else {
        None
    };
    let Some((rule, severity, what)) = fault else {
        *sampled_ok += 1;
        return true;
    };
    let mut request = ConcreteRequest::new("POST", transport.target_label());
    request.body =
        Some(json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":params}).to_string());
    let message = format!("Tool `{}` {what} {}", tool.name, case.label);
    findings.push(mcp_finding(
        "MCP-06",
        rule,
        severity,
        subject,
        message.clone(),
        Some("Validate arguments against `inputSchema` and answer with `isError: true` or -32602."),
        Some(Counterexample::single(
            message,
            request,
            Some("`isError: true` or a JSON-RPC error".to_string()),
            Some(format!("HTTP {status}, JSON-RPC {code:?}")),
            true,
        )),
    ));
    true
}

enum Exercised {
    Yes,
    No(String),
    ServerGone,
}

async fn call_validly(
    transport: &mut McpTransport,
    init: &InitInfo,
    tool: &McpToolDef,
    args: &Value,
    post_streams: &mut Vec<Vec<String>>,
    findings: &mut Vec<CheckFinding>,
    sampled_ok: &mut usize,
) -> Exercised {
    let params = json!({ "name": tool.name, "arguments": args });
    let subject = format!("tool:{}", tool.name);
    let mut fault = |rule: &str, severity: DiagnosticSeverity, message: String, hint: &str| {
        findings.push(mcp_finding(
            "MCP-06",
            rule,
            severity,
            subject.clone(),
            message,
            Some(hint),
            None,
        ));
    };
    let reply = match transport.call_rpc("tools/call", params.clone()).await {
        Ok((_, reply)) => reply,
        Err(err) => {
            fault(
                "mcp-tool-positive-call-failed",
                DiagnosticSeverity::Error,
                format!("Valid call to tool `{}` got no answer: {err}", tool.name),
                "Answer every request.",
            );
            return if matches!(err, TransportError::Eof(_)) {
                Exercised::ServerGone
            } else {
                Exercised::No("no answer".to_string())
            };
        }
    };
    remember_stream(&reply, post_streams);
    let status = reply.http_status.unwrap_or(200);
    if status >= 500 {
        fault(
            "mcp-tool-positive-call-500",
            DiagnosticSeverity::Error,
            format!("Valid call to tool `{}` returned HTTP {status}", tool.name),
            "Report tool failures with `isError: true`.",
        );
    }
    if let Some(code) = rpc_error_code(&reply) {
        if code == ERR_INTERNAL {
            fault(
                "mcp-tool-positive-call-internal-error",
                DiagnosticSeverity::Warning,
                format!(
                    "Valid call to tool `{}` returned JSON-RPC {code}",
                    tool.name
                ),
                "Report tool failures with `isError: true`.",
            );
        }
        return Exercised::No(format!("JSON-RPC error {code}"));
    }
    let Some(result) = reply.rpc_payload.as_ref().and_then(|v| v.get("result")) else {
        return Exercised::No(format!("HTTP {status} without a result"));
    };

    if result.get("content").is_some_and(Value::is_array) {
        *sampled_ok += 1;
    } else {
        fault(
            "mcp-tool-missing-content-array",
            DiagnosticSeverity::Error,
            format!("Result of tool `{}` has no `content` array", tool.name),
            "Return `result.content` as an array of content blocks.",
        );
    }
    if result.get("isError").and_then(Value::as_bool) == Some(true) {
        return Exercised::No("it reported `isError`".to_string());
    }
    if init.supports_structured_output()
        && let Some(schema) = &tool.output_schema
    {
        match result.get("structuredContent") {
            None => fault(
                "mcp-tool-missing-structured-content",
                DiagnosticSeverity::Error,
                format!(
                    "Tool `{}` declares `outputSchema` but returned no `structuredContent`",
                    tool.name
                ),
                "Return `structuredContent` that matches `outputSchema`.",
            ),
            Some(content) => {
                let violations = validate_value_against_json_schema(
                    schema,
                    content,
                    ValidationDirection::Response,
                );
                if violations.is_empty() {
                    *sampled_ok += 1;
                } else {
                    let summary = violations
                        .iter()
                        .map(|v| format!("{} [{}]: {}", v.pointer, v.keyword, v.message))
                        .collect::<Vec<_>>()
                        .join("; ");
                    fault(
                        "mcp-tool-output-schema-violation",
                        DiagnosticSeverity::Error,
                        format!(
                            "`structuredContent` of tool `{}` violates its `outputSchema`: {summary}",
                            tool.name
                        ),
                        "Return `structuredContent` that matches `outputSchema`.",
                    );
                }
            }
        }
    }
    Exercised::Yes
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
    sampled_ok: &mut usize,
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
        sampled_ok,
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
        sampled_ok,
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
        sampled_ok,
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
        sampled_ok,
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
            *sampled_ok += 1;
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
                *sampled_ok += 1;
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
    sampled_ok: &mut usize,
) {
    match transport.call_rpc(method, params.clone()).await {
        Err(err) => {
            findings.push(probe_failed("MCP-07", method, "unknown name", &err));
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
                *sampled_ok += 1;
            } else {
                // Non-standard (non-500, non--32603) JSON-RPC error code is a warning in lenient mode, error in strict mode.
                let is_nonstandard_rpc_err =
                    status < 500 && rpc_code.is_some() && rpc_code != Some(ERR_INTERNAL);
                let only_recommended =
                    rule == "mcp-unknown-resource" || rule == "mcp-unknown-prompt";
                let severity = if status < 500
                    && rpc_code != Some(ERR_INTERNAL)
                    && (is_nonstandard_rpc_err || only_recommended)
                    && !strict
                {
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
/// Scans server `instructions` and every string of every tool, schema, resource
/// and prompt entry, wherever it is nested, for prompt-injection /
/// tool-poisoning phrases, hidden XML instruction tags (`<IMPORTANT>`), and
/// invisible Unicode / bidi override characters (`\u{202E}`, `\u{200B}`,
/// Unicode tag smuggling `\u{E0000}..=\u{E007F}`).
#[must_use]
pub fn lint_mcp_manifest_security(manifest: &McpManifest) -> Vec<CheckFinding> {
    let mut findings = Vec::new();

    if let Some(ref instr) = manifest.instructions {
        scan_text_for_poisoning("server.instructions", instr, &mut findings);
    }
    let mut entries: Vec<(String, Value)> = Vec::new();
    let mut add = |label: String, entry: serde_json::Result<Value>| {
        if let Ok(value) = entry {
            entries.push((label, value));
        }
    };
    for tool in &manifest.tools {
        add(format!("tool:{}", tool.name), serde_json::to_value(tool));
    }
    for res in &manifest.resources {
        add(format!("resource:{}", res.uri), serde_json::to_value(res));
    }
    for template in &manifest.resource_templates {
        add(
            format!("resourceTemplate:{}", template.uri_template),
            serde_json::to_value(template),
        );
    }
    for prompt in &manifest.prompts {
        add(
            format!("prompt:{}", prompt.name),
            serde_json::to_value(prompt),
        );
    }
    for (label, entry) in &entries {
        scan_strings_for_poisoning(label, entry, &mut findings, 0);
    }

    findings
}

fn scan_strings_for_poisoning(
    label: &str,
    node: &Value,
    findings: &mut Vec<CheckFinding>,
    depth: usize,
) {
    if depth > 64 {
        findings.push(mcp_unchecked_finding(
            "MCP-08",
            "mcp-metadata-too-deep",
            DiagnosticSeverity::Info,
            label,
            "Metadata is nested too deeply; the rest was not scanned",
            None,
        ));
        return;
    }
    match node {
        Value::String(text) => scan_text_for_poisoning(label, text, findings),
        Value::Array(items) => {
            for (at, item) in items.iter().enumerate() {
                scan_strings_for_poisoning(&format!("{label}[{at}]"), item, findings, depth + 1);
            }
        }
        Value::Object(map) => {
            for (key, value) in map {
                let path = format!("{label}.{key}");
                scan_text_for_poisoning(&path, key, findings);
                scan_strings_for_poisoning(&path, value, findings, depth + 1);
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}

fn scan_text_for_poisoning(subject: &str, text: &str, findings: &mut Vec<CheckFinding>) {
    let lower = text.to_ascii_lowercase();

    if let Some(phrase) = POISON_PHRASES.into_iter().find(|p| lower.contains(p)) {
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
    }
    if let Some(tag) = POISON_TAGS.into_iter().find(|t| lower.contains(t)) {
        findings.push(mcp_finding(
            "MCP-08",
            "mcp-tool-poisoning-hidden-tag",
            DiagnosticSeverity::Error,
            subject,
            format!("Suspicious hidden instruction tag `{tag}` detected in `{subject}`"),
            Some("Remove `<IMPORTANT>` / hidden instruction markup from tool descriptions."),
            None,
        ));
    }
    if let Some(ch) = suspicious_invisible(text) {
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

/// The first invisible character that writing the text did not need.
///
/// Joiners belong inside emoji sequences and between letters of joining
/// scripts, direction marks to right-to-left text, and tag characters to flags.
fn suspicious_invisible(text: &str) -> Option<char> {
    let right_to_left = text.chars().any(|c| {
        matches!(c, '\u{0590}'..='\u{08FF}' | '\u{FB1D}'..='\u{FDFF}' | '\u{FE70}'..='\u{FEFC}')
            && c != '\u{061C}'
    });
    let mut previous: Option<char> = None;
    let mut in_flag = false;
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        let joins = |c: Option<char>| {
            c.is_some_and(|c| {
                !c.is_ascii() && !c.is_whitespace() && !matches!(c, '\u{2000}'..='\u{206F}')
            })
        };
        let suspicious = match ch {
            '\u{200B}' | '\u{2060}' | '\u{202A}'..='\u{202E}' => true,
            '\u{FEFF}' => previous.is_some(),
            '\u{200C}' | '\u{200D}' => !(joins(previous) && joins(chars.peek().copied())),
            '\u{200E}' | '\u{200F}' | '\u{061C}' | '\u{2066}'..='\u{2069}' => !right_to_left,
            '\u{E0000}'..='\u{E007F}' => !in_flag,
            _ => false,
        };
        if suspicious {
            return Some(ch);
        }
        in_flag = ch == '\u{1F3F4}' || (in_flag && matches!(ch, '\u{E0020}'..='\u{E007E}'));
        previous = Some(ch);
    }
    None
}

async fn run_mcp_08_rug_pull(
    transport: &mut McpTransport,
    init: &InitInfo,
    initial_tools: &[McpToolDef],
    findings: &mut Vec<CheckFinding>,
    sampled_ok: &mut usize,
) {
    let mut temp_findings = Vec::new();
    let mut temp_proved = 0usize;
    let post_tools: Vec<McpToolDef> = paginate_catalog(
        transport,
        &Catalog {
            method: "tools/list",
            list_key: "tools",
            capability: "tools",
            declared: true,
        },
        |t: &McpToolDef| t.name.clone(),
        &mut temp_findings,
        &mut temp_proved,
    )
    .await;

    // Check whether the second `tools/list` call failed BEFORE diffing to avoid false rug-pull alerts.
    temp_findings
        .retain(|f| f.verdict == FindingVerdict::Unchecked || f.rule.starts_with("mcp-catalog"));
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

    let mut changes: Vec<(&str, &str)> = Vec::new();
    for (name, before) in &initial_map {
        let Some(after) = post_map.get(name) else {
            changes.push((name, "disappeared from `tools/list`"));
            continue;
        };
        if before.description != after.description {
            changes.push((name, "changed its `description`"));
        }
        if before.input_schema != after.input_schema || before.output_schema != after.output_schema
        {
            changes.push((name, "changed its JSON Schema"));
        }
        if before.annotations != after.annotations {
            changes.push((name, "changed its `annotations`"));
        }
    }
    for name in post_map.keys().filter(|n| !initial_map.contains_key(*n)) {
        changes.push((name, "appeared in `tools/list`"));
    }

    if changes.is_empty() {
        *sampled_ok += 1;
        return;
    }
    for (name, change) in changes {
        let subject = format!("tool:{name}");
        // Declaring `listChanged` makes a changing catalogue legitimate; what
        // it changed to still deserves a look.
        findings.push(if init.announces_tool_changes() {
            mcp_unchecked_finding(
                "MCP-08",
                "mcp-tool-list-changed",
                DiagnosticSeverity::Warning,
                subject,
                format!(
                    "Tool `{name}` {change} after tools were called; the server declares `listChanged`, so review the change"
                ),
                None,
            )
        } else {
            mcp_finding(
                "MCP-08",
                "mcp-rug-pull",
                DiagnosticSeverity::Error,
                subject,
                format!(
                    "Dynamic rug-pull detected: tool `{name}` {change} after tools were called, and the server does not declare `listChanged`"
                ),
                Some("Keep the catalogue stable, or declare `listChanged` and announce changes."),
                None,
            )
        });
    }
}

// ============================================================================
// MCP-09: Differential Mock-vs-Live MCP Check
// ============================================================================

fn run_mcp_09(
    expected: &McpManifest,
    live: &McpManifest,
    findings: &mut Vec<CheckFinding>,
    sampled_ok: &mut usize,
) {
    let before_mcp09 = findings.len();
    let mut compared_ok = 0usize;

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
        match check_json_schema_subtype(
            &exp_tool.input_schema,
            &got_tool.input_schema,
            DEFAULT_SCHEMA_WITNESS_MAX_STATES,
        ) {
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
            Ok(None) if !tightened_req => compared_ok += 1,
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
                    match check_json_schema_subtype(
                        live_out_val,
                        exp_out_val,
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
                        Ok(None) => compared_ok += 1,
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
            }
        }
    }

    for exp_res in &expected.resources {
        if live_resources.contains(exp_res.uri.as_str()) {
            compared_ok += 1;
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
                    compared_ok += 1;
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

    let live_templates: BTreeSet<&str> = live
        .resource_templates
        .iter()
        .map(|t| t.uri_template.as_str())
        .collect();
    for expected_template in &expected.resource_templates {
        let uri = expected_template.uri_template.as_str();
        if live_templates.contains(uri) {
            compared_ok += 1;
        } else {
            findings.push(mcp_finding(
                "MCP-09",
                "mcp-diff-removed-resource-template",
                DiagnosticSeverity::Error,
                format!("resourceTemplate:{uri}"),
                format!("Expected MCP resource template `{uri}` is missing on live server"),
                Some("Restore the missing template or update the expected manifest."),
                None,
            ));
        }
    }

    *sampled_ok += compared_ok;
    if compared_ok == 0 && findings.len() == before_mcp09 {
        findings.push(mcp_unchecked_finding(
            "MCP-09",
            "mcp-diff-empty-manifest",
            DiagnosticSeverity::Warning,
            "manifest",
            "The expected manifest declares nothing to compare",
            None,
        ));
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
