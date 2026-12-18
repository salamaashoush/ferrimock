#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use ferrimock::engine::MockRegistry;
use ferrimock::spec::infer::openapi::parse_openapi;
use ferrimock_verify::differential::{DiffMode, DifferentialConfig, check_against_live};
use ferrimock_verify::linearizability::{
    BoundedOp, BoundedStalenessSpec, CasOp, CasResp, CrudOp, CrudResp, CrudSpec, IdempotencyOp,
    IdempotencyResp, IdempotencySpec, LinearizabilityConfig, LinearizabilityOutcome, McpSessionOp,
    McpSessionResp, McpSessionSpec, McpTaskStatus, OptimisticCasSpec, PaginationOp, PaginationResp,
    PaginationSpec, TimedOp, check_linearizability, run_concurrent_protocol_checks,
    run_concurrent_protocol_checks_with_context,
};
use ferrimock_verify::shrink::{
    SymbolicStep, is_dependency_valid, shrink_json_value, shrink_sequence_async,
    shrink_sequence_async_with_budget, shrink_step_async, shrink_step_async_with_budget,
};
use ferrimock_verify::verdict::{CheckConfig, DiagnosticSeverity, FindingVerdict};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::Mutex;

async fn spawn_axum(router: Router) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("local addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    format!("http://{addr}")
}

// ============================================================================
// 1. Linearizability Checker Tests (All 6 Built-in Specs + Live Axum Race)
// ============================================================================

#[test]
fn linearizability_valid_histories_for_all_protocol_specs() {
    let cfg = LinearizabilityConfig::default();

    // 1. CrudSpec: concurrent Create + overlapping Get observing created value + Put + Get + Delete + Get(404)
    let crud_ops = vec![
        TimedOp {
            op_id: 1,
            client_id: 1,
            call_ns: 0,
            ret_ns: 10,
            input: CrudOp::Create {
                entity: "users".into(),
                key: "u1".into(),
                value: "v1".into(),
            },
            output: CrudResp {
                status: 201,
                value: Some("v1".into()),
            },
        },
        TimedOp {
            op_id: 2,
            client_id: 2,
            call_ns: 5,
            ret_ns: 15,
            input: CrudOp::Get {
                entity: "users".into(),
                key: "u1".into(),
            },
            output: CrudResp {
                status: 200,
                value: Some("v1".into()),
            },
        },
        TimedOp {
            op_id: 3,
            client_id: 1,
            call_ns: 20,
            ret_ns: 30,
            input: CrudOp::Delete {
                entity: "users".into(),
                key: "u1".into(),
            },
            output: CrudResp {
                status: 204,
                value: None,
            },
        },
        TimedOp {
            op_id: 4,
            client_id: 2,
            call_ns: 35,
            ret_ns: 45,
            input: CrudOp::Get {
                entity: "users".into(),
                key: "u1".into(),
            },
            output: CrudResp {
                status: 404,
                value: None,
            },
        },
    ];
    let res = check_linearizability(&CrudSpec, &crud_ops, &cfg);
    assert!(
        matches!(res, LinearizabilityOutcome::Linearizable { ref witness_order } if witness_order.len() == 4),
        "expected Linearizable CRUD history, got: {res:?}"
    );

    // 2. IdempotencySpec: two concurrent identical requests returning same resource ID + mismatch 409
    let idem_ops = vec![
        TimedOp {
            op_id: 1,
            client_id: 1,
            call_ns: 0,
            ret_ns: 20,
            input: IdempotencyOp {
                endpoint: "/orders".into(),
                idempotency_key: "k1".into(),
                payload_hash: 0xAA,
            },
            output: IdempotencyResp {
                status: 201,
                resource_id: Some("ord-1".into()),
            },
        },
        TimedOp {
            op_id: 2,
            client_id: 2,
            call_ns: 5,
            ret_ns: 25,
            input: IdempotencyOp {
                endpoint: "/orders".into(),
                idempotency_key: "k1".into(),
                payload_hash: 0xAA,
            },
            output: IdempotencyResp {
                status: 200,
                resource_id: Some("ord-1".into()),
            },
        },
        TimedOp {
            op_id: 3,
            client_id: 3,
            call_ns: 30,
            ret_ns: 40,
            input: IdempotencyOp {
                endpoint: "/orders".into(),
                idempotency_key: "k1".into(),
                payload_hash: 0xBB,
            },
            output: IdempotencyResp {
                status: 409,
                resource_id: None,
            },
        },
    ];
    let res = check_linearizability(&IdempotencySpec, &idem_ops, &cfg);
    assert!(
        matches!(res, LinearizabilityOutcome::Linearizable { .. }),
        "expected Linearizable Idempotency history, got: {res:?}"
    );

    // 3. OptimisticCasSpec: two concurrent If-Match: e0 writers -> one 200 (e1), one 412 + If-None-Match: e1 -> 304
    let cas_spec = OptimisticCasSpec::with_initial_etag("e0");
    let cas_ops = vec![
        TimedOp {
            op_id: 1,
            client_id: 1,
            call_ns: 0,
            ret_ns: 20,
            input: CasOp::Write {
                entity: "doc".into(),
                key: "d1".into(),
                if_match: Some("e0".into()),
                new_etag: Some("e1".into()),
            },
            output: CasResp {
                status: 200,
                etag: Some("e1".into()),
            },
        },
        TimedOp {
            op_id: 2,
            client_id: 2,
            call_ns: 5,
            ret_ns: 25,
            input: CasOp::Write {
                entity: "doc".into(),
                key: "d1".into(),
                if_match: Some("e0".into()),
                new_etag: Some("e2".into()),
            },
            output: CasResp {
                status: 412,
                etag: None,
            },
        },
        TimedOp {
            op_id: 3,
            client_id: 3,
            call_ns: 30,
            ret_ns: 40,
            input: CasOp::Read {
                entity: "doc".into(),
                key: "d1".into(),
                if_none_match: Some("e1".into()),
            },
            output: CasResp {
                status: 304,
                etag: Some("e1".into()),
            },
        },
    ];
    let res = check_linearizability(&cas_spec, &cas_ops, &cfg);
    assert!(
        matches!(res, LinearizabilityOutcome::Linearizable { .. }),
        "expected Linearizable CAS history, got: {res:?}"
    );

    // 4. BoundedStalenessSpec(1): client 2 reads lag-1 value while staying monotonic
    let bounded_spec = BoundedStalenessSpec::new(CrudSpec, 1);
    let bounded_ops = vec![
        TimedOp {
            op_id: 1,
            client_id: 1,
            call_ns: 0,
            ret_ns: 10,
            input: BoundedOp {
                client_id: 1,
                is_read: false,
                inner: CrudOp::Create {
                    entity: "cfg".into(),
                    key: "k".into(),
                    value: "v1".into(),
                },
            },
            output: CrudResp {
                status: 201,
                value: Some("v1".into()),
            },
        },
        TimedOp {
            op_id: 2,
            client_id: 1,
            call_ns: 15,
            ret_ns: 25,
            input: BoundedOp {
                client_id: 1,
                is_read: false,
                inner: CrudOp::Put {
                    entity: "cfg".into(),
                    key: "k".into(),
                    value: "v2".into(),
                },
            },
            output: CrudResp {
                status: 200,
                value: Some("v2".into()),
            },
        },
        // Client 2 reads stale "v1" (lag 1 behind "v2") -> allowed!
        TimedOp {
            op_id: 3,
            client_id: 2,
            call_ns: 30,
            ret_ns: 40,
            input: BoundedOp {
                client_id: 2,
                is_read: true,
                inner: CrudOp::Get {
                    entity: "cfg".into(),
                    key: "k".into(),
                },
            },
            output: CrudResp {
                status: 200,
                value: Some("v1".into()),
            },
        },
        // Client 2 later reads "v2" -> monotonic forward progress -> allowed!
        TimedOp {
            op_id: 4,
            client_id: 2,
            call_ns: 45,
            ret_ns: 55,
            input: BoundedOp {
                client_id: 2,
                is_read: true,
                inner: CrudOp::Get {
                    entity: "cfg".into(),
                    key: "k".into(),
                },
            },
            output: CrudResp {
                status: 200,
                value: Some("v2".into()),
            },
        },
    ];
    let res = check_linearizability(&bounded_spec, &bounded_ops, &cfg);
    assert!(
        matches!(res, LinearizabilityOutcome::Linearizable { .. }),
        "expected Linearizable BoundedStaleness(1) history, got: {res:?}"
    );

    // 5. PaginationSpec: disjoint pages, consistent total=3, clean termination
    let page_ops = vec![
        TimedOp {
            op_id: 1,
            client_id: 1,
            call_ns: 0,
            ret_ns: 10,
            input: PaginationOp {
                collection: "items".into(),
                cursor: None,
                limit: 2,
            },
            output: PaginationResp {
                status: 200,
                items: vec!["a".into(), "b".into()],
                next_cursor: Some("c2".into()),
                total: Some(3),
            },
        },
        TimedOp {
            op_id: 2,
            client_id: 1,
            call_ns: 15,
            ret_ns: 25,
            input: PaginationOp {
                collection: "items".into(),
                cursor: Some("c2".into()),
                limit: 2,
            },
            output: PaginationResp {
                status: 200,
                items: vec!["c".into()],
                next_cursor: None,
                total: Some(3),
            },
        },
    ];
    let res = check_linearizability(&PaginationSpec, &page_ops, &cfg);
    assert!(
        matches!(res, LinearizabilityOutcome::Linearizable { .. }),
        "expected Linearizable Pagination history, got: {res:?}"
    );

    // 6. McpSessionSpec: Initialize -> Initialized -> Call -> Task(Completed) -> Delete -> Call(404)
    let mcp_ops = vec![
        TimedOp {
            op_id: 1,
            client_id: 1,
            call_ns: 0,
            ret_ns: 10,
            input: McpSessionOp::Initialize {
                session_id: "s1".into(),
            },
            output: McpSessionResp {
                status: 200,
                task_status: None,
            },
        },
        TimedOp {
            op_id: 2,
            client_id: 1,
            call_ns: 12,
            ret_ns: 20,
            input: McpSessionOp::Initialized {
                session_id: "s1".into(),
            },
            output: McpSessionResp {
                status: 202,
                task_status: None,
            },
        },
        TimedOp {
            op_id: 3,
            client_id: 1,
            call_ns: 25,
            ret_ns: 35,
            input: McpSessionOp::TaskTransition {
                session_id: "s1".into(),
                task_id: "t1".into(),
                target_status: McpTaskStatus::Completed,
            },
            output: McpSessionResp {
                status: 200,
                task_status: Some(McpTaskStatus::Completed),
            },
        },
        TimedOp {
            op_id: 4,
            client_id: 1,
            call_ns: 40,
            ret_ns: 50,
            input: McpSessionOp::Delete {
                session_id: "s1".into(),
            },
            output: McpSessionResp {
                status: 204,
                task_status: None,
            },
        },
        TimedOp {
            op_id: 5,
            client_id: 2,
            call_ns: 55,
            ret_ns: 65,
            input: McpSessionOp::Call {
                session_id: "s1".into(),
                method: "tools/list".into(),
            },
            output: McpSessionResp {
                status: 404,
                task_status: None,
            },
        },
    ];
    let res = check_linearizability(&McpSessionSpec, &mcp_ops, &cfg);
    assert!(
        matches!(res, LinearizabilityOutcome::Linearizable { .. }),
        "expected Linearizable MCP session history, got: {res:?}"
    );
}

