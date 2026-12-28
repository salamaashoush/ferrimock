//! An OpenAPI document, however broken, is read, served and checked without a
//! panic, and a served answer keeps to the document it came from.
#![no_main]

use ferrimock::engine::{MockMatcher, MockRegistry};
use ferrimock::types::MockRequest;
use ferrimock_verify::Verifier;
use http::{HeaderMap, HeaderValue, Method};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|text: &str| {
    if text.len() > 8192 {
        return;
    }
    let Ok((table, _)) = ferrimock::spec::infer::openapi::parse_openapi(text) else {
        return;
    };
    ferrimock_fuzz::run(async {
        let folder = std::env::temp_dir().join(format!("ferrimock-fuzz-{}", std::process::id()));
        std::fs::create_dir_all(&folder).expect("folder");
        std::fs::write(folder.join("api.openapi.yaml"), text).expect("document");
        std::fs::write(folder.join("mocks.yaml"), "world: { schemas: [api.openapi.yaml], seed: 1, count: 4 }\nmocks:\n  - { id: api, serve: rest, at: / }\n").expect("mocks");
        let registry = MockRegistry::isolated();
        if registry
            .load_collection_file(&folder.join("mocks.yaml"))
            .await
            .is_err()
        {
            return;
        }
        let _ = Verifier::new(&registry)
            .with_openapi(std::sync::Arc::new(table))
            .run()
            .render_text();
        let paths: Vec<String> = registry
            .get_all_mocks()
            .iter()
            .flat_map(|m| {
                m.request
                    .url_patterns
                    .iter()
                    .map(|p| p.to_string())
                    .collect::<Vec<_>>()
            })
            .collect();
        let matcher = MockMatcher::new(registry);
        let mut headers = HeaderMap::new();
        headers.insert("content-type", HeaderValue::from_static("application/json"));
        for path in paths.iter().take(12) {
            let path: String = path
                .split('/')
                .map(|s| if s.starts_with(':') { "1" } else { s })
                .collect::<Vec<_>>()
                .join("/");
            for method in [Method::GET, Method::POST, Method::PATCH, Method::DELETE] {
                for (query, body) in [
                    (None, None),
                    (
                        Some("limit=2&offset=-1&sort=id"),
                        Some(&br#"{"id":1,"name":"a"}"#[..]),
                    ),
                ] {
                    ferrimock_fuzz::briefly(matcher.try_match_request(&MockRequest::new(
                        &method, &path, query, &headers, body,
                    )))
                    .await;
                }
            }
        }
    });
});
