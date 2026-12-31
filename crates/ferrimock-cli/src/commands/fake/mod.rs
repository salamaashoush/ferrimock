//! Fake data CLI commands: generation, images, PDFs, templates, and HTTP server.

pub(crate) mod data;
#[cfg(feature = "fake-media")]
pub(crate) mod file;
#[cfg(feature = "fake-media")]
pub(crate) mod image;
#[cfg(feature = "fake-media")]
mod media;
#[cfg(feature = "fake-media")]
pub(crate) mod pdf;
pub(crate) mod preview;
pub(crate) mod server;

use clap::{Args, Subcommand, ValueEnum};

use super::mocks::TextOrJson;
#[cfg(feature = "fake-media")]
pub use media::{FakeAnyFileArgs, FakeImageArgs, FakePdfArgs, FileArgs, ImageFormat};

/// Fake values, images, PDFs, files and templates
///
/// The same generators templates use. `--seed` makes them repeatable.
#[derive(Args, Debug, Clone)]
pub struct FakeCommand {
    #[command(subcommand)]
    pub action: FakeAction,
}

#[derive(Subcommand, Debug, Clone)]
pub enum FakeAction {
    Data(Box<FakeDataArgs>),
    #[cfg(feature = "fake-media")]
    Image(Box<FakeImageArgs>),
    #[cfg(feature = "fake-media")]
    Pdf(Box<FakePdfArgs>),
    #[cfg(feature = "fake-media")]
    File(Box<FakeAnyFileArgs>),

    /// Render a template as a mock would
    ///
    /// Examples:
    ///   ferrimock fake render '{"name": "{{ fake_name() }}"}' -n 3
    ///   ferrimock fake render @user.json.tera --context '{"captures": {"id": "42"}}'
    #[command(verbatim_doc_comment)]
    Render {
        /// Template, or `@FILE`
        #[arg(value_name = "TEMPLATE")]
        template: String,

        /// What the template can use, as JSON
        #[arg(long, value_name = "JSON")]
        context: Option<String>,

        /// Times to render it
        #[arg(short = 'n', long, value_name = "N", default_value_t = 1)]
        count: usize,

        /// How to print the result
        #[arg(short = 'f', long, value_enum, default_value_t)]
        format: TextOrJson,
    },

    /// List the generators
    List {
        /// Only generators with this in their name
        #[arg(value_name = "SEARCH")]
        search: Option<String>,

        /// Only this category
        #[arg(long, value_name = "NAME")]
        category: Option<String>,

        /// Add descriptions and examples
        #[arg(short = 'l', long)]
        long: bool,

        /// How to print the result
        #[arg(short = 'f', long, value_enum, default_value_t)]
        format: TextOrJson,
    },

    /// Answer requests for fake data over HTTP
    Serve {
        /// Port to listen on
        #[arg(short = 'p', long, value_name = "PORT", default_value_t = 3005)]
        port: u16,

        /// Address to listen on
        #[arg(long, value_name = "HOST", default_value = "127.0.0.1")]
        host: String,

        /// Let web pages of other origins call it
        #[arg(long)]
        cors: bool,

        /// Print a line for every request
        #[arg(long)]
        log: bool,

        /// Open it in the browser
        #[arg(long)]
        open: bool,
    },
}

/// How to print fake values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, ValueEnum)]
pub enum DataFormat {
    #[default]
    Text,
    Json,
    Csv,
}

/// Print fake values
///
/// Examples:
///   ferrimock fake data email -n 5
///   ferrimock fake data price --min 10 --max 500 -f json
///   ferrimock fake list
/// `locale=de-DE`, or `rows=5`, which is a number.
fn argument(text: &str) -> Result<(String, serde_json::Value), String> {
    let (name, value) = text
        .split_once('=')
        .ok_or_else(|| format!("`{text}` is not NAME=VALUE"))?;
    let says = serde_json::from_str(value).ok();
    let says = says.filter(|says: &serde_json::Value| !says.is_object());
    Ok((name.to_owned(), says.unwrap_or_else(|| value.into())))
}

#[derive(Args, Debug, Clone)]
#[command(verbatim_doc_comment)]
pub struct FakeDataArgs {
    /// Generator, such as `email`; `ferrimock fake list` has them all
    #[arg(value_name = "GENERATOR")]
    pub generator: String,

    /// Values to print
    #[arg(short = 'n', long, value_name = "N", default_value_t = 1)]
    pub count: usize,

    /// Smallest number
    #[arg(long, value_name = "N")]
    pub min: Option<f64>,

    /// Largest number
    #[arg(long, value_name = "N")]
    pub max: Option<f64>,

    /// Words in a text
    #[arg(long, value_name = "N")]
    pub words: Option<usize>,

