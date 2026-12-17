//! Formal property-based equivalence verification for the wait-free
//! `ArcSwap<RoutingSnapshot>` engine, plus multi-origin `HostMatcher`,
//! `HostScope`, `MockRequest`, `UrlMatchingMode`, `MockPack`, and `PatchPlan`
//! verification tests.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::struct_field_names
)]

use bytes::Bytes;
use ferrimock::config::{HarLoadOptions, UrlMatchingMode};
use ferrimock::engine::{
    MockAction, MockMatcher, MockPack, MockRegistry, PatchPlan, SyncMatchResult,
};
use ferrimock::types::{
    BodyMatcher, BodySource, HeaderMatcher, HostMatcher, HostScope, MockDefinition, MockRequest,
    PatchOperation, QueryMatcher, RequestMatcher, ResponseGenerator, ResponseMode, UrlPattern,
};
use http::header::{HeaderName, HeaderValue};
use http::{HeaderMap, Method, StatusCode};
use proptest::prelude::*;
use rustc_hash::FxHashMap;
use smallvec::SmallVec;

/// Reference brute-force linear specification of Ferrimock's matching rules.
///
/// Deliberately simple and unoptimized: scans every enabled mock in exact
/// `(priority desc, insertion_order asc, id asc)` order and evaluates every
/// predicate directly. Our wait-free `RoutingSnapshot` (method buckets + exact
/// hash tables + `matchit` radix routers + early-terminating dynamic list) MUST
/// agree with this specification on 100% of inputs.
fn reference_linear_match(
    mocks_in_insertion_order: &[MockDefinition],
    req: &MockRequest<'_>,
    exclude: &[String],
) -> Option<(String, FxHashMap<String, String>)> {
    let mut enabled: Vec<(usize, &MockDefinition)> = mocks_in_insertion_order
        .iter()
        .enumerate()
        .filter(|(_, m)| m.enabled)
        .collect();

    enabled.sort_by(|(seq_a, a), (seq_b, b)| {
        b.priority
            .cmp(&a.priority)
            .then_with(|| seq_a.cmp(seq_b))
            .then_with(|| a.id.cmp(&b.id))
    });

    let effective_host = req.effective_host();

    for (_, mock) in enabled {
        if exclude.iter().any(|id| id == mock.id.as_str()) {
            continue;
        }
        // Method
        if !mock.request.methods.is_empty() && !mock.request.methods.contains(req.method) {
            continue;
        }
        // Host
        if let Some(ref hm) = mock.request.host {
            match effective_host {
                Some(h) if hm.matches(h) => {}
                _ => continue,
            }
        }
        // URL
        if !mock.request.url_patterns.is_empty() {
            let url_ok = mock.request.url_patterns.iter().any(|p| {
                if p.matches(req.path) {
                    return true;
                }
                if let Some(q) = req.query {
                    let line = format!("{}?{q}", req.path);
                    if p.matches(&line) {
                        return true;
                    }
                }
                false
            });
            if !url_ok {
                continue;
            }
        }
        // Headers
        if !mock
            .request
            .header_matchers
            .iter()
            .all(|h| h.matches(req.headers))
        {
            continue;
        }
        // Query
        if !mock
            .request
            .query_matchers
            .iter()
            .all(|q| q.matches(req.query))
        {
            continue;
        }
        // Body
        if let Some(ref bm) = mock.request.body_matcher {
            let Some(body) = req.body else {
                continue;
            };
            if !bm.matches(body, None) {
                continue;
            }
        }

        // Extract captures from first matching pattern
        let captures = mock
            .request
            .url_patterns
            .iter()
            .find_map(|p| p.extract_captures(req.path))
            .unwrap_or_default();

        return Some((mock.id.to_string(), captures));
    }

    None
}

#[derive(Debug, Clone)]
struct SpecMock {
    priority: u32,
    method_idx: u8,   // 0=any, 1=GET, 2=POST, 3=PUT, 4=DELETE
    host_kind: u8,    // 0=any, 1=api.a.com, 2=api.b.com, 3=*.a.com
    pattern_kind: u8, // 0=exact /users, 1=exact /users?role=admin, 2=radix /users/:id, 3=radix /orgs/:org/users/:id, 4=prefix /api/, 5=glob /files/*
    header_cond: u8,  // 0=none, 1=x-env:prod, 2=x-env:staging
    query_cond: u8,   // 0=none, 1=role=admin
    body_cond: u8,    // 0=none, 1=contains "ok"
    enabled: bool,
}

