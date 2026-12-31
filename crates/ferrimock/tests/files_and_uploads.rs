//! Files and forms over the server, as a client sees them.

#![cfg(feature = "server")]
#![allow(clippy::unwrap_used, clippy::indexing_slicing)]

use axum::body::Body;
use ferrimock::engine::{MockMatcher, MockRegistry};
use ferrimock::services::serve::handle_request;
use http::{HeaderMap, Request, StatusCode};

struct Site {
    matcher: MockMatcher,
    place: tempfile::TempDir,
}

impl Site {
    async fn new(yaml: &str) -> Self {
        let place = tempfile::tempdir().unwrap();
        let public = place.path().join("public");
        std::fs::create_dir_all(public.join("css")).unwrap();
        std::fs::write(public.join("index.html"), "home").unwrap();
        std::fs::write(public.join("css/a.css"), "a{}").unwrap();
        std::fs::write(place.path().join("secret.txt"), "secret").unwrap();
        std::fs::write(place.path().join("small.txt"), "0123456789").unwrap();
        let large: Vec<u8> = (0..17 * 1024 * 1024_u32)
            .map(|at| (at % 251) as u8)
            .collect();
        std::fs::write(place.path().join("large.bin"), large).unwrap();
        let mocks = place.path().join("mocks.yaml");
        std::fs::write(&mocks, yaml).unwrap();
        let registry = MockRegistry::isolated();
        registry.load_collection_file(&mocks).await.unwrap();
        Self {
            matcher: MockMatcher::new(registry),
            place,
        }
    }

    async fn send(&self, request: Request<Body>) -> (StatusCode, HeaderMap, Vec<u8>) {
        let response = handle_request(&self.matcher, request).await;
        let (parts, body) = response.into_parts();
        let body = axum::body::to_bytes(body, usize::MAX).await.unwrap();
        (parts.status, parts.headers, body.to_vec())
    }

    async fn get(&self, path: &str, headers: &[(&str, &str)]) -> (StatusCode, HeaderMap, Vec<u8>) {
        let mut request = Request::get(path);
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        self.send(request.body(Body::empty()).unwrap()).await
    }
}

const FILES: &str = r#"
mocks:
  - { id: small, match: GET /small.txt, response: { file: small.txt } }
  - { id: large, match: GET /large.bin, response: { file: large.bin } }
  - { id: typed, match: GET /typed, response: { headers: { Content-Type: x/y }, file: small.txt } }
  - { id: site, match: "GET /site/*", response: { file: public } }
  - { id: route, priority: 50, match: "GET /site/*", response: { status: 404, json: { gone: true } } }
"#;

#[tokio::test]
async fn a_file_is_served_as_by_a_file_server() {
    let site = Site::new(FILES).await;
    let (status, headers, body) = site.get("/small.txt", &[]).await;
    assert_eq!((status.as_u16(), &body[..]), (200, &b"0123456789"[..]));
    assert_eq!(headers["content-type"], "text/plain; charset=utf-8");
    let etag = headers["etag"].to_str().unwrap().to_string();

    let (status, _, body) = site.get("/small.txt", &[("if-none-match", &etag)]).await;
    assert_eq!((status.as_u16(), body.len()), (304, 0));
    let (_, headers, _) = site.get("/typed", &[]).await;
    assert_eq!(headers["content-type"], "x/y");

    let all = std::fs::read(site.place.path().join("large.bin")).unwrap();
    for (path, whole) in [("/small.txt", &b"0123456789"[..]), ("/large.bin", &all[..])] {
        let (status, headers, body) = site.get(path, &[("range", "bytes=2-5")]).await;
        assert_eq!((status.as_u16(), &body[..]), (206, &whole[2..6]), "{path}");
        assert_eq!(
            headers["content-range"],
            format!("bytes 2-5/{}", whole.len())
        );
        let (status, headers, body) = site.get(path, &[]).await;
        assert!(status == 200 && body == whole, "{path}");
        assert_eq!(headers["accept-ranges"], "bytes");
    }
    // Large enough to be sent as it is read.
    let (_, headers, body) = site.get("/large.bin", &[("range", "bytes=3000000-")]).await;
    assert!(body == all[3_000_000..]);
    assert_eq!(headers["content-length"], body.len().to_string());
}

