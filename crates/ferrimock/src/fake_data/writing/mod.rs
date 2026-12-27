//! Files of every kind that somebody downloads, attaches or uploads.
//!
//! What a file is about comes from the same facts as a PDF, so that an invoice
//! says the same as a Word document, a page or an e-mail. The name says most of
//! it already: `invoice.docx` is an invoice, and one for Word.

mod markup;
mod moving;
mod notes;
mod office;
mod pieces;
mod sheet;
mod size;
mod zip;

use serde_json::Value;

use super::document::{PdfPreset, PdfSpec, document};
use super::matter::Facts;
use super::pdf::{Doc, Rgb};
use super::pictures;
use crate::FerrimockError;
use crate::services::fake_image::{self, FakeImageRequest};

pub use sheet::SUBJECTS;
pub use size::FAULTS;

/// Every format by its extension, with its media type and what it is.
pub const FORMATS: [(&str, &str, &str); 43] = [
    ("pdf", "application/pdf", "document"),
    (
        "docx",
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "document for Word",
    ),
    (
        "odt",
        "application/vnd.oasis.opendocument.text",
        "document for LibreOffice",
    ),
    ("rtf", "application/rtf", "document for any word processor"),
    ("html", "text/html", "document as a web page"),
    ("md", "text/markdown", "document in Markdown"),
    ("txt", "text/plain", "document as plain text"),
    ("epub", "application/epub+zip", "document as an e-book"),
    (
        "pptx",
        "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        "document as slides for PowerPoint",
    ),
    (
        "xlsx",
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "table for Excel, with formats, filters and sums",
    ),
    ("csv", "text/csv", "table with commas"),
    ("tsv", "text/tab-separated-values", "table with tabs"),
    ("json", "application/json", "table as JSON"),
    (
        "ndjson",
        "application/x-ndjson",
        "table as a line of JSON for each row",
    ),
    ("yaml", "application/yaml", "table as YAML"),
    ("xml", "application/xml", "table as XML"),
    (
        "sql",
        "application/sql",
        "table as SQL that makes and fills it",
    ),
    ("png", "image/png", "image"),
    ("jpeg", "image/jpeg", "image"),
    ("webp", "image/webp", "image"),
    ("gif", "image/gif", "image"),
    ("bmp", "image/bmp", "image"),
    ("ico", "image/x-icon", "image, in the sizes of an icon"),
    ("svg", "image/svg+xml", "image as a drawing"),
    (
        "wav",
        "audio/wav",
        "sound: a melody, a tone, noise or silence",
    ),
    (
        "mp3",
        "audio/mpeg",
        "sound that is silent, with title, artist and cover",
    ),
    ("mp4", "video/mp4", "film with its title and a clock"),
    ("mov", "video/quicktime", "film with its title and a clock"),
    ("ics", "text/calendar", "events for a calendar"),
    ("vcf", "text/vcard", "contacts for an address book"),
    ("eml", "message/rfc822", "message, with attachments"),
    ("srt", "application/x-subrip", "subtitles"),
    ("vtt", "text/vtt", "subtitles for the web"),
    ("geojson", "application/geo+json", "places on a map"),
    (
        "kml",
        "application/vnd.google-earth.kml+xml",
        "places on a map",
    ),
    ("gpx", "application/gpx+xml", "way that somebody went"),
    ("log", "text/plain", "requests to a web server"),
    ("zip", "application/zip", "archive of other files"),
    ("tar", "application/x-tar", "archive of other files"),
    ("tgz", "application/gzip", "archive of other files"),
    ("gz", "application/gzip", "one other file, packed"),
    ("bin", "application/octet-stream", "random bytes"),
    ("env", "text/plain", "settings of an application"),
];

/// What is asked of a file.
#[derive(Debug, Clone, Default)]
pub struct Asked {
    pub name: String,
    pub about: Option<String>,
    pub title: Option<String>,
    pub text: Option<String>,
    pub data: Option<Value>,
    pub locale: Option<String>,
    pub rows: Option<usize>,
    pub seconds: Option<f64>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub files: Vec<String>,
    pub bytes: Option<usize>,
    pub fault: Option<String>,
}

