//! Fake files of every format: documents, tables, sound, film, calendars, archives.

use base64::Engine as _;
use serde_json::Value;

use crate::fake_data::writing::{self, Asked};

/// The formats that a file can have, by extension, with what each one is.
#[must_use]
pub fn file_formats() -> Vec<(&'static str, &'static str)> {
    writing::FORMATS
        .iter()
        .map(|(name, _, about)| (*name, *about))
        .collect()
}

/// What a table can be about.
pub const TABLE_SUBJECTS: [&str; 7] = writing::SUBJECTS;

/// What can be wrong with a file: see [`FakeFileRequest::fault`].
pub const FILE_FAULTS: [&str; 3] = writing::FAULTS;

/// A file, and what it is about.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct FakeFileRequest {
    /// Its name, which says the format and mostly also what it is: `invoice.docx`,
    /// `orders.xlsx`, `backup.zip`. `docx` alone will do.
    pub name: String,
    /// What it is about where the name does not say: a preset of a PDF, the subject
    /// of a table, the kind of an image, `melody` or `noise`.
    pub about: Option<String>,
    pub title: Option<String>,
    /// The words of a document.
    pub text: Option<String>,
    /// What it is made of: an order for an invoice, records for a table, events for a
    /// calendar.
    pub data: Option<Value>,
    /// Whose names, money and dates it has, such as `de-DE`.
    pub locale: Option<String>,
    /// Rows, events, contacts, points or lines.
    pub rows: Option<usize>,
    /// How long a recording is.
    pub seconds: Option<f64>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    /// The names of the files in an archive, or that a message brings.
    pub files: Vec<String>,
    /// The exact size. The file still opens.
    pub bytes: Option<usize>,
    /// `truncated`, `corrupt` or `empty`.
    pub fault: Option<String>,
}

#[derive(Debug, Clone)]
pub struct FakeFile {
    pub name: String,
    pub mime_type: String,
    pub bytes: Vec<u8>,
}

impl FakeFile {
    #[must_use]
    pub fn base64(&self) -> String {
        base64::engine::general_purpose::STANDARD.encode(&self.bytes)
    }

    #[must_use]
    pub fn data_uri(&self) -> String {
        format!("data:{};base64,{}", self.mime_type, self.base64())
    }
}

/// Make the file that `request` describes.
pub fn generate_file(request: &FakeFileRequest) -> Result<FakeFile, crate::FerrimockError> {
    let made = writing::make(&Asked {
        name: request.name.clone(),
        about: request.about.clone(),
        title: request.title.clone(),
        text: request.text.clone(),
        data: request.data.clone().filter(|data| !data.is_null()),
        locale: request.locale.clone(),
        rows: request.rows,
        seconds: request.seconds,
        width: request.width,
        height: request.height,
        files: request.files.clone(),
        bytes: request.bytes,
        fault: request.fault.clone(),
    })?;
    Ok(FakeFile {
        name: made.name,
        mime_type: made.media.to_string(),
        bytes: made.bytes,
    })
}

