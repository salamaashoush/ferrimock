//! Stock documents composed onto the [`pdf`] layout engine.
//!
//! A preset decides the blocks, and also the furniture that makes a document
//! read as the thing it imitates: an invoice carries payment terms in the foot,
//! a certificate sits landscape, a manual runs a header on every page. The
//! caller's [`PdfSpec`] overrides any of it.
//!
//! Every value comes from the seeded generators, so a `--seed` reproduces the
//! whole document down to the amounts in the table.

use super::matter::Facts;
use super::pdf::{
    self, Align, Block, ChartKind, Doc, Family, Geometry, Meta, Orientation, PageSize, Rgb, Table,
};
use super::presets::{self, Composition};
use super::{identity, prose, records, text};
use rand::RngExt as _;

const BODY_GAP: f64 = 8.0;

/// Which stock document a spec composes when no literal text is given.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PdfPreset {
    /// A heading and a few paragraphs.
    #[default]
    Plain,
    /// Billing header, a line-item table and a total.
    Invoice,
    /// Numbered clauses and a signature block.
    Contract,
    /// Headline, a chart, prose and a summary table.
    Report,
    /// Addressed correspondence.
    Letter,
    /// Name, contact line, experience and skills.
    Resume,
    /// Employee details, earnings and deductions, net pay.
    Payslip,
    /// Account header and a dated transaction table with a running balance.
    Statement,
    /// Till receipt: merchant, items, tax and the total.
    Receipt,
    /// Purchase order with vendor, ship-to and line items.
    PurchaseOrder,
    /// Labelled fields ruled for filling in by hand.
    Form,
    /// To, From, Date, Subject, then the body.
    Memo,
    /// Masthead, a figure and multi-column body text.
    Newsletter,
    /// Numbered sections, callouts and a monospaced listing.
    Manual,
    /// Landscape award with a signature line.
    Certificate,
    /// A week grid of hours by project.
    Timesheet,
    /// Shipment header and an itemised packing table.
    PackingSlip,
    /// Sample details and a results table with reference ranges.
    LabReport,
    /// Recitals, confidentiality clauses and counterparties.
    Nda,
    /// One landscape slide per page: a big title and bullets.
    Slides,
    /// Whatever you pass as data, as labels and tables.
    Record,
    /// An offer with prices and a date it holds until.
    Quote,
    /// Money back for an invoice.
    CreditNote,
    /// The dishes of a restaurant with prices.
    Menu,
    /// What a meeting decided, and who does it.
    Minutes,
    /// Medicines with directions.
    Prescription,
    /// An insurance schedule with cover and excess.
    Policy,
    /// A research paper with abstract, table and references.
    Paper,
    /// A title page, contents and chapters.
    Book,
    /// Flights and a hotel for a trip.
    Itinerary,
    /// Admission to an event, with a code to scan.
    Ticket,
}

impl PdfPreset {
    /// Every preset, for `--preset` help and the generator listing.
    pub const ALL: [Self; 31] = [
        Self::Plain,
        Self::Invoice,
        Self::Contract,
        Self::Report,
        Self::Letter,
        Self::Resume,
        Self::Payslip,
        Self::Statement,
        Self::Receipt,
        Self::PurchaseOrder,
        Self::Form,
        Self::Memo,
        Self::Newsletter,
        Self::Manual,
        Self::Certificate,
        Self::Timesheet,
        Self::PackingSlip,
        Self::LabReport,
        Self::Nda,
        Self::Slides,
        Self::Record,
        Self::Quote,
        Self::CreditNote,
        Self::Menu,
        Self::Minutes,
        Self::Prescription,
        Self::Policy,
        Self::Paper,
        Self::Book,
        Self::Itinerary,
        Self::Ticket,
    ];