fn spec_to_mock(idx: usize, s: &SpecMock) -> MockDefinition {
    let mut methods = SmallVec::new();
    match s.method_idx {
        1 => methods.push(Method::GET),
        2 => methods.push(Method::POST),
        3 => methods.push(Method::PUT),
        4 => methods.push(Method::DELETE),
        _ => {}
    }

    let host = match s.host_kind {
        1 => Some(HostMatcher::exact("api.a.com")),
        2 => Some(HostMatcher::exact("api.b.com:8443")),
        3 => Some(HostMatcher::wildcard("*.a.com")),
        _ => None,
    };

    let pattern = match s.pattern_kind {
        0 => UrlPattern::exact("/users"),
        1 => UrlPattern::exact("/users?role=admin"),
        2 => UrlPattern::path_pattern("/users/:id").unwrap(),
        3 => UrlPattern::path_pattern("/orgs/:org/users/:id").unwrap(),
        4 => UrlPattern::prefix("/api/"),
        _ => UrlPattern::glob("/files/*").unwrap(),
    };
    let mut url_patterns = SmallVec::new();
    url_patterns.push(pattern);

    let mut header_matchers = SmallVec::new();
    match s.header_cond {
        1 => header_matchers.push(HeaderMatcher::exact(
            HeaderName::from_static("x-env"),
            "prod",
        )),
        2 => header_matchers.push(HeaderMatcher::exact(
            HeaderName::from_static("x-env"),
            "staging",
        )),
        _ => {}
    }

    let mut query_matchers = SmallVec::new();
    if s.query_cond == 1 {
        query_matchers.push(QueryMatcher::exact("role", "admin"));
    }

    let body_matcher = (s.body_cond == 1).then(|| BodyMatcher::contains("ok"));

    MockDefinition {
        id: format!("m-{idx}").into(),
        priority: s.priority,
        enabled: s.enabled,
        once: false,
        times: None,
        chaos: None,
        scope: None,
        source_file: None,
        request_transforms: None,
        request: RequestMatcher {
            methods,
            host,
            url_patterns,
            header_matchers,
            query_matchers,
            body_matcher,
            graphql_matcher: None,
            mcp_matcher: None,
            ai_matcher: None,
        },
        response: ResponseGenerator::new(StatusCode::OK, BodySource::inline(format!("{idx}"))),
        vars: None,
        streaming: None,
    }
}

fn arb_spec_mock() -> impl Strategy<Value = SpecMock> {
    (
        prop_oneof![Just(50u32), Just(100u32), Just(150u32), Just(200u32)],
        0u8..5,
        0u8..4,
        0u8..6,
        0u8..3,
        0u8..2,
        0u8..2,
        any::<bool>(),
    )
        .prop_map(
            |(
                priority,
                method_idx,
                host_kind,
                pattern_kind,
                header_cond,
                query_cond,
                body_cond,
                enabled,
            )| {
                SpecMock {
                    priority,
                    method_idx,
                    host_kind,
                    pattern_kind,
                    header_cond,
                    query_cond,
                    body_cond,
                    enabled,
                }
            },
        )
}

#[derive(Debug, Clone)]
struct ProbeReq {
    method_idx: u8,
    host_idx: u8,
    path_idx: u8,
    query_idx: u8,
    header_idx: u8,
    body_idx: u8,
}

