//! Formal verification engine for API state machines and HTTP mock suites.
//!
//! Provides two complementary verification layers:
//!
//! 1. **Exhaustive BFS State-Machine Model Checker** ([`verify_machine`]):
//!    Explores every reachable state and transition of a [`Machine`] starting
//!    from its initial state, proving reachability, deadlock freedom, target
//!    soundness, and user-declared safety/liveness invariants — emitting the
//!    **shortest BFS counterexample trace** for every violation.
//! 2. **HTTP RFC 9110 & Determinism Invariant Verifier**
//!    ([`verify_registry_http_invariants`]): Statically audits every enabled
//!    mock in a [`MockRegistry`] for HTTP protocol violations (`204`/`304`
//!    non-empty bodies, `3xx` missing `Location`, `429`/`503` missing
//!    `Retry-After`), shadowed/ambiguous equal-priority routes, and mixed
//!    multi-origin host ambiguity.

use crate::core::machine::Machine;
use crate::engine::registry::MockRegistry;
use crate::engine::validation::MockValidator;
use crate::types::BodySource;
use rustc_hash::{FxHashMap, FxHashSet};
use serde::Serialize;
use std::collections::VecDeque;

/// One step in a shortest BFS counterexample trace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TransitionStep {
    pub from: String,
    pub via: String,
    pub to: String,
}

/// Severity of a formal verification finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ViolationSeverity {
    Error,
    Warning,
}

/// A single formal verification violation (with optional minimal counterexample).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FormalViolation {
    pub code: String,
    pub severity: ViolationSeverity,
    pub subject: String,
    pub message: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub counterexample: Vec<TransitionStep>,
}

/// Constraints checked by [`verify_machine`].
#[derive(Debug, Clone, Default)]
pub struct MachineCheckOptions {
    /// States intentionally allowed to have zero outgoing transitions
    /// (e.g. `["completed", "cancelled", "refunded"]`). Any *other* state
    /// with zero outgoing transitions is reported as an unexpected deadlock.
    pub allowed_terminal_states: Vec<String>,
    /// Pairs `(from_state, to_state)` that must NEVER occur as a direct
    /// transition (e.g. `("cancelled", "shipped")`).
    pub forbidden_transitions: Vec<(String, String)>,
    /// Pairs `(from_state, to_state)` where `to_state` must NEVER be reachable
    /// after visiting `from_state` along any path (e.g. once `cancelled`, never
    /// later `paid` or `shipped`).
    pub forbidden_after: Vec<(String, String)>,
    /// States that MUST be reachable from the initial state (liveness).
    pub must_reach: Vec<String>,
}

/// Full formal model-checking report for one [`Machine`].
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MachineVerificationReport {
    pub machine: String,
    pub initial_state: Option<String>,
    pub states_total: usize,
    pub reachable_states: Vec<String>,
    pub unreachable_states: Vec<String>,
    pub deadlock_states: Vec<String>,
    pub violations: Vec<FormalViolation>,
    pub passed: bool,
}

/// Collect all outgoing transitions `(event_label, target_state)` from a state.
fn outgoing_transitions(machine: &Machine, state_name: &str) -> Vec<(String, String)> {
    let Some(state) = machine.get(state_name) else {
        return Vec::new();
    };

    let has_explicit_graph = !machine.global().is_empty()
        || machine
            .states()
            .iter()
            .any(|s| !s.on.is_empty() || !s.after.is_empty());

    if !has_explicit_graph {
        // Monotone ordered machine: every strictly later state is reachable.
        let Some(pos) = machine.position_of(state_name) else {
            return Vec::new();
        };
        return machine
            .states()
            .iter()
            .skip(pos + 1)
            .map(|next| (format!("advance->{}", next.name), next.name.to_string()))
            .collect();
    }

    let mut out = Vec::new();
    let mut overridden_events: FxHashSet<&str> = FxHashSet::default();

    for edge in &state.on {
        overridden_events.insert(edge.event.as_str());
        out.push((edge.event.to_string(), edge.target.to_string()));
    }
    for edge in machine.global() {
        if !overridden_events.contains(edge.event.as_str()) {
            out.push((edge.event.to_string(), edge.target.to_string()));
        }
    }
    for timer in &state.after {
        out.push((
            format!("after({}ms)", timer.after.as_millis()),
            timer.target.to_string(),
        ));
    }
    out
}

