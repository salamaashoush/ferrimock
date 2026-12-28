//! tus 1.0, with the extensions `creation`, `creation-defer-length`,
//! `creation-with-upload`, `expiration`, `checksum`, `termination` and
//! `concatenation`.

use std::collections::BTreeMap;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use sha2::Digest as _;

use super::{Answer, Bucket, Mount, Request, Speaks, Unfit, Upload, UploadsConfig, text_of};

const VERSION: &str = "1.0.0";
const PIECE: &str = "application/offset+octet-stream";
const CHECKSUMS: &str = "sha1,md5,sha256";

/// What there is to know before an upload, for tus and for the draft.
pub(super) fn options(config: &UploadsConfig, limits: String) -> Answer {
    let mut extensions = String::from(
        "creation,creation-defer-length,creation-with-upload,checksum,termination,concatenation",
    );
    if config.max_age.is_some() {
        extensions.push_str(",expiration");
    }
    let mut answer = Answer::new(204)
        .with("tus-resumable", VERSION)
        .with("tus-version", VERSION)
        .with("tus-extension", extensions)
        .with("tus-checksum-algorithm", CHECKSUMS)
        .with("upload-limit", limits);
    if let Some(most) = &config.max_size {
        answer.set("tus-max-size", most.bytes);
    }
    answer
}

fn refused(status: u16, why: &str) -> Answer {
    Answer::new(status).body("text/plain; charset=utf-8", why.to_string())
}

pub(super) fn answer(mount: &Mount, bucket: &mut Bucket, asked: &Request<'_>) -> Answer {
    if asked
        .header("tus-resumable")
        .is_some_and(|said| said != VERSION)
    {
        return refused(412, "only version 1.0.0 is spoken here")
            .with("tus-version", VERSION)
            .with("tus-resumable", VERSION);
    }
    let answer = match asked.method {
        "POST" => create(mount, bucket, asked),
        "HEAD" => head(mount, bucket, asked),
        "PATCH" => patch(mount, bucket, asked),
        "DELETE" => delete(bucket, asked),
        "GET" => match bucket.objects.get(&asked.key) {
            Some(object) => super::sent(object, asked),
            None => missing(bucket, asked),
        },
        _ => refused(405, "no such method"),
    };
    answer.with("tus-resumable", VERSION)
}

fn missing(bucket: &Bucket, asked: &Request<'_>) -> Answer {
    if bucket.expired.contains(&asked.key) {
        refused(410, "this upload is gone")
    } else {
        refused(404, "there is no such upload")
    }
}

fn unfit(why: &Unfit) -> Answer {
    let status = match why {
        Unfit::TooLarge(_) => 413,
        Unfit::TooSmall(_) => 400,
        Unfit::Type(_) => 415,
    };
    refused(status, &why.why())
}

/// `filename d29ybGQ=,is_secret` as names and values.
fn metadata(said: &str) -> BTreeMap<String, String> {
    said.split(',')
        .filter_map(|pair| {
            let mut pair = pair.split_whitespace();
            let name = pair.next()?.to_ascii_lowercase();
            let value = STANDARD.decode(pair.next().unwrap_or_default()).ok()?;
            Some((name, text_of(&value)))
        })
        .collect()
}

fn create(mount: &Mount, bucket: &mut Bucket, asked: &Request<'_>) -> Answer {
    let concat = asked.header("upload-concat").unwrap_or_default();
    if let Some(parts) = concat.strip_prefix("final;") {
        return put_together(mount, bucket, asked, parts);
    }
    let length = asked.number("upload-length");
    match asked.header("upload-defer-length") {
        Some("1") if length.is_none() => {}
        None if length.is_some() => {}
        _ => {
            return refused(
                400,
                "either Upload-Length or `Upload-Defer-Length: 1` is needed",
            );
        }
    }

    let id = mount.name(bucket);
    let mut upload = Upload::new(Speaks::Tus, id.clone(), asked.now);
    upload.length = length;
    upload.is_partial = concat == "partial";
    describe(&mut upload, asked);
    let fits = match length {
        // What a part is of may be larger or smaller.
        Some(_) if upload.is_partial => Ok(()),
        Some(length) => mount.fits(length),
        None => Ok(()),
    };
    if let Err(why) = fits.and_then(|()| mount.fits_type(&upload.media)) {
        return unfit(&why);
    }
    bucket.uploads.insert(id.clone(), upload);

    let answer = if asked.body().is_empty() {
        finish(mount, bucket, asked, &id).unwrap_or_else(|| Answer::new(201))
    } else {
        let taken = take(mount, bucket, asked, &id);
        if taken.0.status != http::StatusCode::from_u16(204).ok() {
            return taken;
        }
        let offset = bucket.uploads.get(&id).map_or(0, Upload::offset);
        Answer::new(201).with("upload-offset", offset)
    };
    if answer.0.status == http::StatusCode::from_u16(201).ok() {
        let answer = answer.with("location", mount.url(&id));
        return expiring(mount, bucket, asked, &id, answer);
    }
    answer
}

fn describe(upload: &mut Upload, asked: &Request<'_>) {
    let Some(said) = asked.header("upload-metadata") else {
        return;
    };
    upload.metadata = metadata(said);
    let media = ["filetype", "type", "contenttype", "content_type"];
    let media = media.iter().find_map(|name| upload.metadata.get(*name));
    upload.media = media.cloned().unwrap_or_default();
    upload.said = Some(said.to_string());
}

