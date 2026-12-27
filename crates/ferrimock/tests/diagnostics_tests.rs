#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]
//! Match explanations and near-miss ranking.

use ferrimock::engine::diagnostics::Criterion;
use ferrimock::engine::matcher::MockMatcher;
use ferrimock::engine::registry::MockRegistry;
use ferrimock::engine::types::{
    BodyMatcher, BodySource, HeaderMatcher, MockDefinition, QueryMatcher, RequestMatcher,
    ResponseGenerator, UrlPattern,
};
use http::header::{HeaderName, HeaderValue};
use http::{HeaderMap, Method, StatusCode};
use smallvec::smallvec;

fn mock(
    id: &str,
    priority: u32,
    methods: smallvec::SmallVec<[Method; 2]>,
    url_patterns: smallvec::SmallVec<[UrlPattern; 1]>,
    header_matchers: smallvec::SmallVec<[HeaderMatcher; 2]>,
    query_matchers: smallvec::SmallVec<[QueryMatcher; 2]>,
    body_matcher: Option<BodyMatcher>,
) -> MockDefinition {
    MockDefinition {
        id: id.into(),
        priority,
        enabled: true,
        once: false,
        times: None,
        chaos: None,
        source_file: None,
        scope: None,
        request_transforms: None,
        request: RequestMatcher {
            host: None,
            methods,
            url_patterns,
            header_matchers,
            query_matchers,
            body_matcher,
            graphql_matcher: None,
            mcp_matcher: None,
            ai_matcher: None,
        },
        response: ResponseGenerator::new(StatusCode::OK, BodySource::inline("{}")),
        vars: None,
        streaming: None,
    }
}

fn simple(id: &str, priority: u32, method: Method, path: &str) -> MockDefinition {
    mock(
        id,
        priority,
        smallvec![method],
        smallvec![UrlPattern::exact(path)],
        smallvec![],
        smallvec![],
        None,
    )
}

fn auth_headers(value: &str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(
        HeaderName::from_static("authorization"),
        HeaderValue::from_str(value).unwrap(),
    );
    headers
}

#[test]
fn explains_a_match() {
    let registry = MockRegistry::new();
    registry.add_mock(simple("get-user", 100, Method::GET, "/api/users/1"));
    let matcher = MockMatcher::new(registry);

    let report = matcher.explain(&Method::GET, "/api/users/1", None, &HeaderMap::new(), None);

    let matched = report.matched().expect("should match");
    assert_eq!(matched.mock_id, "get-user");
    assert!(report.near_misses(5).is_empty());
    assert!(report.summary().contains("matched mock get-user"));
}

#[test]
fn names_the_criterion_that_rejected_the_request() {
    let registry = MockRegistry::new();
    registry.add_mock(mock(
        "get-user",
        100,
        smallvec![Method::GET],
        smallvec![UrlPattern::exact("/api/users/1")],
        smallvec![HeaderMatcher::exact(
            HeaderName::from_static("authorization"),
            "Bearer good",
        )],
        smallvec![],
        None,
    ));
    let matcher = MockMatcher::new(registry);

    let report = matcher.explain(
        &Method::GET,
        "/api/users/1",
        None,
        &auth_headers("Bearer bad"),
        None,
    );

    assert!(report.matched().is_none());
    let closest = report.near_misses(1)[0];
    assert_eq!(closest.mock_id, "get-user");

    let failures: Vec<_> = closest.failures().collect();
    assert_eq!(failures.len(), 1);
    assert_eq!(
        failures[0].criterion,
        Criterion::Header("authorization".to_string())
    );
    assert!(failures[0].expected.contains("Bearer good"));
    assert!(failures[0].actual.contains("Bearer bad"));

    let summary = report.summary();
    assert!(summary.contains("GET /api/users/1"));
    assert!(summary.contains("header authorization"));
}

