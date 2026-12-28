//! Files as answers, the same on every host.
//!
//! A mock's `file:` is one file, held in memory or left on the disk if it is
//! large, or a whole folder. This decides what a request gets of it: all of it,
//! the part that `Range` asks for, or word that it has not changed. A host that
//! can stream reads the part itself, and any other has it read here.

use std::borrow::Cow;
use std::hash::Hasher as _;
use std::ops::Range;
use std::path::{Component, Path, PathBuf};

use bytes::Bytes;
use http::{HeaderMap, StatusCode, header};
use rustc_hash::{FxHashMap, FxHasher};

use crate::types::{BodySource, DynamicResponse, UrlPattern};

/// More than this stays on the disk, and is read when somebody asks for it.
pub const LARGE: u64 = 16 * 1024 * 1024;

/// A file in memory, with what a client needs to know whether it has it already.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredFile {
    pub bytes: Bytes,
    pub media: Option<&'static str>,
    pub etag: String,
    /// When it was last changed, in seconds since 1970.
    pub modified: Option<i64>,
}

impl StoredFile {
    #[must_use]
    pub fn new(path: &Path, bytes: Bytes, modified: Option<i64>) -> Self {
        let mut hasher = FxHasher::default();
        hasher.write(&bytes);
        Self {
            etag: format!("\"{:x}-{:x}\"", bytes.len(), hasher.finish()),
            media: media_type(path),
            bytes,
            modified,
        }
    }
}

/// A folder that is served, and the paths that it is served at.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Folder {
    pub root: PathBuf,
    /// What comes before the `*` of the route.
    pub mounts: Vec<String>,
}

impl Folder {
    #[must_use]
    pub const fn new(root: PathBuf) -> Self {
        Self {
            root,
            mounts: Vec::new(),
        }
    }

    /// Take the paths from the routes of the mock.
    pub fn mount(&mut self, patterns: &[UrlPattern]) {
        self.mounts = patterns
            .iter()
            .filter_map(|pattern| match pattern {
                UrlPattern::Prefix(path) | UrlPattern::Exact(path) => Some(path.clone()),
                UrlPattern::Glob(glob) => {
                    let glob = glob.glob().glob();
                    let end = glob.find(['*', '?', '[', '{', '\\']).unwrap_or(glob.len());
                    glob.get(..end).map(ToString::to_string)
                }
                _ => None,
            })
            .collect();
        // `/a/b/` before `/a/`.
        self.mounts
            .sort_by_key(|path| std::cmp::Reverse(path.len()));
    }
}

/// The type of a file by its extension.
#[must_use]
pub fn media_type(path: &Path) -> Option<&'static str> {
    let extension = path.extension()?.to_str()?.to_ascii_lowercase();
    Some(match extension.as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "json" | "map" => "application/json",
        "ndjson" | "jsonl" => "application/x-ndjson",
        "geojson" => "application/geo+json",
        "webmanifest" => "application/manifest+json",
        "xml" => "application/xml",
        "yaml" | "yml" => "application/yaml",
        "txt" | "log" => "text/plain; charset=utf-8",
        "md" | "markdown" => "text/markdown; charset=utf-8",
        "csv" => "text/csv; charset=utf-8",
        "tsv" => "text/tab-separated-values; charset=utf-8",
        "ics" => "text/calendar; charset=utf-8",
        "vcf" => "text/vcard; charset=utf-8",
        "vtt" => "text/vtt; charset=utf-8",
        "srt" => "application/x-subrip",
        "eml" => "message/rfc822",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "bmp" => "image/bmp",
        "ico" => "image/x-icon",
        "svg" => "image/svg+xml",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "ogg" | "oga" => "audio/ogg",
        "m4a" => "audio/mp4",
        "flac" => "audio/flac",
        "mp4" | "m4v" => "video/mp4",
        "mov" => "video/quicktime",
        "webm" => "video/webm",
        "m3u8" => "application/vnd.apple.mpegurl",
        "ts" => "video/mp2t",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "wasm" => "application/wasm",
        "pdf" => "application/pdf",
        "rtf" => "application/rtf",
        "epub" => "application/epub+zip",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        "odt" => "application/vnd.oasis.opendocument.text",
        "ods" => "application/vnd.oasis.opendocument.spreadsheet",
        "zip" => "application/zip",
        "gz" | "tgz" => "application/gzip",
        "tar" => "application/x-tar",
        "bin" => "application/octet-stream",
        _ => return None,
    })
}

