//! Guard and invariant predicates: a Tera boolean subset, evaluated the way the
//! runtime's Tera evaluates it, and a solver over that subset.
//!
//! The solver enumerates one representative per equivalence class of values, so
//! "nothing satisfies this" is a decision only when every class of every field
//! was enumerable. [`Solved::Unknown`] is everything else.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

use ferrimock::core::machine::Machines;
use ferrimock::types::RequestContext;
use regex::Regex;
use rustc_hash::FxHashMap;
use serde_json::{Map as JsonMap, Number, Value as JsonValue};

use crate::verdict::ConcreteRequest;

/// Dotted path into the request, such as `body_json.total` or `headers.x_role`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FieldPath(pub Vec<String>);

impl FieldPath {
    #[must_use]
    pub fn display_dotted(&self) -> String {
        let mut out = String::new();
        for (i, seg) in self.0.iter().enumerate() {
            if i > 0 && !seg.starts_with('[') {
                out.push('.');
            }
            out.push_str(seg);
        }
        out
    }

    #[must_use]
    pub fn is_state(&self) -> bool {
        matches!(self.0.as_slice(), [only] if only == "state")
    }

    fn root(&self) -> &str {
        self.0.first().map_or("", String::as_str)
    }
}

/// What a field path yields when Tera evaluates it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Operand {
    Json(JsonValue),
    /// The last segment is absent, which compares and tests as `undefined`.
    Undefined,
    /// Something before the last segment is absent, which aborts the whole
    /// expression.
    Unresolvable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CmpOp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

impl CmpOp {
    const fn is_ordering(self) -> bool {
        matches!(self, Self::Lt | Self::Le | Self::Gt | Self::Ge)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GuardAtom {
    Field(FieldPath),
    Lit(JsonValue),
}

/// Parsed boolean expression.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GuardExpr {
    BoolLit(bool),
    Compare {
        lhs: GuardAtom,
        op: CmpOp,
        rhs: GuardAtom,
    },
    In {
        lhs: GuardAtom,
        items: Vec<JsonValue>,
        negated: bool,
    },
    Defined {
        path: FieldPath,
        negated: bool,
    },
    Truthy(FieldPath),
    Not(Box<Self>),
    And(Box<Self>, Box<Self>),
    Or(Box<Self>, Box<Self>),
}

impl GuardExpr {
    /// Every comparison, membership, definedness and truthiness test.
    fn for_each_leaf<'a>(&'a self, visit: &mut dyn FnMut(&'a Self)) {
        match self {
            Self::Not(inner) => inner.for_each_leaf(visit),
            Self::And(a, b) | Self::Or(a, b) => {
                a.for_each_leaf(visit);
                b.for_each_leaf(visit);
            }
            _ => visit(self),
        }
    }

    #[must_use]
    pub fn fields(&self) -> BTreeSet<FieldPath> {
        let mut out = BTreeSet::new();
        self.for_each_leaf(&mut |leaf| match leaf {
            Self::Compare { lhs, rhs, .. } => {
                for atom in [lhs, rhs] {
                    if let GuardAtom::Field(path) = atom {
                        out.insert(path.clone());
                    }
                }
            }
            Self::In {
                lhs: GuardAtom::Field(path),
                ..
            }
            | Self::Defined { path, .. }
            | Self::Truthy(path) => {
                out.insert(path.clone());
            }
            _ => {}
        });
        out
    }

    /// Whether it reads anything but `state`.
    #[must_use]
    pub fn reads_request(&self) -> bool {
        self.fields().iter().any(|path| !path.is_state())
    }

    /// String literals `state` is compared with.
    #[must_use]
    pub fn state_literals(&self) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        self.for_each_leaf(&mut |leaf| match leaf {
            Self::Compare { lhs, rhs, .. } => {
                if let (GuardAtom::Field(path), GuardAtom::Lit(JsonValue::String(name)))
                | (GuardAtom::Lit(JsonValue::String(name)), GuardAtom::Field(path)) = (lhs, rhs)
                    && path.is_state()
                {
                    out.insert(name.clone());
                }
            }
            Self::In {
                lhs: GuardAtom::Field(path),
                items,
                ..
            } if path.is_state() => {
                out.extend(items.iter().filter_map(|v| v.as_str().map(str::to_string)));
            }
            _ => {}
        });
        out
    }
}

/// Field values that make a predicate hold, applicable to a request.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Witness {
    pub assignments: BTreeMap<FieldPath, Operand>,
}

impl Witness {
    /// Write the body fields, headers, query parameters and method this witness
    /// fixes into `req`, keeping whatever it says nothing about.
    ///
    /// Path captures belong to the route, so [`Self::captures`] hands them over
    /// separately.
    pub fn apply_to_request(&self, req: &mut ConcreteRequest) {
        let mut body = req
            .body
            .as_deref()
            .and_then(|text| serde_json::from_str::<JsonValue>(text).ok());
        let mut touched = false;
        let mut query: Vec<(String, String)> = Vec::new();

        for (path, value) in &self.assignments {
            let Some((root, rest)) = path.0.split_first() else {
                continue;
            };
            match (root.as_str(), rest) {
                ("body_json", _)
                    if *value != Operand::Unresolvable
                        && !(rest.is_empty() && *value == Operand::Undefined) =>
                {
                    let slot = body.get_or_insert(JsonValue::Null);
                    write_json(slot, rest, value);
                    touched = true;
                }
                ("headers", [name]) => {
                    req.headers.retain(|(k, _)| !k.eq_ignore_ascii_case(name));
                    if let Operand::Json(JsonValue::String(text)) = value {
                        req.headers.push((name.clone(), text.clone()));
                    }
                }
                ("query", [name]) => {
                    if let Operand::Json(JsonValue::String(text)) = value {
                        query.push((name.clone(), text.clone()));
                    }
                }
                ("method", []) => {
                    if let Operand::Json(JsonValue::String(text)) = value {
                        req.method.clone_from(text);
                    }
                }
                ("body", []) => {
                    if let Operand::Json(JsonValue::String(text)) = value {
                        req.body = Some(text.clone());
                    }
                }
                _ => {}
            }
        }

        if touched && let Some(body) = body {
            req.body = Some(body.to_string());
            if !req
                .headers
                .iter()
                .any(|(k, _)| k.eq_ignore_ascii_case("content-type"))
            {
                req.headers
                    .push(("content-type".to_string(), "application/json".to_string()));
            }
        }
        if !query.is_empty() {
            let encoded: Vec<String> = query
                .iter()
                .map(|(k, v)| format!("{}={}", urlencoding::encode(k), urlencoding::encode(v)))
                .collect();
            req.url.push(if req.url.contains('?') { '&' } else { '?' });
            req.url.push_str(&encoded.join("&"));
        }
    }

    /// The instance key this witness fixes, if a predicate reads `key`.
    pub(super) fn key(&self) -> Option<&str> {
        self.assignments
            .iter()
            .find_map(|(path, value)| match (path.0.as_slice(), value) {
                ([root], Operand::Json(JsonValue::String(key))) if root == "key" => {
                    Some(key.as_str())
                }
                _ => None,
            })
    }

    /// Path captures this witness fixes.
    #[must_use]
    pub fn captures(&self) -> BTreeMap<String, String> {
        self.assignments
            .iter()
            .filter_map(|(path, value)| match (path.0.as_slice(), value) {
                ([root, name], Operand::Json(JsonValue::String(text))) if root == "captures" => {
                    Some((name.clone(), text.clone()))
                }
                _ => None,
            })
            .collect()
    }
}

fn index_segment(seg: &str) -> Option<usize> {
    seg.strip_prefix('[')?.strip_suffix(']')?.parse().ok()
}

