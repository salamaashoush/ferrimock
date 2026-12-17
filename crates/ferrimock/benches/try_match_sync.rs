#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]
//! Single-thread latency benchmark for `MockMatcher::try_match_request_sync`
//! across routing tiers and the 3-tier compiled template engine:
//! - Exact inline route
//! - Host-scoped exact route
//! - Radix `:id` route
//! - Conditional header + query route
//! - Template Tier 1 (`Literal`), Tier 2 (`Fast`), and Tier 3 (`UseTera`)
//! - Unmatched request miss

use criterion::{Criterion, criterion_group, criterion_main};
use ferrimock::engine::types::{
    BodySource, HeaderMatcher, HostMatcher, MockDefinition, MockRequest, QueryMatcher,
    RequestMatcher, ResponseGenerator, UrlPattern,
};
use ferrimock::engine::{MockMatcher, MockRegistry};
use http::header::{HeaderName, HeaderValue};
use http::{HeaderMap, Method, StatusCode};
use smallvec::smallvec;
use std::hint::black_box;

fn make_mock(
    id: &str,
    host: Option<HostMatcher>,
    pattern: UrlPattern,
    headers: Vec<HeaderMatcher>,
    queries: Vec<QueryMatcher>,
    body: BodySource,
) -> MockDefinition {
    MockDefinition {
        id: id.into(),
        priority: 100,
        enabled: true,
        once: false,
        scope: None,
        source_file: None,
        request_transforms: None,
        request: RequestMatcher {
            host,
            methods: smallvec![Method::GET],
            url_patterns: smallvec![pattern],
            header_matchers: headers.into(),
            query_matchers: queries.into(),
            body_matcher: None,
            graphql_matcher: None,
            mcp_matcher: None,
            ai_matcher: None,
        },
        response: ResponseGenerator::new(StatusCode::OK, body),
        vars: None,
        streaming: None,
        times: None,
        chaos: None,
    }
}

