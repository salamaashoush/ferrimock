#![allow(clippy::unwrap_used, clippy::panic, clippy::indexing_slicing)]

use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use rustc_hash::FxHashMap;
use serde_json::json;

use super::*;

struct Client {
    mount: Mount,
}

struct Got {
    status: u16,
    headers: FxHashMap<String, String>,
    body: String,
}

impl Got {
    fn header(&self, name: &str) -> &str {
        self.headers.get(name).map_or("", String::as_str)
    }

    fn is_broken_off(&self) -> bool {
        self.header(NETWORK_ERROR_HEADER) == "1"
    }

    fn inside(&self, name: &str) -> &str {
        let after = self.body.split(&format!("<{name}>")).nth(1).unwrap();
        after.split(&format!("</{name}>")).next().unwrap()
    }
}

impl Client {
    fn new(config: serde_json::Value) -> Self {
        Self {
            mount: Mount {
                base: "/files".into(),
                origin: None,
                config: serde_json::from_value(config).unwrap(),
                world: Arc::new(World::new()),
            },
        }
    }

    fn send(&self, line: &str, headers: &[(&str, &str)], body: &[u8]) -> Got {
        let (method, uri) = line.split_once(' ').unwrap();
        let uri = uri.strip_prefix("http://localhost").unwrap_or(uri);
        let mut held = headers
            .iter()
            .map(|(name, value)| ((*name).to_string(), (*value).to_string()))
            .collect::<FxHashMap<_, _>>();
        held.entry("host".into()).or_insert("localhost".into());
        let ctx = RequestContext {
            method: method.into(),
            uri: uri.into(),
            path: uri.split('?').next().unwrap().into(),
            headers: held,
            body_bytes: Some(Bytes::copy_from_slice(body)),
            ..RequestContext::default()
        };
        let answer = self.mount.answer(&ctx);
        Got {
            status: answer.status.unwrap().as_u16(),
            headers: answer.headers.unwrap_or_default(),
            body: text_of(&answer.body),
        }
    }
}

const TUS: (&str, &str) = ("tus-resumable", "1.0.0");
const PIECE: (&str, &str) = ("content-type", "application/offset+octet-stream");
const PARTIAL: (&str, &str) = ("content-type", "application/partial-upload");

#[test]
fn tus_goes_on_where_it_was_broken_off() {
    let client = Client::new(json!({ "interrupt": 4, "max_size": "1kB", "max_age": "1h" }));
    let name = format!("filename {},is_draft", STANDARD.encode("a.txt"));
    let begun = client.send(
        "POST /files",
        &[TUS, ("upload-length", "10"), ("upload-metadata", &name)],
        b"",
    );
    assert_eq!(begun.status, 201);
    assert!(begun.header("upload-expires").ends_with("GMT"));
    let at = begun.header("location").to_string();
    let patch = |offset: &str, body: &[u8]| {
        let line = format!("PATCH {at}");
        client.send(&line, &[TUS, PIECE, ("upload-offset", offset)], body)
    };

    assert!(patch("0", b"0123456789").is_broken_off());
    let head = client.send(&format!("HEAD {at}"), &[TUS], b"");
    assert_eq!(
        [head.header("upload-offset"), head.header("upload-length")],
        ["4", "10"]
    );
    assert_eq!(head.header("upload-metadata"), name);
    assert_eq!(head.header("cache-control"), "no-store");

    assert_eq!(patch("0", b"0123").status, 409);
    assert_eq!(patch("4", b"4567890").status, 413, "more than it has");
    let last = patch("4", b"456789");
    assert_eq!((last.status, last.header("upload-offset")), (204, "10"));
    // Still there for a client that has missed the answer, and to be fetched.
    let head = client.send(&format!("HEAD {at}"), &[TUS], b"");
    assert_eq!(head.header("upload-offset"), "10");
    assert_eq!(
        client.send(&format!("GET {at}"), &[], b"").body,
        "0123456789"
    );

    assert_eq!(
        client.send(&format!("DELETE {at}"), &[TUS], b"").status,
        204
    );
    assert_eq!(client.send(&format!("HEAD {at}"), &[TUS], b"").status, 410);
    assert_eq!(client.send("HEAD /files/other", &[TUS], b"").status, 404);
}

