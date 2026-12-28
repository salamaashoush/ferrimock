//! Whatever a mock file says, loading, checking and answering from it must not
//! panic, and no request may reach a mock that was reported as unreachable.
#![no_main]

use ferrimock::engine::{MockMatcher, MockRegistry};
use ferrimock::types::MockRequest;
use ferrimock_verify::{CheckConfig, FindingVerdict, Verifier};
use http::{HeaderMap, HeaderValue, Method};
use libfuzzer_sys::fuzz_target;

const PATHS: [&str; 12] = [
    "/",
    "/users",
    "/users/1",
    "/users/a%20b",
    "/users/%ff",
    "/api/orders/1/pay",
    "/graphql",
    "/a/b/c",
    "//",
    "/users/",
    "/users/export",
    "/mcp",
];

fuzz_target!(|text: &str| {
    if text.len() > 4096 || text.contains("file") {
        return;
    }
    ferrimock_fuzz::run(async {
        let registry = MockRegistry::isolated();
        if registry.load_yaml_str(text).await.is_err() || registry.is_empty() {
            return;
        }
        let config = CheckConfig {
            max_states: 2_000,
            ..CheckConfig::default()
        };
        let report = Verifier::new(&registry).with_config(config).run();
        let dead: Vec<&str> = report
            .findings
            .iter()
            .filter(|f| f.code == "V002" && f.verdict == FindingVerdict::Violated)
            .map(|f| f.subject.as_str())
            .collect();
        let _ = (
            report.render_text(),
            report.to_json(),
            report.to_sarif_json(),
            report.to_junit_xml(),
        );

        let matcher = MockMatcher::new(registry);
        let mut headers = HeaderMap::new();
        headers.insert("host", HeaderValue::from_static("api.example.com"));
        headers.insert("content-type", HeaderValue::from_static("application/json"));
        for method in [Method::GET, Method::POST] {
            for path in PATHS {
                for (query, body) in [
                    (None, None),
                    (
                        Some("a=1&b=%zz"),
                        Some(&br#"{"id":1,"query":"{ user { id } }"}"#[..]),
                    ),
                ] {
                    let request = MockRequest::new(&method, path, query, &headers, body);
                    if let Some(found) = matcher.find_match_request(&request, &[]) {
                        assert!(
                            !dead.contains(&found.mock.id.as_str()),
                            "{method} {path} reaches {}, which was reported as unreachable",
                            found.mock.id
                        );
                    }
                    let _ = matcher.explain(&method, path, query, &headers, body);
                    ferrimock_fuzz::briefly(matcher.try_match_request(&request)).await;
                }
            }
        }
    });
});
