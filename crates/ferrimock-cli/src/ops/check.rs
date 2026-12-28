//! Clap-free formal verification operations backing `ferrimock check`.
//!
//! Plain data types with public fields so any host (the `ferrimock` binary,
//! integration tests, or an embedding CLI) can invoke static verification,
//! HAR trace runtime verification, live differential checking, Quint export,
//! MCP protocol auditing, and AI streaming checks without depending on `clap`.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use ferrimock::config::MockCollectionConfig;
use ferrimock::config::invariants::InvariantConfig;
use ferrimock::core::world::Binding;
use ferrimock::engine::{MockRegistry, WarningType};
use ferrimock::graphql::introspection::ParsedSchema;
use ferrimock::mcp::manifest::McpManifest;
use ferrimock::spec::infer::graphql::parse_sdl;
use ferrimock::spec::infer::openapi::{OperationTable, parse_openapi};
use ferrimock_verify::{
    AiStreamProtocol, CheckCategory, CheckConfig, CheckFinding, CheckOutcome, CheckReport,
    ConformanceOptions, DiagnosticSeverity, DiffMode, DifferentialConfig, FindingVerdict,
    LearnedMachine, McpCheckConfig, McpTarget, ReproFormat, TefsmModel, Verifier,
    check_against_live, check_ai_endpoint_with_timeout, check_conformance, check_har_trace,
    check_mcp_server, check_openapi_baseline_str, export_quint_model, export_repro, learn_machine,
    load_issue_findings,
};

const OPENAPI_SUFFIXES: [&str; 3] = [".openapi.yaml", ".openapi.yml", ".openapi.json"];
const MCP_SUFFIXES: [&str; 3] = [".mcp.json", ".mcp.yaml", ".mcp.yml"];

/// Output serialization format for a verification report.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OutputFormat {
    #[default]
    Text,
    Json,
    Sarif,
    Junit,
    /// GitHub Actions annotations, which a pull request shows at their line,
    /// and the text report after them.
    Github,
}

impl OutputFormat {
    /// Parse a format label (`text`, `json`, `sarif`, `junit`, `github`).
    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "text" => Ok(Self::Text),
            "json" => Ok(Self::Json),
            "sarif" => Ok(Self::Sarif),
            "junit" => Ok(Self::Junit),
            "github" => Ok(Self::Github),
            other => {
                bail!(
                    "Unsupported output format '{other}': expected text, json, sarif, junit, or github"
                )
            }
        }
    }

    /// Lowercase canonical format name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Json => "json",
            Self::Sarif => "sarif",
            Self::Junit => "junit",
            Self::Github => "github",
        }
    }
}

/// Where a Quint module goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExportQuintTarget {
    /// Print Quint module text to stdout.
    Stdout,
    /// Write Quint module text to the given file path.
    File(PathBuf),
}

/// Shared verification, filtering, output, and reproducer options.
#[derive(Debug, Clone)]
pub struct SharedCheckOptions {
    /// Report format (`text`, `json`, `sarif`, or `junit`).
    pub format: OutputFormat,
    /// Write rendered report to this file instead of stdout.
    pub output: Option<PathBuf>,
    /// Export counterexamples in the chosen reproducible format.
    pub export_repro: Option<ReproFormat>,
    /// Write exported reproducer to this file (prints cleanly to stdout when omitted).
    pub repro_out: Option<PathBuf>,
    /// Rule names or diagnostic codes to accept (suppress from failing exit code).
    pub accept: Vec<String>,
    /// Downgrade non-fatal warnings so CI can adopt verification gradually.
    pub lenient: bool,
    /// Fail on obligations that could not be decided.
    pub deny_unchecked: bool,
    /// Enabled verification categories; empty means [`CheckCategory::DEFAULT_STATIC`].
    pub rules: Vec<CheckCategory>,
    /// Maximum state-space exploration depth (default: `12`).
    pub max_depth: usize,
    /// Maximum automaton / state-space states (default: `16_384`).
    pub max_states: usize,
}

impl Default for SharedCheckOptions {
    fn default() -> Self {
        Self {
            format: OutputFormat::Text,
            output: None,
            export_repro: None,
            repro_out: None,
            accept: Vec::new(),
            lenient: false,
            deny_unchecked: false,
            rules: Vec::new(),
            max_depth: 12,
            max_states: 16_384,
        }
    }
}

impl SharedCheckOptions {
    /// Convert these options into a [`CheckConfig`].
    #[must_use]
    pub fn to_check_config(&self) -> CheckConfig {
        let mut cfg = CheckConfig::default()
            .with_lenient(self.lenient)
            .with_deny_unchecked(self.deny_unchecked)
            .with_max_states(self.max_states);
        cfg.max_depth = self.max_depth;
        if !self.rules.is_empty() {
            cfg = cfg.with_rules(self.rules.clone());
        }
        for rule in &self.accept {
            let trimmed = rule.trim();
            if !trimmed.is_empty() {
                cfg = accept_rule_with_aliases(cfg, trimmed);
            }
        }
        cfg
    }
}

