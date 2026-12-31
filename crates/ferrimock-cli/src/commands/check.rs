//! `ferrimock check`: proofs about mocks, and tests of recordings and servers.

use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Result, bail};
use clap::{Args, Subcommand, ValueEnum, ValueHint};
use ferrimock_verify::{
    AiStreamProtocol, CheckOutcome, CheckReport, ConformanceOptions, DiffMode, ReproFormat,
};

use crate::cli::{duration, millis, mocks_path};
use crate::ops::check::{
    CheckAiOptions, CheckConformanceOptions, CheckMcpOptions, CheckOptions, FILE_NOT_READ,
    OutputFormat, SharedCheckOptions, file_findings, parse_rules_csv, run_check, run_check_ai,
    run_check_conformance, run_check_mcp, run_check_spec, run_learn, write_report_and_repro,
};

/// How to print a report.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, ValueEnum)]
pub enum ReportFormat {
    #[default]
    Text,
    Json,
    /// SARIF 2.1.0, for GitHub code scanning
    Sarif,
    /// JUnit XML
    Junit,
    /// Annotations on the pull request, for GitHub Actions
    Github,
}

impl From<ReportFormat> for OutputFormat {
    fn from(value: ReportFormat) -> Self {
        match value {
            ReportFormat::Text => Self::Text,
            ReportFormat::Json => Self::Json,
            ReportFormat::Sarif => Self::Sarif,
            ReportFormat::Junit => Self::Junit,
            ReportFormat::Github => Self::Github,
        }
    }
}

/// Protocol an LLM endpoint speaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum AiProtocolArg {
    #[value(name = "openai_chat")]
    OpenAiChat,
    #[value(name = "openai_responses")]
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

/// What to do with the findings. The same for every check.
#[derive(Args, Debug, Clone, Default)]
#[command(next_help_heading = "Report")]
pub struct ReportArgs {
    /// How to print the report
    #[arg(short = 'f', long, value_enum, default_value_t)]
    pub format: ReportFormat,

    /// Write the report to this file
    #[arg(short = 'o', long, value_name = "FILE", value_hint = ValueHint::FilePath)]
    pub output: Option<PathBuf>,

    /// Write something that reproduces the findings: `.sh`, `.test.ts`, `.rs` or `.har`
    #[arg(long, value_name = "FILE", value_parser = repro_file, value_hint = ValueHint::FilePath)]
    pub repro: Option<Repro>,

    /// Do not fail because of this code or rule (repeatable)
    #[arg(long, value_name = "RULE")]
    pub accept: Vec<String>,

    /// Do not fail because of warnings
    #[arg(long, conflicts_with = "strict")]
    pub lenient: bool,

    /// Also fail when something could not be decided
    #[arg(long)]
    pub strict: bool,
}

/// A file to write a reproduction to. The name says in which form.
#[derive(Debug, Clone)]
pub struct Repro {
    pub file: PathBuf,
    pub format: ReproFormat,
}

fn repro_file(raw: &str) -> Result<Repro, String> {
    let file = PathBuf::from(raw);
    let format = match file.extension().and_then(|e| e.to_str()) {
        Some("sh") => ReproFormat::Curl,
        Some("ts" | "js" | "mts" | "mjs") => ReproFormat::Vitest,
        Some("rs") => ReproFormat::Rust,
        Some("har") => ReproFormat::Har,
        _ => return Err("name it `.sh` for curl, `.test.ts`, `.rs` or `.har`".to_string()),
    };
    Ok(Repro { file, format })
}

impl ReportArgs {
    fn to_ops(&self) -> SharedCheckOptions {
        SharedCheckOptions {
            format: self.format.into(),
            output: self.output.clone(),
            export_repro: self.repro.as_ref().map(|r| r.format),
            repro_out: self.repro.as_ref().map(|r| r.file.clone()),
            accept: self.accept.clone(),
            lenient: self.lenient,
            deny_unchecked: self.strict,
            ..SharedCheckOptions::default()
        }
    }
}

/// API documents to compare with.
#[derive(Args, Debug, Clone, Default)]
pub struct SpecArgs {
    /// OpenAPI document (repeatable)
    #[arg(long, value_name = "FILE", value_hint = ValueHint::FilePath)]
    pub openapi: Vec<PathBuf>,

    /// GraphQL schema (repeatable)
    #[arg(long, value_name = "FILE", value_hint = ValueHint::FilePath)]
    pub graphql: Vec<PathBuf>,

    /// MCP manifest (repeatable)
    #[arg(long, value_name = "FILE", value_hint = ValueHint::FilePath)]
    pub mcp: Vec<PathBuf>,
}

