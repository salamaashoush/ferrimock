//! Formal verification NAPI bindings backed by `ferrimock-verify`.
//!
//! Exposes:
//! - [`check_registry`] (invoked by `FerrimockServer::check`)
//! - [`check_mocks`] (standalone async NAPI entry point for `services.check`)
//! - [`check_mcp_server`] (live Streamable HTTP / stdio MCP audit for `services.checkMcp`)
//! - [`check_ai_endpoint`] (live LLM streaming SSE audit for `services.checkAi`)
//! - [`check_against_live`] (live differential & concurrency audit for `services.checkAgainst`)
//! - [`check_conformance`] and [`learn_machine`] (state machines against a running API)

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use ferrimock::config::invariants::InvariantConfig;
use ferrimock::config::{HarLoader, MockCollectionConfig};
use ferrimock::engine::MockRegistry;
use ferrimock::engine::registry::DirLoadOptions;
use ferrimock::mcp::manifest::McpManifest;
use ferrimock::spec::infer::openapi::{OperationTable, parse_openapi};
use ferrimock::types::BodySource;
use ferrimock_verify::{
    AiStreamProtocol, CheckCategory, CheckConfig, CheckFinding, CheckReport, ConformanceOptions,
    DiagnosticSeverity, DiffMode, DifferentialConfig, FindingVerdict, McpCheckConfig, McpTarget,
    Proof, ReproFormat, SummaryCounts, TefsmModel, Verifier,
    check_against_live as verify_check_against_live, check_ai_endpoint_with_timeout,
    check_conformance as verify_check_conformance, check_har_trace,
    check_mcp_server as verify_check_mcp_server, export_quint_model, export_repro,
    learn_machine as verify_learn_machine, load_issue_findings,
};
use napi::bindgen_prelude::*;
use napi_derive::napi;
use rustc_hash::{FxHashMap, FxHashSet};
use serde::{Deserialize, Serialize};

const OPENAPI_SUFFIXES: [&str; 3] = [".openapi.yaml", ".openapi.yml", ".openapi.json"];
const MCP_SUFFIXES: [&str; 3] = [".mcp.json", ".mcp.yaml", ".mcp.yml"];

/// Flexible HTTP header input accepted from JS callers:
/// - object map (`{ "Authorization": "Bearer ..." }`)
/// - tuple array (`[["Authorization", "Bearer ..."]]`)
/// - `Name: Value` string array (`["Authorization: Bearer ..."]`)
#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum HeadersInput {
    Map(BTreeMap<String, String>),
    Pairs(Vec<(String, String)>),
    Lines(Vec<String>),
}

impl HeadersInput {
    fn into_pairs(self) -> Result<Vec<(String, String)>> {
        match self {
            Self::Map(map) => Ok(map.into_iter().collect()),
            Self::Pairs(pairs) => Ok(pairs),
            Self::Lines(lines) => {
                let mut out = Vec::with_capacity(lines.len());
                for entry in lines {
                    let Some((k, v)) = entry.split_once(':') else {
                        return Err(Error::from_reason(format!(
                            "Invalid header `{entry}`: expected `Name: Value`"
                        )));
                    };
                    let key = k.trim();
                    if key.is_empty() {
                        return Err(Error::from_reason(format!(
                            "Invalid header `{entry}`: header name cannot be empty"
                        )));
                    }
                    out.push((key.to_string(), v.trim().to_string()));
                }
                Ok(out)
            }
        }
    }
}

/// Shared verification options parsed from JSON.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CheckOptionsDto {
    #[serde(default)]
    rules: Option<Vec<String>>,
    #[serde(default)]
    max_depth: Option<usize>,
    #[serde(default)]
    max_states: Option<usize>,
    #[serde(default)]
    accept: Option<Vec<String>>,
    #[serde(default)]
    lenient: Option<bool>,
    deny_unchecked: Option<bool>,
    #[serde(default)]
    openapi: Option<Vec<String>>,
    #[serde(default)]
    mcp_manifest: Option<Vec<String>>,
    #[serde(default)]
    graphql: Option<Vec<String>>,
    #[serde(default)]
    export_repro: Option<String>,
    #[serde(default)]
    base_url: Option<String>,
    #[serde(default)]
    include_sarif: Option<bool>,
    #[serde(default)]
    include_junit: Option<bool>,
    #[serde(default)]
    include_text: Option<bool>,
    #[serde(default)]
    export_quint: Option<bool>,
}

/// Options for standalone `check_mocks` (`services.check`).
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ServiceCheckOptionsDto {
    #[serde(default)]
    dir: Option<String>,
    #[serde(default)]
    file: Option<String>,
    #[serde(default)]
    trace: Option<String>,
    #[serde(flatten)]
    common: CheckOptionsDto,
}

/// Options for live MCP verification (`services.checkMcp`).
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct McpCheckOptionsDto {
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    stdio: Option<String>,
    #[serde(default)]
    manifest: Option<String>,
    #[serde(default)]
    safe: Option<bool>,
    #[serde(default)]
    strict: Option<bool>,
    #[serde(default)]
    headers: Option<HeadersInput>,
    #[serde(default)]
    timeout_ms: Option<u64>,
    #[serde(flatten)]
    common: CheckOptionsDto,
}