#[test]
fn linearizability_catches_and_minimizes_violations_across_all_specs() {
    let cfg = LinearizabilityConfig::default();

    // 1. CrudSpec: stale read after write (plus extra harmless op that should be minimized out!)
    let crud_bad = vec![
        TimedOp {
            op_id: 1,
            client_id: 1,
            call_ns: 0,
            ret_ns: 10,
            input: CrudOp::Create {
                entity: "users".into(),
                key: "u1".into(),
                value: "v1".into(),
            },
            output: CrudResp {
                status: 201,
                value: Some("v1".into()),
            },
        },
        TimedOp {
            op_id: 2,
            client_id: 1,
            call_ns: 12,
            ret_ns: 18,
            input: CrudOp::Get {
                entity: "users".into(),
                key: "u1".into(),
            },
            output: CrudResp {
                status: 200,
                value: Some("v1".into()),
            },
        },
        TimedOp {
            op_id: 3,
            client_id: 1,
            call_ns: 20,
            ret_ns: 30,
            input: CrudOp::Put {
                entity: "users".into(),
                key: "u1".into(),
                value: "v2".into(),
            },
            output: CrudResp {
                status: 200,
                value: Some("v2".into()),
            },
        },
        // Stale read strictly AFTER PUT("v2") completed!
        TimedOp {
            op_id: 4,
            client_id: 2,
            call_ns: 40,
            ret_ns: 50,
            input: CrudOp::Get {
                entity: "users".into(),
                key: "u1".into(),
            },
            output: CrudResp {
                status: 200,
                value: Some("v1".into()),
            },
        },
    ];
    match check_linearizability(&CrudSpec, &crud_bad, &cfg) {
        LinearizabilityOutcome::NonLinearizable {
            partition,
            minimal_ops,
            timeline_ascii,
            ..
        } => {
            assert_eq!(partition, "users/u1");
            assert!(
                minimal_ops.len() <= 3,
                "expected minimized conflict, got {minimal_ops:?}"
            );
            assert!(minimal_ops.contains(&4));
            assert!(timeline_ascii.contains("Timeline"));
            assert!(timeline_ascii.contains("GET users/u1"));
        }
        other => panic!("expected NonLinearizable for stale CRUD read, got: {other:?}"),
    }

    // 2. IdempotencySpec: double creation with two different resource IDs under same key
    let idem_bad = vec![
        TimedOp {
            op_id: 1,
            client_id: 1,
            call_ns: 0,
            ret_ns: 20,
            input: IdempotencyOp {
                endpoint: "/orders".into(),
                idempotency_key: "dup-key".into(),
                payload_hash: 0x11,
            },
            output: IdempotencyResp {
                status: 201,
                resource_id: Some("ord-A".into()),
            },
        },
        TimedOp {
            op_id: 2,
            client_id: 2,
            call_ns: 5,
            ret_ns: 25,
            input: IdempotencyOp {
                endpoint: "/orders".into(),
                idempotency_key: "dup-key".into(),
                payload_hash: 0x11,
            },
            output: IdempotencyResp {
                status: 201,
                resource_id: Some("ord-B".into()),
            },
        },
    ];
    match check_linearizability(&IdempotencySpec, &idem_bad, &cfg) {
        LinearizabilityOutcome::NonLinearizable {
            minimal_ops,
            timeline_ascii,
            ..
        } => {
            assert_eq!(minimal_ops, vec![1, 2]);
            assert!(timeline_ascii.contains("ord-A"));
            assert!(timeline_ascii.contains("ord-B"));
        }
        other => panic!("expected NonLinearizable for double idempotency creation, got: {other:?}"),
    }

    // 3. OptimisticCasSpec: two concurrent If-Match: e0 writers BOTH returning 200
    let cas_spec = OptimisticCasSpec::with_initial_etag("e0");
    let cas_bad = vec![
        TimedOp {
            op_id: 1,
            client_id: 1,
            call_ns: 0,
            ret_ns: 20,
            input: CasOp::Write {
                entity: "doc".into(),
                key: "d1".into(),
                if_match: Some("e0".into()),
                new_etag: Some("e1".into()),
            },
            output: CasResp {
                status: 200,
                etag: Some("e1".into()),
            },
        },
        TimedOp {
            op_id: 2,
            client_id: 2,
            call_ns: 5,
            ret_ns: 25,
            input: CasOp::Write {
                entity: "doc".into(),
                key: "d1".into(),
                if_match: Some("e0".into()),
                new_etag: Some("e2".into()),
            },
            output: CasResp {
                status: 200,
                etag: Some("e2".into()),
            },
        },
    ];
    match check_linearizability(&cas_spec, &cas_bad, &cfg) {
        LinearizabilityOutcome::NonLinearizable {
            minimal_ops,
            timeline_ascii,
            ..
        } => {
            assert_eq!(minimal_ops, vec![1, 2]);
            assert!(timeline_ascii.contains("If-Match: e0"));
        }
        other => panic!("expected NonLinearizable for double CAS 200, got: {other:?}"),
    }

    // 4. BoundedStalenessSpec(1): Monotonic-Read regression (client 2 sees v2, then later sees v1)
    let bounded_spec = BoundedStalenessSpec::new(CrudSpec, 1);
    let bounded_bad = vec![
        TimedOp {
            op_id: 1,
            client_id: 1,
            call_ns: 0,
            ret_ns: 10,
            input: BoundedOp {
                client_id: 1,
                is_read: false,
                inner: CrudOp::Create {
                    entity: "cfg".into(),
                    key: "k".into(),
                    value: "v1".into(),
                },
            },
            output: CrudResp {
                status: 201,
                value: Some("v1".into()),
            },
        },
        TimedOp {
            op_id: 2,
            client_id: 1,
            call_ns: 15,
            ret_ns: 25,
            input: BoundedOp {
                client_id: 1,
                is_read: false,
                inner: CrudOp::Put {
                    entity: "cfg".into(),
                    key: "k".into(),
                    value: "v2".into(),
                },
            },
            output: CrudResp {
                status: 200,
                value: Some("v2".into()),
            },
        },
        // Client 2 observes v2
        TimedOp {
            op_id: 3,
            client_id: 2,
            call_ns: 30,
            ret_ns: 40,
            input: BoundedOp {
                client_id: 2,
                is_read: true,
                inner: CrudOp::Get {
                    entity: "cfg".into(),
                    key: "k".into(),
                },
            },
            output: CrudResp {
                status: 200,
                value: Some("v2".into()),
            },
        },
        // Client 2 regresses backward to v1!
        TimedOp {
            op_id: 4,
            client_id: 2,
            call_ns: 50,
            ret_ns: 60,
            input: BoundedOp {
                client_id: 2,
                is_read: true,
                inner: CrudOp::Get {
                    entity: "cfg".into(),
                    key: "k".into(),
                },
            },
            output: CrudResp {
                status: 200,
                value: Some("v1".into()),
            },
        },
    ];
    match check_linearizability(&bounded_spec, &bounded_bad, &cfg) {
        LinearizabilityOutcome::NonLinearizable {
            minimal_ops,
            timeline_ascii,
            ..
        } => {
            assert!(minimal_ops.contains(&3) && minimal_ops.contains(&4));
            assert!(timeline_ascii.contains("Timeline"));
        }
        other => panic!("expected NonLinearizable for monotonic-read regression, got: {other:?}"),
    }

    // 5. McpSessionSpec: Call after DELETE returning 200
    let mcp_bad = vec![
        TimedOp {
            op_id: 1,
            client_id: 1,
            call_ns: 0,
            ret_ns: 10,
            input: McpSessionOp::Initialize {
                session_id: "s1".into(),
            },
            output: McpSessionResp {
                status: 200,
                task_status: None,
            },
        },
        TimedOp {
            op_id: 2,
            client_id: 1,
            call_ns: 12,
            ret_ns: 20,
            input: McpSessionOp::Initialized {
                session_id: "s1".into(),
            },
            output: McpSessionResp {
                status: 202,
                task_status: None,
            },
        },
        TimedOp {
            op_id: 3,
            client_id: 1,
            call_ns: 25,
            ret_ns: 35,
            input: McpSessionOp::Delete {
                session_id: "s1".into(),
            },
            output: McpSessionResp {
                status: 204,
                task_status: None,
            },
        },
        TimedOp {
            op_id: 4,
            client_id: 2,
            call_ns: 40,
            ret_ns: 50,
            input: McpSessionOp::Call {
                session_id: "s1".into(),
                method: "tools/call".into(),
            },
            output: McpSessionResp {
                status: 200,
                task_status: None,
            },
        },
    ];
    match check_linearizability(&McpSessionSpec, &mcp_bad, &cfg) {
        LinearizabilityOutcome::NonLinearizable {
            partition,
            minimal_ops,
            timeline_ascii,
            ..
        } => {
            assert_eq!(partition, "mcp-session:s1");
            assert!(minimal_ops.contains(&4));
            assert!(timeline_ascii.contains("MCP call tools/call"));
        }
        other => panic!("expected NonLinearizable for MCP call after DELETE, got: {other:?}"),
    }
}