    /// Characters in a token
    #[arg(long, value_name = "N")]
    pub length: Option<usize>,

    /// Any other argument of the generator, such as `locale=de-DE`
    #[arg(long = "with", value_name = "NAME=VALUE", value_parser = argument)]
    pub with: Vec<(String, serde_json::Value)>,

    /// Copy it to the clipboard as well
    #[arg(long)]
    pub copy: bool,

    /// How to print the result
    #[arg(short = 'f', long, value_enum, default_value_t)]
    pub format: DataFormat,
}

/// Execute fake command
pub async fn execute(cmd: FakeCommand) -> anyhow::Result<()> {
    use crate::ops::fake as ops;
    match cmd.action {
        FakeAction::Data(args) => ops::data(&ops::Data {
            generator: args.generator,
            count: args.count,
            min: args.min,
            max: args.max,
            words: args.words,
            length: args.length,
            with: args.with.into_iter().collect(),
            format: match args.format {
                DataFormat::Text => "text",
                DataFormat::Json => "json",
                DataFormat::Csv => "csv",
            }
            .to_string(),
            copy: args.copy,
        }),
        #[cfg(feature = "fake-media")]
        FakeAction::Image(args) => {
            let named = args.file.output.as_deref().and_then(ImageFormat::of);
            let format = args.format.or(named).unwrap_or_default();
            let (width, height) = args.size.unwrap_or_else(|| {
                ferrimock::services::fake_image::size_of(&args.kind, None, None)
            });
            ops::image(&ops::Image {
                kind: args.kind,
                width,
                height,
                bg_color: args.background,
                text_color: args.text_color,
                text: args.text,
                initials: args.initials,
                start: args.from,
                end: args.to,
                direction: args.direction,
                format: format.name().to_string(),
                quality: args.quality,
                colored: args.colored,
                octaves: args.octaves,
                cells: args.cells,
                rows: args.rows,
                style: args.style,
                title: args.title,
                data: args.data,
                points: args.points,
                seed: args.subject,
                dark: args.dark,
                output: args.file.output,
                base64: args.file.base64,
                data_uri: args.file.data_uri,
                count: args.file.count,
                open: args.file.open,
            })
        }
        #[cfg(feature = "fake-media")]
        FakeAction::Pdf(args) => {
            let args = *args;
            ops::pdf(&ops::Pdf {
                preset: args.preset,
                pages: args.pages,
                repeat: args.repeat,
                title: args.title,
                text: args.text,
                paragraphs: args.paragraphs,
                tables: args.table,
                charts: args.chart,
                images: args.image,
                lists: args.list,
                key_values: args.fields,
                callouts: args.callouts,
                columns: args.columns,
                page_size: args.paper,
                orientation: args.orientation,
                font: args.font,
                accent: args.accent,
                margin: args.margin,
                watermark: args.watermark,
                header: args.header,
                footer: args.footer,
                no_page_numbers: args.no_page_numbers,
                author: args.author,
                subject: args.subject,
                keywords: args.keywords,
                data: args.data,
                locale: args.locale,
                scanned: args.scanned,
                password: args.password,
                output: args.file.output,
                base64: args.file.base64,
                data_uri: args.file.data_uri,
                count: args.file.count,
                open: args.file.open,
            })
        }
        #[cfg(feature = "fake-media")]
        FakeAction::File(args) => {
            let args = *args;
            let request = ferrimock::services::fake_file::FakeFileRequest {
                name: args.name,
                about: args.about,
                title: args.title,
                text: args.text,
                data: args.data,
                locale: args.locale,
                rows: args.rows,
                seconds: args.seconds,
                width: args.size.map(|(width, _)| width),
                height: args.size.map(|(_, height)| height),
                files: args.contains,
                bytes: args.bytes,
                fault: args.fault,
            };
            ops::file(
                &request,
                &ops::Target {
                    output: args.file.output,
                    count: args.file.count,
                    base64: args.file.base64,
                    data_uri: args.file.data_uri,
                    open: args.file.open,
                },
            )
        }
        FakeAction::Render {
            template,
            context,
            count,
            format,
        } => {
            let (template, file) = match template.strip_prefix('@') {
                Some(file) => (None, Some(file.to_string())),
                None => (Some(template), None),
            };
            ops::preview(ops::Preview {
                template,
                file,
                context,
                count,
                format: format.as_str().to_string(),
            })
            .await
        }
        FakeAction::List {
            search,
            category,
            long,
            format,
        } => ops::list(&ops::ListGenerators {
            category,
            search,
            verbose: long,
            format: format.as_str().to_string(),
        }),
        FakeAction::Serve {
            port,
            host,
            cors,
            log,
            open,
        } => {
            ops::serve(ops::Server {
                port,
                host,
                cors,
                open,
                verbose: log,
            })
            .await
        }
    }
}
