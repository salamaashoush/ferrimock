//! Signatures of version 4, as S3 has them: in a URL, in a form, or in a header.

use std::collections::BTreeMap;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

use super::{Request, hex, pairs};

/// The key that ferrimock signs with, and what it signs is always checked.
pub const KEY: &str = "ferrimock";
const SECRET: &str = "ferrimock";
const REGION: &str = "us-east-1";
const ALGORITHM: &str = "AWS4-HMAC-SHA256";
const UNSIGNED: &str = "UNSIGNED-PAYLOAD";
/// Seven days, which is as long as S3 lets a URL live.
const LONGEST: u64 = 604_800;

/// Why a signature is not good, in the words of S3.
pub(super) struct Refused {
    pub status: u16,
    pub code: &'static str,
    pub message: String,
}

fn refused(status: u16, code: &'static str, message: impl Into<String>) -> Refused {
    Refused {
        status,
        code,
        message: message.into(),
    }
}

/// `text` as S3 encodes it. The slashes of a key stay.
#[must_use]
pub fn encoded(text: &str, keeps_slashes: bool) -> String {
    if keeps_slashes {
        let parts = text.split('/').map(urlencoding::encode);
        parts.collect::<Vec<_>>().join("/")
    } else {
        urlencoding::encode(text).into_owned()
    }
}

fn hmac(key: &[u8], data: &[u8]) -> [u8; 32] {
    const BLOCK: usize = 64;
    let mut padded = [0_u8; BLOCK];
    let digest;
    let key = if key.len() > BLOCK {
        digest = Sha256::digest(key);
        digest.as_slice()
    } else {
        key
    };
    for (place, byte) in padded.iter_mut().zip(key) {
        *place = *byte;
    }
    let inner = Sha256::new()
        .chain_update(padded.map(|byte| byte ^ 0x36))
        .chain_update(data)
        .finalize();
    Sha256::new()
        .chain_update(padded.map(|byte| byte ^ 0x5c))
        .chain_update(inner)
        .finalize()
        .into()
}

/// What `text` is signed with, for a scope such as `20130524/us-east-1/s3/aws4_request`.
fn signature(secret: &str, scope: &str, text: &str) -> String {
    let start = format!("AWS4{secret}").into_bytes();
    let key = scope
        .split('/')
        .fold(start, |key, part| hmac(&key, part.as_bytes()).to_vec());
    hex(&hmac(&key, text.as_bytes()))
}

struct Canonical<'a> {
    method: &'a str,
    /// Decoded.
    path: &'a str,
    query: &'a [(String, String)],
    headers: &'a [(String, String)],
    payload: &'a str,
}

impl Canonical<'_> {
    fn signed(&self, secret: &str, date: &str, scope: &str) -> String {
        let mut query = self
            .query
            .iter()
            .filter(|(name, _)| name != "X-Amz-Signature")
            .map(|(name, value)| (encoded(name, false), encoded(value, false)))
            .collect::<Vec<_>>();
        query.sort();
        let query = query.iter().map(|(name, value)| format!("{name}={value}"));
        let query = query.collect::<Vec<_>>().join("&");
        let headers = self
            .headers
            .iter()
            .fold(String::new(), |all, (name, value)| {
                let value = value.split_whitespace().collect::<Vec<_>>().join(" ");
                format!("{all}{name}:{value}\n")
            });
        let names = self.headers.iter().map(|(name, _)| name.as_str());
        let names = names.collect::<Vec<_>>().join(";");
        let request = format!(
            "{}\n{}\n{query}\n{headers}\n{names}\n{}",
            self.method,
            encoded(self.path, true),
            self.payload
        );
        let digest = hex(&Sha256::digest(request.as_bytes()));
        signature(
            secret,
            scope,
            &format!("{ALGORITHM}\n{date}\n{scope}\n{digest}"),
        )
    }
}

fn date_of(moment: jiff::Timestamp) -> String {
    moment.strftime("%Y%m%dT%H%M%SZ").to_string()
}

fn moment_of(date: &str) -> Option<jiff::Timestamp> {
    let date = jiff::civil::DateTime::strptime("%Y%m%dT%H%M%SZ", date).ok()?;
    jiff::tz::Offset::UTC.to_timestamp(date).ok()
}