fn arb_probe_req() -> impl Strategy<Value = ProbeReq> {
    (0u8..5, 0u8..5, 0u8..6, 0u8..3, 0u8..3, 0u8..3).prop_map(
        |(method_idx, host_idx, path_idx, query_idx, header_idx, body_idx)| ProbeReq {
            method_idx,
            host_idx,
            path_idx,
            query_idx,
            header_idx,
            body_idx,
        },
    )
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    /// Formal equivalence proof: across arbitrary combinations of priorities,
    /// methods, hosts, exact/radix/prefix/glob routes, and header/query/body
    /// conditionals, the wait-free `ArcSwap<RoutingSnapshot>` engine ALWAYS
    /// picks the exact same winning mock ID and URL captures as the brute-force
    /// linear specification (including with arbitrary `exclude` lists).
    #[test]
    fn routing_snapshot_matches_linear_specification(
        specs in prop::collection::vec(arb_spec_mock(), 1..25),
        probes in prop::collection::vec(arb_probe_req(), 5..25),
    ) {
        let defs: Vec<MockDefinition> = specs
            .iter()
            .enumerate()
            .map(|(i, s)| spec_to_mock(i, s))
            .collect();

        let registry = MockRegistry::new();
        for def in &defs {
            registry.add_mock(def.clone());
        }
        let matcher = MockMatcher::new(registry);

        for probe in &probes {
            let method = match probe.method_idx {
                0 => Method::GET,
                1 => Method::POST,
                2 => Method::PUT,
                3 => Method::DELETE,
                _ => Method::PATCH,
            };
            let host: Option<&str> = match probe.host_idx {
                0 => None,
                1 => Some("API.A.COM:443"), // tests case + default-port normalization
                2 => Some("api.b.com:8443"),
                3 => Some("sub.a.com."), // tests trailing-dot + wildcard match
                _ => Some("other.example.org"),
            };
            let path = match probe.path_idx {
                0 => "/users",
                1 => "/users/42",
                2 => "/orgs/acme/users/99",
                3 => "/api/v2/items",
                4 => "/files/report.pdf",
                _ => "/unmatched",
            };
            let query: Option<&str> = match probe.query_idx {
                0 => None,
                1 => Some("role=admin"),
                _ => Some("role=guest&page=2"),
            };
            let mut headers = HeaderMap::new();
            match probe.header_idx {
                1 => {
                    headers.insert(HeaderName::from_static("x-env"), HeaderValue::from_static("prod"));
                }
                2 => {
                    headers.insert(HeaderName::from_static("x-env"), HeaderValue::from_static("staging"));
                }
                _ => {}
            }
            let body: Option<&[u8]> = match probe.body_idx {
                1 => Some(b"{\"status\":\"ok\"}"),
                2 => Some(b"{\"status\":\"fail\"}"),
                _ => None,
            };

            let mut req = MockRequest::new(&method, path, query, &headers, body);
            if let Some(h) = host {
                req = req.with_host(h);
            }

            let expected = reference_linear_match(&defs, &req, &[]);
            let actual = matcher
                .find_match_request(&req, &[])
                .map(|m| (m.mock.id.to_string(), m.captures));
            prop_assert_eq!(&actual, &expected);

            // Also verify exclusion (fall-through) equivalence!
            if let Some((winner_id, _)) = actual {
                let exclude = vec![winner_id];
                let expected_next = reference_linear_match(&defs, &req, &exclude);
                let actual_next = matcher
                    .find_match_request(&req, &exclude)
                    .map(|m| (m.mock.id.to_string(), m.captures));
                prop_assert_eq!(actual_next, expected_next);
            }
        }
    }
}

#[test]
fn host_matcher_normalization_and_scope() {
    let exact = HostMatcher::exact("API.Stripe.COM.:443");
    assert_eq!(exact.exact_host(), Some("api.stripe.com"));
    assert!(exact.matches("api.stripe.com"));
    assert!(exact.matches("API.STRIPE.COM:443"));
    assert!(exact.matches("api.stripe.com."));
    assert!(!exact.matches("api.stripe.com:8443"));

    let wild = HostMatcher::wildcard("*.stripe.com");
    assert!(wild.matches("api.stripe.com"));
    assert!(wild.matches("v2.connect.stripe.com:443"));
    assert!(!wild.matches("stripe.com"));
    assert!(!wild.matches("evilstripe.com"));

    let registry = MockRegistry::new();
    assert!(matches!(registry.intercept_scope(), HostScope::Empty));
    assert!(!registry.should_intercept_host("api.stripe.com"));

    let mut m1 = MockDefinition {
        id: "stripe".into(),
        priority: 100,
        enabled: true,
        once: false,
        times: None,
        chaos: None,
        scope: None,
        source_file: None,
        request_transforms: None,
        request: RequestMatcher {
            host: Some(HostMatcher::exact("api.stripe.com")),
            methods: SmallVec::from_elem(Method::GET, 1),
            url_patterns: SmallVec::from_elem(UrlPattern::exact("/v1/charges"), 1),
            ..RequestMatcher::default()
        },
        response: ResponseGenerator::new(StatusCode::OK, BodySource::inline("{}")),
        vars: None,
        streaming: None,
    };
    registry.add_mock(m1.clone());
    assert!(registry.should_intercept_host("api.stripe.com"));
    assert!(!registry.should_intercept_host("api.github.com"));

    // Adding a host-agnostic mock widens scope to AllHosts
    m1.id = "any-host".into();
    m1.request.host = None;
    registry.add_mock(m1);
    assert!(matches!(registry.intercept_scope(), HostScope::AllHosts));
    assert!(registry.should_intercept_host("api.github.com"));
}

