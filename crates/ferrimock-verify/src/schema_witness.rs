//! Pure-Rust JSON Schema Witness Generator, API Surface Completeness,
//! Response Contract Subsumption, Tera Template Static Analysis, and
//! Sound OpenAPI Schema Subtyping (`diff_openapi_breaking`).
//!
//! Inspired by Attouche et al. (PVLDB 2022) algebraic JSON Schema witness
//! generation, backed by [`crate::sfa::Sfa`] for exact `pattern` + length
//! constraint solving with zero FFI dependencies.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, OnceLock};

use ferrimock::config::{MockCollectionConfig, ReturnConfig};
use ferrimock::engine::MockRegistry;
use ferrimock::graphql::introspection::ParsedSchema;
use ferrimock::mcp::manifest::McpManifest;
use ferrimock::spec::infer::openapi::document::{
    AdditionalProperties, JsonType, Operation, OperationTable, ParamIn, SchemaBook, SchemaKind,
    SchemaNode, SchemaRef, Segment,
};
use ferrimock::spec::validate::{
    ContractValidator, ValidationDirection, validate_value_against_json_schema,
};
use ferrimock::template::render_template;
use ferrimock::types::{
    BodySource, DynamicResponse, MockDefinition, RequestContext, UrlPattern,
    compile_uri_template_regex, looks_like_response_envelope,
};
use http::{Method, StatusCode};
use serde_json::{Map as JsonMap, Number as JsonNumber, Value as JsonValue, json};

use crate::lattice::{LowerResult, RequestDomain, run_witness_against_mocks};
use crate::sfa::{ByteSet, RegAst, Sfa, extract_named_capture_patterns};
use crate::verdict::{
    CheckCategory, CheckConfig, CheckFinding, ConcreteRequest, Counterexample, DiagnosticSeverity,
    FindingVerdict, UncheckedReason,
};

/// Maximum `$ref` recursion depth when expanding recursive JSON Schemas.
const MAX_SCHEMA_DEPTH: usize = 12;

/// Maximum DNF branch evaluations in witness generation before returning `BudgetExhausted`.
const MAX_WITNESS_BRANCHES: usize = 256;

// ============================================================================
// Canonical Algebraic JSON Schema Representation
// ============================================================================

/// Bitmask over the 7 JSON Schema primitive types.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TypeMask(u8);

impl TypeMask {
    pub const EMPTY: Self = Self(0);
    pub const NULL: Self = Self(1 << 0);
    pub const BOOL: Self = Self(1 << 1);
    pub const INTEGER: Self = Self(1 << 2);
    pub const NUMBER: Self = Self(1 << 3);
    pub const STRING: Self = Self(1 << 4);
    pub const ARRAY: Self = Self(1 << 5);
    pub const OBJECT: Self = Self(1 << 6);
    pub const ALL: Self = Self(0b0111_1111);

    #[must_use]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    #[must_use]
    pub const fn intersect(self, other: Self) -> Self {
        Self(self.0 & other.0)
    }

    #[must_use]
    pub const fn complement(self) -> Self {
        Self((!self.0) & Self::ALL.0)
    }

    #[must_use]
    pub const fn contains(self, flag: Self) -> bool {
        (self.0 & flag.0) != 0
    }

    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    #[must_use]
    pub fn from_json_type(t: JsonType) -> Self {
        match t {
            JsonType::Null => Self::NULL,
            JsonType::Boolean => Self::BOOL,
            JsonType::Integer => Self::INTEGER,
            // In JSON Schema, `number` includes `integer`.
            JsonType::Number => Self::NUMBER.union(Self::INTEGER),
            JsonType::String => Self::STRING,
            JsonType::Array => Self::ARRAY,
            JsonType::Object => Self::OBJECT,
        }
    }

    #[must_use]
    pub fn from_type_str(s: &str) -> Self {
        match s {
            "null" => Self::NULL,
            "boolean" => Self::BOOL,
            "integer" => Self::INTEGER,
            "number" => Self::NUMBER.union(Self::INTEGER),
            "string" => Self::STRING,
            "array" => Self::ARRAY,
            "object" => Self::OBJECT,
            _ => Self::ALL,
        }
    }
}

/// Numeric bound (inclusive or exclusive).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Bound {
    pub value: f64,
    pub exclusive: bool,
}

/// How undeclared object properties are constrained.
#[derive(Debug, Clone)]
pub enum AdditionalExpr {
    /// `additionalProperties: true` (default).
    AllowAll,
    /// `additionalProperties: false`.
    Forbid,
    /// `additionalProperties: { ... }`.
    Schema(Box<SchemaExpr>),
}

/// Algebraic JSON Schema expression for witness generation and exact subtyping.
#[derive(Debug, Clone)]
pub enum SchemaExpr {
    Top,
    Bottom,
    Const(JsonValue),
    Enum(Vec<JsonValue>),
    Types(TypeMask),
    Number {
        integer_only: bool,
        min: Option<Bound>,
        max: Option<Bound>,
        multiple_of: Option<f64>,
    },
    String {
        min_len: Option<usize>,
        max_len: Option<usize>,
        pattern: Option<String>,
        format: Option<String>,
    },
    Object {
        required: BTreeSet<String>,
        properties: BTreeMap<String, SchemaExpr>,
        additional: AdditionalExpr,
        min_props: Option<usize>,
        max_props: Option<usize>,
    },
    Array {
        items: Option<Box<SchemaExpr>>,
        min_items: Option<usize>,
        max_items: Option<usize>,
    },
    AllOf(Vec<SchemaExpr>),
    AnyOf(Vec<SchemaExpr>),
    OneOf(Vec<SchemaExpr>),
    Not(Box<SchemaExpr>),
}

impl SchemaExpr {
    /// Lower an OpenAPI [`SchemaRef`] + [`SchemaBook`] into [`SchemaExpr`],
    /// rejecting unsupported dynamic keywords cleanly via [`UncheckedReason`].
    pub fn from_schema_ref(sref: &SchemaRef, book: &SchemaBook) -> Result<Self, UncheckedReason> {
        let mut visiting = BTreeSet::new();
        lower_schema_ref(sref, book, &mut visiting, 0)
    }

    /// Lower a raw Draft 2020-12 JSON Schema [`serde_json::Value`] into [`SchemaExpr`].
    pub fn from_json_schema(schema: &JsonValue) -> Result<Self, UncheckedReason> {
        let mut defs: BTreeMap<String, &JsonValue> = BTreeMap::new();
        if let Some(obj) = schema.as_object() {
            for key in ["$defs", "definitions"] {
                if let Some(map) = obj.get(key).and_then(JsonValue::as_object) {
                    for (name, val) in map {
                        defs.insert(format!("#/{key}/{name}"), val);
                    }
                }
            }
            if let Some(map) = obj
                .get("components")
                .and_then(|c| c.get("schemas"))
                .and_then(JsonValue::as_object)
            {
                for (name, val) in map {
                    defs.insert(format!("#/components/schemas/{name}"), val);
                }
            }
        }
        let mut visiting = BTreeSet::new();
        lower_raw_json_schema(schema, schema, &defs, &mut visiting, 0)
    }
}

fn tighter_min(a: Option<Bound>, b: Option<Bound>) -> Option<Bound> {
    match (a, b) {
        (None, x) | (x, None) => x,
        (Some(x), Some(y)) => {
            if y.value > x.value
                || ((y.value - x.value).abs() <= f64::EPSILON && y.exclusive && !x.exclusive)
            {
                Some(y)
            } else {
                Some(x)
            }
        }
    }
}

fn tighter_max(a: Option<Bound>, b: Option<Bound>) -> Option<Bound> {
    match (a, b) {
        (None, x) | (x, None) => x,
        (Some(x), Some(y)) => {
            if y.value < x.value
                || ((y.value - x.value).abs() <= f64::EPSILON && y.exclusive && !x.exclusive)
            {
                Some(y)
            } else {
                Some(x)
            }
        }
    }
}

fn lower_schema_ref(
    sref: &SchemaRef,
    book: &SchemaBook,
    visiting: &mut BTreeSet<String>,
    depth: usize,
) -> Result<SchemaExpr, UncheckedReason> {
    if depth >= MAX_SCHEMA_DEPTH {
        return Err(UncheckedReason::BudgetExhausted {
            detail: format!("JSON Schema recursion depth exceeded limit ({MAX_SCHEMA_DEPTH})"),
        });
    }
    match sref {
        SchemaRef::Named(name) => {
            if !visiting.insert(name.to_string()) {
                return Err(UncheckedReason::BudgetExhausted {
                    detail: format!("cyclic `$ref` detected at schema `{name}`"),
                });
            }
            let result = match book.get(name.as_str()) {
                Some(node) => lower_schema_node(node, book, visiting, depth + 1),
                None => Ok(SchemaExpr::Top),
            };
            visiting.remove(name.as_str());
            result
        }
        SchemaRef::Inline(node) => lower_schema_node(node, book, visiting, depth + 1),
    }
}

fn lower_schema_node(
    node: &SchemaNode,
    book: &SchemaBook,
    visiting: &mut BTreeSet<String>,
    depth: usize,
) -> Result<SchemaExpr, UncheckedReason> {
    if depth >= MAX_SCHEMA_DEPTH {
        return Err(UncheckedReason::BudgetExhausted {
            detail: format!("JSON Schema recursion depth exceeded limit ({MAX_SCHEMA_DEPTH})"),
        });
    }

    if let Some(ref vr) = node.validation
        && vr.unique_items
    {
        return Err(UncheckedReason::UnsupportedSchemaKeyword("uniqueItems"));
    }

    let mut conjuncts: Vec<SchemaExpr> = Vec::new();

    // Types (OpenAPI 3.0 `kind` + `nullable`, or OpenAPI 3.1 `validation.types`)
    let mut mask = TypeMask::EMPTY;
    let mut has_type_constraint = false;
    if let Some(ref vr) = node.validation
        && !vr.types.is_empty()
    {
        has_type_constraint = true;
        for &jt in &vr.types {
            mask = mask.union(TypeMask::from_json_type(jt));
        }
    } else if let Some(kind) = node.kind
        && kind != SchemaKind::Any
    {
        has_type_constraint = true;
        mask = match kind {
            SchemaKind::Object => TypeMask::OBJECT,
            SchemaKind::Array => TypeMask::ARRAY,
            SchemaKind::String => TypeMask::STRING,
            SchemaKind::Integer => TypeMask::INTEGER,
            SchemaKind::Number => TypeMask::NUMBER.union(TypeMask::INTEGER),
            SchemaKind::Boolean => TypeMask::BOOL,
            SchemaKind::Any => TypeMask::ALL,
        };
    }
    if node.nullable && has_type_constraint {
        mask = mask.union(TypeMask::NULL);
    }
    if has_type_constraint {
        conjuncts.push(SchemaExpr::Types(mask));
    }

    // Const / Enum
    if let Some(ref vr) = node.validation {
        if let Some(ref c) = vr.const_value {
            conjuncts.push(SchemaExpr::Const(c.clone()));
        }
        if let Some(ref ev) = vr.enum_values {
            conjuncts.push(SchemaExpr::Enum(ev.clone()));
        }
    } else if !node.enum_values.is_empty() {
        let vals: Vec<JsonValue> = node
            .enum_values
            .iter()
            .map(|s| JsonValue::String(s.to_string()))
            .collect();
        conjuncts.push(SchemaExpr::Enum(vals));
    }

    // Numeric constraints (always retain the tighter bound when both inclusive & exclusive exist)
    let mut min_bound: Option<Bound> = None;
    let mut max_bound: Option<Bound> = None;
    if let Some(ref v) = node.validation {
        if let Some(val) = v.minimum {
            min_bound = tighter_min(
                min_bound,
                Some(Bound {
                    value: val,
                    exclusive: false,
                }),
            );
        }
        if let Some(val) = v.exclusive_minimum {
            min_bound = tighter_min(
                min_bound,
                Some(Bound {
                    value: val,
                    exclusive: true,
                }),
            );
        }
        if let Some(val) = v.maximum {
            max_bound = tighter_max(
                max_bound,
                Some(Bound {
                    value: val,
                    exclusive: false,
                }),
            );
        }
        if let Some(val) = v.exclusive_maximum {
            max_bound = tighter_max(
                max_bound,
                Some(Bound {
                    value: val,
                    exclusive: true,
                }),
            );
        }
    }
    if let Some(val) = node.constraints.min {
        min_bound = tighter_min(
            min_bound,
            Some(Bound {
                value: val,
                exclusive: false,
            }),
        );
    }
    if let Some(val) = node.constraints.max {
        max_bound = tighter_max(
            max_bound,
            Some(Bound {
                value: val,
                exclusive: false,
            }),
        );
    }
    let multiple_of = node.validation.as_ref().and_then(|v| v.multiple_of);
    let integer_only =
        has_type_constraint && mask.contains(TypeMask::INTEGER) && !mask.contains(TypeMask::NUMBER);
    if min_bound.is_some() || max_bound.is_some() || multiple_of.is_some() || integer_only {
        conjuncts.push(SchemaExpr::Number {
            integer_only,
            min: min_bound,
            max: max_bound,
            multiple_of,
        });
    }

    // String constraints
    let pattern = node
        .validation
        .as_ref()
        .and_then(|v| v.pattern.as_ref())
        .or(node.constraints.pattern.as_ref())
        .map(ToString::to_string);
    let min_len = node.constraints.min_length;
    let max_len = node.constraints.max_length;
    let format = node
        .format
        .as_ref()
        .or(node.constraints.format.as_ref())
        .map(ToString::to_string);
    if pattern.is_some() || min_len.is_some() || max_len.is_some() || format.is_some() {
        conjuncts.push(SchemaExpr::String {
            min_len,
            max_len,
            pattern,
            format,
        });
    }

    // Object constraints
    let mut required = BTreeSet::new();
    let mut properties = BTreeMap::new();
    for prop in &node.properties {
        if prop.required {
            required.insert(prop.name.to_string());
        }
        let expr = lower_schema_ref(&prop.schema, book, visiting, depth + 1)?;
        properties.insert(prop.name.to_string(), expr);
    }
    let mut additional = AdditionalExpr::AllowAll;
    let mut min_props = None;
    let mut max_props = None;
    if let Some(ref vr) = node.validation {
        for r in &vr.required {
            required.insert(r.to_string());
        }
        min_props = vr.min_properties;
        max_props = vr.max_properties;
        if let Some(ref ap) = vr.additional_properties {
            additional = match ap {
                AdditionalProperties::Bool(true) => AdditionalExpr::AllowAll,
                AdditionalProperties::Bool(false) => AdditionalExpr::Forbid,
                AdditionalProperties::Schema(sref) => AdditionalExpr::Schema(Box::new(
                    lower_schema_ref(sref, book, visiting, depth + 1)?,
                )),
            };
        }
    }
    if !required.is_empty()
        || !properties.is_empty()
        || !matches!(additional, AdditionalExpr::AllowAll)
        || min_props.is_some()
        || max_props.is_some()
    {
        conjuncts.push(SchemaExpr::Object {
            required,
            properties,
            additional,
            min_props,
            max_props,
        });
    }

    // Array constraints
    let min_items = node.validation.as_ref().and_then(|v| v.min_items);
    let max_items = node.validation.as_ref().and_then(|v| v.max_items);
    if node.items.is_some() || min_items.is_some() || max_items.is_some() {
        let items = match &node.items {
            Some(sref) => Some(Box::new(lower_schema_ref(sref, book, visiting, depth + 1)?)),
            None => None,
        };
        conjuncts.push(SchemaExpr::Array {
            items,
            min_items,
            max_items,
        });
    }

    // Combinators: allOf, oneOf, anyOf, not
    if !node.all_of.is_empty() {
        for member in &node.all_of {
            conjuncts.push(lower_schema_ref(member, book, visiting, depth + 1)?);
        }
    }
    if let Some(ref vr) = node.validation {
        if !vr.one_of.is_empty() {
            let mut branches = Vec::with_capacity(vr.one_of.len());
            for b in &vr.one_of {
                branches.push(lower_schema_ref(b, book, visiting, depth + 1)?);
            }
            conjuncts.push(SchemaExpr::OneOf(branches));
        } else if !node.one_of.is_empty() {
            let mut branches = Vec::with_capacity(node.one_of.len());
            for b in &node.one_of {
                branches.push(lower_schema_ref(b, book, visiting, depth + 1)?);
            }
            conjuncts.push(SchemaExpr::OneOf(branches));
        }
        if !vr.any_of.is_empty() {
            let mut branches = Vec::with_capacity(vr.any_of.len());
            for b in &vr.any_of {
                branches.push(lower_schema_ref(b, book, visiting, depth + 1)?);
            }
            conjuncts.push(SchemaExpr::AnyOf(branches));
        }
        if let Some(ref neg) = vr.not {
            conjuncts.push(SchemaExpr::Not(Box::new(lower_schema_ref(
                neg,
                book,
                visiting,
                depth + 1,
            )?)));
        }
    } else if !node.one_of.is_empty() {
        let mut branches = Vec::with_capacity(node.one_of.len());
        for b in &node.one_of {
            branches.push(lower_schema_ref(b, book, visiting, depth + 1)?);
        }
        conjuncts.push(SchemaExpr::OneOf(branches));
    }

    Ok(simplify_all_of(conjuncts))
}