/// Accept a rule name, diagnostic code, or friendly CLI/NAPI alias.
fn accept_rule_with_aliases(mut cfg: CheckConfig, raw: &str) -> CheckConfig {
    cfg = cfg.accept_rule(raw);
    match raw.to_ascii_lowercase().as_str() {
        "dead-mock" => {
            cfg = cfg.accept_rule("shadowed-mock").accept_rule("V002");
        }
        "shadowed-mock" => {
            cfg = cfg.accept_rule("V002");
        }
        "unsat-matcher" => {
            cfg = cfg.accept_rule("unsatisfiable-matcher").accept_rule("V001");
        }
        "unsatisfiable-matcher" => {
            cfg = cfg.accept_rule("V001");
        }
        "priority-tie" => {
            cfg = cfg
                .accept_rule("equal-priority-ambiguity")
                .accept_rule("V004");
        }
        "equal-priority-ambiguity" => {
            cfg = cfg.accept_rule("V004");
        }
        _ => {}
    }
    cfg
}

/// Options for default static verification, HAR traces, or live
/// differential refinement.
#[derive(Debug, Clone)]
pub struct CheckOptions {
    /// Single mock collection file or directory (defaults to configured mocks dir, `./mocks`, or `.`).
    pub path: Option<PathBuf>,
    /// Additional OpenAPI 3.0 / 3.1 spec files.
    pub openapi: Vec<PathBuf>,
    /// Earlier version of the single `openapi` document, to report breaking changes against.
    pub openapi_baseline: Option<PathBuf>,
    /// Additional MCP manifest JSON/YAML files.
    pub mcp_manifests: Vec<PathBuf>,
    /// Additional GraphQL SDL schema files.
    pub graphql: Vec<PathBuf>,
    /// Run offline trace runtime verification over this HAR file.
    pub trace: Option<PathBuf>,
    /// Run live differential verification against this base URL.
    pub against: Option<String>,
    /// Safety mode (`Safe` read-only by default, or `Sandbox`).
    pub mode: DiffMode,
    /// Optional concurrency level for active linearizability checks.
    pub concurrency: Option<usize>,
    /// Shrink failing counterexamples via `ddmin` (default: `true`).
    pub shrink: bool,
    /// Primary `Authorization` header value.
    pub auth_a: Option<String>,
    /// Secondary `Authorization` header value for cross-tenant BOLA checks.
    pub auth_b: Option<String>,
    /// Optional deterministic seed for differential fuzzing.
    pub seed: Option<u64>,
    /// Maximum stateful fuzz sequences in `Sandbox` mode (default: `16`).
    pub max_sequences: usize,
    /// Per-request timeout in milliseconds for live checks (default: `5_000`).
    pub timeout_ms: u64,
    /// Shared output, rule filter, and acceptance options.
    pub shared: SharedCheckOptions,
}

impl Default for CheckOptions {
    fn default() -> Self {
        let diff_defaults = DifferentialConfig::default();
        Self {
            path: None,
            openapi: Vec::new(),
            openapi_baseline: None,
            mcp_manifests: Vec::new(),
            graphql: Vec::new(),
            trace: None,
            against: None,
            mode: DiffMode::Safe,
            concurrency: None,
            shrink: diff_defaults.shrink,
            auth_a: None,
            auth_b: None,
            seed: None,
            max_sequences: diff_defaults.max_sequences,
            timeout_ms: diff_defaults.timeout_ms,
            shared: SharedCheckOptions::default(),
        }
    }
}

/// Options for `ferrimock check mcp`.
#[derive(Debug, Clone)]
pub struct CheckMcpOptions {
    /// Streamable HTTP MCP endpoint URL (mutually exclusive with `stdio`).
    pub url: Option<String>,
    /// Stdio MCP command line to spawn and audit (mutually exclusive with `url`).
    pub stdio: Option<String>,
    /// Optional expected MCP manifest file for differential contract checks (`MCP-09`).
    pub manifest: Option<PathBuf>,
    /// Only invoke tools that declare `readOnlyHint: true` or `destructiveHint: false` (default: `true`).
    pub safe: bool,
    /// Promote optional/advisory MCP checks to strict errors.
    pub strict: bool,
    /// Extra HTTP headers as `Name: Value` strings (HTTP mode).
    pub headers: Vec<String>,
    /// Per-request / per-probe timeout in milliseconds (default: `5_000`).
    pub timeout_ms: u64,
    /// Shared output and acceptance options.
    pub shared: SharedCheckOptions,
}

impl Default for CheckMcpOptions {
    fn default() -> Self {
        Self {
            url: None,
            stdio: None,
            manifest: None,
            safe: true,
            strict: false,
            headers: Vec::new(),
            timeout_ms: 5_000,
            shared: SharedCheckOptions::default(),
        }
    }
}

/// Options for `ferrimock check ai`.
#[derive(Debug, Clone)]
pub struct CheckAiOptions {
    /// Target streaming LLM HTTP endpoint URL.
    pub url: String,
    /// Streaming wire protocol to verify.
    pub protocol: AiStreamProtocol,
    /// Extra HTTP headers as `Name: Value` strings.
    pub headers: Vec<String>,
    /// Request JSON body string, or `@path` to load from a file (defaults to a minimal streaming body).
    pub body: Option<String>,
    /// Optional JSON file mapping tool names to JSON Schema objects for tool-call validation.
    pub tool_schema: Option<PathBuf>,
    /// Per-request timeout in milliseconds (default: `30_000`).
    pub timeout_ms: u64,
    /// Shared output and acceptance options.
    pub shared: SharedCheckOptions,
}