#[test]
fn ranks_the_closest_mock_first() {
    let registry = MockRegistry::new();
    // Wrong path and wrong method: two failures.
    registry.add_mock(simple("far", 100, Method::POST, "/api/other"));
    // Right path, wrong method: one failure.
    registry.add_mock(simple("close", 100, Method::POST, "/api/users/1"));
    let matcher = MockMatcher::new(registry);

    let report = matcher.explain(&Method::GET, "/api/users/1", None, &HeaderMap::new(), None);

    let ranked = report.near_misses(2);
    assert_eq!(ranked[0].mock_id, "close");
    assert_eq!(ranked[1].mock_id, "far");
    assert_eq!(ranked[0].failures().count(), 1);
    assert_eq!(ranked[1].failures().count(), 2);
}

#[test]
fn reports_a_consumed_once_mock_as_disabled() {
    let registry = MockRegistry::new();
    let mut once_mock = simple("get-user", 100, Method::GET, "/api/users/1");
    once_mock.once = true;
    registry.add_mock(once_mock);
    let matcher = MockMatcher::new(registry);

    assert!(
        matcher
            .find_match(&Method::GET, "/api/users/1", None, &HeaderMap::new(), None)
            .is_some()
    );

    let report = matcher.explain(&Method::GET, "/api/users/1", None, &HeaderMap::new(), None);
    assert!(report.matched().is_none());

    let closest = report.near_misses(1)[0];
    assert_eq!(closest.mock_id, "get-user");
    assert!(!closest.enabled);
    // Every criterion still passes — only the disabled state stands in the way.
    assert_eq!(closest.failures().count(), 0);
    assert!(closest.to_string().contains("disabled"));
}

#[test]
fn explaining_does_not_consume_a_once_mock() {
    let registry = MockRegistry::new();
    let mut once_mock = simple("get-user", 100, Method::GET, "/api/users/1");
    once_mock.once = true;
    registry.add_mock(once_mock);
    let matcher = MockMatcher::new(registry);

    let _ = matcher.explain(&Method::GET, "/api/users/1", None, &HeaderMap::new(), None);

    assert!(
        matcher
            .find_match(&Method::GET, "/api/users/1", None, &HeaderMap::new(), None)
            .is_some(),
        "explain() must not disable the mock"
    );
}

#[test]
fn reports_query_and_body_criteria() {
    let registry = MockRegistry::new();
    registry.add_mock(mock(
        "search",
        100,
        smallvec![Method::POST],
        smallvec![UrlPattern::exact("/api/search")],
        smallvec![],
        smallvec![QueryMatcher::exact("page", "2")],
        Some(BodyMatcher::contains("needle")),
    ));
    let matcher = MockMatcher::new(registry);

    let report = matcher.explain(
        &Method::POST,
        "/api/search",
        Some("page=1"),
        &HeaderMap::new(),
        Some(b"haystack"),
    );

    let attempt = &report.attempts[0];
    let failed: Vec<&Criterion> = attempt.failures().map(|o| &o.criterion).collect();
    assert!(failed.contains(&&Criterion::Query("page".to_string())));
    assert!(failed.contains(&&Criterion::Body));
    assert_eq!(attempt.passed_count(), 2); // method + url
    assert!(report.summary().contains("page=1"));
}

#[test]
fn empty_registry_says_so() {
    let matcher = MockMatcher::new(MockRegistry::new());
    let report = matcher.explain(&Method::GET, "/api/users/1", None, &HeaderMap::new(), None);

    assert!(report.matched().is_none());
    assert!(report.attempts.is_empty());
    assert!(report.summary().contains("registry is empty"));
}