/// Options for live AI streaming endpoint verification (`services.checkAi`).
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AiCheckOptionsDto {
    url: String,
    protocol: String,
    #[serde(default)]
    headers: Option<HeadersInput>,
    #[serde(default)]
    body: Option<serde_json::Value>,
    #[serde(default)]
    tool_schemas: Option<FxHashMap<String, serde_json::Value>>,
    #[serde(default)]
    timeout_ms: Option<u64>,
    #[serde(flatten)]
    common: CheckOptionsDto,
}

/// Options for live differential verification (`services.checkAgainst`).
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AgainstCheckOptionsDto {
    target_url: String,
    #[serde(default)]
    dir: Option<String>,
    #[serde(default)]
    file: Option<String>,
    #[serde(default)]
    mode: Option<String>,
    #[serde(default)]
    auth_a: Option<String>,
    #[serde(default)]
    auth_b: Option<String>,
    #[serde(default)]
    concurrency: Option<usize>,
    #[serde(default)]
    shrink: Option<bool>,
    #[serde(default)]
    seed: Option<u64>,
    #[serde(default)]
    max_sequences: Option<usize>,
    #[serde(default)]
    timeout_ms: Option<u64>,
    #[serde(flatten)]
    common: CheckOptionsDto,
}

/// Options for `services.checkConformance` and `services.learnMachine`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConformanceOptionsDto {
    target_url: String,
    dir: Option<String>,
    file: Option<String>,
    machine: Option<String>,
    auth: Option<String>,
    extra_states: Option<usize>,
    max_tests: Option<usize>,
    races: Option<usize>,
    walks: Option<usize>,
    walk_length: Option<usize>,
    workers: Option<usize>,
    timeout_ms: Option<u64>,
    seed: Option<u64>,
    #[serde(flatten)]
    common: CheckOptionsDto,
}

impl ConformanceOptionsDto {
    fn to_options(&self) -> ConformanceOptions {
        let defaults = ConformanceOptions::default();
        ConformanceOptions {
            target_url: self.target_url.clone(),
            auth: self.auth.clone(),
            machine: self.machine.clone(),
            extra_states: self.extra_states.unwrap_or(defaults.extra_states),
            max_tests: self.max_tests.unwrap_or(defaults.max_tests),
            race_rounds: self.races.unwrap_or(defaults.race_rounds),
            walks: self.walks.unwrap_or(defaults.walks),
            walk_length: self.walk_length.unwrap_or(defaults.walk_length),
            workers: self.workers.unwrap_or(defaults.workers),
            timeout_ms: self.timeout_ms.unwrap_or(defaults.timeout_ms),
            seed: self.seed.unwrap_or(defaults.seed),
        }
    }
}

/// JSON response payload returned to TypeScript callers.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct CheckReportPayload {
    ok: bool,
    proved_count: usize,
    proofs: Vec<Proof>,
    sampled_ok_count: usize,
    violated_count: usize,
    bounded_ok_count: usize,
    unchecked_count: usize,
    elapsed_ms: u64,
    summary_counts: SummaryCounts,
    findings: Vec<CheckFinding>,
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sarif: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    junit: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    repro: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    quint: Option<String>,
}

fn parse_rule_category(raw: &str) -> Result<CheckCategory> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "routing" => Ok(CheckCategory::Routing),
        "contract" => Ok(CheckCategory::Contract),
        "world" => Ok(CheckCategory::World),
        "machine" | "machines" => Ok(CheckCategory::Machine),
        "invariant" | "invariants" => Ok(CheckCategory::Invariant),
        "mcp" => Ok(CheckCategory::Mcp),
        "ai" => Ok(CheckCategory::Ai),
        "trace" => Ok(CheckCategory::Trace),
        "differential" | "diff" => Ok(CheckCategory::Differential),
        "linearizability" | "lin" => Ok(CheckCategory::Linearizability),
        "conformance" => Ok(CheckCategory::Conformance),
        other => Err(Error::from_reason(format!(
            "Unknown verification rule category: `{other}`"
        ))),
    }
}

fn parse_repro_format(raw: &str) -> Result<ReproFormat> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "curl" => Ok(ReproFormat::Curl),
        "vitest" => Ok(ReproFormat::Vitest),
        "rust" => Ok(ReproFormat::Rust),
        "har" => Ok(ReproFormat::Har),
        other => Err(Error::from_reason(format!(
            "Unsupported exportRepro format `{other}`; expected one of: curl, vitest, rust, har"
        ))),
    }
}

fn parse_ai_protocol(raw: &str) -> Result<AiStreamProtocol> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "openai_chat" | "openai-chat" => Ok(AiStreamProtocol::OpenAiChat),
        "openai_responses" | "openai-responses" => Ok(AiStreamProtocol::OpenAiResponses),
        "anthropic" => Ok(AiStreamProtocol::Anthropic),
        "gemini" => Ok(AiStreamProtocol::Gemini),
        other => Err(Error::from_reason(format!(
            "Unsupported AI protocol `{other}`; expected one of: openai_chat, openai_responses, anthropic, gemini"
        ))),
    }
}

