use ferrimock::services::fake_pdf::{FakePdfRequest, generate_pdfs};
use napi::bindgen_prelude::*;
use napi_derive::napi;

#[napi(object, namespace = "services")]
#[derive(Default)]
pub struct JsFakePdfInput {
    /// Lower bound on pages; longer content flows past it.
    pub pages: Option<u32>,
    pub text: Option<String>,
    pub title: Option<String>,
    /// Document preset (e.g. `"plain"`, `"invoice"`, `"contract"`, `"report"`, etc.).
    pub preset: Option<String>,
    /// Repeat the preset body to fill `pages` rather than padding blanks.
    pub repeat: Option<bool>,
    pub paragraphs: Option<u32>,
    /// Tables to add, each formatted as `ROWSxCOLS` (e.g. `"6x3"`).
    pub tables: Option<Vec<String>>,
    /// Images to embed, each formatted as `WIDTHxHEIGHT` in pixels.
    pub images: Option<Vec<String>>,
    /// Charts to draw, each formatted as `KIND:POINTS` (e.g. `"bar:8"`).
    pub charts: Option<Vec<String>>,
    /// Bulleted lists, by item count.
    pub lists: Option<Vec<u32>>,
    /// Label/value blocks, by pair count.
    pub key_values: Option<Vec<u32>>,
    pub callouts: Option<u32>,
    /// Newspaper columns, formatted as `COLUMNSxPARAGRAPHS`.
    pub columns: Option<String>,
    /// Paper size: `"a4"`, `"letter"`, `"legal"`, `"a3"`, `"a5"`, or `"tabloid"`.
    pub page_size: Option<String>,
    /// `"portrait"` or `"landscape"`; unset uses the preset's default.
    pub orientation: Option<String>,
    /// `"helvetica"`, `"times"`, or `"courier"`; unset uses the preset's default.
    pub font: Option<String>,
    /// Accent colour as hex (e.g. `"#2563EB"`).
    pub accent: Option<String>,
    pub margin: Option<f64>,
    pub watermark: Option<String>,
    /// Running header; empty string suppresses the preset's header.
    pub header: Option<String>,
    /// Running footer; empty string suppresses the preset's footer.
    pub footer: Option<String>,
    pub no_page_numbers: Option<bool>,
    pub author: Option<String>,
    pub subject: Option<String>,
    pub keywords: Option<String>,
    /// What it is about, such as the order that an API answered with.
    #[napi(ts_type = "unknown")]
    pub data: Option<serde_json::Value>,
    /// Whose names, money and dates it has, such as `"de-DE"`.
    pub locale: Option<String>,
    /// Pictures of the pages instead of text, as a scanner makes them.
    pub scanned: Option<bool>,
    /// What a reader has to know to open it.
    pub password: Option<String>,
    /// Number of documents to compose (clamped to >= 1).
    pub count: Option<u32>,
}

#[napi(object, namespace = "services")]
pub struct JsFakePdfItem {
    pub base64: String,
    pub pages: u32,
    pub overflowed_pages: Vec<u32>,
}

#[napi(object, namespace = "services")]
pub struct JsFakePdfResult {
    pub base64: String,
    pub pages: u32,
    pub overflowed_pages: Vec<u32>,
    /// All composed PDFs (`length === Math.max(1, count ?? 1)`).
    pub items: Vec<JsFakePdfItem>,
}

fn build_request(input: JsFakePdfInput) -> FakePdfRequest {
    let defaults = FakePdfRequest::default();
    FakePdfRequest {
        pages: input.pages.unwrap_or(defaults.pages),
        text: input.text,
        title: input.title,
        preset: input.preset.unwrap_or(defaults.preset),
        repeat: input.repeat.unwrap_or(defaults.repeat),
        paragraphs: input.paragraphs.map_or(defaults.paragraphs, |v| v as usize),
        tables: input.tables.unwrap_or(defaults.tables),
        images: input.images.unwrap_or(defaults.images),
        charts: input.charts.unwrap_or(defaults.charts),
        lists: input.lists.map_or(defaults.lists, |v| {
            v.into_iter().map(|n| n as usize).collect()
        }),
        key_values: input.key_values.map_or(defaults.key_values, |v| {
            v.into_iter().map(|n| n as usize).collect()
        }),
        callouts: input.callouts.map_or(defaults.callouts, |v| v as usize),
        columns: input.columns,
        page_size: input.page_size.unwrap_or(defaults.page_size),
        orientation: input.orientation,
        font: input.font,
        accent: input.accent,
        margin: input.margin,
        watermark: input.watermark,
        header: input.header,
        footer: input.footer,
        no_page_numbers: input.no_page_numbers.unwrap_or(defaults.no_page_numbers),
        author: input.author,
        subject: input.subject,
        keywords: input.keywords,
        data: input.data,
        locale: input.locale,
        scanned: input.scanned.unwrap_or(defaults.scanned),
        password: input.password,
        count: input.count.map_or(defaults.count, |c| (c as usize).max(1)),
    }
}

#[napi(namespace = "services")]
pub fn fake_pdf(input: Option<JsFakePdfInput>) -> Result<JsFakePdfResult> {
    let req = build_request(input.unwrap_or_default());
    let outputs = generate_pdfs(&req).map_err(|e| Error::from_reason(e.to_string()))?;
    let first = outputs
        .first()
        .ok_or_else(|| Error::from_reason("No PDF generated"))?;
    let base64 = first.base64.clone();
    let pages = first.pages;
    let overflowed_pages = first.overflowed_pages.clone();
    let items = outputs
        .into_iter()
        .map(|o| JsFakePdfItem {
            base64: o.base64,
            pages: o.pages,
            overflowed_pages: o.overflowed_pages,
        })
        .collect();

    Ok(JsFakePdfResult {
        base64,
        pages,
        overflowed_pages,
        items,
    })
}

#[napi(namespace = "services")]
pub fn fake_pdfs(input: Option<JsFakePdfInput>) -> Result<Vec<JsFakePdfItem>> {
    let req = build_request(input.unwrap_or_default());
    let outputs = generate_pdfs(&req).map_err(|e| Error::from_reason(e.to_string()))?;
    Ok(outputs
        .into_iter()
        .map(|o| JsFakePdfItem {
            base64: o.base64,
            pages: o.pages,
            overflowed_pages: o.overflowed_pages,
        })
        .collect())
}
