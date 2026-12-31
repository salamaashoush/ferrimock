mod self_update;

use std::process::ExitCode;

use clap::Parser;
use colored::Colorize;
use ferrimock_cli::cli::{self, Cli, ColorMode, Command, LogLevel};
use ferrimock_cli::config;

fn setup_logging(cli: &Cli) {
    let level = if cli.quiet {
        "error"
    } else if cli.verbose {
        "debug"
    } else {
        match cli.log_level {
            LogLevel::Error => "error",
            LogLevel::Warn => "warn",
            LogLevel::Info => "info",
            LogLevel::Debug => "debug",
            LogLevel::Trace => "trace",
        }
    };

    // `--log` asks for these lines whatever else is logged.
    let requests = ferrimock::REQUEST_LOG;
    let filter =
        format!("ferrimock={level},ferrimock_cli={level},ferrimock_ops={level},{requests}=info");

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(&filter)),
        )
        .with_target(false)
        .with_ansi(std::io::IsTerminal::is_terminal(&std::io::stderr()))
        .with_writer(std::io::stderr)
        .init();
}

fn setup_color(mode: ColorMode) {
    match mode {
        ColorMode::Always => colored::control::set_override(true),
        ColorMode::Never => colored::control::set_override(false),
        ColorMode::Auto => {
            // Respect NO_COLOR env var (https://no-color.org/)
            if std::env::var("NO_COLOR").is_ok() {
                colored::control::set_override(false);
            }
        }
    }
}

fn print_error(err: &anyhow::Error) {
    eprintln!("{} {err}", "error:".red().bold());
    let mut source = err.source();
    while let Some(cause) = source {
        eprintln!("  {} {cause}", "caused by:".dimmed());
        source = std::error::Error::source(cause);
    }
}

fn main() -> ExitCode {
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_stack_size(8 * 1024 * 1024)
        .build()
    {
        Ok(rt) => rt,
        Err(err) => {
            eprintln!("error: failed to initialize async runtime: {err}");
            return ExitCode::FAILURE;
        }
    };
    match rt.block_on(rt.spawn(Box::pin(async_main()))) {
        Ok(code) => code,
        Err(err) => {
            eprintln!("error: CLI task failed: {err}");
            ExitCode::FAILURE
        }
    }
}

async fn async_main() -> ExitCode {
    let cli = Cli::parse();
    setup_color(cli.color);
    setup_logging(&cli);

    config::set_quiet(cli.quiet);
    config::init(config::load_config(cli.config.as_deref()));

    if let Some(seed) = cli.seed {
        ferrimock::fake_data::rng::set_global_seed(Some(seed));
    }

    let result = match cli.command {
        Command::Update { check } => Box::pin(self_update::run(check)).await,
        command => Box::pin(cli::execute(command, cli.seed)).await,
    };

    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            print_error(&err);
            ExitCode::FAILURE
        }
    }
}