impl Default for CheckAiOptions {
    fn default() -> Self {
        Self {
            url: String::new(),
            protocol: AiStreamProtocol::OpenAiChat,
            headers: Vec::new(),
            body: None,
            tool_schema: None,
            timeout_ms: 30_000,
            shared: SharedCheckOptions::default(),
        }
    }
}

/// Parse a list of category names (each entry may itself be comma-separated).
pub fn parse_rules_csv(raw: &[String]) -> Result<Vec<CheckCategory>> {
    let mut out = Vec::new();
    for item in raw {
        for part in item.split(',') {
            let trimmed = part.trim().to_ascii_lowercase();
            if trimmed.is_empty() {
                continue;
            }
            match trimmed.as_str() {
                "all" => {
                    for cat in CheckCategory::DEFAULT_STATIC {
                        if !out.contains(&cat) {
                            out.push(cat);
                        }
                    }
                }
                "routing" => push_unique(&mut out, CheckCategory::Routing),
                "contract" => push_unique(&mut out, CheckCategory::Contract),
                "world" => push_unique(&mut out, CheckCategory::World),
                "machine" | "machines" => push_unique(&mut out, CheckCategory::Machine),
                "invariant" | "invariants" => push_unique(&mut out, CheckCategory::Invariant),
                "mcp" => push_unique(&mut out, CheckCategory::Mcp),
                "ai" => push_unique(&mut out, CheckCategory::Ai),
                "trace" => push_unique(&mut out, CheckCategory::Trace),
                "differential" | "diff" => push_unique(&mut out, CheckCategory::Differential),
                "linearizability" | "lin" => push_unique(&mut out, CheckCategory::Linearizability),
                "conformance" => push_unique(&mut out, CheckCategory::Conformance),
                other => {
                    bail!(
                        "Unknown rule category '{other}'. Expected one of: \
                         routing, contract, world, machine, invariant, mcp, ai, trace, differential, linearizability, conformance, all"
                    );
                }
            }
        }
    }
    Ok(out)
}

/// Parse a reproducer export format (`curl`, `vitest`, `rust`, `har`).
pub fn parse_repro_format(raw: &str) -> Result<ReproFormat> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "curl" => Ok(ReproFormat::Curl),
        "vitest" => Ok(ReproFormat::Vitest),
        "rust" => Ok(ReproFormat::Rust),
        "har" => Ok(ReproFormat::Har),
        other => bail!("Unsupported repro format '{other}': expected curl, vitest, rust, or har"),
    }
}

/// Parse an AI streaming protocol name (`openai_chat`, `openai_responses`, `anthropic`, `gemini`).
pub fn parse_ai_protocol(raw: &str) -> Result<AiStreamProtocol> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "openai_chat" | "openai-chat" => Ok(AiStreamProtocol::OpenAiChat),
        "openai_responses" | "openai-responses" => Ok(AiStreamProtocol::OpenAiResponses),
        "anthropic" => Ok(AiStreamProtocol::Anthropic),
        "gemini" => Ok(AiStreamProtocol::Gemini),
        other => bail!(
            "Unsupported AI protocol '{other}': expected openai_chat, openai_responses, anthropic, or gemini"
        ),
    }
}

/// Minimal default streaming request body for an AI wire protocol.
#[must_use]
pub fn default_ai_body(protocol: AiStreamProtocol) -> serde_json::Value {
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

/// Split a shell-like stdio command string into `(executable, args)`.
pub fn split_stdio_command(raw: &str) -> Result<(String, Vec<String>)> {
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
        bail!("Unterminated quote in --stdio command: {raw}");
    }
    if in_token {
        tokens.push(current);
    }

    let mut iter = tokens.into_iter();
    let Some(cmd) = iter.next() else {
        bail!("--stdio command cannot be empty");
    };
    Ok((cmd, iter.collect()))
}