fn lower_raw_json_schema(
    node: &JsonValue,
    root: &JsonValue,
    defs: &BTreeMap<String, &JsonValue>,
    visiting: &mut BTreeSet<String>,
    depth: usize,
) -> Result<SchemaExpr, UncheckedReason> {
    if depth >= MAX_SCHEMA_DEPTH {
        return Err(UncheckedReason::BudgetExhausted {
            detail: format!("JSON Schema recursion depth exceeded limit ({MAX_SCHEMA_DEPTH})"),
        });
    }
    match node {
        JsonValue::Bool(false) => Ok(SchemaExpr::Bottom),
        JsonValue::Object(obj) => {
            for kw in [
                "$dynamicRef",
                "$dynamicAnchor",
                "unevaluatedProperties",
                "unevaluatedItems",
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
                if obj.contains_key(kw) {
                    return Err(UncheckedReason::UnsupportedSchemaKeyword(kw));
                }
            }
            if obj.get("uniqueItems").and_then(JsonValue::as_bool) == Some(true) {
                return Err(UncheckedReason::UnsupportedSchemaKeyword("uniqueItems"));
            }

            let mut conjuncts = Vec::new();

            if let Some(ref_str) = obj.get("$ref").and_then(JsonValue::as_str) {
                if !visiting.insert(ref_str.to_string()) {
                    return Err(UncheckedReason::BudgetExhausted {
                        detail: format!("cyclic `$ref` detected at `{ref_str}`"),
                    });
                }
                let target = if ref_str == "#" {
                    Some(root)
                } else if let Some(val) = defs.get(ref_str).copied() {
                    Some(val)
                } else if let Some(ptr) = ref_str.strip_prefix('#') {
                    root.pointer(ptr)
                } else {
                    None
                };
                if let Some(target_val) = target {
                    let sub = lower_raw_json_schema(target_val, root, defs, visiting, depth + 1)?;
                    conjuncts.push(sub);
                }
                visiting.remove(ref_str);
            }

            // Type
            let mut has_type = false;
            let mut mask = TypeMask::EMPTY;
            if let Some(tval) = obj.get("type") {
                if let Some(ts) = tval.as_str() {
                    has_type = true;
                    mask = TypeMask::from_type_str(ts);
                } else if let Some(arr) = tval.as_array() {
                    has_type = true;
                    for item in arr {
                        if let Some(ts) = item.as_str() {
                            mask = mask.union(TypeMask::from_type_str(ts));
                        }
                    }
                }
            }
            if obj.get("nullable").and_then(JsonValue::as_bool) == Some(true) && has_type {
                mask = mask.union(TypeMask::NULL);
            }
            if has_type {
                conjuncts.push(SchemaExpr::Types(mask));
            }

            if let Some(c) = obj.get("const") {
                conjuncts.push(SchemaExpr::Const(c.clone()));
            }
            if let Some(arr) = obj.get("enum").and_then(JsonValue::as_array) {
                conjuncts.push(SchemaExpr::Enum(arr.clone()));
            }

            // Numeric (keep tighter bound when both minimum and exclusiveMinimum exist)
            let min_from_min = obj
                .get("minimum")
                .and_then(JsonValue::as_f64)
                .map(|v| Bound {
                    value: v,
                    exclusive: obj
                        .get("exclusiveMinimum")
                        .and_then(JsonValue::as_bool)
                        .unwrap_or(false),
                });
            let min_from_excl = obj
                .get("exclusiveMinimum")
                .and_then(JsonValue::as_f64)
                .map(|v| Bound {
                    value: v,
                    exclusive: true,
                });
            let min = tighter_min(min_from_min, min_from_excl);

            let max_from_max = obj
                .get("maximum")
                .and_then(JsonValue::as_f64)
                .map(|v| Bound {
                    value: v,
                    exclusive: obj
                        .get("exclusiveMaximum")
                        .and_then(JsonValue::as_bool)
                        .unwrap_or(false),
                });
            let max_from_excl = obj
                .get("exclusiveMaximum")
                .and_then(JsonValue::as_f64)
                .map(|v| Bound {
                    value: v,
                    exclusive: true,
                });
            let max = tighter_max(max_from_max, max_from_excl);
            let multiple_of = obj.get("multipleOf").and_then(JsonValue::as_f64);
            let integer_only =
                has_type && mask.contains(TypeMask::INTEGER) && !mask.contains(TypeMask::NUMBER);
            if min.is_some() || max.is_some() || multiple_of.is_some() || integer_only {
                conjuncts.push(SchemaExpr::Number {
                    integer_only,
                    min,
                    max,
                    multiple_of,
                });
            }

            // String
            let min_len = obj
                .get("minLength")
                .and_then(JsonValue::as_u64)
                .and_then(|u| usize::try_from(u).ok());
            let max_len = obj
                .get("maxLength")
                .and_then(JsonValue::as_u64)
                .and_then(|u| usize::try_from(u).ok());
            let pattern = obj
                .get("pattern")
                .and_then(JsonValue::as_str)
                .map(str::to_string);
            let format = obj
                .get("format")
                .and_then(JsonValue::as_str)
                .map(str::to_string);
            if min_len.is_some() || max_len.is_some() || pattern.is_some() || format.is_some() {
                conjuncts.push(SchemaExpr::String {
                    min_len,
                    max_len,
                    pattern,
                    format,
                });
            }

            // Object
            let mut required = BTreeSet::new();
            if let Some(arr) = obj.get("required").and_then(JsonValue::as_array) {
                for item in arr {
                    if let Some(s) = item.as_str() {
                        required.insert(s.to_string());
                    }
                }
            }
            let mut properties = BTreeMap::new();
            if let Some(props) = obj.get("properties").and_then(JsonValue::as_object) {
                for (k, v) in props {
                    properties.insert(
                        k.clone(),
                        lower_raw_json_schema(v, root, defs, visiting, depth + 1)?,
                    );
                }
            }
            let additional = match obj.get("additionalProperties") {
                Some(JsonValue::Bool(false)) => AdditionalExpr::Forbid,
                Some(JsonValue::Bool(true)) | None => AdditionalExpr::AllowAll,
                Some(other) => AdditionalExpr::Schema(Box::new(lower_raw_json_schema(
                    other,
                    root,
                    defs,
                    visiting,
                    depth + 1,
                )?)),
            };
            let min_props = obj
                .get("minProperties")
                .and_then(JsonValue::as_u64)
                .and_then(|u| usize::try_from(u).ok());
            let max_props = obj
                .get("maxProperties")
                .and_then(JsonValue::as_u64)
                .and_then(|u| usize::try_from(u).ok());
            if !required.is_empty()
                || !properties.is_empty()
                || !matches!(additional, AdditionalExpr::AllowAll)
                || min_props.is_some()
                || max_props.is_some()
            {
                conjuncts.push(SchemaExpr::Object {
                    required,
                    properties,
                    additional,
                    min_props,
                    max_props,
                });
            }

            // Array
            let min_items = obj
                .get("minItems")
                .and_then(JsonValue::as_u64)
                .and_then(|u| usize::try_from(u).ok());
            let max_items = obj
                .get("maxItems")
                .and_then(JsonValue::as_u64)
                .and_then(|u| usize::try_from(u).ok());
            if obj.contains_key("items") || min_items.is_some() || max_items.is_some() {
                let items = match obj.get("items") {
                    Some(v) => Some(Box::new(lower_raw_json_schema(
                        v,
                        root,
                        defs,
                        visiting,
                        depth + 1,
                    )?)),
                    None => None,
                };
                conjuncts.push(SchemaExpr::Array {
                    items,
                    min_items,
                    max_items,
                });
            }

            // Combinators
            if let Some(arr) = obj.get("allOf").and_then(JsonValue::as_array) {
                for item in arr {
                    conjuncts.push(lower_raw_json_schema(
                        item,
                        root,
                        defs,
                        visiting,
                        depth + 1,
                    )?);
                }
            }
            if let Some(arr) = obj.get("anyOf").and_then(JsonValue::as_array) {
                let mut branches = Vec::with_capacity(arr.len());
                for item in arr {
                    branches.push(lower_raw_json_schema(
                        item,
                        root,
                        defs,
                        visiting,
                        depth + 1,
                    )?);
                }
                conjuncts.push(SchemaExpr::AnyOf(branches));
            }
            if let Some(arr) = obj.get("oneOf").and_then(JsonValue::as_array) {
                let mut branches = Vec::with_capacity(arr.len());
                for item in arr {
                    branches.push(lower_raw_json_schema(
                        item,
                        root,
                        defs,
                        visiting,
                        depth + 1,
                    )?);
                }
                conjuncts.push(SchemaExpr::OneOf(branches));
            }
            if let Some(neg) = obj.get("not") {
                conjuncts.push(SchemaExpr::Not(Box::new(lower_raw_json_schema(
                    neg,
                    root,
                    defs,
                    visiting,
                    depth + 1,
                )?)));
            }

            Ok(simplify_all_of(conjuncts))
        }
        _ => Ok(SchemaExpr::Top),
    }
}

fn simplify_all_of(mut items: Vec<SchemaExpr>) -> SchemaExpr {
    items.retain(|i| !matches!(i, SchemaExpr::Top));
    if items.iter().any(|i| matches!(i, SchemaExpr::Bottom)) {
        return SchemaExpr::Bottom;
    }
    match items.len() {
        0 => SchemaExpr::Top,
        1 => items.into_iter().next().unwrap_or(SchemaExpr::Top),
        _ => SchemaExpr::AllOf(items),
    }
}

// ============================================================================
// Pure-Rust Attouche-style Witness Generator & Subtyping Checker
// ============================================================================

/// Evaluate whether a concrete [`JsonValue`] satisfies a [`SchemaExpr`].
#[must_use]
pub fn matches_schema_expr(expr: &SchemaExpr, val: &JsonValue) -> bool {
    match expr {
        SchemaExpr::Top => true,
        SchemaExpr::Bottom => false,
        SchemaExpr::Const(c) => val == c,
        SchemaExpr::Enum(vs) => vs.iter().any(|v| v == val),
        SchemaExpr::Types(mask) => match val {
            JsonValue::Null => mask.contains(TypeMask::NULL),
            JsonValue::Bool(_) => mask.contains(TypeMask::BOOL),
            JsonValue::Number(n) => {
                if n.is_i64() || n.is_u64() {
                    mask.contains(TypeMask::INTEGER) || mask.contains(TypeMask::NUMBER)
                } else if let Some(f) = n.as_f64() {
                    if f.fract() == 0.0 {
                        mask.contains(TypeMask::INTEGER) || mask.contains(TypeMask::NUMBER)
                    } else {
                        mask.contains(TypeMask::NUMBER)
                    }
                } else {
                    false
                }
            }
            JsonValue::String(_) => mask.contains(TypeMask::STRING),
            JsonValue::Array(_) => mask.contains(TypeMask::ARRAY),
            JsonValue::Object(_) => mask.contains(TypeMask::OBJECT),
        },
        SchemaExpr::Number {
            integer_only,
            min,
            max,
            multiple_of,
        } => {
            let Some(f) = val.as_f64() else {
                // In JSON Schema, numeric keywords only apply to numbers!
                return true;
            };
            if *integer_only && f.fract() != 0.0 {
                return false;
            }
            if let Some(b) = min
                && (if b.exclusive {
                    f <= b.value
                } else {
                    f < b.value
                })
            {
                return false;
            }
            if let Some(b) = max
                && (if b.exclusive {
                    f >= b.value
                } else {
                    f > b.value
                })
            {
                return false;
            }
            if let Some(m) = multiple_of
                && *m > 0.0
            {
                let ratio = f / *m;
                if (ratio - ratio.round()).abs() > 1e-9 {
                    return false;
                }
            }
            true
        }
        SchemaExpr::String {
            min_len,
            max_len,
            pattern,
            format,
        } => {
            let Some(s) = val.as_str() else {
                return true;
            };
            let char_len = s.chars().count();
            if let Some(min) = min_len
                && char_len < *min
            {
                return false;
            }
            if let Some(max) = max_len
                && char_len > *max
            {
                return false;
            }
            if let Some(pat) = pattern
                && let Ok(re) = regex::Regex::new(pat)
                && !re.is_match(s)
            {
                return false;
            }
            if let Some(fmt) = format
                && let Some(re) = compiled_format_regex(fmt)
                && !re.is_match(s)
            {
                return false;
            }
            true
        }
        SchemaExpr::Object {
            required,
            properties,
            additional,
            min_props,
            max_props,
        } => {
            let Some(obj) = val.as_object() else {
                return true;
            };
            if let Some(min) = min_props
                && obj.len() < *min
            {
                return false;
            }
            if let Some(max) = max_props
                && obj.len() > *max
            {
                return false;
            }
            for req in required {
                if !obj.contains_key(req) {
                    return false;
                }
            }
            for (k, v) in obj {
                if let Some(prop_schema) = properties.get(k) {
                    if !matches_schema_expr(prop_schema, v) {
                        return false;
                    }
                } else {
                    match additional {
                        AdditionalExpr::AllowAll => {}
                        AdditionalExpr::Forbid => return false,
                        AdditionalExpr::Schema(s) => {
                            if !matches_schema_expr(s, v) {
                                return false;
                            }
                        }
                    }
                }
            }
            true
        }
        SchemaExpr::Array {
            items,
            min_items,
            max_items,
        } => {
            let Some(arr) = val.as_array() else {
                return true;
            };
            if let Some(min) = min_items
                && arr.len() < *min
            {
                return false;
            }
            if let Some(max) = max_items
                && arr.len() > *max
            {
                return false;
            }
            if let Some(item_schema) = items {
                for item in arr {
                    if !matches_schema_expr(item_schema, item) {
                        return false;
                    }
                }
            }
            true
        }
        SchemaExpr::AllOf(items) => items.iter().all(|i| matches_schema_expr(i, val)),
        SchemaExpr::AnyOf(branches) => branches.iter().any(|b| matches_schema_expr(b, val)),
        SchemaExpr::OneOf(branches) => {
            branches
                .iter()
                .filter(|b| matches_schema_expr(b, val))
                .count()
                == 1
        }
        SchemaExpr::Not(inner) => !matches_schema_expr(inner, val),
    }
}

/// Generate a concrete JSON witness satisfying `expr`, or `Ok(None)` if
/// mathematically proved unsatisfiable.
pub fn generate_witness(
    expr: &SchemaExpr,
    max_states: usize,
) -> Result<Option<JsonValue>, UncheckedReason> {
    let mut budget = MAX_WITNESS_BRANCHES;
    let normalized = normalize_nnf(expr, false);
    solve_expr(&normalized, max_states, &mut budget, 0)
}

/// Exact JSON Schema subtyping check: $S_1 \subseteq S_2 \iff \text{UNSAT}(S_1 \land \neg S_2)$.
///
/// Returns `Ok(None)` when $S_1 \subseteq S_2$ is proved, or `Ok(Some(witness))`
/// with a concrete JSON value accepted by `sub` (`S_1`) and rejected by `sup` (`S_2`).
pub fn check_subtype(
    sub: &SchemaExpr,
    sup: &SchemaExpr,
    max_states: usize,
) -> Result<Option<JsonValue>, UncheckedReason> {
    let diff = SchemaExpr::AllOf(vec![sub.clone(), SchemaExpr::Not(Box::new(sup.clone()))]);
    let witness = generate_witness(&diff, max_states)?;
    if let Some(ref w) = witness {
        // Soundness guard: double-check every witness against exact evaluator.
        if matches_schema_expr(sub, w) && !matches_schema_expr(sup, w) {
            return Ok(witness);
        }
        return Err(UncheckedReason::WitnessVerificationMismatch {
            detail: format!("JSON Schema subtyping witness `{w}` failed self-check"),
        });
    }
    Ok(None)
}

/// Push `Not` inward into Negation Normal Form (NNF) and desugar `OneOf`.
fn normalize_nnf(expr: &SchemaExpr, negated: bool) -> SchemaExpr {
    match expr {
        SchemaExpr::Top => {
            if negated {
                SchemaExpr::Bottom
            } else {
                SchemaExpr::Top
            }
        }
        SchemaExpr::Bottom => {
            if negated {
                SchemaExpr::Top
            } else {
                SchemaExpr::Bottom
            }
        }
        SchemaExpr::Not(inner) => normalize_nnf(inner, !negated),
        SchemaExpr::AllOf(items) => {
            let mapped: Vec<SchemaExpr> = items.iter().map(|i| normalize_nnf(i, negated)).collect();
            if negated {
                SchemaExpr::AnyOf(mapped)
            } else {
                simplify_all_of(mapped)
            }
        }
        SchemaExpr::AnyOf(branches) => {
            let mapped: Vec<SchemaExpr> =
                branches.iter().map(|b| normalize_nnf(b, negated)).collect();
            if negated {
                simplify_all_of(mapped)
            } else {
                SchemaExpr::AnyOf(mapped)
            }
        }
        SchemaExpr::OneOf(branches) => {
            if branches.is_empty() {
                return if negated {
                    SchemaExpr::Top
                } else {
                    SchemaExpr::Bottom
                };
            }
            // Desugar `oneOf([A_0, ..., A_{n-1}])` -> `anyOf([A_i ∧ ∧_{j≠i} ¬A_j])`
            let mut exact_one = Vec::with_capacity(branches.len());
            for (i, bi) in branches.iter().enumerate() {
                let mut conj = vec![bi.clone()];
                for (j, bj) in branches.iter().enumerate() {
                    if i != j {
                        conj.push(SchemaExpr::Not(Box::new(bj.clone())));
                    }
                }
                exact_one.push(SchemaExpr::AllOf(conj));
            }
            normalize_nnf(&SchemaExpr::AnyOf(exact_one), negated)
        }
        SchemaExpr::Types(mask) => {
            if negated {
                let comp = mask.complement();
                if comp.is_empty() {
                    SchemaExpr::Bottom
                } else {
                    SchemaExpr::Types(comp)
                }
            } else if mask.is_empty() {
                SchemaExpr::Bottom
            } else {
                SchemaExpr::Types(*mask)
            }
        }
        SchemaExpr::Enum(values) => {
            if negated {
                let nots: Vec<SchemaExpr> = values
                    .iter()
                    .map(|v| SchemaExpr::Not(Box::new(SchemaExpr::Const(v.clone()))))
                    .collect();
                simplify_all_of(nots)
            } else if values.is_empty() {
                SchemaExpr::Bottom
            } else {
                SchemaExpr::Enum(values.clone())
            }
        }
        atom => {
            if negated {
                SchemaExpr::Not(Box::new(atom.clone()))
            } else {
                atom.clone()
            }
        }
    }
}

fn solve_expr(
    expr: &SchemaExpr,
    max_states: usize,
    budget: &mut usize,
    depth: usize,
) -> Result<Option<JsonValue>, UncheckedReason> {
    if depth >= MAX_SCHEMA_DEPTH {
        return Err(UncheckedReason::BudgetExhausted {
            detail: format!(
                "JSON Schema witness solver exceeded recursion depth ({MAX_SCHEMA_DEPTH})"
            ),
        });
    }
    if *budget == 0 {
        return Err(UncheckedReason::BudgetExhausted {
            detail: "JSON Schema witness search exceeded branch budget".to_string(),
        });
    }
    *budget = budget.saturating_sub(1);

    match expr {
        SchemaExpr::Bottom => Ok(None),
        SchemaExpr::Top => Ok(Some(json!({}))),
        SchemaExpr::AnyOf(branches) => {
            let mut first_err: Option<UncheckedReason> = None;
            for branch in branches {
                match solve_expr(branch, max_states, budget, depth + 1) {
                    Ok(Some(w)) => return Ok(Some(w)),
                    Ok(None) => {}
                    Err(e) => {
                        if first_err.is_none() {
                            first_err = Some(e);
                        }
                    }
                }
            }
            if let Some(e) = first_err {
                return Err(e);
            }
            Ok(None)
        }
        SchemaExpr::AllOf(items) => {
            // Flatten nested AllOfs and split on first AnyOf if present (DNF expansion).
            let mut flat = Vec::new();
            flatten_all_of(items, &mut flat);
            if flat.iter().any(|x| matches!(x, SchemaExpr::Bottom)) {
                return Ok(None);
            }
            if let Some(pos) = flat.iter().position(|x| matches!(x, SchemaExpr::AnyOf(_))) {
                let disj = flat.remove(pos);
                if let SchemaExpr::AnyOf(branches) = disj {
                    let mut first_err: Option<UncheckedReason> = None;
                    for branch in branches {
                        let mut next = flat.clone();
                        next.push(branch);
                        match solve_expr(&SchemaExpr::AllOf(next), max_states, budget, depth + 1) {
                            Ok(Some(w)) => return Ok(Some(w)),
                            Ok(None) => {}
                            Err(e) => {
                                if first_err.is_none() {
                                    first_err = Some(e);
                                }
                            }
                        }
                    }
                    if let Some(e) = first_err {
                        return Err(e);
                    }
                    return Ok(None);
                }
            }
            solve_conjunction(&flat, max_states, budget, depth + 1)
        }
        other => solve_conjunction(std::slice::from_ref(other), max_states, budget, depth + 1),
    }
}

fn flatten_all_of(items: &[SchemaExpr], out: &mut Vec<SchemaExpr>) {
    for item in items {
        match item {
            SchemaExpr::Top => {}
            SchemaExpr::AllOf(sub) => flatten_all_of(sub, out),
            other => out.push(other.clone()),
        }
    }
}

