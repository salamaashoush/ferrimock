//! Routing verdicts compared with the real matcher over an enumerated universe.
//!
//! The verifier models the matcher; these tests are what ties the two together.
//! Every request in a small universe is executed, and no verdict may contradict
//! what happened.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use std::collections::BTreeSet;

use ferrimock::engine::{MockMatcher, MockRegistry};
use ferrimock::types::{
    BodyMatcher, BodySource, GraphQLMatcher, HeaderMatcher, HostMatcher, IntrospectionMatcher,
    McpMatcher, McpPattern, MockDefinition, MockRequest, QueryMatcher, RequestMatcher,
    ResponseGenerator, SmallVec, UrlPattern,
};
use ferrimock_verify::{CheckCategory, CheckConfig, CheckReport, Evidence, Sfa, Verifier};
use http::header::HeaderName;
use http::{HeaderMap, HeaderValue, Method, StatusCode};
use proptest::prelude::*;
use serde_json::json;

const AMBIGUITY_CLAIM: &str = "shares no reachable request with a later mock of equal priority";

fn mock(id: &str, priority: u32, request: RequestMatcher) -> MockDefinition {
    MockDefinition {
        id: id.into(),
        priority,
        request,
        response: ResponseGenerator::new(StatusCode::OK, BodySource::inline("{}")),
        enabled: true,
        once: false,
        times: None,
        chaos: None,
        scope: None,
        source_file: None,
        request_transforms: None,
        vars: None,
        streaming: None,
    }
}

fn get(patterns: Vec<UrlPattern>) -> RequestMatcher {
    RequestMatcher {
        methods: SmallVec::from_vec(vec![Method::GET]),
        url_patterns: SmallVec::from_vec(patterns),
        ..RequestMatcher::default()
    }
}

fn glob(pattern: &str) -> UrlPattern {
    UrlPattern::glob(pattern).unwrap()
}

fn regex(pattern: &str) -> UrlPattern {
    UrlPattern::regex(pattern).unwrap()
}

fn check(mocks: &[MockDefinition]) -> CheckReport {
    let registry = MockRegistry::isolated();
    for mock in mocks {
        registry.add_mock(mock.clone());
    }
    Verifier::new(&registry)
        .with_config(CheckConfig::default().with_rules(vec![CheckCategory::Routing]))
        .run()
}

fn codes<'a>(report: &'a CheckReport, id: &str) -> Vec<&'a str> {
    report
        .findings
        .iter()
        .filter(|f| f.subject == id)
        .map(|f| f.code.as_str())
        .collect()
}

fn proved_reachable(report: &CheckReport, id: &str) -> bool {
    report
        .proofs
        .iter()
        .any(|p| p.subject() == id && p.claim() == "reachable")
}

#[test]
fn a_blocker_the_model_cannot_read_leaves_the_target_undecided() {
    let report = check(&[
        mock("blocker", 200, get(vec![regex(r"^/api\b.*$")])),
        mock("hidden", 100, get(vec![UrlPattern::exact("/api/users")])),
    ]);
    assert!(!proved_reachable(&report, "hidden"));
    assert_eq!(codes(&report, "hidden"), ["U004"]);
    assert!(report.render_text().contains("`blocker`"));
    let strict = CheckConfig::default().with_deny_unchecked(true);
    assert!(!report.reconfigured(&strict, false).is_ok());
}

#[test]
fn a_mock_no_real_path_reaches_is_dead() {
    for (blocker, target) in [
        (UrlPattern::prefix("/"), Vec::new()),
        (regex(r"^/a[^?#]*$"), vec![UrlPattern::prefix("/a")]),
        (glob("/*"), vec![UrlPattern::suffix("a")]),
    ] {
        let report = check(&[
            mock("blocker", 200, get(vec![blocker])),
            mock("dead", 100, get(target)),
        ]);
        assert_eq!(codes(&report, "dead"), ["V002"], "{}", report.render_text());
        assert!(!report.is_ok());
    }
}