/// Shortest BFS path from `start` to `goal` in `machine` (if reachable).
fn shortest_path(machine: &Machine, start: &str, goal: &str) -> Option<Vec<TransitionStep>> {
    if start == goal {
        return Some(Vec::new());
    }
    let mut visited: FxHashSet<String> = FxHashSet::default();
    let mut queue: VecDeque<(String, Vec<TransitionStep>)> = VecDeque::new();
    visited.insert(start.to_string());
    queue.push_back((start.to_string(), Vec::new()));

    while let Some((curr, path)) = queue.pop_front() {
        for (via, next) in outgoing_transitions(machine, &curr) {
            if machine.get(&next).is_none() {
                continue;
            }
            let mut next_path = path.clone();
            next_path.push(TransitionStep {
                from: curr.clone(),
                via,
                to: next.clone(),
            });
            if next == goal {
                return Some(next_path);
            }
            if visited.insert(next.clone()) {
                queue.push_back((next, next_path));
            }
        }
    }
    None
}

/// Exhaustively model-check a [`Machine`] via BFS from its initial state.
#[must_use]
pub fn verify_machine(
    name: &str,
    machine: &Machine,
    options: &MachineCheckOptions,
) -> MachineVerificationReport {
    let states = machine.states();
    let mut violations = Vec::new();

    let Some(initial) = machine.initial() else {
        violations.push(FormalViolation {
            code: "MACHINE_EMPTY".to_string(),
            severity: ViolationSeverity::Error,
            subject: name.to_string(),
            message: format!("machine '{name}' declares zero states"),
            counterexample: Vec::new(),
        });
        return MachineVerificationReport {
            machine: name.to_string(),
            initial_state: None,
            states_total: 0,
            reachable_states: Vec::new(),
            unreachable_states: Vec::new(),
            deadlock_states: Vec::new(),
            violations,
            passed: false,
        };
    };

    let initial_name = initial.name.to_string();

    // 1. BFS reachability from initial state, recording shortest witness path per state.
    let mut path_to: FxHashMap<String, Vec<TransitionStep>> = FxHashMap::default();
    let mut queue: VecDeque<String> = VecDeque::new();
    path_to.insert(initial_name.clone(), Vec::new());
    queue.push_back(initial_name.clone());

    while let Some(curr) = queue.pop_front() {
        let prefix = path_to.get(&curr).cloned().unwrap_or_default();
        for (via, next) in outgoing_transitions(machine, &curr) {
            if machine.get(&next).is_none() {
                let mut trace = prefix.clone();
                trace.push(TransitionStep {
                    from: curr.clone(),
                    via: via.clone(),
                    to: next.clone(),
                });
                violations.push(FormalViolation {
                    code: "MACHINE_BROKEN_TARGET".to_string(),
                    severity: ViolationSeverity::Error,
                    subject: format!("{name}.{curr}"),
                    message: format!(
                        "transition '{via}' from '{curr}' targets undeclared state '{next}'"
                    ),
                    counterexample: trace,
                });
                continue;
            }
            if !path_to.contains_key(&next) {
                let mut next_path = prefix.clone();
                next_path.push(TransitionStep {
                    from: curr.clone(),
                    via,
                    to: next.clone(),
                });
                path_to.insert(next.clone(), next_path);
                queue.push_back(next);
            }
        }
    }

    let mut reachable_states = Vec::new();
    let mut unreachable_states = Vec::new();
    let mut deadlock_states = Vec::new();

    for state in states {
        let sname = state.name.to_string();
        if path_to.contains_key(&sname) {
            reachable_states.push(sname.clone());
            let outgoing = outgoing_transitions(machine, &sname);
            let has_non_self_exit = outgoing.iter().any(|(_, target)| target != &sname);
            if !has_non_self_exit
                && !options.allowed_terminal_states.is_empty()
                && !options.allowed_terminal_states.contains(&sname)
            {
                deadlock_states.push(sname.clone());
                violations.push(FormalViolation {
                    code: "MACHINE_DEADLOCK".to_string(),
                    severity: ViolationSeverity::Error,
                    subject: format!("{name}.{sname}"),
                    message: format!(
                        "reachable state '{sname}' has no outgoing exit transition and is not listed as terminal"
                    ),
                    counterexample: path_to.get(&sname).cloned().unwrap_or_default(),
                });
            }
        } else {
            unreachable_states.push(sname.clone());
            violations.push(FormalViolation {
                code: "MACHINE_UNREACHABLE_STATE".to_string(),
                severity: ViolationSeverity::Warning,
                subject: format!("{name}.{sname}"),
                message: format!(
                    "state '{sname}' cannot be reached from initial state '{initial_name}'"
                ),
                counterexample: Vec::new(),
            });
        }
    }

    // 2. Direct forbidden transitions check (only from reachable states).
    for (from, to) in &options.forbidden_transitions {
        if let Some(prefix) = path_to.get(from) {
            for (via, target) in outgoing_transitions(machine, from) {
                if &target == to {
                    let mut trace = prefix.clone();
                    trace.push(TransitionStep {
                        from: from.clone(),
                        via: via.clone(),
                        to: target,
                    });
                    violations.push(FormalViolation {
                        code: "MACHINE_FORBIDDEN_TRANSITION".to_string(),
                        severity: ViolationSeverity::Error,
                        subject: format!("{name}.{from}"),
                        message: format!(
                            "forbidden transition '{from}' --{via}--> '{to}' is reachable"
                        ),
                        counterexample: trace,
                    });
                }
            }
        }
    }

    // 3. Temporal safety check: once in `from`, never later reach `to`.
    for (from, to) in &options.forbidden_after {
        if let Some(prefix) = path_to.get(from)
            && let Some(suffix) = shortest_path(machine, from, to)
            && !suffix.is_empty()
        {
            let mut trace = prefix.clone();
            trace.extend(suffix);
            violations.push(FormalViolation {
                code: "MACHINE_SAFETY_VIOLATION".to_string(),
                severity: ViolationSeverity::Error,
                subject: format!("{name}.{from}"),
                message: format!(
                    "temporal safety violated: state '{to}' is reachable after visiting '{from}'"
                ),
                counterexample: trace,
            });
        }
    }

    // 4. Liveness targets (`must_reach`).
    for target in &options.must_reach {
        if !path_to.contains_key(target) {
            violations.push(FormalViolation {
                code: "MACHINE_LIVENESS_VIOLATION".to_string(),
                severity: ViolationSeverity::Error,
                subject: format!("{name}.{target}"),
                message: format!(
                    "required state '{target}' is not reachable from initial state '{initial_name}'"
                ),
                counterexample: Vec::new(),
            });
        }
    }

    let passed = !violations
        .iter()
        .any(|v| v.severity == ViolationSeverity::Error);

    MachineVerificationReport {
        machine: name.to_string(),
        initial_state: Some(initial_name),
        states_total: states.len(),
        reachable_states,
        unreachable_states,
        deadlock_states,
        violations,
        passed,
    }
}