fn parse_diff_mode(raw: &str) -> Result<DiffMode> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "safe" => Ok(DiffMode::Safe),
        "sandbox" => Ok(DiffMode::Sandbox),
        other => Err(Error::from_reason(format!(
            "Unsupported differential mode `{other}`; expected `safe` or `sandbox`"
        ))),
    }
}

fn default_ai_body(protocol: AiStreamProtocol) -> serde_json::Value {
    match protocol {
        AiStreamProtocol::OpenAiChat => serde_json::json!({
            "model": "gpt-4o-mini",
            "stream": true,
            "messages": [
                { "role": "user", "content": "Say hello." }
            ]
        }),
        AiStreamProtocol::OpenAiResponses => serde_json::json!({
            "model": "gpt-4o-mini",
            "stream": true,
            "input": "Say hello."
        }),
        AiStreamProtocol::Anthropic => serde_json::json!({
            "model": "claude-sonnet-4-20250514",
            "max_tokens": 64,
            "stream": true,
            "messages": [
                { "role": "user", "content": "Say hello." }
            ]
        }),
        AiStreamProtocol::Gemini => serde_json::json!({
            "contents": [
                {
                    "role": "user",
                    "parts": [{ "text": "Say hello." }]
                }
            ]
        }),
    }
}

fn split_stdio_command(raw: &str) -> Result<(String, Vec<String>)> {
    let mut tokens: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut in_token = false;
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;

    for ch in raw.chars() {
        if escaped {
            current.push(ch);
            in_token = true;
            escaped = false;
            continue;
        }
        if in_single {
            if ch == '\'' {
                in_single = false;
            } else {
                current.push(ch);
            }
            continue;
        }
        if in_double {
            match ch {
                '"' => in_double = false,
                '\\' => escaped = true,
                other => current.push(other),
            }
            continue;
        }
        match ch {
            '\\' => {
                escaped = true;
                in_token = true;
            }
            '\'' => {
                in_single = true;
                in_token = true;
            }
            '"' => {
                in_double = true;
                in_token = true;
            }
            c if c.is_whitespace() => {
                if in_token {
                    tokens.push(std::mem::take(&mut current));
                    in_token = false;
                }
            }
            other => {
                current.push(other);
                in_token = true;
            }
        }
    }

    if escaped {
        current.push('\\');
    }
    if in_single || in_double {
        return Err(Error::from_reason(format!(
            "Unterminated quote in stdio command: `{raw}`"
        )));
    }
    if in_token {
        tokens.push(current);
    }

    let mut iter = tokens.into_iter();
    let Some(cmd) = iter.next() else {
        return Err(Error::from_reason("stdio command cannot be empty"));
    };
    Ok((cmd, iter.collect()))
}

fn accept_rule_with_aliases(mut config: CheckConfig, raw: &str) -> CheckConfig {
    config = config.accept_rule(raw);
    match raw.to_ascii_lowercase().as_str() {
        "dead-mock" => {
            config = config.accept_rule("shadowed-mock").accept_rule("V002");
        }
        "shadowed-mock" => {
            config = config.accept_rule("V002");
        }
        "unsat-matcher" => {
            config = config
                .accept_rule("unsatisfiable-matcher")
                .accept_rule("V001");
        }
        "unsatisfiable-matcher" => {
            config = config.accept_rule("V001");
        }
        "priority-tie" => {
            config = config
                .accept_rule("equal-priority-ambiguity")
                .accept_rule("V004");
        }
        "equal-priority-ambiguity" => {
            config = config.accept_rule("V004");
        }
        _ => {}
    }
    config
}

fn build_check_config(opts: &CheckOptionsDto) -> Result<CheckConfig> {
    let mut config = CheckConfig::default();

    if let Some(ref rules) = opts.rules {
        let mut parsed = Vec::with_capacity(rules.len());
        for raw in rules {
            for part in raw.split(',') {
                let trimmed = part.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if trimmed.eq_ignore_ascii_case("all") {
                    for cat in CheckCategory::DEFAULT_STATIC {
                        if !parsed.contains(&cat) {
                            parsed.push(cat);
                        }
                    }
                } else {
                    let cat = parse_rule_category(trimmed)?;
                    if !parsed.contains(&cat) {
                        parsed.push(cat);
                    }
                }
            }
        }
        if !parsed.is_empty() {
            config = config.with_rules(parsed);
        }
    }

    if let Some(depth) = opts.max_depth {
        config.max_depth = depth;
    }
    if let Some(max_states) = opts.max_states {
        config = config.with_max_states(max_states);
    }
    if let Some(lenient) = opts.lenient {
        config = config.with_lenient(lenient);
    }
    if let Some(deny_unchecked) = opts.deny_unchecked {
        config = config.with_deny_unchecked(deny_unchecked);
    }
    if let Some(ref accept) = opts.accept {
        for entry in accept {
            let trimmed = entry.trim();
            if !trimmed.is_empty() {
                config = accept_rule_with_aliases(config, trimmed);
            }
        }
    }

    Ok(config)
}