fn solve_conjunction(
    atoms: &[SchemaExpr],
    max_states: usize,
    budget: &mut usize,
    depth: usize,
) -> Result<Option<JsonValue>, UncheckedReason> {
    let full_conj = SchemaExpr::AllOf(atoms.to_vec());

    // Fast path: if any positive `Const` or `Enum` is present, test its finite candidates directly!
    for atom in atoms {
        match atom {
            SchemaExpr::Const(c) => {
                return Ok(matches_schema_expr(&full_conj, c).then(|| c.clone()));
            }
            SchemaExpr::Enum(vs) => {
                for v in vs {
                    if matches_schema_expr(&full_conj, v) {
                        return Ok(Some(v.clone()));
                    }
                }
                return Ok(None);
            }
            _ => {}
        }
    }

    // Compute allowed type mask
    let mut mask = TypeMask::ALL;
    for atom in atoms {
        if let SchemaExpr::Types(m) = atom {
            mask = mask.intersect(*m);
        }
    }
    if mask.is_empty() {
        return Ok(None);
    }

    // Try each allowed JSON primitive type in a clean deterministic order
    // (Object, String, Integer, Number, Bool, Array, Null — prioritizing constrained types first!).
    let has_obj = atoms.iter().any(|a| matches!(a, SchemaExpr::Object { .. }));
    let has_str = atoms.iter().any(|a| matches!(a, SchemaExpr::String { .. }));
    let has_num = atoms.iter().any(|a| matches!(a, SchemaExpr::Number { .. }));
    let has_arr = atoms.iter().any(|a| matches!(a, SchemaExpr::Array { .. }));

    let mut try_order: Vec<TypeMask> = Vec::with_capacity(7);
    if has_obj {
        try_order.push(TypeMask::OBJECT);
    }
    if has_str {
        try_order.push(TypeMask::STRING);
    }
    if has_num {
        try_order.push(TypeMask::INTEGER);
        try_order.push(TypeMask::NUMBER);
    }
    if has_arr {
        try_order.push(TypeMask::ARRAY);
    }
    for t in [
        TypeMask::STRING,
        TypeMask::INTEGER,
        TypeMask::NUMBER,
        TypeMask::BOOL,
        TypeMask::OBJECT,
        TypeMask::ARRAY,
        TypeMask::NULL,
    ] {
        if !try_order.contains(&t) {
            try_order.push(t);
        }
    }

    let mut first_err: Option<UncheckedReason> = None;
    for candidate_type in try_order {
        if !mask.contains(candidate_type) {
            continue;
        }
        let res: Result<Option<JsonValue>, UncheckedReason> = match candidate_type {
            TypeMask::NULL => {
                let v = JsonValue::Null;
                Ok(matches_schema_expr(&full_conj, &v).then_some(v))
            }
            TypeMask::BOOL => Ok([JsonValue::Bool(true), JsonValue::Bool(false)]
                .into_iter()
                .find(|v| matches_schema_expr(&full_conj, v))),
            TypeMask::INTEGER => Ok(solve_number(atoms, true, &full_conj)),
            TypeMask::NUMBER => Ok(solve_number(atoms, false, &full_conj)),
            TypeMask::STRING => solve_string(atoms, &full_conj, max_states),
            TypeMask::ARRAY => solve_array(atoms, &full_conj, max_states, budget, depth),
            TypeMask::OBJECT => solve_object(atoms, &full_conj, max_states, budget, depth),
            _ => Ok(None),
        };
        match res {
            Ok(Some(w)) if matches_schema_expr(&full_conj, &w) => return Ok(Some(w)),
            Ok(_) => {}
            Err(e) => {
                if first_err.is_none() {
                    first_err = Some(e);
                }
            }
        }
    }

    if let Some(e) = first_err {
        return Err(e);
    }
    Ok(None)
}

#[derive(Debug, Clone, Copy)]
struct NumericInterval {
    lo: Option<Bound>,
    hi: Option<Bound>,
}

impl NumericInterval {
    fn is_empty(self) -> bool {
        if let (Some(l), Some(h)) = (self.lo, self.hi) {
            if l.value > h.value {
                return true;
            }
            if (l.value - h.value).abs() <= f64::EPSILON && (l.exclusive || h.exclusive) {
                return true;
            }
        }
        false
    }

    fn intersect(self, other: Self) -> Option<Self> {
        let iv = Self {
            lo: tighter_min(self.lo, other.lo),
            hi: tighter_max(self.hi, other.hi),
        };
        (!iv.is_empty()).then_some(iv)
    }

    fn subtract_interval(self, forbidden: Self) -> Vec<Self> {
        if forbidden.is_empty() {
            return vec![self];
        }
        let mut out = Vec::new();
        if let Some(f_lo) = forbidden.lo {
            let left = Self {
                lo: None,
                hi: Some(Bound {
                    value: f_lo.value,
                    exclusive: !f_lo.exclusive,
                }),
            };
            if let Some(piece) = self.intersect(left) {
                out.push(piece);
            }
        }
        if let Some(f_hi) = forbidden.hi {
            let right = Self {
                lo: Some(Bound {
                    value: f_hi.value,
                    exclusive: !f_hi.exclusive,
                }),
                hi: None,
            };
            if let Some(piece) = self.intersect(right) {
                out.push(piece);
            }
        }
        out
    }

    fn split_at_bound(self, boundary: Bound) -> Vec<Self> {
        let mut out = Vec::new();
        let left = Self {
            lo: None,
            hi: Some(Bound {
                value: boundary.value,
                exclusive: !boundary.exclusive,
            }),
        };
        let right = Self {
            lo: Some(boundary),
            hi: None,
        };
        if let Some(l) = self.intersect(left) {
            out.push(l);
        }
        if let Some(r) = self.intersect(right) {
            out.push(r);
        }
        out
    }

    fn punch_point(self, pt: f64) -> Vec<Self> {
        self.subtract_interval(Self {
            lo: Some(Bound {
                value: pt,
                exclusive: false,
            }),
            hi: Some(Bound {
                value: pt,
                exclusive: false,
            }),
        })
    }
}

fn f64_to_safe_i64(f: f64) -> Option<i64> {
    if !f.is_finite() || f.fract() != 0.0 {
        return None;
    }
    // `i64::MIN` is exactly -2^63; `i64::MAX + 1` is exactly 2^63 (9223372036854775808.0).
    if f < -9_223_372_036_854_775_808.0 || f >= 9_223_372_036_854_775_808.0 {
        return None;
    }
    #[allow(clippy::cast_possible_truncation)]
    Some(f as i64)
}

fn json_number_from_f64(f: f64, integer_only: bool) -> Option<JsonValue> {
    if !f.is_finite() {
        return None;
    }
    if integer_only {
        if f.fract() != 0.0 {
            return None;
        }
        return f64_to_safe_i64(f)
            .map(|i| JsonValue::Number(JsonNumber::from(i)))
            .or_else(|| JsonNumber::from_f64(f).map(JsonValue::Number));
    }
    if f.fract() == 0.0
        && let Some(i) = f64_to_safe_i64(f)
    {
        return Some(JsonValue::Number(JsonNumber::from(i)));
    }
    JsonNumber::from_f64(f).map(JsonValue::Number)
}

fn int_bounds_for_interval(iv: NumericInterval) -> Option<(Option<i64>, Option<i64>)> {
    let min_int = match iv.lo {
        None => None,
        Some(b) => {
            if b.value >= 9_223_372_036_854_775_808.0 {
                return None;
            }
            if b.value < -9_223_372_036_854_775_808.0 {
                Some(i64::MIN)
            } else if b.value.fract() == 0.0 {
                let v = f64_to_safe_i64(b.value)?;
                if b.exclusive {
                    Some(v.checked_add(1)?)
                } else {
                    Some(v)
                }
            } else {
                Some(f64_to_safe_i64(b.value.ceil())?)
            }
        }
    };
    let max_int = match iv.hi {
        None => None,
        Some(b) => {
            if b.value < -9_223_372_036_854_775_808.0 {
                return None;
            }
            if b.value >= 9_223_372_036_854_775_808.0 {
                Some(i64::MAX)
            } else if b.value.fract() == 0.0 {
                let v = f64_to_safe_i64(b.value)?;
                if b.exclusive {
                    Some(v.checked_sub(1)?)
                } else {
                    Some(v)
                }
            } else {
                Some(f64_to_safe_i64(b.value.floor())?)
            }
        }
    };
    if let (Some(lo), Some(hi)) = (min_int, max_int)
        && lo > hi
    {
        return None;
    }
    Some((min_int, max_int))
}

fn solve_number(
    atoms: &[SchemaExpr],
    integer_only: bool,
    full_conj: &SchemaExpr,
) -> Option<JsonValue> {
    let mut int_req = integer_only;
    let mut lo: Option<Bound> = None;
    let mut hi: Option<Bound> = None;
    let mut pos_mults: Vec<f64> = Vec::new();

    for atom in atoms {
        if let SchemaExpr::Number {
            integer_only: io,
            min,
            max,
            multiple_of,
        } = atom
        {
            int_req |= *io;
            lo = tighter_min(lo, *min);
            hi = tighter_max(hi, *max);
            if let Some(mo) = *multiple_of
                && mo > 0.0
                && mo.is_finite()
            {
                pos_mults.push(mo);
            }
        }
    }

    let initial = NumericInterval { lo, hi };
    if initial.is_empty() {
        return None;
    }

    // Exact interval decomposition: start from positive interval, subtract pure negated
    // intervals and negated constants, and refine at boundaries of negated integer/multipleOf atoms.
    let mut intervals = vec![initial];
    let mut has_neg_int_or_mult = false;

    for atom in atoms {
        let SchemaExpr::Not(inner) = atom else {
            continue;
        };
        match inner.as_ref() {
            SchemaExpr::Const(JsonValue::Number(n)) => {
                if let Some(pt) = n.as_f64() {
                    let mut next = Vec::new();
                    for iv in intervals {
                        next.extend(iv.punch_point(pt));
                    }
                    intervals = next;
                }
            }
            SchemaExpr::Number {
                integer_only: neg_int,
                min: neg_min,
                max: neg_max,
                multiple_of: neg_mult,
            } => {
                let pure_interval_neg = (!*neg_int || int_req) && neg_mult.is_none();
                if pure_interval_neg {
                    let forbidden = NumericInterval {
                        lo: *neg_min,
                        hi: *neg_max,
                    };
                    let mut next = Vec::new();
                    for iv in intervals {
                        next.extend(iv.subtract_interval(forbidden));
                    }
                    intervals = next;
                } else {
                    // When neg_int or neg_mult is present, numbers INSIDE the forbidden
                    // interval can still satisfy `Not(...)` by being non-integer or non-multiple.
                    // Split at the boundaries so we probe both outside AND inside regions cleanly.
                    has_neg_int_or_mult = true;
                    for bound in [*neg_min, *neg_max].into_iter().flatten() {
                        let mut next = Vec::new();
                        for iv in intervals {
                            next.extend(iv.split_at_bound(bound));
                        }
                        intervals = next;
                    }
                }
            }
            _ => {}
        }
        if intervals.is_empty() {
            return None;
        }
    }

    let largest_mult = pos_mults
        .iter()
        .copied()
        .reduce(f64::max)
        .filter(|&m| m > 0.0);

    for iv in intervals {
        if int_req {
            let Some((min_i, max_i)) = int_bounds_for_interval(iv) else {
                continue;
            };
            let mut int_cands: Vec<i64> = Vec::new();
            match (min_i, max_i) {
                (Some(a), Some(b)) => {
                    int_cands.push(a);
                    int_cands.push(a.midpoint(b));
                    int_cands.push(b);
                    for delta in 1i64..=4 {
                        if let Some(v) = a.checked_add(delta)
                            && v <= b
                        {
                            int_cands.push(v);
                        }
                    }
                    if a <= 0 && 0 <= b {
                        int_cands.push(0);
                    }
                    if a <= 1 && 1 <= b {
                        int_cands.push(1);
                    }
                }
                (Some(a), None) => {
                    if a <= 0 {
                        int_cands.push(0);
                    }
                    if a <= 1 {
                        int_cands.push(1);
                    }
                    for delta in 0i64..=8 {
                        if let Some(v) = a.checked_add(delta) {
                            int_cands.push(v);
                        }
                    }
                }
                (None, Some(b)) => {
                    if 0 <= b {
                        int_cands.push(0);
                    }
                    if -1 <= b {
                        int_cands.push(-1);
                    }
                    for delta in 0i64..=8 {
                        if let Some(v) = b.checked_sub(delta) {
                            int_cands.push(v);
                        }
                    }
                }
                (None, None) => {
                    int_cands.extend([0, 1, -1, 2, -2, 3, 5, 7]);
                }
            }

            for i in int_cands {
                let val = JsonValue::Number(JsonNumber::from(i));
                if matches_schema_expr(full_conj, &val) {
                    return Some(val);
                }
            }

            // Exact multipleOf search inside `[min_i, max_i]`
            if let Some(m) = largest_mult {
                #[allow(clippy::cast_precision_loss)]
                let start_k = match (min_i, max_i) {
                    (Some(a), _) => (a as f64 / m).ceil(),
                    (None, Some(b)) => (b as f64 / m).floor() - 64.0,
                    (None, None) => 0.0,
                };
                for step in 0..1024 {
                    let k = start_k + f64::from(step);
                    let candidate = k * m;
                    if let Some(b) = max_i {
                        #[allow(clippy::cast_precision_loss)]
                        if candidate > b as f64 + 1e-9 {
                            break;
                        }
                    }
                    if let Some(val) = json_number_from_f64(candidate.round(), true)
                        && matches_schema_expr(full_conj, &val)
                    {
                        return Some(val);
                    }
                }
            }
            continue;
        }

        // Real (`number`) witness synthesis for exact interval `iv`
        let mut cands: Vec<f64> = Vec::new();
        match (iv.lo, iv.hi) {
            (Some(l), Some(h)) => {
                let a = l.value;
                let b = h.value;
                if (a - b).abs() <= f64::EPSILON {
                    if !l.exclusive && !h.exclusive {
                        cands.push(a);
                    }
                } else {
                    let mid = f64::midpoint(a, b);
                    cands.push(mid);
                    cands.push(f64::mul_add(b - a, 0.25, a));
                    cands.push(f64::mul_add(b - a, 0.75, a));
                    if !l.exclusive {
                        cands.push(a);
                    }
                    if !h.exclusive {
                        cands.push(b);
                    }
                    let next_int = a.floor() + 1.0;
                    if next_int < b {
                        cands.push(next_int);
                    }
                    if has_neg_int_or_mult {
                        // Also try a guaranteed non-integer inside `(a, b)`
                        let non_int = if mid.fract() == 0.0 {
                            f64::midpoint(a, mid)
                        } else {
                            mid
                        };
                        cands.push(non_int);
                    }
                }
            }
            (Some(l), None) => {
                let a = l.value;
                if !l.exclusive {
                    cands.push(a);
                }
                cands.push(a + 1.0);
                cands.push(a + 0.5);
                cands.push(a + 0.25);
                cands.push(a + 2.0);
                if a < 0.0 {
                    cands.push(0.0);
                }
                if a < 1.0 {
                    cands.push(1.0);
                }
            }
            (None, Some(h)) => {
                let b = h.value;
                if !h.exclusive {
                    cands.push(b);
                }
                cands.push(b - 1.0);
                cands.push(b - 0.5);
                cands.push(b - 0.25);
                cands.push(b - 2.0);
                if b > 0.0 {
                    cands.push(0.0);
                }
                if b > -1.0 {
                    cands.push(-1.0);
                }
            }
            (None, None) => {
                cands.extend([0.0, 1.0, 0.5, -1.0, 2.0, 1.5, 0.25, 3.0]);
            }
        }

        for f in cands {
            if let Some(val) = json_number_from_f64(f, false)
                && matches_schema_expr(full_conj, &val)
            {
                return Some(val);
            }
        }

        // Exact `multipleOf` lattice search inside `iv`
        if let Some(m) = largest_mult {
            let start_k = match (iv.lo, iv.hi) {
                (Some(l), _) => (l.value / m).ceil(),
                (None, Some(h)) => (h.value / m).floor() - 64.0,
                (None, None) => 0.0,
            };
            for step in 0..1024 {
                let k = start_k + f64::from(step);
                let candidate = k * m;
                if let Some(h) = iv.hi
                    && candidate > h.value + 1e-9
                {
                    break;
                }
                if let Some(val) = json_number_from_f64(candidate, false)
                    && matches_schema_expr(full_conj, &val)
                {
                    return Some(val);
                }
            }
        }
    }

    None
}

fn format_regex(fmt: &str) -> Option<&'static str> {
    match fmt {
        "uuid" => {
            Some(r"^[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}$")
        }
        "date" => Some(r"^[0-9]{4}-(?:0[1-9]|1[0-2])-(?:0[1-9]|[12][0-9]|3[01])$"),
        "date-time" => Some(
            r"^[0-9]{4}-(?:0[1-9]|1[0-2])-(?:0[1-9]|[12][0-9]|3[01])[Tt](?:[01][0-9]|2[0-3]):[0-5][0-9]:[0-5][0-9](?:\.[0-9]+)?(?:[Zz]|[+-](?:[01][0-9]|2[0-3]):[0-5][0-9])$",
        ),
        "email" | "idn-email" => {
            Some(r"^[a-zA-Z0-9.!#$%&'*+/=?^_`{|}~-]+@[a-zA-Z0-9-]+(?:\.[a-zA-Z0-9-]+)+$")
        }
        "ipv4" => Some(
            r"^(?:(?:25[0-5]|2[0-4][0-9]|1[0-9]{2}|[1-9]?[0-9])\.){3}(?:25[0-5]|2[0-4][0-9]|1[0-9]{2}|[1-9]?[0-9])$",
        ),
        "uri" | "url" | "iri" => {
            Some(r"^[a-zA-Z][a-zA-Z0-9+.-]*://[a-zA-Z0-9._~:/?#\[\]@!$&'()*+,;=%-]+$")
        }
        _ => None,
    }
}

fn compiled_format_regex(fmt: &str) -> Option<&'static regex::Regex> {
    static UUID_RE: OnceLock<Option<regex::Regex>> = OnceLock::new();
    static DATE_RE: OnceLock<Option<regex::Regex>> = OnceLock::new();
    static DATETIME_RE: OnceLock<Option<regex::Regex>> = OnceLock::new();
    static EMAIL_RE: OnceLock<Option<regex::Regex>> = OnceLock::new();
    static IPV4_RE: OnceLock<Option<regex::Regex>> = OnceLock::new();
    static URI_RE: OnceLock<Option<regex::Regex>> = OnceLock::new();

    let cell = match fmt {
        "uuid" => &UUID_RE,
        "date" => &DATE_RE,
        "date-time" => &DATETIME_RE,
        "email" | "idn-email" => &EMAIL_RE,
        "ipv4" => &IPV4_RE,
        "uri" | "url" | "iri" => &URI_RE,
        _ => return None,
    };
    cell.get_or_init(|| format_regex(fmt).and_then(|pat| regex::Regex::new(pat).ok()))
        .as_ref()
}