#[test]
fn a_folder_leaves_what_it_does_not_have_to_the_mock_behind_it() {
    let mut folder = mock("folder", 200, get(vec![UrlPattern::prefix("/app/")]));
    let root = std::path::PathBuf::from("dist");
    folder.response.body =
        ferrimock::types::BodySource::Folder(ferrimock::files::Folder::new(root));
    let page = mock("page", 100, get(vec![UrlPattern::prefix("/app/")]));
    let report = check(&[folder, page]);
    assert_eq!(codes(&report, "page"), ["V003"], "{}", report.render_text());
    assert!(report.is_ok());
}

#[test]
fn globs_mean_what_globset_says() {
    // `/foo/**` does not match `/foo`, and `{,.json}` has no empty alternative.
    for pattern in ["/foo/**", "/foo{,.json}"] {
        let report = check(&[
            mock("exact", 200, get(vec![UrlPattern::exact("/a")])),
            mock("glob", 200, get(vec![glob(pattern)])),
            mock(
                "target",
                100,
                get(vec![UrlPattern::exact("/a"), UrlPattern::exact("/foo")]),
            ),
        ]);
        assert!(
            proved_reachable(&report, "target"),
            "{}",
            report.render_text()
        );
        assert!(codes(&report, "target").is_empty());
    }
}

#[test]
fn a_pattern_can_match_the_query_part_of_the_line() {
    let report = check(&[
        mock("line", 200, get(vec![regex(r"^/a\?x=1$")])),
        mock("path", 100, get(vec![UrlPattern::exact("/a?x=1")])),
        mock("rest", 50, get(vec![UrlPattern::exact("/a")])),
    ]);
    assert!(proved_reachable(&report, "line"));
    assert_eq!(codes(&report, "path"), ["V002"]);
    assert!(proved_reachable(&report, "rest"));
}

#[test]
fn a_catch_all_matcher_on_an_optional_part_does_not_cover_its_absence() {
    let mut with_body = get(vec![UrlPattern::exact("/a")]);
    with_body.methods.clear();
    let bare = with_body.clone();
    let any = || regex::Regex::new("(?s).*").unwrap();

    let mut body = with_body.clone();
    body.body_matcher = Some(BodyMatcher::Regex(any()));
    let mut mcp = with_body.clone();
    mcp.mcp_matcher = Some(McpMatcher {
        method: Some(McpPattern::Regex(any())),
        ..McpMatcher::default()
    });
    let mut host = with_body.clone();
    host.host = Some(HostMatcher::Regex(any()));

    for blocker in [body, mcp, host] {
        let report = check(&[
            mock("blocker", 200, blocker),
            mock("bare", 100, bare.clone()),
        ]);
        assert!(
            proved_reachable(&report, "bare"),
            "{}",
            report.render_text()
        );
    }
}

#[test]
fn a_tool_pattern_does_not_cover_a_call_that_names_no_tool() {
    let mcp = |method: Option<&str>, tool: Option<&str>| {
        let mut request = get(vec![UrlPattern::exact("/mcp")]);
        request.methods.clear();
        request.mcp_matcher = Some(McpMatcher {
            method: method.map(|m| McpPattern::Exact(m.to_string())),
            tool: tool.map(|t| McpPattern::Regex(regex::Regex::new(t).unwrap())),
            ..McpMatcher::default()
        });
        request
    };
    let report = check(&[
        mock("any-tool", 200, mcp(None, Some("(?s).*"))),
        mock("any-call", 100, mcp(Some("tools/call"), None)),
    ]);
    assert!(
        proved_reachable(&report, "any-call"),
        "{}",
        report.render_text()
    );
}