fn apply_config_to_report(
    report: CheckReport,
    opts: &CheckOptionsDto,
    config: &CheckConfig,
) -> CheckReport {
    let explicit_rules = opts.rules.as_ref().is_some_and(|r| !r.is_empty());
    let filter_by_rules = explicit_rules && config.rules != CheckCategory::DEFAULT_STATIC;
    report.reconfigured(config, filter_by_rules)
}

fn looks_like_file_path(trimmed: &str) -> bool {
    let path = Path::new(trimmed);
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "yaml" | "yml" | "json" | "graphql" | "gql" | "sdl" | "har"
            )
        })
        || trimmed.contains('/')
        || trimmed.contains('\\')
}

/// Synchronous inline-or-file reader (used ONLY by sync `check_registry`).
fn read_inline_or_file_sync(spec: &str, kind_label: &str) -> Result<String> {
    let trimmed = spec.trim();
    if trimmed.contains('\n') || trimmed.starts_with('{') || trimmed.starts_with('[') {
        return Ok(spec.to_string());
    }

    let path = Path::new(trimmed);
    if path.is_file() {
        return std::fs::read_to_string(path).map_err(|e| {
            Error::from_reason(format!("Failed to read {kind_label} file `{trimmed}`: {e}"))
        });
    }

    if looks_like_file_path(trimmed) {
        return Err(Error::from_reason(format!(
            "{kind_label} file not found: `{trimmed}`"
        )));
    }

    Ok(spec.to_string())
}

/// Async inline-or-file reader (used by all `async fn` NAPI entry points).
async fn read_inline_or_file_async(spec: &str, kind_label: &str) -> Result<String> {
    let trimmed = spec.trim();
    if trimmed.contains('\n') || trimmed.starts_with('{') || trimmed.starts_with('[') {
        return Ok(spec.to_string());
    }

    let path = Path::new(trimmed);
    if tokio::fs::metadata(path)
        .await
        .is_ok_and(|meta| meta.is_file())
    {
        return tokio::fs::read_to_string(path).await.map_err(|e| {
            Error::from_reason(format!("Failed to read {kind_label} file `{trimmed}`: {e}"))
        });
    }

    if looks_like_file_path(trimmed) {
        return Err(Error::from_reason(format!(
            "{kind_label} file not found: `{trimmed}`"
        )));
    }

    Ok(spec.to_string())
}

fn attach_specs_sync<'a>(
    mut verifier: Verifier<'a>,
    opts: &CheckOptionsDto,
) -> Result<Verifier<'a>> {
    if let Some(ref specs) = opts.openapi {
        for spec in specs {
            let content = read_inline_or_file_sync(spec, "OpenAPI")?;
            verifier = verifier
                .with_openapi_str(&content)
                .map_err(|e| Error::from_reason(format!("Invalid OpenAPI specification: {e}")))?;
        }
    }

    if let Some(ref manifests) = opts.mcp_manifest {
        for spec in manifests {
            let content = read_inline_or_file_sync(spec, "MCP manifest")?;
            verifier = verifier
                .with_mcp_manifest_str(&content)
                .map_err(|e| Error::from_reason(format!("Invalid MCP manifest: {e}")))?;
        }
    }

    if let Some(ref schemas) = opts.graphql {
        for spec in schemas {
            let content = read_inline_or_file_sync(spec, "GraphQL SDL")?;
            verifier = verifier
                .with_graphql_sdl_str(&content)
                .map_err(|e| Error::from_reason(format!("Invalid GraphQL SDL: {e}")))?;
        }
    }

    Ok(verifier)
}

async fn attach_specs_async<'a>(
    mut verifier: Verifier<'a>,
    opts: &CheckOptionsDto,
) -> Result<Verifier<'a>> {
    if let Some(ref specs) = opts.openapi {
        for spec in specs {
            let content = read_inline_or_file_async(spec, "OpenAPI").await?;
            verifier = verifier
                .with_openapi_str(&content)
                .map_err(|e| Error::from_reason(format!("Invalid OpenAPI specification: {e}")))?;
        }
    }

    if let Some(ref manifests) = opts.mcp_manifest {
        for spec in manifests {
            let content = read_inline_or_file_async(spec, "MCP manifest").await?;
            verifier = verifier
                .with_mcp_manifest_str(&content)
                .map_err(|e| Error::from_reason(format!("Invalid MCP manifest: {e}")))?;
        }
    }

    if let Some(ref schemas) = opts.graphql {
        for spec in schemas {
            let content = read_inline_or_file_async(spec, "GraphQL SDL").await?;
            verifier = verifier
                .with_graphql_sdl_str(&content)
                .map_err(|e| Error::from_reason(format!("Invalid GraphQL SDL: {e}")))?;
        }
    }

    Ok(verifier)
}

