//! Product-domain request lattice, JSON Path-Tree solver, and exact static routing proofs.
//!
//! Operates over [`MockRegistry`] mocks in exact `RoutingSnapshot` precedence
//! order (`priority` desc, `insertion_seq` asc, `id` asc), partitioned by
//! `MockScope`. Every synthesized counterexample witness is self-verified
//! against `ferrimock`'s own [`MockMatcher::find_match_request`] before being
//! emitted (Cedar-style witness verification — zero false counterexamples).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, OnceLock};

use ferrimock::config::ai::AiProtocol;
use ferrimock::engine::{MockMatcher, MockRegistry};
use ferrimock::types::{
    BodyMatcher, GraphQLOperationType, HeaderMatchPattern, HostMatcher, IntrospectionMatcher,
    MockDefinition, MockRequest, QueryMatcher, UrlPattern, normalize_host,
    normalize_host_preserving_port,
};
use http::{HeaderMap, Method};
use lean_string::LeanString;
use rustc_hash::FxHashMap;
use serde_json::{Map as JsonMap, Value as JsonValue, json};

use crate::sfa::{ByteSet, DEFAULT_MAX_DFA_STATES, OptionSfa, RegAst, Sfa};
use crate::verdict::{
    CheckCategory, CheckConfig, CheckFinding, ConcreteRequest, Counterexample, DiagnosticSeverity,
    FindingVerdict, UncheckedReason,
};

/// Maximum number of disjoint fragments tracked during domain subtraction $M_k \setminus \bigcup M_j$.
const MAX_SUBTRACT_FRAGMENTS: usize = 256;

// ============================================================================
// JSON Path-Tree Constraint Solver
// ============================================================================

/// A single JSONPath traversal step matching `ferrimock::types::json_path_lookup`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JsonPathStep {
    Key(String),
    Index(usize),
}

/// Parse a `ferrimock`-dialect JSONPath (`$.a.b[0].c` or `a.b[0].c`) into steps.
#[must_use]
pub fn parse_json_path(path: &str) -> Vec<JsonPathStep> {
    let trimmed = path.strip_prefix("$.").unwrap_or(path);
    let mut rest = trimmed.strip_prefix('$').unwrap_or(trimmed);
    let mut steps = Vec::new();

    while !rest.is_empty() {
        if let Some(after_dot) = rest.strip_prefix('.') {
            rest = after_dot;
            continue;
        }
        if let Some(after_bracket) = rest.strip_prefix('[') {
            let (idx_str, tail) = match after_bracket.split_once(']') {
                Some((idx, t)) => (idx, t),
                None => (after_bracket, ""),
            };
            if let Ok(idx) = idx_str.parse::<usize>() {
                steps.push(JsonPathStep::Index(idx));
            }
            rest = tail;
            continue;
        }
        let end = rest.find(['.', '[']).unwrap_or(rest.len());
        if let Some(key) = rest.get(..end)
            && !key.is_empty()
        {
            steps.push(JsonPathStep::Key(key.to_string()));
        }
        rest = rest.get(end..).unwrap_or("");
    }

    steps
}

/// Structural constraint tree over a JSON document.
///
/// Supports exact values, SFA string languages (for `"~<regex>"` values in MCP
/// `arguments`/`params`), nested object key constraints, and array index
/// constraints, with sound unification and minimal concrete witness synthesis.
#[derive(Debug, Clone)]
pub enum JsonTree {
    /// Unconstrained JSON value.
    Any,
    /// Must equal this exact JSON value.
    Exact(JsonValue),
    /// Must be a JSON string accepted by this SFA.
    StringLang(Box<Sfa>),
    /// Must be a JSON object satisfying each child constraint.
    Object(BTreeMap<String, JsonTree>),
    /// Must be a JSON array satisfying each indexed child constraint.
    Array(BTreeMap<usize, JsonTree>),
}

/// Reason two [`JsonTree`] constraints cannot both be satisfied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsonConflict {
    pub path: String,
    pub detail: String,
}

impl JsonTree {
    /// Build a [`JsonTree`] from a single JSONPath and expected value.
    ///
    /// When `allow_tilde_regex` is `true` (MCP `arguments`/`params`), a string
    /// starting with `~` is compiled as an [`Sfa`] regex constraint.
    pub fn from_path_constraint(
        path: &str,
        expected: &JsonValue,
        allow_tilde_regex: bool,
        max_states: usize,
    ) -> Result<Self, UncheckedReason> {
        let leaf = if allow_tilde_regex
            && let Some(s) = expected.as_str()
            && let Some(re_str) = s.strip_prefix('~')
        {
            Self::StringLang(Box::new(Sfa::from_regex(re_str, max_states)?))
        } else {
            Self::Exact(expected.clone())
        };

        let steps = parse_json_path(path);
        let mut tree = leaf;
        for step in steps.into_iter().rev() {
            tree = match step {
                JsonPathStep::Key(k) => {
                    let mut map = BTreeMap::new();
                    map.insert(k, tree);
                    Self::Object(map)
                }
                JsonPathStep::Index(idx) => {
                    let mut map = BTreeMap::new();
                    map.insert(idx, tree);
                    Self::Array(map)
                }
            };
        }
        Ok(tree)
    }

    /// Unify (intersect) two [`JsonTree`] constraints.
    ///
    /// Returns `Ok(Ok(merged))` if satisfiable, `Ok(Err(conflict))` if proved
    /// unsatisfiable, or `Err(UncheckedReason)` if an automaton budget was exceeded.
    pub fn unify(
        &self,
        other: &Self,
        max_states: usize,
    ) -> Result<Result<Self, JsonConflict>, UncheckedReason> {
        self.unify_at(other, "$", max_states)
    }

    fn unify_at(
        &self,
        other: &Self,
        path: &str,
        max_states: usize,
    ) -> Result<Result<Self, JsonConflict>, UncheckedReason> {
        match (self, other) {
            (Self::Any, x) | (x, Self::Any) => Ok(Ok(x.clone())),
            (Self::Exact(a), Self::Exact(b)) => {
                if a == b {
                    Ok(Ok(Self::Exact(a.clone())))
                } else {
                    Ok(Err(JsonConflict {
                        path: path.to_string(),
                        detail: format!("conflicting exact values `{a}` vs `{b}`"),
                    }))
                }
            }
            (Self::Exact(v), Self::StringLang(sfa)) | (Self::StringLang(sfa), Self::Exact(v)) => {
                if let Some(s) = v.as_str() {
                    if sfa.accepts(s) {
                        Ok(Ok(Self::Exact(v.clone())))
                    } else {
                        Ok(Err(JsonConflict {
                            path: path.to_string(),
                            detail: format!("string `{s}` does not match required regex"),
                        }))
                    }
                } else {
                    Ok(Err(JsonConflict {
                        path: path.to_string(),
                        detail: format!("expected string matching regex, found `{v}`"),
                    }))
                }
            }
            (Self::StringLang(a), Self::StringLang(b)) => {
                let inter = a.intersect(b, max_states)?;
                if inter.is_empty() {
                    Ok(Err(JsonConflict {
                        path: path.to_string(),
                        detail: "regex constraints have empty intersection".to_string(),
                    }))
                } else {
                    Ok(Ok(Self::StringLang(Box::new(inter))))
                }
            }
            (Self::Exact(v), Self::Object(map)) | (Self::Object(map), Self::Exact(v)) => {
                let Some(obj) = v.as_object() else {
                    return Ok(Err(JsonConflict {
                        path: path.to_string(),
                        detail: format!(
                            "type conflict: requires object but constrained to scalar/array `{v}`"
                        ),
                    }));
                };
                for (k, sub) in map {
                    let child_path = format!("{path}.{k}");
                    let Some(val) = obj.get(k) else {
                        return Ok(Err(JsonConflict {
                            path: child_path,
                            detail: format!("exact object `{v}` omits required key `{k}`"),
                        }));
                    };
                    match Self::Exact(val.clone()).unify_at(sub, &child_path, max_states)? {
                        Ok(_) => {}
                        Err(conflict) => return Ok(Err(conflict)),
                    }
                }
                Ok(Ok(Self::Exact(v.clone())))
            }
            (Self::Exact(v), Self::Array(map)) | (Self::Array(map), Self::Exact(v)) => {
                let Some(arr) = v.as_array() else {
                    return Ok(Err(JsonConflict {
                        path: path.to_string(),
                        detail: format!(
                            "type conflict: requires array but constrained to `{v}`"
                        ),
                    }));
                };
                for (&idx, sub) in map {
                    let child_path = format!("{path}[{idx}]");
                    let Some(val) = arr.get(idx) else {
                        return Ok(Err(JsonConflict {
                            path: child_path,
                            detail: format!(
                                "exact array of length {} cannot satisfy index {idx}",
                                arr.len()
                            ),
                        }));
                    };
                    match Self::Exact(val.clone()).unify_at(sub, &child_path, max_states)? {
                        Ok(_) => {}
                        Err(conflict) => return Ok(Err(conflict)),
                    }
                }
                Ok(Ok(Self::Exact(v.clone())))
            }
            (Self::Object(a), Self::Object(b)) => {
                let mut merged = a.clone();
                for (k, vb) in b {
                    let child_path = format!("{path}.{k}");
                    if let Some(va) = merged.get(k) {
                        match va.unify_at(vb, &child_path, max_states)? {
                            Ok(u) => {
                                merged.insert(k.clone(), u);
                            }
                            Err(conflict) => return Ok(Err(conflict)),
                        }
                    } else {
                        merged.insert(k.clone(), vb.clone());
                    }
                }
                Ok(Ok(Self::Object(merged)))
            }
            (Self::Array(a), Self::Array(b)) => {
                let mut merged = a.clone();
                for (&idx, vb) in b {
                    let child_path = format!("{path}[{idx}]");
                    if let Some(va) = merged.get(&idx) {
                        match va.unify_at(vb, &child_path, max_states)? {
                            Ok(u) => {
                                merged.insert(idx, u);
                            }
                            Err(conflict) => return Ok(Err(conflict)),
                        }
                    } else {
                        merged.insert(idx, vb.clone());
                    }
                }
                Ok(Ok(Self::Array(merged)))
            }
            (Self::Object(_), Self::Array(_)) | (Self::Array(_), Self::Object(_)) => {
                Ok(Err(JsonConflict {
                    path: path.to_string(),
                    detail: "type conflict: requires both object and array".to_string(),
                }))
            }
            (Self::StringLang(_), Self::Object(_)) | (Self::Object(_), Self::StringLang(_)) => {
                Ok(Err(JsonConflict {
                    path: path.to_string(),
                    detail: "type conflict: requires both string and object".to_string(),
                }))
            }
            (Self::StringLang(_), Self::Array(_)) | (Self::Array(_), Self::StringLang(_)) => {
                Ok(Err(JsonConflict {
                    path: path.to_string(),
                    detail: "type conflict: requires both string and array".to_string(),
                }))
            }
        }
    }