#[test]
fn an_approximated_blocker_never_makes_a_mock_dead() {
    let origin = |scheme: &str, authority: &str| HostMatcher::ExactOrigin {
        scheme: Some(scheme.into()),
        authority: authority.into(),
    };
    let mut paired = get(vec![UrlPattern::exact("/a")]);
    paired.host = Some(HostMatcher::AnyOf(vec![
        origin("https", "one.test"),
        origin("http", "two.test"),
    ]));
    let mut crossed = get(vec![UrlPattern::exact("/a")]);
    crossed.host = Some(origin("http", "one.test"));
    let href = get(vec![UrlPattern::HrefRegex(
        ferrimock::types::UrlRegex::new("^wss?://one.test/a$").unwrap(),
    )]);
    for blocker in [paired, href] {
        let report = check(&[
            mock("blocker", 200, blocker),
            mock("target", 100, crossed.clone()),
        ]);
        assert!(
            proved_reachable(&report, "target"),
            "{}",
            report.render_text()
        );
    }
}

#[test]
fn an_overlap_no_request_confirms_is_reported_not_proved_absent() {
    let mut by_body = get(vec![]);
    by_body.methods.clear();
    let mut by_tool = by_body.clone();
    by_body.body_matcher = Some(BodyMatcher::json_path("$.method", json!("tools/list")));
    by_tool.mcp_matcher = Some(McpMatcher {
        tool: Some(McpPattern::Exact("t".to_string())),
        ..McpMatcher::default()
    });
    let report = check(&[mock("body", 100, by_body), mock("tool", 100, by_tool)]);
    assert!(!report.proofs.iter().any(|p| p.claim() == AMBIGUITY_CLAIM));
    assert_eq!(codes(&report, "body"), ["U005"]);
}

#[test]
fn one_query_can_contain_two_kinds_of_introspection() {
    let introspecting = |kind: IntrospectionMatcher| {
        let mut request = get(vec![UrlPattern::exact("/graphql")]);
        request.methods.clear();
        request.graphql_matcher = Some(GraphQLMatcher {
            introspection_matcher: Some(kind),
            ..GraphQLMatcher::default()
        });
        request
    };
    let mut named = introspecting(IntrospectionMatcher::Any);
    named.graphql_matcher = Some(GraphQLMatcher {
        operation_name: Some("GetUser".to_string()),
        ..GraphQLMatcher::default()
    });
    let schema = mock("schema", 100, introspecting(IntrospectionMatcher::Schema));
    for other in [introspecting(IntrospectionMatcher::Type), named] {
        let report = check(&[schema.clone(), mock("other", 100, other)]);
        assert!(
            report.findings.iter().any(|f| f.code == "V004"),
            "{}",
            report.render_text()
        );
    }
}

#[test]
fn a_header_gate_on_the_content_type_can_be_stepped_around() {
    let mut gated = get(vec![UrlPattern::exact("/a")]);
    gated.methods = SmallVec::from_vec(vec![Method::POST]);
    let mut open = gated.clone();
    gated.header_matchers.push(HeaderMatcher::exact(
        http::header::CONTENT_TYPE,
        "application/json",
    ));
    open.body_matcher = Some(BodyMatcher::json_path("$.role", json!("admin")));
    let report = check(&[mock("gated", 200, gated), mock("open", 100, open)]);
    assert!(
        proved_reachable(&report, "open"),
        "{}",
        report.render_text()
    );
}

#[test]
fn contradictions_across_dimensions_are_not_called_reachable() {
    let mut request = get(vec![]);
    request.methods.clear();
    request.mcp_matcher = Some(McpMatcher {
        tool: Some(McpPattern::Exact("t".to_string())),
        ..McpMatcher::default()
    });
    request.body_matcher = Some(BodyMatcher::JsonPath {
        path: "$.method".to_string(),
        value: json!("tools/list"),
    });
    let report = check(&[mock("impossible", 100, request)]);
    assert!(report.proofs.is_empty());
    assert_eq!(codes(&report, "impossible"), ["U004"]);
}