/// Where the bytes of an answer are.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Content {
    Memory(Bytes),
    Disk { path: PathBuf, range: Range<u64> },
}

/// What a request gets of a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileAnswer {
    pub status: StatusCode,
    pub headers: FxHashMap<String, String>,
    pub content: Content,
}

impl FileAnswer {
    /// How many bytes the body has.
    #[must_use]
    pub fn len(&self) -> u64 {
        match &self.content {
            Content::Memory(bytes) => bytes.len() as u64,
            Content::Disk { range, .. } => range.end - range.start,
        }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The answer, with a body that is read as it is sent if it is large.
    pub async fn open(self) -> std::io::Result<DynamicResponse> {
        let size = self.len();
        let mut out = DynamicResponse {
            status: Some(self.status),
            headers: Some(self.headers),
            ..DynamicResponse::default()
        };
        match self.content {
            Content::Memory(bytes) => out.body = bytes,
            Content::Disk { path, range } if size <= PIECE as u64 => {
                out.body = crate::fs::read_range(&path, range).await?.into();
            }
            Content::Disk { path, range } => {
                if let Some(headers) = &mut out.headers {
                    headers.insert("content-length".into(), size.to_string());
                }
                out.stream = Some(crate::fs::stream(&path, range, PIECE).await?);
            }
        }
        Ok(out)
    }
}

/// How much of a large file is read at a time.
const PIECE: usize = 256 * 1024;

/// What is known of a file before it is read.
struct Facts<'a> {
    size: u64,
    media: Option<&'static str>,
    etag: Cow<'a, str>,
    modified: Option<i64>,
}

/// The request, as far as a file cares, and what the mock says of its answer.
#[derive(Clone, Copy)]
pub struct Asked<'a> {
    pub status: StatusCode,
    /// The headers that the mock names, which stay as they are.
    pub named: &'a FxHashMap<String, String>,
    pub method: &'a str,
    pub path: &'a str,
    pub headers: &'a HeaderMap,
    pub captures: &'a FxHashMap<String, String>,
}

/// What `asked` gets of the file or folder that `body` is.
///
/// `None` if `body` is something else, or a folder that has no such file. The
/// next mock may know more of that.
pub async fn answer(body: &BodySource, asked: Asked<'_>) -> std::io::Result<Option<FileAnswer>> {
    let path = match body {
        BodySource::FileCached(file) => {
            return Ok(Some(answer_from_memory(file, asked)));
        }
        BodySource::File(path) => Cow::Borrowed(path),
        BodySource::Folder(folder) => {
            let Some(relative) = relative(folder, asked.path, asked.captures) else {
                return Ok(None);
            };
            match crate::fs::find(&folder.root, &relative).await {
                Some(path) => Cow::Owned(path),
                None => return Ok(None),
            }
        }
        _ => return Ok(None),
    };
    let Some(known) = crate::fs::stat(&path).await? else {
        // Nobody can say what a URL has before it is read.
        let bytes = crate::fs::read(&*path).await?.into();
        let file = StoredFile::new(&path, bytes, None);
        return Ok(Some(answer_from_memory(&file, asked)));
    };
    let facts = Facts {
        size: known.size,
        media: media_type(&path),
        etag: Cow::Owned(format!("\"{:x}-{:x}\"", known.size, known.stamp)),
        modified: Some(known.modified),
    };
    Ok(Some(planned(&facts, asked, |range| Content::Disk {
        path: path.clone().into_owned(),
        range,
    })))
}

