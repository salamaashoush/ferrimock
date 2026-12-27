//! What is recorded is answered again: the same bytes, the same status, in the same order.

#![cfg(all(feature = "proxy", feature = "server", feature = "consolidator"))]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use axum::body::Body;
use axum::http::{Request, Response};
use bytes::Bytes;
use ferrimock::engine::{MockAction, MockMatcher, MockRegistry};
use ferrimock::proxy::{ProxyConfig, RouteConfig, Target};
use ferrimock::recorder::{
    Exchange, MockRecorder, RecordingFilterOptions, RecordingFormat, load_interactions,
};
use ferrimock::types::MockRequest;
use http::{HeaderMap, Method, StatusCode};
use proptest::prelude::*;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tempfile::TempDir;

const FORMATS: [RecordingFormat; 3] = [
    RecordingFormat::Json,
    RecordingFormat::Yaml,
    RecordingFormat::Har,
];

/// As many as are asked for, for a long run.
fn cases(usual: u32) -> u32 {
    let asked = std::env::var("PROPTEST_CASES").ok();
    asked.and_then(|asked| asked.parse().ok()).unwrap_or(usual)
}

async fn matcher(file: &Path) -> MockMatcher {
    let registry = MockRegistry::new();
    registry.load_collection_file(file).await.unwrap();
    MockMatcher::new(registry)
}

async fn ask(matcher: &MockMatcher, asked: &Exchange) -> (StatusCode, HeaderMap, Bytes) {
    let body = asked.request_body.as_deref();
    let query = asked.query.as_deref();
    let mut request = MockRequest::new(
        &asked.method,
        &asked.path,
        query,
        &asked.request_headers,
        body,
    );
    if let Some((scheme, host)) = asked
        .origin
        .as_deref()
        .and_then(|origin| origin.split_once("://"))
    {
        request = request.with_scheme(scheme).with_host(host);
    }
    match matcher.try_match_request(&request).await {
        Some(MockAction::FullMock(response)) => {
            let (parts, body) = response.into_parts();
            (parts.status, parts.headers, body)
        }
        other => panic!("{} {}: {}", asked.method, asked.path, other.is_some()),
    }
}

fn unredacted() -> RecordingFilterOptions {
    RecordingFilterOptions {
        redact: false,
        strip_delay: true,
        exclude_patterns: Vec::new(),
        ..RecordingFilterOptions::default()
    }
}