/// What a URL is signed for.
#[derive(Debug, Clone, serde::Deserialize)]
#[serde(default)]
pub struct Presign {
    /// The method that it is for.
    pub method: String,
    /// How long it is good for. With `0s` it is not any more.
    pub expires: crate::config::duration::DurationSpec,
    /// The media type that the client has to send.
    #[serde(rename = "type")]
    pub media: Option<String>,
}

impl Default for Presign {
    fn default() -> Self {
        Self {
            method: "PUT".into(),
            expires: usual_time(),
            media: None,
        }
    }
}

const fn usual_time() -> crate::config::duration::DurationSpec {
    crate::config::duration::DurationSpec(Duration::from_mins(15))
}

/// When it was signed and for how many seconds, so that no time at all is over.
fn window(expires: Duration, now: jiff::Timestamp) -> crate::Result<(jiff::Timestamp, u64)> {
    match expires.as_secs() {
        0 => Ok((now - jiff::SignedDuration::from_secs(2), 1)),
        seconds if seconds <= LONGEST => Ok((now, seconds)),
        _ => Err(crate::mp_err!(
            "a signed URL is good for seven days at most"
        )),
    }
}

/// The host and the path of `url`, and its query.
fn split(url: &str) -> crate::Result<(&str, &str, &str)> {
    let rest = url.split_once("://").map(|(_, rest)| rest).ok_or_else(|| {
        crate::mp_err!("`{url}` cannot be signed: it needs a host, since that is signed as well")
    })?;
    let (rest, query) = rest.split_once('?').unwrap_or((rest, ""));
    let at = rest.find('/').unwrap_or(rest.len());
    let (host, path) = rest.split_at(at);
    Ok((host, if path.is_empty() { "/" } else { path }, query))
}

/// `url` with a signature, as a server gives it to a client that is to send or
/// fetch a file.
///
/// # Errors
///
/// Returns an error where the URL has no host, or the time is too long.
pub fn presign(url: &str, wanted: &Presign) -> crate::Result<String> {
    let (host, path, query) = split(url)?;
    let (from, seconds) = window(wanted.expires.0, jiff::Timestamp::now())?;
    let date = date_of(from);
    let scope = format!("{}/{REGION}/s3/aws4_request", from.strftime("%Y%m%d"));
    let mut headers = vec![("host".to_string(), host.to_string())];
    if let Some(media) = &wanted.media {
        headers.insert(0, ("content-type".to_string(), media.clone()));
    }
    let names = headers.iter().map(|(name, _)| name.as_str());
    let names = names.collect::<Vec<_>>().join(";");
    let mut query = pairs(query);
    for (name, value) in [
        ("X-Amz-Algorithm", ALGORITHM.to_string()),
        ("X-Amz-Credential", format!("{KEY}/{scope}")),
        ("X-Amz-Date", date.clone()),
        ("X-Amz-Expires", seconds.to_string()),
        ("X-Amz-SignedHeaders", names),
    ] {
        query.push((name.to_string(), value));
    }
    let signature = Canonical {
        method: &wanted.method.to_ascii_uppercase(),
        path: &super::decoded(path),
        query: &query,
        headers: &headers,
        payload: UNSIGNED,
    }
    .signed(SECRET, &date, &scope);
    query.push(("X-Amz-Signature".to_string(), signature));
    let query = query
        .iter()
        .map(|(name, value)| format!("{}={}", encoded(name, false), encoded(value, false)));
    let whole = url.split('?').next().unwrap_or(url);
    Ok(format!("{whole}?{}", query.collect::<Vec<_>>().join("&")))
}

/// What a form is signed for.
#[derive(Debug, Clone, serde::Deserialize)]
#[serde(default)]
pub struct PresignForm {
    /// Where the file will be. `${filename}` in it is the name that it has.
    pub key: String,
    pub expires: crate::config::duration::DurationSpec,
    pub max_size: Option<super::Size>,
    /// The media type, or how it starts, such as `image/*`.
    #[serde(rename = "type")]
    pub media: Option<String>,
}

impl Default for PresignForm {
    fn default() -> Self {
        Self {
            key: "${filename}".into(),
            expires: usual_time(),
            max_size: None,
            media: None,
        }
    }
}