#[test]
fn tus_refuses_what_is_wrong() {
    let client = Client::new(json!({ "max_size": 8, "types": ["image/*"] }));
    let post = |headers: &[(&str, &str)], body: &[u8]| {
        let headers = [&[TUS], headers].concat();
        client.send("POST /files", &headers, body)
    };
    let image = format!("filetype {}", STANDARD.encode("image/png"));
    let image = ("upload-metadata", image.as_str());
    let old = client.send("POST /files", &[("tus-resumable", "0.2.2")], b"");
    assert_eq!((old.status, old.header("tus-version")), (412, "1.0.0"));
    assert_eq!(post(&[], b"").status, 400);
    assert_eq!(post(&[("upload-defer-length", "2")], b"").status, 400);
    assert_eq!(post(&[("upload-length", "9"), image], b"").status, 413);
    assert_eq!(post(&[("upload-length", "8")], b"").status, 415);

    let begun = post(&[("upload-defer-length", "1"), image, PIECE], b"hello");
    assert_eq!((begun.status, begun.header("upload-offset")), (201, "5"));
    let at = begun.header("location").to_string();
    let head = client.send(&format!("HEAD {at}"), &[TUS], b"");
    assert_eq!(head.header("upload-defer-length"), "1");
    let patch = |headers: &[(&str, &str)], body: &[u8]| {
        let headers = [&[TUS, ("upload-offset", "5")], headers].concat();
        client.send(&format!("PATCH {at}"), &headers, body)
    };
    assert_eq!(patch(&[], b"abc").status, 415);
    // The example of the specification, and one that is another.
    let sum = "sha1 Kq5sNclPz7QV2+lfQIuc6R7oRu0=";
    assert_eq!(
        patch(&[PIECE, ("upload-checksum", sum)], b"abc").status,
        460
    );
    let unknown = patch(&[PIECE, ("upload-checksum", "crc99 AA==")], b"abc");
    assert_eq!(unknown.status, 400);
    let sum = format!("md5 {}", STANDARD.encode(md5::Md5::digest(b"abc")));
    let headers = [PIECE, ("upload-checksum", &sum), ("upload-length", "8")];
    assert_eq!(patch(&headers, b"abc").status, 204);
    assert_eq!(client.send(&format!("GET {at}"), &[], b"").body, "helloabc");
}

#[test]
fn tus_puts_parts_together() {
    let client = Client::new(json!({}));
    let part = |body: &[u8]| {
        let length = body.len().to_string();
        let headers = [
            TUS,
            PIECE,
            ("upload-concat", "partial"),
            ("upload-length", &length),
        ];
        let made = client.send("POST /files", &headers, body);
        made.header("location").to_string()
    };
    let (one, two) = (part(b"one "), part(b"two"));
    let both = format!("final;{one} http://localhost{two}");
    let made = client.send("POST /files", &[TUS, ("upload-concat", &both)], b"");
    assert_eq!(made.status, 201);
    let at = made.header("location");
    assert_eq!(client.send(&format!("GET {at}"), &[], b"").body, "one two");
    // A part is no file.
    assert_eq!(client.send(&format!("GET {one}"), &[], b"").status, 404);
}

