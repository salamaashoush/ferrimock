//! Algebraic consistency verification for `ferrimock::core::World`,
//! `EntityGraph`, `world.fields` overrides, `State::empty` lifecycles,
//! `behaviour` + `validate: strict` interactions, and cascade-delete cycles.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;

use ferrimock::config::serve::Behaviour;
use ferrimock::core::World;
use ferrimock::core::world::model::{
    Cardinality, EntityGraph, EntityType, FieldDef, Lifecycle, Scalar, ScalarKind, ValueSpec,
};
use ferrimock::core::world::overrides::{FieldRule, FieldRules, RuleKey};
use ferrimock::spec::infer::openapi::document::{Operation, OperationTable, StatusPattern};
use serde_json::Value as JsonValue;

use crate::evidence::Proof;
use crate::schema_witness::{
    Bound, Decimal, SchemaExpr, SubtypeVerdict, TypeMask, decide_subtype, generate_witness,
};
use crate::sfa::{DEFAULT_MAX_DFA_STATES, Sfa};
use crate::verdict::{CheckCategory, CheckFinding, DiagnosticSeverity, FindingVerdict};

/// Output of World algebraic consistency checks.
#[derive(Debug, Default)]
pub struct WorldProofOutput {
    pub findings: Vec<CheckFinding>,
    pub proofs: Vec<Proof>,
}

fn undecided(subject: impl Into<String>, message: impl Into<String>) -> CheckFinding {
    CheckFinding {
        code: "U012".to_string(),
        rule: "unchecked-world".to_string(),
        category: CheckCategory::World,
        severity: DiagnosticSeverity::Info,
        verdict: FindingVerdict::Unchecked,
        subject: subject.into(),
        message: message.into(),
        location: None,
        fix_hint: None,
        counterexample: None,
    }
}

/// Run all World / EntityGraph / Serve algebraic consistency checks.
#[must_use]
pub fn check_world_consistency(
    world: &World,
    openapi_tables: &[Arc<OperationTable>],
    serve_behaviours: &[Behaviour],
) -> WorldProofOutput {
    let mut output = WorldProofOutput::default();
    let graph = world.graph();
    let contributions = world.contributions();
    let rules = world.field_rules();

    // 1. Merged OpenAPI + GraphQL (multi-schema) field type & nullability conflicts
    check_merged_schema_conflicts(&contributions, &mut output);

    // 2. `State::empty` clearing a field declared `required: true, nullable: false`
    check_lifecycle_state_empty(&graph, &mut output);

    // 3. Contradictory `world.fields` constraints (`min > max`, `one_of` outside enum, etc.)
    check_field_constraints(&graph, &contributions, &rules, &mut output);

    // 4. `behaviour` contradictions against strict OpenAPI contracts
    check_serve_behaviour_contradictions(serve_behaviours, openapi_tables, &mut output);

    // 5. Non-nullable self-relations & cascade-delete cycles
    check_relation_and_cascade_cycles(&graph, world.cascade_delete(), &mut output);

    output
}

// ----------------------------------------------------------------------------
// 1. Multi-Schema Field Type / Nullability Conflicts (V020)
// ----------------------------------------------------------------------------

fn check_merged_schema_conflicts(
    contributions: &[(PathBuf, EntityGraph)],
    output: &mut WorldProofOutput,
) {
    if contributions.len() < 2 {
        return;
    }

    for i in 0..contributions.len() {
        let Some((path_a, graph_a)) = contributions.get(i) else {
            continue;
        };
        for j in (i + 1)..contributions.len() {
            let Some((path_b, graph_b)) = contributions.get(j) else {
                continue;
            };

            for entity_a in graph_a.entities() {
                let Some(entity_b) = graph_b.get(entity_a.name.as_str()) else {
                    continue;
                };
                let mut agreeing: Vec<(&FieldDef, &FieldDef)> = Vec::new();
                for field_a in &entity_a.fields {
                    let Some(field_b) = entity_b.field(field_a.name.as_str()) else {
                        continue;
                    };
                    if !is_comparable(&field_a.value, &field_b.value) {
                        output.findings.push(undecided(
                            format!("{}.{}", entity_a.name, field_a.name),
                            format!(
                                "whether `{}` and `{}` agree on `{}.{}` is undecided: a templated field has no declared shape",
                                path_a.display(),
                                path_b.display(),
                                entity_a.name,
                                field_a.name
                            ),
                        ));
                        continue;
                    }

                    if let Some(reason) = describe_field_conflict(field_a, field_b) {
                        output.findings.push(CheckFinding {
                            code: "V020".to_string(),
                            rule: "world-schema-conflict".to_string(),
                            category: CheckCategory::World,
                            severity: DiagnosticSeverity::Error,
                            verdict: FindingVerdict::Violated,
                            subject: format!("{}.{}", entity_a.name, field_a.name),
                            message: format!(
                                "merged schemas `{}` and `{}` disagree on `{}.{}`: {reason}",
                                path_a.display(),
                                path_b.display(),
                                entity_a.name,
                                field_a.name
                            ),
                            location: Some(path_b.display().to_string()),
                            fix_hint: Some(format!(
                                "Align type and nullability of `{}.{}` across both schemas.",
                                entity_a.name, field_a.name
                            )),
                            counterexample: None,
                        });
                    } else {
                        agreeing.push((field_a, field_b));
                    }
                }
                output.proofs.extend(Proof::by_exhaustion(
                    CheckCategory::World,
                    entity_a.name.to_string(),
                    format!(
                        "`{}` and `{}` agree on the type and nullability of the {} listed field(s) they share",
                        path_a.display(),
                        path_b.display(),
                        agreeing.len()
                    ),
                    agreeing,
                    |(a, b)| describe_field_conflict(a, b).is_none(),
                ));
            }
        }
    }
}

fn describe_field_conflict(a: &FieldDef, b: &FieldDef) -> Option<String> {
    if a.nullable != b.nullable {
        return Some(format!(
            "nullability mismatch (nullable={} vs nullable={})",
            a.nullable, b.nullable
        ));
    }
    if a.required != b.required {
        return Some(format!(
            "requiredness mismatch (required={} vs required={})",
            a.required, b.required
        ));
    }
    describe_value_spec_conflict(&a.value, &b.value)
}

fn is_comparable(a: &ValueSpec, b: &ValueSpec) -> bool {
    match (a, b) {
        (ValueSpec::Template(_), _) | (_, ValueSpec::Template(_)) => false,
        (ValueSpec::List(a), ValueSpec::List(b)) => is_comparable(a, b),
        (ValueSpec::Embedded(a), ValueSpec::Embedded(b)) => a.iter().all(|field| {
            b.iter()
                .find(|other| other.name == field.name)
                .is_none_or(|other| is_comparable(&field.value, &other.value))
        }),
        _ => true,
    }
}

fn describe_value_spec_conflict(a: &ValueSpec, b: &ValueSpec) -> Option<String> {
    match (a, b) {
        (ValueSpec::Scalar(sa), ValueSpec::Scalar(sb)) => {
            if !scalar_kinds_compatible(&sa.kind, &sb.kind) {
                return Some(format!(
                    "scalar type conflict (`{:?}` vs `{:?}`)",
                    sa.kind, sb.kind
                ));
            }
            None
        }
        (ValueSpec::List(ia), ValueSpec::List(ib)) => describe_value_spec_conflict(ia, ib),
        (ValueSpec::Enum(ea), ValueSpec::Enum(eb)) => {
            let set_a: BTreeSet<&str> = ea.iter().map(lean_string::LeanString::as_str).collect();
            let set_b: BTreeSet<&str> = eb.iter().map(lean_string::LeanString::as_str).collect();
            if set_a != set_b {
                return Some(format!("enum values differ ({ea:?} vs {eb:?})"));
            }
            None
        }
        (ValueSpec::Relation(ra), ValueSpec::Relation(rb)) => {
            if ra.target != rb.target || ra.cardinality != rb.cardinality {
                return Some(format!(
                    "relation conflict ({:?} -> `{}` vs {:?} -> `{}`)",
                    ra.cardinality, ra.target, rb.cardinality, rb.target
                ));
            }
            None
        }
        (ValueSpec::Embedded(fields_a), ValueSpec::Embedded(fields_b)) => {
            fields_a.iter().find_map(|field_a| {
                let field_b = fields_b.iter().find(|f| f.name == field_a.name)?;
                describe_field_conflict(field_a, field_b)
                    .map(|reason| format!("in `{}`: {reason}", field_a.name))
            })
        }
        (ValueSpec::Lifecycle(a), ValueSpec::Lifecycle(b)) => {
            let names = |machine: &Lifecycle| -> BTreeSet<String> {
                machine
                    .states()
                    .iter()
                    .map(|s| s.name.to_string())
                    .collect()
            };
            let (states_a, states_b) = (names(a), names(b));
            (states_a != states_b)
                .then(|| format!("lifecycle states differ ({states_a:?} vs {states_b:?})"))
        }
        // A relation supersedes a scalar foreign-key carrier cleanly in EntityType::absorb
        (ValueSpec::Relation(_), ValueSpec::Scalar(_))
        | (ValueSpec::Scalar(_), ValueSpec::Relation(_)) => None,
        _ => Some(format!(
            "incompatible field shapes (`{}` vs `{}`)",
            value_spec_kind_label(a),
            value_spec_kind_label(b)
        )),
    }
}