/// The request in the arguments of `fake_file(…)`.
pub fn request_from(
    args: &crate::template::fake_data::Args,
) -> Result<FakeFileRequest, crate::FerrimockError> {
    let held: serde_json::Map<String, Value> = args
        .iter()
        .filter(|(_, value)| !value.is_null())
        .map(|(name, value)| {
            // A template writes `5.0` where it calculated.
            let whole = value
                .as_f64()
                .filter(|number| name != "seconds" && number.fract() == 0.0)
                .and_then(|number| format!("{number:.0}").parse::<u64>().ok());
            (
                name.clone(),
                whole.map_or_else(|| value.clone(), Value::from),
            )
        })
        .collect();
    let request: FakeFileRequest = serde_json::from_value(Value::Object(held))
        .map_err(|e| crate::mp_err!("arguments of a file: {e}"))?;
    if request.name.is_empty() {
        crate::mp_bail!("a file needs a name, such as `invoice.docx`");
    }
    Ok(request)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use std::io::Read as _;

    use serde_json::json;

    use super::*;

    fn made(name: &str, args: Value) -> Result<FakeFile, crate::FerrimockError> {
        let mut args: crate::template::fake_data::Args = serde_json::from_value(args).unwrap();
        args.insert("name".into(), name.into());
        generate_file(&request_from(&args)?)
    }

    fn text(name: &str, args: Value) -> String {
        String::from_utf8(made(name, args).unwrap().bytes).unwrap()
    }

    /// A part of a zip, found by the header in front of it.
    fn part(zip: &[u8], name: &str) -> String {
        let at = zip
            .windows(name.len())
            .position(|held| held == name.as_bytes())
            .unwrap();
        let number =
            |from: usize| u32::from_le_bytes(zip[from..from + 4].try_into().unwrap()) as usize;
        let packed = &zip[at + name.len()..];
        let packed = &packed[..number(at - 30 + 18)];
        let mut out = String::new();
        flate2::read::DeflateDecoder::new(packed)
            .read_to_string(&mut out)
            .unwrap();
        out
    }

    fn order() -> Value {
        json!({ "data": {
            "id": "A-1007", "customer": { "name": "Ada Łukasz" }, "currency": "EUR",
            "items": [{ "name": "Beans & more", "quantity": 2, "price": 18.5 }],
        }})
    }

    #[test]
    fn every_format_is_made() {
        for (format, _) in file_formats() {
            let file = made(&format!("some.{format}"), json!({})).unwrap();
            assert!(file.bytes.len() > 100, "{format}");
            assert_eq!(file.name, format!("some.{format}"));
        }
    }

    #[test]
    fn a_file_has_the_size_that_is_asked_for() {
        for (format, _) in file_formats() {
            let name = format!("some.{format}");
            for size in [400_000, 400_001, 1_234_567] {
                let file = made(&name, json!({ "bytes": size })).unwrap();
                assert_eq!(file.bytes.len(), size, "{format}");
                if matches!(format, "png" | "jpeg" | "webp" | "gif" | "bmp") {
                    image::load_from_memory(&file.bytes).unwrap();
                }
                if format == "pdf" {
                    lopdf::Document::load_mem(&file.bytes).unwrap();
                }
            }
        }
        let small = made("some.pdf", json!({ "bytes": 10 })).unwrap_err();
        assert!(small.to_string().contains("more than 10"));
    }

    #[test]
    fn an_invoice_says_the_same_in_every_format() {
        for (name, inside) in [
            ("invoice.docx", "word/document.xml"),
            ("invoice.odt", "content.xml"),
            ("invoice.pptx", "ppt/slides/slide1.xml"),
        ] {
            let held = part(&made(name, order()).unwrap().bytes, inside);
            for said in ["A-1007", "Ada Łukasz", "Beans &amp; more"] {
                assert!(held.contains(said), "{said} is not in {name}: {held}");
            }
        }
        for name in ["invoice.html", "invoice.md", "invoice.txt"] {
            let held = text(name, order());
            assert!(held.contains("A-1007") && held.contains("37.00"), "{held}");
        }
        assert!(text("invoice.rtf", order()).contains("Ada \\u321?ukasz"));
    }

    #[test]
    fn a_message_agrees_with_the_bill_that_it_brings() {
        let mail = text("invoice.eml", json!({}));
        let coded = |after: &str| {
            let held = mail.split(after).nth(1).unwrap();
            let held = held.split("\r\n\r\n").nth(1).unwrap();
            let held: String = held.split("\r\n--").next().unwrap().split("\r\n").collect();
            base64::engine::general_purpose::STANDARD
                .decode(held)
                .unwrap()
        };
        let body = String::from_utf8(coded("text/plain")).unwrap();
        let bill = lopdf::Document::load_mem(&coded("application/pdf;")).unwrap();
        let bill = bill.extract_text(&[1]).unwrap();
        let number = body
            .split_whitespace()
            .find(|word| word.starts_with("INV-"));
        assert!(bill.contains(number.unwrap()), "{body}\n{bill}");
        assert!(mail.contains(number.unwrap()));
    }

    #[test]
    fn a_table_is_made_of_the_records_it_was_given() {
        let args = || {
            json!({ "data": [
                { "sku": "A-1", "price": 2.5, "note": "say \"hi\", now" },
                { "sku": "B-2", "price": 4, "made": "2026-03-01" },
            ]})
        };
        assert_eq!(
            text("things.csv", args()),
            "sku,price,note,made\r\nA-1,2.50,\"say \"\"hi\"\", now\",\r\nB-2,4.00,,2026-03-01\r\n"
        );
        assert!(text("things.sql", args()).contains("\"price\" NUMERIC(12, 2)"));
        let sheet = part(
            &made("things.xlsx", args()).unwrap().bytes,
            "xl/worksheets/sheet1.xml",
        );
        // The first of March 2026 is day 46082 to Excel.
        assert!(
            sheet.contains("<c r=\"D3\" s=\"3\"><v>46082</v></c>"),
            "{sheet}"
        );
    }

    #[test]
    fn what_is_wrong_with_a_file_is_wrong_with_it() {
        let opens = |fault: Value| {
            let file = made("photo.png", json!({ "fault": fault })).unwrap();
            image::load_from_memory(&file.bytes).is_ok()
        };
        assert!(opens(Value::Null));
        for fault in FILE_FAULTS {
            assert!(!opens(fault.into()), "{fault}");
        }
        let corrupt = made("photo.png", json!({ "fault": "corrupt" })).unwrap();
        assert!(corrupt.bytes.starts_with(b"\x89PNG"));
    }

    #[test]
    fn a_name_says_what_a_file_is_about() {
        assert!(text("our_customers-2026.csv", json!({ "rows": 3 })).starts_with("id,name,email"));
        assert_eq!(
            text("customers.csv", json!({ "rows": 3 })).lines().count(),
            4
        );
        assert!(text("march-cv.md", json!({})).contains("Experience"));
        let unknown = made("model.psd", json!({})).unwrap_err().to_string();
        assert!(unknown.contains("psd") && unknown.contains("docx"));
        assert!(made("a.zip", json!({ "files": ["b.zip"] })).is_err());
        assert!(made("a.csv", json!({ "rowz": 3 })).is_err());
    }

    #[test]
    fn the_seed_makes_a_file_the_same() {
        for name in [
            "report.docx",
            "orders.xlsx",
            "clip.mp4",
            "backup.zip",
            "book.epub",
        ] {
            let once = || {
                let _seeded = crate::fake_data::rng::scope_seeded(9);
                made(name, json!({ "seconds": 0.5 })).unwrap().bytes
            };
            assert!(once() == once(), "{name}");
        }
    }
}
