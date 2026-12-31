//! The commands about mocks themselves, and their conversion to and from
//! recordings.

use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use clap::{Args, ValueEnum, ValueHint};

use crate::cli::{mocks_path, split_path};
use crate::ops;

/// Text for people or JSON for programs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, ValueEnum)]
pub enum TextOrJson {
    #[default]
    Text,
    Json,
}

impl TextOrJson {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Json => "json",
        }
    }
}

/// Write a mock, from flags or step by step
///
/// With a URL the file is written right away. Without one, you are asked.
///
/// Examples:
///   ferrimock new
///   ferrimock new "/api/users/:id" --template
///   ferrimock new /api/orders -X POST --status 201 -d @order.json
///   ferrimock new /api/orders --kind records
#[derive(Args, Debug, Clone)]
#[command(verbatim_doc_comment)]
pub struct NewArgs {
    /// URL to match, such as `/api/users/:id`
    #[arg(value_name = "URL")]
    pub url: Option<String>,

    /// Method to match
    #[arg(short = 'X', long, value_name = "METHOD", default_value = "GET")]
    pub method: String,

    /// Status to answer with
    #[arg(long, value_name = "CODE", default_value_t = 200)]
    pub status: u16,

    /// Body to answer with, or `@FILE`
    #[arg(short = 'd', long, value_name = "BODY")]
    pub data: Option<String>,

    /// Answer with a template full of fake data
    #[arg(long, conflicts_with = "data")]
    pub template: bool,

    /// Name of the mock [default: made from the URL]
    #[arg(long, value_name = "ID")]
    pub id: Option<String>,

    /// Higher wins when several mocks match
    #[arg(long, value_name = "N", default_value_t = 100)]
    pub priority: u32,

    /// Collection it belongs to
    #[arg(long, value_name = "NAME")]
    pub collection: Option<String>,

    /// What to begin with
    #[arg(long, value_enum, default_value_t = Kind::Http)]
    pub kind: Kind,

    /// Ask, starting from the flags given
    #[arg(short = 'i', long)]
    pub interactive: bool,

    /// File to write [default: named after the mock, among your mocks]
    #[arg(short = 'o', long, value_name = "FILE", value_hint = ValueHint::FilePath)]
    pub output: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Kind {
    /// One answer
    Http,
    /// Records that a client can list, make, change and delete
    Records,
    /// Server-sent events
    Sse,
    /// WebSocket
    Ws,
}

/// Answer requests from mocks
///
/// A request no mock matches gets a 404 that names the closest one and what was
/// wrong. Everything is served from one address: REST, GraphQL, MCP, LLM
/// endpoints, event streams and WebSockets.
///
/// Examples:
///   ferrimock serve
///   ferrimock serve ./mocks --watch
///   ferrimock serve mocks/orders.yaml --port 8080 --cors
///   ferrimock serve mocks/ops.yaml --stdio
#[derive(Args, Debug, Clone)]
#[command(verbatim_doc_comment)]
pub struct ServeArgs {
    /// Mock file or directory [default: ./mocks]
    #[arg(value_name = "PATH", value_hint = ValueHint::AnyPath)]
    pub path: Option<PathBuf>,

    /// Port to listen on [default: 3006]
    #[arg(short = 'p', long, value_name = "PORT")]
    pub port: Option<u16>,

    /// Address to listen on [default: 127.0.0.1]
    #[arg(long, value_name = "HOST")]
    pub host: Option<String>,

    /// Reload mocks when their files change
    #[arg(short = 'w', long)]
    pub watch: bool,

    /// Let web pages of other origins call it
    #[arg(long)]
    pub cors: bool,

    /// Print a line for every request, with the mock that answered
    #[arg(long)]
    pub log: bool,

    /// Open it in the browser
    #[arg(long)]
    pub open: bool,

    /// Leave the reason out of 404 answers
    #[arg(long)]
    pub no_explain: bool,

    /// Also render templates sent to `POST /__mock/render`
    #[arg(long)]
    pub render_endpoint: bool,

    /// Speak MCP over stdin and stdout instead of listening
    #[arg(long, conflicts_with_all = ["port", "watch", "cors", "log", "open", "no_explain", "render_endpoint"])]
    pub stdio: bool,