fn scalar_kinds_compatible(a: &ScalarKind, b: &ScalarKind) -> bool {
    if a == b {
        return true;
    }
    matches!(
        (a, b),
        (ScalarKind::Id | ScalarKind::Custom(_), ScalarKind::String)
            | (ScalarKind::String, ScalarKind::Id | ScalarKind::Custom(_))
    )
}

fn value_spec_kind_label(v: &ValueSpec) -> &'static str {
    match v {
        ValueSpec::Scalar(_) => "scalar",
        ValueSpec::Enum(_) => "enum",
        ValueSpec::Lifecycle(_) => "lifecycle",
        ValueSpec::List(_) => "list",
        ValueSpec::Embedded(_) => "embedded",
        ValueSpec::Relation(_) => "relation",
        ValueSpec::Template(_) => "template",
    }
}

// ----------------------------------------------------------------------------
// 2. `State::empty` vs Non-Nullable Required Field (V021)
// ----------------------------------------------------------------------------

fn check_lifecycle_state_empty(graph: &EntityGraph, output: &mut WorldProofOutput) {
    for entity in graph.entities() {
        for field in &entity.fields {
            let ValueSpec::Lifecycle(ref machine) = field.value else {
                continue;
            };
            let mut clearable: Vec<&FieldDef> = Vec::new();
            for state in machine.states() {
                for empty_field in &state.empty {
                    match entity.field(empty_field.as_str()) {
                        Some(target) => {
                            if target.required && !target.nullable {
                                output.findings.push(CheckFinding {
                                    code: "V021".to_string(),
                                    rule: "world-state-empty-conflict".to_string(),
                                    category: CheckCategory::World,
                                    severity: DiagnosticSeverity::Error,
                                    verdict: FindingVerdict::Violated,
                                    subject: format!(
                                        "{}.{}.{} -> {}",
                                        entity.name, field.name, state.name, empty_field
                                    ),
                                    message: format!(
                                        "lifecycle state `{}.{}` clears field `{}` via `empty:`, but `{}.{}` is declared `required: true, nullable: false` (guaranteed 500 under `validate: strict`)",
                                        field.name, state.name, empty_field, entity.name, empty_field
                                    ),
                                    location: None,
                                    fix_hint: Some(format!(
                                        "Make `{}.{}` optional or nullable in the schema, or remove it from `{}.empty`.",
                                        entity.name, empty_field, state.name
                                    )),
                                    counterexample: None,
                                });
                            } else {
                                clearable.push(target);
                            }
                        }
                        None => {
                            output.findings.push(CheckFinding {
                                code: "V021".to_string(),
                                rule: "world-state-empty-conflict".to_string(),
                                category: CheckCategory::World,
                                severity: DiagnosticSeverity::Warning,
                                verdict: FindingVerdict::Violated,
                                subject: format!(
                                    "{}.{}.{} -> {}",
                                    entity.name, field.name, state.name, empty_field
                                ),
                                message: format!(
                                    "lifecycle state `{}.{}` lists `{}` in `empty:`, which does not exist on entity `{}`",
                                    field.name, state.name, empty_field, entity.name
                                ),
                                location: None,
                                fix_hint: Some(format!(
                                    "Check spelling of `{empty_field}` on entity `{}`.",
                                    entity.name
                                )),
                                counterexample: None,
                            });
                        }
                    }
                }
            }
            output.proofs.extend(Proof::by_exhaustion(
                CheckCategory::World,
                format!("{}.{}", entity.name, field.name),
                "every field a state of this lifecycle clears may be absent or null",
                clearable,
                |target| !target.required || target.nullable,
            ));
        }
    }
}

// ----------------------------------------------------------------------------
// 3. Contradictory `world.fields` Constraints (V022)
// ----------------------------------------------------------------------------

fn check_field_constraints(
    graph: &EntityGraph,
    contributions: &[(PathBuf, EntityGraph)],
    rules: &FieldRules,
    output: &mut WorldProofOutput,
) {
    // Check constraints directly on the merged entity graph
    for entity in graph.entities() {
        for field in &entity.fields {
            check_value_spec_constraints(entity, &field.name, &field.value, output);
        }
    }

    // Check `world.fields` / `world.scalars` overrides against pre-override schema contributions
    for (rule_key, rule) in rules.iter() {
        let key_label = describe_rule_key(rule_key);

        // Intrinsic rule contradictions (even without matching schema)
        match rule {
            FieldRule::Number {
                min: Some(lo),
                max: Some(hi),
                ..
            } if lo > hi => {
                output.findings.push(CheckFinding {
                    code: "V022".to_string(),
                    rule: "world-field-constraint-conflict".to_string(),
                    category: CheckCategory::World,
                    severity: DiagnosticSeverity::Error,
                    verdict: FindingVerdict::Violated,
                    subject: key_label.clone(),
                    message: format!(
                        "`world.fields` rule `{key_label}` has contradictory bounds: min ({lo}) > max ({hi})"
                    ),
                    location: None,
                    fix_hint: Some("Ensure `min <= max` in `world.fields`.".to_string()),
                    counterexample: None,
                });
            }
            FieldRule::Number {
                float: false,
                min: Some(lo),
                max: Some(hi),
            } if lo.ceil() > hi.floor() => {
                output.findings.push(CheckFinding {
                    code: "V022".to_string(),
                    rule: "world-field-constraint-conflict".to_string(),
                    category: CheckCategory::World,
                    severity: DiagnosticSeverity::Error,
                    verdict: FindingVerdict::Violated,
                    subject: key_label.clone(),
                    message: format!(
                        "`world.fields` integer rule `{key_label}` has empty integer range [{lo}, {hi}]"
                    ),
                    location: None,
                    fix_hint: Some("Widen `[min, max]` so at least one integer falls in the range.".to_string()),
                    counterexample: None,
                });
            }
            FieldRule::OneOf(vals) if vals.is_empty() => {
                output.findings.push(CheckFinding {
                    code: "V022".to_string(),
                    rule: "world-field-constraint-conflict".to_string(),
                    category: CheckCategory::World,
                    severity: DiagnosticSeverity::Error,
                    verdict: FindingVerdict::Violated,
                    subject: key_label.clone(),
                    message: format!(
                        "`world.fields` rule `{key_label}` has an empty `one_of` list"
                    ),
                    location: None,
                    fix_hint: Some("Provide at least one allowed value in `one_of`.".to_string()),
                    counterexample: None,
                });
            }
            FieldRule::Pattern(re) if regex::Regex::new(re.as_str()).is_err() => {
                output.findings.push(CheckFinding {
                    code: "V022".to_string(),
                    rule: "world-field-constraint-conflict".to_string(),
                    category: CheckCategory::World,
                    severity: DiagnosticSeverity::Error,
                    verdict: FindingVerdict::Violated,
                    subject: key_label.clone(),
                    message: format!(
                        "`world.fields` rule `{key_label}` has an invalid regex pattern `{re}`"
                    ),
                    location: None,
                    fix_hint: Some("Fix the regular expression syntax.".to_string()),
                    counterexample: None,
                });
            }
            _ => {}
        }

        // Cross-check rule against pre-override schema fields
        for (_, contrib_graph) in contributions {
            for entity in contrib_graph.entities() {
                for field in &entity.fields {
                    if !rule_key_matches_field(rule_key, entity.name.as_str(), field) {
                        continue;
                    }
                    let subject = format!("{}.{}", entity.name, field.name);
                    let reported = output.findings.len();
                    check_override_vs_schema_field(&subject, rule, &field.value, output);
                    if output.findings.len() == reported {
                        check_override_is_included(&subject, rule, &field.value, output);
                    }
                }
            }
        }
    }
}