#[test]
fn the_draft_goes_on_where_it_was_broken_off() {
    let client = Client::new(json!({ "interrupt": 4, "max_size": 100 }));
    let limits = client.send("OPTIONS /files", &[], b"");
    assert_eq!(limits.header("upload-limit"), "max-size=100");
    assert!(limits.header("tus-extension").contains("creation"));

    let begun = client.send(
        "POST /files",
        &[
            ("upload-complete", "?0"),
            ("upload-length", "10"),
            ("content-type", "text/plain"),
        ],
        b"012",
    );
    assert_eq!((begun.status, begun.header("upload-complete")), (201, "?0"));
    let at = begun.header("location").to_string();
    let patch = |offset: &str, complete: &str, body: &[u8]| {
        let headers = [
            PARTIAL,
            ("upload-offset", offset),
            ("upload-complete", complete),
        ];
        client.send(&format!("PATCH {at}"), &headers, body)
    };
    assert!(patch("3", "?0", b"3456").is_broken_off());
    let head = client.send(&format!("HEAD {at}"), &[], b"");
    assert_eq!(head.status, 204);
    assert_eq!(
        ["upload-offset", "upload-complete", "upload-length"].map(|name| head.header(name)),
        ["4", "?0", "10"]
    );

    let wrong = patch("3", "?1", b"3456789");
    assert_eq!((wrong.status, wrong.header("upload-offset")), (409, "4"));
    let said: serde_json::Value = serde_json::from_str(&wrong.body).unwrap();
    assert_eq!([&said["expected-offset"], &said["provided-offset"]], [4, 3]);
    let short = patch("4", "?1", b"4");
    assert_eq!((short.status, short.header("upload-complete")), (400, "?0"));
    assert!(short.body.contains("inconsistent-upload-length"));

    let done = patch("4", "?1", b"456789");
    assert_eq!((done.status, done.header("upload-complete")), (201, "?1"));
    let file = client.send(&format!("GET {}", done.header("location")), &[], b"");
    assert_eq!(
        (file.body.as_str(), file.header("content-type")),
        ("0123456789", "text/plain")
    );
    let head = client.send(&format!("HEAD {at}"), &[], b"");
    assert_eq!(head.header("upload-complete"), "?1");
    assert_eq!(patch("10", "?1", b"").status, 400);
}

#[test]
fn the_draft_takes_a_file_at_once_and_no_more_than_was_said() {
    let client = Client::new(json!({ "max_part_size": 5, "min_part_size": 2 }));
    let whole = client.send("PUT /files/a/b.txt", &[("upload-complete", "?1")], b"hello");
    assert_eq!(whole.status, 201);
    assert_eq!(whole.header("location"), "/files/a/b.txt");
    let large = client.send("POST /files", &[("upload-complete", "?1")], b"123456");
    assert_eq!(large.status, 413);
    assert_eq!(
        large.header("upload-limit"),
        "max-append-size=5, min-append-size=2"
    );

    let begin = [("upload-complete", "?0"), ("upload-length", "3")];
    let begun = client.send("POST /files", &begin, b"12");
    let at = begun.header("location");
    let headers = [PARTIAL, ("upload-offset", "2"), ("upload-complete", "?0")];
    let line = format!("PATCH {at}");
    assert_eq!(client.send(&line, &headers, b"3").status, 400, "too little");
    assert_eq!(client.send(&line, &headers, b"345").status, 400, "too much");
    assert_eq!(
        client.send(&line, &headers, b"3").status,
        404,
        "and then it is gone"
    );

    let begun = client.send("POST /files", &begin, b"");
    let at = begun.header("location");
    let line = format!("DELETE {at}");
    assert_eq!(client.send(&line, &[], b"").status, 204);
    let headers = [PARTIAL, ("upload-offset", "0"), ("upload-complete", "?1")];
    let late = client.send(&format!("PATCH {at}"), &headers, b"123");
    assert_eq!(late.status, 410);
}

fn signed(line: &str, wanted: serde_json::Value) -> String {
    let wanted = crate::config::from_code(wanted, &[]).unwrap();
    let url = format!("http://localhost{line}");
    sign::presign(&url, &wanted).unwrap()
}

#[test]
fn a_presigned_url_is_good_for_what_it_says() {
    let client = Client::new(json!({ "signed": true }));
    let put = signed("/files/a%20b.png", json!({ "type": "image/png" }));
    let image = ("content-type", "image/png");
    let made = client.send(&format!("PUT {put}"), &[image], b"png");
    assert_eq!(made.status, 200, "{}", made.body);
    let sum = hex(&md5::Md5::digest(b"png"));
    assert_eq!(made.header("etag"), format!("\"{sum}\""));

    let refusal = |line: &str, headers: &[(&str, &str)]| {
        let got = client.send(line, headers, b"png");
        (got.status, got.inside("Code").to_string())
    };
    let mismatch = (403, "SignatureDoesNotMatch".to_string());
    assert_eq!(
        refusal(&format!("PUT {put}"), &[("content-type", "text/html")]),
        mismatch
    );
    assert_eq!(refusal(&format!("GET {put}"), &[image]), mismatch);
    let other = put.replace("b.png", "c.png");
    assert_eq!(refusal(&format!("PUT {other}"), &[image]), mismatch);
    let denied = (403, "AccessDenied".to_string());
    assert_eq!(refusal("GET /files/a%20b.png", &[]), denied);
    let over = signed(
        "/files/a%20b.png",
        json!({ "method": "GET", "expires": "0s" }),
    );
    let over = client.send(&format!("GET {over}"), &[], b"");
    assert_eq!(over.inside("Message"), "Request has expired");

    let get = signed(
        "/files/a%20b.png?response-content-disposition=attachment",
        json!({ "method": "GET" }),
    );
    let got = client.send(&format!("GET {get}"), &[("range", "bytes=1-")], b"");
    assert_eq!((got.status, got.body.as_str()), (206, "ng"));
    assert_eq!(got.header("content-disposition"), "attachment");
}

