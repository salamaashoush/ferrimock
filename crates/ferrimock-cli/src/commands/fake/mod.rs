//! Fake data CLI commands: generation, images, PDFs, templates, and HTTP server.

pub(crate) mod data;
pub(crate) mod image;
pub(crate) mod pdf;
pub(crate) mod preview;
pub(crate) mod server;

use clap::{Args, Subcommand, ValueEnum, ValueHint};

use super::mocks::TextOrJson;

/// Fake values, images, PDFs and templates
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
    Image(Box<FakeImageArgs>),
    Pdf(Box<FakePdfArgs>),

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

/// Where a generated file goes. The same for images and PDFs.
#[derive(Args, Debug, Clone)]
#[command(next_help_heading = "Output")]
pub struct FileArgs {
    /// File to write; with `-n`, put `%n` where the number goes
    #[arg(short = 'o', long, value_name = "FILE", value_hint = ValueHint::FilePath)]
    pub output: Option<String>,

    /// Files to write
    #[arg(short = 'n', long, value_name = "N", default_value_t = 1)]
    pub count: usize,

    /// Print it as base64 instead
    #[arg(long, conflicts_with = "data_uri")]
    pub base64: bool,

    /// Print it as a `data:` URI instead
    #[arg(long)]
    pub data_uri: bool,

    /// Open it when done
    #[arg(long)]
    pub open: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, ValueEnum)]
pub enum ImageFormat {
    #[default]
    Png,
    Jpeg,
}

/// Write an image
///
/// Examples:
///   ferrimock fake image photo --size 1200x800 -o hero.png
///   ferrimock fake image avatar --initials AL --size 128 -o ada.png
///   ferrimock fake image screenshot --dark --size 1440x900 -o app.jpg
#[derive(Args, Debug, Clone)]
#[command(verbatim_doc_comment)]
pub struct FakeImageArgs {
    /// placeholder, avatar, identicon, photo, screenshot, chart, qr and more; `ferrimock fake list --category image`
    #[arg(value_name = "KIND", default_value = "placeholder")]
    pub image_type: String,

    /// Size in pixels, as `800x600` or `256`
    #[arg(long, value_name = "WxH", default_value = "200", value_parser = size)]
    pub size: (u32, u32),

    /// Format [default: from the file name, then png]
    #[arg(short = 'f', long, value_enum)]
    pub format: Option<ImageFormat>,

    /// JPEG quality, 1 to 100
    #[arg(long, value_name = "N", default_value_t = 85)]
    pub quality: u8,

    /// Text on it: placeholder, text; what a qr or barcode says
    #[arg(long, value_name = "TEXT", help_heading = "Content")]
    pub text: Option<String>,

    /// Letters: avatar
    #[arg(long, value_name = "LETTERS", help_heading = "Content")]
    pub initials: Option<String>,

    /// Background, as `#1e293b`
    #[arg(long, value_name = "COLOR", help_heading = "Content")]
    pub background: Option<String>,

    /// Text color
    #[arg(long, value_name = "COLOR", help_heading = "Content")]
    pub text_color: Option<String>,

    /// First color: gradient
    #[arg(long, value_name = "COLOR", help_heading = "Content")]
    pub from: Option<String>,

    /// Last color: gradient
    #[arg(long, value_name = "COLOR", help_heading = "Content")]
    pub to: Option<String>,

    /// Direction: gradient, stripes
    #[arg(long, value_name = "WAY", default_value = "horizontal", value_parser = ["horizontal", "vertical", "diagonal"], help_heading = "Content")]
    pub direction: String,

    /// Shape: chart
    #[arg(long, value_name = "SHAPE", value_parser = ["bar", "line", "area"], help_heading = "Content")]
    pub shape: Option<String>,

    /// Points of a chart, digits of a barcode
    #[arg(long, value_name = "N", help_heading = "Content")]
    pub points: Option<u32>,

    /// Cells: qr, heatmap, identicon, scan
    #[arg(long, value_name = "N", help_heading = "Content")]
    pub cells: Option<u32>,

    /// Rows: heatmap
    #[arg(long, value_name = "N", help_heading = "Content")]
    pub rows: Option<u32>,

    /// Detail: plasma
    #[arg(long, value_name = "N", help_heading = "Content")]
    pub octaves: Option<u32>,

    /// What it stands for, so that the same name gives the same picture: identicon
    #[arg(long = "for", value_name = "NAME", help_heading = "Content")]
    pub subject: Option<String>,

    /// Dark: screenshot
    #[arg(long, help_heading = "Content")]
    pub dark: bool,

    /// In color: noise
    #[arg(long, help_heading = "Content")]
    pub colored: bool,

    #[command(flatten)]
    pub file: FileArgs,
}

/// `800x600`, or `256` for a square.
fn size(raw: &str) -> Result<(u32, u32), String> {
    let (width, height) = raw.split_once('x').unwrap_or((raw, raw));
    match (width.parse(), height.parse()) {
        (Ok(width), Ok(height)) if width > 0 && height > 0 => Ok((width, height)),
        _ => Err("expected a size such as `800x600` or `256`".to_string()),
    }
}

