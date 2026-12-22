//! Algebraic JSON Schema expressions, their lowering and their evaluation.

use std::collections::{BTreeMap, BTreeSet};

use ferrimock::spec::infer::openapi::document::{
    AdditionalProperties, JsonType, SchemaBook, SchemaKind, SchemaNode, SchemaRef,
};
use ferrimock::spec::validate::ValidationDirection;
use serde_json::{Map as JsonMap, Value as JsonValue};

use super::decimal::Decimal;
use super::strings;
use crate::verdict::UncheckedReason;

/// Deepest schema or expression nesting that is analyzed.
pub(super) const MAX_SCHEMA_DEPTH: usize = 64;

/// Schemas expanded while lowering one root, so shared `$ref`s cannot blow up.
const MAX_LOWERED_SCHEMAS: usize = 20_000;

/// A set of disjoint JSON value kinds.
///
/// `INTEGER` holds the numbers with no fractional part however they are
/// written, `FRACTION` the others, so complements are exact.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TypeMask(u8);

impl TypeMask {
    pub const EMPTY: Self = Self(0);
    pub const NULL: Self = Self(1 << 0);
    pub const BOOL: Self = Self(1 << 1);
    pub const INTEGER: Self = Self(1 << 2);
    pub const FRACTION: Self = Self(1 << 3);
    pub const STRING: Self = Self(1 << 4);
    pub const ARRAY: Self = Self(1 << 5);
    pub const OBJECT: Self = Self(1 << 6);
    pub const NUMBER: Self = Self(Self::INTEGER.0 | Self::FRACTION.0);
    pub const ALL: Self = Self(0b0111_1111);

    pub(super) const EACH: [Self; 7] = [
        Self::OBJECT,
        Self::STRING,
        Self::INTEGER,
        Self::FRACTION,
        Self::ARRAY,
        Self::BOOL,
        Self::NULL,
    ];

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

    /// Whether the two sets share a kind.
    #[must_use]
    pub const fn contains(self, flag: Self) -> bool {
        (self.0 & flag.0) != 0
    }

    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    #[must_use]
    pub const fn from_json_type(t: JsonType) -> Self {
        match t {
            JsonType::Null => Self::NULL,
            JsonType::Boolean => Self::BOOL,
            JsonType::Integer => Self::INTEGER,
            JsonType::Number => Self::NUMBER,
            JsonType::String => Self::STRING,
            JsonType::Array => Self::ARRAY,
            JsonType::Object => Self::OBJECT,
        }
    }

    /// `None` for a type name JSON Schema does not define.
    #[must_use]
    pub fn from_type_str(s: &str) -> Option<Self> {
        Some(match s {
            "null" => Self::NULL,
            "boolean" => Self::BOOL,
            "integer" => Self::INTEGER,
            "number" => Self::NUMBER,
            "string" => Self::STRING,
            "array" => Self::ARRAY,
            "object" => Self::OBJECT,
            _ => return None,
        })
    }

    /// The kind of `value`. A number too long to represent could be either.
    pub(super) fn of(value: &JsonValue) -> Self {
        match value {
            JsonValue::Null => Self::NULL,
            JsonValue::Bool(_) => Self::BOOL,
            JsonValue::Number(n) => match Decimal::from_number(n) {
                Some(d) if d.is_integer() => Self::INTEGER,
                Some(_) => Self::FRACTION,
                None => Self::NUMBER,
            },
            JsonValue::String(_) => Self::STRING,
            JsonValue::Array(_) => Self::ARRAY,
            JsonValue::Object(_) => Self::OBJECT,
        }
    }
}

/// Numeric bound (inclusive or exclusive).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bound {
    pub value: Decimal,
    pub exclusive: bool,
}

/// How undeclared object properties are constrained.
#[derive(Debug, Clone, PartialEq)]
pub enum AdditionalExpr {
    /// `additionalProperties: true` (default).
    AllowAll,
    /// `additionalProperties: false`.
    Forbid,
    /// `additionalProperties: { ... }`.
    Schema(Box<SchemaExpr>),
}

/// Algebraic JSON Schema expression for witness generation and subtyping.
///
/// Every atom constrains only the value kinds it names, as in JSON Schema.
#[derive(Debug, Clone, PartialEq)]
pub enum SchemaExpr {
    Top,
    Bottom,
    Const(JsonValue),
    Enum(Vec<JsonValue>),
    Types(TypeMask),
    Number {
        min: Option<Bound>,
        max: Option<Bound>,
        multiple_of: Option<Decimal>,
    },
    String {
        min_len: Option<usize>,
        max_len: Option<usize>,
        pattern: Option<String>,
    },
    /// `format`, whose language may only be known between two bounds.
    Format(String),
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
    /// A constraint on the `applies` kinds whose meaning is not modelled.
    Opaque {
        keyword: &'static str,
        applies: TypeMask,
        /// Two opaque constraints with the same identity accept the same
        /// values. `None` when that cannot be known, as for an external `$ref`.
        identity: Option<String>,
    },
}

impl SchemaExpr {
    /// Lower an OpenAPI schema, or name the first construct that is not modelled.
    pub fn from_schema_ref(sref: &SchemaRef, book: &SchemaBook) -> Result<Self, UncheckedReason> {
        Self::strict(BookLowering::new(book, None).lower(sref))
    }

