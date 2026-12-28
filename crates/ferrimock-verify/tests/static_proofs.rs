//! Comprehensive Pillar 1 Formal Verification Test Suite for `ferrimock-verify`.
//!
//! Covers:
//! - Pillar 1A: SFA / Minterm-DFA Boolean algebra, witness synthesis, state limits, word-boundary unchecked.
//! - Pillar 1B: All 7 UNSAT axioms, single & collective shadowing, conditional `times`/`once` shadowing,
//!   MCP glob shadowing, scope isolation, reachable equal-priority ambiguity with Cedar self-verification.
//! - Pillar 1C: JSON Schema witness generator & subtyping, OpenAPI/MCP/GraphQL surface completeness,
//!   static & Tera branch response contracts, capture JSON injection, envelope hijack, opaque handlers,
//!   OpenAPI v1->v2 breaking diff, and World algebraic consistency.
//! - Report outputs: Text, JSON, SARIF 2.1.0, JUnit XML, and `export_repro` (`curl`, `vitest`, `rust`, `har`).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use std::path::Path;
use std::sync::Arc;

use ferrimock::config::ai::AiProtocol;
use ferrimock::config::serve::{Behaviour, ValidationMode};
use ferrimock::core::World;
use ferrimock::core::machine::{Machine, State};
use ferrimock::core::world::WorldSettings;
use ferrimock::core::world::model::{
    Cardinality, Carrier, CompositeKey, Confidence, Constraints, EntityGraph, EntityType, FieldDef,
    Provenance, Relation, Rule, Scalar, ScalarKind, ValueSpec,
};
use ferrimock::core::world::overrides::{FieldRule, FieldRules, RuleKey};
use ferrimock::engine::MockRegistry;
use ferrimock::spec::infer::openapi::parse_openapi;
use ferrimock::spec::source::load_schema;
use ferrimock::types::{
    AiMatcher, AiStringPattern, BodyMatcher, BodySource, DynamicResponse, GraphQLMatcher,
    GraphQLOperationType, HeaderMatcher, HostMatcher, McpMatcher, McpPattern, MockDefinition,
    QueryMatcher, RequestMatcher, ResponseGenerator, SmallVec, UrlPattern,
};
use ferrimock_verify::{
    CheckConfig, DiagnosticSeverity, FindingVerdict, ReproFormat, SchemaExpr, Sfa, UncheckedReason,
    Verifier, check_subtype, diff_openapi_breaking, export_repro, generate_witness,
};
use http::header::HeaderName;
use http::{Method, StatusCode};
use rustc_hash::FxHashMap;
use serde_json::{Value, json};

