//! Resumable Uploads for HTTP, `draft-ietf-httpbis-resumable-upload`, as of its
//! revision 16.
//!
//! There are no interim responses of the status 104: they are not asked of a
//! server that cannot send them, and most hosts of a mock cannot.

use serde_json::json;

use super::{Answer, Bucket, Mount, Request, Speaks, Unfit, Upload, UploadsConfig};

const PIECE: &str = "application/partial-upload";
const TYPES: &str = "https://iana.org/assignments/http-problem-types";

pub(super) fn is_one(asked: &Request<'_>) -> bool {
    asked.header("upload-complete").is_some()
        || asked.header("upload-offset").is_some()
        || asked.media() == PIECE
}

/// `?1` or `?0`, whatever parameters come after.
fn is_complete(asked: &Request<'_>) -> Option<bool> {
    match asked.header("upload-complete")?.split(';').next()?.trim() {
        "?1" => Some(true),
        "?0" => Some(false),
        _ => None,
    }
}

/// The limits, for a mount that has none says so with `min-size=0`.
pub(super) fn options(config: &UploadsConfig) -> String {
    let limits = limits(config);
    if limits.is_empty() {
        "min-size=0".into()
    } else {
        limits.join(", ")
    }
}

fn limits(config: &UploadsConfig) -> Vec<String> {
    let sizes = [
        ("max-size", &config.max_size),
        ("min-size", &config.min_size),
        ("max-append-size", &config.max_part_size),
        ("min-append-size", &config.min_part_size),
    ];
    let sizes = sizes
        .iter()
        .filter_map(|(name, size)| Some(format!("{name}={}", size.as_ref()?.bytes)));
    let age = config.max_age.as_ref();
    sizes
        .chain(age.map(|age| format!("max-age={}", age.0.as_secs())))
        .collect()
}

fn limited(mount: &Mount, asked: &Request<'_>, upload: Option<&Upload>, answer: Answer) -> Answer {
    let mut limits = limits(&mount.config);
    if let Some(remains) = upload.and_then(|upload| mount.remains(upload, asked.now)) {
        limits.pop();
        limits.push(format!("max-age={}", remains.as_secs()));
    }
    if limits.is_empty() {
        answer
    } else {
        answer.with("upload-limit", limits.join(", "))
    }
}

fn problem(status: u16, kind: Option<&str>, title: &str) -> Answer {
    let mut body = json!({ "title": title, "status": status });
    if let Some(kind) = kind
        && let Some(body) = body.as_object_mut()
    {
        body.insert("type".into(), format!("{TYPES}#{kind}").into());
    }
    Answer::new(status)
        .body("application/problem+json", body.to_string())
        .with("upload-complete", "?0")
}

fn missing(bucket: &Bucket, asked: &Request<'_>) -> Answer {
    let status = if bucket.expired.contains(&asked.key) {
        410
    } else {
        404
    };
    problem(status, None, "there is no such upload")
}

fn unfit(why: &Unfit) -> Answer {
    let status = match why {
        Unfit::TooLarge(_) => 413,
        Unfit::TooSmall(_) => 400,
        Unfit::Type(_) => 415,
    };
    problem(status, None, &why.why())
}

pub(super) fn answer(mount: &Mount, bucket: &mut Bucket, asked: &Request<'_>) -> Answer {
    match asked.method {
        "HEAD" | "GET" => match bucket.uploads.get(&asked.key) {
            Some(upload) => {
                let mut answer = Answer::new(204)
                    .with("cache-control", "no-store")
                    .with("upload-offset", upload.offset())
                    .with("upload-complete", if upload.is_done { "?1" } else { "?0" });
                if let Some(length) = upload.length {
                    answer.set("upload-length", length);
                }
                limited(mount, asked, Some(upload), answer)
            }
            None => missing(bucket, asked).with("cache-control", "no-store"),
        },
        "DELETE" => match bucket.uploads.remove(&asked.key) {
            Some(_) => {
                bucket.expired.insert(asked.key.clone());
                Answer::new(204)
            }
            None => missing(bucket, asked),
        },
        "PATCH" if asked.header("upload-offset").is_some() || asked.media() == PIECE => {
            append(mount, bucket, asked)
        }
        _ => create(mount, bucket, asked),
    }
}