/// Run static verification, HAR traces, or live differential
/// refinement.
#[allow(clippy::large_futures)]
pub async fn run_check(opts: &CheckOptions) -> Result<CheckReport> {
    if opts.trace.is_some() && opts.against.is_some() {
        bail!("a recording and a live server cannot be checked in one run");
    }

    let allow_missing_default = opts.trace.is_some() || opts.against.is_some();
    let (registry, collections) =
        load_registry_and_collections(opts.path.as_deref(), allow_missing_default).await?;

    let openapi_tables = load_openapi_files(&opts.openapi).await?;
    let mcp_manifests = load_mcp_manifest_files(&opts.mcp_manifests).await?;
    let graphql_schemas = load_graphql_files(&opts.graphql).await?;
    let check_cfg = opts.shared.to_check_config();

    if opts.trace.is_some() || opts.against.is_some() {
        for (path, manifest) in opts.mcp_manifests.iter().zip(mcp_manifests.iter()) {
            let inference = ferrimock::spec::infer::mcp::to_entity_graph(manifest);
            let _ = registry.world().add_schema(
                path,
                Binding::Mcp(Arc::clone(manifest)),
                &inference.graph,
            );
        }
        for (path, schema) in opts.graphql.iter().zip(graphql_schemas.iter()) {
            let graph = ferrimock::spec::infer::graphql::to_entity_graph(schema);
            let _ = registry
                .world()
                .add_schema(path, Binding::GraphQL(Arc::clone(schema)), &graph);
        }
    }

    if let Some(ref har_path) = opts.trace {
        let har_json = tokio::fs::read_to_string(har_path)
            .await
            .with_context(|| format!("Failed to read HAR trace file '{}'", har_path.display()))?;
        let invariants = merge_invariants(&collections, &registry);
        return Ok(check_har_trace(
            &har_json,
            &registry,
            &openapi_tables,
            &invariants,
            &check_cfg,
        )
        .with_findings(load_issue_findings(&registry), &check_cfg));
    }

    if let Some(ref target_url) = opts.against {
        let defaults = DifferentialConfig::default();
        let diff_cfg = DifferentialConfig {
            target_url: target_url.clone(),
            mode: opts.mode,
            auth_a: opts.auth_a.clone(),
            auth_b: opts.auth_b.clone(),
            max_sequences: opts.max_sequences,
            max_depth: opts.shared.max_depth,
            shrink: opts.shrink,
            seed: opts.seed.unwrap_or(defaults.seed),
            concurrency: opts.concurrency,
            timeout_ms: opts.timeout_ms,
        };
        return Ok(
            check_against_live(&registry, &openapi_tables, &diff_cfg, &check_cfg)
                .await
                .with_findings(load_issue_findings(&registry), &check_cfg),
        );
    }

    let baseline = match &opts.openapi_baseline {
        Some(baseline) => Some(compare_with_baseline(baseline, &opts.openapi, &check_cfg).await?),
        None => None,
    };

    let mut verifier = Verifier::new(&registry).with_config(check_cfg.clone());
    for table in openapi_tables {
        verifier = verifier.with_openapi(table);
    }
    for manifest in mcp_manifests {
        verifier = verifier.with_mcp_manifest(manifest);
    }
    for schema in graphql_schemas {
        verifier = verifier.with_graphql_sdl(schema);
    }
    for collection in collections {
        verifier = verifier.with_collection_config(collection);
    }

    let report = verifier.run();
    Ok(match baseline {
        Some(outcome) => report.merged(outcome, &check_cfg),
        None => report,
    })
}

async fn compare_with_baseline(
    baseline: &Path,
    current: &[PathBuf],
    config: &CheckConfig,
) -> Result<CheckOutcome> {
    let [current] = current else {
        bail!("a baseline compares with exactly one OpenAPI document");
    };
    let read = async |path: &Path| {
        tokio::fs::read_to_string(path)
            .await
            .with_context(|| format!("Failed to read OpenAPI spec '{}'", path.display()))
    };
    let compared =
        check_openapi_baseline_str(&read(baseline).await?, &read(current).await?, config)
            .map_err(|e| anyhow::anyhow!("Failed to compare with '{}': {e}", baseline.display()))?;
    Ok(CheckOutcome {
        findings: compared.findings,
        proofs: compared.proofs,
        sampled_ok_count: compared.sampled_ok_count,
        ..CheckOutcome::default()
    })
}

/// Changes from one OpenAPI document to the next that break clients.
pub async fn run_check_spec(
    old: &Path,
    new: &Path,
    shared: &SharedCheckOptions,
) -> Result<CheckReport> {
    let config = shared.to_check_config();
    let outcome = compare_with_baseline(old, &[new.to_path_buf()], &config).await?;
    Ok(CheckReport::from_outcome(outcome, &config))
}

/// What is wrong with the mock files at `path` before their meaning is looked
/// at. [`E002`](FILE_NOT_READ) stands for a file that cannot be read, which
/// leaves nothing to reason about.
///
/// Unlike loading them, this goes through every file and says where in it the
/// problem is.
pub async fn file_findings(path: &Path) -> Vec<CheckFinding> {
    let is_document =
        |p: &Path| is_openapi_document(p) || is_mcp_document(p) || is_graphql_document(p);
    let validator = ferrimock::engine::MockValidator::new();
    let results = if path.is_dir() {
        validator.validate_directory(path).await
    } else if is_document(path) {
        Vec::new()
    } else {
        vec![validator.validate_file(path).await]
    };
    let mut findings = Vec::new();
    for result in &results {
        let described = |f: &Path| is_document(f) || crate::commands::described_api(f).is_some();
        let Some(file) = result.file_path.as_deref().filter(|f| !described(f)) else {
            continue;
        };
        let place = |line: Option<usize>| match line {
            Some(line) => format!("{}:{line}", file.display()),
            None => file.display().to_string(),
        };
        let subject = |id: &Option<lean_string::LeanString>| {
            id.as_ref()
                .map_or_else(|| file.display().to_string(), ToString::to_string)
        };
        findings.extend(result.errors.iter().map(|error| CheckFinding {
            code: FILE_NOT_READ.to_string(),
            rule: "input-not-loaded".to_string(),
            category: CheckCategory::Contract,
            severity: DiagnosticSeverity::Error,
            verdict: FindingVerdict::Unchecked,
            subject: subject(&error.mock_id),
            message: error.message.clone(),
            location: Some(place(error.line_number)),
            fix_hint: error.suggestion.clone(),
            counterexample: None,
        }));
        findings.extend(result.warnings.iter().filter_map(|warning| {
            let (code, rule) = match warning.warning_type {
                WarningType::DuplicateId => ("V005", "duplicate-id"),
                WarningType::EmptyScript | WarningType::EmptyRequestTransform => {
                    ("V006", "empty-mock")
                }
                // Overlaps are decided exactly by the routing checks, and
                // disabling a mock is a choice.
                WarningType::OverlappingPatterns | WarningType::DisabledMock => return None,
            };
            Some(CheckFinding {
                code: code.to_string(),
                rule: rule.to_string(),
                category: CheckCategory::Routing,
                severity: DiagnosticSeverity::Warning,
                verdict: FindingVerdict::Violated,
                subject: subject(&warning.mock_id),
                message: warning.message.clone(),
                location: Some(place(warning.line_number)),
                fix_hint: warning.suggestion.clone(),
                counterexample: None,
            })
        }));
        if result.errors.is_empty() {
            findings.extend(misspelled(file));
        }
    }
    findings
}