#[test]
fn keys_of_others_are_checked_where_their_secret_is_known() {
    let url = signed("/files/a.txt", json!({})).replace("=ferrimock%2F", "=someone%2F");
    let put = format!("PUT {url}");
    assert_eq!(Client::new(json!({})).send(&put, &[], b"a").status, 200);
    let known = Client::new(json!({ "keys": { "someone": "secret" } }));
    let got = known.send(&put, &[], b"a");
    assert_eq!(got.inside("Code"), "SignatureDoesNotMatch");
    let another = Client::new(json!({ "keys": { "another": "secret" } }));
    let got = another.send(&put, &[], b"a");
    assert_eq!(got.inside("Code"), "InvalidAccessKeyId");
}

#[test]
fn parts_become_a_file() {
    let client = Client::new(json!({ "min_part_size": 3 }));
    let image = ("content-type", "video/mp4");
    let begun = client.send("POST /files/film.mp4?uploads", &[image], b"");
    let id = begun.inside("UploadId").to_string();
    let put = |number: u32, body: &[u8]| {
        let line = format!("PUT /files/film.mp4?partNumber={number}&uploadId={id}");
        client.send(&line, &[], body).header("etag").to_string()
    };
    let (two, one) = (put(2, b"b"), put(1, b"aaa"));
    let listed = client.send(&format!("GET /files/film.mp4?uploadId={id}"), &[], b"");
    assert_eq!(listed.body.matches("<Part>").count(), 2);
    let complete = |parts: &[(u32, &str)]| {
        let parts = parts.iter().map(|(number, etag)| {
            let etag = etag.replace('"', "&quot;");
            format!("<Part><PartNumber>{number}</PartNumber><ETag>{etag}</ETag></Part>")
        });
        let body = format!(
            "<CompleteMultipartUpload>{}</CompleteMultipartUpload>",
            parts.collect::<String>()
        );
        let line = format!("POST /files/film.mp4?uploadId={id}");
        client.send(&line, &[], body.as_bytes())
    };
    assert_eq!(
        complete(&[(2, &two), (1, &one)]).inside("Code"),
        "InvalidPartOrder"
    );
    assert_eq!(complete(&[(1, &two)]).inside("Code"), "InvalidPart");
    assert_eq!(complete(&[]).inside("Code"), "MalformedXML");
    let small = put(1, b"a");
    assert_eq!(
        complete(&[(1, &small), (2, &two)]).inside("Code"),
        "EntityTooSmall"
    );
    let one = put(1, b"aaa");
    let done = complete(&[(1, &one), (2, &two)]);
    assert_eq!(done.status, 200);
    let sums = [md5::Md5::digest(b"aaa"), md5::Md5::digest(b"b")].concat();
    let sum = format!("&quot;{}-2&quot;", hex(&md5::Md5::digest(&sums)));
    assert_eq!(done.inside("ETag"), sum);
    let got = client.send("GET /files/film.mp4", &[], b"");
    assert_eq!(
        (got.body.as_str(), got.header("content-type")),
        ("aaab", "video/mp4")
    );
    assert_eq!(complete(&[(1, &one)]).inside("Code"), "NoSuchUpload");
}