fn write_json(slot: &mut JsonValue, path: &[String], value: &Operand) {
    let Some((first, rest)) = path.split_first() else {
        if let Operand::Json(value) = value {
            *slot = value.clone();
        }
        return;
    };
    let omit = rest.is_empty() && *value == Operand::Undefined;
    if let Some(idx) = index_segment(first) {
        if !slot.is_array() {
            *slot = JsonValue::Array(Vec::new());
        }
        if omit {
            return;
        }
        if let Some(items) = slot.as_array_mut() {
            while items.len() <= idx {
                items.push(JsonValue::Null);
            }
            if let Some(item) = items.get_mut(idx) {
                write_json(item, rest, value);
            }
        }
        return;
    }
    if !slot.is_object() {
        *slot = JsonValue::Object(JsonMap::new());
    }
    if omit {
        return;
    }
    if let Some(fields) = slot.as_object_mut() {
        write_json(
            fields.entry(first.clone()).or_insert(JsonValue::Null),
            rest,
            value,
        );
    }
}

/// What static analysis can say about one guard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GuardStatus {
    /// Holds for the witness on the real evaluator, and is not known to always.
    Satisfiable(Witness),
    /// Holds for no request at all.
    Unsatisfiable { detail: String },
    /// Holds for every request that has a JSON body.
    Tautology(Witness),
    /// Not decided.
    Opaque { reason: String },
}

#[derive(Debug, Clone)]
pub struct GuardAnalysis {
    pub name: String,
    pub source: Option<String>,
    pub parsed: Option<GuardExpr>,
    pub status: GuardStatus,
}

impl GuardAnalysis {
    #[must_use]
    pub const fn is_unsatisfiable(&self) -> bool {
        matches!(self.status, GuardStatus::Unsatisfiable { .. })
    }

    pub(super) fn opaque(name: &str, reason: &str) -> Self {
        Self {
            name: name.to_string(),
            source: None,
            parsed: None,
            status: GuardStatus::Opaque {
                reason: reason.to_string(),
            },
        }
    }
}

/// Parse a guard and decide whether any request can open it.
#[must_use]
pub fn analyze_guard_expr(name: &str, expr: &str) -> GuardAnalysis {
    let (parsed, status) = match parse_guard_expr(expr) {
        Ok(ast) => {
            let status = decide_guard(&ast, expr);
            (Some(ast), status)
        }
        Err(reason) => (None, GuardStatus::Opaque { reason }),
    };
    let status = match status {
        // "Some request opens it" needs an example, not a decision procedure.
        GuardStatus::Opaque { reason } => match search_witness(expr) {
            Some(witness) => GuardStatus::Satisfiable(witness),
            None => GuardStatus::Opaque { reason },
        },
        decided => decided,
    };
    GuardAnalysis {
        name: name.to_string(),
        source: Some(expr.to_string()),
        parsed,
        status,
    }
}