/// Keys of a mock file that mean nothing, which loading it passes over.
fn misspelled(file: &Path) -> Vec<CheckFinding> {
    let extension = file.extension().and_then(|e| e.to_str());
    let Ok(text) = std::fs::read_to_string(file) else {
        return Vec::new();
    };
    let parsed: Option<serde_json::Value> = match extension {
        Some("yaml" | "yml") => ferrimock::yaml::from_str(&text).ok(),
        Some("json") => serde_json::from_str(&text).ok(),
        _ => None,
    };
    let Some(parsed) = parsed else {
        return Vec::new();
    };
    ferrimock::config::schema::unknown_keys(&parsed)
        .into_iter()
        .map(|unknown| {
            let place = if unknown.path.is_empty() {
                "a mock file".to_string()
            } else {
                format!("`{}`", unknown.path)
            };
            CheckFinding {
                code: "V007".to_string(),
                rule: "unknown-key".to_string(),
                category: CheckCategory::Routing,
                severity: DiagnosticSeverity::Error,
                verdict: FindingVerdict::Violated,
                subject: unknown
                    .mock_id
                    .clone()
                    .unwrap_or_else(|| file.display().to_string()),
                message: format!("`{}` is no key of {place}, so it does nothing", unknown.key),
                location: Some(match line_of(&text, &unknown) {
                    Some(line) => format!("{}:{line}", file.display()),
                    None => file.display().to_string(),
                }),
                fix_hint: unknown
                    .meant
                    .map(|meant| format!("Did you mean `{meant}`?")),
                counterexample: None,
            }
        })
        .collect()
}

/// Line of an unknown key: the first one that has it, from its mock on.
fn line_of(text: &str, unknown: &ferrimock::config::schema::UnknownKey) -> Option<usize> {
    let has = |line: &str, word: &str| {
        line.split(|c: char| !(c.is_alphanumeric() || "_-.".contains(c)))
            .any(|part| part == word)
    };
    let start = unknown.mock_id.as_ref().map_or(0, |id| {
        text.lines()
            .position(|line| has(line, "id") && has(line, id))
            .unwrap_or(0)
    });
    text.lines()
        .enumerate()
        .skip(start)
        .find(|(_, line)| has(line, &unknown.key))
        .map(|(i, _)| i + 1)
}

/// Code of a file that cannot be read.
pub const FILE_NOT_READ: &str = "E002";

/// Export declared state machines and invariants from `path` as a Quint module.
#[allow(clippy::large_futures)]
pub async fn export_quint(path: Option<&Path>) -> Result<String> {
    let (registry, collections) = load_registry_and_collections(path, false).await?;
    let model = TefsmModel::from_registry(&registry, &collections);
    Ok(export_quint_model(&model))
}

/// Audit a live Streamable HTTP or stdio MCP server (`MCP-01..09`).
pub async fn run_check_mcp(opts: &CheckMcpOptions) -> Result<CheckReport> {
    let target = match (&opts.url, &opts.stdio) {
        (Some(_), Some(_)) => {
            bail!("Specify either a Streamable HTTP URL or --stdio <COMMAND>, not both");
        }
        (None, None) => {
            bail!("Specify either a Streamable HTTP <URL> or --stdio <COMMAND>");
        }
        (Some(url), None) => {
            let headers = parse_headers(&opts.headers)?;
            McpTarget::Http {
                url: url.clone(),
                headers,
            }
        }
        (None, Some(stdio_cmd)) => {
            let (command, args) = split_stdio_command(stdio_cmd)?;
            McpTarget::Stdio { command, args }
        }
    };

    let manifest = match &opts.manifest {
        Some(path) => {
            let src = tokio::fs::read_to_string(path)
                .await
                .with_context(|| format!("Failed to read MCP manifest '{}'", path.display()))?;
            let parsed = McpManifest::parse_str(&src).map_err(|e| {
                anyhow::anyhow!("Failed to parse MCP manifest '{}': {e}", path.display())
            })?;
            Some(Arc::new(parsed))
        }
        None => None,
    };

    let cfg = McpCheckConfig {
        target,
        manifest,
        safe: opts.safe,
        strict: opts.strict,
        timeout_ms: opts.timeout_ms,
    };

    let raw_report = check_mcp_server(&cfg).await;
    Ok(apply_shared_config(raw_report, &opts.shared))
}

