//! Comprehensive Phase V2 (TEFSM Model Checker & `invariants:` Compiler) test suite.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use ferrimock::config::MockCollectionConfig;
use ferrimock::engine::MockRegistry;
use ferrimock_verify::tefsm::{
    GuardStatus, InstanceLocalState, ScalarsetState, TefsmModel, analyze_guard_expr,
    check_machines_and_invariants, explore_scalarset_state_space, export_quint,
};
use ferrimock_verify::verdict::{CheckConfig, DiagnosticSeverity, FindingVerdict};

// ============================================================================
// 1. `shipped-never-cancelled`: Global `on.cancel`, 3-step BFS & Guard Witness
// ============================================================================

#[tokio::test]
async fn test_shipped_never_cancelled_minimal_bfs_and_guard_witness() {
    let yaml = r#"
machines:
  order:
    guards:
      positive_total: "body_json.total > 0"
    on:
      cancel: cancelled
    states:
      - name: draft
        on:
          pay: { target: paid, guard: positive_total }
      - name: paid
        on:
          ship: shipped
      - name: shipped
      - name: cancelled
mocks:
  - id: pay-order
    match:
      method: POST
      url: /api/orders/:id/pay
    fire:
      machine: order
      event: pay
      key: "{{ captures.id }}"
    response:
      status: 200
      json: { ok: true }
  - id: ship-order
    match:
      method: POST
      url: /api/orders/:id/ship
    fire:
      machine: order
      event: ship
      key: "{{ captures.id }}"
    response:
      status: 200
      json: { ok: true }
  - id: cancel-order
    match:
      method: POST
      url: /api/orders/:id/cancel
    fire:
      machine: order
      event: cancel
      key: "{{ captures.id }}"
    response:
      status: 200
      json: { ok: true }
invariants:
  - id: shipped-never-cancelled
    machine: order
    never: "state == 'cancelled' after state == 'shipped'"
"#;

    let registry = MockRegistry::isolated();
    registry.load_yaml_str(yaml).await.unwrap();

    let out = check_machines_and_invariants(&registry, &[], &CheckConfig::default());
    let finding = out
        .findings
        .iter()
        .find(|f| f.subject == "shipped-never-cancelled")
        .expect("expected shipped-never-cancelled violation");

    assert_eq!(finding.code, "V034");
    assert_eq!(finding.rule, "invariant-never");
    assert_eq!(finding.verdict, FindingVerdict::Violated);
    assert_eq!(finding.severity, DiagnosticSeverity::Error);

    let ce = finding
        .counterexample
        .as_ref()
        .expect("counterexample required");
    assert!(ce.self_verified, "counterexample must be self-verified");
    assert_eq!(ce.loop_start, None);
    // Exact minimal 3-step BFS trace: draft -> paid -> shipped -> cancelled
    assert_eq!(ce.steps.len(), 3, "expected 3-step minimal trace: {:#?}", ce.steps);

    // Step 0: POST /api/orders/ord-1/pay with concrete JSON body `{"total": 1}`
    assert_eq!(ce.steps[0].request.method, "POST");
    assert_eq!(ce.steps[0].request.url, "/api/orders/ord-1/pay");
    let body_json: serde_json::Value = serde_json::from_str(
        ce.steps[0]
            .request
            .body
            .as_deref()
            .expect("step 0 must synthesize concrete JSON body satisfying body_json.total > 0"),
    )
    .unwrap();
    assert_eq!(body_json, serde_json::json!({ "total": 1 }));
    assert!(
        ce.steps[0]
            .actual_note
            .as_deref()
            .unwrap_or("")
            .contains("draft --pay--> paid")
    );

    // Step 1: paid --ship--> shipped
    assert_eq!(ce.steps[1].request.url, "/api/orders/ord-1/ship");
    assert!(
        ce.steps[1]
            .actual_note
            .as_deref()
            .unwrap_or("")
            .contains("paid --ship--> shipped")
    );

    // Step 2: shipped --cancel--> cancelled (via global on.cancel)
    assert_eq!(ce.steps[2].request.url, "/api/orders/ord-1/cancel");
    let step2_note = ce.steps[2].actual_note.as_deref().unwrap_or("");
    assert!(step2_note.contains("shipped --cancel--> cancelled"));
    assert!(step2_note.contains("global"));
}

