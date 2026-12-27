//! Internal Engine Formal Proof & Concurrency Regression Suite (Phase V0).
//!
//! Property-based equivalence proofs (proptest) and multi-threaded concurrency
//! stress tests covering:
//! 1. `RoutingSnapshot` 3-tier equivalence against a naive linear reference matcher
//! 2. `regex_to_matchit_route` equivalence against `regex::Regex`
//! 3. `looks_like_response_envelope` equivalence against full `serde_json`
//! 4. `SplitMix64` & `chaos.rs` safety / bounds / determinism proofs
//! 5. Concurrency & protocol regression proofs for all 9 FV-audit fixes
//! 6. Soundness & precision proofs for `validation.rs` overlap analysis
//! 7. Declarative `invariants:` YAML AST round-trip & registry lifecycle

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::needless_collect
)]

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::{Arc, Barrier};
use std::time::Duration;

use bytes::Bytes;
use ferrimock::config::{
    EventuallyRule, ForbidUntilRule, InvariantConfig, InvariantScope, InvariantSeverity,
    MockCollectionConfig, PrecedesRule, convert_express_to_regex,
};
use ferrimock::core::machine::{Edge, Fired, Machine, Machines, State};
use ferrimock::core::world::algebra::Mutation;
use ferrimock::core::world::doctor::{self, Check};
use ferrimock::core::world::model::{
    CompositeKey, EntityGraph, EntityType, FieldDef, Provenance, Rule, Scalar, ScalarKind,
    ValueSpec,
};
use ferrimock::core::world::store::{EntityStore, StoreConfig};
#[cfg(feature = "spec")]
use ferrimock::engine::ResponseGeneratorExt;
use ferrimock::engine::chaos::{
    CorruptMode, LatencyModel, SplitMix64, corrupt_body, sample_latency, truncated_len,
};
use ferrimock::engine::{
    BodySource, HeaderMatcher, HostMatcher, MockDefinition, MockMatcher, MockRegistry,
    MockValidator, QueryMatcher, RequestMatcher, ResponseGenerator, UrlPattern, WarningType,
    regex_to_matchit_route,
};
use ferrimock::types::looks_like_response_envelope;
use http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode};
use lean_string::LeanString;
use proptest::prelude::*;
use rustc_hash::FxHashMap;
use serde_json::{Value, json};

// ============================================================================
// 1. RoutingSnapshot 3-Tier Equivalence Proof (Proptest)
// ============================================================================

#[derive(Debug, Clone)]
struct SpecMock {
    id: String,
    priority: u32,
    method: Option<Method>,
    url: SpecUrl,
    host: Option<SpecHost>,
    header_eq: Option<(String, String)>,
    query_eq: Option<(String, String)>,
}

#[derive(Debug, Clone)]
enum SpecUrl {
    Exact(String),
    ExpressParam(String),
    Glob(String),
    Regex(String),
}

#[derive(Debug, Clone)]
enum SpecHost {
    Exact(String),
    Wildcard(String),
}

fn arb_method() -> impl Strategy<Value = Method> {
    prop_oneof![
        Just(Method::GET),
        Just(Method::POST),
        Just(Method::PUT),
        Just(Method::DELETE),
    ]
}

fn arb_opt_method() -> impl Strategy<Value = Option<Method>> {
    prop_oneof![Just(None), arb_method().prop_map(Some)]
}

fn arb_spec_url() -> impl Strategy<Value = SpecUrl> {
    prop_oneof![
        prop_oneof![
            Just("/api/users".to_string()),
            Just("/api/users/42".to_string()),
            Just("/api/orders/99".to_string()),
            Just("/api/v1/items/abc".to_string()),
            Just("/health".to_string()),
        ]
        .prop_map(SpecUrl::Exact),
        prop_oneof![
            Just("/api/users/:id".to_string()),
            Just("/api/orders/:orderId".to_string()),
            Just("/api/:ver/items/:sku".to_string()),
        ]
        .prop_map(SpecUrl::ExpressParam),
        prop_oneof![
            Just("/api/users/*".to_string()),
            Just("/api/*/items/*".to_string()),
        ]
        .prop_map(SpecUrl::Glob),
        prop_oneof![
            Just(r"^/api/users/(?P<uid>[0-9]+)$".to_string()),
            Just(r"^/api/v[0-9]+/items/(?P<code_id>[a-z]+)$".to_string()),
        ]
        .prop_map(SpecUrl::Regex),
    ]
}

fn arb_spec_host() -> impl Strategy<Value = Option<SpecHost>> {
    prop_oneof![
        4 => Just(None),
        2 => prop_oneof![
            Just("api.alpha.test".to_string()),
            Just("api.beta.test".to_string()),
        ]
        .prop_map(|h| Some(SpecHost::Exact(h))),
        1 => prop_oneof![
            Just("*.alpha.test".to_string()),
            Just("*.beta.test".to_string()),
        ]
        .prop_map(|h| Some(SpecHost::Wildcard(h))),
    ]
}

fn arb_spec_mock(idx: usize) -> impl Strategy<Value = SpecMock> {
    (
        0u32..50u32,
        arb_opt_method(),
        arb_spec_url(),
        arb_spec_host(),
        prop_oneof![
            4 => Just(None),
            1 => Just(Some(("x-env".to_string(), "prod".to_string()))),
            1 => Just(Some(("x-env".to_string(), "staging".to_string()))),
        ],
        prop_oneof![
            4 => Just(None),
            1 => Just(Some(("page".to_string(), "1".to_string()))),
            1 => Just(Some(("page".to_string(), "2".to_string()))),
        ],
    )
        .prop_map(
            move |(priority, method, url, host, header_eq, query_eq)| SpecMock {
                id: format!("m-{idx}"),
                priority,
                method,
                url,
                host,
                header_eq,
                query_eq,
            },
        )
}

fn build_mock_def(spec: &SpecMock) -> MockDefinition {
    let url_pattern = match &spec.url {
        SpecUrl::Exact(s) => UrlPattern::Exact(s.clone()),
        SpecUrl::ExpressParam(expr) => {
            let re_str = convert_express_to_regex(expr);
            UrlPattern::Regex(ferrimock::types::UrlRegex::new(&re_str).unwrap())
        }
        SpecUrl::Glob(g) => UrlPattern::glob(g).unwrap(),
        SpecUrl::Regex(r) => UrlPattern::Regex(ferrimock::types::UrlRegex::new(r).unwrap()),
    };

    let host = spec.host.as_ref().map(|h| match h {
        SpecHost::Exact(s) => HostMatcher::exact(s),
        SpecHost::Wildcard(s) => HostMatcher::wildcard(s),
    });

    let header_matchers = spec
        .header_eq
        .iter()
        .map(|(k, v)| {
            HeaderMatcher::exact(HeaderName::from_bytes(k.as_bytes()).unwrap(), v.clone())
        })
        .collect();

    let query_matchers = spec
        .query_eq
        .iter()
        .map(|(k, v)| QueryMatcher::exact(k.clone(), v.clone()))
        .collect();

    MockDefinition {
        id: LeanString::from(spec.id.as_str()),
        priority: spec.priority,
        enabled: true,
        once: false,
        times: None,
        chaos: None,
        scope: None,
        source_file: None,
        request_transforms: None,
        request: RequestMatcher {
            methods: spec.method.iter().cloned().collect(),
            host,
            url_patterns: smallvec::smallvec![url_pattern],
            header_matchers,
            query_matchers,
            body_matcher: None,
            graphql_matcher: None,
            #[cfg(feature = "mcp")]
            mcp_matcher: None,
            ai_matcher: None,
        },
        response: ResponseGenerator::new(StatusCode::OK, BodySource::inline("ok")),
        vars: None,
        streaming: None,
    }
}