fn create(mount: &Mount, bucket: &mut Bucket, asked: &Request<'_>) -> Answer {
    if is_complete(asked).is_none() {
        return problem(400, None, "Upload-Complete has to be ?1 or ?0");
    }
    let id = mount.name(bucket);
    let key = if asked.key.is_empty() {
        id.clone()
    } else {
        asked.key.clone()
    };
    let mut upload = Upload::new(Speaks::Draft, key, asked.now);
    upload.media = asked.media().to_string();
    if let Some(name) = asked.header("content-disposition").and_then(file_name) {
        upload.metadata.insert("filename".into(), name);
    }
    if let Err(why) = mount.fits_type(&upload.media) {
        return limited(mount, asked, None, unfit(&why));
    }
    bucket.uploads.insert(id.clone(), upload);
    let answer = take(mount, bucket, asked, &id);
    let is_going_on = answer
        .0
        .status
        .is_some_and(|status| status == http::StatusCode::NO_CONTENT);
    if is_going_on {
        let answer = Answer::new(201)
            .with("location", mount.url(&id))
            .with("upload-complete", "?0");
        return limited(mount, asked, bucket.uploads.get(&id), answer);
    }
    answer
}

fn file_name(disposition: &str) -> Option<String> {
    let (_, name) = disposition.split_once("filename=")?;
    let name = name.split(';').next()?.trim().trim_matches('"');
    Some(name.to_string())
}

fn append(mount: &Mount, bucket: &mut Bucket, asked: &Request<'_>) -> Answer {
    let Some(upload) = bucket.uploads.get(&asked.key) else {
        return missing(bucket, asked);
    };
    if asked.header("content-encoding").is_some() || asked.media() != PIECE {
        return problem(415, None, "the body has to be application/partial-upload");
    }
    let (Some(offset), Some(_)) = (asked.number("upload-offset"), is_complete(asked)) else {
        return problem(400, None, "Upload-Offset and Upload-Complete are needed");
    };
    if upload.is_done {
        return problem(400, None, "the upload is complete").with("upload-offset", upload.offset());
    }
    if offset != upload.offset() {
        let title = "offset from request does not match offset of resource";
        let body = json!({
            "type": format!("{TYPES}#mismatching-upload-offset"),
            "title": title,
            "expected-offset": upload.offset(),
            "provided-offset": offset,
        });
        return problem(409, None, title)
            .body("application/problem+json", body.to_string())
            .with("upload-offset", upload.offset());
    }
    let id = asked.key.clone();
    take(mount, bucket, asked, &id)
}

/// Add the body of a request to an upload: `204` where more is to come.
fn take(mount: &Mount, bucket: &mut Bucket, asked: &Request<'_>, id: &str) -> Answer {
    let body = asked.body();
    let is_last = is_complete(asked) == Some(true);
    let Some(upload) = bucket.uploads.get_mut(id) else {
        return missing(bucket, asked);
    };
    let held = upload.offset();
    let reached = held + body.len();
    let said = asked.number("upload-length");
    let is_consistent = [said, upload.length].iter().flatten().all(|length| {
        // The last one says how much there is, by being the last.
        !is_last || *length == reached
    }) && said
        .zip(upload.length)
        .is_none_or(|(said, known)| said == known);
    if !is_consistent {
        let title = "inconsistent length values for upload";
        return problem(400, Some("inconsistent-upload-length"), title);
    }
    let length = said.or(upload.length).or(is_last.then_some(reached));
    if length.is_some_and(|length| reached > length) {
        bucket.uploads.remove(id);
        return problem(400, None, "that is more than the length of the upload");
    }
    let fits = match length {
        Some(length) => mount.fits(length),
        None => mount.fits_below(reached),
    };
    if let Err(why) = fits {
        return limited(mount, asked, None, unfit(&why));
    }
    let config = &mount.config;
    if config
        .max_part_size
        .as_ref()
        .is_some_and(|most| body.len() > most.bytes)
    {
        let answer = problem(413, None, "that is too much for one request");
        return limited(mount, asked, None, answer);
    }
    let is_little = |least: &super::Size| !body.is_empty() && body.len() < least.bytes;
    if !is_last && config.min_part_size.as_ref().is_some_and(is_little) {
        let answer = problem(400, None, "that is too little for one request");
        return limited(mount, asked, None, answer);
    }
    let cut = mount.cut(bucket, id, held, body);
    let Some(upload) = bucket.uploads.get_mut(id) else {
        return missing(bucket, asked);
    };
    upload.length = length;
    if let Some(most) = cut {
        upload.held.extend(body.iter().take(most));
        return Answer::broken_off();
    }
    upload.held.extend_from_slice(body);
    if !is_last {
        return limited(
            mount,
            asked,
            bucket.uploads.get(id),
            Answer::new(204).with("upload-complete", "?0"),
        );
    }
    let key = upload.key.clone();
    let object = upload.finish(asked.now);
    let facts = json!({
        "key": key,
        "url": mount.url(&key),
        "size": object.file.bytes.len(),
        "type": object.media,
    });
    if let Err(e) = mount.keep(bucket, &key, object) {
        return problem(500, None, &e.to_string()).with("upload-complete", "?1");
    }
    Answer::new(201)
        .with("upload-complete", "?1")
        .with("location", mount.url(&key))
        .json(&facts)
}