/// [`answer`] for a file that is in memory, which nobody has to wait for.
#[must_use]
pub fn answer_from_memory(file: &StoredFile, asked: Asked<'_>) -> FileAnswer {
    let facts = Facts {
        size: file.bytes.len() as u64,
        media: file.media,
        etag: Cow::Borrowed(&file.etag),
        modified: file.modified,
    };
    planned(&facts, asked, |range| {
        let at = |place: u64| usize::try_from(place).unwrap_or(usize::MAX);
        // A share of the same memory, however many ask for it at once.
        Content::Memory(file.bytes.slice(at(range.start)..at(range.end)))
    })
}

enum Plan {
    Whole,
    Part(Range<u64>),
    Unchanged,
    OutOfRange,
}

fn planned(
    facts: &Facts<'_>,
    asked: Asked<'_>,
    content: impl Fn(Range<u64>) -> Content,
) -> FileAnswer {
    let mut headers = FxHashMap::default();
    let mut put = |name: &str, value: String| {
        // The mock knows better, such as a wrong type to test with.
        if !asked
            .named
            .keys()
            .any(|held| held.eq_ignore_ascii_case(name))
        {
            headers.insert(name.to_string(), value);
        }
    };
    if let Some(media) = facts.media {
        put("content-type", media.to_string());
    }
    // A 404 page is a file as well, but no part of it is of use to anybody.
    let is_plain = asked.status == StatusCode::OK && matches!(asked.method, "GET" | "HEAD");
    let plan = if is_plain {
        put("accept-ranges", "bytes".into());
        put("etag", facts.etag.to_string());
        if let Some(modified) = facts.modified.and_then(http_date) {
            put("last-modified", modified);
        }
        plan(facts, asked.headers)
    } else {
        Plan::Whole
    };
    let (status, range) = match plan {
        Plan::Whole => (asked.status, 0..facts.size),
        Plan::Part(range) => {
            let text = format!("bytes {}-{}/{}", range.start, range.end - 1, facts.size);
            headers.insert("content-range".into(), text);
            (StatusCode::PARTIAL_CONTENT, range)
        }
        Plan::Unchanged => (StatusCode::NOT_MODIFIED, 0..0),
        Plan::OutOfRange => {
            headers.insert("content-range".into(), format!("bytes */{}", facts.size));
            (StatusCode::RANGE_NOT_SATISFIABLE, 0..0)
        }
    };
    FileAnswer {
        status,
        headers,
        content: if range.is_empty() {
            Content::Memory(Bytes::new())
        } else {
            content(range)
        },
    }
}

fn plan(facts: &Facts<'_>, headers: &HeaderMap) -> Plan {
    let text = |name: header::HeaderName| headers.get(name).and_then(|held| held.to_str().ok());
    let is_since = |date: &str| {
        let date = jiff::fmt::rfc2822::parse(date).ok();
        date.zip(facts.modified)
            .is_some_and(|(date, modified)| modified <= date.timestamp().as_second())
    };
    if let Some(tags) = text(header::IF_NONE_MATCH) {
        let has = tags
            .split(',')
            .map(str::trim)
            .any(|tag| tag == "*" || tag.strip_prefix("W/").unwrap_or(tag) == facts.etag);
        if has {
            return Plan::Unchanged;
        }
    } else if text(header::IF_MODIFIED_SINCE).is_some_and(is_since) {
        return Plan::Unchanged;
    }

    // Of a file that has changed since the first part, only the whole is right.
    let is_same = text(header::IF_RANGE).is_none_or(|held| held == facts.etag || is_since(held));
    let asked = text(header::RANGE).and_then(|held| held.strip_prefix("bytes="));
    match asked {
        // Several parts at once would need a body of many, and `200` is allowed.
        Some(asked) if is_same && !asked.contains(',') => part(asked.trim(), facts.size),
        _ => Plan::Whole,
    }
}

