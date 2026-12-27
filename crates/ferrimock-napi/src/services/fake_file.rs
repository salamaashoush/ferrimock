use ferrimock::services::fake_file::{FakeFileRequest, generate_file};
use napi::bindgen_prelude::*;
use napi_derive::napi;

#[napi(object, namespace = "services")]
pub struct JsFakeFileInput {
    /// Its name, which says the format and mostly also what it is: `invoice.docx`,
    /// `orders.xlsx`, `backup.zip`.
    pub name: String,
    /// What it is about where the name does not say: a preset of a PDF, the subject of a
    /// table, the kind of an image, `melody` or `noise`.
    pub about: Option<String>,
    pub title: Option<String>,
    /// The words of a document.
    pub text: Option<String>,
    /// What it is made of: an order for an invoice, records for a table, events for a calendar.
    #[napi(ts_type = "unknown")]
    pub data: Option<serde_json::Value>,
    /// Whose names, money and dates it has, such as `"de-DE"`.
    pub locale: Option<String>,
    /// Rows, events, contacts, points or lines.
    pub rows: Option<u32>,
    /// How long a recording is.
    pub seconds: Option<f64>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    /// The names of the files in an archive, or that a message brings.
    pub files: Option<Vec<String>>,
    /// The exact size. The file still opens.
    pub bytes: Option<u32>,
    /// What is wrong with it.
    #[napi(ts_type = "'truncated' | 'corrupt' | 'empty'")]
    pub fault: Option<String>,
}

#[napi(object, namespace = "services")]
pub struct JsFakeFile {
    pub name: String,
    pub mime_type: String,
    pub bytes: Buffer,
}

/// A file of any format, by its name.
#[napi(namespace = "services")]
pub fn fake_file(input: JsFakeFileInput) -> Result<JsFakeFile> {
    let file = generate_file(&FakeFileRequest {
        name: input.name,
        about: input.about,
        title: input.title,
        text: input.text,
        data: input.data,
        locale: input.locale,
        rows: input.rows.map(|rows| rows as usize),
        seconds: input.seconds,
        width: input.width,
        height: input.height,
        files: input.files.unwrap_or_default(),
        bytes: input.bytes.map(|bytes| bytes as usize),
        fault: input.fault,
    })
    .map_err(|e| Error::from_reason(e.to_string()))?;
    Ok(JsFakeFile {
        name: file.name,
        mime_type: file.mime_type,
        bytes: file.bytes.into(),
    })
}