// ============================================================================
// Live HTTP Concurrent Linearizability Test (Buggy vs Fixed Axum CAS Server)
// ============================================================================

#[derive(Clone)]
struct CasServerState {
    version: Arc<AtomicU64>,
    atomic_cas: bool,
    lock: Arc<Mutex<()>>,
}

async fn cas_get(State(state): State<CasServerState>) -> impl IntoResponse {
    let v = state.version.load(Ordering::SeqCst);
    let mut headers = HeaderMap::new();
    headers.insert("etag", HeaderValue::from_str(&format!("\"v{v}\"")).unwrap());
    (StatusCode::OK, headers, Json(json!({ "version": v })))
}

async fn cas_put(
    State(state): State<CasServerState>,
    req_headers: HeaderMap,
    Json(_body): Json<Value>,
) -> impl IntoResponse {
    let if_match = req_headers
        .get("if-match")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);

    if state.atomic_cas {
        let _guard = state.lock.lock().await;
        let cur = state.version.load(Ordering::SeqCst);
        let expected = format!("\"v{cur}\"");
        if if_match.as_deref() != Some(expected.as_str()) {
            return (
                StatusCode::PRECONDITION_FAILED,
                HeaderMap::new(),
                Json(json!({ "error": "stale" })),
            );
        }
        let next = cur + 1;
        state.version.store(next, Ordering::SeqCst);
        let mut headers = HeaderMap::new();
        headers.insert(
            "etag",
            HeaderValue::from_str(&format!("\"v{next}\"")).unwrap(),
        );
        (StatusCode::OK, headers, Json(json!({ "version": next })))
    } else {
        // BUGGY: TOCTOU race between checking If-Match and incrementing version!
        let cur = state.version.load(Ordering::SeqCst);
        let expected = format!("\"v{cur}\"");
        if if_match.as_deref() != Some(expected.as_str()) {
            return (
                StatusCode::PRECONDITION_FAILED,
                HeaderMap::new(),
                Json(json!({ "error": "stale" })),
            );
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        let next = state.version.fetch_add(1, Ordering::SeqCst) + 1;
        let mut headers = HeaderMap::new();
        headers.insert(
            "etag",
            HeaderValue::from_str(&format!("\"v{next}\"")).unwrap(),
        );
        (StatusCode::OK, headers, Json(json!({ "version": next })))
    }
}

