//! What S3 answers: objects by `PUT`, `GET`, `HEAD` and `DELETE`, multipart
//! uploads, the form that a browser posts, and the list of what there is.

use std::collections::BTreeMap;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use bytes::Bytes;
use sha2::Digest as _;

use super::sign::{Refused, check, check_form, encoded};
use super::{Answer, Bucket, Mount, Object, Request, Speaks, Unfit, Upload, hex, object, sent};

const NAMESPACE: &str = "http://s3.amazonaws.com/doc/2006-03-01/";

fn escaped(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn tag(name: &str, value: impl std::fmt::Display) -> String {
    let value = escaped(&value.to_string());
    format!("<{name}>{value}</{name}>")
}

fn xml(status: u16, root: &str, inside: &str) -> Answer {
    let body = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<{root} xmlns=\"{NAMESPACE}\">{inside}</{root}>"
    );
    Answer::new(status).body("application/xml", body)
}

fn error(asked: &Request<'_>, status: u16, code: &str, message: &str) -> Answer {
    let body = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<Error>{}{}{}</Error>",
        tag("Code", code),
        tag("Message", message),
        tag("Key", &asked.key),
    );
    let answer = Answer::new(status);
    if asked.method == "HEAD" {
        return answer;
    }
    answer.body("application/xml", body)
}

fn refused(asked: &Request<'_>, why: &Refused) -> Answer {
    error(asked, why.status, why.code, &why.message)
}

fn unfit(asked: &Request<'_>, why: &Unfit) -> Answer {
    let (status, code) = match why {
        Unfit::TooLarge(_) => (400, "EntityTooLarge"),
        Unfit::TooSmall(_) => (400, "EntityTooSmall"),
        Unfit::Type(_) => (403, "AccessDenied"),
    };
    error(asked, status, code, &why.why())
}

fn no_key(asked: &Request<'_>) -> Answer {
    error(asked, 404, "NoSuchKey", "The specified key does not exist.")
}

fn no_upload(asked: &Request<'_>) -> Answer {
    let why = "The specified upload does not exist. The upload ID may be invalid, or the upload \
               may have been aborted or completed.";
    error(asked, 404, "NoSuchUpload", why)
}

pub(super) fn answer(mount: &Mount, bucket: &mut Bucket, asked: &Request<'_>) -> Answer {
    if asked.method == "POST" && asked.media().starts_with("multipart/form-data") {
        return form(mount, bucket, asked);
    }
    let host = mount
        .origin
        .as_deref()
        .and_then(|origin| origin.split("://").nth(1));
    match check(asked, host, &mount.config.keys) {
        Err(why) => return refused(asked, &why),
        Ok(false) if mount.config.signed => {
            return error(asked, 403, "AccessDenied", "Access Denied");
        }
        Ok(_) => {}
    }
    let upload = asked.asks("uploadId");
    match (asked.method, asked.key.is_empty()) {
        ("GET" | "HEAD", true) if asked.asks("uploads").is_some() => uploads(bucket),
        ("GET", true) => list(bucket, asked),
        ("HEAD", true) => Answer::new(200),
        ("POST", _) if asked.asks("delete").is_some() => delete_all(bucket, asked),
        ("POST", false) if asked.asks("uploads").is_some() => begin(mount, bucket, asked),
        ("PUT", false) => match (upload, asked.asks("partNumber")) {
            (Some(id), Some(number)) => part(mount, bucket, asked, id, number),
            _ if asked.header("x-amz-copy-source").is_some() => copy(mount, bucket, asked),
            _ => put(mount, bucket, asked),
        },
        ("POST", false) => match upload {
            Some(id) => complete(mount, bucket, asked, id),
            None => put(mount, bucket, asked),
        },
        // Whoever only sends a file to the place itself gets a name for it.
        ("POST", true) => named(mount, bucket, asked),
        ("DELETE", false) => {
            if let Some(id) = upload {
                match bucket.uploads.remove(id) {
                    Some(_) => Answer::new(204),
                    None => no_upload(asked),
                }
            } else {
                bucket.objects.remove(&asked.key);
                Answer::new(204)
            }
        }
        ("GET", false) if upload.is_some() => parts(bucket, asked, upload.unwrap_or_default()),
        ("GET" | "HEAD", false) => match bucket.objects.get(&asked.key) {
            Some(object) => fetched(object, asked),
            None => no_key(asked),
        },
        _ => {
            let why = "The specified method is not allowed against this resource.";
            error(asked, 405, "MethodNotAllowed", why)
        }
    }
}