    /// Lower an OpenAPI schema, keeping unmodelled constructs as
    /// [`SchemaExpr::Opaque`]. `direction` decides how `readOnly` and
    /// `writeOnly` properties are read.
    #[must_use]
    pub fn lower_schema_ref(
        sref: &SchemaRef,
        book: &SchemaBook,
        direction: ValidationDirection,
    ) -> Self {
        BookLowering::new(book, Some(direction)).lower(sref)
    }

    /// Lower an OpenAPI schema for evaluation on `value` only: recursive
    /// references are expanded as deep as the value could ever follow them.
    pub(super) fn lower_for_value(
        sref: &SchemaRef,
        book: &SchemaBook,
        direction: ValidationDirection,
        value: &JsonValue,
    ) -> Self {
        BookLowering {
            unfoldings: nesting(value) + 1,
            ..BookLowering::new(book, Some(direction))
        }
        .lower(sref)
    }

    /// Lower a raw Draft 2020-12 JSON Schema, or name the first construct that
    /// is not modelled.
    pub fn from_json_schema(schema: &JsonValue) -> Result<Self, UncheckedReason> {
        Self::strict(Self::lower_json_schema(schema))
    }

    /// Lower a raw JSON Schema, keeping unmodelled constructs as
    /// [`SchemaExpr::Opaque`].
    #[must_use]
    pub fn lower_json_schema(schema: &JsonValue) -> Self {
        RawLowering {
            root: schema,
            visiting: Vec::new(),
            remaining: MAX_LOWERED_SCHEMAS,
        }
        .lower(schema, 0)
    }

    fn strict(lowered: Self) -> Result<Self, UncheckedReason> {
        match lowered.first_opaque() {
            Some(keyword) => Err(opaque_reason(keyword)),
            None => Ok(lowered),
        }
    }

    pub(super) fn children(&self) -> Vec<&Self> {
        match self {
            Self::AllOf(items) | Self::AnyOf(items) | Self::OneOf(items) => items.iter().collect(),
            Self::Not(inner) => vec![inner],
            Self::Array {
                items: Some(items), ..
            } => vec![items],
            Self::Object {
                properties,
                additional,
                ..
            } => {
                let mut out: Vec<&Self> = properties.values().collect();
                if let AdditionalExpr::Schema(schema) = additional {
                    out.push(schema);
                }
                out
            }
            _ => Vec::new(),
        }
    }

    pub(super) fn any(&self, predicate: &mut impl FnMut(&Self) -> bool) -> bool {
        predicate(self) || self.children().into_iter().any(|c| c.any(predicate))
    }

    /// The first unmodelled keyword anywhere in the expression.
    #[must_use]
    pub fn first_opaque(&self) -> Option<&'static str> {
        let mut found = None;
        self.any(&mut |e| {
            if let Self::Opaque { keyword, .. } = e {
                found = Some(*keyword);
            }
            found.is_some()
        });
        found
    }

    /// Equal expressions that are also known to mean the same thing.
    pub(super) fn same_meaning(&self, other: &Self) -> bool {
        self == other && !self.any(&mut |e| matches!(e, Self::Opaque { identity: None, .. }))
    }

    pub(super) fn exceeds_depth(&self, limit: usize) -> bool {
        limit == 0
            || self
                .children()
                .into_iter()
                .any(|c| c.exceeds_depth(limit - 1))
    }
}

pub(super) fn opaque_reason(keyword: &'static str) -> UncheckedReason {
    match keyword {
        RECURSIVE_REF => UncheckedReason::BudgetExhausted {
            detail: "recursive `$ref` is only compared for identity".to_string(),
        },
        NESTING => UncheckedReason::BudgetExhausted {
            detail: format!("JSON Schema nesting exceeded the limit ({MAX_SCHEMA_DEPTH})"),
        },
        other => UncheckedReason::UnsupportedSchemaKeyword(other),
    }
}

const RECURSIVE_REF: &str = "$ref (recursive)";
const UNRESOLVED_REF: &str = "$ref (not in this document)";
const NESTING: &str = "nesting";

fn opaque(keyword: &'static str, applies: TypeMask, identity: Option<String>) -> SchemaExpr {
    SchemaExpr::Opaque {
        keyword,
        applies,
        identity,
    }
}

/// Keywords seen but not modelled, with the value kinds they constrain.
const OPAQUE_KEYWORDS: [(&str, TypeMask); 34] = [
    ("$dynamicRef", TypeMask::ALL),
    ("$dynamicAnchor", TypeMask::ALL),
    ("$recursiveRef", TypeMask::ALL),
    ("$id", TypeMask::ALL),
    ("patternProperties", TypeMask::OBJECT),
    ("dependentRequired", TypeMask::OBJECT),
    ("dependentSchemas", TypeMask::OBJECT),
    ("dependencies", TypeMask::OBJECT),
    ("propertyNames", TypeMask::OBJECT),
    ("unevaluatedProperties", TypeMask::OBJECT),
    ("properties", TypeMask::OBJECT),
    ("prefixItems", TypeMask::ARRAY),
    ("contains", TypeMask::ARRAY),
    ("minContains", TypeMask::ARRAY),
    ("maxContains", TypeMask::ARRAY),
    ("additionalItems", TypeMask::ARRAY),
    ("unevaluatedItems", TypeMask::ARRAY),
    ("uniqueItems", TypeMask::ARRAY),
    ("items", TypeMask::ARRAY),
    ("if", TypeMask::ALL),
    ("then", TypeMask::ALL),
    ("else", TypeMask::ALL),
    ("type", TypeMask::ALL),
    ("not", TypeMask::ALL),
    ("allOf", TypeMask::ALL),
    ("anyOf", TypeMask::ALL),
    ("oneOf", TypeMask::ALL),
    ("minimum", TypeMask::NUMBER),
    ("maximum", TypeMask::NUMBER),
    ("exclusiveMinimum", TypeMask::NUMBER),
    ("exclusiveMaximum", TypeMask::NUMBER),
    ("multipleOf", TypeMask::NUMBER),
    ("content", TypeMask::ALL),
    ("$ref", TypeMask::ALL),
];