fn build_report_payload(
    report: CheckReport,
    registry: Option<&MockRegistry>,
    collection_configs: &[MockCollectionConfig],
    opts: &CheckOptionsDto,
    default_base_url: Option<&str>,
) -> Result<String> {
    let ok = report.is_ok();

    let text = if opts.include_text.unwrap_or(false) {
        Some(report.render_text())
    } else {
        None
    };

    let sarif = if opts.include_sarif.unwrap_or(false) {
        let sarif_str = report
            .to_sarif_json()
            .map_err(|e| Error::from_reason(format!("Failed to render SARIF report: {e}")))?;
        let sarif_val: serde_json::Value = serde_json::from_str(&sarif_str)
            .map_err(|e| Error::from_reason(format!("Failed to parse rendered SARIF JSON: {e}")))?;
        Some(sarif_val)
    } else {
        None
    };

    let junit = if opts.include_junit.unwrap_or(false) {
        Some(report.to_junit_xml())
    } else {
        None
    };

    let repro = if let Some(ref fmt_str) = opts.export_repro {
        let format = parse_repro_format(fmt_str)?;
        let base_url = opts.base_url.as_deref().or(default_base_url);
        Some(export_repro(&report, format, base_url))
    } else {
        None
    };

    let quint = if opts.export_quint.unwrap_or(false) {
        registry.map(|reg| {
            let model = TefsmModel::from_registry(reg, collection_configs);
            export_quint_model(&model)
        })
    } else {
        None
    };

    let payload = CheckReportPayload {
        ok,
        proved_count: report.proved_count,
        sampled_ok_count: report.sampled_ok_count,
        violated_count: report.violated_count,
        bounded_ok_count: report.bounded_ok_count,
        unchecked_count: report.unchecked_count,
        elapsed_ms: report.elapsed_ms,
        summary_counts: report.summary_counts,
        findings: report.findings,
        proofs: report.proofs,
        text,
        sarif,
        junit,
        repro,
        quint,
    };

    serde_json::to_string(&payload)
        .map_err(|e| Error::from_reason(format!("Failed to serialize check report: {e}")))
}

fn is_openapi_document(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .map(str::to_ascii_lowercase)
        .is_some_and(|name| OPENAPI_SUFFIXES.iter().any(|suffix| name.ends_with(suffix)))
}

fn is_mcp_document(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .map(str::to_ascii_lowercase)
        .is_some_and(|name| {
            name == "server.json" || MCP_SUFFIXES.iter().any(|suffix| name.ends_with(suffix))
        })
}

fn is_graphql_document(path: &Path) -> bool {
    matches!(
        path.extension()
            .and_then(|ext| ext.to_str())
            .map(str::to_ascii_lowercase)
            .as_deref(),
        Some("graphql" | "gql")
    )
}

fn is_spec_document(path: &Path) -> bool {
    is_openapi_document(path) || is_mcp_document(path) || is_graphql_document(path)
}

/// Run formal verification directly against an existing [`MockRegistry`].
///
/// When `include_global_state` is `false`, mocks and server-owned invariants/machines
/// are copied into an isolated registry before verification so process-global
/// schemas/machines loaded by other `FerrimockServer` instances in the same test
/// runner cannot leak into this server's report.
pub(crate) fn check_registry(
    registry: &MockRegistry,
    include_global_state: bool,
    options_json: Option<String>,
) -> Result<String> {
    let opts: CheckOptionsDto = match options_json {
        Some(ref raw) if !raw.trim().is_empty() => serde_json::from_str(raw)
            .map_err(|e| Error::from_reason(format!("Invalid check options JSON: {e}")))?,
        _ => CheckOptionsDto::default(),
    };

    let config = build_check_config(&opts)?;

    if include_global_state {
        let verifier = attach_specs_sync(Verifier::new(registry).with_config(config), &opts)?;
        let report = verifier.run();
        return build_report_payload(report, Some(registry), &[], &opts, None);
    }

    let isolated = MockRegistry::isolated();
    let mocks = registry.get_all_mocks_in_registration_order();
    for mock in &mocks {
        isolated.add_mock((**mock).clone());
    }

    // Preserve server-registered invariants even when isolating from process-global state.
    let invariants = registry.invariants();
    if !invariants.is_empty() {
        isolated.add_invariants(invariants.clone());
    }

    // Preserve declared machines owned by this registry, or referenced by its invariants/mocks.
    let machines_store = registry.machines();
    let has_private_machines =
        !Arc::ptr_eq(machines_store, &ferrimock::template::get_global_machines());
    for name in machines_store.names() {
        let name_str = name.as_str();
        let referenced_by_invariant = invariants
            .iter()
            .any(|inv| inv.machine.as_deref() == Some(name_str));
        let referenced_by_mock = !referenced_by_invariant
            && mocks.iter().any(|mock| match mock.response.body {
                BodySource::Template { ref source, .. } => {
                    (source.contains("machine_try_fire")
                        || source.contains("machine_fire")
                        || source.contains("machine_state"))
                        && source.contains(name_str)
                }
                _ => false,
            });
        if (has_private_machines || referenced_by_invariant || referenced_by_mock)
            && let Some(machine) = machines_store.get(name_str)
        {
            isolated.machines().declare(name, (*machine).clone());
        }
    }

    let verifier = attach_specs_sync(Verifier::new(&isolated).with_config(config.clone()), &opts)?;
    let report = verifier
        .run()
        .with_findings(load_issue_findings(registry), &config);
    build_report_payload(report, Some(&isolated), &[], &opts, None)
}

