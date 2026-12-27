//! Fake PDF generation service — single source of truth for all PDF presets and composition options.

use crate::fake_data::document::{Extras, PdfSpec, fake_pdf_document};
use crate::fake_data::pdf::{ChartKind, Meta, Rgb};
use base64::Engine as _;

/// Input for generating a basic fake PDF (backward-compatible subset).
#[derive(Debug, Clone)]
pub struct FakePdfInput {
    /// Number of pages
    pub pages: u32,
    /// Custom text content
    pub text: Option<String>,
}

impl Default for FakePdfInput {
    fn default() -> Self {
        Self {
            pages: 1,
            text: None,
        }
    }
}

/// Result of basic PDF generation.
#[derive(Debug, Clone)]
pub struct FakePdfResult {
    /// PDF data as base64 string
    pub base64: String,
    /// Raw PDF bytes
    pub bytes: Vec<u8>,
}

/// Full fake PDF composition request.
///
/// Covers presets, page layout, typography, extra blocks (paragraphs, tables,
/// images, charts, lists, key-values, callouts, columns), watermarks,
/// headers/footers, PDF metadata, and batch count.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct FakePdfRequest {
    /// Lower bound on pages; longer content flows past it.
    pub pages: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// One of the preset names in `PdfPreset::ALL` (defaults to `"plain"`).
    pub preset: String,
    /// Repeat the preset body to fill `pages` rather than padding blanks.
    pub repeat: bool,
    pub paragraphs: usize,
    /// Tables to add, each formatted as `ROWSxCOLS`.
    pub tables: Vec<String>,
    /// Images to embed, each formatted as `WIDTHxHEIGHT` in pixels.
    pub images: Vec<String>,
    /// Charts to draw, each formatted as `KIND:POINTS` (e.g. `bar:8`).
    pub charts: Vec<String>,
    /// Bulleted lists, by item count.
    pub lists: Vec<usize>,
    /// Label/value blocks, by pair count.
    #[serde(alias = "key_values")]
    pub key_values: Vec<usize>,
    pub callouts: usize,
    /// Newspaper columns, formatted as `COLUMNSxPARAGRAPHS`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub columns: Option<String>,
    /// Paper size: `a4`, `letter`, `legal`, `a3`, `a5`, or `tabloid`.
    #[serde(alias = "page_size")]
    pub page_size: String,
    /// `portrait` or `landscape`; unset uses the preset's default.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub orientation: Option<String>,
    /// `helvetica`, `times`, or `courier`; unset uses the preset's default.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub font: Option<String>,
    /// Accent colour as hex; unset draws one from the seed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub accent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub margin: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub watermark: Option<String>,
    /// Running header; empty string suppresses the preset's header.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub header: Option<String>,
    /// Running footer; empty string suppresses the preset's footer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub footer: Option<String>,
    #[serde(alias = "no_page_numbers")]
    pub no_page_numbers: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keywords: Option<String>,
    /// What it is about, such as the order that an API answered with. What is
    /// missing is made up to go with it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<serde_json::Value>,
    /// Whose names, money and dates it has, such as `de-DE`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub locale: Option<String>,
    /// Pictures of the pages instead of text, as a scanner makes them.
    pub scanned: bool,
    /// What a reader has to know to open it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    /// Number of documents to compose (clamped to >= 1).
    pub count: usize,
}

impl Default for FakePdfRequest {
    fn default() -> Self {
        Self {
            pages: 1,
            text: None,
            title: None,
            preset: "plain".to_string(),
            repeat: false,
            paragraphs: 0,
            tables: Vec::new(),
            images: Vec::new(),
            charts: Vec::new(),
            lists: Vec::new(),
            key_values: Vec::new(),
            callouts: 0,
            columns: None,
            page_size: "a4".to_string(),
            orientation: None,
            font: None,
            accent: None,
            margin: None,
            watermark: None,
            header: None,
            footer: None,
            no_page_numbers: false,
            author: None,
            subject: None,
            keywords: None,
            data: None,
            locale: None,
            scanned: false,
            password: None,
            count: 1,
        }
    }
}

impl From<FakePdfInput> for FakePdfRequest {
    fn from(input: FakePdfInput) -> Self {
        Self {
            pages: input.pages,
            text: input.text,
            ..Self::default()
        }
    }
}

/// Structured output from composing a PDF document.
#[derive(Debug, Clone)]
pub struct FakePdfOutput {
    /// PDF data as base64 string
    pub base64: String,
    /// Raw PDF bytes
    pub bytes: Vec<u8>,
    /// Rendered page count
    pub pages: u32,
    /// 1-based page numbers where a block overflowed the page height
    pub overflowed_pages: Vec<u32>,
}