/// `0-99`, `100-` or `-100` of `size` bytes. What makes no sense is no range.
fn part(asked: &str, size: u64) -> Plan {
    let Some((first, last)) = asked.split_once('-') else {
        return Plan::Whole;
    };
    let range = match (first.parse::<u64>(), last.parse::<u64>()) {
        (Ok(first), Ok(last)) if first <= last => first..last.saturating_add(1).min(size),
        (Ok(first), Err(_)) if last.is_empty() => first..size,
        (Err(_), Ok(count)) if first.is_empty() => {
            if count == 0 {
                return Plan::OutOfRange;
            }
            size.saturating_sub(count)..size
        }
        _ => return Plan::Whole,
    };
    if range.start >= size {
        Plan::OutOfRange
    } else {
        Plan::Part(range)
    }
}

fn http_date(seconds: i64) -> Option<String> {
    let moment = jiff::Timestamp::from_second(seconds).ok()?;
    Some(moment.strftime("%a, %d %b %Y %H:%M:%S GMT").to_string())
}

/// Whether a match is of a folder that has nothing at the path that is asked for,
/// so that the next mock is to answer. For hosts that choose one before they wait.
#[cfg(not(target_family = "wasm"))]
#[must_use]
pub fn declines(found: &crate::engine::MockMatch, path: &str) -> bool {
    let BodySource::Folder(folder) = &found.mock.response.body else {
        return false;
    };
    relative(folder, path, &found.captures)
        .and_then(|relative| crate::fs::find_now(&folder.root, &relative))
        .is_none()
}