/// `{ url, fields }` of a form that a browser can send a file with, as
/// `createPresignedPost` of the AWS SDK gives it.
///
/// # Errors
///
/// Returns an error where the time is too long.
pub fn presign_form(url: &str, wanted: &PresignForm) -> crate::Result<Value> {
    let (from, seconds) = window(wanted.expires.0, jiff::Timestamp::now())?;
    let date = date_of(from);
    let scope = format!("{}/{REGION}/s3/aws4_request", from.strftime("%Y%m%d"));
    let until =
        from + jiff::SignedDuration::try_from(Duration::from_secs(seconds)).unwrap_or_default();
    let mut fields = serde_json::Map::new();
    let mut conditions = Vec::new();
    match wanted.key.strip_suffix("${filename}") {
        Some(start) => conditions.push(json!(["starts-with", "$key", start])),
        None => conditions.push(json!({ "key": wanted.key })),
    }
    fields.insert("key".into(), wanted.key.clone().into());
    if let Some(media) = &wanted.media {
        if let Some(start) = media.strip_suffix('*') {
            conditions.push(json!(["starts-with", "$Content-Type", start]));
        } else {
            conditions.push(json!({ "Content-Type": media }));
            fields.insert("Content-Type".into(), media.clone().into());
        }
    }
    if let Some(most) = &wanted.max_size {
        conditions.push(json!(["content-length-range", 0, most.bytes]));
    }
    for (name, value) in [
        ("x-amz-algorithm", ALGORITHM.to_string()),
        ("x-amz-credential", format!("{KEY}/{scope}")),
        ("x-amz-date", date),
    ] {
        conditions.push(json!({ name: value }));
        fields.insert(name.into(), value.into());
    }
    let policy = json!({
        "expiration": until.strftime("%Y-%m-%dT%H:%M:%S.000Z").to_string(),
        "conditions": conditions,
    });
    let policy = STANDARD.encode(policy.to_string());
    let signed = signature(SECRET, &scope, &policy);
    fields.insert("policy".into(), policy.into());
    fields.insert("x-amz-signature".into(), signed.into());
    Ok(json!({ "url": url, "fields": fields }))
}

/// The secret of `credential`, and its scope. None where nobody knows it, which
/// is only wrong where the mock names the keys that there are.
fn secret_of<'a>(
    credential: &'a str,
    keys: &'a BTreeMap<String, String>,
) -> Result<(Option<&'a str>, &'a str), Refused> {
    let malformed = || {
        refused(
            400,
            "AuthorizationQueryParametersError",
            "Error parsing the X-Amz-Credential parameter",
        )
    };
    // The key may have a slash in it, and the scope has four parts.
    let start = credential.rmatch_indices('/').nth(3);
    let (id, scope) = start
        .and_then(|(at, _)| credential.split_at_checked(at))
        .ok_or_else(malformed)?;
    let scope = scope.trim_start_matches('/');
    match keys.get(id) {
        Some(secret) => Ok((Some(secret), scope)),
        None if id == KEY => Ok((Some(SECRET), scope)),
        None if keys.is_empty() => Ok((None, scope)),
        None => Err(refused(
            403,
            "InvalidAccessKeyId",
            "The AWS Access Key Id you provided does not exist in our records.",
        )),
    }
}

fn mismatch() -> Refused {
    refused(
        403,
        "SignatureDoesNotMatch",
        "The request signature we calculated does not match the signature you provided. Check \
         your key and signing method.",
    )
}

/// Whether the request is signed, which is an error where that is not good.
pub(super) fn check(
    asked: &Request<'_>,
    host: Option<&str>,
    keys: &BTreeMap<String, String>,
) -> Result<bool, Refused> {
    if asked.asks("X-Amz-Signature").is_some() {
        return check_url(asked, host, keys).map(|()| true);
    }
    if let (Some(date), Some(seconds)) = (asked.asks("X-Goog-Date"), asked.asks("X-Goog-Expires")) {
        // Signed with a private key, which nobody has here. Its time is plain.
        let until = moment_of(date).zip(seconds.parse::<i64>().ok());
        let is_over = until.is_none_or(|(from, seconds)| {
            from + jiff::SignedDuration::from_secs(seconds) < asked.now
        });
        return if is_over {
            Err(refused(400, "ExpiredToken", "Invalid argument."))
        } else {
            Ok(true)
        };
    }
    match asked.header("authorization") {
        Some(held) if held.starts_with(ALGORITHM) => {
            check_header(asked, held, host, keys).map(|()| true)
        }
        held => Ok(held.is_some()),
    }
}

fn headers_of(asked: &Request<'_>, names: &str, host: Option<&str>) -> Vec<(String, String)> {
    names
        .split(';')
        .map(|name| {
            let value = match name {
                "host" => asked.header("host").or(host),
                name => asked.header(name),
            };
            (name.to_string(), value.unwrap_or_default().to_string())
        })
        .collect()
}

