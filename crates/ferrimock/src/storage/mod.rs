//! `serve: uploads`: a place that files are sent to and fetched from.
//!
//! One mount speaks what clients speak: a `PUT` to a presigned URL, the
//! multipart uploads and form posts of S3, tus 1.0, the resumable uploads that
//! the HTTP working group is writing down, and the sessions of Google Cloud
//! Storage. Which one it is shows in each request, so nothing has to be chosen.
//! All of them end in the same objects.

mod draft;
mod google;
mod s3;
pub mod sign;
mod tus;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use parking_lot::Mutex;
use rustc_hash::{FxHashMap, FxHashSet};
use serde::{Deserialize, Serialize};
use sha2::Digest as _;

use crate::config::duration::DurationSpec;
use crate::core::World;
use crate::files::{Asked, Content, StoredFile, answer_from_memory};
use crate::types::{
    BodySource, ContextNeeds, DynamicResponse, MockDefinition, NETWORK_ERROR_HEADER,
    RequestContext, ResponseGenerator, UrlPattern,
};

/// What `uploads:` says beside `serve: uploads`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(default)]
pub struct UploadsConfig {
    /// The largest file that is taken, such as `50MB`
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_size: Option<Size>,
    /// The smallest file that is taken
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_size: Option<Size>,
    /// The most that one request of a resumable upload may bring
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_part_size: Option<Size>,
    /// The least that one may bring, but for the last. S3 wants `5MiB`
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_part_size: Option<Size>,
    /// How long an upload may take, such as `1h`. What is unfinished then is gone
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_age: Option<DurationSpec>,
    /// Which media types are taken, such as `image/*`
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub types: Vec<String>,
    /// Break off each upload once, after so many bytes, so that a client has to
    /// go on where it was
    #[serde(skip_serializing_if = "Option::is_none")]
    pub interrupt: Option<Size>,
    /// Refuse what is not signed
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub signed: bool,
    /// Secrets by the name of their key, to check what others have signed
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub keys: BTreeMap<String, String>,
    /// The type of the world that a finished upload becomes a record of
    #[serde(skip_serializing_if = "Option::is_none")]
    pub record: Option<String>,
}

/// A number of bytes, as `5MB`, `10KiB` or `2048`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Size {
    pub bytes: usize,
    written: serde_json::Value,
}

impl<'de> Deserialize<'de> for Size {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let written = serde_json::Value::deserialize(deserializer)?;
        let bytes = crate::uploads::size(&written).map_err(serde::de::Error::custom)?;
        Ok(Self { bytes, written })
    }
}

impl Serialize for Size {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.written.serialize(serializer)
    }
}

#[cfg(feature = "schema")]
impl schemars::JsonSchema for Size {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "Size".into()
    }

    fn json_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
        schemars::json_schema!({
            "description": "A number of bytes, as `5MB`, `10KiB` or `2048`",
            "type": ["string", "integer"],
        })
    }
}

/// A file that has arrived.
#[derive(Debug, Clone)]
pub struct Object {
    pub file: StoredFile,
    pub media: String,
    /// What the client has said of it, by lowercase names.
    pub metadata: BTreeMap<String, String>,
    /// Other headers that it comes back with, such as `cache-control`.
    pub headers: Vec<(String, String)>,
}

/// Which protocol an upload was begun with, and has to go on with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Speaks {
    Tus,
    Draft,
    Google,
    S3,
}

/// An upload that is not finished.
#[derive(Debug)]
struct Upload {
    speaks: Speaks,
    /// Where the file will be.
    key: String,
    media: String,
    metadata: BTreeMap<String, String>,
    headers: Vec<(String, String)>,
    /// How large it will be, once that is known.
    length: Option<usize>,
    held: Vec<u8>,
    parts: BTreeMap<u32, Bytes>,
    began: jiff::Timestamp,
    /// As the client has written it, which is how it wants it back.
    said: Option<String>,
    /// A part of a tus upload that is put together of several.
    is_partial: bool,
    /// All of it has arrived, and is an object now.
    is_done: bool,
}

impl Upload {
    fn new(speaks: Speaks, key: String, now: jiff::Timestamp) -> Self {
        Self {
            speaks,
            key,
            media: String::new(),
            metadata: BTreeMap::new(),
            headers: Vec::new(),
            length: None,
            held: Vec::new(),
            parts: BTreeMap::new(),
            began: now,
            said: None,
            is_partial: false,
            is_done: false,
        }
    }