/// Prove things about mocks and workflows, and test real servers
///
/// On its own it reads your mocks: whether each one can be reached, sends valid
/// JSON and fits the spec, and whether every state machine keeps its
/// invariants. Nothing is started and no request is sent.
///
/// The subcommands look at something that runs, or ran. What they find is real;
/// finding nothing is a proof only where the report says `proved`.
///
/// Examples:
///   ferrimock check
///   ferrimock check ./mocks --openapi api.yaml
///   ferrimock check conform http://localhost:8080 mocks/orders.yaml
#[derive(Args, Debug, Clone)]
#[command(
    verbatim_doc_comment,
    args_conflicts_with_subcommands = true,
    subcommand_value_name = "CHECK",
    subcommand_help_heading = "Checks of something that runs"
)]
pub struct CheckCommand {
    #[command(subcommand)]
    pub check: Option<Check>,

    #[command(flatten)]
    pub mocks: MocksArgs,
}

#[derive(Args, Debug, Clone)]
pub struct MocksArgs {
    /// Mock file or directory [default: ./mocks]
    #[arg(value_name = "PATH", value_hint = ValueHint::AnyPath)]
    pub path: Option<PathBuf>,

    #[command(flatten)]
    pub specs: SpecArgs,

    /// Only these kinds of check: routing, contract, world, machine, invariant, mcp
    #[arg(long, value_name = "KIND", value_delimiter = ',')]
    pub only: Vec<String>,

    /// Steps to follow a state machine before giving up
    #[arg(long, value_name = "N", default_value_t = 12, hide_short_help = true)]
    pub max_depth: usize,

    /// States to look at before giving up
    #[arg(
        long,
        value_name = "N",
        default_value_t = 16_384,
        hide_short_help = true
    )]
    pub max_states: usize,

    #[command(flatten)]
    pub report: ReportArgs,
}

#[derive(Subcommand, Debug, Clone)]
pub enum Check {
    Conform(Box<ConformArgs>),
    Learn(Box<LearnArgs>),
    Live(Box<LiveArgs>),
    Trace(Box<TraceArgs>),
    Spec(Box<SpecChangeArgs>),
    Mcp(Box<McpArgs>),
    Ai(Box<AiArgs>),
}

/// How to reach an API that has a workflow. For `conform` and `learn`.
#[derive(Args, Debug, Clone)]
pub struct WorkflowArgs {
    /// Address of the API
    #[arg(value_name = "URL", value_hint = ValueHint::Url)]
    pub url: String,

    /// Mock file or directory with `machines:` and `conformance:`
    #[arg(value_name = "PATH", value_hint = ValueHint::AnyPath)]
    pub path: Option<PathBuf>,

    /// OpenAPI document to take requests from (repeatable)
    #[arg(long, value_name = "FILE", value_hint = ValueHint::FilePath)]
    pub openapi: Vec<PathBuf>,

    /// Only this state machine
    #[arg(long, value_name = "NAME")]
    pub machine: Option<String>,

    /// `Authorization` header to send. Left out of reports
    #[arg(long, value_name = "VALUE")]
    pub auth: Option<String>,

    /// Hidden states of the server to rule out, beyond those of the machine
    #[arg(long, value_name = "N", default_value_t = 1)]
    pub extra_states: usize,

    /// Most tests to run; `--extra-states` is lowered to fit
    #[arg(long, value_name = "N", default_value_t = 5_000)]
    pub max_tests: usize,

    /// Tests to run at once
    #[arg(long, value_name = "N", default_value_t = 8)]
    pub workers: usize,

    /// Time to wait for an answer
    #[arg(long, value_name = "TIME", default_value = "5s", value_parser = duration)]
    pub timeout: Duration,
}

/// Test that a server follows the state machines of your mocks
///
/// Creates, changes and deletes its own data. Use a test environment.
///
/// Examples:
///   ferrimock check conform http://localhost:8080 mocks/orders.yaml
///   ferrimock check conform http://localhost:8080 mocks/orders.yaml --openapi api.yaml --extra-states 2
#[derive(Args, Debug, Clone)]
#[command(verbatim_doc_comment)]
pub struct ConformArgs {
    #[command(flatten)]
    pub workflow: WorkflowArgs,

    /// Times to send each pair of events at once, in each state; 0 for never
    #[arg(long, value_name = "N", default_value_t = 5)]
    pub races: usize,

    /// Random walks to take
    #[arg(long, value_name = "N", default_value_t = 50)]
    pub walks: usize,