fn fetched(object: &Object, asked: &Request<'_>) -> Answer {
    let mut answer = sent(object, asked);
    for (name, value) in &object.metadata {
        answer.set(&format!("x-amz-meta-{name}"), value);
    }
    for name in [
        "content-type",
        "content-disposition",
        "cache-control",
        "content-encoding",
    ] {
        if let Some(value) = asked.asks(&format!("response-{name}")) {
            answer.set(name, value);
        }
    }
    answer
}

/// What is before the end of a line, and what is after it.
fn split_at_line(text: &[u8]) -> Option<(&[u8], &[u8])> {
    let end = memchr::memmem::find(text, b"\r\n")?;
    Some((text.get(..end)?, text.get(end + 2..)?))
}

/// The body, without the lengths and checksums that an SDK puts between its
/// pieces when it signs or sums them as they go.
fn body(asked: &Request<'_>) -> Bytes {
    let is_chunked = asked
        .header("content-encoding")
        .is_some_and(|said| said.contains("aws-chunked"))
        || asked
            .header("x-amz-content-sha256")
            .is_some_and(|said| said.starts_with("STREAMING-"));
    let mut rest = asked.body();
    if !is_chunked {
        return Bytes::copy_from_slice(rest);
    }
    let mut whole = Vec::with_capacity(rest.len());
    while let Some((line, after)) = split_at_line(rest) {
        let line = String::from_utf8_lossy(line);
        let size = line.split(';').next().unwrap_or_default().trim();
        let size = usize::from_str_radix(size, 16).unwrap_or(0);
        let Some(piece) = after.get(..size).filter(|piece| !piece.is_empty()) else {
            break;
        };
        whole.extend_from_slice(piece);
        rest = after.get(size + 2..).unwrap_or_default();
    }
    whole.into()
}

/// What the headers of a request say of the file.
fn described(asked: &Request<'_>) -> (BTreeMap<String, String>, Vec<(String, String)>) {
    let mut metadata = BTreeMap::new();
    let mut headers = Vec::new();
    for (name, value) in &asked.ctx.headers {
        let name = name.to_ascii_lowercase();
        if let Some(name) = name.strip_prefix("x-amz-meta-") {
            metadata.insert(name.to_string(), value.clone());
        } else if name == "content-encoding" {
            let kept = value.split(',').map(str::trim);
            let kept = kept.filter(|coding| *coding != "aws-chunked" && !coding.is_empty());
            let kept = kept.collect::<Vec<_>>().join(", ");
            if !kept.is_empty() {
                headers.push((name, kept));
            }
        } else if matches!(
            name.as_str(),
            "cache-control" | "content-disposition" | "content-language" | "expires"
        ) {
            headers.push((name, value.clone()));
        }
    }
    (metadata, headers)
}

fn is_damaged(asked: &Request<'_>, body: &[u8]) -> bool {
    asked
        .header("content-md5")
        .is_some_and(|said| STANDARD.encode(md5::Md5::digest(body)) != said.trim())
}

fn damaged(asked: &Request<'_>) -> Answer {
    let why = "The Content-MD5 you specified did not match what we received.";
    error(asked, 400, "BadDigest", why)
}