fn check_url(
    asked: &Request<'_>,
    host: Option<&str>,
    keys: &BTreeMap<String, String>,
) -> Result<(), Refused> {
    let needs = |name: &str| {
        asked.asks(name).ok_or_else(|| {
            refused(
                400,
                "AuthorizationQueryParametersError",
                "Query-string authentication version 4 requires the X-Amz-Algorithm, \
                 X-Amz-Credential, X-Amz-Signature, X-Amz-Date, X-Amz-SignedHeaders, and \
                 X-Amz-Expires parameters.",
            )
        })
    };
    let wrong = |why: &str| refused(400, "AuthorizationQueryParametersError", why);
    if needs("X-Amz-Algorithm")? != ALGORITHM {
        return Err(wrong("X-Amz-Algorithm only supports \"AWS4-HMAC-SHA256\""));
    }
    let date = needs("X-Amz-Date")?;
    let from = moment_of(date).ok_or_else(|| {
        wrong("X-Amz-Date must be in the ISO8601 Long Format \"yyyyMMdd'T'HHmmss'Z'\"")
    })?;
    let seconds = needs("X-Amz-Expires")?;
    let seconds = seconds
        .parse::<u64>()
        .map_err(|_| wrong("X-Amz-Expires should be a number"))?;
    if seconds > LONGEST {
        return Err(wrong(
            "X-Amz-Expires must be less than a week (in seconds); that is, the given \
             X-Amz-Expires must be less than 604800 seconds",
        ));
    }
    let age = asked.now.duration_since(from).as_secs();
    if age < -900 {
        return Err(refused(403, "AccessDenied", "Request is not yet valid"));
    }
    if age > i64::try_from(seconds).unwrap_or(i64::MAX) {
        return Err(refused(403, "AccessDenied", "Request has expired"));
    }
    let (secret, scope) = secret_of(needs("X-Amz-Credential")?, keys)?;
    let headers = headers_of(asked, needs("X-Amz-SignedHeaders")?, host);
    let Some(secret) = secret else { return Ok(()) };
    let path = super::decoded(asked.path);
    let canonical = Canonical {
        method: asked.method,
        path: &path,
        query: &asked.query,
        headers: &headers,
        payload: asked.asks("X-Amz-Content-Sha256").unwrap_or(UNSIGNED),
    };
    if canonical.signed(secret, date, scope) == needs("X-Amz-Signature")? {
        Ok(())
    } else {
        Err(mismatch())
    }
}

fn check_header(
    asked: &Request<'_>,
    held: &str,
    host: Option<&str>,
    keys: &BTreeMap<String, String>,
) -> Result<(), Refused> {
    let malformed = || {
        refused(
            400,
            "AuthorizationHeaderMalformed",
            "The authorization header that you provided is not valid.",
        )
    };
    let part = |name: &str| {
        held.trim_start_matches(ALGORITHM)
            .split(',')
            .find_map(|part| part.trim().strip_prefix(name)?.strip_prefix('='))
            .ok_or_else(malformed)
    };
    let date = asked.header("x-amz-date").ok_or_else(malformed)?;
    let from = moment_of(date).ok_or_else(malformed)?;
    if asked.now.duration_since(from).as_secs().abs() > 900 {
        return Err(refused(
            403,
            "RequestTimeTooSkewed",
            "The difference between the request time and the current time is too large.",
        ));
    }
    let (secret, scope) = secret_of(part("Credential")?, keys)?;
    let Some(secret) = secret else { return Ok(()) };
    let path = super::decoded(asked.path);
    let headers = headers_of(asked, part("SignedHeaders")?, host);
    let canonical = Canonical {
        method: asked.method,
        path: &path,
        query: &asked.query,
        headers: &headers,
        payload: asked.header("x-amz-content-sha256").unwrap_or(UNSIGNED),
    };
    if canonical.signed(secret, date, scope) == part("Signature")? {
        Ok(())
    } else {
        Err(mismatch())
    }
}