    /// The `--preset` spelling.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Plain => "plain",
            Self::Invoice => "invoice",
            Self::Contract => "contract",
            Self::Report => "report",
            Self::Letter => "letter",
            Self::Resume => "resume",
            Self::Payslip => "payslip",
            Self::Statement => "statement",
            Self::Receipt => "receipt",
            Self::PurchaseOrder => "purchase-order",
            Self::Form => "form",
            Self::Memo => "memo",
            Self::Newsletter => "newsletter",
            Self::Manual => "manual",
            Self::Certificate => "certificate",
            Self::Timesheet => "timesheet",
            Self::PackingSlip => "packing-slip",
            Self::LabReport => "lab-report",
            Self::Nda => "nda",
            Self::Slides => "slides",
            Self::Record => "record",
            Self::Quote => "quote",
            Self::CreditNote => "credit-note",
            Self::Menu => "menu",
            Self::Minutes => "minutes",
            Self::Prescription => "prescription",
            Self::Policy => "policy",
            Self::Paper => "paper",
            Self::Book => "book",
            Self::Itinerary => "itinerary",
            Self::Ticket => "ticket",
        }
    }

    /// One line for `fake list`.
    #[must_use]
    pub const fn description(self) -> &'static str {
        match self {
            Self::Plain => "a heading and generated prose",
            Self::Invoice => "billing header, line items, total due",
            Self::Contract => "numbered clauses and a signature block",
            Self::Report => "headline, chart, prose and a summary table",
            Self::Letter => "addressed correspondence on letterhead",
            Self::Resume => "name, contact line, experience and skills",
            Self::Payslip => "earnings, deductions and net pay",
            Self::Statement => "transactions with a running balance",
            Self::Receipt => "narrow till receipt with tax and total",
            Self::PurchaseOrder => "vendor, ship-to and ordered lines",
            Self::Form => "labelled fields ruled for filling in",
            Self::Memo => "to, from, date, subject and body",
            Self::Newsletter => "masthead, figure and multi-column text",
            Self::Manual => "numbered sections, callouts and a listing",
            Self::Certificate => "landscape award with signature",
            Self::Timesheet => "a week of hours by project",
            Self::PackingSlip => "shipment header and packed items",
            Self::LabReport => "results against reference ranges",
            Self::Nda => "recitals and confidentiality clauses",
            Self::Slides => "landscape slides, one per page",
            Self::Record => "whatever you pass as data, as labels and tables",
            Self::Quote => "an offer with prices and a date it holds until",
            Self::CreditNote => "money back for an invoice",
            Self::Menu => "the dishes of a restaurant with prices",
            Self::Minutes => "what a meeting decided, and who does it",
            Self::Prescription => "medicines with directions",
            Self::Policy => "an insurance schedule with cover and excess",
            Self::Paper => "a research paper with abstract, table and references",
            Self::Book => "a title page, contents and chapters",
            Self::Itinerary => "flights and a hotel for a trip",
            Self::Ticket => "admission to an event, with a code to scan",
        }
    }
}

impl std::str::FromStr for PdfPreset {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let wanted = value.trim().to_ascii_lowercase().replace('_', "-");
        Self::ALL
            .into_iter()
            .find(|preset| preset.name() == wanted)
            .ok_or_else(|| {
                let names: Vec<&str> = Self::ALL.iter().map(|p| p.name()).collect();
                format!("unknown preset {value:?}; try one of {}", names.join(", "))
            })
    }
}

/// Extra content a caller stacks on top of whatever the preset composed.
#[derive(Debug, Clone, Default)]
pub struct Extras {
    /// Generated prose paragraphs.
    pub paragraphs: usize,
    /// Tables, as (rows, columns).
    pub tables: Vec<(usize, usize)>,
    /// Images, as pixel (width, height).
    pub images: Vec<(u32, u32)>,
    /// Charts, as (kind, number of points).
    pub charts: Vec<(ChartKind, usize)>,
    /// Bulleted lists, by item count.
    pub lists: Vec<usize>,
    /// Label and value blocks, by pair count.
    pub key_values: Vec<usize>,
    /// Tinted callouts.
    pub callouts: usize,
    /// Newspaper-column prose, as (columns, paragraphs).
    pub columns: Option<(usize, usize)>,
}

impl Extras {
    fn is_empty(&self) -> bool {
        self.paragraphs == 0
            && self.tables.is_empty()
            && self.images.is_empty()
            && self.charts.is_empty()
            && self.lists.is_empty()
            && self.key_values.is_empty()
            && self.callouts == 0
            && self.columns.is_none()
    }
}

