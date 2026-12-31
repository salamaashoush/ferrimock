// See the note in `ferrimock`'s lib.rs: proving the mock loader's future
// `Send` needs more solver depth than the default allows since
// nightly-2026-08-24, and the limit is per crate rather than inherited.
#![recursion_limit = "256"]
#![cfg(feature = "scripting")]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::mem_forget
)]
//! End-to-end tests for JS-scripted mock handlers: load a `.js` mock
//! file onto a QuickJS engine, then drive the produced `MockDefinition`
//! handlers directly.

use ferrimock::scripting::ScriptHost;
use ferrimock::types::{BodySource, MockDefinition, RequestContext};

fn write_mock(dir: &std::path::Path, name: &str, source: &str) -> std::path::PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, source).expect("write mock file");
    path
}

async fn call_handler(
    mock: &MockDefinition,
    ctx: RequestContext,
) -> ferrimock::Result<ferrimock::types::DynamicResponse> {
    match &mock.response.body {
        BodySource::Handler { handler, .. } => Ok(handler(ctx).await?.whole().await?),
        other => panic!("expected handler body, got {other:?}"),
    }
}

fn request(method: &str, path: &str) -> RequestContext {
    RequestContext {
        method: method.to_string(),
        uri: path.to_string(),
        path: path.to_string(),
        ..RequestContext::default()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn loads_handlers_from_globals_and_module_import() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_mock(
        dir.path(),
        "users.mjs",
        r"
import { http as mhttp, HttpResponse as HR } from 'ferrimock';

http.get('/api/users/:id', ({ params }) => {
    return HttpResponse.json({ id: params.id, name: 'John' });
});

mhttp.post('/api/users', (req) => {
    return HR.json({ created: true }, { status: 201 });
});
",
    );

    let host = ScriptHost::new();
    let mocks = host.load_file(&path, None).await.expect("load");
    assert_eq!(mocks.len(), 2);

    let mut ctx = request("GET", "/api/users/42");
    ctx.captures.insert("id".to_string(), "42".to_string());
    let resp = call_handler(&mocks[0], ctx).await.expect("handler");
    let body: serde_json::Value = serde_json::from_slice(&resp.body).expect("json body");
    assert_eq!(body["id"], "42");
    assert_eq!(body["name"], "John");
    assert_eq!(resp.status.map(|s| s.as_u16()), Some(200));

    let resp = call_handler(&mocks[1], request("POST", "/api/users"))
        .await
        .expect("handler");
    assert_eq!(resp.status.map(|s| s.as_u16()), Some(201));
}

#[tokio::test(flavor = "multi_thread")]
async fn async_handler_with_delay_and_fake_data() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_mock(
        dir.path(),
        "async.mjs",
        r"
http.get('/api/slow', async () => {
    await delay(10);
    const id = fake.uuid();
    return HttpResponse.json({ id });
});
",
    );

    let host = ScriptHost::new();
    let mocks = host.load_file(&path, None).await.expect("load");
    assert_eq!(mocks.len(), 1);

    let started = std::time::Instant::now();
    let resp = call_handler(&mocks[0], request("GET", "/api/slow"))
        .await
        .expect("handler");
    assert!(started.elapsed() >= std::time::Duration::from_millis(10));
    let body: serde_json::Value = serde_json::from_slice(&resp.body).expect("json body");
    let id = body["id"].as_str().expect("uuid string");
    assert_eq!(id.len(), 36, "expected uuid, got {id}");
}

#[tokio::test(flavor = "multi_thread")]
async fn stateful_handlers_share_module_scope() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_mock(
        dir.path(),
        "counter.mjs",
        r"
let count = 0;
http.post('/api/count', () => {
    count += 1;
    return HttpResponse.json({ count });
});
",
    );

    let host = ScriptHost::new();
    let mocks = host.load_file(&path, None).await.expect("load");

    for expected in 1..=3 {
        let resp = call_handler(&mocks[0], request("POST", "/api/count"))
            .await
            .expect("handler");
        let body: serde_json::Value = serde_json::from_slice(&resp.body).expect("json body");
        assert_eq!(body["count"], expected);
    }

    // Reload resets module state and replaces the engine.
    let mocks = host.load_file(&path, None).await.expect("reload");
    let resp = call_handler(&mocks[0], request("POST", "/api/count"))
        .await
        .expect("handler");
    let body: serde_json::Value = serde_json::from_slice(&resp.body).expect("json body");
    assert_eq!(body["count"], 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn plain_object_and_string_returns() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_mock(
        dir.path(),
        "shapes.mjs",
        r"
http.get('/structured', () => ({ status: 418, body: { teapot: true } }));
http.get('/text', () => 'plain text');
http.get('/nothing', () => {});
",
    );

    let host = ScriptHost::new();
    let mocks = host.load_file(&path, None).await.expect("load");
    assert_eq!(mocks.len(), 3);

    let resp = call_handler(&mocks[0], request("GET", "/structured"))
        .await
        .expect("handler");
    assert_eq!(resp.status.map(|s| s.as_u16()), Some(418));
    let body: serde_json::Value = serde_json::from_slice(&resp.body).expect("json body");
    assert_eq!(body["teapot"], true);

    let resp = call_handler(&mocks[1], request("GET", "/text"))
        .await
        .expect("handler");
    assert_eq!(&resp.body[..], b"plain text");

    let resp = call_handler(&mocks[2], request("GET", "/nothing"))
        .await
        .expect("handler");
    assert!(resp.body.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn throwing_handler_surfaces_script_error() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_mock(
        dir.path(),
        "throws.mjs",
        r"
http.get('/boom', () => {
    throw new Error('kaboom');
});
",
    );

    let host = ScriptHost::new();
    let mocks = host.load_file(&path, None).await.expect("load");
    let err = call_handler(&mocks[0], request("GET", "/boom"))
        .await
        .expect_err("should propagate throw");
    assert!(err.to_string().contains("kaboom"), "got: {err}");
}

#[tokio::test(flavor = "multi_thread")]
async fn syntax_error_fails_load_with_location() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_mock(dir.path(), "broken.mjs", "http.get('/x', () => {");

    let host = ScriptHost::new();
    let err = host
        .load_file(&path, None)
        .await
        .expect_err("syntax error should fail load");
    assert!(
        matches!(err, ferrimock::FerrimockError::Script(_)),
        "got: {err}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn imports_are_bundled_relative_and_outside_root() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir_all(dir.path().join("mocks/lib")).expect("mkdir");
    write_mock(
        dir.path(),
        "mocks/lib/helpers.mjs",
        "export const NAME = 'shared';",
    );
    // Imports above the mocks dir bundle too — resolution is rolldown's.
    write_mock(dir.path(), "outside.mjs", "export const WHERE = 'outside';");
    let path = write_mock(
        dir.path(),
        "mocks/main.mjs",
        r"
import { NAME } from './lib/helpers.mjs';
import { WHERE } from '../outside.mjs';
http.get('/name', () => HttpResponse.json({ name: NAME, where: WHERE }));
",
    );

    let host = ScriptHost::new();
    let mocks = host
        .load_file(&path, Some(&dir.path().join("mocks")))
        .await
        .expect("load with imports");
    let resp = call_handler(&mocks[0], request("GET", "/name"))
        .await
        .expect("handler");
    let body: serde_json::Value = serde_json::from_slice(&resp.body).expect("json body");
    assert_eq!(body["name"], "shared");
    assert_eq!(body["where"], "outside");
}

#[tokio::test(flavor = "multi_thread")]
async fn typescript_mock_files_transpile_and_run() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_mock(
        dir.path(),
        "typed.ts",
        r"
interface User {
    id: string;
    name: string;
}

const seed: User[] = [{ id: '1', name: 'Ada' }];

http.get('/api/typed/:id', (req): unknown => {
    const found: User | undefined = seed.find((u) => u.id === req.params.id);
    return found
        ? HttpResponse.json(found)
        : HttpResponse.json({ error: 'not found' }, { status: 404 });
});
",
    );

    let host = ScriptHost::new();
    let mocks = host.load_file(&path, None).await.expect("load ts");

    let mut ctx = request("GET", "/api/typed/1");
    ctx.captures.insert("id".to_string(), "1".to_string());
    let resp = call_handler(&mocks[0], ctx).await.expect("handler");
    let body: serde_json::Value = serde_json::from_slice(&resp.body).expect("json body");
    assert_eq!(body["name"], "Ada");

    let mut ctx = request("GET", "/api/typed/9");
    ctx.captures.insert("id".to_string(), "9".to_string());
    let resp = call_handler(&mocks[0], ctx).await.expect("handler");
    assert_eq!(resp.status.map(|s| s.as_u16()), Some(404));
}

#[tokio::test(flavor = "multi_thread")]
async fn node_modules_packages_resolve_and_bundle() {
    let dir = tempfile::tempdir().expect("tempdir");
    let pkg = dir.path().join("node_modules/greeter");
    std::fs::create_dir_all(&pkg).expect("mkdir pkg");
    std::fs::write(
        pkg.join("package.json"),
        r#"{ "name": "greeter", "version": "1.0.0", "main": "index.js", "type": "module" }"#,
    )
    .expect("pkg json");
    std::fs::write(
        pkg.join("index.js"),
        "export function greet(name) { return `hello ${name}`; }",
    )
    .expect("pkg main");

    let path = write_mock(
        dir.path(),
        "uses-pkg.mjs",
        r"
import { greet } from 'greeter';
http.get('/greet/:name', ({ params }) => HttpResponse.json({ msg: greet(params.name) }));
",
    );

    let host = ScriptHost::new();
    let mocks = host
        .load_file(&path, Some(dir.path()))
        .await
        .expect("load with npm package");
    let mut ctx = request("GET", "/greet/world");
    ctx.captures.insert("name".to_string(), "world".to_string());
    let resp = call_handler(&mocks[0], ctx).await.expect("handler");
    let body: serde_json::Value = serde_json::from_slice(&resp.body).expect("json body");
    assert_eq!(body["msg"], "hello world");
}

#[tokio::test(flavor = "multi_thread")]
async fn bytecode_cache_reload_and_invalidation() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_mock(dir.path(), "cached.mjs", "http.get('/v', () => 'v1');");

    let host = ScriptHost::new();
    let mocks = host.load_file(&path, None).await.expect("first load");
    let resp = call_handler(&mocks[0], request("GET", "/v"))
        .await
        .expect("handler");
    assert_eq!(&resp.body[..], b"v1");

    // Unchanged file: reload goes through the cache-hit path.
    let mocks = host.load_file(&path, None).await.expect("cached reload");
    let resp = call_handler(&mocks[0], request("GET", "/v"))
        .await
        .expect("handler");
    assert_eq!(&resp.body[..], b"v1");

    // Edited file: the transitive-input hash check must miss and serve
    // the new behavior, never stale bytecode.
    std::fs::write(&path, "http.get('/v', () => 'v2');").expect("edit");
    let mocks = host
        .load_file(&path, None)
        .await
        .expect("invalidated reload");
    let resp = call_handler(&mocks[0], request("GET", "/v"))
        .await
        .expect("handler");
    assert_eq!(&resp.body[..], b"v2");
}

#[tokio::test(flavor = "multi_thread")]
async fn once_option_is_carried_onto_the_mock() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_mock(
        dir.path(),
        "once.mjs",
        "http.get('/one-shot', () => 'ok', { once: true });",
    );

    let host = ScriptHost::new();
    let mocks = host.load_file(&path, None).await.expect("load");
    assert_eq!(mocks[0].times, Some(1));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_client_hanging_up_mid_handler_leaves_the_engine_serving() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_mock(
        dir.path(),
        "slow.mjs",
        r"
http.get('/slow', async () => {
    await delay(200);
    return 'late';
});
http.get('/fine', () => 'ok');
",
    );

    let host = ScriptHost::new();
    let mocks = host.load_file(&path, None).await.expect("load");

    // A disconnecting client drops the handler's future, which is what this does.
    let abandoned = tokio::time::timeout(
        std::time::Duration::from_millis(20),
        call_handler(&mocks[0], request("GET", "/slow")),
    )
    .await;
    assert!(
        abandoned.is_err(),
        "the slow handler should still be running"
    );

    let resp = call_handler(&mocks[1], request("GET", "/fine"))
        .await
        .expect("the next request is answered, not refused as poisoned");
    assert_eq!(&resp.body[..], b"ok");
}

#[tokio::test(flavor = "multi_thread")]
async fn runaway_loop_is_halted_and_poisons_the_engine() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_mock(
        dir.path(),
        "spin.mjs",
        r"
http.get('/spin', () => {
    for (;;) {}
});
http.get('/fine', () => 'ok');
",
    );

    let host = ScriptHost::new();
    host.set_config(ferrimock::scripting::ScriptEngineConfig {
        handler_timeout: std::time::Duration::from_millis(200),
        ..Default::default()
    });
    let mocks = host.load_file(&path, None).await.expect("load");

    let err = call_handler(&mocks[0], request("GET", "/spin"))
        .await
        .expect_err("runaway loop must be halted");
    assert!(
        matches!(err, ferrimock::FerrimockError::Script(_)),
        "got: {err}"
    );

    // Engine is poisoned: subsequent calls fail fast instead of hanging.
    let err = call_handler(&mocks[1], request("GET", "/fine"))
        .await
        .expect_err("poisoned engine should reject calls");
    assert!(err.to_string().contains("poisoned"), "got: {err}");

    // Reload recovers with a fresh engine.
    let mocks = host.load_file(&path, None).await.expect("reload");
    let resp = call_handler(&mocks[1], request("GET", "/fine"))
        .await
        .expect("fresh engine works");
    assert_eq!(&resp.body[..], b"ok");
}