pub struct Made {
    pub name: String,
    pub media: &'static str,
    pub bytes: Vec<u8>,
}

/// As long as somebody waits for, and as large as fits in memory many times.
const MOST_SECONDS: f64 = 600.0;
const MOST_ROWS: usize = 1_000_000;
const MOST_BYTES: usize = 1 << 30;

fn known(extension: &str) -> Option<&'static (&'static str, &'static str, &'static str)> {
    let extension = extension.to_ascii_lowercase();
    let name = match extension.as_str() {
        "jpg" => "jpeg",
        "htm" => "html",
        "yml" => "yaml",
        "jsonl" => "ndjson",
        "markdown" => "md",
        "text" => "txt",
        other => other,
    };
    FORMATS.iter().find(|(known, ..)| *known == name)
}

/// The format of a name, and what comes before it.
fn parted(
    name: &str,
) -> Result<(&str, &'static (&'static str, &'static str, &'static str)), FerrimockError> {
    let file = name.rsplit(['/', '\\']).next().unwrap_or(name);
    if let Some(stem) = file.strip_suffix(".tar.gz")
        && let Some(format) = known("tgz")
    {
        return Ok((stem, format));
    }
    let (stem, extension) = file.rsplit_once('.').unwrap_or(("", file));
    known(extension)
        .map(|format| (stem, format))
        .ok_or_else(|| {
            let all: Vec<&str> = FORMATS.iter().map(|(name, ..)| *name).collect();
            crate::mp_err!("no format {extension:?}. Available: {}", all.join(", "))
        })
}

/// The one of `names` that a file name has in it: `march-invoice-7` is an invoice.
fn named<'n>(stem: &str, names: impl Iterator<Item = &'n str>) -> Option<&'n str> {
    let stem = stem.to_ascii_lowercase().replace(['_', ' ', '.'], "-");
    let stem = format!("-{stem}-");
    names
        .filter(|name| {
            let one = name.strip_suffix('s').unwrap_or(name);
            stem.contains(&format!("-{name}-")) || stem.contains(&format!("-{one}-"))
        })
        .max_by_key(|name| name.len())
}

/// Presets go by more names than one.
fn preset_of(stem: &str) -> Option<PdfPreset> {
    const OTHERS: [(&str, &str); 8] = [
        ("cv", "resume"),
        ("po", "purchase-order"),
        ("bill", "invoice"),
        ("presentation", "slides"),
        ("deck", "slides"),
        ("agreement", "contract"),
        ("article", "paper"),
        ("novel", "book"),
    ];
    let other = named(stem, OTHERS.iter().map(|(name, _)| *name));
    let other = other.and_then(|name| OTHERS.iter().find(|(known, _)| *known == name));
    let name = named(stem, PdfPreset::ALL.iter().map(|preset| preset.name()))
        .or_else(|| other.map(|(_, name)| *name))?;
    name.parse().ok()
}

fn capital(words: &str) -> String {
    let mut letters = words.chars();
    letters.next().map_or_else(String::new, |first| {
        first.to_uppercase().collect::<String>() + letters.as_str()
    })
}

impl Asked {
    fn document(&self, stem: &str, usual: PdfPreset) -> Result<Doc, FerrimockError> {
        let preset = match &self.about {
            Some(about) => about.parse().map_err(|e: String| crate::mp_err!("{e}"))?,
            None => preset_of(stem).unwrap_or(usual),
        };
        Ok(document(&PdfSpec {
            preset,
            text: self.text.clone(),
            title: self.title.clone(),
            data: self.data.clone(),
            locale: self.locale.clone(),
            ..PdfSpec::default()
        }))
    }