/// Try values built from the literals in `source` on the engine itself, for
/// guards outside the fragment [`parse_guard_expr`] understands.
fn search_witness(source: &str) -> Option<Witness> {
    const MAX_TRIES: usize = 4096;
    static FIELD: LazyLock<Option<Regex>> = LazyLock::new(|| {
        Regex::new(
            r#"\b(body_json|query|headers|captures)((?:\.[A-Za-z_]\w*|\[(?:"[^"\]]*"|'[^'\]]*')\])+)"#,
        )
        .ok()
    });
    static LITERAL: LazyLock<Option<Regex>> =
        LazyLock::new(|| Regex::new(r#""([^"]*)"|'([^']*)'|\b(\d+(?:\.\d+)?)\b"#).ok());

    let mut texts: Vec<String> = Vec::new();
    let mut numbers: Vec<JsonValue> = Vec::new();
    for found in LITERAL.as_ref()?.captures_iter(source) {
        if let Some(text) = found.get(1).or_else(|| found.get(2)) {
            texts.push(text.as_str().to_string());
        } else if let Some(number) = found.get(3) {
            let number = number.as_str();
            if let Ok(n) = number.parse::<i64>() {
                numbers.extend([n, n.saturating_add(1), n.saturating_sub(1)].map(json_int));
            } else if let Ok(n) = number.parse::<f64>() {
                numbers.extend([n, n + 1.0, n - 1.0].map(json_float));
            }
        }
    }
    let joined: String = texts.concat();
    let reversed: String = texts.iter().rev().map(String::as_str).collect();
    texts.extend([joined, reversed, "1".to_string(), "a".to_string()]);
    numbers.extend([1, 0, 2, -1, 1000].map(json_int));

    let mut body: Vec<JsonValue> = numbers.clone();
    let mut plain: Vec<JsonValue> = texts.iter().map(|t| t.as_str().into()).collect();
    body.extend(plain.iter().cloned());
    body.extend([
        serde_json::json!([1, 2, 3]),
        serde_json::json!([]),
        true.into(),
        false.into(),
    ]);
    plain.extend(numbers.iter().map(|n| n.to_string().into()));
    for pool in [&mut body, &mut plain] {
        let mut seen = Vec::new();
        pool.retain(|v| {
            !seen.contains(v) && {
                seen.push(v.clone());
                true
            }
        });
    }

    let mut fields: Vec<(FieldPath, &[JsonValue])> = Vec::new();
    for found in FIELD.as_ref()?.captures_iter(source) {
        let (root, members) = (found.get(1)?.as_str(), found.get(2)?.as_str());
        let mut path = vec![root.to_string()];
        path.extend(
            members
                .split(['.', '[', ']', '"', '\''])
                .filter(|part| !part.is_empty())
                .map(str::to_string),
        );
        let path = FieldPath(path);
        if !fields.iter().any(|(known, _)| *known == path) {
            fields.push((path, if root == "body_json" { &body } else { &plain }));
        }
    }
    let total = fields
        .iter()
        .try_fold(1usize, |all, (_, pool)| all.checked_mul(pool.len()))
        .unwrap_or(usize::MAX);
    let oracle = GuardOracle::new(source);
    (0..total.min(MAX_TRIES)).find_map(|mut index| {
        let assignments = fields
            .iter()
            .filter_map(|(path, pool)| {
                let value = pool.get(index % pool.len())?.clone();
                index /= pool.len();
                Some((path.clone(), Operand::Json(value)))
            })
            .collect();
        let witness = Witness { assignments };
        oracle.holds_for(&witness).then_some(witness)
    })
}

/// Whether the engine lets `req` through the guard `source`.
pub(crate) fn opens(source: &str, key: &str, req: &ConcreteRequest) -> bool {
    GuardOracle::new(source).holds(key, &request_context(req))
}

/// `base`, changed so that the engine answers `wanted` for the guard `source`.
pub(crate) fn request_with(
    source: &str,
    key: &str,
    base: &ConcreteRequest,
    wanted: bool,
) -> Option<ConcreteRequest> {
    let oracle = GuardOracle::new(source);
    let fits = |req: &ConcreteRequest| oracle.holds(key, &request_context(req)) == wanted;
    if fits(base) {
        return Some(base.clone());
    }
    let changed = |witness: &Witness| {
        let mut req = base.clone();
        witness.apply_to_request(&mut req);
        req
    };
    let solved = parse_guard_expr(source).ok().and_then(|ast| {
        let goal = if wanted {
            Goal::holds(&ast)
        } else {
            Goal::fails(&ast)
        };
        match solve(&[goal], None, &|witness| fits(&changed(witness))) {
            Solved::Sat(witness) => Some(changed(&witness)),
            _ => None,
        }
    });
    solved.or_else(|| {
        let mut candidate = base.clone();
        if wanted {
            search_witness(source)?.apply_to_request(&mut candidate);
        } else {
            candidate.body = None;
        }
        fits(&candidate).then_some(candidate)
    })
}

fn decide_guard(ast: &GuardExpr, source: &str) -> GuardStatus {
    let oracle = GuardOracle::new(source);
    let opens = |witness: &Witness| oracle.holds_for(witness);
    match solve(&[Goal::holds(ast)], None, &opens) {
        Solved::Unsat => GuardStatus::Unsatisfiable {
            detail: "no class of request values makes it true".to_string(),
        },
        Solved::Unknown(reason) => GuardStatus::Opaque { reason },
        Solved::Sat(witness) => {
            let refuted = |w: &Witness| {
                w.assignments
                    .values()
                    .all(|value| *value != Operand::Unresolvable)
            };
            match solve(&[Goal::fails(ast)], None, &refuted) {
                Solved::Unsat | Solved::Rejected => GuardStatus::Tautology(witness),
                Solved::Sat(_) | Solved::Unknown(_) => GuardStatus::Satisfiable(witness),
            }
        }
        Solved::Rejected => GuardStatus::Opaque {
            reason: "a satisfying assignment exists but no request could be built for it"
                .to_string(),
        },
    }
}

/// Runs an expression on the engine's own guard evaluator.
pub(super) struct GuardOracle(Machines);

impl GuardOracle {
    pub(super) fn new(source: &str) -> Self {
        let machines = Machines::new([]);
        machines.register_expr_guard("oracle", "guard", source);
        Self(machines)
    }

    pub(super) fn holds(&self, key: &str, ctx: &RequestContext) -> bool {
        self.0.evaluate_guard("oracle", "guard", key, Some(ctx))
    }

    fn holds_for(&self, witness: &Witness) -> bool {
        self.holds(witness.key().unwrap_or("k"), &witness_context(witness))
    }
}

/// The context a request built from `witness` alone reaches a guard with.
pub(super) fn witness_context(witness: &Witness) -> RequestContext {
    let mut req = ConcreteRequest::new("POST", "/");
    witness.apply_to_request(&mut req);
    let mut ctx = request_context(&req);
    // A witness says what the guard reads, and a context holds what was sent.
    ctx.captures.extend(
        witness
            .captures()
            .into_iter()
            .map(|(name, value)| (name, urlencoding::encode(&value).into_owned())),
    );
    ctx
}

pub(crate) fn request_context(req: &ConcreteRequest) -> RequestContext {
    let (path, query) = req.path_and_query();
    RequestContext::from_request(
        &req.method,
        path,
        query,
        &req.to_header_map(),
        req.body.as_deref().map(str::as_bytes),
    )
}

// --- Evaluation ---

fn json_int(n: i64) -> JsonValue {
    JsonValue::Number(Number::from(n))
}

fn json_float(f: f64) -> JsonValue {
    Number::from_f64(f).map_or(JsonValue::Null, JsonValue::Number)
}

#[derive(Debug, Clone, Copy)]
enum Num {
    Int(i128),
    Float(f64),
}

impl Num {
    fn of(n: &Number) -> Self {
        n.as_i64()
            .map(i128::from)
            .or_else(|| n.as_u64().map(i128::from))
            .map_or_else(|| Self::Float(n.as_f64().unwrap_or(0.0)), Self::Int)
    }

    fn cmp(self, other: Self) -> Ordering {
        match (self, other) {
            (Self::Int(a), Self::Int(b)) => a.cmp(&b),
            (Self::Float(a), Self::Float(b)) => a.partial_cmp(&b).unwrap_or(Ordering::Equal),
            (Self::Float(a), Self::Int(b)) => cmp_float_int(a, b),
            (Self::Int(a), Self::Float(b)) => cmp_float_int(b, a).reverse(),
        }
    }

    fn is_zero(self) -> bool {
        self.cmp(Self::Int(0)) == Ordering::Equal
    }
}

/// Exact, unlike casting the integer to a float first.
fn cmp_float_int(f: f64, n: i128) -> Ordering {
    let floor = f.floor();
    match whole_part(f).map(|whole| whole.cmp(&n)) {
        Some(Ordering::Equal) if f > floor => Ordering::Greater,
        Some(decided) => decided,
        None if f > 0.0 => Ordering::Greater,
        None => Ordering::Less,
    }
}

/// `f` rounded down, or `None` past what an `i128` holds.
fn whole_part(f: f64) -> Option<i128> {
    format!("{:.0}", f.floor()).parse().ok()
}

fn is_truthy(value: &JsonValue) -> bool {
    match value {
        JsonValue::Null => false,
        JsonValue::Bool(b) => *b,
        JsonValue::Number(n) => !Num::of(n).is_zero(),
        JsonValue::String(s) => !s.is_empty(),
        JsonValue::Array(items) => !items.is_empty(),
        JsonValue::Object(fields) => !fields.is_empty(),
    }
}

fn json_eq(a: &JsonValue, b: &JsonValue) -> bool {
    match (a, b) {
        (JsonValue::Number(x), JsonValue::Number(y)) => {
            Num::of(x).cmp(Num::of(y)) == Ordering::Equal
        }
        (JsonValue::Array(x), JsonValue::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(p, q)| json_eq(p, q))
        }
        (JsonValue::Object(x), JsonValue::Object(y)) => {
            x.len() == y.len()
                && x.iter()
                    .all(|(k, v)| y.get(k).is_some_and(|other| json_eq(v, other)))
        }
        _ => a == b,
    }
}

/// `None` where Tera refuses to compare, which aborts the expression.
fn json_order(a: &JsonValue, b: &JsonValue) -> Option<Ordering> {
    match (a, b) {
        (JsonValue::Null, JsonValue::Null) => Some(Ordering::Equal),
        (JsonValue::Bool(x), JsonValue::Bool(y)) => Some(x.cmp(y)),
        (JsonValue::Number(x), JsonValue::Number(y)) => Some(Num::of(x).cmp(Num::of(y))),
        (JsonValue::String(x), JsonValue::String(y)) => Some(x.cmp(y)),
        (JsonValue::Array(x), JsonValue::Array(y)) => {
            for (p, q) in x.iter().zip(y) {
                match json_order(p, q)? {
                    Ordering::Equal => {}
                    decided => return Some(decided),
                }
            }
            Some(x.len().cmp(&y.len()))
        }
        _ => None,
    }
}

/// Which results an expression can still have: true, false, or an evaluation
/// error, which a guard treats as false.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Outcomes(u8);

impl Outcomes {
    const TRUE: Self = Self(1);
    const FALSE: Self = Self(2);
    const ERROR: Self = Self(4);
    const ANY: Self = Self(7);

    const fn of(value: bool) -> Self {
        if value { Self::TRUE } else { Self::FALSE }
    }

    const fn can(self, other: Self) -> bool {
        self.0 & other.0 != 0
    }

    const fn or(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    const fn negate(self) -> Self {
        Self((self.0 & 4) | ((self.0 & 1) << 1) | ((self.0 & 2) >> 1))
    }

    /// `self` decides alone on `stop`, and hands over to `next` otherwise.
    const fn then(self, stop: Self, next: Self) -> Self {
        let kept = Self(self.0 & (stop.0 | Self::ERROR.0));
        let falls_through = Self(self.0 & (3 ^ stop.0));
        if falls_through.0 == 0 {
            kept
        } else {
            kept.or(next)
        }
    }
}

type Lookup<'a> = dyn Fn(&FieldPath) -> Option<Operand> + 'a;

fn operand(atom: &GuardAtom, lookup: &Lookup<'_>) -> Option<Operand> {
    match atom {
        GuardAtom::Lit(value) => Some(Operand::Json(value.clone())),
        GuardAtom::Field(path) => lookup(path),
    }
}

/// `lookup` answers `None` for a field that has no value yet.
fn outcomes(expr: &GuardExpr, lookup: &Lookup<'_>) -> Outcomes {
    match expr {
        GuardExpr::BoolLit(b) => Outcomes::of(*b),
        GuardExpr::Truthy(path) => match lookup(path) {
            None => Outcomes::ANY,
            Some(Operand::Unresolvable) => Outcomes::ERROR,
            Some(Operand::Undefined) => Outcomes::FALSE,
            Some(Operand::Json(value)) => Outcomes::of(is_truthy(&value)),
        },
        GuardExpr::Defined { path, negated } => match lookup(path) {
            None => Outcomes::ANY,
            Some(Operand::Unresolvable) => Outcomes::ERROR,
            Some(Operand::Undefined) => Outcomes::of(*negated),
            Some(Operand::Json(_)) => Outcomes::of(!*negated),
        },
        GuardExpr::Compare { lhs, op, rhs } => match (operand(lhs, lookup), operand(rhs, lookup)) {
            (Some(Operand::Unresolvable), _) | (_, Some(Operand::Unresolvable)) => Outcomes::ERROR,
            (Some(a), Some(b)) => compare(&a, *op, &b),
            _ => Outcomes::ANY,
        },
        GuardExpr::In {
            lhs,
            items,
            negated,
        } => match operand(lhs, lookup) {
            None => Outcomes::ANY,
            Some(Operand::Unresolvable) => Outcomes::ERROR,
            Some(Operand::Undefined) => Outcomes::of(*negated),
            Some(Operand::Json(value)) => {
                Outcomes::of(items.iter().any(|item| json_eq(&value, item)) != *negated)
            }
        },
        GuardExpr::Not(inner) => outcomes(inner, lookup).negate(),
        GuardExpr::And(a, b) => outcomes(a, lookup).then(Outcomes::FALSE, outcomes(b, lookup)),
        GuardExpr::Or(a, b) => outcomes(a, lookup).then(Outcomes::TRUE, outcomes(b, lookup)),
    }
}

fn compare(a: &Operand, op: CmpOp, b: &Operand) -> Outcomes {
    let equal = match (a, b) {
        (Operand::Json(x), Operand::Json(y)) => json_eq(x, y),
        _ => a == b,
    };
    let order = match (a, b) {
        (Operand::Json(x), Operand::Json(y)) => json_order(x, y),
        _ if a == b => Some(Ordering::Equal),
        _ => None,
    };
    match (op, order) {
        (CmpOp::Eq, _) => Outcomes::of(equal),
        (CmpOp::Ne, _) => Outcomes::of(!equal),
        (_, None) => Outcomes::ERROR,
        (CmpOp::Lt, Some(o)) => Outcomes::of(o.is_lt()),
        (CmpOp::Le, Some(o)) => Outcomes::of(o.is_le()),
        (CmpOp::Gt, Some(o)) => Outcomes::of(o.is_gt()),
        (CmpOp::Ge, Some(o)) => Outcomes::of(o.is_ge()),
    }
}

/// Resolve a path the way Tera walks attributes and indexes.
fn resolve(root: Option<&JsonValue>, segments: &[String]) -> Operand {
    let mut current = root.cloned();
    for segment in segments {
        let Some(value) = current else {
            return Operand::Unresolvable;
        };
        current = match (index_segment(segment), &value) {
            (Some(idx), JsonValue::Array(items)) => items.get(idx).cloned(),
            (Some(idx), JsonValue::String(text)) => text
                .chars()
                .nth(idx)
                .map(|c| JsonValue::String(c.to_string())),
            (None, JsonValue::Object(fields)) => fields.get(segment).cloned(),
            _ => None,
        };
    }
    current.map_or(Operand::Undefined, Operand::Json)
}

fn text_map(map: &FxHashMap<String, String>) -> JsonValue {
    JsonValue::Object(
        map.iter()
            .map(|(k, v)| (k.clone(), JsonValue::String(v.clone())))
            .collect(),
    )
}

/// What the engine puts in a guard's scope under `name`.
fn request_field(name: &str, ctx: &RequestContext) -> Option<JsonValue> {
    let text = |s: &str| (!s.is_empty()).then(|| JsonValue::String(s.to_string()));
    match name {
        "method" => text(&ctx.method),
        "uri" => text(&ctx.uri),
        "path" => text(&ctx.path),
        "captures" => Some(text_map(&ctx.decoded_captures())),
        "query" => Some(text_map(&ctx.decoded_query())),
        "headers" => Some(text_map(&ctx.headers)),
        "body" => ctx.body.clone().map(JsonValue::String),
        "body_json" => ctx.body_json.clone(),
        "vars" => ctx.vars.clone().map(JsonValue::Object),
        _ => None,
    }
}

/// The scalar at `path` as a template would print it.
pub(super) fn field_text(path: &FieldPath, ctx: &RequestContext) -> Option<String> {
    let root = request_field(path.root(), ctx);
    match resolve(root.as_ref(), path.0.get(1..).unwrap_or(&[])) {
        Operand::Json(JsonValue::String(text)) if !text.is_empty() => Some(text),
        Operand::Json(JsonValue::Number(number)) => Some(number.to_string()),
        _ => None,
    }
}

/// Evaluate a predicate against one real request.
pub(super) fn holds_on(
    expr: &GuardExpr,
    state: &str,
    key: &str,
    ctx: Option<&RequestContext>,
) -> bool {
    evaluate_on(expr, state, key, ctx) == Some(true)
}

/// [`holds_on`], telling a predicate that fails from one that cannot be
/// evaluated because the request lacks what it reads.
pub(crate) fn evaluate_on(
    expr: &GuardExpr,
    state: &str,
    key: &str,
    ctx: Option<&RequestContext>,
) -> Option<bool> {
    let lookup = |path: &FieldPath| {
        let root = match path.root() {
            "state" => Some(JsonValue::String(state.to_string())),
            "key" => Some(JsonValue::String(key.to_string())),
            name => ctx.and_then(|ctx| request_field(name, ctx)),
        };
        Some(resolve(root.as_ref(), path.0.get(1..).unwrap_or(&[])))
    };
    match outcomes(expr, &lookup) {
        Outcomes::TRUE => Some(true),
        Outcomes::FALSE => Some(false),
        _ => None,
    }
}

/// Names a predicate may start a path with.
pub(crate) const REQUEST_ROOTS: [&str; 10] = [
    "body_json",
    "body",
    "headers",
    "query",
    "captures",
    "method",
    "path",
    "uri",
    "vars",
    "key",
];

// --- Solver ---

/// One expression and the result it is asked to have.
#[derive(Clone, Copy)]
pub(super) struct Goal<'a> {
    expr: &'a GuardExpr,
    holds: bool,
}

impl<'a> Goal<'a> {
    pub(super) const fn holds(expr: &'a GuardExpr) -> Self {
        Self { expr, holds: true }
    }

    pub(super) const fn fails(expr: &'a GuardExpr) -> Self {
        Self { expr, holds: false }
    }

    fn possible(&self, lookup: &Lookup<'_>) -> bool {
        let wanted = if self.holds {
            Outcomes::TRUE
        } else {
            Outcomes::FALSE.or(Outcomes::ERROR)
        };
        outcomes(self.expr, lookup).can(wanted)
    }
}

pub(super) enum Solved {
    /// A witness the caller's own check accepted.
    Sat(Witness),
    /// Decided: every class of every field was tried.
    Unsat,
    /// Every class was tried and some satisfy the goals, but the caller's check
    /// accepted none of them.
    Rejected,
    Unknown(String),
}

const SEARCH_BUDGET: usize = 100_000;
const ACCEPT_BUDGET: usize = 256;

/// Find field values meeting every goal at once.
///
/// Distinct paths are treated as independent even where they are not (one may
/// be a prefix of another). That only adds candidates, so [`Solved::Unsat`]
/// stays sound, and `accept` rejects the ones no request can produce.
pub(super) fn solve(
    goals: &[Goal<'_>],
    state: Option<&str>,
    accept: &dyn Fn(&Witness) -> bool,
) -> Solved {
    let (domains, complete) = domains_for(goals, state);
    let mut search = Search {
        goals,
        domains: &domains,
        accept,
        assigned: BTreeMap::new(),
        steps: 0,
        rejected: 0,
    };
    match search.descend(0) {
        Descent::Found(witness) => Solved::Sat(witness),
        Descent::OutOfBudget => Solved::Unknown("the search budget ran out".to_string()),
        Descent::Exhausted if !complete => {
            Solved::Unknown("it compares fields in a way that is not enumerable".to_string())
        }
        Descent::Exhausted if search.rejected > 0 => Solved::Rejected,
        Descent::Exhausted => Solved::Unsat,
    }
}

enum Descent {
    Found(Witness),
    Exhausted,
    OutOfBudget,
}

struct Search<'a> {
    goals: &'a [Goal<'a>],
    domains: &'a [(FieldPath, Vec<Operand>)],
    accept: &'a dyn Fn(&Witness) -> bool,
    assigned: BTreeMap<FieldPath, Operand>,
    steps: usize,
    rejected: usize,
}