    /// How much of it is here.
    fn offset(&self) -> usize {
        match self.length {
            Some(length) if self.is_done => length,
            _ => self.held.len(),
        }
    }

    fn is_whole(&self) -> bool {
        !self.is_done && self.length == Some(self.held.len())
    }
}

/// What is at one mount.
#[derive(Debug, Default)]
struct Bucket {
    objects: BTreeMap<String, Object>,
    uploads: BTreeMap<String, Upload>,
    /// Uploads that are gone because they took too long.
    expired: FxHashSet<String>,
    /// What was broken off already.
    interrupted: FxHashSet<String>,
    /// Keys of the records that the objects have become.
    records: FxHashMap<String, String>,
    begun: u64,
}

/// All that was sent to the mounts of a world.
#[derive(Debug, Default)]
pub struct Storage {
    buckets: Mutex<BTreeMap<String, Arc<Mutex<Bucket>>>>,
}

impl Storage {
    fn bucket(&self, at: &str) -> Arc<Mutex<Bucket>> {
        let mut buckets = self.buckets.lock();
        if let Some(bucket) = buckets.get(at) {
            return Arc::clone(bucket);
        }
        Arc::clone(buckets.entry(at.to_string()).or_default())
    }

    /// Forget all of it.
    pub fn reset(&self) {
        self.buckets.lock().clear();
    }
}

/// A `serve: uploads` mock.
struct Mount {
    /// The path that it is at, without a slash at the end.
    base: String,
    /// `https://files.example.com`, where the mock names a host.
    origin: Option<String>,
    config: UploadsConfig,
    world: Arc<World>,
}

/// Lower a `serve: uploads` mock.
pub(crate) fn mount(
    mut mock: MockDefinition,
    at: &str,
    config: &UploadsConfig,
    world: &Arc<World>,
) -> crate::Result<Vec<MockDefinition>> {
    let base = match mock.request.url_patterns.as_slice() {
        [UrlPattern::Exact(path) | UrlPattern::Prefix(path)] => {
            path.trim_end_matches('/').to_string()
        }
        [] => String::new(),
        _ => {
            return Err(crate::mp_err!(
                "mock `{}`: `serve: uploads` needs a plain `at`, such as `/files`",
                mock.id
            ));
        }
    };
    if let Some(record) = &config.record
        && !world.graph().contains(record)
    {
        return Err(crate::mp_err!(
            "mock `{}`: `uploads.record: {record}` is no type of the world",
            mock.id
        ));
    }
    let origin = at.split_once("://").map(|(scheme, rest)| {
        let host = rest.split('/').next().unwrap_or(rest);
        format!("{scheme}://{host}")
    });

    let mut patterns = smallvec::SmallVec::new();
    if !base.is_empty() {
        patterns.push(UrlPattern::Exact(base.clone()));
    }
    patterns.push(crate::config::patterns::parse_url_pattern(&format!(
        "{base}/**"
    ))?);
    mock.request.url_patterns = patterns;

    let mount = Arc::new(Mount {
        base,
        origin,
        config: config.clone(),
        world: Arc::clone(world),
    });
    let handler = move |ctx: RequestContext| {
        let mount = Arc::clone(&mount);
        Box::pin(async move { Ok::<_, crate::FerrimockError>(mount.answer(&ctx)) })
            as std::pin::Pin<Box<dyn Future<Output = _> + Send>>
    };
    let mut response = ResponseGenerator::new(
        StatusCode::OK,
        BodySource::handler_with_needs(Arc::new(handler), ContextNeeds::ALL),
    );
    response.headers = std::mem::take(&mut mock.response.headers);
    response.delay = mock.response.delay;
    mock.response = response;
    Ok(vec![mock])
}

/// A request to a mount.
struct Request<'a> {
    method: &'a str,
    /// Its path below the mount, decoded: the key of an object, or an upload.
    key: String,
    /// The path as it was sent, which is what is signed.
    path: &'a str,
    query: Vec<(String, String)>,
    ctx: &'a RequestContext,
    now: jiff::Timestamp,
}