fn check_value_spec_constraints(
    entity: &EntityType,
    field_name: &str,
    spec: &ValueSpec,
    output: &mut WorldProofOutput,
) {
    match spec {
        ValueSpec::Scalar(scalar) => {
            let c = &scalar.constraints;
            let subject = format!("{}.{field_name}", entity.name);
            let mut ok = true;

            if let (Some(lo), Some(hi)) = (c.min, c.max)
                && lo > hi
            {
                ok = false;
                output.findings.push(CheckFinding {
                    code: "V022".to_string(),
                    rule: "world-field-constraint-conflict".to_string(),
                    category: CheckCategory::World,
                    severity: DiagnosticSeverity::Error,
                    verdict: FindingVerdict::Violated,
                    subject: subject.clone(),
                    message: format!(
                        "field `{subject}` has contradictory numeric bounds: min ({lo}) > max ({hi})"
                    ),
                    location: None,
                    fix_hint: Some("Set `min <= max`.".to_string()),
                    counterexample: None,
                });
            } else if matches!(scalar.kind, ScalarKind::Int)
                && let (Some(lo), Some(hi)) = (c.min, c.max)
                && lo.ceil() > hi.floor()
            {
                ok = false;
                output.findings.push(CheckFinding {
                    code: "V022".to_string(),
                    rule: "world-field-constraint-conflict".to_string(),
                    category: CheckCategory::World,
                    severity: DiagnosticSeverity::Error,
                    verdict: FindingVerdict::Violated,
                    subject: subject.clone(),
                    message: format!(
                        "integer field `{subject}` has empty integer range [{lo}, {hi}]"
                    ),
                    location: None,
                    fix_hint: Some(
                        "Ensure at least one integer exists between `min` and `max`.".to_string(),
                    ),
                    counterexample: None,
                });
            }
            if let (Some(lo), Some(hi)) = (c.min_length, c.max_length)
                && lo > hi
            {
                ok = false;
                output.findings.push(CheckFinding {
                    code: "V022".to_string(),
                    rule: "world-field-constraint-conflict".to_string(),
                    category: CheckCategory::World,
                    severity: DiagnosticSeverity::Error,
                    verdict: FindingVerdict::Violated,
                    subject: subject.clone(),
                    message: format!(
                        "field `{subject}` has contradictory length bounds: min_length ({lo}) > max_length ({hi})"
                    ),
                    location: None,
                    fix_hint: Some("Set `min_length <= max_length`.".to_string()),
                    counterexample: None,
                });
            }
            if let Some(ref pat) = c.pattern
                && regex::Regex::new(pat.as_str()).is_err()
            {
                ok = false;
                output.findings.push(CheckFinding {
                    code: "V022".to_string(),
                    rule: "world-field-constraint-conflict".to_string(),
                    category: CheckCategory::World,
                    severity: DiagnosticSeverity::Error,
                    verdict: FindingVerdict::Violated,
                    subject,
                    message: format!(
                        "field `{}.{field_name}` has an invalid regex pattern `{pat}`",
                        entity.name
                    ),
                    location: None,
                    fix_hint: Some("Fix the field regex pattern.".to_string()),
                    counterexample: None,
                });
            }
            if ok {
                check_scalar_is_satisfiable(
                    &format!("{}.{field_name}", entity.name),
                    scalar,
                    output,
                );
            }
        }
        ValueSpec::Enum(vals) if vals.is_empty() => {
            output.findings.push(CheckFinding {
                code: "V022".to_string(),
                rule: "world-field-constraint-conflict".to_string(),
                category: CheckCategory::World,
                severity: DiagnosticSeverity::Error,
                verdict: FindingVerdict::Violated,
                subject: format!("{}.{field_name}", entity.name),
                message: format!(
                    "enum field `{}.{field_name}` has zero allowed values",
                    entity.name
                ),
                location: None,
                fix_hint: Some("Provide at least one enum value.".to_string()),
                counterexample: None,
            });
        }
        ValueSpec::List(inner) => check_value_spec_constraints(entity, field_name, inner, output),
        _ => {}
    }
}

/// The values a scalar field accepts, or `None` for a scalar whose JSON type
/// the schema does not say.
fn scalar_expr(scalar: &Scalar) -> Option<SchemaExpr> {
    let c = &scalar.constraints;
    let kind = match scalar.kind {
        ScalarKind::String | ScalarKind::Id => TypeMask::STRING,
        ScalarKind::Int => TypeMask::INTEGER,
        ScalarKind::Float => TypeMask::NUMBER,
        ScalarKind::Boolean => TypeMask::BOOL,
        ScalarKind::Custom(_) => return None,
    };
    let mut parts = vec![SchemaExpr::Types(kind)];
    if c.min.is_some() || c.max.is_some() {
        parts.push(range_expr(c.min, c.max)?);
    }
    if c.min_length.is_some() || c.max_length.is_some() || c.pattern.is_some() {
        parts.push(SchemaExpr::String {
            min_len: c.min_length,
            max_len: c.max_length,
            pattern: c.pattern.as_ref().map(ToString::to_string),
        });
    }
    if let Some(format) = &c.format {
        parts.push(SchemaExpr::Format(format.to_string()));
    }
    Some(SchemaExpr::AllOf(parts))
}

fn range_expr(min: Option<f64>, max: Option<f64>) -> Option<SchemaExpr> {
    let bound = |value: Option<f64>| match value {
        Some(value) => Decimal::from_f64(value).map(|value| {
            Some(Bound {
                value,
                exclusive: false,
            })
        }),
        None => Some(None),
    };
    Some(SchemaExpr::Number {
        min: bound(min)?,
        max: bound(max)?,
        multiple_of: None,
    })
}

fn strings_expr(values: &[lean_string::LeanString]) -> SchemaExpr {
    SchemaExpr::Enum(values.iter().map(|v| v.as_str().into()).collect())
}

/// The values a `world.fields` rule can put into a field, when it says so.
fn rule_expr(rule: &FieldRule) -> Option<SchemaExpr> {
    match rule {
        FieldRule::OneOf(values) => Some(strings_expr(values)),
        FieldRule::Constant(value) => Some(SchemaExpr::Const(value.clone())),
        FieldRule::Number { float, min, max } => Some(SchemaExpr::AllOf(vec![
            SchemaExpr::Types(if *float {
                TypeMask::NUMBER
            } else {
                TypeMask::INTEGER
            }),
            range_expr(*min, *max)?,
        ])),
        FieldRule::Pattern(pattern) => Some(SchemaExpr::AllOf(vec![
            SchemaExpr::Types(TypeMask::STRING),
            SchemaExpr::String {
                min_len: None,
                max_len: None,
                pattern: Some(pattern.to_string()),
            },
        ])),
        FieldRule::Lifecycle(machine) => {
            let states: Vec<_> = machine
                .states()
                .iter()
                .map(|state| state.name.clone())
                .collect();
            Some(strings_expr(&states))
        }
        FieldRule::Semantic(_) | FieldRule::Shape(_) | FieldRule::Template(_) => None,
    }
}

fn is_constrained(scalar: &Scalar) -> bool {
    let c = &scalar.constraints;
    !matches!(scalar.kind, ScalarKind::String | ScalarKind::Id)
        || c.pattern.is_some()
        || c.min_length.is_some()
        || c.max_length.is_some()
}