#[tokio::test]
async fn live_http_concurrent_cas_catches_buggy_server_and_passes_fixed_server() {
    let cfg = LinearizabilityConfig::default();

    // Buggy non-atomic CAS server -> MUST be caught as NonLinearizable!
    let buggy_state = CasServerState {
        version: Arc::new(AtomicU64::new(1)),
        atomic_cas: false,
        lock: Arc::new(Mutex::new(())),
    };
    let buggy_router = Router::new()
        .route("/items/1", get(cas_get).put(cas_put))
        .with_state(buggy_state);
    let buggy_url = spawn_axum(buggy_router).await;

    let buggy_report = run_concurrent_protocol_checks(&buggy_url, 6, &cfg).await;
    assert!(
        !buggy_report.is_ok(),
        "expected buggy CAS server to fail linearizability, got: {}",
        buggy_report.render_text()
    );
    let cas_finding = buggy_report
        .findings
        .iter()
        .find(|f| f.code == "V080" && f.rule == "cas-linearizability")
        .expect("expected V080 cas-linearizability finding");
    assert!(
        cas_finding
            .counterexample
            .as_ref()
            .and_then(|c| c.timeline_ascii.as_ref())
            .is_some_and(|t| t.contains("If-Match")),
        "expected ASCII timeline in counterexample"
    );

    // Fixed atomic CAS server -> MUST pass cleanly!
    let fixed_state = CasServerState {
        version: Arc::new(AtomicU64::new(1)),
        atomic_cas: true,
        lock: Arc::new(Mutex::new(())),
    };
    let fixed_router = Router::new()
        .route("/items/1", get(cas_get).put(cas_put))
        .with_state(fixed_state);
    let fixed_url = spawn_axum(fixed_router).await;

    let fixed_report = run_concurrent_protocol_checks(&fixed_url, 6, &cfg).await;
    assert!(
        fixed_report.is_ok(),
        "expected fixed CAS server to pass linearizability, got: {}",
        fixed_report.render_text()
    );
    assert!(fixed_report.bounded_ok_count >= 1);
}

// ============================================================================
// 2. Dependency-Preserving `ddmin` Shrinker & Structural JSON Shrinker Tests
// ============================================================================

#[tokio::test]
async fn ddmin_shrinks_20_step_sequence_preserving_dependencies() {
    let mut steps: Vec<SymbolicStep> = Vec::new();
    for i in 0..20usize {
        let mut s = SymbolicStep::new(i, "GET", format!("/noise/{i}"));
        if i == 3 {
            s.method = "POST".into();
            s.path_template = "/users".into();
            s.produces = vec!["user_id".into()];
        } else if i == 11 {
            s.method = "POST".into();
            s.path_template = "/users/{user_id}/tokens".into();
            s.consumes = vec!["user_id".into()];
            s.produces = vec!["token_id".into()];
        } else if i == 17 {
            s.method = "DELETE".into();
            s.path_template = "/users/{user_id}/tokens/{token_id}".into();
            s.consumes = vec!["user_id".into(), "token_id".into()];
        }
        steps.push(s);
    }

    let saw_broken_dep = Arc::new(AtomicBool::new(false));
    let saw_broken_dep_c = Arc::clone(&saw_broken_dep);

    let shrunk = shrink_sequence_async(&steps, move |cand| {
        let flag = Arc::clone(&saw_broken_dep_c);
        async move {
            if !is_dependency_valid(&cand) {
                flag.store(true, Ordering::SeqCst);
                return false;
            }
            let ids: Vec<usize> = cand.iter().map(|s| s.id).collect();
            ids.contains(&3) && ids.contains(&11) && ids.contains(&17)
        }
    })
    .await;

    assert!(
        !saw_broken_dep.load(Ordering::SeqCst),
        "ddmin must NEVER test a candidate that violates producer-consumer dependencies"
    );
    let shrunk_ids: Vec<usize> = shrunk.iter().map(|s| s.id).collect();
    assert_eq!(shrunk_ids, vec![3, 11, 17]);
    assert!(is_dependency_valid(&shrunk));
}

#[tokio::test]
async fn structural_json_and_step_shrinker_reduces_to_minimal_failing_payload() {
    let bloated = json!({
        "metadata": { "trace": "long-irrelevant-string", "tags": ["x", "y", "z"] },
        "user": {
            "name": "Alice Wonderland",
            "age": 42,
            "role": "admin",
            "extra": [1, 2, 3, 4]
        },
        "count": 9999
    });

    // Failure predicate: `user.age >= 10` AND `user.role` is a non-empty string.
    let shrunk_json = shrink_json_value(&bloated, |cand| async move {
        let Some(user) = cand.get("user").and_then(Value::as_object) else {
            return false;
        };
        let age_ok = user
            .get("age")
            .and_then(Value::as_i64)
            .is_some_and(|a| a >= 10);
        let role_ok = user
            .get("role")
            .and_then(Value::as_str)
            .is_some_and(|r| !r.is_empty());
        age_ok && role_ok
    })
    .await;

    assert_eq!(shrunk_json, json!({ "user": { "age": 10, "role": "a" } }));

    // Step-level shrinking drops optional query params & headers while shrinking body.
    let mut step = SymbolicStep::new(0, "POST", "/orders");
    step.query = vec![("debug".into(), "true".into()), ("keep".into(), "1".into())];
    step.headers = vec![
        ("x-noise".into(), "abc".into()),
        ("x-required".into(), "yes".into()),
    ];
    step.body = Some(json!({ "a": 1, "b": "hello-world", "c": [1, 2, 3] }));

    let shrunk_step = shrink_step_async(&step, |cand| async move {
        let has_q = cand.query.iter().any(|(k, _)| k == "keep");
        let has_h = cand.headers.iter().any(|(k, _)| k == "x-required");
        let has_b = cand
            .body
            .as_ref()
            .and_then(|v| v.get("b"))
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty());
        has_q && has_h && has_b
    })
    .await;

    assert_eq!(shrunk_step.query, vec![("keep".into(), "1".into())]);
    assert_eq!(
        shrunk_step.headers,
        vec![("x-required".into(), "yes".into())]
    );
    assert_eq!(shrunk_step.body, Some(json!({ "b": "a" })));
}

// ============================================================================
// 3. Bidirectional Differential Refinement (`check_against_live`) Tests
// ============================================================================

const ITEMS_OPENAPI: &str = r#"
openapi: "3.1.0"
info:
  title: Items API
  version: "1.0.0"
paths:
  /items:
    get:
      operationId: listItems
      parameters:
        - name: limit
          in: query
          required: false
          schema:
            type: integer
      responses:
        "200":
          description: ok
          content:
            application/json:
              schema:
                type: object
                required: [items]
                properties:
                  items:
                    type: array
                    items:
                      type: object
                      required: [id, name, price]
                      properties:
                        id: { type: string }
                        name: { type: string }
                        price: { type: integer }
    post:
      operationId: createItem
      requestBody:
        required: true
        content:
          application/json:
            schema:
              type: object
              required: [name, price]
              properties:
                name: { type: string }
                price: { type: integer }
      responses:
        "201":
          description: created
          content:
            application/json:
              schema:
                type: object
                required: [id, name, price]
                properties:
                  id: { type: string }
                  name: { type: string }
                  price: { type: integer }
  /items/{id}:
    get:
      operationId: getItem
      parameters:
        - name: id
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
                type: object
                required: [id, name, price]
                properties:
                  id: { type: string }
                  name: { type: string }
                  price: { type: integer }
        "404":
          description: not found
    delete:
      operationId: deleteItem
      parameters:
        - name: id
          in: path
          required: true
          schema:
            type: string
      responses:
        "204":
          description: deleted
        "404":
          description: not found
"#;

const ITEMS_MOCK_YAML: &str = r#"
mocks:
  - id: list-items
    match:
      methods: ["GET"]
      url: "exact:/items"
    response:
      status: 200
      headers:
        content-type: application/json
      json:
        items:
          - id: "item-mock-1"
            name: "Widget"
            price: 10
  - id: create-item
    match:
      methods: ["POST"]
      url: "exact:/items"
    response:
      status: 201
      headers:
        content-type: application/json
      json:
        id: "item-mock-2"
        name: "Created"
        price: 25
"#;

#[derive(Clone)]
struct ItemsServerState {
    store: Arc<Mutex<BTreeMap<String, Value>>>,
    next_id: Arc<AtomicU64>,
    buggy: bool,
}

impl ItemsServerState {
    fn new(buggy: bool) -> Self {
        let mut map = BTreeMap::new();
        for i in 1..=5 {
            let id = format!("live-{i}");
            let mut obj = json!({
                "id": id,
                "name": format!("Item {i}"),
                "price": i * 10
            });
            if buggy {
                // (a) provider field removal (`price` removed) + (b) stale mock extra field (`sku` added)
                if let Some(m) = obj.as_object_mut() {
                    m.remove("price");
                    m.insert("sku".into(), json!(format!("SKU-{i}")));
                }
            }
            map.insert(id, obj);
        }
        Self {
            store: Arc::new(Mutex::new(map)),
            next_id: Arc::new(AtomicU64::new(100)),
            buggy,
        }
    }
}