impl Request<'_> {
    fn header(&self, name: &str) -> Option<&str> {
        header(self.ctx, name)
    }

    /// A parameter of the query. One without a value is an empty text.
    fn asks(&self, name: &str) -> Option<&str> {
        self.query
            .iter()
            .find(|(held, _)| held == name)
            .map(|(_, value)| value.as_str())
    }

    fn number(&self, name: &str) -> Option<usize> {
        self.header(name)?.trim().parse().ok()
    }

    fn body(&self) -> &[u8] {
        self.ctx.body_as_bytes().unwrap_or_default()
    }

    fn media(&self) -> &str {
        self.header("content-type").unwrap_or_default()
    }
}

fn header<'a>(ctx: &'a RequestContext, name: &str) -> Option<&'a str> {
    if let Some(value) = ctx.headers.get(name) {
        return Some(value);
    }
    ctx.headers
        .iter()
        .find(|(held, _)| held.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

fn text_of(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// `%2F` and the like as what they stand for.
fn decoded(text: &str) -> String {
    text_of(&urlencoding::decode_binary(text.as_bytes()))
}

fn http_date(moment: jiff::Timestamp) -> String {
    moment.strftime("%a, %d %b %Y %H:%M:%S GMT").to_string()
}

/// The parameters of a query, in the order that they are in.
pub(crate) fn pairs(query: &str) -> Vec<(String, String)> {
    query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
            (
                decoded(&name.replace('+', " ")),
                decoded(&value.replace('+', " ")),
            )
        })
        .collect()
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::new(), |mut out, byte| {
        let _ = write!(out, "{byte:02x}");
        out
    })
}

/// An answer that is being written.
struct Answer(DynamicResponse);

impl Answer {
    fn new(status: u16) -> Self {
        Self(DynamicResponse {
            status: StatusCode::from_u16(status).ok(),
            headers: Some(FxHashMap::default()),
            ..DynamicResponse::default()
        })
    }

    fn with(mut self, name: &str, value: impl std::fmt::Display) -> Self {
        self.set(name, value);
        self
    }

    fn set(&mut self, name: &str, value: impl std::fmt::Display) {
        let headers = self.0.headers.get_or_insert_with(FxHashMap::default);
        headers.insert(name.to_string(), value.to_string());
    }

    fn body(mut self, media: &str, body: impl Into<Bytes>) -> Self {
        self.0.body = body.into();
        self.with("content-type", media)
    }

    fn json(self, body: &serde_json::Value) -> Self {
        self.body("application/json", body.to_string())
    }

    /// No answer at all: the connection breaks.
    fn broken_off() -> Self {
        Self::new(502).with(NETWORK_ERROR_HEADER, "1")
    }
}

/// Why a file is not taken, for each protocol to say in its own words.
enum Unfit {
    TooLarge(usize),
    TooSmall(usize),
    Type(String),
}

impl Unfit {
    fn why(&self) -> String {
        match self {
            Self::TooLarge(most) => format!("the file is larger than {most} bytes"),
            Self::TooSmall(least) => format!("the file is smaller than {least} bytes"),
            Self::Type(media) => format!("no file of the type `{media}` is taken here"),
        }
    }
}

impl Mount {
    fn answer(&self, ctx: &RequestContext) -> DynamicResponse {
        let (path, query) = ctx.uri.split_once('?').unwrap_or((&ctx.uri, ""));
        // Some hosts have the whole URL there.
        let path = match path.split_once("://") {
            Some((_, rest)) => rest.find('/').and_then(|at| rest.get(at..)).unwrap_or("/"),
            None => path,
        };
        let below = path.strip_prefix(self.base.as_str()).unwrap_or(path);
        let method = header(ctx, "x-http-method-override").unwrap_or(&ctx.method);
        let asked = Request {
            method,
            key: decoded(below.strip_prefix('/').unwrap_or(below)),
            path,
            query: pairs(query),
            ctx,
            now: jiff::Timestamp::now(),
        };

        let bucket = self.world.storage.bucket(&self.place());
        let mut bucket = bucket.lock();
        self.expire(&mut bucket, asked.now);
        // Whoever only fetches a file does not care how it came here.
        let begun_with = match bucket.uploads.get(&asked.key) {
            Some(upload) if asked.method != "GET" => Some(upload.speaks),
            _ => None,
        };

        if asked.method == "OPTIONS" {
            return tus::options(&self.config, draft::options(&self.config)).0;
        }
        let answer = if asked.header("tus-resumable").is_some() || begun_with == Some(Speaks::Tus) {
            tus::answer(self, &mut bucket, &asked)
        } else if draft::is_one(&asked) || begun_with == Some(Speaks::Draft) {
            draft::answer(self, &mut bucket, &asked)
        } else if google::is_one(&asked) {
            google::answer(self, &mut bucket, &asked)
        } else {
            s3::answer(self, &mut bucket, &asked)
        };
        answer.0
    }

