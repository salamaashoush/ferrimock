//! The options of `fake image`, `fake pdf` and `fake file`.

use clap::{Args, ValueEnum, ValueHint};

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
    Webp,
    Gif,
    Bmp,
    Ico,
    Svg,
}

impl ImageFormat {
    pub(super) const fn name(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpeg",
            Self::Webp => "webp",
            Self::Gif => "gif",
            Self::Bmp => "bmp",
            Self::Ico => "ico",
            Self::Svg => "svg",
        }
    }

    /// The format that a file name asks for.
    pub(super) fn of(file: &str) -> Option<Self> {
        let extension = std::path::Path::new(file).extension()?.to_str()?;
        let extension = extension.to_ascii_lowercase();
        let name = if extension == "jpg" {
            "jpeg"
        } else {
            extension.as_str()
        };
        Self::value_variants()
            .iter()
            .copied()
            .find(|format| format.name() == name)
    }
}

/// JSON, or `@FILE` with it, or `-` for what is piped in.
fn json(raw: &str) -> Result<serde_json::Value, String> {
    let text = match raw.strip_prefix('@') {
        Some(file) => {
            std::fs::read_to_string(file).map_err(|e| format!("could not read {file}: {e}"))?
        }
        None if raw == "-" => {
            std::io::read_to_string(std::io::stdin()).map_err(|e| e.to_string())?
        }
        None => raw.to_string(),
    };
    serde_json::from_str(&text).map_err(|e| format!("not JSON: {e}"))
}

/// Write an image
///
/// Examples:
///   ferrimock fake image photo --size 1200x800 -o hero.png
///   ferrimock fake image avatar --initials AL --size 128 -o ada.png
///   ferrimock fake image screenshot --style login --dark --size 1440x900 -o app.jpg
///   ferrimock fake image chart --style donut --data '{"North": 12, "South": 30}' -o share.svg
#[derive(Args, Debug, Clone)]
#[command(verbatim_doc_comment)]
pub struct FakeImageArgs {
    /// photo, person, product, logo, screenshot, chart, map, qr and more; `ferrimock fake list --category image`
    #[arg(value_name = "KIND", default_value = "placeholder")]
    pub kind: String,

    /// Size in pixels, as `800x600` or `256` [default: what suits the kind]
    #[arg(long, value_name = "WxH", value_parser = size)]
    pub size: Option<(u32, u32)>,

    /// Format [default: from the file name, then png]
    #[arg(short = 'f', long, value_enum)]
    pub format: Option<ImageFormat>,

    /// JPEG quality, 1 to 100
    #[arg(long, value_name = "N", default_value_t = 85)]
    pub quality: u8,

    /// Which one of its kind, such as `sea` of a photo; an unknown one lists them
    #[arg(long, value_name = "NAME", help_heading = "Content")]
    pub style: Option<String>,

    /// Heading: chart, screenshot, banner, diagram
    #[arg(long, value_name = "TEXT", help_heading = "Content")]
    pub title: Option<String>,

    /// Numbers of a chart, or what a document is about: JSON, `@FILE`, or `-` for stdin
    #[arg(long, value_name = "JSON", value_parser = json, help_heading = "Content")]
    pub data: Option<serde_json::Value>,

    /// Text on it, or the name of whom or what it is of; what a qr or barcode says
    #[arg(long, value_name = "TEXT", help_heading = "Content")]
    pub text: Option<String>,

    /// Letters: avatar
    #[arg(long, value_name = "LETTERS", help_heading = "Content")]
    pub initials: Option<String>,

    /// Background, as `#1e293b`
    #[arg(long, value_name = "COLOR", help_heading = "Content")]
    pub background: Option<String>,

    /// Color of the text, or the leading color of what is drawn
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

    /// Dark: screenshot, chart, map, logo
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
///   curl -s localhost:3000/orders/42 | ferrimock fake pdf invoice --data - -o 42.pdf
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

    /// What it is about, such as an order of your API: JSON, `@FILE`, or `-` for stdin
    #[arg(long, value_name = "JSON", value_parser = json, help_heading = "Content")]
    pub data: Option<serde_json::Value>,

    /// Whose names, money and dates it has, such as `de-DE`
    #[arg(long, value_name = "LOCALE", help_heading = "Content")]
    pub locale: Option<String>,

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

    /// Pictures of the pages instead of text, as a scanner makes them
    #[arg(long, help_heading = "Layout")]
    pub scanned: bool,

    /// Leave page numbers out
    #[arg(long, help_heading = "Layout")]
    pub no_page_numbers: bool,

    /// Password that opens it
    #[arg(long, value_name = "TEXT", help_heading = "Document information")]
    pub password: Option<String>,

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

/// Write a file of any format
///
/// The name says what it is: `invoice.docx` is an invoice for Word.
///
/// Examples:
///   ferrimock fake file orders.xlsx --rows 500
///   ferrimock fake file invoice.eml --data @order.json
///   ferrimock fake file photo.jpg --bytes 5MB
///   ferrimock fake file backup.zip --contains report.pdf --contains orders.csv
///   ferrimock fake file clip.mp4 --seconds 5 --fault truncated
#[derive(Args, Debug, Clone)]
#[command(verbatim_doc_comment)]
pub struct FakeAnyFileArgs {
    /// Name with its extension; `ferrimock fake list --category file` has the formats
    #[arg(value_name = "NAME")]
    pub name: String,

    /// What it is about where the name does not say, such as `invoice`, `customers` or `sea`
    #[arg(long, value_name = "WHAT", help_heading = "Content")]
    pub about: Option<String>,

    /// Heading
    #[arg(long, value_name = "TEXT", help_heading = "Content")]
    pub title: Option<String>,

    /// Text of your own
    #[arg(long, value_name = "TEXT", help_heading = "Content")]
    pub text: Option<String>,

    /// What it is made of, such as an order or a list of records: JSON, `@FILE`, or `-` for stdin
    #[arg(long, value_name = "JSON", value_parser = json, help_heading = "Content")]
    pub data: Option<serde_json::Value>,

    /// Whose names, money and dates it has, such as `de-DE`
    #[arg(long, value_name = "LOCALE", help_heading = "Content")]
    pub locale: Option<String>,

    /// Rows of a table, events, contacts, points or lines
    #[arg(long, value_name = "N", help_heading = "Content")]
    pub rows: Option<usize>,

    /// Length of a recording
    #[arg(long, value_name = "N", help_heading = "Content")]
    pub seconds: Option<f64>,

    /// Size of an image or a film in pixels, as `800x600` or `256`
    #[arg(long, value_name = "WxH", value_parser = size, help_heading = "Content")]
    pub size: Option<(u32, u32)>,

    /// Name of a file in the archive, or that the message brings (repeatable)
    #[arg(long, value_name = "NAME", help_heading = "Content")]
    pub contains: Vec<String>,

    /// Exact size of the file, which still opens, such as `5MB` or `10KiB`
    #[arg(long, value_name = "SIZE", value_parser = super::file::size, help_heading = "For tests of uploads")]
    pub bytes: Option<usize>,

    /// What is wrong with it
    #[arg(long, value_name = "WHAT", value_parser = ferrimock::services::fake_file::FILE_FAULTS, help_heading = "For tests of uploads")]
    pub fault: Option<String>,

    #[command(flatten)]
    pub file: FileArgs,
}