fn solve_string(
    atoms: &[SchemaExpr],
    full_conj: &SchemaExpr,
    max_states: usize,
) -> Result<Option<JsonValue>, UncheckedReason> {
    let mut lang = Sfa::all_utf8();
    let mut requested_format: Option<String> = None;

    for atom in atoms {
        match atom {
            SchemaExpr::String {
                min_len,
                max_len,
                pattern,
                format,
            } => {
                if min_len.is_some() || max_len.is_some() {
                    let len_sfa = Sfa::from_length_bounds(*min_len, *max_len, max_states)?;
                    lang = lang.intersect(&len_sfa, max_states)?;
                }
                if let Some(pat) = pattern {
                    let pat_sfa = Sfa::from_regex(pat, max_states)?;
                    lang = lang.intersect(&pat_sfa, max_states)?;
                }
                if let Some(fmt) = format {
                    requested_format = Some(fmt.clone());
                    if let Some(fmt_re) = format_regex(fmt) {
                        let fmt_sfa = Sfa::from_regex(fmt_re, max_states)?;
                        lang = lang.intersect(&fmt_sfa, max_states)?;
                    }
                }
            }
            SchemaExpr::Not(inner) => match inner.as_ref() {
                SchemaExpr::Const(JsonValue::String(s)) => {
                    lang = lang.difference(&Sfa::literal(s), max_states)?;
                }
                SchemaExpr::String {
                    min_len,
                    max_len,
                    pattern,
                    format,
                } => {
                    let mut neg_lang = Sfa::all_utf8();
                    if min_len.is_some() || max_len.is_some() {
                        let len_sfa = Sfa::from_length_bounds(*min_len, *max_len, max_states)?;
                        neg_lang = neg_lang.intersect(&len_sfa, max_states)?;
                    }
                    if let Some(pat) = pattern {
                        let pat_sfa = Sfa::from_regex(pat, max_states)?;
                        neg_lang = neg_lang.intersect(&pat_sfa, max_states)?;
                    }
                    if let Some(fmt) = format {
                        if let Some(fmt_re) = format_regex(fmt) {
                            let fmt_sfa = Sfa::from_regex(fmt_re, max_states)?;
                            neg_lang = neg_lang.intersect(&fmt_sfa, max_states)?;
                        } else {
                            return Err(UncheckedReason::UnsupportedSchemaKeyword("format"));
                        }
                    }
                    lang = lang.difference(&neg_lang, max_states)?;
                }
                _ => {}
            },
            _ => {}
        }
    }

    if lang.is_empty() {
        return Ok(None);
    }

    // Prefer a canonical format sample when `format` is requested and accepted by `lang`.
    if let Some(ref fmt) = requested_format
        && let Some(sample) = sample_for_format(fmt)
        && lang.accepts(sample)
    {
        let v = JsonValue::String(sample.to_string());
        if matches_schema_expr(full_conj, &v) {
            return Ok(Some(v));
        }
    }

    let mut avoid = ByteSet::range(0x00, 0x1F);
    avoid.insert(0x7F);
    if let Some(w) = lang.shortest_witness_avoiding(avoid) {
        let v = JsonValue::String(w);
        if matches_schema_expr(full_conj, &v) {
            return Ok(Some(v));
        }
    }
    Ok(None)
}

fn sample_for_format(fmt: &str) -> Option<&'static str> {
    match fmt {
        "uuid" => Some("00000000-0000-4000-8000-000000000000"),
        "email" | "idn-email" => Some("user@example.com"),
        "date-time" => Some("2026-01-01T00:00:00Z"),
        "date" => Some("2026-01-01"),
        "time" => Some("00:00:00Z"),
        "uri" | "url" | "iri" => Some("https://example.com"),
        "ipv4" => Some("127.0.0.1"),
        "ipv6" => Some("::1"),
        "hostname" => Some("example.com"),
        _ => None,
    }
}

struct NegArr {
    items: Option<SchemaExpr>,
    min_items: Option<usize>,
    max_items: Option<usize>,
}

fn matches_neg_arr(neg: &NegArr, arr: &[JsonValue]) -> bool {
    if let Some(min) = neg.min_items
        && arr.len() < min
    {
        return false;
    }
    if let Some(max) = neg.max_items
        && arr.len() > max
    {
        return false;
    }
    if let Some(ref item_schema) = neg.items {
        for item in arr {
            if !matches_schema_expr(item_schema, item) {
                return false;
            }
        }
    }
    true
}

fn solve_array(
    atoms: &[SchemaExpr],
    full_conj: &SchemaExpr,
    max_states: usize,
    budget: &mut usize,
    depth: usize,
) -> Result<Option<JsonValue>, UncheckedReason> {
    let mut min_items = 0usize;
    let mut max_items: Option<usize> = None;
    let mut pos_item_schemas: Vec<SchemaExpr> = Vec::new();
    let mut neg_arrays: Vec<NegArr> = Vec::new();
    let mut neg_consts: Vec<&Vec<JsonValue>> = Vec::new();

    for atom in atoms {
        match atom {
            SchemaExpr::Array {
                items,
                min_items: mi,
                max_items: ma,
            } => {
                if let Some(m) = *mi {
                    min_items = min_items.max(m);
                }
                if let Some(m) = *ma {
                    max_items = Some(max_items.map_or(m, |prev| prev.min(m)));
                }
                if let Some(it) = items {
                    pos_item_schemas.push((**it).clone());
                }
            }
            SchemaExpr::Not(inner) => match inner.as_ref() {
                SchemaExpr::Array {
                    items,
                    min_items: nmi,
                    max_items: nma,
                } => {
                    neg_arrays.push(NegArr {
                        items: items.as_deref().cloned(),
                        min_items: *nmi,
                        max_items: *nma,
                    });
                }
                SchemaExpr::Const(JsonValue::Array(arr)) => {
                    neg_consts.push(arr);
                }
                _ => {}
            },
            _ => {}
        }
    }

    if let Some(max) = max_items
        && min_items > max
    {
        return Ok(None);
    }

    let pos_items = simplify_all_of(pos_item_schemas);

    // 1. Build minimal valid baseline of length `min_items`
    let mut base = Vec::with_capacity(min_items);
    let default_elem = if min_items > 0 {
        let Some(elem) = solve_expr(
            &normalize_nnf(&pos_items, false),
            max_states,
            budget,
            depth + 1,
        )?
        else {
            return Ok(None);
        };
        for _ in 0..min_items {
            base.push(elem.clone());
        }
        Some(elem)
    } else {
        None
    };

    let val = JsonValue::Array(base.clone());
    if matches_schema_expr(full_conj, &val) {
        return Ok(Some(val));
    }

    let mut ctx = ArrayNegCtx {
        pos_items: &pos_items,
        default_elem,
        min_items,
        max_items,
        neg_arrays: &neg_arrays,
        neg_consts: &neg_consts,
        full_conj,
        max_states,
    };
    falsify_array_negations(&base, 0, &mut ctx, budget, depth)
}

struct ArrayNegCtx<'a> {
    pos_items: &'a SchemaExpr,
    default_elem: Option<JsonValue>,
    min_items: usize,
    max_items: Option<usize>,
    neg_arrays: &'a [NegArr],
    neg_consts: &'a [&'a Vec<JsonValue>],
    full_conj: &'a SchemaExpr,
    max_states: usize,
}

impl ArrayNegCtx<'_> {
    fn get_default_elem(
        &mut self,
        budget: &mut usize,
        depth: usize,
    ) -> Result<Option<JsonValue>, UncheckedReason> {
        if let Some(ref e) = self.default_elem {
            return Ok(Some(e.clone()));
        }
        let elem = solve_expr(
            &normalize_nnf(self.pos_items, false),
            self.max_states,
            budget,
            depth + 1,
        )?;
        self.default_elem.clone_from(&elem);
        Ok(elem)
    }
}

fn falsify_array_negations(
    cand: &[JsonValue],
    neg_idx: usize,
    ctx: &mut ArrayNegCtx<'_>,
    budget: &mut usize,
    depth: usize,
) -> Result<Option<JsonValue>, UncheckedReason> {
    if *budget == 0 {
        return Err(UncheckedReason::BudgetExhausted {
            detail: "array negation solver exceeded branch budget".to_string(),
        });
    }

    let Some(neg) = ctx.neg_arrays.get(neg_idx) else {
        let v = JsonValue::Array(cand.to_vec());
        if matches_schema_expr(ctx.full_conj, &v) {
            return Ok(Some(v));
        }
        // If blocked by `Not(Const(Array))`, mutate to differ from every negated array constant
        if ctx.neg_consts.iter().any(|nc| nc.as_slice() == cand) {
            // Option 1: append a valid element
            if ctx.max_items.is_none_or(|mx| cand.len() < mx)
                && let Some(elem) = ctx.get_default_elem(budget, depth)?
            {
                let mut next = cand.to_vec();
                next.push(elem);
                let v = JsonValue::Array(next);
                if matches_schema_expr(ctx.full_conj, &v) {
                    return Ok(Some(v));
                }
            }
            // Option 2: pop an element
            if cand.len() > ctx.min_items {
                let mut next = cand.to_vec();
                next.pop();
                let v = JsonValue::Array(next);
                if matches_schema_expr(ctx.full_conj, &v) {
                    return Ok(Some(v));
                }
            }
            // Option 3: mutate an element at position `i` to avoid all `neg_consts` at index `i`
            for i in 0..cand.len() {
                let mut conj = vec![ctx.pos_items.clone()];
                for nc in ctx.neg_consts {
                    if let Some(el) = nc.get(i) {
                        conj.push(SchemaExpr::Not(Box::new(SchemaExpr::Const(el.clone()))));
                    }
                }
                if let Some(alt) = solve_expr(
                    &normalize_nnf(&SchemaExpr::AllOf(conj), false),
                    ctx.max_states,
                    budget,
                    depth + 1,
                )? {
                    let mut next = cand.to_vec();
                    if let Some(slot) = next.get_mut(i) {
                        *slot = alt;
                    }
                    let v = JsonValue::Array(next);
                    if matches_schema_expr(ctx.full_conj, &v) {
                        return Ok(Some(v));
                    }
                }
            }
        }
        return Ok(None);
    };

    // Fast path: `cand` already falsifies `neg`
    if !matches_neg_arr(neg, cand)
        && let Some(w) = falsify_array_negations(cand, neg_idx + 1, ctx, budget, depth)?
    {
        return Ok(Some(w));
    }

    // Strategy 1: shrink length below `neg.min_items`
    if let Some(nmi) = neg.min_items
        && cand.len() >= nmi
        && ctx.min_items < nmi
    {
        let target_len = nmi - 1;
        let shrunk = cand.get(..target_len).unwrap_or(&[]);
        if shrunk.len() >= ctx.min_items
            && ctx
                .neg_arrays
                .get(..neg_idx)
                .unwrap_or(&[])
                .iter()
                .all(|prev| !matches_neg_arr(prev, shrunk))
            && let Some(w) = falsify_array_negations(shrunk, neg_idx + 1, ctx, budget, depth)?
        {
            return Ok(Some(w));
        }
    }

    // Strategy 2: grow length above `neg.max_items`
    if let Some(nma) = neg.max_items {
        let target_len = nma + 1;
        if cand.len() < target_len
            && ctx.max_items.is_none_or(|mx| target_len <= mx)
            && let Some(elem) = ctx.get_default_elem(budget, depth)?
        {
            let mut grown = cand.to_vec();
            while grown.len() < target_len {
                grown.push(elem.clone());
            }
            if ctx
                .neg_arrays
                .get(..neg_idx)
                .unwrap_or(&[])
                .iter()
                .all(|prev| !matches_neg_arr(prev, &grown))
                && let Some(w) = falsify_array_negations(&grown, neg_idx + 1, ctx, budget, depth)?
            {
                return Ok(Some(w));
            }
        }
    }

    // Strategy 3: include an element satisfying `pos_items ∧ ¬neg.items`
    if let Some(ref ni) = neg.items
        && ctx.max_items.is_none_or(|mx| mx >= 1)
    {
        let bad_item_schema = normalize_nnf(
            &SchemaExpr::AllOf(vec![
                ctx.pos_items.clone(),
                SchemaExpr::Not(Box::new(ni.clone())),
            ]),
            false,
        );
        if let Some(bad_elem) = solve_expr(&bad_item_schema, ctx.max_states, budget, depth + 1)? {
            // Option 3a: append `bad_elem` (preserves all previous bad elements!)
            if ctx.max_items.is_none_or(|mx| cand.len() < mx) {
                let mut appended = cand.to_vec();
                appended.push(bad_elem.clone());
                if ctx
                    .neg_arrays
                    .get(..neg_idx)
                    .unwrap_or(&[])
                    .iter()
                    .all(|prev| !matches_neg_arr(prev, &appended))
                    && let Some(w) =
                        falsify_array_negations(&appended, neg_idx + 1, ctx, budget, depth)?
                {
                    return Ok(Some(w));
                }
            }
            // Option 3b: replace an existing element (needed when length is pinned at `max_items`)
            for idx in 0..cand.len() {
                let mut replaced = cand.to_vec();
                if let Some(slot) = replaced.get_mut(idx) {
                    *slot = bad_elem.clone();
                }
                if ctx
                    .neg_arrays
                    .get(..neg_idx)
                    .unwrap_or(&[])
                    .iter()
                    .all(|prev| !matches_neg_arr(prev, &replaced))
                    && let Some(w) =
                        falsify_array_negations(&replaced, neg_idx + 1, ctx, budget, depth)?
                {
                    return Ok(Some(w));
                }
            }
        }
        // Option 3c: jointly negate `neg.items` AND earlier `neg_arrays[i].items` on a single slot
        if !cand.is_empty() {
            let mut joint_conj = vec![ctx.pos_items.clone(), SchemaExpr::Not(Box::new(ni.clone()))];
            for prev in ctx.neg_arrays.get(..neg_idx).unwrap_or(&[]) {
                if let Some(ref pni) = prev.items {
                    joint_conj.push(SchemaExpr::Not(Box::new(pni.clone())));
                }
            }
            if joint_conj.len() > 2
                && let Some(joint_elem) = solve_expr(
                    &normalize_nnf(&SchemaExpr::AllOf(joint_conj), false),
                    ctx.max_states,
                    budget,
                    depth + 1,
                )?
            {
                let mut replaced = cand.to_vec();
                if let Some(first) = replaced.first_mut() {
                    *first = joint_elem;
                }
                if ctx
                    .neg_arrays
                    .get(..neg_idx)
                    .unwrap_or(&[])
                    .iter()
                    .all(|prev| !matches_neg_arr(prev, &replaced))
                    && let Some(w) =
                        falsify_array_negations(&replaced, neg_idx + 1, ctx, budget, depth)?
                {
                    return Ok(Some(w));
                }
            }
        }
    }

    Ok(None)
}

struct NegObj<'a> {
    required: &'a BTreeSet<String>,
    properties: &'a BTreeMap<String, SchemaExpr>,
    additional: &'a AdditionalExpr,
    min_props: Option<usize>,
    max_props: Option<usize>,
}

fn matches_neg_obj(neg: &NegObj<'_>, obj: &JsonMap<String, JsonValue>) -> bool {
    if let Some(min) = neg.min_props
        && obj.len() < min
    {
        return false;
    }
    if let Some(max) = neg.max_props
        && obj.len() > max
    {
        return false;
    }
    for req in neg.required {
        if !obj.contains_key(req) {
            return false;
        }
    }
    for (k, v) in obj {
        if let Some(prop_schema) = neg.properties.get(k) {
            if !matches_schema_expr(prop_schema, v) {
                return false;
            }
        } else {
            match neg.additional {
                AdditionalExpr::AllowAll => {}
                AdditionalExpr::Forbid => return false,
                AdditionalExpr::Schema(s) => {
                    if !matches_schema_expr(s, v) {
                        return false;
                    }
                }
            }
        }
    }
    true
}

struct ObjNegCtx<'a> {
    required: &'a BTreeSet<String>,
    properties: &'a BTreeMap<String, Vec<SchemaExpr>>,
    forbid_additional: bool,
    additional_schemas: &'a [SchemaExpr],
    min_props: usize,
    max_props: Option<usize>,
    neg_objs: &'a [NegObj<'a>],
    neg_consts: &'a [&'a JsonMap<String, JsonValue>],
    full_conj: &'a SchemaExpr,
    max_states: usize,
}

fn solve_object(
    atoms: &[SchemaExpr],
    full_conj: &SchemaExpr,
    max_states: usize,
    budget: &mut usize,
    depth: usize,
) -> Result<Option<JsonValue>, UncheckedReason> {
    let mut required: BTreeSet<String> = BTreeSet::new();
    let mut properties: BTreeMap<String, Vec<SchemaExpr>> = BTreeMap::new();
    let mut forbid_additional = false;
    let mut additional_schemas: Vec<SchemaExpr> = Vec::new();
    let mut min_props = 0usize;
    let mut max_props: Option<usize> = None;

    let mut neg_objs: Vec<NegObj<'_>> = Vec::new();
    let mut neg_consts: Vec<&JsonMap<String, JsonValue>> = Vec::new();

    for atom in atoms {
        match atom {
            SchemaExpr::Object {
                required: r,
                properties: p,
                additional: a,
                min_props: mip,
                max_props: map,
            } => {
                required.extend(r.iter().cloned());
                for (k, v) in p {
                    properties.entry(k.clone()).or_default().push(v.clone());
                }
                match a {
                    AdditionalExpr::AllowAll => {}
                    AdditionalExpr::Forbid => forbid_additional = true,
                    AdditionalExpr::Schema(s) => additional_schemas.push((**s).clone()),
                }
                if let Some(m) = *mip {
                    min_props = min_props.max(m);
                }
                if let Some(m) = *map {
                    max_props = Some(max_props.map_or(m, |prev| prev.min(m)));
                }
            }
            SchemaExpr::Not(inner) => match inner.as_ref() {
                SchemaExpr::Object {
                    required: nr,
                    properties: np,
                    additional: na,
                    min_props: nmi,
                    max_props: nma,
                } => {
                    neg_objs.push(NegObj {
                        required: nr,
                        properties: np,
                        additional: na,
                        min_props: *nmi,
                        max_props: *nma,
                    });
                }
                SchemaExpr::Const(JsonValue::Object(m)) => {
                    neg_consts.push(m);
                }
                _ => {}
            },
            _ => {}
        }
    }

    if let Some(max) = max_props
        && (required.len() > max || min_props > max)
    {
        return Ok(None);
    }

    // Build baseline object with all required properties.
    let mut base_map = JsonMap::new();
    for req_key in &required {
        let schema =
            prop_effective_schema(req_key, &properties, forbid_additional, &additional_schemas);
        let Some(val) = solve_expr(
            &normalize_nnf(&schema, false),
            max_states,
            budget,
            depth + 1,
        )?
        else {
            return Ok(None);
        };
        base_map.insert(req_key.clone(), val);
    }

    // Pad up to `min_props` using declared optional properties or synthetic additional properties.
    if base_map.len() < min_props {
        pad_object_to_len(
            &mut base_map,
            min_props,
            &properties,
            forbid_additional,
            &additional_schemas,
            max_states,
            budget,
            depth,
        )?;
        if base_map.len() < min_props {
            return Ok(None);
        }
    }

    let base_val = JsonValue::Object(base_map.clone());
    if matches_schema_expr(full_conj, &base_val) {
        return Ok(Some(base_val));
    }

    let ctx = ObjNegCtx {
        required: &required,
        properties: &properties,
        forbid_additional,
        additional_schemas: &additional_schemas,
        min_props,
        max_props,
        neg_objs: &neg_objs,
        neg_consts: &neg_consts,
        full_conj,
        max_states,
    };

    falsify_object_negations(&base_map, 0, &ctx, budget, depth)
}

#[allow(clippy::too_many_arguments)]
fn pad_object_to_len(
    map: &mut JsonMap<String, JsonValue>,
    target_len: usize,
    properties: &BTreeMap<String, Vec<SchemaExpr>>,
    forbid_additional: bool,
    additional_schemas: &[SchemaExpr],
    max_states: usize,
    budget: &mut usize,
    depth: usize,
) -> Result<(), UncheckedReason> {
    // 1. First pad using optional declared `properties` (works even when `additionalProperties: false`!)
    for (k, schemas) in properties {
        if map.len() >= target_len {
            break;
        }
        if map.contains_key(k) {
            continue;
        }
        let s = simplify_all_of(schemas.clone());
        if let Some(val) = solve_expr(&normalize_nnf(&s, false), max_states, budget, depth + 1)? {
            map.insert(k.clone(), val);
        }
    }

    // 2. Then pad using synthetic additional keys if allowed
    if map.len() < target_len && !forbid_additional {
        let add_schema = simplify_all_of(additional_schemas.to_vec());
        if let Some(extra_val) = solve_expr(
            &normalize_nnf(&add_schema, false),
            max_states,
            budget,
            depth + 1,
        )? {
            let mut extra_idx = 0usize;
            while map.len() < target_len {
                let key = format!("__pad_{extra_idx}");
                extra_idx += 1;
                if !map.contains_key(&key) && !properties.contains_key(&key) {
                    map.insert(key, extra_val.clone());
                }
            }
        }
    }
    Ok(())
}

