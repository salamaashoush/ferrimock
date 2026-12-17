#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]
//! Multi-threaded concurrency benchmark for wait-free `MockMatcher::try_match_request_sync`
//! backed by `ArcSwap<RoutingSnapshot>`.
//!
//! Measures 1, 2, 4, and 8 threads concurrently matching across 100, 700, and 2,000
//! mixed routes (exact + host-scoped + radix `:id` + dynamic regex).

use criterion::{BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};
use ferrimock::engine::types::{
    BodySource, HostMatcher, MockDefinition, MockRequest, RequestMatcher, ResponseGenerator,
    UrlPattern,
};
use ferrimock::engine::{MockMatcher, MockRegistry};
use http::header::{HeaderName, HeaderValue};
use http::{HeaderMap, Method, StatusCode};
use smallvec::smallvec;
use std::hint::black_box;
use std::sync::Arc;

const OPS_PER_THREAD: usize = 512;

fn build_mixed_registry(route_count: usize) -> MockRegistry {
    let registry = MockRegistry::new();

    for i in 0..route_count {
        let bucket = i % 10;
        let (host, pattern) = match bucket {
            // 40% exact routes
            0..=3 => (None, UrlPattern::exact(format!("/api/v1/exact/{i}"))),
            // 25% host-scoped exact routes
            4 | 5 => (
                Some(HostMatcher::exact("api.example.com")),
                UrlPattern::exact(format!("/api/v1/hosted/{i}")),
            ),
            // 25% radix parameterized routes
            6..=8 => (
                None,
                UrlPattern::path_pattern(&format!("/api/v1/resources/{i}/:id")).unwrap(),
            ),
            // 10% dynamic regex routes
            _ => (
                None,
                UrlPattern::regex(&format!(r"^/api/v1/dyn/{i}/[a-z0-9]+$")).unwrap(),
            ),
        };

        registry.add_mock(MockDefinition {
            id: format!("route-{i}").into(),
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
                header_matchers: smallvec![],
                query_matchers: smallvec![],
                body_matcher: None,
                graphql_matcher: None,
                mcp_matcher: None,
                ai_matcher: None,
            },
            response: ResponseGenerator::new(
                StatusCode::OK,
                BodySource::inline(r#"{"status":"ok"}"#),
            ),
            vars: None,
            streaming: None,
            times: None,
            chaos: None,
        });
    }

    registry
}

struct RequestSample {
    path: String,
    host: Option<&'static str>,
}

fn build_workload(route_count: usize) -> Vec<RequestSample> {
    let mut workload = Vec::with_capacity(OPS_PER_THREAD);
    for op in 0..OPS_PER_THREAD {
        let idx = (op * 7) % route_count;
        let sample = match idx % 10 {
            0..=3 => RequestSample {
                path: format!("/api/v1/exact/{idx}"),
                host: None,
            },
            4 | 5 => RequestSample {
                path: format!("/api/v1/hosted/{idx}"),
                host: Some("api.example.com"),
            },
            6..=8 => RequestSample {
                path: format!("/api/v1/resources/{idx}/item-{op}"),
                host: None,
            },
            _ => RequestSample {
                path: format!("/api/v1/dyn/{idx}/abc{op}"),
                host: None,
            },
        };
        workload.push(sample);
    }
    workload
}

fn run_batch(matcher: &MockMatcher, workload: &[RequestSample], headers: &HeaderMap) {
    for sample in workload {
        let mut req = MockRequest::new(&Method::GET, &sample.path, None, headers, None);
        if let Some(host) = sample.host {
            req = req.with_host(host);
        }
        black_box(matcher.try_match_request_sync(&req));
    }
}

fn bench_matcher_concurrency(c: &mut Criterion) {
    let mut group = c.benchmark_group("matcher_concurrency");
    group.sample_size(30);

    let mut headers = HeaderMap::new();
    headers.insert(
        HeaderName::from_static("accept"),
        HeaderValue::from_static("application/json"),
    );

    for &route_count in &[100_usize, 700, 2_000] {
        let matcher = Arc::new(MockMatcher::new(build_mixed_registry(route_count)));
        let workload = Arc::new(build_workload(route_count));

        // Warm up snapshot once before timed iterations.
        let warmup_req = MockRequest::new(&Method::GET, "/api/v1/exact/0", None, &headers, None);
        black_box(matcher.try_match_request_sync(&warmup_req));

        for &threads in &[1_usize, 2, 4, 8] {
            group.throughput(Throughput::Elements((threads * OPS_PER_THREAD) as u64));
            group.bench_with_input(
                BenchmarkId::new(format!("routes_{route_count}"), format!("{threads}t")),
                &(threads, route_count),
                |b, &(thread_count, _)| {
                    b.iter(|| {
                        if thread_count == 1 {
                            run_batch(&matcher, &workload, &headers);
                        } else {
                            std::thread::scope(|scope| {
                                for _ in 0..thread_count {
                                    let matcher = Arc::clone(&matcher);
                                    let workload = Arc::clone(&workload);
                                    let headers = &headers;
                                    scope.spawn(move || {
                                        run_batch(&matcher, &workload, headers);
                                    });
                                }
                            });
                        }
                    });
                },
            );
        }
    }

    group.finish();
}

criterion_group!(benches, bench_matcher_concurrency);
criterion_main!(benches);