fn opaque_keyword(name: &str) -> (&'static str, TypeMask) {
    OPAQUE_KEYWORDS
        .iter()
        .find(|(known, _)| *known == name)
        .copied()
        .unwrap_or(("an unrecognized keyword", TypeMask::ALL))
}

/// JSON text with object keys sorted, so equal schemas have equal text.
fn canonical_json(value: &JsonValue) -> String {
    match value {
        JsonValue::Object(map) => {
            let sorted: BTreeMap<&String, &JsonValue> = map.iter().collect();
            let fields: Vec<String> = sorted
                .into_iter()
                .map(|(k, v)| format!("{}:{}", JsonValue::from(k.as_str()), canonical_json(v)))
                .collect();
            format!("{{{}}}", fields.join(","))
        }
        JsonValue::Array(items) => {
            let items: Vec<String> = items.iter().map(canonical_json).collect();
            format!("[{}]", items.join(","))
        }
        scalar => scalar.to_string(),
    }
}

/// Every `$ref` string inside `value`, or `None` when a dynamic or re-based
/// reference makes the text alone insufficient.
fn collect_refs(value: &JsonValue, out: &mut BTreeSet<String>) -> Option<()> {
    match value {
        JsonValue::Object(map) => {
            for (key, inner) in map {
                match (key.as_str(), inner) {
                    ("$dynamicRef" | "$recursiveRef" | "$id", JsonValue::String(_)) => return None,
                    ("$ref", JsonValue::String(target)) => {
                        out.insert(target.clone());
                    }
                    _ => collect_refs(inner, out)?,
                }
            }
            Some(())
        }
        JsonValue::Array(items) => items.iter().try_for_each(|item| collect_refs(item, out)),
        _ => Some(()),
    }
}

pub(super) fn all_of(mut items: Vec<SchemaExpr>) -> SchemaExpr {
    items.retain(|i| !matches!(i, SchemaExpr::Top));
    if items.iter().any(|i| matches!(i, SchemaExpr::Bottom)) {
        return SchemaExpr::Bottom;
    }
    if items.len() == 1 {
        return items.pop().unwrap_or(SchemaExpr::Top);
    }
    if items.is_empty() {
        SchemaExpr::Top
    } else {
        SchemaExpr::AllOf(items)
    }
}

pub(super) fn not(inner: SchemaExpr) -> SchemaExpr {
    match inner {
        SchemaExpr::Top => SchemaExpr::Bottom,
        SchemaExpr::Bottom => SchemaExpr::Top,
        SchemaExpr::Not(inner) => *inner,
        other => SchemaExpr::Not(Box::new(other)),
    }
}

fn number_atom(
    mins: [Option<Bound>; 2],
    maxs: [Option<Bound>; 2],
    multiple_of: Option<Decimal>,
) -> SchemaExpr {
    let min = mins
        .into_iter()
        .flatten()
        .max_by(|a, b| a.value.cmp(&b.value).then(a.exclusive.cmp(&b.exclusive)));
    let max = maxs
        .into_iter()
        .flatten()
        .min_by(|a, b| a.value.cmp(&b.value).then(b.exclusive.cmp(&a.exclusive)));
    if min.is_none() && max.is_none() && multiple_of.is_none() {
        return SchemaExpr::Top;
    }
    SchemaExpr::Number {
        min,
        max,
        multiple_of,
    }
}

/// `enum` beside OpenAPI 3.0 `nullable: true` without a `null` member: the
/// specification says null is excluded, common tooling (this one's runtime
/// validator included) lets it through.
fn enum_atom(values: Vec<JsonValue>, nullable_flag: bool) -> SchemaExpr {
    if !nullable_flag || values.iter().any(JsonValue::is_null) {
        return SchemaExpr::Enum(values);
    }
    SchemaExpr::AnyOf(vec![
        SchemaExpr::Enum(values),
        SchemaExpr::AllOf(vec![
            SchemaExpr::Types(TypeMask::NULL),
            opaque(
                "nullable enum without null",
                TypeMask::NULL,
                Some("nullable-enum".to_string()),
            ),
        ]),
    ])
}

struct ObjectParts {
    required: BTreeSet<String>,
    properties: BTreeMap<String, SchemaExpr>,
    additional: AdditionalExpr,
    min_props: Option<usize>,
    max_props: Option<usize>,
}

impl ObjectParts {
    fn into_atom(self) -> SchemaExpr {
        if self.required.is_empty()
            && self.properties.is_empty()
            && matches!(self.additional, AdditionalExpr::AllowAll)
            && self.min_props.is_none()
            && self.max_props.is_none()
        {
            return SchemaExpr::Top;
        }
        SchemaExpr::Object {
            required: self.required,
            properties: self.properties,
            additional: self.additional,
            min_props: self.min_props,
            max_props: self.max_props,
        }
    }
}

