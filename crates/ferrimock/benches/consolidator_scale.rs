#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]
//! Scale benchmark for `MockConsolidator::consolidate` on 500, 2,000, and 5,000
//! synthetic HAR/recording entries distributed across 20 REST endpoints.

use criterion::{BatchSize, BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};
use ferrimock::config::{MatchConfig, MockCollectionConfig, MockConfig, ReturnConfig};
use ferrimock::consolidator::MockConsolidator;
use rustc_hash::FxHashMap;
use std::hint::black_box;

const ENDPOINT_COUNT: usize = 20;

fn build_synthetic_collection(entry_count: usize) -> MockCollectionConfig {
    let mut mocks = Vec::with_capacity(entry_count);

    for i in 0..entry_count {
        let endpoint = i % ENDPOINT_COUNT;
        let resource_id = 10_000 + i;
        let is_error = i % 97 == 0;

        let (status, body) = if is_error {
            (
                404,
                format!(r#"{{"error":"not_found","resource_id":"{resource_id}"}}"#),
            )
        } else {
            let status_label = match i % 3 {
                0 => "active",
                1 => "pending",
                _ => "archived",
            };
            (
                200,
                format!(
                    r#"{{"id":{resource_id},"uuid":"550e8400-e29b-41d4-a716-{i:012x}","email":"user{i}@example{}.org","endpoint":"ep_{endpoint}","status":"{status_label}","created_at":"2026-03-{:02}T12:{:02}:00Z","score":{}}}"#,
                    i % 13,
                    1 + (i % 28),
                    i % 60,
                    (i % 100) * 10
                ),
            )
        };

        let mut headers = FxHashMap::default();
        headers.insert("content-type".to_string(), "application/json".to_string());

        mocks.push(MockConfig {
            id: format!("har-{i}").into(),
            description: None,
            priority: 100,
            enabled: true,
            once: false,
            scope: None,
            vars: None,
            match_config: Some(MatchConfig {
                methods: vec!["GET".to_string()],
                urls: vec![format!("exact:/api/v1/endpoint_{endpoint}/{resource_id}")],
                ..Default::default()
            }),
            request: None,
            response_config: Some(ReturnConfig::Structured {
                status: Some(status),
                headers,
                body: Some(body),
                template: None,
                file: None,
                template_file: None,
                json: Box::new(serde_json::Value::Null),
                mcp: None,
                ai: None,
            }),
            patch: None,
            delay: None,
            network_error: None,
            sse: None,
            ws: None,
            serve: None,
            when: None,
            states: None,
            fire: None,
            on_conflict: None,
            ..Default::default()
        });
    }

    MockCollectionConfig {
        name: Some(format!("Synthetic HAR ({entry_count} entries)")),
        description: None,
        enabled: true,
        vars: None,
        mocks,
        world: None,
        machines: None,
        ..Default::default()
    }
}

fn bench_consolidator_scale(c: &mut Criterion) {
    let mut group = c.benchmark_group("consolidator_scale");
    group.sample_size(10);

    for &entry_count in &[500_usize, 2_000, 5_000] {
        group.throughput(Throughput::Elements(entry_count as u64));
        group.bench_with_input(
            BenchmarkId::new("entries", entry_count),
            &entry_count,
            |b, &count| {
                b.iter_batched(
                    || build_synthetic_collection(count),
                    |collection| {
                        let mut consolidator = MockConsolidator::new();
                        black_box(consolidator.consolidate(collection).unwrap())
                    },
                    BatchSize::LargeInput,
                );
            },
        );
    }

    group.finish();
}

criterion_group!(benches, bench_consolidator_scale);
criterion_main!(benches);