/// Naive reference linear matcher over sorted enabled mocks.
fn naive_linear_match(
    sorted_mocks: &[Arc<MockDefinition>],
    method: &Method,
    path: &str,
    query: Option<&str>,
    headers: &HeaderMap,
) -> Option<(String, BTreeMap<String, String>)> {
    let raw_host = headers
        .get(http::header::HOST)
        .and_then(|v| v.to_str().ok());
    let parsed_query = QueryMatcher::parse_query(query);

    for mock in sorted_mocks {
        if !mock.enabled {
            continue;
        }
        if !mock.request.methods.is_empty() && !mock.request.methods.contains(method) {
            continue;
        }
        if let Some(ref host_matcher) = mock.request.host
            && !host_matcher.matches_request(raw_host, None)
        {
            continue;
        }
        let mut matched_url = false;
        let mut captures = BTreeMap::new();
        for pat in &mock.request.url_patterns {
            if pat.matches(path) {
                matched_url = true;
                if let Some(caps) = pat.extract_captures(path) {
                    for (k, v) in caps {
                        captures.insert(k, v);
                    }
                }
                break;
            }
        }
        if !matched_url && let Some(q) = query {
            let line = format!("{path}?{q}");
            matched_url = mock
                .request
                .url_patterns
                .iter()
                .any(|pat| pat.matches_line(&line));
        }
        if !matched_url {
            continue;
        }
        if !mock
            .request
            .header_matchers
            .iter()
            .all(|hm| hm.matches(headers))
        {
            continue;
        }
        if !mock
            .request
            .query_matchers
            .iter()
            .all(|qm| qm.matches_parsed(&parsed_query))
        {
            continue;
        }
        return Some((mock.id.to_string(), captures));
    }
    None
}

fn arb_request() -> impl Strategy<
    Value = (
        Method,
        String,
        Option<String>,
        Option<String>,
        Option<String>,
    ),
> {
    (
        arb_method(),
        prop_oneof![
            Just("/api/users".to_string()),
            Just("/api/users/42".to_string()),
            Just("/api/users/alice".to_string()),
            Just("/api/orders/99".to_string()),
            Just("/api/v1/items/abc".to_string()),
            Just("/api/v2/items/xyz".to_string()),
            Just("/health".to_string()),
            Just("/unknown/route".to_string()),
        ],
        prop_oneof![
            2 => Just(None),
            1 => Just(Some("page=1".to_string())),
            1 => Just(Some("page=2".to_string())),
        ],
        prop_oneof![
            2 => Just(None),
            1 => Just(Some("api.alpha.test".to_string())),
            1 => Just(Some("sub.alpha.test".to_string())),
            1 => Just(Some("api.beta.test".to_string())),
            1 => Just(Some("other.example.org".to_string())),
        ],
        prop_oneof![
            2 => Just(None),
            1 => Just(Some("prod".to_string())),
            1 => Just(Some("staging".to_string())),
        ],
    )
}

