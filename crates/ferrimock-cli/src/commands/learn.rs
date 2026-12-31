//! From the traffic of an API to one that remembers.

use std::path::{Path, PathBuf};

use anyhow::Result;
use clap::{Args, ValueEnum, ValueHint};
#[cfg(feature = "proxy")]
use ferrimock::services::learn::RECORDINGS;
use ferrimock::services::learn::{LearnRequest, LearnResult, learn_from};
use ferrimock::spec::learn::{AnsweredBy, Language, LearnedOperation, Report};

use super::ui;

/// Learn an API from its traffic, and serve it with a memory
///
/// Reads off the traffic which records an API has, how they belong together,
/// what is done to them and where their states lead, and writes that as the
/// TypeScript or YAML that you would write for it. What a client creates is
/// there when it asks for it next. The traffic is replayed against the result,
/// and what does not answer as it did is served as it was recorded.
///
/// With the URL of a server, it stands in front of that until you stop it, and
/// learns from what goes through. The traffic is kept beside the files. The next
/// time adds what is new to them, and leaves what you changed as it is.
///
/// Examples:
///   ferrimock learn http://localhost:8080 -o mocks
///   ferrimock learn session.har
///   ferrimock learn recordings/ -o mocks --domain api.example.com
///   ferrimock proxy http://localhost:8080 --learn mocks
#[derive(Args, Debug, Clone)]
#[command(verbatim_doc_comment)]
pub struct LearnArgs {
    /// The URL of a server, or recordings: sessions, HAR files, or directories with them
    #[arg(required = true, value_name = "URL|RECORDING", value_hint = ValueHint::AnyPath)]
    pub recordings: Vec<PathBuf>,

    /// Directory to write into [default: ./mocks]
    #[arg(short = 'o', long, value_name = "DIR", value_hint = ValueHint::DirPath)]
    pub output: Option<PathBuf>,

    /// What to write the files in
    #[arg(long = "as", value_enum, value_name = "LANGUAGE", default_value_t = WrittenAs::Ts)]
    pub written_as: WrittenAs,

    /// Port to listen on in front of a server
    #[arg(short = 'p', long, value_name = "PORT", default_value_t = 3010)]
    pub port: u16,

    /// Name of the files, instead of one made from the host
    #[arg(long, value_name = "NAME")]
    pub name: Option<String>,

    /// Only requests to this host and its subdomains (repeatable)
    #[arg(long = "domain", value_name = "HOST")]
    pub domains: Vec<String>,

    /// Write over what you changed
    #[arg(long)]
    pub force: bool,

    /// Only say what would be learned
    #[arg(long, conflicts_with = "force")]
    pub dry_run: bool,

    /// Fail when less than this share of the replay is right, such as 0.95
    #[arg(long, value_name = "RATIO")]
    pub fail_under: Option<f64>,

    /// How to print the report
    #[arg(short = 'f', long, value_enum, value_name = "FORMAT", default_value_t = Format::Text)]
    pub format: Format,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Format {
    Text,
    Json,
}

/// `records.ts` and `handlers.ts`, or a mock file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum WrittenAs {
    Ts,
    Yaml,
}

impl From<WrittenAs> for Language {
    fn from(written: WrittenAs) -> Self {
        match written {
            WrittenAs::Ts => Self::TypeScript,
            WrittenAs::Yaml => Self::Yaml,
        }
    }
}

pub async fn execute(args: LearnArgs) -> Result<()> {
    let output = args
        .output
        .unwrap_or_else(|| PathBuf::from(crate::config::mocks_dir()));
    let url = args.recordings.first().and_then(|given| given.to_str());
    if let Some(url) = url.filter(|url| url.starts_with("http://") || url.starts_with("https://")) {
        anyhow::ensure!(
            args.recordings.len() == 1 && !args.dry_run,
            "a server is learned by itself and not with --dry-run: give recordings another time, \
             and they are added"
        );
        #[cfg(feature = "proxy")]
        {
            let options = super::proxy::in_front_of(url, args.port, output, args.written_as)?;
            return Box::pin(super::proxy::run(options)).await;
        }
        #[cfg(not(feature = "proxy"))]
        anyhow::bail!("this build has no proxy to learn {url} with: give it recordings");
    }
    let request = LearnRequest {
        recordings: args.recordings,
        output: (!args.dry_run).then_some(output.clone()),
        name: args.name,
        domains: args.domains,
        language: args.written_as.into(),
        force: args.force,
    };
    let learned = Box::pin(learn_from(&request))
        .await
        .map_err(|error| named(&error))?;
    match args.format {
        Format::Json => println!("{}", serde_json::to_string_pretty(&learned.report)?),
        Format::Text => print(&learned, &output),
    }
    if let Some(wanted) = args.fail_under {
        let share = share_of(&learned.report);
        anyhow::ensure!(
            share >= wanted,
            "{:.1}% of the requests are answered as they were recorded, and {:.1}% have to be",
            share * 100.0,
            wanted * 100.0
        );
    }
    Ok(())
}

