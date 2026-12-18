//! `ferrimock check` — formal verification, trace runtime verification,
//! live differential testing, Quint export, MCP auditing, and AI SSE checking.

use std::path::PathBuf;

use anyhow::{Result, bail};
use clap::{ArgAction, Args, Subcommand, ValueEnum, ValueHint};
use ferrimock_verify::{AiStreamProtocol, DiffMode, ReproFormat};

use crate::ops::check::{
    CheckAiOptions, CheckMcpOptions, CheckOptions, ExportQuintTarget, OutputFormat,
    SharedCheckOptions, export_quint, parse_rules_csv, run_check, run_check_ai, run_check_mcp,
    write_quint_output, write_report_and_repro,
};

/// Report output format for `ferrimock check`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, ValueEnum)]
pub enum CheckFormatArg {
    #[default]
    Text,
    Json,
    Sarif,
    Junit,
}

impl From<CheckFormatArg> for OutputFormat {
    fn from(value: CheckFormatArg) -> Self {
        match value {
            CheckFormatArg::Text => Self::Text,
            CheckFormatArg::Json => Self::Json,
            CheckFormatArg::Sarif => Self::Sarif,
            CheckFormatArg::Junit => Self::Junit,
        }
    }
}

/// Reproducible counterexample export format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ReproFormatArg {
    Curl,
    Vitest,
    Rust,
    Har,
}

impl From<ReproFormatArg> for ReproFormat {
    fn from(value: ReproFormatArg) -> Self {
        match value {
            ReproFormatArg::Curl => Self::Curl,
            ReproFormatArg::Vitest => Self::Vitest,
            ReproFormatArg::Rust => Self::Rust,
            ReproFormatArg::Har => Self::Har,
        }
    }
}

/// Operational safety mode for `--against <URL>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum DiffModeArg {
    Safe,
    Sandbox,
}

impl From<DiffModeArg> for DiffMode {
    fn from(value: DiffModeArg) -> Self {
        match value {
            DiffModeArg::Safe => Self::Safe,
            DiffModeArg::Sandbox => Self::Sandbox,
        }
    }
}

/// LLM streaming SSE wire protocol for `ferrimock check ai`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum AiProtocolArg {
    #[value(name = "openai_chat", alias = "openai-chat")]
    OpenAiChat,
    #[value(name = "openai_responses", alias = "openai-responses")]
    OpenAiResponses,
    #[value(name = "anthropic")]
    Anthropic,
    #[value(name = "gemini")]
    Gemini,
}

impl From<AiProtocolArg> for AiStreamProtocol {
    fn from(value: AiProtocolArg) -> Self {
        match value {
            AiProtocolArg::OpenAiChat => Self::OpenAiChat,
            AiProtocolArg::OpenAiResponses => Self::OpenAiResponses,
            AiProtocolArg::Anthropic => Self::Anthropic,
            AiProtocolArg::Gemini => Self::Gemini,
        }
    }
}

/// Shared output, filtering, and CI flags available on `check` and its subcommands.
#[derive(Args, Debug, Clone)]
pub struct CheckSharedArgs {
    /// Output format: text, json, sarif (SARIF 2.1.0), or junit (JUnit XML)
    #[arg(
        long,
        global = true,
        value_enum,
        value_name = "FORMAT",
        default_value_t = CheckFormatArg::Text
    )]
    pub format: CheckFormatArg,

    /// Write the rendered verification report to FILE instead of stdout
    #[arg(
        short = 'o',
        long,
        global = true,
        value_name = "FILE",
        value_hint = ValueHint::FilePath
    )]
    pub output: Option<PathBuf>,

    /// Export counterexamples as runnable reproducers: curl, vitest, rust, or har
    #[arg(
        long = "export-repro",
        global = true,
        value_enum,
        value_name = "FORMAT"
    )]
    pub export_repro: Option<ReproFormatArg>,

    /// Write exported reproducers to FILE (prints to stdout when omitted)
    #[arg(
        long = "repro-out",
        global = true,
        value_name = "FILE",
        value_hint = ValueHint::FilePath
    )]
    pub repro_out: Option<PathBuf>,

    /// Accept (suppress failure for) a rule name or diagnostic code (repeatable)
    #[arg(
        long = "accept",
        global = true,
        value_name = "RULE",
        action = ArgAction::Append
    )]
    pub accept: Vec<String>,

    /// Downgrade non-fatal warnings so CI can adopt verification gradually
    #[arg(long, global = true)]
    pub lenient: bool,

    /// Comma-separated rule categories to run (routing,contract,world,machine,invariant,mcp,ai,trace,differential,linearizability,all)
    #[arg(
        long = "rules",
        global = true,
        value_name = "CSV",
        value_delimiter = ','
    )]
    pub rules: Vec<String>,

    /// Maximum exploration depth for bounded state-machine verification
    #[arg(
        long = "max-depth",
        global = true,
        value_name = "N",
        default_value_t = 12
    )]
    pub max_depth: usize,

    /// Maximum automaton / state-space state budget
    #[arg(
        long = "max-states",
        global = true,
        value_name = "N",
        default_value_t = 16_384
    )]
    pub max_states: usize,
}