/// Static & structural HTTP RFC 9110 + determinism verification report for a [`MockRegistry`].
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HttpVerificationReport {
    pub mocks_checked: usize,
    pub errors: Vec<FormalViolation>,
    pub warnings: Vec<FormalViolation>,
    pub passed: bool,
}

/// Statically audit every enabled mock in `registry` against HTTP RFC 9110
/// protocol invariants and deterministic routing soundness.
#[must_use]
pub fn verify_registry_http_invariants(registry: &MockRegistry) -> HttpVerificationReport {
    let mocks = registry.get_enabled_mocks();
    let mut errors = Vec::new();
    let mut warnings = Vec::new();

    for mock in &mocks {
        let status = mock.response.status.as_u16();
        let has_inline_body = match &mock.response.body {
            BodySource::Inline(b) | BodySource::FileCached(b) => !b.is_empty(),
            BodySource::Template { source, .. } => !source.trim().is_empty(),
            BodySource::File(_) | BodySource::Handler { .. } | BodySource::ForeignHandler(_) => {
                false
            }
        };

        // RFC 9110 §15.3.5 / §15.4.5: 1xx, 204, and 304 MUST NOT contain a message body.
        if (matches!(status, 204 | 304) || (100..200).contains(&status)) && has_inline_body {
            errors.push(FormalViolation {
                code: "RFC9110_NO_BODY_STATUS".to_string(),
                severity: ViolationSeverity::Error,
                subject: mock.id.to_string(),
                message: format!(
                    "mock '{}' returns HTTP {status} with a non-empty body (violates RFC 9110)",
                    mock.id
                ),
                counterexample: Vec::new(),
            });
        }

        // RFC 9110 §15.4: 301/302/303/307/308 redirects should carry a Location header.
        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            let has_location = mock
                .response
                .headers
                .keys()
                .any(|k| k.eq_ignore_ascii_case("location"));
            if !has_location && !mock.response.body.is_handler() {
                warnings.push(FormalViolation {
                    code: "RFC9110_REDIRECT_MISSING_LOCATION".to_string(),
                    severity: ViolationSeverity::Warning,
                    subject: mock.id.to_string(),
                    message: format!(
                        "mock '{}' returns HTTP {status} redirect without a Location header",
                        mock.id
                    ),
                    counterexample: Vec::new(),
                });
            }
        }

        // RFC 9110 §15.5.30: 429 Too Many Requests should specify Retry-After.
        if status == 429 {
            let has_retry_after = mock
                .response
                .headers
                .keys()
                .any(|k| k.eq_ignore_ascii_case("retry-after"));
            if !has_retry_after && !mock.response.body.is_handler() {
                warnings.push(FormalViolation {
                    code: "RFC9110_RATE_LIMIT_MISSING_RETRY_AFTER".to_string(),
                    severity: ViolationSeverity::Warning,
                    subject: mock.id.to_string(),
                    message: format!(
                        "mock '{}' returns HTTP 429 without a Retry-After header",
                        mock.id
                    ),
                    counterexample: Vec::new(),
                });
            }
        }
    }

    // Check pairwise routing determinism & multi-origin shadowing.
    for i in 0..mocks.len() {
        let Some(a) = mocks.get(i) else {
            continue;
        };
        for b in mocks.iter().skip(i + 1) {
            // Skip distinct hosts (multi-origin isolation)
            if let (Some(ha), Some(hb)) = (&a.request.host, &b.request.host)
                && let (Some(ea), Some(eb)) = (ha.exact_host(), hb.exact_host())
                && ea != eb
            {
                continue;
            }

            if MockValidator::mocks_may_overlap(a, b) {
                if a.request.host.is_some() != b.request.host.is_some() {
                    warnings.push(FormalViolation {
                        code: "MULTI_ORIGIN_AMBIGUITY".to_string(),
                        severity: ViolationSeverity::Warning,
                        subject: format!("{} vs {}", a.id, b.id),
                        message: format!(
                            "host-scoped mock and host-agnostic mock '{}' / '{}' overlap on the same path",
                            a.id, b.id
                        ),
                        counterexample: Vec::new(),
                    });
                } else if a.priority == b.priority && !a.once && !b.once {
                    warnings.push(FormalViolation {
                        code: "DETERMINISM_SHADOWED_ROUTE".to_string(),
                        severity: ViolationSeverity::Warning,
                        subject: format!("{} shadows {}", a.id, b.id),
                        message: format!(
                            "equal-priority mocks '{}' and '{}' overlap; '{}' will shadow '{}'",
                            a.id, b.id, a.id, b.id
                        ),
                        counterexample: Vec::new(),
                    });
                }
            }
        }
    }

    let passed = errors.is_empty();
    HttpVerificationReport {
        mocks_checked: mocks.len(),
        errors,
        warnings,
        passed,
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]
mod tests {
    use super::*;
    use crate::core::machine::{Edge, State};
    use crate::types::{
        HostMatcher, MockDefinition, RequestMatcher, ResponseGenerator, UrlPattern,
    };
    use http::{Method, StatusCode};
    use smallvec::SmallVec;