/// Audit a live LLM streaming SSE endpoint (`openai_chat`, `openai_responses`,
/// `anthropic`, or `gemini`).
pub async fn run_check_ai(opts: &CheckAiOptions) -> Result<CheckReport> {
    let headers = parse_headers(&opts.headers)?;
    let body = match &opts.body {
        Some(raw) => load_json_arg(raw).await?,
        None => default_ai_body(opts.protocol),
    };

    let mut tool_schemas = std::collections::HashMap::default();
    if let Some(ref schema_path) = opts.tool_schema {
        let src = tokio::fs::read_to_string(schema_path)
            .await
            .with_context(|| {
                format!(
                    "Failed to read tool schema file '{}'",
                    schema_path.display()
                )
            })?;
        let parsed: serde_json::Value = serde_json::from_str(&src).with_context(|| {
            format!(
                "Failed to parse tool schema file '{}' as JSON",
                schema_path.display()
            )
        })?;
        let Some(obj) = parsed.as_object() else {
            bail!(
                "Tool schema file '{}' must contain a JSON object mapping tool names to schemas",
                schema_path.display()
            );
        };
        for (name, schema) in obj {
            tool_schemas.insert(name.clone(), schema.clone());
        }
    }

    let timeout = Duration::from_millis(opts.timeout_ms.max(100));
    let raw_report = check_ai_endpoint_with_timeout(
        &opts.url,
        opts.protocol,
        &headers,
        body,
        &tool_schemas,
        timeout,
    )
    .await;
    Ok(apply_shared_config(raw_report, &opts.shared))
}

/// Options for `ferrimock check conform` and `check learn`.
#[derive(Debug, Clone, Default)]
pub struct CheckConformanceOptions {
    /// Collection file or directory. Learning can do without one.
    pub path: Option<PathBuf>,
    pub openapi: Vec<PathBuf>,
    pub run: ConformanceOptions,
    pub shared: SharedCheckOptions,
}

/// Check a running API against the machines of a collection.
#[allow(clippy::large_futures)]
pub async fn run_check_conformance(opts: &CheckConformanceOptions) -> Result<CheckReport> {
    let (registry, collections) =
        load_registry_and_collections(opts.path.as_deref(), false).await?;
    let tables = load_openapi_files(&opts.openapi).await?;
    let config = opts.shared.to_check_config();
    let report = check_conformance(&registry, &collections, &tables, &opts.run, &config).await;
    Ok(report.with_findings(load_issue_findings(&registry), &config))
}

/// Infer a machine from a running API.
#[allow(clippy::large_futures)]
pub async fn run_learn(opts: &CheckConformanceOptions) -> Result<LearnedMachine> {
    let collections = match &opts.path {
        Some(path) => load_registry_and_collections(Some(path), false).await?.1,
        None => Vec::new(),
    };
    let tables = load_openapi_files(&opts.openapi).await?;
    learn_machine(&collections, &tables, &opts.run)
        .await
        .map_err(|why| anyhow::anyhow!("{why}"))
}

/// Render a [`CheckReport`] in the requested [`OutputFormat`].
pub fn render_report(report: &CheckReport, format: OutputFormat) -> Result<String> {
    match format {
        OutputFormat::Text => Ok(report.render_text()),
        OutputFormat::Json => report
            .to_json()
            .context("Failed to serialize verification report as JSON"),
        OutputFormat::Sarif => report
            .to_sarif_json()
            .context("Failed to serialize verification report as SARIF 2.1.0"),
        OutputFormat::Junit => Ok(report.to_junit_xml()),
        OutputFormat::Github => Ok(github_annotations(report)),
    }
}

/// `::error file=mocks/a.yaml,line=7::...` for every error and warning.
fn github_annotations(report: &CheckReport) -> String {
    use std::fmt::Write as _;

    let escape = |text: &str| {
        text.replace('%', "%25")
            .replace('\r', "%0D")
            .replace('\n', "%0A")
    };
    let property = |text: &str| escape(text).replace(':', "%3A").replace(',', "%2C");
    // GitHub shows ten of each kind, so the errors go first.
    let mut out = String::new();
    for (severity, command) in [
        (DiagnosticSeverity::Error, "error"),
        (DiagnosticSeverity::Warning, "warning"),
    ] {
        for found in report.findings.iter().filter(|f| f.severity == severity) {
            let place = found
                .location
                .as_deref()
                .and_then(|at| place_in_repository(at, &found.subject));
            let at = place.map_or_else(String::new, |(file, line)| {
                format!("file={},line={line},", property(&file))
            });
            let mut text = format!("{}: {}", found.subject, found.message);
            if let Some(hint) = &found.fix_hint {
                let _ = write!(text, "\n{hint}");
            }
            let title = property(&format!("{} {}", found.code, found.rule));
            let _ = writeln!(out, "::{command} {at}title={title}::{}", escape(&text));
        }
    }
    // A line of the report must not be taken for another command.
    let _ = write!(out, "{}", report.render_text().replace("\n::", "\n ::"));
    out
}