#[tokio::test]
async fn test_shipped_never_cancelled_proved_when_global_cancel_shadowed() {
    let yaml = r#"
machines:
  order:
    on:
      cancel: cancelled
    states:
      - name: draft
        on:
          pay: paid
      - name: paid
        on:
          ship: shipped
      - name: shipped
        on:
          cancel: shipped
      - name: cancelled
invariants:
  - id: shipped-never-cancelled
    machine: order
    never: "state == 'cancelled' after state == 'shipped'"
"#;

    let registry = MockRegistry::isolated();
    registry.load_yaml_str(yaml).await.unwrap();

    let out = check_machines_and_invariants(&registry, &[], &CheckConfig::default());
    assert!(
        !out.findings
            .iter()
            .any(|f| f.subject == "shipped-never-cancelled" && f.verdict == FindingVerdict::Violated),
        "expected shipped-never-cancelled to be proved when shadowed: {:#?}",
        out.findings
    );
    assert!(out.proved_count >= 1);
}

// ============================================================================
// 2. `precedes`: `ship-requires-payment` (Violation & Proof)
// ============================================================================

#[tokio::test]
async fn test_precedes_catches_shortcut_and_proves_valid_machine() {
    let buggy_yaml = r"
machines:
  order:
    states:
      - name: draft
        on:
          pay: paid
          express_ship: shipped
      - name: paid
        on:
          ship: shipped
      - name: shipped
invariants:
  - id: ship-requires-payment
    machine: order
    precedes:
      before: paid
      target: shipped
";

    let registry = MockRegistry::isolated();
    registry.load_yaml_str(buggy_yaml).await.unwrap();
    let out = check_machines_and_invariants(&registry, &[], &CheckConfig::default());

    let finding = out
        .findings
        .iter()
        .find(|f| f.subject == "ship-requires-payment")
        .expect("expected precedes violation for shortcut draft -> shipped");
    assert_eq!(finding.code, "V034");
    assert_eq!(finding.rule, "invariant-precedes");
    assert_eq!(finding.verdict, FindingVerdict::Violated);
    let ce = finding.counterexample.as_ref().unwrap();
    assert_eq!(ce.steps.len(), 1, "minimal shortcut should be 1 step");
    assert!(
        ce.steps[0]
            .actual_note
            .as_deref()
            .unwrap_or("")
            .contains("draft --express_ship--> shipped")
    );

    // Now test the fixed valid machine: draft -> paid -> shipped
    let valid_yaml = r"
machines:
  order:
    states:
      - name: draft
        on:
          pay: paid
      - name: paid
        on:
          ship: shipped
      - name: shipped
invariants:
  - id: ship-requires-payment
    machine: order
    precedes:
      before: paid
      target: shipped
";

    let valid_reg = MockRegistry::isolated();
    valid_reg.load_yaml_str(valid_yaml).await.unwrap();
    let valid_out = check_machines_and_invariants(&valid_reg, &[], &CheckConfig::default());
    assert!(
        valid_out.findings.is_empty(),
        "valid machine should have zero findings: {:#?}",
        valid_out.findings
    );
    assert!(valid_out.proved_count >= 1);
}

// ============================================================================
// 3. `eventually` Liveness: Livelock Lasso & Weak-Fairness Timer Escape
// ============================================================================

#[tokio::test]
async fn test_eventually_liveness_catches_livelock_lasso() {
    let yaml = r"
machines:
  settlement:
    states:
      - name: created
        on:
          submit: pending
      - name: pending
        on:
          retry: retrying
          complete: settled
      - name: retrying
        on:
          back: pending
      - name: settled
invariants:
  - id: pending-eventually-settled
    machine: settlement
    eventually:
      trigger: pending
      target: settled
";

    let registry = MockRegistry::isolated();
    registry.load_yaml_str(yaml).await.unwrap();
    let out = check_machines_and_invariants(&registry, &[], &CheckConfig::default());

    let finding = out
        .findings
        .iter()
        .find(|f| f.subject == "pending-eventually-settled")
        .expect("expected liveness violation for pending <-> retrying livelock");
    assert_eq!(finding.code, "V034");
    assert_eq!(finding.rule, "invariant-eventually");
    assert_eq!(finding.verdict, FindingVerdict::Violated);

    let ce = finding
        .counterexample
        .as_ref()
        .expect("liveness lasso required");
    assert!(
        ce.loop_start.is_some(),
        "liveness counterexample must be a lasso with loop_start: {ce:#?}"
    );
    let ls = ce.loop_start.unwrap();
    assert_eq!(ls, 1, "stem is created --submit--> pending (1 step)");
    assert_eq!(
        ce.steps.len(),
        3,
        "stem (1) + cycle pending -> retrying -> pending (2) = 3 steps: {:#?}",
        ce.steps
    );
    assert!(ce.timeline_ascii.as_deref().unwrap_or("").contains("LOOP"));
}