    /// Returns `true` if `self` is a subset of `other` (every JSON satisfying `self` also satisfies `other`).
    pub fn is_subset_of(
        &self,
        other: &Self,
        max_states: usize,
    ) -> Result<bool, UncheckedReason> {
        match (self, other) {
            (_, Self::Any) => Ok(true),
            (Self::Exact(v), _) => Ok(other.matches_value(v)),
            (Self::StringLang(a), Self::StringLang(b)) => a.is_subset_of(b, max_states),
            (Self::StringLang(a), Self::Exact(JsonValue::String(s))) => {
                a.is_subset_of(&Sfa::literal(s), max_states)
            }
            (Self::StringLang(a), Self::Exact(_)) => Ok(a.is_empty()),
            (Self::Object(a), Self::Object(b)) => {
                for (k, sub_b) in b {
                    let Some(sub_a) = a.get(k) else {
                        return Ok(false);
                    };
                    if !sub_a.is_subset_of(sub_b, max_states)? {
                        return Ok(false);
                    }
                }
                Ok(true)
            }
            (Self::Array(a), Self::Array(b)) => {
                for (idx, sub_b) in b {
                    let Some(sub_a) = a.get(idx) else {
                        return Ok(false);
                    };
                    if !sub_a.is_subset_of(sub_b, max_states)? {
                        return Ok(false);
                    }
                }
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    /// Test whether a concrete [`JsonValue`] satisfies this tree.
    #[must_use]
    pub fn matches_value(&self, value: &JsonValue) -> bool {
        match self {
            Self::Any => true,
            Self::Exact(expected) => value == expected,
            Self::StringLang(sfa) => value.as_str().is_some_and(|s| sfa.accepts(s)),
            Self::Object(map) => value.as_object().is_some_and(|obj| {
                map.iter()
                    .all(|(k, sub)| obj.get(k).is_some_and(|v| sub.matches_value(v)))
            }),
            Self::Array(map) => value.as_array().is_some_and(|arr| {
                map.iter()
                    .all(|(&idx, sub)| arr.get(idx).is_some_and(|v| sub.matches_value(v)))
            }),
        }
    }

    /// Synthesize a minimal concrete [`JsonValue`] satisfying this constraint tree.
    #[must_use]
    pub fn synthesize(&self) -> Option<JsonValue> {
        match self {
            Self::Any => Some(JsonValue::Object(JsonMap::new())),
            Self::Exact(v) => Some(v.clone()),
            Self::StringLang(sfa) => sfa.shortest_witness().map(JsonValue::String),
            Self::Object(map) => {
                let mut obj = JsonMap::new();
                for (k, sub) in map {
                    obj.insert(k.clone(), sub.synthesize()?);
                }
                Some(JsonValue::Object(obj))
            }
            Self::Array(map) => {
                let max_idx = map.keys().copied().max().unwrap_or(0);
                let mut arr = vec![JsonValue::Null; max_idx + 1];
                for (&idx, sub) in map {
                    if let Some(slot) = arr.get_mut(idx) {
                        *slot = sub.synthesize()?;
                    }
                }
                Some(JsonValue::Array(arr))
            }
        }
    }

    /// Synthesize a concrete [`JsonValue`] satisfying `self` while violating EVERY tree in `avoid`.
    ///
    /// Recurses into nested objects/arrays and re-checks all `avoid` constraints so
    /// fixing one avoided constraint never re-satisfies an earlier one.
    #[must_use]
    pub fn synthesize_avoiding(&self, avoid: &[JsonTree]) -> Option<JsonValue> {
        if avoid.is_empty() {
            return self.synthesize();
        }
        if avoid.iter().any(|a| matches!(a, Self::Any)) {
            return None;
        }

        let base = self.synthesize()?;
        if avoid.iter().all(|a| !a.matches_value(&base)) {
            return Some(base);
        }

        match self {
            Self::Any => {
                let static_candidates = [
                    json!({}),
                    json!({"__verify_other": true}),
                    json!(null),
                    json!(0),
                    json!(1),
                    json!(false),
                    json!(true),
                    json!("__verify_other"),
                    json!([]),
                ];
                for candidate in static_candidates {
                    if avoid.iter().all(|a| !a.matches_value(&candidate)) {
                        return Some(candidate);
                    }
                }
                for n in 2..32 {
                    let cand = json!(n);
                    if avoid.iter().all(|a| !a.matches_value(&cand)) {
                        return Some(cand);
                    }
                    let str_cand = json!(format!("__verify_alt_{n}"));
                    if avoid.iter().all(|a| !a.matches_value(&str_cand)) {
                        return Some(str_cand);
                    }
                }
                None
            }
            Self::Exact(_) => None,
            Self::StringLang(sfa) => {
                let mut rem = (**sfa).clone();
                for av in avoid {
                    match av {
                        Self::Exact(JsonValue::String(bad)) => {
                            rem = rem.difference(&Sfa::literal(bad), 4096).ok()?;
                        }
                        Self::StringLang(bad_sfa) => {
                            rem = rem.difference(bad_sfa, 4096).ok()?;
                        }
                        _ => {}
                    }
                }
                let cand = JsonValue::String(rem.shortest_witness()?);
                (self.matches_value(&cand) && avoid.iter().all(|a| !a.matches_value(&cand)))
                    .then_some(cand)
            }
            Self::Object(self_map) => {
                let JsonValue::Object(mut obj) = base else {
                    return None;
                };

                // If any avoided constraint is an exact object, adding one fresh key not in
                // `self_map` or any avoided object breaks exact equality cleanly.
                let has_exact_obj_avoid = avoid
                    .iter()
                    .any(|a| matches!(a, Self::Exact(JsonValue::Object(_))));
                if has_exact_obj_avoid {
                    let mut extra_key = "__verify_other".to_string();
                    let mut suffix = 0usize;
                    while self_map.contains_key(&extra_key)
                        || avoid.iter().any(|a| match a {
                            Self::Exact(JsonValue::Object(m)) => m.contains_key(&extra_key),
                            Self::Object(m) => m.contains_key(&extra_key),
                            _ => false,
                        })
                    {
                        suffix += 1;
                        extra_key = format!("__verify_other_{suffix}");
                    }
                    obj.insert(extra_key, JsonValue::Bool(true));
                }

                let cand = JsonValue::Object(obj.clone());
                if self.matches_value(&cand) && avoid.iter().all(|a| !a.matches_value(&cand)) {
                    return Some(cand);
                }

                // Collect active `Self::Object` avoids that still match `obj`.
                let active_avoids: Vec<&BTreeMap<String, JsonTree>> = avoid
                    .iter()
                    .filter(|a| a.matches_value(&cand))
                    .filter_map(|a| match a {
                        Self::Object(m) => Some(m),
                        _ => None,
                    })
                    .collect();

                if active_avoids.is_empty() {
                    return None;
                }

                // Fast pass: for each constrained key in `self_map`, try avoiding all active
                // sub-constraints on that key simultaneously via recursive `synthesize_avoiding`.
                for (k, self_sub) in self_map {
                    let key_avoids: Vec<JsonTree> = active_avoids
                        .iter()
                        .filter_map(|av_map| av_map.get(k).cloned())
                        .collect();
                    if key_avoids.is_empty() {
                        continue;
                    }
                    if let Some(alt_val) = self_sub.synthesize_avoiding(&key_avoids) {
                        let prev = obj.insert(k.clone(), alt_val);
                        let trial = JsonValue::Object(obj.clone());
                        if self.matches_value(&trial)
                            && avoid.iter().all(|a| !a.matches_value(&trial))
                        {
                            return Some(trial);
                        }
                        if !active_avoids
                            .iter()
                            .all(|av_map| Self::Object((*av_map).clone()).matches_value(&trial))
                        {
                            // Keep progress if it reduced matching avoids, otherwise restore.
                            continue;
                        }
                        if let Some(old_v) = prev {
                            obj.insert(k.clone(), old_v);
                        }
                    }
                }

                // Backtracking pass: assign each active avoided object to one key where we
                // can negate it without violating previously negated constraints on that key.
                let mut budget = 64usize;
                let mut per_key_avoids: BTreeMap<String, Vec<JsonTree>> = BTreeMap::new();
                if let Some(solved) = synthesize_object_avoiding_bt(
                    self_map,
                    avoid,
                    &mut obj,
                    &mut per_key_avoids,
                    &mut budget,
                ) && self.matches_value(&solved)
                    && avoid.iter().all(|a| !a.matches_value(&solved))
                {
                    return Some(solved);
                }

                None
            }
            Self::Array(self_map) => {
                let JsonValue::Array(mut arr) = base else {
                    return None;
                };

                let has_exact_arr_avoid = avoid
                    .iter()
                    .any(|a| matches!(a, Self::Exact(JsonValue::Array(_))));
                if has_exact_arr_avoid {
                    arr.push(JsonValue::Null);
                }

                let cand = JsonValue::Array(arr.clone());
                if self.matches_value(&cand) && avoid.iter().all(|a| !a.matches_value(&cand)) {
                    return Some(cand);
                }

                for (&idx, self_sub) in self_map {
                    let idx_avoids: Vec<JsonTree> = avoid
                        .iter()
                        .filter_map(|a| match a {
                            Self::Array(m) => m.get(&idx).cloned(),
                            _ => None,
                        })
                        .collect();
                    if idx_avoids.is_empty() {
                        continue;
                    }
                    if let Some(alt_val) = self_sub.synthesize_avoiding(&idx_avoids)
                        && let Some(slot) = arr.get_mut(idx)
                    {
                        *slot = alt_val;
                        let trial = JsonValue::Array(arr.clone());
                        if self.matches_value(&trial)
                            && avoid.iter().all(|a| !a.matches_value(&trial))
                        {
                            return Some(trial);
                        }
                    }
                }

                None
            }
        }
    }
}

fn synthesize_object_avoiding_bt(
    self_map: &BTreeMap<String, JsonTree>,
    all_avoids: &[JsonTree],
    cur_obj: &mut JsonMap<String, JsonValue>,
    per_key_avoids: &mut BTreeMap<String, Vec<JsonTree>>,
    budget: &mut usize,
) -> Option<JsonValue> {
    if *budget == 0 {
        return None;
    }
    *budget -= 1;

    let current_val = JsonValue::Object(cur_obj.clone());
    let next_matching = all_avoids.iter().find(|a| a.matches_value(&current_val));
    let Some(target_avoid) = next_matching else {
        return Some(current_val);
    };

    let JsonTree::Object(av_map) = target_avoid else {
        return None;
    };

    for (k, av_sub) in av_map {
        let Some(self_sub) = self_map.get(k) else {
            continue;
        };
        let entry = per_key_avoids.entry(k.clone()).or_default();
        entry.push(av_sub.clone());
        let attempt = self_sub.synthesize_avoiding(entry);
        if let Some(new_val) = attempt {
            let prev = cur_obj.insert(k.clone(), new_val);
            if let Some(found) = synthesize_object_avoiding_bt(
                self_map,
                all_avoids,
                cur_obj,
                per_key_avoids,
                budget,
            ) {
                return Some(found);
            }
            if let Some(old_v) = prev {
                cur_obj.insert(k.clone(), old_v);
            }
        }
        if let Some(vec_ref) = per_key_avoids.get_mut(k) {
            vec_ref.pop();
        }
    }

    None
}

// ============================================================================
// MethodSet & Protocol Sets
// ============================================================================

const STANDARD_METHODS: [Method; 7] = [
    Method::GET,
    Method::POST,
    Method::PUT,
    Method::DELETE,
    Method::PATCH,
    Method::HEAD,
    Method::OPTIONS,
];

/// Exact set of HTTP methods matched by a mock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MethodSet {
    /// True if all standard + custom methods are matched.
    pub all: bool,
    /// Bitmask over `STANDARD_METHODS` (`0..7`).
    pub standard_mask: u8,
    /// Custom non-standard HTTP method names (e.g. `PROPFIND`).
    pub custom: BTreeSet<String>,
    /// Excluded custom methods when `all == true`.
    pub excluded_custom: BTreeSet<String>,
}

impl MethodSet {
    #[must_use]
    pub fn all() -> Self {
        Self {
            all: true,
            standard_mask: 0b0111_1111,
            custom: BTreeSet::new(),
            excluded_custom: BTreeSet::new(),
        }
    }

    #[must_use]
    pub fn empty() -> Self {
        Self {
            all: false,
            standard_mask: 0,
            custom: BTreeSet::new(),
            excluded_custom: BTreeSet::new(),
        }
    }

    #[must_use]
    pub fn from_methods(methods: &[Method]) -> Self {
        if methods.is_empty() {
            return Self::all();
        }
        let mut set = Self::empty();
        for m in methods {
            set.insert(m);
        }
        set
    }

    pub fn insert(&mut self, method: &Method) {
        if let Some(pos) = STANDARD_METHODS.iter().position(|m| m == method) {
            self.standard_mask |= 1u8 << pos;
        } else {
            self.custom.insert(method.as_str().to_string());
        }
    }

    #[must_use]
    pub fn contains(&self, method: &Method) -> bool {
        if let Some(pos) = STANDARD_METHODS.iter().position(|m| m == method) {
            (self.standard_mask & (1u8 << pos)) != 0
        } else if self.all {
            !self.excluded_custom.contains(method.as_str())
        } else {
            self.custom.contains(method.as_str())
        }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        !self.all && self.standard_mask == 0 && self.custom.is_empty()
    }

    #[must_use]
    pub fn intersect(&self, other: &Self) -> Self {
        let standard_mask = self.standard_mask & other.standard_mask;
        match (self.all, other.all) {
            (true, true) => Self {
                all: true,
                standard_mask,
                custom: BTreeSet::new(),
                excluded_custom: self
                    .excluded_custom
                    .union(&other.excluded_custom)
                    .cloned()
                    .collect(),
            },
            (true, false) => Self {
                all: false,
                standard_mask,
                custom: other
                    .custom
                    .difference(&self.excluded_custom)
                    .cloned()
                    .collect(),
                excluded_custom: BTreeSet::new(),
            },
            (false, true) => Self {
                all: false,
                standard_mask,
                custom: self
                    .custom
                    .difference(&other.excluded_custom)
                    .cloned()
                    .collect(),
                excluded_custom: BTreeSet::new(),
            },
            (false, false) => Self {
                all: false,
                standard_mask,
                custom: self.custom.intersection(&other.custom).cloned().collect(),
                excluded_custom: BTreeSet::new(),
            },
        }
    }

    #[must_use]
    pub fn difference(&self, other: &Self) -> Self {
        let standard_mask = self.standard_mask & !other.standard_mask;
        match (self.all, other.all) {
            (true, true) => {
                // Only custom methods excluded by `other` and not by `self` survive
                Self {
                    all: false,
                    standard_mask,
                    custom: other
                        .excluded_custom
                        .difference(&self.excluded_custom)
                        .cloned()
                        .collect(),
                    excluded_custom: BTreeSet::new(),
                }
            }
            (true, false) => Self {
                all: true,
                standard_mask,
                custom: BTreeSet::new(),
                excluded_custom: self
                    .excluded_custom
                    .union(&other.custom)
                    .cloned()
                    .collect(),
            },
            (false, true) => Self {
                all: false,
                standard_mask,
                custom: self
                    .custom
                    .intersection(&other.excluded_custom)
                    .cloned()
                    .collect(),
                excluded_custom: BTreeSet::new(),
            },
            (false, false) => Self {
                all: false,
                standard_mask,
                custom: self.custom.difference(&other.custom).cloned().collect(),
                excluded_custom: BTreeSet::new(),
            },
        }
    }

    #[must_use]
    pub fn is_subset_of(&self, other: &Self) -> bool {
        self.difference(other).is_empty()
    }

    /// Pick a canonical witness HTTP method (preferring POST when `prefer_post` is true).
    #[must_use]
    pub fn witness(&self, prefer_post: bool) -> Option<Method> {
        if prefer_post && self.contains(&Method::POST) {
            return Some(Method::POST);
        }
        for (idx, m) in STANDARD_METHODS.iter().enumerate() {
            if (self.standard_mask & (1u8 << idx)) != 0 {
                return Some(m.clone());
            }
        }
        if let Some(c) = self.custom.iter().next() {
            return Method::from_bytes(c.as_bytes()).ok();
        }
        if self.all {
            return Method::from_bytes(b"CUSTOM").ok();
        }
        None
    }
}

/// Bitmask over the 4 AI wire protocols (`OpenaiChat`, `OpenaiResponses`, `Anthropic`, `Gemini`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AiProtocolSet(u8);

impl AiProtocolSet {
    pub const ALL: Self = Self(0b0000_1111);
    pub const EMPTY: Self = Self(0);

    #[must_use]
    pub const fn single(p: AiProtocol) -> Self {
        Self(match p {
            AiProtocol::OpenaiChat => 1 << 0,
            AiProtocol::OpenaiResponses => 1 << 1,
            AiProtocol::Anthropic => 1 << 2,
            AiProtocol::Gemini => 1 << 3,
        })
    }

    #[must_use]
    pub const fn contains(self, p: AiProtocol) -> bool {
        (self.0 & Self::single(p).0) != 0
    }

    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    #[must_use]
    pub const fn intersect(self, other: Self) -> Self {
        Self(self.0 & other.0)
    }

    #[must_use]
    pub const fn difference(self, other: Self) -> Self {
        Self(self.0 & !other.0)
    }

    #[must_use]
    pub const fn first(self) -> Option<AiProtocol> {
        if self.contains(AiProtocol::OpenaiChat) {
            Some(AiProtocol::OpenaiChat)
        } else if self.contains(AiProtocol::Anthropic) {
            Some(AiProtocol::Anthropic)
        } else if self.contains(AiProtocol::OpenaiResponses) {
            Some(AiProtocol::OpenaiResponses)
        } else if self.contains(AiProtocol::Gemini) {
            Some(AiProtocol::Gemini)
        } else {
            None
        }
    }
}

/// Bitmask over boolean domain `{false, true}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BoolSet(u8);

impl BoolSet {
    pub const EMPTY: Self = Self(0);
    pub const FALSE: Self = Self(1);
    pub const TRUE: Self = Self(2);
    pub const BOTH: Self = Self(3);

    #[must_use]
    pub const fn from_opt(v: Option<bool>) -> Self {
        match v {
            None => Self::BOTH,
            Some(false) => Self::FALSE,
            Some(true) => Self::TRUE,
        }
    }

    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    #[must_use]
    pub const fn intersect(self, other: Self) -> Self {
        Self(self.0 & other.0)
    }

    #[must_use]
    pub const fn difference(self, other: Self) -> Self {
        Self(self.0 & !other.0)
    }

    #[must_use]
    pub const fn allows_true(self) -> bool {
        (self.0 & 2) != 0
    }

    #[must_use]
    pub const fn allows_false(self) -> bool {
        (self.0 & 1) != 0
    }

    #[must_use]
    pub const fn witness(self) -> Option<bool> {
        if self.allows_false() {
            Some(false)
        } else if self.allows_true() {
            Some(true)
        } else {
            None
        }
    }
}

// ============================================================================
// Sub-Domains: MCP, AI, GraphQL
// ============================================================================

#[derive(Debug, Clone)]
pub struct McpDomain {
    pub match_any: bool,
    pub rpc_method: Option<Sfa>,
    pub tool: Option<Sfa>,
    pub resource: Option<Sfa>,
    pub prompt: Option<Sfa>,
    pub arguments: JsonTree,
    pub params: JsonTree,
    pub avoid_arguments: Vec<JsonTree>,
    pub avoid_params: Vec<JsonTree>,
}

impl McpDomain {
    fn intersect(
        &self,
        other: &Self,
        max_states: usize,
    ) -> Result<Option<Self>, UncheckedReason> {
        if self.match_any {
            return Ok(Some(other.clone()));
        }
        if other.match_any {
            return Ok(Some(self.clone()));
        }
        let rpc_method = match intersect_opt_sfa(
            self.rpc_method.as_ref(),
            other.rpc_method.as_ref(),
            max_states,
        )? {
            OptInter::Empty => return Ok(None),
            OptInter::Some(s) => s,
        };
        let tool = match intersect_opt_sfa(self.tool.as_ref(), other.tool.as_ref(), max_states)? {
            OptInter::Empty => return Ok(None),
            OptInter::Some(s) => s,
        };
        let resource =
            match intersect_opt_sfa(self.resource.as_ref(), other.resource.as_ref(), max_states)? {
                OptInter::Empty => return Ok(None),
                OptInter::Some(s) => s,
            };
        let prompt =
            match intersect_opt_sfa(self.prompt.as_ref(), other.prompt.as_ref(), max_states)? {
                OptInter::Empty => return Ok(None),
                OptInter::Some(s) => s,
            };
        // Tool and prompt both constrain `params.name`
        if let (Some(t), Some(p)) = (&tool, &prompt)
            && t.intersect(p, max_states)?.is_empty()
        {
            return Ok(None);
        }
        let Ok(arguments) = self.arguments.unify(&other.arguments, max_states)? else {
            return Ok(None);
        };
        let Ok(params) = self.params.unify(&other.params, max_states)? else {
            return Ok(None);
        };
        let mut avoid_arguments = self.avoid_arguments.clone();
        avoid_arguments.extend(other.avoid_arguments.iter().cloned());
        for av in &avoid_arguments {
            if arguments.is_subset_of(av, max_states)? {
                return Ok(None);
            }
        }
        let mut avoid_params = self.avoid_params.clone();
        avoid_params.extend(other.avoid_params.iter().cloned());
        for av in &avoid_params {
            if params.is_subset_of(av, max_states)? {
                return Ok(None);
            }
        }
        Ok(Some(Self {
            match_any: false,
            rpc_method,
            tool,
            resource,
            prompt,
            arguments,
            params,
            avoid_arguments,
            avoid_params,
        }))
    }
}

#[derive(Debug, Clone)]
pub struct AiDomain {
    pub protocols: AiProtocolSet,
    pub model: Option<Sfa>,
    pub prompt: Option<Sfa>,
    pub system: Option<Sfa>,
    pub tool_result: Option<Sfa>,
    pub has_tool_result: BoolSet,
    pub stream: BoolSet,
}

impl AiDomain {
    fn intersect(
        &self,
        other: &Self,
        max_states: usize,
    ) -> Result<Option<Self>, UncheckedReason> {
        let protocols = self.protocols.intersect(other.protocols);
        if protocols.is_empty() {
            return Ok(None);
        }
        let has_tool_result = self.has_tool_result.intersect(other.has_tool_result);
        if has_tool_result.is_empty() {
            return Ok(None);
        }
        let stream = self.stream.intersect(other.stream);
        if stream.is_empty() {
            return Ok(None);
        }
        let model = match intersect_opt_sfa(self.model.as_ref(), other.model.as_ref(), max_states)? {
            OptInter::Empty => return Ok(None),
            OptInter::Some(s) => s,
        };
        let prompt =
            match intersect_opt_sfa(self.prompt.as_ref(), other.prompt.as_ref(), max_states)? {
                OptInter::Empty => return Ok(None),
                OptInter::Some(s) => s,
            };
        let system =
            match intersect_opt_sfa(self.system.as_ref(), other.system.as_ref(), max_states)? {
                OptInter::Empty => return Ok(None),
                OptInter::Some(s) => s,
            };
        let tool_result = match intersect_opt_sfa(
            self.tool_result.as_ref(),
            other.tool_result.as_ref(),
            max_states,
        )? {
            OptInter::Empty => return Ok(None),
            OptInter::Some(s) => s,
        };
        // Coupling axiom: `tool_result.is_some()` implies `has_tool_result == true`
        let effective_has_tr = if tool_result.is_some() {
            has_tool_result.intersect(BoolSet::TRUE)
        } else {
            has_tool_result
        };
        if effective_has_tr.is_empty() {
            return Ok(None);
        }
        Ok(Some(Self {
            protocols,
            model,
            prompt,
            system,
            tool_result,
            has_tool_result: effective_has_tr,
            stream,
        }))
    }
}

#[derive(Debug, Clone)]
pub struct GraphQLDomain {
    pub match_any: bool,
    /// Allowed operation types: bit0=Query, bit1=Mutation, bit2=Subscription.
    pub op_types: u8,
    pub op_name: Option<Sfa>,
    pub variables: JsonTree,
    pub introspection: Option<IntrospectionMatcher>,
    pub avoid_variables: Vec<JsonTree>,
    pub avoid_introspection: Vec<IntrospectionMatcher>,
}

impl GraphQLDomain {
    fn intersect(
        &self,
        other: &Self,
        max_states: usize,
    ) -> Result<Option<Self>, UncheckedReason> {
        if self.match_any {
            return Ok(Some(other.clone()));
        }
        if other.match_any {
            return Ok(Some(self.clone()));
        }
        let op_types = self.op_types & other.op_types;
        if op_types == 0 {
            return Ok(None);
        }
        let op_name =
            match intersect_opt_sfa(self.op_name.as_ref(), other.op_name.as_ref(), max_states)? {
                OptInter::Empty => return Ok(None),
                OptInter::Some(s) => s,
            };
        let Ok(variables) = self.variables.unify(&other.variables, max_states)? else {
            return Ok(None);
        };
        let introspection = match (&self.introspection, &other.introspection) {
            (None, x) | (x, None) => x.clone(),
            (Some(IntrospectionMatcher::Any), Some(x))
            | (Some(x), Some(IntrospectionMatcher::Any)) => Some(x.clone()),
            (Some(a), Some(b)) if a == b => Some(a.clone()),
            _ => return Ok(None),
        };
        let mut avoid_variables = self.avoid_variables.clone();
        avoid_variables.extend(other.avoid_variables.iter().cloned());
        for av in &avoid_variables {
            if variables.is_subset_of(av, max_states)? {
                return Ok(None);
            }
        }
        let mut avoid_introspection = self.avoid_introspection.clone();
        avoid_introspection.extend(other.avoid_introspection.iter().cloned());
        if let Some(ref req_intro) = introspection
            && avoid_introspection
                .iter()
                .any(|av| *av == IntrospectionMatcher::Any || av == req_intro)
        {
            return Ok(None);
        }
        Ok(Some(Self {
            match_any: false,
            op_types,
            op_name,
            variables,
            introspection,
            avoid_variables,
            avoid_introspection,
        }))
    }
}

enum OptInter {
    Empty,
    Some(Option<Sfa>),
}

fn intersect_opt_sfa(
    a: Option<&Sfa>,
    b: Option<&Sfa>,
    max_states: usize,
) -> Result<OptInter, UncheckedReason> {
    match (a, b) {
        (None, None) => Ok(OptInter::Some(None)),
        (Some(x), None) | (None, Some(x)) => {
            if x.is_empty() {
                Ok(OptInter::Empty)
            } else {
                Ok(OptInter::Some(Some(x.clone())))
            }
        }
        (Some(x), Some(y)) => {
            let inter = x.intersect(y, max_states)?;
            if inter.is_empty() {
                Ok(OptInter::Empty)
            } else {
                Ok(OptInter::Some(Some(inter)))
            }
        }
    }
}

// ============================================================================
// RequestDomain: Exact Product Domain for a MockDefinition
// ============================================================================

/// Product abstract domain representing the exact set of HTTP requests matched
/// by a [`MockDefinition`] (or a boolean combination of mocks).
#[derive(Debug, Clone)]
pub struct RequestDomain {
    pub methods: MethodSet,
    /// `None` means any host (host-agnostic); `Some(sfa)` constrains normalized host.
    pub host: Option<Sfa>,
    /// Optional explicit scheme constraint from `HostMatcher::ExactOrigin`.
    pub schemes: Option<BTreeSet<String>>,
    /// Exact path language (without `?query` for exact patterns that embed query).
    pub path: Sfa,
    /// If `Some(q)`, all URL patterns require this single exact raw query string (e.g. `exact:/items?role=admin`).
    pub exact_embedded_query: Option<String>,
    /// Exact set of allowed raw query strings when all URL patterns share a path and embed queries
    /// (e.g. `["/a?x=1", "/a?x=2"]`). `None` means no exact embedded query restriction.
    pub exact_embedded_queries: Option<BTreeSet<String>>,
    /// Header constraints keyed by lowercase header name.
    pub headers: BTreeMap<String, OptionSfa>,
    /// Query parameter constraints keyed by parameter name.
    pub query: BTreeMap<String, OptionSfa>,
    /// Raw body byte-level constraint (`BodyMatcher::Contains` / `BodyMatcher::Regex`).
    pub body_bytes: Option<Sfa>,
    /// Structural JSON body constraint (`BodyMatcher::JsonPath` / `BodyMatcher::JsonEquals`).
    pub body_json: Option<JsonTree>,
    /// Negated JSON body constraints accumulated during domain subtraction (for witness synthesis).
    pub avoid_body_json: Vec<JsonTree>,
    /// MCP domain constraint.
    pub mcp: Option<McpDomain>,
    /// AI domain constraint.
    pub ai: Option<AiDomain>,
    /// GraphQL domain constraint.
    pub graphql: Option<GraphQLDomain>,
}

/// Outcome of lowering a [`MockDefinition`] into [`RequestDomain`].
pub enum LowerResult {
    /// Satisfiable (or potentially satisfiable) domain.
    Domain(Box<RequestDomain>),
    /// Mathematically proved unsatisfiable with reason.
    Unsat(String),
    /// Could not lower completely (e.g. unsupported regex feature or state limit).
    Unchecked(UncheckedReason),
}

impl RequestDomain {
    /// Lower a [`MockDefinition`] into an exact [`RequestDomain`], checking all
    /// 7 coupled cross-protocol UNSAT axioms during lowering.
    #[must_use]
    pub fn from_mock(mock: &MockDefinition, max_states: usize) -> LowerResult {
        match Self::try_from_mock(mock, max_states) {
            Ok(Ok(domain)) => LowerResult::Domain(Box::new(domain)),
            Ok(Err(reason)) => LowerResult::Unsat(reason),
            Err(unchecked) => LowerResult::Unchecked(unchecked),
        }
    }

    fn try_from_mock(
        mock: &MockDefinition,
        max_states: usize,
    ) -> Result<Result<Self, String>, UncheckedReason> {
        let req = &mock.request;
        let mut methods = MethodSet::from_methods(&req.methods);

        // --- Host & Scheme ---
        let host = match &req.host {
            Some(hm) => {
                let sfa = Sfa::from_host_matcher(hm, max_states)?;
                if sfa.is_empty() {
                    return Ok(Err("host matcher accepts no hostnames".to_string()));
                }
                Some(sfa)
            }
            None => None,
        };
        let schemes = req.host.as_ref().and_then(extract_required_schemes);

        // --- URL Patterns & Embedded Query ---
        let mut exact_embedded_query: Option<String> = None;
        let mut exact_embedded_queries: Option<BTreeSet<String>> = None;
        let path = if req.url_patterns.is_empty() {
            Sfa::all_utf8()
        } else {
            let mut union_path = Sfa::empty();
            let mut all_exact_with_query = true;
            let mut distinct_paths: BTreeSet<String> = BTreeSet::new();
            let mut embedded_queries: BTreeSet<String> = BTreeSet::new();
            let mut saw_any_embedded_q = false;

            for pat in &req.url_patterns {
                match pat {
                    UrlPattern::Exact(s) => {
                        if let Some((p, q)) = s.split_once('?') {
                            saw_any_embedded_q = true;
                            distinct_paths.insert(p.to_string());
                            embedded_queries.insert(q.to_string());
                            union_path = union_path.union(&Sfa::literal(p), max_states)?;
                        } else {
                            all_exact_with_query = false;
                            distinct_paths.insert(s.clone());
                            union_path = union_path.union(&Sfa::literal(s), max_states)?;
                        }
                    }
                    other => {
                        all_exact_with_query = false;
                        let sfa = Sfa::from_url_pattern(other, max_states)?;
                        union_path = union_path.union(&sfa, max_states)?;
                    }
                }
            }
            if saw_any_embedded_q {
                if all_exact_with_query && embedded_queries.len() == 1 {
                    let only = embedded_queries.iter().next().cloned();
                    exact_embedded_query = only;
                    exact_embedded_queries = Some(embedded_queries);
                } else if all_exact_with_query && distinct_paths.len() == 1 {
                    // Exact Cartesian product: single path × finite set of exact query strings
                    // (e.g. `["/a?x=1", "/a?x=2"]`). Never silently widen to `None`!
                    exact_embedded_queries = Some(embedded_queries);
                } else {
                    // Mixed distinct paths/patterns with embedded queries cannot be represented
                    // as a single product `path × query` without unsound over-approximation.
                    return Err(UncheckedReason::BudgetExhausted {
                        detail: "mock combines multiple URL patterns with heterogeneous embedded query strings".to_string(),
                    });
                }
            }
            if union_path.is_empty() {
                return Ok(Err("URL pattern accepts no paths".to_string()));
            }
            union_path
        };

        // --- Headers (Axiom 6: header conjunction contradictions) ---
        let mut headers: BTreeMap<String, OptionSfa> = BTreeMap::new();
        for hm in &req.header_matchers {
            let name = hm.name.as_str().to_ascii_lowercase();
            let opt = OptionSfa::from_header_pattern(&hm.pattern, max_states)?;
            if let Some(existing) = headers.get(&name) {
                let inter = existing.intersect(&opt, max_states)?;
                if inter.is_empty() {
                    return Ok(Err(format!(
                        "contradictory header constraints on `{name}`"
                    )));
                }
                headers.insert(name, inter);
            } else {
                if opt.is_empty() {
                    return Ok(Err(format!("unsatisfiable header pattern on `{name}`")));
                }
                headers.insert(name, opt);
            }
        }

        // --- Axiom 7: HostMatcher vs HeaderMatcher("host") / HrefRegex ---
        if let Some(ref host_matcher) = req.host {
            // Check HeaderMatcher("host")
            for hm in &req.header_matchers {
                if hm.name == http::header::HOST {
                    match &hm.pattern {
                        HeaderMatchPattern::Exact(raw_val) => {
                            if !host_matcher.matches(raw_val) {
                                return Ok(Err(format!(
                                    "host matcher contradicts `Host: {raw_val}` header constraint"
                                )));
                            }
                        }
                        HeaderMatchPattern::Regex(re) => {
                            if let Some(ref host_sfa) = host {
                                // Build the set of raw Host header spellings whose normalized form
                                // is accepted by `host_matcher`. For Exact host `h`, any raw spelling
                                // matches `(?i)^<h>\.?(?::(?:80|443))?$`.
                                let raw_host_sfa = raw_host_spellings_sfa(host_matcher, host_sfa, max_states)?;
                                let header_re_sfa = Sfa::from_regex(re.as_str(), max_states)?;
                                if raw_host_sfa.intersect(&header_re_sfa, max_states)?.is_empty() {
                                    return Ok(Err(format!(
                                        "host matcher contradicts `Host` header regex `{}`",
                                        re.as_str()
                                    )));
                                }
                            }
                        }
                        HeaderMatchPattern::Absent | HeaderMatchPattern::Present => {}
                    }
                }
            }

            // Check UrlPattern::HrefRegex when ALL url patterns are HrefRegex anchored to a scheme
            if !req.url_patterns.is_empty()
                && req
                    .url_patterns
                    .iter()
                    .all(|p| matches!(p, UrlPattern::HrefRegex(_)))
                && let Some(ref host_sfa) = host
            {
                let mut any_href_compatible = false;
                for pat in &req.url_patterns {
                    if let UrlPattern::HrefRegex(re) = pat {
                        let re_sfa = Sfa::from_regex(re.as_str(), max_states)?;
                        // Check bare path compatibility (starts with `/`)
                        let bare_path_sfa = Sfa::compile(
                            &RegAst::Concat(vec![
                                RegAst::literal("/"),
                                RegAst::any_utf8_star(),
                            ]),
                            max_states,
                        )?;
                        if !re_sfa.intersect(&bare_path_sfa, max_states)?.is_empty() {
                            any_href_compatible = true;
                            break;
                        }
                        // Check ws(s)://<host>/... compatibility
                        let href_ast = RegAst::Concat(vec![
                            RegAst::Alt(vec![
                                RegAst::literal("ws://"),
                                RegAst::literal("wss://"),
                                RegAst::literal("http://"),
                                RegAst::literal("https://"),
                            ]),
                            host_matcher_ast_for_href(host_matcher)?,
                            RegAst::Alt(vec![
                                RegAst::Epsilon,
                                RegAst::Concat(vec![
                                    RegAst::literal("/"),
                                    RegAst::any_utf8_star(),
                                ]),
                            ]),
                        ]);
                        let allowed_href = Sfa::compile(&href_ast, max_states)?;
                        if !re_sfa.intersect(&allowed_href, max_states)?.is_empty() {
                            any_href_compatible = true;
                            break;
                        }
                        let _ = host_sfa;
                    }
                }
                if !any_href_compatible {
                    return Ok(Err(
                        "host matcher contradicts `HrefRegex` URL pattern".to_string()
                    ));
                }
            }
        }

        // --- Query Matchers (Axiom 6: query conjunction + Axiom 4: embedded ?query clash) ---
        let mut query: BTreeMap<String, OptionSfa> = BTreeMap::new();
        for qm in &req.query_matchers {
            let opt = OptionSfa::from_query_pattern(&qm.pattern, max_states)?;
            if let Some(existing) = query.get(&qm.name) {
                let inter = existing.intersect(&opt, max_states)?;
                if inter.is_empty() {
                    return Ok(Err(format!(
                        "contradictory query parameter constraints on `{}`",
                        qm.name
                    )));
                }
                query.insert(qm.name.clone(), inter);
            } else {
                if opt.is_empty() {
                    return Ok(Err(format!(
                        "unsatisfiable query parameter pattern on `{}`",
                        qm.name
                    )));
                }
                query.insert(qm.name.clone(), opt);
            }
        }

        // Axiom 4: Exact URL embedded `?query` vs `query_matchers`
        if let Some(ref mut embedded_qs) = exact_embedded_queries {
            let original_first = embedded_qs.iter().next().cloned().unwrap_or_default();
            embedded_qs.retain(|eq| {
                let parsed_embedded = QueryMatcher::parse_query(Some(eq));
                req.query_matchers
                    .iter()
                    .all(|qm| qm.matches_parsed(&parsed_embedded))
            });
            if embedded_qs.is_empty() {
                return Ok(Err(format!(
                    "URL pattern embedded query `?{original_first}` contradicts query matchers"
                )));
            }
            exact_embedded_query = if embedded_qs.len() == 1 {
                embedded_qs.iter().next().cloned()
            } else {
                None
            };
        }

        // --- Body Matcher (Axiom 5: BodyMatcher::All / JSON Path-Tree / byte regex conflicts) ---
        let mut body_bytes: Option<Sfa> = None;
        let mut body_json: Option<JsonTree> = None;
        if let Some(ref bm) = req.body_matcher
            && let Err(reason) =
                lower_body_matcher(bm, &mut body_bytes, &mut body_json, max_states)?
        {
            return Ok(Err(reason));
        }
        // Cross-domain JSON + raw byte constraint check (never silently drop `body_bytes`!)
        if let (Some(jt), Some(bb)) = (&body_json, &body_bytes)
            && let Err(reason) = check_json_byte_compatibility(jt, bb, max_states)?
        {
            return Ok(Err(reason));
        }

        // --- MCP Matcher (Axiom 1: non-wildcard MCP requires POST; Axiom 5: tool vs prompt / arguments / params) ---
        let mcp = if let Some(ref mm) = req.mcp_matcher {
            if !mm.match_any {
                if !methods.contains(&Method::POST) {
                    return Ok(Err(
                        "MCP matcher requires HTTP POST, but mock excludes POST".to_string(),
                    ));
                }
                methods = methods.intersect(&MethodSet::from_methods(&[Method::POST]));
            }

            let rpc_method = if let Some(ref mp) = mm.method {
                let sfa = Sfa::from_mcp_pattern(mp, max_states)?;
                if sfa.is_empty() {
                    return Ok(Err("MCP method pattern is empty".to_string()));
                }
                Some(sfa)
            } else if mm.tool.is_some() {
                Some(Sfa::literal("tools/call"))
            } else if mm.resource.is_some() {
                Some(Sfa::literal("resources/read"))
            } else if mm.prompt.is_some() {
                Some(Sfa::literal("prompts/get"))
            } else {
                None
            };

            let tool = match &mm.tool {
                Some(p) => {
                    let s = Sfa::from_mcp_pattern(p, max_states)?;
                    if s.is_empty() {
                        return Ok(Err("MCP tool pattern is empty".to_string()));
                    }
                    Some(s)
                }
                None => None,
            };
            let resource = match &mm.resource {
                Some(p) => {
                    let s = Sfa::from_mcp_pattern(p, max_states)?;
                    if s.is_empty() {
                        return Ok(Err("MCP resource pattern is empty".to_string()));
                    }
                    Some(s)
                }
                None => None,
            };
            let prompt = match &mm.prompt {
                Some(p) => {
                    let s = Sfa::from_mcp_pattern(p, max_states)?;
                    if s.is_empty() {
                        return Ok(Err("MCP prompt pattern is empty".to_string()));
                    }
                    Some(s)
                }
                None => None,
            };

            // Both `tool` and `prompt` match `params.name`!
            if let (Some(t), Some(p)) = (&tool, &prompt)
                && t.intersect(p, max_states)?.is_empty()
            {
                return Ok(Err(
                    "MCP matcher sets both `tool` and `prompt` with disjoint name patterns (`params.name` cannot match both)".to_string(),
                ));
            }

            let mut arguments = JsonTree::Any;
            for (k, v) in &mm.arguments {
                let tree = JsonTree::from_path_constraint(k, v, true, max_states)?;
                match arguments.unify(&tree, max_states)? {
                    Ok(merged) => arguments = merged,
                    Err(conflict) => {
                        return Ok(Err(format!(
                            "MCP `arguments` conflict at `{}`: {}",
                            conflict.path, conflict.detail
                        )));
                    }
                }
            }

            let mut params = JsonTree::Any;
            for (k, v) in &mm.params {
                let tree = JsonTree::from_path_constraint(k, v, true, max_states)?;
                match params.unify(&tree, max_states)? {
                    Ok(merged) => params = merged,
                    Err(conflict) => {
                        return Ok(Err(format!(
                            "MCP `params` conflict at `{}`: {}",
                            conflict.path, conflict.detail
                        )));
                    }
                }
            }

            // Cross-check `params.arguments` vs `arguments`
            if !mm.arguments.is_empty() && !mm.params.is_empty() {
                let mut wrapped = BTreeMap::new();
                wrapped.insert("arguments".to_string(), arguments.clone());
                let wrapped_tree = JsonTree::Object(wrapped);
                if let Err(conflict) = params.unify(&wrapped_tree, max_states)? {
                    return Ok(Err(format!(
                        "MCP `params` contradicts `arguments` at `{}`: {}",
                        conflict.path, conflict.detail
                    )));
                }
            }

            Some(McpDomain {
                match_any: mm.match_any,
                rpc_method,
                tool,
                resource,
                prompt,
                arguments,
                params,
                avoid_arguments: Vec::new(),
                avoid_params: Vec::new(),
            })
        } else {
            None
        };

        // --- AI Matcher (Axiom 2: path-to-protocol forcing; Axiom 3: has_tool_result:false + tool_result) ---
        let ai = if let Some(ref am) = req.ai_matcher {
            // Axiom 3: `has_tool_result == Some(false)` ∧ `tool_result.is_some()`
            if am.has_tool_result == Some(false) && am.tool_result.is_some() {
                return Ok(Err(
                    "AI matcher requires `has_tool_result: false` together with a `tool_result` pattern".to_string(),
                ));
            }

            let protocols = match am.protocol {
                Some(p) => AiProtocolSet::single(p),
                None => AiProtocolSet::ALL,
            };

            // Axiom 2: path-to-protocol forcing (`ai/request.rs::infer_protocol` order!)
            if let Some(expected_proto) = am.protocol
                && let Some(forced) = path_forced_ai_protocol(&path, max_states)?
                && forced != expected_proto
            {
                return Ok(Err(format!(
                    "URL path forces AI protocol `{forced:?}`, contradicting `ai.protocol: {expected_proto:?}`"
                )));
            }

            let model = match &am.model {
                Some(p) => {
                    let s = Sfa::from_ai_string_pattern(p, max_states)?;
                    if s.is_empty() {
                        return Ok(Err("AI model pattern is empty".to_string()));
                    }
                    Some(s)
                }
                None => None,
            };
            let prompt = match &am.prompt {
                Some(p) => {
                    let s = Sfa::from_ai_text_pattern(p, max_states)?;
                    if s.is_empty() {
                        return Ok(Err("AI prompt pattern is empty".to_string()));
                    }
                    Some(s)
                }
                None => None,
            };
            let system = match &am.system {
                Some(p) => {
                    let s = Sfa::from_ai_text_pattern(p, max_states)?;
                    if s.is_empty() {
                        return Ok(Err("AI system pattern is empty".to_string()));
                    }
                    Some(s)
                }
                None => None,
            };
            let tool_result = match &am.tool_result {
                Some(p) => {
                    let s = Sfa::from_ai_string_pattern(p, max_states)?;
                    if s.is_empty() {
                        return Ok(Err("AI tool_result pattern is empty".to_string()));
                    }
                    Some(s)
                }
                None => None,
            };

            let has_tool_result = if tool_result.is_some() {
                BoolSet::TRUE
            } else {
                BoolSet::from_opt(am.has_tool_result)
            };

            Some(AiDomain {
                protocols,
                model,
                prompt,
                system,
                tool_result,
                has_tool_result,
                stream: BoolSet::from_opt(am.stream),
            })
        } else {
            None
        };

        // --- GraphQL Matcher ---
        let graphql = if let Some(ref gm) = req.graphql_matcher {
            let op_types = match gm.operation_type {
                None => 0b111,
                Some(GraphQLOperationType::Query) => 0b001,
                Some(GraphQLOperationType::Mutation) => 0b010,
                Some(GraphQLOperationType::Subscription) => 0b100,
            };
            let op_name = match (&gm.operation_name, &gm.operation_name_regex) {
                (Some(exact), Some(re)) => {
                    let s = Sfa::literal(exact)
                        .intersect(&Sfa::from_regex(re.as_str(), max_states)?, max_states)?;
                    if s.is_empty() {
                        return Ok(Err(format!(
                            "GraphQL operation name `{exact}` contradicts regex `{}`",
                            re.as_str()
                        )));
                    }
                    Some(s)
                }
                (Some(exact), None) => Some(Sfa::literal(exact)),
                (None, Some(re)) => {
                    let s = Sfa::from_regex(re.as_str(), max_states)?;
                    if s.is_empty() {
                        return Ok(Err("GraphQL operation name regex is empty".to_string()));
                    }
                    Some(s)
                }
                (None, None) => None,
            };
            let mut variables = JsonTree::Any;
            for (k, v) in &gm.variable_matchers {
                let tree = JsonTree::from_path_constraint(k, v, false, max_states)?;
                match variables.unify(&tree, max_states)? {
                    Ok(merged) => variables = merged,
                    Err(conflict) => {
                        return Ok(Err(format!(
                            "GraphQL variables conflict at `{}`: {}",
                            conflict.path, conflict.detail
                        )));
                    }
                }
            }
            Some(GraphQLDomain {
                match_any: gm.match_any,
                op_types,
                op_name,
                variables,
                introspection: gm.introspection_matcher.clone(),
                avoid_variables: Vec::new(),
                avoid_introspection: Vec::new(),
            })
        } else {
            None
        };

        Ok(Ok(Self {
            methods,
            host,
            schemes,
            path,
            exact_embedded_query,
            exact_embedded_queries,
            headers,
            query,
            body_bytes,
            body_json,
            avoid_body_json: Vec::new(),
            mcp,
            ai,
            graphql,
        }))
    }

    /// Exact intersection of two [`RequestDomain`]s ($A \cap B$).
    ///
    /// Returns `Ok(None)` when mathematically proved disjoint.
    pub fn intersect(
        &self,
        other: &Self,
        max_states: usize,
    ) -> Result<Option<Self>, UncheckedReason> {
        let methods = self.methods.intersect(&other.methods);
        if methods.is_empty() {
            return Ok(None);
        }

        let host = match intersect_opt_sfa(self.host.as_ref(), other.host.as_ref(), max_states)? {
            OptInter::Empty => return Ok(None),
            OptInter::Some(s) => s,
        };

        let schemes = match (&self.schemes, &other.schemes) {
            (None, x) | (x, None) => x.clone(),
            (Some(a), Some(b)) => {
                let inter: BTreeSet<String> = a.intersection(b).cloned().collect();
                if inter.is_empty() {
                    return Ok(None);
                }
                Some(inter)
            }
        };

        let path = self.path.intersect(&other.path, max_states)?;
        if path.is_empty() {
            return Ok(None);
        }

        let mut exact_embedded_queries = match (
            &self.exact_embedded_queries,
            &other.exact_embedded_queries,
        ) {
            (None, x) | (x, None) => x.clone(),
            (Some(a), Some(b)) => {
                let inter: BTreeSet<String> = a.intersection(b).cloned().collect();
                if inter.is_empty() {
                    return Ok(None);
                }
                Some(inter)
            }
        };

        // Headers
        let mut headers = self.headers.clone();
        for (k, v_other) in &other.headers {
            if let Some(v_self) = headers.get(k) {
                let inter = v_self.intersect(v_other, max_states)?;
                if inter.is_empty() {
                    return Ok(None);
                }
                headers.insert(k.clone(), inter);
            } else {
                headers.insert(k.clone(), v_other.clone());
            }
        }

        // Query params
        let mut query = self.query.clone();
        for (k, v_other) in &other.query {
            if let Some(v_self) = query.get(k) {
                let inter = v_self.intersect(v_other, max_states)?;
                if inter.is_empty() {
                    return Ok(None);
                }
                query.insert(k.clone(), inter);
            } else {
                query.insert(k.clone(), v_other.clone());
            }
        }
        // Check embedded query consistency against merged query constraints
        if let Some(ref mut eqs) = exact_embedded_queries {
            eqs.retain(|eq| {
                let parsed = QueryMatcher::parse_query(Some(eq));
                query.iter().all(|(k, opt)| match parsed.get(k) {
                    Some(v) => opt.present_lang.accepts(v),
                    None => opt.allows_absent,
                })
            });
            if eqs.is_empty() {
                return Ok(None);
            }
        }
        let exact_embedded_query = exact_embedded_queries
            .as_ref()
            .and_then(|eqs| (eqs.len() == 1).then(|| eqs.iter().next().cloned()).flatten());

        // Raw body bytes
        let body_bytes = match intersect_opt_sfa(
            self.body_bytes.as_ref(),
            other.body_bytes.as_ref(),
            max_states,
        )? {
            OptInter::Empty => return Ok(None),
            OptInter::Some(s) => s,
        };

        // JSON body
        let body_json = match (&self.body_json, &other.body_json) {
            (None, None) => None,
            (Some(a), None) | (None, Some(a)) => Some(a.clone()),
            (Some(a), Some(b)) => match a.unify(b, max_states)? {
                Ok(merged) => Some(merged),
                Err(_) => return Ok(None),
            },
        };

        // Cross-domain JSON + raw byte compatibility check
        if let (Some(jt), Some(bb)) = (&body_json, &body_bytes)
            && check_json_byte_compatibility(jt, bb, max_states)?.is_err()
        {
            return Ok(None);
        }

        // MCP
        let mcp = match (&self.mcp, &other.mcp) {
            (None, None) => None,
            (Some(a), None) | (None, Some(a)) => Some(a.clone()),
            (Some(a), Some(b)) => match a.intersect(b, max_states)? {
                Some(m) => Some(m),
                None => return Ok(None),
            },
        };

        // AI
        let ai = match (&self.ai, &other.ai) {
            (None, None) => None,
            (Some(a), None) | (None, Some(a)) => Some(a.clone()),
            (Some(a), Some(b)) => match a.intersect(b, max_states)? {
                Some(m) => Some(m),
                None => return Ok(None),
            },
        };

        // Check AI path-to-protocol consistency on intersected path
        if let Some(ref ai_dom) = ai
            && let Some(forced) = path_forced_ai_protocol(&path, max_states)?
            && !ai_dom.protocols.contains(forced)
        {
            return Ok(None);
        }

        // GraphQL
        let graphql = match (&self.graphql, &other.graphql) {
            (None, None) => None,
            (Some(a), None) | (None, Some(a)) => Some(a.clone()),
            (Some(a), Some(b)) => match a.intersect(b, max_states)? {
                Some(m) => Some(m),
                None => return Ok(None),
            },
        };

        let mut avoid_body_json = self.avoid_body_json.clone();
        avoid_body_json.extend(other.avoid_body_json.iter().cloned());
        if let Some(ref jt) = body_json {
            for av in &avoid_body_json {
                if jt.is_subset_of(av, max_states)? {
                    return Ok(None);
                }
            }
        }

        Ok(Some(Self {
            methods,
            host,
            schemes,
            path,
            exact_embedded_query,
            exact_embedded_queries,
            headers,
            query,
            body_bytes,
            body_json,
            avoid_body_json,
            mcp,
            ai,
            graphql,
        }))
    }

    /// Exact domain subtraction: decompose `self \ other` into a list of
    /// residual [`RequestDomain`]s covering all requests in `self` that do NOT
    /// match `other`.
    ///
    /// Returns an empty `Vec` if and only if `self ⊆ other`!
    pub fn subtract(
        &self,
        other: &Self,
        max_states: usize,
    ) -> Result<Vec<Self>, UncheckedReason> {
        // Fast path: if completely disjoint, `self \ other == self`.
        if self.intersect(other, max_states)?.is_none() {
            return Ok(vec![self.clone()]);
        }

        // If `other` matches a union of multiple distinct exact embedded queries
        // (e.g. `["/a?x=1", "/a?x=2"]`), decompose `self \ (A ∪ B) = (self \ A) \ B`.
        if let Some(ref other_qs) = other.exact_embedded_queries
            && other_qs.len() > 1
        {
            let mut work = vec![self.clone()];
            for oq in other_qs {
                let mut single_other = other.clone();
                single_other.exact_embedded_query = Some(oq.clone());
                single_other.exact_embedded_queries = Some(BTreeSet::from([oq.clone()]));
                let (next, _) = subtract_one_from_list(&work, &single_other, max_states)?;
                work = next;
                if work.is_empty() {
                    break;
                }
            }
            return Ok(work);
        }

        let mut residuals: Vec<Self> = Vec::new();
        // `narrowed` tracks the slice of `self` that STILL matches `other` on
        // every dimension already split, keeping residuals mutually disjoint!
        let mut narrowed = self.clone();

        // 1. Methods
        let m_diff = narrowed.methods.difference(&other.methods);
        if !m_diff.is_empty() {
            let mut r = narrowed.clone();
            r.methods = m_diff;
            residuals.push(r);
            narrowed.methods = narrowed.methods.intersect(&other.methods);
            if narrowed.methods.is_empty() {
                return Ok(residuals);
            }
        }

        // 2. Host
        if let Some(ref other_host) = other.host {
            let cur_host = narrowed.host.clone().unwrap_or_else(Sfa::all_utf8);
            let h_diff = cur_host.difference(other_host, max_states)?;
            if !h_diff.is_empty() {
                let mut r = narrowed.clone();
                r.host = Some(h_diff);
                residuals.push(r);
            }
            let h_inter = cur_host.intersect(other_host, max_states)?;
            if h_inter.is_empty() {
                return Ok(residuals);
            }
            narrowed.host = Some(h_inter);
        }

        // 3. Scheme
        if let Some(ref other_schemes) = other.schemes {
            match &narrowed.schemes {
                None => {
                    // Any scheme outside `other_schemes` survives
                    let mut all_std: BTreeSet<String> = ["http", "https", "ws", "wss"]
                        .into_iter()
                        .map(str::to_string)
                        .collect();
                    for s in other_schemes {
                        all_std.remove(s);
                    }
                    if !all_std.is_empty() {
                        let mut r = narrowed.clone();
                        r.schemes = Some(all_std);
                        residuals.push(r);
                    }
                    narrowed.schemes = Some(other_schemes.clone());
                }
                Some(cur_schemes) => {
                    let s_diff: BTreeSet<String> =
                        cur_schemes.difference(other_schemes).cloned().collect();
                    if !s_diff.is_empty() {
                        let mut r = narrowed.clone();
                        r.schemes = Some(s_diff);
                        residuals.push(r);
                    }
                    let s_inter: BTreeSet<String> =
                        cur_schemes.intersection(other_schemes).cloned().collect();
                    if s_inter.is_empty() {
                        return Ok(residuals);
                    }
                    narrowed.schemes = Some(s_inter);
                }
            }
        }

        // 4. Path
        let p_diff = narrowed.path.difference(&other.path, max_states)?;
        if !p_diff.is_empty() {
            let mut r = narrowed.clone();
            r.path = p_diff;
            residuals.push(r);
        }
        let p_inter = narrowed.path.intersect(&other.path, max_states)?;
        if p_inter.is_empty() {
            return Ok(residuals);
        }
        narrowed.path = p_inter;

        // 5. Embedded query string (sound per-key + extra-key subtraction)
        if let Some(ref other_qs) = other.exact_embedded_queries {
            match &narrowed.exact_embedded_queries {
                Some(cur_qs) => {
                    let q_diff: BTreeSet<String> = cur_qs.difference(other_qs).cloned().collect();
                    if !q_diff.is_empty() {
                        let mut r = narrowed.clone();
                        r.exact_embedded_query =
                            (q_diff.len() == 1).then(|| q_diff.iter().next().cloned()).flatten();
                        r.exact_embedded_queries = Some(q_diff);
                        residuals.push(r);
                    }
                    let q_inter: BTreeSet<String> =
                        cur_qs.intersection(other_qs).cloned().collect();
                    if q_inter.is_empty() {
                        return Ok(residuals);
                    }
                    narrowed.exact_embedded_query =
                        (q_inter.len() == 1).then(|| q_inter.iter().next().cloned()).flatten();
                    narrowed.exact_embedded_queries = Some(q_inter);
                }
                None => {
                    if let Some(oq) = other_qs.iter().next() {
                        // Parse into deterministic `BTreeMap` and split on EVERY key in `oq`:
                        // any request where ANY key in `oq` is absent OR has a value != `v` escapes `other`!
                        let parsed: BTreeMap<String, String> =
                            QueryMatcher::parse_query(Some(oq)).into_iter().collect();
                        for (k, v) in &parsed {
                            let cur_q = narrowed
                                .query
                                .get(k)
                                .cloned()
                                .unwrap_or_else(OptionSfa::any);
                            let exact_v = OptionSfa::exact(v);
                            let diff = cur_q.difference(&exact_v, max_states)?;
                            if !diff.is_empty() {
                                let mut r = narrowed.clone();
                                r.query.insert(k.clone(), diff);
                                residuals.push(r);
                            }
                            let inter = cur_q.intersect(&exact_v, max_states)?;
                            if inter.is_empty() {
                                return Ok(residuals);
                            }
                            narrowed.query.insert(k.clone(), inter);
                        }
                        // Even if all keys in `oq` match, `UrlPattern::Exact("/p?a=1")` rejects
                        // requests carrying an additional query key whereas `UrlPattern::Exact("/p")`
                        // with `query(a=1)` accepts them.
                        let mut extra_key = "_extra".to_string();
                        let mut suffix = 0usize;
                        while parsed.contains_key(&extra_key)
                            || narrowed.query.contains_key(&extra_key)
                        {
                            suffix += 1;
                            extra_key = format!("_extra_{suffix}");
                        }
                        let mut r_extra = narrowed.clone();
                        r_extra.query.insert(extra_key, OptionSfa::exact("1"));
                        residuals.push(r_extra);

                        narrowed.exact_embedded_query = Some(oq.clone());
                        narrowed.exact_embedded_queries = Some(BTreeSet::from([oq.clone()]));
                    }
                }
            }
        }

        // 6. Headers constrained by `other`
        for (h_name, other_opt) in &other.headers {
            let cur_opt = narrowed
                .headers
                .get(h_name)
                .cloned()
                .unwrap_or_else(OptionSfa::any);
            let diff = cur_opt.difference(other_opt, max_states)?;
            if !diff.is_empty() {
                let mut r = narrowed.clone();
                r.headers.insert(h_name.clone(), diff);
                residuals.push(r);
            }
            let inter = cur_opt.intersect(other_opt, max_states)?;
            if inter.is_empty() {
                return Ok(residuals);
            }
            narrowed.headers.insert(h_name.clone(), inter);
        }

        // 7. Query parameters constrained by `other`
        for (q_name, other_opt) in &other.query {
            let cur_opt = narrowed
                .query
                .get(q_name)
                .cloned()
                .unwrap_or_else(OptionSfa::any);
            let diff = cur_opt.difference(other_opt, max_states)?;
            if !diff.is_empty() {
                let mut r = narrowed.clone();
                r.query.insert(q_name.clone(), diff);
                residuals.push(r);
            }
            let inter = cur_opt.intersect(other_opt, max_states)?;
            if inter.is_empty() {
                return Ok(residuals);
            }
            narrowed.query.insert(q_name.clone(), inter);
        }

        // 8. Raw body bytes
        if let Some(ref other_bb) = other.body_bytes {
            let cur_bb = narrowed.body_bytes.clone().unwrap_or_else(Sfa::all_utf8);
            let diff = cur_bb.difference(other_bb, max_states)?;
            if !diff.is_empty() {
                let mut r = narrowed.clone();
                r.body_bytes = Some(diff);
                residuals.push(r);
            }
            let inter = cur_bb.intersect(other_bb, max_states)?;
            if inter.is_empty() {
                return Ok(residuals);
            }
            narrowed.body_bytes = Some(inter);
        }

        // 9. Structural JSON body
        if let Some(ref other_json) = other.body_json {
            let cur_json = narrowed.body_json.clone().unwrap_or(JsonTree::Any);
            if !cur_json.is_subset_of(other_json, max_states)? {
                let mut r = narrowed.clone();
                r.avoid_body_json.push(other_json.clone());
                residuals.push(r);
            }
            match cur_json.unify(other_json, max_states)? {
                Ok(merged) => narrowed.body_json = Some(merged),
                Err(_) => return Ok(residuals),
            }
        }

        // 10. AI domain subtraction (supports exact collective shadowing!)
        if let Some(ref other_ai) = other.ai {
            let mut cur_ai = narrowed.ai.clone().unwrap_or(AiDomain {
                protocols: AiProtocolSet::ALL,
                model: None,
                prompt: None,
                system: None,
                tool_result: None,
                has_tool_result: BoolSet::BOTH,
                stream: BoolSet::BOTH,
            });

            // Protocol split
            let proto_diff = cur_ai.protocols.difference(other_ai.protocols);
            if !proto_diff.is_empty() {
                // Only keep protocol diff if path doesn't exclude those protocols
                let forced = path_forced_ai_protocol(&narrowed.path, max_states)?;
                let valid_diff = match forced {
                    Some(fp) => proto_diff.intersect(AiProtocolSet::single(fp)),
                    None => proto_diff,
                };
                if !valid_diff.is_empty() {
                    let mut r = narrowed.clone();
                    let mut r_ai = cur_ai.clone();
                    r_ai.protocols = valid_diff;
                    r.ai = Some(r_ai);
                    residuals.push(r);
                }
            }
            cur_ai.protocols = cur_ai.protocols.intersect(other_ai.protocols);
            if cur_ai.protocols.is_empty() {
                return Ok(residuals);
            }

            // Stream boolean split (e.g. `stream: true` + `stream: false` covers `stream: Any`!)
            let stream_diff = cur_ai.stream.difference(other_ai.stream);
            if !stream_diff.is_empty() {
                let mut r = narrowed.clone();
                let mut r_ai = cur_ai.clone();
                r_ai.stream = stream_diff;
                r.ai = Some(r_ai);
                residuals.push(r);
            }
            cur_ai.stream = cur_ai.stream.intersect(other_ai.stream);
            if cur_ai.stream.is_empty() {
                return Ok(residuals);
            }

            // `has_tool_result` boolean split
            let htr_diff = cur_ai.has_tool_result.difference(other_ai.has_tool_result);
            if !htr_diff.is_empty() {
                let mut r = narrowed.clone();
                let mut r_ai = cur_ai.clone();
                r_ai.has_tool_result = htr_diff;
                if !r_ai.has_tool_result.allows_true() && r_ai.tool_result.is_some() {
                    // Impossible combination
                } else {
                    r.ai = Some(r_ai);
                    residuals.push(r);
                }
            }
            cur_ai.has_tool_result = cur_ai.has_tool_result.intersect(other_ai.has_tool_result);
            if cur_ai.has_tool_result.is_empty() {
                return Ok(residuals);
            }

            // Model SFA split
            if let Some(ref om) = other_ai.model {
                let cm = cur_ai.model.clone().unwrap_or_else(Sfa::all_utf8);
                let diff = cm.difference(om, max_states)?;
                if !diff.is_empty() {
                    let mut r = narrowed.clone();
                    let mut r_ai = cur_ai.clone();
                    r_ai.model = Some(diff);
                    r.ai = Some(r_ai);
                    residuals.push(r);
                }
                let inter = cm.intersect(om, max_states)?;
                if inter.is_empty() {
                    return Ok(residuals);
                }
                cur_ai.model = Some(inter);
            }

            // Prompt SFA split
            if let Some(ref op) = other_ai.prompt {
                let cp = cur_ai.prompt.clone().unwrap_or_else(Sfa::all_utf8);
                let diff = cp.difference(op, max_states)?;
                if !diff.is_empty() {
                    let mut r = narrowed.clone();
                    let mut r_ai = cur_ai.clone();
                    r_ai.prompt = Some(diff);
                    r.ai = Some(r_ai);
                    residuals.push(r);
                }
                let inter = cp.intersect(op, max_states)?;
                if inter.is_empty() {
                    return Ok(residuals);
                }
                cur_ai.prompt = Some(inter);
            }

            // System SFA split
            if let Some(ref os) = other_ai.system {
                let cs = cur_ai.system.clone().unwrap_or_else(Sfa::all_utf8);
                let diff = cs.difference(os, max_states)?;
                if !diff.is_empty() {
                    let mut r = narrowed.clone();
                    let mut r_ai = cur_ai.clone();
                    r_ai.system = Some(diff);
                    r.ai = Some(r_ai);
                    residuals.push(r);
                }
                let inter = cs.intersect(os, max_states)?;
                if inter.is_empty() {
                    return Ok(residuals);
                }
                cur_ai.system = Some(inter);
            }

            // Tool result SFA split
            if let Some(ref otr) = other_ai.tool_result {
                let ctr = cur_ai.tool_result.clone().unwrap_or_else(Sfa::all_utf8);
                let diff = ctr.difference(otr, max_states)?;
                if !diff.is_empty() {
                    let mut r = narrowed.clone();
                    let mut r_ai = cur_ai.clone();
                    r_ai.tool_result = Some(diff);
                    r.ai = Some(r_ai);
                    residuals.push(r);
                }
                let inter = ctr.intersect(otr, max_states)?;
                if inter.is_empty() {
                    return Ok(residuals);
                }
                cur_ai.tool_result = Some(inter);
            }

            narrowed.ai = Some(cur_ai);
        }

        // 11. MCP domain subtraction
        if let Some(ref other_mcp) = other.mcp
            && !other_mcp.match_any
        {
            let mut cur_mcp = narrowed.mcp.clone().unwrap_or(McpDomain {
                match_any: false,
                rpc_method: None,
                tool: None,
                resource: None,
                prompt: None,
                arguments: JsonTree::Any,
                params: JsonTree::Any,
                avoid_arguments: Vec::new(),
                avoid_params: Vec::new(),
            });

            // RPC method split
            if let Some(ref om) = other_mcp.rpc_method {
                let cm = cur_mcp.rpc_method.clone().unwrap_or_else(Sfa::all_utf8);
                let diff = cm.difference(om, max_states)?;
                if !diff.is_empty() {
                    let mut r = narrowed.clone();
                    let mut r_mcp = cur_mcp.clone();
                    r_mcp.match_any = false;
                    r_mcp.rpc_method = Some(diff);
                    r.mcp = Some(r_mcp);
                    residuals.push(r);
                }
                let inter = cm.intersect(om, max_states)?;
                if inter.is_empty() {
                    return Ok(residuals);
                }
                cur_mcp.rpc_method = Some(inter);
            }

            // Tool split
            if let Some(ref ot) = other_mcp.tool {
                let ct = cur_mcp.tool.clone().unwrap_or_else(Sfa::all_utf8);
                let diff = ct.difference(ot, max_states)?;
                if !diff.is_empty() {
                    let mut r = narrowed.clone();
                    let mut r_mcp = cur_mcp.clone();
                    r_mcp.match_any = false;
                    r_mcp.tool = Some(diff);
                    r.mcp = Some(r_mcp);
                    residuals.push(r);
                }
                let inter = ct.intersect(ot, max_states)?;
                if inter.is_empty() {
                    return Ok(residuals);
                }
                cur_mcp.tool = Some(inter);
            }

            // Resource URI split (catches globset MCP URI shadowing!)
            if let Some(ref or) = other_mcp.resource {
                let cr = cur_mcp.resource.clone().unwrap_or_else(Sfa::all_utf8);
                let diff = cr.difference(or, max_states)?;
                if !diff.is_empty() {
                    let mut r = narrowed.clone();
                    let mut r_mcp = cur_mcp.clone();
                    r_mcp.match_any = false;
                    r_mcp.resource = Some(diff);
                    r.mcp = Some(r_mcp);
                    residuals.push(r);
                }
                let inter = cr.intersect(or, max_states)?;
                if inter.is_empty() {
                    return Ok(residuals);
                }
                cur_mcp.resource = Some(inter);
            }

            // Prompt split
            if let Some(ref op) = other_mcp.prompt {
                let cp = cur_mcp.prompt.clone().unwrap_or_else(Sfa::all_utf8);
                let diff = cp.difference(op, max_states)?;
                if !diff.is_empty() {
                    let mut r = narrowed.clone();
                    let mut r_mcp = cur_mcp.clone();
                    r_mcp.match_any = false;
                    r_mcp.prompt = Some(diff);
                    r.mcp = Some(r_mcp);
                    residuals.push(r);
                }
                let inter = cp.intersect(op, max_states)?;
                if inter.is_empty() {
                    return Ok(residuals);
                }
                cur_mcp.prompt = Some(inter);
            }

            // Arguments / params JSON tree subtraction with explicit avoidance & narrowing
            if !matches!(other_mcp.arguments, JsonTree::Any) {
                if !cur_mcp
                    .arguments
                    .is_subset_of(&other_mcp.arguments, max_states)?
                {
                    let mut r = narrowed.clone();
                    let mut r_mcp = cur_mcp.clone();
                    r_mcp.avoid_arguments.push(other_mcp.arguments.clone());
                    r.mcp = Some(r_mcp);
                    residuals.push(r);
                }
                match cur_mcp.arguments.unify(&other_mcp.arguments, max_states)? {
                    Ok(merged) => cur_mcp.arguments = merged,
                    Err(_) => return Ok(residuals),
                }
            }
            if !matches!(other_mcp.params, JsonTree::Any) {
                if !cur_mcp.params.is_subset_of(&other_mcp.params, max_states)? {
                    let mut r = narrowed.clone();
                    let mut r_mcp = cur_mcp.clone();
                    r_mcp.avoid_params.push(other_mcp.params.clone());
                    r.mcp = Some(r_mcp);
                    residuals.push(r);
                }
                match cur_mcp.params.unify(&other_mcp.params, max_states)? {
                    Ok(merged) => cur_mcp.params = merged,
                    Err(_) => return Ok(residuals),
                }
            }
            narrowed.mcp = Some(cur_mcp);
        }

        // 12. GraphQL domain subtraction
        if let Some(ref other_gql) = other.graphql
            && !other_gql.match_any
        {
            let mut cur_gql = narrowed.graphql.clone().unwrap_or(GraphQLDomain {
                match_any: false,
                op_types: 0b111,
                op_name: None,
                variables: JsonTree::Any,
                introspection: None,
                avoid_variables: Vec::new(),
                avoid_introspection: Vec::new(),
            });
            let ot_diff = cur_gql.op_types & !other_gql.op_types;
            if ot_diff != 0 {
                let mut r = narrowed.clone();
                let mut r_gql = cur_gql.clone();
                r_gql.match_any = false;
                r_gql.op_types = ot_diff;
                r.graphql = Some(r_gql);
                residuals.push(r);
            }
            cur_gql.op_types &= other_gql.op_types;
            if cur_gql.op_types == 0 {
                return Ok(residuals);
            }
            if let Some(ref on) = other_gql.op_name {
                let cn = cur_gql.op_name.clone().unwrap_or_else(Sfa::all_utf8);
                let diff = cn.difference(on, max_states)?;
                if !diff.is_empty() {
                    let mut r = narrowed.clone();
                    let mut r_gql = cur_gql.clone();
                    r_gql.match_any = false;
                    r_gql.op_name = Some(diff);
                    r.graphql = Some(r_gql);
                    residuals.push(r);
                }
                let inter = cn.intersect(on, max_states)?;
                if inter.is_empty() {
                    return Ok(residuals);
                }
                cur_gql.op_name = Some(inter);
            }
            if !matches!(other_gql.variables, JsonTree::Any) {
                if !cur_gql
                    .variables
                    .is_subset_of(&other_gql.variables, max_states)?
                {
                    let mut r = narrowed.clone();
                    let mut r_gql = cur_gql.clone();
                    r_gql.avoid_variables.push(other_gql.variables.clone());
                    r.graphql = Some(r_gql);
                    residuals.push(r);
                }
                match cur_gql.variables.unify(&other_gql.variables, max_states)? {
                    Ok(merged) => cur_gql.variables = merged,
                    Err(_) => return Ok(residuals),
                }
            }
            if let Some(ref other_intro) = other_gql.introspection {
                let covered = match &cur_gql.introspection {
                    Some(cur_i) => cur_i == other_intro || *other_intro == IntrospectionMatcher::Any,
                    None => false,
                };
                if !covered {
                    let mut r = narrowed.clone();
                    let mut r_gql = cur_gql.clone();
                    r_gql.avoid_introspection.push(other_intro.clone());
                    r.graphql = Some(r_gql);
                    residuals.push(r);
                }
                match (&cur_gql.introspection, other_intro) {
                    (None | Some(IntrospectionMatcher::Any), x) => {
                        cur_gql.introspection = Some(x.clone());
                    }
                    (Some(_), IntrospectionMatcher::Any) => {}
                    (Some(a), b) if a == b => {}
                    _ => return Ok(residuals),
                }
            }
            narrowed.graphql = Some(cur_gql);
        }

        // Everything left in `narrowed` is fully covered by `other`!
        let _ = narrowed;
        Ok(residuals)
    }

    /// Synthesize a minimal concrete HTTP request satisfying this [`RequestDomain`].
    #[must_use]
    pub fn synthesize_witness(&self) -> Option<ConcreteRequest> {
        let prefer_post = self.mcp.is_some()
            || self.ai.is_some()
            || self.graphql.is_some()
            || self.body_json.is_some()
            || self.body_bytes.is_some();
        let method = self.methods.witness(prefer_post)?;

        // Host
        let host = match &self.host {
            Some(sfa) => {
                let mut avoid = ByteSet::range(0x00, 0x20);
                avoid.insert(b'/');
                avoid.insert(b'?');
                avoid.insert(b'#');
                Some(sfa.shortest_witness_avoiding(avoid)?)
            }
            None => None,
        };

        // Path
        let mut path_avoid = ByteSet::range(0x00, 0x20);
        path_avoid.insert(b'?');
        path_avoid.insert(b'#');
        path_avoid.insert(0x7F);

        let mut path = if let Some(ref ai) = self.ai {
            // Try canonical provider path if accepted by `self.path`
            let preferred_path = match ai.protocols.first() {
                Some(AiProtocol::OpenaiResponses) => "/v1/responses",
                Some(AiProtocol::Anthropic) => "/v1/messages",
                Some(AiProtocol::Gemini) => "/v1beta/models/gemini-2.5-pro:generateContent",
                Some(AiProtocol::OpenaiChat) | None => "/v1/chat/completions",
            };
            if self.path.accepts(preferred_path) {
                preferred_path.to_string()
            } else {
                self.path.shortest_witness_avoiding(path_avoid)?
            }
        } else if self.path.accepts("/") && self.mcp.is_none() && self.graphql.is_none() {
            "/".to_string()
        } else if self.mcp.is_some() && self.path.accepts("/mcp") {
            "/mcp".to_string()
        } else if self.graphql.is_some() && self.path.accepts("/graphql") {
            "/graphql".to_string()
        } else {
            self.path.shortest_witness_avoiding(path_avoid)?
        };
        if path.is_empty() {
            path = "/".to_string();
        }

        // Query string
        let query_str = if let Some(ref eq) = self.exact_embedded_query {
            Some(eq.clone())
        } else if let Some(ref eqs) = self.exact_embedded_queries {
            eqs.iter().next().cloned()
        } else {
            let mut pairs = Vec::new();
            for (k, opt) in &self.query {
                match opt.witness()? {
                    None => {}
                    Some(v) => {
                        pairs.push(format!(
                            "{}={}",
                            urlencoding::encode(k),
                            urlencoding::encode(&v)
                        ));
                    }
                }
            }
            if pairs.is_empty() {
                None
            } else {
                Some(pairs.join("&"))
            }
        };

        let path_and_query = match query_str {
            Some(ref q) => format!("{path}?{q}"),
            None => path,
        };
        let url = if let Some(ref schemes) = self.schemes
            && let Some(scheme) = schemes.iter().next()
        {
            let authority = host.as_deref().unwrap_or("127.0.0.1");
            if path_and_query.starts_with('/') {
                format!("{scheme}://{authority}{path_and_query}")
            } else {
                format!("{scheme}://{authority}/{path_and_query}")
            }
        } else {
            path_and_query
        };

        // Headers
        let mut headers = Vec::new();
        for (name, opt) in &self.headers {
            match opt.witness()? {
                None => {}
                Some(val) => headers.push((name.clone(), val)),
            }
        }

        // Body
        let body = if let Some(ref mcp) = self.mcp {
            synthesize_mcp_body(mcp)
        } else if let Some(ref ai) = self.ai {
            synthesize_ai_body(ai)
        } else if let Some(ref gql) = self.graphql {
            synthesize_graphql_body(gql)
        } else if let Some(ref jt) = self.body_json {
            let val = if self.avoid_body_json.is_empty() {
                jt.synthesize()?
            } else {
                jt.synthesize_avoiding(&self.avoid_body_json)?
            };
            let serialized = val.to_string();
            if let Some(ref bb) = self.body_bytes
                && !bb.accepts(&serialized)
            {
                return None;
            }
            Some(serialized)
        } else if let Some(ref bb) = self.body_bytes {
            let mut avoid = ByteSet::range(0x00, 0x1F);
            avoid.insert(0x7F);
            Some(bb.shortest_witness_avoiding(avoid)?)
        } else if !self.avoid_body_json.is_empty() {
            let val = JsonTree::Any.synthesize_avoiding(&self.avoid_body_json)?;
            Some(val.to_string())
        } else {
            None
        };

        if body.is_some()
            && !headers
                .iter()
                .any(|(k, _)| k.eq_ignore_ascii_case("content-type"))
        {
            headers.push(("content-type".to_string(), "application/json".to_string()));
        }

        Some(ConcreteRequest {
            method: method.as_str().to_string(),
            url,
            host,
            headers,
            body,
        })
    }
}

fn synthesize_mcp_body(mcp: &McpDomain) -> Option<String> {
    let rpc_method = match &mcp.rpc_method {
        Some(sfa) => sfa.shortest_witness()?,
        None => "tools/call".to_string(),
    };
    let params_val = if mcp.avoid_params.is_empty() {
        mcp.params.synthesize()?
    } else {
        mcp.params.synthesize_avoiding(&mcp.avoid_params)?
    };
    let mut params_obj = match params_val {
        JsonValue::Object(map) => map,
        _ => JsonMap::new(),
    };
    if let Some(ref tool) = mcp.tool {
        let name = if let Some(ref prompt) = mcp.prompt {
            tool.intersect(prompt, 4096).ok()?.shortest_witness()?
        } else {
            tool.shortest_witness()?
        };
        params_obj.insert("name".to_string(), JsonValue::String(name));
    } else if let Some(ref prompt) = mcp.prompt {
        params_obj.insert("name".to_string(), JsonValue::String(prompt.shortest_witness()?));
    }
    if let Some(ref res) = mcp.resource {
        params_obj.insert("uri".to_string(), JsonValue::String(res.shortest_witness()?));
    }
    if !matches!(mcp.arguments, JsonTree::Any) || !mcp.avoid_arguments.is_empty() {
        let args_val = if mcp.avoid_arguments.is_empty() {
            mcp.arguments.synthesize()?
        } else {
            mcp.arguments.synthesize_avoiding(&mcp.avoid_arguments)?
        };
        params_obj.insert("arguments".to_string(), args_val);
    }

    let envelope = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": rpc_method,
        "params": JsonValue::Object(params_obj),
    });
    Some(envelope.to_string())
}