fn form_of(fields: &serde_json::Value, media: &str, content: &str) -> String {
    let mut body = String::new();
    for (name, value) in fields.as_object().unwrap() {
        let value = value.as_str().unwrap();
        body.extend([format!(
            "--x\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
        )]);
    }
    body + &format!(
        "--x\r\nContent-Disposition: form-data; name=\"file\"; filename=\"me.png\"\r\n\
         Content-Type: {media}\r\n\r\n{content}\r\n--x--\r\n"
    )
}

#[test]
fn a_form_is_taken_as_its_policy_says() {
    let client = Client::new(json!({ "signed": true }));
    let wanted = json!({ "key": "faces/${filename}", "maxSize": 4, "type": "image/png" });
    let wanted = crate::config::from_code(wanted, &[]).unwrap();
    let made = sign::presign_form("http://localhost/files", &wanted);
    let fields = made.unwrap()["fields"].take();
    let post = |body: &str| {
        let media = [("content-type", "multipart/form-data; boundary=x")];
        client.send("POST /files", &media, body.as_bytes())
    };
    assert_eq!(post(&form_of(&fields, "image/png", "1234")).status, 204);
    let large = post(&form_of(&fields, "image/png", "12345"));
    assert_eq!(large.inside("Code"), "EntityTooLarge");
    let mut moved = fields.clone();
    moved["key"] = "other/me.png".into();
    let moved = post(&form_of(&moved, "image/png", "1"));
    assert_eq!(moved.inside("Code"), "AccessDenied");
    let mut forged = fields;
    forged["x-amz-signature"] = "00".into();
    let forged = post(&form_of(&forged, "image/png", "1"));
    assert_eq!(forged.inside("Code"), "SignatureDoesNotMatch");
    let unsigned = post(&form_of(&json!({ "key": "a" }), "image/png", "1"));
    assert_eq!(unsigned.inside("Code"), "AccessDenied");

    let got = signed("/files/faces/me.png", json!({ "method": "GET" }));
    let got = client.send(&format!("GET {got}"), &[], b"");
    assert_eq!(
        (got.body.as_str(), got.header("content-type")),
        ("1234", "image/png")
    );
}

#[test]
fn what_there_is_can_be_listed_in_pages_and_folders() {
    let client = Client::new(json!({}));
    for key in ["a.txt", "b/1.txt", "b/2.txt", "c.txt"] {
        client.send(&format!("PUT /files/{key}"), &[], b"x");
    }
    let page = client.send("GET /files?list-type=2&delimiter=/&max-keys=2", &[], b"");
    assert_eq!(page.inside("IsTruncated"), "true");
    assert!(page.body.contains("<CommonPrefixes><Prefix>b/</Prefix>"));
    let next = page.inside("NextContinuationToken");
    let line = format!("GET /files?list-type=2&delimiter=%2F&continuation-token={next}");
    let last = client.send(&line, &[], b"");
    assert_eq!(
        (last.inside("Key"), last.inside("KeyCount")),
        ("c.txt", "1")
    );
    let below = client.send("GET /files?prefix=b/", &[], b"");
    assert_eq!(below.inside("KeyCount"), "2");

    let copied = client.send(
        "PUT /files/d.txt",
        &[("x-amz-copy-source", "/files/a.txt")],
        b"",
    );
    assert_eq!(copied.status, 200);
    let gone = b"<Delete><Object><Key>a.txt</Key></Object></Delete>";
    client.send("POST /files?delete", &[], gone);
    assert_eq!(
        client.send("GET /files/a.txt", &[], b"").inside("Code"),
        "NoSuchKey"
    );
    assert_eq!(client.send("GET /files/d.txt", &[], b"").body, "x");
}

#[test]
fn what_an_sdk_puts_between_the_pieces_is_not_the_file() {
    let client = Client::new(json!({}));
    let body =
        b"5\r\nhello\r\n6;chunk-signature=ab\r\n world\r\n0\r\nx-amz-checksum-crc32:AA==\r\n\r\n";
    let headers = [
        ("content-encoding", "aws-chunked"),
        ("x-amz-content-sha256", "STREAMING-UNSIGNED-PAYLOAD-TRAILER"),
        ("x-amz-meta-owner", "ada"),
    ];
    client.send("PUT /files/a.txt", &headers, body);
    let got = client.send("GET /files/a.txt", &[], b"");
    assert_eq!(got.body, "hello world");
    assert_eq!(got.header("x-amz-meta-owner"), "ada");
    assert_eq!(got.header("content-encoding"), "");
}