fn nesting(value: &JsonValue) -> usize {
    match value {
        JsonValue::Array(items) => 1 + items.iter().map(nesting).max().unwrap_or(0),
        JsonValue::Object(map) => 1 + map.values().map(nesting).max().unwrap_or(0),
        _ => 0,
    }
}

struct BookLowering<'a> {
    /// How often a named schema may be expanded inside itself, plus one.
    unfoldings: usize,
    book: &'a SchemaBook,
    direction: Option<ValidationDirection>,
    visiting: Vec<String>,
    remaining: usize,
    /// When set, named schemas become references recorded here instead of
    /// being expanded: the form identities are computed from.
    shallow: Option<BTreeSet<String>>,
}

impl<'a> BookLowering<'a> {
    fn new(book: &'a SchemaBook, direction: Option<ValidationDirection>) -> Self {
        Self {
            unfoldings: 1,
            book,
            direction,
            visiting: Vec::new(),
            remaining: MAX_LOWERED_SCHEMAS,
            shallow: None,
        }
    }

    fn lower(&mut self, sref: &SchemaRef) -> SchemaExpr {
        self.lower_ref(sref, 0)
    }

    fn lower_ref(&mut self, sref: &SchemaRef, depth: usize) -> SchemaExpr {
        if depth >= MAX_SCHEMA_DEPTH || self.remaining == 0 {
            return opaque(NESTING, TypeMask::ALL, None);
        }
        self.remaining -= 1;
        let name = match sref {
            SchemaRef::Inline(node) => return self.lower_node(node, depth),
            SchemaRef::Named(name) => name.to_string(),
        };
        let Some(node) = self.book.get(&name) else {
            return opaque(UNRESOLVED_REF, TypeMask::ALL, None);
        };
        if let Some(seen) = &mut self.shallow {
            seen.insert(name.clone());
            return opaque(RECURSIVE_REF, TypeMask::ALL, Some(name));
        }
        if self.visiting.iter().filter(|open| **open == name).count() >= self.unfoldings {
            let identity = self.closure_identity(BTreeSet::from([name]), "");
            return opaque(RECURSIVE_REF, TypeMask::ALL, identity);
        }
        self.visiting.push(name);
        let lowered = self.lower_node(node, depth);
        self.visiting.pop();
        lowered
    }

    /// Text that determines the meaning of `prefix` plus every named schema
    /// reachable from `names`.
    fn closure_identity(&self, names: BTreeSet<String>, prefix: &str) -> Option<String> {
        let mut pending: Vec<String> = names.into_iter().collect();
        let mut definitions: BTreeMap<String, SchemaExpr> = BTreeMap::new();
        while let Some(name) = pending.pop() {
            if definitions.contains_key(&name) {
                continue;
            }
            let node = self.book.get(&name)?;
            let mut shallow = Self {
                shallow: Some(BTreeSet::new()),
                ..Self::new(self.book, self.direction)
            };
            let lowered = shallow.lower_node(node, 0);
            if !lowered.same_meaning(&lowered) {
                return None;
            }
            definitions.insert(name, lowered);
            pending.extend(shallow.shallow.unwrap_or_default());
        }
        Some(format!("{prefix}{definitions:?}"))
    }

    fn unmodelled_identity(&mut self, keyword: &str, source: &JsonValue) -> Option<String> {
        let mut refs = BTreeSet::new();
        collect_refs(source, &mut refs)?;
        let names = refs
            .iter()
            .map(|r| r.strip_prefix("#/components/schemas/").map(str::to_string))
            .collect::<Option<BTreeSet<String>>>()?;
        let prefix = format!("{keyword}={}", canonical_json(source));
        if let Some(seen) = &mut self.shallow {
            seen.extend(names);
            return Some(prefix);
        }
        self.closure_identity(names, &prefix)
    }