#[test]
fn remove_mocks_by_scope_invalidates_snapshot_immediately() {
    let registry = MockRegistry::new();
    let matcher = MockMatcher::new(registry.clone());

    registry.add_mock(MockDefinition {
        id: "scoped-mock".into(),
        priority: 100,
        enabled: true,
        once: false,
        times: None,
        chaos: None,
        scope: Some("test-scope".into()),
        source_file: None,
        request_transforms: None,
        request: RequestMatcher {
            methods: SmallVec::from_elem(Method::GET, 1),
            url_patterns: SmallVec::from_elem(UrlPattern::exact("/scoped"), 1),
            ..RequestMatcher::default()
        },
        response: ResponseGenerator::new(StatusCode::OK, BodySource::inline("ok")),
        vars: None,
        streaming: None,
    });

    let headers = HeaderMap::new();
    assert!(
        matcher
            .find_match(&Method::GET, "/scoped", None, &headers, None)
            .is_some()
    );

    assert_eq!(registry.remove_mocks_by_scope("test-scope"), 1);
    assert!(
        matcher
            .find_match(&Method::GET, "/scoped", None, &headers, None)
            .is_none(),
        "removed scoped mock must immediately vanish from routing snapshot"
    );
}

#[tokio::test]
async fn har_host_scoped_mode_separates_identical_paths_across_origins() {
    let har = serde_json::json!({
        "log": {
            "version": "1.2",
            "creator": { "name": "test", "version": "1.0" },
            "entries": [
                {
                    "startedDateTime": "2026-01-01T00:00:00.000Z",
                    "time": 10.0,
                    "request": {
                        "method": "GET",
                        "url": "https://api.alpha.com/v1/me",
                        "httpVersion": "HTTP/1.1",
                        "headers": [],
                        "queryString": [],
                        "cookies": [],
                        "headersSize": -1,
                        "bodySize": 0
                    },
                    "response": {
                        "status": 200,
                        "statusText": "OK",
                        "httpVersion": "HTTP/1.1",
                        "headers": [{ "name": "content-type", "value": "application/json" }],
                        "cookies": [],
                        "content": { "size": 17, "mimeType": "application/json", "text": "{\"origin\":\"alpha\"}" },
                        "redirectURL": "",
                        "headersSize": -1,
                        "bodySize": 17
                    },
                    "cache": {},
                    "timings": { "send": 0.0, "wait": 0.0, "receive": 0.0 }
                },
                {
                    "startedDateTime": "2026-01-01T00:00:01.000Z",
                    "time": 10.0,
                    "request": {
                        "method": "GET",
                        "url": "https://api.beta.com/v1/me",
                        "httpVersion": "HTTP/1.1",
                        "headers": [],
                        "queryString": [],
                        "cookies": [],
                        "headersSize": -1,
                        "bodySize": 0
                    },
                    "response": {
                        "status": 200,
                        "statusText": "OK",
                        "httpVersion": "HTTP/1.1",
                        "headers": [{ "name": "content-type", "value": "application/json" }],
                        "cookies": [],
                        "content": { "size": 16, "mimeType": "application/json", "text": "{\"origin\":\"beta\"}" },
                        "redirectURL": "",
                        "headersSize": -1,
                        "bodySize": 16
                    },
                    "cache": {},
                    "timings": { "send": 0.0, "wait": 0.0, "receive": 0.0 }
                }
            ]
        }
    })
    .to_string();

    let opts = HarLoadOptions {
        url_matching: Some(UrlMatchingMode::HostScoped),
        preserve_latency: false,
        ..HarLoadOptions::default()
    };
    let pack = MockPack::from_har(&har, opts).await.unwrap();
    assert_eq!(pack.len(), 2);

    let registry = pack.into_registry();
    assert!(registry.should_intercept_host("api.alpha.com"));
    assert!(registry.should_intercept_host("api.beta.com"));
    assert!(!registry.should_intercept_host("api.gamma.com"));

    let matcher = MockMatcher::new(registry);
    let headers = HeaderMap::new();

    let req_alpha =
        MockRequest::from_url(&Method::GET, "https://api.alpha.com/v1/me", &headers, None);
    let SyncMatchResult::Action(MockAction::FullMock(resp_alpha)) =
        matcher.try_match_request_sync(&req_alpha)
    else {
        panic!("expected sync match for alpha");
    };
    assert_eq!(resp_alpha.body().as_ref(), br#"{"origin":"alpha"}"#);

    let req_beta =
        MockRequest::from_url(&Method::GET, "https://api.beta.com/v1/me", &headers, None);
    let SyncMatchResult::Action(MockAction::FullMock(resp_beta)) =
        matcher.try_match_request_sync(&req_beta)
    else {
        panic!("expected sync match for beta");
    };
    assert_eq!(resp_beta.body().as_ref(), br#"{"origin":"beta"}"#);

    let req_gamma =
        MockRequest::from_url(&Method::GET, "https://api.gamma.com/v1/me", &headers, None);
    assert!(matches!(
        matcher.try_match_request_sync(&req_gamma),
        SyncMatchResult::NoMatch
    ));
}

#[test]
fn patch_plan_applies_status_override_and_json_patch() {
    let plan = PatchPlan {
        response_patches: vec![PatchOperation::JsonPath {
            path: "$.injected".to_string(),
            value: serde_json::json!(true),
        }],
        request_patches: vec![],
        pre_delay: None,
        post_delay: None,
        status_override: Some(StatusCode::CREATED),
        upstream_options: ferrimock::types::UpstreamOptions::default(),
        rewrite_path: None,
        mock_id: "patch-1".into(),
        captures: FxHashMap::default(),
        vars: None,
    };

    let upstream = http::Response::builder()
        .status(StatusCode::OK)
        .header("content-type", "application/json")
        .body(Bytes::from_static(br#"{"ok":1}"#))
        .unwrap();

    let patched = plan.apply_response(upstream, None).unwrap();
    assert_eq!(patched.status(), StatusCode::CREATED);
    assert_eq!(
        patched
            .headers()
            .get("x-mock-id")
            .and_then(|v| v.to_str().ok()),
        Some("patch-1")
    );
    let val: serde_json::Value = serde_json::from_slice(patched.body()).unwrap();
    assert_eq!(val["ok"], 1);
    assert_eq!(val["injected"], true);

    // Also verify ResponseMode::Patch routes synchronously via try_match_request_sync
    let registry = MockRegistry::new();
    registry.add_mock(MockDefinition {
        id: "p1".into(),
        priority: 100,
        enabled: true,
        once: false,
        times: None,
        chaos: None,
        scope: None,
        source_file: None,
        request_transforms: None,
        request: RequestMatcher {
            methods: SmallVec::from_elem(Method::GET, 1),
            url_patterns: SmallVec::from_elem(UrlPattern::exact("/upstream"), 1),
            ..RequestMatcher::default()
        },
        response: ResponseGenerator {
            mode: ResponseMode::Patch {
                operations: plan.response_patches,
            },
            ..ResponseGenerator::new(StatusCode::OK, BodySource::inline(""))
        },
        vars: None,
        streaming: None,
    });
    let matcher = MockMatcher::new(registry);
    let headers = HeaderMap::new();
    let req = MockRequest::new(&Method::GET, "/upstream", None, &headers, None);
    assert!(matches!(
        matcher.try_match_request_sync(&req),
        SyncMatchResult::Action(MockAction::PatchUpstream { .. })
    ));
}