    /// Path of the MCP endpoint to serve with --stdio
    #[arg(long, value_name = "PATH", default_value = "/mcp", requires = "stdio")]
    pub endpoint: String,
}

/// Show which mock answers a request, and why others do not
///
/// No server is started.
///
/// Examples:
///   ferrimock test /api/users/42
///   ferrimock test /api/users/42 --explain
///   ferrimock test "/api/orders?status=paid" --render -m mocks/orders.yaml
///   ferrimock test /api/orders -X POST -H "x-tenant: acme" -d '{"total": 3}'
#[derive(Args, Debug, Clone)]
#[command(verbatim_doc_comment)]
pub struct TestArgs {
    /// Path to request, with its query
    #[arg(value_name = "URL")]
    pub url: String,

    /// Method to request with
    #[arg(short = 'X', long, value_name = "METHOD", default_value = "GET")]
    pub method: String,

    /// Header to send, as `Name: Value` (repeatable)
    #[arg(short = 'H', long = "header", value_name = "HEADER")]
    pub headers: Vec<String>,

    /// Body to send, or `@FILE`
    #[arg(short = 'd', long, value_name = "BODY")]
    pub data: Option<String>,

    /// Mock file or directory [default: ./mocks]
    #[arg(short = 'm', long, value_name = "PATH", value_hint = ValueHint::AnyPath)]
    pub mocks: Option<PathBuf>,

    /// Go through every mock and what it failed on
    #[arg(long)]
    pub explain: bool,

    /// Print the response it would send
    #[arg(long)]
    pub render: bool,

    /// How to print the result
    #[arg(short = 'f', long, value_enum, default_value_t)]
    pub format: TextOrJson,
}

/// List mocks
#[derive(Args, Debug, Clone)]
pub struct ListArgs {
    /// Mock file or directory [default: ./mocks]
    #[arg(value_name = "PATH", value_hint = ValueHint::AnyPath)]
    pub path: Option<PathBuf>,

    /// Only mocks with this in their name
    #[arg(long, value_name = "TEXT")]
    pub id: Option<String>,

    /// Add what each one matches and answers
    #[arg(short = 'l', long)]
    pub long: bool,
}

/// Print one mock
#[derive(Args, Debug, Clone)]
pub struct ShowArgs {
    /// Name of the mock
    #[arg(value_name = "ID")]
    pub id: String,

    /// Mock file or directory [default: ./mocks]
    #[arg(value_name = "PATH", value_hint = ValueHint::AnyPath)]
    pub path: Option<PathBuf>,
}

/// Rewrite mock files in the canonical layout
///
/// Keys come out in a fixed order, so that two people editing one file produce
/// the same diff.
///
/// Examples:
///   ferrimock format
///   ferrimock format ./mocks --check
///   cat mock.yaml | ferrimock format -
#[derive(Args, Debug, Clone)]
#[command(verbatim_doc_comment)]
pub struct FormatArgs {
    /// Mock file or directory, or `-` for stdin [default: ./mocks]
    #[arg(value_name = "PATH", value_hint = ValueHint::AnyPath)]
    pub path: Option<PathBuf>,

    /// Change nothing, and fail if a file would change
    #[arg(long)]
    pub check: bool,
}

/// Something `import` leaves out unless told otherwise.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Keep {
    /// Scripts, styles, images and fonts
    Assets,
    /// `OPTIONS` requests browsers send ahead of others
    Preflight,
    /// 3xx responses
    Redirects,
    /// Scheme and host, instead of paths alone
    AbsoluteUrls,
    /// Headers browsers add, such as `sec-fetch-mode`
    BrowserHeaders,
    /// Headers proxies and servers add, such as `date` and `x-envoy-*`
    InfraHeaders,
    /// `Authorization`, `Cookie` and `Set-Cookie`
    SecretHeaders,
}

/// Turn a HAR recording into mocks
///
/// Reads `.har`, `.har.gz` and Playwright's `.har.zip`. What would get in the
/// way of replaying is left out; `--keep` brings it back.
///
/// Examples:
///   ferrimock import session.har -o mocks/session.yaml
///   ferrimock import session.har.zip -o mocks/api.yaml --domain api.example.com --no-delays
///   ferrimock import session.har -o mocks/all.yaml --keep assets,redirects
#[derive(Args, Debug, Clone)]
#[command(verbatim_doc_comment)]
pub struct ImportArgs {
    /// Recording to read
    #[arg(value_name = "HAR", value_hint = ValueHint::FilePath)]
    pub input: String,