#[tokio::test]
async fn test_eventually_liveness_proved_with_weak_fairness_timer_escape() {
    // State `pending` has a self-loop `poll -> pending` AND an urgent `after: 5s -> settled` timer.
    // Under weak fairness of urgent timers, staying in `pending` forever starves the 5s timer,
    // so liveness `pending -> eventually settled` is PROVED!
    let yaml = r"
machines:
  settlement:
    states:
      - name: pending
        on:
          poll: pending
        after:
          5s: settled
      - name: settled
invariants:
  - id: pending-eventually-settled
    machine: settlement
    eventually:
      trigger: pending
      target: settled
";

    let registry = MockRegistry::isolated();
    registry.load_yaml_str(yaml).await.unwrap();
    let out = check_machines_and_invariants(&registry, &[], &CheckConfig::default());

    assert!(
        !out.findings
            .iter()
            .any(|f| f.subject == "pending-eventually-settled" && f.verdict == FindingVerdict::Violated),
        "weak fairness timer escape should prove liveness: {:#?}",
        out.findings
    );
    assert!(out.proved_count >= 1);
}

// ============================================================================
// 4. Bounded Response (`within: "10s"`): Catching `30s` Timer & Proving `5s`
// ============================================================================

#[tokio::test]
async fn test_bounded_response_catches_30s_timer_exceeding_10s_sla() {
    let slow_yaml = r"
machines:
  job:
    states:
      - name: pending
        after:
          30s: settled
      - name: settled
invariants:
  - id: settle-within-10s
    machine: job
    eventually:
      trigger: pending
      target: settled
      within: 10s
";

    let registry = MockRegistry::isolated();
    registry.load_yaml_str(slow_yaml).await.unwrap();
    let out = check_machines_and_invariants(&registry, &[], &CheckConfig::default());

    let finding = out
        .findings
        .iter()
        .find(|f| f.subject == "settle-within-10s")
        .expect("expected bounded-response violation when 30s timer exceeds 10s SLA");
    assert_eq!(finding.code, "V034");
    assert_eq!(finding.rule, "invariant-bounded-response");
    assert_eq!(finding.verdict, FindingVerdict::Violated);

    let ce = finding.counterexample.as_ref().unwrap();
    assert_eq!(ce.steps.len(), 1);
    assert_eq!(ce.steps[0].advance_clock_ms, Some(30_000));
    assert!(ce.self_verified);

    // Now verify a 5s timer satisfies the 10s SLA and is PROVED
    let fast_yaml = r"
machines:
  job:
    states:
      - name: pending
        after:
          5s: settled
      - name: settled
invariants:
  - id: settle-within-10s
    machine: job
    eventually:
      trigger: pending
      target: settled
      within: 10s
";
    let fast_reg = MockRegistry::isolated();
    fast_reg.load_yaml_str(fast_yaml).await.unwrap();
    let fast_out = check_machines_and_invariants(&fast_reg, &[], &CheckConfig::default());
    assert!(
        fast_out.findings.is_empty(),
        "5s timer within 10s SLA should be proved cleanly: {:#?}",
        fast_out.findings
    );
    assert!(fast_out.proved_count >= 1);
}

// ============================================================================
// 5. Zero-Config Built-In Proofs: V030, V031, V032, V033, V035, V036
// ============================================================================