fn falsify_object_negations(
    cand: &JsonMap<String, JsonValue>,
    neg_idx: usize,
    ctx: &ObjNegCtx<'_>,
    budget: &mut usize,
    depth: usize,
) -> Result<Option<JsonValue>, UncheckedReason> {
    if *budget == 0 {
        return Err(UncheckedReason::BudgetExhausted {
            detail: "object negation solver exceeded branch budget".to_string(),
        });
    }

    let Some(neg) = ctx.neg_objs.get(neg_idx) else {
        let v = JsonValue::Object(cand.clone());
        if matches_schema_expr(ctx.full_conj, &v) {
            return Ok(Some(v));
        }
        // Handle `Not(Const(Object))` when `cand` matches one of the negated constant objects
        if ctx.neg_consts.contains(&cand) {
            // Option 1: add an optional declared property
            if ctx.max_props.is_none_or(|mx| cand.len() < mx) {
                for (k, schemas) in ctx.properties {
                    if cand.contains_key(k) {
                        continue;
                    }
                    let s = simplify_all_of(schemas.clone());
                    if let Some(val) =
                        solve_expr(&normalize_nnf(&s, false), ctx.max_states, budget, depth + 1)?
                    {
                        let mut next = cand.clone();
                        next.insert(k.clone(), val);
                        let v = JsonValue::Object(next);
                        if matches_schema_expr(ctx.full_conj, &v) {
                            return Ok(Some(v));
                        }
                    }
                }
            }
            // Option 2: add a synthetic extra property
            if !ctx.forbid_additional && ctx.max_props.is_none_or(|mx| cand.len() < mx) {
                let add_pos = simplify_all_of(ctx.additional_schemas.to_vec());
                if let Some(extra_val) = solve_expr(
                    &normalize_nnf(&add_pos, false),
                    ctx.max_states,
                    budget,
                    depth + 1,
                )? {
                    let mut i = 0usize;
                    let key = loop {
                        let k = format!("__diff_{i}");
                        i += 1;
                        if !cand.contains_key(&k) && !ctx.properties.contains_key(&k) {
                            break k;
                        }
                    };
                    let mut next = cand.clone();
                    next.insert(key, extra_val);
                    let v = JsonValue::Object(next);
                    if matches_schema_expr(ctx.full_conj, &v) {
                        return Ok(Some(v));
                    }
                }
            }
            // Option 3: remove an optional property
            if cand.len() > ctx.min_props {
                for k in cand.keys() {
                    if !ctx.required.contains(k) {
                        let mut next = cand.clone();
                        next.remove(k);
                        let v = JsonValue::Object(next);
                        if matches_schema_expr(ctx.full_conj, &v) {
                            return Ok(Some(v));
                        }
                    }
                }
            }
            // Option 4: mutate an existing property value to avoid all `neg_consts` values for that key
            for k in cand.keys() {
                let pos_prop = prop_effective_schema(
                    k,
                    ctx.properties,
                    ctx.forbid_additional,
                    ctx.additional_schemas,
                );
                if matches!(pos_prop, SchemaExpr::Bottom) {
                    continue;
                }
                let mut conj = vec![pos_prop];
                for nc in ctx.neg_consts {
                    if let Some(nv) = nc.get(k) {
                        conj.push(SchemaExpr::Not(Box::new(SchemaExpr::Const(nv.clone()))));
                    }
                }
                if let Some(alt_val) = solve_expr(
                    &normalize_nnf(&SchemaExpr::AllOf(conj), false),
                    ctx.max_states,
                    budget,
                    depth + 1,
                )? {
                    let mut next = cand.clone();
                    next.insert(k.clone(), alt_val);
                    let v = JsonValue::Object(next);
                    if matches_schema_expr(ctx.full_conj, &v) {
                        return Ok(Some(v));
                    }
                }
            }
        }
        return Ok(None);
    };

    let prev_negs = ctx.neg_objs.get(..neg_idx).unwrap_or(&[]);

    // Fast path: `cand` already falsifies `neg`
    if !matches_neg_obj(neg, cand)
        && let Some(w) = falsify_object_negations(cand, neg_idx + 1, ctx, budget, depth)?
    {
        return Ok(Some(w));
    }

    // Strategy A: omit a key required by `neg` (if optional for positives and respects `min_props`)
    for nr_key in neg.required {
        if !ctx.required.contains(nr_key) && cand.contains_key(nr_key) && cand.len() > ctx.min_props
        {
            let mut next = cand.clone();
            next.remove(nr_key);
            if prev_negs.iter().all(|p| !matches_neg_obj(p, &next))
                && let Some(w) = falsify_object_negations(&next, neg_idx + 1, ctx, budget, depth)?
            {
                return Ok(Some(w));
            }
        }
    }

    // Strategy B: pick a property constrained by `neg.properties` and synthesize `pos(k) ∧ ¬neg(k)`
    // (also conjoining `¬prev_neg(k)` whenever an earlier negation would otherwise be re-satisfied!)
    for (k, neg_prop_schema) in neg.properties {
        if ctx
            .max_props
            .is_some_and(|mx| !cand.contains_key(k) && cand.len() >= mx)
        {
            continue;
        }
        let pos_prop = prop_effective_schema(
            k,
            ctx.properties,
            ctx.forbid_additional,
            ctx.additional_schemas,
        );
        if matches!(pos_prop, SchemaExpr::Bottom) {
            continue;
        }
        let mut conj = vec![pos_prop, SchemaExpr::Not(Box::new(neg_prop_schema.clone()))];
        // Also exclude earlier negations' property constraints on `k` if they constrain `k`
        let mut extra_neg_for_k = false;
        for prev in prev_negs {
            if let Some(prev_prop) = prev.properties.get(k) {
                conj.push(SchemaExpr::Not(Box::new(prev_prop.clone())));
                extra_neg_for_k = true;
            }
        }
        let diff_schema = normalize_nnf(&SchemaExpr::AllOf(conj), false);
        if let Some(bad_val) = solve_expr(&diff_schema, ctx.max_states, budget, depth + 1)? {
            let mut next = cand.clone();
            next.insert(k.clone(), bad_val);
            if prev_negs.iter().all(|p| !matches_neg_obj(p, &next))
                && let Some(w) = falsify_object_negations(&next, neg_idx + 1, ctx, budget, depth)?
            {
                return Ok(Some(w));
            }
        }
        // Fallback: if joint negation on `k` was empty because `prev` was already falsified elsewhere,
        // try negating only `neg_prop_schema`.
        if extra_neg_for_k {
            let pos_prop_only = prop_effective_schema(
                k,
                ctx.properties,
                ctx.forbid_additional,
                ctx.additional_schemas,
            );
            let single_diff = normalize_nnf(
                &SchemaExpr::AllOf(vec![
                    pos_prop_only,
                    SchemaExpr::Not(Box::new(neg_prop_schema.clone())),
                ]),
                false,
            );
            if let Some(bad_val) = solve_expr(&single_diff, ctx.max_states, budget, depth + 1)? {
                let mut next = cand.clone();
                next.insert(k.clone(), bad_val);
                if prev_negs.iter().all(|p| !matches_neg_obj(p, &next))
                    && let Some(w) =
                        falsify_object_negations(&next, neg_idx + 1, ctx, budget, depth)?
                {
                    return Ok(Some(w));
                }
            }
        }
    }

    // Strategy C: if `neg` forbids `additionalProperties` (or constrains them), add a key outside `neg.properties`
    if !matches!(neg.additional, AdditionalExpr::AllowAll)
        && ctx.max_props.is_none_or(|mx| cand.len() < mx)
    {
        // C1: try an optional declared property of `pos` that is NOT in `neg.properties`
        for (k, schemas) in ctx.properties {
            if cand.contains_key(k) || neg.properties.contains_key(k) {
                continue;
            }
            let pos_k = simplify_all_of(schemas.clone());
            let target_schema = match neg.additional {
                AdditionalExpr::Forbid => pos_k,
                AdditionalExpr::Schema(ns) => {
                    SchemaExpr::AllOf(vec![pos_k, SchemaExpr::Not(Box::new((**ns).clone()))])
                }
                AdditionalExpr::AllowAll => SchemaExpr::Bottom,
            };
            if !matches!(target_schema, SchemaExpr::Bottom)
                && let Some(val) = solve_expr(
                    &normalize_nnf(&target_schema, false),
                    ctx.max_states,
                    budget,
                    depth + 1,
                )?
            {
                let mut next = cand.clone();
                next.insert(k.clone(), val);
                if prev_negs.iter().all(|p| !matches_neg_obj(p, &next))
                    && let Some(w) =
                        falsify_object_negations(&next, neg_idx + 1, ctx, budget, depth)?
                {
                    return Ok(Some(w));
                }
            }
        }

        // C2: try a synthetic extra key when `pos` allows additional properties
        if !ctx.forbid_additional {
            let mut idx = 0usize;
            let extra_key = loop {
                let k = format!("__extra_prop_{idx}");
                idx += 1;
                if !cand.contains_key(&k)
                    && !neg.properties.contains_key(&k)
                    && !ctx.properties.contains_key(&k)
                {
                    break k;
                }
            };
            let add_pos = simplify_all_of(ctx.additional_schemas.to_vec());
            let target_schema = match neg.additional {
                AdditionalExpr::Forbid => add_pos,
                AdditionalExpr::Schema(ns) => {
                    SchemaExpr::AllOf(vec![add_pos, SchemaExpr::Not(Box::new((**ns).clone()))])
                }
                AdditionalExpr::AllowAll => SchemaExpr::Bottom,
            };
            if !matches!(target_schema, SchemaExpr::Bottom)
                && let Some(extra_val) = solve_expr(
                    &normalize_nnf(&target_schema, false),
                    ctx.max_states,
                    budget,
                    depth + 1,
                )?
            {
                let mut next = cand.clone();
                next.insert(extra_key, extra_val);
                if prev_negs.iter().all(|p| !matches_neg_obj(p, &next))
                    && let Some(w) =
                        falsify_object_negations(&next, neg_idx + 1, ctx, budget, depth)?
                {
                    return Ok(Some(w));
                }
            }
        }
    }

    // Strategy D: exceed `neg.max_props` if allowed by `pos` (padding with optional declared
    // properties even when `additionalProperties: false`!)
    if let Some(nmx) = neg.max_props {
        let target_len = nmx + 1;
        if cand.len() < target_len && ctx.max_props.is_none_or(|mx| target_len <= mx) {
            let mut next = cand.clone();
            pad_object_to_len(
                &mut next,
                target_len,
                ctx.properties,
                ctx.forbid_additional,
                ctx.additional_schemas,
                ctx.max_states,
                budget,
                depth,
            )?;
            if next.len() >= target_len
                && prev_negs.iter().all(|p| !matches_neg_obj(p, &next))
                && let Some(w) = falsify_object_negations(&next, neg_idx + 1, ctx, budget, depth)?
            {
                return Ok(Some(w));
            }
        }
    }

    // Strategy E: drop below `neg.min_props` by removing optional keys when allowed by `min_props`
    if let Some(nmi) = neg.min_props
        && cand.len() >= nmi
        && ctx.min_props < nmi
    {
        let target_len = nmi - 1;
        let optional_keys: Vec<String> = cand
            .keys()
            .filter(|k| !ctx.required.contains(*k))
            .cloned()
            .collect();
        if cand.len().saturating_sub(optional_keys.len()) <= target_len
            && target_len >= ctx.min_props
        {
            let mut next = cand.clone();
            for k in optional_keys {
                if next.len() <= target_len {
                    break;
                }
                next.remove(&k);
            }
            if next.len() < nmi
                && next.len() >= ctx.min_props
                && prev_negs.iter().all(|p| !matches_neg_obj(p, &next))
                && let Some(w) = falsify_object_negations(&next, neg_idx + 1, ctx, budget, depth)?
            {
                return Ok(Some(w));
            }
        }
    }

    Ok(None)
}

fn prop_effective_schema(
    key: &str,
    properties: &BTreeMap<String, Vec<SchemaExpr>>,
    forbid_additional: bool,
    additional_schemas: &[SchemaExpr],
) -> SchemaExpr {
    if let Some(list) = properties.get(key) {
        simplify_all_of(list.clone())
    } else if forbid_additional {
        SchemaExpr::Bottom
    } else {
        simplify_all_of(additional_schemas.to_vec())
    }
}

// ============================================================================
// Pillar 1C Checks: API Surface Completeness + Response Contracts + Tera + Diff
// ============================================================================

/// Output of Pillar 1C verification checks.
#[derive(Debug, Default)]
pub struct ContractProofOutput {
    pub findings: Vec<CheckFinding>,
    pub proved_count: usize,
}

/// Check API surface completeness across OpenAPI, MCP, and GraphQL specifications.
#[must_use]
pub fn check_api_surface_completeness(
    registry: &MockRegistry,
    openapi_tables: &[Arc<OperationTable>],
    mcp_manifests: &[Arc<McpManifest>],
    graphql_schemas: &[Arc<ParsedSchema>],
    config: &CheckConfig,
) -> ContractProofOutput {
    let mut output = ContractProofOutput::default();
    let mocks = registry.get_enabled_mocks();
    let max_states = config.max_states;

    for table in openapi_tables {
        check_openapi_completeness(table, &mocks, max_states, &mut output);
    }
    for manifest in mcp_manifests {
        check_mcp_completeness(manifest, &mocks, max_states, &mut output);
    }
    for schema in graphql_schemas {
        check_graphql_completeness(schema, &mocks, &mut output);
    }

    output
}

fn build_operation_path_sfa(
    op: &Operation,
    book: &SchemaBook,
    max_states: usize,
) -> Result<Sfa, UncheckedReason> {
    let mut parts: Vec<RegAst> = Vec::new();
    let non_slash_plus = RegAst::Repeat {
        inner: Box::new(RegAst::CharSet(
            ByteSet::range(0x21, 0x7E)
                .difference(ByteSet::single(b'/'))
                .difference(ByteSet::single(b'?'))
                .difference(ByteSet::single(b'#')),
        )),
        min: 1,
        max: None,
    };

    if op.segments.is_empty() {
        return Ok(Sfa::literal("/"));
    }

    for seg in &op.segments {
        parts.push(RegAst::literal("/"));
        match seg {
            Segment::Literal(lit) => parts.push(RegAst::literal(lit.as_str())),
            Segment::Param(param_name) => {
                let param_ast = op
                    .parameters
                    .iter()
                    .find(|p| p.location == ParamIn::Path && p.name == *param_name)
                    .and_then(|p| p.schema.as_ref())
                    .and_then(|sref| book.effective(sref))
                    .map(|node| path_param_ast(&node, &non_slash_plus))
                    .transpose()?
                    .unwrap_or_else(|| non_slash_plus.clone());
                parts.push(param_ast);
            }
        }
    }

    Sfa::compile(&RegAst::Concat(parts), max_states)
}

fn path_param_ast(node: &SchemaNode, fallback: &RegAst) -> Result<RegAst, UncheckedReason> {
    // 1. Explicit enum values
    if !node.enum_values.is_empty() {
        return Ok(RegAst::Alt(
            node.enum_values
                .iter()
                .map(|s| RegAst::literal(s.as_str()))
                .collect(),
        ));
    }
    // 2. Explicit pattern regex (intersected with non-slash path segment)
    let pat = node
        .validation
        .as_ref()
        .and_then(|v| v.pattern.as_ref())
        .or(node.constraints.pattern.as_ref());
    if let Some(p) = pat {
        let pat_ast = RegAst::from_regex(p.as_str())?;
        return Ok(RegAst::Inter(Box::new(pat_ast), Box::new(fallback.clone())));
    }
    // 3. Integer param
    if matches!(node.kind, Some(SchemaKind::Integer)) {
        return Ok(RegAst::Repeat {
            inner: Box::new(RegAst::CharSet(ByteSet::range(b'0', b'9'))),
            min: 1,
            max: None,
        });
    }
    Ok(fallback.clone())
}

fn is_unrestricted_permanent_mock(mock: &MockDefinition) -> bool {
    mock.effective_times().is_none()
        && mock.request.host.is_none()
        && mock.request.header_matchers.is_empty()
        && mock.request.query_matchers.is_empty()
        && mock.request.body_matcher.is_none()
        && mock.request.mcp_matcher.is_none()
        && mock.request.ai_matcher.is_none()
        && mock.request.graphql_matcher.is_none()
}

fn is_body_only_permanent_mock(mock: &MockDefinition) -> bool {
    mock.effective_times().is_none()
        && mock.request.host.is_none()
        && mock.request.header_matchers.is_empty()
        && mock.request.query_matchers.is_empty()
        && mock.request.body_matcher.is_some()
        && mock.request.mcp_matcher.is_none()
        && mock.request.ai_matcher.is_none()
        && mock.request.graphql_matcher.is_none()
}

