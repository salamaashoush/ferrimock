//! Product-domain request lattice, JSON Path-Tree solver, and exact static routing proofs.
//!
//! Every mock is lowered to a [`RequestDomain`], a superset of the requests it
//! matches (`approximate` says when it is a strict one). Three claims follow:
//!
//! - **reachable** is existential, so it is proved by running a request through
//!   the real [`MockMatcher`], never by the model alone;
//! - **dead** is universal, so it needs every fragment of the target's domain to
//!   be covered by blockers whose domains are exact, with each emptiness
//!   decision backed by a re-validated certificate;
//! - anything else is reported as unchecked.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, OnceLock};

use ferrimock::config::ai::AiProtocol;
use ferrimock::engine::{MockMatch, MockMatcher, MockRegistry};
use ferrimock::types::{
    BodyMatcher, GraphQLOperationType, HeaderMatchPattern, HostMatcher, IntrospectionMatcher,
    MockDefinition, MockRequest, QueryMatcher, RequestMatcher, UrlPattern, normalize_host,
    normalize_host_preserving_port,
};
use ferrimock::uploads::FormMatcher;
use http::{HeaderMap, Method};
use lean_string::LeanString;
use serde_json::{Map as JsonMap, Value as JsonValue, json};

use crate::evidence::Proof;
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
            // The matcher accepts the spelling itself as well as its matches.
            Self::StringLang(Box::new(
                Sfa::from_regex(re_str, max_states)?.union(&Sfa::literal(s), max_states)?,
            ))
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
                        detail: format!("type conflict: requires array but constrained to `{v}`"),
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
    pub fn is_subset_of(&self, other: &Self, max_states: usize) -> Result<bool, UncheckedReason> {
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
            if let Some(found) =
                synthesize_object_avoiding_bt(self_map, all_avoids, cur_obj, per_key_avoids, budget)
            {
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
                excluded_custom: self.excluded_custom.union(&other.custom).cloned().collect(),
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
    fn intersect(&self, other: &Self, max_states: usize) -> Result<Option<Self>, UncheckedReason> {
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
    fn intersect(&self, other: &Self, max_states: usize) -> Result<Option<Self>, UncheckedReason> {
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
        let model = match intersect_opt_sfa(self.model.as_ref(), other.model.as_ref(), max_states)?
        {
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
        // A request can carry several tool results and one match suffices, so
        // disjoint patterns still share the requests that carry both.
        let tool_result = match (&self.tool_result, &other.tool_result) {
            (Some(a), Some(b)) => {
                let both = a.intersect(b, max_states)?;
                Some(if both.is_empty() { a.clone() } else { both })
            }
            (only, None) | (None, only) => only.clone(),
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
    /// Kinds of introspection the operation has to contain, all of them.
    pub introspection: Vec<IntrospectionMatcher>,
    pub avoid_variables: Vec<JsonTree>,
    pub avoid_introspection: Vec<IntrospectionMatcher>,
}

impl GraphQLDomain {
    fn intersect(&self, other: &Self, max_states: usize) -> Result<Option<Self>, UncheckedReason> {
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
        // One operation can select `__schema` and `__type` together, so two
        // different requirements add up instead of excluding each other.
        let mut introspection = self.introspection.clone();
        for wanted in &other.introspection {
            if !introspection.contains(wanted) {
                introspection.push(wanted.clone());
            }
        }
        let mut avoid_variables = self.avoid_variables.clone();
        avoid_variables.extend(other.avoid_variables.iter().cloned());
        for av in &avoid_variables {
            if variables.is_subset_of(av, max_states)? {
                return Ok(None);
            }
        }
        let mut avoid_introspection = self.avoid_introspection.clone();
        avoid_introspection.extend(other.avoid_introspection.iter().cloned());
        if introspection.iter().any(|wanted| {
            avoid_introspection
                .iter()
                .any(|avoided| *avoided == IntrospectionMatcher::Any || avoided == wanted)
        }) {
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
    /// Path language of the URL patterns as declared, embedded queries dropped.
    /// Describes the mock for coverage reports; the algebra works on `lines`.
    pub path: Sfa,
    /// Request lines (`path` or `path?query`) the URL patterns match.
    pub lines: Sfa,
    /// Why this domain is a strict superset of what the mock matches, if it is.
    /// Such a domain can never justify calling another mock dead.
    pub approximate: Option<String>,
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
    /// The form that a request has to have. It makes witnesses, and is no part
    /// of the algebra: a domain that has one is `approximate`.
    pub form: Option<FormMatcher>,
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
                }
            }
            if union_path.is_empty() {
                return Ok(Err("URL pattern accepts no paths".to_string()));
            }
            union_path
        };
        let (lines, mut approximate) = lower_request_lines(req, max_states)?;
        if lines.is_empty() {
            return Ok(Err(
                "URL pattern matches no request path: paths start with `/` and hold no `#` or whitespace"
                    .to_string(),
            ));
        }

        // --- Headers (Axiom 6: header conjunction contradictions) ---
        let mut headers: BTreeMap<String, OptionSfa> = BTreeMap::new();
        for hm in &req.header_matchers {
            let name = hm.name.as_str().to_ascii_lowercase();
            let opt = OptionSfa::from_header_pattern(&hm.pattern, max_states)?;
            if let Some(existing) = headers.get(&name) {
                let inter = existing.intersect(&opt, max_states)?;
                if inter.is_empty() {
                    return Ok(Err(format!("contradictory header constraints on `{name}`")));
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
                                let raw_host_sfa =
                                    raw_host_spellings_sfa(host_matcher, host_sfa, max_states)?;
                                let header_re_sfa = Sfa::from_regex(re.as_str(), max_states)?;
                                if raw_host_sfa
                                    .intersect(&header_re_sfa, max_states)?
                                    .is_empty()
                                {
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
                            &RegAst::Concat(vec![RegAst::literal("/"), RegAst::any_utf8_star()]),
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
                                RegAst::Concat(vec![RegAst::literal("/"), RegAst::any_utf8_star()]),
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
        let mut form: Option<FormMatcher> = None;
        if let Some(ref bm) = req.body_matcher
            && let Err(reason) =
                lower_body_matcher(bm, &mut body_bytes, &mut body_json, &mut form, max_states)?
        {
            return Ok(Err(reason));
        }
        if form.is_some() {
            approximate = Some("what a form holds is not compared".to_string());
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
                && let Some(forced) = path_forced_ai_protocol(&lines, max_states)?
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
                introspection: gm.introspection_matcher.iter().cloned().collect(),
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
            lines,
            approximate,
            exact_embedded_query,
            exact_embedded_queries,
            headers,
            query,
            body_bytes,
            body_json,
            form,
            avoid_body_json: Vec::new(),
            mcp,
            ai,
            graphql,
        }))
    }

    /// Exact intersection of two [`RequestDomain`]s ($A \cap B$).
    ///
    /// Returns `Ok(None)` when the two are disjoint.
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
        let lines = self.lines.intersect(&other.lines, max_states)?;
        if lines.is_empty() {
            return Ok(None);
        }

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
            && let Some(forced) = path_forced_ai_protocol(&lines, max_states)?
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

        let form = match (&self.form, &other.form) {
            (Some(one), Some(two)) => match one.and(two) {
                Some(both) => Some(both),
                None => return Ok(None),
            },
            (one, two) => one.clone().or_else(|| two.clone()),
        };

        let merged = Self {
            methods,
            host,
            schemes,
            path,
            lines,
            approximate: self
                .approximate
                .clone()
                .or_else(|| other.approximate.clone()),
            exact_embedded_query: None,
            exact_embedded_queries: None,
            headers,
            query,
            body_bytes,
            body_json,
            form,
            avoid_body_json,
            mcp,
            ai,
            graphql,
        };
        Ok((!merged.lines_contradict_query()).then_some(merged))
    }

    /// `true` when `lines` is finite and none of its queries satisfies the
    /// parameter constraints. `false` only means the contradiction was not found.
    fn lines_contradict_query(&self) -> bool {
        const MAX_LINES: usize = 32;
        if self.query.is_empty() {
            return false;
        }
        self.lines.finite_words(MAX_LINES).is_some_and(|lines| {
            !lines.iter().any(|line| {
                let query = line.split_once('?').map(|(_, query)| query);
                let parsed = QueryMatcher::parse_query(query);
                self.query
                    .iter()
                    .all(|(name, allowed)| match parsed.get(name) {
                        Some(value) => allowed.present_lang.accepts(value),
                        None => allowed.allows_absent,
                    })
            })
        })
    }

    /// Exact domain subtraction: decompose `self \ other` into a list of
    /// residual [`RequestDomain`]s covering all requests in `self` that do NOT
    /// match `other`.
    ///
    /// The fragments cover at least `self \ other`, so an empty `Vec` implies
    /// `self ⊆ other`. The converse does not hold: where a request can lack
    /// the thing `other` constrains, the uncovered part is kept whole.
    pub fn subtract(&self, other: &Self, max_states: usize) -> Result<Vec<Self>, UncheckedReason> {
        // Fast path: if completely disjoint, `self \ other == self`.
        if self.intersect(other, max_states)?.is_none() {
            return Ok(vec![self.clone()]);
        }

        if other.approximate.is_some() {
            return Ok(vec![self.clone()]);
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
            if narrowed.host.is_none() {
                residuals.push(narrowed.clone());
            }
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
                    // Covers an unknown scheme as well as the other known ones.
                    residuals.push(narrowed.clone());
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

        // 4. Request line
        let line_diff = narrowed.lines.difference(&other.lines, max_states)?;
        if !line_diff.is_empty() {
            let mut r = narrowed.clone();
            r.lines = line_diff;
            residuals.push(r);
        }
        narrowed.lines = narrowed.lines.intersect(&other.lines, max_states)?;
        if narrowed.lines.is_empty() {
            residuals.retain(|r| !r.lines_contradict_query());
            return Ok(residuals);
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
            if narrowed.body_bytes.is_none() {
                residuals.push(narrowed.clone());
            }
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
            if narrowed.body_json.is_none() {
                residuals.push(narrowed.clone());
            }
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
            if narrowed.ai.is_none() {
                residuals.push(narrowed.clone());
            }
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
                let forced = path_forced_ai_protocol(&narrowed.lines, max_states)?;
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
                if cur_ai.model.is_none() {
                    let mut r = narrowed.clone();
                    r.ai = Some(cur_ai.clone());
                    residuals.push(r);
                }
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
                if cur_ai.prompt.is_none() {
                    let mut r = narrowed.clone();
                    r.ai = Some(cur_ai.clone());
                    residuals.push(r);
                }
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
                if cur_ai.system.is_none() {
                    let mut r = narrowed.clone();
                    r.ai = Some(cur_ai.clone());
                    residuals.push(r);
                }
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
                if cur_ai.tool_result.is_none() {
                    let mut r = narrowed.clone();
                    r.ai = Some(cur_ai.clone());
                    residuals.push(r);
                }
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
            if narrowed.mcp.as_ref().is_none_or(|m| m.match_any) {
                residuals.push(narrowed.clone());
                narrowed.mcp = None;
            }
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
                if cur_mcp.rpc_method.is_none() {
                    let mut r = narrowed.clone();
                    r.mcp = Some(cur_mcp.clone());
                    residuals.push(r);
                }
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
            if let Some(ref other_tool) = other_mcp.tool {
                if cur_mcp.tool.is_none() {
                    let mut r = narrowed.clone();
                    r.mcp = Some(cur_mcp.clone());
                    residuals.push(r);
                }
                let ct = cur_mcp.tool.clone().unwrap_or_else(Sfa::all_utf8);
                let diff = ct.difference(other_tool, max_states)?;
                if !diff.is_empty() {
                    let mut r = narrowed.clone();
                    let mut r_mcp = cur_mcp.clone();
                    r_mcp.match_any = false;
                    r_mcp.tool = Some(diff);
                    r.mcp = Some(r_mcp);
                    residuals.push(r);
                }
                let inter = ct.intersect(other_tool, max_states)?;
                if inter.is_empty() {
                    return Ok(residuals);
                }
                cur_mcp.tool = Some(inter);
            }

            // Resource URI split (catches globset MCP URI shadowing!)
            if let Some(ref or) = other_mcp.resource {
                if cur_mcp.resource.is_none() {
                    let mut r = narrowed.clone();
                    r.mcp = Some(cur_mcp.clone());
                    residuals.push(r);
                }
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
                if cur_mcp.prompt.is_none() {
                    let mut r = narrowed.clone();
                    r.mcp = Some(cur_mcp.clone());
                    residuals.push(r);
                }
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
        if other.graphql.is_some() && narrowed.graphql.is_none() {
            residuals.push(narrowed.clone());
        }
        if let Some(ref other_gql) = other.graphql
            && !other_gql.match_any
        {
            if narrowed.graphql.as_ref().is_some_and(|g| g.match_any) {
                residuals.push(narrowed.clone());
                narrowed.graphql = None;
            }
            let mut cur_gql = narrowed.graphql.clone().unwrap_or(GraphQLDomain {
                match_any: false,
                op_types: 0b111,
                op_name: None,
                variables: JsonTree::Any,
                introspection: Vec::new(),
                avoid_variables: Vec::new(),
                avoid_introspection: Vec::new(),
            });
            let op_types_diff = cur_gql.op_types & !other_gql.op_types;
            if op_types_diff != 0 {
                let mut r = narrowed.clone();
                let mut r_gql = cur_gql.clone();
                r_gql.match_any = false;
                r_gql.op_types = op_types_diff;
                r.graphql = Some(r_gql);
                residuals.push(r);
            }
            cur_gql.op_types &= other_gql.op_types;
            if cur_gql.op_types == 0 {
                return Ok(residuals);
            }
            if let Some(ref on) = other_gql.op_name {
                if cur_gql.op_name.is_none() {
                    let mut r = narrowed.clone();
                    r.graphql = Some(cur_gql.clone());
                    residuals.push(r);
                }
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
            for other_intro in &other_gql.introspection {
                let covered = cur_gql.introspection.contains(other_intro)
                    || (*other_intro == IntrospectionMatcher::Any
                        && !cur_gql.introspection.is_empty());
                if !covered {
                    let mut r = narrowed.clone();
                    let mut r_gql = cur_gql.clone();
                    r_gql.avoid_introspection.push(other_intro.clone());
                    r.graphql = Some(r_gql);
                    residuals.push(r);
                }
                if !covered {
                    cur_gql.introspection.push(other_intro.clone());
                }
            }
            narrowed.graphql = Some(cur_gql);
        }

        residuals.retain(|r| !r.lines_contradict_query());
        Ok(residuals)
    }

    /// Synthesize a minimal concrete HTTP request satisfying this [`RequestDomain`].
    #[must_use]
    pub fn synthesize_witness(&self) -> Option<ConcreteRequest> {
        self.synthesize_witnesses(1).into_iter().next()
    }

    /// Up to `limit` candidate requests that differ in their request line.
    ///
    /// Candidates, not proofs: the constraints of a domain are solved one
    /// dimension at a time, so each has to be confirmed by the matcher.
    #[must_use]
    pub fn synthesize_witnesses(&self, limit: usize) -> Vec<ConcreteRequest> {
        self.candidate_lines(limit)
            .into_iter()
            .filter_map(|line| self.witness_for_line(line))
            .collect()
    }

    fn candidate_lines(&self, limit: usize) -> Vec<String> {
        let mut pairs = Vec::new();
        for (name, allowed) in &self.query {
            match allowed.witness() {
                Some(Some(value)) => pairs.push(format!(
                    "{}={}",
                    urlencoding::encode(name),
                    urlencoding::encode(&value)
                )),
                Some(None) => {}
                None => return Vec::new(),
            }
        }
        let query = pairs.join("&");
        let with_query = |path: &str| {
            if query.is_empty() {
                path.to_string()
            } else {
                format!("{path}?{query}")
            }
        };

        let mut lines: Vec<String> = Vec::new();
        let mut add = |line: String| {
            if lines.len() < limit && !lines.contains(&line) && self.lines.accepts(&line) {
                lines.push(line);
            }
        };
        let preferred: &[&str] = if let Some(ref ai) = self.ai {
            match ai.protocols.first() {
                Some(AiProtocol::OpenaiResponses) => &["/v1/responses"],
                Some(AiProtocol::Anthropic) => &["/v1/messages"],
                Some(AiProtocol::Gemini) => &["/v1beta/models/gemini-2.5-pro:generateContent"],
                Some(AiProtocol::OpenaiChat) | None => &["/v1/chat/completions"],
            }
        } else if self.mcp.is_some() {
            &["/mcp"]
        } else if self.graphql.is_some() {
            &["/graphql"]
        } else {
            &["/"]
        };
        for path in preferred {
            add(with_query(path));
        }

        let mut avoid = ByteSet::EMPTY;
        avoid.insert(b'?');
        let shaped = [
            RegAst::Epsilon,
            RegAst::Concat(vec![RegAst::literal("&"), RegAst::any_utf8_star()]),
        ];
        for (index, tail) in shaped.iter().enumerate() {
            let mut shape = vec![RegAst::literal("/"), RegAst::any_utf8_star()];
            if !query.is_empty() {
                shape.push(RegAst::literal("?"));
                shape.push(RegAst::literal(&query));
            } else if index > 0 {
                break;
            }
            shape.push(tail.clone());
            if let Ok(language) = Sfa::compile(&RegAst::Concat(shape), DEFAULT_MAX_DFA_STATES)
                && let Ok(language) = language.intersect(&self.lines, DEFAULT_MAX_DFA_STATES)
            {
                if let Some(line) = language.shortest_witness_avoiding(avoid) {
                    add(line);
                }
                for line in language.sample_words(limit) {
                    add(line);
                }
            }
        }
        for line in self.lines.sample_words(limit) {
            add(line);
        }
        lines
    }

    fn witness_for_line(&self, path_and_query: String) -> Option<ConcreteRequest> {
        let prefer_post = self.mcp.is_some()
            || self.ai.is_some()
            || self.graphql.is_some()
            || self.body_json.is_some()
            || self.body_bytes.is_some()
            || self.form.is_some();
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
        let mut kind = "application/json";
        let body = if let Some(ref form) = self.form {
            let matched = |regex: &regex::Regex| {
                let mut avoid = ByteSet::range(0x00, 0x1F);
                avoid.insert(b'"');
                Sfa::from_regex(regex.as_str(), DEFAULT_MAX_DFA_STATES)
                    .ok()?
                    .shortest_witness_avoiding(avoid)
            };
            let (form_kind, body) = form.example(matched)?;
            kind = form_kind;
            Some(body)
        } else if let Some(ref mcp) = self.mcp {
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
            && !self.headers.contains_key("content-type")
            && !headers
                .iter()
                .any(|(k, _)| k.eq_ignore_ascii_case("content-type"))
        {
            headers.push(("content-type".to_string(), kind.to_string()));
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
        params_obj.insert(
            "name".to_string(),
            JsonValue::String(prompt.shortest_witness()?),
        );
    }
    if let Some(ref res) = mcp.resource {
        params_obj.insert(
            "uri".to_string(),
            JsonValue::String(res.shortest_witness()?),
        );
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
    let op_keyword = if (gql.op_types & 0b001) != 0 {
        "query"
    } else if (gql.op_types & 0b010) != 0 {
        "mutation"
    } else {
        "subscription"
    };
    let op_name = match &gql.op_name {
        Some(sfa) => {
            // No text is a name but one that GraphQL takes for one.
            let names = Sfa::from_regex("^[_A-Za-z][_0-9A-Za-z]*$", DEFAULT_MAX_DFA_STATES).ok()?;
            let names = names.intersect(sfa, DEFAULT_MAX_DFA_STATES).ok()?;
            names.shortest_witness()?
        }
        None => "Op".to_string(),
    };
    let field = |kind: &IntrospectionMatcher| match kind {
        IntrospectionMatcher::Schema => "__schema { queryType { name } }",
        IntrospectionMatcher::Type => "__type(name: \"Query\") { name }",
        IntrospectionMatcher::Any | IntrospectionMatcher::TypeName => "__typename",
    };
    let mut fields: Vec<&str> = gql
        .introspection
        .iter()
        .filter(|kind| **kind != IntrospectionMatcher::Any)
        .map(field)
        .collect();
    if fields.is_empty() && !gql.introspection.is_empty() {
        let kind = [
            IntrospectionMatcher::Schema,
            IntrospectionMatcher::Type,
            IntrospectionMatcher::TypeName,
        ]
        .into_iter()
        .find(|kind| !gql.avoid_introspection.contains(kind))?;
        fields.push(field(&kind));
    }
    if fields.is_empty() {
        fields.push(if gql.avoid_introspection.is_empty() {
            "__typename"
        } else {
            "id"
        });
    }
    let selection = fields.join(" ");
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

/// Request lines `req` matches, and why that is a superset when it is one.
fn lower_request_lines(
    req: &RequestMatcher,
    max_states: usize,
) -> Result<(Sfa, Option<String>), UncheckedReason> {
    let mut approximate = match &req.host {
        Some(HostMatcher::AnyOf(list)) if list.len() > 1 => list
            .iter()
            .any(|host| extract_required_schemes(host).is_some())
            .then(|| "host alternatives pair hosts with schemes".to_string()),
        _ => None,
    };
    if req.url_patterns.is_empty() {
        return Ok((Sfa::valid_request_lines()?, approximate));
    }
    let mut lines = Sfa::empty();
    for pattern in &req.url_patterns {
        if matches!(pattern, UrlPattern::HrefRegex(_)) {
            // Also tested against `ws://host/path`, which no line language sees.
            approximate = Some("the URL pattern is matched against the full href".to_string());
            lines = Sfa::valid_request_lines()?;
            break;
        }
        let matched = Sfa::from_url_pattern(pattern, max_states)?
            .matching_request_lines(!pattern.matches_path_only(), max_states)?;
        lines = lines.union(&matched, max_states)?;
    }
    Ok((lines, approximate))
}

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
        HostMatcher::Exact(h) => Ok(RegAst::ci_ascii_literal(
            normalize_host(h.as_str()).as_ref(),
        )),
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
            // Only the path decides the protocol, so the needle comes before
            // any `?` of the request line.
            let ast = RegAst::Concat(vec![
                RegAst::Repeat {
                    inner: Box::new(RegAst::Diff(
                        Box::new(RegAst::any_utf8_char()),
                        Box::new(RegAst::literal("?")),
                    )),
                    min: 0,
                    max: None,
                },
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
    form: &mut Option<FormMatcher>,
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
                return Ok(Err(format!(
                    "body regex `{}` matches no strings",
                    re.as_str()
                )));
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
        BodyMatcher::Form(asked) => {
            let both = match form.as_ref() {
                Some(held) => held.and(asked),
                None => Some(asked.clone()),
            };
            let Some(both) = both else {
                return Ok(Err("a field of the form has to be two things".to_string()));
            };
            *form = Some(both);
            Ok(Ok(()))
        }
        BodyMatcher::All(items) => {
            for item in items {
                if let Err(reason) =
                    lower_body_matcher(item, body_bytes, body_json, form, max_states)?
                {
                    return Ok(Err(reason));
                }
            }
            Ok(Ok(()))
        }
    }
}

// ============================================================================
// Running requests on the real matcher
// ============================================================================

/// Build an isolated [`MockMatcher`] from `mocks` (disabling `once`/`times`
/// counters so the matcher can be queried repeatedly across witnesses without
/// mutation side effects).
#[must_use]
pub(crate) fn build_reusable_matcher(mocks: &[Arc<MockDefinition>]) -> MockMatcher {
    let reg = MockRegistry::isolated();
    for m in mocks {
        let mut cloned = (**m).clone();
        cloned.enabled = true;
        cloned.times = None;
        reg.add_mock(cloned);
    }
    MockMatcher::new(reg)
}

/// Execute `witness` against a pre-built [`MockMatcher`], passing explicit
/// `host` and `scheme` when present.
#[must_use]
pub(crate) fn run_on_matcher(
    matcher: &MockMatcher,
    witness: &ConcreteRequest,
) -> Option<MockMatch> {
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
    matcher.find_match_request(&req, &[])
}

#[must_use]
fn run_witness_against_matcher(
    matcher: &MockMatcher,
    witness: &ConcreteRequest,
) -> Option<LeanString> {
    run_on_matcher(matcher, witness).map(|matched| matched.mock.id.clone())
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
    pub proofs: Vec<Proof>,
}

/// Candidate requests tried per fragment before a claim is left undecided.
const WITNESSES_PER_FRAGMENT: usize = 8;
/// Requests a mock has to lose on the real matcher before it is called dead.
const REFUTATION_SAMPLES: usize = 64;

/// A mock that takes every request it matches: no use budget, and no handler
/// or folder that could fall through.
#[must_use]
fn is_permanent_blocker(mock: &MockDefinition) -> bool {
    mock.times.is_none() && !mock.response.body.may_decline()
}

/// Whether `blocker` is still there whenever `target` is. The matcher ignores
/// scopes, but a scope can be removed on its own.
fn outlives(blocker: &MockDefinition, target: &MockDefinition) -> bool {
    blocker.scope.is_none() || blocker.scope == target.scope
}

struct LoweredMock {
    mock: Arc<MockDefinition>,
    domain: Option<RequestDomain>,
    permanent: bool,
}

impl LoweredMock {
    fn blocks_permanently(&self, target: &MockDefinition) -> bool {
        self.permanent && outlives(&self.mock, target)
    }

    /// Why this mock cannot take part in a shadowing argument, if it cannot.
    fn opacity(&self) -> Option<&str> {
        match &self.domain {
            None => Some("its matcher could not be modelled"),
            Some(domain) => domain.approximate.as_deref(),
        }
    }
}

fn finding(
    code: &str,
    rule: &str,
    severity: DiagnosticSeverity,
    verdict: FindingVerdict,
    mock: &MockDefinition,
    message: String,
) -> CheckFinding {
    CheckFinding {
        code: code.to_string(),
        rule: rule.to_string(),
        category: CheckCategory::Routing,
        severity,
        verdict,
        subject: mock.id.to_string(),
        message,
        location: mock.source_file.clone(),
        fix_hint: None,
        counterexample: None,
    }
}

/// Decide reachability, shadowing and equal-priority ambiguity for every
/// enabled mock of `registry`.
#[must_use]
pub fn verify_routing(registry: &MockRegistry, config: &CheckConfig) -> RoutingProofOutput {
    let mut output = RoutingProofOutput::default();
    let mut lowered: Vec<LoweredMock> = Vec::new();
    for mock in registry.get_enabled_mocks() {
        let domain = match RequestDomain::from_mock(&mock, config.max_states) {
            LowerResult::Domain(domain) => Some(*domain),
            LowerResult::Unsat(reason) => {
                output.findings.push(CheckFinding {
                    fix_hint: Some(
                        "Resolve the contradictory request predicates on this mock.".to_string(),
                    ),
                    ..finding(
                        "V001",
                        "unsatisfiable-matcher",
                        DiagnosticSeverity::Error,
                        FindingVerdict::Violated,
                        &mock,
                        format!("mock `{}` can never match any request: {reason}", mock.id),
                    )
                });
                continue;
            }
            LowerResult::Unchecked(reason) => {
                output.findings.push(finding(
                    "U003",
                    "unchecked-matcher",
                    DiagnosticSeverity::Info,
                    FindingVerdict::Unchecked,
                    &mock,
                    format!("could not lower mock `{}` statically: {reason}", mock.id),
                ));
                None
            }
        };
        lowered.push(LoweredMock {
            permanent: is_permanent_blocker(&mock),
            mock,
            domain,
        });
    }

    let all: Vec<Arc<MockDefinition>> = lowered.iter().map(|l| Arc::clone(&l.mock)).collect();
    let everything = build_reusable_matcher(&all);
    for (index, target) in lowered.iter().enumerate() {
        if let Some(domain) = &target.domain {
            let earlier = lowered.get(..index).unwrap_or(&[]);
            check_reachability(target, domain, earlier, &everything, config, &mut output);
        }
    }
    for index in 0..lowered.len() {
        check_ambiguity(&lowered, index, &everything, config, &mut output);
    }
    output
}

fn check_reachability(
    target: &LoweredMock,
    domain: &RequestDomain,
    earlier: &[LoweredMock],
    everything: &MockMatcher,
    config: &CheckConfig,
    output: &mut RoutingProofOutput,
) {
    let mock = &target.mock;
    let id = mock.id.as_str();
    let wins = |matcher: &MockMatcher, request: &ConcreteRequest| {
        run_witness_against_matcher(matcher, request).as_deref() == Some(id)
    };
    let blockers: Vec<&LoweredMock> = earlier
        .iter()
        .filter(|p| p.blocks_permanently(mock))
        .collect();
    let (remaining, covering) = match subtract_predecessors(domain, &blockers, config.max_states) {
        Ok(result) => result,
        Err(reason) => {
            // Replay alone can still settle the existential half.
            let proof = domain
                .synthesize_witnesses(WITNESSES_PER_FRAGMENT)
                .iter()
                .find_map(|request| {
                    Proof::by_replay(CheckCategory::Routing, id, "reachable", request, |r| {
                        wins(everything, r)
                    })
                });
            match proof {
                Some(proof) => output.proofs.push(proof),
                None => output.findings.push(finding(
                    "U004",
                    "unchecked-shadowing",
                    DiagnosticSeverity::Info,
                    FindingVerdict::Unchecked,
                    mock,
                    format!("shadowing check for `{id}` exceeded budget: {reason}"),
                )),
            }
            return;
        }
    };

    if remaining.is_empty() {
        report_dead(target, domain, &blockers, &covering, output);
        return;
    }

    let candidates = || {
        remaining
            .iter()
            .chain(std::iter::once(domain))
            .flat_map(|fragment| fragment.synthesize_witnesses(WITNESSES_PER_FRAGMENT))
    };
    if let Some(proof) = candidates().find_map(|request| {
        Proof::by_replay(CheckCategory::Routing, id, "reachable", &request, |r| {
            wins(everything, r)
        })
    }) {
        output.proofs.push(proof);
        return;
    }

    let shares_requests =
        |other: &RequestDomain| !matches!(domain.intersect(other, config.max_states), Ok(None));
    let passing: Vec<&LoweredMock> = earlier
        .iter()
        .filter(|p| !p.blocks_permanently(mock))
        .filter(|p| p.domain.as_ref().is_none_or(shares_requests))
        .collect();
    if !passing.is_empty() {
        let mut lasting: Vec<Arc<MockDefinition>> =
            blockers.iter().map(|p| Arc::clone(&p.mock)).collect();
        lasting.push(Arc::clone(mock));
        let without_passing = build_reusable_matcher(&lasting);
        let names: Vec<&str> = passing.iter().map(|p| p.mock.id.as_str()).collect();
        let names = names.join(", ");
        if let Some(proof) = candidates().find_map(|request| {
            Proof::by_replay(
                CheckCategory::Routing,
                id,
                "reachable once passing predecessors step aside",
                &request,
                |r| wins(&without_passing, r),
            )
        }) {
            output.proofs.push(proof.assuming(format!(
                "[{names}] exhaust their budget, fall through, or leave with their scope"
            )));
            output.findings.push(finding(
                "V003",
                "conditionally-shadowed-mock",
                DiagnosticSeverity::Info,
                FindingVerdict::Proved,
                mock,
                format!(
                    "mock `{id}` is conditionally shadowed: no request tried reaches it until finite, fallthrough or scoped predecessor(s) [{names}] step aside"
                ),
            ));
            return;
        }
    }

    let opaque: Vec<String> = blockers
        .iter()
        .filter_map(|p| p.opacity().map(|why| format!("`{}` ({why})", p.mock.id)))
        .collect();
    let detail = if let Some(why) = &domain.approximate {
        format!("its own requests are only approximated: {why}")
    } else if opaque.is_empty() {
        "its constraints interact in a way the model does not solve".to_string()
    } else {
        format!("higher-precedence mocks are opaque: {}", opaque.join(", "))
    };
    output.findings.push(finding(
        "U004",
        "unchecked-shadowing",
        DiagnosticSeverity::Info,
        FindingVerdict::Unchecked,
        mock,
        format!(
            "no request was found that reaches `{id}`, and it could not be shown to be shadowed; {detail}"
        ),
    ));
}

/// Whether `serve:` derived this mock from a document, one operation or tool at
/// a time. Overriding those by hand is what their low priority is for.
pub(crate) fn is_served_part(mock: &MockDefinition) -> bool {
    mock.priority == ferrimock::config::serve::SERVED_PRIORITY && mock.id.contains('#')
}

fn report_dead(
    target: &LoweredMock,
    domain: &RequestDomain,
    blockers: &[&LoweredMock],
    covering: &[String],
    output: &mut RoutingProofOutput,
) {
    let mock = &target.mock;
    let names = covering.join(", ");
    let alone = build_reusable_matcher(std::slice::from_ref(mock));
    let mut rivals: Vec<Arc<MockDefinition>> =
        blockers.iter().map(|p| Arc::clone(&p.mock)).collect();
    rivals.push(Arc::clone(mock));
    let contest = build_reusable_matcher(&rivals);

    // The cover argument stands on the model. Losing real requests does not
    // prove it, but winning a single one refutes it.
    let mut lost: Option<(ConcreteRequest, LeanString)> = None;
    for request in domain.synthesize_witnesses(REFUTATION_SAMPLES) {
        if run_witness_against_matcher(&alone, &request).is_none() {
            continue;
        }
        match run_witness_against_matcher(&contest, &request) {
            Some(winner) if winner != mock.id => {
                lost.get_or_insert((request, winner));
            }
            _ => {
                output.findings.push(finding(
                    "U002",
                    "witness-verification-mismatch",
                    DiagnosticSeverity::Info,
                    FindingVerdict::Unchecked,
                    mock,
                    format!(
                        "the model says `{}` is shadowed by [{names}], but `{} {}` reaches it",
                        mock.id, request.method, request.url
                    ),
                ));
                return;
            }
        }
    }
    let Some((witness, winner)) = lost else {
        output.findings.push(finding(
            "U002",
            "witness-verification-mismatch",
            DiagnosticSeverity::Info,
            FindingVerdict::Unchecked,
            mock,
            format!(
                "could not synthesize a request to confirm shadowing of `{}` by [{names}]",
                mock.id
            ),
        ));
        return;
    };
    if is_served_part(mock) {
        output.findings.push(finding(
            "V003",
            "overridden-operation",
            DiagnosticSeverity::Info,
            FindingVerdict::Proved,
            mock,
            format!("`{}` never answers: it is overridden by [{names}]", mock.id),
        ));
        return;
    }
    let kind = if covering.len() > 1 {
        "collectively shadowed"
    } else {
        "shadowed"
    };
    let counterexample = Counterexample::single(
        format!(
            "Request {} {} matches `{}` but is intercepted by [{names}]",
            witness.method, witness.url, mock.id
        ),
        witness,
        Some(format!("intended to reach mock `{}`", mock.id)),
        Some(format!("matched higher-precedence mock `{winner}` instead")),
        true,
    );
    output.findings.push(CheckFinding {
        fix_hint: Some(format!(
            "Increase priority of `{}` above its blocker(s) or narrow [{names}].",
            mock.id
        )),
        counterexample: Some(counterexample),
        ..finding(
            "V002",
            "shadowed-mock",
            DiagnosticSeverity::Error,
            FindingVerdict::Violated,
            mock,
            format!(
                "mock `{}` (priority {}) is {kind} and unreachable; every matching request is intercepted by [{names}]",
                mock.id, mock.priority
            ),
        )
    });
}

/// How two equal-priority mocks relate.
enum Overlap {
    Disjoint,
    /// Both match some requests, all of which a higher priority takes.
    Covered,
    Reachable(Box<ConcreteRequest>),
    Undecided(String),
}

fn check_ambiguity(
    lowered: &[LoweredMock],
    index: usize,
    everything: &MockMatcher,
    config: &CheckConfig,
    output: &mut RoutingProofOutput,
) {
    let Some(first) = lowered.get(index) else {
        return;
    };
    if !first.permanent || first.domain.is_none() {
        return;
    }
    let rivals: Vec<&LoweredMock> = lowered
        .get(index + 1..)
        .unwrap_or(&[])
        .iter()
        .filter(|second| {
            second.permanent
                && second.domain.is_some()
                && second.mock.priority == first.mock.priority
        })
        .collect();
    let relations: Vec<Overlap> = rivals
        .iter()
        .map(|second| {
            classify_overlap(first, second, lowered, config.max_states)
                .unwrap_or_else(|reason| Overlap::Undecided(reason.to_string()))
        })
        .collect();
    if let Some(proof) = Proof::by_exhaustion(
        CheckCategory::Routing,
        first.mock.id.as_str(),
        "shares no reachable request with a later mock of equal priority",
        &relations,
        |relation| matches!(relation, Overlap::Disjoint | Overlap::Covered),
    ) {
        output.proofs.push(proof);
        return;
    }
    let mut undecided: Vec<String> = Vec::new();
    for (second, relation) in rivals.iter().zip(relations) {
        match relation {
            Overlap::Disjoint | Overlap::Covered => {}
            Overlap::Reachable(witness) => output
                .findings
                .push(ambiguity_finding(first, second, *witness, everything)),
            Overlap::Undecided(why) => undecided.push(format!("`{}` ({why})", second.mock.id)),
        }
    }
    if !undecided.is_empty() {
        output.findings.push(finding(
            "U005",
            "unchecked-ambiguity",
            DiagnosticSeverity::Info,
            FindingVerdict::Unchecked,
            &first.mock,
            format!(
                "could not decide whether `{}` overlaps equal-priority {}",
                first.mock.id,
                undecided.join(", ")
            ),
        ));
    }
}

fn classify_overlap(
    first: &LoweredMock,
    second: &LoweredMock,
    lowered: &[LoweredMock],
    max_states: usize,
) -> Result<Overlap, UncheckedReason> {
    let (Some(a), Some(b)) = (&first.domain, &second.domain) else {
        return Ok(Overlap::Undecided("not modelled".to_string()));
    };
    let Some(shared) = a.intersect(b, max_states)? else {
        return Ok(Overlap::Disjoint);
    };
    let higher: Vec<&LoweredMock> = lowered
        .iter()
        .filter(|h| {
            h.mock.priority > first.mock.priority
                && h.blocks_permanently(&first.mock)
                && h.blocks_permanently(&second.mock)
        })
        .collect();
    let (reachable, _) = subtract_predecessors(&shared, &higher, max_states)?;
    if reachable.is_empty() {
        return Ok(Overlap::Covered);
    }
    let rivals: Vec<Arc<MockDefinition>> = higher.iter().map(|h| Arc::clone(&h.mock)).collect();
    let blocked = build_reusable_matcher(&rivals);
    let matches_first = build_reusable_matcher(std::slice::from_ref(&first.mock));
    let matches_second = build_reusable_matcher(std::slice::from_ref(&second.mock));
    let witness = reachable
        .iter()
        .flat_map(|fragment| fragment.synthesize_witnesses(WITNESSES_PER_FRAGMENT))
        .find(|request| {
            run_witness_against_matcher(&matches_first, request).is_some()
                && run_witness_against_matcher(&matches_second, request).is_some()
                && run_witness_against_matcher(&blocked, request).is_none()
        });
    Ok(match witness {
        Some(request) => Overlap::Reachable(Box::new(request)),
        None => Overlap::Undecided("the model overlaps but no request confirmed it".to_string()),
    })
}

fn ambiguity_finding(
    first: &LoweredMock,
    second: &LoweredMock,
    witness: ConcreteRequest,
    everything: &MockMatcher,
) -> CheckFinding {
    let (a, b) = (&first.mock, &second.mock);
    let winner = run_witness_against_matcher(everything, &witness).unwrap_or_else(|| a.id.clone());
    let counterexample = Counterexample::single(
        format!(
            "Request {} {} matches both `{}` and `{}` at equal priority {} (runtime selects `{winner}`)",
            witness.method, witness.url, a.id, b.id, a.priority
        ),
        witness,
        Some(format!(
            "unambiguous match between `{}` and `{}`",
            a.id, b.id
        )),
        Some(format!("both match; `{winner}` wins by registration order")),
        true,
    );
    CheckFinding {
        subject: format!("{} <> {}", a.id, b.id),
        fix_hint: Some(format!(
            "Assign distinct priorities to `{}` and `{}` or make their matchers disjoint.",
            a.id, b.id
        )),
        counterexample: Some(counterexample),
        ..finding(
            "V004",
            "equal-priority-ambiguity",
            DiagnosticSeverity::Warning,
            FindingVerdict::Violated,
            b,
            format!(
                "mocks `{}` and `{}` share equal priority {} and have a reachable overlapping request",
                a.id, b.id, a.priority
            ),
        )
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
        next.extend(frag.subtract(subtrahend, max_states)?);
        if next.len() > MAX_SUBTRACT_FRAGMENTS {
            return Err(UncheckedReason::BudgetExhausted {
                detail: format!("domain subtraction exceeded {MAX_SUBTRACT_FRAGMENTS} fragments"),
            });
        }
    }

    Ok((next, affected))
}