    fn property_flag(&self, sref: &SchemaRef) -> Option<&'static str> {
        let node = self.book.resolve(sref)?;
        let rules = node.validation.as_ref()?;
        match self.direction? {
            ValidationDirection::Request if rules.read_only => Some("readOnly"),
            ValidationDirection::Response if rules.write_only => Some("writeOnly"),
            _ => None,
        }
    }

    fn lower_node(&mut self, node: &SchemaNode, depth: usize) -> SchemaExpr {
        let rules = node.validation.as_deref();
        let skips = |names: &[&str]| {
            node.unmodelled
                .iter()
                .any(|u| names.contains(&u.keyword.as_str()))
        };
        let mut conjuncts = Vec::new();

        for unmodelled in &node.unmodelled {
            let keyword = unmodelled.keyword.as_str();
            if keyword == "$ref" {
                conjuncts.push(opaque(UNRESOLVED_REF, TypeMask::ALL, None));
                continue;
            }
            let (name, applies) = opaque_keyword(keyword);
            let identity = self.unmodelled_identity(keyword, &unmodelled.source);
            conjuncts.push(opaque(name, applies, identity));
        }
        if rules.is_some_and(|r| r.unique_items) {
            conjuncts.push(opaque(
                "uniqueItems",
                TypeMask::ARRAY,
                Some("uniqueItems".to_string()),
            ));
        }

        let declared = rules.map_or(&[][..], |r| r.types.as_slice());
        let mut mask = declared.iter().fold(TypeMask::EMPTY, |mask, t| {
            mask.union(TypeMask::from_json_type(*t))
        });
        if mask.is_empty() {
            mask = match node.kind {
                Some(SchemaKind::Object) => TypeMask::OBJECT,
                Some(SchemaKind::Array) => TypeMask::ARRAY,
                Some(SchemaKind::String) => TypeMask::STRING,
                Some(SchemaKind::Integer) => TypeMask::INTEGER,
                Some(SchemaKind::Number) => TypeMask::NUMBER,
                Some(SchemaKind::Boolean) => TypeMask::BOOL,
                Some(SchemaKind::Any) | None => TypeMask::EMPTY,
            };
        }
        let nullable_flag = node.nullable && !mask.contains(TypeMask::NULL);
        if !mask.is_empty() && !skips(&["type"]) {
            conjuncts.push(SchemaExpr::Types(if node.nullable {
                mask.union(TypeMask::NULL)
            } else {
                mask
            }));
        }

        if let Some(rules) = rules {
            if let Some(value) = &rules.const_value {
                conjuncts.push(SchemaExpr::Const(value.clone()));
            }
            if let Some(values) = &rules.enum_values {
                conjuncts.push(enum_atom(values.clone(), nullable_flag));
            }
        } else if !node.enum_values.is_empty() {
            let values = node.enum_values.iter().map(|s| s.as_str().into()).collect();
            conjuncts.push(enum_atom(values, nullable_flag));
        }

        let bound = |value: Option<f64>, exclusive: bool| {
            Decimal::from_f64(value?).map(|value| Bound { value, exclusive })
        };
        let (mut mins, mut maxs) = match rules {
            Some(r) => (
                [bound(r.minimum, false), bound(r.exclusive_minimum, true)],
                [bound(r.maximum, false), bound(r.exclusive_maximum, true)],
            ),
            None => (
                [bound(node.constraints.min, false), None],
                [bound(node.constraints.max, false), None],
            ),
        };
        if skips(&["minimum", "exclusiveMinimum"]) {
            mins = [None, None];
        }
        if skips(&["maximum", "exclusiveMaximum"]) {
            maxs = [None, None];
        }
        let multiple_of = rules
            .and_then(|r| r.multiple_of)
            .filter(|_| !skips(&["multipleOf"]))
            .and_then(Decimal::from_f64)
            .filter(|m| m.is_positive());
        conjuncts.push(number_atom(mins, maxs, multiple_of));

        let pattern = rules
            .and_then(|r| r.pattern.as_ref())
            .or(node.constraints.pattern.as_ref());
        conjuncts.push(string_atom(
            node.constraints.min_length,
            node.constraints.max_length,
            pattern.map(ToString::to_string),
        ));
        if let Some(format) = node.format.as_ref().or(node.constraints.format.as_ref()) {
            conjuncts.push(SchemaExpr::Format(format.to_string()));
        }

        conjuncts.push(self.object_atom(node, depth, skips(&["patternProperties", "properties"])));

        let min_items = rules.and_then(|r| r.min_items);
        let max_items = rules.and_then(|r| r.max_items);
        let items = node
            .items
            .as_ref()
            .filter(|_| !skips(&["prefixItems", "additionalItems", "items"]))
            .map(|items| Box::new(self.lower_ref(items, depth + 1)));
        conjuncts.push(array_atom(items, min_items, max_items));

        for member in &node.all_of {
            conjuncts.push(self.lower_ref(member, depth + 1));
        }
        if let Some(rules) = rules {
            let mut lower_all = |members: &[SchemaRef]| -> Vec<SchemaExpr> {
                members
                    .iter()
                    .map(|m| self.lower_ref(m, depth + 1))
                    .collect()
            };
            if !rules.one_of.is_empty() && !skips(&["oneOf"]) {
                conjuncts.push(SchemaExpr::OneOf(lower_all(&rules.one_of)));
            }
            if !rules.any_of.is_empty() && !skips(&["anyOf"]) {
                conjuncts.push(SchemaExpr::AnyOf(lower_all(&rules.any_of)));
            }
            if let Some(negated) = &rules.not {
                conjuncts.push(not(self.lower_ref(negated, depth + 1)));
            }
        } else if !node.one_of.is_empty() {
            conjuncts.push(opaque("oneOf", TypeMask::ALL, None));
        }

        // `anyOf: [X], nullable: true` is X or null, as the validator reads it.
        if node.nullable && !node.one_of.is_empty() {
            return SchemaExpr::AnyOf(vec![SchemaExpr::Types(TypeMask::NULL), all_of(conjuncts)]);
        }
        all_of(conjuncts)
    }

    fn object_atom(&mut self, node: &SchemaNode, depth: usize, open: bool) -> SchemaExpr {
        let mut required: BTreeSet<String> = node
            .validation
            .iter()
            .flat_map(|r| r.required.iter().map(ToString::to_string))
            .collect();
        let mut properties = BTreeMap::new();
        for property in &node.properties {
            let name = property.name.to_string();
            let mut schema = self.lower_ref(&property.schema, depth + 1);
            if property.required {
                required.insert(name.clone());
            }
            if let Some(flag) = self.property_flag(&property.schema) {
                required.remove(&name);
                // Whether the other side ignores or rejects it is not stated.
                let identity = schema
                    .same_meaning(&schema)
                    .then(|| format!("{flag}:{schema:?}"));
                schema = opaque(flag, TypeMask::ALL, identity);
            }
            properties.insert(name, schema);
        }
        let rules = node.validation.as_deref();
        let additional = match rules.and_then(|r| r.additional_properties.as_ref()) {
            _ if open => AdditionalExpr::AllowAll,
            Some(AdditionalProperties::Bool(false)) => AdditionalExpr::Forbid,
            Some(AdditionalProperties::Schema(schema)) => {
                AdditionalExpr::Schema(Box::new(self.lower_ref(schema, depth + 1)))
            }
            Some(AdditionalProperties::Bool(true)) | None => AdditionalExpr::AllowAll,
        };
        ObjectParts {
            required,
            properties,
            additional,
            min_props: rules.and_then(|r| r.min_properties),
            max_props: rules.and_then(|r| r.max_properties),
        }
        .into_atom()
    }
}