async fn load_directory_collections(dir: &Path) -> Result<Vec<MockCollectionConfig>> {
    let mut entries = tokio::fs::read_dir(dir).await.map_err(|e| {
        Error::from_reason(format!("Failed to read directory `{}`: {e}", dir.display()))
    })?;

    let mut files = Vec::new();
    while let Some(entry) = entries.next_entry().await.map_err(|e| {
        Error::from_reason(format!(
            "Failed to read directory entry in `{}`: {e}",
            dir.display()
        ))
    })? {
        let path = entry.path();
        let is_file = tokio::fs::metadata(&path)
            .await
            .is_ok_and(|meta| meta.is_file());
        if !is_file || is_spec_document(&path) {
            continue;
        }
        if let Some(ext) = path.extension().and_then(|s| s.to_str())
            && matches!(ext.to_ascii_lowercase().as_str(), "yaml" | "yml" | "json")
        {
            files.push(path);
        }
    }
    files.sort();

    let mut collections = Vec::new();
    for path in files {
        if let Ok(collection) = MockCollectionConfig::from_file(&path).await
            && collection.enabled
        {
            collections.push(collection);
        }
    }
    Ok(collections)
}

/// Script mocks belong to Node's own loader, so an offline check never sees
/// them. Say which, rather than letting the directory look fully checked.
async fn script_findings(dir: Option<&str>) -> Vec<CheckFinding> {
    let mut findings = Vec::new();
    let Some(dir) = dir else {
        return findings;
    };
    let Ok(mut entries) = tokio::fs::read_dir(dir).await else {
        return findings;
    };
    let mut scripts = Vec::new();
    while let Ok(Some(entry)) = entries.next_entry().await {
        let path = entry.path();
        if matches!(
            path.extension().and_then(|e| e.to_str()),
            Some("js" | "mjs" | "ts" | "mts")
        ) {
            scripts.push(path.display().to_string());
        }
    }
    scripts.sort();
    findings.extend(scripts.into_iter().map(|file| CheckFinding {
        code: "U015".to_string(),
        rule: "script-not-checked".to_string(),
        category: CheckCategory::Routing,
        severity: DiagnosticSeverity::Info,
        verdict: FindingVerdict::Unchecked,
        subject: file.clone(),
        message: format!("`{file}` holds script mocks, which an offline check does not load"),
        location: Some(file),
        fix_hint: Some("Register them on a server and call `server.check()`.".to_string()),
        counterexample: None,
    }));
    findings
}

async fn unloaded_findings(registry: &MockRegistry, dir: Option<&str>) -> Vec<CheckFinding> {
    let mut findings = load_issue_findings(registry);
    findings.extend(script_findings(dir).await);
    findings
}

async fn load_single_file(
    registry: &MockRegistry,
    path: &Path,
    collections: &mut Vec<MockCollectionConfig>,
) -> Result<()> {
    let is_file = tokio::fs::metadata(path)
        .await
        .is_ok_and(|meta| meta.is_file());
    if !is_file {
        return Err(Error::from_reason(format!(
            "Mock file not found: `{}`",
            path.display()
        )));
    }

    if is_spec_document(path) {
        registry
            .load_schema_file(path)
            .await
            .map_err(|e| Error::from_reason(format!("Failed to load schema file: {e}")))?;
        return Ok(());
    }

    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();

    if ext == "har" {
        let loader = HarLoader::new();
        let mock_configs = loader
            .load_from_file(path)
            .await
            .map_err(|e| Error::from_reason(format!("Failed to load HAR file: {e}")))?;
        for cfg in mock_configs {
            let mock_def = cfg
                .into_mock_definition()
                .await
                .map_err(|e| Error::from_reason(format!("Failed to create mock from HAR: {e}")))?;
            registry.add_mock(mock_def);
        }
    } else {
        let collection = MockCollectionConfig::from_file(path)
            .await
            .map_err(|e| Error::from_reason(format!("Failed to parse mock file: {e}")))?;
        if collection.enabled {
            collections.push(collection.clone());
            registry
                .load_collection(collection, path)
                .await
                .map_err(|e| Error::from_reason(format!("Failed to load mock file: {e}")))?;
        }
    }

    Ok(())
}

async fn load_dir_and_file(
    registry: &MockRegistry,
    dir: Option<&str>,
    file: Option<&str>,
) -> Result<Vec<MockCollectionConfig>> {
    let mut collection_configs: Vec<MockCollectionConfig> = Vec::new();

    if let Some(dir_str) = dir {
        let dir_path = Path::new(dir_str);
        let is_dir = tokio::fs::metadata(dir_path)
            .await
            .is_ok_and(|meta| meta.is_dir());
        if !is_dir {
            return Err(Error::from_reason(format!(
                "Mock directory not found or not a directory: `{dir_str}`"
            )));
        }
        registry
            .load_from_directory_with(
                dir_path,
                DirLoadOptions {
                    load_scripts: false,
                },
            )
            .await
            .map_err(|e| {
                Error::from_reason(format!("Failed to load mocks from `{dir_str}`: {e}"))
            })?;
        let dir_collections = load_directory_collections(dir_path).await?;
        collection_configs.extend(dir_collections);
    }

    if let Some(file_str) = file {
        load_single_file(registry, Path::new(file_str), &mut collection_configs).await?;
    }

    Ok(collection_configs)
}