/// Which file of `folder` a request is for: what the `*` of the route stands for,
/// or what comes after the path that the folder is at.
fn relative(folder: &Folder, path: &str, captures: &FxHashMap<String, String>) -> Option<PathBuf> {
    let wildcard = captures
        .iter()
        .filter_map(|(name, value)| {
            let name = crate::types::capture_param_key(name);
            Some((name.parse::<u32>().ok()?, value))
        })
        .max_by_key(|(at, _)| *at)
        .map(|(_, value)| value)
        .or_else(|| {
            let rest = |(name, value): (&String, _)| {
                crate::types::repeat_capture_name(name).map(|_| value)
            };
            captures.iter().find_map(rest)
        });
    let wanted = wildcard.map_or_else(
        || {
            let path = path.split('?').next().unwrap_or_default();
            let after = |mount: &String| path.strip_prefix(mount.as_str());
            folder.mounts.iter().find_map(after).unwrap_or(path)
        },
        String::as_str,
    );
    let wanted = urlencoding::decode(wanted).ok()?;
    let relative = Path::new(wanted.trim_start_matches('/'));
    // Nothing outside is served, whichever way it is written.
    let is_plain = |part: Component<'_>| matches!(part, Component::Normal(_) | Component::CurDir);
    if wanted.contains(['\\', '\0']) || !relative.components().all(is_plain) {
        return None;
    }
    Some(relative.to_path_buf())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use super::*;

    static EMPTY: std::sync::OnceLock<FxHashMap<String, String>> = std::sync::OnceLock::new();

    fn asked<'a>(headers: &'a HeaderMap, captures: &'a FxHashMap<String, String>) -> Asked<'a> {
        Asked {
            status: StatusCode::OK,
            named: EMPTY.get_or_init(FxHashMap::default),
            method: "GET",
            path: "/",
            headers,
            captures,
        }
    }

    fn answered(header: Option<(&'static str, &str)>) -> FileAnswer {
        let bytes = Bytes::from_static(b"0123456789");
        let file = StoredFile::new(Path::new("a.txt"), bytes, Some(1_700_000_000));
        let mut headers = HeaderMap::new();
        if let Some((name, value)) = header {
            let value = value.replace("ETAG", &file.etag);
            headers.insert(name, value.parse().unwrap());
        }
        let none = FxHashMap::default();
        answer_from_memory(&file, asked(&headers, &none))
    }

    fn body(answer: &FileAnswer) -> &[u8] {
        match &answer.content {
            Content::Memory(bytes) => bytes,
            Content::Disk { .. } => b"on the disk",
        }
    }

    #[test]
    fn a_part_is_what_was_asked_for() {
        for (range, status, text, content_range) in [
            ("bytes=0-3", 206, "0123", Some("bytes 0-3/10")),
            ("bytes=7-", 206, "789", Some("bytes 7-9/10")),
            ("bytes=-2", 206, "89", Some("bytes 8-9/10")),
            ("bytes=-99", 206, "0123456789", Some("bytes 0-9/10")),
            ("bytes=8-99", 206, "89", Some("bytes 8-9/10")),
            ("bytes=10-", 416, "", Some("bytes */10")),
            ("bytes=-0", 416, "", Some("bytes */10")),
            ("bytes=5-2", 200, "0123456789", None),
            ("bytes=0-1,4-5", 200, "0123456789", None),
            ("lines=1-2", 200, "0123456789", None),
        ] {
            let answer = answered(Some(("range", range)));
            assert_eq!(answer.status.as_u16(), status, "{range}");
            assert_eq!(body(&answer), text.as_bytes(), "{range}");
            let said = answer.headers.get("content-range").map(String::as_str);
            assert_eq!(said, content_range, "{range}");
        }
    }

    #[test]
    fn what_a_client_has_is_not_sent_again() {
        let whole = answered(None);
        assert_eq!(whole.status, 200);
        let when = "Tue, 14 Nov 2023 22:13:20 GMT";
        assert_eq!(whole.headers["last-modified"], when);
        assert_eq!(whole.headers["content-type"], "text/plain; charset=utf-8");
        for (name, value, status) in [
            ("if-none-match", "ETAG", 304),
            ("if-none-match", "\"other\", W/ETAG", 304),
            ("if-none-match", "\"other\"", 200),
            ("if-modified-since", when, 304),
            ("if-modified-since", "Tue, 14 Nov 2023 22:13:19 GMT", 200),
            ("if-modified-since", "yesterday", 200),
        ] {
            let answer = answered(Some((name, value)));
            assert_eq!(answer.status.as_u16(), status, "{name}: {value}");
        }
    }

    #[test]
    fn what_the_mock_names_stays_and_an_error_page_is_whole() {
        let file = StoredFile::new(Path::new("a.html"), Bytes::from_static(b"gone"), None);
        let mut headers = HeaderMap::new();
        headers.insert("range", "bytes=0-1".parse().unwrap());
        let none = FxHashMap::default();
        let named = FxHashMap::from_iter([("Content-Type".to_string(), "x/y".to_string())]);
        let found = StatusCode::NOT_FOUND;
        let answer = answer_from_memory(
            &file,
            Asked {
                status: found,
                named: &named,
                ..asked(&headers, &none)
            },
        );
        assert_eq!((answer.status, body(&answer)), (found, &b"gone"[..]));
        assert!(answer.headers.is_empty(), "{:?}", answer.headers);
    }

    #[tokio::test]
    async fn a_folder_gives_what_is_in_it_and_nothing_else() {
        let place = tempfile::tempdir().unwrap();
        let folder = place.path().join("public");
        std::fs::create_dir_all(folder.join("sub dir")).unwrap();
        std::fs::write(place.path().join("secret.txt"), "secret").unwrap();
        std::fs::write(folder.join("index.html"), "home").unwrap();
        std::fs::write(folder.join("sub dir/a.css"), "css").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(place.path().join("secret.txt"), folder.join("link.txt"))
            .unwrap();
        let body = BodySource::Folder(Folder::new(folder));
        let headers = HeaderMap::new();
        for (wanted, held) in [
            ("", Some("home")),
            ("index.html", Some("home")),
            ("sub%20dir/a.css", Some("css")),
            ("sub%20dir", None),
            ("missing.txt", None),
            ("../secret.txt", None),
            ("%2e%2e/secret.txt", None),
            ("sub%20dir/..%2F../../secret.txt", None),
            ("//etc/passwd", None),
            ("..\\secret.txt", None),
            ("link.txt", None),
        ] {
            let captures = FxHashMap::from_iter([("0".to_string(), wanted.to_string())]);
            let answer = answer(&body, asked(&headers, &captures)).await;
            let text = match answer.unwrap() {
                Some(answer) => Some(answer.open().await.unwrap().whole().await.unwrap().body),
                None => None,
            };
            assert_eq!(text.as_deref(), held.map(str::as_bytes), "{wanted:?}");
        }
    }
}