impl Search<'_> {
    fn descend(&mut self, depth: usize) -> Descent {
        self.steps += 1;
        if self.steps > SEARCH_BUDGET {
            return Descent::OutOfBudget;
        }
        let assigned = &self.assigned;
        let lookup = |path: &FieldPath| assigned.get(path).cloned();
        if !self.goals.iter().all(|goal| goal.possible(&lookup)) {
            return Descent::Exhausted;
        }
        let Some((path, values)) = self.domains.get(depth) else {
            let witness = Witness {
                assignments: self
                    .assigned
                    .iter()
                    .filter(|(path, _)| !path.is_state())
                    .map(|(path, value)| (path.clone(), value.clone()))
                    .collect(),
            };
            if (self.accept)(&witness) {
                return Descent::Found(witness);
            }
            self.rejected += 1;
            return if self.rejected > ACCEPT_BUDGET {
                Descent::OutOfBudget
            } else {
                Descent::Exhausted
            };
        };
        for value in values {
            self.assigned.insert(path.clone(), value.clone());
            match self.descend(depth + 1) {
                Descent::Exhausted => {}
                stop => return stop,
            }
        }
        self.assigned.remove(path);
        Descent::Exhausted
    }
}

/// What the goals compare one field, or a group of fields compared with each
/// other, against.
#[derive(Debug, Default, Clone)]
struct Constants {
    numbers: Vec<JsonValue>,
    strings: BTreeSet<String>,
    ordered: bool,
    size: usize,
}