    /// File to write, `.yaml` or `.json`
    #[arg(short = 'o', long, value_name = "FILE", value_hint = ValueHint::FilePath)]
    pub output: String,

    /// Only requests to this host and its subdomains (repeatable)
    #[arg(long = "domain", value_name = "HOST", value_delimiter = ',')]
    pub domains: Vec<String>,

    /// What to keep that is usually left out (repeatable)
    #[arg(long, value_enum, value_name = "WHAT", value_delimiter = ',')]
    pub keep: Vec<Keep>,

    /// Answer at once instead of after the recorded time
    #[arg(long)]
    pub no_delays: bool,

    /// Always give a repeated request its first answer, instead of the recorded ones in order
    #[arg(long)]
    pub flatten_repeats: bool,

    /// Put response bodies larger than this many KB into files of their own
    #[arg(long, value_name = "KB", num_args = 0..=1, default_missing_value = "100")]
    pub extract_bodies: Option<usize>,

    /// Go through the URL patterns before writing
    #[arg(short = 'i', long)]
    pub interactive: bool,
}

/// Write mocks as a HAR file, or state machines as a Quint module
///
/// Examples:
///   ferrimock export ./mocks -o snapshot.har
///   ferrimock export mocks/orders.yaml -o orders.qnt
#[derive(Args, Debug, Clone)]
#[command(verbatim_doc_comment)]
pub struct ExportArgs {
    /// Mock file or directory [default: ./mocks]
    #[arg(value_name = "PATH", value_hint = ValueHint::AnyPath)]
    pub path: Option<PathBuf>,

    /// File to write: `.har`, or `.qnt` for the state machines and invariants
    #[arg(short = 'o', long, value_name = "FILE", value_hint = ValueHint::FilePath)]
    pub output: PathBuf,

    /// Only mocks with this in their name
    #[arg(long, value_name = "TEXT")]
    pub id: Option<String>,
}

/// Merge the repeated requests of a recording into patterns
///
/// Requests that differ in an id or a page number become one mock with a
/// template. `--verify` replays the recording through the result and says what
/// changed.
///
/// Examples:
///   ferrimock consolidate recordings/session.json -o mocks/api.yaml
///   ferrimock consolidate session.har -o mocks/api.yaml --verify session.har --fail-under 0.95
#[derive(Args, Debug, Clone)]
#[command(verbatim_doc_comment)]
pub struct ConsolidateArgs {
    /// Recording or mock collection to read
    #[arg(value_name = "FILE", value_hint = ValueHint::FilePath)]
    pub input: String,

    /// File to write, `.yaml` or `.json`
    #[arg(short = 'o', long, value_name = "FILE", value_hint = ValueHint::FilePath)]
    pub output: String,

    /// What to know about this API: version segments, ids, cursors, secrets
    #[arg(long, value_name = "FILE", value_hint = ValueHint::FilePath)]
    pub profile: Option<PathBuf>,

    /// Similar requests it takes to make a pattern
    #[arg(long, value_name = "N", default_value_t = 3)]
    pub min_pattern: usize,

    /// Make patterns of requests recorded only once, too
    #[arg(long)]
    pub generalize: bool,

    /// Keep recorded values instead of writing templates
    #[arg(long)]
    pub no_templates: bool,

    /// Replay this recording through the result
    #[arg(long, value_name = "RECORDING", value_hint = ValueHint::FilePath)]
    pub verify: Option<String>,

    /// Fail when less than this share of the replay is right, such as 0.95
    #[arg(long, value_name = "RATIO", requires = "verify")]
    pub fail_under: Option<f64>,

    /// Print how the patterns came about
    #[arg(long)]
    pub stats: bool,
}

pub fn new(args: NewArgs) -> Result<()> {
    ops::create_mock(ops::CreateMock {
        url: args.url,
        output: args.output,
        method: args.method,
        status: args.status,
        body: args.data,
        template: args.template,
        id: args.id,
        priority: args.priority,
        collection: args.collection,
        kind: match args.kind {
            Kind::Http => "http",
            Kind::Sse => "sse",
            Kind::Ws => "ws",
            Kind::Records => "records",
        }
        .to_string(),
        interactive: args.interactive,
    })
}