fn check_openapi_completeness(
    table: &OperationTable,
    mocks: &[Arc<MockDefinition>],
    max_states: usize,
    output: &mut ContractProofOutput,
) {
    // Only permanent mocks can provide lasting API surface coverage.
    let permanent_mocks: Vec<Arc<MockDefinition>> = mocks
        .iter()
        .filter(|m| m.effective_times().is_none())
        .cloned()
        .collect();

    // Pre-lower mock path SFAs grouped by method compatibility
    let lowered_mocks: Vec<(&Arc<MockDefinition>, Option<Box<RequestDomain>>)> = mocks
        .iter()
        .map(|m| match RequestDomain::from_mock(m, max_states) {
            LowerResult::Domain(d) => (m, Some(d)),
            LowerResult::Unsat(_) | LowerResult::Unchecked(_) => (m, None),
        })
        .collect();

    for op in &table.operations {
        let op_path_sfa = match build_operation_path_sfa(op, &table.schemas, max_states) {
            Ok(s) => s,
            Err(reason) => {
                output.findings.push(CheckFinding {
                    code: "U006".to_string(),
                    rule: "unchecked-openapi-operation".to_string(),
                    category: CheckCategory::Contract,
                    severity: DiagnosticSeverity::Info,
                    verdict: FindingVerdict::Unchecked,
                    subject: op.id.to_string(),
                    message: format!("could not build path automaton for `{}`: {reason}", op.id),
                    location: None,
                    fix_hint: None,
                    counterexample: None,
                });
                continue;
            }
        };

        let body_schema_ref = op.request_body.as_ref().or_else(|| {
            op.request_content_types
                .iter()
                .find_map(|mt| mt.schema.as_ref())
        });

        let one_of_branches: Vec<SchemaRef> = body_schema_ref
            .and_then(|sref| table.schemas.effective(sref))
            .map_or_default(|node| {
                node.validation
                    .as_ref()
                    .map(|vr| {
                        if vr.one_of.is_empty() {
                            vr.any_of.clone()
                        } else {
                            vr.one_of.clone()
                        }
                    })
                    .filter(|v| !v.is_empty())
                    .unwrap_or_else(|| node.one_of.clone())
            });

        // Union path SFAs ONLY of permanent, unrestricted mocks matching this HTTP method.
        // Mocks gated on host, headers, query, body, mcp, ai, graphql, or `times`/`once`
        // MUST NOT be treated as unconditional 100% coverage!
        let mut covered_paths = Sfa::empty();
        let mut body_only_covered_paths = Sfa::empty();
        for (mock, dom_opt) in &lowered_mocks {
            let Some(dom) = dom_opt else {
                continue;
            };
            if !dom.methods.contains(&op.method) {
                continue;
            }
            if is_unrestricted_permanent_mock(mock) {
                if let Ok(u) = covered_paths.union(&dom.path, max_states) {
                    covered_paths = u;
                }
            } else if is_body_only_permanent_mock(mock)
                && let Ok(u) = body_only_covered_paths.union(&dom.path, max_states)
            {
                body_only_covered_paths = u;
            }
        }

        let mut proved_unrestricted = false;
        let path_gap = match op_path_sfa.difference(&covered_paths, max_states) {
            Ok(gap) => gap,
            Err(reason) => {
                output.findings.push(CheckFinding {
                    code: "U006".to_string(),
                    rule: "unchecked-openapi-operation".to_string(),
                    category: CheckCategory::Contract,
                    severity: DiagnosticSeverity::Info,
                    verdict: FindingVerdict::Unchecked,
                    subject: op.id.to_string(),
                    message: format!("path gap check for `{}` exceeded budget: {reason}", op.id),
                    location: None,
                    fix_hint: None,
                    counterexample: None,
                });
                continue;
            }
        };

        if path_gap.is_empty() {
            proved_unrestricted = true;
        } else {
            // Check whether `path_gap` is covered by body-gated permanent mocks when `oneOf`/`anyOf`
            // requestBody branches are present; in that case let the variant loop below test each
            // branch individually (so e.g. `BankEvent` is reported cleanly by variant name!).
            let remaining_after_body_mocks =
                if !one_of_branches.is_empty() && !body_only_covered_paths.is_empty() {
                    path_gap
                        .difference(&body_only_covered_paths, max_states)
                        .unwrap_or(path_gap)
                } else {
                    path_gap
                };

            if !remaining_after_body_mocks.is_empty() {
                let mut avoid = ByteSet::range(0x00, 0x20);
                avoid.insert(b'?');
                avoid.insert(b'#');
                if let Some(uncovered_path) =
                    remaining_after_body_mocks.shortest_witness_avoiding(avoid)
                {
                    let mut req = ConcreteRequest::new(op.method.as_str(), uncovered_path.clone());
                    if let Some(body_ref) = body_schema_ref
                        && let Ok(expr) = SchemaExpr::from_schema_ref(body_ref, &table.schemas)
                        && let Ok(Some(w)) = generate_witness(&expr, max_states)
                    {
                        req.body = Some(w.to_string());
                        req.headers
                            .push(("content-type".to_string(), "application/json".to_string()));
                    }
                    let self_verified = run_witness_against_mocks(&permanent_mocks, &req).is_none();
                    let cx = Counterexample::single(
                        format!(
                            "OpenAPI operation `{}` ({} {}) has uncovered path `{uncovered_path}`",
                            op.id, op.method, op.path
                        ),
                        req,
                        Some(format!(
                            "an unrestricted permanent mock covering OpenAPI operation `{}`",
                            op.id
                        )),
                        Some("no unrestricted permanent mock matched this request".to_string()),
                        self_verified,
                    );
                    output.findings.push(CheckFinding {
                        code: "V010".to_string(),
                        rule: "api-surface-incomplete".to_string(),
                        category: CheckCategory::Contract,
                        severity: DiagnosticSeverity::Warning,
                        verdict: FindingVerdict::Violated,
                        subject: format!("{} {}", op.method, op.path),
                        message: format!(
                            "OpenAPI operation `{}` ({} {}) is not completely covered by unrestricted permanent mocks (uncovered path: `{uncovered_path}`)",
                            op.id, op.method, op.path
                        ),
                        location: None,
                        fix_hint: Some(format!(
                            "Add or widen a permanent mock matching `{} {}` without extra header/query/host/body gates.",
                            op.method, op.path
                        )),
                        counterexample: Some(cx),
                    });
                    continue;
                }
            }
        }

        // Check `oneOf` / `anyOf` requestBody variants (e.g. discriminated union variants!)
        let mut variant_gap_found = false;
        let sample_path = op_path_sfa
            .shortest_witness()
            .unwrap_or_else(|| op.path.to_string());

        for (idx, branch_ref) in one_of_branches.iter().enumerate() {
            if let Ok(branch_expr) = SchemaExpr::from_schema_ref(branch_ref, &table.schemas)
                && let Ok(Some(witness_body)) = generate_witness(&branch_expr, max_states)
            {
                let mut req = ConcreteRequest::new(op.method.as_str(), sample_path.clone());
                req.headers
                    .push(("content-type".to_string(), "application/json".to_string()));
                req.body = Some(witness_body.to_string());

                if run_witness_against_mocks(&permanent_mocks, &req).is_none() {
                    variant_gap_found = true;
                    let variant_label = branch_ref
                        .name()
                        .map_or_else(|| format!("variant #{idx}"), ToString::to_string);
                    let cx = Counterexample::single(
                        format!(
                            "OpenAPI `{}` requestBody `oneOf` branch `{variant_label}` ({witness_body}) is uncovered",
                            op.id
                        ),
                        req,
                        Some(format!("a permanent mock matching `{variant_label}`")),
                        Some("no permanent mock matched this request body variant".to_string()),
                        true,
                    );
                    output.findings.push(CheckFinding {
                        code: "V010".to_string(),
                        rule: "api-surface-incomplete".to_string(),
                        category: CheckCategory::Contract,
                        severity: DiagnosticSeverity::Warning,
                        verdict: FindingVerdict::Violated,
                        subject: format!("{} {} [{variant_label}]", op.method, op.path),
                        message: format!(
                            "OpenAPI operation `{}` `oneOf` variant `{variant_label}` has no matching permanent mock",
                            op.id
                        ),
                        location: None,
                        fix_hint: Some(format!(
                            "Add a mock handling `{variant_label}` on `{} {}`.",
                            op.method, op.path
                        )),
                        counterexample: Some(cx),
                    });
                }
            }
        }

        if proved_unrestricted && !variant_gap_found {
            output.proved_count += 1;
        }
    }
}

fn check_mcp_completeness(
    manifest: &McpManifest,
    mocks: &[Arc<MockDefinition>],
    max_states: usize,
    output: &mut ContractProofOutput,
) {
    // Infer the MCP endpoint path from registered MCP mocks (defaulting to `/mcp`).
    let mcp_path = mocks
        .iter()
        .filter(|m| m.request.mcp_matcher.is_some())
        .find_map(|m| {
            m.request.url_patterns.first().and_then(|p| match p {
                UrlPattern::Exact(s) | UrlPattern::Prefix(s) => Some(s.clone()),
                other => Sfa::from_url_pattern(other, max_states)
                    .ok()
                    .and_then(|sfa| sfa.shortest_witness()),
            })
        })
        .unwrap_or_else(|| "/mcp".to_string());

    // 1. Tools (including `inputSchema` enum / oneOf branch coverage!)
    for tool in &manifest.tools {
        let base_args = SchemaExpr::from_json_schema(&tool.input_schema)
            .ok()
            .and_then(|expr| generate_witness(&expr, max_states).ok().flatten())
            .unwrap_or_else(|| json!({}));

        // Collect all property enum branches to test individually
        let mut arg_variants: Vec<(String, JsonValue)> = Vec::new();
        if let Some(props) = tool
            .input_schema
            .get("properties")
            .and_then(JsonValue::as_object)
        {
            for (prop_name, prop_schema) in props {
                if let Some(enum_arr) = prop_schema.get("enum").and_then(JsonValue::as_array) {
                    for enum_val in enum_arr {
                        let mut obj = base_args.as_object().cloned().unwrap_or_default();
                        obj.insert(prop_name.clone(), enum_val.clone());
                        arg_variants
                            .push((format!("{prop_name}={enum_val}"), JsonValue::Object(obj)));
                    }
                }
            }
        }
        if arg_variants.is_empty() {
            arg_variants.push(("default".to_string(), base_args));
        }

        let mut any_gap = false;
        for (variant_label, args_val) in arg_variants {
            let envelope = json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": {
                    "name": tool.name,
                    "arguments": args_val,
                }
            });
            let mut req = ConcreteRequest::new("POST", mcp_path.clone());
            req.headers
                .push(("content-type".to_string(), "application/json".to_string()));
            req.body = Some(envelope.to_string());

            if run_witness_against_mocks(mocks, &req).is_none() {
                any_gap = true;
                let cx = Counterexample::single(
                    format!(
                        "MCP tool `{}` ({variant_label}) has no matching mock on `{mcp_path}`",
                        tool.name
                    ),
                    req,
                    Some(format!(
                        "a mock matching MCP tool `{}` ({variant_label})",
                        tool.name
                    )),
                    Some("no mock matched this tools/call request".to_string()),
                    true,
                );
                output.findings.push(CheckFinding {
                    code: "V010".to_string(),
                    rule: "api-surface-incomplete".to_string(),
                    category: CheckCategory::Contract,
                    severity: DiagnosticSeverity::Warning,
                    verdict: FindingVerdict::Violated,
                    subject: format!("mcp:tool:{}[{variant_label}]", tool.name),
                    message: format!(
                        "MCP tool `{}` branch `{variant_label}` is not covered by any mock",
                        tool.name
                    ),
                    location: None,
                    fix_hint: Some(format!(
                        "Add a mock with `match.mcp.tool: \"{}\"` covering `{variant_label}`.",
                        tool.name
                    )),
                    counterexample: Some(cx),
                });
            }
        }
        if !any_gap {
            output.proved_count += 1;
        }
    }

    // 2. Resources
    for res in &manifest.resources {
        let envelope = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "resources/read",
            "params": { "uri": res.uri }
        });
        let mut req = ConcreteRequest::new("POST", mcp_path.clone());
        req.headers
            .push(("content-type".to_string(), "application/json".to_string()));
        req.body = Some(envelope.to_string());

        if run_witness_against_mocks(mocks, &req).is_none() {
            let cx = Counterexample::single(
                format!("MCP resource `{}` is not covered by any mock", res.uri),
                req,
                Some(format!("a mock matching MCP resource `{}`", res.uri)),
                Some("no mock matched this resources/read request".to_string()),
                true,
            );
            output.findings.push(CheckFinding {
                code: "V010".to_string(),
                rule: "api-surface-incomplete".to_string(),
                category: CheckCategory::Contract,
                severity: DiagnosticSeverity::Warning,
                verdict: FindingVerdict::Violated,
                subject: format!("mcp:resource:{}", res.uri),
                message: format!("MCP resource `{}` is not covered by any mock", res.uri),
                location: None,
                fix_hint: Some(format!(
                    "Add a mock with `match.mcp.resource: \"{}\"`.",
                    res.uri
                )),
                counterexample: Some(cx),
            });
        } else {
            output.proved_count += 1;
        }
    }

    // 3. Resource Templates
    for tmpl in &manifest.resource_templates {
        let sample_uri = compile_uri_template_regex(&tmpl.uri_template)
            .ok()
            .and_then(|re| Sfa::from_regex(re.as_str(), max_states).ok())
            .and_then(|sfa| sfa.shortest_witness())
            .unwrap_or_else(|| tmpl.uri_template.replace(['{', '}'], ""));

        let envelope = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "resources/read",
            "params": { "uri": sample_uri }
        });
        let mut req = ConcreteRequest::new("POST", mcp_path.clone());
        req.headers
            .push(("content-type".to_string(), "application/json".to_string()));
        req.body = Some(envelope.to_string());

        if run_witness_against_mocks(mocks, &req).is_none() {
            let cx = Counterexample::single(
                format!(
                    "MCP resource template `{}` (sample URI `{sample_uri}`) is not covered by any mock",
                    tmpl.uri_template
                ),
                req,
                Some(format!(
                    "a mock matching MCP resource template `{}`",
                    tmpl.uri_template
                )),
                Some("no mock matched this resources/read request".to_string()),
                true,
            );
            output.findings.push(CheckFinding {
                code: "V010".to_string(),
                rule: "api-surface-incomplete".to_string(),
                category: CheckCategory::Contract,
                severity: DiagnosticSeverity::Warning,
                verdict: FindingVerdict::Violated,
                subject: format!("mcp:resource_template:{}", tmpl.uri_template),
                message: format!(
                    "MCP resource template `{}` is not covered by any mock",
                    tmpl.uri_template
                ),
                location: None,
                fix_hint: Some(format!(
                    "Add a mock with `match.mcp.resource: \"{}\"`.",
                    tmpl.uri_template
                )),
                counterexample: Some(cx),
            });
        } else {
            output.proved_count += 1;
        }
    }

    // 4. Prompts
    for prompt in &manifest.prompts {
        let mut args_obj = JsonMap::new();
        for arg in &prompt.arguments {
            if arg.required {
                args_obj.insert(arg.name.clone(), JsonValue::String("sample".to_string()));
            }
        }
        let envelope = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "prompts/get",
            "params": {
                "name": prompt.name,
                "arguments": JsonValue::Object(args_obj),
            }
        });
        let mut req = ConcreteRequest::new("POST", mcp_path.clone());
        req.headers
            .push(("content-type".to_string(), "application/json".to_string()));
        req.body = Some(envelope.to_string());

        if run_witness_against_mocks(mocks, &req).is_none() {
            let cx = Counterexample::single(
                format!("MCP prompt `{}` is not covered by any mock", prompt.name),
                req,
                Some(format!("a mock matching MCP prompt `{}`", prompt.name)),
                Some("no mock matched this prompts/get request".to_string()),
                true,
            );
            output.findings.push(CheckFinding {
                code: "V010".to_string(),
                rule: "api-surface-incomplete".to_string(),
                category: CheckCategory::Contract,
                severity: DiagnosticSeverity::Warning,
                verdict: FindingVerdict::Violated,
                subject: format!("mcp:prompt:{}", prompt.name),
                message: format!("MCP prompt `{}` is not covered by any mock", prompt.name),
                location: None,
                fix_hint: Some(format!(
                    "Add a mock with `match.mcp.prompt: \"{}\"`.",
                    prompt.name
                )),
                counterexample: Some(cx),
            });
        } else {
            output.proved_count += 1;
        }
    }
}

fn check_graphql_completeness(
    schema: &ParsedSchema,
    mocks: &[Arc<MockDefinition>],
    output: &mut ContractProofOutput,
) {
    let gql_path = mocks
        .iter()
        .filter(|m| m.request.graphql_matcher.is_some())
        .find_map(|m| {
            m.request.url_patterns.first().and_then(|p| match p {
                UrlPattern::Exact(s) | UrlPattern::Prefix(s) => Some(s.clone()),
                _ => None,
            })
        })
        .unwrap_or_else(|| "/graphql".to_string());

    let roots = [
        ("query", schema.query_type.as_deref()),
        ("mutation", schema.mutation_type.as_deref()),
        ("subscription", schema.subscription_type.as_deref()),
    ];

    for (op_keyword, root_name_opt) in roots {
        let Some(root_name) = root_name_opt else {
            continue;
        };
        let Some(root_type) = schema.types.get(root_name) else {
            continue;
        };

        for field in &root_type.fields {
            if field.name.starts_with("__") {
                continue;
            }
            let query_doc = format!("{op_keyword} {} {{ {} }}", field.name, field.name);
            let body = json!({
                "query": query_doc,
                "operationName": field.name,
            });
            let mut req = ConcreteRequest::new("POST", gql_path.clone());
            req.headers
                .push(("content-type".to_string(), "application/json".to_string()));
            req.body = Some(body.to_string());

            if run_witness_against_mocks(mocks, &req).is_none() {
                let cx = Counterexample::single(
                    format!(
                        "GraphQL root {op_keyword} field `{root_name}.{}` is not covered by any mock",
                        field.name
                    ),
                    req,
                    Some(format!(
                        "a mock matching GraphQL {op_keyword} `{}`",
                        field.name
                    )),
                    Some("no mock matched this GraphQL request".to_string()),
                    true,
                );
                output.findings.push(CheckFinding {
                    code: "V010".to_string(),
                    rule: "api-surface-incomplete".to_string(),
                    category: CheckCategory::Contract,
                    severity: DiagnosticSeverity::Warning,
                    verdict: FindingVerdict::Violated,
                    subject: format!("graphql:{root_name}.{}", field.name),
                    message: format!(
                        "GraphQL {op_keyword} field `{root_name}.{}` has no matching mock",
                        field.name
                    ),
                    location: None,
                    fix_hint: Some(format!(
                        "Add a mock with `match.graphql.{op_keyword}: \"{}\"`.",
                        field.name
                    )),
                    counterexample: Some(cx),
                });
            } else {
                output.proved_count += 1;
            }
        }
    }
}

// ============================================================================
// Response Contract Subsumption + Tera Static Checks
// ============================================================================