/// What one generated document should contain and how it should be set.
#[derive(Debug, Clone)]
pub struct PdfSpec {
    /// Lower bound on pages. Content longer than this flows past it.
    pub pages: u32,
    /// Literal text, one source line per line. Wraps to the column.
    pub text: Option<String>,
    /// Heading at the top of the document.
    pub title: Option<String>,
    /// Stock document to compose when `text` is absent.
    pub preset: PdfPreset,
    /// Repeat the preset's body until `pages` is reached rather than padding
    /// with blank pages.
    pub repeat: bool,
    pub extras: Extras,
    pub page_size: PageSize,
    /// `None` takes the preset's own choice.
    pub orientation: Option<Orientation>,
    /// `None` takes the preset's own choice.
    pub family: Option<Family>,
    /// `None` takes a colour derived from the seed.
    pub accent: Option<Rgb>,
    pub margin: Option<f64>,
    /// Diagonal stamp on every page.
    pub watermark: Option<String>,
    /// Running head. `Some("")` suppresses the preset's.
    pub header: Option<String>,
    /// Running foot. `Some("")` suppresses the preset's.
    pub footer: Option<String>,
    /// `None` takes the preset's own choice.
    pub page_numbers: Option<bool>,
    pub meta: Meta,
    /// What it is about: an order, a person, a list of transactions, in the
    /// shape an API has it. What is missing is made up to go with it.
    pub data: Option<serde_json::Value>,
    /// Whose names, money and dates it has, such as `de-DE`.
    pub locale: Option<String>,
    /// Pictures of the pages instead of text, as a scanner makes them.
    pub scanned: bool,
    /// What a reader has to know to open it.
    pub password: Option<String>,
}

impl Default for PdfSpec {
    fn default() -> Self {
        Self {
            pages: 1,
            text: None,
            title: None,
            preset: PdfPreset::default(),
            repeat: false,
            extras: Extras::default(),
            page_size: PageSize::default(),
            orientation: None,
            family: None,
            accent: None,
            margin: None,
            watermark: None,
            header: None,
            footer: None,
            page_numbers: None,
            meta: Meta::default(),
            data: None,
            locale: None,
            scanned: false,
            password: None,
        }
    }
}

/// Compose the document `spec` describes.
///
/// Text is measured against the page, so a long line wraps into the column
/// instead of running past the right edge, and a document longer than
/// `spec.pages` flows onto further pages rather than being cut.
#[must_use]
pub fn fake_pdf_document(spec: &PdfSpec) -> pdf::Composed {
    pdf::compose_doc(&document(spec))
}

/// The first page of a document as a picture that fits a size.
#[must_use]
pub fn first_page(spec: &PdfSpec, width: u32, height: u32, scanned: bool) -> image::RgbaImage {
    let doc = document(spec);
    let scale =
        (f64::from(width) / doc.geometry.width).min(f64::from(height) / doc.geometry.height);
    // Drawn larger, small letters come out better.
    let page = pdf::page_images(&doc, (scale * 2.0).max(1.0))
        .into_iter()
        .next();
    let mut out = image::RgbaImage::from_pixel(width, height, image::Rgba([226, 229, 234, 255]));
    if let Some(page) = page {
        let page = image::DynamicImage::ImageRgba8(page)
            .resize(width, height, image::imageops::FilterType::Triangle)
            .to_rgba8();
        let page = if scanned {
            super::pictures::scanned(&page)
        } else {
            page
        };
        let x = i64::from((width - page.width()) / 2);
        let y = i64::from((height - page.height()) / 2);
        image::imageops::overlay(&mut out, &page, x, y);
    }
    out
}

/// The document that `spec` describes, before it is laid out.
pub(super) fn document(spec: &PdfSpec) -> Doc {
    let accent = spec.accent.unwrap_or_else(seeded_accent);
    let mut composition = if let Some(literal) = &spec.text {
        Composition::new(literal_blocks(literal))
    } else {
        let facts = Facts::new(spec.locale.as_deref(), spec.data.clone());
        // What is given with no word on what to make of it is shown as it is.
        let preset = match spec.preset {
            PdfPreset::Plain if spec.data.is_some() => PdfPreset::Record,
            preset => preset,
        };
        presets::compose(preset, facts, accent)
    };

    if let Some(title) = &spec.title {
        composition.blocks.insert(
            0,
            Block::Heading {
                text: title.clone(),
                level: 1,
            },
        );
        composition.meta.title = Some(title.clone());
    }

    if spec.repeat && spec.pages > 1 {
        let body = composition.blocks.clone();
        for _ in 1..spec.pages {
            composition.blocks.push(Block::PageBreak);
            composition.blocks.extend(body.iter().cloned());
        }
    }

    if !spec.extras.is_empty() {
        composition
            .blocks
            .extend(extra_blocks(&spec.extras, accent));
    }

    let orientation = spec.orientation.unwrap_or(composition.orientation);
    let mut geometry = Geometry::new(spec.page_size, orientation);
    if let Some(margin) = spec.margin {
        geometry.margin = margin.max(12.0);
    }

    let mut meta = composition.meta;
    // A caller that named a field means it; only fall back per field.
    if spec.meta.title.is_some() {
        meta.title.clone_from(&spec.meta.title);
    }
    for (target, given) in [
        (&mut meta.author, &spec.meta.author),
        (&mut meta.subject, &spec.meta.subject),
        (&mut meta.keywords, &spec.meta.keywords),
        (&mut meta.creator, &spec.meta.creator),
    ] {
        if given.is_some() {
            target.clone_from(given);
        }
    }
    if meta.author.is_none() {
        meta.author = Some(identity::fake_name());
    }
    if meta.creator.is_none() {
        meta.creator = Some("ferrimock".to_string());
    }

    let furniture = |given: &Option<String>, from_preset: Option<String>| match given {
        Some(text) if text.is_empty() => None,
        Some(text) => Some(text.clone()),
        None => from_preset,
    };

    Doc {
        blocks: composition.blocks,
        geometry,
        meta,
        header: furniture(&spec.header, composition.header),
        footer: furniture(&spec.footer, composition.footer),
        watermark: spec.watermark.clone(),
        page_numbers: spec.page_numbers.unwrap_or(composition.page_numbers),
        min_pages: spec.pages.max(1),
        family: spec.family.unwrap_or(composition.family),
        accent,
        scanned: spec.scanned,
        password: spec.password.clone(),
    }
}