#[test]
fn a_scoped_blocker_hides_a_mock_only_while_its_scope_lives() {
    let request = get(vec![UrlPattern::exact("/s")]);
    let mut scoped = mock("scoped", 200, request.clone());
    scoped.scope = Some("t1".into());
    let report = check(&[scoped, mock("global", 100, request)]);
    assert!(!proved_reachable(&report, "global"));
    assert_eq!(codes(&report, "global"), ["V003"]);
    let proof = report
        .proofs
        .iter()
        .find(|p| p.subject() == "global")
        .unwrap();
    assert!(proof.assumptions()[0].contains("scoped"));
}

#[test]
fn a_run_that_decides_nothing_fails() {
    let report = check(&[]);
    assert!(!report.is_ok());
    assert_eq!(report.findings[0].code, "E001");
    assert!(!report.to_junit_xml().contains("all-checks-proved"));
}

fn strings() -> Vec<String> {
    let mut all = vec![String::new()];
    let mut layer = vec![String::new()];
    for _ in 0..4 {
        layer = layer
            .iter()
            .flat_map(|s| ["a", "b", "/", "\n", "\u{e9}"].map(|c| format!("{s}{c}")))
            .collect();
        all.extend(layer.iter().cloned());
    }
    all
}

fn arb_regex() -> impl Strategy<Value = String> {
    let leaf = prop::sample::select(vec![
        "a", "b", "/", ".", "[^/]", "[ab]", "\u{e9}", r"\.", r"\n",
    ])
    .prop_map(str::to_string);
    let body = leaf.prop_recursive(4, 16, 2, |inner| {
        prop_oneof![
            (inner.clone(), inner.clone()).prop_map(|(a, b)| format!("{a}{b}")),
            (inner.clone(), inner.clone()).prop_map(|(a, b)| format!("(?:{a}|{b})")),
            inner.clone().prop_map(|a| format!("(?:{a})*")),
            inner.clone().prop_map(|a| format!("(?:{a})?")),
            inner.prop_map(|a| format!("(?:{a}){{1,2}}")),
        ]
    });
    (body, any::<bool>(), any::<bool>()).prop_map(|(b, start, end)| {
        format!(
            "{}(?:{b}){}",
            if start { "^" } else { "" },
            if end { "$" } else { "" }
        )
    })
}

fn arb_glob() -> impl Strategy<Value = String> {
    prop::collection::vec(
        prop::sample::select(vec![
            "a", "b", "/", "*", "**", "/**", "**/", "/**/", "?", "[ab]", "[!a]", "{a,b}", "{a,}",
            "{/a,b*}", ".",
        ]),
        1..5,
    )
    .prop_map(|parts| parts.concat())
}

const URLS: &[(&str, &str)] = &[
    ("exact", "/"),
    ("exact", "/a"),
    ("exact", "/a/b"),
    ("exact", "/a?x=1"),
    ("exact", "/a?x=2"),
    ("prefix", "/"),
    ("prefix", "/a"),
    ("suffix", "b"),
    ("suffix", "=1"),
    ("regex", "^/a$"),
    ("regex", "^/a/[^/]+$"),
    ("regex", "^/[^/]+$"),
    ("regex", "^/.*$"),
    ("regex", r"^/a\?x=.$"),
    ("regex", "^/(?:a|b)(?:/.*)?$"),
    ("regex", "^/a/(?P<id>[^/]+)$"),
    ("regex", "^/(?P<id>[^/]+)/b$"),
    ("regex", "^/(?P<x>[^/]+)/(?P<y>[^/]+)$"),
    ("glob", "/a/*"),
    ("glob", "/a/**"),
    ("glob", "/**"),
    ("glob", "/**/b"),
    ("glob", "/{a,b}"),
    ("glob", "/*x=1"),
];