pub async fn serve(args: ServeArgs) -> Result<()> {
    let (mocks_dir, mock_file) = split_path(args.path.as_deref())?;
    if args.stdio {
        return super::mcp::serve_stdio(mocks_dir, mock_file, args.endpoint, args.host).await;
    }
    ops::serve_mock_server(ops::MockServerConfig {
        port: args
            .port
            .or_else(crate::config::default_port)
            .unwrap_or(3006),
        host: args
            .host
            .or_else(crate::config::default_host)
            .unwrap_or_else(|| "127.0.0.1".to_string()),
        mocks_dir,
        mock_file,
        watch: args.watch,
        cors: args.cors,
        enable_render_endpoint: args.render_endpoint,
        log_matches: args.log,
        verbose: args.log,
        open_browser: args.open,
        explain_unmatched: !args.no_explain,
    })
    .await
}

pub async fn test(args: TestArgs) -> Result<()> {
    ops::test_mock_match(ops::TestMockParams {
        method_str: args.method,
        path: args.url,
        query: None,
        headers: args.headers,
        body: args.data,
        render: args.render,
        debug: args.explain,
        mock_file: Some(
            mocks_path(args.mocks.as_deref())?
                .to_string_lossy()
                .into_owned(),
        ),
        json: args.format == TextOrJson::Json,
    })
    .await
}

pub async fn list(args: ListArgs) -> Result<()> {
    let path = mocks_path(args.path.as_deref())?;
    ops::list_mocks_in(&path, args.id, args.long).await
}

pub async fn show(args: ShowArgs) -> Result<()> {
    let path = mocks_path(args.path.as_deref())?;
    ops::show_mock_in(&path, &args.id).await
}

pub fn format(args: &FormatArgs) -> Result<()> {
    if args.path.as_deref() == Some(Path::new("-")) {
        return super::format::format_stdin(args.check);
    }
    let path = mocks_path(args.path.as_deref())?;
    ops::format_mocks(
        Some(path.to_string_lossy().into_owned()),
        args.check,
        false,
        None,
    )
}

pub async fn import(args: ImportArgs) -> Result<()> {
    let keep = |what| args.keep.contains(&what);
    ops::convert_har(ops::ConvertHarOptions {
        format: ops::format_for(&args.output),
        input: args.input.clone(),
        output: args.output.clone(),
        interactive: args.interactive,
        exclude_preflight: !keep(Keep::Preflight),
        exclude_redirects: !keep(Keep::Redirects),
        strip_browser_headers: !keep(Keep::BrowserHeaders),
        normalize_urls: !keep(Keep::AbsoluteUrls),
        exclude_static_assets: !keep(Keep::Assets),
        strip_sensitive_headers: !keep(Keep::SecretHeaders),
        strip_infrastructure_headers: !keep(Keep::InfraHeaders),
        allowed_domains: args.domains.clone(),
        extract_bodies: args.extract_bodies.is_some(),
        body_threshold_kb: args.extract_bodies.unwrap_or(100),
        sequence_repeated_requests: !args.flatten_repeats,
        preserve_latency: !args.no_delays,
    })
    .await
}

pub async fn export(args: ExportArgs) -> Result<()> {
    let path = mocks_path(args.path.as_deref())?;
    match args.output.extension().and_then(|e| e.to_str()) {
        Some("har") => {
            ops::export_to_har_from(&path, &args.output.to_string_lossy(), args.id).await
        }
        #[cfg(feature = "verify")]
        Some("qnt") => {
            anyhow::ensure!(
                args.id.is_none(),
                "--id picks mocks, and a Quint module has none"
            );
            let module = Box::pin(ops::check::export_quint(Some(&path))).await?;
            tokio::fs::write(&args.output, module)
                .await
                .map_err(|e| anyhow::anyhow!("could not write {}: {e}", args.output.display()))
        }
        _ => bail!(
            "{} says neither HAR nor Quint: name the output `.har` or `.qnt`",
            args.output.display()
        ),
    }
}

pub async fn consolidate(args: ConsolidateArgs) -> Result<()> {
    Box::pin(ops::consolidate_mocks(ops::ConsolidateArgs {
        format: ops::format_for(&args.output),
        input: args.input,
        output: args.output,
        min_pattern: args.min_pattern,
        enable_templates: !args.no_templates,
        generalize: args.generalize,
        verify: args.verify,
        fail_under: args.fail_under,
        profile: None,
        profile_path: args.profile,
        verbose: args.stats,
    }))
    .await
}