fn synthesize_ai_body(ai: &AiDomain) -> Option<String> {
    let proto = ai.protocols.first()?;
    let stream = ai.stream.witness()?;
    let has_tr = ai.has_tool_result.witness()?;
    let model = match &ai.model {
        Some(sfa) => sfa.shortest_witness()?,
        None => match proto {
            AiProtocol::Anthropic => "claude-sonnet-4-5-20250929".to_string(),
            AiProtocol::Gemini => "gemini-2.5-pro".to_string(),
            AiProtocol::OpenaiChat | AiProtocol::OpenaiResponses => "gpt-4o".to_string(),
        },
    };
    let prompt = match &ai.prompt {
        Some(sfa) => sfa.shortest_witness()?,
        None => "hello".to_string(),
    };
    let system = match &ai.system {
        Some(sfa) => Some(sfa.shortest_witness()?),
        None => None,
    };
    let tool_name = match &ai.tool_result {
        Some(sfa) => Some(sfa.shortest_witness()?),
        None => has_tr.then(|| "tool_a".to_string()),
    };

    let body = match proto {
        AiProtocol::OpenaiChat => {
            let mut msgs = Vec::new();
            if let Some(sys) = system {
                msgs.push(json!({"role": "system", "content": sys}));
            }
            msgs.push(json!({"role": "user", "content": prompt}));
            if has_tr {
                msgs.push(json!({
                    "role": "tool",
                    "name": tool_name.unwrap_or_else(|| "tool_a".to_string()),
                    "tool_call_id": "call_1",
                    "content": "ok"
                }));
            }
            json!({
                "model": model,
                "stream": stream,
                "messages": msgs,
            })
        }
        AiProtocol::Anthropic => {
            let mut msgs = vec![json!({"role": "user", "content": prompt})];
            if has_tr {
                msgs.push(json!({
                    "role": "user",
                    "content": [{
                        "type": "tool_result",
                        "tool_use_id": "toolu_1",
                        "name": tool_name.unwrap_or_else(|| "tool_a".to_string()),
                        "content": "ok"
                    }]
                }));
            }
            let mut obj = JsonMap::new();
            obj.insert("model".to_string(), json!(model));
            obj.insert("stream".to_string(), json!(stream));
            obj.insert("anthropic_version".to_string(), json!("2023-06-01"));
            if let Some(sys) = system {
                obj.insert("system".to_string(), json!(sys));
            }
            obj.insert("messages".to_string(), JsonValue::Array(msgs));
            JsonValue::Object(obj)
        }
        AiProtocol::OpenaiResponses => {
            let mut input = vec![json!({"role": "user", "content": prompt})];
            if has_tr {
                input.push(json!({
                    "type": "function_call_output",
                    "call_id": "fc_1",
                    "name": tool_name.unwrap_or_else(|| "tool_a".to_string()),
                    "output": "ok"
                }));
            }
            let mut obj = JsonMap::new();
            obj.insert("model".to_string(), json!(model));
            obj.insert("stream".to_string(), json!(stream));
            if let Some(sys) = system {
                obj.insert("instructions".to_string(), json!(sys));
            }
            obj.insert("input".to_string(), JsonValue::Array(input));
            JsonValue::Object(obj)
        }
        AiProtocol::Gemini => {
            let mut contents = vec![json!({"role": "user", "parts": [{"text": prompt}]})];
            if has_tr {
                contents.push(json!({
                    "role": "function",
                    "parts": [{
                        "functionResponse": {
                            "name": tool_name.unwrap_or_else(|| "tool_a".to_string()),
                            "response": {"ok": true}
                        }
                    }]
                }));
            }
            let mut obj = JsonMap::new();
            obj.insert("model".to_string(), json!(model));
            obj.insert("stream".to_string(), json!(stream));
            if let Some(sys) = system {
                obj.insert(
                    "systemInstruction".to_string(),
                    json!({"parts": [{"text": sys}]}),
                );
            }
            obj.insert("contents".to_string(), JsonValue::Array(contents));
            JsonValue::Object(obj)
        }
    };

    Some(body.to_string())
}