fn arb_request() -> impl Strategy<Value = RequestMatcher> {
    (
        prop::sample::select(vec![0u8, 1, 1, 2, 3]),
        prop::collection::vec(prop::sample::select(URLS.to_vec()), 0..3),
        prop::sample::select(vec![0u8, 0, 0, 1, 2, 3, 4]),
        prop::sample::select(vec![0u8, 0, 0, 1, 2, 3]),
        prop::sample::select(vec![0u8, 0, 0, 0, 1, 2, 3]),
        prop::sample::select(vec![0u8, 0, 0, 1, 2, 3, 4, 5]),
    )
        .prop_map(|(methods, urls, query, header, host, body)| {
            let name = HeaderName::from_static("x-h");
            let mut request = RequestMatcher {
                methods: SmallVec::from_vec(match methods {
                    0 => vec![],
                    1 => vec![Method::GET],
                    2 => vec![Method::POST],
                    _ => vec![Method::GET, Method::POST],
                }),
                url_patterns: urls
                    .into_iter()
                    .map(|(kind, text)| match kind {
                        "exact" => UrlPattern::exact(text),
                        "prefix" => UrlPattern::prefix(text),
                        "suffix" => UrlPattern::suffix(text),
                        "regex" => regex(text),
                        _ => glob(text),
                    })
                    .collect(),
                ..RequestMatcher::default()
            };
            match query {
                1 => request.query_matchers.push(QueryMatcher::exact("x", "1")),
                2 => request
                    .query_matchers
                    .push(QueryMatcher::regex("x", ".*").unwrap()),
                3 => request.query_matchers.push(QueryMatcher::present("x")),
                4 => request.query_matchers.push(QueryMatcher::absent("x")),
                _ => {}
            }
            match header {
                1 => request.header_matchers.push(HeaderMatcher::present(name)),
                2 => request.header_matchers.push(HeaderMatcher::absent(name)),
                3 => request
                    .header_matchers
                    .push(HeaderMatcher::regex(name, ".*").unwrap()),
                _ => {}
            }
            request.host = match host {
                1 => Some(HostMatcher::Exact("h.test".into())),
                2 => Some(HostMatcher::Wildcard {
                    suffix: ".test".into(),
                }),
                3 => Some(HostMatcher::Regex(regex::Regex::new(".*").unwrap())),
                _ => None,
            };
            request.body_matcher = match body {
                1 => Some(BodyMatcher::contains("tools")),
                2 => Some(BodyMatcher::json_path("$.method", json!("tools/call"))),
                3 => Some(BodyMatcher::regex(".*").unwrap()),
                _ => None,
            };
            request.mcp_matcher = match body {
                4 => Some(McpMatcher {
                    tool: Some(McpPattern::Regex(regex::Regex::new(".*").unwrap())),
                    ..McpMatcher::default()
                }),
                5 => Some(McpMatcher {
                    method: Some(McpPattern::Exact("tools/call".to_string())),
                    ..McpMatcher::default()
                }),
                _ => None,
            };
            request
        })
}

fn arb_suite() -> impl Strategy<Value = Vec<MockDefinition>> {
    prop::collection::vec(
        (
            arb_request(),
            0u32..3,
            prop::sample::select(vec![false, false, false, true]),
            prop::sample::select(vec![false, false, false, true]),
        ),
        2..5,
    )
    .prop_map(|entries| {
        entries
            .into_iter()
            .enumerate()
            .map(|(i, (request, level, finite, scoped))| {
                let mut built = mock(&format!("m{i}"), 100 + level * 10, request);
                built.times = finite.then_some(1);
                built.scope = scoped.then(|| "s".into());
                built
            })
            .collect()
    })
}

struct Shot {
    method: Method,
    path: &'static str,
    query: Option<&'static str>,
    headers: HeaderMap,
    host: Option<&'static str>,
    body: Option<&'static [u8]>,
}