#[tokio::test(flavor = "multi_thread")]
async fn regexp_paths_match_like_napi() {
    use ferrimock::engine::{MockMatcher, MockRegistry};
    use http::Method;

    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_mock(
        dir.path(),
        "regex.mjs",
        r"http.get(/^\/api\/v\d+\/users$/i, () => HttpResponse.json({ matched: 'regex' }));",
    );

    let host = ScriptHost::new();
    let mocks = host.load_file(&path, None).await.expect("load");
    assert_eq!(mocks.len(), 1);

    let registry = MockRegistry::new();
    for mock in mocks {
        registry.add_mock(mock);
    }
    let matcher = MockMatcher::new(registry);

    let headers = http::HeaderMap::new();
    assert!(
        matcher
            .find_match(&Method::GET, "/api/v3/users", None, &headers, None)
            .is_some()
    );
    // The `i` flag carries over.
    assert!(
        matcher
            .find_match(&Method::GET, "/API/V3/USERS", None, &headers, None)
            .is_some()
    );
    assert!(
        matcher
            .find_match(&Method::GET, "/api/users", None, &headers, None)
            .is_none()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn invalid_regexp_fails_load() {
    let dir = tempfile::tempdir().expect("tempdir");
    // Lookahead is valid JS RegExp syntax but unsupported by the Rust
    // regex crate, so the load must fail loudly instead of matching all.
    let path = write_mock(
        dir.path(),
        "badregex.mjs",
        r"http.get(/^(?=nope)/, () => 'x');",
    );

    let host = ScriptHost::new();
    let err = host
        .load_file(&path, None)
        .await
        .expect_err("unsupported regex must fail load");
    assert!(
        matches!(err, ferrimock::FerrimockError::Script(_)),
        "got: {err}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn error_and_passthrough_set_marker_headers() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_mock(
        dir.path(),
        "markers.mjs",
        r"
http.get('/down', () => HttpResponse.error());
http.get('/skip', () => passthrough());
http.get('/bypassed', () => HttpResponse.json({ same: bypass('x') === 'x' }));
",
    );

    let host = ScriptHost::new();
    let mocks = host.load_file(&path, None).await.expect("load");

    let resp = call_handler(&mocks[0], request("GET", "/down"))
        .await
        .expect("handler");
    assert_eq!(
        resp.headers
            .as_ref()
            .and_then(|h| h.get(ferrimock::types::NETWORK_ERROR_HEADER))
            .map(String::as_str),
        Some("1")
    );

    let resp = call_handler(&mocks[1], request("GET", "/skip"))
        .await
        .expect("handler");
    assert_eq!(
        resp.headers
            .as_ref()
            .and_then(|h| h.get(ferrimock::types::PASSTHROUGH_HEADER))
            .map(String::as_str),
        Some("1")
    );

    let resp = call_handler(&mocks[2], request("GET", "/bypassed"))
        .await
        .expect("handler");
    let body: serde_json::Value = serde_json::from_slice(&resp.body).expect("json body");
    assert_eq!(body["same"], true);
}

#[cfg(feature = "server")]
mod serve_markers {
    use super::*;
    use ferrimock::engine::{MockMatcher, MockRegistry};
    use ferrimock::scripting::ScriptHost;
    use http::Method;

    async fn matcher_for(source: &str) -> MockMatcher {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = write_mock(dir.path(), "serve.mjs", source);
        let host = ScriptHost::new();
        let mocks = host.load_file(&path, None).await.expect("load");
        let registry = MockRegistry::new();
        for mock in mocks {
            registry.add_mock(mock);
        }
        // Engines live as long as the host; leak it so handlers stay
        // callable after this helper returns (test-only).
        std::mem::forget(host);
        MockMatcher::new(registry)
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn passthrough_serves_unmatched_with_signal_header() {
        let matcher = matcher_for("http.get('/pt', () => passthrough());").await;
        let resp = ferrimock::services::serve::respond(
            &matcher,
            &Method::GET,
            "/pt",
            None,
            &http::HeaderMap::new(),
            None,
        )
        .await;
        assert_eq!(resp.status(), http::StatusCode::NOT_FOUND);
        assert_eq!(
            resp.headers()
                .get(ferrimock::types::PASSTHROUGH_HEADER)
                .and_then(|v| v.to_str().ok()),
            Some("1")
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn undefined_return_falls_through_to_next_handler() {
        let matcher = matcher_for(
            r"
http.get('/api/data', ({ request }) => {
    if (request.headers.get('x-special') === '1') { return HttpResponse.json({ from: 'special' }); }
    return undefined;
});
http.get('/api/data', () => HttpResponse.json({ from: 'default' }));
",
        )
        .await;

        let mut headers = http::HeaderMap::new();
        headers.insert("x-special", http::HeaderValue::from_static("1"));
        let resp = ferrimock::services::serve::respond(
            &matcher,
            &Method::GET,
            "/api/data",
            None,
            &headers,
            None,
        )
        .await;
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .expect("body");
        let json: serde_json::Value = serde_json::from_slice(&body).expect("json");
        assert_eq!(json["from"], "special");

        let resp = ferrimock::services::serve::respond(
            &matcher,
            &Method::GET,
            "/api/data",
            None,
            &http::HeaderMap::new(),
            None,
        )
        .await;
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .expect("body");
        let json: serde_json::Value = serde_json::from_slice(&body).expect("json");
        assert_eq!(json["from"], "default");

        // No handler responds -> unmatched 404.
        let mut headers = http::HeaderMap::new();
        headers.insert("x-skip-all", http::HeaderValue::from_static("1"));
        let resp = ferrimock::services::serve::respond(
            &matcher,
            &Method::GET,
            "/api/missing",
            None,
            &headers,
            None,
        )
        .await;
        assert_eq!(resp.status(), http::StatusCode::NOT_FOUND);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn once_handler_is_consumed_after_first_match() {
        let matcher = matcher_for(
            r"
http.get('/data', () => HttpResponse.json({ from: 'once' }), { once: true });
http.get('/data', () => HttpResponse.json({ from: 'fallback' }));
",
        )
        .await;

        for expected in ["once", "fallback", "fallback"] {
            let resp = ferrimock::services::serve::respond(
                &matcher,
                &Method::GET,
                "/data",
                None,
                &http::HeaderMap::new(),
                None,
            )
            .await;
            let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
                .await
                .expect("body");
            let json: serde_json::Value = serde_json::from_slice(&body).expect("json");
            assert_eq!(json["from"], expected);
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn network_error_aborts_the_body_stream() {
        let matcher = matcher_for("http.get('/down', () => HttpResponse.error());").await;
        let resp = ferrimock::services::serve::respond(
            &matcher,
            &Method::GET,
            "/down",
            None,
            &http::HeaderMap::new(),
            None,
        )
        .await;
        assert_eq!(resp.status(), http::StatusCode::OK);
        let read = axum::body::to_bytes(resp.into_body(), usize::MAX).await;
        assert!(
            read.is_err(),
            "body stream must error to simulate network failure"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn msw_http_response_class() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_mock(
        dir.path(),
        "http_response.mjs",
        r#"
http.get('/api/ctor', () => new HttpResponse('teapot', {
    status: 418,
    statusText: "I'm a teapot",
    headers: { 'x-custom': 'yes' },
}));
http.get('/api/static', () => HttpResponse.json({ via: 'static' }, { status: 202 }));
http.get('/api/redirect', () => HttpResponse.redirect('/target', 307));
http.get('/api/text', () => HttpResponse.text('plain body'));
"#,
    );

    let host = ScriptHost::new();
    let mocks = host.load_file(&path, None).await.expect("load");
    assert_eq!(mocks.len(), 4);

    let resp = call_handler(&mocks[0], request("GET", "/api/ctor"))
        .await
        .expect("handler");
    assert_eq!(resp.status.map(|s| s.as_u16()), Some(418));
    assert_eq!(resp.status_text.as_deref(), Some("I'm a teapot"));
    let headers = resp.headers.expect("headers");
    assert_eq!(headers.get("x-custom").map(String::as_str), Some("yes"));
    assert_eq!(resp.body.as_ref(), b"teapot");

    let resp = call_handler(&mocks[1], request("GET", "/api/static"))
        .await
        .expect("handler");
    assert_eq!(resp.status.map(|s| s.as_u16()), Some(202));

    let resp = call_handler(&mocks[2], request("GET", "/api/redirect"))
        .await
        .expect("handler");
    assert_eq!(resp.status.map(|s| s.as_u16()), Some(307));
    assert_eq!(
        resp.headers
            .expect("headers")
            .get("location")
            .map(String::as_str),
        Some("/target")
    );

    let resp = call_handler(&mocks[3], request("GET", "/api/text"))
        .await
        .expect("handler");
    assert_eq!(resp.body.as_ref(), b"plain body");
}

#[tokio::test(flavor = "multi_thread")]
async fn msw_resolver_info_request_view() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_mock(
        dir.path(),
        "request_view.mjs",
        r"
http.post('/api/users/:id', async ({ request, params, cookies, requestId }) => {
    const clone = request.clone();
    const body = await request.json();
    return HttpResponse.json({
        id: params.id,
        url: request.url,
        method: request.method,
        contentType: request.headers.get('Content-Type'),
        hasHeader: request.headers.has('COOKIE'),
        session: cookies.session,
        hasRequestId: typeof requestId === 'string' && requestId.length > 0,
        echo: body,
        text: await clone.text(),
        sameView: request === clone ? 'same' : 'copy',
    });
});
",
    );

    let host = ScriptHost::new();
    let mocks = host.load_file(&path, None).await.expect("load");

    let mut ctx = request("POST", "/api/users/42");
    ctx.captures.insert("id".to_string(), "42".to_string());
    ctx.headers
        .insert("content-type".to_string(), "application/json".to_string());
    ctx.headers
        .insert("cookie".to_string(), "session=abc123".to_string());
    ctx.headers
        .insert("host".to_string(), "api.test".to_string());
    ctx.body = Some(r#"{"hello":"world"}"#.to_string());

    let resp = call_handler(&mocks[0], ctx).await.expect("handler");
    let body: serde_json::Value = serde_json::from_slice(&resp.body).expect("json body");
    assert_eq!(body["id"], "42");
    assert_eq!(body["url"], "http://api.test/api/users/42");
    assert_eq!(body["method"], "POST");
    assert_eq!(body["contentType"], "application/json");
    assert_eq!(body["hasHeader"], true);
    assert_eq!(body["session"], "abc123");
    assert_eq!(body["hasRequestId"], true);
    assert_eq!(body["echo"]["hello"], "world");
    assert_eq!(body["text"], r#"{"hello":"world"}"#);
    assert_eq!(body["sameView"], "copy");
}

#[tokio::test(flavor = "multi_thread")]
async fn msw_undefined_return_is_fallthrough() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_mock(
        dir.path(),
        "fallthrough.mjs",
        r"
http.get('/api/maybe', ({ request }) => {
    if (request.headers.get('x-special') === '1') { return HttpResponse.json({ special: true }); }
    return undefined;
});
",
    );

    let host = ScriptHost::new();
    let mocks = host.load_file(&path, None).await.expect("load");

    let mut ctx = request("GET", "/api/maybe");
    ctx.headers.insert("x-special".to_string(), "1".to_string());
    let resp = call_handler(&mocks[0], ctx).await.expect("handler");
    assert!(!resp.is_fallthrough());

    let resp = call_handler(&mocks[0], request("GET", "/api/maybe"))
        .await
        .expect("handler");
    assert!(resp.is_fallthrough(), "undefined return must fall through");
}

#[tokio::test(flavor = "multi_thread")]
async fn msw_generator_resolvers_advance_and_stick() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_mock(
        dir.path(),
        "generator.mjs",
        r"
http.get('/api/poll', function* () {
    yield HttpResponse.json({ status: 'pending' });
    yield HttpResponse.json({ status: 'running' });
    return HttpResponse.json({ status: 'done' });
});
http.get('/api/async-poll', async function* () {
    yield HttpResponse.json({ n: 1 });
    return HttpResponse.json({ n: 2 });
});
",
    );

    let host = ScriptHost::new();
    let mocks = host.load_file(&path, None).await.expect("load");

    let mut seen = Vec::new();
    for _ in 0..4 {
        let resp = call_handler(&mocks[0], request("GET", "/api/poll"))
            .await
            .expect("handler");
        let body: serde_json::Value = serde_json::from_slice(&resp.body).expect("json");
        seen.push(body["status"].as_str().expect("status").to_string());
    }
    assert_eq!(seen, ["pending", "running", "done", "done"]);

    let mut seen = Vec::new();
    for _ in 0..3 {
        let resp = call_handler(&mocks[1], request("GET", "/api/async-poll"))
            .await
            .expect("handler");
        let body: serde_json::Value = serde_json::from_slice(&resp.body).expect("json");
        seen.push(body["n"].as_i64().expect("n"));
    }
    assert_eq!(seen, [1, 2, 2]);
}

#[tokio::test(flavor = "multi_thread")]
async fn msw_graphql_resolver_info_and_link() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_mock(
        dir.path(),
        "graphql_info.mjs",
        r"
graphql.query('GetUser', ({ query, variables, operationName }) =>
    HttpResponse.json({ data: {
        op: operationName,
        id: variables.id,
        hasQuery: typeof query === 'string',
    }}));

const api = graphql.link('https://api.github.com/graphql');
api.query('GetRepo', () => HttpResponse.json({ data: { source: 'github' } }));

graphql.mutation(/^Update/, ({ operationName }) =>
    HttpResponse.json({ data: { matched: operationName } }));
",
    );

    let host = ScriptHost::new();
    let mocks = host.load_file(&path, None).await.expect("load");
    assert_eq!(mocks.len(), 3);

    // Resolver info: query/variables/operationName from the request body.
    let mut ctx = request("POST", "/graphql");
    ctx.body = Some(
        r#"{"query":"query GetUser($id: ID!) { user(id: $id) { id } }","variables":{"id":"u1"}}"#
            .to_string(),
    );
    let resp = call_handler(&mocks[0], ctx).await.expect("handler");
    let body: serde_json::Value = serde_json::from_slice(&resp.body).expect("json");
    assert_eq!(body["data"]["op"], "GetUser");
    assert_eq!(body["data"]["id"], "u1");
    assert_eq!(body["data"]["hasQuery"], true);

    // graphql.link scopes via native matchers: exact path + first-class host matcher.
    let link_mock = &mocks[1];
    assert!(
        link_mock
            .request
            .url_patterns
            .iter()
            .any(|p| p.matches("/graphql")),
        "link mock must match the endpoint path"
    );
    let host = link_mock
        .request
        .host
        .as_ref()
        .expect("link mock must scope by host");
    assert!(host.matches("api.github.com"));
    assert!(!host.matches("api.other.com"));

    // RegExp operation names compile into the native matcher.
    let regex_mock = &mocks[2];
    let gql = regex_mock
        .request
        .graphql_matcher
        .as_ref()
        .expect("graphql matcher");
    assert!(gql.operation_name_regex.is_some());
}

#[tokio::test(flavor = "multi_thread")]
async fn msw_readable_stream_response_bodies() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_mock(
        dir.path(),
        "streams.mjs",
        r"
http.get('/api/sync-stream', () => {
    const stream = new ReadableStream({
        start(controller) {
            controller.enqueue('hello ');
            controller.enqueue('world');
            controller.close();
        },
    });
    return new HttpResponse(stream, { status: 200, headers: { 'content-type': 'text/plain' } });
});
http.get('/api/pull-stream', () => {
    let n = 0;
    const stream = new ReadableStream({
        async pull(controller) {
            await delay(5);
            n += 1;
            controller.enqueue(`chunk${n};`);
            if (n === 3) { controller.close(); }
        },
    });
    return new HttpResponse(stream);
});
http.get('/api/async-start-stream', () => {
    const stream = new ReadableStream({
        async start(controller) {
            controller.enqueue('a');
            await delay(5);
            controller.enqueue('b');
            controller.close();
        },
    });
    return new HttpResponse(stream);
});
http.get('/api/error-stream', () => {
    const stream = new ReadableStream({
        start(controller) {
            controller.enqueue('partial');
            controller.error('boom');
        },
    });
    return new HttpResponse(stream);
});
",
    );

    let host = ScriptHost::new();
    let mocks = host.load_file(&path, None).await.expect("load");
    assert_eq!(mocks.len(), 4);

    let resp = call_handler(&mocks[0], request("GET", "/api/sync-stream"))
        .await
        .expect("handler");
    assert_eq!(resp.body.as_ref(), b"hello world");
    assert_eq!(resp.status.map(|s| s.as_u16()), Some(200));

    let resp = call_handler(&mocks[1], request("GET", "/api/pull-stream"))
        .await
        .expect("handler");
    assert_eq!(resp.body.as_ref(), b"chunk1;chunk2;chunk3;");

    let resp = call_handler(&mocks[2], request("GET", "/api/async-start-stream"))
        .await
        .expect("handler");
    assert_eq!(resp.body.as_ref(), b"ab");

    let err = call_handler(&mocks[3], request("GET", "/api/error-stream"))
        .await
        .expect_err("errored stream must fail the response");
    assert!(err.to_string().contains("boom"), "got: {err}");
}

#[tokio::test(flavor = "multi_thread")]
async fn msw_request_form_data() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_mock(
        dir.path(),
        "forms.mjs",
        r"
http.post('/api/urlencoded', async ({ request }) => {
    const form = await request.formData();
    return HttpResponse.json({
        user: form.get('user'),
        tags: form.getAll('tag'),
        decoded: form.get('note'),
        missing: form.get('nope'),
    });
});
http.post('/api/multipart', async ({ request }) => {
    const form = await request.formData();
    const file = form.get('upload');
    return HttpResponse.json({
        field: form.get('field'),
        fileName: file.name,
        fileType: file.type,
        fileText: await file.text(),
        fileSize: file.size,
    });
});
http.get('/api/form-response', () => {
    const form = new FormData();
    form.append('greeting', 'hello');
    form.append('upload', new File(['file body'], 'notes.txt', { type: 'text/plain' }));
    return HttpResponse.formData(form);
});
",
    );

    let host = ScriptHost::new();
    let mocks = host.load_file(&path, None).await.expect("load");
    assert_eq!(mocks.len(), 3);

    let mut ctx = request("POST", "/api/urlencoded");
    ctx.headers.insert(
        "content-type".to_string(),
        "application/x-www-form-urlencoded".to_string(),
    );
    ctx.body = Some("user=ada&tag=a&tag=b&note=hello+world%21".to_string());
    let resp = call_handler(&mocks[0], ctx).await.expect("handler");
    let body: serde_json::Value = serde_json::from_slice(&resp.body).expect("json");
    assert_eq!(body["user"], "ada");
    assert_eq!(body["tags"], serde_json::json!(["a", "b"]));
    assert_eq!(body["decoded"], "hello world!");
    assert_eq!(body["missing"], serde_json::Value::Null);

    let boundary = "----testboundary42";
    let multipart_body = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"field\"\r\n\r\nvalue1\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"upload\"; filename=\"data.txt\"\r\nContent-Type: text/plain\r\n\r\nfile contents\r\n--{boundary}--\r\n"
    );
    let mut ctx = request("POST", "/api/multipart");
    ctx.headers.insert(
        "content-type".to_string(),
        format!("multipart/form-data; boundary={boundary}"),
    );
    ctx.body = Some(multipart_body);
    let resp = call_handler(&mocks[1], ctx).await.expect("handler");
    let body: serde_json::Value = serde_json::from_slice(&resp.body).expect("json");
    assert_eq!(body["field"], "value1");
    assert_eq!(body["fileName"], "data.txt");
    assert_eq!(body["fileType"], "text/plain");
    assert_eq!(body["fileText"], "file contents");
    assert_eq!(body["fileSize"], 13);

    // HttpResponse.formData round-trips through the request parser.
    let resp = call_handler(&mocks[2], request("GET", "/api/form-response"))
        .await
        .expect("handler");
    let content_type = resp
        .headers
        .as_ref()
        .and_then(|h| h.get("content-type"))
        .expect("content-type");
    assert!(content_type.starts_with("multipart/form-data; boundary="));
    let boundary = content_type
        .split("boundary=")
        .nth(1)
        .expect("boundary param");
    let body = String::from_utf8(resp.body.to_vec()).expect("utf8 body");
    assert!(body.contains(&format!("--{boundary}\r\n")));
    assert!(body.contains("Content-Disposition: form-data; name=\"greeting\""));
    assert!(body.contains("hello"));
    assert!(
        body.contains("Content-Disposition: form-data; name=\"upload\"; filename=\"notes.txt\"")
    );
    assert!(body.contains("Content-Type: text/plain"));
    assert!(body.contains("file body"));
    assert!(body.contains(&format!("--{boundary}--")));
}

#[tokio::test(flavor = "multi_thread")]
async fn msw_request_form_data_binary_multipart() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_mock(
        dir.path(),
        "binary-forms.mjs",
        r"
http.post('/api/upload', async ({ request }) => {
    const form = await request.formData();
    const file = form.get('payload');
    return new HttpResponse(await file.arrayBuffer(), {
        headers: {
            'content-type': 'application/octet-stream',
            'x-file-name': file.name,
            'x-file-type': file.type,
            'x-field': form.get('field'),
        },
    });
});
",
    );

    let host = ScriptHost::new();
    let mocks = host.load_file(&path, None).await.expect("load");
    assert_eq!(mocks.len(), 1);

    // Non-UTF-8 payload: PNG-style magic followed by every byte value.
    let mut payload: Vec<u8> = vec![0x89, 0x50, 0x4E, 0x47, 0xFF, 0xFE, 0x00];
    payload.extend(0u8..=255);

    let boundary = "----binboundary7";
    let mut multipart: Vec<u8> = Vec::new();
    multipart.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"field\"\r\n\r\nplain\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"payload\"; filename=\"blob.bin\"\r\nContent-Type: application/octet-stream\r\n\r\n"
        )
        .as_bytes(),
    );
    multipart.extend_from_slice(&payload);
    multipart.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    assert!(
        String::from_utf8(multipart.clone()).is_err(),
        "test body must not be valid UTF-8"
    );

    let mut ctx = request("POST", "/api/upload");
    ctx.headers.insert(
        "content-type".to_string(),
        format!("multipart/form-data; boundary={boundary}"),
    );
    ctx.body_bytes = Some(bytes::Bytes::from(multipart));

    let resp = call_handler(&mocks[0], ctx).await.expect("handler");
    let headers = resp.headers.as_ref().expect("headers");
    assert_eq!(
        headers.get("x-file-name").map(String::as_str),
        Some("blob.bin")
    );
    assert_eq!(
        headers.get("x-file-type").map(String::as_str),
        Some("application/octet-stream")
    );
    assert_eq!(headers.get("x-field").map(String::as_str), Some("plain"));
    assert_eq!(
        resp.body.as_ref(),
        payload.as_slice(),
        "binary file part must round-trip byte-for-byte"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn all_http_verbs_register_handlers() {
    use http::Method;

    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_mock(
        dir.path(),
        "verbs.mjs",
        r"
http.put('/r', () => HttpResponse.json({ m: 'put' }));
http.patch('/r', () => HttpResponse.json({ m: 'patch' }));
http.delete('/r', () => HttpResponse.json({ m: 'delete' }));
http.head('/r', () => new HttpResponse(null, { status: 200 }));
http.options('/r', () => new HttpResponse(null, { status: 204 }));
http.all('/r', () => HttpResponse.json({ m: 'all' }));
",
    );

    let host = ScriptHost::new();
    let mocks = host.load_file(&path, None).await.expect("load");
    assert_eq!(mocks.len(), 6);

    let expected = [
        (Some(Method::PUT), Some("put")),
        (Some(Method::PATCH), Some("patch")),
        (Some(Method::DELETE), Some("delete")),
        (Some(Method::HEAD), None),
        (Some(Method::OPTIONS), None),
        (None, Some("all")),
    ];
    for (mock, (method, body_marker)) in mocks.iter().zip(expected) {
        match &method {
            Some(m) => assert_eq!(mock.request.methods.as_slice(), std::slice::from_ref(m)),
            None => assert!(
                mock.request.methods.is_empty(),
                "http.all matches any method"
            ),
        }
        let resp = call_handler(
            mock,
            request(method.as_ref().map_or("GET", Method::as_str), "/r"),
        )
        .await
        .expect("handler");
        if let Some(marker) = body_marker {
            let json: serde_json::Value = serde_json::from_slice(&resp.body).expect("json");
            assert_eq!(json["m"], marker);
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn html_xml_arraybuffer_statics_set_content_types() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_mock(
        dir.path(),
        "statics.mjs",
        r"
http.get('/h', () => HttpResponse.html('<p>hi</p>'));
http.get('/x', () => HttpResponse.xml('<a/>'));
http.get('/b', () => HttpResponse.arrayBuffer(new Uint8Array([1, 2, 3]).buffer));
",
    );

    let host = ScriptHost::new();
    let mocks = host.load_file(&path, None).await.expect("load");

    let resp = call_handler(&mocks[0], request("GET", "/h"))
        .await
        .expect("handler");
    let headers = resp.headers.as_ref().expect("headers");
    assert_eq!(
        headers.get("content-type").map(String::as_str),
        Some("text/html")
    );
    assert_eq!(&resp.body[..], b"<p>hi</p>");

    let resp = call_handler(&mocks[1], request("GET", "/x"))
        .await
        .expect("handler");
    let headers = resp.headers.as_ref().expect("headers");
    assert_eq!(
        headers.get("content-type").map(String::as_str),
        Some("text/xml")
    );

    let resp = call_handler(&mocks[2], request("GET", "/b"))
        .await
        .expect("handler");
    let headers = resp.headers.as_ref().expect("headers");
    assert_eq!(
        headers.get("content-type").map(String::as_str),
        Some("application/octet-stream")
    );
    assert_eq!(&resp.body[..], &[1, 2, 3]);
}

#[tokio::test(flavor = "multi_thread")]
async fn http_response_extends_the_runtimes_response() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_mock(
        dir.path(),
        "response_alias.mjs",
        r"
http.get('/plain', () => new Response('hello', { status: 201 }));
http.get('/json', () => Response.json({ ok: true }));
http.get('/is', () => {
    const r = new HttpResponse(null);
    const made = HttpResponse.json({}) instanceof HttpResponse;
    return HttpResponse.json({ made, instance: r instanceof Response, plain: new Response() instanceof HttpResponse });
});
",
    );

    let host = ScriptHost::new();
    let mocks = host.load_file(&path, None).await.expect("load");

    let resp = call_handler(&mocks[0], request("GET", "/plain"))
        .await
        .expect("handler");
    assert_eq!(resp.status.map(|s| s.as_u16()), Some(201));
    assert_eq!(&resp.body[..], b"hello");

    let resp = call_handler(&mocks[1], request("GET", "/json"))
        .await
        .expect("handler");
    let json: serde_json::Value = serde_json::from_slice(&resp.body).expect("json");
    assert_eq!(json["ok"], true);

    let resp = call_handler(&mocks[2], request("GET", "/is"))
        .await
        .expect("handler");
    let json: serde_json::Value = serde_json::from_slice(&resp.body).expect("json");
    assert_eq!(json["made"], true);
    assert_eq!(json["instance"], true);
    assert_eq!(json["plain"], false);
}

#[tokio::test(flavor = "multi_thread")]
async fn answers_follow_the_fetch_standard() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_mock(
        dir.path(),
        "standard.mjs",
        r"
const kept = Response.json({ kept: true }, { headers: { 'x-kept': '1' } });
http.get('/kept', () => kept);
http.get('/plain', () => new HttpResponse('text'));
http.get('/error', () => Response.error());
http.post('/said', async ({ request }) => {
    const said = async (body) => { try { return await body() } catch (error) { return `${error.name}: ${error.message}` } };
    const first = await request.text();
    return HttpResponse.json([
        first, request instanceof Request, await said(() => request.text()),
        await said(() => new Response('', { headers: { 'a b': '1' } })),
        await said(() => http.get(1, () => {})), await said(() => HttpResponse.redirect('/x', 200)),
    ]);
});
",
    );
    let host = ScriptHost::new();
    let mocks = host.load_file(&path, None).await.expect("load");

    // One in a constant answers every request.
    for _ in 0..2 {
        let kept = call_handler(&mocks[0], request("GET", "/kept"))
            .await
            .expect("handler");
        assert_eq!(kept.body.as_ref(), br#"{"kept":true}"#);
        let headers = kept.headers.expect("headers");
        assert_eq!(headers.get("x-kept").map(String::as_str), Some("1"));
    }
    let plain = call_handler(&mocks[1], request("GET", "/plain"))
        .await
        .expect("handler");
    assert_eq!(
        plain
            .headers
            .expect("headers")
            .get("content-type")
            .map(String::as_str),
        Some("text/plain;charset=UTF-8")
    );
    let error = call_handler(&mocks[2], request("GET", "/error"))
        .await
        .expect("handler");
    let headers = error.headers.expect("headers");
    assert!(headers.contains_key(ferrimock::types::NETWORK_ERROR_HEADER));

    let mut said = request("POST", "/said");
    said.body = Some("hello".to_string());
    let said = call_handler(&mocks[3], said).await.expect("handler");
    let said: serde_json::Value = serde_json::from_slice(&said.body).expect("json");
    assert_eq!(
        said,
        serde_json::json!([
            "hello",
            true,
            "TypeError: Body is unusable: Body has already been read",
            "TypeError: Headers: a b is an invalid header name.",
            "TypeError: path must be a string or RegExp",
            "RangeError: Invalid status code 200"
        ])
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn response_instance_exposes_read_api() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_mock(
        dir.path(),
        "read_api.mjs",
        r"
http.get('/read', async () => {
    const r = HttpResponse.json({ n: 7 }, { status: 201, headers: { 'x-extra': 'yes' } });
    const err = HttpResponse.error();
    return HttpResponse.json({
        ok: r.ok,
        type: r.type,
        errType: err.type,
        contentType: r.headers.get('content-type'),
        extra: r.headers.get('x-extra'),
        body: await r.json(),
        text: await HttpResponse.text('plain').text(),
    });
});
",
    );

    let host = ScriptHost::new();
    let mocks = host.load_file(&path, None).await.expect("load");
    let resp = call_handler(&mocks[0], request("GET", "/read"))
        .await
        .expect("handler");
    let json: serde_json::Value = serde_json::from_slice(&resp.body).expect("json");
    assert_eq!(json["ok"], true);
    assert_eq!(json["type"], "default");
    assert_eq!(json["errType"], "error");
    assert_eq!(json["contentType"], "application/json");
    assert_eq!(json["extra"], "yes");
    assert_eq!(json["body"]["n"], 7);
    assert_eq!(json["text"], "plain");
}

#[tokio::test(flavor = "multi_thread")]
async fn redirect_validates_status_code() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_mock(
        dir.path(),
        "redirect.mjs",
        r"
http.get('/bad', () => HttpResponse.redirect('/target', 200));
http.get('/ok', () => HttpResponse.redirect('/target', 308));
",
    );

    let host = ScriptHost::new();
    let mocks = host.load_file(&path, None).await.expect("load");

    let err = call_handler(&mocks[0], request("GET", "/bad")).await;
    assert!(err.is_err(), "redirect(200) must throw a RangeError");

    let resp = call_handler(&mocks[1], request("GET", "/ok"))
        .await
        .expect("handler");
    assert_eq!(resp.status.map(|s| s.as_u16()), Some(308));
    let headers = resp.headers.as_ref().expect("headers");
    assert_eq!(headers.get("location").map(String::as_str), Some("/target"));
}

#[tokio::test(flavor = "multi_thread")]
async fn response_init_headers_accept_headers_instance_and_pairs() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_mock(
        dir.path(),
        "init_headers.mjs",
        r"
http.get('/via-headers', () => {
    const h = new Headers({ 'X-From': 'headers-class' });
    h.append('Set-Cookie', 'a=1');
    h.append('Set-Cookie', 'b=2');
    return new HttpResponse('ok', { headers: h });
});
http.get('/via-pairs', () => new HttpResponse('ok', { headers: [['X-From', 'pairs'], ['X-Two', '2']] }));
",
    );

    let host = ScriptHost::new();
    let mocks = host.load_file(&path, None).await.expect("load");

    let resp = call_handler(&mocks[0], request("GET", "/via-headers"))
        .await
        .expect("handler");
    let headers = resp.headers.as_ref().expect("headers");
    assert_eq!(
        headers.get("x-from").map(String::as_str),
        Some("headers-class")
    );
    assert_eq!(
        headers.get("set-cookie").map(String::as_str),
        Some("a=1\nb=2")
    );

    let resp = call_handler(&mocks[1], request("GET", "/via-pairs"))
        .await
        .expect("handler");
    let headers = resp.headers.as_ref().expect("headers");
    assert_eq!(headers.get("x-from").map(String::as_str), Some("pairs"));
    assert_eq!(headers.get("x-two").map(String::as_str), Some("2"));
}

#[tokio::test(flavor = "multi_thread")]
async fn headers_class_is_mutable_and_iterable() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_mock(
        dir.path(),
        "headers_mut.mjs",
        r"
http.get('/hdrs', ({ request }) => {
    const h = new Headers([['b', '2']]);
    h.set('A', '1');
    h.append('a', '3');
    h.delete('b');
    const spread = [...h].map(([k, v]) => `${k}=${v}`).join('|');
    const reqCanRead = request.headers.get('x-in');
    request.headers.set('x-in', 'mutated');
    return HttpResponse.json({
        combined: h.get('a'),
        has: h.has('B'),
        spread,
        setCookie: new Headers([['Set-Cookie', 'x=1']]).getSetCookie(),
        reqCanRead,
        reqMutated: request.headers.get('x-in'),
    });
});
",
    );

    let host = ScriptHost::new();
    let mocks = host.load_file(&path, None).await.expect("load");

    let mut ctx = request("GET", "/hdrs");
    ctx.headers
        .insert("x-in".to_string(), "original".to_string());
    let resp = call_handler(&mocks[0], ctx).await.expect("handler");
    let json: serde_json::Value = serde_json::from_slice(&resp.body).expect("json");
    assert_eq!(json["combined"], "1, 3");
    assert_eq!(json["has"], false);
    assert_eq!(json["spread"], "a=1, 3");
    assert_eq!(json["setCookie"][0], "x=1");
    assert_eq!(json["reqCanRead"], "original");
    assert_eq!(json["reqMutated"], "mutated");
}

#[tokio::test(flavor = "multi_thread")]
async fn url_and_search_params_globals() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_mock(
        dir.path(),
        "url_global.mjs",
        r"
http.get('/api/items', ({ request }) => {
    const url = new URL(request.url);
    const sp = new URLSearchParams('a=1&a=2&b=hello%20world');
    sp.append('c', '3');
    const rel = new URL('/sub/path?x=1', 'https://example.com:8443');
    return HttpResponse.json({
        pathname: url.pathname,
        host: url.host,
        q: url.searchParams.get('q'),
        origin: rel.origin,
        relPath: rel.pathname,
        port: rel.port,
        protocol: rel.protocol,
        all: sp.getAll('a'),
        decoded: sp.get('b'),
        size: sp.size,
        str: sp.toString(),
        spread: [...sp].length,
        canParse: URL.canParse('notaurl'),
    });
});
",
    );

    let host = ScriptHost::new();
    let mocks = host.load_file(&path, None).await.expect("load");

    let mut ctx = request("GET", "/api/items");
    ctx.uri = "/api/items?q=find".to_string();
    ctx.headers
        .insert("host".to_string(), "svc.test:9000".to_string());
    ctx.query.insert("q".to_string(), "find".to_string());
    let resp = call_handler(&mocks[0], ctx).await.expect("handler");
    let json: serde_json::Value = serde_json::from_slice(&resp.body).expect("json");
    assert_eq!(json["pathname"], "/api/items");
    assert_eq!(json["host"], "svc.test:9000");
    assert_eq!(json["q"], "find");
    assert_eq!(json["origin"], "https://example.com:8443");
    assert_eq!(json["relPath"], "/sub/path");
    assert_eq!(json["port"], "8443");
    assert_eq!(json["protocol"], "https:");
    assert_eq!(json["all"][0], "1");
    assert_eq!(json["all"][1], "2");
    assert_eq!(json["decoded"], "hello world");
    assert_eq!(json["size"], 4);
    assert_eq!(json["str"], "a=1&a=2&b=hello+world&c=3");
    assert_eq!(json["spread"], 4);
    assert_eq!(json["canParse"], false);
}

#[tokio::test(flavor = "multi_thread")]
async fn cookie_values_are_url_decoded() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_mock(
        dir.path(),
        "cookies.mjs",
        r"
http.get('/c', ({ cookies }) => HttpResponse.json({ v: cookies.pref }));
",
    );

    let host = ScriptHost::new();
    let mocks = host.load_file(&path, None).await.expect("load");

    let mut ctx = request("GET", "/c");
    ctx.headers
        .insert("cookie".to_string(), "pref=dark%20mode%3A1".to_string());
    let resp = call_handler(&mocks[0], ctx).await.expect("handler");
    let json: serde_json::Value = serde_json::from_slice(&resp.body).expect("json");
    assert_eq!(json["v"], "dark mode:1");
}

#[tokio::test(flavor = "multi_thread")]
async fn wildcard_segments_capture_into_numeric_params() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_mock(
        dir.path(),
        "wildcard.mjs",
        r"
http.get('/files/*', ({ params }) => HttpResponse.json({ splat: params['0'] }));
http.get('/a/*/b/*', ({ params }) => HttpResponse.json({ first: params['0'], second: params['1'] }));
",
    );

    let host = ScriptHost::new();
    let mocks = host.load_file(&path, None).await.expect("load");

    let captures = mocks[0].request.url_patterns[0]
        .extract_captures("/files/img/logo.png")
        .expect("wildcard captures");
    assert_eq!(captures.get("0").map(String::as_str), Some("img/logo.png"));

    let mut ctx = request("GET", "/files/img/logo.png");
    ctx.captures = captures;
    let resp = call_handler(&mocks[0], ctx).await.expect("handler");
    let json: serde_json::Value = serde_json::from_slice(&resp.body).expect("json");
    assert_eq!(json["splat"], "img/logo.png");

    let captures = mocks[1].request.url_patterns[0]
        .extract_captures("/a/x/b/y/z")
        .expect("multi wildcard captures");
    assert_eq!(captures.get("0").map(String::as_str), Some("x"));
    assert_eq!(captures.get("1").map(String::as_str), Some("y/z"));
}