/// Keep a file that arrived at once, or say what is wrong with it.
fn keep(
    mount: &Mount,
    bucket: &mut Bucket,
    asked: &Request<'_>,
    key: &str,
    file: Object,
) -> Result<String, Answer> {
    let size = file.file.bytes.len();
    if let Err(why) = mount.fits(size).and_then(|()| mount.fits_type(&file.media)) {
        return Err(unfit(asked, &why));
    }
    if mount.cut(bucket, key, 0, &file.file.bytes).is_some() {
        return Err(Answer::broken_off());
    }
    let etag = file.file.etag.clone();
    match mount.keep(bucket, key, file) {
        Ok(()) => Ok(etag),
        Err(e) => Err(error(asked, 500, "InternalError", &e.to_string())),
    }
}

fn put(mount: &Mount, bucket: &mut Bucket, asked: &Request<'_>) -> Answer {
    let is_there = bucket.objects.contains_key(&asked.key);
    if asked.header("if-none-match") == Some("*") && is_there {
        let why = "At least one of the pre-conditions you specified did not hold";
        return error(asked, 412, "PreconditionFailed", why);
    }
    let body = body(asked);
    if is_damaged(asked, &body) {
        return damaged(asked);
    }
    let mut file = object(body, asked.media(), asked.now);
    (file.metadata, file.headers) = described(asked);
    match keep(mount, bucket, asked, &asked.key, file) {
        Ok(etag) => Answer::new(200).with("etag", etag),
        Err(answer) => answer,
    }
}

fn named(mount: &Mount, bucket: &mut Bucket, asked: &Request<'_>) -> Answer {
    let key = mount.name(bucket);
    let mut file = object(body(asked), asked.media(), asked.now);
    (file.metadata, file.headers) = described(asked);
    let size = file.file.bytes.len();
    let media = file.media.clone();
    match keep(mount, bucket, asked, &key, file) {
        Ok(etag) => Answer::new(201)
            .with("location", mount.url(&key))
            .with("etag", etag)
            .json(&serde_json::json!({
                "key": key,
                "url": mount.url(&key),
                "size": size,
                "type": media,
            })),
        Err(answer) => answer,
    }
}

fn copy(mount: &Mount, bucket: &mut Bucket, asked: &Request<'_>) -> Answer {
    let from = asked.header("x-amz-copy-source").unwrap_or_default();
    let from = super::decoded(from.split('?').next().unwrap_or(from));
    let from = from.trim_start_matches('/');
    // `bucket/key`, where the bucket is this mount.
    let found = bucket.objects.get(from).or_else(|| {
        let (_, key) = from.split_once('/')?;
        bucket.objects.get(key)
    });
    let Some(mut file) = found.cloned() else {
        return no_key(asked);
    };
    file.file.modified = Some(asked.now.as_second());
    match keep(mount, bucket, asked, &asked.key, file) {
        Ok(etag) => {
            let inside = tag("ETag", etag) + &tag("LastModified", asked.now);
            xml(200, "CopyObjectResult", &inside)
        }
        Err(answer) => answer,
    }
}

fn begin(mount: &Mount, bucket: &mut Bucket, asked: &Request<'_>) -> Answer {
    if let Err(why) = mount.fits_type(asked.media()) {
        return unfit(asked, &why);
    }
    let id = mount.name(bucket);
    let mut upload = Upload::new(Speaks::S3, asked.key.clone(), asked.now);
    upload.media = asked.media().to_string();
    (upload.metadata, upload.headers) = described(asked);
    bucket.uploads.insert(id.clone(), upload);
    let place = mount.base.rsplit('/').next().unwrap_or_default();
    let inside = tag("Bucket", place) + &tag("Key", &asked.key) + &tag("UploadId", id);
    xml(200, "InitiateMultipartUploadResult", &inside)
}