/// Every value the rule can produce has to be one the schema accepts.
fn check_override_is_included(
    subject: &str,
    rule: &FieldRule,
    schema_spec: &ValueSpec,
    output: &mut WorldProofOutput,
) {
    let inner = match schema_spec {
        ValueSpec::List(inner) => inner.as_ref(),
        other => other,
    };
    let (accepted, constrained) = match inner {
        ValueSpec::Enum(values) => (Some(strings_expr(values)), true),
        ValueSpec::Scalar(scalar) => (scalar_expr(scalar), is_constrained(scalar)),
        ValueSpec::Embedded(_)
        | ValueSpec::Relation(_)
        | ValueSpec::Lifecycle(_)
        | ValueSpec::List(_)
        | ValueSpec::Template(_) => (None, true),
    };
    let (Some(produced), Some(accepted)) = (rule_expr(rule), accepted) else {
        if constrained {
            output.findings.push(undecided(
                subject,
                format!(
                    "whether the `world.fields` rule for `{subject}` stays within its schema is undecided: the rule or the field does not state its set of values"
                ),
            ));
        }
        return;
    };
    match decide_subtype(&produced, &accepted, DEFAULT_MAX_DFA_STATES) {
        SubtypeVerdict::Proved { rules } => output.proofs.extend(Proof::by_derivation(
            CheckCategory::World,
            subject,
            "every value the `world.fields` rule can produce satisfies the schema",
            rules,
        )),
        SubtypeVerdict::Violated { witness } => output.findings.push(CheckFinding {
            code: "V022".to_string(),
            rule: "world-field-constraint-conflict".to_string(),
            severity: DiagnosticSeverity::Error,
            verdict: FindingVerdict::Violated,
            fix_hint: Some(format!(
                "Narrow the `world.fields` rule for `{subject}` to values its schema accepts."
            )),
            ..undecided(
                subject,
                format!(
                    "`world.fields` rule for `{subject}` can produce `{witness}`, which its schema rejects"
                ),
            )
        }),
        SubtypeVerdict::Unchecked(reason) => output.findings.push(undecided(
            subject,
            format!(
                "whether the `world.fields` rule for `{subject}` stays within its schema is undecided: {reason}"
            ),
        )),
    }
}

fn check_scalar_is_satisfiable(subject: &str, scalar: &Scalar, output: &mut WorldProofOutput) {
    let Some(expr) = scalar_expr(scalar) else {
        return;
    };
    match generate_witness(&expr, DEFAULT_MAX_DFA_STATES) {
        Ok(Some(witness)) => output.proofs.extend(Proof::by_exhaustion(
            CheckCategory::World,
            subject,
            format!("the declared constraints admit a value, such as `{witness}`"),
            [witness],
            |witness| crate::schema_witness::matches_schema_expr(&expr, witness),
        )),
        Ok(None) => output.findings.push(CheckFinding {
            code: "V022".to_string(),
            rule: "world-field-constraint-conflict".to_string(),
            severity: DiagnosticSeverity::Error,
            verdict: FindingVerdict::Violated,
            fix_hint: Some(
                "Relax the constraints so at least one value satisfies them.".to_string(),
            ),
            ..undecided(
                subject,
                format!("the declared constraints of field `{subject}` admit no value"),
            )
        }),
        Err(reason) => output.findings.push(undecided(
            subject,
            format!(
                "whether the constraints of field `{subject}` admit a value is undecided: {reason}"
            ),
        )),
    }
}