fn synthesize_graphql_body(gql: &GraphQLDomain) -> Option<String> {
    if let Some(ref intro) = gql.introspection {
        let query = match intro {
            IntrospectionMatcher::Any | IntrospectionMatcher::Schema => {
                "query IntrospectionQuery { __schema { queryType { name } } }"
            }
            IntrospectionMatcher::Type => {
                "query TypeQuery { __type(name: \"Query\") { name } }"
            }
            IntrospectionMatcher::TypeName => "query TypeNameQuery { __typename }",
        };
        return Some(json!({ "query": query }).to_string());
    }

    let op_keyword = if (gql.op_types & 0b001) != 0 {
        "query"
    } else if (gql.op_types & 0b010) != 0 {
        "mutation"
    } else {
        "subscription"
    };
    let op_name = match &gql.op_name {
        Some(sfa) => sfa.shortest_witness()?,
        None => "Op".to_string(),
    };
    let selection = if gql.avoid_introspection.is_empty() {
        "__typename"
    } else {
        "id"
    };
    let query = format!("{op_keyword} {op_name} {{ {selection} }}");
    let mut obj = JsonMap::new();
    obj.insert("query".to_string(), json!(query));
    obj.insert("operationName".to_string(), json!(op_name));
    if !matches!(gql.variables, JsonTree::Any) || !gql.avoid_variables.is_empty() {
        let vars_val = if gql.avoid_variables.is_empty() {
            gql.variables.synthesize()?
        } else {
            gql.variables.synthesize_avoiding(&gql.avoid_variables)?
        };
        obj.insert("variables".to_string(), vars_val);
    }
    Some(JsonValue::Object(obj).to_string())
}