fn part(mount: &Mount, bucket: &mut Bucket, asked: &Request<'_>, id: &str, number: &str) -> Answer {
    let Some(number) = number
        .parse::<u32>()
        .ok()
        .filter(|n| (1..=10_000).contains(n))
    else {
        let why = "Part number must be an integer between 1 and 10000, inclusive";
        return error(asked, 400, "InvalidArgument", why);
    };
    let body = body(asked);
    if is_damaged(asked, &body) {
        return damaged(asked);
    }
    let most = mount.config.max_part_size.as_ref();
    if let Some(most) = most.filter(|most| body.len() > most.bytes) {
        return unfit(asked, &Unfit::TooLarge(most.bytes));
    }
    let Some(upload) = bucket.uploads.get(id) else {
        return no_upload(asked);
    };
    let held = upload.parts.iter().filter(|(held, _)| **held != number);
    let held = held.map(|(_, part)| part.len()).sum::<usize>();
    if let Err(why) = mount.fits_below(held + body.len()) {
        return unfit(asked, &why);
    }
    // One part of each upload does not get through.
    if mount.cut(bucket, id, held, &body).is_some() {
        return Answer::broken_off();
    }
    let etag = format!("\"{}\"", hex(&md5::Md5::digest(&body)));
    if let Some(upload) = bucket.uploads.get_mut(id) {
        upload.parts.insert(number, body);
    }
    Answer::new(200).with("etag", etag)
}

/// What is between `<name>` and `</name>`, for each time that it is there.
fn inside<'a>(text: &'a str, name: &str) -> Vec<&'a str> {
    let (open, close) = (format!("<{name}>"), format!("</{name}>"));
    text.split(open.as_str())
        .skip(1)
        .filter_map(|rest| rest.split(close.as_str()).next())
        .collect()
}