type CachedOpTable<'a> = (&'a Arc<OperationTable>, Vec<(&'a Operation, Sfa)>);

/// Check static and Tera template response bodies against OpenAPI `OperationTable`s,
/// MCP `outputSchema`s, capture JSON injection, and `looks_like_response_envelope` hijacking.
#[must_use]
pub fn check_response_contracts(
    registry: &MockRegistry,
    openapi_tables: &[Arc<OperationTable>],
    mcp_manifests: &[Arc<McpManifest>],
    collection_configs: &[MockCollectionConfig],
    config: &CheckConfig,
) -> ContractProofOutput {
    let mut output = ContractProofOutput::default();
    let mocks = registry.get_enabled_mocks();
    let max_states = config.max_states;

    // Precompile per-operation path SFAs once per OpenAPI table to avoid O(M * O) recompilation!
    let cached_tables: Vec<CachedOpTable<'_>> = openapi_tables
        .iter()
        .map(|table| {
            let op_sfas: Vec<(&Operation, Sfa)> = table
                .operations
                .iter()
                .filter_map(|op| {
                    build_operation_path_sfa(op, &table.schemas, max_states)
                        .ok()
                        .map(|sfa| (op, sfa))
                })
                .collect();
            (table, op_sfas)
        })
        .collect();

    // 1. Standalone Tera checks (capture JSON injection + envelope hijack) apply to EVERY template mock,
    // even when no OpenAPI spec is loaded!
    for mock in &mocks {
        if let BodySource::Template { ref source, .. } = mock.response.body {
            check_tera_capture_json_injection(mock, source, max_states, &mut output);
            check_tera_envelope_hijack(mock, source, &cached_tables, max_states, &mut output);
        }
    }

    // 2. OpenAPI response contract validation for every mock matching an operation
    for (table, op_sfas) in &cached_tables {
        let validator = ContractValidator::new(Arc::clone(table));
        for mock in &mocks {
            let matching_ops = find_matching_ops_cached(&mock.request, op_sfas, max_states);
            if matching_ops.is_empty() {
                continue;
            }

            match &mock.response.body {
                BodySource::Handler { .. } | BodySource::ForeignHandler(_) => {
                    let reason = UncheckedReason::OpaqueHandler {
                        mock_id: mock.id.clone(),
                    };
                    output.findings.push(CheckFinding {
                        code: "U001".to_string(),
                        rule: "opaque-handler".to_string(),
                        category: CheckCategory::Contract,
                        severity: DiagnosticSeverity::Info,
                        verdict: FindingVerdict::Unchecked,
                        subject: mock.id.to_string(),
                        message: format!(
                            "cannot statically verify response contract for `{}`: {reason}",
                            mock.id
                        ),
                        location: mock.source_file.clone(),
                        fix_hint: None,
                        counterexample: None,
                    });
                }
                BodySource::Inline(bytes) | BodySource::FileCached(bytes) => {
                    let ct = mock_content_type(mock, bytes);
                    for op in &matching_ops {
                        let violations = validator.validate_response(
                            op,
                            mock.response.status,
                            ct.as_deref(),
                            bytes,
                        );
                        if violations.is_empty() {
                            output.proved_count += 1;
                        } else {
                            let details: Vec<String> = violations
                                .iter()
                                .map(|v| format!("{} [{}]: {}", v.pointer, v.keyword, v.message))
                                .collect();
                            output.findings.push(CheckFinding {
                                code: "V011".to_string(),
                                rule: "response-contract-drift".to_string(),
                                category: CheckCategory::Contract,
                                severity: DiagnosticSeverity::Error,
                                verdict: FindingVerdict::Violated,
                                subject: format!("{} -> {}", mock.id, op.id),
                                message: format!(
                                    "static response of mock `{}` violates OpenAPI operation `{}`: {}",
                                    mock.id,
                                    op.id,
                                    details.join("; ")
                                ),
                                location: mock.source_file.clone(),
                                fix_hint: Some(format!(
                                    "Update mock `{}` response status/headers/body to satisfy OpenAPI `{}`.",
                                    mock.id, op.id
                                )),
                                counterexample: None,
                            });
                        }
                    }
                }
                BodySource::Template { source, .. } => {
                    validate_tera_branches_against_openapi(
                        mock,
                        source,
                        &matching_ops,
                        &validator,
                        max_states,
                        &mut output,
                    );
                }
                BodySource::File(_) => {
                    output.findings.push(CheckFinding {
                        code: "U007".to_string(),
                        rule: "unchecked-file-body".to_string(),
                        category: CheckCategory::Contract,
                        severity: DiagnosticSeverity::Info,
                        verdict: FindingVerdict::Unchecked,
                        subject: mock.id.to_string(),
                        message: format!(
                            "mock `{}` reads response from an uncached external file; skipped static body check",
                            mock.id
                        ),
                        location: mock.source_file.clone(),
                        fix_hint: None,
                        counterexample: None,
                    });
                }
            }
        }

        // Also validate `states:` and `on_conflict:` responses from any provided `MockCollectionConfig`s
        for col in collection_configs {
            for mcfg in &col.mocks {
                let Some(ref m_match) = mcfg.match_config else {
                    continue;
                };
                let Ok(req_matcher) = m_match.clone().into_request_config().into_request_matcher()
                else {
                    continue;
                };
                let matching_ops = find_matching_ops_cached(&req_matcher, op_sfas, max_states);
                if matching_ops.is_empty() {
                    continue;
                }
                if let Some(ref states) = mcfg.states {
                    for (state_name, ret_cfg) in states {
                        validate_return_config_against_openapi(
                            &format!("{}.states.{state_name}", mcfg.id),
                            ret_cfg,
                            &matching_ops,
                            &validator,
                            &mut output,
                        );
                    }
                }
                if let Some(ref on_conflict) = mcfg.on_conflict {
                    validate_return_config_against_openapi(
                        &format!("{}.on_conflict", mcfg.id),
                        on_conflict,
                        &matching_ops,
                        &validator,
                        &mut output,
                    );
                }
            }
        }
    }

    // 3. MCP `outputSchema` validation
    for manifest in mcp_manifests {
        for mock in &mocks {
            let Some(ref mm) = mock.request.mcp_matcher else {
                continue;
            };
            let Some(ref tool_pat) = mm.tool else {
                continue;
            };
            for tool in &manifest.tools {
                let Some(ref out_schema) = tool.output_schema else {
                    continue;
                };
                if !tool_pat.matches(&tool.name) {
                    continue;
                }
                match &mock.response.body {
                    BodySource::Inline(bytes) | BodySource::FileCached(bytes) => {
                        validate_mcp_output_bytes(mock, &tool.name, out_schema, bytes, &mut output);
                    }
                    BodySource::Template { source, .. } => {
                        let ctx = RequestContext::new();
                        if let Ok(rendered) = render_template(source, &ctx) {
                            let dyn_resp = DynamicResponse::from_rendered_string(rendered);
                            validate_mcp_output_bytes(
                                mock,
                                &tool.name,
                                out_schema,
                                &dyn_resp.body,
                                &mut output,
                            );
                        }
                    }
                    BodySource::Handler { .. } | BodySource::ForeignHandler(_) => {
                        let reason = UncheckedReason::OpaqueHandler {
                            mock_id: mock.id.clone(),
                        };
                        output.findings.push(CheckFinding {
                            code: "U001".to_string(),
                            rule: "opaque-handler".to_string(),
                            category: CheckCategory::Contract,
                            severity: DiagnosticSeverity::Info,
                            verdict: FindingVerdict::Unchecked,
                            subject: mock.id.to_string(),
                            message: format!(
                                "cannot statically verify MCP outputSchema for `{}`: {reason}",
                                mock.id
                            ),
                            location: mock.source_file.clone(),
                            fix_hint: None,
                            counterexample: None,
                        });
                    }
                    BodySource::File(_) => {}
                }
            }
        }
    }

    output
}

fn validate_mcp_output_bytes(
    mock: &MockDefinition,
    tool_name: &str,
    output_schema: &JsonValue,
    bytes: &[u8],
    output: &mut ContractProofOutput,
) {
    let Ok(parsed) = serde_json::from_slice::<JsonValue>(bytes) else {
        return;
    };
    // Extract structured payload from JSON-RPC `result.structuredContent`, `result.content[0].text`, or top-level
    let candidate = parsed
        .get("result")
        .and_then(|r| {
            r.get("structuredContent").cloned().or_else(|| {
                r.get("content")
                    .and_then(JsonValue::as_array)
                    .and_then(|arr| arr.first())
                    .and_then(|c| c.get("text"))
                    .and_then(JsonValue::as_str)
                    .and_then(|s| serde_json::from_str::<JsonValue>(s).ok())
            })
        })
        .unwrap_or(parsed);

    let violations = validate_value_against_json_schema(
        output_schema,
        &candidate,
        ValidationDirection::Response,
    );
    if violations.is_empty() {
        output.proved_count += 1;
    } else {
        let details: Vec<String> = violations
            .iter()
            .map(|v| format!("{} [{}]: {}", v.pointer, v.keyword, v.message))
            .collect();
        output.findings.push(CheckFinding {
            code: "V011".to_string(),
            rule: "response-contract-drift".to_string(),
            category: CheckCategory::Contract,
            severity: DiagnosticSeverity::Error,
            verdict: FindingVerdict::Violated,
            subject: format!("{} -> mcp:{tool_name}", mock.id),
            message: format!(
                "response of mock `{}` violates MCP tool `{tool_name}` outputSchema: {}",
                mock.id,
                details.join("; ")
            ),
            location: mock.source_file.clone(),
            fix_hint: Some(format!(
                "Update mock `{}` response to match `{tool_name}` outputSchema.",
                mock.id
            )),
            counterexample: None,
        });
    }
}

fn validate_return_config_against_openapi(
    label: &str,
    ret_cfg: &ReturnConfig,
    matching_ops: &[&Operation],
    validator: &ContractValidator,
    output: &mut ContractProofOutput,
) {
    let cases: Vec<(u16, Option<String>, Option<String>)> = match ret_cfg {
        ReturnConfig::Template(b) => {
            vec![(200, Some("application/json".to_string()), Some(b.clone()))]
        }
        ReturnConfig::StatusShortcuts(map) => map
            .iter()
            .map(|(&code, b)| (code, Some("application/json".to_string()), Some(b.clone())))
            .collect(),
        ReturnConfig::Structured {
            status,
            headers,
            body,
            json,
            ..
        } => {
            let st = status.unwrap_or(200);
            let ct = headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
                .map(|(_, v)| v.clone())
                .or_else(|| Some("application/json".to_string()));
            let body_s = if json.is_null() {
                body.clone()
            } else {
                Some(json.to_string())
            };
            vec![(st, ct, body_s)]
        }
    };

    for (status_u16, ct, body_str) in cases {
        let Ok(status) = StatusCode::from_u16(status_u16) else {
            continue;
        };
        let bytes = body_str.as_deref().unwrap_or("").as_bytes();
        for op in matching_ops {
            let violations = validator.validate_response(op, status, ct.as_deref(), bytes);
            if violations.is_empty() {
                output.proved_count += 1;
            } else {
                let details: Vec<String> = violations
                    .iter()
                    .map(|v| format!("{} [{}]: {}", v.pointer, v.keyword, v.message))
                    .collect();
                output.findings.push(CheckFinding {
                    code: "V011".to_string(),
                    rule: "response-contract-drift".to_string(),
                    category: CheckCategory::Contract,
                    severity: DiagnosticSeverity::Error,
                    verdict: FindingVerdict::Violated,
                    subject: format!("{label} -> {}", op.id),
                    message: format!(
                        "response `{label}` violates OpenAPI operation `{}`: {}",
                        op.id,
                        details.join("; ")
                    ),
                    location: None,
                    fix_hint: Some(format!(
                        "Update `{label}` to satisfy OpenAPI operation `{}`.",
                        op.id
                    )),
                    counterexample: None,
                });
            }
        }
    }
}

fn find_matching_ops_cached<'a>(
    req: &ferrimock::types::RequestMatcher,
    op_sfas: &[(&'a Operation, Sfa)],
    max_states: usize,
) -> Vec<&'a Operation> {
    let mock_path_sfa = if req.url_patterns.is_empty() {
        Sfa::all_utf8()
    } else {
        let mut u = Sfa::empty();
        for pat in &req.url_patterns {
            if let Ok(s) = Sfa::from_url_path_pattern(pat, max_states)
                && let Ok(next) = u.union(&s, max_states)
            {
                u = next;
            }
        }
        u
    };

    let mut matched = Vec::new();
    for (op, op_sfa) in op_sfas {
        if !req.methods.is_empty() && !req.methods.contains(&op.method) {
            continue;
        }
        if let Ok(inter) = op_sfa.intersect(&mock_path_sfa, max_states)
            && !inter.is_empty()
        {
            matched.push(*op);
        }
    }
    matched
}

fn mock_content_type(mock: &MockDefinition, body: &[u8]) -> Option<String> {
    mock.response
        .headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
        .map(|(_, v)| v.clone())
        .or_else(|| {
            let trimmed = std::str::from_utf8(body).ok()?.trim_start();
            (trimmed.starts_with('{') || trimmed.starts_with('['))
                .then(|| "application/json".to_string())
        })
}

// ----------------------------------------------------------------------------
// Tera Template Static Analysis: Capture JSON Injection, Envelope Hijack, Branches
// ----------------------------------------------------------------------------

/// Detect unescaped `{{ captures.<name> }}` interpolations inside JSON templates
/// where the route's capture regex allows JSON-breaking characters (e.g. non-numeric
/// chars for unquoted values, or `"` / `\` for quoted values).
fn check_tera_capture_json_injection(
    mock: &MockDefinition,
    source: &str,
    max_states: usize,
    output: &mut ContractProofOutput,
) {
    let trimmed = source.trim();
    if !(trimmed.starts_with('{') || trimmed.starts_with('[') || trimmed.contains("\":")) {
        return;
    }

    // Collect capture regexes from URL patterns
    let mut capture_patterns: BTreeMap<String, String> = BTreeMap::new();
    for pat in &mock.request.url_patterns {
        if let UrlPattern::Regex(re) = pat {
            capture_patterns.extend(extract_named_capture_patterns(re.as_str()));
        }
    }
    if capture_patterns.is_empty() {
        return;
    }

    // Scan template for `{{ ... captures.<name> ... }}`
    let mut rest = source;
    let mut offset = 0usize;
    let mut reported_names = BTreeSet::new();

    while let Some(open_rel) = rest.find("{{") {
        let abs_open = offset + open_rel;
        let after_open = rest.get(open_rel + 2..).unwrap_or("");
        let Some(close_rel) = after_open.find("}}") else {
            break;
        };
        let expr_raw = after_open
            .get(..close_rel)
            .unwrap_or("")
            .trim()
            .trim_start_matches('-')
            .trim_end_matches('-')
            .trim();
        let abs_close = abs_open + 2 + close_rel + 2;

        // Only `json_encode` is JSON-safe (HTML `| escape` does NOT escape JSON quotes/backslashes cleanly!)
        let is_escaped = expr_raw.contains("| json_encode") || expr_raw.contains("|json_encode");

        if !is_escaped && let Some(cap_part) = expr_raw.strip_prefix("captures.") {
            let cap_name: String = cap_part
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect();

            if !cap_name.is_empty()
                && !reported_names.contains(&cap_name)
                && let Some(cap_regex) = capture_patterns.get(&cap_name)
                && let Ok(cap_sfa) = Sfa::from_regex(cap_regex, max_states)
            {
                let before_char = source
                    .get(..abs_open)
                    .and_then(|s| s.chars().rev().find(|c| !c.is_whitespace()));
                let after_char = source
                    .get(abs_close..)
                    .and_then(|s| s.chars().find(|c| !c.is_whitespace()));

                let quoted = before_char == Some('"') && after_char == Some('"');
                let unquoted_json_val = before_char == Some(':')
                    || before_char == Some('[')
                    || before_char == Some(',');

                let breaking_candidates: Vec<String> = if quoted {
                    // Check `"` AND `\` (and raw control chars) separately: HTML `| escape`
                    // turns `"` into `&quot;` (valid JSON) while leaving `\` unescaped (invalid JSON!).
                    let mut cands = Vec::new();
                    for pat in [r#"""#, r"\\", r"[\x00-\x1f]"] {
                        if let Ok(q) = Sfa::from_regex(pat, max_states)
                            && let Ok(inter) = cap_sfa.intersect(&q, max_states)
                            && let Some(w) = inter.shortest_witness()
                        {
                            cands.push(w);
                        }
                    }
                    cands
                } else if unquoted_json_val {
                    // Check if capture regex allows non-JSON-number/boolean tokens (e.g. `abc`)
                    let valid_unquoted = Sfa::from_regex(
                        r"^(?:-?(?:0|[1-9][0-9]*)(?:\.[0-9]+)?|true|false|null)$",
                        max_states,
                    )
                    .ok();
                    valid_unquoted
                        .and_then(|v| cap_sfa.difference(&v, max_states).ok())
                        .and_then(|diff| {
                            let mut avoid = ByteSet::range(0x00, 0x20);
                            avoid.insert(b'/');
                            avoid.insert(b'?');
                            avoid.insert(b'#');
                            diff.shortest_witness_avoiding(avoid)
                        })
                        .into_iter()
                        .collect()
                } else {
                    Vec::new()
                };

                for bad_cap in breaking_candidates {
                    // Verify by rendering the template with `bad_cap` and confirming JSON breaks!
                    let mut ctx = RequestContext::new();
                    for (k, pat_re) in &capture_patterns {
                        if k == &cap_name {
                            ctx.captures.insert(k.clone(), bad_cap.clone());
                        } else {
                            let fallback_val = Sfa::from_regex(pat_re, max_states)
                                .ok()
                                .and_then(|s| s.shortest_witness())
                                .unwrap_or_else(|| "1".to_string());
                            ctx.captures.insert(k.clone(), fallback_val);
                        }
                    }

                    if let Ok(rendered) = render_template(source, &ctx)
                        && serde_json::from_str::<JsonValue>(&rendered).is_err()
                    {
                        reported_names.insert(cap_name.clone());
                        let method = mock.request.methods.first().map_or("GET", Method::as_str);
                        let breaking_path = build_path_with_capture(mock, &cap_name, &bad_cap);
                        let req = ConcreteRequest::new(method, breaking_path);
                        let cx = Counterexample::single(
                            format!(
                                "Capture `{cap_name}` = `{bad_cap}` renders malformed JSON: `{}`",
                                rendered.trim()
                            ),
                            req,
                            Some("valid JSON response body".to_string()),
                            Some(format!(
                                "invalid JSON rendered from `{{{{ captures.{cap_name} }}}}`"
                            )),
                            true,
                        );
                        let kind = if quoted {
                            "unescaped quoted"
                        } else {
                            "unquoted"
                        };
                        output.findings.push(CheckFinding {
                            code: "V012".to_string(),
                            rule: "template-json-injection".to_string(),
                            category: CheckCategory::Contract,
                            severity: DiagnosticSeverity::Error,
                            verdict: FindingVerdict::Violated,
                            subject: format!("{} (captures.{cap_name})", mock.id),
                            message: format!(
                                "mock `{}` interpolates {kind} `{{{{ captures.{cap_name} }}}}` inside JSON, and route capture `{cap_regex}` allows JSON-breaking value `{bad_cap}`",
                                mock.id
                            ),
                            location: mock.source_file.clone(),
                            fix_hint: Some(format!(
                                "Pipe through `json_encode` (`{{{{ captures.{cap_name} | json_encode }}}}`) or tighten the route regex for `{cap_name}`."
                            )),
                            counterexample: Some(cx),
                        });
                        break;
                    }
                }
            }
        }

        rest = source.get(abs_close..).unwrap_or("");
        offset = abs_close;
    }
}

fn build_path_with_capture(mock: &MockDefinition, cap_name: &str, cap_val: &str) -> String {
    for pat in &mock.request.url_patterns {
        if let UrlPattern::Regex(re) = pat {
            let s = re.as_str();
            let stripped = s.trim_start_matches('^').trim_end_matches('$');
            let needle = format!("(?P<{cap_name}>");
            if let Some(start) = stripped.find(&needle) {
                let prefix = stripped.get(..start).unwrap_or("");
                let after = stripped.get(start + needle.len()..).unwrap_or("");
                let mut depth = 1usize;
                let mut end = 0usize;
                for (i, ch) in after.char_indices() {
                    if ch == '(' {
                        depth += 1;
                    } else if ch == ')' {
                        depth -= 1;
                        if depth == 0 {
                            end = i + 1;
                            break;
                        }
                    }
                }
                let suffix = after.get(end..).unwrap_or("");
                return format!("{prefix}{cap_val}{suffix}");
            }
        }
    }
    format!("/{cap_val}")
}

/// Detect `looks_like_response_envelope` hijacking: when a template renders a
/// JSON object whose top-level keys are a non-empty subset of `{"status", "headers", "body"}`,
/// `DynamicResponse::from_rendered_string` treats it as an envelope rather than a response body!
fn check_tera_envelope_hijack(
    mock: &MockDefinition,
    source: &str,
    cached_tables: &[CachedOpTable<'_>],
    max_states: usize,
    output: &mut ContractProofOutput,
) {
    let branches = extract_tera_branches(source);
    let ctx = sample_request_context_for_mock(mock, max_states);

    let mut candidate_outputs = Vec::new();
    if let Ok(full) = render_template(source, &ctx) {
        candidate_outputs.push(full);
    }
    for branch in &branches {
        if let Ok(rendered) = render_template(branch, &ctx) {
            candidate_outputs.push(rendered);
        }
    }

    for rendered in candidate_outputs {
        let trimmed = rendered.trim();
        if !looks_like_response_envelope(trimmed) {
            continue;
        }
        let Ok(JsonValue::Object(obj)) = serde_json::from_str::<JsonValue>(trimmed) else {
            continue;
        };

        // Heuristic + schema check for accidental hijacking:
        // 1. `status` is present and NOT a valid numeric HTTP status code (e.g. `{"status": "ok"}`!), OR
        // 2. `headers` is present and NOT an object of strings, OR
        // 3. An OpenAPI operation response schema expects a JSON object whose properties include `status`/`body`/`headers`!
        let status_is_non_numeric = obj
            .get("status")
            .is_some_and(|v| v.as_u64().and_then(|n| u16::try_from(n).ok()).is_none());
        let headers_is_non_object = obj.get("headers").is_some_and(|v| !v.is_object());

        let openapi_expects_payload_with_envelope_keys =
            cached_tables.iter().any(|(table, op_sfas)| {
                find_matching_ops_cached(&mock.request, op_sfas, max_states)
                    .into_iter()
                    .any(|op| {
                        op.response_for_status(mock.response.status.as_u16())
                            .and_then(|r| r.schema.as_ref())
                            .and_then(|sref| table.schemas.effective(sref))
                            .is_some_and(|schema_node| {
                                obj.keys()
                                    .all(|k| schema_node.property(k.as_str()).is_some())
                            })
                    })
            });

        if status_is_non_numeric
            || headers_is_non_object
            || openapi_expects_payload_with_envelope_keys
        {
            let keys: Vec<&str> = obj.keys().map(String::as_str).collect();
            output.findings.push(CheckFinding {
                code: "V013".to_string(),
                rule: "envelope-hijack".to_string(),
                category: CheckCategory::Contract,
                severity: DiagnosticSeverity::Warning,
                verdict: FindingVerdict::Violated,
                subject: mock.id.to_string(),
                message: format!(
                    "template of mock `{}` renders JSON object with keys [{}] which is a subset of `{{\"status\", \"headers\", \"body\"}}`; `DynamicResponse::from_rendered_string` will hijack it as a response envelope instead of serving it verbatim",
                    mock.id,
                    keys.join(", ")
                ),
                location: mock.source_file.clone(),
                fix_hint: Some(
                    "Wrap the payload inside `{ \"status\": 200, \"body\": ... }` explicitly or include a non-envelope field."
                        .to_string(),
                ),
                counterexample: None,
            });
            break;
        }
    }
}

fn validate_tera_branches_against_openapi(
    mock: &MockDefinition,
    source: &str,
    matching_ops: &[&Operation],
    validator: &ContractValidator,
    max_states: usize,
    output: &mut ContractProofOutput,
) {
    let ctx = sample_request_context_for_mock(mock, max_states);
    let branches = extract_tera_branches(source);
    let mut rendered_samples: Vec<(String, String)> = Vec::new();

    if let Ok(full) = render_template(source, &ctx) {
        rendered_samples.push(("default".to_string(), full));
    }
    for (idx, branch_src) in branches.iter().enumerate() {
        if let Ok(rendered) = render_template(branch_src, &ctx)
            && !rendered.trim().is_empty()
            && !rendered_samples.iter().any(|(_, s)| s == &rendered)
        {
            rendered_samples.push((format!("branch#{}", idx + 1), rendered));
        }
    }

    for (branch_label, rendered) in rendered_samples {
        let dyn_resp = DynamicResponse::from_rendered_string(rendered);
        let eff_status = dyn_resp.status.unwrap_or(mock.response.status);
        let eff_ct = dyn_resp
            .headers
            .as_ref()
            .and_then(|h| {
                h.iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
                    .map(|(_, v)| v.clone())
            })
            .or_else(|| mock_content_type(mock, &dyn_resp.body));

        for op in matching_ops {
            let violations =
                validator.validate_response(op, eff_status, eff_ct.as_deref(), &dyn_resp.body);
            if violations.is_empty() {
                output.proved_count += 1;
            } else {
                let details: Vec<String> = violations
                    .iter()
                    .map(|v| format!("{} [{}]: {}", v.pointer, v.keyword, v.message))
                    .collect();
                output.findings.push(CheckFinding {
                    code: "V011".to_string(),
                    rule: "response-contract-drift".to_string(),
                    category: CheckCategory::Contract,
                    severity: DiagnosticSeverity::Error,
                    verdict: FindingVerdict::Violated,
                    subject: format!("{} ({branch_label}) -> {}", mock.id, op.id),
                    message: format!(
                        "Tera template `{branch_label}` of mock `{}` violates OpenAPI operation `{}`: {}",
                        mock.id,
                        op.id,
                        details.join("; ")
                    ),
                    location: mock.source_file.clone(),
                    fix_hint: Some(format!(
                        "Fix template branch `{branch_label}` in mock `{}` to conform to OpenAPI `{}`.",
                        mock.id, op.id
                    )),
                    counterexample: None,
                });
            }
        }
    }
}

fn normalize_tera_tag_body(raw: &str) -> &str {
    raw.trim()
        .strip_prefix('-')
        .unwrap_or_else(|| raw.trim())
        .strip_suffix('-')
        .unwrap_or_else(|| raw.trim().strip_prefix('-').unwrap_or_else(|| raw.trim()))
        .trim()
}

fn is_pure_machine_preamble(prefix: &str) -> bool {
    let trimmed = prefix.trim();
    !trimmed.is_empty()
        && trimmed.starts_with("{%")
        && trimmed.ends_with("%}")
        && (trimmed.contains("machine_state(")
            || trimmed.contains("machine_fire(")
            || trimmed.contains("machine_try_fire("))
}

/// Extract individual branch templates from `{% if ... %} ... {% elif ... %} ... {% else %} ... {% endif %}`
/// blocks (including whitespace-control tags `{%- ... -%}`), preserving any surrounding JSON wrapper!
fn extract_tera_branches(source: &str) -> Vec<String> {
    const MAX_BRANCHES: usize = 16;
    let mut results = Vec::new();
    let mut worklist = vec![source.to_string()];
    let mut expanded_any = false;

    while let Some(cur) = worklist.pop() {
        if results.len() >= MAX_BRANCHES {
            break;
        }
        let Some((prefix, segs, has_else, suffix)) = split_first_tera_if(&cur) else {
            if expanded_any {
                let trimmed = cur.trim();
                if !trimmed.is_empty() && !results.iter().any(|r| r == trimmed) {
                    results.push(trimmed.to_string());
                }
            }
            continue;
        };
        expanded_any = true;

        // If `prefix` is purely a lowered `{%- set _at = machine_state(...) -%}` preamble with no
        // literal JSON wrapper, omit it so standalone `render_template` succeeds on every branch.
        let eff_prefix = if is_pure_machine_preamble(prefix) {
            ""
        } else {
            prefix
        };

        for seg in segs {
            let combined = format!("{eff_prefix}{seg}{suffix}");
            if worklist.len() + results.len() < MAX_BRANCHES {
                worklist.push(combined);
            }
        }
        if !has_else {
            let combined = format!("{eff_prefix}{suffix}");
            if !combined.trim().is_empty() && worklist.len() + results.len() < MAX_BRANCHES {
                worklist.push(combined);
            }
        }
    }

    results
}

fn split_first_tera_if(source: &str) -> Option<(&str, Vec<&str>, bool, &str)> {
    let mut cursor = 0usize;

    while let Some(if_rel) = source.get(cursor..).and_then(|s| s.find("{%")) {
        let tag_start = cursor + if_rel;
        let tag_end_rel = source.get(tag_start + 2..)?.find("%}")?;
        let tag_raw = source.get(tag_start + 2..tag_start + 2 + tag_end_rel)?;
        let tag_body = normalize_tera_tag_body(tag_raw);
        let after_tag = tag_start + 2 + tag_end_rel + 2;

        if tag_body.starts_with("if ") {
            let prefix = source.get(..tag_start).unwrap_or("");
            let mut segs: Vec<&str> = Vec::new();
            let mut has_else = false;
            let mut depth = 1usize;
            let mut scan = after_tag;
            let mut seg_start = after_tag;

            while let Some(next_rel) = source.get(scan..).and_then(|s| s.find("{%")) {
                let ns = scan + next_rel;
                let ne_rel = source.get(ns + 2..)?.find("%}")?;
                let inner_raw = source.get(ns + 2..ns + 2 + ne_rel)?;
                let inner = normalize_tera_tag_body(inner_raw);
                let next_after = ns + 2 + ne_rel + 2;

                if inner.starts_with("if ") {
                    depth += 1;
                } else if inner == "endif" {
                    depth -= 1;
                    if depth == 0 {
                        segs.push(source.get(seg_start..ns).unwrap_or(""));
                        let suffix = source.get(next_after..).unwrap_or("");
                        return Some((prefix, segs, has_else, suffix));
                    }
                } else if depth == 1 && (inner == "else" || inner.starts_with("elif ")) {
                    if inner == "else" {
                        has_else = true;
                    }
                    segs.push(source.get(seg_start..ns).unwrap_or(""));
                    seg_start = next_after;
                }
                scan = next_after;
            }
            return None;
        }
        cursor = after_tag;
    }

    None
}

fn sample_request_context_for_mock(mock: &MockDefinition, max_states: usize) -> RequestContext {
    let mut ctx = RequestContext::new();
    ctx.method = mock
        .request
        .methods
        .first()
        .map_or_else(|| "GET".to_string(), |m| m.as_str().to_string());
    ctx.path = "/".to_string();
    ctx.uri = "/".to_string();
    ctx.vars.clone_from(&mock.vars);

    for pat in &mock.request.url_patterns {
        if let UrlPattern::Regex(re) = pat {
            for (name, cap_re) in extract_named_capture_patterns(re.as_str()) {
                let val = Sfa::from_regex(&cap_re, max_states)
                    .ok()
                    .and_then(|s| s.shortest_witness())
                    .unwrap_or_else(|| "1".to_string());
                ctx.captures.insert(name, val);
            }
        }
    }
    ctx
}

// ============================================================================
// Sound OpenAPI Schema Subtyping: diff_openapi_breaking(v1, v2)
// ============================================================================

/// A breaking API evolution change between OpenAPI `v1` and `v2` with a
/// concrete JSON witness proving the subtyping failure.
#[derive(Debug, Clone)]
pub struct BreakingChange {
    pub operation_id: String,
    pub method: String,
    pub path: String,
    pub direction: ValidationDirection,
    pub message: String,
    pub witness: Option<JsonValue>,
}

fn canonical_operation_path(op: &Operation) -> String {
    if op.segments.is_empty() {
        return "/".to_string();
    }
    let mut out = String::new();
    for seg in &op.segments {
        out.push('/');
        match seg {
            Segment::Literal(lit) => out.push_str(lit.as_str()),
            Segment::Param(_) => out.push_str("{}"),
        }
    }
    out
}

fn find_matching_param<'a>(
    op1: &'a Operation,
    op2: &Operation,
    p2: &ferrimock::spec::infer::openapi::document::Parameter,
) -> Option<&'a ferrimock::spec::infer::openapi::document::Parameter> {
    if p2.location == ParamIn::Path {
        // Match path parameters by positional ordinal so renaming `{id}` -> `{userId}` is non-breaking!
        if let Some(ordinal) = op2.path_params().position(|name| *name == p2.name)
            && let Some(p1_name) = op1.path_params().nth(ordinal)
        {
            return op1
                .parameters
                .iter()
                .find(|p| p.location == ParamIn::Path && p.name == *p1_name);
        }
    }
    op1.parameters
        .iter()
        .find(|p| p.name == p2.name && p.location == p2.location)
}