fn build_registry() -> MockRegistry {
    let registry = MockRegistry::new();

    // Realistic background corpus of 200 routes so lookups exercise full snapshot tables.
    for i in 0..200 {
        registry.add_mock(make_mock(
            &format!("bg-exact-{i}"),
            None,
            UrlPattern::exact(format!("/api/v1/bg/{i}")),
            vec![],
            vec![],
            BodySource::inline(r#"{"ok":true}"#),
        ));
    }

    // 1. Exact route with inline body
    registry.add_mock(make_mock(
        "target-exact",
        None,
        UrlPattern::exact("/api/v1/health"),
        vec![],
        vec![],
        BodySource::inline(r#"{"status":"healthy"}"#),
    ));

    // 2. Host-scoped exact route
    registry.add_mock(make_mock(
        "target-host-scoped",
        Some(HostMatcher::exact("api.example.com")),
        UrlPattern::exact("/api/v1/account"),
        vec![],
        vec![],
        BodySource::inline(r#"{"tenant":"example"}"#),
    ));

    // 3. Radix `:id` route with inline body
    registry.add_mock(make_mock(
        "target-radix",
        None,
        UrlPattern::path_pattern("/api/v1/orders/:id").unwrap(),
        vec![],
        vec![],
        BodySource::inline(r#"{"order":"found"}"#),
    ));

    // 4. Conditional header + query route
    registry.add_mock(make_mock(
        "target-conditional",
        None,
        UrlPattern::exact("/api/v1/search"),
        vec![HeaderMatcher::exact(
            HeaderName::from_static("x-api-key"),
            "secret-key-123",
        )],
        vec![QueryMatcher::exact("version", "2")],
        BodySource::inline(r#"{"results":[]}"#),
    ));

    // 5. Template Tier 1: Literal (no template delimiters)
    registry.add_mock(make_mock(
        "target-tpl-tier1",
        None,
        UrlPattern::exact("/api/v1/tpl/literal"),
        vec![],
        vec![],
        BodySource::template(r#"{"ok":true,"tier":"literal"}"#),
    ));

    // 6. Template Tier 2: Fast compiled bytecode (captures + method + query + now())
    registry.add_mock(make_mock(
        "target-tpl-tier2",
        None,
        UrlPattern::path_pattern("/api/v1/tpl/fast/:id").unwrap(),
        vec![],
        vec![],
        BodySource::template(
            r#"{"id":"{{ captures.id }}","method":"{{ method }}","page":"{{ query.page }}","ts":"{{ now() }}"}"#,
        ),
    ));

    // 7. Template Tier 3: Full Tera evaluation (control flow + filter)
    registry.add_mock(make_mock(
        "target-tpl-tier3",
        None,
        UrlPattern::path_pattern("/api/v1/tpl/tera/:id").unwrap(),
        vec![],
        vec![],
        BodySource::template(
            r#"{% if captures.id %}{"id":"{{ captures.id | upper }}","tier":"tera"}{% endif %}"#,
        ),
    ));

    registry
}

fn bench_try_match_sync(c: &mut Criterion) {
    let mut group = c.benchmark_group("try_match_sync");
    let matcher = MockMatcher::new(build_registry());

    let empty_headers = HeaderMap::new();
    let mut cond_headers = HeaderMap::new();
    cond_headers.insert(
        HeaderName::from_static("x-api-key"),
        HeaderValue::from_static("secret-key-123"),
    );

    group.bench_function("exact_inline", |b| {
        let req = MockRequest::new(&Method::GET, "/api/v1/health", None, &empty_headers, None);
        b.iter(|| black_box(matcher.try_match_request_sync(black_box(&req))));
    });

    group.bench_function("host_scoped_inline", |b| {
        let req = MockRequest::new(&Method::GET, "/api/v1/account", None, &empty_headers, None)
            .with_host("api.example.com");
        b.iter(|| black_box(matcher.try_match_request_sync(black_box(&req))));
    });

    group.bench_function("radix_id_inline", |b| {
        let req = MockRequest::new(
            &Method::GET,
            "/api/v1/orders/ord-984811",
            None,
            &empty_headers,
            None,
        );
        b.iter(|| black_box(matcher.try_match_request_sync(black_box(&req))));
    });

    group.bench_function("conditional_header_query", |b| {
        let req = MockRequest::new(
            &Method::GET,
            "/api/v1/search",
            Some("q=rust&version=2"),
            &cond_headers,
            None,
        );
        b.iter(|| black_box(matcher.try_match_request_sync(black_box(&req))));
    });

    group.bench_function("template_tier1_literal", |b| {
        let req = MockRequest::new(
            &Method::GET,
            "/api/v1/tpl/literal",
            None,
            &empty_headers,
            None,
        );
        b.iter(|| black_box(matcher.try_match_request_sync(black_box(&req))));
    });

    group.bench_function("template_tier2_fast", |b| {
        let req = MockRequest::new(
            &Method::GET,
            "/api/v1/tpl/fast/item-42",
            Some("page=3"),
            &empty_headers,
            None,
        );
        b.iter(|| black_box(matcher.try_match_request_sync(black_box(&req))));
    });

    group.bench_function("template_tier3_tera", |b| {
        let req = MockRequest::new(
            &Method::GET,
            "/api/v1/tpl/tera/item-42",
            None,
            &empty_headers,
            None,
        );
        b.iter(|| black_box(matcher.try_match_request_sync(black_box(&req))));
    });

    group.bench_function("miss", |b| {
        let req = MockRequest::new(
            &Method::GET,
            "/api/v1/does-not-exist",
            None,
            &empty_headers,
            None,
        );
        b.iter(|| black_box(matcher.try_match_request_sync(black_box(&req))));
    });

    group.finish();
}

criterion_group!(benches, bench_try_match_sync);
criterion_main!(benches);