/// In a real corpus every mock rejects a missed request on its URL and nothing
/// else, so failure counts tie across the whole registry. The closest mock has
/// to be decided on path overlap, or the report names whichever was registered
/// first — which is how a diagnosis becomes a misdirection.
#[test]
fn near_misses_rank_by_shared_path_not_registration_order() {
    let registry = MockRegistry::new();
    // Registered first, and sharing only the two leading segments.
    registry.add_mock(mock(
        "app-version",
        100,
        smallvec![Method::GET],
        smallvec![UrlPattern::Exact("/api/app-version".into())],
        smallvec![],
        smallvec![],
        None,
    ));
    registry.add_mock(mock(
        "current-user",
        100,
        smallvec![Method::GET],
        smallvec![UrlPattern::Exact("/api/current-user".into())],
        smallvec![],
        smallvec![],
        None,
    ));
    // The one actually addressing this endpoint, recorded with a different
    // query, registered last and with no priority advantage.
    registry.add_mock(mock(
        "recents",
        100,
        smallvec![Method::GET],
        smallvec![UrlPattern::Exact("/api/activity?cursor=&pageSize=6".into())],
        smallvec![],
        smallvec![],
        None,
    ));

    let matcher = MockMatcher::new(registry);
    let report = matcher.explain(
        &Method::GET,
        "/api/activity",
        Some("cursor=abc&pageSize=6"),
        &HeaderMap::new(),
        None,
    );

    assert!(
        report.matched().is_none(),
        "the query differs, so it misses"
    );
    let closest = report.near_misses(1);
    assert_eq!(
        closest[0].mock_id,
        "recents",
        "the mock for this endpoint must rank above unrelated siblings, got {:?}",
        report
            .near_misses(3)
            .iter()
            .map(|a| &a.mock_id)
            .collect::<Vec<_>>()
    );
    assert!(report.summary().contains("recents"), "{}", report.summary());
}

/// What a server says of a request that nothing answers is what the whole report has first.
#[test]
fn the_closest_are_those_of_the_whole_report() {
    let registry = MockRegistry::new();
    let paths = [
        "/api/users/:id",
        "/api/users/:id/posts",
        "/api/users/me",
        "/api/orders",
        "/files/*",
        "~^/api/v[0-9]+$",
        "/",
    ];
    for (index, path) in paths.iter().cycle().take(210).enumerate() {
        let mut one = mock(
            &format!("m{index}"),
            [100, 50, 100, 200][index % 4],
            [smallvec![Method::GET], smallvec![Method::POST], smallvec![]][index % 3].clone(),
            smallvec![ferrimock::config::parse_url_pattern(path).unwrap()],
            smallvec![],
            smallvec![],
            (index % 5 == 0).then(|| BodyMatcher::Contains("x".into())),
        );
        if index % 7 == 0 {
            one.request
                .query_matchers
                .push(QueryMatcher::exact("page", "2"));
        }
        one.enabled = index % 11 != 0;
        registry.add_mock(one);
    }
    let matcher = MockMatcher::new(registry);
    let headers = HeaderMap::new();
    let requests = [
        ("/api/users/7/likes", None, None),
        ("/api/users/7", Some("page=1"), Some("x")),
        ("/api/v2", None, Some("y")),
        ("/nowhere/at/all", Some("page=2"), None),
        ("/api/orders", None, None),
    ];
    for method in [Method::GET, Method::DELETE] {
        for (path, query, body) in requests {
            let body = body.map(str::as_bytes);
            let whole = matcher.explain(&method, path, query, &headers, body);
            for limit in [0, 1, 3, 500] {
                let short = matcher.explain_closest(&method, path, query, &headers, body, limit);
                let said = |report: &ferrimock::engine::MatchReport| -> Vec<String> {
                    let nearest = report.near_misses(limit);
                    nearest.iter().map(ToString::to_string).collect()
                };
                assert_eq!(said(&short), said(&whole), "{method} {path} {limit}");
                assert_eq!(
                    short.matched().map(|attempt| &attempt.mock_id),
                    whole.matched().map(|attempt| &attempt.mock_id)
                );
                if limit > 0 {
                    assert_eq!(short.summary(), whole.summary());
                }
            }
        }
    }
}

#[test]
fn a_route_with_parameters_is_close_to_what_its_path_says() {
    let registry = MockRegistry::new();
    for (id, path) in [
        ("orders", "/api/orders"),
        ("post", "/api/users/:id/posts/:post"),
    ] {
        let pattern = ferrimock::config::parse_url_pattern(path).unwrap();
        registry.add_mock(mock(
            id,
            100,
            smallvec![Method::GET],
            smallvec![pattern],
            smallvec![],
            smallvec![],
            None,
        ));
    }
    let report = MockMatcher::new(registry).explain_closest(
        &Method::GET,
        "/api/users/7/posts",
        None,
        &HeaderMap::new(),
        None,
        1,
    );
    assert_eq!(report.near_misses(1)[0].mock_id, "post");
}