/// The file and line of a finding: what its location says, or else where the
/// mock it is about begins.
fn place_in_repository(location: &str, subject: &str) -> Option<(String, usize)> {
    let numbered = location
        .rsplit_once(':')
        .and_then(|(file, line)| Some((file, line.parse::<usize>().ok()?)));
    let (file, line) = match numbered {
        Some((file, line)) => (file, Some(line)),
        None => (location, None),
    };
    let text = std::fs::read_to_string(file).ok()?;
    let id = subject.split([' ', ':', '#']).next().unwrap_or(subject);
    let line = line.unwrap_or_else(|| {
        text.lines()
            .position(|line| {
                line.split_once("id:").is_some_and(|(_, rest)| {
                    rest.trim_start_matches([' ', '"', '\'']).starts_with(id)
                })
            })
            .map_or(1, |at| at + 1)
    });
    let here = std::env::current_dir().ok();
    let file = here
        .and_then(|here| {
            Path::new(file)
                .strip_prefix(here)
                .ok()
                .map(Path::to_path_buf)
        })
        .unwrap_or_else(|| PathBuf::from(file));
    let file = file.to_string_lossy().replace('\\', "/");
    Some((file.trim_start_matches("./").to_string(), line))
}

/// Write the rendered verification report and optional exported reproducer to
/// their configured destinations (file or stdout/stderr).
pub async fn write_report_and_repro(
    report: &CheckReport,
    shared: &SharedCheckOptions,
    base_url: Option<&str>,
) -> Result<()> {
    let rendered_report = render_report(report, shared.format)?;
    let rendered_repro = shared
        .export_repro
        .map(|fmt| export_repro(report, fmt, base_url));

    let repro_to_stdout = rendered_repro.is_some() && shared.repro_out.is_none();

    if let Some(ref out_path) = shared.output {
        write_text_file(out_path, &rendered_report).await?;
    } else if repro_to_stdout {
        // Keep stdout clean for the runnable reproducer; send report summary to stderr.
        eprint!("{rendered_report}");
        if !rendered_report.ends_with('\n') {
            eprintln!();
        }
    } else {
        print!("{rendered_report}");
        if !rendered_report.ends_with('\n') {
            println!();
        }
    }

    if let Some(repro_text) = rendered_repro {
        if let Some(ref repro_path) = shared.repro_out {
            write_text_file(repro_path, &repro_text).await?;
        } else {
            print!("{repro_text}");
            if !repro_text.ends_with('\n') {
                println!();
            }
        }
    }

    Ok(())
}

/// Write Quint export output to file or stdout.
pub async fn write_quint_output(quint: &str, target: &ExportQuintTarget) -> Result<()> {
    match target {
        ExportQuintTarget::Stdout => {
            print!("{quint}");
            if !quint.ends_with('\n') {
                println!();
            }
            Ok(())
        }
        ExportQuintTarget::File(path) => write_text_file(path, quint).await,
    }
}

// ============================================================================
// Internal Loading & Parsing Helpers
// ============================================================================

fn apply_shared_config(report: CheckReport, shared: &SharedCheckOptions) -> CheckReport {
    let cfg = shared.to_check_config();
    let filter_by_rules = !shared.rules.is_empty() && shared.rules != CheckCategory::DEFAULT_STATIC;
    report.reconfigured(&cfg, filter_by_rules)
}

fn merge_invariants(
    collections: &[MockCollectionConfig],
    registry: &MockRegistry,
) -> Vec<InvariantConfig> {
    let mut merged = Vec::new();
    let mut seen = HashSet::new();
    for col in collections {
        for inv in &col.invariants {
            if seen.insert(inv.id.to_string()) {
                merged.push(inv.clone());
            }
        }
    }
    for inv in registry.invariants() {
        if seen.insert(inv.id.to_string()) {
            merged.push(inv);
        }
    }
    merged
}

fn push_unique(vec: &mut Vec<CheckCategory>, cat: CheckCategory) {
    if !vec.contains(&cat) {
        vec.push(cat);
    }
}

#[allow(clippy::large_futures)]
async fn load_registry_and_collections(
    explicit_path: Option<&Path>,
    allow_missing_default: bool,
) -> Result<(MockRegistry, Vec<MockCollectionConfig>)> {
    let registry = MockRegistry::isolated();
    let mut collections = Vec::new();

    let target_path = if let Some(p) = explicit_path {
        if !p.exists() {
            bail!("Path does not exist: {}", p.display());
        }
        p.to_path_buf()
    } else {
        let candidate = PathBuf::from(crate::config::mocks_dir());
        if !candidate.exists() {
            if allow_missing_default {
                return Ok((registry, collections));
            }
            bail!("Default mocks path does not exist: {}", candidate.display());
        }
        candidate
    };

    if let Some(collection) = crate::commands::described_api(&target_path) {
        collections.push(collection.clone());
        registry
            .load_collection(collection, &target_path)
            .await
            .map_err(|e| anyhow::anyhow!("Failed to load '{}': {e}", target_path.display()))?;
    } else if target_path.is_file() {
        if is_openapi_document(&target_path)
            || is_mcp_document(&target_path)
            || is_graphql_document(&target_path)
        {
            registry.load_schema_file(&target_path).await.map_err(|e| {
                anyhow::anyhow!("Failed to load schema '{}': {e}", target_path.display())
            })?;
        } else if ferrimock::config::is_script_path(&target_path) {
            registry
                .load_collection_file(&target_path)
                .await
                .map_err(|e| anyhow::anyhow!("Failed to load '{}': {e}", target_path.display()))?;
        } else {
            let collection = MockCollectionConfig::from_file(&target_path)
                .await
                .map_err(|e| {
                    anyhow::anyhow!("Failed to parse mock file '{}': {e}", target_path.display())
                })?;
            if collection.enabled {
                collections.push(collection.clone());
                registry
                    .load_collection(collection, &target_path)
                    .await
                    .map_err(|e| {
                        anyhow::anyhow!("Failed to load mock file '{}': {e}", target_path.display())
                    })?;
            }
        }
    } else if target_path.is_dir() {
        registry
            .load_from_directory(&target_path)
            .await
            .map_err(|e| {
                anyhow::anyhow!(
                    "Failed to load mocks from directory '{}': {e}",
                    target_path.display()
                )
            })?;
        collections = collect_dir_collection_configs(&target_path).await?;
    } else {
        bail!(
            "Path is neither a file nor a directory: {}",
            target_path.display()
        );
    }

    Ok((registry, collections))
}