#[tokio::test]
async fn test_zero_config_v030_disconnected_cycle_and_v035_unsat_guard() {
    let yaml = r#"
machines:
  workflow:
    guards:
      impossible: "body_json.amount > 100 and body_json.amount < 50"
      always_ok: "body_json.flag == true or body_json.flag != true"
    states:
      - name: start
        on:
          go: done
          secret: locked
      - name: done
      - name: locked
        on:
          unlock: done
      - name: orphan_a
        on:
          ping: orphan_b
      - name: orphan_b
        on:
          pong: orphan_a
"#;

    // Attach impossible guard on start -> locked by editing YAML with guarded edge
    let yaml_guarded = yaml.replace(
        "secret: locked",
        "secret: { target: locked, guard: impossible }",
    );

    let registry = MockRegistry::isolated();
    registry.load_yaml_str(&yaml_guarded).await.unwrap();
    let out = check_machines_and_invariants(&registry, &[], &CheckConfig::default());

    // V035: unsatisfiable guard
    assert!(
        out.findings
            .iter()
            .any(|f| f.code == "V035" && f.subject == "workflow.impossible"),
        "expected V035 for impossible guard: {:#?}",
        out.findings
    );

    // V036: tautological guard (info)
    assert!(
        out.findings.iter().any(|f| f.code == "V036"
            && f.subject == "workflow.always_ok"
            && f.severity == DiagnosticSeverity::Info),
        "expected V036 info for tautological guard: {:#?}",
        out.findings
    );

    // V030: unreachable disconnected cycle orphan_a <-> orphan_b AND unreachable `locked` behind unsat guard
    let unreachable_subjects: Vec<&str> = out
        .findings
        .iter()
        .filter(|f| f.code == "V030")
        .map(|f| f.subject.as_str())
        .collect();
    assert!(
        unreachable_subjects.contains(&"workflow.orphan_a"),
        "orphan_a must be flagged V030: {unreachable_subjects:?}"
    );
    assert!(
        unreachable_subjects.contains(&"workflow.orphan_b"),
        "orphan_b must be flagged V030: {unreachable_subjects:?}"
    );
    assert!(
        unreachable_subjects.contains(&"workflow.locked"),
        "locked behind unsat guard must be flagged V030: {unreachable_subjects:?}"
    );
}

#[tokio::test]
async fn test_v031_non_terminal_deadlock_explicit_and_zero_config() {
    // Case A: Explicit `terminal: [done]` catches dead-end `stuck`
    let yaml_explicit = r"
machines:
  task:
    states:
      - name: queued
        on:
          run: stuck
          finish: done
      - name: stuck
      - name: done
invariants:
  - id: task-terminals
    machine: task
    terminal: [done]
";

    let reg = MockRegistry::isolated();
    reg.load_yaml_str(yaml_explicit).await.unwrap();
    let out = check_machines_and_invariants(&reg, &[], &CheckConfig::default());

    let deadlock = out
        .findings
        .iter()
        .find(|f| f.code == "V031" && f.subject == "task.stuck")
        .expect("expected V031 non-terminal deadlock for task.stuck");
    assert_eq!(deadlock.verdict, FindingVerdict::Violated);
    assert!(deadlock.counterexample.is_some());

    // Case B: Zero-config (NO `invariants:`!) catches state whose only outgoing edge has an unsat guard
    let yaml_zero_cfg = r#"
machines:
  pipeline:
    guards:
      never_holds: "headers.x_role == 'admin' and headers.x_role == 'guest'"
    states:
      - name: init
        on:
          enter: blocked
      - name: blocked
        on:
          proceed: { target: finished, guard: never_holds }
      - name: finished
"#;

    let reg2 = MockRegistry::isolated();
    reg2.load_yaml_str(yaml_zero_cfg).await.unwrap();
    let out2 = check_machines_and_invariants(&reg2, &[], &CheckConfig::default());

    assert!(
        out2.findings
            .iter()
            .any(|f| f.code == "V031" && f.subject == "pipeline.blocked"),
        "zero-config V031 must catch state whose outgoing edges are all disabled: {:#?}",
        out2.findings
    );
}