    /// Steps of each walk
    #[arg(long, value_name = "N", default_value_t = 25)]
    pub walk_length: usize,

    #[command(flatten)]
    pub report: ReportArgs,
}

/// Work out the state machine of a server, and write it as YAML
///
/// Creates, changes and deletes its own data. Use a test environment.
///
/// Examples:
///   ferrimock check learn http://localhost:8080 --machine order --openapi api.yaml
///   ferrimock check learn http://localhost:8080 bindings.yaml -o learned.yaml
#[derive(Args, Debug, Clone)]
#[command(verbatim_doc_comment)]
pub struct LearnArgs {
    #[command(flatten)]
    pub workflow: WorkflowArgs,

    /// File to write [default: stdout]
    #[arg(short = 'o', long, value_name = "FILE", value_hint = ValueHint::FilePath)]
    pub output: Option<PathBuf>,
}

/// Compare a server with your mocks and its spec
///
/// Only sends `GET` unless you add `--sandbox`.
///
/// Examples:
///   ferrimock check live http://localhost:8080 --openapi api.yaml
///   ferrimock check live http://localhost:8080 ./mocks --sandbox --concurrency 8
#[derive(Args, Debug, Clone)]
#[command(verbatim_doc_comment)]
pub struct LiveArgs {
    /// Address of the API
    #[arg(value_name = "URL", value_hint = ValueHint::Url)]
    pub url: String,

    /// Mock file or directory [default: ./mocks]
    #[arg(value_name = "PATH", value_hint = ValueHint::AnyPath)]
    pub path: Option<PathBuf>,

    #[command(flatten)]
    pub specs: SpecArgs,

    /// Also create, change and delete data. Use a test environment
    #[arg(long)]
    pub sandbox: bool,

    /// Requests to send at once, to look for lost updates and duplicates
    #[arg(long, value_name = "N", requires = "sandbox")]
    pub concurrency: Option<usize>,

    /// Sequences of requests to try
    #[arg(long, value_name = "N", default_value_t = 16, requires = "sandbox")]
    pub max_sequences: usize,

    /// Report the first sequence that failed, without looking for a shorter one
    #[arg(long)]
    pub no_shrink: bool,

    /// `Authorization` header to send
    #[arg(long, value_name = "VALUE")]
    pub auth: Option<String>,

    /// `Authorization` header of somebody who must not see the data of `--auth`
    #[arg(long, value_name = "VALUE", requires = "auth")]
    pub other_auth: Option<String>,

    /// Time to wait for an answer
    #[arg(long, value_name = "TIME", default_value = "5s", value_parser = duration)]
    pub timeout: Duration,

    #[command(flatten)]
    pub report: ReportArgs,
}

/// Check recorded traffic
///
/// Contracts, state machines and invariants, and secrets sent to other hosts.
///
/// Examples:
///   ferrimock check trace session.har ./mocks --openapi api.yaml
#[derive(Args, Debug, Clone)]
#[command(verbatim_doc_comment)]
pub struct TraceArgs {
    /// HAR recording
    #[arg(value_name = "HAR", value_hint = ValueHint::FilePath)]
    pub har: PathBuf,

    /// Mock file or directory [default: ./mocks]
    #[arg(value_name = "PATH", value_hint = ValueHint::AnyPath)]
    pub path: Option<PathBuf>,

    #[command(flatten)]
    pub specs: SpecArgs,

    #[command(flatten)]
    pub report: ReportArgs,
}

/// Find changes between two OpenAPI documents that break clients
///
/// Examples:
///   ferrimock check spec api.v1.yaml api.v2.yaml
#[derive(Args, Debug, Clone)]
#[command(verbatim_doc_comment)]
pub struct SpecChangeArgs {
    /// Document clients were written for
    #[arg(value_name = "OLD", value_hint = ValueHint::FilePath)]
    pub old: PathBuf,

    /// Document that replaces it
    #[arg(value_name = "NEW", value_hint = ValueHint::FilePath)]
    pub new: PathBuf,

    #[command(flatten)]
    pub report: ReportArgs,
}

/// Test an MCP server against the protocol
///
/// Only calls tools that say they are harmless, unless you add `--sandbox`.
///
/// Examples:
///   ferrimock check mcp http://localhost:3006/mcp
///   ferrimock check mcp http://localhost:3006/mcp --manifest ops.mcp.json
///   ferrimock check mcp --stdio "node server.js"
#[derive(Args, Debug, Clone)]
#[command(verbatim_doc_comment)]
pub struct McpArgs {
    /// Address of the MCP endpoint
    #[arg(value_name = "URL", required_unless_present = "stdio", value_hint = ValueHint::Url)]
    pub url: Option<String>,