    fn picture(&self, stem: &str, format: &str) -> Result<Vec<u8>, FerrimockError> {
        let kinds = || fake_image::IMAGE_TYPES.iter().map(|(name, _)| *name);
        // A style is enough: `sea.jpg` is a photo of it.
        let styled = pictures::KINDS.iter().find_map(|(kind, styles)| {
            let style = named(stem, styles.iter().copied())?;
            Some(((*kind).to_string(), Some(style.to_string())))
        });
        let kind = self
            .about
            .clone()
            .or_else(|| named(stem, kinds()).map(ToString::to_string));
        let (kind, style) = match (kind, styled) {
            (Some(kind), Some((of, style))) if kind == of => (kind, style),
            (Some(kind), _) => (kind, None),
            (None, Some(styled)) => styled,
            (None, None) if format == "ico" => ("logo".into(), None),
            (None, None) => ("photo".into(), None),
        };
        let (width, height) = fake_image::size_of(&kind, self.width, self.height);
        let mut request = FakeImageRequest {
            image_type: kind,
            style,
            width,
            height,
            image_format: format.into(),
            text: self.text.clone(),
            title: self.title.clone(),
            data: self.data.clone(),
            ..FakeImageRequest::default()
        };
        let most = self.bytes.unwrap_or(usize::MAX);
        let is_free = self.width.is_none() && self.height.is_none();
        loop {
            let image = fake_image::generate_one(&request)?;
            // Who says how many bytes and not how many pixels gets fewer of those.
            if image.bytes.len() <= most || !is_free || request.width.min(request.height) < 32 {
                return Ok(image.bytes);
            }
            request.width = request.width * 7 / 10;
            request.height = request.height * 7 / 10;
        }
    }

    /// A message, which is a letter, or goes with the bill that it brings.
    fn message(&self, stem: &str, titled: &dyn Fn() -> String) -> Result<Vec<u8>, FerrimockError> {
        let mut own = self.clone();
        let facts = Facts::new(self.locale.as_deref(), self.data.clone());
        let mut subject = None;
        let mut brings: &[&str] = &[];
        let bill = match preset_of(stem) {
            Some(PdfPreset::Invoice) => {
                brings = &["invoice.pdf"];
                Some(("invoice", "INV", "is due on"))
            }
            Some(PdfPreset::Quote) => {
                brings = &["quote.pdf"];
                Some(("quote", "Q", "holds until"))
            }
            Some(PdfPreset::Contract) => {
                brings = &["contract.pdf"];
                None
            }
            _ => None,
        };
        if let Some((what, prefix, until)) = bill {
            let order = facts.order(prefix, 2, 6);
            let (buyer, seller) = (&order.buyer.name, &order.seller.name);
            let (number, total) = (&order.number, facts.money.of(order.total));
            let (issued, due) = (facts.long(order.issued), facts.long(order.due));
            own.text = self.text.clone().or_else(|| {
                Some(format!(
                    "Dear {buyer},\n\nPlease find {what} {number} of {issued} attached. It comes to {total}, and {until} {due}.\n\nKind regards\n\n{seller}"
                ))
            });
            subject = Some(format!("{} {number} from {seller}", capital(what)));
            // The bill has to say the same, so it is about this order.
            own.data = Some(order.data(facts.money.code()));
        }
        let files = own.others(brings)?;
        own.title = None;
        let doc = own.document("letter", PdfPreset::Letter)?;
        let subject = self
            .title
            .clone()
            .or_else(|| notes::title_of(&facts))
            .or(subject)
            .unwrap_or_else(titled);
        let files: Vec<notes::Attached> = files
            .into_iter()
            .map(|made| (made.name, made.media, made.bytes))
            .collect();
        let facts = Facts::new(own.locale.as_deref(), own.data.clone());
        let (plain, html) = (markup::plain(&doc), markup::html(&doc));
        Ok(notes::eml(&facts, &plain, &html, &subject, &files).into_bytes())
    }