impl CheckSharedArgs {
    fn to_ops(&self) -> Result<SharedCheckOptions> {
        let rules = parse_rules_csv(&self.rules)?;
        Ok(SharedCheckOptions {
            format: self.format.into(),
            output: self.output.clone(),
            export_repro: self.export_repro.map(Into::into),
            repro_out: self.repro_out.clone(),
            accept: self.accept.clone(),
            lenient: self.lenient,
            rules,
            max_depth: self.max_depth,
            max_states: self.max_states,
        })
    }
}

/// Formally verify mock collections, state machines, invariants, traces, live APIs, MCP servers, and AI streams
///
/// Examples:
///   ferrimock check ./mocks
///   ferrimock check mocks/orders.yaml --openapi api.openapi.yaml --format sarif -o report.sarif
///   ferrimock check mocks/orders.yaml --export-quint order.qnt
///   ferrimock check ./mocks --trace session.har
///   ferrimock check ./mocks --against http://127.0.0.1:8080 --safe
///   ferrimock check mcp http://127.0.0.1:3006/mcp --strict
///   ferrimock check ai http://127.0.0.1:3006/v1/chat/completions --protocol openai_chat
#[derive(Args, Debug, Clone)]
#[command(verbatim_doc_comment)]
pub struct CheckCommand {
    /// Specialized live protocol verification subcommands (`mcp`, `ai`)
    #[command(subcommand)]
    pub action: Option<CheckSubcommand>,

    /// Mock YAML/JSON file or directory to verify (defaults to configured mocks dir, ./mocks, or .)
    #[arg(value_name = "PATH", value_hint = ValueHint::AnyPath)]
    pub path: Option<PathBuf>,

    /// Attach an OpenAPI 3.0 / 3.1 spec file for contract & completeness checks (repeatable)
    #[arg(
        long = "openapi",
        value_name = "FILE",
        action = ArgAction::Append,
        value_hint = ValueHint::FilePath
    )]
    pub openapi: Vec<PathBuf>,

    /// Attach an MCP manifest JSON/YAML file for completeness & security checks (repeatable)
    #[arg(
        long = "mcp-manifest",
        value_name = "FILE",
        action = ArgAction::Append,
        value_hint = ValueHint::FilePath
    )]
    pub mcp_manifests: Vec<PathBuf>,

    /// Attach a GraphQL SDL schema file for surface completeness checks (repeatable)
    #[arg(
        long = "graphql",
        value_name = "FILE",
        action = ArgAction::Append,
        value_hint = ValueHint::FilePath
    )]
    pub graphql: Vec<PathBuf>,

    /// Run offline runtime verification over a recorded HAR 1.2/1.3 trace file
    #[arg(
        long = "trace",
        value_name = "HAR_FILE",
        conflicts_with = "against",
        value_hint = ValueHint::FilePath
    )]
    pub trace: Option<PathBuf>,

    /// Run live differential verification against this base URL
    #[arg(
        long = "against",
        value_name = "URL",
        conflicts_with = "trace",
        value_hint = ValueHint::Url
    )]
    pub against: Option<String>,

    /// Run read-only safe checks against `--against` (default)
    #[arg(long, conflicts_with = "mode")]
    pub safe: bool,

    /// Safety mode for `--against`: safe (read-only) or sandbox (stateful CRUD + LIFO cleanup)
    #[arg(long, value_enum, value_name = "MODE")]
    pub mode: Option<DiffModeArg>,

    /// Concurrency level for active linearizability checks in `--against` mode
    #[arg(long, value_name = "N")]
    pub concurrency: Option<usize>,

    /// Shrink failing differential counterexamples via ddmin (default: enabled)
    #[arg(long, conflicts_with = "no_shrink")]
    pub shrink: bool,

    /// Disable counterexample shrinking in `--against` mode
    #[arg(long = "no-shrink", conflicts_with = "shrink")]
    pub no_shrink: bool,

    /// Primary Authorization header value for `--against` (e.g. `Bearer token-a`)
    #[arg(long = "auth-a", value_name = "HEADER_VALUE")]
    pub auth_a: Option<String>,

    /// Secondary Authorization header value for cross-tenant BOLA checks in `--against`
    #[arg(long = "auth-b", value_name = "HEADER_VALUE")]
    pub auth_b: Option<String>,

    /// Maximum stateful fuzz sequences to execute in `--against --mode sandbox`
    #[arg(long = "max-sequences", value_name = "N", default_value_t = 16)]
    pub max_sequences: usize,

    /// Per-request timeout in milliseconds for live `--against` verification
    #[arg(long = "timeout-ms", value_name = "MS", default_value_t = 5_000)]
    pub timeout_ms: u64,

    /// Export declared state machines & invariants as a Quint specification (writes to FILE, or stdout when omitted)
    #[arg(
        long = "export-quint",
        value_name = "FILE",
        num_args = 0..=1,
        default_missing_value = "-",
        conflicts_with_all = ["trace", "against"],
        value_hint = ValueHint::FilePath
    )]
    pub export_quint: Option<String>,

    #[command(flatten)]
    pub shared: CheckSharedArgs,
}