    /// Start this command and talk to it over stdin and stdout
    #[arg(long, value_name = "COMMAND", conflicts_with_all = ["url", "headers"])]
    pub stdio: Option<String>,

    /// Manifest the server has to agree with
    #[arg(long, value_name = "FILE", value_hint = ValueHint::FilePath)]
    pub manifest: Option<PathBuf>,

    /// Also call tools that may change something. Use a test environment
    #[arg(long)]
    pub sandbox: bool,

    /// Treat broken recommendations of the protocol as errors
    #[arg(long)]
    pub pedantic: bool,

    /// Header to send, as `Name: Value` (repeatable)
    #[arg(short = 'H', long = "header", value_name = "HEADER")]
    pub headers: Vec<String>,

    /// Time to wait for an answer
    #[arg(long, value_name = "TIME", default_value = "5s", value_parser = duration)]
    pub timeout: Duration,

    #[command(flatten)]
    pub report: ReportArgs,
}

/// Test the event stream of an LLM endpoint against its protocol
///
/// Examples:
///   ferrimock check ai http://localhost:3006/v1/chat/completions --protocol openai_chat
///   ferrimock check ai http://localhost:8080/v1/messages --protocol anthropic -H "x-api-key: $KEY"
#[derive(Args, Debug, Clone)]
#[command(verbatim_doc_comment)]
pub struct AiArgs {
    /// Address of the endpoint
    #[arg(value_name = "URL", value_hint = ValueHint::Url)]
    pub url: String,

    /// Protocol it speaks
    #[arg(long, value_enum, value_name = "PROTOCOL")]
    pub protocol: AiProtocolArg,

    /// Body to send, or `@FILE` [default: a short prompt]
    #[arg(short = 'd', long, value_name = "BODY")]
    pub data: Option<String>,

    /// JSON file with a schema for each tool [default: taken from the body]
    #[arg(long, value_name = "FILE", value_hint = ValueHint::FilePath)]
    pub tools: Option<PathBuf>,

    /// Header to send, as `Name: Value` (repeatable)
    #[arg(short = 'H', long = "header", value_name = "HEADER")]
    pub headers: Vec<String>,

    /// Time to wait for the answer
    #[arg(long, value_name = "TIME", default_value = "30s", value_parser = duration)]
    pub timeout: Duration,

    #[command(flatten)]
    pub report: ReportArgs,
}

impl WorkflowArgs {
    fn to_ops(&self, seed: Option<u64>, shared: SharedCheckOptions) -> CheckConformanceOptions {
        let defaults = ConformanceOptions::default();
        CheckConformanceOptions {
            path: self.path.clone(),
            openapi: self.openapi.clone(),
            run: ConformanceOptions {
                target_url: self.url.clone(),
                auth: self.auth.clone(),
                machine: self.machine.clone(),
                extra_states: self.extra_states,
                max_tests: self.max_tests,
                workers: self.workers,
                timeout_ms: millis(self.timeout),
                seed: seed.unwrap_or(defaults.seed),
                ..defaults
            },
            shared,
        }
    }
}