// ============================================================================
// Helper Functions for Lowering & Axioms
// ============================================================================

fn extract_required_schemes(hm: &HostMatcher) -> Option<BTreeSet<String>> {
    match hm {
        HostMatcher::ExactOrigin {
            scheme: Some(s), ..
        } => {
            let mut set = BTreeSet::new();
            set.insert(s.as_str().to_ascii_lowercase());
            Some(set)
        }
        HostMatcher::AnyOf(list) => {
            let mut set = BTreeSet::new();
            for item in list {
                let sub = extract_required_schemes(item)?;
                set.extend(sub);
            }
            (!set.is_empty()).then_some(set)
        }
        _ => None,
    }
}

fn raw_host_spellings_sfa(
    hm: &HostMatcher,
    normalized_sfa: &Sfa,
    max_states: usize,
) -> Result<Sfa, UncheckedReason> {
    match hm {
        HostMatcher::Exact(h) => {
            let norm = normalize_host(h.as_str());
            let ast = RegAst::Concat(vec![
                RegAst::ci_ascii_literal(norm.as_ref()),
                RegAst::Alt(vec![RegAst::Epsilon, RegAst::literal(".")]),
                RegAst::Alt(vec![
                    RegAst::Epsilon,
                    RegAst::literal(":80"),
                    RegAst::literal(":443"),
                ]),
            ]);
            Sfa::compile(&ast, max_states)
        }
        HostMatcher::ExactOrigin { authority, .. } => {
            let norm = normalize_host_preserving_port(authority.as_str());
            let ast = RegAst::ci_ascii_literal(norm.as_ref());
            Sfa::compile(&ast, max_states)
        }
        HostMatcher::AnyOf(list) => {
            let mut u = Sfa::empty();
            for item in list {
                let sub = raw_host_spellings_sfa(item, normalized_sfa, max_states)?;
                u = u.union(&sub, max_states)?;
            }
            Ok(u)
        }
        HostMatcher::Wildcard { suffix } => {
            let ast = RegAst::Concat(vec![
                RegAst::any_utf8_plus(),
                RegAst::ci_ascii_literal(suffix.as_str()),
                RegAst::Alt(vec![RegAst::Epsilon, RegAst::literal(".")]),
                RegAst::Alt(vec![
                    RegAst::Epsilon,
                    RegAst::literal(":80"),
                    RegAst::literal(":443"),
                ]),
            ]);
            Sfa::compile(&ast, max_states)
        }
        HostMatcher::Regex(re) => {
            // `HostMatcher::Regex` matches against `normalize_host(raw)` (lowercase,
            // optional trailing FQDN dot and default `:80`/`:443` stripped). Build
            // the exact case-insensitive preimage so `Host: API.EXAMPLE.COM` is never
            // falsely proved UNSAT.
            let _ = normalized_sfa;
            let preimage = RegAst::from_regex(re.as_str())?.preimage_ascii_lowercase();
            let ast = RegAst::Concat(vec![
                preimage,
                RegAst::Alt(vec![RegAst::Epsilon, RegAst::literal(".")]),
                RegAst::Alt(vec![
                    RegAst::Epsilon,
                    RegAst::literal(":80"),
                    RegAst::literal(":443"),
                ]),
            ]);
            Sfa::compile(&ast, max_states)
        }
    }
}