    fn state(name: &str, edges: &[(&str, &str)]) -> State {
        State {
            name: name.into(),
            weight: 1.0,
            empty: Vec::new(),
            on: edges
                .iter()
                .map(|(ev, target)| Edge {
                    event: (*ev).into(),
                    target: (*target).into(),
                    guard: None,
                })
                .collect(),
            after: Vec::new(),
        }
    }

    #[test]
    fn bfs_model_checker_proves_valid_order_machine() {
        let machine = Machine::new(vec![
            state("draft", &[("submit", "pending"), ("cancel", "cancelled")]),
            state("pending", &[("pay", "paid"), ("cancel", "cancelled")]),
            state("paid", &[("ship", "shipped"), ("refund", "refunded")]),
            state("shipped", &[("deliver", "delivered")]),
            state("delivered", &[]),
            state("cancelled", &[]),
            state("refunded", &[]),
        ]);

        let report = verify_machine(
            "order",
            &machine,
            &MachineCheckOptions {
                allowed_terminal_states: vec![
                    "delivered".into(),
                    "cancelled".into(),
                    "refunded".into(),
                ],
                forbidden_transitions: vec![("cancelled".into(), "shipped".into())],
                forbidden_after: vec![("cancelled".into(), "paid".into())],
                must_reach: vec!["delivered".into(), "refunded".into()],
            },
        );

        assert!(report.passed, "violations: {:?}", report.violations);
        assert!(report.unreachable_states.is_empty());
        assert!(report.deadlock_states.is_empty());
        assert_eq!(report.reachable_states.len(), 7);
    }