    /// What its bucket is known by.
    fn place(&self) -> String {
        format!("{}{}", self.origin.as_deref().unwrap_or(""), self.base)
    }

    fn expire(&self, bucket: &mut Bucket, now: jiff::Timestamp) {
        let Some(DurationSpec(most)) = self.config.max_age else {
            return;
        };
        let Bucket {
            uploads, expired, ..
        } = bucket;
        uploads.retain(|id, upload| {
            let stays = upload.is_done || now.duration_since(upload.began).unsigned_abs() < most;
            if !stays {
                expired.insert(id.clone());
            }
            stays
        });
    }

    /// How long an upload has still.
    fn remains(&self, upload: &Upload, now: jiff::Timestamp) -> Option<Duration> {
        let DurationSpec(most) = self.config.max_age?;
        Some(most.saturating_sub(now.duration_since(upload.began).unsigned_abs()))
    }

    /// The name of the next upload: the same again when a test runs again.
    fn name(&self, bucket: &mut Bucket) -> String {
        bucket.begun += 1;
        let of = format!("{} {} {}", self.world.seed(), self.place(), bucket.begun);
        let mut name = hex(&sha2::Sha256::digest(of.as_bytes()));
        name.truncate(32);
        name
    }

    /// Where a client finds `key`. Without a host it is a path, which a client
    /// reads against the URL that it has asked.
    fn url(&self, key: &str) -> String {
        let key = sign::encoded(key, true);
        format!(
            "{}{}/{key}",
            self.origin.as_deref().unwrap_or(""),
            self.base
        )
    }

    /// [`Self::url`] with a host, for a client that takes nothing else.
    fn whole_url(&self, asked: &Request<'_>, key: &str) -> String {
        let url = self.url(key);
        match asked.header("host") {
            Some(host) if self.origin.is_none() => {
                let scheme = asked.header("x-forwarded-proto").unwrap_or("http");
                format!("{scheme}://{host}{url}")
            }
            _ => url,
        }
    }

    fn fits_type(&self, media: &str) -> Result<(), Unfit> {
        let media = media.split(';').next().unwrap_or("").trim();
        let is_wanted = |wanted: &String| match wanted.strip_suffix('*') {
            Some(start) => media
                .to_ascii_lowercase()
                .starts_with(&start.to_ascii_lowercase()),
            None => media.eq_ignore_ascii_case(wanted),
        };
        if self.config.types.is_empty() || self.config.types.iter().any(is_wanted) {
            Ok(())
        } else {
            Err(Unfit::Type(media.to_string()))
        }
    }

    fn fits(&self, size: usize) -> Result<(), Unfit> {
        self.fits_below(size)?;
        match &self.config.min_size {
            Some(least) if size < least.bytes => Err(Unfit::TooSmall(least.bytes)),
            _ => Ok(()),
        }
    }

    /// [`Self::fits`] for what is still growing.
    fn fits_below(&self, size: usize) -> Result<(), Unfit> {
        match &self.config.max_size {
            Some(most) if size > most.bytes => Err(Unfit::TooLarge(most.bytes)),
            _ => Ok(()),
        }
    }

    /// How much of `body` arrives before `id` is broken off, if it is.
    fn cut(&self, bucket: &mut Bucket, id: &str, held: usize, body: &[u8]) -> Option<usize> {
        let after = self.config.interrupt.as_ref()?.bytes;
        let is_cut = held + body.len() > after && bucket.interrupted.insert(id.to_string());
        is_cut.then(|| after.saturating_sub(held))
    }