fn host_matcher_ast_for_href(hm: &HostMatcher) -> Result<RegAst, UncheckedReason> {
    match hm {
        HostMatcher::Exact(h) => Ok(RegAst::ci_ascii_literal(normalize_host(h.as_str()).as_ref())),
        HostMatcher::ExactOrigin { authority, .. } => Ok(RegAst::ci_ascii_literal(
            normalize_host_preserving_port(authority.as_str()).as_ref(),
        )),
        HostMatcher::Wildcard { suffix } => Ok(RegAst::Concat(vec![
            RegAst::any_utf8_plus(),
            RegAst::ci_ascii_literal(suffix.as_str()),
        ])),
        HostMatcher::Regex(re) => RegAst::from_regex(re.as_str()),
        HostMatcher::AnyOf(list) => {
            let mut alts = Vec::with_capacity(list.len());
            for item in list {
                alts.push(host_matcher_ast_for_href(item)?);
            }
            Ok(RegAst::Alt(alts))
        }
    }
}

struct AiPathSfas {
    chat: Sfa,
    responses: Sfa,
    messages: Sfa,
    gemini: Sfa,
}

fn cached_ai_path_sfas() -> &'static AiPathSfas {
    static AI_PATH_SFAS: OnceLock<AiPathSfas> = OnceLock::new();
    AI_PATH_SFAS.get_or_init(|| {
        let compile_ci = |needle: &str| -> Sfa {
            let ast = RegAst::Concat(vec![
                RegAst::any_utf8_star(),
                RegAst::ci_ascii_literal(needle),
                RegAst::any_utf8_star(),
            ]);
            Sfa::compile(&ast, DEFAULT_MAX_DFA_STATES).unwrap_or_else(|_| Sfa::empty())
        };
        let chat = compile_ci("/chat/completions");
        let responses = compile_ci("/responses");
        let messages = compile_ci("/messages");
        let gem1 = compile_ci(":generatecontent");
        let gem2 = compile_ci(":streamgeneratecontent");
        let gemini = gem1
            .union(&gem2, DEFAULT_MAX_DFA_STATES)
            .unwrap_or_else(|_| Sfa::empty());
        AiPathSfas {
            chat,
            responses,
            messages,
            gemini,
        }
    })
}