fn unescaped(text: &str) -> String {
    text.trim()
        .replace("&quot;", "\"")
        .replace("&#34;", "\"")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

fn complete(mount: &Mount, bucket: &mut Bucket, asked: &Request<'_>, id: &str) -> Answer {
    let Some(upload) = bucket.uploads.get(id) else {
        return no_upload(asked);
    };
    let text = super::text_of(asked.body());
    let wanted = inside(&text, "Part").into_iter().filter_map(|part| {
        let number = inside(part, "PartNumber")
            .first()?
            .trim()
            .parse::<u32>()
            .ok()?;
        let etag = inside(part, "ETag").first().map(|etag| unescaped(etag));
        Some((number, etag.unwrap_or_default()))
    });
    let wanted = wanted.collect::<Vec<_>>();
    if wanted.is_empty() {
        let why = "The XML you provided was not well-formed or did not validate against our \
                   published schema";
        return error(asked, 400, "MalformedXML", why);
    }
    if !wanted.is_sorted_by(|(one, _), (next, _)| one < next) {
        let why = "The list of parts was not in ascending order. The parts list must be \
                   specified in order by part number.";
        return error(asked, 400, "InvalidPartOrder", why);
    }
    let mut whole = Vec::new();
    let mut sums = Vec::new();
    for (at, (number, etag)) in wanted.iter().enumerate() {
        let sum = |part: &Bytes| md5::Md5::digest(part).to_vec();
        let part = upload.parts.get(number).filter(|part| {
            let etag = etag.trim_matches('"');
            etag.is_empty() || etag == hex(&sum(part))
        });
        let Some(part) = part else {
            let why = "One or more of the specified parts could not be found. The part might not \
                       have been uploaded, or the specified entity tag might not have matched the \
                       part's entity tag.";
            return error(asked, 400, "InvalidPart", why);
        };
        let least = mount.config.min_part_size.as_ref();
        if at + 1 < wanted.len() && least.is_some_and(|least| part.len() < least.bytes) {
            let why = "Your proposed upload is smaller than the minimum allowed size";
            return error(asked, 400, "EntityTooSmall", why);
        }
        whole.extend_from_slice(part);
        sums.extend_from_slice(&sum(part));
    }
    if let Err(why) = mount.fits(whole.len()) {
        return unfit(asked, &why);
    }
    let Some(mut upload) = bucket.uploads.remove(id) else {
        return no_upload(asked);
    };
    upload.held = whole;
    let mut file = upload.finish(asked.now);
    file.file.etag = format!("\"{}-{}\"", hex(&md5::Md5::digest(&sums)), wanted.len());
    let etag = file.file.etag.clone();
    if let Err(e) = mount.keep(bucket, &upload.key, file) {
        return error(asked, 500, "InternalError", &e.to_string());
    }
    let place = mount.base.rsplit('/').next().unwrap_or_default();
    let inside = tag("Location", mount.whole_url(asked, &upload.key))
        + &tag("Bucket", place)
        + &tag("Key", &upload.key)
        + &tag("ETag", etag);
    xml(200, "CompleteMultipartUploadResult", &inside)
}

fn parts(bucket: &Bucket, asked: &Request<'_>, id: &str) -> Answer {
    let Some(upload) = bucket.uploads.get(id) else {
        return no_upload(asked);
    };
    let parts = upload.parts.iter().map(|(number, part)| {
        let etag = format!("\"{}\"", hex(&md5::Md5::digest(part)));
        let inside = tag("PartNumber", number)
            + &tag("LastModified", upload.began)
            + &tag("ETag", etag)
            + &tag("Size", part.len());
        format!("<Part>{inside}</Part>")
    });
    let parts = parts.collect::<String>();
    let head = tag("Key", &upload.key) + &tag("UploadId", id) + &tag("IsTruncated", false);
    xml(200, "ListPartsResult", &(head + &parts))
}

fn uploads(bucket: &Bucket) -> Answer {
    let begun = bucket
        .uploads
        .iter()
        .filter(|(_, upload)| upload.speaks == Speaks::S3);
    let begun = begun.map(|(id, upload)| {
        let inside =
            tag("Key", &upload.key) + &tag("UploadId", id) + &tag("Initiated", upload.began);
        format!("<Upload>{inside}</Upload>")
    });
    let begun = begun.collect::<String>();
    xml(
        200,
        "ListMultipartUploadsResult",
        &(tag("IsTruncated", false) + &begun),
    )
}

fn list(bucket: &Bucket, asked: &Request<'_>) -> Answer {
    let prefix = asked.asks("prefix").unwrap_or_default();
    let delimiter = asked.asks("delimiter").filter(|held| !held.is_empty());
    let most = asked.asks("max-keys").and_then(|held| held.parse().ok());
    let most = most.unwrap_or(1000_usize).min(1000);
    let after = asked
        .asks("continuation-token")
        .or_else(|| asked.asks("start-after"))
        .or_else(|| asked.asks("marker"))
        .unwrap_or_default();
    let written = |key: &str| match asked.asks("encoding-type") {
        Some("url") => encoded(key, true),
        _ => key.to_string(),
    };

    let mut inside = String::new();
    let mut count = 0;
    let mut folder = String::new();
    let mut last = None;
    let mut is_cut = false;
    for (key, object) in &bucket.objects {
        if !key.starts_with(prefix) || key.as_str() <= after {
            continue;
        }
        let below = key.strip_prefix(prefix).unwrap_or_default();
        let within = delimiter.and_then(|delimiter| {
            let at = below.find(delimiter)?;
            key.get(..prefix.len() + at + delimiter.len())
        });
        // All that is in a folder counts as one, and is after it.
        if within.is_some_and(|within| within == folder || after.starts_with(within)) {
            continue;
        }
        if count == most {
            is_cut = true;
            break;
        }
        count += 1;
        if let Some(within) = within {
            folder = within.to_string();
            last = Some(folder.clone());
            let prefix = tag("Prefix", written(within));
            inside.extend(["<CommonPrefixes>", &prefix, "</CommonPrefixes>"]);
        } else {
            last = Some(key.clone());
            let modified = object.file.modified.unwrap_or_default();
            let modified = jiff::Timestamp::from_second(modified).unwrap_or(asked.now);
            let facts = tag("Key", written(key))
                + &tag("LastModified", modified)
                + &tag("ETag", &object.file.etag)
                + &tag("Size", object.file.bytes.len())
                + &tag("StorageClass", "STANDARD");
            inside.extend(["<Contents>", &facts, "</Contents>"]);
        }
    }
    let mut head = tag("Prefix", written(prefix))
        + &tag("KeyCount", count)
        + &tag("MaxKeys", most)
        + &tag("IsTruncated", is_cut);
    if let Some(delimiter) = delimiter {
        head += &tag("Delimiter", delimiter);
    }
    if let Some(last) = last.filter(|_| is_cut) {
        head += &tag("NextContinuationToken", last);
    }
    xml(200, "ListBucketResult", &(head + &inside))
}

fn delete_all(bucket: &mut Bucket, asked: &Request<'_>) -> Answer {
    let text = super::text_of(asked.body());
    let gone = inside(&text, "Key").into_iter().map(unescaped).map(|key| {
        bucket.objects.remove(&key);
        format!("<Deleted>{}</Deleted>", tag("Key", key))
    });
    let gone = gone.collect::<String>();
    xml(200, "DeleteResult", &gone)
}

/// The form that a page sends a file with, without any script.
fn form(mount: &Mount, bucket: &mut Bucket, asked: &Request<'_>) -> Answer {
    let malformed = |why: &str| error(asked, 400, "InvalidArgument", why);
    let Some(sent) = crate::uploads::parts(asked.body()) else {
        return malformed("The body of your POST request is not well-formed multipart/form-data.");
    };
    let mut fields = BTreeMap::new();
    let mut found = None;
    for part in sent {
        if part.field == "file" {
            // What comes after the file is not read, as S3 has it.
            found = Some(part);
            break;
        }
        let name = part.field.to_ascii_lowercase();
        fields.insert(name, super::text_of(part.content));
    }
    let Some(file) = found else {
        return malformed("POST requires exactly one file upload per request.");
    };
    let name = file.name.as_deref().unwrap_or_default().to_string();
    match check_form(&fields, file.content.len(), asked.now, &mount.config.keys) {
        Err(why) => return refused(asked, &why),
        Ok(false) if mount.config.signed => {
            return error(asked, 403, "AccessDenied", "Access Denied");
        }
        Ok(_) => {}
    }
    let Some(key) = fields.get("key") else {
        return malformed(
            "Bucket POST must contain a field named 'key'. If it is specified, \
                          please check the order of the fields.",
        );
    };
    let key = key.replace("${filename}", &name);
    let media = fields.get("content-type").map(String::as_str);
    let media = media.or(file.media).unwrap_or_default();
    let mut object = object(Bytes::copy_from_slice(file.content), media, asked.now);
    for (field, value) in &fields {
        if let Some(name) = field.strip_prefix("x-amz-meta-") {
            object.metadata.insert(name.to_string(), value.clone());
        }
    }
    if !name.is_empty() {
        object.metadata.entry("filename".into()).or_insert(name);
    }
    let etag = match keep(mount, bucket, asked, &key, object) {
        Ok(etag) => etag,
        Err(answer) => return answer,
    };
    let location = mount.whole_url(asked, &key);
    if let Some(then) = fields.get("success_action_redirect") {
        let joint = if then.contains('?') { '&' } else { '?' };
        let place = mount.base.rsplit('/').next().unwrap_or_default();
        let then = format!(
            "{then}{joint}bucket={}&key={}&etag={}",
            encoded(place, false),
            encoded(&key, false),
            encoded(&etag, false)
        );
        return Answer::new(303).with("location", then).with("etag", etag);
    }
    match fields.get("success_action_status").map(String::as_str) {
        Some("201") => {
            let inside = tag("Location", &location) + &tag("Key", &key) + &tag("ETag", &etag);
            xml(201, "PostResponse", &inside)
        }
        Some("200") => Answer::new(200),
        _ => Answer::new(204),
    }
    .with("location", location)
    .with("etag", etag)
}