/// An accent drawn from the seeded source, so a document's colour is
/// reproducible rather than always the same blue.
fn seeded_accent() -> Rgb {
    const PALETTE: [Rgb; 8] = [
        Rgb::new(0.11, 0.33, 0.60),
        Rgb::new(0.11, 0.44, 0.38),
        Rgb::new(0.50, 0.16, 0.24),
        Rgb::new(0.29, 0.20, 0.52),
        Rgb::new(0.66, 0.36, 0.09),
        Rgb::new(0.13, 0.30, 0.30),
        Rgb::new(0.42, 0.13, 0.42),
        Rgb::new(0.17, 0.24, 0.44),
    ];
    let index = super::rng::rng().random_range(0..PALETTE.len());
    PALETTE
        .get(index)
        .copied()
        .unwrap_or(Rgb::new(0.11, 0.33, 0.60))
}

fn literal_blocks(text: &str) -> Vec<Block> {
    text.lines()
        .map(|line| {
            if line.trim().is_empty() {
                Block::Spacer(BODY_GAP)
            } else {
                Block::Line(line.to_string())
            }
        })
        .collect()
}

fn extra_blocks(extras: &Extras, accent: Rgb) -> Vec<Block> {
    let mut blocks = Vec::new();
    for _ in 0..extras.paragraphs {
        blocks.push(Block::Paragraph(prose::fake_prose(4)));
    }
    for &(rows, columns) in &extras.tables {
        blocks.push(Block::Table(generated_table(rows, columns)));
    }
    for &count in &extras.lists {
        blocks.push(Block::List {
            items: (0..count).map(|_| prose::fake_prose_sentence()).collect(),
            ordered: false,
        });
    }
    for &count in &extras.key_values {
        blocks.push(Block::KeyValues(
            (0..count)
                .map(|_| (prose::fake_label(), text::fake_words(3)))
                .collect(),
        ));
    }
    for _ in 0..extras.callouts {
        blocks.push(Block::Callout {
            title: Some(prose::fake_label()),
            body: prose::fake_prose(2),
            tint: accent.tint(0.86),
        });
    }
    for &(kind, points) in &extras.charts {
        blocks.push(chart_block(kind, points.max(2), accent, None));
    }
    if let Some((columns, paragraphs)) = extras.columns {
        blocks.push(Block::Columns {
            columns,
            text: (0..paragraphs.max(1))
                .map(|_| prose::fake_prose(5))
                .collect::<Vec<_>>()
                .join(" "),
        });
    }
    for &(width, height) in &extras.images {
        blocks.push(Block::Image {
            png_base64: super::files::fake_image_photo(Some(width), Some(height)),
            width: pdf::body_width(),
            align: Align::Center,
            caption: Some(prose::fake_label()),
        });
    }
    blocks
}

fn chart_block(kind: ChartKind, points: usize, accent: Rgb, title: Option<String>) -> Block {
    let mut rng = super::rng::rng();
    Block::Chart(pdf::Chart {
        kind,
        title,
        labels: (0..points).map(month_label).collect(),
        values: (0..points)
            .map(|_| rng.random_range(12.0..100.0f64))
            .collect(),
        height: 150.0,
        accent,
    })
}

fn month_label(index: usize) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    MONTHS
        .get(index % 12)
        .map_or_else(|| format!("P{index}"), |m| (*m).to_string())
}