fn check_override_vs_schema_field(
    subject: &str,
    rule: &FieldRule,
    schema_spec: &ValueSpec,
    output: &mut WorldProofOutput,
) {
    let inner_spec = match schema_spec {
        ValueSpec::List(inner) => inner.as_ref(),
        other => other,
    };

    match (rule, inner_spec) {
        (FieldRule::OneOf(override_vals), ValueSpec::Enum(schema_vals)) => {
            let schema_set: BTreeSet<&str> = schema_vals
                .iter()
                .map(lean_string::LeanString::as_str)
                .collect();
            let invalid: Vec<&str> = override_vals
                .iter()
                .map(lean_string::LeanString::as_str)
                .filter(|v| !schema_set.contains(v))
                .collect();
            if !invalid.is_empty() {
                output.findings.push(CheckFinding {
                    code: "V022".to_string(),
                    rule: "world-field-constraint-conflict".to_string(),
                    category: CheckCategory::World,
                    severity: DiagnosticSeverity::Error,
                    verdict: FindingVerdict::Violated,
                    subject: subject.to_string(),
                    message: format!(
                        "`world.fields` `one_of` for `{subject}` contains value(s) {invalid:?} outside the schema's declared enum {schema_vals:?}"
                    ),
                    location: None,
                    fix_hint: Some(format!(
                        "Restrict `one_of` on `{subject}` to a subset of {schema_vals:?}."
                    )),
                    counterexample: None,
                });
            }
        }
        (FieldRule::Constant(val), ValueSpec::Enum(schema_vals)) => {
            let valid = val
                .as_str()
                .is_some_and(|s| schema_vals.iter().any(|ev| ev.as_str() == s));
            if !valid {
                output.findings.push(CheckFinding {
                    code: "V022".to_string(),
                    rule: "world-field-constraint-conflict".to_string(),
                    category: CheckCategory::World,
                    severity: DiagnosticSeverity::Error,
                    verdict: FindingVerdict::Violated,
                    subject: subject.to_string(),
                    message: format!(
                        "`world.fields` constant `{val}` for `{subject}` is not in schema enum {schema_vals:?}"
                    ),
                    location: None,
                    fix_hint: Some(format!("Pick a constant from {schema_vals:?}.")),
                    counterexample: None,
                });
            }
        }
        (FieldRule::Constant(val), ValueSpec::Scalar(scalar)) => {
            let ok = match (&scalar.kind, val) {
                (ScalarKind::Int, JsonValue::Number(n)) => {
                    n.is_i64() || n.is_u64() || n.as_f64().is_some_and(|f| f.fract() == 0.0)
                }
                (
                    ScalarKind::String | ScalarKind::Id | ScalarKind::Custom(_),
                    JsonValue::String(_),
                )
                | (ScalarKind::Boolean, JsonValue::Bool(_))
                | (ScalarKind::Float, JsonValue::Number(_)) => true,
                _ => false,
            };
            if ok {
                // Also verify numeric bounds and string length/pattern constraints on the constant!
                if let Some(num) = val.as_f64() {
                    if let Some(lo) = scalar.constraints.min
                        && num < lo
                    {
                        output.findings.push(CheckFinding {
                            code: "V022".to_string(),
                            rule: "world-field-constraint-conflict".to_string(),
                            category: CheckCategory::World,
                            severity: DiagnosticSeverity::Error,
                            verdict: FindingVerdict::Violated,
                            subject: subject.to_string(),
                            message: format!(
                                "`world.fields` constant `{val}` for `{subject}` violates schema minimum ({lo})"
                            ),
                            location: None,
                            fix_hint: Some(format!("Choose a constant >= {lo}.")),
                            counterexample: None,
                        });
                    }
                    if let Some(hi) = scalar.constraints.max
                        && num > hi
                    {
                        output.findings.push(CheckFinding {
                            code: "V022".to_string(),
                            rule: "world-field-constraint-conflict".to_string(),
                            category: CheckCategory::World,
                            severity: DiagnosticSeverity::Error,
                            verdict: FindingVerdict::Violated,
                            subject: subject.to_string(),
                            message: format!(
                                "`world.fields` constant `{val}` for `{subject}` violates schema maximum ({hi})"
                            ),
                            location: None,
                            fix_hint: Some(format!("Choose a constant <= {hi}.")),
                            counterexample: None,
                        });
                    }
                }
                if let Some(s) = val.as_str() {
                    let len = s.chars().count();
                    if let Some(min_l) = scalar.constraints.min_length
                        && len < min_l
                    {
                        output.findings.push(CheckFinding {
                            code: "V022".to_string(),
                            rule: "world-field-constraint-conflict".to_string(),
                            category: CheckCategory::World,
                            severity: DiagnosticSeverity::Error,
                            verdict: FindingVerdict::Violated,
                            subject: subject.to_string(),
                            message: format!(
                                "`world.fields` constant `{val}` for `{subject}` has length {len} < schema minLength ({min_l})"
                            ),
                            location: None,
                            fix_hint: Some(format!("Use a constant of at least {min_l} characters.")),
                            counterexample: None,
                        });
                    }
                    if let Some(max_l) = scalar.constraints.max_length
                        && len > max_l
                    {
                        output.findings.push(CheckFinding {
                            code: "V022".to_string(),
                            rule: "world-field-constraint-conflict".to_string(),
                            category: CheckCategory::World,
                            severity: DiagnosticSeverity::Error,
                            verdict: FindingVerdict::Violated,
                            subject: subject.to_string(),
                            message: format!(
                                "`world.fields` constant `{val}` for `{subject}` has length {len} > schema maxLength ({max_l})"
                            ),
                            location: None,
                            fix_hint: Some(format!("Use a constant of at most {max_l} characters.")),
                            counterexample: None,
                        });
                    }
                    if let Some(ref pat) = scalar.constraints.pattern
                        && let Ok(re) = regex::Regex::new(pat.as_str())
                        && !re.is_match(s)
                    {
                        output.findings.push(CheckFinding {
                            code: "V022".to_string(),
                            rule: "world-field-constraint-conflict".to_string(),
                            category: CheckCategory::World,
                            severity: DiagnosticSeverity::Error,
                            verdict: FindingVerdict::Violated,
                            subject: subject.to_string(),
                            message: format!(
                                "`world.fields` constant `{val}` for `{subject}` does not match schema pattern `{pat}`"
                            ),
                            location: None,
                            fix_hint: Some(format!("Choose a constant matching `{pat}`.")),
                            counterexample: None,
                        });
                    }
                }
            } else {
                output.findings.push(CheckFinding {
                    code: "V022".to_string(),
                    rule: "world-field-constraint-conflict".to_string(),
                    category: CheckCategory::World,
                    severity: DiagnosticSeverity::Error,
                    verdict: FindingVerdict::Violated,
                    subject: subject.to_string(),
                    message: format!(
                        "`world.fields` constant `{val}` for `{subject}` conflicts with schema scalar type `{:?}`",
                        scalar.kind
                    ),
                    location: None,
                    fix_hint: Some("Match the constant's JSON type to the schema field type.".to_string()),
                    counterexample: None,
                });
            }
        }
        (FieldRule::Pattern(pat), ValueSpec::Enum(schema_vals)) => {
            if let Ok(re) = regex::Regex::new(pat.as_str())
                && !schema_vals.iter().any(|ev| re.is_match(ev.as_str()))
            {
                output.findings.push(CheckFinding {
                    code: "V022".to_string(),
                    rule: "world-field-constraint-conflict".to_string(),
                    category: CheckCategory::World,
                    severity: DiagnosticSeverity::Error,
                    verdict: FindingVerdict::Violated,
                    subject: subject.to_string(),
                    message: format!(
                        "`world.fields` pattern `{pat}` for `{subject}` matches none of the schema enum values {schema_vals:?}"
                    ),
                    location: None,
                    fix_hint: Some("Align the regex pattern with the schema enum.".to_string()),
                    counterexample: None,
                });
            }
        }
        (FieldRule::Pattern(pat), ValueSpec::Scalar(scalar)) => {
            if !matches!(
                scalar.kind,
                ScalarKind::String | ScalarKind::Id | ScalarKind::Custom(_)
            ) {
                output.findings.push(CheckFinding {
                    code: "V022".to_string(),
                    rule: "world-field-constraint-conflict".to_string(),
                    category: CheckCategory::World,
                    severity: DiagnosticSeverity::Error,
                    verdict: FindingVerdict::Violated,
                    subject: subject.to_string(),
                    message: format!(
                        "`world.fields` string pattern `{pat}` for `{subject}` conflicts with non-string schema type `{:?}`",
                        scalar.kind
                    ),
                    location: None,
                    fix_hint: Some("Use a rule compatible with the schema field's scalar type.".to_string()),
                    counterexample: None,
                });
            } else if (scalar.constraints.pattern.is_some()
                || scalar.constraints.min_length.is_some()
                || scalar.constraints.max_length.is_some())
                && let Ok(ov_sfa) = Sfa::from_regex(pat.as_str(), DEFAULT_MAX_DFA_STATES)
            {
                let mut schema_sfa = Sfa::all_utf8();
                let mut schema_ok = true;
                if scalar.constraints.min_length.is_some()
                    || scalar.constraints.max_length.is_some()
                {
                    if let Ok(len_sfa) = Sfa::from_length_bounds(
                        scalar.constraints.min_length,
                        scalar.constraints.max_length,
                        DEFAULT_MAX_DFA_STATES,
                    ) && let Ok(inter) = schema_sfa.intersect(&len_sfa, DEFAULT_MAX_DFA_STATES)
                    {
                        schema_sfa = inter;
                    } else {
                        schema_ok = false;
                    }
                }
                if schema_ok && let Some(ref s_pat) = scalar.constraints.pattern {
                    if let Ok(pat_sfa) = Sfa::from_regex(s_pat.as_str(), DEFAULT_MAX_DFA_STATES)
                        && let Ok(inter) = schema_sfa.intersect(&pat_sfa, DEFAULT_MAX_DFA_STATES)
                    {
                        schema_sfa = inter;
                    } else {
                        schema_ok = false;
                    }
                }
                if schema_ok {
                    if let Ok(inter) = ov_sfa.intersect(&schema_sfa, DEFAULT_MAX_DFA_STATES)
                        && inter.is_empty()
                    {
                        output.findings.push(CheckFinding {
                            code: "V022".to_string(),
                            rule: "world-field-constraint-conflict".to_string(),
                            category: CheckCategory::World,
                            severity: DiagnosticSeverity::Error,
                            verdict: FindingVerdict::Violated,
                            subject: subject.to_string(),
                            message: format!(
                                "`world.fields` pattern `{pat}` for `{subject}` is disjoint from schema string constraints (pattern/length)"
                            ),
                            location: None,
                            fix_hint: Some(
                                "Align the `world.fields` regex with the schema's `pattern`, `minLength`, and `maxLength`."
                                    .to_string(),
                            ),
                            counterexample: None,
                        });
                    } else if let Ok(diff) = ov_sfa.difference(&schema_sfa, DEFAULT_MAX_DFA_STATES)
                        && !diff.is_empty()
                    {
                        let sample = diff
                            .shortest_witness()
                            .map_or_else(String::new, |w| format!(" (e.g. `{w}`)"));
                        output.findings.push(CheckFinding {
                            code: "V022".to_string(),
                            rule: "world-field-constraint-conflict".to_string(),
                            category: CheckCategory::World,
                            severity: DiagnosticSeverity::Error,
                            verdict: FindingVerdict::Violated,
                            subject: subject.to_string(),
                            message: format!(
                                "`world.fields` pattern `{pat}` for `{subject}` can generate values{sample} violating schema pattern/length constraints"
                            ),
                            location: None,
                            fix_hint: Some(
                                "Tighten the `world.fields` regex so every generated string satisfies the schema."
                                    .to_string(),
                            ),
                            counterexample: None,
                        });
                    }
                }
            }
        }
        (
            FieldRule::Number {
                float,
                min: ov_min,
                max: ov_max,
            },
            ValueSpec::Scalar(scalar),
        ) => {
            if !matches!(scalar.kind, ScalarKind::Int | ScalarKind::Float) {
                output.findings.push(CheckFinding {
                    code: "V022".to_string(),
                    rule: "world-field-constraint-conflict".to_string(),
                    category: CheckCategory::World,
                    severity: DiagnosticSeverity::Error,
                    verdict: FindingVerdict::Violated,
                    subject: subject.to_string(),
                    message: format!(
                        "`world.fields` numeric rule for `{subject}` conflicts with non-numeric schema type `{:?}`",
                        scalar.kind
                    ),
                    location: None,
                    fix_hint: Some("Match the `world.fields` rule type to the schema field.".to_string()),
                    counterexample: None,
                });
            }
            if *float && matches!(scalar.kind, ScalarKind::Int) {
                output.findings.push(CheckFinding {
                    code: "V022".to_string(),
                    rule: "world-field-constraint-conflict".to_string(),
                    category: CheckCategory::World,
                    severity: DiagnosticSeverity::Error,
                    verdict: FindingVerdict::Violated,
                    subject: subject.to_string(),
                    message: format!(
                        "`world.fields` rule for `{subject}` specifies `float: true`, which conflicts with integer schema field"
                    ),
                    location: None,
                    fix_hint: Some("Set `float: false` (integer generator) to match the schema's `integer` type.".to_string()),
                    counterexample: None,
                });
            }
            // Check override range vs schema numeric range
            let eff_min = match (*ov_min, scalar.constraints.min) {
                (Some(a), Some(b)) => Some(a.max(b)),
                (a, b) => a.or(b),
            };
            let eff_max = match (*ov_max, scalar.constraints.max) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            };
            if let (Some(lo), Some(hi)) = (eff_min, eff_max) {
                if lo > hi {
                    output.findings.push(CheckFinding {
                        code: "V022".to_string(),
                        rule: "world-field-constraint-conflict".to_string(),
                        category: CheckCategory::World,
                        severity: DiagnosticSeverity::Error,
                        verdict: FindingVerdict::Violated,
                        subject: subject.to_string(),
                        message: format!(
                            "`world.fields` numeric range for `{subject}` contradicts schema bounds (effective min {lo} > effective max {hi})"
                        ),
                        location: None,
                        fix_hint: Some(
                            "Keep `world.fields` numeric bounds within the schema's `[minimum, maximum]`."
                                .to_string(),
                        ),
                        counterexample: None,
                    });
                } else if (matches!(scalar.kind, ScalarKind::Int) || !*float)
                    && lo.ceil() > hi.floor()
                {
                    output.findings.push(CheckFinding {
                        code: "V022".to_string(),
                        rule: "world-field-constraint-conflict".to_string(),
                        category: CheckCategory::World,
                        severity: DiagnosticSeverity::Error,
                        verdict: FindingVerdict::Violated,
                        subject: subject.to_string(),
                        message: format!(
                            "`world.fields` effective integer range [{lo}, {hi}] for `{subject}` contains no integers"
                        ),
                        location: None,
                        fix_hint: Some(
                            "Ensure at least one integer lies within the effective `[min, max]` bounds."
                                .to_string(),
                        ),
                        counterexample: None,
                    });
                }
            }
        }
        _ => {}
    }
}