#[tokio::test(flavor = "multi_thread")]
async fn graphql_operation_matches_any_operation() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_mock(
        dir.path(),
        "gql_operation.mjs",
        r"
graphql.operation(({ operationName, variables }) => {
    return HttpResponse.json({ data: { op: operationName, vars: variables } });
});
",
    );

    let host = ScriptHost::new();
    let mocks = host.load_file(&path, None).await.expect("load");
    assert_eq!(mocks.len(), 1);
    assert!(
        mocks[0].request.graphql_matcher.is_some(),
        "graphql.operation registers a matcher"
    );

    let mut ctx = request("POST", "/graphql");
    ctx.body = Some(r#"{"query":"query Anything { id }","variables":{"x":1}}"#.to_string());
    let resp = call_handler(&mocks[0], ctx).await.expect("handler");
    let json: serde_json::Value = serde_json::from_slice(&resp.body).expect("json");
    assert_eq!(json["data"]["op"], "Anything");
    assert_eq!(json["data"]["vars"]["x"], 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn binary_request_body_reaches_array_buffer() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_mock(
        dir.path(),
        "binary_body.mjs",
        r"
http.post('/upload', async ({ request }) => {
    const bytes = new Uint8Array(await request.arrayBuffer());
    return HttpResponse.json({ len: bytes.length, first: bytes[0], last: bytes[bytes.length - 1] });
});
",
    );

    let host = ScriptHost::new();
    let mocks = host.load_file(&path, None).await.expect("load");

    let mut ctx = request("POST", "/upload");
    ctx.body_bytes = Some(bytes::Bytes::from_static(&[0xff, 0x00, 0x88, 0xfe]));
    let resp = call_handler(&mocks[0], ctx).await.expect("handler");
    let json: serde_json::Value = serde_json::from_slice(&resp.body).expect("json");
    assert_eq!(json["len"], 4);
    assert_eq!(json["first"], 255);
    assert_eq!(json["last"], 254);
}

#[cfg(feature = "server")]
mod streaming_scripts {
    use ferrimock::services::serve::{ServeInput, start};
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;

    async fn serve_script(source: &str) -> (ferrimock::services::serve::ServeHandle, String) {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("mocks.mjs"), source).expect("write script");
        let handle = start(ServeInput {
            port: 0,
            mocks_dir: Some(dir.path().to_string_lossy().into_owned()),
            ..ServeInput::default()
        })
        .await
        .expect("server start");
        // The tempdir must outlive the server (scripts reload from disk).
        std::mem::forget(dir);
        let ws_url = handle.url.replace("http://", "ws://");
        (handle, ws_url)
    }

    async fn http_get_stream(url: &str) -> (u16, String) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let url = url::Url::parse(url).expect("url");
        let host = url.host_str().expect("host");
        let port = url.port().expect("port");
        let mut stream = tokio::net::TcpStream::connect((host, port))
            .await
            .expect("tcp connect");
        let request = format!(
            "GET {} HTTP/1.1\r\nHost: {host}:{port}\r\nAccept: text/event-stream\r\nConnection: close\r\n\r\n",
            url.path()
        );
        stream.write_all(request.as_bytes()).await.expect("write");
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).await.expect("read");
        let text = String::from_utf8_lossy(&raw);
        let status: u16 = text
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse().ok())
            .expect("status");
        let body = text
            .split("\r\n\r\n")
            .nth(1)
            .unwrap_or_default()
            .to_string();
        (status, body)
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn sse_resolver_sends_frames_and_closes() {
        let (handle, _) = serve_script(
            r"
sse('/api/stream', async ({ client }) => {
    client.send({ data: 'one' });
    await delay(20);
    client.send({ event: 'price', id: '7', data: { n: 1 } });
    client.send({ retry: 5000 });
    client.close();
});
",
        )
        .await;

        let started = std::time::Instant::now();
        let (status, body) = http_get_stream(&format!("{}/api/stream", handle.url)).await;
        assert_eq!(status, 200);
        assert!(started.elapsed() >= std::time::Duration::from_millis(20));

        // Handler-lane frames use MSW wire shape (no space after colon).
        assert!(body.contains("data:one\n\n"), "{body}");
        assert!(
            body.contains("id:7\nevent:price\ndata:{\"n\":1}\n\n"),
            "{body}"
        );
        assert!(body.contains("retry:5000\n\n"), "{body}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn sse_resolver_error_aborts_connection() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let (handle, _) = serve_script(
            r"
sse('/api/broken', async ({ client }) => {
    client.send({ data: 'before-error' });
    await delay(30);
    client.error();
});
",
        )
        .await;

        // The connection tears down mid-body: reading to end still works
        // at the TCP level (connection reset ends the read), but the body
        // must not terminate with a clean frame after 'before-error'.
        let url = url::Url::parse(&format!("{}/api/broken", handle.url)).expect("url");
        let mut stream = tokio::net::TcpStream::connect((
            url.host_str().expect("host"),
            url.port().expect("port"),
        ))
        .await
        .expect("tcp");
        let request = format!(
            "GET {} HTTP/1.1\r\nHost: h\r\nConnection: close\r\n\r\n",
            url.path()
        );
        stream.write_all(request.as_bytes()).await.expect("write");
        let mut raw = Vec::new();
        let _ = stream.read_to_end(&mut raw).await; // reset acceptable
        let text = String::from_utf8_lossy(&raw);
        assert!(text.contains("before-error"), "{text}");
        assert!(
            !text.contains("\r\n0\r\n\r\n"),
            "chunked stream must not terminate cleanly: {text}"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn ws_link_connection_listener_and_client_events() {
        let (_handle, ws_url) = serve_script(
            r"
const chat = ws.link('/ws/chat/:room');
chat.addEventListener('connection', ({ client, params }) => {
    client.send(JSON.stringify({ hello: params.room }));
    client.addEventListener('message', (event) => {
        if (event.data === 'bye') {
            client.close(4001, 'goodbye');
            return;
        }
        client.send('echo:' + event.data);
    });
});
",
        )
        .await;

        let (mut client, response) =
            tokio_tungstenite::connect_async(format!("{ws_url}/ws/chat/lobby"))
                .await
                .expect("connect");
        assert_eq!(response.status(), 101);

        let hello = match client.next().await.expect("frame").expect("ok") {
            Message::Text(text) => text.to_string(),
            other => panic!("expected text, got {other:?}"),
        };
        let hello: serde_json::Value = serde_json::from_str(&hello).expect("json");
        assert_eq!(hello["hello"], "lobby");

        client.send(Message::text("ping")).await.expect("send");
        let echoed = loop {
            match client.next().await.expect("frame").expect("ok") {
                Message::Text(text) => break text.to_string(),
                Message::Ping(_) | Message::Pong(_) => {}
                other => panic!("expected text, got {other:?}"),
            }
        };
        assert_eq!(echoed, "echo:ping");

        client.send(Message::text("bye")).await.expect("send");
        let close = loop {
            if let Message::Close(frame) = client.next().await.expect("frame").expect("ok") {
                break frame.expect("close frame");
            }
        };
        assert_eq!(u16::from(close.code), 4001);
        assert_eq!(close.reason.as_str(), "goodbye");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn ws_binary_frames_cross_both_directions() {
        let (_handle, ws_url) = serve_script(
            r"
const bin = ws.link('/ws/bin');
bin.addEventListener('connection', ({ client }) => {
    client.addEventListener('message', (event) => {
        if (typeof event.data === 'string') {
            client.send(new Uint8Array([9, 8, 7]));
        } else {
            const bytes = new Uint8Array(event.data.buffer ?? event.data);
            client.send('len:' + bytes.length);
        }
    });
});
",
        )
        .await;

        let (mut client, _) = tokio_tungstenite::connect_async(format!("{ws_url}/ws/bin"))
            .await
            .expect("connect");

        client.send(Message::text("gimme")).await.expect("send");
        let binary = loop {
            match client.next().await.expect("frame").expect("ok") {
                Message::Binary(bytes) => break bytes,
                Message::Ping(_) | Message::Pong(_) => {}
                other => panic!("expected binary, got {other:?}"),
            }
        };
        assert_eq!(&binary[..], &[9, 8, 7]);

        client
            .send(Message::Binary(vec![1u8, 2, 3, 4].into()))
            .await
            .expect("send");
        let reply = loop {
            match client.next().await.expect("frame").expect("ok") {
                Message::Text(text) => break text.to_string(),
                Message::Ping(_) | Message::Pong(_) => {}
                other => panic!("expected text, got {other:?}"),
            }
        };
        assert_eq!(reply, "len:4");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn ws_link_accepts_regexp_urls() {
        let (_handle, ws_url) = serve_script(
            r"
const live = ws.link(/wss?:\/\/[^/]+\/live\/\d+/);
live.addEventListener('connection', ({ client }) => {
    client.send('regex-hit');
});
",
        )
        .await;

        let (mut client, response) = tokio_tungstenite::connect_async(format!("{ws_url}/live/42"))
            .await
            .expect("connect");
        assert_eq!(response.status(), 101);
        let first = loop {
            match client.next().await.expect("frame").expect("ok") {
                Message::Text(text) => break text.to_string(),
                Message::Ping(_) | Message::Pong(_) => {}
                other => panic!("expected text, got {other:?}"),
            }
        };
        assert_eq!(first, "regex-hit");

        // Non-matching path: no ws mock -> plain 404, handshake fails.
        assert!(
            tokio_tungstenite::connect_async(format!("{ws_url}/other"))
                .await
                .is_err()
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn ws_close_events_carry_code_and_reason() {
        let (handle, ws_url) = serve_script(
            r"
let lastClose = null;
http.get('/last-close', () => HttpResponse.json(lastClose));
const chat = ws.link('/ws/chat');
chat.addEventListener('connection', ({ client }) => {
    client.addEventListener('close', (event) => {
        lastClose = { type: event.type, code: event.code, reason: event.reason };
    });
});
",
        )
        .await;

        let (mut client, _) = tokio_tungstenite::connect_async(format!("{ws_url}/ws/chat"))
            .await
            .expect("connect");
        client
            .send(Message::Close(Some(
                tokio_tungstenite::tungstenite::protocol::CloseFrame {
                    code: 4005.into(),
                    reason: "later".into(),
                },
            )))
            .await
            .expect("send close");

        // The close listener runs as a VM job after the frame arrives.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        let recorded = loop {
            let (status, body) = http_get_stream(&format!("{}/last-close", handle.url)).await;
            assert_eq!(status, 200);
            if body.contains("4005") {
                break body;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "close event never recorded: {body}"
            );
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        };
        // The raw body still carries chunked framing; extract the object.
        let json_start = recorded.find('{').expect("json body");
        let json_end = recorded.rfind('}').expect("json end");
        let json = recorded
            .get(json_start..=json_end)
            .expect("json byte range");
        let parsed: serde_json::Value = serde_json::from_str(json).expect("json");
        assert_eq!(parsed["type"], "close");
        assert_eq!(parsed["code"], 4005);
        assert_eq!(parsed["reason"], "later");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn ws_connection_info_exposes_offered_protocols() {
        let (_handle, ws_url) = serve_script(
            r"
const proto = ws.link('/ws/proto');
proto.addEventListener('connection', ({ client, info }) => {
    client.send(JSON.stringify(info.protocols));
});
",
        )
        .await;

        let request =
            tokio_tungstenite::tungstenite::client::IntoClientRequest::into_client_request(
                format!("{ws_url}/ws/proto"),
            )
            .map(|mut req| {
                req.headers_mut().insert(
                    "sec-websocket-protocol",
                    "chat.v2, chat.v1".parse().expect("header"),
                );
                req
            })
            .expect("request");
        let (mut client, response) = tokio_tungstenite::connect_async(request)
            .await
            .expect("connect");
        // Handler lane confirms the first offered subprotocol.
        assert_eq!(
            response
                .headers()
                .get("sec-websocket-protocol")
                .and_then(|v| v.to_str().ok()),
            Some("chat.v2")
        );

        let first = loop {
            match client.next().await.expect("frame").expect("ok") {
                Message::Text(text) => break text.to_string(),
                Message::Ping(_) | Message::Pong(_) => {}
                other => panic!("expected text, got {other:?}"),
            }
        };
        let protocols: Vec<String> = serde_json::from_str(&first).expect("json");
        assert_eq!(protocols, vec!["chat.v2", "chat.v1"]);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn sse_server_connect_forwards_upstream_frames() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        // Real upstream: declarative SSE playback.
        let upstream_dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(
            upstream_dir.path().join("upstream.yaml"),
            r#"
mocks:
  - id: real-sse
    match: { url: "/real" }
    response:
      sse:
        events:
          - { data: from-upstream }
          - { event: secret, data: hidden }
          - { data: tail }
"#,
        )
        .expect("write yaml");
        let upstream = start(ServeInput {
            port: 0,
            mocks_dir: Some(upstream_dir.path().to_string_lossy().into_owned()),
            ..ServeInput::default()
        })
        .await
        .expect("upstream start");

        // The sse handler's absolute URL doubles as the passthrough
        // target; the mock matches via its Host matcher.
        let (handle, _) = serve_script(&format!(
            r"
sse('{}/real', async ({{ client, server }}) => {{
    client.send({{ data: 'local-first' }});
    const source = server.connect();
    source.addEventListener('secret', (event) => {{
        event.preventDefault();
        client.send({{ data: 'redacted' }});
    }});
    source.addEventListener('error', () => {{
        client.close();
    }});
}});
",
            upstream.url
        ))
        .await;

        // Raw GET with the upstream's Host header (the absolute predicate
        // splits into Host matcher + path).
        let upstream_url = url::Url::parse(&upstream.url).expect("url");
        let upstream_host = format!(
            "{}:{}",
            upstream_url.host_str().expect("h"),
            upstream_url.port().expect("p")
        );
        let mock_url = url::Url::parse(&handle.url).expect("url");
        let mut stream = tokio::net::TcpStream::connect((
            mock_url.host_str().expect("h"),
            mock_url.port().expect("p"),
        ))
        .await
        .expect("tcp");
        let request = format!(
            "GET /real HTTP/1.1\r\nHost: {upstream_host}\r\nAccept: text/event-stream\r\nConnection: close\r\n\r\n"
        );
        stream.write_all(request.as_bytes()).await.expect("write");
        let mut raw = Vec::new();
        let read = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            stream.read_to_end(&mut raw),
        )
        .await;
        assert!(read.is_ok(), "sse passthrough stream never ended");
        let text = String::from_utf8_lossy(&raw);

        assert!(text.contains("data:local-first"), "{text}");
        // Unprevented upstream frames forward verbatim.
        assert!(text.contains("data:from-upstream"), "{text}");
        assert!(text.contains("data:tail"), "{text}");
        // The prevented frame was replaced by the listener's rewrite.
        assert!(text.contains("data:redacted"), "{text}");
        assert!(!text.contains("hidden"), "{text}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn ws_server_connect_forwards_upstream_traffic() {
        // Upstream: declarative echo server.
        let upstream_dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(
            upstream_dir.path().join("upstream.yaml"),
            r"
mocks:
  - id: real
    match: { url: '/real' }
    response:
      ws:
        echo: true
        on_connect: [{ send: upstream-hello }]
",
        )
        .expect("write yaml");
        let upstream = start(ServeInput {
            port: 0,
            mocks_dir: Some(upstream_dir.path().to_string_lossy().into_owned()),
            ..ServeInput::default()
        })
        .await
        .expect("upstream start");
        let upstream_ws = upstream.url.replace("http://", "ws://");

        let (_handle, ws_url) = serve_script(&format!(
            r"
const proxy = ws.link('{upstream_ws}/real');
proxy.addEventListener('connection', ({{ client, server }}) => {{
    server.connect();
    client.addEventListener('message', (event) => {{
        if (event.data === 'local') {{
            event.preventDefault();
            client.send('answered-locally');
        }}
    }});
    server.addEventListener('message', (event) => {{
        if (event.data === 'upstream-hello') {{
            event.preventDefault();
            client.send('rewrote-hello');
        }}
    }});
}});
",
        ))
        .await;

        let url = url::Url::parse(&upstream.url).expect("url");
        let host = format!("{}:{}", url.host_str().expect("h"), url.port().expect("p"));
        let request =
            tokio_tungstenite::tungstenite::client::IntoClientRequest::into_client_request(
                format!("{ws_url}/real"),
            )
            .map(|mut req| {
                req.headers_mut()
                    .insert("host", host.parse().expect("host header"));
                req
            })
            .expect("request");

        let (mut client, _) = tokio_tungstenite::connect_async(request)
            .await
            .expect("connect");

        // Upstream's greeting was intercepted and rewritten by the server
        // message listener (preventDefault suppressed forwarding).
        let first = loop {
            match client.next().await.expect("frame").expect("ok") {
                Message::Text(text) => break text.to_string(),
                Message::Ping(_) | Message::Pong(_) => {}
                other => panic!("expected text, got {other:?}"),
            }
        };
        assert_eq!(first, "rewrote-hello");

        // preventDefault on the client side answers locally (not forwarded).
        client.send(Message::text("local")).await.expect("send");
        let second = loop {
            match client.next().await.expect("frame").expect("ok") {
                Message::Text(text) => break text.to_string(),
                Message::Ping(_) | Message::Pong(_) => {}
                other => panic!("expected text, got {other:?}"),
            }
        };
        assert_eq!(second, "answered-locally");

        // Unprevented client frames forward upstream; the echo comes back.
        client.send(Message::text("roundtrip")).await.expect("send");
        let third = loop {
            match client.next().await.expect("frame").expect("ok") {
                Message::Text(text) => break text.to_string(),
                Message::Ping(_) | Message::Pong(_) => {}
                other => panic!("expected text, got {other:?}"),
            }
        };
        assert_eq!(third, "roundtrip");
    }
}

/// A generator that returns a number has to reach a script as a number.
///
/// `serde_json/arbitrary_precision` is force-enabled workspace-wide by
/// rolldown, and under it `Value::Number`'s `Serialize` emits a private
/// one-key map — so `fake.price()` used to arrive as an object. The
/// bindings walk JSON into native values instead of serialising it; this
/// pins that.
#[tokio::test(flavor = "multi_thread")]
async fn fake_generators_returning_numbers_arrive_as_numbers() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_mock(
        dir.path(),
        "numbers.mjs",
        r"
http.get('/numbers', () => {
    const price = fake.price({ min: 1, max: 100 });
    return HttpResponse.json({
        priceType: typeof price,
        // A tagged map would not compare, so this pins a real number.
        arithmetic: price + 1 > price,
        inRange: price >= 1 && price <= 100,
        // `fake_amount` is a formatted string, not a number — kept here so
        // the test says which generators are which.
        amountType: typeof fake.amount(),
        uuidType: typeof fake.uuid(),
    });
});
",
    );

    let host = ScriptHost::new();
    let mocks = host.load_file(&path, None).await.expect("load");
    let resp = call_handler(&mocks[0], request("GET", "/numbers"))
        .await
        .expect("handler");
    let body: serde_json::Value = serde_json::from_slice(&resp.body).expect("json body");

    assert_eq!(body["priceType"], "number", "unexpected: {body}");
    assert_eq!(body["arithmetic"], true, "a number has to do arithmetic");
    assert_eq!(body["inRange"], true, "unexpected: {body}");
    assert_eq!(body["amountType"], "string");
    assert_eq!(body["uuidType"], "string");
}

/// The same call as on Node, with a schema as a library that implements
/// Standard Schema gives it.
#[tokio::test(flavor = "multi_thread")]
async fn a_script_defines_the_records_it_answers_with() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_mock(
        dir.path(),
        "library.mjs",
        r#"
import { http, HttpResponse } from 'ferrimock/http';
import { delay } from 'ferrimock/utils/delay';
import { world } from 'ferrimock';

const Author = {
  "~standard": {
    vendor: "example",
    jsonSchema: {
      output: () => ({
        type: "object",
        required: ["id", "email"],
        properties: { id: { type: "string" }, email: { type: "string", format: "email" } },
      }),
    },
  },
};
const db = world.define({
  types: { Author, Book: { id: "integer", title: "string", writer: "string" } },
  counts: { Book: 9 },
  relations: { "Book.writer": "Author" },
});

http.get('/books', async () => {
  await delay(1);
  const page = db.Book.list({ limit: 1 });
  const [book] = page.records;
  const made = db.Book.create({ title: "Notes" });
  return HttpResponse.json({
    total: page.total,
    writer: db.Author.get(book.writer).email,
    title: db.Book.get(made.id).title,
  });
});
"#,
    );
    let host = ScriptHost::new();
    let mocks = host.load_file(&path, None).await.expect("load");
    let response = call_handler(&mocks[0], request("GET", "/books"))
        .await
        .expect("handler");
    let body: serde_json::Value = serde_json::from_slice(&response.body).expect("json");
    assert_eq!(body["total"], 9);
    assert_eq!(body["title"], "Notes");
    assert!(body["writer"].as_str().unwrap().contains('@'), "{body}");
}

#[cfg(feature = "spec")]
mod worlds {
    use super::write_mock;
    use ferrijs::{RunOptions, Runtime};
    use ferrimock::engine::{MockAction, MockMatcher, MockRegistry};
    use ferrimock::scripting::{
        FerrimockExtension, bind_world, clear_registered_mocks, drain_registered_mocks,
        machine_object, world_object,
    };

    use http::{HeaderMap, Method};
    use serde_json::{Value, json};
    use std::sync::Arc;

    async fn body(matcher: &MockMatcher, method: Method, path: &str) -> Value {
        let headers = HeaderMap::new();
        let Some(MockAction::FullMock(response)) = matcher
            .try_match_parts(&method, path, None, &headers, None)
            .await
        else {
            panic!("{path} was not answered");
        };
        serde_json::from_slice(response.body())
            .unwrap_or_else(|e| panic!("{path}: {e}: {:?}", response.body()))
    }

    /// Two registries of one process, as two tests or two servers have them.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_key_may_be_the_number_that_it_is() {
        let dir = tempfile::tempdir().expect("tempdir");
        write_mock(
            dir.path(),
            "orders.mjs",
            "
world.define({ types: { Order: { id: 'integer', total: 'integer' } }, counts: { Order: 2 } });
http.get('/orders', () => {
  world.create('Order', { id: 900, total: 1 });
  world.update('Order', 900, { total: 2 });
  const changed = world.get('Order', 900).total;
  world.replace('Order', 900, { total: 3 });
  const replaced = world.get('Order', '900').total;
  world.delete('Order', 900);
  machine.define('order', { states: { open: { pay: 'paid' }, paid: {} } });
  const states = [machine.can('order', 'pay', 900), machine.fire('order', 'pay', 900).to, machine.state('order', '900')];
  machine.set('order', 7, 'paid');
  return HttpResponse.json([changed, replaced, world.get('Order', 900) ?? null, ...states, machine.state('order', 7)]);
});
",
        );
        let registry = MockRegistry::isolated();
        registry
            .load_from_directory(dir.path())
            .await
            .expect("load");
        let matcher = MockMatcher::new(registry);
        assert_eq!(
            body(&matcher, Method::GET, "/orders").await,
            serde_json::json!([2, 3, null, true, "paid", "paid", "paid"])
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_script_works_on_the_records_of_its_registry() {
        let dir = tempfile::tempdir().expect("tempdir");
        write_mock(
            dir.path(),
            "notes.mjs",
            "
world.define({ types: { Note: { id: 'string', text: 'string' } }, counts: { Note: 3 } });
http.post('/notes', () => HttpResponse.json(world.create('Note', { text: 'mine' })));
http.get('/notes', () => HttpResponse.json(world.count('Note')));
",
        );
        write_mock(
            dir.path(),
            "seen.yaml",
            "mocks: [{ id: seen, match: GET /seen, response: { template: '{{ entity_count(type=\"Note\") }}' } }]",
        );
        let mut matchers = Vec::new();
        for _ in 0..2 {
            let registry = MockRegistry::isolated();
            registry
                .load_from_directory(dir.path())
                .await
                .expect("load");
            matchers.push(MockMatcher::new(registry));
        }
        let (one, other) = (&matchers[0], &matchers[1]);
        assert_eq!(body(one, Method::POST, "/notes").await["text"], "mine");
        assert_eq!(body(one, Method::GET, "/notes").await, 4);
        assert_eq!(body(one, Method::GET, "/seen").await, 4, "templates agree");
        assert_eq!(body(other, Method::GET, "/notes").await, 3);
        assert_eq!(body(other, Method::GET, "/seen").await, 3);
        assert_eq!(
            ferrimock::core::global_world().count("Note"),
            0,
            "the world of the process is left alone"
        );
    }

    /// A test runner has one realm, and a registry for each browser context.
    #[tokio::test(flavor = "multi_thread")]
    async fn one_realm_can_serve_several_worlds() {
        let rt = Runtime::builder()
            .extension(FerrimockExtension)
            .build()
            .await
            .expect("runtime");
        let vm = rt.handle();
        let registries = [MockRegistry::isolated(), MockRegistry::isolated()];
        let held = registries.clone();
        let run = rt
            .run(
                RunOptions::default(),
                Box::new(move |ctx| {
                    Box::pin(async move {
                        let done = (|| -> ferrijs::js::Result<String> {
                            let realm = Arc::new(ferrimock::core::World::new());
                            bind_world(&ctx, realm);
                            for (name, registry) in ["alice", "bob"].into_iter().zip(&held) {
                                let context = ferrijs::js::Object::new(ctx.clone())?;
                                context
                                    .set("world", world_object(&ctx, Arc::clone(registry.world()))?)?;
                                ctx.globals().set(name, context)?;
                            }
                            ctx.eval::<(), _>(
                                "
const types = { Cart: { id: 'string', of: 'string' } };
for (const context of [alice, bob]) context.world.define({ types, counts: { Cart: 1 } });
world.define({ types, counts: { Cart: 5 } });
http.get('/cart', () => HttpResponse.json(alice.world.count('Cart')));
",
                            )?;
                            drain_registered_mocks(&ctx, vm.clone(), &held[0]).expect("drain");
                            ctx.eval::<(), _>(
                                "http.get('/cart', () => HttpResponse.json(bob.world.count('Cart')));",
                            )?;
                            drain_registered_mocks(&ctx, vm.clone(), &held[1]).expect("drain");
                            ctx.eval(
                                "alice.world.create('Cart', { of: 'alice' });
JSON.stringify([world.count('Cart'), alice.world.count('Cart'), bob.world.count('Cart')])",
                            )
                        })();
                        done.map_err(|e| ferrijs::ScriptError::internal(e.to_string()))
                    })
                }),
            )
            .await;
        let counts: Value = serde_json::from_str(&run.result.expect("script")).expect("json");
        assert_eq!(counts, json!([5, 2, 1]));

        let [alice, bob] = registries.map(MockMatcher::new);
        assert_eq!(body(&alice, Method::GET, "/cart").await, 2);
        assert_eq!(body(&bob, Method::GET, "/cart").await, 1);
    }

    /// Filling a second registry must not change what `world` means.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_realm_keeps_the_world_of_its_first_registry() {
        let rt = Runtime::builder()
            .extension(FerrimockExtension)
            .build()
            .await
            .expect("runtime");
        let vm = rt.handle();
        let registries = [MockRegistry::isolated(), MockRegistry::isolated()];
        let held = registries.clone();
        let run = rt
            .run(
                RunOptions::default(),
                Box::new(move |ctx| {
                    Box::pin(async move {
                        for registry in &held {
                            drain_registered_mocks(&ctx, vm.clone(), registry)
                                .map_err(|e| ferrijs::ScriptError::internal(e.to_string()))?;
                        }
                        ctx.eval::<(), _>("world.define({ types: { Tab: { id: 'string' } } });")
                            .map_err(|e| ferrijs::ScriptError::internal(e.to_string()))
                    })
                }),
            )
            .await;
        run.result.expect("script");
        assert_eq!(registries[0].world().entities(), ["Tab"]);
        assert!(registries[1].world().is_empty());
    }

    /// A realm that is used again must not keep the records of the last test,
    /// unless somebody chose them.
    #[tokio::test(flavor = "multi_thread")]
    async fn clearing_lets_the_next_registry_bring_its_world() {
        let rt = Runtime::builder()
            .extension(FerrimockExtension)
            .build()
            .await
            .expect("runtime");
        let vm = rt.handle();
        let registries = [(); 3].map(|()| MockRegistry::isolated());
        let held = registries.clone();
        let run = rt
            .run(
                RunOptions::default(),
                Box::new(move |ctx| {
                    Box::pin(async move {
                        let define = |name: &str| {
                            ctx.eval::<(), _>(format!(
                                "world.define({{ types: {{ {name}: {{ id: 'string' }} }} }});"
                            ))
                            .expect("define");
                        };
                        let fill = |registry| {
                            drain_registered_mocks(&ctx, vm.clone(), registry).expect("drain");
                        };
                        fill(&held[0]);
                        define("First");
                        clear_registered_mocks(&ctx).expect("clear");
                        fill(&held[1]);
                        define("Second");
                        bind_world(&ctx, Arc::clone(held[2].world()));
                        clear_registered_mocks(&ctx).expect("clear");
                        fill(&held[0]);
                        define("Chosen");
                        Ok::<(), ferrijs::ScriptError>(())
                    })
                }),
            )
            .await;
        run.result.expect("script");
        let known = registries.map(|registry| registry.world().entities());
        assert_eq!(known[0], ["First"]);
        assert_eq!(known[1], ["Second"]);
        assert_eq!(known[2], ["Chosen"]);
    }

    /// Two contexts with a machine of the same name, each with a guard of its own.
    #[tokio::test(flavor = "multi_thread")]
    async fn one_realm_can_drive_the_machines_of_several_registries() {
        let registries = [MockRegistry::isolated(), MockRegistry::isolated()];
        for registry in &registries {
            registry
                .load_yaml_str(
                    "
machines:
  door:
    states:
      - { name: shut, on: { open: { target: wide, guard: may } } }
      - { name: wide }
",
                )
                .await
                .expect("load");
        }
        let rt = Runtime::builder()
            .extension(FerrimockExtension)
            .build()
            .await
            .expect("runtime");
        let held = registries.clone();
        let run = rt
            .run(
                RunOptions::default(),
                Box::new(move |ctx| {
                    Box::pin(async move {
                        let done = (|| -> ferrijs::js::Result<String> {
                            for (name, registry) in ["alice", "bob"].into_iter().zip(&held) {
                                let machines = Arc::clone(registry.machines());
                                ctx.globals().set(name, machine_object(&ctx, machines)?)?;
                            }
                            ctx.eval(
                                "
alice.guard('door', 'may', () => true);
bob.guard('door', 'may', () => false);
const fired = [alice, bob].map((machine) => machine.fire('door', 'open').ok);
JSON.stringify([fired, alice.state('door'), bob.state('door')])",
                            )
                        })();
                        done.map_err(|e| ferrijs::ScriptError::internal(e.to_string()))
                    })
                }),
            )
            .await;
        let seen: Value = serde_json::from_str(&run.result.expect("script")).expect("json");
        assert_eq!(seen, json!([[true, false], "wide", "shut"]));
        let states = registries.map(|registry| registry.machines().state_of("door", ""));
        assert_eq!(states[0].as_deref(), Some("wide"));
        assert_eq!(states[1].as_deref(), Some("shut"));
    }
}

/// Handlers that a script passes to its host, as MSW code does.
mod handlers {
    use ferrijs::{RunOptions, Runtime};
    use ferrimock::engine::{MockAction, MockMatcher, MockRegistry};
    use ferrimock::scripting::{
        FerrimockExtension, TakenMock, clear_registered_mocks, drain_registered_mocks,
        take_handlers,
    };
    use ferrimock::streaming::{WsDialFn, WsUpstreamCmd, WsUpstreamEvent};
    use ferrimock::types::{
        MockDefinition, MockRequest, RequestContext, StreamingResponse, WsConnection, WsFrame,
        WsInbound, WsOutbound,
    };
    use http::{HeaderMap, Method};
    use std::sync::Arc;
    use tokio::sync::mpsc;

    async fn realm() -> Runtime {
        Runtime::builder()
            .extension(FerrimockExtension)
            .build()
            .await
            .expect("runtime")
    }

    /// Evaluate `script`, which gives an array of handlers, and take them.
    async fn taken(rt: &Runtime, script: &'static str) -> Result<Vec<MockDefinition>, String> {
        let taken = take(rt, script).await?;
        Ok(taken.into_iter().map(|taken| taken.mock).collect())
    }

    async fn take(rt: &Runtime, script: &'static str) -> Result<Vec<TakenMock>, String> {
        let vm = rt.handle();
        let run = rt.run(
            RunOptions::default(),
            Box::new(move |ctx| {
                Box::pin(async move {
                    let handlers: ferrijs::js::Array<'_> = ctx
                        .eval(script)
                        .map_err(|e| ferrijs::ScriptError::internal(e.to_string()))?;
                    let handlers: Vec<ferrijs::js::Value<'_>> =
                        handlers.iter().collect::<Result<_, _>>().expect("array");
                    Ok(take_handlers(&ctx, vm, &handlers).map_err(|e| e.to_string()))
                })
            }),
        );
        run.await.result.expect("script")
    }

    async fn pending(rt: &Runtime, registry: &MockRegistry) -> usize {
        let (vm, registry) = (rt.handle(), registry.clone());
        let run = rt.run(
            RunOptions::default(),
            Box::new(move |ctx| {
                Box::pin(
                    async move { Ok(drain_registered_mocks(&ctx, vm, &registry).expect("drain")) },
                )
            }),
        );
        run.await.result.expect("drain")
    }

    async fn text(matcher: &MockMatcher, path: &str) -> Option<String> {
        let headers = HeaderMap::new();
        let matched = matcher
            .try_match_parts(&Method::GET, path, None, &headers, None)
            .await;
        match matched {
            Some(MockAction::FullMock(response)) => {
                Some(String::from_utf8_lossy(response.body()).into_owned())
            }
            _ => None,
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn only_those_that_were_taken_answer() {
        let rt = realm().await;
        let mocks = taken(
            &rt,
            "
globalThis.used = http.get('/used', () => HttpResponse.text('used'));
http.get('/defined', () => HttpResponse.text('defined'));
[used]",
        )
        .await
        .expect("taken");
        let registry = MockRegistry::isolated();
        for mock in mocks {
            registry.add_mock(mock);
        }
        let matcher = MockMatcher::new(registry);
        assert_eq!(text(&matcher, "/used").await.as_deref(), Some("used"));
        assert_eq!(text(&matcher, "/defined").await, None);

        // What was only defined is there for a host that takes all, as for a mock file.
        let all = MockRegistry::isolated();
        assert_eq!(pending(&rt, &all).await, 1);
        assert_eq!(
            text(&MockMatcher::new(all), "/defined").await.as_deref(),
            Some("defined")
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn urls_match_as_in_msw() {
        let rt = realm().await;
        let taken = take(
            &rt,
            "[
  http.get('/users', () => HttpResponse.text('relative')),
  http.get(/api\\.test\\/v\\d+\\//, () => HttpResponse.text('expression')),
]",
        )
        .await
        .expect("taken");
        assert_eq!([taken[0].is_relative, taken[1].is_relative], [true, false]);
        let registry = MockRegistry::isolated();
        for taken in taken {
            registry.add_mock(taken.mock);
        }
        let matcher = MockMatcher::new(registry);
        let ask = async |url: &str| {
            let headers = HeaderMap::new();
            let request = MockRequest::from_url(&Method::GET, url, &headers, None);
            match matcher.try_match_request(&request).await {
                Some(MockAction::FullMock(response)) => {
                    String::from_utf8_lossy(response.body()).into_owned()
                }
                _ => "none".to_owned(),
            }
        };
        assert_eq!(ask("http://localhost:5173/users").await, "relative");
        assert_eq!(ask("https://api.test/v2/users").await, "expression");
        assert_eq!(ask("https://api.other/v2/users").await, "none");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_handler_is_told_the_url_that_was_asked_for() {
        let rt = realm().await;
        let mocks = taken(
            &rt,
            "[http.get('/search', ({ request }) => HttpResponse.text(
  `${request.url} ${new URL(request.url).searchParams.getAll('tag')}`))]",
        )
        .await
        .expect("taken");
        let registry = MockRegistry::isolated();
        registry.add_mock(mocks[0].clone());
        let matcher = MockMatcher::new(registry);
        let headers = HeaderMap::new();
        let url = "https://acme.test:8443/search?tag=b&q=x&tag=a";
        let request = MockRequest::from_url(&Method::GET, url, &headers, None);
        let Some(MockAction::FullMock(response)) = matcher.try_match_request(&request).await else {
            panic!("not answered");
        };
        assert_eq!(
            String::from_utf8_lossy(response.body()),
            format!("{url} b,a")
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_handler_can_be_taken_in_one_test_after_another() {
        let rt = realm().await;
        taken(
            &rt,
            "globalThis.shared = [http.get('/shared', () => HttpResponse.text('yes'))]; shared",
        )
        .await
        .expect("first");
        rt.run(
            RunOptions::default(),
            Box::new(|ctx| {
                Box::pin(async move {
                    clear_registered_mocks(&ctx).expect("clear");
                    Ok(())
                })
            }),
        )
        .await
        .result
        .expect("clear");
        let registry = MockRegistry::isolated();
        for mock in taken(&rt, "shared").await.expect("second") {
            registry.add_mock(mock);
        }
        assert_eq!(
            text(&MockMatcher::new(registry), "/shared")
                .await
                .as_deref(),
            Some("yes")
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_handler_says_what_it_is_for_and_other_values_are_refused() {
        let rt = realm().await;
        let mocks = taken(
            &rt,
            "
const link = graphql.link('https://api.test/graphql');
const headers = [
  http.get('/users/:id', () => {}, undefined), http.all('*', () => {}, null), link.query('Cart', () => {}),
  graphql.operation(() => {}, undefined), ws.link('wss://chat.test').addEventListener('connection', () => {}),
].map(handler => handler.info.header);
if (headers.join('|') !== 'GET /users/:id|/.+/ *|query Cart (origin: https://api.test/graphql)|all (origin: *)|wss://chat.test')
  throw new Error(headers.join('|'));
[]",
        )
        .await;
        assert_eq!(mocks.expect("headers").len(), 0);
        let refused = taken(&rt, "[() => {}]").await.expect_err("a function");
        assert!(refused.contains("handler 0 is not one"), "{refused}");
    }

    #[test]
    fn a_later_use_comes_before_an_earlier_one_and_all_before_the_first() {
        let mock = |id: &str| {
            let mut mock = ferrimock::handler::http::get("/same", |_: RequestContext| async {
                Ok(ferrimock::types::DynamicResponse::default())
            });
            mock.id = id.into();
            mock
        };
        let registry = MockRegistry::isolated();
        registry.add_mock(mock("initial"));
        registry.add_runtime_mocks(vec![mock("one-a"), mock("one-b")]);
        registry.add_runtime_mocks(vec![mock("two-a"), mock("two-b")]);
        let order = |registry: &MockRegistry| -> Vec<String> {
            registry
                .get_all_mocks_in_registration_order()
                .iter()
                .map(|mock| mock.id.to_string())
                .collect()
        };
        assert_eq!(
            order(&registry),
            ["two-a", "two-b", "one-a", "one-b", "initial"]
        );
        assert_eq!(registry.reset_runtime_mocks().len(), 4);
        assert_eq!(order(&registry), ["initial"]);
    }

    struct Socket {
        to_mock: mpsc::UnboundedSender<WsInbound>,
        from_mock: mpsc::UnboundedReceiver<WsOutbound>,
    }

    impl Socket {
        fn open(mock: &MockDefinition, dial: Option<WsDialFn>) -> Self {
            let Some(StreamingResponse::WsHandler(handler)) = &mock.streaming else {
                panic!("not a websocket mock");
            };
            let (outbound, from_mock) = mpsc::unbounded_channel();
            let (to_mock, inbound) = mpsc::unbounded_channel();
            let request =
                RequestContext::from_request("GET", "/room", None, &HeaderMap::new(), None);
            tokio::spawn(handler(WsConnection {
                request,
                outbound,
                inbound,
                dial,
                ready: None,
            }));
            Self { to_mock, from_mock }
        }

        async fn text(&mut self) -> String {
            let next =
                tokio::time::timeout(std::time::Duration::from_secs(5), self.from_mock.recv());
            match next.await.expect("in time") {
                Some(WsOutbound::Frame(WsFrame::Text(text))) => text,
                other => panic!("{other:?}"),
            }
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_link_has_its_clients_and_only_the_listeners_that_were_taken() {
        let rt = realm().await;
        let first = taken(
            &rt,
            "
globalThis.room = ws.link('wss://chat.test/room');
[
  room.addEventListener('connection', ({ client }) => client.send(`one of ${room.clients.size}`)),
  room.addEventListener('connection', ({ client }) => room.broadcastExcept(client, 'somebody came')),
]",
        )
        .await
        .expect("first");
        assert_eq!(first.len(), 1, "every listener hears of a connection");
        let mut ada = Socket::open(&first[0], None);
        assert_eq!(ada.text().await, "one of 1");
        let mut sam = Socket::open(&first[0], None);
        assert_eq!(sam.text().await, "one of 2");
        assert_eq!(ada.text().await, "somebody came");

        // The next test, with the same link.
        let second = taken(
            &rt,
            "[room.addEventListener('connection', ({ client }) => client.send('second'))]",
        )
        .await
        .expect("second");
        assert_eq!(Socket::open(&second[0], None).text().await, "second");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_blob_is_sent_as_its_bytes() {
        let rt = realm().await;
        let mocks = taken(
            &rt,
            "[ws.link('wss://chat.test/room').addEventListener('connection', ({ client }) => client.send(new Blob(['hi'])))]",
        )
        .await
        .expect("taken");
        let mut socket = Socket::open(&mocks[0], None);
        match socket.from_mock.recv().await {
            Some(WsOutbound::Frame(WsFrame::Binary(bytes))) => assert_eq!(&bytes[..], b"hi"),
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_host_connects_to_the_real_server() {
        let rt = realm().await;
        let mocks = taken(
            &rt,
            "[ws.link('wss://chat.test/room').addEventListener('connection', ({ server }) => {
  server.connect();
  server.addEventListener('message', event => { if (event.data === 'hidden') event.preventDefault(); });
})]",
        )
        .await
        .expect("taken");
        let dial: WsDialFn = Arc::new(|_, events| {
            Box::pin(async move {
                let (commands, mut asked) = mpsc::unbounded_channel();
                let _ = events.send(WsUpstreamEvent::Open);
                tokio::spawn(async move {
                    while let Some(WsUpstreamCmd::Send(WsFrame::Text(text))) = asked.recv().await {
                        for answer in ["hidden".to_owned(), format!("echo {text}")] {
                            let _ = events.send(WsUpstreamEvent::Frame(WsFrame::Text(answer)));
                        }
                    }
                });
                Some(commands)
            })
        });
        let mut socket = Socket::open(&mocks[0], Some(dial));
        // Until the listener has connected, frames go nowhere, as in MSW.
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        socket
            .to_mock
            .send(WsInbound::Frame(WsFrame::Text("hello".into())))
            .expect("open");
        assert_eq!(socket.text().await, "echo hello");
    }
}

/// A client reads what a script has written so far, and not when it is done.
#[cfg(feature = "server")]
#[tokio::test(flavor = "multi_thread")]
async fn a_streamed_body_is_sent_as_it_is_written() {
    use std::time::{Duration, Instant};

    use futures_util::StreamExt as _;

    let dir = tempfile::tempdir().unwrap();
    let path = write_mock(
        dir.path(),
        "stream.mjs",
        r"
let stopped = 0;
const ticks = (count, end) => {
    let at = 0;
    return new ReadableStream({
        async pull(controller) {
            if (at === count) return end(controller);
            if (at > 0) await delay(150);
            controller.enqueue(at % 2 ? `tick ${at};` : new TextEncoder().encode(`tick ${at};`));
            at += 1;
        },
        cancel() { stopped += 1; },
    });
};
http.get('/ticks', () => new HttpResponse(ticks(4, (c) => c.close()), { status: 201 }));
http.get('/broken', () => new HttpResponse(ticks(2, (c) => c.error(new Error('no more')))));
http.get('/endless', () => new HttpResponse(ticks(-1, () => {})));
http.get('/stopped', () => HttpResponse.json({ stopped }));
",
    );
    // Less than any of these streams takes: the budget is for the handler.
    let config = ferrimock::scripting::ScriptEngineConfig {
        handler_timeout: Duration::from_millis(250),
        ..Default::default()
    };
    let host = ScriptHost::new();
    host.set_config(config);
    let registry = ferrimock::engine::MockRegistry::isolated();
    for mock in host.load_file(&path, None).await.unwrap() {
        registry.add_mock(mock);
    }
    let matcher = ferrimock::engine::MockMatcher::new(registry);
    let get = |path: &str| {
        let request = http::Request::get(path);
        let request = request.body(axum::body::Body::empty()).unwrap();
        let matcher = matcher.clone();
        async move { ferrimock::services::serve::handle_request(&matcher, request).await }
    };

    let began = Instant::now();
    let answer = get("/ticks").await;
    assert_eq!(answer.status(), 201);
    let mut pieces = answer.into_body().into_data_stream();
    assert_eq!(pieces.next().await.unwrap().unwrap(), "tick 0;");
    assert!(
        began.elapsed() < Duration::from_millis(140),
        "{:?}",
        began.elapsed()
    );
    let mut rest = Vec::new();
    while let Some(piece) = pieces.next().await {
        rest.extend(piece.unwrap());
    }
    assert_eq!(rest, b"tick 1;tick 2;tick 3;");
    assert!(began.elapsed() >= Duration::from_millis(400));

    let mut pieces = get("/broken").await.into_body().into_data_stream();
    assert_eq!(pieces.next().await.unwrap().unwrap(), "tick 0;");
    assert_eq!(pieces.next().await.unwrap().unwrap(), "tick 1;");
    assert!(pieces.next().await.unwrap().is_err());

    // Somebody who hangs up stops the script that writes for them.
    let mut pieces = get("/endless").await.into_body().into_data_stream();
    assert_eq!(pieces.next().await.unwrap().unwrap(), "tick 0;");
    drop(pieces);
    let mut said = Vec::new();
    for _ in 0..40 {
        let body = get("/stopped").await.into_body();
        said = axum::body::to_bytes(body, 1000).await.unwrap().to_vec();
        if said == br#"{"stopped":1}"# {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("it goes on: {}", String::from_utf8_lossy(&said));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_script_is_a_mock_file_like_any_other() {
    let dir = tempfile::tempdir().unwrap();
    let source = "http.get('/hi', () => HttpResponse.text('hi'));";
    let path = write_mock(dir.path(), "hi.ts", source);
    let registry = ferrimock::engine::MockRegistry::isolated();
    assert_eq!(registry.load_collection_file(&path).await.unwrap(), 1);
}

#[cfg(feature = "spec")]
#[tokio::test(flavor = "multi_thread")]
async fn a_script_serves_records_and_adds_what_is_special() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("shop.records.json"),
        r#"{ "Customer": [{ "id": 7, "name": "Ada" }],
             "Order": [{ "id": 1, "status": "pending", "total": 5, "customer": 7 }] }"#,
    )
    .unwrap();
    write_mock(
        dir.path(),
        "records.ts",
        r#"
import { world } from "ferrimock";
import seed from "./shop.records.json" with { type: "json" };

export const { Customer, Order } = world.define({
  types: {
    Customer: { id: "integer", name: "string" },
    Order: { id: "integer", status: ["pending", "paid"], total: "number", customer: "Customer" },
  },
  records: seed,
  states: { "Order.status": { pending: { pay: "paid" }, paid: {} } },
});
"#,
    );
    write_mock(
        dir.path(),
        "handlers.ts",
        r#"
import { http, HttpResponse, serve } from "ferrimock";
import { Customer, Order } from "./records";

export const handlers = [
  ...serve(Order, { at: "/v1/orders", list: { answer: { data: "Order(id, status)[]" } } }),
  http.get("/v1/orders/2", () => HttpResponse.json({ mine: true })),
  http.post("/v1/orders/:id/pay", ({ params }) => {
    const order = Order.get(params.id);
    if (!order) return HttpResponse.json({ error: "not_found" }, { status: 404 });
    if (order.status !== "pending") return HttpResponse.json({ error: "paid" }, { status: 409 });
    return HttpResponse.json(Order.update(order.id, { status: "paid" }));
  }),
  http.get("/v1/me", () => HttpResponse.json({ name: Customer.get(7).name })),
];
"#,
    );
    let registry = ferrimock::engine::MockRegistry::isolated();
    registry.load_from_directory(dir.path()).await.unwrap();
    assert!(
        registry.load_issues().is_empty(),
        "{:?}",
        registry.load_issues()
    );
    let matcher = ferrimock::engine::MockMatcher::new(registry);
    let ask = |method: &str, path: &str| {
        let request = http::Request::builder().method(method).uri(path);
        let request = request.body(axum::body::Body::empty()).unwrap();
        let matcher = matcher.clone();
        async move {
            let answer = ferrimock::services::serve::handle_request(&matcher, request).await;
            let status = answer.status().as_u16();
            let body = axum::body::to_bytes(answer.into_body(), 10_000)
                .await
                .unwrap();
            (status, String::from_utf8(body.to_vec()).unwrap())
        }
    };
    let shown = r#"{"id":1,"status":"paid","total":5,"customer":{"id":7,"name":"Ada"}}"#;
    assert_eq!(
        ask("POST", "/v1/orders/1/pay").await,
        (200, shown.to_string())
    );
    assert_eq!(ask("POST", "/v1/orders/1/pay").await.0, 409);
    assert_eq!(ask("POST", "/v1/orders/9/pay").await.0, 404);
    assert_eq!(ask("GET", "/v1/orders/1").await, (200, shown.to_string()));
    let mine = r#"{"mine":true}"#;
    assert_eq!(ask("GET", "/v1/orders/2").await, (200, mine.to_string()));
    let list = r#"{"data":[{"id":1,"status":"paid"}]}"#;
    assert_eq!(ask("GET", "/v1/orders").await, (200, list.to_string()));
    assert_eq!(
        ask("GET", "/v1/me").await,
        (200, r#"{"name":"Ada"}"#.to_string())
    );
}

/// Each global is there only if ferrijs is built with the feature for it.
#[tokio::test(flavor = "multi_thread")]
async fn a_handler_has_web_crypto_and_url_patterns() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_mock(
        dir.path(),
        "signed.ts",
        r"
const hex = (bytes: ArrayBuffer) =>
    [...new Uint8Array(bytes)].map((byte) => byte.toString(16).padStart(2, '0')).join('');
const text = (value: string) => new TextEncoder().encode(value);

http.get('/signed', async () => {
    const algorithm = { name: 'HMAC', hash: 'SHA-256' };
    const key = await crypto.subtle.importKey('raw', text('key'), algorithm, false, ['sign']);
    const phrase = 'The quick brown fox jumps over the lazy dog';
    return HttpResponse.json({
        uuid: crypto.randomUUID(),
        random: crypto.getRandomValues(new Uint8Array(4)).length,
        digest: hex(await crypto.subtle.digest('SHA-256', text('abc'))),
        signature: hex(await crypto.subtle.sign('HMAC', key, text(phrase))),
        id: new URLPattern({ pathname: '/orders/:id' })
            .exec('https://example.com/orders/42')?.pathname.groups.id,
    });
});
",
    );
    let host = ScriptHost::new();
    let mocks = host.load_file(&path, None).await.unwrap();
    let answer = call_handler(&mocks[0], request("GET", "/signed"))
        .await
        .unwrap();
    let body: serde_json::Value = serde_json::from_slice(&answer.body).unwrap();
    let uuid = uuid::Uuid::parse_str(body["uuid"].as_str().unwrap()).unwrap();
    assert_eq!(uuid.get_version_num(), 4);
    assert_eq!(body["random"], 4);
    assert_eq!(
        body["digest"],
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(
        body["signature"],
        "f7bc83f430538424b13298e6aa6fb143ef4d59a14946175997479dbc2d1a3cd8"
    );
    assert_eq!(body["id"], "42");
}