    /// The files in an archive or a message: those asked for, or what `stem` suggests.
    fn others(&self, usual: &[&str]) -> Result<Vec<Made>, FerrimockError> {
        let names: Vec<String> = if self.files.is_empty() {
            usual.iter().map(|name| (*name).to_string()).collect()
        } else {
            self.files.clone()
        };
        names
            .into_iter()
            .map(|name| {
                let (_, (format, ..)) = parted(&name)?;
                if matches!(*format, "zip" | "tar" | "tgz" | "eml") {
                    crate::mp_bail!("{name}: an archive does not go into another one");
                }
                make(&Self {
                    name: name.clone(),
                    data: self.data.clone(),
                    locale: self.locale.clone(),
                    rows: self.rows,
                    ..Self::default()
                })
                .map(|made| Made { name, ..made })
            })
            .collect()
    }
}

pub fn make(asked: &Asked) -> Result<Made, FerrimockError> {
    let (stem, (format, media, _)) = parted(&asked.name)?;
    let rows = asked.rows.unwrap_or(match *format {
        "ics" | "geojson" | "kml" => 8,
        "vcf" => 1,
        "gpx" => 120,
        _ => 40,
    });
    if rows > MOST_ROWS {
        crate::mp_bail!("a file has at most {MOST_ROWS} rows");
    }
    let seconds = asked.seconds.unwrap_or(3.0);
    if !(0.1..=MOST_SECONDS).contains(&seconds) {
        crate::mp_bail!("a recording has between 0.1 and {MOST_SECONDS} seconds");
    }
    if asked.bytes.is_some_and(|bytes| bytes > MOST_BYTES) {
        crate::mp_bail!("a file has at most {MOST_BYTES} bytes");
    }
    let facts = || Facts::new(asked.locale.as_deref(), asked.data.clone());
    let titled = || {
        let words = stem.replace(['-', '_'], " ");
        let words = (!words.is_empty()).then(|| capital(&words));
        asked
            .title
            .clone()
            .or(words)
            .unwrap_or_else(|| "Untitled".into())
    };
    let bytes = match *format {
        "pdf" => {
            let doc = asked.document(stem, PdfPreset::Plain)?;
            let coded = super::pdf::compose_doc(&doc).base64;
            base64::Engine::decode(&base64::engine::general_purpose::STANDARD, coded)
                .map_err(|e| crate::mp_err!("a PDF that is no base64: {e}"))?
        }
        "docx" | "odt" | "rtf" | "html" | "md" | "txt" => {
            let doc = asked.document(stem, PdfPreset::Plain)?;
            let day = facts().today;
            match *format {
                "docx" => office::docx(&doc, day),
                "odt" => office::odt(&doc, day),
                "rtf" => markup::rtf(&doc).into_bytes(),
                "html" => markup::html(&doc).into_bytes(),
                "md" => markup::markdown(&doc).into_bytes(),
                _ => markup::plain(&doc).into_bytes(),
            }
        }
        "epub" => markup::epub(&asked.document(stem, PdfPreset::Book)?, facts().today),
        "pptx" => office::pptx(&asked.document(stem, PdfPreset::Slides)?, facts().today),
        "xlsx" | "csv" | "tsv" | "json" | "ndjson" | "yaml" | "xml" | "sql" => {
            let facts = facts();
            let subject = match &asked.about {
                Some(about) => Some(
                    SUBJECTS
                        .into_iter()
                        .find(|known| known == about)
                        .ok_or_else(|| {
                            crate::mp_err!(
                                "no table of {about:?}. Available: {}",
                                SUBJECTS.join(", ")
                            )
                        })?,
                ),
                None => named(stem, SUBJECTS.into_iter()),
            };
            let sheets = sheet::sheets(&facts, subject, asked.rows);
            if let Some(text) = sheet::written(format, &sheets) {
                text.into_bytes()
            } else {
                let accent = pieces::hex(Rgb::new(0.12, 0.31, 0.47));
                sheet::xlsx(&sheets, &facts, &titled(), &accent)
            }
        }
        "png" | "jpeg" | "webp" | "gif" | "bmp" | "ico" | "svg" => asked.picture(stem, format)?,
        "wav" => {
            let styles = ["melody", "tone", "noise", "silence"];
            let style = asked
                .about
                .as_deref()
                .or_else(|| named(stem, styles.into_iter()));
            let style = style.unwrap_or("melody");
            if !styles.contains(&style) {
                crate::mp_bail!("no sound of {style:?}. Available: {}", styles.join(", "));
            }
            moving::wav(seconds, style)
        }
        "mp3" => {
            let facts = facts();
            let artist = facts
                .text(&["artist", "author"])
                .unwrap_or_else(|| facts.person());
            let title = facts.text(&["title", "name"]).unwrap_or_else(titled);
            let album = facts.text(&["album"]).unwrap_or_else(|| title.clone());
            moving::mp3(seconds, &title, &artist, &album)
        }
        "mp4" | "mov" => {
            let size = (asked.width.unwrap_or(480), asked.height.unwrap_or(270));
            if size.0.max(size.1) > 1920 {
                crate::mp_bail!("a film is at most 1920 pixels wide and high");
            }
            moving::mp4(seconds, size, &titled(), &facts(), *format == "mov")
        }
        "ics" => notes::ics(&facts(), rows).into_bytes(),
        "vcf" => notes::vcf(&facts(), rows).into_bytes(),
        "eml" => asked.message(stem, &titled)?,
        "srt" | "vtt" => notes::subtitles(&facts(), rows, *format == "vtt").into_bytes(),
        "geojson" => notes::geojson(&facts(), rows).into_bytes(),
        "kml" => notes::kml(&facts(), rows).into_bytes(),
        "gpx" => notes::gpx(&facts(), rows).into_bytes(),
        "log" => notes::log(&facts(), rows).into_bytes(),
        "zip" | "tar" | "tgz" => {
            let files = asked.others(&["invoice.pdf", "orders.xlsx", "photo.jpg", "readme.txt"])?;
            let day = facts().today;
            let moment = jiff::tz::Offset::UTC
                .to_timestamp(day.at(9, 0, 0, 0))
                .map_or(0, jiff::Timestamp::as_second);
            if *format == "zip" {
                let mut zip = zip::Zip::new(day);
                for file in &files {
                    zip.add(&file.name, &file.bytes);
                }
                zip.finish()
            } else {
                let files: Vec<(String, Vec<u8>)> = files
                    .into_iter()
                    .map(|file| (file.name, file.bytes))
                    .collect();
                let tar = zip::tar(&files, moment);
                if *format == "tar" {
                    tar
                } else {
                    zip::gzip(&format!("{stem}.tar"), &tar, moment)
                }
            }
        }
        "gz" => {
            // `orders.csv.gz` has `orders.csv` in it.
            let inner = if stem.contains('.') {
                stem.to_string()
            } else {
                "requests.log".into()
            };
            let made = asked.others(&[inner.as_str()])?;
            let made = made
                .into_iter()
                .next()
                .ok_or_else(|| crate::mp_err!("nothing to pack"))?;
            zip::gzip(&made.name, &made.bytes, 0)
        }
        "bin" => {
            let mut held = vec![0; asked.bytes.unwrap_or(1024)];
            rand::Rng::fill_bytes(&mut super::rng::rng(), &mut held);
            held
        }
        _ => {
            let word = super::fake_alphanumeric(40);
            format!("NODE_ENV=production\nPORT=8080\nLOG_LEVEL=info\nDATABASE_URL=postgres://app@db.example.com:5432/app\nAPI_TOKEN={word}\n").into_bytes()
        }
    };
    let bytes = match asked.bytes {
        Some(size) => size::padded(format, bytes, size)?,
        None => bytes,
    };
    let bytes = match &asked.fault {
        Some(fault) => size::broken(bytes, fault)?,
        None => bytes,
    };
    let name = asked.name.rsplit(['/', '\\']).next().unwrap_or(&asked.name);
    let name = if stem.is_empty() {
        format!("{}.{format}", asked.about.as_deref().unwrap_or("file"))
    } else {
        name.to_string()
    };
    Ok(Made { name, media, bytes })
}