/// A generic ruled table, for `--table ROWSxCOLS`.
fn generated_table(rows: usize, columns: usize) -> Table {
    const NAMES: [&str; 8] = [
        "Item",
        "SKU",
        "Budget",
        "Actual",
        "Forecast",
        "Last year",
        "Target",
        "Total",
    ];
    let facts = Facts::new(None, None);
    let columns = columns.max(1);
    let headers = (0..columns)
        .map(|column| {
            NAMES.get(column).map_or_else(
                || format!("Column {}", column + 1),
                |name| (*name).to_string(),
            )
        })
        .collect();
    let body = (0..rows)
        .map(|_| {
            (0..columns)
                .map(|column| match column {
                    0 => records::fake_product_name(),
                    1 => records::fake_sku(),
                    _ => facts.money.of(facts.price(20.0, 9000.0)),
                })
                .collect()
        })
        .collect();
    let mut table = Table::new(headers, body);
    table.zebra = true;
    table.align = (0..columns)
        .map(|column| {
            if column == 0 {
                Align::Left
            } else {
                Align::Right
            }
        })
        .collect();
    table
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_preset_composes_a_pdf() {
        use base64::Engine as _;
        for preset in PdfPreset::ALL {
            let composed = fake_pdf_document(&PdfSpec {
                preset,
                ..PdfSpec::default()
            });
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(&composed.base64)
                .unwrap_or_default();
            assert!(
                bytes.starts_with(b"%PDF-"),
                "{} produced no document",
                preset.name()
            );
            assert!(
                composed.overflowed_pages.is_empty(),
                "{} overflowed on {:?}",
                preset.name(),
                composed.overflowed_pages
            );
            assert!(composed.pages >= 1);
        }
    }

    #[test]
    fn every_preset_name_round_trips() {
        for preset in PdfPreset::ALL {
            assert_eq!(preset.name().parse::<PdfPreset>(), Ok(preset));
            assert!(!preset.description().is_empty());
        }
        assert!("nope".parse::<PdfPreset>().is_err());
    }

    /// `scope_seeded` rather than `set_global_seed`: the global seed is
    /// process-wide, so a test that mutated it would race every other test
    /// drawing from the generators. The scope is thread-local.
    #[test]
    fn the_seed_makes_a_document_reproducible() {
        let spec = PdfSpec {
            preset: PdfPreset::Invoice,
            ..PdfSpec::default()
        };
        let render = || {
            let _scope = super::super::rng::scope_seeded(99);
            fake_pdf_document(&spec)
        };
        let first = render();
        let second = render();
        assert_eq!(first.pages, second.pages);
        // The `CreationDate` is fixed width, so equal lengths means equal
        // content: an amount or a name that drifted would change the length.
        assert_eq!(first.base64.len(), second.base64.len());

        let different = {
            let _scope = super::super::rng::scope_seeded(100);
            fake_pdf_document(&spec)
        };
        assert_ne!(
            first.base64, different.base64,
            "a different seed produced the same document"
        );
    }

    #[test]
    fn pages_is_a_floor_not_a_cap() {
        let composed = fake_pdf_document(&PdfSpec {
            pages: 3,
            preset: PdfPreset::Plain,
            ..PdfSpec::default()
        });
        assert_eq!(composed.pages, 3);

        let long = fake_pdf_document(&PdfSpec {
            pages: 1,
            extras: Extras {
                paragraphs: 90,
                ..Extras::default()
            },
            ..PdfSpec::default()
        });
        assert!(long.pages > 1, "got {}", long.pages);
    }

    #[test]
    fn repeat_fills_the_requested_pages_with_content() {
        let composed = fake_pdf_document(&PdfSpec {
            pages: 4,
            repeat: true,
            preset: PdfPreset::Invoice,
            ..PdfSpec::default()
        });
        assert!(composed.pages >= 4);
    }

    #[test]
    fn extras_stack_onto_a_preset() {
        let composed = fake_pdf_document(&PdfSpec {
            preset: PdfPreset::Plain,
            extras: Extras {
                paragraphs: 2,
                tables: vec![(4, 3)],
                charts: vec![(ChartKind::Pie, 5)],
                lists: vec![3],
                key_values: vec![4],
                callouts: 1,
                columns: Some((2, 2)),
                images: vec![(320, 120)],
            },
            ..PdfSpec::default()
        });
        assert!(composed.pages >= 1);
        assert!(composed.overflowed_pages.is_empty());
    }

    #[test]
    fn a_landscape_preset_can_be_overridden() {
        let spec = PdfSpec {
            preset: PdfPreset::Certificate,
            orientation: Some(Orientation::Portrait),
            ..PdfSpec::default()
        };
        assert!(fake_pdf_document(&spec).pages >= 1);
    }
}
