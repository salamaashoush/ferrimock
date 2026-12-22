//! JSON Schema inclusion and witnesses, API surface coverage, response
//! contracts, template data flow and OpenAPI breaking changes.
//!
//! Every check here has three outcomes. A proof is a derivation, an empty
//! automaton or an exhausted finite set; a violation carries a value or request
//! that was evaluated; everything else is reported as unchecked.

use crate::evidence::Proof;
use crate::verdict::{CheckCategory, CheckFinding, DiagnosticSeverity, FindingVerdict};

mod contract;
mod coverage;
mod decimal;
mod diff;
mod expr;
mod search;
mod strings;
mod subtype;
mod template_expr;
mod template_flow;
mod wire;

pub use contract::check_response_contracts;
pub use coverage::check_api_surface_completeness;
pub use decimal::Decimal;
pub use diff::{
    BreakingChange, ChangeLocation, OpenApiDiff, UncheckedChange, breaking_changes_to_findings,
    check_openapi_baseline, check_openapi_baseline_str, diff_openapi_breaking,
};
pub use expr::{AdditionalExpr, Bound, SchemaExpr, TypeMask, evaluate, matches_schema_expr};
pub use subtype::{
    SubtypeVerdict, check_json_schema_subtype, check_subtype, decide_subtype, generate_witness,
};

/// Output of the contract checks.
#[derive(Debug, Default)]
pub struct ContractProofOutput {
    pub findings: Vec<CheckFinding>,
    pub proofs: Vec<Proof>,
    /// Rendered samples that met their contract. Evidence about those samples
    /// only.
    pub sampled_ok_count: usize,
}

fn unchecked(
    code: &str,
    rule: &str,
    subject: impl Into<String>,
    message: impl Into<String>,
) -> CheckFinding {
    CheckFinding {
        code: code.to_string(),
        rule: rule.to_string(),
        category: CheckCategory::Contract,
        severity: DiagnosticSeverity::Info,
        verdict: FindingVerdict::Unchecked,
        subject: subject.into(),
        message: message.into(),
        location: None,
        fix_hint: None,
        counterexample: None,
    }
}