fn base_mock(id: &str, priority: u32, request: RequestMatcher) -> MockDefinition {
    MockDefinition {
        id: id.into(),
        priority,
        request,
        response: ResponseGenerator::new(StatusCode::OK, BodySource::inline(r#"{"ok":true}"#))
            .with_header("content-type", "application/json"),
        enabled: true,
        times: None,
        chaos: None,
        scope: None,
        source_file: Some("mocks/test.yaml".to_string()),
        request_transforms: None,
        vars: None,
        streaming: None,
    }
}

fn req_get(url: UrlPattern) -> RequestMatcher {
    RequestMatcher {
        methods: SmallVec::from_vec(vec![Method::GET]),
        url_patterns: SmallVec::from_vec(vec![url]),
        ..RequestMatcher::default()
    }
}

fn req_post(url: UrlPattern) -> RequestMatcher {
    RequestMatcher {
        methods: SmallVec::from_vec(vec![Method::POST]),
        url_patterns: SmallVec::from_vec(vec![url]),
        ..RequestMatcher::default()
    }
}

// ============================================================================
// Pillar 1A: Pure-Rust SFA / Minterm-DFA Tests
// ============================================================================

#[test]
fn sfa_boolean_algebra_and_shortest_printable_witness() {
    let a = Sfa::from_regex(r"^/api/v[12]/users/[0-9a-f]+$", 4096).unwrap();
    let b = Sfa::from_regex(r"^/api/v1/users/[0-9]+$", 4096).unwrap();

    assert!(b.is_subset_of(&a, 4096).unwrap());
    assert!(!a.is_subset_of(&b, 4096).unwrap());

    // Difference A \ B must accept hex letters or v2 paths
    let diff = a.difference(&b, 4096).unwrap();
    assert!(!diff.is_empty());
    let witness = diff.shortest_witness().unwrap();
    assert!(a.accepts(&witness), "witness `{witness}` must be in A");
    assert!(!b.accepts(&witness), "witness `{witness}` must not be in B");
    assert!(
        witness.chars().all(|c| c.is_ascii_graphic()),
        "witness `{witness}` should be printable ASCII"
    );

    // Complement & intersection identities
    let comp_a = a.complement(4096).unwrap();
    assert!(a.intersect(&comp_a, 4096).unwrap().is_empty());
    assert!(!comp_a.accepts("/api/v1/users/abc"));
    assert!(comp_a.accepts("/other"));
}

#[test]
fn sfa_word_boundary_and_state_limit_return_unchecked() {
    // Word boundary `\b` -> UnsupportedRegexFeature
    let wb = Sfa::from_regex(r"\badmin\b", 4096);
    assert_eq!(
        wb.unwrap_err(),
        UncheckedReason::UnsupportedRegexFeature("word-boundary")
    );

    // Tiny state cap -> AutomatonStateLimit (never hangs or OOMs!)
    let capped = Sfa::from_regex(r"^[ab]*a[ab]{10}$", 32);
    assert_eq!(
        capped.unwrap_err(),
        UncheckedReason::AutomatonStateLimit { limit: 32 }
    );
}

#[test]
fn sfa_glob_and_uri_template_exact_semantics() {
    // Default globset `*` crosses `/` when `literal_separator == false`
    let glob = Sfa::from_glob("logs://*", 4096).unwrap();
    let tmpl = McpPattern::parse("logs://service/{name}", true).unwrap();
    let tmpl_sfa = Sfa::from_mcp_pattern(&tmpl, 4096).unwrap();

    assert!(glob.accepts("logs://service/payments"));
    assert!(tmpl_sfa.is_subset_of(&glob, 4096).unwrap());
    assert!(!glob.is_subset_of(&tmpl_sfa, 4096).unwrap());
}

// ============================================================================
// Pillar 1B: Shadowing (Single, Collective, Conditional, MCP Glob, Scope)
// ============================================================================

#[test]
fn single_and_collective_shadowing_detected_with_self_verified_witness() {
    // Collective shadowing: `ai.stream: true` + `ai.stream: false` (prio 100)
    // kill a lower-priority `ai.model: "gpt-4o"` (prio 50)!
    let registry = MockRegistry::isolated();

    let mut req_true = req_post(UrlPattern::exact("/v1/chat/completions"));
    req_true.ai_matcher = Some(AiMatcher {
        stream: Some(true),
        ..AiMatcher::default()
    });
    let mut req_false = req_post(UrlPattern::exact("/v1/chat/completions"));
    req_false.ai_matcher = Some(AiMatcher {
        stream: Some(false),
        ..AiMatcher::default()
    });
    let mut req_dead = req_post(UrlPattern::exact("/v1/chat/completions"));
    req_dead.ai_matcher = Some(AiMatcher {
        model: Some(AiStringPattern::Exact("gpt-4o".to_string())),
        ..AiMatcher::default()
    });

    registry.add_mock(base_mock("stream-true", 100, req_true));
    registry.add_mock(base_mock("stream-false", 100, req_false));
    registry.add_mock(base_mock("dead-gpt4o", 50, req_dead));

    let report = Verifier::new(&registry).run();
    assert!(!report.is_ok());

    let shadowed = report
        .findings
        .iter()
        .find(|f| f.rule == "shadowed-mock" && f.subject == "dead-gpt4o")
        .expect("expected collective shadowing finding on dead-gpt4o");
    assert_eq!(shadowed.code, "V002");
    assert_eq!(shadowed.severity, DiagnosticSeverity::Error);
    assert!(shadowed.message.contains("collectively shadowed"));
    let cx = shadowed.counterexample.as_ref().expect("expected witness");
    assert!(cx.self_verified, "shadowing witness must be self-verified");
}

#[test]
fn times_and_once_predecessor_is_conditionally_shadowed_not_dead_code() {
    let registry = MockRegistry::isolated();

    let mut first = base_mock("first-once", 100, req_get(UrlPattern::exact("/api/status")));
    first.times = Some(1);
    let second = base_mock(
        "second-steady",
        50,
        req_get(UrlPattern::exact("/api/status")),
    );

    registry.add_mock(first);
    registry.add_mock(second);

    let report = Verifier::new(&registry).run();
    assert!(
        report.is_ok(),
        "conditional shadowing via `once` must NOT fail report: {}",
        report.render_text()
    );
    let cond = report
        .findings
        .iter()
        .find(|f| f.rule == "conditionally-shadowed-mock" && f.subject == "second-steady")
        .expect("expected Info conditionally-shadowed-mock finding");
    assert_eq!(cond.code, "V003");
    assert_eq!(cond.severity, DiagnosticSeverity::Info);
}

#[test]
fn globset_mcp_uri_shadowing_crosses_scopes_like_the_matcher() {
    let registry = MockRegistry::isolated();

    let mut broad_mcp = req_post(UrlPattern::exact("/mcp"));
    broad_mcp.mcp_matcher = Some(McpMatcher::resource_pattern(
        McpPattern::parse("logs://*", true).unwrap(),
    ));
    let mut narrow_mcp = req_post(UrlPattern::exact("/mcp"));
    narrow_mcp.mcp_matcher = Some(McpMatcher::resource_pattern(
        McpPattern::parse("logs://service/{name}", true).unwrap(),
    ));

    registry.add_mock(base_mock("mcp-broad", 100, broad_mcp));
    registry.add_mock(base_mock("mcp-narrow", 50, narrow_mcp));

    // The matcher ignores scopes, so an unscoped mock hides a scoped one too.
    let mut scoped = base_mock("scoped-other", 10, req_post(UrlPattern::exact("/mcp")));
    scoped.scope = Some("test-b".into());
    scoped.request.mcp_matcher = Some(McpMatcher::resource_pattern(
        McpPattern::parse("logs://service/{name}", true).unwrap(),
    ));
    registry.add_mock(scoped);

    let report = Verifier::new(&registry).run();
    assert!(
        report
            .findings
            .iter()
            .any(|f| f.rule == "shadowed-mock" && f.subject == "mcp-narrow")
    );
    let hidden = report
        .findings
        .iter()
        .find(|f| f.rule == "shadowed-mock" && f.subject == "scoped-other")
        .unwrap();
    let request = &hidden.counterexample.as_ref().unwrap().steps[0].request;
    let winner = ferrimock_verify::lattice::run_witness_against_mocks(
        &registry.get_enabled_mocks(),
        request,
    );
    assert_eq!(winner.as_deref(), Some("mcp-broad"));
}

// ============================================================================
// Pillar 1B: Reachable Equal-Priority Ambiguity (Cedar Self-Verified)
// ============================================================================

#[test]
fn reachable_equal_priority_ambiguity_produces_self_verified_witness() {
    let registry = MockRegistry::isolated();

    let m1 = base_mock(
        "users-alnum",
        100,
        req_get(UrlPattern::regex(r"^/api/users/[a-z0-9]+$").unwrap()),
    );
    let m2 = base_mock(
        "users-digits",
        100,
        req_get(UrlPattern::regex(r"^/api/users/[0-9]+$").unwrap()),
    );
    registry.add_mock(m1);
    registry.add_mock(m2);

    let report = Verifier::new(&registry).run();
    assert!(!report.is_ok());

    let amb = report
        .findings
        .iter()
        .find(|f| f.rule == "equal-priority-ambiguity")
        .expect("expected equal-priority-ambiguity finding");
    assert_eq!(amb.code, "V004");
    let cx = amb
        .counterexample
        .as_ref()
        .expect("expected ambiguity witness");
    assert!(
        cx.self_verified,
        "ambiguity witness must be Cedar self-verified"
    );
    assert!(cx.steps[0].request.url.starts_with("/api/users/"));
}

// ============================================================================
// Pillar 1B: All 7 Coupled Cross-Protocol UNSAT Matcher Classes
// ============================================================================

#[test]
fn all_seven_unsat_matcher_classes_are_proved() {
    let registry = MockRegistry::isolated();

    // 1. GET + non-wildcard McpMatcher (requires POST)
    let mut r1 = req_get(UrlPattern::exact("/mcp"));
    r1.mcp_matcher = Some(McpMatcher::tool_exact("deploy"));
    registry.add_mock(base_mock("unsat-1-get-mcp", 100, r1));

    // 2. `/v1/messages` forces Anthropic, contradicting `ai.protocol: OpenaiChat`
    let mut r2 = req_post(UrlPattern::exact("/v1/messages"));
    r2.ai_matcher = Some(AiMatcher {
        protocol: Some(AiProtocol::OpenaiChat),
        ..AiMatcher::default()
    });
    registry.add_mock(base_mock("unsat-2-ai-proto-path", 100, r2));

    // 3. `has_tool_result: false` + `tool_result: Some(...)`
    let mut r3 = req_post(UrlPattern::exact("/v1/chat/completions"));
    r3.ai_matcher = Some(AiMatcher {
        has_tool_result: Some(false),
        tool_result: Some(AiStringPattern::Exact("search".to_string())),
        ..AiMatcher::default()
    });
    registry.add_mock(base_mock("unsat-3-ai-tool-result", 100, r3));

    // 4. Embedded `?role=admin` vs `query: { role: "guest" }`
    let mut r4 = req_get(UrlPattern::exact("/items?role=admin"));
    r4.query_matchers.push(QueryMatcher::exact("role", "guest"));
    registry.add_mock(base_mock("unsat-4-embedded-query", 100, r4));

    // 5a. JSON Path-Tree type clash (`$.a.b = 1` ∧ `$.a = "scalar"`)
    let mut r5a = req_post(UrlPattern::exact("/api/json"));
    r5a.body_matcher = Some(BodyMatcher::all(vec![
        BodyMatcher::json_path("$.a.b", json!(1)),
        BodyMatcher::json_path("$.a", json!("scalar")),
    ]));
    registry.add_mock(base_mock("unsat-5a-json-tree", 100, r5a));

    // 5b. MCP `tool` vs `prompt` disjoint names
    let mut r5b = req_post(UrlPattern::exact("/mcp"));
    r5b.mcp_matcher = Some(McpMatcher {
        tool: Some(McpPattern::Exact("deploy".to_string())),
        prompt: Some(McpPattern::Exact("summarize".to_string())),
        ..McpMatcher::default()
    });
    registry.add_mock(base_mock("unsat-5b-mcp-tool-prompt", 100, r5b));

    // 6. Header regex conjunction contradiction (`^Bearer ` ∧ `^Basic `)
    let mut r6 = req_get(UrlPattern::exact("/api/auth"));
    r6.header_matchers
        .push(HeaderMatcher::regex(HeaderName::from_static("authorization"), r"^Bearer ").unwrap());
    r6.header_matchers
        .push(HeaderMatcher::regex(HeaderName::from_static("authorization"), r"^Basic ").unwrap());
    registry.add_mock(base_mock("unsat-6-header-regex", 100, r6));

    // 7. HostMatcher vs `Host` header contradiction
    let mut r7 = req_get(UrlPattern::exact("/api/host"));
    r7.host = Some(HostMatcher::exact("api.alpha.com"));
    r7.header_matchers.push(HeaderMatcher::exact(
        HeaderName::from_static("host"),
        "api.beta.com",
    ));
    registry.add_mock(base_mock("unsat-7-host-clash", 100, r7));

    let report = Verifier::new(&registry).run();
    assert!(!report.is_ok());

    for expected_id in [
        "unsat-1-get-mcp",
        "unsat-2-ai-proto-path",
        "unsat-3-ai-tool-result",
        "unsat-4-embedded-query",
        "unsat-5a-json-tree",
        "unsat-5b-mcp-tool-prompt",
        "unsat-6-header-regex",
        "unsat-7-host-clash",
    ] {
        assert!(
            report.findings.iter().any(|f| f.code == "V001"
                && f.rule == "unsatisfiable-matcher"
                && f.subject == expected_id),
            "expected V001 unsatisfiable-matcher for `{expected_id}`, got:\n{}",
            report.render_text()
        );
    }
}

// ============================================================================
// Pillar 1C: API Surface Completeness (OpenAPI oneOf + path regex, MCP enum, GraphQL SDL)
// ============================================================================

#[test]
fn api_surface_completeness_finds_openapi_mcp_and_graphql_gaps() {
    let openapi_yaml = r#"
openapi: 3.1.0
info: { title: Payments API }
paths:
  /users/{id}:
    get:
      operationId: getUser
      parameters:
        - name: id
          in: path
          required: true
          schema:
            type: string
            pattern: "^[0-9a-f]+$"
      responses:
        "200":
          content:
            application/json:
              schema:
                type: object
                required: [id]
                properties:
                  id: { type: string }
  /events:
    post:
      operationId: createEvent
      requestBody:
        required: true
        content:
          application/json:
            schema:
              oneOf:
                - $ref: '#/components/schemas/CardEvent'
                - $ref: '#/components/schemas/BankEvent'
      responses:
        "200":
          content:
            application/json:
              schema:
                type: object
                required: [ok]
                properties:
                  ok: { type: boolean }
components:
  schemas:
    CardEvent:
      type: object
      required: [kind, cardLast4]
      properties:
        kind: { const: "card" }
        cardLast4: { type: string }
    BankEvent:
      type: object
      required: [kind, iban]
      properties:
        kind: { const: "bank" }
        iban: { type: string }
"#;

    let mcp_json = r#"{
        "tools": [
            {
                "name": "deploy_service",
                "inputSchema": {
                    "type": "object",
                    "required": ["env"],
                    "properties": {
                        "env": { "type": "string", "enum": ["dev", "staging", "prod"] }
                    }
                }
            }
        ]
    }"#;

    let graphql_sdl = r"
        type Query {
            user(id: ID!): String
            auditLog: [String!]!
        }
        type Mutation {
            archiveUser(id: ID!): Boolean
        }
    ";

    let registry = MockRegistry::isolated();

    // OpenAPI path gap: mock only matches digits `^[0-9]+$`, missing hex `a-f`!
    registry.add_mock(base_mock(
        "users-digits-only",
        100,
        req_get(UrlPattern::regex(r"^/users/[0-9]+$").unwrap()),
    ));

    // OpenAPI oneOf gap: mock only covers `kind: "card"`, missing `BankEvent`!
    let mut card_req = req_post(UrlPattern::exact("/events"));
    card_req.body_matcher = Some(BodyMatcher::json_path("$.kind", json!("card")));
    registry.add_mock(base_mock("events-card", 100, card_req));

    // MCP enum gap: mocks cover `dev` and `prod`, forgetting `staging`!
    for env in ["dev", "prod"] {
        let mut args = FxHashMap::default();
        args.insert("env".to_string(), json!(env));
        let mut r = req_post(UrlPattern::exact("/mcp"));
        r.mcp_matcher = Some(McpMatcher {
            tool: Some(McpPattern::Exact("deploy_service".to_string())),
            arguments: args,
            ..McpMatcher::default()
        });
        registry.add_mock(base_mock(&format!("mcp-deploy-{env}"), 100, r));
    }

    // GraphQL gap: mock only covers `user`, forgetting `auditLog` and `archiveUser`!
    let mut gql_req = req_post(UrlPattern::exact("/graphql"));
    gql_req.graphql_matcher = Some(GraphQLMatcher {
        operation_name: Some("user".to_string()),
        operation_type: Some(GraphQLOperationType::Query),
        ..GraphQLMatcher::default()
    });
    registry.add_mock(base_mock("gql-user", 100, gql_req));

    let report = Verifier::new(&registry)
        .with_openapi_str(openapi_yaml)
        .unwrap()
        .with_mcp_manifest_str(mcp_json)
        .unwrap()
        .with_graphql_sdl_str(graphql_sdl)
        .unwrap()
        .run();

    // Verify all 4 gap witnesses!
    let incomplete: Vec<_> = report
        .findings
        .iter()
        .filter(|f| f.code == "V010" && f.rule == "api-surface-incomplete")
        .collect();

    assert!(
        incomplete.iter().any(|f| f.subject.contains("/users/{id}")
            && f.counterexample.as_ref().is_some_and(|c| c.self_verified)),
        "expected OpenAPI path regex gap witness for /users/{{id}}: {incomplete:?}"
    );
    assert!(
        incomplete.iter().any(|f| f.subject.contains("BankEvent")
            && f.counterexample.as_ref().is_some_and(|c| c.self_verified)),
        "expected OpenAPI oneOf BankEvent gap witness: {incomplete:?}"
    );
    assert!(
        incomplete
            .iter()
            .any(|f| f.subject.contains("deploy_service") && f.subject.contains("staging")),
        "expected MCP inputSchema enum gap witness for staging: {incomplete:?}"
    );
    assert!(
        incomplete.iter().any(|f| f.subject.contains("auditLog"))
            && incomplete.iter().any(|f| f.subject.contains("archiveUser")),
        "expected GraphQL SDL uncovered field witnesses: {incomplete:?}"
    );
}

// ============================================================================
// Pillar 1C: Response Contract Drift, Tera Injection, Envelope Hijack, Opaque Handler
// ============================================================================

#[test]
fn response_contract_drift_tera_injection_envelope_hijack_and_opaque_handler() {
    let openapi_yaml = r#"
openapi: 3.1.0
info: { title: Orders API }
paths:
  /orders/{id}:
    get:
      operationId: getOrder
      parameters:
        - name: id
          in: path
          required: true
          schema: { type: string }
      responses:
        "200":
          content:
            application/json:
              schema:
                type: object
                required: [id, total]
                properties:
                  id: { type: string }
                  total: { type: integer }
  /health:
    get:
      operationId: getHealth
      responses:
        "200":
          content:
            application/json:
              schema:
                type: object
                required: [status]
                properties:
                  status: { type: string }
  /dynamic:
    get:
      operationId: getDynamic
      responses:
        "200":
          content:
            application/json:
              schema:
                type: object
                properties:
                  ok: { type: boolean }
"#;

    let registry = MockRegistry::isolated();

    // 1. Static response contract drift (`total` is string instead of integer!)
    let mut drift_mock = base_mock(
        "order-static-drift",
        100,
        req_get(UrlPattern::exact("/orders/1")),
    );
    drift_mock.response = ResponseGenerator::new(
        StatusCode::OK,
        BodySource::inline(r#"{"id": "1", "total": "not-an-int"}"#),
    )
    .with_header("content-type", "application/json");
    registry.add_mock(drift_mock);

    // 2. Tera capture JSON injection (`{"id": {{ captures.id }}, "total": 10}` with `[^/]+` capture!)
    let mut inj_mock = base_mock(
        "order-template-inj",
        90,
        req_get(UrlPattern::path_pattern("/orders/:id").unwrap()),
    );
    inj_mock.response = ResponseGenerator::new(
        StatusCode::OK,
        BodySource::template(r#"{"id": {{ captures.id }}, "total": 10}"#),
    )
    .with_header("content-type", "application/json");
    registry.add_mock(inj_mock);

    // 3. Tera branch contract drift (`{% if query.fail %} {"id": "1"} {% else %} {"id": "1", "total": 5} {% endif %}`)
    let mut branch_mock = base_mock(
        "order-branch-drift",
        80,
        req_get(UrlPattern::exact("/orders/branch")),
    );
    branch_mock.response = ResponseGenerator::new(
        StatusCode::OK,
        BodySource::template(
            r#"{% if query.bad %}{"id": "1"}{% else %}{"id": "1", "total": 5}{% endif %}"#,
        ),
    )
    .with_header("content-type", "application/json");
    registry.add_mock(branch_mock);

    // 4. `looks_like_response_envelope` hijack: `{"status": "{{ vars.state | default(value='healthy') }}"}`
    let mut env_mock = base_mock(
        "health-envelope-hijack",
        100,
        req_get(UrlPattern::exact("/health")),
    );
    env_mock.response = ResponseGenerator::new(
        StatusCode::OK,
        BodySource::template(r#"{"status": "{{ method }}"}"#),
    )
    .with_header("content-type", "application/json");
    registry.add_mock(env_mock);

    // 5. Opaque closure handler -> Unchecked(OpaqueHandler)
    let mut handler_mock = base_mock(
        "dynamic-opaque-handler",
        100,
        req_get(UrlPattern::exact("/dynamic")),
    );
    handler_mock.response = ResponseGenerator::new(
        StatusCode::OK,
        BodySource::handler(Arc::new(|_ctx| {
            Box::pin(async { Ok(DynamicResponse::body_only(bytes::Bytes::from_static(b"{}"))) })
        })),
    );
    registry.add_mock(handler_mock);

    let report = Verifier::new(&registry)
        .with_openapi_str(openapi_yaml)
        .unwrap()
        .run();

    assert!(
        report
            .findings
            .iter()
            .any(|f| f.code == "V011" && f.subject.contains("order-static-drift")),
        "expected static V011 drift: {}",
        report.render_text()
    );
    assert!(
        report.findings.iter().any(|f| f.code == "V012"
            && f.rule == "template-json-injection"
            && f.subject.contains("order-template-inj")),
        "expected Tera V012 capture JSON injection: {}",
        report.render_text()
    );
    assert!(
        report
            .findings
            .iter()
            .any(|f| f.code == "V011" && f.subject.contains("order-branch-drift")),
        "expected Tera branch V011 drift: {}",
        report.render_text()
    );
    assert!(
        report.findings.iter().any(|f| f.code == "V013"
            && f.rule == "envelope-hijack"
            && f.subject == "health-envelope-hijack"),
        "expected V013 envelope hijack warning: {}",
        report.render_text()
    );
    assert!(
        report.findings.iter().any(|f| f.code == "U001"
            && f.verdict == FindingVerdict::Unchecked
            && f.subject == "dynamic-opaque-handler"),
        "expected U001 opaque-handler unchecked finding: {}",
        report.render_text()
    );
}

// ============================================================================
// Pillar 1C: JSON Schema Witness Generator & Sound OpenAPI v1 -> v2 Subtyping
// ============================================================================

#[test]
fn json_schema_subtyping_and_openapi_breaking_diff_witnesses() {
    let v1_yaml = r#"
openapi: 3.1.0
info: { title: Billing v1 }
paths:
  /charges:
    post:
      operationId: createCharge
      requestBody:
        required: true
        content:
          application/json:
            schema:
              type: object
              required: [amount, currency]
              properties:
                amount: { type: integer, minimum: 1 }
                currency: { type: string, enum: ["USD", "EUR", "GBP"] }
      responses:
        "200":
          content:
            application/json:
              schema:
                type: object
                required: [id, status]
                properties:
                  id: { type: string }
                  status: { type: string, enum: ["succeeded", "failed"] }
"#;

    let v2_breaking_yaml = r#"
openapi: 3.1.0
info: { title: Billing v2 }
paths:
  /charges:
    post:
      operationId: createCharge
      requestBody:
        required: true
        content:
          application/json:
            schema:
              type: object
              required: [amount, currency]
              properties:
                amount: { type: integer, minimum: 100 }
                currency: { type: string, enum: ["USD", "EUR"] }
      responses:
        "200":
          content:
            application/json:
              schema:
                type: object
                required: [id, status]
                properties:
                  id: { type: string }
                  status: { type: string, enum: ["succeeded", "failed", "pending_review"] }
"#;

    let (v1, _) = parse_openapi(v1_yaml).unwrap();
    let (v2, _) = parse_openapi(v2_breaking_yaml).unwrap();

    let changes = diff_openapi_breaking(&v1, &v2, 4096).changes;
    assert_eq!(
        changes.len(),
        2,
        "expected 1 request narrowing + 1 response widening: {changes:?}"
    );

    let req_change = changes
        .iter()
        .find(|c| c.message.contains("request narrowing"))
        .expect("expected request contravariance breaking change");
    assert!(req_change.witness.is_some());

    let resp_change = changes
        .iter()
        .find(|c| c.message.contains("response widening"))
        .expect("expected response covariance breaking change");
    let resp_w = resp_change.witness.as_ref().unwrap();
    assert_eq!(
        resp_w.get("status").and_then(Value::as_str),
        Some("pending_review")
    );

    // Non-breaking evolution: v2 widens request enum and narrows response enum -> 0 breaking changes!
    let v2_safe_yaml = r#"
openapi: 3.1.0
info: { title: Billing v2 safe }
paths:
  /charges:
    post:
      operationId: createCharge
      requestBody:
        required: true
        content:
          application/json:
            schema:
              type: object
              required: [amount, currency]
              properties:
                amount: { type: integer, minimum: 0 }
                currency: { type: string, enum: ["USD", "EUR", "GBP", "JPY"] }
      responses:
        "200":
          content:
            application/json:
              schema:
                type: object
                required: [id, status]
                properties:
                  id: { type: string }
                  status: { type: string, enum: ["succeeded"] }
"#;
    let (v2_safe, _) = parse_openapi(v2_safe_yaml).unwrap();
    let safe_changes = diff_openapi_breaking(&v1, &v2_safe, 4096).changes;
    assert!(
        safe_changes.is_empty(),
        "compatible evolution should have zero breaking changes: {safe_changes:?}"
    );

    // Unsupported keyword check (`$dynamicRef` and `uniqueItems: true`)
    assert_eq!(
        SchemaExpr::from_json_schema(&json!({ "$dynamicRef": "#meta" })).unwrap_err(),
        UncheckedReason::UnsupportedSchemaKeyword("$dynamicRef")
    );
    assert_eq!(
        SchemaExpr::from_json_schema(&json!({ "type": "array", "uniqueItems": true })).unwrap_err(),
        UncheckedReason::UnsupportedSchemaKeyword("uniqueItems")
    );

    // Pattern-aware subtyping witness
    let s_sub =
        SchemaExpr::from_json_schema(&json!({ "type": "string", "pattern": "^[a-z0-9]+$" }))
            .unwrap();
    let s_sup =
        SchemaExpr::from_json_schema(&json!({ "type": "string", "pattern": "^[0-9]+$" })).unwrap();
    let w = check_subtype(&s_sub, &s_sup, 4096).unwrap().unwrap();
    assert!(
        w.as_str()
            .is_some_and(|s| s.chars().all(|c| c.is_ascii_lowercase()))
    );
    assert!(generate_witness(&s_sup, 4096).unwrap().is_some());
}

// ============================================================================
// Pillar 1C: World Algebraic Consistency (V020 - V024)
// ============================================================================

#[test]
fn world_consistency_catches_all_five_algebraic_conflict_classes() {
    let world = Arc::new(World::new());

    // 1. Merged OpenAPI + GraphQL conflict on `User.age` (OpenAPI says integer, GraphQL says String!)
    let oa_spec = r#"
openapi: 3.1.0
info: { title: Users REST }
paths:
  /users/{id}:
    get:
      operationId: getUser
      parameters:
        - name: id
          in: path
          required: true
          schema: { type: string }
      responses:
        "200":
          content:
            application/json:
              schema: { $ref: '#/components/schemas/User' }
        "404":
          content:
            application/json:
              schema: { type: object }
components:
  schemas:
    User:
      type: object
      required: [id, age, role, shipped_at]
      properties:
        id: { type: string }
        age: { type: integer }
        role: { type: string, enum: ["admin", "member"] }
        shipped_at: { type: string }
"#;
    let gql_sdl = r"
        type User {
            id: ID!
            age: String!
            role: String!
            shipped_at: String!
        }
        type Query {
            user(id: ID!): User
        }
    ";
    load_schema(oa_spec, Path::new("users.openapi.yaml"), &world, false).unwrap();
    load_schema(gql_sdl, Path::new("users.graphql"), &world, false).unwrap();

    // 2. Add entity with `State::empty` clearing a required non-nullable field, `min > max`,
    //    non-nullable self-relation `Folder.parent: Folder!`, and mutual cascade cycle `NodeA <-> NodeB`!
    let mut extra_graph = EntityGraph::new();
    let lifecycle = Machine::new(vec![
        State {
            name: "draft".into(),
            weight: 1.0,
            empty: vec!["shipped_at".into()], // shipped_at is required: true, nullable: false!
            on: vec![],
            after: vec![],
        },
        State {
            name: "shipped".into(),
            weight: 1.0,
            empty: vec![],
            on: vec![],
            after: vec![],
        },
    ]);
    let order = EntityType::new(
        "Order",
        CompositeKey::single("id"),
        Provenance::new(Rule::Explicit, "test"),
    )
    .with_field(FieldDef::new(
        "id",
        ValueSpec::Scalar(Scalar::new(ScalarKind::Id)),
        false,
    ))
    .with_field(FieldDef::new(
        "status",
        ValueSpec::Lifecycle(Box::new(lifecycle)),
        false,
    ))
    .with_field(FieldDef::new(
        "shipped_at",
        ValueSpec::Scalar(Scalar::new(ScalarKind::String)),
        false, // required: true, nullable: false -> conflict with State::empty!
    ))
    .with_field(FieldDef::new(
        "discount",
        ValueSpec::Scalar(Scalar::new(ScalarKind::Int).with_constraints(Constraints {
            min: Some(50.0),
            max: Some(10.0), // min > max!
            ..Constraints::default()
        })),
        false,
    ));
    extra_graph.insert(order);

    // Non-nullable self-relation `Folder.parent -> Folder`
    let folder = EntityType::new(
        "Folder",
        CompositeKey::single("id"),
        Provenance::new(Rule::Explicit, "test"),
    )
    .with_field(FieldDef::new(
        "parent",
        ValueSpec::Relation(Box::new(Relation::new(
            "Folder",
            Cardinality::One,
            Carrier::Embedded,
            Confidence::DECLARED,
            Provenance::new(Rule::Explicit, "parent"),
        ))),
        false,
    ));
    extra_graph.insert(folder);

    // Mutual cascade cycle `NodeA -> NodeB -> NodeA` (nullable so only cascade_delete flags it)
    let node_a = EntityType::new(
        "NodeA",
        CompositeKey::single("id"),
        Provenance::new(Rule::Explicit, "test"),
    )
    .with_field(FieldDef::new(
        "b_ref",
        ValueSpec::Relation(Box::new(Relation::new(
            "NodeB",
            Cardinality::One,
            Carrier::ForeignKey("b_ref".into()),
            Confidence::DECLARED,
            Provenance::new(Rule::Explicit, "b_ref"),
        ))),
        true,
    ));
    let node_b = EntityType::new(
        "NodeB",
        CompositeKey::single("id"),
        Provenance::new(Rule::Explicit, "test"),
    )
    .with_field(FieldDef::new(
        "a_ref",
        ValueSpec::Relation(Box::new(Relation::new(
            "NodeA",
            Cardinality::One,
            Carrier::ForeignKey("a_ref".into()),
            Confidence::DECLARED,
            Provenance::new(Rule::Explicit, "a_ref"),
        ))),
        true,
    ));
    extra_graph.insert(node_a);
    extra_graph.insert(node_b);
    world.add_entities(&extra_graph).unwrap();

    // 3. Configure `world.fields` override `User.role: one_of: ["superadmin"]` (outside schema enum!)
    //    and `cascade_delete: true`.
    let mut rules = FieldRules::default();
    rules.insert(
        RuleKey::Field {
            entity: "User".into(),
            field: "role".into(),
        },
        FieldRule::OneOf(vec!["superadmin".into()]),
    );
    world
        .configure(
            &WorldSettings {
                cascade_delete: Some(true),
                overrides: rules,
                ..WorldSettings::default()
            },
            Path::new("world.yaml"),
        )
        .unwrap();

    // 4. `serve.behaviour`: `soft_delete: true` + `problem_json: true` under `validate: strict`
    //    against `oa_spec` (which neither declares 410 nor `application/problem+json` on 404!).
    let behaviour = Behaviour {
        soft_delete: true,
        problem_json: true,
        validate: ValidationMode::Strict,
        ..Behaviour::none()
    };

    let registry = MockRegistry::with_world(world);
    let report = Verifier::new(&registry)
        .with_serve_behaviour(behaviour)
        .run();

    for expected_code in ["V020", "V021", "V022", "V023", "V024"] {
        assert!(
            report.findings.iter().any(|f| f.code == expected_code),
            "expected world finding `{expected_code}`, got:\n{}",
            report.render_text()
        );
    }
    // Check both soft_delete and problem_json behaviour conflicts fired
    assert!(
        report
            .findings
            .iter()
            .any(|f| f.code == "V023" && f.subject.contains("soft_delete"))
    );
    assert!(
        report
            .findings
            .iter()
            .any(|f| f.code == "V023" && f.subject.contains("problem_json"))
    );
    // Check both Folder self-relation and NodeA<->NodeB cascade cycle fired
    assert!(
        report
            .findings
            .iter()
            .any(|f| f.code == "V024" && f.subject.contains("Folder"))
    );
    assert!(
        report
            .findings
            .iter()
            .any(|f| f.code == "V024"
                && (f.subject.contains("NodeA") || f.subject.contains("NodeB")))
    );
}

// ============================================================================
// Output Formats: SARIF 2.1.0, JUnit XML, --accept/lenient, and export_repro
// ============================================================================

#[test]
fn sarif_junit_accept_lenient_and_all_four_repro_exporters() {
    let registry = MockRegistry::isolated();
    registry.add_mock(base_mock(
        "amb-a",
        100,
        req_get(UrlPattern::regex(r"^/items/[a-z0-9]+$").unwrap()),
    ));
    registry.add_mock(base_mock(
        "amb-b",
        100,
        req_get(UrlPattern::regex(r"^/items/[0-9_]+$").unwrap()),
    ));

    // Strict mode fails on Warning `equal-priority-ambiguity`
    let strict_report = Verifier::new(&registry).run();
    assert!(!strict_report.is_ok());

    // Lenient mode passes on Warnings
    let lenient_report = Verifier::new(&registry)
        .with_config(CheckConfig::default().with_lenient(true))
        .run();
    assert!(lenient_report.is_ok());

    // `--accept equal-priority-ambiguity` passes in strict mode
    let accepted_report = Verifier::new(&registry)
        .with_config(CheckConfig::default().accept_rule("equal-priority-ambiguity"))
        .run();
    assert!(accepted_report.is_ok());
    assert_eq!(accepted_report.summary_counts.accepted, 1);

    // 1. SARIF 2.1.0 validation
    let sarif_str = strict_report.to_sarif_json().unwrap();
    let sarif: Value = serde_json::from_str(&sarif_str).unwrap();
    assert_eq!(sarif["version"], "2.1.0");
    assert_eq!(
        sarif["runs"][0]["tool"]["driver"]["name"],
        "ferrimock-verify"
    );
    assert!(
        !sarif["runs"][0]["results"].as_array().unwrap().is_empty(),
        "SARIF results must include violations"
    );

    // 2. JUnit XML validation
    let junit = strict_report.to_junit_xml();
    assert!(junit.starts_with("<?xml version=\"1.0\""));
    assert!(junit.contains("<testsuites"));
    assert!(junit.contains("<failure type=\"equal-priority-ambiguity\""));

    // 3. Report JSON round-trip
    let json_str = strict_report.to_json().unwrap();
    let parsed_json: Value = serde_json::from_str(&json_str).unwrap();
    assert_eq!(parsed_json["violatedCount"], 1);

    // 4. All 4 repro formats
    let curl = export_repro(
        &strict_report,
        ReproFormat::Curl,
        Some("http://localhost:3000"),
    );
    assert!(curl.starts_with("#!/usr/bin/env bash"));
    assert!(curl.contains("curl -sS -X 'GET'"));
    assert!(curl.contains("http://localhost:3000/items/"));

    let vitest = export_repro(
        &strict_report,
        ReproFormat::Vitest,
        Some("http://localhost:3000"),
    );
    assert!(vitest.contains("import { setupServer } from 'ferrimock/node';"));
    assert!(vitest.contains("describe('ferrimock-verify counterexamples'"));
    assert!(vitest.contains("fetch("));

    let rust = export_repro(&strict_report, ReproFormat::Rust, None);
    assert!(rust.contains("#[tokio::test]"));
    assert!(rust.contains("MockRequest::new"));

    let har_str = export_repro(
        &strict_report,
        ReproFormat::Har,
        Some("http://localhost:3000"),
    );
    let har: Value = serde_json::from_str(&har_str).unwrap();
    assert_eq!(har["log"]["version"], "1.2");
    assert_eq!(har["log"]["creator"]["name"], "ferrimock-verify");
    assert_eq!(har["log"]["entries"].as_array().unwrap().len(), 1);
}

#[test]
fn quoted_tera_injection_detected_and_json_encode_is_safe() {
    let registry = MockRegistry::isolated();

    let mut unsafe_mock = base_mock(
        "quoted-unsafe",
        100,
        req_get(UrlPattern::path_pattern("/profiles/:name").unwrap()),
    );
    unsafe_mock.response = ResponseGenerator::new(
        StatusCode::OK,
        BodySource::template(r#"{"name": "{{ captures.name }}"}"#),
    )
    .with_header("content-type", "application/json");
    registry.add_mock(unsafe_mock);

    let mut safe_mock = base_mock(
        "quoted-safe",
        100,
        req_get(UrlPattern::path_pattern("/safe/:name").unwrap()),
    );
    safe_mock.response = ResponseGenerator::new(
        StatusCode::OK,
        BodySource::template(r#"{"name": {{ captures.name | json_encode }}}"#),
    )
    .with_header("content-type", "application/json");
    registry.add_mock(safe_mock);

    let report = Verifier::new(&registry).run();
    assert!(
        report
            .findings
            .iter()
            .any(|f| f.code == "V012" && f.subject.contains("quoted-unsafe")),
        "expected V012 on unescaped quoted capture: {}",
        report.render_text()
    );
    assert!(
        !report
            .findings
            .iter()
            .any(|f| f.code == "V012" && f.subject.contains("quoted-safe")),
        "json_encode must not trigger V012"
    );
}

#[test]
fn blocked_equal_priority_overlap_is_not_falsely_flagged() {
    let registry = MockRegistry::isolated();

    // Higher-priority mock intercepts all numeric IDs (`[0-9]+`)
    registry.add_mock(base_mock(
        "blocker-digits",
        200,
        req_get(UrlPattern::regex(r"^/items/[0-9]+$").unwrap()),
    ));
    // Equal-priority mocks overlap ONLY on digits (`[0-9]+`), which is already blocked!
    registry.add_mock(base_mock(
        "low-alpha-digits",
        100,
        req_get(UrlPattern::regex(r"^/items/(?:[a-z]+|[0-9]+)$").unwrap()),
    ));
    registry.add_mock(base_mock(
        "low-upper-digits",
        100,
        req_get(UrlPattern::regex(r"^/items/(?:[A-Z]+|[0-9]+)$").unwrap()),
    ));

    let report = Verifier::new(&registry).run();
    assert!(
        report.is_ok(),
        "equal-priority overlap completely covered by higher-priority mock must not be flagged:\n{}",
        report.render_text()
    );
}

#[test]
fn mcp_output_schema_drift_and_href_regex_host_clash() {
    let mcp_json = r#"{
        "tools": [
            {
                "name": "get_metrics",
                "inputSchema": { "type": "object" },
                "outputSchema": {
                    "type": "object",
                    "required": ["cpu", "ok"],
                    "properties": {
                        "cpu": { "type": "number" },
                        "ok": { "type": "boolean" }
                    }
                }
            }
        ]
    }"#;

    let registry = MockRegistry::isolated();

    // MCP response violating `outputSchema` (`cpu` is string instead of number)
    let mut mcp_req = req_post(UrlPattern::exact("/mcp"));
    mcp_req.mcp_matcher = Some(McpMatcher::tool_exact("get_metrics"));
    let mut mcp_mock = base_mock("mcp-bad-output", 100, mcp_req);
    mcp_mock.response = ResponseGenerator::new(
        StatusCode::OK,
        BodySource::inline(
            r#"{"jsonrpc":"2.0","id":1,"result":{"structuredContent":{"cpu":"high","ok":true}}}"#,
        ),
    )
    .with_header("content-type", "application/json");
    registry.add_mock(mcp_mock);

    // HostMatcher vs HrefRegex contradiction
    let mut href_req = RequestMatcher {
        methods: SmallVec::from_vec(vec![Method::GET]),
        host: Some(HostMatcher::exact("ws.alpha.com")),
        url_patterns: SmallVec::from_vec(vec![UrlPattern::HrefRegex(
            ferrimock::types::UrlRegex::new(r"^wss://ws\.beta\.com/stream/[0-9]+$").unwrap(),
        )]),
        ..RequestMatcher::default()
    };
    href_req.header_matchers.clear();
    registry.add_mock(base_mock("unsat-href-host", 100, href_req));

    let report = Verifier::new(&registry)
        .with_mcp_manifest_str(mcp_json)
        .unwrap()
        .run();

    assert!(
        report
            .findings
            .iter()
            .any(|f| f.code == "V011" && f.subject.contains("mcp:get_metrics")),
        "expected V011 MCP outputSchema drift:\n{}",
        report.render_text()
    );
    assert!(
        report
            .findings
            .iter()
            .any(|f| f.code == "V001" && f.subject == "unsat-href-host"),
        "expected V001 HostMatcher vs HrefRegex clash:\n{}",
        report.render_text()
    );
}

// ============================================================================
// Hardening Track H1A Regression Tests
// ============================================================================

#[test]
fn exact_embedded_query_subtraction_and_multi_url_embedded_queries() {
    // 1. `/items?a=1&b=2` (prio 100) must NOT falsely mark `/items` + `query(a=1)` (prio 50) dead!
    let registry = MockRegistry::isolated();
    registry.add_mock(base_mock(
        "exact-ab",
        100,
        req_get(UrlPattern::exact("/items?a=1&b=2")),
    ));
    let mut query_a = req_get(UrlPattern::exact("/items"));
    query_a.query_matchers.push(QueryMatcher::exact("a", "1"));
    registry.add_mock(base_mock("query-a-only", 50, query_a));

    let report = Verifier::new(&registry).run();
    assert!(
        !report
            .findings
            .iter()
            .any(|f| f.code == "V002" && f.subject == "query-a-only"),
        "/items?a=1&b=2 must NOT falsely mark /items + query(a=1) dead:\n{}",
        report.render_text()
    );

    // 2. Multi-URL exact embedded queries `["/a?x=1", "/a?x=2"]` must NOT widen to `/a` (any query)
    let multi_reg = MockRegistry::isolated();
    let multi_req = RequestMatcher {
        methods: SmallVec::from_vec(vec![Method::GET]),
        url_patterns: SmallVec::from_vec(vec![
            UrlPattern::exact("/a?x=1"),
            UrlPattern::exact("/a?x=2"),
        ]),
        ..RequestMatcher::default()
    };
    multi_reg.add_mock(base_mock("multi-q", 100, multi_req));
    multi_reg.add_mock(base_mock(
        "other-q3",
        50,
        req_get(UrlPattern::exact("/a?x=3")),
    ));
    multi_reg.add_mock(base_mock(
        "shadowed-q1",
        50,
        req_get(UrlPattern::exact("/a?x=1")),
    ));

    let multi_report = Verifier::new(&multi_reg).run();
    assert!(
        !multi_report
            .findings
            .iter()
            .any(|f| f.code == "V002" && f.subject == "other-q3"),
        "multi-URL exact queries must not falsely shadow /a?x=3:\n{}",
        multi_report.render_text()
    );
    let shadowed_q1 = multi_report
        .findings
        .iter()
        .find(|f| f.code == "V002" && f.subject == "shadowed-q1")
        .expect("expected /a?x=1 to be shadowed by [\"/a?x=1\", \"/a?x=2\"]");
    assert!(
        shadowed_q1
            .counterexample
            .as_ref()
            .is_some_and(|cx| cx.self_verified)
    );
}

#[test]
fn host_matcher_exact_vs_exact_origin_https_self_verification_and_v004_symmetry() {
    // 1. SFA parity: `Exact("api.example.com")` and `ExactOrigin("https", "api.example.com:443")` intersect
    let exact_sfa = Sfa::from_host_matcher(&HostMatcher::exact("api.example.com"), 4096).unwrap();
    let origin_sfa = Sfa::from_host_matcher(
        &HostMatcher::exact_origin(Some("https"), "api.example.com:443"),
        4096,
    )
    .unwrap();
    let inter = exact_sfa.intersect(&origin_sfa, 4096).unwrap();
    assert!(
        !inter.is_empty(),
        "Exact and ExactOrigin(:443) must intersect"
    );
    assert!(inter.accepts("api.example.com:443"));

    // 2. Equal-priority ambiguity with HTTPS ExactOrigin self-verification passes!
    let amb_reg = MockRegistry::isolated();
    let mut r_exact = req_get(UrlPattern::exact("/v1/data"));
    r_exact.host = Some(HostMatcher::exact("api.example.com"));
    let mut r_origin = req_get(UrlPattern::exact("/v1/data"));
    r_origin.host = Some(HostMatcher::exact_origin(
        Some("https"),
        "api.example.com:443",
    ));
    amb_reg.add_mock(base_mock("host-exact", 100, r_exact.clone()));
    amb_reg.add_mock(base_mock("host-https-origin", 100, r_origin.clone()));

    let amb_report = Verifier::new(&amb_reg).run();
    let amb = amb_report
        .findings
        .iter()
        .find(|f| f.code == "V004" && f.rule == "equal-priority-ambiguity")
        .expect("expected V004 equal-priority ambiguity between Exact and HTTPS ExactOrigin");
    let cx = amb.counterexample.as_ref().expect("expected witness");
    assert!(
        cx.self_verified,
        "HTTPS ExactOrigin witness must self-verify"
    );
    assert_eq!(cx.steps[0].request.scheme(), Some("https"));

    // 3. Higher-priority Exact shadows lower-priority HTTPS ExactOrigin (self-verified V002)
    let shad_reg = MockRegistry::isolated();
    shad_reg.add_mock(base_mock("host-exact-hi", 200, r_exact));
    shad_reg.add_mock(base_mock("host-https-lo", 50, r_origin));
    let shad_report = Verifier::new(&shad_reg).run();
    let shad = shad_report
        .findings
        .iter()
        .find(|f| f.code == "V002" && f.subject == "host-https-lo")
        .expect("expected V002 shadowing on HTTPS ExactOrigin");
    assert!(
        shad.counterexample
            .as_ref()
            .is_some_and(|c| c.self_verified && c.steps[0].request.scheme() == Some("https"))
    );

    // 4. HostMatcher::Regex case-insensitivity: `Host: API.EXAMPLE.COM` must NOT be falsely proved UNSAT
    let ci_reg = MockRegistry::isolated();
    let mut r_ci = req_get(UrlPattern::exact("/v1/ci"));
    r_ci.host = Some(HostMatcher::regex(r"^api\.example\.com$").unwrap());
    r_ci.header_matchers.push(
        HeaderMatcher::regex(HeaderName::from_static("host"), r"^API\.EXAMPLE\.COM$").unwrap(),
    );
    ci_reg.add_mock(base_mock("host-regex-ci", 100, r_ci));
    let ci_report = Verifier::new(&ci_reg).run();
    assert!(
        !ci_report
            .findings
            .iter()
            .any(|f| f.code == "V001" && f.subject == "host-regex-ci"),
        "case-insensitive Host header matching HostMatcher::Regex must NOT be falsely UNSAT:\n{}",
        ci_report.render_text()
    );

    // 5. V004 symmetry: non-permanent `lb` (`once: true`) must be skipped just like `la`
    let sym_reg = MockRegistry::isolated();
    sym_reg.add_mock(base_mock(
        "perm-first",
        100,
        req_get(UrlPattern::exact("/sym")),
    ));
    let mut once_second = base_mock("once-second", 100, req_get(UrlPattern::exact("/sym")));
    once_second.times = Some(1);
    sym_reg.add_mock(once_second);
    let sym_report = Verifier::new(&sym_reg).run();
    assert!(
        !sym_report.findings.iter().any(|f| f.code == "V004"),
        "V004 must skip non-permanent lb symmetrically with la:\n{}",
        sym_report.render_text()
    );
}

#[test]
fn sfa_anchored_regex_crlf_glob_escapes_named_captures_and_hopcroft_minimization() {
    // 1. `from_anchored_regex("^foo$")` strips outer anchors cleanly
    let anchored = Sfa::from_anchored_regex("^foo$", 4096).unwrap();
    assert!(anchored.accepts("foo"));
    assert!(!anchored.accepts("xfoo"));
    assert!(!anchored.accepts("foox"));

    // 2. CRLF multiline anchors match `\r\n` as well as `\n`
    let crlf = Sfa::from_regex(r"(?mR)^foo$", 4096).unwrap();
    assert!(crlf.accepts("foo"));
    assert!(crlf.accepts("a\r\nfoo\r\nb"));
    assert!(crlf.accepts("a\nfoo\nb"));
    assert!(crlf.accepts("foo\r\n"));
    assert!(!crlf.accepts("afoo"));

    // 3. Glob classes: `globset` has no escapes inside one, so this is a class
    //    holding a backslash, followed by `]`
    let esc_glob = Sfa::from_glob(r"[\]]", 4096).unwrap();
    assert!(esc_glob.accepts(r"\]"));
    assert!(!esc_glob.accepts("]"));

    let inv_glob = Sfa::from_glob("[z-a]", 4096);
    assert!(
        inv_glob.is_err(),
        "inverted glob range [z-a] must be rejected"
    );

    let neg_glob = Sfa::from_glob("[!a]", 4096).unwrap();
    assert!(!neg_glob.accepts("a"));
    assert!(neg_glob.accepts("b"));
    assert_eq!(
        neg_glob.accepts("é"),
        UrlPattern::glob("[!a]").unwrap().matches("é"),
        "`globset` classes work on bytes"
    );
    assert!(!neg_glob.accepts("bb"));

    // 4. `extract_named_capture_patterns`: `(?<name>...)`, `(?P<name>...)`, `[)]`, nested groups
    let caps = ferrimock_verify::sfa::extract_named_capture_patterns(
        r"^/([)])/(?<id>[0-9]+)/(?P<tok>[^/)]+)/(?<outer>a(?<inner>[a-z]+))$",
    );
    assert_eq!(caps.get("id").map(String::as_str), Some("^(?:[0-9]+)$"));
    assert_eq!(caps.get("tok").map(String::as_str), Some("^(?:[^/)]+)$"));
    assert_eq!(
        caps.get("outer").map(String::as_str),
        Some("^(?:a(?<inner>[a-z]+))$")
    );
    assert_eq!(caps.get("inner").map(String::as_str), Some("^(?:[a-z]+)$"));

    // 5. Hopcroft minimization keeps chained unions compact
    let mut unioned = Sfa::empty();
    for i in 0..80 {
        let lit = Sfa::literal(&format!("/api/v1/resource-{i:03}/items"));
        unioned = unioned.union(&lit, 4096).unwrap();
    }
    assert!(unioned.accepts("/api/v1/resource-000/items"));
    assert!(unioned.accepts("/api/v1/resource-079/items"));
    assert!(!unioned.accepts("/api/v1/resource-080/items"));
    // Shared prefix `/api/v1/resource-` + 3 digits + shared suffix `/items` minimizes dramatically!
    assert!(
        unioned.state_count() < 120,
        "expected Hopcroft minimization to keep chained union compact, got {} states",
        unioned.state_count()
    );

    // 6. Larger bounded repeat (`MAX_REPEAT_EXPAND >= 1024`)
    let rep = Sfa::from_anchored_regex("a{0,512}", 4096).unwrap();
    assert!(rep.accepts(&"a".repeat(512)));
    assert!(!rep.accepts(&"a".repeat(513)));
}

#[test]
fn json_tree_subset_avoiding_and_cross_domain_json_byte_regex() {
    use ferrimock_verify::lattice::JsonTree;
    use std::collections::BTreeMap;

    // 1. `StringLang("^a$") ⊆ Exact("a")` returns `true`
    let sl_exact = JsonTree::StringLang(Box::new(Sfa::from_regex("^a$", 4096).unwrap()));
    let sl_two = JsonTree::StringLang(Box::new(Sfa::from_regex("^(a|b)$", 4096).unwrap()));
    let exact_a = JsonTree::Exact(json!("a"));
    assert!(sl_exact.is_subset_of(&exact_a, 4096).unwrap());
    assert!(!sl_two.is_subset_of(&exact_a, 4096).unwrap());

    // 2. Recursive `synthesize_avoiding` into nested objects with multiple avoids
    let mut inner_self = BTreeMap::new();
    inner_self.insert(
        "k".to_string(),
        JsonTree::StringLang(Box::new(Sfa::from_regex("^[a-c]$", 4096).unwrap())),
    );
    let mut outer_self = BTreeMap::new();
    outer_self.insert("nested".to_string(), JsonTree::Object(inner_self));
    let self_tree = JsonTree::Object(outer_self);

    let avoid_a = JsonTree::from_path_constraint("$.nested.k", &json!("a"), false, 4096).unwrap();
    let avoid_b = JsonTree::from_path_constraint("$.nested.k", &json!("b"), false, 4096).unwrap();
    let witness = self_tree
        .synthesize_avoiding(&[avoid_a.clone(), avoid_b.clone()])
        .expect("expected nested witness avoiding both 'a' and 'b'");
    assert!(self_tree.matches_value(&witness));
    assert!(!avoid_a.matches_value(&witness));
    assert!(!avoid_b.matches_value(&witness));
    assert_eq!(witness["nested"]["k"], json!("c"));

    // 3. `BodyMatcher::All([JsonEquals(1), Contains("hello")])` is caught as UNSAT (not dropped!)
    let reg = MockRegistry::isolated();
    let mut r_unsat = req_post(UrlPattern::exact("/api/cross-unsat"));
    r_unsat.body_matcher = Some(BodyMatcher::all(vec![
        BodyMatcher::json_equals(json!(1)),
        BodyMatcher::contains("hello"),
    ]));
    reg.add_mock(base_mock("cross-json-byte-unsat", 100, r_unsat));

    // 4. `BodyMatcher::All([JsonPath("$.a", 1), Regex("foo")])` returns Unchecked(CrossDomainJsonByteRegex)
    let mut r_unch = req_post(UrlPattern::exact("/api/cross-unchecked"));
    r_unch.body_matcher = Some(BodyMatcher::all(vec![
        BodyMatcher::json_path("$.a", json!(1)),
        BodyMatcher::regex("foo").unwrap(),
    ]));
    reg.add_mock(base_mock("cross-json-byte-unchecked", 100, r_unch));

    let report = Verifier::new(&reg).run();
    assert!(
        report
            .findings
            .iter()
            .any(|f| f.code == "V001" && f.subject == "cross-json-byte-unsat"),
        "expected V001 on JsonEquals(1) + Contains(\"hello\"):\n{}",
        report.render_text()
    );
    assert!(
        report.findings.iter().any(|f| f.code == "U003"
            && f.verdict == FindingVerdict::Unchecked
            && f.subject == "cross-json-byte-unchecked"),
        "expected U003 CrossDomainJsonByteRegex on JsonPath + Regex:\n{}",
        report.render_text()
    );
}

#[test]
fn repro_sanitization_header_casing_bodyless_fetch_deterministic_har_and_report_rendering() {
    use ferrimock_verify::report::{CheckOutcome, CheckReport};
    use ferrimock_verify::verdict::{
        CheckCategory, CheckFinding, ConcreteRequest, Counterexample, TraceStep,
    };

    let mut req_get_with_headers = ConcreteRequest::new(
        "GET",
        "https://api.example.com:443/search?a%20b=hello%20world",
    );
    req_get_with_headers.host = Some("api.example.com:443".to_string());
    req_get_with_headers
        .headers
        .push(("Authorization".to_string(), "Bearer tok".to_string()));
    req_get_with_headers.body = Some(String::new());

    let mut req_step2 = ConcreteRequest::new("POST", "/submit");
    req_step2.body = Some(r#"{"ok":true}"#.to_string());

    let cx = Counterexample {
        summary: "Line1\nINJECTED_CMD\rLine3".to_string(),
        steps: vec![
            TraceStep {
                request: req_get_with_headers,
                advance_clock_ms: Some(600_000),
                expected_note: Some("exp\ninjected".to_string()),
                actual_note: Some("act\rinjected".to_string()),
            },
            TraceStep {
                request: req_step2,
                advance_clock_ms: Some(1_500),
                expected_note: None,
                actual_note: None,
            },
        ],
        loop_start: None,
        self_verified: true,
        timeline_ascii: Some("t=0ms   GET /search\nt=1500ms POST /submit".to_string()),
        script: None,
    };

    let violated_finding = CheckFinding {
        code: "V002".to_string(),
        rule: "shadowed-mock".to_string(),
        category: CheckCategory::Routing,
        severity: DiagnosticSeverity::Error,
        verdict: FindingVerdict::Violated,
        subject: "dead\nmock".to_string(),
        message: "mock is dead".to_string(),
        location: Some("mocks/api.yaml".to_string()),
        fix_hint: None,
        counterexample: Some(cx),
    };

    let report = CheckReport::from_outcome(
        CheckOutcome {
            findings: vec![violated_finding],
            elapsed_ms: 12,
            ..CheckOutcome::default()
        },
        &CheckConfig::default(),
    );

    // 1. `render_text()` renders `timeline_ascii` indented
    let text = report.render_text();
    assert!(
        text.contains("timeline:"),
        "expected timeline header:\n{text}"
    );
    assert!(
        text.contains("      t=0ms   GET /search"),
        "expected indented timeline lines:\n{text}"
    );

    // 2. `export_curl`: sanitizes newlines, skips `--data-raw` on empty GET body, skips 10-min `sleep`
    let curl = export_repro(&report, ReproFormat::Curl, Some("http://localhost:3000"));
    assert!(
        !curl.lines().any(|l| l == "INJECTED_CMD"),
        "newline injection must not escape bash comment:\n{curl}"
    );
    assert!(
        !curl.contains("sleep 600"),
        "must not emit 600s sleep in curl script:\n{curl}"
    );
    assert!(
        curl.contains("sleep 1.500"),
        "should still emit short sleep <= 5000ms:\n{curl}"
    );
    let get_line = curl
        .lines()
        .find(|l| l.contains("curl -sS -X 'GET'"))
        .expect("expected GET curl line");
    assert!(
        !get_line.contains("--data-raw"),
        "GET with empty body must not send --data-raw:\n{get_line}"
    );

    // 3. `export_vitest`: sanitizes newlines, no `body:` on GET, no 600s `setTimeout`, loads location, real asserts
    let vitest = export_repro(&report, ReproFormat::Vitest, Some("http://localhost:3000"));
    assert!(
        !vitest.lines().any(|l| l.trim() == "INJECTED_CMD"),
        "newline injection must not escape JS comment:\n{vitest}"
    );
    assert!(
        !vitest.contains("setTimeout(r, 600000)"),
        "must not emit 600s setTimeout:\n{vitest}"
    );
    assert!(vitest.contains("loadMockFile(\"mocks/api.yaml\")"));
    assert!(!vitest.contains(".toBeDefined()"));
    // First fetch (GET) must not contain `body:` before `res1`
    let first_fetch_section = vitest.split("const res1").next().unwrap();
    assert!(
        !first_fetch_section.contains("body:"),
        "GET fetch in vitest must never attach body:\n{first_fetch_section}"
    );

    // 4. `export_rust`: lowercases header names, passes scheme, sanitizes comments, emits real `assert!`
    let rust = export_repro(&report, ReproFormat::Rust, None);
    assert!(
        !rust.lines().any(|l| l.trim() == "INJECTED_CMD"),
        "newline injection must not escape Rust doc comment:\n{rust}"
    );
    assert!(
        rust.contains(r#"HeaderName::from_bytes("authorization".as_bytes())"#),
        "header name must be lowercased in export_rust:\n{rust}"
    );
    assert!(
        !rust.contains(r#"HeaderName::from_bytes("Authorization".as_bytes())"#),
        "uppercase header name would panic at runtime:\n{rust}"
    );
    assert!(rust.contains(r#".with_scheme("https")"#));
    assert!(rust.contains("assert!("));
    assert!(!rust.contains("let _matched_0"));

    // 5. `export_har`: deterministic timestamps + URL-decoded queryString
    let har_str = export_repro(&report, ReproFormat::Har, Some("http://localhost:3000"));
    let har: Value = serde_json::from_str(&har_str).unwrap();
    let entries = har["log"]["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0]["startedDateTime"], "2025-01-01T00:10:00.000Z");
    assert_eq!(entries[1]["startedDateTime"], "2025-01-01T00:10:01.500Z");
    assert_eq!(entries[0]["request"]["queryString"][0]["name"], "a b");
    assert_eq!(
        entries[0]["request"]["queryString"][0]["value"],
        "hello world"
    );

    // 6. `report.rs`: Info-severity Violated finding (like V036) passes `is_ok()` AND `to_junit_xml()`!
    let info_only_finding = CheckFinding {
        code: "V036".to_string(),
        rule: "tautological-guard".to_string(),
        category: CheckCategory::Machine,
        severity: DiagnosticSeverity::Info,
        verdict: FindingVerdict::Violated,
        subject: "order.draft".to_string(),
        message: "guard is always true".to_string(),
        location: None,
        fix_hint: None,
        counterexample: None,
    };
    let info_report = CheckReport::from_outcome(
        CheckOutcome {
            findings: vec![info_only_finding],
            elapsed_ms: 5,
            ..CheckOutcome::default()
        },
        &CheckConfig::default(),
    );
    assert!(
        info_report.is_ok(),
        "Info-severity finding must not fail is_ok()"
    );
    let junit = info_report.to_junit_xml();
    assert!(
        junit.contains("failures=\"0\""),
        "JUnit XML must match is_ok() with failures=\"0\" for Info findings:\n{junit}"
    );
    assert!(
        !junit.contains("<failure"),
        "Info finding must not emit <failure> in JUnit XML:\n{junit}"
    );
    assert!(
        junit.contains("<system-out>guard is always true</system-out>"),
        "Info finding should emit <system-out> in JUnit XML:\n{junit}"
    );
}

#[test]
fn offline_verifier_emits_u090_for_online_categories_and_deduplicates_serve_behaviours() {
    use ferrimock::config::MockCollectionConfig;
    use ferrimock_verify::verdict::CheckCategory;

    // 1. Requesting online/trace-only categories in offline `Verifier::run()` emits U090
    let registry = MockRegistry::isolated();
    let cfg = CheckConfig::default().with_rules(vec![
        CheckCategory::Ai,
        CheckCategory::Trace,
        CheckCategory::Differential,
        CheckCategory::Linearizability,
    ]);
    let report = Verifier::new(&registry).with_config(cfg).run();
    assert_eq!(
        report.findings.iter().filter(|f| f.code == "U090").count(),
        4
    );
    for cat in [
        CheckCategory::Ai,
        CheckCategory::Trace,
        CheckCategory::Differential,
        CheckCategory::Linearizability,
    ] {
        assert!(
            report.findings.iter().any(|f| {
                f.code == "U090" && f.verdict == FindingVerdict::Unchecked && f.category == cat
            }),
            "expected U090 finding for {cat}, got:\n{}",
            report.render_text()
        );
    }

    // 2. Duplicate identical `serve:` behaviours across collections do not emit duplicate V023 findings
    let openapi = r#"
openapi: 3.0.3
info:
  title: Items
  version: "1.0.0"
paths:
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
        "404":
          description: not found
"#;
    let col_yaml = r"
mocks:
  - id: rest-a
    serve: rest
    at: /items
    behaviour:
      soft_delete: true
      validate: strict
  - id: rest-b
    serve: rest
    at: /items
    behaviour:
      soft_delete: true
      validate: strict
";
    let col: MockCollectionConfig = ferrimock::yaml::from_str(col_yaml).unwrap();
    let dedup_report = Verifier::new(&registry)
        .with_openapi_str(openapi)
        .unwrap()
        .with_collection_config(col.clone())
        .with_collection_config(col)
        .run();
    let soft_delete_count = dedup_report
        .findings
        .iter()
        .filter(|f| f.code == "V023" && f.subject.contains("soft_delete"))
        .count();
    assert_eq!(
        soft_delete_count,
        1,
        "identical serve behaviours must be deduplicated cleanly:\n{}",
        dedup_report.render_text()
    );
}

// ============================================================================
// Contract, schema and world regressions
// ============================================================================

mod contract_regressions {
    use super::*;
    use ferrimock::spec::infer::openapi::OperationTable;
    use ferrimock_verify::schema_witness::{
        OpenApiDiff, check_api_surface_completeness, check_json_schema_subtype,
        check_openapi_baseline_str, check_response_contracts,
    };
    use ferrimock_verify::{CheckFinding, Proof};

    fn subtype(sub: &Value, sup: &Value) -> Result<Option<Value>, UncheckedReason> {
        check_json_schema_subtype(sub, sup, 4096)
    }

    fn proved(sub: Value, sup: Value) {
        let [sub, sup] = &[sub, sup];
        assert_eq!(subtype(sub, sup), Ok(None), "{sub} <: {sup}");
    }

    fn refuted(sub: Value, sup: Value) {
        let [sub, sup] = &[sub, sup];
        let outcome = subtype(sub, sup);
        assert!(
            matches!(outcome, Ok(Some(_))),
            "{sub} <: {sup}: {outcome:?}"
        );
    }

    fn undecided(sub: Value, sup: Value) {
        let [sub, sup] = &[sub, sup];
        assert!(
            subtype(sub, sup).is_err(),
            "{sub} <: {sup} must stay undecided"
        );
    }

    #[test]
    fn number_is_not_integer_at_any_depth() {
        let number = json!({ "type": "number" });
        let integer = json!({ "type": "integer" });
        let wrap = |s: &Value| {
            [
                s.clone(),
                json!({ "type": "object", "required": ["a"], "properties": { "a": s } }),
                json!({ "type": "object", "properties": { "a": s } }),
                json!({ "type": "array", "items": s }),
                json!({ "type": "object", "additionalProperties": { "type": "array", "items": s } }),
            ]
        };
        for (sub, sup) in wrap(&number).into_iter().zip(wrap(&integer)) {
            refuted(sub.clone(), sup.clone());
            proved(sup, sub);
        }
    }

    #[test]
    fn numeric_inclusion_is_exact() {
        refuted(
            json!({ "type": "number", "minimum": 0 }),
            json!({ "type": "number", "minimum": 0, "multipleOf": 0.01 }),
        );
        refuted(json!({ "type": "number" }), json!({ "multipleOf": 0.25 }));
        refuted(json!({ "const": 1e-10 }), json!({ "multipleOf": 1 }));
        refuted(
            json!({ "const": 9_007_199_254_740_993i64 }),
            json!({ "maximum": 9_007_199_254_740_992i64 }),
        );
        refuted(
            json!({ "type": "integer", "minimum": 0, "maximum": 1000 }),
            json!({ "enum": [0, 1, 2, 3, 4, 500, 1000] }),
        );
        proved(json!({ "type": "integer" }), json!({ "multipleOf": 0.01 }));
        proved(json!({ "const": 1 }), json!({ "const": 1.0 }));
        proved(
            json!({ "type": "integer", "minimum": 1, "maximum": 3 }),
            json!({ "enum": [1, 2, 3] }),
        );
        proved(
            json!({ "multipleOf": 6, "type": "number" }),
            json!({ "type": "integer", "multipleOf": 3 }),
        );
    }

    #[test]
    fn witnesses_are_right_or_refused() {
        let witness = |schema: Value| {
            let expr = SchemaExpr::from_json_schema(&schema).unwrap();
            generate_witness(&expr, 4096)
        };
        for schema in [
            json!({ "type": "integer", "minimum": 1, "allOf": [{ "multipleOf": 2003 }, { "multipleOf": 2011 }] }),
            json!({ "type": "integer", "minimum": 1e20 }),
            json!({ "type": "number", "exclusiveMinimum": 0, "maximum": 1e-17 }),
            json!({
                "type": "object", "minProperties": 1,
                "allOf": [
                    { "properties": { "z": {} }, "additionalProperties": false },
                    { "properties": { "a": {} } }
                ]
            }),
            json!({ "oneOf": [{ "type": "integer" }, { "type": "number" }] }),
        ] {
            let expr = SchemaExpr::from_json_schema(&schema).unwrap();
            let value = generate_witness(&expr, 4096).unwrap().unwrap();
            assert!(
                ferrimock_verify::schema_witness::matches_schema_expr(&expr, &value),
                "{value} does not satisfy {schema}"
            );
        }
        assert_eq!(
            witness(json!({ "type": "integer", "exclusiveMinimum": 5, "exclusiveMaximum": 6 })),
            Ok(None)
        );
    }

    #[test]
    fn unresolved_and_unmodelled_schemas_accept_nothing_for_free() {
        for sup in [
            json!({ "$ref": "https://example.com/a.json" }),
            json!({ "$ref": "#/$defs/Missing" }),
            json!({ "minContains": 2 }),
            json!({ "dependencies": { "a": ["b"] } }),
            json!({ "items": [{ "type": "string" }] }),
            json!({ "format": "my-token" }),
        ] {
            undecided(json!({}), sup);
        }
        let external = json!({ "$ref": "https://example.com/a.json" });
        undecided(external.clone(), external);
    }

    #[test]
    fn formats_and_patterns_are_not_guessed() {
        refuted(
            json!({ "const": "nope" }),
            json!({ "type": "string", "format": "ipv6" }),
        );
        refuted(
            json!({ "const": "2026-02-30" }),
            json!({ "type": "string", "format": "date" }),
        );
        undecided(
            json!({ "const": "abc" }),
            json!({ "type": "string", "pattern": "^(?!abc)" }),
        );
        let digit = subtype(
            &json!({ "type": "string", "pattern": "^\\d$" }),
            &json!({ "type": "string", "pattern": "^[0-9]$" }),
        );
        assert!(!matches!(digit, Ok(Some(_))), "{digit:?}");
        let mailto = subtype(
            &json!({ "const": "mailto:a@example.com" }),
            &json!({ "type": "string", "format": "uri" }),
        );
        assert!(!matches!(mailto, Ok(Some(_))), "{mailto:?}");
        proved(
            json!({ "type": "string", "format": "ipv6" }),
            json!({ "type": "string", "pattern": "^[0-9a-fA-F:.]+$" }),
        );
    }

    #[test]
    fn a_schema_is_included_in_itself_however_it_is_written() {
        let mut nested = json!({ "type": "string" });
        for _ in 0..12 {
            nested = json!({ "type": "object", "required": ["a"], "properties": { "a": nested } });
        }
        let wide: serde_json::Map<String, Value> = (0..400)
            .map(|i| (format!("p{i}"), json!({ "type": "string" })))
            .collect();
        for schema in [
            json!({ "type": "string", "format": "my-token" }),
            json!({ "type": "object", "patternProperties": { "^x": { "type": "string" } } }),
            json!({
                "$defs": { "Node": { "properties": { "next": { "$ref": "#/$defs/Node" } } } },
                "$ref": "#/$defs/Node"
            }),
            nested,
            json!({ "type": "object", "properties": wide }),
        ] {
            proved(schema.clone(), schema);
        }
        // Same name, different definition.
        let changed = subtype(
            &json!({
                "$defs": { "Node": { "properties": { "next": { "$ref": "#/$defs/Node" } } } },
                "$ref": "#/$defs/Node"
            }),
            &json!({
                "$defs": { "Node": { "properties": {
                    "next": { "$ref": "#/$defs/Node" }, "v": { "type": "string", "format": "x" } } } },
                "$ref": "#/$defs/Node"
            }),
        );
        assert_ne!(changed, Ok(None));
    }

    fn api(request: &str, responses: &str, extra: &str) -> String {
        format!(
            "openapi: 3.1.0\ninfo: {{ title: T }}\npaths:\n  /x:\n    post:\n      operationId: x\n      \
             requestBody: {{ content: {{ application/json: {{ schema: {request} }} }} }}\n      \
             responses: {responses}\n{extra}"
        )
    }

    const OK: &str = "{ '200': { description: ok } }";
    const OBJECT: &str = "{ type: object }";

    fn diff(old: &str, new: &str) -> OpenApiDiff {
        let (old, _) = parse_openapi(old).unwrap();
        let (new, _) = parse_openapi(new).unwrap();
        diff_openapi_breaking(&old, &new, 4096)
    }

    fn request_diff(old: &str, new: &str) -> OpenApiDiff {
        diff(&api(old, OK, ""), &api(new, OK, ""))
    }

    fn response_diff(old: &str, new: &str) -> OpenApiDiff {
        diff(&api(OBJECT, old, ""), &api(OBJECT, new, ""))
    }

    #[test]
    fn number_to_integer_breaks_requests() {
        let body =
            |t: &str| format!("{{ type: object, properties: {{ amount: {{ type: {t} }} }} }}");
        assert_eq!(
            request_diff(&body("number"), &body("integer"))
                .changes
                .len(),
            1
        );
        let safe = request_diff(&body("integer"), &body("number"));
        assert!(
            safe.changes.is_empty() && safe.unchecked.is_empty(),
            "{safe:?}"
        );
        assert_eq!(safe.proofs.len(), 1);
    }

    #[test]
    fn keywords_the_reader_does_not_model_are_reported() {
        for (kind, keyword, rule) in [
            ("object", "patternProperties", "{ '^x': { type: string } }"),
            ("object", "dependentRequired", "{ a: [b] }"),
            ("object", "dependentSchemas", "{ a: { required: [b] } }"),
            ("object", "propertyNames", "{ pattern: '^a' }"),
            ("object", "if", "{ required: [a] }"),
            ("object", "unevaluatedProperties", "false"),
            ("object", "properties", "{ a: false }"),
            ("array", "prefixItems", "[ { type: string } ]"),
            ("array", "contains", "{ type: string }"),
            ("array", "uniqueItems", "true"),
            ("array", "items", "false"),
        ] {
            let out = request_diff(
                &format!("{{ type: {kind} }}"),
                &format!("{{ type: {kind}, {keyword}: {rule} }}"),
            );
            assert!(
                out.changes.is_empty() && out.proofs.is_empty(),
                "{keyword}: {out:?}"
            );
            assert!(
                out.unchecked.iter().any(|u| u.reason.contains(keyword)),
                "{keyword} is not named: {out:?}"
            );
        }
        for target in ["./o.yaml#/X", "#/components/schemas/Nope"] {
            for schema in [
                format!("{{ $ref: '{target}' }}"),
                format!("{{ type: object, properties: {{ a: {{ $ref: '{target}' }} }} }}"),
            ] {
                let out = request_diff(OBJECT, &schema);
                assert!(
                    out.proofs.is_empty() && !out.unchecked.is_empty(),
                    "{schema}: {out:?}"
                );
            }
        }
    }

    #[test]
    fn an_undecidable_schema_does_not_hide_other_changes() {
        let node = "components: { schemas: { Node: { type: object, properties: { next: { $ref: '#/components/schemas/Node' } } } } }";
        let gone = format!("  /gone: {{ get: {{ operationId: gone, responses: {{}} }} }}\n{node}");
        let recursive = "{ $ref: '#/components/schemas/Node' }";
        let out = diff(&api(recursive, OK, &gone), &api(recursive, OK, node));
        assert_eq!(out.changes.len(), 1, "{out:?}");
        assert!(out.changes[0].message.contains("was removed"));
        assert!(out.unchecked.is_empty(), "recursion is reflexive: {out:?}");

        let out = diff(
            &api("{ $ref: './a.yaml' }", OK, &gone),
            &api("{ $ref: './a.yaml' }", OK, node),
        );
        assert_eq!((out.changes.len(), out.unchecked.len()), (1, 1), "{out:?}");

        let password = "{ type: string, format: password }";
        assert_eq!(request_diff(password, password).proofs.len(), 1);
    }

    #[test]
    fn media_types_statuses_and_missing_schemas_are_compared() {
        let content = |media: &str, schema: &str| {
            format!("{{ '200': {{ content: {{ {media}: {{ schema: {schema} }} }} }} }}")
        };
        let json = content("application/json", "{ type: string }");
        let swapped = response_diff(&json, &content("application/xml", "{ type: string }"));
        assert_eq!(swapped.changes.len(), 2, "{swapped:?}");
        assert_eq!(
            response_diff(&json, "{ '200': { content: { application/json: {} } } }")
                .changes
                .len(),
            1
        );
        assert_eq!(
            response_diff(
                "{ default: { content: { application/json: { schema: { type: string } } } } }",
                "{ default: { content: { application/json: { schema: { type: string } } } }, '404': { content: { application/json: { schema: { type: integer } } } } }",
            )
            .changes
            .len(),
            1
        );
        assert_eq!(request_diff("{}", "{ type: string }").changes.len(), 1);
        assert_eq!(
            response_diff(
                "{ '200': { headers: { X-Rate: { required: true } } } }",
                "{ '200': { description: ok } }"
            )
            .changes
            .len(),
            1
        );
    }

    #[test]
    fn parameters_are_compared_as_they_are_sent() {
        let with = |params: &str| {
            format!(
                "openapi: 3.1.0\ninfo: {{ title: T }}\npaths:\n  /x:\n    get:\n      operationId: x\n      parameters: {params}\n      responses: {OK}\n"
            )
        };
        let header = |name: &str| {
            with(&format!(
                "[ {{ name: {name}, in: header, required: true, schema: {{ type: string }} }} ]"
            ))
        };
        let renamed = diff(&header("X-Id"), &header("x-id"));
        assert!(
            renamed.changes.is_empty() && renamed.unchecked.is_empty(),
            "{renamed:?}"
        );
        assert_eq!(
            diff(
                &with("[ { name: q, in: query } ]"),
                &with("[ { name: q, in: query, schema: { type: integer } } ]")
            )
            .changes
            .len(),
            1
        );
        let dropped = diff(&with("[ { name: q, in: query } ]"), &with("[]"));
        assert_eq!((dropped.changes.len(), dropped.unchecked.len()), (0, 1));
    }

    #[test]
    fn read_only_properties_are_not_demanded_of_requests() {
        let out = request_diff(
            OBJECT,
            "{ type: object, required: [id], properties: { id: { type: string, readOnly: true } } }",
        );
        assert!(out.changes.is_empty(), "{out:?}");
        assert!(out.unchecked[0].reason.contains("readOnly"), "{out:?}");
    }

    #[test]
    fn baseline_findings_carry_both_verdicts() {
        let out = check_openapi_baseline_str(
            &api("{ type: number }", OK, ""),
            &api("{ type: integer }", OK, "  /y: { get: { $ref: './y.yaml', operationId: y, requestBody: { $ref: './b.yaml' }, responses: {} } }"),
            &CheckConfig::default(),
        )
        .unwrap();
        assert!(out.findings.iter().any(|f| f.code == "V014"));
        assert!(
            out.findings.iter().any(|f| f.code == "U008"),
            "{:?}",
            out.findings
        );
    }

    struct Outcome {
        findings: Vec<CheckFinding>,
        proofs: Vec<Proof>,
        sampled: usize,
    }

    impl Outcome {
        fn codes(&self) -> Vec<&str> {
            self.findings.iter().map(|f| f.code.as_str()).collect()
        }

        fn message(&self, code: &str) -> &str {
            self.findings.iter().find(|f| f.code == code).map_or_else(
                || panic!("no {code} in {:?}", self.findings),
                |f| &f.message,
            )
        }
    }

    async fn load(mocks: &str) -> MockRegistry {
        let registry = MockRegistry::isolated();
        registry.load_yaml_str(mocks).await.unwrap();
        registry
    }

    fn table(spec: &str) -> Arc<OperationTable> {
        Arc::new(parse_openapi(spec).unwrap().0)
    }

    async fn contracts(mocks: &str, spec: Option<&str>) -> Outcome {
        let registry = load(mocks).await;
        let tables: Vec<_> = spec.into_iter().map(table).collect();
        let configs = [ferrimock::config::MockCollectionConfig::from_yaml(mocks).unwrap()];
        let out =
            check_response_contracts(&registry, &tables, &[], &configs, &CheckConfig::default());
        Outcome {
            findings: out.findings,
            proofs: out.proofs,
            sampled: out.sampled_ok_count,
        }
    }

    async fn coverage(mocks: &str, spec: &str) -> Outcome {
        let registry = load(mocks).await;
        let out = check_api_surface_completeness(
            &registry,
            &[table(spec)],
            &[],
            &[],
            &CheckConfig::default(),
        );
        Outcome {
            findings: out.findings,
            proofs: out.proofs,
            sampled: out.sampled_ok_count,
        }
    }

    fn get(url: &str, conditions: &str, response: &str) -> String {
        format!(
            "mocks:\n  - id: m\n{conditions}    match:\n      method: GET\n      url: {url}\n    response:\n      headers: {{ content-type: application/json }}\n      {response}\n"
        )
    }

    fn template(url: &str, text: &str) -> String {
        get(url, "", &format!("template: |\n        {text}"))
    }

    fn spec(path: &str, params: &str, schema: &str) -> String {
        format!(
            "openapi: 3.1.0\ninfo: {{ title: T }}\npaths:\n  {path}:\n    get:\n      operationId: op\n      parameters: {params}\n      \
             responses: {{ '200': {{ content: {{ application/json: {{ schema: {schema} }} }} }} }}\n"
        )
    }

    const TOTAL: &str =
        "{ type: object, required: [total], properties: { total: { type: integer } } }";
    const BODY: &str = "text: '{\"total\": 1}'";

    #[tokio::test]
    async fn fixed_responses_are_proved_and_templates_are_only_sampled() {
        let spec = spec("/x", "[]", TOTAL);
        let fixed = contracts(&get("/x", "", BODY), Some(&spec)).await;
        assert_eq!(
            (fixed.proofs.len(), fixed.sampled),
            (1, 0),
            "{:?}",
            fixed.findings
        );

        let sampled = contracts(&template("/x", "{\"total\": {{ 1 + 1 }}}"), Some(&spec)).await;
        assert!(sampled.proofs.is_empty() && sampled.sampled > 0);
    }

    #[tokio::test]
    async fn a_template_that_does_not_render_is_reported() {
        let spec = spec("/x", "[]", TOTAL);
        let out = contracts(
            &template("/x", "{\"total\": {{ query.total }}}"),
            Some(&spec),
        )
        .await;
        assert!(
            out.message("V011").contains("fails to render"),
            "{:?}",
            out.findings
        );
        assert!(out.codes().contains(&"V012"), "{:?}", out.findings);

        let out = contracts(
            &template("/x", "{\"total\": {{ nowhere.total }}}"),
            Some(&spec),
        )
        .await;
        assert!(out.codes().contains(&"U009"), "{:?}", out.findings);
        assert!(out.proofs.is_empty());
    }

    /// The pattern keeps `"` out and lets `%22` in, which a template reads as `"`.
    #[tokio::test]
    async fn a_capture_is_judged_by_what_it_decodes_to() {
        for (pattern, breaks) in [
            (r#"~^/x/(?P<id>[^/"\\]+)$"#, true),
            (r"~^/x/(?P<id>[a-z0-9]+)$", false),
        ] {
            let out = contracts(&template(pattern, "{\"id\": \"{{ captures.id }}\"}"), None).await;
            assert_eq!(
                out.codes().contains(&"V012"),
                breaks,
                "{pattern}: {:?}",
                out.findings
            );
        }
    }

    #[tokio::test]
    async fn a_long_capture_is_tried_too() {
        let params = "[ { name: id, in: path, required: true, schema: { type: string } } ]";
        let out = contracts(
            &template("/x/:id", "{\"id\": {{ captures.id | json_encode }}}"),
            Some(&spec(
                "/x/{id}",
                params,
                "{ type: object, properties: { id: { type: string, maxLength: 3 } } }",
            )),
        )
        .await;
        assert!(
            out.message("V011").contains("maxLength"),
            "{:?}",
            out.findings
        );
    }

    #[tokio::test]
    async fn schemas_with_unmodelled_parts_neither_pass_nor_fail_bodies() {
        for (schema, body) in [
            (
                "{ type: object, dependentRequired: { a: [b] } }",
                "{\"a\": 1}",
            ),
            ("{ $ref: './o.yaml#/X' }", "{\"a\": 1}"),
            (
                "{ type: object, patternProperties: { '^x-': { type: string } }, additionalProperties: false }",
                "{\"x-a\": \"s\"}",
            ),
        ] {
            let mock = get("/x", "", &format!("text: '{body}'"));
            let out = contracts(&mock, Some(&spec("/x", "[]", schema))).await;
            assert_eq!(out.codes(), ["U011"], "{schema}: {:?}", out.findings);
            assert!(out.proofs.is_empty());
        }
    }

    #[tokio::test]
    async fn recursive_schemas_are_evaluated_on_concrete_bodies() {
        let spec = spec("/x", "[]", "{ $ref: '#/components/schemas/Node' }")
            + "components: { schemas: { Node: { type: object, required: [v], properties: { v: { type: integer }, next: { $ref: '#/components/schemas/Node' } } } } }\n";
        let mock = |body: &str| get("/x", "", &format!("text: '{body}'"));
        let good = contracts(
            &mock("{\"v\": 1, \"next\": {\"v\": 2, \"next\": {\"v\": 3}}}"),
            Some(&spec),
        )
        .await;
        assert_eq!(good.proofs.len(), 1, "{:?}", good.findings);
        let bad = contracts(
            &mock("{\"v\": 1, \"next\": {\"v\": 2, \"next\": {}}}"),
            Some(&spec),
        )
        .await;
        assert_eq!(bad.codes(), ["V011"]);
    }

    #[tokio::test]
    async fn required_response_headers_are_checked() {
        let spec = "openapi: 3.1.0\ninfo: { title: T }\npaths:\n  /x:\n    get:\n      operationId: op\n      responses: { '200': { headers: { X-Rate: { required: true, schema: { type: integer } } }, content: { application/json: {} } } }\n";
        let out = contracts(&get("/x", "", BODY), Some(spec)).await;
        assert!(out.message("V011").contains("X-Rate"));
        let with = |value: &str| {
            get("/x", "", BODY).replace(
                "application/json }",
                &format!("application/json, x-rate: \"{value}\" }}"),
            )
        };
        assert_eq!(contracts(&with("5"), Some(spec)).await.proofs.len(), 1);
        assert_eq!(contracts(&with("soon"), Some(spec)).await.codes(), ["V011"]);
    }

    #[tokio::test]
    async fn a_response_answers_for_the_most_specific_operation() {
        let spec = "openapi: 3.1.0\ninfo: { title: T }\npaths:\n  /users/me:\n    get: { operationId: me, responses: { '200': { content: { application/json: { schema: { type: object, required: [email] } } } } } }\n  /users/{id}:\n    get: { operationId: getUser, parameters: [ { name: id, in: path, required: true, schema: { type: string } } ], responses: { '200': { content: { application/json: { schema: { type: object, required: [id] } } } } } }\n";
        let out = contracts(
            &get("/users/me", "", "text: '{\"email\": \"a@example.com\"}'"),
            Some(spec),
        )
        .await;
        assert!(out.findings.is_empty(), "{:?}", out.findings);
        assert_eq!(out.proofs.len(), 1);
    }

    #[tokio::test]
    async fn responses_that_are_not_in_the_definition_are_unchecked() {
        let spec = spec("/x", "[]", TOTAL);
        for mock in [
            "mocks:\n  - id: m\n    match: GET /x\n    patch:\n      jsonpath: { $.total: 1 }\n",
            "mocks:\n  - id: m\n    match: GET /x\n    response:\n      sse:\n        events: [{ data: hi }]\n",
            &get(r"'~^/x\b'", "", BODY),
        ] {
            let out = contracts(mock, Some(&spec)).await;
            assert_eq!(out.codes(), ["U011"], "{mock}: {:?}", out.findings);
        }
    }

    #[tokio::test]
    async fn state_responses_are_rendered_before_they_are_checked() {
        let params = "[ { name: id, in: path, required: true, schema: { type: string } } ]";
        let mock = |body: &str| {
            format!(
                "machines:\n  order:\n    states:\n      - name: draft\nmocks:\n  - id: m\n    match: GET /x/:id\n    machine: {{ name: order, key: \"{{{{ captures.id }}}}\" }}\n    responses:\n      draft:\n        status: 200\n        headers: {{ content-type: application/json }}\n        template: '{body}'\n"
            )
        };
        let spec = spec("/x/{id}", params, TOTAL);
        let good = contracts(
            &mock("{\"total\": {{ captures.id | length }}}"),
            Some(&spec),
        )
        .await;
        assert!(
            !good
                .findings
                .iter()
                .any(|f| f.subject.contains("responses.draft")),
            "{:?}",
            good.findings
        );
        assert!(good.sampled > 0);
        let bad = contracts(
            &mock("{\"total\": {{ captures.id | json_encode }}}"),
            Some(&spec),
        )
        .await;
        assert!(
            bad.findings
                .iter()
                .any(|f| f.code == "V011" && f.subject.contains("responses.draft")),
            "{:?}",
            bad.findings
        );
    }

    #[tokio::test]
    async fn injection_is_followed_through_the_template() {
        for text in [
            r#"{"n": "{{ captures.name }}"}"#,
            r#"{"n": "hi {{ captures.name }}"}"#,
            r#"{"n": "{{ captures["name"] }}"}"#,
            r#"{"n": "{{ captures.name | json_encode }}"}"#,
            r#"{"n": "{{ "a" ~ captures.name }}"}"#,
            r#"{% set v = captures.name %}{"n": "{{ v }}"}"#,
            r#"{% set v = captures.name | upper %}{% set w = v %}{"n": "{{ w }}"}"#,
            r#"{% if query.v %}{"n": "{{ captures.name }}"}{% else %}{"n": "x"}{% endif %}"#,
            r#"{% if query.v %}{"n": "x"}{% else %}{"n": "{{ captures.name }}"}{% endif %}"#,
            r#"{% if query.v == "deep" %}{"n": "{{ captures.name }}"}{% else %}{"n": "x"}{% endif %}"#,
            r#"{"n": "{{ query.q }}"}"#,
            r#"{"n": {{ query.q }}}"#,
            r#"{"n": "{{ body_json.name }}"}"#,
            r#"{"n": "{{ headers.agent }}"}"#,
        ] {
            let out = contracts(&template("/u/:name", text), None).await;
            assert!(out.codes().contains(&"V012"), "{text}: {:?}", out.findings);
            assert!(out.proofs.is_empty(), "{text}");
        }
    }

    #[tokio::test]
    async fn encoded_or_harmless_request_data_is_proved_safe() {
        for (url, text) in [
            ("/u/:name", r#"{"n": {{ captures.name | json_encode }}}"#),
            (
                "/u/:name",
                r#"{"n": {{ ("a" ~ captures.name) | json_encode }}}"#,
            ),
            (
                "/u/:name",
                r#"{% set v = "a" ~ captures.name %}{"n": {{ v | json_encode }}}"#,
            ),
            ("/u/:name", r#"{"n": {{ captures.name | length }}}"#),
            (
                r"'~^/u/(?P<name>[0-9a-f]+)$'",
                r#"{"n": "id-{{ captures.name }}"}"#,
            ),
            (
                r"'~^/u/(?P<name>[1-9][0-9]*)$'",
                r#"{"n": {{ captures.name }}}"#,
            ),
        ] {
            let out = contracts(&template(url, text), None).await;
            assert!(out.findings.is_empty(), "{text}: {:?}", out.findings);
            assert_eq!(out.proofs.len(), 1, "{text}");
        }
    }

    #[tokio::test]
    async fn flow_that_cannot_be_followed_is_undecided() {
        for text in [
            r#"{% filter upper %}{"n": 1}{% endfilter %}"#,
            r#"{"n": "{{ captures.name | truncate(length=0) }}"}"#,
        ] {
            let out = contracts(&template("/u/:name", text), None).await;
            assert!(out.codes().contains(&"U009"), "{text}: {:?}", out.findings);
            assert!(out.proofs.is_empty(), "{text}");
        }
    }

    #[tokio::test]
    async fn coverage_is_proved_only_for_every_request() {
        let id = |schema: &str| {
            spec(
                "/x/{id}",
                &format!("[ {{ name: id, in: path, required: true, schema: {schema} }} ]"),
                TOTAL,
            )
        };
        let query = spec(
            "/x",
            "[ { name: q, in: query, required: true, schema: { type: string } } ]",
            TOTAL,
        );
        let regex = |r: &str| get(&format!("'~{r}'"), "", BODY);
        let gated = |value: &str| {
            format!(
                "mocks:\n  - id: m\n    match:\n      method: GET\n      url: /x\n      query: {{ q: \"{value}\" }}\n    response: {{ {BODY} }}\n"
            )
        };
        for (mock, spec) in [
            (get("/x", "", BODY), spec("/x", "[]", TOTAL)),
            (get("/x/:id", "", BODY), id("{ type: string }")),
            (regex("^/x/(true|false)$"), id("{ type: boolean }")),
            (
                regex("^/x/[1-3]$"),
                id("{ type: integer, minimum: 1, maximum: 3 }"),
            ),
            (
                regex("^/x/[1-9][0-9]*$"),
                id("{ type: integer, minimum: 1 }"),
            ),
            (
                get("https://api.example.com/x", "", BODY),
                spec("/x", "[]", TOTAL),
            ),
            (gated("?"), query.clone()),
        ] {
            let out = coverage(&mock, &spec).await;
            assert!(out.findings.is_empty(), "{mock}: {:?}", out.findings);
            assert_eq!(out.proofs.len(), 1, "{mock}");
        }
        for (mock, spec) in [
            (regex("^/x/[0-9]+$"), id("{ type: integer }")),
            (get("/x", "    times: 1\n", BODY), spec("/x", "[]", TOTAL)),
            (get("/x", "    times: 3\n", BODY), spec("/x", "[]", TOTAL)),
            (gated("fixed"), query),
            (get("'exact:/x?a=1'", "", BODY), spec("/x", "[]", TOTAL)),
        ] {
            let out = coverage(&mock, &spec).await;
            assert_eq!(out.codes(), ["V010"], "{mock}: {:?}", out.findings);
            assert!(out.proofs.is_empty(), "{mock}");
        }
        let out = coverage(&regex(r"^/x\b"), &spec("/x", "[]", TOTAL)).await;
        assert_eq!(out.codes(), ["U006"], "{:?}", out.findings);
    }

    #[tokio::test]
    async fn a_served_backend_covers_its_own_document_wherever_it_is_mounted() {
        for base in [
            "/",
            "https://api.example.com/",
            "https://api.example.com/2.0",
        ] {
            let world = Arc::new(World::new());
            load_schema(
                &spec(
                    "/x/{id}",
                    "[ { name: id, in: path, required: true, schema: { type: string } } ]",
                    TOTAL,
                ),
                Path::new("x.openapi.yaml"),
                &world,
                false,
            )
            .unwrap();
            let registry = MockRegistry::with_world(world);
            registry
                .load_yaml_str(&format!(
                    "mocks:\n  - id: m\n    serve: rest\n    at: {base}\n"
                ))
                .await
                .unwrap();
            let report = Verifier::new(&registry).run();
            assert!(
                !report.findings.iter().any(|f| f.code == "V010"),
                "{base}: {}",
                report.render_text()
            );
            assert!(
                report.proofs.iter().any(|p| p.subject() == "GET /x/{id}"
                    && p.assumptions().iter().any(|a| a.contains("handlers"))),
                "{base}: {:?}",
                report.proofs
            );
        }
    }

    #[tokio::test]
    async fn body_gated_mocks_are_tried_on_more_than_one_body() {
        let spec = "openapi: 3.1.0\ninfo: { title: T }\npaths:\n  /e:\n    post:\n      operationId: e\n      requestBody: { required: true, content: { application/json: { schema: { type: object, required: [amount], properties: { amount: { type: integer } } } } } }\n      responses: { '200': { description: ok } }\n";
        let mock = |gate: &str| {
            format!(
                "mocks:\n  - id: m\n    match:\n      method: POST\n      url: /e\n      body: {{ {gate} }}\n    response:\n      text: ok\n"
            )
        };
        for amount in ["0", "1", "5"] {
            let out = coverage(&mock(&format!("$.amount: {amount}")), spec).await;
            assert_eq!(out.codes(), ["V010"], "{amount}: {:?}", out.findings);
        }
        let out = coverage(&mock("$.amount: '~.*'"), spec).await;
        assert!(out.proofs.is_empty(), "{:?}", out.proofs);
        assert!(!out.findings.is_empty());
    }

    async fn mcp(mock: &str) -> (Outcome, Outcome) {
        let manifest = r#"{"tools":[{"name":"weather",
            "inputSchema":{"type":"object","required":["city"],"properties":{"city":{"type":"string"}}},
            "outputSchema":{"type":"object","required":["t"],"properties":{"t":{"type":"number"}}}}]}"#;
        let manifest = Arc::new(serde_json::from_str(manifest).unwrap());
        let registry = load(mock).await;
        let config = CheckConfig::default();
        let a =
            check_api_surface_completeness(&registry, &[], &[Arc::clone(&manifest)], &[], &config);
        let b = check_response_contracts(&registry, &[], &[manifest], &[], &config);
        let pack = |out: ferrimock_verify::schema_witness::ContractProofOutput| Outcome {
            findings: out.findings,
            proofs: out.proofs,
            sampled: out.sampled_ok_count,
        };
        (pack(a), pack(b))
    }

    #[tokio::test]
    async fn mcp_calls_and_results_are_never_passed_in_silence() {
        let mock = |extra: &str, arguments: &str, body: &str| {
            format!(
                "mocks:\n  - id: m\n{extra}    match:\n      url: /mcp\n      mcp:\n        tool: weather\n{arguments}    response:\n      headers: {{ content-type: application/json }}\n      text: '{body}'\n"
            )
        };
        let good = r#"{"result":{"structuredContent":{"t":1}}}"#;
        let (calls, results) = mcp(&mock("", "", good)).await;
        assert_eq!(
            (calls.proofs.len(), results.proofs.len()),
            (1, 1),
            "{:?}",
            calls.findings
        );

        let (calls, _) = mcp(&mock(
            "",
            "        arguments:\n          city: \"\"\n",
            good,
        ))
        .await;
        assert_eq!(calls.codes(), ["V010"], "{:?}", calls.findings);
        let (calls, _) = mcp(&mock("    times: 1\n", "", good)).await;
        assert!(calls.codes().contains(&"V010"));

        let (_, results) = mcp(&mock("", "", "not json")).await;
        assert_eq!(results.codes(), ["U011"]);
        let (_, results) = mcp(&mock(
            "",
            "",
            r#"{"result":{"structuredContent":{"t":"x"}}}"#,
        ))
        .await;
        assert_eq!(results.codes(), ["V011"]);
        let (_, results) =
            mcp(&mock("", "", good).replace(&format!("text: '{good}'"), "file: ./missing.json"))
                .await;
        assert_eq!(results.codes(), ["U007"]);
    }

    fn user_world(default_error: &str) -> (Arc<World>, String) {
        let spec = format!(
            "openapi: 3.1.0\ninfo: {{ title: W }}\npaths:\n  /users/{{id}}:\n    parameters: [ {{ name: id, in: path, required: true, schema: {{ type: string }} }} ]\n    get:\n      operationId: g\n      responses:\n        '200': {{ content: {{ application/json: {{ schema: {{ $ref: '#/components/schemas/User' }} }} }} }}\n{default_error}\n    put:\n      operationId: p\n      requestBody: {{ content: {{ application/json: {{ schema: {{ $ref: '#/components/schemas/User' }} }} }} }}\n      responses:\n        '200': {{ content: {{ application/json: {{ schema: {{ $ref: '#/components/schemas/User' }} }} }} }}\ncomponents: {{ schemas: {{ User: {{ type: object, required: [id, age, code], properties: {{ id: {{ type: string }}, age: {{ type: integer, minimum: 0, maximum: 10 }}, role: {{ type: string, enum: [admin, member] }}, code: {{ type: string, maxLength: 3 }} }} }} }} }}\n"
        );
        let world = Arc::new(World::new());
        load_schema(&spec, Path::new("u.openapi.yaml"), &world, false).unwrap();
        (world, spec)
    }

    #[test]
    fn field_rules_have_to_stay_within_the_schema() {
        let run = |field: &str, rule: FieldRule| {
            let (world, _) = user_world("");
            let mut rules = FieldRules::default();
            rules.insert(
                RuleKey::Field {
                    entity: "User".into(),
                    field: field.into(),
                },
                rule,
            );
            world
                .configure(
                    &WorldSettings {
                        overrides: rules,
                        ..WorldSettings::default()
                    },
                    Path::new("w.yaml"),
                )
                .unwrap();
            let out = ferrimock_verify::world_check::check_world_consistency(&world, &[], &[]);
            let conflicts = out.findings.iter().filter(|f| f.code == "V022").count();
            let proofs = out
                .proofs
                .iter()
                .filter(|p| p.claim().contains("rule can produce"))
                .count();
            (conflicts, proofs)
        };
        let range = |min, max| FieldRule::Number {
            float: false,
            min: Some(min),
            max: Some(max),
        };
        for (field, rule) in [
            ("age", range(0.0, 1000.0)),
            ("age", FieldRule::OneOf(vec!["abc".into()])),
            ("code", FieldRule::OneOf(vec!["toolong".into()])),
            ("role", FieldRule::Pattern("^(admin|root)$".into())),
        ] {
            assert_eq!(run(field, rule.clone()), (1, 0), "{field}: {rule:?}");
        }
        for (field, rule) in [
            ("age", range(1.0, 9.0)),
            ("code", FieldRule::OneOf(vec!["ab".into()])),
            ("role", FieldRule::Pattern("^admin$".into())),
        ] {
            assert_eq!(run(field, rule.clone()), (0, 1), "{field}: {rule:?}");
        }
    }

    #[test]
    fn behaviour_conflicts_cover_default_responses_and_name_the_document() {
        let json_error =
            "        default: { content: { application/json: { schema: { type: object } } } }";
        let (world, spec) = user_world(json_error);
        let behaviour = Behaviour {
            problem_json: true,
            validate: ValidationMode::Strict,
            ..Behaviour::none()
        };
        let one = table(&spec);
        let check = |tables: &[Arc<OperationTable>]| {
            ferrimock_verify::world_check::check_world_consistency(&world, tables, &[behaviour])
                .findings
                .into_iter()
                .filter(|f| f.subject.contains("problem_json"))
                .map(|f| f.code)
                .collect::<Vec<_>>()
        };
        assert_eq!(check(&[Arc::clone(&one)]), ["V023"]);
        let other = table("openapi: 3.1.0\ninfo: { title: O }\npaths: {}\n");
        assert_eq!(check(&[one, other]), ["U012"]);
    }

    #[tokio::test]
    async fn updating_a_soft_deleted_record_answers_gone() {
        let (world, _) = user_world("");
        let registry = MockRegistry::with_world(world);
        registry
            .load_yaml_str(
                "mocks:\n  - id: m\n    serve: rest\n    at: /\n    behaviour: { soft_delete: true }\n",
            )
            .await
            .unwrap();
        let store = registry.world().store();
        let record = store
            .list(
                "User",
                &ferrimock::core::world::algebra::Selection::default(),
            )
            .unwrap()
            .records
            .remove(0);
        let key = record.key.clone();
        store
            .apply_if(
                "User",
                ferrimock::core::world::algebra::Mutation::Remove { key: key.clone() },
                |_| true,
            )
            .unwrap();
        let put = registry.get_mock("m#p").unwrap();
        let BodySource::Handler { handler, .. } = &put.response.body else {
            panic!("a served operation is a handler");
        };
        let mut context = ferrimock::types::RequestContext::new();
        context.method = "PUT".to_string();
        context.path = format!("/users/{key}");
        context.captures.insert("id".to_string(), key.to_string());
        context.body = Some("{\"code\": \"a\", \"age\": 1}".to_string());
        context.body_json = Some(json!({ "code": "a", "age": 1 }));
        let answer = handler(context).await.unwrap();
        assert_eq!(answer.status, Some(StatusCode::GONE));
    }
}

/// A form is tried out: a mock behind another form is reached, and one behind
/// everything is not.
#[tokio::test]
async fn mocks_for_forms_are_reached_by_forms() {
    let api = |body: &'static str| async move {
        let registry = MockRegistry::isolated();
        registry.load_yaml_str(body).await.unwrap();
        ferrimock_verify::lattice::verify_routing(&registry, &CheckConfig::default())
            .findings
            .iter()
            .map(|f| (f.code.clone(), f.subject.clone()))
            .collect::<Vec<_>>()
    };
    let fine = api("
mocks:
  - id: large
    priority: 120
    match: { method: POST, url: /avatar, files: { avatar: { min_size: 5MB } } }
    response: { status: 413 }
  - id: image
    match: { method: POST, url: /avatar, files: { '~^ava': { type: 'image/*' } } }
    response: { status: 201 }
  - id: anything-else
    priority: 50
    match: POST /avatar
    response: { status: 415 }
  - id: by-password
    match: { method: POST, url: /token, form: { grant_type: password, user: '~^[a-z]+$' } }
    response: { status: 200 }
  - id: by-code
    match: { method: POST, url: /token, form: { grant_type: code } }
    response: { status: 200 }
  - id: any-operation
    match: { url: /graphql, graphql: { query: '~.*' } }
    response: { status: 200 }
")
    .await;
    assert!(fine.is_empty(), "{fine:?}");
    let dead = api("
mocks:
  - id: all
    priority: 120
    match: POST /avatar
    response: { status: 200 }
  - id: image
    match: { method: POST, url: /avatar, files: { avatar: true } }
    response: { status: 201 }
  - id: note
    match: { method: POST, url: /note, form: { text: '*' } }
    response: { status: 200 }
  - id: note-of-a-user
    match: { method: POST, url: /note, form: { user: '*' } }
    response: { status: 200 }
")
    .await;
    assert_eq!(
        dead,
        [
            ("V002".to_string(), "image".to_string()),
            ("V004".to_string(), "note <> note-of-a-user".to_string())
        ]
    );
}