    /// Keep a file that is all there, and the record that it becomes.
    fn keep(&self, bucket: &mut Bucket, key: &str, object: Object) -> crate::Result<()> {
        if let Some(entity) = &self.config.record {
            let values = self.record(entity, key, &object);
            // The second file at a key is a change of the first.
            let known = bucket.records.get(key).cloned();
            let changed =
                known.and_then(|held| self.world.update(entity, &held, values.clone()).ok());
            if changed.is_none() {
                let made = self.world.create(entity, values)?;
                let named = self.world.graph().get(entity).map(|entity| {
                    let parts = entity.key.iter().map(|part| part.field.clone());
                    parts.collect::<Vec<_>>()
                });
                let held = named.unwrap_or_default().iter().find_map(|field| {
                    let value = made.get(field.as_str())?;
                    Some(
                        value
                            .as_str()
                            .map_or_else(|| value.to_string(), str::to_string),
                    )
                });
                if let Some(held) = held {
                    bucket.records.insert(key.to_string(), held);
                }
            }
        }
        bucket.objects.insert(key.to_string(), object);
        Ok(())
    }

    /// What is known of a file, by the names that its type has for it.
    fn record(&self, entity: &str, key: &str, object: &Object) -> serde_json::Value {
        let graph = self.world.graph();
        let mut values = serde_json::Map::new();
        let Some(entity) = graph.get(entity) else {
            return values.into();
        };
        let said = |name: &str| object.metadata.get(name).cloned();
        let file_name = said("filename")
            .or_else(|| said("name"))
            .unwrap_or_else(|| key.rsplit('/').next().unwrap_or(key).to_string());
        for field in &entity.fields {
            let plain = field.name.replace('_', "").to_ascii_lowercase();
            let value = match plain.as_str() {
                "filename" | "name" => file_name.clone().into(),
                "size" | "bytes" | "filesize" | "contentlength" => object.file.bytes.len().into(),
                "type" | "mimetype" | "contenttype" | "mediatype" => object.media.clone().into(),
                "key" | "path" => key.into(),
                "url" => self.url(key).into(),
                "etag" => object.file.etag.trim_matches('"').into(),
                _ => match said(&field.name.to_ascii_lowercase()).or_else(|| said(&plain)) {
                    Some(value) => serde_json::Value::String(value),
                    None => continue,
                },
            };
            values.insert(field.name.to_string(), value);
        }
        values.into()
    }
}

/// A file, with the `ETag` that S3 gives one: the MD5 of its bytes.
fn object(bytes: Bytes, media: &str, now: jiff::Timestamp) -> Object {
    let etag = format!("\"{}\"", hex(&md5::Md5::digest(&bytes)));
    Object {
        file: StoredFile {
            bytes,
            media: None,
            etag,
            modified: Some(now.as_second()),
        },
        media: if media.is_empty() {
            "application/octet-stream".into()
        } else {
            media.into()
        },
        metadata: BTreeMap::new(),
        headers: Vec::new(),
    }
}

impl Upload {
    /// The file that it is, now that all of it is there.
    fn finish(&mut self, now: jiff::Timestamp) -> Object {
        self.length = Some(self.held.len());
        self.is_done = true;
        let mut object = object(std::mem::take(&mut self.held).into(), &self.media, now);
        object.metadata.clone_from(&self.metadata);
        object.headers = std::mem::take(&mut self.headers);
        object
    }
}

/// `object`, or the part of it that `asked` wants.
fn sent(object: &Object, asked: &Request<'_>) -> Answer {
    let mut headers = HeaderMap::new();
    for name in ["range", "if-range", "if-none-match", "if-modified-since"] {
        if let Some(value) = asked.header(name)
            && let Ok(value) = HeaderValue::from_str(value)
        {
            headers.insert(HeaderName::from_static(name), value);
        }
    }
    let none = FxHashMap::default();
    let found = answer_from_memory(
        &object.file,
        Asked {
            status: StatusCode::OK,
            named: &none,
            method: asked.method,
            path: asked.path,
            headers: &headers,
            captures: &none,
        },
    );
    let size = found.len();
    let mut answer = Answer::new(found.status.as_u16());
    for (name, value) in found.headers {
        answer.set(&name, value);
    }
    answer.set("content-type", &object.media);
    for (name, value) in &object.headers {
        answer.set(name, value);
    }
    if asked.method == "HEAD" {
        answer.set("content-length", size);
    } else if let Content::Memory(bytes) = found.content {
        answer.0.body = bytes;
    }
    answer
}

#[cfg(test)]
mod tests;