fn rule_key_matches_field(key: &RuleKey, entity: &str, field: &FieldDef) -> bool {
    match key {
        RuleKey::Field {
            entity: e,
            field: f,
        } => e == entity && f == field.name.as_str(),
        RuleKey::AnyEntity(f) => f == field.name.as_str(),
        RuleKey::Declared(name) => {
            if let ValueSpec::Scalar(ref s) = field.value {
                s.constraints.format.as_deref() == Some(name.as_str())
                    || matches!(&s.kind, ScalarKind::Custom(c) if c == name)
            } else {
                false
            }
        }
    }
}

fn describe_rule_key(key: &RuleKey) -> String {
    match key {
        RuleKey::Field { entity, field } => format!("{entity}.{field}"),
        RuleKey::AnyEntity(field) => format!("*.{field}"),
        RuleKey::Declared(name) => name.to_string(),
    }
}

// ----------------------------------------------------------------------------
// 4. `behaviour` Contradictions vs Strict OpenAPI (V023)
// ----------------------------------------------------------------------------

fn check_serve_behaviour_contradictions(
    behaviours: &[Behaviour],
    openapi_tables: &[Arc<OperationTable>],
    output: &mut WorldProofOutput,
) {
    if behaviours.is_empty() || openapi_tables.is_empty() {
        return;
    }

    // Which mount serves which document is not known here, so with several
    // documents a conflict may be with one the behaviour never applies to.
    let ambiguous = openapi_tables.len() > 1;
    for behaviour in behaviours {
        if !behaviour.validate.validates_response() {
            continue;
        }

        for table in openapi_tables {
            let first = output.findings.len();
            check_behaviour_against_table(behaviour, table, output);
            if ambiguous {
                for finding in output.findings.iter_mut().skip(first) {
                    *finding = undecided(
                        finding.subject.clone(),
                        format!(
                            "{}. Several OpenAPI documents are loaded and it is not known which one this mount serves",
                            finding.message
                        ),
                    );
                }
            }
        }
    }
}

fn check_behaviour_against_table(
    behaviour: &Behaviour,
    table: &OperationTable,
    output: &mut WorldProofOutput,
) {
    let answered: Vec<&Operation> = table
        .operations
        .iter()
        .filter(|op| !op.responses.is_empty())
        .collect();
    let prove = |claim: &str, holds: &dyn Fn(&Operation) -> bool| {
        Proof::by_exhaustion(
            CheckCategory::World,
            table.title.to_string(),
            claim,
            answered.iter().copied(),
            |op| holds(op),
        )
    };
    // 1. `soft_delete: true` produces HTTP 410 Gone on deleted items (item GET, PUT, PATCH & DELETE);
    //    if OpenAPI doesn't declare 410 (or 4XX / default), `validate: strict` turns it into 500!
    if behaviour.soft_delete {
        let mut offending_ops = Vec::new();
        for op in &table.operations {
            if lacks_gone(op) {
                offending_ops.push(format!("{} {}", op.method, op.path));
            }
        }
        if offending_ops.is_empty() {
            output.proofs.extend(prove(
                "every operation that can answer 410 for a soft-deleted record declares it",
                &|op| !lacks_gone(op),
            ));
        } else {
            output.findings.push(CheckFinding {
                        code: "V023".to_string(),
                        rule: "world-behaviour-conflict".to_string(),
                        category: CheckCategory::World,
                        severity: DiagnosticSeverity::Error,
                        verdict: FindingVerdict::Violated,
                        subject: format!("serve.behaviour.soft_delete ({})", table.title),
                        message: format!(
                            "`serve.behaviour.soft_delete: true` returns HTTP 410 Gone for deleted records, but OpenAPI `{}` under `validate: {:?}` forbids 410 on [{}]",
                            table.title,
                            behaviour.validate,
                            offending_ops.join(", ")
                        ),
                        location: None,
                        fix_hint: Some(
                            "Declare a `410` (or `4XX`/`default`) response in the OpenAPI spec or disable `soft_delete`."
                                .to_string(),
                        ),
                        counterexample: None,
                    });
        }
    }

    // 2. `problem_json: true` serves error responses as `application/problem+json`;
    //    if OpenAPI error responses declare non-empty `content` without `application/problem+json`,
    //    `validate: strict` rejects them!
    if behaviour.problem_json {
        let mut offending_ops = Vec::new();
        for op in &table.operations {
            for status in rejects_problem_json(op) {
                offending_ops.push(format!("{} {} ({status:?})", op.method, op.path));
            }
        }
        if offending_ops.is_empty() {
            output.proofs.extend(prove(
                "every error response that declares content allows `application/problem+json`",
                &|op| rejects_problem_json(op).is_empty(),
            ));
        } else {
            output.findings.push(CheckFinding {
                        code: "V023".to_string(),
                        rule: "world-behaviour-conflict".to_string(),
                        category: CheckCategory::World,
                        severity: DiagnosticSeverity::Error,
                        verdict: FindingVerdict::Violated,
                        subject: format!("serve.behaviour.problem_json ({})", table.title),
                        message: format!(
                            "`serve.behaviour.problem_json: true` emits `application/problem+json`, which is forbidden by OpenAPI `{}` under `validate: {:?}` on [{}]",
                            table.title,
                            behaviour.validate,
                            offending_ops.join(", ")
                        ),
                        location: None,
                        fix_hint: Some(
                            "Add `application/problem+json` to error responses in OpenAPI or disable `problem_json`."
                                .to_string(),
                        ),
                        counterexample: None,
                    });
        }
    }

    // 3. `conditional: true` emits 304 Not Modified on GET and 412 Precondition Failed on PUT/PATCH/DELETE
    if behaviour.conditional {
        let mut offending_304 = Vec::new();
        let mut offending_412 = Vec::new();
        for op in &table.operations {
            match lacks_conditional_status(op) {
                Some(304) => offending_304.push(format!("{} {}", op.method, op.path)),
                Some(_) => offending_412.push(format!("{} {}", op.method, op.path)),
                None => {}
            }
        }
        if offending_304.is_empty() && offending_412.is_empty() {
            output.proofs.extend(prove(
                "every operation that can answer 304 or 412 declares it",
                &|op| lacks_conditional_status(op).is_none(),
            ));
        }
        if !offending_304.is_empty() {
            output.findings.push(CheckFinding {
                        code: "V023".to_string(),
                        rule: "world-behaviour-conflict".to_string(),
                        category: CheckCategory::World,
                        severity: DiagnosticSeverity::Warning,
                        verdict: FindingVerdict::Violated,
                        subject: format!("serve.behaviour.conditional ({})", table.title),
                        message: format!(
                            "`serve.behaviour.conditional: true` can return HTTP 304 Not Modified, which is not declared by OpenAPI `{}` under `validate: {:?}` on [{}]",
                            table.title,
                            behaviour.validate,
                            offending_304.join(", ")
                        ),
                        location: None,
                        fix_hint: Some(
                            "Declare a `304` response on conditional GET operations or disable `conditional`."
                                .to_string(),
                        ),
                        counterexample: None,
                    });
        }
        if !offending_412.is_empty() {
            output.findings.push(CheckFinding {
                        code: "V023".to_string(),
                        rule: "world-behaviour-conflict".to_string(),
                        category: CheckCategory::World,
                        severity: DiagnosticSeverity::Warning,
                        verdict: FindingVerdict::Violated,
                        subject: format!("serve.behaviour.conditional ({})", table.title),
                        message: format!(
                            "`serve.behaviour.conditional: true` can return HTTP 412 Precondition Failed on `If-Match` mismatches, which is not declared by OpenAPI `{}` under `validate: {:?}` on [{}]",
                            table.title,
                            behaviour.validate,
                            offending_412.join(", ")
                        ),
                        location: None,
                        fix_hint: Some(
                            "Declare a `412` response on conditional PUT/PATCH/DELETE operations or disable `conditional`."
                                .to_string(),
                        ),
                        counterexample: None,
                    });
        }
    }
}