/// Determine whether EVERY path in `path_sfa` forces a single [`AiProtocol`]
/// under `ferrimock::ai::request::infer_protocol`'s exact precedence:
/// 1. `/chat/completions` -> `OpenaiChat`
/// 2. `/responses` -> `OpenaiResponses`
/// 3. `/messages` -> `Anthropic`
/// 4. `:generatecontent` or `:streamgeneratecontent` -> `Gemini`
fn path_forced_ai_protocol(
    path_sfa: &Sfa,
    max_states: usize,
) -> Result<Option<AiProtocol>, UncheckedReason> {
    let sfas = cached_ai_path_sfas();

    if path_sfa.is_subset_of(&sfas.chat, max_states)? {
        return Ok(Some(AiProtocol::OpenaiChat));
    }

    if path_sfa.intersect(&sfas.chat, max_states)?.is_empty()
        && path_sfa.is_subset_of(&sfas.responses, max_states)?
    {
        return Ok(Some(AiProtocol::OpenaiResponses));
    }

    if path_sfa.intersect(&sfas.chat, max_states)?.is_empty()
        && path_sfa.intersect(&sfas.responses, max_states)?.is_empty()
        && path_sfa.is_subset_of(&sfas.messages, max_states)?
    {
        return Ok(Some(AiProtocol::Anthropic));
    }

    if path_sfa.intersect(&sfas.chat, max_states)?.is_empty()
        && path_sfa.intersect(&sfas.responses, max_states)?.is_empty()
        && path_sfa.intersect(&sfas.messages, max_states)?.is_empty()
        && path_sfa.is_subset_of(&sfas.gemini, max_states)?
    {
        return Ok(Some(AiProtocol::Gemini));
    }

    Ok(None)
}

fn check_json_byte_compatibility(
    body_json: &JsonTree,
    body_bytes: &Sfa,
    max_states: usize,
) -> Result<Result<(), String>, UncheckedReason> {
    if let JsonTree::Exact(val) = body_json {
        // Exact JSON token superset SFA for JSON primitives (`null`, `bool`, `number`),
        // accounting for arbitrary JSON whitespace and numeric spellings.
        let primitive_sfa = match val {
            JsonValue::Null => Some(Sfa::from_anchored_regex(
                r"[ \t\r\n]*null[ \t\r\n]*",
                max_states,
            )?),
            JsonValue::Bool(true) => Some(Sfa::from_anchored_regex(
                r"[ \t\r\n]*true[ \t\r\n]*",
                max_states,
            )?),
            JsonValue::Bool(false) => Some(Sfa::from_anchored_regex(
                r"[ \t\r\n]*false[ \t\r\n]*",
                max_states,
            )?),
            JsonValue::Number(_) => Some(Sfa::from_anchored_regex(
                r"[ \t\r\n]*-?[0-9]+(?:\.[0-9]+)?(?:[eE][+-]?[0-9]+)?[ \t\r\n]*",
                max_states,
            )?),
            JsonValue::String(_) | JsonValue::Array(_) | JsonValue::Object(_) => None,
        };
        if let Some(prim_sfa) = primitive_sfa
            && prim_sfa.intersect(body_bytes, max_states)?.is_empty()
        {
            return Ok(Err(format!(
                "JSON body `{val}` contradicts raw byte body constraint"
            )));
        }
        if body_bytes.accepts(&val.to_string()) {
            return Ok(Ok(()));
        }
    }
    Err(UncheckedReason::CrossDomainJsonByteRegex)
}

fn lower_body_matcher(
    bm: &BodyMatcher,
    body_bytes: &mut Option<Sfa>,
    body_json: &mut Option<JsonTree>,
    max_states: usize,
) -> Result<Result<(), String>, UncheckedReason> {
    match bm {
        BodyMatcher::Contains(substr) => {
            let ast = RegAst::Concat(vec![
                RegAst::any_utf8_star(),
                RegAst::literal(substr),
                RegAst::any_utf8_star(),
            ]);
            let sfa = Sfa::compile(&ast, max_states)?;
            if let Some(existing) = body_bytes {
                let inter = existing.intersect(&sfa, max_states)?;
                if inter.is_empty() {
                    return Ok(Err(format!(
                        "body `contains(\"{substr}\")` contradicts earlier body pattern"
                    )));
                }
                *existing = inter;
            } else {
                *body_bytes = Some(sfa);
            }
            Ok(Ok(()))
        }
        BodyMatcher::Regex(re) => {
            let sfa = Sfa::from_regex(re.as_str(), max_states)?;
            if sfa.is_empty() {
                return Ok(Err(format!("body regex `{}` matches no strings", re.as_str())));
            }
            if let Some(existing) = body_bytes {
                let inter = existing.intersect(&sfa, max_states)?;
                if inter.is_empty() {
                    return Ok(Err(format!(
                        "body regex `{}` contradicts earlier body pattern",
                        re.as_str()
                    )));
                }
                *existing = inter;
            } else {
                *body_bytes = Some(sfa);
            }
            Ok(Ok(()))
        }
        BodyMatcher::JsonPath { path, value } => {
            let tree = JsonTree::from_path_constraint(path, value, false, max_states)?;
            if let Some(existing) = body_json {
                match existing.unify(&tree, max_states)? {
                    Ok(merged) => *existing = merged,
                    Err(conflict) => {
                        return Ok(Err(format!(
                            "JSON body conflict at `{}`: {}",
                            conflict.path, conflict.detail
                        )));
                    }
                }
            } else {
                *body_json = Some(tree);
            }
            Ok(Ok(()))
        }
        BodyMatcher::JsonEquals(expected) => {
            let tree = JsonTree::Exact(expected.clone());
            if let Some(existing) = body_json {
                match existing.unify(&tree, max_states)? {
                    Ok(merged) => *existing = merged,
                    Err(conflict) => {
                        return Ok(Err(format!(
                            "JSON body conflict at `{}`: {}",
                            conflict.path, conflict.detail
                        )));
                    }
                }
            } else {
                *body_json = Some(tree);
            }
            Ok(Ok(()))
        }
        BodyMatcher::All(items) => {
            for item in items {
                if let Err(reason) = lower_body_matcher(item, body_bytes, body_json, max_states)? {
                    return Ok(Err(reason));
                }
            }
            Ok(Ok(()))
        }
    }
}

// ============================================================================
// Cedar-Style Witness Self-Verification (Zero False Counterexamples)
// ============================================================================

/// Build an isolated [`MockMatcher`] from `mocks` (disabling `once`/`times`
/// counters so the matcher can be queried repeatedly across witnesses without
/// mutation side effects).
#[must_use]
fn build_reusable_matcher(mocks: &[Arc<MockDefinition>]) -> MockMatcher {
    let reg = MockRegistry::isolated();
    for m in mocks {
        let mut cloned = (**m).clone();
        cloned.enabled = true;
        cloned.once = false;
        cloned.times = None;
        reg.add_mock(cloned);
    }
    MockMatcher::new(reg)
}

/// Execute `witness` against a pre-built [`MockMatcher`] and return `(id, priority)`
/// of the winning mock, passing explicit `host` and `scheme` when present.
#[must_use]
fn run_witness_against_matcher_full(
    matcher: &MockMatcher,
    witness: &ConcreteRequest,
) -> Option<(LeanString, u32)> {
    let method = witness.http_method()?;
    let (path, query) = witness.path_and_query();
    let headers: HeaderMap = witness.to_header_map();
    let body_bytes = witness.body.as_deref().map(str::as_bytes);

    let mut req = MockRequest::new(&method, path, query, &headers, body_bytes);
    if let Some(ref host) = witness.host {
        req = req.with_host(host.as_str());
    }
    if let Some(scheme) = witness.scheme() {
        req = req.with_scheme(scheme);
    }
    matcher
        .find_match_request(&req, &[])
        .map(|matched| (matched.mock.id.clone(), matched.mock.priority))
}

#[must_use]
fn run_witness_against_matcher(
    matcher: &MockMatcher,
    witness: &ConcreteRequest,
) -> Option<LeanString> {
    run_witness_against_matcher_full(matcher, witness).map(|(id, _)| id)
}

/// Execute `witness` against an isolated [`MockMatcher`] containing `mocks` and
/// return the ID of the winning mock (if any), with zero mutation of the
/// caller's registry.
#[must_use]
pub fn run_witness_against_mocks(
    mocks: &[Arc<MockDefinition>],
    witness: &ConcreteRequest,
) -> Option<LeanString> {
    let matcher = build_reusable_matcher(mocks);
    run_witness_against_matcher(&matcher, witness)
}

/// Check whether a single `mock` matches `witness` under `ferrimock`'s live runtime matcher.
#[must_use]
pub fn mock_matches_witness(mock: &Arc<MockDefinition>, witness: &ConcreteRequest) -> bool {
    run_witness_against_mocks(std::slice::from_ref(mock), witness).is_some()
}

// ============================================================================
// Pillar 1B Static Proof Runner over MockRegistry
// ============================================================================

/// Output of running Pillar 1B static routing proofs.
#[derive(Debug, Default)]
pub struct RoutingProofOutput {
    pub findings: Vec<CheckFinding>,
    pub proved_count: usize,
}

/// Permanently blocking predicate: unlimited match budget AND not a handler closure
/// (handlers can return fallthrough / `undefined` at runtime).
#[must_use]
fn is_permanent_blocker(mock: &MockDefinition) -> bool {
    mock.effective_times().is_none() && !mock.response.body.is_handler()
}

/// Run all Pillar 1B static routing proofs on `registry`:
/// 1. Unsatisfiable matchers (all 7 coupled cross-protocol UNSAT axioms).
/// 2. Exact single & collective shadowing (permanent vs conditional).
/// 3. Reachable equal-priority ambiguity with Cedar-style witness self-verification.
#[must_use]
pub fn verify_routing(registry: &MockRegistry, config: &CheckConfig) -> RoutingProofOutput {
    let mut output = RoutingProofOutput::default();
    let max_states = config.max_states;

    // Fetch enabled mocks in exact RoutingSnapshot precedence order.
    let all_enabled = registry.get_enabled_mocks();

    // Partition mocks by scope while preserving exact relative precedence order.
    let mut scope_order: Vec<Option<LeanString>> = Vec::new();
    let mut by_scope: FxHashMap<Option<LeanString>, Vec<Arc<MockDefinition>>> =
        FxHashMap::default();
    for mock in all_enabled {
        let key = mock.scope.clone();
        if !by_scope.contains_key(&key) {
            scope_order.push(key.clone());
        }
        by_scope.entry(key).or_default().push(mock);
    }

    for scope_key in scope_order {
        let Some(mocks) = by_scope.get(&scope_key) else {
            continue;
        };
        verify_scope(mocks, max_states, &mut output);
    }

    output
}

struct LoweredMock {
    mock: Arc<MockDefinition>,
    domain: Option<RequestDomain>,
    permanent: bool,
}