/// `/a/:x/c` and `/a/b/:y` share `/a/b/c`; priority decides who answers, not
/// which route has the earlier literal.
#[test]
fn overlapping_parameter_routes_follow_precedence() {
    const ROUTES: [&str; 8] = [
        "/a/:x/c",
        "/a/b/:y",
        "/:q/b/c",
        "/a/:x/:z",
        "/a/b/:x",
        "/:a/:b/:c",
        "/a/:y",
        "/:p/b",
    ];
    const PATHS: [&str; 7] = [
        "/a/b/c", "/a/b/d", "/z/b/c", "/a/z/c", "/a/b", "/z/b", "/a/b/",
    ];
    const LEVELS: [[u32; 3]; 5] = [
        [100, 100, 100],
        [200, 100, 100],
        [100, 200, 100],
        [100, 100, 200],
        [100, 200, 300],
    ];
    let matcher = |route: &str| RequestMatcher {
        methods: smallvec::smallvec![Method::GET],
        url_patterns: smallvec::smallvec![
            UrlPattern::regex(&convert_express_to_regex(route)).unwrap()
        ],
        ..RequestMatcher::default()
    };
    for combination in 0..512usize {
        let routes = [combination % 8, combination / 8 % 8, combination / 64].map(|i| ROUTES[i]);
        for priorities in LEVELS {
            let registry = MockRegistry::isolated();
            for (index, (route, priority)) in routes.iter().zip(priorities).enumerate() {
                registry.add_mock(MockDefinition {
                    id: format!("m{index}").into(),
                    priority,
                    request: matcher(route),
                    response: ResponseGenerator::new(StatusCode::OK, BodySource::inline("{}")),
                    enabled: true,
                    once: false,
                    times: None,
                    chaos: None,
                    source_file: None,
                    scope: None,
                    request_transforms: None,
                    vars: None,
                    streaming: None,
                });
            }
            let sorted = registry.get_enabled_mocks();
            let engine = MockMatcher::new(registry);
            for path in PATHS {
                for query in [None, Some("next=/c")] {
                    let headers = HeaderMap::new();
                    let got = engine
                        .find_match(&Method::GET, path, query, &headers, None)
                        .map(|hit| hit.mock.id.to_string());
                    let want = naive_linear_match(&sorted, &Method::GET, path, query, &headers)
                        .map(|(id, _)| id);
                    assert_eq!(
                        got, want,
                        "{path}?{query:?} with {routes:?} at {priorities:?}"
                    );
                }
            }
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    #[test]
    fn routing_snapshot_three_tier_matches_naive_linear_loop(
        specs in (1usize..12usize).prop_flat_map(|n| {
            (0..n).map(arb_spec_mock).collect::<Vec<_>>()
        }),
        requests in prop::collection::vec(arb_request(), 1..12),
    ) {
        let registry = MockRegistry::isolated();
        for spec in &specs {
            registry.add_mock(build_mock_def(spec));
        }
        let matcher = MockMatcher::new(registry.clone());
        let sorted = registry.get_enabled_mocks();

        for (method, path, query, host, env_hdr) in &requests {
            let mut headers = HeaderMap::new();
            if let Some(h) = host {
                headers.insert(http::header::HOST, HeaderValue::from_str(h).unwrap());
            }
            if let Some(v) = env_hdr {
                headers.insert(
                    HeaderName::from_static("x-env"),
                    HeaderValue::from_str(v).unwrap(),
                );
            }

            let expected = naive_linear_match(&sorted, method, path, query.as_deref(), &headers);
            let actual = matcher
                .find_match(method, path, query.as_deref(), &headers, None)
                .map(|m| {
                    let caps: BTreeMap<String, String> = m.captures.into_iter().collect();
                    (m.mock.id.to_string(), caps)
                });

            prop_assert_eq!(actual, expected);
        }
    }
}

// ============================================================================
// 2. regex_to_matchit_route Equivalence Proof (Proptest)
// ============================================================================

#[derive(Debug, Clone)]
enum RouteSeg {
    Lit(String),
    Param(String),
}

fn arb_route_segments() -> impl Strategy<Value = Vec<RouteSeg>> {
    prop::collection::vec(
        prop_oneof![
            prop_oneof![
                Just("api".to_string()),
                Just("v1.0".to_string()),
                Just("items-list".to_string()),
                Just("users".to_string()),
                Just("sub_res".to_string()),
            ]
            .prop_map(RouteSeg::Lit),
            prop_oneof![
                Just("id".to_string()),
                Just("userId".to_string()),
                Just("slug".to_string()),
                Just("item_id".to_string()),
            ]
            .prop_map(RouteSeg::Param),
        ],
        1..5,
    )
}

fn arb_candidate_path() -> impl Strategy<Value = String> {
    prop::collection::vec(
        prop_oneof![
            Just("api".to_string()),
            Just("v1.0".to_string()),
            Just("v1X0".to_string()),
            Just("items-list".to_string()),
            Just("users".to_string()),
            Just("sub_res".to_string()),
            Just("42".to_string()),
            Just("hello-world".to_string()),
            Just(String::new()),
        ],
        1..6,
    )
    .prop_map(|parts| format!("/{}", parts.join("/")))
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]

    #[test]
    fn regex_to_matchit_route_agrees_with_regex(
        segs in arb_route_segments(),
        paths in prop::collection::vec(arb_candidate_path(), 1..16),
    ) {
        // Deduplicate param names so the generated regex itself is valid.
        let mut seen_names = std::collections::HashSet::new();
        let mut regex_str = String::from("^");
        let mut param_names = Vec::new();
        for (i, seg) in segs.iter().enumerate() {
            regex_str.push('/');
            match seg {
                RouteSeg::Lit(s) => regex_str.push_str(&regex::escape(s)),
                RouteSeg::Param(name) => {
                    let unique = if seen_names.insert(name.clone()) {
                        name.clone()
                    } else {
                        let alt = format!("{name}_{i}");
                        seen_names.insert(alt.clone());
                        alt
                    };
                    param_names.push(unique.clone());
                    let _ = write!(regex_str, "(?P<{unique}>[^/]+)");
                }
            }
        }
        regex_str.push('$');

        let Some(matchit_route) = regex_to_matchit_route(&regex_str) else {
            // Only static (0-param) routes should be declined here.
            prop_assert!(param_names.is_empty());
            return Ok(());
        };

        let re = regex::Regex::new(&regex_str).unwrap();
        let mut router = matchit::Router::new();
        router.insert(matchit_route, ()).unwrap();

        for path in &paths {
            let re_caps = re.captures(path).map(|c| {
                let mut map = BTreeMap::new();
                for name in &param_names {
                    if let Some(m) = c.name(name) {
                        map.insert(name.clone(), m.as_str().to_string());
                    }
                }
                map
            });
            let matchit_caps = router.at(path).ok().map(|matched| {
                matched
                    .params
                    .iter()
                    .map(|(k, v)| (k.to_string(), v.to_string()))
                    .collect::<BTreeMap<String, String>>()
            });
            prop_assert_eq!(matchit_caps, re_caps, "regex={} path={}", regex_str, path);
        }
    }
}

// ============================================================================
// 3. looks_like_response_envelope Equivalence Proof (Proptest)
// ============================================================================

fn reference_is_envelope(raw: &str) -> bool {
    const KEYS: [&str; 3] = ["status", "headers", "body"];
    let Ok(Value::Object(map)) = serde_json::from_str::<Value>(raw) else {
        return false;
    };
    !map.is_empty() && map.keys().all(|k| KEYS.contains(&k.as_str()))
}

fn arb_envelope_key() -> impl Strategy<Value = String> {
    prop_oneof![
        Just("status".to_string()),
        Just("headers".to_string()),
        Just("body".to_string()),
        Just("data".to_string()),
        Just("error".to_string()),
        Just("statusCode".to_string()),
        Just(String::new()),
    ]
}

fn arb_json_leaf() -> impl Strategy<Value = Value> {
    prop_oneof![
        Just(Value::Null),
        any::<bool>().prop_map(Value::Bool),
        (-1000i64..1000i64).prop_map(Value::from),
        "[a-zA-Z0-9 _\\-\"\\\\]{0,12}".prop_map(Value::String),
        Just(json!({"nested": [1, true, "x"]})),
    ]
}

fn arb_candidate_json() -> impl Strategy<Value = String> {
    prop_oneof![
        // Random JSON objects with mix of envelope and non-envelope keys
        prop::collection::btree_map(arb_envelope_key(), arb_json_leaf(), 0..5).prop_map(|m| {
            let obj: serde_json::Map<String, Value> = m.into_iter().collect();
            serde_json::to_string(&Value::Object(obj)).unwrap()
        }),
        // Leading/trailing whitespace around JSON objects
        prop::collection::btree_map(arb_envelope_key(), arb_json_leaf(), 1..4).prop_map(|m| {
            let obj: serde_json::Map<String, Value> = m.into_iter().collect();
            format!(
                "  \n\t{}  \n",
                serde_json::to_string(&Value::Object(obj)).unwrap()
            )
        }),
        // Unicode-escaped envelope keys & malformed JSON
        prop_oneof![
            Just(r#"{"\u0073tatus": 200, "body": "ok"}"#.to_string()),
            Just(r#"{"\u0073tatus": 200, "extra": 1}"#.to_string()),
            Just(r#"{"status": 200"#.to_string()),
            Just(r#"{"status": 200} trailing"#.to_string()),
            Just(r#"{"status": 200}{"body": "x"}"#.to_string()),
            Just("[]".to_string()),
            Just("{}".to_string()),
            Just("null".to_string()),
            Just("\"status\"".to_string()),
            Just("{invalid}".to_string()),
        ],
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn looks_like_response_envelope_matches_serde_json(raw in arb_candidate_json()) {
        prop_assert_eq!(
            looks_like_response_envelope(&raw),
            reference_is_envelope(&raw),
            "mismatch on input: {:?}",
            raw
        );
    }
}

// ============================================================================
// 4. SplitMix64 & chaos.rs Safety Proofs (Proptest)
// ============================================================================

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn splitmix64_unit_interval_proof(seed in any::<u64>()) {
        let mut rng = SplitMix64::new(seed);
        for _ in 0..32 {
            let u = rng.next_f64();
            prop_assert!(u.is_finite());
            prop_assert!((0.0..1.0).contains(&u), "out of [0, 1): {}", u);
        }
    }

    #[test]
    fn sample_latency_bounds_and_panic_freedom(
        seed in any::<u64>(),
        a_ms in 0u64..100_000u64,
        b_ms in 0u64..100_000u64,
        cap_ms in prop::option::of(0u64..100_000u64),
    ) {
        let mut rng = SplitMix64::new(seed);
        let d_a = Duration::from_millis(a_ms);
        let d_b = Duration::from_millis(b_ms);
        let cap = cap_ms.map(Duration::from_millis);

        // Fixed
        prop_assert_eq!(sample_latency(LatencyModel::Fixed(d_a), &mut rng), d_a);

        // Uniform (handles both min <= max and min > max safely)
        let u = sample_latency(LatencyModel::Uniform { min: d_a, max: d_b }, &mut rng);
        if d_a <= d_b {
            prop_assert!(u >= d_a && u <= d_b);
        } else {
            prop_assert_eq!(u, d_a);
        }

        // Normal
        let n = sample_latency(
            LatencyModel::Normal { mean: d_a, stddev: d_b, max: cap },
            &mut rng,
        );
        if let Some(c) = cap {
            prop_assert!(n <= c);
        }

        // LogNormal
        let ln = sample_latency(
            LatencyModel::LogNormal { mean: d_a, stddev: d_b, max: cap },
            &mut rng,
        );
        if let Some(c) = cap {
            prop_assert!(ln <= c);
        }
    }

    #[test]
    fn truncated_len_always_bounded_including_non_finite(
        total in 0usize..1_000_000usize,
        after_bytes in prop::option::of(0usize..2_000_000usize),
        ratio_kind in 0u8..8u8,
        finite_ratio in -10.0f64..10.0f64,
    ) {
        let ratio = match ratio_kind {
            0 => None,
            1 => Some(f64::NAN),
            2 => Some(f64::INFINITY),
            3 => Some(f64::NEG_INFINITY),
            4 => Some(0.0),
            5 => Some(1.0),
            _ => Some(finite_ratio),
        };
        let len = truncated_len(total, after_bytes, ratio);
        prop_assert!(len <= total, "len {} > total {}", len, total);
    }

    #[test]
    fn corrupt_body_is_deterministic_and_panic_free(
        data in prop::collection::vec(any::<u8>(), 0..256),
        seed in any::<u64>(),
        flips in 0usize..32usize,
    ) {
        let bytes = Bytes::from(data);
        let a = corrupt_body(&bytes, CorruptMode::FlipBytes(flips), seed);
        let b = corrupt_body(&bytes, CorruptMode::FlipBytes(flips), seed);
        prop_assert_eq!(a.len(), bytes.len());
        prop_assert_eq!(a, b);

        let j1 = corrupt_body(&bytes, CorruptMode::InvalidJson, seed);
        let j2 = corrupt_body(&bytes, CorruptMode::InvalidJson, seed);
        prop_assert_eq!(j1, j2);
    }
}

// ============================================================================
// 5. Concurrency & Protocol Regression Proofs
// ============================================================================

#[test]
fn concurrent_machines_fire_allows_strictly_one_transition() {
    let state = |name: &str, on: &[(&str, &str)]| State {
        name: name.into(),
        weight: 1.0,
        empty: Vec::new(),
        on: on
            .iter()
            .map(|(event, target)| Edge {
                event: (*event).into(),
                target: (*target).into(),
                guard: None,
            })
            .collect(),
        after: Vec::new(),
    };

    let machines = Arc::new(Machines::new([(
        "order".into(),
        Machine::new(vec![
            state("created", &[("pay", "paid"), ("cancel", "cancelled")]),
            state("paid", &[("ship", "shipped")]),
            state("shipped", &[]),
            state("cancelled", &[]),
        ]),
    )]));

    for round in 0..50 {
        let key = format!("order-{round}");
        let threads = 16usize;
        let barrier = Arc::new(Barrier::new(threads));
        let mut handles = Vec::with_capacity(threads);

        for t in 0..threads {
            let m = Arc::clone(&machines);
            let b = Arc::clone(&barrier);
            let k = key.clone();
            handles.push(std::thread::spawn(move || {
                let event = if t % 2 == 0 { "pay" } else { "cancel" };
                b.wait();
                m.fire("order", &k, event, |_| true)
            }));
        }

        let moved_count = handles
            .into_iter()
            .map(|h| h.join().unwrap())
            .filter(|res| matches!(res, Fired::Moved { .. }))
            .count();

        assert_eq!(
            moved_count, 1,
            "round {round}: strictly one concurrent pay/cancel may succeed, got {moved_count}"
        );
    }
}

fn build_order_store() -> Arc<EntityStore> {
    let mut graph = EntityGraph::new();
    let order_machine = Machine::new(vec![
        State {
            name: "paid".into(),
            weight: 1.0,
            empty: Vec::new(),
            on: vec![
                Edge {
                    event: "ship".into(),
                    target: "shipped".into(),
                    guard: None,
                },
                Edge {
                    event: "refund".into(),
                    target: "refunded".into(),
                    guard: None,
                },
            ],
            after: Vec::new(),
        },
        State {
            name: "shipped".into(),
            weight: 0.0,
            empty: Vec::new(),
            on: Vec::new(),
            after: Vec::new(),
        },
        State {
            name: "refunded".into(),
            weight: 0.0,
            empty: Vec::new(),
            on: Vec::new(),
            after: Vec::new(),
        },
    ]);

    let mut fields = vec![
        FieldDef::new(
            "id",
            ValueSpec::Scalar(Scalar::new(ScalarKind::String)),
            false,
        ),
        FieldDef::new(
            "status",
            ValueSpec::Lifecycle(Box::new(order_machine)),
            false,
        ),
    ];
    for i in 0..16 {
        fields.push(FieldDef::new(
            format!("f{i}"),
            ValueSpec::Scalar(Scalar::new(ScalarKind::String)),
            true,
        ));
    }

    let mut entity = EntityType::new(
        "Order",
        CompositeKey::single("id"),
        Provenance::new(Rule::GraphQLSchema, "test"),
    );
    entity.fields = fields;
    entity.seed_count = Some(4);
    graph.insert(entity);

    Arc::new(EntityStore::new(Arc::new(graph), StoreConfig::seeded(42)))
}

#[test]
fn concurrent_entity_store_patch_preserves_fields_and_blocks_lifecycle_fork() {
    let store = build_order_store();
    let key = store.keys("Order")[0].clone();

    // 1. Non-overlapping concurrent patches must preserve all 16 fields (no lost updates).
    let threads = 16usize;
    let barrier = Arc::new(Barrier::new(threads));
    let handles: Vec<_> = (0..threads)
        .map(|i| {
            let s = Arc::clone(&store);
            let k = key.clone();
            let b = Arc::clone(&barrier);
            std::thread::spawn(move || {
                let mut obj = serde_json::Map::new();
                obj.insert(format!("f{i}"), Value::String(format!("val-{i}")));
                b.wait();
                s.apply(
                    "Order",
                    Mutation::Patch {
                        key: k,
                        values: Value::Object(obj),
                    },
                )
                .unwrap();
            })
        })
        .collect();
    for h in handles {
        h.join().unwrap();
    }

    let record = store.get("Order", &key).unwrap();
    for i in 0..threads {
        assert_eq!(
            record.get(&format!("f{i}")).and_then(Value::as_str),
            Some(format!("val-{i}").as_str()),
            "lost update on field f{i}"
        );
    }

    // 2. Mutually exclusive lifecycle transitions (`paid -> shipped` vs `paid -> refunded`):
    //    strictly one thread may succeed!
    for round in 0..20 {
        let created = store
            .apply(
                "Order",
                Mutation::Insert {
                    values: json!({ "id": format!("ord-{round}"), "status": "paid" }),
                },
            )
            .unwrap();
        let rec_key = match created {
            ferrimock::core::world::store::Written::Created(r) => r.key,
            _ => panic!("expected Created"),
        };

        let barrier = Arc::new(Barrier::new(threads));
        let handles: Vec<_> = (0..threads)
            .map(|t| {
                let s = Arc::clone(&store);
                let k = rec_key.clone();
                let b = Arc::clone(&barrier);
                std::thread::spawn(move || {
                    let target = if t % 2 == 0 { "shipped" } else { "refunded" };
                    b.wait();
                    s.apply(
                        "Order",
                        Mutation::Patch {
                            key: k,
                            values: json!({ "status": target }),
                        },
                    )
                })
            })
            .collect();

        let ok_count = handles.into_iter().flat_map(|h| h.join().unwrap()).count();
        assert_eq!(
            ok_count, 1,
            "round {round}: strictly one lifecycle fork may succeed, got {ok_count}"
        );
    }
}

#[test]
fn concurrent_entity_store_insert_has_no_visibility_window() {
    let store = build_order_store();
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));

    let reader_store = Arc::clone(&store);
    let reader_stop = Arc::clone(&stop);
    let reader = std::thread::spawn(move || {
        while !reader_stop.load(std::sync::atomic::Ordering::Acquire) {
            for key in reader_store.keys("Order") {
                assert!(
                    reader_store.get("Order", &key).is_some(),
                    "key {key} exposed by keys() before Delta::Created was readable"
                );
            }
        }
    });

    let writers: Vec<_> = (0..4)
        .map(|w| {
            let s = Arc::clone(&store);
            std::thread::spawn(move || {
                for i in 0..32 {
                    let _ = s.apply(
                        "Order",
                        Mutation::Insert {
                            values: json!({ "id": format!("w{w}-{i}"), "status": "paid" }),
                        },
                    );
                }
            })
        })
        .collect();

    for w in writers {
        w.join().unwrap();
    }
    stop.store(true, std::sync::atomic::Ordering::Release);
    reader.join().unwrap();
}

#[test]
fn doctor_catches_disconnected_cycle_as_unreachable() {
    let state = |name: &str, on: &[(&str, &str)]| State {
        name: name.into(),
        weight: 1.0,
        empty: Vec::new(),
        on: on
            .iter()
            .map(|(event, target)| Edge {
                event: (*event).into(),
                target: (*target).into(),
                guard: None,
            })
            .collect(),
        after: Vec::new(),
    };

    let machine = Machine::new(vec![
        state("created", &[("pay", "paid")]),
        state("paid", &[]),
        // Disconnected cycle: both have in-degree 1, neither reachable from `created`!
        state("orphan_a", &[("flip", "orphan_b")]),
        state("orphan_b", &[("flop", "orphan_a")]),
    ]);

    let mut graph = EntityGraph::new();
    let mut entity = EntityType::new(
        "Order",
        CompositeKey::single("id"),
        Provenance::new(Rule::GraphQLSchema, "test"),
    );
    entity.fields = vec![
        FieldDef::new(
            "id",
            ValueSpec::Scalar(Scalar::new(ScalarKind::String)),
            false,
        ),
        FieldDef::new("status", ValueSpec::Lifecycle(Box::new(machine)), false),
    ];
    entity.seed_count = Some(5);
    graph.insert(entity);
    let store = EntityStore::new(Arc::new(graph), StoreConfig::seeded(1));
    let report = doctor::examine(&store);

    let unreachable: Vec<&str> = report
        .findings
        .iter()
        .filter(|f| f.check == Check::UnreachableState)
        .map(|f| f.subject.as_str())
        .collect();

    assert!(
        unreachable.contains(&"Order.status.orphan_a"),
        "expected orphan_a unreachable, got {unreachable:?}"
    );
    assert!(
        unreachable.contains(&"Order.status.orphan_b"),
        "expected orphan_b unreachable, got {unreachable:?}"
    );
    assert!(!unreachable.contains(&"Order.status.created"));
    assert!(!unreachable.contains(&"Order.status.paid"));
}

#[test]
fn times_budget_concurrent_exact_claim_refund_clamp_and_stale_snapshot_safety() {
    let registry = Arc::new(MockRegistry::isolated());
    let make_limited = |times: u32| MockDefinition {
        id: LeanString::from("limited"),
        priority: 100,
        enabled: true,
        once: false,
        times: Some(times),
        chaos: None,
        scope: None,
        source_file: None,
        request_transforms: None,
        request: RequestMatcher {
            methods: smallvec::smallvec![Method::GET],
            host: None,
            url_patterns: smallvec::smallvec![UrlPattern::Exact("/limited".to_string())],
            header_matchers: smallvec::SmallVec::new(),
            query_matchers: smallvec::SmallVec::new(),
            body_matcher: None,
            graphql_matcher: None,
            #[cfg(feature = "mcp")]
            mcp_matcher: None,
            ai_matcher: None,
        },
        response: ResponseGenerator::new(StatusCode::OK, BodySource::inline("ok")),
        vars: None,
        streaming: None,
    };

    // 1. Under 16 concurrent threads, `times: Some(3)` fires strictly 3 times.
    registry.add_mock(make_limited(3));
    let matcher = Arc::new(MockMatcher::new((*registry).clone()));
    let threads = 16usize;
    let barrier = Arc::new(Barrier::new(threads));
    let handles: Vec<_> = (0..threads)
        .map(|_| {
            let m = Arc::clone(&matcher);
            let b = Arc::clone(&barrier);
            std::thread::spawn(move || {
                b.wait();
                m.find_match(&Method::GET, "/limited", None, &HeaderMap::new(), None)
                    .is_some()
            })
        })
        .collect();
    let hits = handles
        .into_iter()
        .map(|h| h.join().unwrap())
        .filter(|matched| *matched)
        .count();
    assert_eq!(hits, 3, "times: Some(3) must fire strictly 3 times");
    assert_eq!(registry.remaining_uses("limited"), Some(0));

    // 2. Repeated `refund_use` must clamp at `effective_times()` (3), never 4+.
    for _ in 0..10 {
        registry.refund_use("limited");
    }
    assert_eq!(
        registry.remaining_uses("limited"),
        Some(3),
        "refund_use must clamp to effective_times()"
    );

    // 3. Stale-snapshot replacement safety: replacing `limited` mid-flight keeps
    //    the replacement enabled with its fresh budget.
    registry.add_mock(make_limited(1));
    assert!(
        matcher
            .find_match(&Method::GET, "/limited", None, &HeaderMap::new(), None)
            .is_some()
    );
    registry.add_mock(make_limited(2));
    assert_eq!(registry.remaining_uses("limited"), Some(2));
    assert!(registry.get_mock("limited").unwrap().enabled);
}

#[cfg(feature = "spec")]
mod spec_protocol_proofs {
    use super::*;

    async fn load_notes_rest(behaviour_yaml: &str, key_field: &str) -> Arc<MockRegistry> {
        let dir = tempfile::tempdir().unwrap();
        let openapi = format!(
            r##"openapi: 3.1.0
info:
  title: Notes
  version: "1.0"
paths:
  /notes:
    get:
      operationId: listNotes
      responses:
        "200":
          description: ok
          content:
            application/json:
              schema:
                type: object
                properties:
                  items:
                    type: array
                    items:
                      $ref: "#/components/schemas/Note"
                  total:
                    type: integer
    post:
      operationId: createNote
      requestBody:
        content:
          application/json:
            schema:
              $ref: "#/components/schemas/Note"
      responses:
        "201":
          description: created
          content:
            application/json:
              schema:
                $ref: "#/components/schemas/Note"
  /notes/{{{key_field}}}:
    get:
      operationId: getNote
      parameters:
        - name: {key_field}
          in: path
          required: true
          schema:
            type: string
      responses:
        "200":
          description: ok
          content:
            application/json:
              schema:
                $ref: "#/components/schemas/Note"
    put:
      operationId: replaceNote
      parameters:
        - name: {key_field}
          in: path
          required: true
          schema:
            type: string
      requestBody:
        content:
          application/json:
            schema:
              $ref: "#/components/schemas/Note"
      responses:
        "200":
          description: ok
          content:
            application/json:
              schema:
                $ref: "#/components/schemas/Note"
components:
  schemas:
    Note:
      type: object
      required: [{key_field}, title]
      properties:
        {key_field}:
          type: string
        title:
          type: string
"##
        );
        std::fs::write(dir.path().join("notes.openapi.yaml"), openapi).unwrap();

        let collection = format!(
            r"name: notes
world:
  schemas:
    - notes.openapi.yaml
  seed: 7
  counts:
    Note: 10
mocks:
  - id: rest-notes
    match:
      url: /
    serve:
      protocol: rest
      schema: notes.openapi.yaml
      behaviour: {{ {behaviour_yaml} }}
"
        );
        std::fs::write(dir.path().join("notes.yaml"), collection).unwrap();

        let registry = Arc::new(MockRegistry::isolated());
        registry.load_from_directory(dir.path()).await.unwrap();
        registry
    }

    async fn call_rest(
        registry: &Arc<MockRegistry>,
        method: Method,
        path: &str,
        query: Option<&str>,
        headers: HeaderMap,
        body: Option<&str>,
    ) -> (StatusCode, Value, HeaderMap) {
        let matcher = MockMatcher::new((**registry).clone());
        let matched = matcher
            .find_match(&method, path, query, &headers, body.map(str::as_bytes))
            .expect("mock matched");
        let resp = matched
            .mock
            .response
            .generate_dynamic(
                method.as_str(),
                path,
                query,
                &headers,
                body.map(str::as_bytes),
                matched.captures,
                None,
            )
            .await
            .unwrap();
        let status = resp.status.unwrap_or(StatusCode::OK);
        let mut out_headers = HeaderMap::new();
        if let Some(hmap) = resp.headers {
            for (k, v) in hmap {
                if let (Ok(hn), Ok(hv)) = (
                    HeaderName::from_bytes(k.as_bytes()),
                    HeaderValue::from_str(&v),
                ) {
                    out_headers.insert(hn, hv);
                }
            }
        }
        let json_val = serde_json::from_slice(&resp.body).unwrap_or(Value::Null);
        (status, json_val, out_headers)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_idempotency_key_creates_strictly_once_and_rejects_mismatch() {
        let registry = load_notes_rest("idempotency: true", "id").await;
        let initial_count = registry.world().count("Note");

        let tasks = 16usize;
        let barrier = Arc::new(tokio::sync::Barrier::new(tasks));
        let mut handles = Vec::with_capacity(tasks);
        for _ in 0..tasks {
            let reg = Arc::clone(&registry);
            let b = Arc::clone(&barrier);
            handles.push(tokio::spawn(async move {
                let mut hdrs = HeaderMap::new();
                hdrs.insert(
                    HeaderName::from_static("idempotency-key"),
                    HeaderValue::from_static("race-key-1"),
                );
                b.wait().await;
                call_rest(
                    &reg,
                    Method::POST,
                    "/notes",
                    None,
                    hdrs,
                    Some(r#"{"title":"Exactly Once"}"#),
                )
                .await
            }));
        }

        let mut ids = Vec::new();
        for h in handles {
            let (status, body, _) = h.await.unwrap();
            assert_eq!(status, StatusCode::CREATED);
            ids.push(body["id"].as_str().unwrap().to_string());
        }

        assert_eq!(
            registry.world().count("Note"),
            initial_count + 1,
            "16 concurrent POSTs with same Idempotency-Key must create strictly 1 Note"
        );
        for id in &ids {
            assert_eq!(
                id, &ids[0],
                "all concurrent callers must receive the exact same ID"
            );
        }

        // Same key with DIFFERENT payload must return 422 Unprocessable Entity!
        let mut mismatch_hdrs = HeaderMap::new();
        mismatch_hdrs.insert(
            HeaderName::from_static("idempotency-key"),
            HeaderValue::from_static("race-key-1"),
        );
        let (status, _, _) = call_rest(
            &registry,
            Method::POST,
            "/notes",
            None,
            mismatch_hdrs,
            Some(r#"{"title":"Different Payload"}"#),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_if_match_cas_allows_strictly_one_update() {
        let registry = load_notes_rest("conditional: true", "id").await;

        let (_, list_body, _) = call_rest(
            &registry,
            Method::GET,
            "/notes",
            None,
            HeaderMap::new(),
            None,
        )
        .await;
        let id = list_body["items"][0]["id"].as_str().unwrap().to_string();
        let item_path = format!("/notes/{id}");

        let (get_status, _, get_headers) = call_rest(
            &registry,
            Method::GET,
            &item_path,
            None,
            HeaderMap::new(),
            None,
        )
        .await;
        assert_eq!(get_status, StatusCode::OK);
        let etag = get_headers
            .get("etag")
            .expect("conditional GET returns ETag")
            .to_str()
            .unwrap()
            .to_string();

        let tasks = 16usize;
        let barrier = Arc::new(tokio::sync::Barrier::new(tasks));
        let mut handles = Vec::with_capacity(tasks);
        for i in 0..tasks {
            let reg = Arc::clone(&registry);
            let b = Arc::clone(&barrier);
            let path = item_path.clone();
            let tag = etag.clone();
            handles.push(tokio::spawn(async move {
                let mut hdrs = HeaderMap::new();
                hdrs.insert(
                    HeaderName::from_static("if-match"),
                    HeaderValue::from_str(&tag).unwrap(),
                );
                let payload = format!(r#"{{"title":"winner-{i}"}}"#);
                b.wait().await;
                call_rest(&reg, Method::PUT, &path, None, hdrs, Some(&payload)).await
            }));
        }

        let mut ok_count = 0usize;
        let mut precond_count = 0usize;
        for h in handles {
            let (status, _, _) = h.await.unwrap();
            match status {
                StatusCode::OK => ok_count += 1,
                StatusCode::PRECONDITION_FAILED => precond_count += 1,
                other => panic!("unexpected status {other}"),
            }
        }
        assert_eq!(ok_count, 1, "strictly 1 concurrent PUT may succeed");
        assert_eq!(precond_count, tasks - 1, "all other 15 must return 412");
    }

    #[tokio::test]
    async fn replica_lag_uses_declared_primary_key_and_adjusts_cross_page_total() {
        let registry = load_notes_rest("replica_lag: 2", "slug").await;

        // Baseline: 10 seeded notes.
        let (_, before, _) = call_rest(
            &registry,
            Method::GET,
            "/notes",
            Some("limit=5&offset=0"),
            HeaderMap::new(),
            None,
        )
        .await;
        assert_eq!(before["total"].as_u64(), Some(10));

        // Create 1 fresh note (sits at offset 10, NOT on page 1!).
        let (status, created, _) = call_rest(
            &registry,
            Method::POST,
            "/notes",
            None,
            HeaderMap::new(),
            Some(r#"{"slug":"fresh-slug","title":"Fresh"}"#),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(created["slug"].as_str(), Some("fresh-slug"));

        // Page 1 (limit=5) must STILL report total == 10 (not 11!), because the
        // lag-hidden record on page 3 is not yet visible on the lagging replica.
        let (_, page1, _) = call_rest(
            &registry,
            Method::GET,
            "/notes",
            Some("limit=5&offset=0"),
            HeaderMap::new(),
            None,
        )
        .await;
        assert_eq!(
            page1["total"].as_u64(),
            Some(10),
            "total must subtract lag-hidden records across the entity, not just on current page"
        );

        // Full list (limit=50) must hold back `fresh-slug` using the declared `slug` key!
        let (_, full, _) = call_rest(
            &registry,
            Method::GET,
            "/notes",
            Some("limit=50&offset=0"),
            HeaderMap::new(),
            None,
        )
        .await;
        let items = full["items"].as_array().unwrap();
        assert!(
            !items
                .iter()
                .any(|n| n["slug"].as_str() == Some("fresh-slug")),
            "fresh-slug must be hidden by replica_lag using declared primary key `slug`"
        );
        assert_eq!(full["total"].as_u64(), Some(10));
    }
}

#[cfg(feature = "mcp")]
mod mcp_protocol_proofs {
    use super::*;
    use ferrimock::mcp::{McpSession, McpTaskCancelError, McpTaskState, McpTaskStatus};
    use ferrimock::types::SseMessage;

    #[test]
    fn mcp_sse_sequence_is_strictly_monotonic_under_concurrent_broadcasts() {
        let session = Arc::new(McpSession::new(
            "sess-1".to_string(),
            "2025-11-25".to_string(),
            512,
        ));
        let mut rx = session.broadcast_tx.subscribe();

        let threads = 16usize;
        let per_thread = 16usize;
        let total = threads * per_thread;
        let barrier = Arc::new(Barrier::new(threads));

        let handles: Vec<_> = (0..threads)
            .map(|t| {
                let s = Arc::clone(&session);
                let b = Arc::clone(&barrier);
                std::thread::spawn(move || {
                    b.wait();
                    for i in 0..per_thread {
                        let _ = s.record_and_broadcast(SseMessage {
                            id: None,
                            event: Some("message".to_string()),
                            data: format!("t{t}-{i}"),
                            retry: None,
                        });
                    }
                })
            })
            .collect();

        for h in handles {
            h.join().unwrap();
        }

        // Verify broadcast channel received strictly monotonic 1..=total
        let mut prev = 0u64;
        for _ in 0..total {
            let (seq, msg) = rx.try_recv().expect("all events delivered");
            assert_eq!(
                seq,
                prev + 1,
                "broadcast order inverted: {seq} after {prev}"
            );
            assert_eq!(msg.id.as_deref(), Some(seq.to_string().as_str()));
            prev = seq;
        }

        // Verify replay ring also holds strictly monotonic 1..=total
        let ring_events = session.events_since(0);
        assert_eq!(ring_events.len(), total);
        for (idx, (seq, _)) in ring_events.iter().enumerate() {
            assert_eq!(*seq, (idx + 1) as u64);
        }
    }

    #[test]
    fn mcp_task_cancel_enforces_terminal_immutability_and_session_initialized_flag() {
        let session = McpSession::new("sess-2".to_string(), "2025-11-25".to_string(), 64);
        assert!(!session.is_initialized());
        session.mark_initialized();
        assert!(session.is_initialized());

        let make_task = |id: &str, status: McpTaskStatus| McpTaskState {
            task_id: id.to_string(),
            status,
            status_message: None,
            created_at: "2026-01-01T00:00:00Z".to_string(),
            last_updated_at: "2026-01-01T00:00:00Z".to_string(),
            ttl: None,
            poll_interval: None,
            result: None,
        };

        session
            .tasks
            .insert(make_task("t-work", McpTaskStatus::Working));
        session
            .tasks
            .insert(make_task("t-done", McpTaskStatus::Completed));
        session
            .tasks
            .insert(make_task("t-fail", McpTaskStatus::Failed));

        // Working -> Cancelled succeeds
        let cancelled = session.tasks.cancel("t-work").unwrap();
        assert_eq!(cancelled.status, McpTaskStatus::Cancelled);

        // Second cancel on already-Cancelled fails with AlreadyTerminal
        assert_eq!(
            session.tasks.cancel("t-work"),
            Err(McpTaskCancelError::AlreadyTerminal(
                McpTaskStatus::Cancelled
            ))
        );

        // Completed and Failed remain immutable!
        assert_eq!(
            session.tasks.cancel("t-done"),
            Err(McpTaskCancelError::AlreadyTerminal(
                McpTaskStatus::Completed
            ))
        );
        assert_eq!(
            session.tasks.get("t-done").unwrap().status,
            McpTaskStatus::Completed
        );
        assert_eq!(
            session.tasks.cancel("t-fail"),
            Err(McpTaskCancelError::AlreadyTerminal(McpTaskStatus::Failed))
        );
        assert_eq!(
            session.tasks.get("t-fail").unwrap().status,
            McpTaskStatus::Failed
        );

        assert_eq!(
            session.tasks.cancel("t-missing"),
            Err(McpTaskCancelError::NotFound)
        );
    }

    #[cfg(feature = "spec")]
    #[tokio::test]
    async fn mcp_strict_validation_enforces_draft_2020_12_schema() {
        let yaml = r#"
mocks:
  - id: mcp-server
    match:
      url: /mcp
    serve:
      protocol: mcp
      behaviour:
        validate: strict
      mcp:
        server_name: test-mcp
        sessions:
          required: false
        tools:
          - name: create_widget
            description: Create a widget
            inputSchema:
              type: object
              additionalProperties: false
              required: [count, code]
              properties:
                count:
                  type: integer
                  minimum: 1
                  maximum: 10
                code:
                  type: string
                  pattern: "^[A-Z]{3}$"
            response:
              content:
                - type: text
                  text: "created"
"#;
        let registry = MockRegistry::isolated();
        registry.load_yaml_str(yaml).await.unwrap();
        let matcher = MockMatcher::new(registry.clone());

        let call_tool = |args: Value| {
            let m = &matcher;
            async move {
                let body = json!({
                    "jsonrpc": "2.0",
                    "id": 1,
                    "method": "tools/call",
                    "params": {
                        "name": "create_widget",
                        "arguments": args
                    }
                })
                .to_string();
                let mut hdrs = HeaderMap::new();
                hdrs.insert(
                    http::header::ACCEPT,
                    HeaderValue::from_static("application/json"),
                );
                let matched = m
                    .find_match(&Method::POST, "/mcp", None, &hdrs, Some(body.as_bytes()))
                    .expect("mcp tool matched");
                let ferrimock::types::StreamingResponse::DynamicStream(stream_fn) =
                    matched.mock.streaming.as_ref().expect("streaming handler")
                else {
                    panic!("expected DynamicStream handler");
                };
                let ctx = ferrimock::types::RequestContext {
                    method: "POST".to_string(),
                    uri: "/mcp".to_string(),
                    path: "/mcp".to_string(),
                    headers: std::iter::once((
                        "accept".to_string(),
                        "application/json".to_string(),
                    ))
                    .collect(),
                    query: FxHashMap::default(),
                    body: Some(body.clone()),
                    body_bytes: Some(Bytes::from(body.clone())),
                    body_json: serde_json::from_str(&body).ok(),
                    captures: matched.captures,
                    vars: None,
                };
                match stream_fn(ctx).await.unwrap() {
                    ferrimock::types::DynamicStreamOutcome::Buffered(resp) => {
                        serde_json::from_slice::<Value>(&resp.body).unwrap()
                    }
                    ferrimock::types::DynamicStreamOutcome::Sse { .. } => {
                        panic!("expected buffered JSON-RPC response")
                    }
                }
            }
        };

        // Valid input passes
        let ok = call_tool(json!({ "count": 5, "code": "ABC" })).await;
        assert!(ok.get("result").is_some(), "expected result, got {ok}");

        // Numeric bound violation (`minimum: 1`) rejected by Draft 2020-12 validator
        let bad_min = call_tool(json!({ "count": 0, "code": "ABC" })).await;
        assert_eq!(bad_min["error"]["code"].as_i64(), Some(-32602));

        // Regex `pattern` violation rejected
        let bad_pat = call_tool(json!({ "count": 5, "code": "bad" })).await;
        assert_eq!(bad_pat["error"]["code"].as_i64(), Some(-32602));

        // `additionalProperties: false` violation rejected
        let bad_extra = call_tool(json!({ "count": 5, "code": "ABC", "extra": true })).await;
        assert_eq!(bad_extra["error"]["code"].as_i64(), Some(-32602));
    }
}

// ============================================================================
// 6. validation.rs Soundness & Precision Regression Proofs
// ============================================================================

async fn has_overlap_warning(yaml: &str) -> bool {
    let config = MockCollectionConfig::from_yaml(yaml).unwrap();
    let result = MockValidator::new().validate_config(&config, None).await;
    result
        .warnings
        .iter()
        .any(|w| w.warning_type == WarningType::OverlappingPatterns)
}

#[tokio::test]
async fn validation_fixes_all_six_soundness_and_precision_bugs() {
    // 1a. Inverted JsonPath bug: DIFFERENT paths CAN match the same object -> MUST warn!
    let diff_jsonpath = r#"
mocks:
  - id: role-admin
    match:
      methods: [POST]
      url: /api/check
      body:
        "$.role": "admin"
    response:
      status: 200
  - id: tier-pro
    match:
      methods: [POST]
      url: /api/check
      body:
        "$.tier": "pro"
    response:
      status: 200
"#;
    assert!(
        has_overlap_warning(diff_jsonpath).await,
        "different JSONPaths can match the same payload and MUST report overlap"
    );

    // 1b. Same JsonPath with DIFFERENT values -> disjoint, NO warning!
    let same_jsonpath_diff_val = r#"
mocks:
  - id: role-admin
    match:
      methods: [POST]
      url: /api/check
      body:
        "$.role": "admin"
    response:
      status: 200
  - id: role-user
    match:
      methods: [POST]
      url: /api/check
      body:
        "$.role": "user"
    response:
      status: 200
"#;
    assert!(
        !has_overlap_warning(same_jsonpath_diff_val).await,
        "same JSONPath with disjoint values must NOT warn"
    );

    // 2. MCP `~regex` argument vs matching exact string -> MUST warn!
    #[cfg(feature = "mcp")]
    {
        let mcp_regex_overlap = r#"
mocks:
  - id: mcp-re
    match:
      methods: [POST]
      url: /mcp
      mcp:
        tool: deploy
        arguments:
          env: "~^prod"
    response:
      status: 200
  - id: mcp-exact
    match:
      methods: [POST]
      url: /mcp
      mcp:
        tool: deploy
        arguments:
          env: "prod"
    response:
      status: 200
"#;
        assert!(
            has_overlap_warning(mcp_regex_overlap).await,
            "MCP `~^prod` and `prod` overlap and MUST warn"
        );
    }

    // 3. Distinct Express routes (`/users/:id` vs `/posts/:id`) -> NO false warning!
    let express_disjoint = r"
mocks:
  - id: get-user
    match:
      methods: [GET]
      url: /users/:id
    response:
      status: 200
  - id: get-post
    match:
      methods: [GET]
      url: /posts/:id
    response:
      status: 200
";
    assert!(
        !has_overlap_warning(express_disjoint).await,
        "distinct Express routes /users/:id and /posts/:id must NOT falsely warn"
    );

    // 4a. Higher-priority `times: 2` over unlimited fallback -> intentional sequence, NO warning!
    let times_over_unlimited = r"
mocks:
  - id: first-two
    priority: 100
    times: 2
    match:
      methods: [GET]
      url: /flaky
    response:
      status: 503
  - id: then-ok
    priority: 50
    match:
      methods: [GET]
      url: /flaky
    response:
      status: 200
";
    assert!(
        !has_overlap_warning(times_over_unlimited).await,
        "higher-priority `times: 2` retiring into fallback must NOT warn"
    );

    // 4b. Unlimited higher-priority mock shadowing a lower-priority `once` mock -> MUST warn!
    let unlimited_over_once = r"
mocks:
  - id: catch-all
    priority: 100
    match:
      methods: [GET]
      url: /flaky
    response:
      status: 200
  - id: dead-once
    priority: 50
    once: true
    match:
      methods: [GET]
      url: /flaky
    response:
      status: 503
";
    assert!(
        has_overlap_warning(unlimited_over_once).await,
        "unlimited higher-priority mock shadowing lower-priority `once` MUST warn"
    );

    // 5. Disjoint wildcard hosts (`*.stripe.com` vs `api.github.com` and `*.stripe.com` vs `*.github.com`) -> NO warning!
    let host_wc_vs_exact = r#"
mocks:
  - id: stripe-wc
    match:
      methods: [GET]
      host: "*.stripe.com"
      url: /v1/charges
    response:
      status: 200
  - id: github-exact
    match:
      methods: [GET]
      host: "api.github.com"
      url: /v1/charges
    response:
      status: 200
"#;
    assert!(
        !has_overlap_warning(host_wc_vs_exact).await,
        "*.stripe.com vs api.github.com must NOT warn"
    );

    let host_wc_vs_wc = r#"
mocks:
  - id: stripe-wc
    match:
      methods: [GET]
      host: "*.stripe.com"
      url: /v1/charges
    response:
      status: 200
  - id: github-wc
    match:
      methods: [GET]
      host: "*.github.com"
      url: /v1/charges
    response:
      status: 200
"#;
    assert!(
        !has_overlap_warning(host_wc_vs_wc).await,
        "*.stripe.com vs *.github.com must NOT warn"
    );

    // Sanity check: `*.github.com` vs `api.github.com` DOES overlap -> MUST warn!
    let host_wc_overlap = r#"
mocks:
  - id: github-exact
    match:
      methods: [GET]
      host: "api.github.com"
      url: /v1/charges
    response:
      status: 200
  - id: github-wc
    match:
      methods: [GET]
      host: "*.github.com"
      url: /v1/charges
    response:
      status: 200
"#;
    assert!(
        has_overlap_warning(host_wc_overlap).await,
        "api.github.com vs *.github.com genuinely overlap and MUST warn"
    );

    // 6. Disjoint headers (`Exact` vs `Absent` and `^Bearer ` vs `^Basic `) -> NO warning!
    let header_disjoint = r#"
mocks:
  - id: bearer-auth
    match:
      methods: [GET]
      url: /secure
      headers:
        authorization: "~^Bearer "
    response:
      status: 200
  - id: basic-auth
    match:
      methods: [GET]
      url: /secure
      headers:
        authorization: "~^Basic "
    response:
      status: 200
  - id: no-auth
    match:
      methods: [GET]
      url: /secure
      headers:
        authorization: "!present"
    response:
      status: 401
"#;
    assert!(
        !has_overlap_warning(header_disjoint).await,
        "disjoint anchored header regexes and absent header must NOT warn"
    );
}

// ============================================================================
// 7. Declarative `invariants:` YAML AST & Registry Lifecycle
// ============================================================================

#[tokio::test]
async fn invariants_yaml_ast_roundtrips_formats_and_loads_into_registry() {
    let yaml = r#"name: order-invariants
mocks:
  - id: ping
    match:
      methods: [GET]
      url: /ping
    response:
      status: 200
invariants:
  - id: no-cancel-after-ship
    description: Orders cannot be cancelled once shipped
    machine: order
    never: "state == 'cancelled' after state == 'shipped'"
    terminal: [delivered, cancelled]
  - id: refund-requires-payment
    severity: warning
    on: "POST /api/orders/:id/refund"
    scope: ["origin", "path"]
    always: "body_json.amount > 0"
    precedes:
      before: pay
      target: refund
      within: 24h
  - id: mcp-audit-liveness
    mcp: true
    scope: session
    eventually:
      trigger: "tool == 'deploy'"
      target: "tool == 'audit_log'"
      within: 30s
    after: deploy
    forbid_until:
      elapsed: 5s
      event: rollback
"#;

    let parsed = MockCollectionConfig::from_yaml(yaml).unwrap();
    assert_eq!(parsed.invariants.len(), 3);
    assert_eq!(parsed.invariants[0].id.as_str(), "no-cancel-after-ship");
    assert_eq!(parsed.invariants[0].severity, InvariantSeverity::Error);
    assert_eq!(parsed.invariants[0].scope, InvariantScope::Default);
    assert_eq!(
        parsed.invariants[0].terminal,
        vec![LeanString::from("delivered"), LeanString::from("cancelled")]
    );
    assert_eq!(parsed.invariants[1].severity, InvariantSeverity::Warning);
    assert_eq!(
        parsed.invariants[1].scope,
        InvariantScope::Keys(vec![LeanString::from("origin"), LeanString::from("path")])
    );
    assert_eq!(
        parsed.invariants[1].precedes,
        Some(PrecedesRule {
            before: "pay".into(),
            target: "refund".into(),
            within: Some("24h".into()),
        })
    );
    assert!(parsed.invariants[2].mcp);
    assert_eq!(
        parsed.invariants[2].scope,
        InvariantScope::Key("session".into())
    );
    assert_eq!(
        parsed.invariants[2].eventually,
        Some(EventuallyRule {
            trigger: "tool == 'deploy'".into(),
            target: "tool == 'audit_log'".into(),
            within: Some("30s".into()),
        })
    );
    assert_eq!(
        parsed.invariants[2].forbid_until,
        Some(ForbidUntilRule {
            elapsed: "5s".into(),
            event: "rollback".into(),
        })
    );

    // YAML round-trip preserves all invariants identically.
    let reserialized = ferrimock::yaml::to_string(&parsed).unwrap();
    let reparsed = MockCollectionConfig::from_yaml(&reserialized).unwrap();
    assert_eq!(reparsed.invariants, parsed.invariants);

    // Registry loads invariants from YAML string and directory, and clears on `clear()`.
    let registry = MockRegistry::isolated();
    registry.load_yaml_str(yaml).await.unwrap();
    assert_eq!(registry.invariants(), parsed.invariants);

    registry.add_invariants([InvariantConfig {
        id: "programmatic".into(),
        description: None,
        severity: InvariantSeverity::Error,
        machine: None,
        on: None,
        mcp: false,
        scope: InvariantScope::Default,
        never: Some("status == 500".into()),
        always: None,
        precedes: None,
        eventually: None,
        terminal: Vec::new(),
        after: None,
        forbid_until: None,
    }]);
    assert_eq!(registry.invariants().len(), 4);

    registry.clear();
    assert!(registry.invariants().is_empty());

    // Directory load picks up invariants too
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("orders.yaml"), yaml).unwrap();
    registry.load_from_directory(dir.path()).await.unwrap();
    assert_eq!(registry.invariants(), parsed.invariants);
}