#[derive(Subcommand, Debug, Clone)]
pub enum CheckSubcommand {
    /// Audit a live Streamable HTTP or stdio MCP server against MCP 2025-11-25 (`MCP-01..09`)
    ///
    /// Examples:
    ///   ferrimock check mcp http://127.0.0.1:3006/mcp
    ///   ferrimock check mcp http://127.0.0.1:3006/mcp --manifest ops.mcp.json --strict
    ///   ferrimock check mcp --stdio "ferrimock mcp serve --stdio -f mocks/ops.yaml"
    #[command(verbatim_doc_comment)]
    Mcp(CheckMcpArgs),

    /// Verify a live LLM streaming SSE endpoint (`openai_chat`, `openai_responses`, `anthropic`, `gemini`)
    ///
    /// Examples:
    ///   ferrimock check ai http://127.0.0.1:3006/v1/chat/completions --protocol openai_chat
    ///   ferrimock check ai https://api.anthropic.com/v1/messages --protocol anthropic -H "x-api-key: $KEY"
    #[allow(rustdoc::bare_urls)]
    #[command(verbatim_doc_comment)]
    Ai(CheckAiArgs),
}

#[derive(Args, Debug, Clone)]
pub struct CheckMcpArgs {
    /// Streamable HTTP MCP endpoint URL (omit when using `--stdio`)
    #[arg(value_name = "URL", conflicts_with = "stdio", value_hint = ValueHint::Url)]
    pub url: Option<String>,

    /// Stdio MCP server command to spawn and audit (e.g. `node server.js`)
    #[arg(long, value_name = "COMMAND", conflicts_with = "url")]
    pub stdio: Option<String>,

    /// Expected MCP manifest JSON/YAML file for differential contract checks (`MCP-09`)
    #[arg(long, value_name = "FILE", value_hint = ValueHint::FilePath)]
    pub manifest: Option<PathBuf>,

    /// Skip invoking tools marked `annotations.destructiveHint: true` (default)
    #[arg(long, conflicts_with = "allow_destructive")]
    pub safe: bool,

    /// Allow invoking tools marked `annotations.destructiveHint: true`
    #[arg(long = "allow-destructive", conflicts_with = "safe")]
    pub allow_destructive: bool,

    /// Promote advisory/optional MCP conformance checks to strict errors
    #[arg(long)]
    pub strict: bool,

    /// Extra HTTP request header in `Name: Value` format (repeatable)
    #[arg(
        short = 'H',
        long = "header",
        value_name = "K:V",
        action = ArgAction::Append
    )]
    pub headers: Vec<String>,

    /// Per-request / per-probe timeout in milliseconds
    #[arg(long = "timeout-ms", value_name = "MS", default_value_t = 5_000)]
    pub timeout_ms: u64,
}