async fn load_openapi_tables_async(specs: Option<&[String]>) -> Result<Vec<Arc<OperationTable>>> {
    let mut openapi_tables: Vec<Arc<OperationTable>> = Vec::new();
    if let Some(specs) = specs {
        for spec in specs {
            let content = read_inline_or_file_async(spec, "OpenAPI").await?;
            let (table, _) = parse_openapi(&content)
                .map_err(|e| Error::from_reason(format!("Invalid OpenAPI specification: {e}")))?;
            openapi_tables.push(Arc::new(table));
        }
    }
    Ok(openapi_tables)
}

fn merge_invariants(
    collection_configs: &[MockCollectionConfig],
    registry: &MockRegistry,
) -> Vec<InvariantConfig> {
    let mut extra_invariants: Vec<InvariantConfig> = Vec::new();
    let mut seen_ids: FxHashSet<String> = FxHashSet::default();
    for col in collection_configs {
        for inv in &col.invariants {
            if seen_ids.insert(inv.id.to_string()) {
                extra_invariants.push(inv.clone());
            }
        }
    }
    for inv in registry.invariants() {
        if seen_ids.insert(inv.id.to_string()) {
            extra_invariants.push(inv);
        }
    }
    extra_invariants
}

/// Formally verify declarative mock directories/files or offline HAR traces.
///
/// Accepts a JSON-serialized options object and returns a JSON-serialized `CheckReport`.
#[napi]
pub async fn check_mocks(options_json: String) -> Result<String> {
    let opts: ServiceCheckOptionsDto = if options_json.trim().is_empty() {
        ServiceCheckOptionsDto::default()
    } else {
        serde_json::from_str(&options_json)
            .map_err(|e| Error::from_reason(format!("Invalid check options JSON: {e}")))?
    };

    let registry = MockRegistry::isolated();
    let collection_configs =
        load_dir_and_file(&registry, opts.dir.as_deref(), opts.file.as_deref()).await?;

    let config = build_check_config(&opts.common)?;
    let report_config = config.clone();

    if let Some(ref trace_spec) = opts.trace {
        let har_json = read_inline_or_file_async(trace_spec, "HAR trace").await?;
        let openapi_tables = load_openapi_tables_async(opts.common.openapi.as_deref()).await?;
        let extra_invariants = merge_invariants(&collection_configs, &registry);

        let report = check_har_trace(
            &har_json,
            &registry,
            &openapi_tables,
            &extra_invariants,
            &config,
        )
        .with_findings(
            unloaded_findings(&registry, opts.dir.as_deref()).await,
            &config,
        );
        return build_report_payload(
            report,
            Some(&registry),
            &collection_configs,
            &opts.common,
            None,
        );
    }

    let mut verifier =
        attach_specs_async(Verifier::new(&registry).with_config(config), &opts.common).await?;
    for collection in &collection_configs {
        verifier = verifier.with_collection_config(collection.clone());
    }

    let report = verifier.run();
    let report = report.with_findings(script_findings(opts.dir.as_deref()).await, &report_config);
    build_report_payload(
        report,
        Some(&registry),
        &collection_configs,
        &opts.common,
        None,
    )
}

/// Audit a live Streamable HTTP or stdio MCP server against MCP 2025-11-25 (`MCP-01..09`).
///
/// Accepts a JSON-serialized options object and returns a JSON-serialized `CheckReport`.
#[napi]
pub async fn check_mcp_server(options_json: String) -> Result<String> {
    let opts: McpCheckOptionsDto = serde_json::from_str(&options_json)
        .map_err(|e| Error::from_reason(format!("Invalid MCP check options JSON: {e}")))?;

    let headers = match opts.headers {
        Some(h) => h.into_pairs()?,
        None => Vec::new(),
    };

    let default_base_url = opts.url.clone();
    let target = match (opts.url, opts.stdio) {
        (Some(_), Some(_)) => {
            return Err(Error::from_reason(
                "Specify either `url` or `stdio`, not both",
            ));
        }
        (None, None) => {
            return Err(Error::from_reason(
                "Specify either `url` (Streamable HTTP) or `stdio` (command)",
            ));
        }
        (Some(url), None) => McpTarget::Http { url, headers },
        (None, Some(stdio_cmd)) => {
            let (command, args) = split_stdio_command(&stdio_cmd)?;
            McpTarget::Stdio { command, args }
        }
    };

    let manifest = match opts.manifest {
        Some(ref spec) => {
            let content = read_inline_or_file_async(spec, "MCP manifest").await?;
            let parsed = McpManifest::parse_str(&content)
                .map_err(|e| Error::from_reason(format!("Invalid MCP manifest: {e}")))?;
            Some(Arc::new(parsed))
        }
        None => None,
    };

    let check_cfg = build_check_config(&opts.common)?;
    let mcp_cfg = McpCheckConfig {
        target,
        manifest,
        safe: opts.safe.unwrap_or(true),
        strict: opts.strict.unwrap_or(false),
        timeout_ms: opts.timeout_ms.unwrap_or(5_000),
    };

    let raw_report = verify_check_mcp_server(&mcp_cfg).await;
    let report = apply_config_to_report(raw_report, &opts.common, &check_cfg);
    build_report_payload(report, None, &[], &opts.common, default_base_url.as_deref())
}

