//! The `ferrimock` command line.
//!
//! What the commands share, so that knowing one is knowing the others:
//!
//! - Where mocks come from is a positional `PATH`, a file or a directory. It is
//!   `-m, --mocks` only where the command is about something else.
//! - `-o, --output` is a file to write, `-f, --format` how to print a result.
//! - `-X`, `-H` and `-d` describe a request, as they do for curl.
//! - A duration has a unit: `500ms`, `5s`, `2m`.
//! - No flag says what would happen without it.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::Result;
use clap::{ArgAction, CommandFactory, Parser, Subcommand, ValueEnum, ValueHint, builder::styling};

#[cfg(feature = "verify")]
use crate::commands::check::CheckCommand;
use crate::commands::diff::DiffCommand;
use crate::commands::fake::FakeCommand;
#[cfg(feature = "spec")]
use crate::commands::learn::LearnArgs;
use crate::commands::mcp::McpCommand;
use crate::commands::mocks::{
    ConsolidateArgs, ExportArgs, FormatArgs, ImportArgs, ListArgs, NewArgs, ServeArgs, ShowArgs,
    TestArgs,
};
#[cfg(feature = "proxy")]
use crate::commands::proxy::ProxyArgs;
#[cfg(feature = "spec")]
use crate::commands::world::WorldCommand;

/// Subcommands have no headings in clap, so the overview is written out.
/// `the_overview_names_every_command` keeps it complete.
const OVERVIEW: &str = "\
{about}

{usage-heading} {usage}