async fn items_list(
    State(state): State<ItemsServerState>,
    Query(q): Query<BTreeMap<String, String>>,
) -> impl IntoResponse {
    let guard = state.store.lock().await;
    let mut vals: Vec<Value> = guard.values().cloned().collect();
    if !state.buggy
        && let Some(lim) = q.get("limit").and_then(|s| s.parse::<usize>().ok())
    {
        vals.truncate(lim);
    }
    // When `buggy == true`, ignores `?limit=2` and returns all 5 items (triggers V078)!
    (StatusCode::OK, Json(json!({ "items": vals })))
}

async fn items_create(
    State(state): State<ItemsServerState>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    let Some(obj) = body.as_object() else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "expected object" })),
        );
    };
    if !state.buggy {
        let name_ok = obj.get("name").and_then(Value::as_str).is_some();
        let price_ok = obj.get("price").and_then(Value::as_i64).is_some();
        if !name_ok || !price_ok {
            return (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(json!({ "error": "missing or invalid required fields" })),
            );
        }
    }
    let id = format!("live-{}", state.next_id.fetch_add(1, Ordering::SeqCst));
    let name = obj
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("unnamed")
        .to_string();
    let price = obj.get("price").and_then(Value::as_i64).unwrap_or(0);
    let record = json!({
        "id": id,
        "name": name,
        "price": price,
    });
    state.store.lock().await.insert(id, record.clone());
    (StatusCode::CREATED, Json(record))
}

async fn items_get(
    State(state): State<ItemsServerState>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    let guard = state.store.lock().await;
    match guard.get(&id) {
        Some(item) => (StatusCode::OK, Json(item.clone())),
        None => (StatusCode::NOT_FOUND, Json(json!({ "error": "not found" }))),
    }
}

async fn items_delete(
    State(state): State<ItemsServerState>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    if state.buggy {
        // BUG (c): Use-After-Free — returns 204 without actually removing the item!
        return StatusCode::NO_CONTENT;
    }
    let mut guard = state.store.lock().await;
    if guard.remove(&id).is_some() {
        StatusCode::NO_CONTENT
    } else {
        StatusCode::NOT_FOUND
    }
}

fn build_items_router(state: ItemsServerState) -> Router {
    Router::new()
        .route("/items", get(items_list).post(items_create))
        .route("/items/{id}", get(items_get).delete(items_delete))
        .with_state(state)
}

#[tokio::test]
async fn differential_refinement_passes_conformant_server_and_cleans_up_lifo() {
    let registry = MockRegistry::new();
    registry
        .load_yaml_str(ITEMS_MOCK_YAML)
        .await
        .expect("load yaml");
    let (table, _) = parse_openapi(ITEMS_OPENAPI).expect("parse openapi");
    let tables = vec![Arc::new(table)];

    let server_state = ItemsServerState::new(false);
    let store_ref = Arc::clone(&server_state.store);
    let base_url = spawn_axum(build_items_router(server_state)).await;

    // 1. Safe mode passes cleanly.
    let safe_cfg = DifferentialConfig {
        target_url: base_url.clone(),
        mode: DiffMode::Safe,
        ..DifferentialConfig::default()
    };
    let safe_report =
        check_against_live(&registry, &tables, &safe_cfg, &CheckConfig::default()).await;
    assert!(
        safe_report.is_ok(),
        "expected Safe differential check to pass, got:\n{}",
        safe_report.render_text()
    );
    assert_eq!(
        store_ref.lock().await.len(),
        5,
        "Safe mode must not mutate live store"
    );

    // 2. Sandbox mode passes cleanly AND LIFO cleanup leaves zero orphaned created items.
    let sandbox_cfg = DifferentialConfig {
        target_url: base_url,
        mode: DiffMode::Sandbox,
        ..DifferentialConfig::default()
    };
    let sandbox_report =
        check_against_live(&registry, &tables, &sandbox_cfg, &CheckConfig::default()).await;
    assert!(
        sandbox_report.is_ok(),
        "expected Sandbox differential check to pass, got:\n{}",
        sandbox_report.render_text()
    );
    assert_eq!(
        store_ref.lock().await.len(),
        5,
        "Sandbox LIFO cleanup stack must remove every created test resource"
    );
}

#[tokio::test]
async fn differential_refinement_catches_all_five_bug_classes_and_shrinks() {
    let registry = MockRegistry::new();
    registry
        .load_yaml_str(ITEMS_MOCK_YAML)
        .await
        .expect("load yaml");
    let (table, _) = parse_openapi(ITEMS_OPENAPI).expect("parse openapi");
    let tables = vec![Arc::new(table)];

    let base_url = spawn_axum(build_items_router(ItemsServerState::new(true))).await;

    let cfg = DifferentialConfig {
        target_url: base_url,
        mode: DiffMode::Sandbox,
        shrink: true,
        ..DifferentialConfig::default()
    };
    let report = check_against_live(&registry, &tables, &cfg, &CheckConfig::default()).await;
    assert!(!report.is_ok());

    let codes: Vec<&str> = report.findings.iter().map(|f| f.code.as_str()).collect();

    // (a) Provider field removal -> V072 (Error)
    let v072 = report
        .findings
        .iter()
        .find(|f| f.code == "V072")
        .unwrap_or_else(|| panic!("expected V072 provider-breaking-drift, got codes: {codes:?}"));
    assert_eq!(v072.severity, DiagnosticSeverity::Error);
    assert!(v072.message.contains("price"));

    // (b) Stale mock extra field -> V073 (Warning)
    let v073 = report
        .findings
        .iter()
        .find(|f| f.code == "V073")
        .unwrap_or_else(|| panic!("expected V073 stale-mock-drift, got codes: {codes:?}"));
    assert_eq!(v073.severity, DiagnosticSeverity::Warning);
    assert!(v073.message.contains("sku"));

    // (c) Use-After-Free (DELETE then GET returns 200) -> V075 (Error, shrunk to <= 3 steps!)
    let v075 = report
        .findings
        .iter()
        .find(|f| f.code == "V075" && f.rule == "use-after-free")
        .unwrap_or_else(|| panic!("expected V075 use-after-free, got codes: {codes:?}"));
    assert_eq!(v075.severity, DiagnosticSeverity::Error);
    let uaf_cx = v075
        .counterexample
        .as_ref()
        .expect("expected shrunk counterexample for V075");
    assert!(
        uaf_cx.steps.len() <= 3,
        "expected UAF sequence shrunk to <= 3 steps (POST, DELETE, GET), got {} steps",
        uaf_cx.steps.len()
    );
    assert!(uaf_cx.self_verified);

    // (d) Broken `?limit=2` returning 5 items -> V078 (Error)
    let v078 = report
        .findings
        .iter()
        .find(|f| f.code == "V078" && f.rule == "metamorphic-limit")
        .unwrap_or_else(|| panic!("expected V078 metamorphic-limit, got codes: {codes:?}"));
    assert_eq!(v078.severity, DiagnosticSeverity::Error);

    // (e) Negative invalid payload returning 201 -> V076 (Error, shrunk!)
    let v076 = report
        .findings
        .iter()
        .find(|f| f.code == "V076")
        .unwrap_or_else(|| panic!("expected V076 negative-data-rejection, got codes: {codes:?}"));
    assert_eq!(v076.severity, DiagnosticSeverity::Error);
    assert!(v076.counterexample.is_some());
}