/// Bodies of every kind: text, JSON, bytes that are neither, nothing.
fn arb_body() -> impl Strategy<Value = Bytes> {
    prop_oneof![
        Just(Bytes::new()),
        "[ -~]{0,40}".prop_map(Bytes::from),
        "\\PC{0,20}".prop_map(Bytes::from),
        prop::collection::vec(any::<u8>(), 0..60).prop_map(Bytes::from),
        (0..9u32, "[a-z]{0,6}").prop_map(|(id, name)| {
            serde_json::json!({ "id": id, "name": name })
                .to_string()
                .into()
        }),
        // What a template or an envelope would be taken for.
        Just(Bytes::from_static(b"{{ 7 * 6 }}{% if x %}")),
        Just(Bytes::from_static(br#"{"status":404,"body":"x"}"#)),
        Just(Bytes::from_static(b"<binary data: 5 bytes>")),
    ]
}

fn arb_exchange() -> impl Strategy<Value = Exchange> {
    let method = prop::sample::select(vec![Method::GET, Method::POST, Method::PUT, Method::DELETE]);
    let path = prop::sample::select(vec![
        "/",
        "/a",
        "/a/1",
        "/a/2",
        "/a/b%20c",
        "/%C3%A9t%C3%A9",
        "/x.png",
        "/a:b/{c}",
        "/s/*",
    ]);
    let query = prop::option::of(prop::sample::select(vec![
        "q=1",
        "q=2",
        "q=1&q=2",
        "e",
        "e=",
        "c=a%2Bb%3D%3D",
    ]));
    let origin = prop::sample::select(vec![
        "https://one.example.com",
        "http://two.example.com:8080",
    ]);
    let status = prop::sample::select(vec![200u16, 201, 204, 400, 404, 500, 503]);
    let kind = prop::option::of(prop::sample::select(vec![
        "application/json",
        "text/plain",
        "image/png",
        "text/html",
    ]));
    let request = prop::option::of(prop_oneof![
        (0..4u32).prop_map(|n| Bytes::from(format!(r#"{{"n":{n},"same":true}}"#))),
        Just(Bytes::from_static(b"plain")),
    ]);
    (
        method,
        path,
        query,
        origin,
        status,
        kind,
        request,
        arb_body(),
    )
        .prop_map(
            |(method, path, query, origin, status, kind, request, response_body)| {
                let mut response_headers = HeaderMap::new();
                if let Some(kind) = kind {
                    response_headers.insert("content-type", kind.parse().unwrap());
                }
                let request_body =
                    request.filter(|_| method == Method::POST || method == Method::PUT);
                Exchange {
                    method,
                    origin: Some(origin.to_owned()),
                    path: path.to_owned(),
                    query: query.map(str::to_owned),
                    request_body,
                    status: StatusCode::from_u16(status).unwrap(),
                    response_headers,
                    response_body,
                    ..Exchange::default()
                }
            },
        )
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(cases(300)))]

    #[test]
    fn whatever_was_recorded_is_answered_again(traffic in prop::collection::vec(arb_exchange(), 1..14)) {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        runtime.block_on(async {
            for format in FORMATS {
                let folder = TempDir::new().unwrap();
                let recorder = MockRecorder::with_filters("any", folder.path(), format, unredacted());
                let file = recorder.init_file().await.unwrap();
                for exchange in &traffic {
                    recorder.record_exchange(exchange.clone()).unwrap();
                }
                recorder.finalize_file().await.unwrap();

                let matcher = matcher(&file).await;
                for (at, exchange) in traffic.iter().enumerate() {
                    let (status, headers, body) = ask(&matcher, exchange).await;
                    let what = format!("{format:?} #{at} {} {:?}", exchange.path, exchange.query);
                    prop_assert_eq!(status, exchange.status, "{}", &what);
                    prop_assert_eq!(&body, &exchange.response_body, "{}", &what);
                    let kind = |headers: &HeaderMap| headers.get("content-type").cloned();
                    prop_assert!(exchange.response_headers.is_empty() || kind(&headers) == kind(&exchange.response_headers), "{}", &what);
                }
            }
            Ok(())
        })?;
    }

    /// And so it is from the recording itself, which a consolidation is checked against.
    #[test]
    fn a_har_is_read_back_as_it_was_recorded(traffic in prop::collection::vec(arb_exchange(), 1..10)) {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        runtime.block_on(async {
            let folder = TempDir::new().unwrap();
            let recorder = MockRecorder::with_filters("har", folder.path(), RecordingFormat::Har, unredacted());
            let file = recorder.init_file().await.unwrap();
            for exchange in &traffic {
                recorder.record_exchange(exchange.clone()).unwrap();
            }
            recorder.finalize_file().await.unwrap();
            let read = load_interactions(&file).await.unwrap();
            prop_assert_eq!(read.len(), traffic.len());
            for (read, exchange) in read.iter().zip(&traffic) {
                prop_assert_eq!(read.request.origin.as_ref(), exchange.origin.as_ref());
                prop_assert_eq!(&read.request.uri, &exchange.path);
                prop_assert_eq!(read.request.query.as_ref(), exchange.query.as_ref());
                prop_assert_eq!(read.response.bytes(), exchange.response_body.to_vec());
                let sent = exchange.request_body.as_ref().map(|body| body.to_vec());
                prop_assert_eq!(read.request.body.clone().map(String::into_bytes), sent);
            }
            Ok(())
        })?;
    }
}

#[tokio::test]
async fn a_recording_whose_process_was_killed_is_in_its_journal() {
    let folder = TempDir::new().unwrap();
    let recorder = MockRecorder::with_format("killed", folder.path(), RecordingFormat::Har);
    let file = recorder.init_file().await.unwrap();
    for n in 0..5 {
        let exchange = Exchange {
            path: format!("/{n}"),
            response_body: vec![0xff, n].into(),
            ..Exchange::default()
        };
        recorder.record_exchange(exchange).unwrap();
    }
    drop(recorder);
    // The file is a recording all the same, only of nothing.
    assert!(load_interactions(&file).await.unwrap().is_empty());

    let journal = folder.path().join(format!(
        "{}.journal",
        file.file_name().unwrap().to_string_lossy()
    ));
    // Cut short in the middle of a line, as a write is that was under way.
    let kept = std::fs::read(&journal).unwrap();
    std::fs::write(&journal, &kept[..kept.len() - 20]).unwrap();
    let read = load_interactions(&journal).await.unwrap();
    assert_eq!(read.len(), 4);
    assert_eq!(read[3].response.bytes(), [0xff, 3]);
}

#[tokio::test]
async fn a_cassette_keeps_its_name_and_what_was_in_it() {
    for name in ["c.yaml", "c.json", "c.har"] {
        let folder = TempDir::new().unwrap();
        let file = folder.path().join(name);
        let format = RecordingFormat::parse(name.rsplit('.').next().unwrap()).unwrap();
        for (round, keep) in [(1, true), (2, true), (3, false)] {
            let recorder = MockRecorder::into_file(&file, keep, format, unredacted());
            assert_eq!(recorder.init_file().await.unwrap(), file);
            let exchange = Exchange {
                path: format!("/{round}"),
                response_body: format!("{round}").into(),
                ..Exchange::default()
            };
            recorder.record_exchange(exchange).unwrap();
            recorder.finalize_file().await.unwrap();
            let matcher = matcher(&file).await;
            let known = (1..=3).filter(|n| {
                matcher
                    .find_match(
                        &Method::GET,
                        &format!("/{n}"),
                        None,
                        &HeaderMap::new(),
                        None,
                    )
                    .is_some()
            });
            let expected: Vec<i32> = if keep {
                (1..=round).collect()
            } else {
                vec![round]
            };
            assert_eq!(known.collect::<Vec<_>>(), expected, "{name}");
        }
        let left: Vec<_> = std::fs::read_dir(folder.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(left, [name], "no journal and nothing unfinished is left");
    }
}

/// A server whose answers are of every kind, and which counts.
async fn upstream(name: &'static str) -> std::net::SocketAddr {
    let count = Arc::new(AtomicUsize::new(0));
    let app = axum::Router::new().fallback(move |request: Request<Body>| {
        let count = Arc::clone(&count);
        async move {
            let path = request.uri().path().to_owned();
            let conditional = request.headers().contains_key("if-none-match");
            let sent = axum::body::to_bytes(request.into_body(), usize::MAX)
                .await
                .unwrap();
            let answer = Response::builder();
            match path.as_str() {
                "/picture" => answer
                    .header("content-type", "image/png")
                    .body(Body::from(vec![0x89, b'P', 0xff, 0x00])),
                "/count" => answer.body(Body::from(format!(
                    "{}",
                    count.fetch_add(1, Ordering::SeqCst)
                ))),
                "/cached" if conditional => answer.status(304).body(Body::empty()),
                "/cached" => answer.header("etag", "\"1\"").body(Body::from("whole")),
                "/cookies" => answer
                    .header("set-cookie", "a=1; Path=/")
                    .header("set-cookie", "b=2")
                    .body(Body::from("ok")),
                "/slow" => {
                    tokio::time::sleep(Duration::from_millis(150)).await;
                    answer.body(Body::from("slow"))
                }
                "/missing" => answer.status(404).body(Body::from("no")),
                "/echo" => answer.body(Body::from(sent)),
                _ => answer.body(Body::from(format!("{name} {path}"))),
            }
            .unwrap()
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    address
}

#[tokio::test(flavor = "multi_thread")]
async fn a_proxy_records_what_it_forwards_to_two_servers() {
    let (one, two) = (upstream("one").await, upstream("two").await);
    for format in FORMATS {
        let folder = TempDir::new().unwrap();
        let config = ProxyConfig {
            listen: "127.0.0.1:0".parse().unwrap(),
            routes: vec![
                RouteConfig::new("/two", Target::parse(&format!("http://{two}")).unwrap()),
                RouteConfig::new("/", Target::parse(&format!("http://{one}")).unwrap()),
            ],
            ..ProxyConfig::default()
        };
        let mut proxy = ferrimock::proxy::start(config, None).await.unwrap();
        proxy
            .state()
            .start_recording(folder.path(), None, format)
            .await
            .unwrap();
        let client = reqwest::Client::new();
        let at = |path: &str| format!("http://{}{path}", proxy.local_addr());

        let slow = tokio::spawn(client.get(at("/slow")).send());
        tokio::time::sleep(Duration::from_millis(30)).await;
        let before: Vec<String> = {
            let mut seen = Vec::new();
            for _ in 0..3 {
                seen.push(
                    client
                        .get(at("/count"))
                        .send()
                        .await
                        .unwrap()
                        .text()
                        .await
                        .unwrap(),
                );
            }
            seen
        };
        client
            .get(at("/picture"))
            .send()
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap();
        client
            .get(at("/cached"))
            .header("if-none-match", "\"1\"")
            .send()
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap();
        client
            .get(at("/cookies"))
            .send()
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap();
        client
            .get(at("/missing"))
            .send()
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap();
        client
            .get(at("/two/here"))
            .send()
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap();
        for word in ["red", "blue"] {
            let sent = format!(r#"{{"q":"{word}","password":"hunter2"}}"#);
            let request = client
                .post(at("/echo"))
                .header("authorization", "Bearer hunter2")
                .body(sent);
            request.send().await.unwrap().bytes().await.unwrap();
        }
        // Many at once, which are to be there one by one.
        let many = (0..200).map(|n| client.get(at(&format!("/many/{n}"))).send());
        for answer in futures_util::future::join_all(many).await {
            answer.unwrap().bytes().await.unwrap();
        }
        slow.await.unwrap().unwrap().bytes().await.unwrap();
        // At once: whatever was answered is in it.
        let file = proxy.state().stop_recording().await.unwrap().unwrap();

        let written = std::fs::read_to_string(&file).unwrap();
        assert!(!written.contains("hunter2"), "a secret is in the recording");
        let matcher = matcher(&file).await;
        let get = |path: String| Exchange {
            path,
            origin: Some(format!("http://{one}")),
            ..Exchange::default()
        };
        let mut after = Vec::new();
        for _ in 0..3 {
            after.push(ask(&matcher, &get("/count".into())).await.2);
        }
        assert_eq!(after, before);
        assert_eq!(
            ask(&matcher, &get("/picture".into())).await.2.as_ref(),
            [0x89, b'P', 0xff, 0x00]
        );
        assert_eq!(
            ask(&matcher, &get("/cached".into())).await.2,
            "whole",
            "an answer of nothing is of no use later"
        );
        assert_eq!(ask(&matcher, &get("/slow".into())).await.2, "slow");
        assert_eq!(ask(&matcher, &get("/missing".into())).await.0, 404);
        for n in 0..200 {
            assert_eq!(
                ask(&matcher, &get(format!("/many/{n}"))).await.2,
                format!("one /many/{n}")
            );
        }
        if !matches!(format, RecordingFormat::Har) {
            let cookies = ask(&matcher, &get("/cookies".into())).await.1;
            assert_eq!(cookies.get_all("set-cookie").iter().count(), 2);
        }
        for word in ["blue", "red"] {
            let asked = Exchange {
                method: Method::POST,
                request_body: Some(format!(r#"{{"q":"{word}"}}"#).into()),
                ..get("/echo".into())
            };
            let answer = ask(&matcher, &asked).await.2;
            assert!(
                String::from_utf8_lossy(&answer).contains(word),
                "{format:?} {answer:?}"
            );
        }
        proxy.shutdown();
    }
}

/// A resource, its id, the page, the fields, the status, and whether the id is repeated.
type Call = (
    usize,
    &'static str,
    Option<u32>,
    Vec<(&'static str, serde_json::Value)>,
    u16,
    bool,
);

/// Records of an API as they are in life, with values that try to break a template.
fn arb_api() -> impl Strategy<Value = Vec<Exchange>> {
    let text = prop_oneof![
        3 => "[A-Za-z ]{1,12}",
        1 => prop::sample::select(vec!["a\"b", "{{ x }}", "{% if %}", "back\\slash", "new\nline", "\u{e9}\u{1f3e0}", "", "[REDACTED]", "Project 7", "2024-01-02"]).prop_map(str::to_owned),
    ];
    let value = prop_oneof![
        text.prop_map(serde_json::Value::from),
        any::<i32>().prop_map(serde_json::Value::from),
        (-1e6..1e6f64).prop_map(|n| ((n * 100.0).round() / 100.0).into()),
        any::<bool>().prop_map(serde_json::Value::from),
        Just(serde_json::Value::Null),
        prop::collection::vec(0..9u8, 0..4).prop_map(serde_json::Value::from),
        (0..9u8).prop_map(|n| serde_json::json!({ "in": { "n": n } })),
    ];
    let names = [
        "name", "email", "price", "status", "a b", "quote\"d", "city", "zip", "note",
    ];
    let call = (
        0..4usize,
        prop::sample::select(vec!["1", "2", "3", "42", "me", "red-shoe", "a\"b"]),
        prop::option::of(1..4u32),
        prop::collection::vec((prop::sample::select(names.to_vec()), value), 0..5),
        prop::sample::select(vec![200u16, 200, 200, 200, 404, 201]),
        any::<bool>(),
    );
    prop::collection::vec(call, 1..25).prop_map(|calls| {
        let exchange = |(resource, id, page, fields, status, repeats): Call| {
            let mut body: serde_json::Map<String, serde_json::Value> =
                fields.into_iter().map(|(name, value)| (name.to_owned(), value)).collect();
            if repeats {
                body.insert("id".into(), id.parse::<u32>().map_or_else(|_| id.into(), Into::into));
            }
            let sent = serde_json::Value::Object(body.clone());
            let (method, path, response) = match resource {
                0 => (Method::GET, format!("/users/{id}"), sent.clone()),
                1 => (Method::GET, "/items".to_owned(), serde_json::json!({ "items": [&sent, &sent], "total": 9, "next": page.filter(|page| *page < 3) })),
                2 => (Method::POST, "/users".to_owned(), sent.clone()),
                _ => (Method::GET, format!("/users/{id}/posts"), serde_json::json!([&sent])),
            };
            Exchange {
                query: page.filter(|_| resource == 1).map(|page| format!("page={page}&limit=2")),
                request_body: (method == Method::POST).then(|| sent.to_string().into()),
                method,
                path,
                status: StatusCode::from_u16(status).unwrap(),
                response_headers: std::iter::once((
                    http::header::CONTENT_TYPE,
                    "application/json".parse().unwrap(),
                ))
                .collect(),
                response_body: response.to_string().into(),
                ..Exchange::default()
            }
        };
        calls.into_iter().map(exchange).collect()
    })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(cases(400)))]

    #[test]
    fn a_consolidated_recording_still_answers_all_of_it(traffic in arb_api()) {
        use ferrimock::consolidator::{ConsolidatorOptions, FidelityOptions, MockConsolidator};
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        runtime.block_on(async {
            let folder = TempDir::new().unwrap();
            let recorder = MockRecorder::with_filters("api", folder.path(), RecordingFormat::Json, unredacted());
            for exchange in &traffic {
                recorder.record_exchange(exchange.clone()).unwrap();
            }
            for generalize in [false, true] {
                let mut consolidator = MockConsolidator::with_options(ConsolidatorOptions { generalize, ..ConsolidatorOptions::default() });
                let options = FidelityOptions { max_examples: 50, ..FidelityOptions::default() };
                let (mocks, report) = Box::pin(consolidator.consolidate_verified(&recorder.get_all(), recorder.to_mock_collection(), &options)).await.unwrap();
                let score = &report.score;
                prop_assert_eq!(score.matched, score.total, "{} unmatched {:?}", generalize, &report.unmatched);
                prop_assert!(report.render_errors.is_empty(), "{:?}\n{:#?}", &report.render_errors, &mocks.mocks);
                prop_assert_eq!(score.status_exact, score.total, "{:?}", &report.status_mismatch);
                let broken: Vec<_> = report.shape_mismatch.iter().filter(|known| known.detail.contains("not JSON")).collect();
                prop_assert!(broken.is_empty(), "{:?}\n{:#?}", broken, &mocks.mocks);
            }
            Ok(())
        })?;
    }
}