fn domains_for(goals: &[Goal<'_>], state: Option<&str>) -> (Vec<(FieldPath, Vec<Operand>)>, bool) {
    let fields: Vec<FieldPath> = goals
        .iter()
        .flat_map(|goal| goal.expr.fields())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let mut group: BTreeMap<&FieldPath, usize> =
        fields.iter().enumerate().map(|(i, f)| (f, i)).collect();
    let mut ordered_pairs: Vec<&FieldPath> = Vec::new();
    for goal in goals {
        goal.expr.for_each_leaf(&mut |leaf| {
            if let GuardExpr::Compare {
                lhs: GuardAtom::Field(a),
                op,
                rhs: GuardAtom::Field(b),
            } = leaf
                && let (Some(&ga), Some(&gb)) = (group.get(a), group.get(b))
            {
                for slot in group.values_mut() {
                    if *slot == gb {
                        *slot = ga;
                    }
                }
                if op.is_ordering() {
                    ordered_pairs.push(a);
                }
            }
        });
    }

    let mut constants: BTreeMap<usize, Constants> = BTreeMap::new();
    for id in group.values() {
        constants.entry(*id).or_default().size += 1;
    }
    for field in ordered_pairs {
        if let Some(c) = group.get(field).and_then(|id| constants.get_mut(id)) {
            c.ordered = true;
        }
    }
    for goal in goals {
        goal.expr.for_each_leaf(&mut |leaf| {
            let (field, literals): (&FieldPath, &[JsonValue]) = match leaf {
                GuardExpr::Compare {
                    lhs: GuardAtom::Field(f),
                    rhs: GuardAtom::Lit(v),
                    ..
                }
                | GuardExpr::Compare {
                    lhs: GuardAtom::Lit(v),
                    rhs: GuardAtom::Field(f),
                    ..
                } => (f, std::slice::from_ref(v)),
                GuardExpr::In {
                    lhs: GuardAtom::Field(f),
                    items,
                    ..
                } => (f, items),
                _ => return,
            };
            let Some(c) = group.get(field).and_then(|id| constants.get_mut(id)) else {
                return;
            };
            for literal in literals {
                match literal {
                    JsonValue::Number(_) => c.numbers.push(literal.clone()),
                    JsonValue::String(s) => {
                        c.strings.insert(s.clone());
                    }
                    _ => {}
                }
            }
        });
    }

    let mut complete = true;
    let mut out = Vec::with_capacity(fields.len());
    for field in &fields {
        let empty = Constants::default();
        let c = group
            .get(field)
            .and_then(|id| constants.get(id))
            .unwrap_or(&empty);
        let (values, enumerable) = domain_of(field, c, state);
        complete &= enumerable;
        out.push((field.clone(), values));
    }
    (out, complete)
}

fn domain_of(field: &FieldPath, c: &Constants, state: Option<&str>) -> (Vec<Operand>, bool) {
    if let Some(state) = state
        && field.is_state()
    {
        return (
            vec![Operand::Json(JsonValue::String(state.to_string()))],
            true,
        );
    }
    let depth = field.0.len();
    match (field.root(), depth) {
        ("body_json" | "vars", _) => {
            let (mut values, complete) = json_classes(c);
            values.push(Operand::Undefined);
            if depth > 1 {
                values.push(Operand::Unresolvable);
            }
            (values, complete)
        }
        ("headers" | "query" | "captures", 2) | ("method" | "path" | "uri" | "body" | "key", 1) => {
            let mut values: Vec<Operand> =
                string_classes(c).into_iter().map(Operand::Json).collect();
            values.push(Operand::Undefined);
            (values, true)
        }
        ("headers" | "query" | "captures" | "method" | "path" | "uri" | "body" | "key", _) => {
            (vec![Operand::Undefined, Operand::Unresolvable], false)
        }
        (_, 1) => (vec![Operand::Undefined], true),
        _ => (vec![Operand::Unresolvable], true),
    }
}

/// One representative per class of JSON value, and enough distinct ones in each
/// class for every field compared with this one to differ.
fn json_classes(c: &Constants) -> (Vec<Operand>, bool) {
    let (numbers, numbers_complete) = number_classes(c);
    let strings = string_classes(c);
    let bools = vec![JsonValue::Bool(true), JsonValue::Bool(false)];
    let mut arrays = vec![JsonValue::Array(Vec::new())];
    let mut objects = vec![JsonValue::Object(JsonMap::new())];
    for i in 1..=c.size.max(1) {
        let n = json_int(i64::try_from(i).unwrap_or(1));
        arrays.push(JsonValue::Array(vec![n.clone()]));
        objects.push(JsonValue::Object(
            std::iter::once(("k".to_string(), n)).collect(),
        ));
    }
    if c.ordered {
        arrays.push(JsonValue::Array(vec![JsonValue::String("a".to_string())]));
    }

    let mut groups: Vec<Vec<JsonValue>> = Vec::new();
    if !c.strings.is_empty() {
        groups.push(strings);
        groups.push(numbers);
        groups.push(bools);
    } else if !c.numbers.is_empty() || c.ordered {
        groups.push(numbers);
        groups.push(strings);
        groups.push(bools);
    } else {
        groups.push(bools);
        groups.push(numbers);
        groups.push(strings);
    }
    groups.push(vec![JsonValue::Null]);
    groups.push(arrays);
    groups.push(objects);

    // Three arrays can be ordered in patterns no short list covers, because
    // arrays of different element types do not compare at all.
    let complete = numbers_complete && !(c.ordered && c.size > 2);
    (
        groups.into_iter().flatten().map(Operand::Json).collect(),
        complete,
    )
}

fn number_classes(c: &Constants) -> (Vec<JsonValue>, bool) {
    let want = c.size.max(1);
    let mut cuts: Vec<Num> = c
        .numbers
        .iter()
        .filter_map(|v| match v {
            JsonValue::Number(n) => Some(Num::of(n)),
            _ => None,
        })
        .chain(std::iter::once(Num::Int(0)))
        .collect();
    cuts.sort_by(|a, b| a.cmp(*b));
    cuts.dedup_by(|a, b| a.cmp(*b) == Ordering::Equal);

    let mut complete = true;
    let mut found: Vec<Num> = Vec::new();
    let mut between = |low: Option<Num>, high: Option<Num>| {
        let picked = numbers_between(low, high, want);
        complete &= picked.len() == want;
        found.extend(picked);
    };
    between(None, cuts.first().copied());
    for (i, cut) in cuts.iter().enumerate() {
        between(Some(*cut), cuts.get(i + 1).copied());
    }
    found.extend(cuts);

    let rank = |n: &Num| match (n, n.cmp(Num::Int(0))) {
        (Num::Int(_), Ordering::Greater) => 0u8,
        (Num::Float(_), Ordering::Greater) => 1,
        (_, Ordering::Equal) => 2,
        (_, Ordering::Less) => 3,
    };
    found.sort_by(|a, b| rank(a).cmp(&rank(b)).then_with(|| a.cmp(*b)));
    let values = found
        .into_iter()
        .filter_map(|n| match n {
            Num::Int(i) => i64::try_from(i).ok().map(json_int),
            Num::Float(f) => Number::from_f64(f).map(JsonValue::Number),
        })
        .collect();
    (values, complete)
}

/// Up to `want` distinct numbers strictly between two cuts, whole ones first.
fn numbers_between(low: Option<Num>, high: Option<Num>, want: usize) -> Vec<Num> {
    let inside = |n: Num| {
        low.is_none_or(|l| l.cmp(n) == Ordering::Less)
            && high.is_none_or(|h| n.cmp(h) == Ordering::Less)
    };
    let whole = |n: Num| match n {
        Num::Int(i) => i,
        Num::Float(f) => whole_part(f).unwrap_or(0),
    };
    let steps = 0..=i128::try_from(want).unwrap_or(1);
    let mut out: Vec<Num> = match (low, high) {
        (Some(l), _) => steps.map(|i| Num::Int(whole(l) + i)).collect(),
        (None, Some(h)) => steps.map(|i| Num::Int(whole(h) - i)).collect(),
        (None, None) => Vec::new(),
    };
    out.retain(|n| inside(*n) && matches!(n, Num::Int(i) if i64::try_from(*i).is_ok()));
    out.truncate(want);

    let float = |n: Num| match n {
        // Rounded; `inside` checks what comes of it.
        Num::Int(i) => i.to_string().parse().unwrap_or(0.0),
        Num::Float(f) => f,
    };
    if out.len() < want
        && let (Some(l), Some(h)) = (low, high)
    {
        let (l, h) = (float(l), float(h));
        out.clear();
        let parts = f64::from(u32::try_from(want).unwrap_or(u32::MAX)) + 1.0;
        for i in 1..=want {
            let at = f64::from(u32::try_from(i).unwrap_or(u32::MAX));
            let candidate = Num::Float((h - l).mul_add(at / parts, l));
            if inside(candidate) && out.iter().all(|n| n.cmp(candidate) != Ordering::Equal) {
                out.push(candidate);
            }
        }
    }
    out
}

fn string_classes(c: &Constants) -> Vec<JsonValue> {
    const FAMILIAR: [&str; 6] = ["__other__", "__other_2__", "a", "b", "1", "2"];
    let want = c.size.max(1);
    let mut cuts = c.strings.clone();
    cuts.insert(String::new());
    let cuts: Vec<String> = cuts.into_iter().collect();

    let mut fresh: Vec<String> = Vec::new();
    for (i, low) in cuts.iter().enumerate() {
        let high = cuts.get(i + 1);
        let inside = |s: &str| s > low.as_str() && high.is_none_or(|h| s < h.as_str());
        let mut picked: Vec<String> = Vec::new();
        for candidate in FAMILIAR
            .iter()
            .map(ToString::to_string)
            .chain((1..=want).map(|n| format!("{low}{n}")))
        {
            if picked.len() < want && inside(&candidate) && !picked.contains(&candidate) {
                picked.push(candidate);
            }
        }
        // `low` followed by NULs is the immediate successor chain, so whatever
        // this leaves out does not exist.
        let mut successor = low.clone();
        while picked.len() < want {
            successor.push('\0');
            if !inside(&successor) {
                break;
            }
            if !picked.contains(&successor) {
                picked.push(successor.clone());
            }
        }
        fresh.extend(picked);
    }
    cuts.into_iter()
        .filter(|s| !s.is_empty())
        .chain(fresh)
        .chain(std::iter::once(String::new()))
        .map(JsonValue::String)
        .collect()
}

// --- Parser ---

#[derive(Debug, Clone, PartialEq)]
enum Token {
    Ident(String),
    Int(i64),
    Float(f64),
    Str(String),
    Dot,
    LParen,
    RParen,
    LBracket,
    RBracket,
    Comma,
    EqEq,
    NotEq,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
    Not,
    In,
    Is,
    True,
    False,
}

fn tokenize_guard(input: &str) -> Result<Vec<Token>, String> {
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0usize;
    let mut tokens = Vec::new();

    while let Some(&ch) = chars.get(i) {
        if ch.is_whitespace() {
            i += 1;
            continue;
        }
        match ch {
            '(' => {
                tokens.push(Token::LParen);
                i += 1;
            }
            ')' => {
                tokens.push(Token::RParen);
                i += 1;
            }
            '[' => {
                tokens.push(Token::LBracket);
                i += 1;
            }
            ']' => {
                tokens.push(Token::RBracket);
                i += 1;
            }
            ',' => {
                tokens.push(Token::Comma);
                i += 1;
            }
            '.' => {
                tokens.push(Token::Dot);
                i += 1;
            }
            '=' => {
                if chars.get(i + 1) == Some(&'=') {
                    tokens.push(Token::EqEq);
                    i += 2;
                } else {
                    return Err("unexpected `=` (expected `==`)".to_string());
                }
            }
            '!' => {
                if chars.get(i + 1) == Some(&'=') {
                    tokens.push(Token::NotEq);
                    i += 2;
                } else {
                    return Err(
                        "unsupported non-Tera operator `!` in guard (use `not`)".to_string()
                    );
                }
            }
            '<' => {
                if chars.get(i + 1) == Some(&'=') {
                    tokens.push(Token::Le);
                    i += 2;
                } else {
                    tokens.push(Token::Lt);
                    i += 1;
                }
            }
            '>' => {
                if chars.get(i + 1) == Some(&'=') {
                    tokens.push(Token::Ge);
                    i += 2;
                } else {
                    tokens.push(Token::Gt);
                    i += 1;
                }
            }
            '&' if chars.get(i + 1) == Some(&'&') => {
                return Err("unsupported non-Tera operator `&&` in guard (use `and`)".to_string());
            }
            '|' if chars.get(i + 1) == Some(&'|') => {
                return Err("unsupported non-Tera operator `||` in guard (use `or`)".to_string());
            }
            '\'' | '"' => {
                let quote = ch;
                i += 1;
                let mut out = String::new();
                let mut closed = false;
                while let Some(&c) = chars.get(i) {
                    if c == '\\' {
                        i += 1;
                        if let Some(&esc) = chars.get(i) {
                            match esc {
                                'n' => out.push('\n'),
                                't' => out.push('\t'),
                                'r' => out.push('\r'),
                                '"' | '\'' | '/' | '\\' => out.push(esc),
                                other => {
                                    return Err(format!(
                                        "unsupported string escape `\\{other}` in guard"
                                    ));
                                }
                            }
                            i += 1;
                        }
                    } else if c == quote {
                        i += 1;
                        closed = true;
                        break;
                    } else {
                        out.push(c);
                        i += 1;
                    }
                }
                if !closed {
                    return Err("unterminated string literal in guard".to_string());
                }
                tokens.push(Token::Str(out));
            }
            c if c.is_ascii_digit()
                || (c == '-' && chars.get(i + 1).is_some_and(char::is_ascii_digit)) =>
            {
                let start = i;
                if c == '-' {
                    i += 1;
                }
                let mut has_dot = false;
                while let Some(&d) = chars.get(i) {
                    if d.is_ascii_digit() {
                        i += 1;
                    } else if d == '.'
                        && !has_dot
                        && chars.get(i + 1).is_some_and(char::is_ascii_digit)
                    {
                        has_dot = true;
                        i += 1;
                    } else {
                        break;
                    }
                }
                let num_str: String = chars
                    .get(start..i)
                    .map_or_default(|slice| slice.iter().collect());
                if has_dot {
                    let f = num_str
                        .parse::<f64>()
                        .map_err(|_| format!("invalid float literal `{num_str}`"))?;
                    tokens.push(Token::Float(f));
                } else {
                    let n = num_str
                        .parse::<i64>()
                        .map_err(|_| format!("invalid integer literal `{num_str}`"))?;
                    tokens.push(Token::Int(n));
                }
            }
            c if c.is_ascii_alphabetic() || c == '_' => {
                let start = i;
                while let Some(&d) = chars.get(i) {
                    if d.is_ascii_alphanumeric() || d == '_' {
                        i += 1;
                    } else {
                        break;
                    }
                }
                let word: String = chars
                    .get(start..i)
                    .map_or_default(|slice| slice.iter().collect());
                let tok = match word.as_str() {
                    "and" => Token::And,
                    "or" => Token::Or,
                    "not" => Token::Not,
                    "in" => Token::In,
                    "is" => Token::Is,
                    "true" | "True" => Token::True,
                    "false" | "False" => Token::False,
                    "null" | "none" | "None" | "loop" | "self" | "if" | "else" | "for"
                    | "continue" | "break" | "__tera_context" => {
                        return Err(format!(
                            "unsupported word `{word}` in guard (use `is defined` / `is undefined`)"
                        ));
                    }
                    _ => Token::Ident(word),
                };
                tokens.push(tok);
            }
            other => {
                return Err(format!(
                    "unsupported token `{other}` in declarative guard expression"
                ));
            }
        }
    }

    Ok(tokens)
}

struct GuardParser {
    tokens: Vec<Token>,
    pos: usize,
}

impl GuardParser {
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos)
    }

    fn bump(&mut self) -> Option<Token> {
        let tok = self.tokens.get(self.pos).cloned()?;
        self.pos += 1;
        Some(tok)
    }

    fn parse_or(&mut self) -> Result<GuardExpr, String> {
        let mut lhs = self.parse_and()?;
        while matches!(self.peek(), Some(Token::Or)) {
            self.bump();
            let rhs = self.parse_and()?;
            lhs = GuardExpr::Or(Box::new(lhs), Box::new(rhs));
        }
        Ok(lhs)
    }

    fn parse_and(&mut self) -> Result<GuardExpr, String> {
        let mut lhs = self.parse_not()?;
        while matches!(self.peek(), Some(Token::And)) {
            self.bump();
            let rhs = self.parse_not()?;
            lhs = GuardExpr::And(Box::new(lhs), Box::new(rhs));
        }
        Ok(lhs)
    }

    fn parse_not(&mut self) -> Result<GuardExpr, String> {
        if matches!(self.peek(), Some(Token::Not)) {
            self.bump();
            if matches!(self.peek(), Some(Token::Not)) {
                return Err("`not` cannot be applied twice in a row".to_string());
            }
            let inner = self.parse_not()?;
            return Ok(GuardExpr::Not(Box::new(inner)));
        }
        self.parse_primary()
    }

    fn parse_primary(&mut self) -> Result<GuardExpr, String> {
        if matches!(self.peek(), Some(Token::LParen)) {
            self.bump();
            let expr = self.parse_or()?;
            if !matches!(self.bump(), Some(Token::RParen)) {
                return Err("expected closing `)` in guard expression".to_string());
            }
            return Ok(expr);
        }

        let lhs = self.parse_atom()?;

        // Check `is defined` / `is undefined` / `is not defined`
        if matches!(self.peek(), Some(Token::Is)) {
            self.bump();
            let mut negated = false;
            if matches!(self.peek(), Some(Token::Not)) {
                self.bump();
                negated = true;
            }
            let Some(Token::Ident(test_name)) = self.bump() else {
                return Err("expected test name after `is`".to_string());
            };
            let GuardAtom::Field(path) = lhs else {
                return Err("`is` test requires a field path".to_string());
            };
            return match test_name.as_str() {
                "defined" => Ok(GuardExpr::Defined { path, negated }),
                "undefined" => Ok(GuardExpr::Defined {
                    path,
                    negated: !negated,
                }),
                other => Err(format!("unsupported Tera test `is {other}`")),
            };
        }

        // Check `not in [...]`
        if matches!(self.peek(), Some(Token::Not))
            && matches!(self.tokens.get(self.pos + 1), Some(Token::In))
        {
            self.bump();
            self.bump();
            let items = self.parse_list_literal()?;
            return Ok(GuardExpr::In {
                lhs,
                items,
                negated: true,
            });
        }

        // Check `in [...]`
        if matches!(self.peek(), Some(Token::In)) {
            self.bump();
            let items = self.parse_list_literal()?;
            return Ok(GuardExpr::In {
                lhs,
                items,
                negated: false,
            });
        }

        // Check comparison operators
        let cmp = match self.peek() {
            Some(Token::EqEq) => Some(CmpOp::Eq),
            Some(Token::NotEq) => Some(CmpOp::Ne),
            Some(Token::Lt) => Some(CmpOp::Lt),
            Some(Token::Le) => Some(CmpOp::Le),
            Some(Token::Gt) => Some(CmpOp::Gt),
            Some(Token::Ge) => Some(CmpOp::Ge),
            _ => None,
        };
        if let Some(op) = cmp {
            self.bump();
            let rhs = self.parse_atom()?;
            return Ok(GuardExpr::Compare { lhs, op, rhs });
        }

        // Bare atom (bool literal or truthy field path)
        match lhs {
            GuardAtom::Lit(JsonValue::Bool(b)) => Ok(GuardExpr::BoolLit(b)),
            GuardAtom::Field(path) => Ok(GuardExpr::Truthy(path)),
            GuardAtom::Lit(other) => Ok(GuardExpr::BoolLit(is_truthy(&other))),
        }
    }

    fn parse_atom(&mut self) -> Result<GuardAtom, String> {
        match self.bump() {
            Some(Token::Int(n)) => Ok(GuardAtom::Lit(json_int(n))),
            Some(Token::Float(f)) => Ok(GuardAtom::Lit(json_float(f))),
            Some(Token::Str(s)) => Ok(GuardAtom::Lit(JsonValue::String(s))),
            Some(Token::True) => Ok(GuardAtom::Lit(JsonValue::Bool(true))),
            Some(Token::False) => Ok(GuardAtom::Lit(JsonValue::Bool(false))),
            Some(Token::Ident(first)) => {
                // Reject function calls like `now()` or `length(...)` as opaque
                if matches!(self.peek(), Some(Token::LParen)) {
                    return Err(format!("opaque function call `{first}(...)` in guard"));
                }
                let mut segments = vec![first];
                loop {
                    if matches!(self.peek(), Some(Token::Dot)) {
                        self.bump();
                        match self.bump() {
                            Some(Token::Ident(seg)) => segments.push(seg),
                            _ => return Err("expected identifier after `.`".to_string()),
                        }
                    } else if matches!(self.peek(), Some(Token::LBracket)) {
                        self.bump();
                        match self.bump() {
                            Some(Token::Str(key)) => segments.push(key),
                            Some(Token::Int(idx)) if idx >= 0 => {
                                segments.push(format!("[{idx}]"));
                            }
                            _ => {
                                return Err(
                                    "expected string or non-negative integer index inside `[...]`"
                                        .to_string(),
                                );
                            }
                        }
                        if !matches!(self.bump(), Some(Token::RBracket)) {
                            return Err("expected closing `]`".to_string());
                        }
                    } else {
                        break;
                    }
                }
                Ok(GuardAtom::Field(FieldPath(segments)))
            }
            Some(other) => Err(format!("unexpected token `{other:?}` in guard")),
            None => Err("unexpected end of guard expression".to_string()),
        }
    }

    fn parse_list_literal(&mut self) -> Result<Vec<JsonValue>, String> {
        if !matches!(self.bump(), Some(Token::LBracket)) {
            return Err("expected `[` after `in`".to_string());
        }
        let mut items = Vec::new();
        while !matches!(self.peek(), Some(Token::RBracket) | None) {
            let atom = self.parse_atom()?;
            let GuardAtom::Lit(v) = atom else {
                return Err("`in` list must contain literal values".to_string());
            };
            items.push(v);
            if matches!(self.peek(), Some(Token::Comma)) {
                self.bump();
            } else {
                break;
            }
        }
        if !matches!(self.bump(), Some(Token::RBracket)) {
            return Err("expected closing `]` in list literal".to_string());
        }
        Ok(items)
    }
}