fn string_atom(
    min_len: Option<usize>,
    max_len: Option<usize>,
    pattern: Option<String>,
) -> SchemaExpr {
    if min_len.is_none() && max_len.is_none() && pattern.is_none() {
        return SchemaExpr::Top;
    }
    SchemaExpr::String {
        min_len,
        max_len,
        pattern,
    }
}

fn array_atom(
    items: Option<Box<SchemaExpr>>,
    min_items: Option<usize>,
    max_items: Option<usize>,
) -> SchemaExpr {
    if items.is_none() && min_items.is_none() && max_items.is_none() {
        return SchemaExpr::Top;
    }
    SchemaExpr::Array {
        items,
        min_items,
        max_items,
    }
}

struct RawLowering<'a> {
    root: &'a JsonValue,
    visiting: Vec<String>,
    remaining: usize,
}

impl<'a> RawLowering<'a> {
    fn resolve(&self, target: &str) -> Option<&'a JsonValue> {
        let pointer = target.strip_prefix('#')?;
        self.root.pointer(pointer)
    }

    /// `source` plus everything its references reach, as canonical text.
    fn identity(&self, keyword: &str, source: &JsonValue) -> Option<String> {
        let mut refs = BTreeSet::new();
        collect_refs(source, &mut refs)?;
        let mut pending: Vec<String> = refs.into_iter().collect();
        let mut definitions: BTreeMap<String, String> = BTreeMap::new();
        while let Some(target) = pending.pop() {
            if definitions.contains_key(&target) {
                continue;
            }
            let schema = self.resolve(&target)?;
            let mut nested = BTreeSet::new();
            collect_refs(schema, &mut nested)?;
            definitions.insert(target, canonical_json(schema));
            pending.extend(nested);
        }
        Some(format!(
            "{keyword}={}{definitions:?}",
            canonical_json(source)
        ))
    }

    fn lower(&mut self, node: &'a JsonValue, depth: usize) -> SchemaExpr {
        if depth >= MAX_SCHEMA_DEPTH || self.remaining == 0 {
            return opaque(NESTING, TypeMask::ALL, None);
        }
        self.remaining -= 1;
        match node {
            JsonValue::Bool(true) => SchemaExpr::Top,
            JsonValue::Bool(false) => SchemaExpr::Bottom,
            JsonValue::Object(object) => self.lower_object(node, object, depth),
            _ => opaque("an unrecognized keyword", TypeMask::ALL, None),
        }
    }

    fn lower_object(
        &mut self,
        node: &'a JsonValue,
        object: &'a JsonMap<String, JsonValue>,
        depth: usize,
    ) -> SchemaExpr {
        let mut conjuncts = Vec::new();
        let mut open_object = false;
        let mut open_array = false;

        for (keyword, value) in object {
            let modelled = match keyword.as_str() {
                "$id" => depth == 0,
                "uniqueItems" => value.as_bool() != Some(true),
                "items" => !value.is_array(),
                "$dynamicRef"
                | "$dynamicAnchor"
                | "$recursiveRef"
                | "patternProperties"
                | "dependentRequired"
                | "dependentSchemas"
                | "dependencies"
                | "propertyNames"
                | "unevaluatedProperties"
                | "prefixItems"
                | "contains"
                | "minContains"
                | "maxContains"
                | "additionalItems"
                | "unevaluatedItems"
                | "if"
                | "then"
                | "else" => false,
                _ => true,
            };
            if modelled {
                continue;
            }
            open_object |= keyword == "patternProperties";
            open_array |= matches!(
                keyword.as_str(),
                "prefixItems" | "additionalItems" | "items"
            );
            let (name, applies) = opaque_keyword(keyword);
            conjuncts.push(opaque(name, applies, self.identity(keyword, node)));
        }

        if let Some(target) = object.get("$ref").and_then(JsonValue::as_str) {
            conjuncts.push(self.lower_target(target, depth));
        }
        self.lower_scalars(node, object, &mut conjuncts);
        conjuncts.push(self.lower_object_atom(object, depth, open_object));

        let size = |key: &str| {
            object
                .get(key)
                .and_then(JsonValue::as_u64)
                .and_then(|n| usize::try_from(n).ok())
        };
        let items = object
            .get("items")
            .filter(|_| !open_array)
            .map(|items| Box::new(self.lower(items, depth + 1)));
        conjuncts.push(array_atom(items, size("minItems"), size("maxItems")));

        for (keyword, build) in [
            (
                "allOf",
                SchemaExpr::AllOf as fn(Vec<SchemaExpr>) -> SchemaExpr,
            ),
            ("anyOf", SchemaExpr::AnyOf),
            ("oneOf", SchemaExpr::OneOf),
        ] {
            if let Some(members) = object.get(keyword).and_then(JsonValue::as_array) {
                let lowered = members.iter().map(|m| self.lower(m, depth + 1)).collect();
                conjuncts.push(build(lowered));
            }
        }
        if let Some(negated) = object.get("not") {
            conjuncts.push(not(self.lower(negated, depth + 1)));
        }
        all_of(conjuncts)
    }

    fn lower_target(&mut self, target: &str, depth: usize) -> SchemaExpr {
        let Some(schema) = self.resolve(target) else {
            return opaque(UNRESOLVED_REF, TypeMask::ALL, None);
        };
        if self.visiting.iter().any(|open| open == target) {
            return opaque(RECURSIVE_REF, TypeMask::ALL, self.identity("$ref", schema));
        }
        self.visiting.push(target.to_string());
        let lowered = self.lower(schema, depth + 1);
        self.visiting.pop();
        lowered
    }

    fn lower_scalars(
        &self,
        node: &JsonValue,
        object: &JsonMap<String, JsonValue>,
        conjuncts: &mut Vec<SchemaExpr>,
    ) {
        let mut nullable_flag = false;
        if let Some(declared) = object.get("type") {
            let names = match declared {
                JsonValue::Array(names) => names.iter().collect(),
                name => vec![name],
            };
            let mask = names.iter().try_fold(TypeMask::EMPTY, |mask, name| {
                Some(mask.union(TypeMask::from_type_str(name.as_str()?)?))
            });
            match mask {
                Some(mask) => {
                    let nullable = object.get("nullable").and_then(JsonValue::as_bool);
                    nullable_flag = nullable == Some(true) && !mask.contains(TypeMask::NULL);
                    conjuncts.push(SchemaExpr::Types(if nullable == Some(true) {
                        mask.union(TypeMask::NULL)
                    } else {
                        mask
                    }));
                }
                None => conjuncts.push(opaque("type", TypeMask::ALL, self.identity("type", node))),
            }
        }
        if let Some(value) = object.get("const") {
            conjuncts.push(SchemaExpr::Const(value.clone()));
        }
        if let Some(values) = object.get("enum").and_then(JsonValue::as_array) {
            conjuncts.push(enum_atom(values.clone(), nullable_flag));
        }

        let mut number = |key: &str| match object.get(key) {
            Some(JsonValue::Number(n)) => {
                let exact = Decimal::from_number(n);
                if exact.is_none() {
                    let (name, applies) = opaque_keyword(key);
                    conjuncts.push(opaque(name, applies, Some(format!("{key}={n}"))));
                }
                exact
            }
            _ => None,
        };
        let flag = |key: &str| object.get(key).and_then(JsonValue::as_bool) == Some(true);
        let mins = [
            number("minimum").map(|value| Bound {
                value,
                exclusive: flag("exclusiveMinimum"),
            }),
            number("exclusiveMinimum").map(|value| Bound {
                value,
                exclusive: true,
            }),
        ];
        let maxs = [
            number("maximum").map(|value| Bound {
                value,
                exclusive: flag("exclusiveMaximum"),
            }),
            number("exclusiveMaximum").map(|value| Bound {
                value,
                exclusive: true,
            }),
        ];
        let multiple_of = number("multipleOf").filter(|m| m.is_positive());
        conjuncts.push(number_atom(mins, maxs, multiple_of));

        let size = |key: &str| {
            object
                .get(key)
                .and_then(JsonValue::as_u64)
                .and_then(|n| usize::try_from(n).ok())
        };
        let text = |key: &str| {
            object
                .get(key)
                .and_then(JsonValue::as_str)
                .map(str::to_string)
        };
        conjuncts.push(string_atom(
            size("minLength"),
            size("maxLength"),
            text("pattern"),
        ));
        if let Some(format) = text("format") {
            conjuncts.push(SchemaExpr::Format(format));
        }
    }

    fn lower_object_atom(
        &mut self,
        object: &'a JsonMap<String, JsonValue>,
        depth: usize,
        open: bool,
    ) -> SchemaExpr {
        let size = |key: &str| {
            object
                .get(key)
                .and_then(JsonValue::as_u64)
                .and_then(|n| usize::try_from(n).ok())
        };
        let required = object
            .get("required")
            .and_then(JsonValue::as_array)
            .into_iter()
            .flatten()
            .filter_map(|name| name.as_str().map(str::to_string))
            .collect();
        let properties = object
            .get("properties")
            .and_then(JsonValue::as_object)
            .into_iter()
            .flatten()
            .map(|(name, schema)| (name.clone(), self.lower(schema, depth + 1)))
            .collect();
        let additional = match object.get("additionalProperties") {
            _ if open => AdditionalExpr::AllowAll,
            None | Some(JsonValue::Bool(true)) => AdditionalExpr::AllowAll,
            Some(JsonValue::Bool(false)) => AdditionalExpr::Forbid,
            Some(schema) => AdditionalExpr::Schema(Box::new(self.lower(schema, depth + 1))),
        };
        ObjectParts {
            required,
            properties,
            additional,
            min_props: size("minProperties"),
            max_props: size("maxProperties"),
        }
        .into_atom()
    }
}