#[tokio::test]
async fn test_zero_config_v032_shadowed_timer_and_timer_zeno_cycle() {
    let yaml = r"
machines:
  timers:
    states:
      - name: waiting
        after:
          5s: fast_done
          30s: slow_dead
        on:
          enter_loop: loop_a
      - name: fast_done
      - name: slow_dead
      - name: loop_a
        after:
          5s: loop_b
      - name: loop_b
        after:
          5s: loop_a
";

    let reg = MockRegistry::isolated();
    reg.load_yaml_str(yaml).await.unwrap();
    let out = check_machines_and_invariants(&reg, &[], &CheckConfig::default());

    // Shadowed 30s timer on `waiting`
    assert!(
        out.findings
            .iter()
            .any(|f| f.code == "V032" && f.rule == "shadowed-timer" && f.subject == "timers.waiting"),
        "expected V032 shadowed-timer on timers.waiting: {:#?}",
        out.findings
    );

    // `slow_dead` is also semantically unreachable because its only incoming timer is shadowed!
    assert!(
        out.findings
            .iter()
            .any(|f| f.code == "V030" && f.subject == "timers.slow_dead"),
        "expected V030 for slow_dead behind shadowed timer: {:#?}",
        out.findings
    );

    // Timer-only cycle loop_a <-> loop_b
    let cycle = out
        .findings
        .iter()
        .find(|f| f.code == "V032" && f.rule == "timer-cycle")
        .expect("expected V032 timer-cycle for loop_a <-> loop_b");
    let ce = cycle
        .counterexample
        .as_ref()
        .expect("timer cycle should emit a lasso counterexample");
    assert!(ce.loop_start.is_some());
    assert!(ce.steps.iter().any(|s| s.advance_clock_ms == Some(5_000)));

    // Zero-duration Zeno loop (0ms -> 0ms)
    let zeno_yaml = r"
machines:
  zeno:
    states:
      - name: a
        after:
          0ms: b
      - name: b
        after:
          0ms: a
";
    let zeno_reg = MockRegistry::isolated();
    zeno_reg.load_yaml_str(zeno_yaml).await.unwrap();
    let zeno_out = check_machines_and_invariants(&zeno_reg, &[], &CheckConfig::default());
    assert!(
        zeno_out
            .findings
            .iter()
            .any(|f| f.code == "V032" && f.rule == "timer-zeno-loop"),
        "expected V032 timer-zeno-loop for 0ms cycle: {:#?}",
        zeno_out.findings
    );
}

#[tokio::test]
async fn test_zero_config_v033_missing_states_handler_arm() {
    let yaml = r#"
machines:
  order:
    states:
      - name: draft
        on:
          pay: paid
      - name: paid
        on:
          ship: shipped
      - name: shipped
mocks:
  - id: get-order
    match:
      method: GET
      url: /api/orders/:id
    when:
      machine: order
      key: "{{ captures.id }}"
    states:
      draft:
        status: 200
        json: { status: "draft" }
      paid:
        status: 200
        json: { status: "paid" }
"#;

    let reg = MockRegistry::isolated();
    reg.load_yaml_str(yaml).await.unwrap();
    let collection = MockCollectionConfig::from_yaml(yaml).unwrap();

    // Test both lowered-only (empty configs) AND with explicit MockCollectionConfig
    for cfg_slice in [&[][..], std::slice::from_ref(&collection)] {
        let out = check_machines_and_invariants(&reg, cfg_slice, &CheckConfig::default());
        let missing = out
            .findings
            .iter()
            .find(|f| f.code == "V033" && f.subject == "get-order:order.shipped")
            .expect("expected V033 missing handler arm for order.shipped");
        assert_eq!(missing.rule, "missing-state-handler");
        assert_eq!(missing.verdict, FindingVerdict::Violated);
        let ce = missing.counterexample.as_ref().unwrap();
        assert!(
            ce.steps
                .last()
                .and_then(|s| s.actual_note.as_deref())
                .unwrap_or("")
                .contains("501")
        );
    }
}

// ============================================================================
// 6. Scalarset Canonical Symmetry Reduction
// ============================================================================