#[cfg(feature = "proxy")]
/// Learn from the traffic a proxy recorded in `directory`, this time and before.
pub(crate) async fn after_recording(directory: &Path, language: Language) -> Result<()> {
    let request = LearnRequest {
        recordings: vec![directory.join(RECORDINGS)],
        output: Some(directory.to_path_buf()),
        language,
        ..LearnRequest::default()
    };
    let learned = Box::pin(learn_from(&request))
        .await
        .map_err(|error| named(&error))?;
    print(&learned, directory);
    Ok(())
}

/// The option is what the command line calls it.
fn named(error: &ferrimock::FerrimockError) -> anyhow::Error {
    anyhow::anyhow!(
        "{}",
        error
            .to_string()
            .replace("`force`", "`ferrimock learn --force`")
    )
}

#[allow(clippy::cast_precision_loss, reason = "numbers of requests")]
fn share_of(report: &Report) -> f64 {
    let (right, all) = report.replayed();
    if all == 0 {
        1.0
    } else {
        right as f64 / all as f64
    }
}

fn print(learned: &LearnResult, output: &Path) {
    let report = &learned.report;
    for api in &report.apis {
        let title = match &api.origin {
            Some(origin) => format!("{} ({origin})", api.name),
            None => api.name.clone(),
        };
        crate::say!("{}", ui::header(&title));
        for entity in &api.entities {
            let mut line = format!(
                "{}  {}",
                ui::emphasis(&entity.name),
                ui::count(entity.count, "record")
            );
            if entity.count > entity.records {
                line = format!("{line}, {} of them recorded", entity.records);
            }
            for (field, target) in &entity.links {
                line.push_str(&ui::dim(&format!("  {field}: {target}")));
            }
            crate::say!("{}", ui::list_item(&line));
        }

        for machine in &api.machines {
            crate::say!(
                "{}",
                ui::list_item(&format!(
                    "{}  {}",
                    ui::emphasis(&machine.field),
                    machine.states
                ))
            );
        }

        let (kept, recorded): (Vec<&LearnedOperation>, Vec<&LearnedOperation>) = api
            .operations
            .iter()
            .partition(|operation| operation.answered_by == AnsweredBy::World);
        let sections = [("Remembers", kept), ("Repeats what was recorded", recorded)];
        for (title, operations) in sections {
            if operations.is_empty() {
                continue;
            }
            crate::say!();
            crate::say!("{}", ui::emphasis(title));
            for operation in operations {
                crate::say!("{}", ui::list_item(&line_of(operation)));
            }
        }
        crate::say!();
    }

    let (right, all) = report.replayed();
    crate::say!(
        "{}",
        ui::info(&format!(
            "{right} of {all} requests are answered as they were recorded, {} of them from memory",
            report.remembered()
        ))
    );
    if report.assets > 0 {
        crate::say!(
            "{}",
            ui::dim(&format!(
                "  {} for parts of a page left out",
                ui::count(report.assets, "request")
            ))
        );
    }
    for kept in &learned.kept {
        crate::say!(
            "{}",
            ui::warning(&format!(
                "{}:{} stays as you made it, and was learned otherwise: see report.md",
                kept.file, kept.conflict.line
            ))
        );
    }
    for path in &learned.written {
        crate::say!("{}", ui::success(&ui::path(&path.display().to_string())));
    }
    if !learned.written.is_empty() {
        crate::say!(
            "{}",
            ui::dim(&format!("  ferrimock serve {}", output.display()))
        );
    }
}

fn line_of(operation: &LearnedOperation) -> String {
    let mut line = format!("{:<6} {}", operation.method, operation.path);
    if !operation.query.is_empty() {
        line = format!("{line}?{}", operation.query.join("&"));
    }
    let mut notes = Vec::new();
    if let Some(reason) = &operation.reason {
        notes.push(reason.clone());
    }
    let answerable = operation.requests - operation.refused;
    if operation.right < answerable && operation.answered_by == AnsweredBy::World {
        notes.push(format!("{} of {answerable} as recorded", operation.right));
    }
    if operation.refused > 0 {
        notes.push(format!(
            "{} not kept",
            ui::count(operation.refused, "error")
        ));
    }
    if !notes.is_empty() {
        line.push_str(&ui::dim(&format!("  {}", notes.join("; "))));
    }
    line
}