/// Parse a declarative Tera boolean expression into [`GuardExpr`].
pub fn parse_guard_expr(input: &str) -> Result<GuardExpr, String> {
    let tokens = tokenize_guard(input)?;
    if tokens.is_empty() {
        return Err("empty guard expression".to_string());
    }
    let mut parser = GuardParser { tokens, pos: 0 };
    let expr = parser.parse_or()?;
    if parser.pos < parser.tokens.len() {
        return Err(format!(
            "unexpected trailing token `{:?}` in guard expression",
            parser.tokens.get(parser.pos)
        ));
    }
    Ok(expr)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The evaluator here has to agree with the engine's on every pair of
    /// values, errors included, or a "decided" guard is decided wrongly.
    #[test]
    fn an_example_is_enough_for_guards_outside_the_fragment() {
        for open in [
            "body_json.qty * body_json.price > 100",
            "body_json.items | length > 0",
            "query.page | int > 3",
            "body_json.total - body_json.discount >= 0",
            "body_json.name is starting_with(pat='ab') and body_json.name is ending_with(pat='yz')",
        ] {
            let status = analyze_guard_expr("g", open).status;
            assert!(
                matches!(&status, GuardStatus::Satisfiable(w) if GuardOracle::new(open).holds_for(w)),
                "{open}: {status:?}"
            );
        }
        for closed in [
            "body_json.items | length < 0",
            "body_json.a % 2 == 0 and body_json.a % 2 == 1",
        ] {
            let status = analyze_guard_expr("g", closed).status;
            assert!(
                matches!(status, GuardStatus::Opaque { .. }),
                "{closed}: {status:?}"
            );
        }
    }

    #[test]
    fn evaluates_like_the_engine() {
        let values = [
            json!(null),
            json!(true),
            json!(false),
            json!(0),
            json!(1),
            json!(-1),
            json!(1.0),
            json!(0.5),
            json!(9_007_199_254_740_993_i64),
            json!(9_007_199_254_740_992.0),
            json!(u64::MAX),
            json!(""),
            json!("1"),
            json!("a"),
            json!("b"),
            json!([]),
            json!([1]),
            json!([1, 2]),
            json!(["a"]),
            json!({}),
            json!({ "k": 1 }),
            json!({ "k": 1.0 }),
        ];
        let sources = [
            "body_json.a == body_json.b",
            "body_json.a != body_json.b",
            "not (body_json.a < body_json.b)",
            "body_json.a <= body_json.b",
            "body_json.a > body_json.b or body_json.b is defined",
            "body_json.a >= body_json.b and not body_json.a",
            "body_json.a < 1 or body_json.a == 'a'",
            "body_json.a in [1, 'a', true] and body_json.b not in [0.5]",
            "body_json.a.k is undefined",
            "body_json.a.k.z is undefined or true",
            "body_json.a[0] == 1",
            "body_json.b or body_json.a is not defined",
        ];
        let mut bodies = vec![None, Some(json!({})), Some(json!([]))];
        for a in &values {
            bodies.push(Some(json!({ "a": a })));
            for b in &values {
                bodies.push(Some(json!({ "a": a, "b": b })));
            }
        }
        for source in sources {
            let expr = parse_guard_expr(source).unwrap();
            let oracle = GuardOracle::new(source);
            for body in &bodies {
                let mut req = ConcreteRequest::new("POST", "/");
                req.body = body.as_ref().map(ToString::to_string);
                let ctx = request_context(&req);
                assert_eq!(
                    holds_on(&expr, "", "k", Some(&ctx)),
                    oracle.holds("k", &ctx),
                    "`{source}` on {body:?}"
                );
            }
        }
    }

    #[test]
    fn a_class_too_narrow_to_fill_is_not_a_decision() {
        for source in [
            "body_json.a > 9223372036854775807",
            "headers.a.b == 'x'",
            "body_json.a < body_json.b and body_json.b < body_json.c and body_json.c < body_json.a",
        ] {
            assert!(
                matches!(
                    analyze_guard_expr("g", source).status,
                    GuardStatus::Opaque { .. }
                ),
                "{source}"
            );
        }
        for source in [
            "body_json.a > 5 and body_json.a < 3",
            "query.a > 5",
            "query.a < query.b and query.b < query.c and query.c < query.a",
            "body_json.a == 'x' and body_json.a == 'y'",
            "nonsense",
        ] {
            assert!(
                analyze_guard_expr("g", source).is_unsatisfiable(),
                "{source}"
            );
        }
    }
}