#[tokio::test]
async fn head_is_get_without_its_body() {
    let site = Site::new(FILES).await;
    for (path, size) in [("/small.txt", "10"), ("/large.bin", "17825792")] {
        let request = Request::head(path).body(Body::empty()).unwrap();
        let (status, headers, body) = site.send(request).await;
        assert_eq!((status.as_u16(), body.len()), (200, 0), "{path}");
        assert_eq!(headers["content-length"], size, "{path}");
    }
    let request = Request::head("/nothing").body(Body::empty()).unwrap();
    assert_eq!(site.send(request).await.0, 404);
}

#[tokio::test]
async fn a_head_mock_answers_as_often_as_it_says() {
    let site = Site::new(
        "mocks:
  - { id: own, match: HEAD /own, times: 2, response: { status: 202 } }
  - { id: get, match: GET /own, response: { text: body } }
",
    )
    .await;
    let mut seen = Vec::new();
    for _ in 0..3 {
        let request = Request::head("/own").body(Body::empty()).unwrap();
        seen.push(site.send(request).await.0.as_u16());
    }
    assert_eq!(seen, [202, 202, 200]);
}

#[tokio::test]
async fn a_folder_leaves_what_it_does_not_have_to_the_next_mock() {
    let site = Site::new(FILES).await;
    for (path, status, body) in [
        ("/site/", 200, "home"),
        ("/site/css/a.css", 200, "a{}"),
        ("/site/css/b.css", 404, r#"{"gone":true}"#),
        ("/site/../secret.txt", 404, r#"{"gone":true}"#),
        ("/site/%2e%2e/secret.txt", 404, r#"{"gone":true}"#),
    ] {
        let (found, _, held) = site.get(path, &[]).await;
        let held = String::from_utf8(held).unwrap();
        assert_eq!((found.as_u16(), held.as_str()), (status, body), "{path}");
    }
}

const FORMS: &str = r#"
mocks:
  - id: too-large
    priority: 120
    match: { method: POST, url: /avatar, files: { avatar: { min_size: 1kB } } }
    response: { status: 413, json: { error: too large } }
  - id: avatar
    match: { method: POST, url: /avatar, files: { avatar: { type: "image/*" } } }
    response:
      status: 201
      template: '{{ files[0].name }} {{ files[0].size }} {{ form.note | default(value="-") }}'
  - { id: wrong, priority: 50, match: POST /avatar, response: { status: 415, json: {} } }
  - { id: login, match: { method: POST, url: /login, form: { user: ada } }, response: { template: "hi {{ form.user }}" } }
"#;

fn form(media: &str, content: &[u8]) -> Request<Body> {
    let mut body =
        b"--b\r\nContent-Disposition: form-data; name=\"note\"\r\n\r\nhello\r\n".to_vec();
    body.extend(b"--b\r\nContent-Disposition: form-data; name=\"avatar\"; filename=\"me.png\"\r\n");
    body.extend(format!("Content-Type: {media}\r\n\r\n").as_bytes());
    body.extend(content);
    body.extend(b"\r\n--b--\r\n");
    Request::post("/avatar")
        .header("content-type", "multipart/form-data; boundary=b")
        .body(body.into())
        .unwrap()
}

#[tokio::test]
async fn an_upload_is_told_by_its_files() {
    let site = Site::new(FORMS).await;
    let png = b"\x89PNG\r\n\xff\xfe";
    let (status, _, body) = site.send(form("image/png", png)).await;
    assert_eq!((status.as_u16(), &body[..]), (201, &b"me.png 8 hello"[..]));
    assert_eq!(site.send(form("text/plain", b"x")).await.0, 415);
    // More than the ten megabytes at which a body used to be lost.
    let large = vec![0; 11_000_000];
    assert_eq!(site.send(form("image/png", &large)).await.0, 413);

    let login = |body: &'static str| Request::post("/login").body(body.into()).unwrap();
    let (_, _, body) = site.send(login("user=ada&pass=x")).await;
    assert_eq!(body, b"hi ada");
    assert_eq!(site.send(login("user=eve")).await.0, 404);
}

#[tokio::test]
async fn a_template_gives_out_a_url_to_send_a_file_to() {
    let site = Site::new(
        r#"
mocks:
  - id: files
    serve: uploads
    at: /files
    uploads: { signed: true }
  - id: begin
    match: POST /photos
    response:
      template: '{ "put": "{{ presign(url="/files/" ~ body_json.name) }}" }'
  - id: form
    match: GET /form
    response: { template: "{{ presign_form(url='/files', max_size='1MB') | json_encode }}" }
"#,
    )
    .await;
    let begin = Request::post("/photos")
        .header("host", "localhost:3000")
        .header("content-type", "application/json")
        .body(Body::from(r#"{"name":"me.png"}"#))
        .unwrap();
    let (_, _, body) = site.send(begin).await;
    let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let url = body["put"].as_str().unwrap();
    let path = url.strip_prefix("http://localhost:3000").unwrap();
    let put = |host: &str| {
        let request = Request::put(path).header("host", host);
        request.body(Body::from("bytes")).unwrap()
    };
    assert_eq!(site.send(put("localhost:3000")).await.0, StatusCode::OK);
    assert_eq!(site.send(put("elsewhere")).await.0, StatusCode::FORBIDDEN);

    let (_, _, form) = site.get("/form", &[("host", "localhost")]).await;
    let form: serde_json::Value = serde_json::from_slice(&form).unwrap();
    assert_eq!(form["url"], "http://localhost/files");
    assert!(form["fields"]["policy"].is_string());
}

#[tokio::test]
async fn a_page_of_another_origin_may_read_what_it_needs() {
    use tower::ServiceExt as _;

    let site = Site::new("mocks: [{ id: files, serve: uploads, at: /files }]").await;
    let registry = std::sync::Arc::new(site.matcher.registry().clone());
    let app = ferrimock::services::serve::router(registry, site.matcher.clone(), true, false);
    let ahead = Request::options("/files")
        .header("origin", "http://app.example.com")
        .header("access-control-request-method", "PATCH")
        .header(
            "access-control-request-headers",
            "authorization, tus-resumable",
        );
    let said = app
        .clone()
        .oneshot(ahead.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let allowed = |name: &str| said.headers()[name].to_str().unwrap().to_string();
    assert_eq!(
        allowed("access-control-allow-origin"),
        "http://app.example.com"
    );
    assert_eq!(
        allowed("access-control-allow-headers"),
        "authorization, tus-resumable"
    );

    // Without that header it is a question of a client's.
    let options = Request::options("/files").header("origin", "http://app.example.com");
    let said = app
        .oneshot(options.body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(said.headers()["tus-version"], "1.0.0");
    let exposed = said.headers()["access-control-expose-headers"]
        .to_str()
        .unwrap();
    assert!(exposed.contains("upload-limit"), "{exposed}");
}

#[tokio::test]
async fn uri_is_the_path_and_the_query_however_a_template_is_rendered() {
    let site = Site::new(
        r#"
mocks:
  - { id: fast, match: GET /fast, response: { template: "{{ uri }} {{ path }}" } }
  - { id: slow, match: GET /slow, response: { template: "{% if true %}{{ uri }} {{ path }}{% endif %}" } }
"#,
    )
    .await;
    assert_eq!(site.get("/fast?a=1", &[]).await.2, b"/fast?a=1 /fast");
    assert_eq!(site.get("/slow?a=1", &[]).await.2, b"/slow?a=1 /slow");
    assert_eq!(site.get("/slow", &[]).await.2, b"/slow /slow");
}