/// Whether a concrete value is known to satisfy `expr`.
#[must_use]
pub fn matches_schema_expr(expr: &SchemaExpr, val: &JsonValue) -> bool {
    evaluate(expr, val) == Some(true)
}

/// Evaluate `expr` on a value: `None` when the answer rests on something that
/// is not modelled.
#[must_use]
pub fn evaluate(expr: &SchemaExpr, value: &JsonValue) -> Option<bool> {
    match expr {
        SchemaExpr::Top => Some(true),
        SchemaExpr::Bottom => Some(false),
        SchemaExpr::Const(expected) => json_equal(value, expected),
        SchemaExpr::Enum(values) => any_true(values.iter().map(|v| json_equal(value, v))),
        SchemaExpr::Types(mask) => {
            let kinds = TypeMask::of(value);
            if !mask.contains(kinds) {
                Some(false)
            } else if mask.complement().contains(kinds) {
                None
            } else {
                Some(true)
            }
        }
        SchemaExpr::Number {
            min,
            max,
            multiple_of,
        } => {
            let JsonValue::Number(number) = value else {
                return Some(true);
            };
            let number = Decimal::from_number(number)?;
            let above = min.is_none_or(|b| number > b.value || (!b.exclusive && number == b.value));
            let below = max.is_none_or(|b| number < b.value || (!b.exclusive && number == b.value));
            if !above || !below {
                return Some(false);
            }
            multiple_of.map_or(Some(true), |m| number.is_multiple_of(m))
        }
        SchemaExpr::String {
            min_len,
            max_len,
            pattern,
        } => {
            let JsonValue::String(text) = value else {
                return Some(true);
            };
            let length = text.chars().count();
            if min_len.is_some_and(|min| length < min) || max_len.is_some_and(|max| length > max) {
                return Some(false);
            }
            pattern
                .as_ref()
                .map_or(Some(true), |p| strings::pattern_matches(p, text))
        }
        SchemaExpr::Format(name) => strings::format_matches(name, value),
        SchemaExpr::Object {
            required,
            properties,
            additional,
            min_props,
            max_props,
        } => {
            let JsonValue::Object(object) = value else {
                return Some(true);
            };
            if min_props.is_some_and(|min| object.len() < min)
                || max_props.is_some_and(|max| object.len() > max)
                || required.iter().any(|key| !object.contains_key(key))
            {
                return Some(false);
            }
            all_true(
                object
                    .iter()
                    .map(|(key, inner)| match (properties.get(key), additional) {
                        (Some(schema), _) => evaluate(schema, inner),
                        (None, AdditionalExpr::AllowAll) => Some(true),
                        (None, AdditionalExpr::Forbid) => Some(false),
                        (None, AdditionalExpr::Schema(schema)) => evaluate(schema, inner),
                    }),
            )
        }
        SchemaExpr::Array {
            items,
            min_items,
            max_items,
        } => {
            let JsonValue::Array(array) = value else {
                return Some(true);
            };
            if min_items.is_some_and(|min| array.len() < min)
                || max_items.is_some_and(|max| array.len() > max)
            {
                return Some(false);
            }
            items.as_ref().map_or(Some(true), |schema| {
                all_true(array.iter().map(|item| evaluate(schema, item)))
            })
        }
        SchemaExpr::AllOf(items) => all_true(items.iter().map(|i| evaluate(i, value))),
        SchemaExpr::AnyOf(items) => any_true(items.iter().map(|i| evaluate(i, value))),
        SchemaExpr::OneOf(items) => {
            let mut hits = 0usize;
            let mut unknown = false;
            for item in items {
                match evaluate(item, value) {
                    Some(true) => hits += 1,
                    Some(false) => {}
                    None => unknown = true,
                }
            }
            match (hits, unknown) {
                (2.., _) | (0, false) => Some(false),
                (1, false) => Some(true),
                _ => None,
            }
        }
        SchemaExpr::Not(inner) => evaluate(inner, value).map(|b| !b),
        SchemaExpr::Opaque { applies, .. } => {
            (!applies.contains(TypeMask::of(value))).then_some(true)
        }
    }
}