fn violated(
    code: &str,
    rule: &str,
    severity: DiagnosticSeverity,
    subject: impl Into<String>,
    message: impl Into<String>,
) -> CheckFinding {
    CheckFinding {
        severity,
        verdict: FindingVerdict::Violated,
        ..unchecked(code, rule, subject, message)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::sync::Arc;

    use super::expr::MAX_SCHEMA_DEPTH;
    use super::*;
    use crate::verdict::{CheckConfig, UncheckedReason};
    use ferrimock::engine::MockRegistry;
    use ferrimock::spec::infer::openapi::parse_openapi;
    use ferrimock::types::{
        BodySource, HeaderMatcher, MockDefinition, RequestMatcher, ResponseGenerator, SmallVec,
        UrlPattern,
    };
    use http::header::HeaderName;
    use http::{Method, StatusCode};
    use serde_json::{Map as JsonMap, Value as JsonValue, json};

    fn mock_def(id: &str, req: RequestMatcher, body: BodySource) -> MockDefinition {
        MockDefinition {
            id: id.into(),
            priority: 100,
            request: req,
            response: ResponseGenerator::new(StatusCode::OK, body)
                .with_header("content-type", "application/json"),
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

    #[test]
    fn narrow_float_interval_produces_exact_witness() {
        // sub = (0.01, 0.03), sup = (0.01, 0.02] -> witness MUST be in (0.02, 0.03)
        let sub = SchemaExpr::from_json_schema(&json!({
            "type": "number",
            "exclusiveMinimum": 0.01,
            "exclusiveMaximum": 0.03
        }))
        .unwrap();
        let sup = SchemaExpr::from_json_schema(&json!({
            "type": "number",
            "exclusiveMinimum": 0.01,
            "maximum": 0.02
        }))
        .unwrap();

        let witness = check_subtype(&sub, &sup, 4096).unwrap().expect(
            "narrow float interval difference must produce a concrete witness, not Ok(None)",
        );
        let f = witness.as_f64().expect("witness must be numeric");
        assert!(
            f > 0.02 && f < 0.03,
            "expected witness in (0.02, 0.03), got {f}"
        );
    }

    #[test]
    fn tighter_bounds_kept_when_both_inclusive_and_exclusive_present() {
        let s = SchemaExpr::from_json_schema(&json!({
            "type": "number",
            "minimum": 10.0,
            "exclusiveMinimum": 5.0,
            "maximum": 12.0,
            "exclusiveMaximum": 20.0
        }))
        .unwrap();
        // Tighter bounds are [10.0, 12.0] — value 7.0 MUST be rejected!
        assert!(!matches_schema_expr(&s, &json!(7.0)));
        assert!(matches_schema_expr(&s, &json!(10.0)));
        assert!(matches_schema_expr(&s, &json!(12.0)));
        assert!(!matches_schema_expr(&s, &json!(15.0)));
    }

    #[test]
    fn depth_cap_and_ref_cycle_return_unchecked_never_proved() {
        // Cyclic $ref in raw JSON Schema
        let cyclic = json!({
            "$defs": {
                "Node": {
                    "type": "object",
                    "properties": {
                        "next": { "$ref": "#/$defs/Node" }
                    }
                }
            },
            "$ref": "#/$defs/Node"
        });
        let err = SchemaExpr::from_json_schema(&cyclic).unwrap_err();
        assert!(
            matches!(err, UncheckedReason::BudgetExhausted { .. }),
            "cyclic $ref must return BudgetExhausted, got {err:?}"
        );

        // Exceeding MAX_SCHEMA_DEPTH during lowering
        let mut deep = json!({ "type": "string" });
        for _ in 0..=MAX_SCHEMA_DEPTH {
            deep = json!({
                "type": "object",
                "properties": { "child": deep }
            });
        }
        let err_deep = SchemaExpr::from_json_schema(&deep).unwrap_err();
        assert!(
            matches!(err_deep, UncheckedReason::BudgetExhausted { .. }),
            "deep schema must return BudgetExhausted, got {err_deep:?}"
        );

        // Exceeding MAX_SCHEMA_DEPTH inside solve_expr
        let mut deep_expr = SchemaExpr::Types(TypeMask::STRING);
        for _ in 0..=MAX_SCHEMA_DEPTH {
            deep_expr = SchemaExpr::AnyOf(vec![deep_expr]);
        }
        let err_solve = generate_witness(&deep_expr, 4096).unwrap_err();
        assert!(
            matches!(err_solve, UncheckedReason::BudgetExhausted { .. }),
            "solve_expr depth cap must return BudgetExhausted, got {err_solve:?}"
        );

        // #/components/schemas/<Name> resolution
        let comp = json!({
            "components": {
                "schemas": {
                    "Status": { "type": "string", "const": "active" }
                }
            },
            "$ref": "#/components/schemas/Status"
        });
        let expr = SchemaExpr::from_json_schema(&comp).unwrap();
        assert_eq!(
            generate_witness(&expr, 4096).unwrap(),
            Some(json!("active"))
        );
    }

    #[test]
    fn unsupported_draft_2020_12_keywords_return_unchecked() {
        for kw in [
            "patternProperties",
            "dependentRequired",
            "dependentSchemas",
            "if",
            "then",
            "else",
            "prefixItems",
            "contains",
            "propertyNames",
        ] {
            let mut map = JsonMap::new();
            map.insert(kw.to_string(), json!({}));
            let err = SchemaExpr::from_json_schema(&JsonValue::Object(map)).unwrap_err();
            assert_eq!(err, UncheckedReason::UnsupportedSchemaKeyword(kw));
        }
    }

    #[test]
    fn multi_negation_object_and_not_const_produce_valid_witnesses() {
        // sub: { type: object, required: [k], properties: { k: { type: integer } } }
        // sup: anyOf([ { k: const 0 }, { k: const 1 } ])
        // sub ∧ ¬sup = sub ∧ ¬Obj1 ∧ ¬Obj2 -> must produce integer k not in {0, 1}!
        let sub = SchemaExpr::from_json_schema(&json!({
            "type": "object",
            "required": ["k"],
            "properties": {
                "k": { "type": "integer", "minimum": 0, "maximum": 5 }
            }
        }))
        .unwrap();
        let sup = SchemaExpr::from_json_schema(&json!({
            "anyOf": [
                {
                    "type": "object",
                    "required": ["k"],
                    "properties": { "k": { "const": 0 } }
                },
                {
                    "type": "object",
                    "required": ["k"],
                    "properties": { "k": { "const": 1 } }
                }
            ]
        }))
        .unwrap();
        let w = check_subtype(&sub, &sup, 4096)
            .unwrap()
            .expect("multi-negation object must produce witness");
        let k_val = w.get("k").and_then(JsonValue::as_i64).unwrap();
        assert!((2..=5).contains(&k_val), "expected k in 2..=5, got {k_val}");

        // Not(Const(Object))
        let not_const_sup = SchemaExpr::from_json_schema(&json!({
            "const": { "k": 0 }
        }))
        .unwrap();
        let w2 = check_subtype(&sub, &not_const_sup, 4096)
            .unwrap()
            .expect("Not(Const(object)) must produce distinct witness");
        assert_ne!(w2, json!({ "k": 0 }));
    }

    #[test]
    fn format_uuid_is_not_falsely_proved_subtype_and_unknown_neg_format_is_unchecked() {
        let plain_str = SchemaExpr::from_json_schema(&json!({ "type": "string" })).unwrap();
        let uuid_str =
            SchemaExpr::from_json_schema(&json!({ "type": "string", "format": "uuid" })).unwrap();

        let w = check_subtype(&plain_str, &uuid_str, 4096)
            .unwrap()
            .expect("type:string MUST NOT be proved subtype of format:uuid");
        assert!(w.is_string());
        assert!(!matches_schema_expr(&uuid_str, &w));

        // Reverse direction: uuid IS a subtype of plain string!
        assert_eq!(check_subtype(&uuid_str, &plain_str, 4096).unwrap(), None);

        // Unknown custom format under negation MUST return UnsupportedSchemaKeyword("format")
        let custom_fmt = SchemaExpr::from_json_schema(&json!({
            "type": "string",
            "format": "my-custom-token"
        }))
        .unwrap();
        assert_eq!(
            check_subtype(&plain_str, &custom_fmt, 4096).unwrap_err(),
            UncheckedReason::UnsupportedSchemaKeyword("format")
        );
    }

    #[test]
    fn header_gated_mock_does_not_prove_openapi_completeness() {
        let spec = r#"
openapi: 3.1.0
info: { title: Users }
paths:
  /users:
    get:
      operationId: listUsers
      responses:
        "200":
          content:
            application/json:
              schema: { type: array }
"#;
        let (table, _) = parse_openapi(spec).unwrap();
        let registry = MockRegistry::isolated();
        let mut req = RequestMatcher {
            methods: SmallVec::from_vec(vec![Method::GET]),
            url_patterns: SmallVec::from_vec(vec![UrlPattern::exact("/users")]),
            ..RequestMatcher::default()
        };
        req.header_matchers.push(HeaderMatcher::exact(
            HeaderName::from_static("x-admin"),
            "secret",
        ));
        registry.add_mock(mock_def("admin-only-users", req, BodySource::inline("[]")));

        let out = check_api_surface_completeness(
            &registry,
            &[Arc::new(table)],
            &[],
            &[],
            &CheckConfig::default(),
        );
        assert_eq!(
            out.proofs.len(),
            0,
            "header-gated mock must NOT prove 100% coverage of GET /users"
        );
        assert!(
            out.findings
                .iter()
                .any(|f| f.code == "V010" && f.subject.contains("GET /users")),
            "expected V010 incomplete coverage for header-gated mock: {:?}",
            out.findings
        );
    }

    #[test]
    fn tera_whitespace_control_branches_and_escape_filter_checked() {
        let spec = r#"
openapi: 3.1.0
info: { title: Orders }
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
"#;
        let (table, _) = parse_openapi(spec).unwrap();
        let registry = MockRegistry::isolated();

        // 1. Whitespace-control `{%- if ... -%}` inline inside JSON wrapper!
        let req1 = RequestMatcher {
            methods: SmallVec::from_vec(vec![Method::GET]),
            url_patterns: SmallVec::from_vec(vec![UrlPattern::exact("/orders/ws")]),
            ..RequestMatcher::default()
        };
        registry.add_mock(mock_def(
            "ws-branch-drift",
            req1,
            BodySource::template(
                r#"{"id": "1", {%- if query.bad -%}"total": "not-an-int"{%- else -%}"total": 42{%- endif -%}}"#,
            ),
        ));

        // 2. HTML `| escape` is NOT JSON-safe for quoted captures containing `\`!
        let req2 = RequestMatcher {
            methods: SmallVec::from_vec(vec![Method::GET]),
            url_patterns: SmallVec::from_vec(vec![
                UrlPattern::path_pattern("/orders/:id").unwrap(),
            ]),
            ..RequestMatcher::default()
        };
        registry.add_mock(mock_def(
            "html-escape-not-json-safe",
            req2,
            BodySource::template(r#"{"id": "{{ captures.id | escape }}", "total": 10}"#),
        ));

        let out = check_response_contracts(
            &registry,
            &[Arc::new(table)],
            &[],
            &[],
            &CheckConfig::default(),
        );
        assert!(
            out.findings
                .iter()
                .any(|f| f.code == "V011" && f.subject.contains("ws-branch-drift")),
            "expected V011 on whitespace-control Tera branch: {:?}",
            out.findings
        );
        assert!(
            out.findings
                .iter()
                .any(|f| f.code == "V012" && f.subject.contains("html-escape-not-json-safe")),
            "HTML `| escape` must NOT suppress V012 capture JSON injection: {:?}",
            out.findings
        );
    }

    #[test]
    fn diff_openapi_breaking_ignores_param_rename_and_catches_new_reqs_and_statuses() {
        let v1_yaml = r#"
openapi: 3.1.0
info: { title: API v1 }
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
              schema: { type: object }
"#;
        let v2_renamed_yaml = r#"
openapi: 3.1.0
info: { title: API v2 }
paths:
  /users/{userId}:
    get:
      operationId: getUser
      parameters:
        - name: userId
          in: path
          required: true
          schema: { type: string }
      responses:
        "200":
          content:
            application/json:
              schema: { type: object }
"#;
        let (v1, _) = parse_openapi(v1_yaml).unwrap();
        let (v2_renamed, _) = parse_openapi(v2_renamed_yaml).unwrap();
        let changes = diff_openapi_breaking(&v1, &v2_renamed, 4096).changes;
        assert!(
            changes.is_empty(),
            "renaming {{id}} -> {{userId}} must NOT be a breaking change: {changes:?}"
        );

        // Now test narrowed parameter schema + newly added response status code + self_verified: false
        let v2_narrowed_yaml = r#"
openapi: 3.1.0
info: { title: API v2 }
paths:
  /users/{userId}:
    get:
      operationId: getUser
      parameters:
        - name: userId
          in: path
          required: true
          schema: { type: string, pattern: "^[0-9]+$" }
      responses:
        "200":
          content:
            application/json:
              schema: { type: object }
        "418":
          content:
            application/json:
              schema: { type: object }
"#;
        let (v2_narrowed, _) = parse_openapi(v2_narrowed_yaml).unwrap();
        let breaking = diff_openapi_breaking(&v1, &v2_narrowed, 4096).changes;
        assert!(
            breaking
                .iter()
                .any(|b| b.message.contains("parameter narrowing")),
            "expected narrowed path param breaking change: {breaking:?}"
        );
        assert!(
            breaking
                .iter()
                .any(|b| b.message.contains("was added in v2")),
            "expected newly added 418 response status breaking change: {breaking:?}"
        );
        let findings = breaking_changes_to_findings(breaking);
        for f in &findings {
            if let Some(ref cx) = f.counterexample {
                assert!(
                    !cx.self_verified,
                    "static schema-diff findings must set self_verified: false"
                );
            }
        }
    }
}