#[tokio::test]
async fn differential_catches_cross_tenant_bola_when_auth_tokens_supplied() {
    let registry = MockRegistry::new();
    let (table, _) = parse_openapi(ITEMS_OPENAPI).expect("parse openapi");
    let tables = vec![Arc::new(table)];

    // Server ignores Authorization header on GET /items/{id} -> triggers V077!
    let base_url = spawn_axum(build_items_router(ItemsServerState::new(false))).await;

    let cfg = DifferentialConfig {
        target_url: base_url,
        mode: DiffMode::Sandbox,
        auth_a: Some("Bearer tenant-a".into()),
        auth_b: Some("Bearer tenant-b".into()),
        ..DifferentialConfig::default()
    };
    let report = check_against_live(&registry, &tables, &cfg, &CheckConfig::default()).await;
    assert!(
        report.findings.iter().any(|f| f.code == "V077"),
        "expected V077 cross-tenant-bola / ignored-auth finding, got:\n{}",
        report.render_text()
    );
}

#[tokio::test]
async fn differential_supports_post_endpoint_only_smoke() {
    let router = Router::new().route(
        "/ping",
        post(|| async { (StatusCode::OK, Json(json!({ "ok": true }))) }),
    );
    let url = spawn_axum(router).await;
    let registry = MockRegistry::new();
    let cfg = DifferentialConfig {
        target_url: url,
        mode: DiffMode::Safe,
        ..DifferentialConfig::default()
    };
    let report = check_against_live(&registry, &[], &cfg, &CheckConfig::default()).await;
    assert!(report.is_ok());
}

// ============================================================================
// 5. Hardening Regression Tests (H1C)
// ============================================================================

#[tokio::test]
async fn differential_safe_mode_with_concurrency_never_mutates_live_server() {
    let write_hits = Arc::new(AtomicU64::new(0));
    let w1 = Arc::clone(&write_hits);
    let w2 = Arc::clone(&write_hits);
    let w3 = Arc::clone(&write_hits);

    let router = Router::new()
        .route(
            "/items",
            get(|| async {
                (
                    StatusCode::OK,
                    Json(json!({ "items": [{ "id": "1", "name": "a", "price": 5 }] })),
                )
            })
            .post(move || {
                let w = Arc::clone(&w1);
                async move {
                    w.fetch_add(1, Ordering::SeqCst);
                    (
                        StatusCode::CREATED,
                        Json(json!({ "id": "2", "name": "b", "price": 6 })),
                    )
                }
            }),
        )
        .route(
            "/items/{id}",
            get(|| async {
                let mut h = HeaderMap::new();
                h.insert("etag", HeaderValue::from_static("\"v1\""));
                (
                    StatusCode::OK,
                    h,
                    Json(json!({ "id": "1", "name": "a", "price": 5 })),
                )
            })
            .put(move || {
                let w = Arc::clone(&w2);
                async move {
                    w.fetch_add(1, Ordering::SeqCst);
                    (StatusCode::OK, Json(json!({ "id": "1" })))
                }
            })
            .delete(move || {
                let w = Arc::clone(&w3);
                async move {
                    w.fetch_add(1, Ordering::SeqCst);
                    StatusCode::NO_CONTENT
                }
            }),
        );

    let base_url = spawn_axum(router).await;
    let (table, _) = parse_openapi(ITEMS_OPENAPI).expect("parse openapi");
    let registry = MockRegistry::new();

    let cfg = DifferentialConfig {
        target_url: base_url,
        mode: DiffMode::Safe,
        concurrency: Some(4),
        ..DifferentialConfig::default()
    };
    let report =
        check_against_live(&registry, &[Arc::new(table)], &cfg, &CheckConfig::default()).await;

    assert_eq!(
        write_hits.load(Ordering::SeqCst),
        0,
        "Safe mode with concurrency > 1 MUST NEVER issue mutating POST/PUT/DELETE requests!"
    );
    assert!(
        report.findings.iter().any(|f| {
            f.rule == "concurrency-requires-sandbox"
                && f.verdict == FindingVerdict::Unchecked
                && f.severity == DiagnosticSeverity::Info
        }),
        "expected Info/Unchecked note explaining concurrency requires --mode sandbox, got: {:?}",
        report.findings
    );
    assert!(report.is_ok());
}

#[tokio::test]
async fn differential_never_sends_limit_query_to_unpaginated_endpoint() {
    let saw_limit_param = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&saw_limit_param);

    let unpaginated_openapi = r#"
openapi: "3.1.0"
info: { title: Unpaginated API, version: "1.0" }
paths:
  /catalog:
    get:
      operationId: getCatalog
      responses:
        "200":
          description: ok
          content:
            application/json:
              schema:
                type: object
                required: [items]
                properties:
                  items:
                    type: array
                    items:
                      type: object
                      properties:
                        id: { type: string }
"#;
    let router = Router::new().route(
        "/catalog",
        get(move |Query(q): Query<BTreeMap<String, String>>| {
            let f = Arc::clone(&flag);
            async move {
                if q.contains_key("limit") {
                    f.store(true, Ordering::SeqCst);
                }
                (
                    StatusCode::OK,
                    Json(json!({
                        "items": [
                            { "id": "1" }, { "id": "2" }, { "id": "3" }, { "id": "4" }
                        ]
                    })),
                )
            }
        }),
    );

    let base_url = spawn_axum(router).await;
    let (table, _) = parse_openapi(unpaginated_openapi).expect("parse");
    let registry = MockRegistry::new();
    let cfg = DifferentialConfig {
        target_url: base_url,
        mode: DiffMode::Safe,
        ..DifferentialConfig::default()
    };
    let report =
        check_against_live(&registry, &[Arc::new(table)], &cfg, &CheckConfig::default()).await;

    assert!(
        !saw_limit_param.load(Ordering::SeqCst),
        "MR-Limit must NEVER send `?limit=2` to an endpoint without a declared limit query param!"
    );
    assert!(
        report.is_ok(),
        "unpaginated endpoint should pass without false MR-Limit error: {}",
        report.render_text()
    );
}

#[tokio::test]
async fn differential_supports_nested_rest_resources_orgs_projects() {
    let nested_openapi = r#"
openapi: "3.1.0"
info: { title: Nested Org Projects API, version: "1.0" }
paths:
  /orgs/{orgId}/projects:
    get:
      operationId: listOrgProjects
      parameters:
        - name: orgId
          in: path
          required: true
          schema: { type: string, example: "acme" }
      responses:
        "200":
          description: ok
          content:
            application/json:
              schema:
                type: object
                required: [items]
                properties:
                  items:
                    type: array
                    items:
                      type: object
                      required: [id, name]
                      properties:
                        id: { type: string }
                        name: { type: string }
    post:
      operationId: createOrgProject
      parameters:
        - name: orgId
          in: path
          required: true
          schema: { type: string, example: "acme" }
      requestBody:
        required: true
        content:
          application/json:
            schema:
              type: object
              required: [name]
              properties:
                name: { type: string }
      responses:
        "201":
          description: created
          content:
            application/json:
              schema:
                type: object
                required: [id, name]
                properties:
                  id: { type: string }
                  name: { type: string }
  /orgs/{orgId}/projects/{projectId}:
    get:
      operationId: getOrgProject
      parameters:
        - name: orgId
          in: path
          required: true
          schema: { type: string, example: "acme" }
        - name: projectId
          in: path
          required: true
          schema: { type: string }
      responses:
        "200":
          description: ok
          content:
            application/json:
              schema:
                type: object
                required: [id, name]
                properties:
                  id: { type: string }
                  name: { type: string }
        "404":
          description: not found
    delete:
      operationId: deleteOrgProject
      parameters:
        - name: orgId
          in: path
          required: true
          schema: { type: string, example: "acme" }
        - name: projectId
          in: path
          required: true
          schema: { type: string }
      responses:
        "204":
          description: deleted
"#;

    let store: Arc<Mutex<BTreeMap<String, Value>>> = Arc::new(Mutex::new(BTreeMap::new()));
    let hit_nested_post = Arc::new(AtomicBool::new(false));
    let s1 = Arc::clone(&store);
    let s2 = Arc::clone(&store);
    let s3 = Arc::clone(&store);
    let s4 = Arc::clone(&store);
    let hit_flag = Arc::clone(&hit_nested_post);

    let router = Router::new()
        .route(
            "/orgs/{orgId}/projects",
            get(move |Path(_org): Path<String>| {
                let st = Arc::clone(&s1);
                async move {
                    let vals: Vec<Value> = st.lock().await.values().cloned().collect();
                    (StatusCode::OK, Json(json!({ "items": vals })))
                }
            })
            .post(move |Path(_org): Path<String>, Json(body): Json<Value>| {
                let st = Arc::clone(&s2);
                let hf = Arc::clone(&hit_flag);
                async move {
                    hf.store(true, Ordering::SeqCst);
                    let Some(name) = body.get("name").and_then(Value::as_str) else {
                        return (
                            StatusCode::BAD_REQUEST,
                            Json(json!({ "error": "missing name" })),
                        );
                    };
                    let id = format!("proj-{}", uuid::Uuid::new_v4());
                    let rec = json!({ "id": id, "name": name });
                    st.lock().await.insert(id, rec.clone());
                    (StatusCode::CREATED, Json(rec))
                }
            }),
        )
        .route(
            "/orgs/{orgId}/projects/{projectId}",
            get(move |Path((_org, pid)): Path<(String, String)>| {
                let st = Arc::clone(&s3);
                async move {
                    match st.lock().await.get(&pid) {
                        Some(v) => (StatusCode::OK, Json(v.clone())),
                        None => (StatusCode::NOT_FOUND, Json(json!({ "error": "not found" }))),
                    }
                }
            })
            .delete(move |Path((_org, pid)): Path<(String, String)>| {
                let st = Arc::clone(&s4);
                async move {
                    let _ = st.lock().await.remove(&pid);
                    StatusCode::NO_CONTENT
                }
            }),
        );

    let base_url = spawn_axum(router).await;
    let (table, _) = parse_openapi(nested_openapi).expect("parse nested openapi");
    let registry = MockRegistry::new();
    let cfg = DifferentialConfig {
        target_url: base_url,
        mode: DiffMode::Sandbox,
        ..DifferentialConfig::default()
    };
    let report =
        check_against_live(&registry, &[Arc::new(table)], &cfg, &CheckConfig::default()).await;

    assert!(
        hit_nested_post.load(Ordering::SeqCst),
        "expected nested POST /orgs/{{orgId}}/projects to be executed!"
    );
    assert!(
        report.is_ok(),
        "conformant nested REST resource should pass cleanly, got:\n{}",
        report.render_text()
    );
    assert!(
        store.lock().await.is_empty(),
        "LIFO cleanup must remove created nested projects"
    );
}