#[test]
fn a_session_of_google_goes_on_where_it_was_broken_off() {
    let client = Client::new(json!({ "interrupt": 4 }));
    let begun = client.send(
        "POST /files?uploadType=resumable&name=a.bin",
        &[
            ("x-upload-content-type", "image/png"),
            ("x-upload-content-length", "10"),
        ],
        br#"{ "metadata": { "owner": "ada" } }"#,
    );
    assert_eq!(begun.status, 200);
    let at = begun.header("location").to_string();
    assert!(
        at.starts_with("http://localhost/files?uploadType=resumable&upload_id="),
        "{at}"
    );
    let put = |range: &str, body: &[u8]| {
        client.send(&format!("PUT {at}"), &[("content-range", range)], body)
    };
    assert!(put("bytes 0-9/10", b"0123456789").is_broken_off());
    let asked = put("bytes */10", b"");
    assert_eq!((asked.status, asked.header("range")), (308, "bytes=0-3"));
    let more = put("bytes 4-6/10", b"456");
    assert_eq!((more.status, more.header("range")), (308, "bytes=0-6"));
    // It may send again what is there already.
    let done = put("bytes 5-9/10", b"56789");
    assert_eq!(done.status, 200);
    let said: serde_json::Value = serde_json::from_str(&done.body).unwrap();
    assert_eq!(
        (&said["name"], &said["size"]),
        (&"a.bin".into(), &"10".into())
    );
    assert_eq!(said["metadata"]["owner"], "ada");
    assert_eq!(client.send("GET /files/a.bin", &[], b"").body, "0123456789");
    assert_eq!(
        put("bytes */10", b"").status,
        200,
        "whoever missed it asks again"
    );
}

#[tokio::test]
async fn a_finished_upload_is_a_record() {
    let registry = crate::engine::MockRegistry::isolated();
    registry
        .load_yaml_str(
            r"
world:
  types:
    Photo: { id: integer, name: string, size: integer, contentType: string, url: string, owner: string }
  counts: { Photo: 0 }
mocks:
  - id: uploads
    serve: uploads
    at: https://files.example.com/photos
    uploads: { record: Photo, types: [image/*] }
",
        )
        .await
        .unwrap();
    let world = Arc::clone(registry.world());
    let matcher = crate::engine::MockMatcher::new(registry);
    let headers: HeaderMap = [
        ("host", "files.example.com"),
        ("content-type", "image/png"),
        ("x-amz-meta-owner", "ada"),
    ]
    .iter()
    .map(|(name, value)| {
        (
            HeaderName::from_static(name),
            HeaderValue::from_static(value),
        )
    })
    .collect();
    for body in [&b"one"[..], b"three"] {
        let path = "/photos/me.png";
        let put = matcher.try_match_parts(&http::Method::PUT, path, None, &headers, Some(body));
        assert!(put.await.is_some());
    }
    let photo = world
        .list("Photo", &crate::core::world::EntityQuery::default())
        .unwrap();
    let photo = &photo.records[0];
    assert_eq!(photo["name"], "me.png");
    assert_eq!(photo["size"], 5);
    assert_eq!(photo["contentType"], "image/png");
    assert_eq!(photo["url"], "https://files.example.com/photos/me.png");
    assert_eq!(photo["owner"], "ada");
    assert_eq!(
        world.count("Photo"),
        1,
        "the second is a change of the first"
    );
}

#[tokio::test]
async fn a_mistake_says_what_is_wrong() {
    let load = async |options: &str| {
        let text = format!("mocks: [{{ id: a, serve: uploads, at: /files, uploads: {options} }}]");
        let registry = crate::engine::MockRegistry::isolated();
        let failed = registry.load_yaml_str(&text).await.unwrap_err();
        failed.to_string()
    };
    assert!(
        load("{ record: Nothing }")
            .await
            .contains("`uploads.record: Nothing`")
    );
    assert!(load("{ max_size: big }").await.contains("is no size"));
    assert!(
        load("{ maxsize: 1 }")
            .await
            .contains("`mocks[0].uploads.maxsize`")
    );
}