/// Whether an operation can answer 410 without declaring it. Reads, updates and
/// deletes of a removed record all do.
fn lacks_gone(op: &Operation) -> bool {
    op.addresses_item()
        && matches!(
            op.method,
            http::Method::GET | http::Method::PUT | http::Method::PATCH | http::Method::DELETE
        )
        && !op.responses.is_empty()
        && op.response_for_status(410).is_none()
}

/// The conditional-request status an operation can answer without declaring it.
fn lacks_conditional_status(op: &Operation) -> Option<u16> {
    if !op.addresses_item() || op.responses.is_empty() {
        return None;
    }
    let status = match op.method {
        http::Method::GET => 304,
        http::Method::PUT | http::Method::PATCH | http::Method::DELETE => 412,
        _ => return None,
    };
    op.response_for_status(status).is_none().then_some(status)
}

/// Declared error responses whose content excludes `application/problem+json`.
fn rejects_problem_json(op: &Operation) -> Vec<StatusPattern> {
    let accepts = |media: &str| {
        let media = media.to_ascii_lowercase();
        media.starts_with("application/problem+json") || media == "*/*" || media == "application/*"
    };
    // `default` stands for an error only where one is certain to be possible.
    let can_fail = op.addresses_item() || op.request_body.is_some();
    op.responses
        .iter()
        .filter(|resp| match resp.status {
            StatusPattern::Exact(code) => code >= 400,
            StatusPattern::Range(class) => matches!(class, 4 | 5),
            StatusPattern::Default => can_fail,
        })
        .filter(|resp| {
            !resp.content.is_empty() && !resp.content.iter().any(|entry| accepts(&entry.media_type))
        })
        .map(|resp| resp.status)
        .collect()
}

// ----------------------------------------------------------------------------
// 5. Cascade-Delete Cycles & Non-Nullable Self-Relations (V024)
// ----------------------------------------------------------------------------

fn check_relation_and_cascade_cycles(
    graph: &EntityGraph,
    cascade_delete: bool,
    output: &mut WorldProofOutput,
) {
    // 5a. Non-nullable to-one cycles & non-nullable self-relations via `EntityGraph::seed_order()`
    let order = graph.seed_order();
    let mandatory = mandatory_links(graph);
    let mut reported_unsat = false;
    for cut in &order.broken_cycles {
        // A user has todos and a todo has a user, which is a circle, but one that
        // a user without todos ends.
        let is_mandatory = mandatory
            .iter()
            .any(|(from, field, _)| *from == cut.from.as_str() && *field == cut.field.as_str())
            && leads_to(&mandatory, cut.to.as_str(), cut.from.as_str());
        if cut.is_unsatisfiable() && is_mandatory {
            reported_unsat = true;
            let self_rel = cut.from == cut.to;
            let kind = if self_rel {
                "non-nullable self-relation"
            } else {
                "non-nullable relation cycle"
            };
            output.findings.push(CheckFinding {
                code: "V024".to_string(),
                rule: "world-relation-cycle".to_string(),
                category: CheckCategory::World,
                severity: DiagnosticSeverity::Error,
                verdict: FindingVerdict::Violated,
                subject: format!("{}.{} -> {}", cut.from, cut.field, cut.to),
                message: format!(
                    "{kind} `{}.{} -> {}`: no finite seeded world can satisfy a non-nullable to-one cycle",
                    cut.from, cut.field, cut.to
                ),
                location: None,
                fix_hint: Some(format!(
                    "Make `{}.{}` nullable so root instances can terminate the chain.",
                    cut.from, cut.field
                )),
                counterexample: None,
            });
        }
    }
    if !reported_unsat && !mandatory.is_empty() {
        let rank = seeding_ranks(&mandatory);
        let proof = Proof::by_exhaustion(
            CheckCategory::World,
            "world relations",
            "no cycle consists of mandatory to-one relations, so a finite world can satisfy them",
            &mandatory,
            |(from, _, to)| rank.get(to) < rank.get(from),
        );
        match proof {
            Some(proof) => output.proofs.push(proof),
            None => output.findings.push(undecided(
                "world relations",
                "the mandatory to-one relations could not be ordered, so a cycle among them may be unsatisfiable",
            )),
        }
    }

    // 5b. Cascade-delete directed cycles (when `cascade_delete: true`)
    if !cascade_delete {
        return;
    }

    let mut adj: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
    for entity in graph.entities() {
        let entry = adj.entry(entity.name.to_string()).or_default();
        for (field, rel) in entity.relations() {
            for target in rel.concrete_targets() {
                if graph.contains(target.as_str()) {
                    entry.push((field.name.to_string(), target.to_string()));
                }
            }
        }
    }

    let mut color: BTreeMap<String, u8> = BTreeMap::new(); // 0=white, 1=gray, 2=black
    let mut path_stack: Vec<String> = Vec::new();
    let mut reported_cycles: BTreeSet<String> = BTreeSet::new();

    for entity in graph.entities() {
        let name = entity.name.to_string();
        if color.get(&name).copied().unwrap_or(0) == 0 {
            dfs_cascade_cycles(
                &name,
                &adj,
                &mut color,
                &mut path_stack,
                &mut reported_cycles,
                output,
            );
        }
    }
}

/// To-one links every instance has to carry: `(entity, field, target)`.
fn mandatory_links(graph: &EntityGraph) -> Vec<(&str, &str, &str)> {
    graph
        .entities()
        .flat_map(|entity| {
            entity
                .fields
                .iter()
                .filter(|field| field.required && !field.nullable)
                .filter_map(move |field| {
                    let relation = field.relation()?;
                    (relation.cardinality == Cardinality::One
                        && graph.contains(relation.target.as_str()))
                    .then_some((
                        entity.name.as_str(),
                        field.name.as_str(),
                        relation.target.as_str(),
                    ))
                })
        })
        .collect()
}

/// Whether one entity cannot be there without another one, by these links.
fn leads_to(links: &[(&str, &str, &str)], from: &str, to: &str) -> bool {
    let mut seen: BTreeSet<&str> = BTreeSet::new();
    let mut pending = vec![from];
    while let Some(entity) = pending.pop() {
        if entity == to {
            return true;
        }
        if seen.insert(entity) {
            let next = links.iter().filter(|(of, ..)| *of == entity);
            pending.extend(next.map(|(_, _, target)| *target));
        }
    }
    false
}

/// The length of the longest mandatory chain below each entity, which strictly
/// decreases along every link unless there is a cycle.
fn seeding_ranks<'a>(links: &[(&'a str, &'a str, &'a str)]) -> BTreeMap<&'a str, usize> {
    let mut rank: BTreeMap<&str, usize> = links
        .iter()
        .flat_map(|(from, _, to)| [(*from, 0), (*to, 0)])
        .collect();
    for _ in 0..=rank.len() {
        for (from, _, to) in links {
            let below = rank.get(to).copied().unwrap_or(0);
            let own = rank.entry(from).or_insert(0);
            *own = (*own).max(below + 1);
        }
    }
    rank
}