#[tokio::test]
async fn differential_masks_volatile_uuid_and_timestamps_without_false_positives() {
    let mock_yaml = r#"
mocks:
  - id: status-endpoint
    match:
      methods: ["GET"]
      url: "exact:/status"
    response:
      status: 200
      headers:
        content-type: application/json
      json:
        id: "11111111-1111-4111-8111-111111111111"
        request_id: "req-mock-001"
        created_at: "2026-01-01T00:00:00Z"
        updated_at: "2026-01-01T00:00:00Z"
        service: "billing"
        version: "1.0"
"#;
    let registry = MockRegistry::new();
    registry.load_yaml_str(mock_yaml).await.expect("load yaml");

    let router = Router::new().route(
        "/status",
        get(|| async {
            (
                StatusCode::OK,
                Json(json!({
                    "id": uuid::Uuid::new_v4().to_string(),
                    "request_id": format!("req-live-{}", uuid::Uuid::new_v4()),
                    "created_at": "2026-06-15T14:22:33Z",
                    "updated_at": "2026-06-15T14:22:34Z",
                    "service": "billing",
                    "version": "1.0"
                })),
            )
        }),
    );
    let base_url = spawn_axum(router).await;
    let cfg = DifferentialConfig {
        target_url: base_url,
        mode: DiffMode::Safe,
        ..DifferentialConfig::default()
    };
    let report = check_against_live(&registry, &[], &cfg, &CheckConfig::default()).await;
    assert!(
        report.findings.is_empty(),
        "volatile UUID/timestamp differences must produce ZERO findings, got: {:?}",
        report.findings
    );
    assert!(report.is_ok());

    // Now return a non-volatile constant change (`version: "2.0"`) -> caught as V079!
    let router_drift = Router::new().route(
        "/status",
        get(|| async {
            (
                StatusCode::OK,
                Json(json!({
                    "id": uuid::Uuid::new_v4().to_string(),
                    "request_id": "req-live-999",
                    "created_at": "2026-06-15T14:22:33Z",
                    "updated_at": "2026-06-15T14:22:34Z",
                    "service": "billing",
                    "version": "2.0"
                })),
            )
        }),
    );
    let drift_url = spawn_axum(router_drift).await;
    let drift_cfg = DifferentialConfig {
        target_url: drift_url,
        mode: DiffMode::Safe,
        ..DifferentialConfig::default()
    };
    let drift_report =
        check_against_live(&registry, &[], &drift_cfg, &CheckConfig::default()).await;
    assert!(
        drift_report
            .findings
            .iter()
            .any(|f| f.code == "V079" && f.message.contains("/version")),
        "expected non-volatile constant drift finding at /version, got: {:?}",
        drift_report.findings
    );
}

#[tokio::test]
async fn linearizability_404_target_returns_unchecked_not_vacuous_linearizable() {
    let router = Router::new(); // 404 on every route
    let base_url = spawn_axum(router).await;
    let cfg = LinearizabilityConfig::default();

    let report = run_concurrent_protocol_checks(&base_url, 4, &cfg).await;
    assert_eq!(
        report.bounded_ok_count, 0,
        "404 target must NEVER produce vacuous bounded_ok passes"
    );
    assert!(
        report.unchecked_count >= 3,
        "expected all 3 protocol checks to emit FindingVerdict::Unchecked, got: {:?}",
        report.findings
    );
    assert!(report.findings.iter().any(|f| f.code == "U080"));
    assert!(report.findings.iter().any(|f| f.code == "U081"));
    assert!(report.findings.iter().any(|f| f.code == "U082"));
}

#[test]
fn bounded_staleness_failed_write_does_not_evict_lag_window() {
    // max_lag = 1 => window holds [v0 (Absent), v1 (Present("a"))] or [v1, v2].
    // A failed no-op write (e.g. PUT returning 404 on Absent, or DELETE returning 404 on Deleted)
    // MUST NOT advance latest_version or evict valid snapshots!
    let spec = BoundedStalenessSpec::new(CrudSpec, 1);
    let ops = vec![
        TimedOp {
            op_id: 1,
            client_id: 1,
            call_ns: 0,
            ret_ns: 10,
            input: BoundedOp {
                client_id: 1,
                is_read: false,
                inner: CrudOp::Create {
                    entity: "doc".into(),
                    key: "k1".into(),
                    value: "v1".into(),
                },
            },
            output: CrudResp {
                status: 201,
                value: Some("v1".into()),
            },
        },
        TimedOp {
            op_id: 2,
            client_id: 1,
            call_ns: 15,
            ret_ns: 25,
            input: BoundedOp {
                client_id: 1,
                is_read: false,
                inner: CrudOp::Put {
                    entity: "doc".into(),
                    key: "k1".into(),
                    value: "v2".into(),
                },
            },
            output: CrudResp {
                status: 200,
                value: Some("v2".into()),
            },
        },
        // Repeated no-op write (PUT identical value "v2") should NOT evict lag-1 snapshot "v1"!
        TimedOp {
            op_id: 3,
            client_id: 1,
            call_ns: 30,
            ret_ns: 40,
            input: BoundedOp {
                client_id: 1,
                is_read: false,
                inner: CrudOp::Put {
                    entity: "doc".into(),
                    key: "k1".into(),
                    value: "v2".into(),
                },
            },
            output: CrudResp {
                status: 200,
                value: Some("v2".into()),
            },
        },
        // Client 2 reads lag-1 snapshot "v1" — must STILL be Linearizable!
        TimedOp {
            op_id: 4,
            client_id: 2,
            call_ns: 45,
            ret_ns: 55,
            input: BoundedOp {
                client_id: 2,
                is_read: true,
                inner: CrudOp::Get {
                    entity: "doc".into(),
                    key: "k1".into(),
                },
            },
            output: CrudResp {
                status: 200,
                value: Some("v1".into()),
            },
        },
    ];
    let res = check_linearizability(&spec, &ops, &LinearizabilityConfig::default());
    assert!(
        matches!(res, LinearizabilityOutcome::Linearizable { .. }),
        "no-op write must not evict valid lag-1 snapshot, got: {res:?}"
    );
}