/// Parse an `AxB` pair (e.g. `6x3` for tables or `960x280` for images).
pub fn parse_pair(value: &str, flag: &str) -> Result<(u32, u32), crate::FerrimockError> {
    let (left, right) = value
        .split_once(['x', 'X'])
        .ok_or_else(|| crate::mp_err!("--{flag} wants AxB, got {value:?}"))?;
    let parse = |part: &str| {
        part.trim()
            .parse::<u32>()
            .map_err(|_| crate::mp_err!("--{flag} wants numbers, got {value:?}"))
    };
    Ok((parse(left)?, parse(right)?))
}

/// Parse `KIND:POINTS` (e.g. `bar:8`). Point count defaults to 8 when omitted.
pub fn parse_chart(value: &str) -> Result<(ChartKind, usize), crate::FerrimockError> {
    let (kind, points) = value.split_once(':').unwrap_or((value, "8"));
    let kind = kind
        .parse()
        .map_err(|e: String| crate::mp_err!("--chart: {e}"))?;
    let points = points
        .trim()
        .parse::<usize>()
        .map_err(|_| crate::mp_err!("--chart wants KIND:POINTS, got {value:?}"))?;
    Ok((kind, points))
}

fn parse_opt<T>(value: Option<&str>, flag: &str) -> Result<Option<T>, crate::FerrimockError>
where
    T: std::str::FromStr<Err = String>,
{
    value
        .map(str::parse)
        .transpose()
        .map_err(|e: String| crate::mp_err!("--{flag}: {e}"))
}

/// Validate and lower a [`FakePdfRequest`] into a [`PdfSpec`].
pub fn build_spec(request: &FakePdfRequest) -> Result<PdfSpec, crate::FerrimockError> {
    let mut extras = Extras {
        paragraphs: request.paragraphs,
        callouts: request.callouts,
        lists: request.lists.clone(),
        key_values: request.key_values.clone(),
        ..Extras::default()
    };
    for table in &request.tables {
        let (rows, columns) = parse_pair(table, "table")?;
        extras.tables.push((rows as usize, columns as usize));
    }
    for image in &request.images {
        extras.images.push(parse_pair(image, "image")?);
    }
    for chart in &request.charts {
        extras.charts.push(parse_chart(chart)?);
    }
    if let Some(ref columns) = request.columns {
        let (count, paragraphs) = parse_pair(columns, "columns")?;
        extras.columns = Some((count as usize, paragraphs as usize));
    }

    let accent = match &request.accent {
        Some(hex) => Some(
            Rgb::parse(hex)
                .ok_or_else(|| crate::mp_err!("--accent wants a hex colour, got {hex:?}"))?,
        ),
        None => None,
    };

    Ok(PdfSpec {
        pages: request.pages,
        text: request.text.clone(),
        title: request.title.clone(),
        preset: request
            .preset
            .parse()
            .map_err(|e: String| crate::mp_err!("{e}"))?,
        repeat: request.repeat,
        extras,
        page_size: request
            .page_size
            .parse()
            .map_err(|e: String| crate::mp_err!("--page-size: {e}"))?,
        orientation: parse_opt(request.orientation.as_deref(), "orientation")?,
        family: parse_opt(request.font.as_deref(), "font")?,
        accent,
        margin: request.margin,
        watermark: request.watermark.clone(),
        header: request.header.clone(),
        footer: request.footer.clone(),
        page_numbers: request.no_page_numbers.then_some(false),
        meta: Meta {
            title: request.title.clone(),
            author: request.author.clone(),
            subject: request.subject.clone(),
            keywords: request.keywords.clone(),
            creator: None,
        },
        data: request.data.clone(),
        locale: request.locale.clone(),
        scanned: request.scanned,
        password: request.password.clone(),
    })
}

fn compose_from_spec(spec: &PdfSpec) -> Result<FakePdfOutput, crate::FerrimockError> {
    let composed = fake_pdf_document(spec);
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(&composed.base64)
        .map_err(|e| crate::mp_err!("Failed to decode PDF: {e}"))?;
    Ok(FakePdfOutput {
        base64: composed.base64,
        bytes,
        pages: composed.pages,
        overflowed_pages: composed.overflowed_pages,
    })
}

/// Compose a single PDF document from a [`FakePdfRequest`].
pub fn generate_pdf(request: &FakePdfRequest) -> Result<FakePdfOutput, crate::FerrimockError> {
    let spec = build_spec(request)?;
    compose_from_spec(&spec)
}

/// Compose `request.count.max(1)` PDF documents from a [`FakePdfRequest`].
pub fn generate_pdfs(
    request: &FakePdfRequest,
) -> Result<Vec<FakePdfOutput>, crate::FerrimockError> {
    let spec = build_spec(request)?;
    let count = request.count.max(1);
    let mut outputs = Vec::with_capacity(count);
    for _ in 0..count {
        outputs.push(compose_from_spec(&spec)?);
    }
    Ok(outputs)
}