fn universe() -> Vec<Shot> {
    let mut shots = Vec::new();
    for method in [Method::GET, Method::POST, Method::PUT] {
        for path in [
            "/", "/a", "/b", "/c", "/a/b", "/a/c", "/b/a", "/a/b/b", "/cb",
        ] {
            for query in [
                None,
                Some("x=1"),
                Some("x=2"),
                Some("y=/b"),
                Some("x=1&y=1"),
            ] {
                for header in [None, Some(&b"v"[..]), Some(&b"\xe9"[..])] {
                    for host in [None, Some("h.test"), Some("other.dev:8080")] {
                        for body in [
                            None,
                            Some(&b"tools"[..]),
                            Some(&br#"{"method":"tools/call"}"#[..]),
                            Some(&br#"{"method":"tools/call","params":{"name":"t"}}"#[..]),
                            Some(&b"\xff"[..]),
                        ] {
                            let mut headers = HeaderMap::new();
                            if let Some(value) = header {
                                headers.insert("x-h", HeaderValue::from_bytes(value).unwrap());
                            }
                            shots.push(Shot {
                                method: method.clone(),
                                path,
                                query,
                                headers,
                                host,
                                body,
                            });
                        }
                    }
                }
            }
        }
    }
    shots
}

/// Every mock that wins some request of the universe among `mocks`.
fn winners(mocks: &[MockDefinition], shots: &[Shot]) -> BTreeSet<String> {
    shots
        .iter()
        .filter_map(|shot| winner(&matcher(mocks), shot))
        .collect()
}

fn matcher(mocks: &[MockDefinition]) -> MockMatcher {
    let registry = MockRegistry::isolated();
    for mock in mocks {
        let mut unlimited = mock.clone();
        unlimited.times = None;
        unlimited.once = false;
        registry.add_mock(unlimited);
    }
    MockMatcher::new(registry)
}

fn winner(matcher: &MockMatcher, shot: &Shot) -> Option<String> {
    let mut request = MockRequest::new(
        &shot.method,
        shot.path,
        shot.query,
        &shot.headers,
        shot.body,
    );
    if let Some(host) = shot.host {
        request = request.with_host(host);
    }
    matcher
        .find_match_request(&request, &[])
        .map(|hit| hit.mock.id.to_string())
}

/// `PROPTEST_CASES` overrides the count, which is how the nightly job digs deeper.
fn cases(default: u32) -> ProptestConfig {
    let cases = std::env::var("PROPTEST_CASES")
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or(default);
    ProptestConfig {
        cases,
        ..ProptestConfig::default()
    }
}

proptest! {
    #![proptest_config(cases(128))]

    #[test]
    fn pattern_languages_equal_the_runtime(pattern in arb_regex(), shape in arb_glob()) {
        let mut patterns = vec![regex(&pattern)];
        patterns.extend(UrlPattern::glob(&shape));
        for pattern in patterns {
            let language = Sfa::from_url_pattern(&pattern, 16_384).unwrap();
            for text in strings() {
                prop_assert_eq!(
                    language.accepts(&text),
                    pattern.matches(&text),
                    "{:?} on {:?}", pattern, text
                );
            }
        }
    }
}

proptest! {
    #![proptest_config(cases(64))]

    #[test]
    fn no_verdict_contradicts_the_matcher(suite in arb_suite()) {
        let shots = universe();
        let report = check(&suite);
        let text = report.render_text();
        let singles: Vec<MockMatcher> =
            suite.iter().map(|m| matcher(std::slice::from_ref(m))).collect();

        for (index, target) in suite.iter().enumerate() {
            let id = target.id.as_str();
            let found = codes(&report, id);
            prop_assert!(
                !found.is_empty() || report.proofs.iter().any(|p| p.subject() == id),
                "nothing was said about {id}\n{text}"
            );
            if found.contains(&"V001") {
                prop_assert!(
                    shots.iter().all(|s| winner(&singles[index], s).is_none()),
                    "{id} matches a request\n{text}"
                );
            }
            if found.contains(&"V002") {
                let lasting: Vec<MockDefinition> = suite
                    .iter()
                    .filter(|m| {
                        m.id == target.id
                            || (m.times.is_none()
                                && (m.scope.is_none() || m.scope == target.scope))
                    })
                    .cloned()
                    .collect();
                prop_assert!(!winners(&lasting, &shots).contains(id), "{id} is reachable\n{text}");
            }
        }

        let everything = matcher(&suite);
        for proof in &report.proofs {
            let index = suite.iter().position(|m| m.id == proof.subject()).unwrap();
            let first = &suite[index];
            if proof.claim() == AMBIGUITY_CLAIM {
                for (other, second) in suite.iter().enumerate() {
                    if other <= index
                        || second.priority != first.priority
                        || second.times.is_some()
                    {
                        continue;
                    }
                    for shot in &shots {
                        let both = winner(&singles[index], shot).is_some()
                            && winner(&singles[other], shot).is_some();
                        let taken = || {
                            winner(&everything, shot)
                                .and_then(|w| suite.iter().find(|m| m.id == w))
                                .is_some_and(|w| w.priority > first.priority)
                        };
                        prop_assert!(!both || taken(), "{} overlaps {}\n{text}", first.id, second.id);
                    }
                }
            } else {
                prop_assert!(
                    matches!(proof.evidence(), Evidence::Replayed { .. }),
                    "reachability rests on {:?}", proof.evidence()
                );
            }
        }
    }
}

/// Every pattern of up to three parts, on every short request line, as the
/// engine reads and matches it.
#[test]
fn every_short_url_pattern_means_the_same_to_the_model_and_the_matcher() {
    const PARTS: [&str; 20] = [
        "/", "a", "b", "*", "**", ":id", "{id}", "?", ".", "|", "(", ")", "[ab]", "$", "^", r"\d",
        "+", "%20", "1", "-",
    ];
    let combine = |letters: &[&str], longest: usize| {
        let mut all = vec![String::new()];
        let mut layer = all.clone();
        for _ in 0..longest {
            layer = layer
                .iter()
                .flat_map(|start| letters.iter().map(move |l| format!("{start}{l}")))
                .collect();
            all.extend(layer.iter().cloned());
        }
        all
    };
    let paths: Vec<String> = combine(&["a", "b", "/", ".", "1"], 3)
        .into_iter()
        .map(|rest| format!("/{rest}"))
        .collect();
    let texts: Vec<String> = ["/", "", "/a/"]
        .iter()
        .flat_map(|start| {
            combine(&PARTS, 3)
                .into_iter()
                .map(move |rest| format!("{start}{rest}"))
        })
        .collect();
    let compared = std::sync::atomic::AtomicUsize::new(0);
    let disagreement = |text: &String| -> Option<String> {
        let pattern = ferrimock::config::parse_url_pattern(text).ok()?;
        let model = Sfa::from_url_pattern(&pattern, 4096)
            .and_then(|m| m.matching_request_lines(!pattern.matches_path_only(), 4096))
            .ok()?;
        compared.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let registry = MockRegistry::isolated();
        registry.add_mock(mock("m", 100, get(vec![pattern])));
        let matcher = MockMatcher::new(registry);
        let headers = HeaderMap::new();
        paths.iter().find_map(|path| {
            [None, Some("a"), Some("b=1")].iter().find_map(|query| {
                let line = query.map_or_else(|| path.clone(), |q| format!("{path}?{q}"));
                let matched = matcher
                    .find_match(&Method::GET, path, *query, &headers, None)
                    .is_some();
                (model.accepts(&line) != matched)
                    .then(|| format!("{text:?} on {line:?}: the engine says {matched}"))
            })
        })
    };
    let threads = std::thread::available_parallelism().map_or(4, std::num::NonZero::get);
    let wrong = std::sync::Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for n in 0..threads {
            let (texts, disagreement, wrong) = (&texts, &disagreement, &wrong);
            scope.spawn(move || {
                for found in texts
                    .iter()
                    .skip(n)
                    .step_by(threads)
                    .filter_map(disagreement)
                {
                    wrong.lock().unwrap().push(found);
                }
            });
        }
    });
    let wrong = wrong.into_inner().unwrap();
    let compared = compared.into_inner();
    assert!(compared > 10_000, "only {compared} patterns were compared");
    assert!(
        wrong.is_empty(),
        "{} of {compared} differ: {:#?}",
        wrong.len(),
        &wrong[..wrong.len().min(30)]
    );
}