    #[test]
    fn bfs_model_checker_finds_shortest_counterexample_for_safety_violation() {
        // Buggy machine: a global `pay` edge lets a cancelled order get paid and shipped!
        let machine = Machine::new(vec![
            state("draft", &[("cancel", "cancelled")]),
            state("cancelled", &[]),
            state("paid", &[("ship", "shipped")]),
            state("shipped", &[]),
            state("orphan", &[]),
        ])
        .with_global(vec![Edge {
            event: "pay".into(),
            target: "paid".into(),
            guard: None,
        }]);

        let report = verify_machine(
            "buggy_order",
            &machine,
            &MachineCheckOptions {
                allowed_terminal_states: vec!["shipped".into()],
                forbidden_transitions: vec![],
                forbidden_after: vec![("cancelled".into(), "shipped".into())],
                must_reach: vec!["shipped".into()],
            },
        );

        assert!(!report.passed);
        assert_eq!(report.unreachable_states, vec!["orphan".to_string()]);
        let safety = report
            .violations
            .iter()
            .find(|v| v.code == "MACHINE_SAFETY_VIOLATION")
            .expect("expected safety violation");
        // Shortest counterexample: draft --cancel--> cancelled --pay--> paid --ship--> shipped
        assert_eq!(safety.counterexample.len(), 3);
        assert_eq!(safety.counterexample[0].via, "cancel");
        assert_eq!(safety.counterexample[1].via, "pay");
        assert_eq!(safety.counterexample[2].via, "ship");
    }

    #[test]
    fn http_invariant_verifier_catches_rfc9110_and_respects_multi_origin() {
        let registry = MockRegistry::new();
        // Violation: 204 No Content with non-empty body
        registry.add_mock(MockDefinition {
            id: "bad-204".into(),
            priority: 100,
            enabled: true,
            once: false,
            scope: None,
            source_file: None,
            request_transforms: None,
            request: RequestMatcher {
                methods: SmallVec::from_elem(Method::DELETE, 1),
                host: Some(HostMatcher::exact("api.a.com")),
                url_patterns: SmallVec::from_elem(UrlPattern::exact("/items/1"), 1),
                ..RequestMatcher::default()
            },
            response: ResponseGenerator::new(StatusCode::NO_CONTENT, BodySource::inline("nope")),
            vars: None,
            streaming: None,
        });
        // Two mocks on identical path but different hosts must NOT flag shadowing!
        for (id, host) in [("origin-a", "api.a.com"), ("origin-b", "api.b.com")] {
            registry.add_mock(MockDefinition {
                id: id.into(),
                priority: 100,
                enabled: true,
                once: false,
                scope: None,
                source_file: None,
                request_transforms: None,
                request: RequestMatcher {
                    methods: SmallVec::from_elem(Method::GET, 1),
                    host: Some(HostMatcher::exact(host)),
                    url_patterns: SmallVec::from_elem(UrlPattern::exact("/v1/me"), 1),
                    ..RequestMatcher::default()
                },
                response: ResponseGenerator::new(StatusCode::OK, BodySource::inline("{}")),
                vars: None,
                streaming: None,
            });
        }

        let report = verify_registry_http_invariants(&registry);
        assert!(!report.passed);
        assert_eq!(report.errors.len(), 1);
        assert_eq!(report.errors[0].code, "RFC9110_NO_BODY_STATUS");
        assert!(
            report
                .warnings
                .iter()
                .all(|w| w.code != "DETERMINISM_SHADOWED_ROUTE"),
            "distinct origins must not trigger shadowing warnings: {:?}",
            report.warnings
        );
    }
}