pub async fn execute(command: CheckCommand, seed: Option<u64>) -> Result<()> {
    match command.check {
        None => Box::pin(mocks(command.mocks)).await,
        Some(Check::Conform(args)) => {
            let shared = args.report.to_ops();
            let mut options = args.workflow.to_ops(seed, shared.clone());
            options.path = Some(mocks_path(args.workflow.path.as_deref())?);
            options.run.race_rounds = args.races;
            options.run.walks = args.walks;
            options.run.walk_length = args.walk_length;
            let report = Box::pin(run_check_conformance(&options)).await?;
            finish(&report, &shared, Some(&args.workflow.url)).await
        }
        Some(Check::Learn(args)) => {
            let options = args.workflow.to_ops(seed, SharedCheckOptions::default());
            learn(&options, args.output).await
        }
        Some(Check::Live(args)) => {
            let shared = args.report.to_ops();
            let report = Box::pin(run_check(&CheckOptions {
                path: known_path(args.path),
                openapi: args.specs.openapi,
                mcp_manifests: args.specs.mcp,
                graphql: args.specs.graphql,
                against: Some(args.url.clone()),
                mode: if args.sandbox {
                    DiffMode::Sandbox
                } else {
                    DiffMode::Safe
                },
                concurrency: args.concurrency,
                shrink: !args.no_shrink,
                auth_a: args.auth,
                auth_b: args.other_auth,
                seed,
                max_sequences: args.max_sequences,
                timeout_ms: millis(args.timeout),
                shared: shared.clone(),
                ..CheckOptions::default()
            }))
            .await?;
            finish(&report, &shared, Some(&args.url)).await
        }
        Some(Check::Trace(args)) => {
            let shared = args.report.to_ops();
            let report = Box::pin(run_check(&CheckOptions {
                path: known_path(args.path),
                openapi: args.specs.openapi,
                mcp_manifests: args.specs.mcp,
                graphql: args.specs.graphql,
                trace: Some(args.har),
                shared: shared.clone(),
                ..CheckOptions::default()
            }))
            .await?;
            finish(&report, &shared, None).await
        }
        Some(Check::Spec(args)) => {
            let shared = args.report.to_ops();
            let report = run_check_spec(&args.old, &args.new, &shared).await?;
            finish(&report, &shared, None).await
        }
        Some(Check::Mcp(args)) => {
            let shared = args.report.to_ops();
            let report = Box::pin(run_check_mcp(&CheckMcpOptions {
                url: args.url.clone(),
                stdio: args.stdio,
                manifest: args.manifest,
                safe: !args.sandbox,
                strict: args.pedantic,
                headers: args.headers,
                timeout_ms: millis(args.timeout),
                shared: shared.clone(),
            }))
            .await?;
            finish(&report, &shared, args.url.as_deref()).await
        }
        Some(Check::Ai(args)) => {
            let shared = args.report.to_ops();
            let report = Box::pin(run_check_ai(&CheckAiOptions {
                url: args.url.clone(),
                protocol: args.protocol.into(),
                headers: args.headers,
                body: args.data,
                tool_schema: args.tools,
                timeout_ms: millis(args.timeout),
                shared: shared.clone(),
            }))
            .await?;
            finish(&report, &shared, Some(&args.url)).await
        }
    }
}

/// `PATH`, or where the configuration says mocks are if there are any: a
/// recording or a server can be checked without.
fn known_path(path: Option<PathBuf>) -> Option<PathBuf> {
    path.or_else(|| Some(PathBuf::from(crate::config::mocks_dir())).filter(|path| path.exists()))
}

async fn mocks(args: MocksArgs) -> Result<()> {
    let path = mocks_path(args.path.as_deref())?;
    let shared = SharedCheckOptions {
        rules: parse_rules_csv(&args.only)?,
        max_depth: args.max_depth,
        max_states: args.max_states,
        ..args.report.to_ops()
    };
    let config = shared.to_check_config();
    let mut in_files = file_findings(&path).await;
    if in_files.iter().any(|f| f.code == FILE_NOT_READ) {
        in_files.retain(|f| f.code == FILE_NOT_READ);
        let report = CheckReport::from_outcome(
            CheckOutcome {
                findings: in_files,
                ..CheckOutcome::default()
            },
            &config,
        );
        return finish(&report, &shared, None).await;
    }
    let report = Box::pin(run_check(&CheckOptions {
        path: Some(path),
        openapi: args.specs.openapi,
        mcp_manifests: args.specs.mcp,
        graphql: args.specs.graphql,
        shared: shared.clone(),
        ..CheckOptions::default()
    }))
    .await?
    .with_findings(in_files, &config);
    finish(&report, &shared, None).await
}

async fn learn(options: &CheckConformanceOptions, output: Option<PathBuf>) -> Result<()> {
    let learned = Box::pin(run_learn(options)).await?;
    eprintln!(
        "learned `{}`: {} states, {} transitions, from {} tests ({} requests)",
        learned.name, learned.states, learned.transitions, learned.tests, learned.requests
    );
    match learned.extra_states {
        Some(extra) => eprintln!(
            "exact, if the server is deterministic and has at most {} states",
            learned.states + extra
        ),
        None => eprintln!("a guess: confirming it needs more than --max-tests allows"),
    }
    for note in &learned.notes {
        eprintln!("note: {note}");
    }
    match output {
        Some(path) => tokio::fs::write(path, &learned.yaml).await?,
        None => print!("{}", learned.yaml),
    }
    Ok(())
}

async fn finish(
    report: &CheckReport,
    shared: &SharedCheckOptions,
    base_url: Option<&str>,
) -> Result<()> {
    write_report_and_repro(report, shared, base_url).await?;
    if report.is_ok() {
        return Ok(());
    }
    let count = |n: usize, what: &str| format!("{n} {what}{}", if n == 1 { "" } else { "s" });
    bail!(
        "check failed: {}, {}",
        count(report.summary_counts.errors, "error"),
        count(report.summary_counts.warnings, "warning"),
    );
}