\x1b[1;36mMocks:\x1b[0m
  \x1b[1;32mnew\x1b[0m          Write a mock, from flags or step by step
  \x1b[1;32mserve\x1b[0m        Answer requests from mocks
  \x1b[1;32mtest\x1b[0m         Show which mock answers a request, and why others do not
  \x1b[1;32mlist\x1b[0m         List mocks
  \x1b[1;32mshow\x1b[0m         Print one mock
  \x1b[1;32mformat\x1b[0m       Rewrite mock files in the canonical layout

\x1b[1;36mVerification:\x1b[0m
  \x1b[1;32mcheck\x1b[0m        Prove things about mocks and workflows, and test real servers

\x1b[1;36mTraffic:\x1b[0m
  \x1b[1;32mproxy\x1b[0m        Sit in front of a real server: mocks first, the server for the rest
  \x1b[1;32mlearn\x1b[0m        Learn an API from its traffic, and serve it with a memory
  \x1b[1;32mimport\x1b[0m       Turn a HAR recording into mocks
  \x1b[1;32mexport\x1b[0m       Write mocks as a HAR file, or state machines as a Quint module
  \x1b[1;32mconsolidate\x1b[0m  Merge the repeated requests of a recording into patterns
  \x1b[1;32mdiff\x1b[0m         Compare two recordings or collections for breaking changes

\x1b[1;36mData and protocols:\x1b[0m
  \x1b[1;32mfake\x1b[0m         Fake values, images, PDFs and templates
  \x1b[1;32mworld\x1b[0m        The data behind `serve:` mocks
  \x1b[1;32mmcp\x1b[0m          Read what an MCP server or a collection offers

\x1b[1;36mTool:\x1b[0m
  \x1b[1;32minit\x1b[0m         Write the worker script for mocking in a browser
  \x1b[1;32mschema\x1b[0m       Print the JSON Schema of mock files, for editors
  \x1b[1;32mcompletions\x1b[0m  Print a shell completion script
  \x1b[1;32mman\x1b[0m          Print the manual page
  \x1b[1;32mupdate\x1b[0m       Update ferrimock

\x1b[1;36mOptions:\x1b[0m
{options}

`ferrimock help <command>` explains one of them.
https://ferri-land.github.io/ferrimock";

/// [`OVERVIEW`] without the commands that this build has not.
fn overview() -> String {
    let off = [
        ("check", cfg!(feature = "verify")),
        ("proxy", cfg!(feature = "proxy")),
        ("learn", cfg!(feature = "spec")),
        ("world", cfg!(feature = "spec")),
    ]
    .map(|(name, is_there)| (!is_there).then(|| format!("  \x1b[1;32m{name}\x1b[0m ")));
    let mut text: String = OVERVIEW
        .split_inclusive('\n')
        .filter(|line| !off.iter().flatten().any(|name| line.starts_with(name)))
        .collect();
    if !cfg!(feature = "verify") {
        text = text.replace("\x1b[1;36mVerification:\x1b[0m\n\n", "");
    }
    text
}

/// Color output mode
#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum ColorMode {
    Auto,
    Always,
    Never,
}

/// Log verbosity level
#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum LogLevel {
    Error,
    Warn,
    Info,
    Debug,
    Trace,
}

#[derive(Parser)]
#[command(
    name = "ferrimock",
    about = "Mock APIs, and check that mocks, workflows and real servers agree",
    version = version_string(),
    arg_required_else_help = true,
    styles = styles(),
    help_template = overview(),
    next_help_heading = "Options"
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,

    /// Make fake data repeatable
    #[arg(
        long,
        global = true,
        env = "FERRIMOCK_SEED",
        value_name = "N",
        hide_env = true,
        help_heading = "Global options"
    )]
    pub seed: Option<u64>,

    /// Configuration file [default: ./ferrimock.toml]
    #[arg(
        long,
        global = true,
        env = "FERRIMOCK_CONFIG",
        value_name = "FILE",
        value_hint = ValueHint::FilePath,
        hide_env = true,
        help_heading = "Global options"
    )]
    pub config: Option<String>,

    /// Only print results and errors
    #[arg(short, long, global = true, action = ArgAction::SetTrue, help_heading = "Global options")]
    pub quiet: bool,

    /// Print debug logs; `--log-level` has more steps
    #[arg(short, long, global = true, action = ArgAction::SetTrue, help_heading = "Global options")]
    pub verbose: bool,

    /// How much to log
    #[arg(
        long,
        global = true,
        env = "FERRIMOCK_LOG",
        value_enum,
        value_name = "LEVEL",
        default_value = "warn",
        hide_env = true,
        hide_short_help = true,
        help_heading = "Global options"
    )]
    pub log_level: LogLevel,

    /// Color the output
    #[arg(
        long,
        global = true,
        env = "FERRIMOCK_COLOR",
        value_enum,
        value_name = "WHEN",
        default_value = "auto",
        hide_env = true,
        hide_short_help = true,
        help_heading = "Global options"
    )]
    pub color: ColorMode,
}

#[derive(Subcommand)]
pub enum Command {
    New(Box<NewArgs>),
    Serve(Box<ServeArgs>),
    Test(Box<TestArgs>),
    List(ListArgs),
    Show(ShowArgs),
    Format(FormatArgs),
    #[cfg(feature = "verify")]
    Check(Box<CheckCommand>),
    #[cfg(feature = "proxy")]
    Proxy(Box<ProxyArgs>),
    #[cfg(feature = "spec")]
    Learn(Box<LearnArgs>),
    Import(Box<ImportArgs>),
    Export(ExportArgs),
    Consolidate(Box<ConsolidateArgs>),
    Diff(Box<DiffCommand>),
    Fake(Box<FakeCommand>),
    #[cfg(feature = "spec")]
    World(Box<WorldCommand>),
    Mcp(Box<McpCommand>),

    /// Write the worker script for mocking in a browser
    ///
    /// Put it in the directory your site is served from, and run this again after
    /// an update of ferrimock.
    ///
    /// Examples:
    ///   ferrimock init public
    #[command(verbatim_doc_comment)]
    Init {
        /// Directory your site is served from
        #[arg(value_name = "DIR", value_hint = ValueHint::DirPath)]
        directory: std::path::PathBuf,
    },

    /// Print the JSON Schema of mock files, for editors
    ///
    /// Editors with a YAML language server complete and check a mock file whose
    /// first line names it, as in `# yaml-language-server: $schema=URL`, with
    /// <https://ferri-land.github.io/ferrimock/mock.schema.json> for the URL.
    #[command(verbatim_doc_comment)]
    Schema,

    /// Print a shell completion script
    ///
    /// Examples:
    ///   ferrimock completions zsh > ~/.zfunc/_ferrimock
    #[command(verbatim_doc_comment)]
    Completions {
        /// Shell to write it for
        #[arg(value_enum, value_name = "SHELL")]
        shell: clap_complete::Shell,
    },

    /// Print the manual page
    Man,

    /// Update ferrimock to the latest release
    Update {
        /// Only say whether there is a newer one
        #[arg(long)]
        check: bool,
    },
}

/// Run a command. `update` belongs to the binary and is not one of them.
pub async fn execute(command: Command, seed: Option<u64>) -> Result<()> {
    use crate::commands;
    #[cfg(not(feature = "verify"))]
    let _ = seed;
    match command {
        Command::New(args) => commands::mocks::new(*args),
        Command::Serve(args) => Box::pin(commands::mocks::serve(*args)).await,
        Command::Test(args) => Box::pin(commands::mocks::test(*args)).await,
        Command::List(args) => Box::pin(commands::mocks::list(args)).await,
        Command::Show(args) => Box::pin(commands::mocks::show(args)).await,
        Command::Format(args) => commands::mocks::format(&args),
        #[cfg(feature = "verify")]
        Command::Check(command) => Box::pin(commands::check::execute(*command, seed)).await,
        #[cfg(feature = "proxy")]
        Command::Proxy(args) => Box::pin(commands::proxy::run(args.into_options()?)).await,
        #[cfg(feature = "spec")]
        Command::Learn(args) => Box::pin(commands::learn::execute(*args)).await,
        Command::Import(args) => Box::pin(commands::mocks::import(*args)).await,
        Command::Export(args) => Box::pin(commands::mocks::export(args)).await,
        Command::Consolidate(args) => Box::pin(commands::mocks::consolidate(*args)).await,
        Command::Diff(command) => Box::pin(commands::diff::execute(*command)).await,
        Command::Fake(command) => Box::pin(commands::fake::execute(*command)).await,
        #[cfg(feature = "spec")]
        Command::World(command) => Box::pin(commands::world::execute(*command)).await,
        Command::Mcp(command) => Box::pin(commands::mcp::execute(*command)).await,
        Command::Init { directory } => {
            const SCRIPT: &str = include_str!("../assets/ferrimockServiceWorker.js");
            anyhow::ensure!(
                directory.is_dir(),
                "{} is not a directory",
                directory.display()
            );
            let file = directory.join("ferrimockServiceWorker.js");
            std::fs::write(&file, SCRIPT)?;
            print_all(format!("{}\n", file.display()).as_bytes())
        }
        Command::Schema => {
            let schema = ferrimock::config::schema::mock_schema();
            print_all(format!("{}\n", serde_json::to_string_pretty(schema)?).as_bytes())
        }
        Command::Completions { shell } => {
            let mut command = Cli::command();
            let mut script = Vec::new();
            clap_complete::generate(shell, &mut command, "ferrimock", &mut script);
            print_all(&script)
        }
        Command::Man => {
            let mut page = Vec::new();
            clap_mangen::Man::new(Cli::command()).render(&mut page)?;
            print_all(&page)
        }
        Command::Update { .. } => Ok(()),
    }
}

/// Print to a reader that may stop early, such as `head`.
fn print_all(text: &[u8]) -> anyhow::Result<()> {
    match std::io::stdout().write_all(text) {
        Err(error) if error.kind() != std::io::ErrorKind::BrokenPipe => Err(error.into()),
        _ => Ok(()),
    }
}

/// `500ms`, `5s`, `2m`.
pub fn duration(raw: &str) -> Result<Duration, String> {
    let split = raw.find(|c: char| !c.is_ascii_digit()).unwrap_or(raw.len());
    let (number, unit) = raw.split_at(split);
    let number: u64 = number
        .parse()
        .map_err(|_| "expected a number and a unit, such as `500ms` or `5s`".to_string())?;
    match unit {
        "ms" => Ok(Duration::from_millis(number)),
        "s" => Ok(Duration::from_secs(number)),
        "m" => Ok(Duration::from_secs(number.saturating_mul(60))),
        "" => Err(format!(
            "a duration needs a unit: `{number}s` or `{number}ms`"
        )),
        other => Err(format!("unknown unit `{other}`; use `ms`, `s` or `m`")),
    }
}

#[cfg(feature = "verify")]
/// Milliseconds, for the options that take them.
pub(crate) fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

/// `PATH` as the directory or the file the operations ask for.
pub(crate) fn split_path(path: Option<&Path>) -> Result<(Option<String>, Option<String>)> {
    let path = mocks_path(path)?;
    let text = path.to_string_lossy().into_owned();
    Ok(if path.is_file() {
        (None, Some(text))
    } else {
        (Some(text), None)
    })
}

/// `PATH`, or where the configuration says mocks are.
pub(crate) fn mocks_path(path: Option<&Path>) -> Result<PathBuf> {
    match path {
        Some(path) if path.exists() => Ok(path.to_path_buf()),
        Some(path) => anyhow::bail!("{} does not exist", path.display()),
        None => {
            let path = PathBuf::from(crate::config::mocks_dir());
            anyhow::ensure!(
                path.exists(),
                "there is no `{}` here. Name a mock file or directory, or set `collections_dir` in ferrimock.toml",
                path.display()
            );
            Ok(path)
        }
    }
}

fn version_string() -> &'static str {
    concat!(
        env!("CARGO_PKG_VERSION"),
        " (",
        env!("TARGET"),
        ", ",
        env!("PROFILE"),
        ")"
    )
}

fn styles() -> styling::Styles {
    styling::Styles::styled()
        .header(styling::AnsiColor::Cyan.on_default().bold())
        .usage(styling::AnsiColor::Cyan.on_default().bold())
        .literal(styling::AnsiColor::Green.on_default().bold())
        .placeholder(styling::AnsiColor::Yellow.on_default())
        .valid(styling::AnsiColor::Green.on_default())
        .invalid(styling::AnsiColor::Red.on_default())
        .error(styling::AnsiColor::Red.on_default().bold())
}