async fn collect_dir_collection_configs(dir: &Path) -> Result<Vec<MockCollectionConfig>> {
    let mut entries = tokio::fs::read_dir(dir)
        .await
        .with_context(|| format!("Failed to read directory '{}'", dir.display()))?;
    let mut files = Vec::new();
    while let Some(entry) = entries
        .next_entry()
        .await
        .with_context(|| format!("Failed to read entry in directory '{}'", dir.display()))?
    {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        if is_openapi_document(&path)
            || is_mcp_document(&path)
            || ferrimock::config::is_records_path(&path)
        {
            continue;
        }
        if matches!(
            path.extension().and_then(|s| s.to_str()),
            Some("json" | "yaml" | "yml")
        ) {
            files.push(path);
        }
    }
    files.sort();

    let mut collections = Vec::with_capacity(files.len());
    for file in files {
        match MockCollectionConfig::from_file(&file).await {
            Ok(col) if col.enabled => collections.push(col),
            Ok(_) => {}
            Err(e) => {
                tracing::debug!(file = %file.display(), error = %e, "skipping non-collection YAML/JSON file");
            }
        }
    }
    Ok(collections)
}

async fn load_openapi_files(paths: &[PathBuf]) -> Result<Vec<Arc<OperationTable>>> {
    let mut tables = Vec::with_capacity(paths.len());
    for path in paths {
        let src = tokio::fs::read_to_string(path)
            .await
            .with_context(|| format!("Failed to read OpenAPI spec '{}'", path.display()))?;
        let (table, _) = parse_openapi(&src).map_err(|e| {
            anyhow::anyhow!("Failed to parse OpenAPI spec '{}': {e}", path.display())
        })?;
        tables.push(Arc::new(table));
    }
    Ok(tables)
}

async fn load_mcp_manifest_files(paths: &[PathBuf]) -> Result<Vec<Arc<McpManifest>>> {
    let mut manifests = Vec::with_capacity(paths.len());
    for path in paths {
        let src = tokio::fs::read_to_string(path)
            .await
            .with_context(|| format!("Failed to read MCP manifest '{}'", path.display()))?;
        let manifest = McpManifest::parse_str(&src).map_err(|e| {
            anyhow::anyhow!("Failed to parse MCP manifest '{}': {e}", path.display())
        })?;
        manifests.push(Arc::new(manifest));
    }
    Ok(manifests)
}

async fn load_graphql_files(paths: &[PathBuf]) -> Result<Vec<Arc<ParsedSchema>>> {
    let mut schemas = Vec::with_capacity(paths.len());
    for path in paths {
        let src = tokio::fs::read_to_string(path)
            .await
            .with_context(|| format!("Failed to read GraphQL schema '{}'", path.display()))?;
        let parsed = parse_sdl(&src).map_err(|e| {
            anyhow::anyhow!("Failed to parse GraphQL schema '{}': {e}", path.display())
        })?;
        schemas.push(Arc::new(parsed));
    }
    Ok(schemas)
}

fn parse_headers(raw: &[String]) -> Result<Vec<(String, String)>> {
    let mut out = Vec::with_capacity(raw.len());
    for entry in raw {
        let Some((k, v)) = entry.split_once(':') else {
            bail!("Invalid header '{entry}': expected 'Name: Value'");
        };
        let key = k.trim();
        if key.is_empty() {
            bail!("Invalid header '{entry}': header name cannot be empty");
        }
        out.push((key.to_string(), v.trim().to_string()));
    }
    Ok(out)
}

async fn load_json_arg(raw: &str) -> Result<serde_json::Value> {
    let text = if let Some(file_path) = raw.strip_prefix('@') {
        tokio::fs::read_to_string(file_path)
            .await
            .with_context(|| format!("Failed to read JSON body file '{file_path}'"))?
    } else {
        raw.to_string()
    };
    serde_json::from_str(&text).context("Failed to parse --body as valid JSON")
}

async fn write_text_file(path: &Path, content: &str) -> Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        tokio::fs::create_dir_all(parent)
            .await
            .with_context(|| format!("Failed to create directory '{}'", parent.display()))?;
    }
    tokio::fs::write(path, content.as_bytes())
        .await
        .with_context(|| format!("Failed to write file '{}'", path.display()))?;
    Ok(())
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
        path.extension().and_then(|ext| ext.to_str()),
        Some("graphql" | "gql")
    )
}