/// Whether the fields of a form are what its policy allows, by lowercase names.
/// A form without a policy is one that is not signed.
pub(super) fn check_form(
    fields: &BTreeMap<String, String>,
    size: usize,
    now: jiff::Timestamp,
    keys: &BTreeMap<String, String>,
) -> Result<bool, Refused> {
    let Some(policy) = fields.get("policy") else {
        return Ok(false);
    };
    let malformed = |why: &str| {
        refused(
            400,
            "InvalidPolicyDocument",
            format!("Invalid Policy: {why}"),
        )
    };
    let read = STANDARD
        .decode(policy.trim())
        .ok()
        .and_then(|text| serde_json::from_slice::<Value>(&text).ok())
        .ok_or_else(|| malformed("Invalid JSON."))?;
    let field = |name: &str| fields.get(name).map_or("", String::as_str);
    let (secret, scope) = secret_of(field("x-amz-credential"), keys)?;
    if let Some(secret) = secret
        && signature(secret, scope, policy) != field("x-amz-signature")
    {
        return Err(mismatch());
    }
    let until = read
        .get("expiration")
        .and_then(Value::as_str)
        .and_then(|until| until.parse::<jiff::Timestamp>().ok())
        .ok_or_else(|| malformed("Invalid 'expiration' value."))?;
    if until < now {
        let why = "Invalid according to Policy: Policy expired.";
        return Err(refused(403, "AccessDenied", why));
    }
    let conditions = read.get("conditions").and_then(Value::as_array);
    for condition in conditions.into_iter().flatten() {
        let failed = || {
            let why = format!("Invalid according to Policy: Policy Condition failed: {condition}");
            refused(403, "AccessDenied", why)
        };
        let text = |at: usize| condition[at].as_str().unwrap_or_default();
        // What is not a field of the form is the bucket, which is this mount.
        let is_held = |name: &str, holds: &dyn Fn(&str) -> bool| {
            let name = name.trim_start_matches('$').to_ascii_lowercase();
            name == "bucket" || holds(field(&name))
        };
        let holds = match condition {
            Value::Object(wanted) => wanted
                .iter()
                .all(|(name, wanted)| is_held(name, &|held| wanted.as_str() == Some(held))),
            Value::Array(_) if text(0).eq_ignore_ascii_case("content-length-range") => {
                let bound = |at: usize| {
                    let number = &condition[at];
                    number
                        .as_u64()
                        .or_else(|| number.as_str()?.parse().ok())
                        .unwrap_or(0)
                };
                if (size as u64) > bound(2) {
                    let why = "Your proposed upload exceeds the maximum allowed size";
                    return Err(refused(400, "EntityTooLarge", why));
                }
                if (size as u64) < bound(1) {
                    let why = "Your proposed upload is smaller than the minimum allowed size";
                    return Err(refused(400, "EntityTooSmall", why));
                }
                true
            }
            Value::Array(_) if text(0).eq_ignore_ascii_case("starts-with") => {
                is_held(text(1), &|held| held.starts_with(text(2)))
            }
            Value::Array(_) => is_held(text(1), &|held| held == text(2)),
            _ => return Err(malformed("Invalid 'conditions' value.")),
        };
        if !holds {
            return Err(failed());
        }
    }
    Ok(true)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// The example of the documentation of S3.
    #[test]
    fn a_signature_is_the_one_of_the_documentation() {
        let pair = |name: &str, value: &str| (name.to_string(), value.to_string());
        let scope = "20130524/us-east-1/s3/aws4_request";
        let signed = Canonical {
            method: "GET",
            path: "/test.txt",
            query: &[
                pair("X-Amz-Algorithm", ALGORITHM),
                pair("X-Amz-Credential", &format!("AKIAIOSFODNN7EXAMPLE/{scope}")),
                pair("X-Amz-Date", "20130524T000000Z"),
                pair("X-Amz-Expires", "86400"),
                pair("X-Amz-SignedHeaders", "host"),
            ],
            headers: &[pair("host", "examplebucket.s3.amazonaws.com")],
            payload: UNSIGNED,
        }
        .signed(
            "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
            "20130524T000000Z",
            scope,
        );
        assert_eq!(
            signed,
            "aeeed9bbccd4d02ee5c0109b86d86835f995330da4c265957d157751f604d404"
        );
    }

    #[test]
    fn a_long_key_is_hashed_first() {
        // RFC 4231, test case 6.
        let made = hmac(
            &[0xaa; 131],
            b"Test Using Larger Than Block-Size Key - Hash Key First",
        );
        assert_eq!(
            hex(&made),
            "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"
        );
    }

    #[test]
    fn what_has_no_host_cannot_be_signed() {
        assert!(presign("/files/a.txt", &Presign::default()).is_err());
    }
}