fn response_status_covered(
    op: &Operation,
    status: ferrimock::spec::infer::openapi::document::StatusPattern,
) -> bool {
    if op.responses.iter().any(|r| r.status == status) {
        return true;
    }
    match status {
        ferrimock::spec::infer::openapi::document::StatusPattern::Exact(code) => {
            op.response_for_status(code).is_some()
        }
        ferrimock::spec::infer::openapi::document::StatusPattern::Range(_)
        | ferrimock::spec::infer::openapi::document::StatusPattern::Default => false,
    }
}

/// Sound OpenAPI v1 -> v2 breaking-change detector using exact JSON Schema
/// subtyping:
/// - **Request contravariance**: $S_{\text{req}}^{v1} \subseteq S_{\text{req}}^{v2}$
///   (every v1-valid request must remain v2-valid; witness $\in S_{\text{req}}^{v1} \setminus S_{\text{req}}^{v2}$).
/// - **Response covariance**: $S_{\text{resp}}^{v2} \subseteq S_{\text{resp}}^{v1}$
///   (every v2-valid response must remain v1-valid; witness $\in S_{\text{resp}}^{v2} \setminus S_{\text{resp}}^{v1}$).
pub fn diff_openapi_breaking(
    v1: &OperationTable,
    v2: &OperationTable,
    max_states: usize,
) -> Result<Vec<BreakingChange>, UncheckedReason> {
    let mut changes = Vec::new();

    for op1 in &v1.operations {
        let canon1 = canonical_operation_path(op1);
        let Some(op2) = v2
            .operations
            .iter()
            .find(|o| o.method == op1.method && canonical_operation_path(o) == canon1)
        else {
            changes.push(BreakingChange {
                operation_id: op1.id.to_string(),
                method: op1.method.as_str().to_string(),
                path: op1.path.to_string(),
                direction: ValidationDirection::Request,
                message: format!(
                    "operation `{} {}` ({}) was removed in v2",
                    op1.method, op1.path, op1.id
                ),
                witness: None,
            });
            continue;
        };

        // 1. Newly required parameters & narrowed parameter schemas in v2
        for p2 in &op2.parameters {
            let p1 = find_matching_param(op1, op2, p2);
            if p2.required && p1.is_none_or(|p| !p.required) {
                changes.push(BreakingChange {
                    operation_id: op1.id.to_string(),
                    method: op1.method.as_str().to_string(),
                    path: op1.path.to_string(),
                    direction: ValidationDirection::Request,
                    message: format!(
                        "parameter `{}` became required in v2 for `{} {}`",
                        p2.name, op1.method, op1.path
                    ),
                    witness: None,
                });
            }
            if let (Some(p1_match), Some(s2_ref)) = (p1, p2.schema.as_ref())
                && let Some(s1_ref) = p1_match.schema.as_ref()
            {
                let s1 = SchemaExpr::from_schema_ref(s1_ref, &v1.schemas)?;
                let s2 = SchemaExpr::from_schema_ref(s2_ref, &v2.schemas)?;
                if let Some(witness) = check_subtype(&s1, &s2, max_states)? {
                    changes.push(BreakingChange {
                        operation_id: op1.id.to_string(),
                        method: op1.method.as_str().to_string(),
                        path: op1.path.to_string(),
                        direction: ValidationDirection::Request,
                        message: format!(
                            "breaking parameter narrowing on `{}` for `{} {}`: v1-valid value `{witness}` is rejected by v2",
                            p2.name, op1.method, op1.path
                        ),
                        witness: Some(witness),
                    });
                }
            }
        }

        // 2. Request body requiredness & contravariance: S_req_v1 ⊆ S_req_v2
        if op2.request_body_required && !op1.request_body_required {
            changes.push(BreakingChange {
                operation_id: op1.id.to_string(),
                method: op1.method.as_str().to_string(),
                path: op1.path.to_string(),
                direction: ValidationDirection::Request,
                message: format!(
                    "request body became required in v2 for `{} {}`",
                    op1.method, op1.path
                ),
                witness: None,
            });
        }
        let req1 = op1.request_body.as_ref().or_else(|| {
            op1.request_content_types
                .iter()
                .find_map(|m| m.schema.as_ref())
        });
        let req2 = op2.request_body.as_ref().or_else(|| {
            op2.request_content_types
                .iter()
                .find_map(|m| m.schema.as_ref())
        });
        if let (Some(r1), Some(r2)) = (req1, req2) {
            let s1 = SchemaExpr::from_schema_ref(r1, &v1.schemas)?;
            let s2 = SchemaExpr::from_schema_ref(r2, &v2.schemas)?;
            if let Some(witness) = check_subtype(&s1, &s2, max_states)? {
                changes.push(BreakingChange {
                    operation_id: op1.id.to_string(),
                    method: op1.method.as_str().to_string(),
                    path: op1.path.to_string(),
                    direction: ValidationDirection::Request,
                    message: format!(
                        "breaking request narrowing on `{} {}`: v1-valid payload `{witness}` is rejected by v2",
                        op1.method, op1.path
                    ),
                    witness: Some(witness),
                });
            }
        }

        // 3. Added/removed response status codes & response body covariance: S_resp_v2 ⊆ S_resp_v1
        for resp1 in &op1.responses {
            if !response_status_covered(op2, resp1.status) {
                changes.push(BreakingChange {
                    operation_id: op1.id.to_string(),
                    method: op1.method.as_str().to_string(),
                    path: op1.path.to_string(),
                    direction: ValidationDirection::Response,
                    message: format!(
                        "response status {:?} was removed in v2 for `{} {}`",
                        resp1.status, op1.method, op1.path
                    ),
                    witness: None,
                });
            }
        }

        for resp2 in &op2.responses {
            if !response_status_covered(op1, resp2.status) {
                changes.push(BreakingChange {
                    operation_id: op1.id.to_string(),
                    method: op1.method.as_str().to_string(),
                    path: op1.path.to_string(),
                    direction: ValidationDirection::Response,
                    message: format!(
                        "response status {:?} was added in v2 for `{} {}` (unexpected by v1 clients)",
                        resp2.status, op1.method, op1.path
                    ),
                    witness: None,
                });
                continue;
            }
            let Some(resp1) = op1.responses.iter().find(|r| r.status == resp2.status) else {
                continue;
            };
            let s1_ref = resp1
                .schema
                .as_ref()
                .or_else(|| resp1.content.iter().find_map(|m| m.schema.as_ref()));
            let s2_ref = resp2
                .schema
                .as_ref()
                .or_else(|| resp2.content.iter().find_map(|m| m.schema.as_ref()));

            if let (Some(r1), Some(r2)) = (s1_ref, s2_ref) {
                let s1 = SchemaExpr::from_schema_ref(r1, &v1.schemas)?;
                let s2 = SchemaExpr::from_schema_ref(r2, &v2.schemas)?;
                if let Some(witness) = check_subtype(&s2, &s1, max_states)? {
                    changes.push(BreakingChange {
                        operation_id: op1.id.to_string(),
                        method: op1.method.as_str().to_string(),
                        path: op1.path.to_string(),
                        direction: ValidationDirection::Response,
                        message: format!(
                            "breaking response widening on `{} {}` (status {:?}): v2-valid response `{witness}` is rejected by v1 clients",
                            op1.method, op1.path, resp2.status
                        ),
                        witness: Some(witness),
                    });
                }
            }
        }
    }

    Ok(changes)
}

/// Convert [`BreakingChange`] results into [`CheckFinding`] entries for [`crate::report::CheckReport`].
#[must_use]
pub fn breaking_changes_to_findings(changes: Vec<BreakingChange>) -> Vec<CheckFinding> {
    changes
        .into_iter()
        .map(|bc| {
            let cx = bc.witness.map(|w| {
                let mut req = ConcreteRequest::new(&bc.method, &bc.path);
                req.body = Some(w.to_string());
                Counterexample::single(
                    format!("Breaking {} witness: {w}", bc.direction.as_str()),
                    req,
                    Some("backward-compatible schema evolution".to_string()),
                    Some(bc.message.clone()),
                    false,
                )
            });
            CheckFinding {
                code: "V014".to_string(),
                rule: "openapi-breaking-change".to_string(),
                category: CheckCategory::Contract,
                severity: DiagnosticSeverity::Error,
                verdict: FindingVerdict::Violated,
                subject: format!("{} {}", bc.method, bc.path),
                message: bc.message,
                location: None,
                fix_hint: Some(
                    "Preserve request contravariance (v1 ⊆ v2) and response covariance (v2 ⊆ v1)."
                        .to_string(),
                ),
                counterexample: cx,
            }
        })
        .collect()
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use ferrimock::spec::infer::openapi::parse_openapi;
    use ferrimock::types::{
        HeaderMatcher, RequestMatcher, ResponseGenerator, SmallVec, UrlPattern,
    };
    use http::header::HeaderName;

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
            out.proved_count, 0,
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
        let changes = diff_openapi_breaking(&v1, &v2_renamed, 4096).unwrap();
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
        let breaking = diff_openapi_breaking(&v1, &v2_narrowed, 4096).unwrap();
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