/// Write a PDF
///
/// Examples:
///   ferrimock fake pdf invoice -o invoice.pdf
///   ferrimock fake pdf report --pages 4 --chart bar:8 --watermark DRAFT -o report.pdf
#[derive(Args, Debug, Clone)]
#[command(verbatim_doc_comment)]
pub struct FakePdfArgs {
    /// invoice, contract, report, resume and more; `ferrimock fake list --category pdf`
    #[arg(value_name = "KIND", default_value = "plain")]
    pub preset: String,

    /// Pages it has at least
    #[arg(long, value_name = "N", default_value_t = 1)]
    pub pages: u32,

    /// Repeat the content to fill them, instead of adding empty ones
    #[arg(long)]
    pub repeat: bool,

    /// Heading
    #[arg(long, value_name = "TEXT", help_heading = "Content")]
    pub title: Option<String>,

    /// Text of your own
    #[arg(long, value_name = "TEXT", help_heading = "Content")]
    pub text: Option<String>,

    /// Paragraphs to add
    #[arg(long, value_name = "N", default_value_t = 0, help_heading = "Content")]
    pub paragraphs: usize,

    /// Table to add (repeatable)
    #[arg(long, value_name = "ROWSxCOLS", help_heading = "Content")]
    pub table: Vec<String>,

    /// Chart to add, such as `bar:8` (repeatable)
    #[arg(long, value_name = "SHAPE:POINTS", help_heading = "Content")]
    pub chart: Vec<String>,

    /// Image to add (repeatable)
    #[arg(long, value_name = "WxH", help_heading = "Content")]
    pub image: Vec<String>,

    /// List to add, by number of items (repeatable)
    #[arg(long, value_name = "N", help_heading = "Content")]
    pub list: Vec<usize>,

    /// Labels with values to add, by number (repeatable)
    #[arg(long, value_name = "N", help_heading = "Content")]
    pub fields: Vec<usize>,

    /// Callouts to add
    #[arg(long, value_name = "N", default_value_t = 0, help_heading = "Content")]
    pub callouts: usize,

    /// Text in columns to add
    #[arg(long, value_name = "COLSxPARAGRAPHS", help_heading = "Content")]
    pub columns: Option<String>,

    /// Paper
    #[arg(long, value_name = "SIZE", default_value = "a4", value_parser = ["a3", "a4", "a5", "letter", "legal", "tabloid"], help_heading = "Layout")]
    pub paper: String,

    /// Which way the paper lies [default: what suits the kind]
    #[arg(long, value_name = "WAY", value_parser = ["portrait", "landscape"], help_heading = "Layout")]
    pub orientation: Option<String>,

    /// Font
    #[arg(long, value_name = "NAME", value_parser = ["helvetica", "times", "courier"], help_heading = "Layout")]
    pub font: Option<String>,

    /// Color of headings and lines
    #[arg(long, value_name = "COLOR", help_heading = "Layout")]
    pub accent: Option<String>,

    /// Margin in points
    #[arg(long, value_name = "N", help_heading = "Layout")]
    pub margin: Option<f64>,

    /// Text across every page
    #[arg(long, value_name = "TEXT", help_heading = "Layout")]
    pub watermark: Option<String>,

    /// Line at the top of every page; empty for none
    #[arg(long, value_name = "TEXT", help_heading = "Layout")]
    pub header: Option<String>,

    /// Line at the bottom of every page; empty for none
    #[arg(long, value_name = "TEXT", help_heading = "Layout")]
    pub footer: Option<String>,

    /// Leave page numbers out
    #[arg(long, help_heading = "Layout")]
    pub no_page_numbers: bool,

    /// Author in the document information
    #[arg(long, value_name = "NAME", help_heading = "Document information")]
    pub author: Option<String>,

    /// Subject in the document information
    #[arg(long, value_name = "TEXT", help_heading = "Document information")]
    pub subject: Option<String>,

    /// Keywords in the document information
    #[arg(long, value_name = "WORDS", help_heading = "Document information")]
    pub keywords: Option<String>,

    #[command(flatten)]
    pub file: FileArgs,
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
        FakeAction::Image(args) => {
            let is_jpeg = match args.format {
                Some(format) => format == ImageFormat::Jpeg,
                None => args.file.output.as_deref().is_some_and(|file| {
                    let file = file.to_ascii_lowercase();
                    std::path::Path::new(&file).extension().is_some_and(|e| {
                        e.eq_ignore_ascii_case("jpg") || e.eq_ignore_ascii_case("jpeg")
                    })
                }),
            };
            ops::image(&ops::Image {
                image_type: args.image_type,
                width: args.size.0,
                height: args.size.1,
                bg_color: args.background,
                text_color: args.text_color,
                text: args.text,
                initials: args.initials,
                start: args.from,
                end: args.to,
                direction: args.direction,
                format: if is_jpeg { "jpeg" } else { "png" }.to_string(),
                quality: args.quality,
                colored: args.colored,
                octaves: args.octaves,
                cells: args.cells,
                rows: args.rows,
                kind: args.shape,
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
                output: args.file.output,
                base64: args.file.base64,
                data_uri: args.file.data_uri,
                count: args.file.count,
                open: args.file.open,
            })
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
