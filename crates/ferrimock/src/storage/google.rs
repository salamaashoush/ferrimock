//! Resumable uploads of Google Cloud Storage: a session that is begun with a
//! `POST`, and takes the file by `PUT` with a `Content-Range`.

use serde_json::json;

use super::{Answer, Bucket, Mount, Request, Speaks, Unfit, Upload};

pub(super) fn is_one(asked: &Request<'_>) -> bool {
    asked.asks("upload_id").is_some()
        || asked.asks("uploadType") == Some("resumable")
        || asked.header("x-goog-resumable") == Some("start")
}

fn refused(status: u16, why: &str) -> Answer {
    Answer::new(status).json(&json!({ "error": { "code": status, "message": why } }))
}

fn unfit(why: &Unfit) -> Answer {
    let status = match why {
        Unfit::TooLarge(_) => 413,
        Unfit::TooSmall(_) | Unfit::Type(_) => 400,
    };
    refused(status, &why.why())
}

pub(super) fn answer(mount: &Mount, bucket: &mut Bucket, asked: &Request<'_>) -> Answer {
    match (asked.method, asked.asks("upload_id")) {
        ("POST", None) => begin(mount, bucket, asked),
        ("PUT" | "POST", Some(id)) => take(mount, bucket, asked, id),
        ("DELETE", Some(id)) if bucket.uploads.remove(id).is_some() => {
            // The status that it has there, which is nobody else's.
            Answer::new(499)
        }
        (_, Some(_)) => refused(404, "there is no such upload"),
        _ => refused(405, "a session is begun with POST"),
    }
}

fn begin(mount: &Mount, bucket: &mut Bucket, asked: &Request<'_>) -> Answer {
    // The metadata of the JSON API is the body, and its name the one in the URL.
    let said = serde_json::from_slice::<serde_json::Value>(asked.body()).unwrap_or_default();
    let named = asked.asks("name").or_else(|| said.get("name")?.as_str());
    let is_json = asked.asks("uploadType").is_some();
    let id = mount.name(bucket);
    let key = match named {
        Some(name) => name.to_string(),
        None if is_json || asked.key.is_empty() => id.clone(),
        None => asked.key.clone(),
    };
    let mut upload = Upload::new(Speaks::Google, key, asked.now);
    upload.media = asked
        .header("x-upload-content-type")
        .or_else(|| said.get("contentType")?.as_str())
        .unwrap_or(if is_json { "" } else { asked.media() })
        .to_string();
    upload.length = asked.number("x-upload-content-length");
    let metadata = said.get("metadata").and_then(|held| held.as_object());
    for (name, value) in metadata.into_iter().flatten() {
        if let Some(value) = value.as_str() {
            upload
                .metadata
                .insert(name.to_ascii_lowercase(), value.to_string());
        }
    }
    let fits = upload.length.map_or(Ok(()), |length| mount.fits(length));
    if let Err(why) = fits.and_then(|()| mount.fits_type(&upload.media)) {
        return unfit(&why);
    }
    let query = if is_json { "uploadType=resumable&" } else { "" };
    let path = mount.whole_url(asked, &asked.key);
    let location = format!("{}?{query}upload_id={id}", path.trim_end_matches('/'));
    bucket.uploads.insert(id.clone(), upload);
    Answer::new(if is_json { 200 } else { 201 })
        .with("location", location)
        .with("x-guploader-uploadid", id)
}

/// `bytes 0-524287/2000000`, `bytes 0-524287/*` or `bytes */2000000`: where it
/// starts, and how much there is.
fn range(said: &str) -> Option<(Option<usize>, Option<usize>)> {
    let (range, whole) = said.strip_prefix("bytes ")?.split_once('/')?;
    let from = match range {
        "*" => None,
        range => Some(range.split_once('-')?.0.trim().parse().ok()?),
    };
    Some((from, whole.trim().parse().ok()))
}

/// What has arrived, for a client that is to go on after it.
fn going_on(held: usize) -> Answer {
    let answer = Answer::new(308);
    match held.checked_sub(1) {
        Some(last) => answer.with("range", format!("bytes=0-{last}")),
        None => answer,
    }
}

fn take(mount: &Mount, bucket: &mut Bucket, asked: &Request<'_>, id: &str) -> Answer {
    let body = asked.body();
    let Some(upload) = bucket.uploads.get(id) else {
        let status = if bucket.expired.contains(id) {
            410
        } else {
            404
        };
        return refused(status, "there is no such upload");
    };
    if upload.is_done {
        return done(mount, bucket, upload);
    }
    let held = upload.offset();
    let (from, whole) = match asked.header("content-range") {
        Some(said) => match range(said) {
            Some(range) => range,
            None => return refused(400, "Content-Range makes no sense"),
        },
        None => (Some(0), Some(body.len())),
    };
    let Some(from) = from else {
        // Only to ask how far it is.
        if whole != Some(held) {
            return going_on(held);
        }
        return complete(mount, bucket, asked, id);
    };
    if from > held {
        return refused(503, "a part before that is missing");
    }
    // What was sent again is not taken again.
    let body = body.get(held - from..).unwrap_or_default();
    let reached = held + body.len();
    let fits = match whole {
        Some(whole) if reached > whole => {
            return refused(400, "that is more than Content-Range says");
        }
        Some(whole) => mount.fits(whole),
        None => mount.fits_below(reached),
    };
    if let Err(why) = fits {
        return unfit(&why);
    }
    // Google takes pieces of a multiple of 256 KiB, and says so where one is not.
    let cut = mount.cut(bucket, id, held, body);
    let Some(upload) = bucket.uploads.get_mut(id) else {
        return refused(404, "there is no such upload");
    };
    if let Some(most) = cut {
        upload.held.extend(body.iter().take(most));
        return Answer::broken_off();
    }
    upload.held.extend_from_slice(body);
    if whole != Some(reached) {
        return going_on(reached);
    }
    complete(mount, bucket, asked, id)
}

fn complete(mount: &Mount, bucket: &mut Bucket, asked: &Request<'_>, id: &str) -> Answer {
    let Some(upload) = bucket.uploads.get_mut(id) else {
        return refused(404, "there is no such upload");
    };
    upload.length = Some(upload.held.len());
    let key = upload.key.clone();
    let object = upload.finish(asked.now);
    if let Err(e) = mount.keep(bucket, &key, object) {
        return refused(500, &e.to_string());
    }
    match bucket.uploads.get(id) {
        Some(upload) => done(mount, bucket, upload),
        None => refused(404, "there is no such upload"),
    }
}

/// The object, as the JSON API describes one.
fn done(mount: &Mount, bucket: &Bucket, upload: &Upload) -> Answer {
    let Some(object) = bucket.objects.get(&upload.key) else {
        return refused(410, "the file is gone");
    };
    Answer::new(200)
        .json(&json!({
            "kind": "storage#object",
            "name": upload.key,
            "contentType": object.media,
            "size": object.file.bytes.len().to_string(),
            "etag": object.file.etag.trim_matches('"'),
            "metadata": object.metadata,
            "mediaLink": mount.url(&upload.key),
        }))
        .with("etag", &object.file.etag)
}
