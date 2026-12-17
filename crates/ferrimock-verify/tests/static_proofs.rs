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
        once: false,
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
    first.once = true;
    let second = base_mock("second-steady", 50, req_get(UrlPattern::exact("/api/status")));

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
fn globset_mcp_uri_shadowing_and_scope_partitioning() {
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

    // Distinct scope mock should NOT be shadowed by default-scope mock!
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
    assert!(
        !report
            .findings
            .iter()
            .any(|f| f.rule == "shadowed-mock" && f.subject == "scoped-other"),
        "mocks in distinct scopes must not shadow each other"
    );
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
    let cx = amb.counterexample.as_ref().expect("expected ambiguity witness");
    assert!(cx.self_verified, "ambiguity witness must be Cedar self-verified");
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
    r6.header_matchers.push(
        HeaderMatcher::regex(HeaderName::from_static("authorization"), r"^Bearer ").unwrap(),
    );
    r6.header_matchers.push(
        HeaderMatcher::regex(HeaderName::from_static("authorization"), r"^Basic ").unwrap(),
    );
    registry.add_mock(base_mock("unsat-6-header-regex", 100, r6));

    // 7. HostMatcher vs `Host` header contradiction
    let mut r7 = req_get(UrlPattern::exact("/api/host"));
    r7.host = Some(HostMatcher::exact("api.alpha.com"));
    r7.header_matchers
        .push(HeaderMatcher::exact(HeaderName::from_static("host"), "api.beta.com"));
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
            report
                .findings
                .iter()
                .any(|f| f.code == "V001" && f.rule == "unsatisfiable-matcher" && f.subject == expected_id),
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
        incomplete
            .iter()
            .any(|f| f.subject.contains("/users/{id}") && f.counterexample.as_ref().is_some_and(|c| c.self_verified)),
        "expected OpenAPI path regex gap witness for /users/{{id}}: {incomplete:?}"
    );
    assert!(
        incomplete
            .iter()
            .any(|f| f.subject.contains("BankEvent") && f.counterexample.as_ref().is_some_and(|c| c.self_verified)),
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
        report
            .findings
            .iter()
            .any(|f| f.code == "V012" && f.rule == "template-json-injection" && f.subject.contains("order-template-inj")),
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
        report
            .findings
            .iter()
            .any(|f| f.code == "V013" && f.rule == "envelope-hijack" && f.subject == "health-envelope-hijack"),
        "expected V013 envelope hijack warning: {}",
        report.render_text()
    );
    assert!(
        report
            .findings
            .iter()
            .any(|f| f.code == "U001" && f.verdict == FindingVerdict::Unchecked && f.subject == "dynamic-opaque-handler"),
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

    let changes = diff_openapi_breaking(&v1, &v2, 4096).unwrap();
    assert_eq!(changes.len(), 2, "expected 1 request narrowing + 1 response widening: {changes:?}");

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
    assert_eq!(resp_w.get("status").and_then(Value::as_str), Some("pending_review"));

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
    let safe_changes = diff_openapi_breaking(&v1, &v2_safe, 4096).unwrap();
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
    let s_sub = SchemaExpr::from_json_schema(&json!({ "type": "string", "pattern": "^[a-z0-9]+$" })).unwrap();
    let s_sup = SchemaExpr::from_json_schema(&json!({ "type": "string", "pattern": "^[0-9]+$" })).unwrap();
    let w = check_subtype(&s_sub, &s_sup, 4096).unwrap().unwrap();
    assert!(w.as_str().is_some_and(|s| s.chars().all(|c| c.is_ascii_lowercase())));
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
            .any(|f| f.code == "V024" && (f.subject.contains("NodeA") || f.subject.contains("NodeB")))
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
    assert_eq!(sarif["runs"][0]["tool"]["driver"]["name"], "ferrimock-verify");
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

    // 4. All 4 `--export-repro` formats
    let curl = export_repro(&strict_report, ReproFormat::Curl, Some("http://localhost:3000"));
    assert!(curl.starts_with("#!/usr/bin/env bash"));
    assert!(curl.contains("curl -sS -X 'GET'"));
    assert!(curl.contains("http://localhost:3000/items/"));

    let vitest = export_repro(&strict_report, ReproFormat::Vitest, Some("http://localhost:3000"));
    assert!(vitest.contains("import { setupServer } from 'ferrimock/node';"));
    assert!(vitest.contains("describe('ferrimock-verify counterexamples'"));
    assert!(vitest.contains("fetch("));

    let rust = export_repro(&strict_report, ReproFormat::Rust, None);
    assert!(rust.contains("#[tokio::test]"));
    assert!(rust.contains("MockRequest::new"));

    let har_str = export_repro(&strict_report, ReproFormat::Har, Some("http://localhost:3000"));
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
            regex::Regex::new(r"^wss://ws\.beta\.com/stream/[0-9]+$").unwrap(),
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