fn verify_scope(
    mocks: &[Arc<MockDefinition>],
    max_states: usize,
    output: &mut RoutingProofOutput,
) {
    // 1. Lower every mock and check all 7 UNSAT axioms.
    let mut lowered: Vec<LoweredMock> = Vec::with_capacity(mocks.len());

    for mock in mocks {
        match RequestDomain::from_mock(mock, max_states) {
            LowerResult::Domain(domain) => {
                output.proved_count += 1; // satisfiability obligation proved
                lowered.push(LoweredMock {
                    mock: Arc::clone(mock),
                    domain: Some(*domain),
                    permanent: is_permanent_blocker(mock),
                });
            }
            LowerResult::Unsat(reason) => {
                output.findings.push(CheckFinding {
                    code: "V001".to_string(),
                    rule: "unsatisfiable-matcher".to_string(),
                    category: CheckCategory::Routing,
                    severity: DiagnosticSeverity::Error,
                    verdict: FindingVerdict::Violated,
                    subject: mock.id.to_string(),
                    message: format!("mock `{}` can never match any request: {reason}", mock.id),
                    location: mock.source_file.clone(),
                    fix_hint: Some(
                        "Resolve the contradictory request predicates on this mock.".to_string(),
                    ),
                    counterexample: None,
                });
                lowered.push(LoweredMock {
                    mock: Arc::clone(mock),
                    domain: None,
                    permanent: false,
                });
            }
            LowerResult::Unchecked(reason) => {
                output.findings.push(CheckFinding {
                    code: "U003".to_string(),
                    rule: "unchecked-matcher".to_string(),
                    category: CheckCategory::Routing,
                    severity: DiagnosticSeverity::Info,
                    verdict: FindingVerdict::Unchecked,
                    subject: mock.id.to_string(),
                    message: format!("could not lower mock `{}` statically: {reason}", mock.id),
                    location: mock.source_file.clone(),
                    fix_hint: None,
                    counterexample: None,
                });
                lowered.push(LoweredMock {
                    mock: Arc::clone(mock),
                    domain: None,
                    permanent: is_permanent_blocker(mock),
                });
            }
        }
    }

    // Build scope-level matchers ONCE per scope (eliminating O(N^2) registry clones).
    let all_scope_mocks: Vec<Arc<MockDefinition>> =
        lowered.iter().map(|l| Arc::clone(&l.mock)).collect();
    let scope_matcher = build_reusable_matcher(&all_scope_mocks);
    let perm_scope_mocks: Vec<Arc<MockDefinition>> = lowered
        .iter()
        .filter(|l| l.permanent)
        .map(|l| Arc::clone(&l.mock))
        .collect();
    let perm_matcher = build_reusable_matcher(&perm_scope_mocks);
    let mut single_matchers: Vec<Option<MockMatcher>> = vec![None; lowered.len()];

    let check_single_mock = |cache: &mut Vec<Option<MockMatcher>>,
                             idx: usize,
                             mock: &Arc<MockDefinition>,
                             witness: &ConcreteRequest|
     -> bool {
        if let Some(slot) = cache.get_mut(idx) {
            let m = slot.get_or_insert_with(|| build_reusable_matcher(std::slice::from_ref(mock)));
            run_witness_against_matcher(m, witness).is_some()
        } else {
            mock_matches_witness(mock, witness)
        }
    };

    // 2. Exact & Collective Shadowing (Dead Mocks vs Conditionally Shadowed)
    for k in 0..lowered.len() {
        let Some(target) = lowered.get(k) else {
            continue;
        };
        let Some(ref target_dom) = target.domain else {
            continue;
        };

        // First subtract ONLY permanently blocking predecessors B(k).
        let perm_preds: Vec<&LoweredMock> = lowered
            .get(..k)
            .unwrap_or(&[])
            .iter()
            .filter(|p| p.permanent && p.domain.is_some())
            .collect();

        match subtract_predecessors(target_dom, &perm_preds, max_states) {
            Ok((remaining_perm, covering_perm_ids)) => {
                if remaining_perm.is_empty() && !covering_perm_ids.is_empty() {
                    // Candidate dead mock (single or collective shadowing):
                    // self-verify against the live `MockMatcher` before emitting `V002`!
                    let blockers_str = covering_perm_ids.join(", ");
                    let collective = covering_perm_ids.len() > 1;
                    let kind_label = if collective {
                        "collectively shadowed"
                    } else {
                        "shadowed"
                    };

                    if let Some(witness) = target_dom.synthesize_witness() {
                        let hits_target =
                            check_single_mock(&mut single_matchers, k, &target.mock, &witness);
                        let actual_winner = run_witness_against_matcher(&perm_matcher, &witness);
                        let winner_is_blocker = actual_winner.as_deref().is_some_and(|w| {
                            w != target.mock.id.as_str()
                                && perm_preds.iter().any(|p| p.mock.id.as_str() == w)
                        });
                        let verified = hits_target && winner_is_blocker;

                        if verified {
                            let actual_note = actual_winner
                                .map(|w| format!("matched higher-precedence mock `{w}` instead"));
                            let cx = Counterexample::single(
                                format!(
                                    "Request {} {} matches `{}` but is intercepted by [{}]",
                                    witness.method, witness.url, target.mock.id, blockers_str
                                ),
                                witness,
                                Some(format!("intended to reach mock `{}`", target.mock.id)),
                                actual_note,
                                true,
                            );
                            output.findings.push(CheckFinding {
                                code: "V002".to_string(),
                                rule: "shadowed-mock".to_string(),
                                category: CheckCategory::Routing,
                                severity: DiagnosticSeverity::Error,
                                verdict: FindingVerdict::Violated,
                                subject: target.mock.id.to_string(),
                                message: format!(
                                    "mock `{}` (priority {}) is {kind_label} and unreachable; every matching request is intercepted by [{}]",
                                    target.mock.id, target.mock.priority, blockers_str
                                ),
                                location: target.mock.source_file.clone(),
                                fix_hint: Some(format!(
                                    "Increase priority of `{}` above its blocker(s) or narrow [{}].",
                                    target.mock.id, blockers_str
                                )),
                                counterexample: Some(cx),
                            });
                        } else {
                            let reason = UncheckedReason::WitnessVerificationMismatch {
                                detail: format!(
                                    "synthesized witness `{} {}` for shadowing of `{}` by [{}] did not confirm under runtime MockMatcher",
                                    witness.method, witness.url, target.mock.id, blockers_str
                                ),
                            };
                            output.findings.push(CheckFinding {
                                code: "U002".to_string(),
                                rule: "witness-verification-mismatch".to_string(),
                                category: CheckCategory::Routing,
                                severity: DiagnosticSeverity::Info,
                                verdict: FindingVerdict::Unchecked,
                                subject: target.mock.id.to_string(),
                                message: reason.to_string(),
                                location: target.mock.source_file.clone(),
                                fix_hint: None,
                                counterexample: None,
                            });
                        }
                    } else {
                        let reason = UncheckedReason::WitnessVerificationMismatch {
                            detail: format!(
                                "could not synthesize a concrete witness to confirm shadowing of `{}` by [{}]",
                                target.mock.id, blockers_str
                            ),
                        };
                        output.findings.push(CheckFinding {
                            code: "U002".to_string(),
                            rule: "witness-verification-mismatch".to_string(),
                            category: CheckCategory::Routing,
                            severity: DiagnosticSeverity::Info,
                            verdict: FindingVerdict::Unchecked,
                            subject: target.mock.id.to_string(),
                            message: reason.to_string(),
                            location: target.mock.source_file.clone(),
                            fix_hint: None,
                            counterexample: None,
                        });
                    }
                    continue;
                }

                // Check if covered when ALSO including finite (`times`/`once`) or fallthrough handler predecessors.
                let non_perm_preds: Vec<&LoweredMock> = lowered
                    .get(..k)
                    .unwrap_or(&[])
                    .iter()
                    .filter(|p| !p.permanent && p.domain.is_some())
                    .collect();

                if !non_perm_preds.is_empty() {
                    let mut rem = remaining_perm;
                    let mut all_blockers = covering_perm_ids;
                    let mut hit_budget = false;
                    for pred in &non_perm_preds {
                        let Some(ref pdom) = pred.domain else {
                            continue;
                        };
                        if let Ok((next_rem, affected)) =
                            subtract_one_from_list(&rem, pdom, max_states)
                        {
                            if affected {
                                all_blockers.push(pred.mock.id.to_string());
                            }
                            rem = next_rem;
                            if rem.is_empty() {
                                break;
                            }
                        } else {
                            hit_budget = true;
                            break;
                        }
                    }

                    if !hit_budget && rem.is_empty() && !all_blockers.is_empty() {
                        output.proved_count += 1;
                        output.findings.push(CheckFinding {
                            code: "V003".to_string(),
                            rule: "conditionally-shadowed-mock".to_string(),
                            category: CheckCategory::Routing,
                            severity: DiagnosticSeverity::Info,
                            verdict: FindingVerdict::Proved,
                            subject: target.mock.id.to_string(),
                            message: format!(
                                "mock `{}` is conditionally shadowed by finite/fallthrough predecessor(s) [{}] and becomes reachable once they exhaust or fall through",
                                target.mock.id,
                                all_blockers.join(", ")
                            ),
                            location: target.mock.source_file.clone(),
                            fix_hint: None,
                            counterexample: None,
                        });
                        continue;
                    }
                }

                output.proved_count += 1; // reachability proved
            }
            Err(reason) => {
                output.findings.push(CheckFinding {
                    code: "U004".to_string(),
                    rule: "unchecked-shadowing".to_string(),
                    category: CheckCategory::Routing,
                    severity: DiagnosticSeverity::Info,
                    verdict: FindingVerdict::Unchecked,
                    subject: target.mock.id.to_string(),
                    message: format!(
                        "shadowing check for `{}` exceeded budget: {reason}",
                        target.mock.id
                    ),
                    location: target.mock.source_file.clone(),
                    fix_hint: None,
                    counterexample: None,
                });
            }
        }
    }

    // 3. Reachable Equal-Priority Ambiguity (with Cedar-style self-verification)
    for a in 0..lowered.len() {
        let Some(la) = lowered.get(a) else {
            continue;
        };
        if !la.permanent {
            continue;
        }
        let Some(ref dom_a) = la.domain else {
            continue;
        };

        for b in (a + 1)..lowered.len() {
            let Some(lb) = lowered.get(b) else {
                continue;
            };
            if !lb.permanent || la.mock.priority != lb.mock.priority {
                continue;
            }
            let Some(ref dom_b) = lb.domain else {
                continue;
            };

            let inter = match dom_a.intersect(dom_b, max_states) {
                Ok(Some(i)) => i,
                Ok(None) => {
                    output.proved_count += 1;
                    continue;
                }
                Err(reason) => {
                    output.findings.push(CheckFinding {
                        code: "U005".to_string(),
                        rule: "unchecked-ambiguity".to_string(),
                        category: CheckCategory::Routing,
                        severity: DiagnosticSeverity::Info,
                        verdict: FindingVerdict::Unchecked,
                        subject: format!("{} <> {}", la.mock.id, lb.mock.id),
                        message: format!("ambiguity check exceeded budget: {reason}"),
                        location: lb.mock.source_file.clone(),
                        fix_hint: None,
                        counterexample: None,
                    });
                    continue;
                }
            };

            // Subtract strictly higher-priority permanent blockers
            let higher_preds: Vec<&LoweredMock> = lowered
                .iter()
                .filter(|h| {
                    h.permanent && h.mock.priority > la.mock.priority && h.domain.is_some()
                })
                .collect();

            match subtract_predecessors(&inter, &higher_preds, max_states) {
                Ok((reachable_overlap, _)) => {
                    if reachable_overlap.is_empty() {
                        output.proved_count += 1;
                        continue;
                    }

                    // Try synthesizing and Cedar-verifying a concrete witness from the reachable overlap
                    let mut verified_witness: Option<ConcreteRequest> = None;
                    let mut unverified_candidate: Option<ConcreteRequest> = None;

                    for frag in &reachable_overlap {
                        if let Some(cand) = frag.synthesize_witness() {
                            let hits_a =
                                check_single_mock(&mut single_matchers, a, &la.mock, &cand);
                            let hits_b =
                                check_single_mock(&mut single_matchers, b, &lb.mock, &cand);
                            let blocked_by_higher =
                                run_witness_against_matcher_full(&perm_matcher, &cand)
                                    .is_some_and(|(_, prio)| prio > la.mock.priority);

                            if hits_a && hits_b && !blocked_by_higher {
                                verified_witness = Some(cand);
                                break;
                            }
                            if unverified_candidate.is_none() {
                                unverified_candidate = Some(cand);
                            }
                        }
                    }

                    if let Some(witness) = verified_witness {
                        let winner = run_witness_against_matcher(&scope_matcher, &witness)
                            .unwrap_or_else(|| la.mock.id.clone());
                        let cx = Counterexample::single(
                            format!(
                                "Request {} {} matches both `{}` and `{}` at equal priority {} (runtime selects `{}`)",
                                witness.method,
                                witness.url,
                                la.mock.id,
                                lb.mock.id,
                                la.mock.priority,
                                winner
                            ),
                            witness,
                            Some(format!(
                                "unambiguous match between `{}` and `{}`",
                                la.mock.id, lb.mock.id
                            )),
                            Some(format!("both match; `{winner}` wins by registration order")),
                            true,
                        );
                        output.findings.push(CheckFinding {
                            code: "V004".to_string(),
                            rule: "equal-priority-ambiguity".to_string(),
                            category: CheckCategory::Routing,
                            severity: DiagnosticSeverity::Warning,
                            verdict: FindingVerdict::Violated,
                            subject: format!("{} <> {}", la.mock.id, lb.mock.id),
                            message: format!(
                                "mocks `{}` and `{}` share equal priority {} and have a reachable overlapping request",
                                la.mock.id, lb.mock.id, la.mock.priority
                            ),
                            location: lb.mock.source_file.clone(),
                            fix_hint: Some(format!(
                                "Assign distinct priorities to `{}` and `{}` or make their matchers disjoint.",
                                la.mock.id, lb.mock.id
                            )),
                            counterexample: Some(cx),
                        });
                    } else if let Some(cand) = unverified_candidate {
                        let reason = UncheckedReason::WitnessVerificationMismatch {
                            detail: format!(
                                "synthesized witness `{} {}` for equal-priority overlap `{} <> {}` did not confirm under runtime MockMatcher",
                                cand.method, cand.url, la.mock.id, lb.mock.id
                            ),
                        };
                        output.findings.push(CheckFinding {
                            code: "U002".to_string(),
                            rule: "witness-verification-mismatch".to_string(),
                            category: CheckCategory::Routing,
                            severity: DiagnosticSeverity::Info,
                            verdict: FindingVerdict::Unchecked,
                            subject: format!("{} <> {}", la.mock.id, lb.mock.id),
                            message: reason.to_string(),
                            location: lb.mock.source_file.clone(),
                            fix_hint: None,
                            counterexample: None,
                        });
                    }
                }
                Err(reason) => {
                    output.findings.push(CheckFinding {
                        code: "U005".to_string(),
                        rule: "unchecked-ambiguity".to_string(),
                        category: CheckCategory::Routing,
                        severity: DiagnosticSeverity::Info,
                        verdict: FindingVerdict::Unchecked,
                        subject: format!("{} <> {}", la.mock.id, lb.mock.id),
                        message: format!("ambiguity check exceeded budget: {reason}"),
                        location: lb.mock.source_file.clone(),
                        fix_hint: None,
                        counterexample: None,
                    });
                }
            }
        }
    }
}

fn subtract_predecessors(
    target: &RequestDomain,
    preds: &[&LoweredMock],
    max_states: usize,
) -> Result<(Vec<RequestDomain>, Vec<String>), UncheckedReason> {
    let mut worklist = vec![target.clone()];
    let mut covering_ids = Vec::new();

    for pred in preds {
        let Some(ref pdom) = pred.domain else {
            continue;
        };
        let (next, affected) = subtract_one_from_list(&worklist, pdom, max_states)?;
        if affected {
            covering_ids.push(pred.mock.id.to_string());
        }
        worklist = next;
        if worklist.is_empty() {
            break;
        }
    }

    Ok((worklist, covering_ids))
}

fn subtract_one_from_list(
    worklist: &[RequestDomain],
    subtrahend: &RequestDomain,
    max_states: usize,
) -> Result<(Vec<RequestDomain>, bool), UncheckedReason> {
    let mut next = Vec::with_capacity(worklist.len());
    let mut affected = false;

    for frag in worklist {
        if frag.intersect(subtrahend, max_states)?.is_none() {
            next.push(frag.clone());
            continue;
        }
        affected = true;
        let residuals = frag.subtract(subtrahend, max_states)?;
        next.extend(residuals);
        if next.len() > MAX_SUBTRACT_FRAGMENTS {
            return Err(UncheckedReason::BudgetExhausted {
                detail: format!("domain subtraction exceeded {MAX_SUBTRACT_FRAGMENTS} fragments"),
            });
        }
    }

    Ok((next, affected))
}