/// One upload of several that were sent at the same time.
fn put_together(mount: &Mount, bucket: &mut Bucket, asked: &Request<'_>, parts: &str) -> Answer {
    let mut held = Vec::new();
    for part in parts.split_whitespace() {
        let id = super::decoded(part.rsplit('/').next().unwrap_or(part));
        match bucket.uploads.get(&id) {
            Some(part) if part.is_partial && part.is_whole() => held.extend_from_slice(&part.held),
            Some(_) => return refused(400, "a part of it is not finished"),
            None => return refused(404, "a part of it is not here"),
        }
    }
    if let Err(why) = mount.fits(held.len()) {
        return unfit(&why);
    }
    let id = mount.name(bucket);
    let mut upload = Upload::new(Speaks::Tus, id.clone(), asked.now);
    upload.length = Some(held.len());
    upload.held = held;
    describe(&mut upload, asked);
    bucket.uploads.insert(id.clone(), upload);
    match finish(mount, bucket, asked, &id) {
        Some(failed) => failed,
        None => Answer::new(201).with("location", mount.url(&id)),
    }
}

/// Keep the file if all of it is there. Says only what went wrong with that.
fn finish(mount: &Mount, bucket: &mut Bucket, asked: &Request<'_>, id: &str) -> Option<Answer> {
    let upload = bucket.uploads.get_mut(id)?;
    if upload.is_partial || !upload.is_whole() {
        return None;
    }
    let file = upload.finish(asked.now);
    let failed = mount.keep(bucket, id, file).err()?;
    bucket.uploads.remove(id);
    Some(refused(500, &failed.to_string()))
}

fn expiring(
    mount: &Mount,
    bucket: &Bucket,
    asked: &Request<'_>,
    id: &str,
    answer: Answer,
) -> Answer {
    let Some(upload) = bucket.uploads.get(id).filter(|upload| !upload.is_done) else {
        return answer;
    };
    match mount.remains(upload, asked.now) {
        Some(remains) => {
            let until = asked.now + jiff::SignedDuration::try_from(remains).unwrap_or_default();
            answer.with("upload-expires", super::http_date(until))
        }
        None => answer,
    }
}

fn head(mount: &Mount, bucket: &Bucket, asked: &Request<'_>) -> Answer {
    let Some(upload) = bucket.uploads.get(&asked.key) else {
        return missing(bucket, asked).with("cache-control", "no-store");
    };
    let mut answer = Answer::new(200)
        .with("cache-control", "no-store")
        .with("upload-offset", upload.offset());
    match upload.length {
        Some(length) => answer.set("upload-length", length),
        None => answer.set("upload-defer-length", 1),
    }
    if let Some(said) = &upload.said {
        answer.set("upload-metadata", said);
    }
    if upload.is_partial {
        answer.set("upload-concat", "partial");
    }
    expiring(mount, bucket, asked, &asked.key, answer)
}

fn patch(mount: &Mount, bucket: &mut Bucket, asked: &Request<'_>) -> Answer {
    let id = asked.key.clone();
    let Some(upload) = bucket.uploads.get_mut(&id) else {
        return missing(bucket, asked);
    };
    let Some(offset) = asked.number("upload-offset") else {
        return refused(400, "Upload-Offset is needed");
    };
    if offset != upload.offset() {
        return refused(409, "Upload-Offset is not where the upload is")
            .with("upload-offset", upload.offset());
    }
    if let Some(length) = asked.number("upload-length") {
        if upload.length.is_some_and(|known| known != length) || length < upload.offset() {
            return refused(400, "the length is known, and is another");
        }
        if let Err(why) = mount.fits(length) {
            return unfit(&why);
        }
        upload.length = Some(length);
    }
    let answer = take(mount, bucket, asked, &id);
    expiring(mount, bucket, asked, &id, answer)
}

/// Add the body of a request to an upload.
fn take(mount: &Mount, bucket: &mut Bucket, asked: &Request<'_>, id: &str) -> Answer {
    if asked.media() != PIECE {
        return refused(
            415,
            "Content-Type has to be application/offset+octet-stream",
        );
    }
    let body = asked.body();
    let Some(held) = bucket.uploads.get(id).map(Upload::offset) else {
        return missing(bucket, asked);
    };
    let length = bucket.uploads.get(id).and_then(|upload| upload.length);
    if length.is_some_and(|length| held + body.len() > length) {
        return refused(413, "that is more than Upload-Length");
    }
    if let Err(why) = mount.fits_below(held + body.len()) {
        return unfit(&why);
    }
    if mount
        .config
        .max_part_size
        .as_ref()
        .is_some_and(|most| body.len() > most.bytes)
    {
        return refused(413, "that is too much for one request");
    }
    if let Some(checksum) = asked.header("upload-checksum") {
        let (name, wanted) = checksum.split_once(' ').unwrap_or((checksum, ""));
        let made = match name {
            "sha1" => sha1::Sha1::digest(body).to_vec(),
            "md5" => md5::Md5::digest(body).to_vec(),
            "sha256" => sha2::Sha256::digest(body).to_vec(),
            _ => return refused(400, "that checksum is not known here"),
        };
        if STANDARD.encode(made) != wanted.trim() {
            return refused(460, "the checksum is another");
        }
    }
    let cut = mount.cut(bucket, id, held, body);
    let Some(upload) = bucket.uploads.get_mut(id) else {
        return missing(bucket, asked);
    };
    if let Some(most) = cut {
        upload.held.extend(body.iter().take(most));
        return Answer::broken_off();
    }
    upload.held.extend_from_slice(body);
    let offset = held + body.len();
    finish(mount, bucket, asked, id)
        .unwrap_or_else(|| Answer::new(204).with("upload-offset", offset))
}

fn delete(bucket: &mut Bucket, asked: &Request<'_>) -> Answer {
    if bucket.uploads.remove(&asked.key).is_none() {
        return missing(bucket, asked);
    }
    bucket.objects.remove(&asked.key);
    bucket.expired.insert(asked.key.clone());
    Answer::new(204)
}