fn dfs_cascade_cycles(
    node: &str,
    adj: &BTreeMap<String, Vec<(String, String)>>,
    color: &mut BTreeMap<String, u8>,
    path_stack: &mut Vec<String>,
    reported_cycles: &mut BTreeSet<String>,
    output: &mut WorldProofOutput,
) {
    color.insert(node.to_string(), 1);
    path_stack.push(node.to_string());

    if let Some(edges) = adj.get(node) {
        for (field, target) in edges {
            let state = color.get(target).copied().unwrap_or(0);
            if state == 1 {
                // Back-edge -> cycle found!
                let start_idx = path_stack.iter().position(|n| n == target).unwrap_or(0);
                let mut cycle_nodes: Vec<String> =
                    path_stack.get(start_idx..).unwrap_or(&[]).to_vec();
                cycle_nodes.push(target.clone());
                let cycle_desc = cycle_nodes.join(" -> ");
                let mut canonical = cycle_nodes.clone();
                canonical.sort();
                let key = canonical.join("|");
                if reported_cycles.insert(key) {
                    output.findings.push(CheckFinding {
                        code: "V024".to_string(),
                        rule: "world-relation-cycle".to_string(),
                        category: CheckCategory::World,
                        severity: DiagnosticSeverity::Info,
                        verdict: FindingVerdict::Violated,
                        subject: format!("{node}.{field} -> {target}"),
                        message: format!(
                            "`world.cascade_delete: true` traverses a nullable relation cycle ({cycle_desc}) through `{node}.{field}` (`EntityStore` terminates safely via a fixpoint `seen` set)"
                        ),
                        location: None,
                        fix_hint: Some(
                            "Informational: `EntityStore` handles cyclic cascades safely; break the cycle only if cyclic deletion is unintended."
                                .to_string(),
                        ),
                        counterexample: None,
                    });
                }
            } else if state == 0 {
                dfs_cascade_cycles(target, adj, color, path_stack, reported_cycles, output);
            }
        }
    }

    path_stack.pop();
    color.insert(node.to_string(), 2);
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use std::path::Path;

    use ferrimock::config::serve::ValidationMode;
    use ferrimock::core::world::WorldSettings;
    use ferrimock::core::world::model::{
        Cardinality, Carrier, CompositeKey, Confidence, Constraints, Provenance, Relation, Rule,
        Scalar,
    };
    use ferrimock::spec::infer::openapi::parse_openapi;
    use ferrimock::spec::source::load_schema;
    use serde_json::json;

    #[test]
    fn nullable_cascade_delete_self_relation_is_info_not_error() {
        let world = World::new();
        let mut graph = EntityGraph::new();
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
                Carrier::ForeignKey("parent_id".into()),
                Confidence::DECLARED,
                Provenance::new(Rule::Explicit, "parent"),
            ))),
            true, // nullable!
        ));
        graph.insert(folder);
        world.add_entities(&graph).unwrap();
        world
            .configure(
                &WorldSettings {
                    cascade_delete: Some(true),
                    ..WorldSettings::default()
                },
                Path::new("world.yaml"),
            )
            .unwrap();

        let out = check_world_consistency(&world, &[], &[]);
        assert!(
            !out.findings
                .iter()
                .any(|f| f.code == "V024" && f.severity == DiagnosticSeverity::Error),
            "nullable cascade_delete self-relation must NOT emit V024 Error: {:?}",
            out.findings
        );
        assert!(
            out.findings
                .iter()
                .any(|f| f.code == "V024" && f.severity == DiagnosticSeverity::Info),
            "expected V024 Info note for nullable cascade_delete cycle: {:?}",
            out.findings
        );
    }

    #[test]
    fn v022_catches_float_vs_int_empty_int_range_pattern_and_constant_bounds() {
        let world = Arc::new(World::new());
        let spec = r#"
openapi: 3.1.0
info: { title: Catalog }
paths:
  /items/{id}:
    get:
      operationId: getItem
      parameters:
        - name: id
          in: path
          required: true
          schema: { type: string }
      responses:
        "200":
          content:
            application/json:
              schema: { $ref: '#/components/schemas/Item' }
components:
  schemas:
    Item:
      type: object
      required: [id, qty, sku, score]
      properties:
        id: { type: string }
        qty: { type: integer, minimum: 0, maximum: 100 }
        sku: { type: string, pattern: "^[A-Z]{3}$", minLength: 3, maxLength: 3 }
        score: { type: integer, minimum: 10, maximum: 50 }
"#;
        load_schema(spec, Path::new("catalog.yaml"), &world, false).unwrap();

        let mut rules = FieldRules::default();
        // 1. Float generator on integer field `Item.qty` + empty int range `[0.2, 0.8]`
        rules.insert(
            RuleKey::Field {
                entity: "Item".into(),
                field: "qty".into(),
            },
            FieldRule::Number {
                float: true,
                min: Some(0.2),
                max: Some(0.8),
            },
        );
        // 2. Disjoint regex pattern on `Item.sku`
        rules.insert(
            RuleKey::Field {
                entity: "Item".into(),
                field: "sku".into(),
            },
            FieldRule::Pattern("^[0-9]{4}$".into()),
        );
        // 3. Constant violating numeric minimum on `Item.score`
        rules.insert(
            RuleKey::Field {
                entity: "Item".into(),
                field: "score".into(),
            },
            FieldRule::Constant(json!(5)),
        );

        world
            .configure(
                &WorldSettings {
                    overrides: rules,
                    ..WorldSettings::default()
                },
                Path::new("world.yaml"),
            )
            .unwrap();

        let out = check_world_consistency(&world, &[], &[]);
        assert!(
            out.findings.iter().any(|f| f.code == "V022"
                && f.subject == "Item.qty"
                && f.message.contains("float: true")),
            "expected V022 for float:true on Int field: {:?}",
            out.findings
        );
        assert!(
            out.findings.iter().any(|f| f.code == "V022"
                && f.subject == "Item.qty"
                && f.message.contains("no integers")),
            "expected V022 for empty integer range [0.2, 0.8]: {:?}",
            out.findings
        );
        assert!(
            out.findings
                .iter()
                .any(|f| f.code == "V022" && f.subject == "Item.sku"),
            "expected V022 for disjoint FieldRule::Pattern: {:?}",
            out.findings
        );
        assert!(
            out.findings.iter().any(|f| f.code == "V022"
                && f.subject == "Item.score"
                && f.message.contains("minimum")),
            "expected V022 for FieldRule::Constant violating minimum: {:?}",
            out.findings
        );
    }

    #[test]
    fn v023_conditional_checks_412_and_soft_delete_ignores_post() {
        let spec = r#"
openapi: 3.1.0
info: { title: Docs }
paths:
  /docs/{id}:
    post:
      operationId: postDocAction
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
    put:
      operationId: updateDoc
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
        let (table, _) = parse_openapi(spec).unwrap();
        let world = World::new();
        let behaviour = Behaviour {
            soft_delete: true,
            conditional: true,
            validate: ValidationMode::Strict,
            ..Behaviour::none()
        };

        let out = check_world_consistency(&world, &[Arc::new(table)], &[behaviour]);
        // An update of a removed record answers 410; an action on one is not modelled.
        let gone = out
            .findings
            .iter()
            .find(|f| f.code == "V023" && f.subject.contains("soft_delete"))
            .unwrap();
        assert!(gone.message.contains("PUT /docs/{id}"), "{}", gone.message);
        assert!(!gone.message.contains("POST"), "{}", gone.message);
        // `conditional` MUST complain about missing `412` on `PUT /docs/{id}`
        assert!(
            out.findings.iter().any(|f| f.code == "V023"
                && f.message.contains("412")
                && f.message.contains("PUT /docs/{id}")),
            "expected V023 for missing 412 on conditional PUT: {:?}",
            out.findings
        );
    }

    #[test]
    fn v022_intrinsic_empty_integer_scalar_range() {
        let world = World::new();
        let mut graph = EntityGraph::new();
        let item = EntityType::new(
            "Widget",
            CompositeKey::single("id"),
            Provenance::new(Rule::Explicit, "test"),
        )
        .with_field(FieldDef::new(
            "count",
            ValueSpec::Scalar(Scalar::new(ScalarKind::Int).with_constraints(Constraints {
                min: Some(0.2),
                max: Some(0.8),
                ..Constraints::default()
            })),
            false,
        ));
        graph.insert(item);
        world.add_entities(&graph).unwrap();

        let out = check_world_consistency(&world, &[], &[]);
        assert!(
            out.findings
                .iter()
                .any(|f| f.code == "V022" && f.subject == "Widget.count"),
            "expected V022 for intrinsic empty integer range [0.2, 0.8]: {:?}",
            out.findings
        );
    }
}