fn all_true(results: impl Iterator<Item = Option<bool>>) -> Option<bool> {
    let mut known = Some(true);
    for result in results {
        match result {
            Some(false) => return Some(false),
            Some(true) => {}
            None => known = None,
        }
    }
    known
}

fn any_true(results: impl Iterator<Item = Option<bool>>) -> Option<bool> {
    all_true(results.map(|r| r.map(|b| !b))).map(|b| !b)
}

/// JSON Schema equality: numbers compare by value, not by spelling.
fn json_equal(a: &JsonValue, b: &JsonValue) -> Option<bool> {
    match (a, b) {
        (JsonValue::Number(x), JsonValue::Number(y)) => {
            if x == y {
                return Some(true);
            }
            Some(Decimal::from_number(x)? == Decimal::from_number(y)?)
        }
        (JsonValue::Array(x), JsonValue::Array(y)) => {
            if x.len() != y.len() {
                return Some(false);
            }
            all_true(x.iter().zip(y).map(|(x, y)| json_equal(x, y)))
        }
        (JsonValue::Object(x), JsonValue::Object(y)) => {
            if x.len() != y.len() {
                return Some(false);
            }
            all_true(
                x.iter()
                    .map(|(k, v)| y.get(k).map_or(Some(false), |w| json_equal(v, w))),
            )
        }
        _ => Some(a == b),
    }
}