/// Generate a basic fake PDF document from [`FakePdfInput`].
#[allow(clippy::needless_pass_by_value)] // owned input is the service API boundary
pub fn generate(input: FakePdfInput) -> Result<FakePdfResult, crate::FerrimockError> {
    let base64_data = crate::fake_data::fake_pdf(input.text.as_deref(), Some(input.pages));

    let bytes = base64::engine::general_purpose::STANDARD
        .decode(&base64_data)
        .map_err(|e| crate::mp_err!("Failed to decode PDF: {e}"))?;

    Ok(FakePdfResult {
        base64: base64_data,
        bytes,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn generate_pdfs_supports_presets_and_multi_item_composition() {
        let req = FakePdfRequest {
            preset: "report".into(),
            title: Some("Quarterly Review".into()),
            pages: 2,
            paragraphs: 1,
            tables: vec!["3x2".into()],
            charts: vec!["bar:6".into()],
            lists: vec![3],
            key_values: vec![2],
            callouts: 1,
            watermark: Some("DRAFT".into()),
            header: Some("Acme Corp".into()),
            footer: Some("Confidential".into()),
            author: Some("Ferrimock".into()),
            count: 2,
            ..FakePdfRequest::default()
        };

        let docs = generate_pdfs(&req).expect("compose pdf batch");
        assert_eq!(docs.len(), 2);
        for doc in docs {
            assert!(doc.pages >= 2);
            assert!(doc.bytes.starts_with(b"%PDF-"), "expected valid PDF header");
            assert!(!doc.base64.is_empty());
        }
    }

    #[test]
    fn every_preset_generates_a_valid_pdf() {
        for preset in crate::fake_data::document::PdfPreset::ALL {
            let doc = generate_pdf(&FakePdfRequest {
                preset: preset.name().to_string(),
                ..FakePdfRequest::default()
            })
            .expect("preset should generate a PDF");
            assert!(
                doc.bytes.starts_with(b"%PDF-"),
                "preset '{}' did not start with %PDF-",
                preset.name()
            );
        }
    }

    fn made(request: &FakePdfRequest) -> lopdf::Document {
        lopdf::Document::load_mem(&generate_pdf(request).unwrap().bytes).unwrap()
    }

    fn said(document: &lopdf::Document) -> String {
        let pages: Vec<u32> = document.get_pages().keys().copied().collect();
        document.extract_text(&pages).unwrap()
    }

    #[test]
    fn an_invoice_is_about_the_order_it_was_given() {
        let document = made(&FakePdfRequest {
            preset: "invoice".into(),
            data: Some(serde_json::json!({
                "id": "A-1007",
                "createdAt": "2026-11-03T10:00:00Z",
                "customer": { "name": "Ada Example" },
                "currency": "EUR",
                "items": [
                    { "name": "Beans", "quantity": 2, "price": 18.5 },
                    { "name": "Mug", "quantity": 4, "price": 7.25 },
                ],
            })),
            ..FakePdfRequest::default()
        });
        let text = said(&document);
        for held in [
            "A-1007",
            "Ada Example",
            "11/03/2026",
            "Beans",
            "37.00",
            "Mug",
            "29.00",
            "66.00",
        ] {
            assert!(text.contains(held), "{held} is not in {text}");
        }
    }

    #[test]
    fn text_in_any_alphabet_can_be_copied_out_again() {
        let words = "Привет, мир. Zażółć gęślą jaźń. Γειά σου";
        let text = said(&made(&FakePdfRequest {
            text: Some(words.into()),
            ..FakePdfRequest::default()
        }));
        assert!(text.contains(words), "{text}");
    }

    #[test]
    fn a_scanned_document_has_pictures_and_no_text() {
        let document = made(&FakePdfRequest {
            preset: "letter".into(),
            scanned: true,
            ..FakePdfRequest::default()
        });
        assert_eq!(said(&document).trim(), "");
        let page = document.get_pages().values().next().copied().unwrap();
        assert_eq!(document.get_page_images(page).unwrap().len(), 1);
    }

    #[test]
    fn a_password_is_asked_for() {
        let bytes = generate_pdf(&FakePdfRequest {
            password: Some("open sesame".into()),
            ..FakePdfRequest::default()
        });
        let bytes = bytes.unwrap().bytes;
        let open = |password: &str| {
            let options = lopdf::LoadOptions {
                password: Some(password.into()),
                ..lopdf::LoadOptions::default()
            };
            lopdf::Document::load_mem_with_options(&bytes, options)
        };
        assert!(open("wrong").is_err());
        let document = open("open sesame").unwrap();
        assert_eq!(document.get_pages().len(), 1);
    }

    #[test]
    fn a_form_can_be_filled_in() {
        let document = made(&FakePdfRequest {
            preset: "form".into(),
            ..FakePdfRequest::default()
        });
        let form = document.catalog().unwrap().get(b"AcroForm").unwrap();
        let form = document.dereference(form).unwrap().1.as_dict().unwrap();
        assert!(form.get(b"Fields").unwrap().as_array().unwrap().len() > 10);
    }
}