/// Audit a live LLM streaming SSE endpoint (`openai_chat`, `openai_responses`,
/// `anthropic`, or `gemini`).
///
/// Accepts a JSON-serialized options object and returns a JSON-serialized `CheckReport`.
#[napi]
pub async fn check_ai_endpoint(options_json: String) -> Result<String> {
    let opts: AiCheckOptionsDto = serde_json::from_str(&options_json)
        .map_err(|e| Error::from_reason(format!("Invalid AI check options JSON: {e}")))?;

    let protocol = parse_ai_protocol(&opts.protocol)?;
    let headers = match opts.headers {
        Some(h) => h.into_pairs()?,
        None => Vec::new(),
    };
    let body = opts.body.unwrap_or_else(|| default_ai_body(protocol));
    let tool_schemas = opts.tool_schemas.unwrap_or_default();
    let timeout = Duration::from_millis(opts.timeout_ms.unwrap_or(30_000).max(100));
    let check_cfg = build_check_config(&opts.common)?;

    let raw_report =
        check_ai_endpoint_with_timeout(&opts.url, protocol, &headers, body, &tool_schemas, timeout)
            .await;
    let report = apply_config_to_report(raw_report, &opts.common, &check_cfg);
    build_report_payload(report, None, &[], &opts.common, Some(opts.url.as_str()))
}

/// Run live differential refinement, contract validation, and optional concurrent
/// linearizability checks against a live target URL.
///
/// Accepts a JSON-serialized options object and returns a JSON-serialized `CheckReport`.
#[napi]
pub async fn check_against_live(options_json: String) -> Result<String> {
    let opts: AgainstCheckOptionsDto = serde_json::from_str(&options_json)
        .map_err(|e| Error::from_reason(format!("Invalid differential check options JSON: {e}")))?;

    let registry = MockRegistry::isolated();
    let collection_configs =
        load_dir_and_file(&registry, opts.dir.as_deref(), opts.file.as_deref()).await?;
    let openapi_tables = load_openapi_tables_async(opts.common.openapi.as_deref()).await?;

    let check_cfg = build_check_config(&opts.common)?;
    let defaults = DifferentialConfig::default();
    let mode = match opts.mode.as_deref() {
        Some(raw) => parse_diff_mode(raw)?,
        None => DiffMode::Safe,
    };

    let diff_cfg = DifferentialConfig {
        target_url: opts.target_url.clone(),
        mode,
        auth_a: opts.auth_a,
        auth_b: opts.auth_b,
        max_sequences: opts.max_sequences.unwrap_or(defaults.max_sequences),
        max_depth: opts.common.max_depth.unwrap_or(check_cfg.max_depth),
        shrink: opts.shrink.unwrap_or(defaults.shrink),
        seed: opts.seed.unwrap_or(defaults.seed),
        concurrency: opts.concurrency,
        timeout_ms: opts.timeout_ms.unwrap_or(defaults.timeout_ms),
    };

    let report = verify_check_against_live(&registry, &openapi_tables, &diff_cfg, &check_cfg)
        .await
        .with_findings(
            unloaded_findings(&registry, opts.dir.as_deref()).await,
            &check_cfg,
        );
    build_report_payload(
        report,
        Some(&registry),
        &collection_configs,
        &opts.common,
        Some(opts.target_url.as_str()),
    )
}

/// Check a running API against the state machines of a collection.
#[napi]
pub async fn check_conformance(options_json: String) -> Result<String> {
    let opts: ConformanceOptionsDto = serde_json::from_str(&options_json)
        .map_err(|e| Error::from_reason(format!("Invalid conformance options JSON: {e}")))?;
    let registry = MockRegistry::isolated();
    let collections =
        load_dir_and_file(&registry, opts.dir.as_deref(), opts.file.as_deref()).await?;
    let tables = load_openapi_tables_async(opts.common.openapi.as_deref()).await?;
    let config = build_check_config(&opts.common)?;
    let report = verify_check_conformance(
        &registry,
        &collections,
        &tables,
        &opts.to_options(),
        &config,
    )
    .await
    .with_findings(
        unloaded_findings(&registry, opts.dir.as_deref()).await,
        &config,
    );
    build_report_payload(
        report,
        Some(&registry),
        &collections,
        &opts.common,
        Some(opts.target_url.as_str()),
    )
}

/// Infer the state machine a running API implements.
#[napi]
pub async fn learn_machine(options_json: String) -> Result<String> {
    let opts: ConformanceOptionsDto = serde_json::from_str(&options_json)
        .map_err(|e| Error::from_reason(format!("Invalid learning options JSON: {e}")))?;
    let registry = MockRegistry::isolated();
    let collections =
        load_dir_and_file(&registry, opts.dir.as_deref(), opts.file.as_deref()).await?;
    let tables = load_openapi_tables_async(opts.common.openapi.as_deref()).await?;
    let learned = verify_learn_machine(&collections, &tables, &opts.to_options())
        .await
        .map_err(Error::from_reason)?;
    serde_json::to_string(&learned)
        .map_err(|e| Error::from_reason(format!("Failed to serialize the machine: {e}")))
}