#[tokio::test]
async fn test_scalarset_canonical_symmetry_reduction_collapses_permutations() {
    let yaml = r"
machines:
  order:
    states:
      - name: draft
        on:
          pay: paid
          cancel: cancelled
      - name: paid
        on:
          ship: shipped
      - name: shipped
      - name: cancelled
";

    let reg = MockRegistry::isolated();
    reg.load_yaml_str(yaml).await.unwrap();
    let model = TefsmModel::from_registry(&reg, &[]).with_max_instances(3);

    // Verify canonical symmetry invariance: all 3! = 6 permutations of (draft, paid, shipped)
    // collapse to the exact same canonical state and 128-bit fingerprint!
    let s1 = ScalarsetState {
        machines: vec![vec![
            InstanceLocalState {
                state_idx: 0,
                timer_elapsed_ms: 0,
                monitor_bits: 0,
            },
            InstanceLocalState {
                state_idx: 1,
                timer_elapsed_ms: 0,
                monitor_bits: 0,
            },
            InstanceLocalState {
                state_idx: 2,
                timer_elapsed_ms: 0,
                monitor_bits: 0,
            },
        ]],
        global_flags: 0,
    }
    .canonicalized();

    let s2 = ScalarsetState {
        machines: vec![vec![
            InstanceLocalState {
                state_idx: 2,
                timer_elapsed_ms: 0,
                monitor_bits: 0,
            },
            InstanceLocalState {
                state_idx: 0,
                timer_elapsed_ms: 0,
                monitor_bits: 0,
            },
            InstanceLocalState {
                state_idx: 1,
                timer_elapsed_ms: 0,
                monitor_bits: 0,
            },
        ]],
        global_flags: 0,
    }
    .canonicalized();

    assert_eq!(s1, s2);
    assert_eq!(s1.fingerprint_128(), s2.fingerprint_128());

    // Explore 3 instances of this 4-state machine:
    // Naive product = 4^3 = 64 states.
    // Multiset combinations with repetition = C(4 + 3 - 1, 3) = C(6, 3) = 20 canonical states!
    let stats = explore_scalarset_state_space(&model, 3, &CheckConfig::default());
    assert!(!stats.truncated);
    assert_eq!(
        stats.canonical_states, 20,
        "4^3 = 64 concrete states must collapse to exactly C(6,3) = 20 canonical scalarset states"
    );
}

// ============================================================================
// 7. Quint Spec Exporter (`export_quint`)
// ============================================================================