#[tokio::test]
async fn linearizability_discovers_openapi_cas_endpoint_with_auth_and_real_requests() {
    let docs_openapi = r#"
openapi: "3.1.0"
info: { title: Docs CAS API, version: "1.0" }
paths:
  /documents/{docId}:
    get:
      operationId: getDoc
      parameters:
        - name: docId
          in: path
          required: true
          schema: { type: string }
      responses:
        "200": { description: ok }
    put:
      operationId: updateDoc
      parameters:
        - name: docId
          in: path
          required: true
          schema: { type: string }
      requestBody:
        required: true
        content:
          application/json:
            schema:
              type: object
              required: [title]
              properties:
                title: { type: string }
      responses:
        "200": { description: ok }
"#;
    let (table, _) = parse_openapi(docs_openapi).expect("parse docs openapi");
    let tables = vec![Arc::new(table)];

    let version = Arc::new(AtomicU64::new(1));
    let v_get = Arc::clone(&version);
    let v_put = Arc::clone(&version);

    // Requires Authorization: Bearer secret-token and has a buggy non-atomic CAS race!
    let router = Router::new().route(
        "/documents/{docId}",
        get(move |headers: HeaderMap| {
            let vg = Arc::clone(&v_get);
            async move {
                if headers.get("authorization").and_then(|v| v.to_str().ok())
                    != Some("Bearer secret-token")
                {
                    return (
                        StatusCode::UNAUTHORIZED,
                        HeaderMap::new(),
                        Json(json!({ "error": "unauthorized" })),
                    );
                }
                let v = vg.load(Ordering::SeqCst);
                let mut h = HeaderMap::new();
                h.insert("etag", HeaderValue::from_str(&format!("\"d{v}\"")).unwrap());
                (StatusCode::OK, h, Json(json!({ "title": "doc" })))
            }
        })
        .put(move |headers: HeaderMap, Json(body): Json<Value>| {
            let vp = Arc::clone(&v_put);
            async move {
                if headers.get("authorization").and_then(|v| v.to_str().ok())
                    != Some("Bearer secret-token")
                {
                    return (
                        StatusCode::UNAUTHORIZED,
                        HeaderMap::new(),
                        Json(json!({ "error": "unauthorized" })),
                    );
                }
                if body.get("title").and_then(Value::as_str).is_none() {
                    return (
                        StatusCode::BAD_REQUEST,
                        HeaderMap::new(),
                        Json(json!({ "error": "missing title" })),
                    );
                }
                // Buggy TOCTOU CAS check
                let cur = vp.load(Ordering::SeqCst);
                let expected = format!("\"d{cur}\"");
                if headers.get("if-match").and_then(|v| v.to_str().ok()) != Some(expected.as_str())
                {
                    return (
                        StatusCode::PRECONDITION_FAILED,
                        HeaderMap::new(),
                        Json(json!({ "error": "stale" })),
                    );
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                let next = vp.fetch_add(1, Ordering::SeqCst) + 1;
                let mut h = HeaderMap::new();
                h.insert(
                    "etag",
                    HeaderValue::from_str(&format!("\"d{next}\"")).unwrap(),
                );
                (StatusCode::OK, h, Json(json!({ "title": "updated" })))
            }
        }),
    );

    let base_url = spawn_axum(router).await;
    let report = run_concurrent_protocol_checks_with_context(
        &base_url,
        5,
        &tables,
        Some("Bearer secret-token"),
        &LinearizabilityConfig::default(),
    )
    .await;

    let cas_finding = report
        .findings
        .iter()
        .find(|f| f.code == "V080" && f.rule == "cas-linearizability")
        .unwrap_or_else(|| {
            panic!(
                "expected V080 cas-linearizability finding on OpenAPI-discovered /documents route, got:\n{}",
                report.render_text()
            )
        });
    let cx = cas_finding.counterexample.as_ref().expect("counterexample");
    assert!(!cx.steps.is_empty());
    assert_eq!(cx.steps[0].request.method, "PUT");
    assert!(cx.steps[0].request.url.contains("/documents/"));
    assert!(
        cx.steps[0]
            .request
            .headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("if-match")),
        "expected If-Match header on counterexample step"
    );
    assert!(cx.steps[0].request.body.is_some());
}

#[tokio::test]
async fn shrink_respects_probe_budget_handles_duplicate_ids_and_middle_cuts_strings() {
    // 1. Probe budget strictly caps invocations on sequence & step shrinking.
    let mut seq = Vec::new();
    for i in 0..16 {
        seq.push(SymbolicStep::new(i, "GET", format!("/step/{i}")));
    }
    let probes = Arc::new(AtomicU64::new(0));
    let p_c = Arc::clone(&probes);
    let _ = shrink_sequence_async_with_budget(&seq, 5, move |_cand| {
        let p = Arc::clone(&p_c);
        async move {
            p.fetch_add(1, Ordering::SeqCst);
            false
        }
    })
    .await;
    assert!(
        probes.load(Ordering::SeqCst) <= 5,
        "sequence shrinker exceeded probe budget: {}",
        probes.load(Ordering::SeqCst)
    );

    let mut big_step = SymbolicStep::new(0, "POST", "/items");
    big_step.query = (0..10).map(|i| (format!("q{i}"), "v".into())).collect();
    big_step.headers = (0..10).map(|i| (format!("x-h{i}"), "v".into())).collect();
    big_step.body = Some(json!({ "a": "long-string-here", "b": 1000, "c": [1, 2, 3, 4] }));
    let step_probes = Arc::new(AtomicU64::new(0));
    let sp_c = Arc::clone(&step_probes);
    let _ = shrink_step_async_with_budget(&big_step, 4, move |_cand| {
        let p = Arc::clone(&sp_c);
        async move {
            p.fetch_add(1, Ordering::SeqCst);
            false
        }
    })
    .await;
    assert!(
        step_probes.load(Ordering::SeqCst) <= 4,
        "step shrinker exceeded probe budget: {}",
        step_probes.load(Ordering::SeqCst)
    );

    // 2. Duplicate `step.id`s (all `id == 0`) do NOT collide in memoization!
    let dup_seq = vec![
        SymbolicStep::new(0, "GET", "/noise-a"),
        SymbolicStep::new(0, "GET", "/noise-b"),
        SymbolicStep::new(0, "POST", "/trigger"),
        SymbolicStep::new(0, "GET", "/noise-c"),
    ];
    let shrunk_dup = shrink_sequence_async(&dup_seq, |cand| async move {
        cand.iter().any(|s| s.path_template == "/trigger")
    })
    .await;
    assert_eq!(shrunk_dup.len(), 1);
    assert_eq!(shrunk_dup[0].path_template, "/trigger");

    // 3. Middle-cut shrinks `"{aaaaaaa}"` cleanly down to `"{}"`!
    let delimited = json!("{aaaaaaa}");
    let shrunk_str = shrink_json_value(&delimited, |cand| async move {
        cand.as_str()
            .is_some_and(|s| s.starts_with('{') && s.ends_with('}'))
    })
    .await;
    assert_eq!(shrunk_str, json!("{}"));

    // 4. u64 > i64::MAX shrinks toward 0 without truncation!
    let big_u64 = u64::MAX - 10;
    let big_val = json!(big_u64);
    let min_target = (i64::MAX as u64) + 5;
    let shrunk_u64 = shrink_json_value(&big_val, move |cand| async move {
        cand.as_u64().is_some_and(|n| n >= min_target)
    })
    .await;
    assert_eq!(shrunk_u64.as_u64(), Some(min_target));
}