#[derive(Args, Debug, Clone)]
pub struct CheckAiArgs {
    /// Target streaming LLM HTTP endpoint URL
    #[arg(value_name = "URL", value_hint = ValueHint::Url)]
    pub url: String,

    /// Streaming wire protocol to verify
    #[arg(long, value_enum, value_name = "PROTOCOL")]
    pub protocol: AiProtocolArg,

    /// Extra HTTP request header in `Name: Value` format (repeatable)
    #[arg(
        short = 'H',
        long = "header",
        value_name = "K:V",
        action = ArgAction::Append
    )]
    pub headers: Vec<String>,

    /// Streaming request JSON body string, or `@path` to load from a file
    #[arg(long, value_name = "JSON_OR_@FILE")]
    pub body: Option<String>,

    /// Optional JSON file mapping tool names to JSON Schema objects for tool-call validation
    #[arg(long = "tool-schema", value_name = "FILE", value_hint = ValueHint::FilePath)]
    pub tool_schema: Option<PathBuf>,

    /// Per-request timeout in milliseconds for live streaming verification
    #[arg(long = "timeout-ms", value_name = "MS", default_value_t = 30_000)]
    pub timeout_ms: u64,
}

/// Execute `ferrimock check` (or its `mcp` / `ai` subcommands).
#[allow(clippy::large_futures)]
pub async fn execute(cmd: CheckCommand, seed: Option<u64>) -> Result<()> {
    let shared = cmd.shared.to_ops()?;

    match cmd.action {
        Some(CheckSubcommand::Mcp(mcp_args)) => {
            let base_url = mcp_args.url.clone();
            let opts = CheckMcpOptions {
                url: mcp_args.url,
                stdio: mcp_args.stdio,
                manifest: mcp_args.manifest,
                safe: !mcp_args.allow_destructive,
                strict: mcp_args.strict,
                headers: mcp_args.headers,
                timeout_ms: mcp_args.timeout_ms,
                shared: shared.clone(),
            };
            let report = run_check_mcp(&opts).await?;
            write_report_and_repro(&report, &shared, base_url.as_deref()).await?;
            enforce_report_verdict(&report)
        }
        Some(CheckSubcommand::Ai(ai_args)) => {
            let base_url = ai_args.url.clone();
            let opts = CheckAiOptions {
                url: ai_args.url,
                protocol: ai_args.protocol.into(),
                headers: ai_args.headers,
                body: ai_args.body,
                tool_schema: ai_args.tool_schema,
                timeout_ms: ai_args.timeout_ms,
                shared: shared.clone(),
            };
            let report = run_check_ai(&opts).await?;
            write_report_and_repro(&report, &shared, Some(base_url.as_str())).await?;
            enforce_report_verdict(&report)
        }
        None => {
            if let Some(ref quint_arg) = cmd.export_quint {
                let quint = export_quint(cmd.path.as_deref()).await?;
                let target = if quint_arg == "-" {
                    ExportQuintTarget::Stdout
                } else {
                    ExportQuintTarget::File(PathBuf::from(quint_arg))
                };
                return write_quint_output(&quint, &target).await;
            }

            let diff_mode = if cmd.safe {
                DiffMode::Safe
            } else {
                cmd.mode.map_or(DiffMode::Safe, Into::into)
            };
            let base_url = cmd.against.clone();
            let opts = CheckOptions {
                path: cmd.path,
                openapi: cmd.openapi,
                mcp_manifests: cmd.mcp_manifests,
                graphql: cmd.graphql,
                trace: cmd.trace,
                against: cmd.against,
                mode: diff_mode,
                concurrency: cmd.concurrency,
                shrink: !cmd.no_shrink,
                auth_a: cmd.auth_a,
                auth_b: cmd.auth_b,
                seed,
                max_sequences: cmd.max_sequences,
                timeout_ms: cmd.timeout_ms,
                shared: shared.clone(),
            };
            let report = run_check(&opts).await?;
            write_report_and_repro(&report, &shared, base_url.as_deref()).await?;
            enforce_report_verdict(&report)
        }
    }
}

fn enforce_report_verdict(report: &ferrimock_verify::CheckReport) -> Result<()> {
    if report.is_ok() {
        return Ok(());
    }
    bail!(
        "Verification failed: {} error(s), {} warning(s) ({} violated, {} accepted)",
        report.summary_counts.errors,
        report.summary_counts.warnings,
        report.violated_count,
        report.summary_counts.accepted,
    );
}