#[tokio::test]
async fn test_export_quint_produces_clean_valid_module() {
    let yaml = r#"
machines:
  order:
    on:
      cancel: cancelled
    states:
      - name: draft
        on:
          pay: paid
      - name: paid
        on:
          ship: shipped
        after:
          5s: shipped
      - name: shipped
      - name: cancelled
invariants:
  - id: shipped-never-cancelled
    machine: order
    never: "state == 'cancelled' after state == 'shipped'"
  - id: ship-requires-payment
    machine: order
    precedes:
      before: paid
      target: shipped
  - id: draft-eventually-shipped
    machine: order
    eventually:
      trigger: draft
      target: shipped
"#;

    let reg = MockRegistry::isolated();
    reg.load_yaml_str(yaml).await.unwrap();
    let quint = export_quint(&reg);

    assert!(quint.contains("module FerrimockMachines {"));
    assert!(
        quint.contains(r#"type OrderState = "draft" | "paid" | "shipped" | "cancelled""#),
        "unexpected quint:\n{quint}"
    );
    assert!(quint.contains("var order_state: OrderState"));
    assert!(quint.contains("var order_clock_ms: int"));
    assert!(quint.contains("var order_seen_shipped: bool"));
    assert!(quint.contains("var order_seen_paid: bool"));
    assert!(quint.contains("action init = all {"));
    assert!(quint.contains("action order_draft_pay = all {"));
    assert!(quint.contains("action order_paid_after_5000ms_0 = all {"));
    assert!(quint.contains("action step = any {"));
    assert!(quint.contains("val inv_shipped_never_cancelled ="));
    assert!(quint.contains("val inv_ship_requires_payment ="));
    assert!(quint.contains("temporal prop_draft_eventually_shipped ="));
    assert!(quint.trim_end().ends_with('}'));
}

// ============================================================================
// 8. Guard Partitioning & Witness Synthesis Edge Cases + `always` / `forbid_until`
// ============================================================================

#[test]
fn test_guard_witness_synthesis_domains() {
    let g1 = analyze_guard_expr(
        "complex",
        "body_json.total > 0 and headers.x_role in ['admin', 'ops'] and query.mode != 'dry_run'",
    );
    let GuardStatus::Satisfiable(w) = g1.status else {
        panic!("expected satisfiable guard, got {:?}", g1.status);
    };
    let mut req = ferrimock_verify::verdict::ConcreteRequest::new("POST", "/api/orders/1/pay");
    w.apply_to_request(&mut req);
    let body: serde_json::Value = serde_json::from_str(req.body.as_deref().unwrap()).unwrap();
    assert_eq!(body["total"], serde_json::json!(1));
    assert!(
        req.headers
            .iter()
            .any(|(k, v)| k == "x_role" && (v == "admin" || v == "ops"))
    );
    assert!(req.url.contains("mode=__other__"));

    let g_unsat = analyze_guard_expr(
        "contradiction",
        "body_json.qty >= 10 and body_json.qty < 10",
    );
    assert!(matches!(g_unsat.status, GuardStatus::Unsatisfiable { .. }));
}

#[tokio::test]
async fn test_always_and_forbid_until_invariants() {
    let yaml = r#"
machines:
  session:
    states:
      - name: active
        on:
          lock: locked
      - name: locked
        on:
          retry: active
        after:
          10s: unlocked
      - name: unlocked
        on:
          retry: active
invariants:
  - id: never-locked-always
    machine: session
    always: "state != 'locked'"
  - id: cooldown-retry
    machine: session
    after: locked
    forbid_until:
      elapsed: 5s
      event: retry
"#;

    let reg = MockRegistry::isolated();
    reg.load_yaml_str(yaml).await.unwrap();
    let out = check_machines_and_invariants(&reg, &[], &CheckConfig::default());

    assert!(
        out.findings
            .iter()
            .any(|f| f.subject == "never-locked-always" && f.rule == "invariant-always"),
        "expected always invariant violation: {:#?}",
        out.findings
    );
    assert!(
        out.findings
            .iter()
            .any(|f| f.subject == "cooldown-retry" && f.rule == "invariant-forbid-until"),
        "expected forbid_until invariant violation: {:#?}",
        out.findings
    );
}

#[tokio::test]
async fn test_route_aware_unreachability_and_bounded_ok_honesty() {
    // Machine has a `fire:` route for `pay` but NO route for `archive`, so `archived` is unreachable (V030)
    let route_yaml = r#"
machines:
  invoice:
    states:
      - name: open
        on:
          pay: paid
      - name: paid
        on:
          archive: archived
      - name: archived
mocks:
  - id: pay-invoice
    match:
      method: POST
      url: /api/invoices/:id/pay
    fire:
      machine: invoice
      event: pay
      key: "{{ captures.id }}"
    response:
      status: 200
      json: { ok: true }
"#;

    let reg = MockRegistry::isolated();
    reg.load_yaml_str(route_yaml).await.unwrap();
    let out = check_machines_and_invariants(&reg, &[], &CheckConfig::default());
    assert!(
        out.findings
            .iter()
            .any(|f| f.code == "V030" && f.subject == "invoice.archived"),
        "expected V030 for invoice.archived with no active fire route: {:#?}",
        out.findings
    );

    // BoundedOk honesty: 5-step chain checked with max_depth = 2 must return BoundedOk (not Proved!)
    let deep_yaml = r#"
machines:
  chain:
    states:
      - name: s0
        on: { next: s1 }
      - name: s1
        on: { next: s2 }
      - name: s2
        on: { next: s3 }
      - name: s3
        on: { next: s4 }
      - name: s4
invariants:
  - id: never-s4
    machine: chain
    never: "state == 's4'"
"#;

    let deep_reg = MockRegistry::isolated();
    deep_reg.load_yaml_str(deep_yaml).await.unwrap();
    let shallow_cfg = CheckConfig {
        max_depth: 2,
        ..CheckConfig::default()
    };
    let shallow_out = check_machines_and_invariants(&deep_reg, &[], &shallow_cfg);
    assert_eq!(shallow_out.bounded_ok_count, 1);
    assert!(
        shallow_out
            .findings
            .iter()
            .any(|f| f.subject == "never-s4" && f.verdict == FindingVerdict::BoundedOk),
        "expected BoundedOk when depth cap stops before reaching s4: {:#?}",
        shallow_out.findings
    );
}

#[tokio::test]
async fn test_multi_hop_bounded_response_clock_jumps() {
    let yaml = r"
machines:
  pipeline:
    states:
      - name: queued
        after:
          6s: running
      - name: running
        after:
          6s: done
      - name: done
invariants:
  - id: finish-within-10s
    machine: pipeline
    eventually:
      trigger: queued
      target: done
      within: 10s
";

    let reg = MockRegistry::isolated();
    reg.load_yaml_str(yaml).await.unwrap();
    let out = check_machines_and_invariants(&reg, &[], &CheckConfig::default());

    let finding = out
        .findings
        .iter()
        .find(|f| f.subject == "finish-within-10s")
        .expect("6s + 6s = 12s must violate 10s SLA");
    let ce = finding.counterexample.as_ref().unwrap();
    assert_eq!(ce.steps.len(), 2);
    assert_eq!(ce.steps[0].advance_clock_ms, Some(6_000));
    assert_eq!(ce.steps[1].advance_clock_ms, Some(6_000));
    assert!(ce.self_verified);
}
